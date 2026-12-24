//! Local tools: MCP servers that run on this computer, for OSMO to use one step at a time.
//!
//! Only the person here turns a server on, in this app's own window (`tools`), after seeing the whole command. Ops learns a
//! server's name and what it lists, never the command, its arguments or its settings. A step comes over the same queue as
//! computer access (desk.rs) and is asked about here unless the person said "always allow this tool". Ops marks the steps
//! that always ask (deletes, money, messages, settings, keys); this app may add to those and never takes one away.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sr_agent::desk;
use sr_agent::local::{self, Code};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_dialog::DialogExt;

use crate::computer::audit;
use crate::desk::Station;
use crate::keep;
use crate::mcp::{Fail, Server, Start};

const MOST: usize = 20;
const IDLE: Duration = Duration::from_secs(600);
/// Ops gives a step three minutes from when the app takes it. The question comes out of the same three minutes.
const STEP: Duration = Duration::from_secs(170);
const TEXT_MAX: usize = 2 * 1024 * 1024;
const LIST_MAX: usize = 4 * 1024 * 1024;
const OFF: &str = "That tool is turned off on this computer.";

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Tool {
    key: String,
    name: String,
    command: String,
    args: Vec<String>,
    /// Names only. The values are in the Keychain (keep.rs).
    env: Vec<String>,
    /// Folders and files those values name as code, so the safety check doesn't need the values.
    env_code: Code,
    on: bool,
    /// What was allowed to run (sr_agent::local::print).
    seen: String,
    /// What it listed last, unchanged: what Ops is told.
    tools: Vec<Value>,
    /// "Always allow this tool": its name, and what it was when the person said so.
    always: BTreeMap<String, String>,
    why_off: String,
}
impl Tool {
    fn code(&self) -> R<Code> {
        Ok(Code::of(&local::program(&self.command)?, &self.args, &self.env_code))
    }
    fn print(&self) -> R<String> {
        Ok(local::print(&self.command, &self.args, &self.env, &self.code()?))
    }
    fn at_risk(&self, d: &desk::Desk) -> Option<String> {
        let p = self.code().ok()?.at_risk(d)?;
        Some(format!("It runs from {}, where OSMO may change files. Move it out of there, or set that folder to Look only in Computer access, then turn it on.", desk::short(&p)))
    }
}

struct Found {
    name: String,
    command: String,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    no: String,
}

#[derive(Default)]
struct Inner {
    list: Vec<Tool>,
    env: Option<keep::All>,
    found: Vec<Found>,
    trouble: String,
    busy: String,
}
struct Up {
    server: Arc<Server>,
    used: Mutex<Instant>,
}
#[derive(Default, Clone)]
pub struct Tools {
    inner: Arc<Mutex<Inner>>,
    up: Arc<tokio::sync::Mutex<HashMap<String, Arc<Up>>>>,
    /// Process ids, for quitting without waiting.
    pids: Arc<Mutex<HashMap<String, u32>>>,
    /// Ops doesn't have the newest list yet. Counted, so a change made while a report is out is sent too.
    want: Arc<AtomicU64>,
    sent: Arc<AtomicU64>,
    sending: Arc<AtomicBool>,
}

type R<T> = Result<T, String>;

impl Tools {
    fn with<T>(&self, f: impl FnOnce(&mut Inner) -> T) -> T {
        f(&mut self.inner.lock().unwrap_or_else(|e| e.into_inner()))
    }
    fn get(&self, key: &str) -> Option<Tool> {
        self.with(|i| i.list.iter().find(|t| t.key == key).cloned())
    }
    fn edit(&self, app: &AppHandle, key: &str, f: impl FnOnce(&mut Tool)) -> R<()> {
        self.with(|i| i.list.iter_mut().find(|t| t.key == key).map(f)).ok_or("That server isn't here any more.")?;
        self.save(app)
    }
    fn save(&self, app: &AppHandle) -> R<()> {
        let text = self.with(|i| serde_json::to_string_pretty(&i.list)).map_err(|e| e.to_string())?;
        crate::desk::write_private(&file(app)?, &text)
    }
    /// The settings of every server. Read once a run: the Mac may ask the person first.
    async fn env(&self, app: &AppHandle) -> R<keep::All> {
        if let Some(e) = self.with(|i| i.env.clone()) {
            return Ok(e);
        }
        let (id, dir) = place(app)?;
        let e = tauri::async_runtime::spawn_blocking(move || keep::read(&id, &dir)).await.map_err(|e| e.to_string())??;
        self.with(|i| i.env = Some(e.clone()));
        Ok(e)
    }
    async fn keep(&self, app: &AppHandle, all: keep::All) -> R<()> {
        let (id, dir) = place(app)?;
        let a = all.clone();
        tauri::async_runtime::spawn_blocking(move || keep::write(&id, &dir, &a)).await.map_err(|e| e.to_string())??;
        self.with(|i| i.env = Some(all));
        Ok(())
    }
    async fn down(&self, key: &str) {
        let up = self.up.lock().await.remove(key);
        if let Some(u) = up {
            u.server.stop().await;
        }
        self.pids.lock().unwrap_or_else(|e| e.into_inner()).remove(key);
    }
}

