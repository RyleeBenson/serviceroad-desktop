//! Computer access: Ops working on this computer, as far as the person here and the company's owner both allow.
//!
//! The AI runs on the Ops server. It hands out one step at a time; this module asks for the next step, checks it with
//! `sr_agent::desk` (which has the last word on what may be opened), asks the person when it has to, does it, and says
//! what happened. Nothing listens on this computer: the app always calls out.
//!
//! Who may call what (capabilities/): the Ops page in the main window can link, open the window, see a summary, and read
//! for setup what the person opened. It can't grant anything or answer a question. That is only possible in the app's own
//! two windows, `computer` (what is opened) and `ask` (allow or deny), which load a page from inside the app.
//!
//! Every step goes in the hash-chained audit file on this computer as well as in the company's log on the server.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sr_agent::desk::{self, Always, Call, Desk, Kind, Level, Limits, Plan, Rules, Verdict};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_dialog::DialogExt;

use crate::computer::audit;

/// The sign-in this computer has with one workspace.
#[derive(Clone, Serialize, Deserialize)]
struct Link {
    base: String,
    id: String,
    name: String,
    key: String,
}

/// Kept in the app's data folder, readable by this person only. "Run without asking" is never kept: it ends with the app.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    link: Option<Link>,
    rules: Rules,
    /// The first screen has been answered once.
    chosen: bool,
}

struct Waiting {
    id: String,
    /// What the ask window shows.
    show: Value,
    may_always: bool,
    answer: tokio::sync::oneshot::Sender<String>,
}

#[derive(Default)]
struct Inner {
    saved: Saved,
    skip: bool,
    limits: Limits,
    /// What went wrong talking to Ops, in words, for the window.
    trouble: String,
    /// The key made for a link the server hasn't confirmed.
    fresh: Option<(String, String)>,
    waiting: Option<Waiting>,
    /// Someone is waiting for the window to close (the Ops page's desk_open).
    closed: Vec<tokio::sync::oneshot::Sender<bool>>,
    now: String,
}

#[derive(Default, Clone)]
pub struct Station {
    inner: Arc<Mutex<Inner>>,
    /// Goes up with every link and unlink, so an older loop ends itself.
    turn: Arc<std::sync::atomic::AtomicUsize>,
}

type R<T> = Result<T, String>;
const AGAIN: &str = "Something went wrong in the app. Try again.";

impl Station {
    fn with<T>(&self, f: impl FnOnce(&mut Inner) -> T) -> R<T> {
        Ok(f(&mut *self.inner.lock().map_err(|_| AGAIN.to_string())?))
    }
    pub fn desk(&self, app: &AppHandle) -> R<Desk> {
        let data = app.path().app_data_dir().map_err(|e| e.to_string())?;
        let config = app.path().app_config_dir().map_err(|e| e.to_string())?;
        self.with(|i| {
            let mut rules = i.saved.rules.clone();
            rules.skip = i.skip;
            // The app's own folders hold this computer's key: shut, whatever was opened.
            rules.never.extend([data.clone(), config]);
            Desk { rules, limits: i.limits.clone(), kept: data.join("earlier-versions"), scratch: data.join("scratch") }
        })
    }
    fn save(&self, app: &AppHandle) -> R<()> {
        let text = self.with(|i| serde_json::to_string_pretty(&i.saved))?.map_err(|e| e.to_string())?;
        write_private(&file(app)?, &text)
    }
}
/// Written whole or not at all, and readable by this person only.
pub fn write_private(f: &std::path::Path, text: &str) -> R<()> {
    let dir = f.parent().ok_or(AGAIN)?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let tmp = f.with_extension("json.new");
    let _ = std::fs::remove_file(&tmp);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    use std::io::Write;
    o.open(&tmp).and_then(|mut h| h.write_all(text.as_bytes()).and_then(|_| h.sync_all())).and_then(|_| std::fs::rename(&tmp, f)).map_err(|e| format!("What you picked can't be saved on this computer: {e}"))
}

fn file(app: &AppHandle) -> R<PathBuf> {
    Ok(app.path().app_data_dir().map_err(|e| e.to_string())?.join("computer.json"))
}
pub fn random(n: usize) -> R<Vec<u8>> {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).map_err(|e| format!("This computer can't make a key: {e}"))?;
    Ok(b)
}
fn computer_name() -> String {
    #[cfg(target_os = "macos")]
    let n = std::process::Command::new("/usr/sbin/scutil").args(["--get", "ComputerName"]).output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    #[cfg(not(target_os = "macos"))]
    let n = std::env::var("COMPUTERNAME").ok();
    n.filter(|n| !n.is_empty()).unwrap_or_else(|| "This computer".into())
}

