//! Talking to one tool server on this computer over its standard input and output (MCP, stdio).
//!
//! Two kinds are in use (specification 2026-07-28, "Backward Compatibility"): since that version every request carries its
//! own version, and before it a server is greeted first. `server/discover` tells which. Nothing a server says is an
//! instruction to this app, and it gets no abilities: it can't ask for the AI, for files or for the person.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{oneshot, Notify};

const MODERN: &str = "2026-07-28";
const LEGACY: &str = "2025-11-25";
/// One message, at most. More than this and the server is stopped.
const LINE_MAX: usize = 32 * 1024 * 1024;
const LIST_PAGES: usize = 20;

pub struct Start {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// An empty folder of the app's own: runners look for code in the folder they start in.
    pub folder: PathBuf,
}

type Answers = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, Value>>>>>;

pub struct Server {
    pid: u32,
    child: tokio::sync::Mutex<Child>,
    input: Arc<tokio::sync::Mutex<Option<ChildStdin>>>,
    answers: Answers,
    next: AtomicU64,
    modern: Mutex<Option<String>>,
    gone: Arc<AtomicBool>,
    /// It said its tools changed.
    pub changed: Arc<Notify>,
}

/// Why a request had no result. `Said` holds the server's own words.
#[derive(Debug, PartialEq)]
pub enum Fail {
    Gone,
    Slow,
    Stopped,
    Said(String),
}

fn build(s: &Start) -> Command {
    let mut c = Command::new(&s.program);
    c.args(&s.args).current_dir(&s.folder).env_clear();
    c.env("PATH", sr_agent::command::path_var());
    #[cfg(not(windows))]
    if let Some(h) = std::env::var_os("HOME") {
        c.env("HOME", h);
    }
    // Windows starts nothing without these. They say where its own folders are, and hold nothing of the person's.
    #[cfg(windows)]
    {
        for k in ["SystemRoot", "SystemDrive", "windir", "ComSpec", "PATHEXT", "TEMP", "TMP", "USERPROFILE", "HOMEDRIVE", "HOMEPATH", "APPDATA", "LOCALAPPDATA", "ProgramData", "ProgramFiles", "ProgramFiles(x86)", "NUMBER_OF_PROCESSORS", "PROCESSOR_ARCHITECTURE"] {
            if let Some(v) = std::env::var_os(k) {
                c.env(k, v);
            }
        }
        c.creation_flags(0x0800_0000); // no console window
    }
    #[cfg(unix)]
    c.process_group(0);
    // What it prints for itself can hold anything, keys included, so it is not kept or shown.
    c.envs(&s.env).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
    c
}