fn file(app: &AppHandle) -> R<PathBuf> {
    Ok(app.path().app_data_dir().map_err(|e| e.to_string())?.join("tools.json"))
}
fn place(app: &AppHandle) -> R<(String, PathBuf)> {
    Ok((format!("{}.local-tools", app.config().identifier), app.path().app_data_dir().map_err(|e| e.to_string())?))
}
fn mark(tool: &Value) -> String {
    Sha256::digest(tool.to_string().as_bytes()).iter().take(12).map(|b| format!("{b:02x}")).collect()
}

/// Take a server's own settings out of anything it says, plain or as they look inside JSON.
fn scrub(env: &BTreeMap<String, String>, text: &str) -> String {
    let mut t = text.to_string();
    let mut v: Vec<(&String, &String)> = env.iter().filter(|(_, v)| v.len() >= 6).collect();
    v.sort_by_key(|(_, v)| std::cmp::Reverse(v.len()));
    for (k, v) in v {
        let quoted = Value::String(v.clone()).to_string();
        for form in [v.as_str(), &quoted[1..quoted.len() - 1]] {
            t = t.replace(form, &format!("[{k}]"));
        }
    }
    t
}
fn scrubbed(env: &BTreeMap<String, String>, v: Value) -> Value {
    match v {
        Value::String(s) => Value::String(scrub(env, &s)),
        Value::Array(a) => a.into_iter().map(|x| scrubbed(env, x)).collect(),
        Value::Object(o) => o.into_iter().map(|(k, x)| (scrub(env, &k), scrubbed(env, x))).collect(),
        x => x,
    }
}
/// What goes back: the parts of a result Ops knows, at most 2 MB, and it says when something was cut.
fn trimmed(mut v: Value) -> Value {
    let mut left = TEXT_MAX;
    let mut out = Vec::new();
    let mut cut = false;
    for mut p in v["content"].as_array_mut().map(std::mem::take).unwrap_or_default() {
        let size = p.to_string().len();
        if size <= left {
            left -= size;
            out.push(p);
            continue;
        }
        cut = true;
        if let Some(t) = p["text"].as_str().filter(|_| p["type"] == "text" && left > 200) {
            let mut end = left.saturating_sub(100).min(t.len());
            while !t.is_char_boundary(end) {
                end -= 1;
            }
            let short = t[..end].to_string();
            p["text"] = short.into();
            out.push(p);
            left = 0;
        }
    }
    let more = v["structuredContent"].take();
    let fits = !more.is_null() && more.to_string().len() <= left;
    if cut || (!more.is_null() && !fits && out.is_empty()) {
        out.push(json!({ "type": "text", "text": "[The answer was too long, so OSMOSIS cut it here. Ask for less at a time.]" }));
    }
    let mut r = json!({ "content": out });
    if fits {
        r["structuredContent"] = more;
    }
    if v["isError"] == true {
        r["isError"] = true.into();
    }
    r
}

/// Names of fields that hold keys, settings or who may get in, at any depth. Ops looks at the first level; this looks further.
fn touches_keys(v: &Value) -> bool {
    const WORDS: [&str; 22] = ["setting", "settings", "config", "configuration", "key", "keys", "apikey", "token", "tokens", "secret", "secrets", "password", "passwords", "passcode", "credential", "credentials", "permission", "permissions", "role", "roles", "auth", "oauth"];
    match v {
        Value::Array(a) => a.iter().any(touches_keys),
        Value::Object(o) => o.iter().any(|(k, x)| words(k).iter().any(|w| WORDS.contains(&w.as_str())) || touches_keys(x)),
        _ => false,
    }
}
/// `apiKey`, `api_key` and `API-Key` are the same words.
fn words(name: &str) -> Vec<String> {
    let mut s = String::new();
    let mut low = false;
    for c in name.chars() {
        if c.is_uppercase() && low {
            s.push(' ');
        }
        low = c.is_lowercase() || c.is_ascii_digit();
        s.push(if c.is_alphanumeric() { c.to_ascii_lowercase() } else { ' ' });
    }
    s.split_whitespace().map(str::to_string).collect()
}
/// Must the person be asked, whatever they ticked before? Anything but a clear "no" from Ops is a yes.
fn must_ask(call: &Value, listed: &Value) -> bool {
    if call["must_ask"] != false {
        return true;
    }
    let looks = call["reads"] == true && listed["annotations"]["destructiveHint"] != true;
    !looks && (listed["annotations"]["destructiveHint"] == true || touches_keys(&call["args"]))
}

// ---------- start and stop ----------