/// Read what was picked before, and carry on where the last run stopped.
pub fn start(app: &AppHandle) {
    let st = Station::default();
    if let Some(s) = file(app).ok().and_then(|f| std::fs::read_to_string(f).ok()) {
        match serde_json::from_str::<Saved>(&s) {
            Ok(v) => drop(st.with(|i| i.saved = v)),
            // Unreadable means nothing is open: never guess at a grant.
            Err(e) => eprintln!("computer.json can't be read, so nothing is open: {e}"),
        }
    }
    app.manage(st.clone());
    // Local tools first: the loop below tells Ops about them.
    crate::local_tools::start(app);
    let app2 = app.clone();
    tauri::async_runtime::spawn(async move { crate::local_tools::recheck(&app2).await });
    if st.with(|i| i.saved.link.is_some()).unwrap_or(false) {
        work(app, &st);
    }
}

// ---------- called by the Ops page ----------

#[derive(Serialize)]
pub struct Summary {
    linked: bool,
    id: String,
    name: String,
    os: &'static str,
    chosen: bool,
    open: bool,
    whole: bool,
    folders: usize,
    limits: Limits,
    trouble: String,
}

const OS: &str = if cfg!(windows) { "windows" } else { "mac" };

fn origin(w: &tauri::WebviewWindow) -> R<String> {
    let u = w.url().map_err(|e| e.to_string())?;
    if !crate::is_ops(&u) {
        return Err("Open your workspace first.".into());
    }
    Ok(u.origin().ascii_serialization())
}

/// Is this computer linked to the workspace on screen, and is anything open?
#[tauri::command]
pub fn desk_state(window: tauri::WebviewWindow, st: tauri::State<'_, Station>) -> R<Summary> {
    let base = origin(&window)?;
    st.with(|i| {
        let l = i.saved.link.as_ref().filter(|l| l.base == base);
        let r = &i.saved.rules;
        Summary {
            linked: l.is_some(),
            id: l.map(|l| l.id.clone()).unwrap_or_default(),
            name: l.map(|l| l.name.clone()).unwrap_or_else(computer_name),
            os: OS,
            chosen: i.saved.chosen,
            open: !r.folders.is_empty() || (r.whole.is_some() && i.limits.whole),
            whole: r.whole.is_some() && i.limits.whole,
            folders: r.folders.len(),
            limits: i.limits.clone(),
            trouble: i.trouble.clone(),
        }
    })
}