/// End a server and everything it started, at once.
pub fn kill(pid: u32) {
    #[cfg(unix)]
    unsafe {
        libc::killpg(pid as i32, libc::SIGKILL);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("taskkill").args(["/T", "/F", "/PID", &pid.to_string()]).creation_flags(0x0800_0000).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
}

impl Server {
    /// Start it and find out which kind it is. `wait` is how long it may take: a runner may download it first.
    pub async fn start(s: &Start, wait: Duration) -> Result<Arc<Server>, String> {
        let mut child = build(s).spawn().map_err(|e| format!("It could not start: {}", if e.kind() == std::io::ErrorKind::PermissionDenied { "this computer doesn't allow that program to run.".into() } else { e.to_string() }))?;
        let (input, output) = (child.stdin.take(), child.stdout.take().ok_or("It could not start.")?);
        let me = Arc::new(Server {
            pid: child.id().unwrap_or(0),
            child: tokio::sync::Mutex::new(child),
            input: Arc::new(tokio::sync::Mutex::new(input)),
            answers: Answers::default(),
            next: AtomicU64::new(1),
            modern: Mutex::new(None),
            gone: Arc::new(AtomicBool::new(false)),
            changed: Arc::new(Notify::new()),
        });
        tauri::async_runtime::spawn(read(output, me.input.clone(), me.answers.clone(), me.gone.clone(), me.changed.clone(), me.pid));
        match tokio::time::timeout(wait, me.greet()).await {
            Ok(Ok(())) => Ok(me),
            Ok(Err(e)) => {
                me.stop().await;
                Err(match e {
                    Fail::Gone => "It stopped as soon as it started. Check the command, its arguments and its settings.".into(),
                    Fail::Said(s) => format!("It didn't start properly: {s}"),
                    _ => "It started but didn't answer like a tool server.".into(),
                })
            }
            Err(_) => {
                me.stop().await;
                Err("It started but didn't answer like a tool server.".into())
            }
        }
    }

    async fn greet(&self) -> Result<(), Fail> {
        *self.modern.lock().unwrap_or_else(|e| e.into_inner()) = Some(MODERN.into());
        // An older server may say nothing at all to a question it doesn't know, and one that is still being downloaded says
        // nothing yet. So after a short wait the older greeting goes out too, and the first real answer to either counts.
        let (_, mut new) = self.send("server/discover", json!({})).await?;
        if let Ok(r) = tokio::time::timeout(Duration::from_secs(4), &mut new).await {
            if let Some(r) = self.newer(r.map_err(|_| Fail::Gone)?) {
                return r;
            }
        }
        *self.modern.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let me = json!({ "protocolVersion": LEGACY, "capabilities": {}, "clientInfo": { "name": "OSMOSIS", "version": env!("CARGO_PKG_VERSION") } });
        match self.ask("initialize", me, Duration::from_secs(600), std::future::pending()).await {
            Err(Fail::Said(why)) => {
                // It answered in order, so what it said to the first question is here by now.
                if let Some(r) = new.try_recv().ok().and_then(|r| self.newer(r)) {
                    *self.modern.lock().unwrap_or_else(|e| e.into_inner()) = Some(MODERN.into());
                    return r;
                }
                Err(Fail::Said(why))
            }
            Err(e) => Err(e),
            Ok(_) => self.tell("notifications/initialized", json!({})).await,
        }
    }
    /// What a server of the newer kind says to `server/discover`. None is the older kind.
    fn newer(&self, r: Result<Value, Value>) -> Option<Result<(), Fail>> {
        match r {
            Ok(v) if v["supportedVersions"].is_array() => Some(self.agree(&v["supportedVersions"])),
            Err(e) if e["code"] == -32022 => Some(self.agree(&e["data"]["supported"])),
            _ => None,
        }
    }
    /// The newest version both know. A server that also knows an older kind is spoken to in the new way.
    fn agree(&self, theirs: &Value) -> Result<(), Fail> {
        if theirs.as_array().is_some_and(|v| v.iter().any(|x| x == MODERN)) {
            Ok(())
        } else {
            Err(Fail::Said("it only speaks a newer version than this app knows. Update OSMOSIS, then try again.".into()))
        }
    }

    pub fn alive(&self) -> bool {
        !self.gone.load(Ordering::SeqCst)
    }
    pub fn pid(&self) -> u32 {
        self.pid
    }

    async fn write(&self, v: &Value) -> Result<(), Fail> {
        let mut line = v.to_string();
        line.push('\n');
        let mut i = self.input.lock().await;
        let Some(w) = i.as_mut() else { return Err(Fail::Gone) };
        w.write_all(line.as_bytes()).await.map_err(|_| Fail::Gone)?;
        w.flush().await.map_err(|_| Fail::Gone)
    }
    fn dressed(&self, mut params: Value) -> Value {
        if let Some(v) = self.modern.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            params["_meta"] = json!({ "io.modelcontextprotocol/protocolVersion": v, "io.modelcontextprotocol/clientInfo": { "name": "OSMOSIS", "version": env!("CARGO_PKG_VERSION") }, "io.modelcontextprotocol/clientCapabilities": {} });
        }
        params
    }
    async fn tell(&self, method: &str, params: Value) -> Result<(), Fail> {
        self.write(&json!({ "jsonrpc": "2.0", "method": method, "params": params })).await
    }
    async fn send(&self, method: &str, params: Value) -> Result<(u64, oneshot::Receiver<Result<Value, Value>>), Fail> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.answers.lock().unwrap_or_else(|e| e.into_inner()).insert(id, tx);
        // Looked at after the slot is there: the reader empties the slots once, when the server ends.
        if !self.alive() {
            return Err(Fail::Gone);
        }
        self.write(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": self.dressed(params) })).await?;
        Ok((id, rx))
    }
    /// One request. `stop` ends the wait early and tells the server to leave it.
    async fn ask(&self, method: &str, params: Value, wait: Duration, stop: impl std::future::Future<Output = ()>) -> Result<Value, Fail> {
        let (id, rx) = self.send(method, params).await?;
        let why = tokio::select! {
            r = rx => return match r {
                Ok(Ok(v)) if v["resultType"].as_str().is_some_and(|t| t != "complete") => Err(Fail::Said("it asked for something this app can't give it.".into())),
                Ok(Ok(v)) => Ok(v),
                Ok(Err(e)) => Err(Fail::Said(e["message"].as_str().unwrap_or("it gave no reason.").to_string())),
                Err(_) => Err(Fail::Gone),
            },
            _ = tokio::time::sleep(wait) => Fail::Slow,
            _ = stop => Fail::Stopped,
        };
        self.answers.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        let _ = self.tell("notifications/cancelled", json!({ "requestId": id })).await;
        Err(why)
    }

    /// Everything it offers, exactly as it lists it.
    pub async fn tools(&self) -> Result<Vec<Value>, Fail> {
        let (mut out, mut from) = (Vec::new(), None::<String>);
        for _ in 0..LIST_PAGES {
            let p = from.take().map_or(json!({}), |c| json!({ "cursor": c }));
            let v = self.ask("tools/list", p, Duration::from_secs(60), std::future::pending()).await?;
            out.extend(v["tools"].as_array().cloned().unwrap_or_default());
            from = v["nextCursor"].as_str().filter(|c| !c.is_empty()).map(str::to_string);
            if from.is_none() {
                break;
            }
        }
        Ok(out)
    }
    /// Ask a newer server to say when its tools change. The older kind says so by itself.
    pub async fn listen(&self) {
        if self.modern.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
            let _ = self.send("subscriptions/listen", json!({ "notifications": { "toolsListChanged": true } })).await;
        }
    }
    pub async fn call(&self, name: &str, args: &Value, wait: Duration, stop: impl std::future::Future<Output = ()>) -> Result<Value, Fail> {
        self.ask("tools/call", json!({ "name": name, "arguments": args }), wait, stop).await
    }

    /// Close its input and let it finish, then end it and whatever it started.
    pub async fn stop(&self) {
        self.gone.store(true, Ordering::SeqCst);
        self.input.lock().await.take();
        let mut c = self.child.lock().await;
        if tokio::time::timeout(Duration::from_secs(2), c.wait()).await.is_err() {
            #[cfg(unix)]
            unsafe {
                libc::killpg(self.pid as i32, libc::SIGTERM);
            }
            let _ = tokio::time::timeout(Duration::from_secs(2), c.wait()).await;
        }
        kill(self.pid);
        let _ = c.wait().await;
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        if self.alive() {
            kill(self.pid);
        }
    }
}