pub fn start(app: &AppHandle) {
    let st = Tools::default();
    if let Some(s) = file(app).ok().and_then(|f| std::fs::read_to_string(f).ok()) {
        match serde_json::from_str::<Vec<Tool>>(&s) {
            Ok(v) => st.with(|i| i.list = v),
            Err(e) => eprintln!("tools.json can't be read, so no local tool is on: {e}"),
        }
    }
    app.manage(st.clone());
    changed(&st);
    // Servers nobody used for a while.
    let up = st.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            let old: Vec<String> = up.up.lock().await.iter().filter(|(_, u)| !u.server.alive() || u.used.lock().unwrap_or_else(|e| e.into_inner()).elapsed() > IDLE).map(|(k, _)| k.clone()).collect();
            for k in old {
                up.down(&k).await;
            }
        }
    });
}
/// The app is closing: nothing it started stays behind.
pub fn quit(app: &AppHandle) {
    if let Some(st) = app.try_state::<Tools>() {
        for (_, pid) in st.pids.lock().unwrap_or_else(|e| e.into_inner()).drain() {
            crate::mcp::kill(pid);
        }
    }
}
/// This computer was linked to a workspace, or taken off one: what was on for one company is never on for the next.
pub fn all_off(app: &AppHandle) {
    let st = app.state::<Tools>().inner().clone();
    st.with(|i| {
        for t in &mut i.list {
            t.on = false;
            t.always.clear();
            t.why_off.clear();
        }
        i.trouble.clear();
    });
    if let Err(e) = st.save(app) {
        eprintln!("{e}");
    }
    changed(&st);
    tauri::async_runtime::spawn(async move {
        let keys: Vec<String> = st.up.lock().await.keys().cloned().collect();
        for k in keys {
            st.down(&k).await;
        }
    });
}
/// Folder access changed, or the app just started: turn off what now sits where OSMO may change it.
pub async fn recheck(app: &AppHandle) {
    let st = app.state::<Tools>().inner().clone();
    let Ok(d) = app.state::<Station>().desk(app) else { return };
    let hit: Vec<(String, String, String)> = st.with(|i| i.list.iter().filter(|t| t.on).cloned().collect::<Vec<_>>()).into_iter().filter_map(|t| t.at_risk(&d).map(|w| (t.key, t.name, w))).collect();
    for (key, name, why) in hit {
        off(app, &st, &key, &why).await;
        crate::desk::log(app, format!("Turned off the {name} tool server: it runs from a folder OSMO may change")).await;
    }
}
async fn off(app: &AppHandle, st: &Tools, key: &str, why: &str) {
    if let Err(e) = st.edit(app, key, |t| { t.on = false; t.why_off = why.into(); }) {
        eprintln!("{e}");
    }
    st.down(key).await;
    let _ = audit(app, "tool_server", json!({ "key": key, "on": false, "why": why }));
    changed(st);
    report(app).await;
}

/// The server, running. What it lists is compared with what Ops was told, every time it starts.
async fn running(app: &AppHandle, st: &Tools, t: &Tool) -> R<Arc<Up>> {
    let mut up = st.up.lock().await;
    if let Some(u) = up.get(&t.key).filter(|u| u.server.alive()) {
        *u.used.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
        return Ok(u.clone());
    }
    let env = if t.env.is_empty() { BTreeMap::new() } else { st.env(app).await?.remove(&t.key).unwrap_or_default() };
    if t.env.iter().any(|k| !env.contains_key(k)) {
        return Err("Its settings aren't on this computer any more. Remove it and add it again.".into());
    }
    let folder = app.path().app_data_dir().map_err(|e| e.to_string())?.join("tools-start");
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let server = Server::start(&Start { program: local::program(&t.command)?, args: t.args.clone(), env: env.clone(), folder }, Duration::from_secs(120)).await.map_err(|e| scrub(&env, &e))?;
    st.pids.lock().unwrap_or_else(|e| e.into_inner()).insert(t.key.clone(), server.pid());
    let u = Arc::new(Up { server: server.clone(), used: Mutex::new(Instant::now()) });
    up.insert(t.key.clone(), u.clone());
    drop(up);
    if let Err(e) = relist(app, st, &t.key, &server).await {
        st.down(&t.key).await;
        return Err(e);
    }
    server.listen().await;
    // Weak, so a stopped server isn't kept by the thing that waits for it.
    let (app, st, key, weak, bell) = (app.clone(), st.clone(), t.key.clone(), Arc::downgrade(&server), server.changed.clone());
    tauri::async_runtime::spawn(async move {
        loop {
            let _ = tokio::time::timeout(Duration::from_secs(60), bell.notified()).await.map(|_| ());
            let Some(s) = weak.upgrade().filter(|s| s.alive()) else { return };
            let _ = relist(&app, &st, &key, &s).await;
            drop(s);
        }
    });
    Ok(u)
}
/// Read what it offers and tell Ops when that is new. An "always" given for a tool that changed no longer counts.
async fn relist(app: &AppHandle, st: &Tools, key: &str, server: &Server) -> R<()> {
    let tools = server.tools().await.map_err(|e| said(&e, &BTreeMap::new()))?;
    let env = st.with(|i| i.env.as_ref().and_then(|e| e.get(key).cloned())).unwrap_or_default();
    let tools: Vec<Value> = tools.into_iter().map(|t| scrubbed(&env, t)).collect();
    if Value::Array(tools.clone()).to_string().len() > LIST_MAX {
        return Err("It lists more than OSMOSIS can take.".into());
    }
    if st.get(key).is_some_and(|t| t.tools == tools) {
        return Ok(());
    }
    let marks: HashMap<String, String> = tools.iter().map(|t| (t["name"].as_str().unwrap_or_default().to_string(), mark(t))).collect();
    st.edit(app, key, |t| {
        t.always.retain(|n, m| marks.get(n) == Some(m));
        t.tools = tools;
    })?;
    changed(st);
    report(app).await;
    Ok(())
}
fn said(e: &Fail, env: &BTreeMap<String, String>) -> String {
    match e {
        Fail::Gone => "It stopped before it answered.".into(),
        Fail::Slow => "It took too long to answer.".into(),
        Fail::Stopped => "It was stopped.".into(),
        Fail::Said(s) => scrub(env, s).chars().take(400).collect(),
    }
}