/// Make a key for this computer. The page gets only its fingerprint, to hand to Ops.
#[tauri::command]
pub fn desk_link(window: tauri::WebviewWindow, st: tauri::State<'_, Station>) -> R<Value> {
    use base64::Engine;
    let base = origin(&window)?;
    let key = format!("srk_{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random(32)?));
    let hash = Sha256::digest(key.as_bytes()).iter().map(|b| format!("{b:02x}")).collect::<String>();
    st.with(|i| i.fresh = Some((base, key)))?;
    Ok(json!({ "name": computer_name(), "os": OS, "version": env!("CARGO_PKG_VERSION"), "key_hash": hash }))
}

/// Ops took the fingerprint: ask Ops itself, with the key, before believing it.
#[tauri::command]
pub async fn desk_linked(app: AppHandle, window: tauri::WebviewWindow, st: tauri::State<'_, Station>) -> R<()> {
    let base = origin(&window)?;
    let (b, key) = st.with(|i| i.fresh.take())?.ok_or("Start linking again.")?;
    if b != base {
        return Err("Start linking again.".into());
    }
    let r = web()?.get(format!("{base}/api/computer/me")).bearer_auth(&key).send().await.map_err(|e| offline(&e))?;
    if !r.status().is_success() {
        return Err("OSMOSIS did not accept this computer. Start linking again.".into());
    }
    let v: Value = r.json().await.map_err(|e| offline(&e))?;
    let limits: Limits = serde_json::from_value(v["limits"].clone()).map_err(|_| AGAIN)?;
    let (id, name) = (v["id"].as_str().unwrap_or_default().to_string(), v["name"].as_str().unwrap_or_default().to_string());
    // Another workspace gets a clean start: what was opened for one company is never open for the next.
    let old = st.with(|i| {
        let old = i.saved.link.replace(Link { base, id, name: name.clone(), key });
        i.saved.rules = Rules::default();
        i.saved.chosen = false;
        i.skip = false;
        i.limits = limits;
        i.trouble.clear();
        old
    })?;
    if let Some(l) = old {
        let _ = web()?.delete(format!("{}/api/computer/me", l.base)).bearer_auth(&l.key).send().await;
    }
    st.save(&app)?;
    audit(&app, "computer_linked", json!({ "as": name }))?;
    crate::local_tools::all_off(&app);
    work(&app, &st);
    Ok(())
}

/// Show the app's own window, and come back when the person is done with it. True when something is open.
#[tauri::command]
pub async fn desk_open(app: AppHandle, st: tauri::State<'_, Station>) -> R<bool> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    st.with(|i| i.closed.push(tx))?;
    show(&app)?;
    rx.await.map_err(|_| AGAIN.to_string())
}

/// Setup: names and sizes of what can be read in everything the person opened.
#[tauri::command]
pub async fn desk_scan(app: AppHandle, st: tauri::State<'_, Station>) -> R<desk::Scan> {
    let d = st.desk(&app)?;
    let s = tauri::async_runtime::spawn_blocking(move || d.scan(20_000, Duration::from_secs(60), &AtomicBool::new(false))).await.map_err(|_| AGAIN.to_string())?;
    audit(&app, "setup_scan", json!({ "files": s.files.len(), "folders": s.folders, "seen": s.seen }))?;
    note(&app, &st, format!("Searched for company files to set up from: {} found in {} folders", s.files.len(), s.folders)).await;
    Ok(s)
}

/// Setup: one file the person left ticked, as base64 (see computer.rs for why).
#[tauri::command]
pub async fn desk_read(app: AppHandle, st: tauri::State<'_, Station>, path: String) -> R<String> {
    use base64::Engine;
    let (d, p) = (st.desk(&app)?, path.clone());
    let got = tauri::async_runtime::spawn_blocking(move || d.bytes(&p)).await.map_err(|_| AGAIN.to_string())?;
    match got {
        Ok(b) => {
            audit(&app, "file_read", json!({ "file": b.rel, "bytes": b.bytes.len(), "sha256": b.sha256, "for": "setup" }))?;
            note(&app, &st, format!("Read {} for setup", b.rel)).await;
            Ok(base64::engine::general_purpose::STANDARD.encode(&b.bytes))
        }
        Err(e) => {
            audit(&app, "file_refused", json!({ "file": path, "why": e.to_string() }))?;
            Err(e.to_string())
        }
    }
}

/// Finder or File Explorer, at a file Ask made. It opens nothing itself, and only for what is open to Ask.
#[tauri::command]
pub async fn desk_show(app: AppHandle, st: tauri::State<'_, Station>, path: String) -> R<()> {
    use tauri_plugin_opener::OpenerExt;
    let p = st.desk(&app)?.shown(&path).map_err(|e| e.to_string())?;
    app.opener().reveal_item_in_dir(p).map_err(|e| e.to_string())
}

// ---------- called by the app's own windows ----------

#[tauri::command]
pub fn desk_view(app: AppHandle, st: tauri::State<'_, Station>) -> R<Value> {
    let night = app.state::<crate::Shell>().night.load(Ordering::Relaxed);
    let solid = crate::solid(&app);
    st.with(|i| {
        let r = &i.saved.rules;
        json!({
            "linked": i.saved.link.is_some(), "name": i.saved.link.as_ref().map(|l| l.name.clone()).unwrap_or_else(computer_name),
            "chosen": i.saved.chosen, "limits": i.limits, "skip": i.skip, "trouble": i.trouble, "now": i.now, "night": night, "solid": solid, "mac": cfg!(target_os = "macos"), "sandboxed": sr_agent::command::SANDBOXED,
            "folders": r.folders.iter().map(|f| json!({ "path": f.root, "name": desk::short(&f.root), "level": f.level })).collect::<Vec<_>>(),
            "whole": r.whole,
            "always": r.always.iter().map(|a| json!({ "in": desk::short(&a.root), "kind": a.kind, "command": a.command })).collect::<Vec<_>>(),
        })
    })
}

/// The system folder chooser. Picking gives nothing by itself; Open it up does.
#[tauri::command]
pub async fn desk_pick(app: AppHandle) -> R<Vec<Value>> {
    #[cfg(debug_assertions)]
    if let Some(p) = std::env::var_os("SR_TEST_PICK_FOLDER").filter(|v| !v.is_empty()) {
        return folder(&PathBuf::from(p)).map(|v| vec![v]);
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut d = app.dialog().file().set_title(format!("Pick the folders {} may open", crate::AGENT));
    if let Some(w) = app.get_webview_window("computer") {
        d = d.set_parent(&w);
    }
    d.pick_folders(move |p| drop(tx.send(p)));
    let got = rx.await.map_err(|_| AGAIN.to_string())?.unwrap_or_default();
    got.into_iter().map(|p| folder(&p.into_path().map_err(|e| e.to_string())?)).collect()
}
fn folder(p: &std::path::Path) -> R<Value> {
    // The same check the core makes: a real folder, not one of the system's.
    let root = sr_agent::scan::grant(p).map_err(|e| e.to_string())?.folders.remove(0).root;
    Ok(json!({ "path": root, "name": desk::short(&root) }))
}

#[derive(Deserialize)]
pub struct Picked {
    folders: Vec<desk::FolderGrant>,
    whole: Option<Level>,
    skip: bool,
}

/// "Open it up" (or Save): what the person picked on the app's own screen.
#[tauri::command]
pub async fn desk_save(app: AppHandle, st: tauri::State<'_, Station>, picked: Picked) -> R<()> {
    let most = st.with(|i| i.limits.clone())?;
    let Some(max) = most.level else { return Err("An owner has turned computer access off for you.".into()) };
    if picked.whole.is_some() && !most.whole {
        return Err("Only folders you pick can be opened. An owner can allow the whole computer.".into());
    }
    if picked.skip && !most.may_skip {
        return Err("An owner has to allow running without asking.".into());
    }
    let mut folders: Vec<desk::FolderGrant> = Vec::new();
    for f in picked.folders {
        let root = sr_agent::scan::grant(&f.root).map_err(|e| format!("{}: {e}", desk::short(&f.root)))?.folders.remove(0).root;
        if !folders.iter().any(|x| x.root == root) {
            folders.push(desk::FolderGrant { root, level: f.level.min(max) });
        }
    }
    let whole = picked.whole.map(|l| l.min(max));
    let (was_skip, said) = st.with(|i| {
        let was = i.skip;
        i.skip = picked.skip;
        i.saved.chosen = true;
        // "Always" answers go with the folder they were given for.
        i.saved.rules.always.retain(|a| whole.is_some() || folders.iter().any(|f| a.root.starts_with(&f.root)));
        i.saved.rules.folders = folders.clone();
        i.saved.rules.whole = whole;
        i.saved.rules.skip = false;
        let mut what: Vec<String> = folders.iter().map(|f| format!("{} ({})", desk::short(&f.root), f.level.name())).collect();
        if let Some(l) = whole {
            what.insert(0, format!("the whole computer ({})", l.name()));
        }
        (was, if what.is_empty() { "Closed everything on this computer".to_string() } else { format!("Opened {}", what.join(", ")) })
    })?;
    st.save(&app)?;
    audit(&app, "access_set", json!({ "folders": folders, "whole": whole, "skip": picked.skip }))?;
    note(&app, &st, said).await;
    if was_skip != picked.skip {
        note(&app, &st, if picked.skip { "Turned on running without asking, until the app closes" } else { "Turned off running without asking" }.into()).await;
    }
    crate::local_tools::recheck(&app).await;
    if let Some(w) = app.get_webview_window("computer") {
        let _ = w.close();
    }
    Ok(())
}

/// "Not now", or Close.
#[tauri::command]
pub async fn desk_close(app: AppHandle) -> R<()> {
    app.get_webview_window("computer").map_or(Ok(()), |w| w.close()).map_err(|e| e.to_string())
}

/// Take back one "always" answer.
#[tauri::command]
pub async fn desk_forget(app: AppHandle, st: tauri::State<'_, Station>, index: usize) -> R<()> {
    let gone = st.with(|i| (index < i.saved.rules.always.len()).then(|| i.saved.rules.always.remove(index)))?;
    if let Some(a) = gone {
        st.save(&app)?;
        audit(&app, "always_removed", json!({ "in": a.root, "kind": a.kind, "command": a.command }))?;
        note(&app, &st, format!("Took back an \"always\" answer in {}", desk::short(&a.root))).await;
    }
    Ok(())
}

#[tauri::command]
pub async fn desk_unlink(app: AppHandle, st: tauri::State<'_, Station>) -> R<()> {
    let link = st.with(|i| i.saved.link.take())?;
    if let Some(l) = link {
        let _ = web()?.delete(format!("{}/api/computer/me", l.base)).bearer_auth(&l.key).send().await;
    }
    forget(&app, &st)?;
    if let Some(w) = app.get_webview_window("computer") {
        let _ = w.close();
    }
    Ok(())
}
/// Nothing is linked and nothing is open.
fn forget(app: &AppHandle, st: &Station) -> R<()> {
    st.turn.fetch_add(1, Ordering::SeqCst);
    st.with(|i| {
        i.saved = Saved::default();
        i.skip = false;
        i.limits = Limits::default();
    })?;
    settle(app, st, None, "gone");
    crate::local_tools::all_off(app);
    st.save(app)?;
    audit(app, "computer_unlinked", json!({}))
}

/// The question on screen, for the `ask` window.
#[tauri::command]
pub fn desk_question(app: AppHandle, st: tauri::State<'_, Station>) -> R<Option<Value>> {
    let night = app.state::<crate::Shell>().night.load(Ordering::Relaxed);
    let solid = crate::solid(&app);
    st.with(|i| {
        i.waiting.as_ref().map(|w| {
            let mut v = w.show.clone();
            v["id"] = w.id.clone().into();
            v["may_always"] = w.may_always.into();
            v["night"] = night.into();
            v["solid"] = solid.into();
            v
        })
    })
}
/// What the ask window shows for a step on a file, or a command.
fn shown(p: &Plan) -> Value {
    json!({ "kind": p.kind, "title": p.title, "path": desk::short(&p.path), "to": p.to.as_ref().map(|p| desk::short(p)), "detail": p.detail,
        "in": desk::short(&p.place), "folder": p.place.file_name().map(|n| n.to_string_lossy().to_string()), "replaces": p.sha256.is_some(), "sandboxed": sr_agent::command::SANDBOXED })
}
#[tauri::command]
pub fn desk_answer(app: AppHandle, st: tauri::State<'_, Station>, id: String, answer: String) -> R<()> {
    if !matches!(answer.as_str(), "once" | "always" | "deny") {
        return Err(AGAIN.into());
    }
    settle(&app, &st, Some(&id), &answer);
    Ok(())
}
/// Answer the question that is open (only `id`, when given) and put its window away.
fn settle(app: &AppHandle, st: &Station, id: Option<&str>, answer: &str) {
    let w = st.with(|i| if i.waiting.as_ref().is_some_and(|w| id.is_none_or(|x| x == w.id)) { i.waiting.take() } else { None }).ok().flatten();
    if let Some(w) = w {
        let _ = w.answer.send(answer.into());
        if let Some(win) = app.get_webview_window("ask") {
            let _ = win.destroy();
        }
    }
}

// ---------- the windows ----------

/// The window where the person says what may be opened. Also in the tray menu.
pub fn show(app: &AppHandle) -> R<()> {
    if let Some(w) = app.get_webview_window("computer") {
        let _ = w.show();
        let _ = w.unminimize();
        return w.set_focus().map_err(|e| e.to_string());
    }
    let w = WebviewWindowBuilder::new(app, "computer", WebviewUrl::App("computer.html".into()))
        .title("Computer access")
        .theme(crate::look(app))
        .inner_size(760.0, 860.0)
        .min_inner_size(560.0, 520.0)
        .center()
        .on_navigation(local)
        .build()
        .map_err(|e| e.to_string())?;
    fit(&w);
    let app = app.clone();
    w.on_window_event(move |e| {
        if matches!(e, tauri::WindowEvent::Destroyed) {
            let st = app.state::<Station>();
            let (who, open) = st.with(|i| (std::mem::take(&mut i.closed), !i.saved.rules.folders.is_empty() || i.saved.rules.whole.is_some())).unwrap_or_default();
            for tx in who {
                let _ = tx.send(open);
            }
        }
    });
    Ok(())
}
/// These windows only ever show the page that came with the app.
pub fn local(u: &url::Url) -> bool {
    u.scheme() == "tauri" || u.host_str() == Some("tauri.localhost")
}
pub fn fit(w: &tauri::WebviewWindow) {
    if let Ok(Some(m)) = w.current_monitor() {
        let h = m.work_area().size.to_logical::<f64>(m.scale_factor()).height;
        if let Ok(s) = w.inner_size().map(|s| s.to_logical::<f64>(w.scale_factor().unwrap_or(1.0))) {
            if s.height > h - 60.0 {
                let _ = w.set_size(tauri::LogicalSize::new(s.width, h - 60.0));
                let _ = w.center();
            }
        }
    }
}
/// Rows the text takes in the ask window. Counted short of the 62 characters that fit, because lines break at words.
pub fn rows(detail: &str) -> usize {
    detail.lines().map(|l| 1 + l.chars().count() / 52).sum()
}
fn show_ask(app: &AppHandle, lines: usize) -> R<()> {
    // As tall as what it shows: one command is not a page.
    let tall = (270.0 + 20.0 * lines as f64).clamp(270.0, 560.0);
    if let Some(w) = app.get_webview_window("ask") {
        let _ = w.destroy();
    }
    let w = WebviewWindowBuilder::new(app, "ask", WebviewUrl::App("ask.html".into())).title(format!("{} is asking", crate::AGENT)).theme(crate::look(app)).inner_size(560.0, tall).min_inner_size(460.0, 260.0).center().always_on_top(true).on_navigation(local).build().map_err(|e| e.to_string())?;
    fit(&w);
    let _ = w.request_user_attention(Some(tauri::UserAttentionType::Informational));
    // Closing the window without an answer is a no.
    let app = app.clone();
    w.on_window_event(move |e| {
        if matches!(e, tauri::WindowEvent::CloseRequested { .. }) {
            settle(&app, &app.state::<Station>(), None, "deny");
        }
    });
    Ok(())
}

// ---------- talking to Ops ----------

fn web() -> R<reqwest::Client> {
    // The same crypto the updater picks. Err only means it is already set.
    let _ = rustls::crypto::ring::default_provider().install_default();
    // No redirects: the key only ever goes to the address it was made for.
    reqwest::Client::builder().timeout(Duration::from_secs(90)).connect_timeout(Duration::from_secs(15)).redirect(reqwest::redirect::Policy::none()).user_agent(concat!("ServiceRoadDesktop/", env!("CARGO_PKG_VERSION"))).build().map_err(|e| e.to_string())
}
fn offline(e: &reqwest::Error) -> String {
    eprintln!("Ops can't be reached: {e}");
    "OSMOSIS can't be reached. Check this computer's internet connection.".into()
}
/// Tell the company's log about something done in the app itself. The local audit already has it.
async fn note(_app: &AppHandle, st: &Station, what: String) {
    let Ok(Some(l)) = st.with(|i| i.saved.link.clone()) else { return };
    let Ok(w) = web() else { return };
    if let Err(e) = w.post(format!("{}/api/computer/log", l.base)).bearer_auth(&l.key).json(&json!({ "what": what })).send().await {
        eprintln!("The company log missed a line: {e}");
    }
}

pub async fn log(app: &AppHandle, what: String) {
    note(app, &app.state::<Station>().inner().clone(), what).await;
}
/// Linked to a workspace, and the most its owner lets this person open.
pub fn standing(app: &AppHandle) -> (bool, Option<Level>) {
    app.state::<Station>().with(|i| (i.saved.link.is_some(), i.limits.level)).unwrap_or_default()
}
/// Send something to Ops as this computer. None when it isn't linked.
pub async fn post(app: &AppHandle, path: &str, body: &Value) -> Option<R<u16>> {
    let l = app.state::<Station>().with(|i| i.saved.link.clone()).ok().flatten()?;
    let w = match web() {
        Ok(w) => w,
        Err(e) => return Some(Err(e)),
    };
    Some(w.post(format!("{}{path}", l.base)).bearer_auth(&l.key).json(body).send().await.map(|r| r.status().as_u16()).map_err(|e| offline(&e)))
}

/// Who is waiting for an answer, to know when they stop.
pub struct Asker<'a> {
    web: &'a reqwest::Client,
    link: &'a Link,
    at: &'a str,
    id: &'a str,
}
impl Asker<'_> {
    /// Comes back when Ops no longer waits for this step.
    pub async fn unwanted(&self) {
        loop {
            tokio::time::sleep(Duration::from_secs(4)).await;
            if !wanted(self.web, self.link, self.at).await {
                return;
            }
        }
    }
}
/// Put a question to the person: "once", "always", "deny", or "gone" when Ops stopped waiting.
pub async fn question(app: &AppHandle, st: &Station, a: &Asker<'_>, show: Value, may_always: bool, lines: usize) -> String {
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    if st.with(|i| i.waiting = Some(Waiting { id: a.id.into(), show, may_always, answer: tx })).is_err() || show_ask(app, lines).is_err() {
        return "The question could not be shown.".into();
    }
    tokio::select! {
        r = &mut rx => r.unwrap_or_else(|_| "gone".into()),
        _ = a.unwanted() => { settle(app, st, Some(a.id), "gone"); "gone".into() }
    }
}