async fn read(out: tokio::process::ChildStdout, input: Arc<tokio::sync::Mutex<Option<ChildStdin>>>, answers: Answers, gone: Arc<AtomicBool>, changed: Arc<Notify>, pid: u32) {
    let mut r = BufReader::new(out);
    let mut line = Vec::new();
    loop {
        line.clear();
        let whole = loop {
            let Ok(b) = r.fill_buf().await else { break false };
            if b.is_empty() {
                break false;
            }
            let end = b.iter().position(|c| *c == b'\n');
            let n = end.map_or(b.len(), |e| e + 1);
            line.extend_from_slice(&b[..n]);
            r.consume(n);
            if end.is_some() {
                break true;
            }
            if line.len() > LINE_MAX {
                kill(pid);
                break false;
            }
        };
        if !whole {
            break;
        }
        // Some print a greeting of their own first. Only messages count.
        let Ok(v) = serde_json::from_slice::<Value>(&line) else { continue };
        if let Some(m) = v["method"].as_str() {
            if m == "notifications/tools/list_changed" {
                changed.notify_one();
            } else if !v["id"].is_null() {
                // The older kind may ask things back. It may know this app is here, and nothing else.
                let a = if m == "ping" { json!({ "jsonrpc": "2.0", "id": v["id"], "result": {} }) } else { json!({ "jsonrpc": "2.0", "id": v["id"], "error": { "code": -32601, "message": "Not available" } }) };
                if let Some(w) = input.lock().await.as_mut() {
                    let _ = w.write_all(format!("{a}\n").as_bytes()).await;
                }
            }
        } else if let Some(tx) = v["id"].as_u64().and_then(|id| answers.lock().unwrap_or_else(|e| e.into_inner()).remove(&id)) {
            let _ = tx.send(if v["error"].is_object() { Err(v["error"].clone()) } else { Ok(v["result"].clone()) });
        }
    }
    gone.store(true, Ordering::SeqCst);
    answers.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in server, in Python because every Mac that builds this has it.
    const PY: &str = r#"
import sys, json, os, time, subprocess
KIND = sys.argv[1]
def out(x): sys.stdout.write(json.dumps(x) + "\n"); sys.stdout.flush()
def tools(n): return [{"name": "t%d" % i, "description": "d", "inputSchema": {"type": "object"}} for i in range(n)]
if KIND == "late": time.sleep(5); KIND = "modern"
print("Welcome to my server", flush=True)
if KIND == "dies": sys.exit(1)
if KIND == "child":
    p = subprocess.Popen(["sleep", "300"]); open(sys.argv[2], "w").write(str(p.pid))
for line in sys.stdin:
    m = json.loads(line); i, w, p = m.get("id"), m.get("method"), m.get("params", {})
    if w == "server/discover":
        if KIND == "modern": out({"jsonrpc": "2.0", "id": i, "result": {"resultType": "complete", "supportedVersions": ["2026-07-28"], "capabilities": {"tools": {}}}})
        elif KIND == "future": out({"jsonrpc": "2.0", "id": i, "error": {"code": -32022, "message": "no", "data": {"supported": ["2030-01-01"]}}})
        elif KIND != "silent": out({"jsonrpc": "2.0", "id": i, "error": {"code": -32602, "message": "Invalid request parameters"}})
    elif w == "initialize":
        if KIND == "modern": out({"jsonrpc": "2.0", "id": i, "error": {"code": -32601, "message": "unknown"}}); continue
        out({"jsonrpc": "2.0", "id": "ask-1", "method": "roots/list"})
        out({"jsonrpc": "2.0", "id": i, "result": {"protocolVersion": "2025-11-25", "capabilities": {"tools": {}}, "serverInfo": {"name": "x", "version": "1"}}})
    elif w == "tools/list":
        if KIND == "modern" and p["_meta"]["io.modelcontextprotocol/protocolVersion"] != "2026-07-28": out({"jsonrpc": "2.0", "id": i, "error": {"code": -1, "message": "no version"}}); continue
        if p.get("cursor"): out({"jsonrpc": "2.0", "id": i, "result": {"tools": tools(3)[2:]}})
        else: out({"jsonrpc": "2.0", "id": i, "result": {"tools": tools(2), "nextCursor": "more"}})
    elif w == "tools/call":
        n = p["name"]
        if n == "env": out({"jsonrpc": "2.0", "id": i, "result": {"content": [{"type": "text", "text": json.dumps(dict(os.environ))}]}})
        elif n == "slow": pass
        elif n == "quit": sys.exit(0)
        elif n == "bad": out({"jsonrpc": "2.0", "id": i, "error": {"code": -32000, "message": "The notebook is locked"}})
        elif n == "change": out({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}); out({"jsonrpc": "2.0", "id": i, "result": {"content": []}})
        elif n == "input": out({"jsonrpc": "2.0", "id": i, "result": {"resultType": "input_required"}})
        else: out({"jsonrpc": "2.0", "id": i, "result": {"content": [{"type": "text", "text": json.dumps(p["arguments"])}]}})
"#;
    fn py() -> PathBuf {
        sr_agent::local::installed("python3").or_else(|| sr_agent::local::installed("python")).expect("Python, to stand in for a server")
    }
    fn spec(dir: &std::path::Path, kind: &str) -> Start {
        let f = dir.join("server.py");
        std::fs::write(&f, PY).unwrap();
        Start { program: py(), args: vec![f.to_string_lossy().into(), kind.into(), dir.join("pid").to_string_lossy().into()], env: BTreeMap::from([("NOTES_TOKEN".into(), "S3CRET-VALUE".into())]), folder: dir.into() }
    }
    async fn up(kind: &str) -> (tempfile::TempDir, Arc<Server>) {
        let d = tempfile::tempdir().unwrap();
        let s = Server::start(&spec(d.path(), kind), Duration::from_secs(30)).await.unwrap();
        (d, s)
    }
    const W: Duration = Duration::from_secs(20);
    fn never() -> std::future::Pending<()> {
        std::future::pending()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn old_new_and_silent_servers_all_answer() {
        for kind in ["legacy", "modern", "silent", "late"] {
            let (_d, s) = up(kind).await;
            assert_eq!(s.tools().await.unwrap().len(), 3, "{kind}: both pages");
            let r = s.call("echo", &json!({ "text": "two\nlines" }), W, never()).await.unwrap();
            assert!(r["content"][0]["text"].as_str().unwrap().contains("two\\nlines"), "{kind}");
            s.stop().await;
            assert!(!s.alive());
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn it_gets_its_own_settings_and_nothing_of_the_apps() {
        std::env::set_var("SR_NOT_FOR_SERVERS", "x");
        let (_d, s) = up("legacy").await;
        let r = s.call("env", &json!({}), W, never()).await.unwrap();
        let env: BTreeMap<String, String> = serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(env["NOTES_TOKEN"], "S3CRET-VALUE");
        assert!(!env.contains_key("SR_NOT_FOR_SERVERS"));
        #[cfg(target_os = "macos")]
        for k in env.keys() {
            assert!(["PATH", "HOME", "NOTES_TOKEN"].contains(&k.as_str()) || k.starts_with("__") || k == "LC_CTYPE", "{k} was passed on");
        }
        s.stop().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn failures_have_a_reason() {
        let d = tempfile::tempdir().unwrap();
        assert!(Server::start(&spec(d.path(), "dies"), W).await.err().unwrap().contains("stopped as soon"));
        assert!(Server::start(&spec(d.path(), "future"), W).await.err().unwrap().contains("newer version"));
        let (_d, s) = up("legacy").await;
        assert_eq!(s.call("bad", &json!({}), W, never()).await, Err(Fail::Said("The notebook is locked".into())));
        assert!(matches!(s.call("input", &json!({}), W, never()).await, Err(Fail::Said(_))));
        assert_eq!(s.call("slow", &json!({}), Duration::from_millis(300), never()).await, Err(Fail::Slow));
        assert_eq!(s.call("slow", &json!({}), W, tokio::time::sleep(Duration::from_millis(200))).await, Err(Fail::Stopped));
        assert_eq!(s.call("quit", &json!({}), W, never()).await, Err(Fail::Gone));
        assert_eq!(s.call("echo", &json!({}), W, never()).await, Err(Fail::Gone));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn it_says_when_its_tools_change() {
        let (_d, s) = up("legacy").await;
        s.call("change", &json!({}), W, never()).await.unwrap();
        tokio::time::timeout(W, s.changed.notified()).await.unwrap();
        s.stop().await;
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn stopping_it_stops_what_it_started() {
        let (d, s) = up("child").await;
        let pid: i32 = std::fs::read_to_string(d.path().join("pid")).unwrap().parse().unwrap();
        assert_eq!(unsafe { libc::kill(pid, 0) }, 0);
        s.stop().await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_ne!(unsafe { libc::kill(pid, 0) }, 0, "its child is still running");
    }

    /// A published server through its runner, which on Windows is npx.cmd. Downloads it, so only on request:
    /// cargo test --lib -- --ignored
    #[ignore]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_published_server_works_through_npx() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("my memory & more.jsonl").to_string_lossy().to_string();
        let start = Start { program: sr_agent::local::installed("npx").expect("npx"), args: vec!["-y".into(), "@modelcontextprotocol/server-memory@2.2.4".into()], env: BTreeMap::from([("MEMORY_FILE_PATH".into(), file.clone())]), folder: d.path().into() };
        #[cfg(windows)]
        let nodes = || String::from_utf8_lossy(&std::process::Command::new("tasklist").args(["/FI", "IMAGENAME eq node.exe", "/NH"]).output().unwrap().stdout).matches("node.exe").count();
        #[cfg(windows)]
        let before = nodes();
        let s = Server::start(&start, Duration::from_secs(120)).await.unwrap();
        assert!(s.tools().await.unwrap().len() > 5);
        let it = json!({ "entities": [{ "name": "Lakeview", "entityType": "customer", "observations": ["20 kg weights"] }] });
        s.call("create_entities", &it, W, never()).await.unwrap();
        assert!(s.call("read_graph", &json!({}), W, never()).await.unwrap().to_string().contains("20 kg weights"));
        assert!(std::fs::read_to_string(&file).unwrap().contains("Lakeview"));
        #[cfg(windows)]
        assert!(nodes() > before);
        s.stop().await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        #[cfg(windows)]
        assert_eq!(nodes(), before, "node is still running");
    }
}