// ---------- telling Ops ----------

fn changed(st: &Tools) {
    st.want.fetch_add(1, Ordering::SeqCst);
}
/// After each round with Ops, when it hasn't had the newest list.
pub fn tick(app: &AppHandle) {
    let st = app.state::<Tools>();
    if st.want.load(Ordering::SeqCst) != st.sent.load(Ordering::SeqCst) {
        let app = app.clone();
        tauri::async_runtime::spawn(async move { report(&app).await });
    }
}
/// An owner turned computer access off or on again for this person.
pub fn limits_changed(app: &AppHandle) {
    changed(&app.state::<Tools>());
}
/// The servers that are on: a key, a name and what each lists. Nothing else about them leaves this computer.
fn listed(list: &[Tool]) -> Value {
    json!({ "servers": list.iter().filter(|t| t.on).map(|t| json!({ "key": t.key, "name": t.name, "tools": t.tools })).collect::<Vec<_>>() })
}
async fn report(app: &AppHandle) {
    let st = app.state::<Tools>().inner().clone();
    if st.sending.swap(true, Ordering::SeqCst) {
        return; // the one that is out looks again when it is done
    }
    loop {
        let now = st.want.load(Ordering::SeqCst);
        if st.sent.load(Ordering::SeqCst) == now {
            break;
        }
        let body = st.with(|i| listed(&i.list));
        let any = body["servers"].as_array().is_some_and(|a| !a.is_empty());
        let (done, trouble) = match crate::desk::post(app, "/api/computer/local", &body).await {
            None => (true, String::new()), // not linked: nobody to tell
            Some(Ok(200..=299)) => (true, String::new()),
            Some(Ok(403)) => (true, if any { "Your company's owner has turned computer access off for you, so OSMO can't use these.".into() } else { String::new() }),
            Some(Ok(404)) => (true, if any { "This workspace doesn't take local tools yet.".into() } else { String::new() }),
            Some(Ok(n)) => (n == 400, format!("OSMOSIS didn't take the list of tools ({n}).")),
            Some(Err(e)) => (false, e),
        };
        st.with(|i| i.trouble = trouble);
        if !done {
            break; // tick tries again
        }
        st.sent.store(now, Ordering::SeqCst);
    }
    st.sending.store(false, Ordering::SeqCst);
}

// ---------- a step from Ops ----------