fn work(app: &AppHandle, st: &Station) {
    let me = st.turn.fetch_add(1, Ordering::SeqCst) + 1;
    let (app, st) = (app.clone(), st.clone());
    tauri::async_runtime::spawn(async move {
        let Ok(web) = web() else { return };
        let mut pause = 2;
        while st.turn.load(Ordering::SeqCst) == me {
            let Ok(Some(l)) = st.with(|i| i.saved.link.clone()) else { return };
            let r = web.post(format!("{}/api/computer/next?wait=20", l.base)).bearer_auth(&l.key).send().await;
            let v: Value = match r {
                // Taken off by the owner, or no longer with the company: everything shuts.
                Ok(r) if r.status().as_u16() == 401 => {
                    if st.turn.load(Ordering::SeqCst) == me {
                        let _ = forget(&app, &st);
                    }
                    return;
                }
                Ok(r) if r.status().is_success() => match r.json().await {
                    Ok(v) => v,
                    Err(e) => {
                        eprintln!("Ops sent something unreadable: {e}");
                        wait(&mut pause).await;
                        continue;
                    }
                },
                Ok(r) => {
                    let _ = st.with(|i| i.trouble = format!("OSMOSIS answered with an error ({}). Trying again.", r.status().as_u16()));
                    wait(&mut pause).await;
                    continue;
                }
                Err(e) => {
                    let t = offline(&e);
                    let _ = st.with(|i| i.trouble = t);
                    wait(&mut pause).await;
                    continue;
                }
            };
            pause = 2;
            if st.turn.load(Ordering::SeqCst) != me {
                return;
            }
            // No readable limits means no access.
            let limits: Limits = serde_json::from_value(v["limits"].clone()).unwrap_or_default();
            let moved = st.with(|i| {
                i.trouble.clear();
                if !limits.may_skip {
                    i.skip = false;
                }
                let moved = i.limits != limits;
                i.limits = limits;
                moved
            }).unwrap_or(false);
            if moved {
                // The owner's change can shut local tools, or open a folder one of them runs from.
                crate::local_tools::limits_changed(&app);
                crate::local_tools::recheck(&app).await;
            }
            crate::local_tools::tick(&app);
            if let Some(id) = v["id"].as_str() {
                step(&app, &st, &web, &l, id, &v["call"]).await;
            }
        }
    });
}
async fn wait(s: &mut u64) {
    tokio::time::sleep(Duration::from_secs(*s)).await;
    *s = (*s * 2).min(60);
}

/// What is open, in words the AI can use.
fn places(d: &Desk) -> Value {
    let whole = d.rules.whole.filter(|_| d.limits.whole);
    let most = d.limits.level;
    let mut open: Vec<Value> = whole.zip(most).map(|(l, m)| json!({ "folder": "The whole computer: every folder and drive the person has, wherever it is", "access": l.min(m).name() })).into_iter().collect();
    // With the whole computer open, a folder listed after it is one the person set differently.
    open.extend(d.rules.folders.iter().map(|f| json!({ "folder": desk::short(&f.root), "access": most.map(|m| f.level.min(m).name()) })));
    json!({
        "computer": computer_name(), "system": if cfg!(windows) { "Windows" } else { "Mac" }, "home": "~",
        "open": open,
        "usual_places": if whole.is_some() { json!(["~/Desktop", "~/Documents", "~/Downloads"]) } else { json!([]) },
        "shut": if whole.is_some() { "Password and key files, and system folders. Nothing else." } else { "Password and key files, system folders, and everything not listed here." },
        "note": if whole.is_none() && d.rules.folders.is_empty() { "Nothing is open yet. The person picks folders in the OSMOSIS app: menu bar or tray icon, Computer access." } else { "" },
    })
}

async fn step(app: &AppHandle, st: &Station, web: &reqwest::Client, l: &Link, id: &str, call: &Value) {
    let at = format!("{}/api/computer/calls/{id}", l.base);
    let body = match st.desk(app) {
        Err(e) => json!({ "ok": false, "answer": "refused", "title": call["tool"], "error": e }),
        Ok(d) if call["tool"] == "places" => json!({ "ok": true, "answer": "looked", "title": "Checked what is open", "result": places(&d) }),
        Ok(_) if call["tool"] == "mcp" => crate::local_tools::act(app, st, &Asker { web, link: l, at: &at, id }, call).await,
        Ok(d) => match serde_json::from_value::<Call>(call.clone()) {
            Err(e) => json!({ "ok": false, "answer": "refused", "title": call["tool"], "error": format!("That step can't be read: {e}") }),
            Ok(c) => act(app, st, web, l, &at, id, d, c).await,
        },
    };
    let _ = st.with(|i| i.now.clear());
    // The work is done by now, so losing the answer would make the AI do it twice: keep trying for a while.
    for s in [0, 2, 5, 15, 30] {
        tokio::time::sleep(Duration::from_secs(s)).await;
        match web.post(&at).bearer_auth(&l.key).json(&body).send().await {
            Ok(r) if r.status().is_success() || r.status().is_client_error() => return,
            Ok(r) => eprintln!("Ops didn't take the answer ({})", r.status()),
            Err(e) => drop(offline(&e)),
        }
    }
}