pub async fn act(app: &AppHandle, station: &Station, asker: &crate::desk::Asker<'_>, call: &Value) -> Value {
    let st = app.state::<Tools>().inner().clone();
    let begun = Instant::now();
    let (key, name) = (call["server"].as_str().unwrap_or_default(), call["name"].as_str().unwrap_or_default());
    let title: String = call["title"].as_str().filter(|t| !t.trim().is_empty()).unwrap_or(name).chars().take(120).collect();
    let no = |answer: &str, error: String| {
        let _ = audit(app, "tool_step", json!({ "server": key, "tool": name, "title": title, "answer": answer, "error": error }));
        json!({ "ok": false, "title": title, "answer": answer, "error": error })
    };
    let refuse = |e: String| no("refused", e);
    let Some(mut t) = st.get(key).filter(|t| t.on) else { return refuse(OFF.into()) };
    let title = format!("{title} in {}", t.name);
    let no = |answer: &str, error: String| {
        let mut v = no(answer, error);
        v["title"] = title.clone().into();
        v
    };
    let refuse = |e: String| no("refused", e);
    let d = match station.desk(app) {
        Ok(d) if d.limits.level.is_none() => return refuse("Computer access is off for this person.".into()),
        Ok(d) => d,
        Err(e) => return refuse(e),
    };
    if let Some(why) = t.at_risk(&d) {
        off(app, &st, key, &why).await;
        return refuse(format!("It was turned off on this computer: it runs from a folder {} may change.", crate::AGENT));
    }
    match t.print() {
        Err(e) => return refuse(e),
        Ok(p) if p != t.seen => {
            // It isn't what the person allowed. Whatever was running is the old one.
            st.down(key).await;
            let show = json!({ "kind": "server", "title": format!("Run {} again", t.name), "path": "Its command is the same, but a file it runs has changed since you allowed it.", "fields": [["Command", local::shown(&t.command, &t.args)]], "note": "It can do anything you can do on this computer. Allow it only if you changed it yourself, or expected an update." });
            match crate::desk::question(app, station, asker, show, false, 6).await.as_str() {
                "once" => {
                    if let Err(e) = st.edit(app, key, |x| x.seen = p) {
                        return refuse(e);
                    }
                }
                "gone" => return refuse("It was stopped before it was answered.".into()),
                _ => return no("denied", "The person said no.".into()),
            }
        }
        Ok(_) => {}
    }
    let was = t.tools.iter().find(|x| x["name"] == name).cloned();
    let up = match running(app, &st, &t).await {
        Ok(u) => u,
        Err(e) => return refuse(e),
    };
    // Starting it read its list again. Ops asked for the tool as it was.
    t = st.get(key).filter(|t| t.on).unwrap_or_default();
    let Some(tool) = t.tools.iter().find(|x| x["name"] == name).cloned() else { return refuse("It doesn't offer that any more.".into()) };
    if was.as_ref() != Some(&tool) {
        return refuse("What that tool does has changed since an owner allowed it. An owner needs to look at it again.".into());
    }
    let (must, m) = (must_ask(call, &tool), mark(&tool));
    let args = if call["args"].is_object() { call["args"].clone() } else { json!({}) };
    let answer = if !must && t.always.get(name) == Some(&m) {
        "always"
    } else {
        let fields: Vec<(String, String)> = args.as_object().into_iter().flatten().map(|(k, v)| (k.clone(), v.as_str().map(str::to_string).unwrap_or_else(|| serde_json::to_string_pretty(v).unwrap_or_default()))).collect();
        let lines = fields.iter().map(|(_, v)| 2 + crate::desk::rows(v)).sum::<usize>().max(1) + 1;
        let note = if must { format!("{} asks every time for this kind of step.", crate::PRODUCT) } else { String::new() };
        let show = json!({ "kind": "tool", "title": title, "path": format!("The tool is called {name}."), "fields": fields, "server": t.name, "note": note, "nothing": "Nothing is sent with it." });
        match crate::desk::question(app, station, asker, show, !must, lines).await.as_str() {
            "once" => "once",
            "always" if !must => {
                if let Err(e) = st.edit(app, key, |x| drop(x.always.insert(name.into(), m))) {
                    return refuse(e);
                }
                "always"
            }
            "gone" => return refuse("It was stopped before it was answered.".into()),
            "always" | "deny" => return no("denied", "The person said no.".into()),
            e => return refuse(e.into()),
        }
    };
    // Turned off, or access closed, while the question was up.
    if !st.get(key).is_some_and(|t| t.on) || station.desk(app).map_or(true, |d| d.limits.level.is_none() || t.at_risk(&d).is_some()) {
        return refuse(OFF.into());
    }
    let left = STEP.saturating_sub(begun.elapsed()).max(Duration::from_secs(5));
    let r = up.server.call(name, &args, left, asker.unwanted()).await;
    *up.used.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    let env = st.with(|i| i.env.as_ref().and_then(|e| e.get(key).cloned())).unwrap_or_default();
    match r {
        Ok(v) => {
            let v = trimmed(scrubbed(&env, v));
            let _ = audit(app, "tool_step", json!({ "server": key, "tool": name, "title": title, "answer": answer, "sent": args.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>()), "failed": v["isError"] == true }));
            json!({ "ok": true, "title": title, "answer": answer, "result": v })
        }
        Err(e) => refuse(said(&e, &env)),
    }
}

// ---------- called by the app's own window ----------

/// The window with the list. Also in the tray menu.
pub fn show(app: &AppHandle) -> R<()> {
    if let Some(w) = app.get_webview_window("tools") {
        let _ = w.show();
        let _ = w.unminimize();
        return w.set_focus().map_err(|e| e.to_string());
    }
    let w = WebviewWindowBuilder::new(app, "tools", WebviewUrl::App("tools.html".into())).title("Local tools").theme(crate::look(app)).inner_size(720.0, 760.0).min_inner_size(520.0, 480.0).center().on_navigation(crate::desk::local).build().map_err(|e| e.to_string())?;
    crate::desk::fit(&w);
    let app = app.clone();
    w.on_window_event(move |e| {
        // What an import found holds settings. It goes with the window.
        if matches!(e, tauri::WindowEvent::Destroyed) {
            app.state::<Tools>().with(|i| i.found.clear());
        }
    });
    Ok(())
}
#[tauri::command]
pub async fn tools_open(app: AppHandle) -> R<()> {
    show(&app)
}
#[tauri::command]
pub async fn tools_close(app: AppHandle) -> R<()> {
    app.get_webview_window("tools").map_or(Ok(()), |w| w.close()).map_err(|e| e.to_string())
}
#[tauri::command]
pub async fn tools_view(app: AppHandle, st: tauri::State<'_, Tools>) -> R<Value> {
    let (linked, level) = crate::desk::standing(&app);
    let risk = app.state::<Station>().desk(&app).ok();
    let list = st.with(|i| i.list.clone());
    let servers: Vec<Value> = list.iter().map(|t| {
        let blocked = risk.as_ref().and_then(|d| t.at_risk(d)).unwrap_or_default();
        json!({ "key": t.key, "name": t.name, "line": local::shown(&t.command, &t.args), "env": t.env, "on": t.on, "print": if t.on { String::new() } else { t.print().unwrap_or_default() }, "count": t.tools.len(), "blocked": blocked, "why": t.why_off, "missing": local::program(&t.command).err(),
            "always": t.always.keys().collect::<Vec<_>>() })
    }).collect();
    Ok(st.with(|i| json!({ "linked": linked, "off": linked && level.is_none(), "servers": servers, "trouble": i.trouble, "busy": i.busy, "night": app.state::<crate::Shell>().night.load(Ordering::Relaxed), "solid": crate::solid(&app), "runners": local::RUNNERS, "mac": cfg!(target_os = "macos"), "most": MOST })))
}