/// Is the task still on? An answer we can't get is a yes: the question stays up.
async fn wanted(web: &reqwest::Client, l: &Link, at: &str) -> bool {
    match web.get(at).bearer_auth(&l.key).send().await {
        Ok(r) if r.status().as_u16() == 401 => false,
        Ok(r) if r.status().is_success() => r.json::<Value>().await.map(|v| v["wanted"] != false).unwrap_or(true),
        _ => true,
    }
}

#[allow(clippy::too_many_arguments)]
async fn act(app: &AppHandle, st: &Station, web: &reqwest::Client, l: &Link, at: &str, id: &str, d: Desk, c: Call) -> Value {
    let no = |title: String, answer: &str, error: String| {
        let _ = audit(app, "step", json!({ "title": title, "answer": answer, "error": error }));
        json!({ "ok": false, "title": title, "answer": answer, "error": error })
    };
    // Judging reads the file for a before and after: off the main thread.
    let c2 = c.clone();
    let Ok((d, v)) = tauri::async_runtime::spawn_blocking(move || { let v = d.judge(&c2); (d, v) }).await else { return no("Step".into(), "refused", AGAIN.into()) };
    let (plan, answer) = match v {
        Verdict::No(e) => return no(wants(&c), "refused", e.to_string()),
        Verdict::Go(p) => {
            let a = if p.kind == Kind::Look { "looked" } else if d.rules.skip && d.limits.may_skip { "skip" } else { "always" };
            (p, a)
        }
        Verdict::Ask(p) => {
            let said = question(app, st, &Asker { web, link: l, at, id }, shown(&p), p.can_always, rows(&p.detail)).await;
            match said.as_str() {
                "once" => (p, "once"),
                "always" if p.can_always => {
                    let a = Always { root: p.place.clone(), kind: p.kind, command: (p.kind == Kind::Run).then(|| p.detail.clone()) };
                    let kept = st.with(|i| if !i.saved.rules.always.contains(&a) { i.saved.rules.always.push(a) }).and_then(|_| st.save(app));
                    if let Err(e) = kept {
                        return no(p.title, "refused", e);
                    }
                    (p, "always")
                }
                "gone" => return no(p.title, "refused", "It was stopped before it was answered.".into()),
                e if e != "deny" && e != "always" => return no(p.title, "refused", e.into()),
                _ => return no(p.title, "denied", "The person said no.".into()),
            }
        }
    };
    // The rules may have been changed while the question was up: act on what is true now.
    let d = match st.desk(app) {
        Ok(d) => d,
        Err(e) => return no(plan.title, "refused", e),
    };
    let _ = st.with(|i| i.now = plan.title.clone());
    let stop = Arc::new(AtomicBool::new(false));
    let (s2, p2) = (stop.clone(), plan.clone());
    let mut job = tauri::async_runtime::spawn_blocking(move || d.run(&c, &p2, &s2));
    let done = loop {
        tokio::select! {
            r = &mut job => break r,
            _ = tokio::time::sleep(Duration::from_secs(4)) => if !wanted(web, l, at).await { stop.store(true, Ordering::Relaxed); }
        }
    };
    // The company's log gets the place too, not only the file's name.
    let title = if plan.kind == Kind::Run { format!("{}: {}", plan.title, plan.detail.chars().take(160).collect::<String>()) } else { format!("{} ({})", plan.title, desk::short(plan.to.as_ref().unwrap_or(&plan.path))) };
    match done {
        Ok(Ok(v)) => {
            let _ = audit(app, "step", json!({ "title": title, "path": plan.path, "to": plan.to, "answer": answer, "sha256": v["sha256"], "bytes": v["bytes"] }));
            json!({ "ok": true, "title": title, "answer": answer, "result": v })
        }
        Ok(Err(e)) => no(title, answer, e.to_string()),
        Err(_) => no(title, answer, AGAIN.into()),
    }
}