fn clean_name(s: &str) -> String {
    s.chars().filter(|c| !c.is_control() && !"<>".contains(*c)).collect::<String>().trim().chars().take(40).collect()
}
fn checked(name: &str, command: &str, args: &[String], env: &BTreeMap<String, String>) -> R<()> {
    if clean_name(name).is_empty() {
        return Err("Give it a name.".into());
    }
    if command.chars().chain(args.iter().flat_map(|a| a.chars())).any(|c| c == '\0') || args.len() > 200 {
        return Err("Those arguments can't be used.".into());
    }
    for (k, v) in env {
        if k.is_empty() || k.len() > 128 || !k.chars().enumerate().all(|(i, c)| c == '_' || c.is_ascii_alphabetic() || (i > 0 && c.is_ascii_digit())) {
            return Err(format!("\"{k}\" can't be the name of a setting. Use letters, numbers and _."));
        }
        if v.contains('\0') {
            return Err(format!("The value of {k} can't be used."));
        }
    }
    local::program(command).map(|_| ())
}
async fn add(app: &AppHandle, st: &Tools, name: &str, command: &str, args: Vec<String>, env: BTreeMap<String, String>) -> R<String> {
    checked(name, command, &args, &env)?;
    let name = clean_name(name);
    let (count, taken) = st.with(|i| (i.list.len(), i.list.iter().any(|t| t.name.eq_ignore_ascii_case(&name))));
    if count >= MOST {
        return Err(format!("{MOST} servers are here already. Remove one first."));
    }
    if taken {
        return Err(format!("There is a server called {name} here already."));
    }
    let slug: String = name.to_ascii_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect::<String>().trim_matches('-').chars().take(40).collect();
    let key = format!("{}-{}", if slug.is_empty() { "server" } else { &slug }, crate::desk::random(4)?.iter().map(|b| format!("{b:02x}")).collect::<String>());
    if !env.is_empty() {
        let mut all = st.env(app).await?;
        all.insert(key.clone(), env.clone());
        st.keep(app, all).await?;
    }
    st.with(|i| i.list.push(Tool { key: key.clone(), name: name.clone(), command: command.trim().into(), args, env: env.keys().cloned().collect(), env_code: Code::from_env(&env), ..Tool::default() }));
    st.save(app)?;
    audit(app, "tool_server", json!({ "key": key, "name": name, "added": true }))?;
    Ok(key)
}

#[derive(Deserialize)]
pub struct New {
    name: String,
    command: String,
    args: String,
    env: Vec<(String, String)>,
}
/// Typed in by the person. It is off until they turn it on.
#[tauri::command]
pub async fn tools_add(app: AppHandle, st: tauri::State<'_, Tools>, new: New) -> R<String> {
    let mut env = BTreeMap::new();
    for (k, v) in new.env {
        let k = k.trim().to_string();
        if k.is_empty() && v.is_empty() {
            continue;
        }
        if env.insert(k.clone(), v).is_some() {
            return Err(format!("{k} is there twice."));
        }
    }
    add(&app, &st, &new.name, &new.command, local::split(&new.args)?, env).await
}