/// A line for the log when a step was refused before there was a plan.
fn wants(c: &Call) -> String {
    let (v, p) = match c {
        Call::List { path } => ("Look in", path),
        Call::Find { path, .. } => ("Search", path),
        Call::Read { path, .. } => ("Read", path),
        Call::Write { path, .. } => ("Make", path),
        Call::Edit { path, .. } => ("Change", path),
        Call::Folder { path } => ("Make the folder", path),
        Call::Copy { from, .. } => ("Copy", from),
        Call::Move { from, .. } => ("Move", from),
        Call::Delete { path } => ("Delete", path),
        Call::Run { folder, .. } => ("Run a command in", folder),
    };
    format!("{v} {p}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use sr_agent::desk::{FolderGrant, Level, Limits, Rules};

    fn desk(whole: Option<Level>, folder: Level, limits: Limits) -> Desk {
        Desk { rules: Rules { folders: vec![FolderGrant { root: "/work/Quotes".into(), level: folder }], whole, never: vec![], skip: false, always: vec![] }, limits, kept: "/kept".into(), scratch: "/scratch".into() }
    }

    #[test]
    fn the_ai_is_told_no_more_than_the_owner_allows() {
        let v = places(&desk(Some(Level::Full), Level::Full, Limits { level: Some(Level::Look), may_skip: false, whole: true }));
        assert!(v["open"].as_array().unwrap().iter().all(|o| o["access"] == Level::Look.name()), "{v}");
        // The owner doesn't allow the whole computer: only the picked folder is open, whatever the person chose.
        let v = places(&desk(Some(Level::Full), Level::Change, Limits { level: Some(Level::Full), may_skip: false, whole: false }));
        assert_eq!(v["open"].as_array().unwrap().len(), 1, "{v}");
        assert_eq!(v["open"][0]["access"], Level::Change.name());
        assert_eq!(v["usual_places"], json!([]));
        // Off: nothing has a level.
        let v = places(&desk(Some(Level::Full), Level::Full, Limits { level: None, may_skip: false, whole: true }));
        assert!(v["open"].as_array().unwrap().iter().all(|o| o["access"].is_null()), "{v}");
    }

    #[test]
    fn the_ask_window_is_tall_enough_for_a_short_script() {
        assert_eq!(rows("node <<'NODE'\nconst text = require('fs').readFileSync('index.html', 'utf8');\nconsole.log([...text].length);\nNODE"), 5);
    }
}