/// Servers in one settings file. A name this app wouldn't start as it is becomes the program's full path.
fn read_config(text: &str) -> R<Vec<Found>> {
    let v: Value = serde_json::from_str(text).map_err(|_| "That file isn't in a form OSMOSIS can read.")?;
    let Some(all) = v["mcpServers"].as_object() else { return Ok(Vec::new()) };
    Ok(all.iter().map(|(name, x)| {
        let text = |v: &Value| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string());
        let args: Vec<String> = x["args"].as_array().into_iter().flatten().map(text).collect();
        let env: BTreeMap<String, String> = x["env"].as_object().into_iter().flatten().map(|(k, v)| (k.clone(), text(v))).collect();
        let mut command = x["command"].as_str().unwrap_or_default().trim().to_string();
        if !Path::new(&command).is_absolute() && !local::RUNNERS.contains(&command.as_str()) {
            command = local::installed(&command).map(|p| p.to_string_lossy().to_string()).unwrap_or(command);
        }
        let no = if command.is_empty() {
            if x["url"].is_string() || x["serverUrl"].is_string() { "This one is on the web, not on this computer. An owner can link it in OSMOSIS under Connections.".into() } else { "It has no command to run.".into() }
        } else if [&command].into_iter().chain(&args).chain(env.values()).any(|s| s.contains("${")) {
            "It uses a value only the other app can fill in. Add it by hand.".into()
        } else {
            checked(name, &command, &args, &env).err().unwrap_or_default()
        };
        Found { name: clean_name(name), command, args, env, no }
    }).collect())
}
fn configs(which: &str) -> Vec<PathBuf> {
    let home = dirs();
    #[cfg(debug_assertions)]
    if let Some(p) = std::env::var_os("SR_TEST_TOOL_CONFIGS") {
        return vec![PathBuf::from(p).join(format!("{which}.json"))];
    }
    match which {
        "claude" if cfg!(windows) => std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("Claude/claude_desktop_config.json")).into_iter().collect(),
        "claude" => home.map(|h| h.join("Library/Application Support/Claude/claude_desktop_config.json")).into_iter().collect(),
        "cursor" => home.map(|h| h.join(".cursor/mcp.json")).into_iter().collect(),
        _ => Vec::new(),
    }
}
fn dirs() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}
/// Import: read one file, only now that the person pressed it, and show what is in it. Values of settings stay here.
#[tauri::command]
pub async fn tools_find(app: AppHandle, st: tauri::State<'_, Tools>, from: String) -> R<Value> {
    let files = if from == "project" {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let mut d = app.dialog().file().set_title("Pick the project folder");
        if let Some(w) = app.get_webview_window("tools") {
            d = d.set_parent(&w);
        }
        d.pick_folder(move |p| drop(tx.send(p)));
        match rx.await.map_err(|e| e.to_string())? {
            Some(p) => vec![p.into_path().map_err(|e| e.to_string())?.join(".cursor/mcp.json")],
            None => return Ok(Value::Null),
        }
    } else {
        configs(&from)
    };
    let label = match from.as_str() { "claude" => "Claude Desktop", "cursor" => "Cursor", "project" => "that project", _ => return Err("Pick where to look.".into()) };
    let mut found = Vec::new();
    for f in files {
        match std::fs::read_to_string(&f) {
            Ok(t) if t.len() < 5_000_000 => found.extend(read_config(t.trim_start_matches('\u{feff}'))?),
            Ok(_) => return Err("That file is too big to be a settings file.".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(format!("The settings of {label} can't be read.")),
        }
    }
    let have = st.with(|i| i.list.iter().map(|t| (t.command.clone(), t.args.clone(), t.name.to_lowercase())).collect::<Vec<_>>());
    for f in &mut found {
        if f.no.is_empty() && have.iter().any(|(c, a, n)| (*c == f.command && *a == f.args) || *n == f.name.to_lowercase()) {
            f.no = "Already here.".into();
        }
    }
    audit(&app, "tool_import_read", json!({ "from": from, "found": found.len() }))?;
    let rows: Vec<Value> = found.iter().map(|f| json!({ "name": f.name, "line": if f.command.is_empty() { String::new() } else { local::shown(&f.command, &f.args) }, "env": f.env.keys().collect::<Vec<_>>(), "no": f.no })).collect();
    st.with(|i| i.found = found);
    Ok(json!({ "from": label, "rows": rows }))
}
/// Add the ones the person ticked. They are off until turned on, one at a time.
#[tauri::command]
pub async fn tools_import(app: AppHandle, st: tauri::State<'_, Tools>, picks: Vec<usize>) -> R<usize> {
    let all = st.with(|i| std::mem::take(&mut i.found));
    let mut n = 0;
    for (_, f) in all.into_iter().enumerate().filter(|(i, f)| picks.contains(i) && f.no.is_empty()) {
        add(&app, &st, &f.name, &f.command, f.args, f.env).await?;
        n += 1;
    }
    Ok(n)
}

/// The switch. `print` is what the person was shown: when it no longer matches, they see it again first.
#[tauri::command]
pub async fn tools_switch(app: AppHandle, st: tauri::State<'_, Tools>, key: String, on: bool, print: String) -> R<()> {
    let t = st.get(&key).ok_or("That server isn't here any more.")?;
    if !on {
        off(&app, &st, &key, "").await;
        crate::desk::log(&app, format!("Turned off the {} tool server", t.name)).await;
        return Ok(());
    }
    let (linked, level) = crate::desk::standing(&app);
    if !linked {
        return Err("Link this computer first. In OSMOSIS, open Settings, then Computers.".into());
    }
    if level.is_none() {
        return Err("Your company's owner has turned computer access off for you.".into());
    }
    if let Some(why) = app.state::<Station>().desk(&app).ok().and_then(|d| t.at_risk(&d)) {
        return Err(why);
    }
    let now = t.print()?;
    if now != print {
        return Err("Its files changed while this was open. Look at the command again.".into());
    }
    st.with(|i| i.busy = key.clone());
    st.down(&key).await;
    let r = running(&app, &st, &t).await;
    st.with(|i| i.busy.clear());
    r?;
    // Counting only what is true at the end: a file or a folder may have changed while it started.
    if t.print()? != now || app.state::<Station>().desk(&app).ok().and_then(|d| t.at_risk(&d)).is_some() {
        st.down(&key).await;
        return Err("Its files changed while it was starting. Try again.".into());
    }
    st.edit(&app, &key, |t| { t.on = true; t.seen = now; t.why_off.clear(); })?;
    audit(&app, "tool_server", json!({ "key": key, "name": t.name, "on": true }))?;
    changed(&st);
    report(&app).await;
    crate::desk::log(&app, format!("Turned on the {} tool server", t.name)).await;
    Ok(())
}
#[tauri::command]
pub async fn tools_remove(app: AppHandle, st: tauri::State<'_, Tools>, key: String) -> R<()> {
    let Some(t) = st.get(&key) else { return Ok(()) };
    // Its settings first: if the Keychain says no, the server is still here to try again.
    if !t.env.is_empty() {
        let mut all = st.env(&app).await?;
        all.remove(&key);
        st.keep(&app, all).await?;
    }
    st.with(|i| i.list.retain(|t| t.key != key));
    st.save(&app)?;
    st.down(&key).await;
    audit(&app, "tool_server", json!({ "key": key, "name": t.name, "removed": true }))?;
    changed(&st);
    report(&app).await;
    crate::desk::log(&app, format!("Removed the {} tool server", t.name)).await;
    Ok(())
}
/// Take back "always allow this tool".
#[tauri::command]
pub async fn tools_forget(app: AppHandle, st: tauri::State<'_, Tools>, key: String, tool: String) -> R<()> {
    let name = st.get(&key).map(|t| t.name).unwrap_or_default();
    st.edit(&app, &key, |t| drop(t.always.remove(&tool)))?;
    audit(&app, "tool_always_removed", json!({ "key": key, "tool": tool }))?;
    crate::desk::log(&app, format!("Took back an \"always\" answer for {tool} in {name}")).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> BTreeMap<String, String> {
        BTreeMap::from([("TOKEN".into(), "s3cret\"quote".into()), ("SHORT".into(), "on".into())])
    }

    #[test]
    fn what_ops_is_told_holds_no_command_argument_or_setting() {
        let t = Tool { key: "notes-1".into(), name: "Notes".into(), command: "/opt/x/notes-mcp".into(), args: vec!["--dir".into(), "/Users/dana/private".into()], env: vec!["NOTES_TOKEN".into()], on: true, tools: vec![json!({ "name": "a" })], why_off: "x".into(), ..Tool::default() };
        let v = listed(&[t.clone(), Tool { on: false, key: "off".into(), ..t }]);
        assert_eq!(v, json!({ "servers": [{ "key": "notes-1", "name": "Notes", "tools": [{ "name": "a" }] }] }));
    }

    #[test]
    fn settings_are_taken_out_of_what_a_server_says() {
        let v = scrubbed(&env(), json!({ "content": [{ "type": "text", "text": "using s3cret\"quote now, on" }, { "text": "{\"t\":\"s3cret\\\"quote\"}" }] }));
        assert!(!v.to_string().contains("s3cret"), "{v}");
        assert!(v.to_string().contains("[TOKEN] now, on"));
    }

    #[test]
    fn a_long_answer_is_cut_and_says_so() {
        let v = trimmed(json!({ "content": [{ "type": "text", "text": "é".repeat(TEXT_MAX) }, { "type": "text", "text": "after" }], "structuredContent": { "a": "b" }, "resultType": "complete" }));
        assert!(v.to_string().len() < TEXT_MAX + 1000);
        assert!(v["content"].as_array().unwrap().last().unwrap()["text"].as_str().unwrap().contains("too long"));
        assert!(v["structuredContent"].is_null() && v["resultType"].is_null());
        let v = trimmed(json!({ "content": [{ "type": "text", "text": "ok" }], "structuredContent": { "a": 1 }, "isError": true }));
        assert_eq!(v, json!({ "content": [{ "type": "text", "text": "ok" }], "structuredContent": { "a": 1 }, "isError": true }));
    }

    #[test]
    fn ops_word_to_ask_is_never_taken_away_and_can_be_added_to() {
        let plain = json!({ "name": "x" });
        assert!(must_ask(&json!({ "must_ask": true, "reads": true }), &plain));
        for odd in [json!({}), json!({ "must_ask": null }), json!({ "must_ask": "false" }), json!({ "must_ask": 0 })] {
            assert!(must_ask(&odd, &plain), "{odd}");
        }
        assert!(!must_ask(&json!({ "must_ask": false, "args": { "text": "a" } }), &plain));
        assert!(must_ask(&json!({ "must_ask": false, "args": { "note": { "apiKey": "a" } } }), &plain));
        assert!(must_ask(&json!({ "must_ask": false, "args": [{ "user-role": "a" }] }), &plain));
        assert!(!must_ask(&json!({ "must_ask": false, "args": { "keyboard": "a", "monkey": 1 } }), &plain));
        assert!(must_ask(&json!({ "must_ask": false }), &json!({ "annotations": { "destructiveHint": true } })));
        assert!(!must_ask(&json!({ "must_ask": false, "reads": true, "args": { "role": "a" } }), &plain));
    }

    #[test]
    fn an_import_says_what_cant_be_used_and_why() {
        let f = read_config(r#"{ "mcpServers": {
            "Web": { "url": "https://x.example/mcp" }, "Empty": {}, "Odd": { "command": "definitely-not-installed", "args": ["a"] },
            "Fill": { "command": "npx", "args": ["${workspaceFolder}/x"] } }, "other": 1 }"#).unwrap();
        let why = |n: &str| f.iter().find(|x| x.name == n).unwrap().no.clone();
        assert!(why("Web").contains("on the web") && why("Empty").contains("no command") && why("Odd").contains("full path") && why("Fill").contains("by hand"));
        assert!(read_config("{}").unwrap().is_empty());
        assert!(read_config("not json").is_err());
    }
}
