//! OSMOSIS desktop shell (by Service Road).
//!
//! One native window that loads the Ops app (app.serviceroad.ca by
//! default), plus the things a browser tab can't do well for a dispatcher:
//! a tray icon that keeps the app running, toast notifications when new
//! tickets land on the Wire, a single running copy, and links to other sites
//! opening in the default browser instead of inside the app.

use std::sync::atomic::{AtomicBool, Ordering};

use serde::Deserialize;
use tauri::{
    menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent,
};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;
use url::Url;

#[cfg(target_os = "macos")]
mod new_name;
mod computer;
mod desk;
mod keep;
mod local_tools;
mod mcp;
#[cfg(target_os = "macos")]
mod downloads;
#[cfg(target_os = "macos")]
mod mac_dialogs;
mod maps;
mod updates;

use maps::MapsApp;

/// The names people see. The app identifier, program name, update address and
/// stored settings keep their Service Road names: changing those would cut
/// installed copies off from updates and from their own data.
pub(crate) const PRODUCT: &str = "OSMOSIS";
/// The AI agent inside it: the one that opens files and asks before it acts.
pub(crate) const AGENT: &str = "OSMO";

const LIVE_URL: &str = "https://app.serviceroad.ca";
/// Where Ops lived until 2026-12-17. Old links and bookmarks still work: the
/// main window carries them to the same page on app.serviceroad.ca, and a
/// session signed in here moves there once (carry_session).
const OLD_LIVE_HOST: &str = "solutions.serviceroad.ca";
const LIVE_HOST: &str = "app.serviceroad.ca";
/// Fairmeasure Instruments: the made-up demo company with sample data.
const DEMO_URL: &str = "https://demo.serviceroad.ca/try";

/// Hosts that run the Ops app itself: the Wire watcher runs on these (and on
/// a `--url` override), whichever one the window is on.
const OPS_HOSTS: &[&str] = &["app.serviceroad.ca", "solutions.serviceroad.ca", "demo.serviceroad.ca"];

/// Hosts that stay inside the app window. Everything else opens in the
/// default browser.
const APP_HOSTS: &[&str] = &[
    "app.serviceroad.ca",
    "solutions.serviceroad.ca",
    "demo.serviceroad.ca",
    "localhost",
    "127.0.0.1",
    "tauri.localhost",
];

/// The two workspace ticks in the tray menu, kept so they can follow a
/// workspace change that happens inside the window.
struct WorkspaceTicks {
    live: CheckMenuItem<tauri::Wry>,
    demo: CheckMenuItem<tauri::Wry>,
}

struct Shell {
    target: Url,
    notify: AtomicBool,
    told_about_tray: AtomicBool,
    /// Set while the Wire watcher has told this person they were signed out,
    /// so the alert shows once per signed-out spell, not every 30 seconds.
    told_signed_out: AtomicBool,
    /// Map links open in Apple Maps (true) or Google Maps (false); tray menu.
    apple_maps: AtomicBool,
    /// The Ops page's look is Night (dark title bar).
    night: AtomicBool,
    /// Settings > Appearance in Ops is Solid, not Glass.
    solid: AtomicBool,
}

/// No glass in the app's own windows: Ops is set to Solid, or the Mac is set
/// to Reduce transparency or Increase contrast. WebKit can't tell a page the
/// first; WebView2 answers both itself (src/glass.js).
pub fn solid(app: &AppHandle) -> bool {
    #[cfg(target_os = "macos")]
    let mac = unsafe {
        use objc2::{class, msg_send, runtime::AnyObject};
        let ws: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
        let less: bool = msg_send![ws, accessibilityDisplayShouldReduceTransparency];
        let more: bool = msg_send![ws, accessibilityDisplayShouldIncreaseContrast];
        less || more
    };
    #[cfg(not(target_os = "macos"))]
    let mac = false;
    mac || app.state::<Shell>().solid.load(Ordering::Relaxed)
}

/// The title bar for a new window: the Ops page's look, not the computer's own
/// light or dark, which would put a black bar on a Paper window.
pub fn look(app: &AppHandle) -> Option<tauri::Theme> {
    Some(if app.state::<Shell>().night.load(Ordering::Relaxed) { tauri::Theme::Dark } else { tauri::Theme::Light })
}

static VIEWERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Where a viewer window is on a sign-in trip. Ops opens every tool sign-in
/// (Stripe, Calendly, Google, Microsoft, mailboxes) as a window on its own
/// `/link-wait` page, sends that window to the service's sign-in page, and the
/// service sends it back to an Ops page that tells the conversation and
/// closes the window. The service's pages have to load inside the app, so the
/// return lands signed in to Ops (the browser isn't, and Ops refuses a return
/// without the session on purpose).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Trip {
    /// An ordinary viewer: other sites go to the browser.
    Plain,
    /// On Ops `/link-wait`, about to go to the service.
    Waiting,
    /// On the service's pages.
    Out,
}

fn is_link_wait(u: &Url) -> bool {
    stays_in_app(u) && matches!(u.scheme(), "http" | "https") && u.path() == "/link-wait"
}

/// Whether a viewer window loads `u` itself (true) or sends it out (false),
/// and where that leaves its trip. Only https pages of other sites come in,
/// and only between `/link-wait` and the first Ops page after it: once the
/// window is back on Ops, other sites go to the browser again.
fn viewer_step(trip: Trip, u: &Url) -> (bool, Trip) {
    if stays_in_app(u) {
        if !matches!(u.scheme(), "http" | "https") {
            // about:blank and data: frames on the service's own pages.
            (true, trip)
        } else if is_link_wait(u) {
            (true, Trip::Waiting)
        } else if trip == Trip::Out {
            (true, Trip::Plain)
        } else {
            // Waiting stays Waiting: Ops may pass through its own address
            // that redirects to the service.
            (true, trip)
        }
    } else if u.scheme() == "https" && trip != Trip::Plain {
        (true, Trip::Out)
    } else {
        (false, trip)
    }
}

/// A plain window for a Service Road page a link asked to open separately.
/// It shares the main window's session (WebKit/WebView2 hand over the same
/// configuration through `features`), has no access to the shell's commands
/// (capabilities name only "main"), and sends other sites out like the main
/// window does, except during a sign-in trip (see `Trip`). A page in it can
/// close it with `window.close()` (Mac: src/mac_dialogs.rs).
fn open_viewer(app: &AppHandle, features: tauri::webview::NewWindowFeatures, start: Trip) -> tauri::Result<tauri::WebviewWindow> {
    let n = VIEWERS.fetch_add(1, Ordering::Relaxed);
    let nav = app.clone();
    let trip = std::sync::Arc::new(std::sync::Mutex::new(start));
    // Popups a sign-in page opened (a "Sign in with Google" window). They
    // close with this window, so none is left behind once the trip is over.
    let kids: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
    let builder = WebviewWindowBuilder::new(app, format!("view-{n}"), WebviewUrl::External("about:blank".parse().expect("about:blank")))
        // The size a page asked for (Ops' sign-in window is 520 x 680) wins
        // over this default, which suits a photo or a printable ticket.
        .inner_size(1100.0, 800.0)
        .window_features(features)
        .title(PRODUCT)
        .min_inner_size(480.0, 360.0)
        .theme(look(app))
        .disable_drag_drop_handler()
        .on_document_title_changed(|w, title| {
            let _ = w.set_title(if title.trim().is_empty() { PRODUCT } else { &title });
        })
        .on_navigation({
            let trip = trip.clone();
            move |u| {
                let mut t = trip.lock().unwrap_or_else(|e| e.into_inner());
                let (inside, next) = viewer_step(*t, u);
                *t = next;
                drop(t);
                if !inside {
                    open_outside(&nav, u);
                }
                inside
            }
        })
        // A service's sign-in page that opens a popup of its own (a "Sign in
        // with Google" button) gets it as another window in the app, on the
        // same trip. Outside a trip, the same as the main window.
        .on_new_window({
            let app = app.clone();
            let kids = kids.clone();
            move |u, features| {
                let t = *trip.lock().unwrap_or_else(|e| e.into_inner());
                let https = u.scheme() == "https";
                let child = if t != Trip::Plain && https && !stays_in_app(&u) {
                    Some(Trip::Out)
                } else if matches!(u.scheme(), "http" | "https") && stays_in_app(&u) {
                    Some(if is_link_wait(&u) { Trip::Waiting } else { Trip::Plain })
                } else {
                    None
                };
                if let Some(start) = child {
                    match open_viewer(&app, features, start) {
                        Ok(window) => {
                            if start == Trip::Out {
                                kids.lock().unwrap_or_else(|e| e.into_inner()).push(window.label().to_string());
                            }
                            return tauri::webview::NewWindowResponse::Create { window };
                        }
                        Err(e) => eprintln!("Could not open a window for {u} ({e})"),
                    }
                } else if matches!(u.scheme(), "http" | "https" | "mailto" | "tel") {
                    open_outside(&app, &u);
                } else {
                    eprintln!("Ignoring a new-window request for {u}");
                }
                tauri::webview::NewWindowResponse::Deny
            }
        });
    // The spot a page asks for comes out wrong on the Mac (WebKit gives it
    // bottom-up, Tauri places it top-down), so a sign-in window could open
    // half off the screen. It opens in the middle of the screen instead.
    let builder = if start == Trip::Plain { builder } else { builder.center() };
    // Mac: downloads go through the cache folder (src/downloads.rs).
    #[cfg(target_os = "macos")]
    let builder = builder.on_download(downloads::handle);
    let window = builder.build()?;
    let app = app.clone();
    window.on_window_event(move |e| {
        if matches!(e, tauri::WindowEvent::Destroyed) {
            for label in kids.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
                if let Some(w) = app.get_webview_window(&label) {
                    let _ = w.close();
                }
            }
        }
    });
    Ok(window)
}

/// Opens a link that leaves the app. Map links go to the maps app picked in
/// the tray menu; everything else to the default browser.
fn open_outside(app: &AppHandle, u: &Url) {
    let apple = app.try_state::<Shell>().is_some_and(|s| s.apple_maps.load(Ordering::Relaxed));
    if apple {
        let target = if maps::is_apple_maps(u) { Some(u.clone()) } else { maps::google_to_apple(u) };
        if let Some(a) = target {
            // On a Mac, straight into the Maps app; elsewhere Apple Maps on the web.
            let with = if cfg!(target_os = "macos") { Some("Maps") } else { None };
            match app.opener().open_url(a.as_str(), with) {
                Ok(()) => return,
                Err(e) => eprintln!("Could not open {a} in Apple Maps ({e}); opening the original link"),
            }
        } else if maps::is_google_maps(u) {
            eprintln!("Map link not understood, opening it in the browser as is: {u}");
        }
    }
    if let Err(e) = app.opener().open_url(u.as_str(), None::<&str>) {
        eprintln!("Could not open {u}: {e}");
    }
}

/// An address given with `--url` or `SR_URL`, if any. A value that is not an
/// http(s) address is reported and ignored, so a typo in a shortcut can't
/// stop the app from opening (release builds abort on panic, with no message).
fn override_url() -> Option<Url> {
    let mut args = std::env::args().skip(1);
    let mut from_arg = None;
    while let Some(a) = args.next() {
        if a == "--url" {
            from_arg = args.next();
        } else if let Some(v) = a.strip_prefix("--url=") {
            from_arg = Some(v.to_string());
        }
    }
    let raw = from_arg.or_else(|| std::env::var("SR_URL").ok().filter(|v| !v.trim().is_empty()))?;
    match Url::parse(raw.trim()) {
        Ok(u) if u.scheme() == "https" || u.scheme() == "http" => Some(u),
        _ => {
            eprintln!("Ignoring {raw:?}: not a web address. Use something like https://app.serviceroad.ca or http://localhost:8792");
            None
        }
    }
}

/// Which Ops server to load: `--url <address>` on the command line, then the
/// `SR_URL` environment variable, then the workspace picked in the tray menu
/// (saved in the app's config folder), then the demo company (fresh
/// installs open the demo first).
fn target_url(over: Option<&Url>, saved: Option<Workspace>) -> Url {
    over.cloned().unwrap_or_else(|| {
        Url::parse(saved.unwrap_or(Workspace::Demo).url()).expect("built-in workspace address")
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Workspace {
    Live,
    Demo,
}

impl Workspace {
    fn url(self) -> &'static str {
        match self {
            Workspace::Live => LIVE_URL,
            Workspace::Demo => DEMO_URL,
        }
    }
}

/// Small settings, one file each in the app's config folder:
/// `workspace` (demo/live), `notify` (on/off), `maps` (apple/google), `told-tray` (present once the
/// "still running" notice has been shown).
fn setting_file(app: &AppHandle, name: &str) -> Option<std::path::PathBuf> {
    app.path().app_config_dir().ok().map(|d| d.join(name))
}

fn read_setting(app: &AppHandle, name: &str) -> Option<String> {
    std::fs::read_to_string(setting_file(app, name)?)
        .ok()
        .map(|v| v.trim().to_string())
}

fn write_setting(app: &AppHandle, name: &str, value: &str) {
    let Some(f) = setting_file(app, name) else { return };
    if let Some(dir) = f.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = std::fs::write(&f, value) {
        eprintln!("Could not save {name} setting to {}: {e}", f.display());
    }
}

fn load_workspace(app: &AppHandle) -> Option<Workspace> {
    match read_setting(app, "workspace")?.as_str() {
        "demo" => Some(Workspace::Demo),
        "live" => Some(Workspace::Live),
        _ => None,
    }
}

/// Saves the choice and restarts, so the window, loading screen and ticket
/// watcher all start clean on the new address. The single-instance lock is
/// released before the new copy starts (tauri-plugin-single-instance 2.5).
fn switch_workspace(app: &AppHandle, ws: Workspace) {
    write_setting(app, "workspace", if ws == Workspace::Demo { "demo" } else { "live" });
    app.restart();
}

fn stays_in_app(u: &Url) -> bool {
    match u.scheme() {
        "tauri" | "about" | "data" | "blob" => true,
        "http" | "https" => u.host_str().is_some_and(|h| APP_HOSTS.contains(&h)),
        _ => false,
    }
}

#[derive(Deserialize)]
struct WireTicket {
    number: String,
    customer: Option<String>,
    status: Option<String>,
}

/// Called by the Wire watcher in the page when tickets appear that this
/// computer hasn't seen before.
#[tauri::command]
fn wire_new(app: AppHandle, tickets: Vec<WireTicket>) {
    let shell = app.state::<Shell>();
    if !shell.notify.load(Ordering::Relaxed) || tickets.is_empty() {
        return;
    }
    let (title, body) = if tickets.len() == 1 {
        let t = &tickets[0];
        (
            format!("New ticket {}", t.number),
            [t.customer.clone(), t.status.clone()]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" · "),
        )
    } else {
        (
            format!("{} new tickets on the Wire", tickets.len()),
            tickets
                .iter()
                .take(4)
                .map(|t| t.number.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        )
    };
    let _ = app.notification().builder().title(title).body(body).show();
}

/// Called by the Wire watcher when the tickets check starts failing with
/// "sign in first" after it had been working: the session ran out, so new
/// tickets would stop arriving without anyone noticing.
#[tauri::command]
fn wire_signed_out(app: AppHandle) {
    let shell = app.state::<Shell>();
    if !shell.notify.load(Ordering::Relaxed) || shell.told_signed_out.swap(true, Ordering::Relaxed) {
        return;
    }
    let _ = app
        .notification()
        .builder()
        .title(format!("Signed out of {PRODUCT}"))
        .body(format!("New-ticket alerts are paused. Open {PRODUCT} and sign in to turn them back on."))
        .show();
}

/// Called by the Wire watcher once a tickets check works again.
#[tauri::command]
fn wire_signed_in(app: AppHandle) {
    app.state::<Shell>().told_signed_out.store(false, Ordering::Relaxed);
}

/// Called by the Ops page when its look is Paper or Night (`<html
/// data-theme="night">`) or Glass or Solid (`data-glass="off"`, for the app's
/// own windows), so the window's title bar (and the Mica tint on
/// Windows) matches the page. Viewer windows opened later use the same look.
#[tauri::command]
fn page_theme(app: AppHandle, night: bool, solid: Option<bool>) {
    app.state::<Shell>().solid.store(solid.unwrap_or(false), Ordering::Relaxed);
    app.state::<Shell>().night.store(night, Ordering::Relaxed);
    let theme = Some(if night { tauri::Theme::Dark } else { tauri::Theme::Light });
    for w in app.webview_windows().values() {
        let _ = w.set_theme(theme);
    }
}

/// The page's Print button (a handoff sheet, a ticket). WKWebView ignores
/// `window.print()`, so on macOS the init script sends it here and the
/// webview's own print panel opens. Windows (WebView2) prints by itself.
#[tauri::command]
fn print_page(webview: tauri::Webview) {
    let _ = webview.print();
}

/// Called once, by the first-run choice on the local loading screen (only
/// that page may call it: capabilities/local-first-run.json). Saves the
/// choice and restarts onto it, the same path as the tray switch.
#[tauri::command]
fn choose_workspace(app: AppHandle, workspace: String) {
    match workspace.as_str() {
        "live" => switch_workspace(&app, Workspace::Live),
        "demo" => switch_workspace(&app, Workspace::Demo),
        _ => {}
    }
}

/// True for a page on the live workspace. Reaching it from the demo (a sign-in
/// link, say) makes it the saved workspace, so the next start opens the
/// company instead of dropping back into the demo.
/// An Ops page: the ones the page commands are open to (capabilities/ops-remote.json).
fn is_ops(u: &Url) -> bool {
    let h = u.host_str().unwrap_or_default();
    (u.scheme() == "https" && OPS_HOSTS.contains(&h)) || (u.scheme() == "http" && matches!(h, "localhost" | "127.0.0.1"))
}

fn is_live_page(u: &Url) -> bool {
    u.scheme() == "https" && u.host_str().is_some_and(|h| h == LIVE_HOST || h == OLD_LIVE_HOST)
}

/// The Ops session cookie, and the company picked for someone in more than
/// one (Ops' api.ts). Ops sets them per address (no Domain), so a person
/// signed in at solutions.serviceroad.ca isn't signed in at app.serviceroad.ca.
const SESSION_COOKIE: &str = "sh_session";
const CARRIED_COOKIES: &[&str] = &[SESSION_COOKIE, "sr_company"];

/// The loading screen calls this before it opens the workspace. When the
/// workspace is app.serviceroad.ca and the person is still signed in at the
/// old address, their session (and picked company) moves to the new one:
/// same values, same expiry, so updating the app doesn't ask them for an
/// email code again. The old copies are then removed: with a session at the
/// old address, Ops would finish a tool sign-in there and the conversation on
/// app.serviceroad.ca would never hear it came back. Whatever is already at
/// the new address wins. Async, so it runs off the main thread (WebView2
/// cookie calls deadlock on it).
#[tauri::command]
async fn carry_session(window: tauri::WebviewWindow, shell: tauri::State<'_, Shell>) -> Result<String, ()> {
    if shell.target.scheme() != "https" || shell.target.host_str() != Some(LIVE_HOST) {
        return Ok("not the live workspace".into());
    }
    let old_url = Url::parse(&format!("https://{OLD_LIVE_HOST}/")).expect("old address");
    let new_url = Url::parse(&format!("https://{LIVE_HOST}/")).expect("new address");
    let names_at = |w: &tauri::WebviewWindow, u: &Url| -> Vec<String> {
        w.cookies_for_url(u.clone()).map(|v| v.iter().map(|c| c.name().to_string()).collect()).unwrap_or_default()
    };
    let old: Vec<_> = window
        .cookies_for_url(old_url)
        .map_err(|e| eprintln!("Reading cookies failed: {e}"))?
        .into_iter()
        .filter(|c| CARRIED_COOKIES.contains(&c.name()))
        .collect();
    if !old.iter().any(|c| c.name() == SESSION_COOKIE) {
        return Ok("not signed in at the old address".into());
    }
    let there = names_at(&window, &new_url);
    let mut carried = 0;
    for c in old.iter().filter(|c| !there.iter().any(|n| n == c.name())) {
        let mut c = c.clone();
        c.set_domain(LIVE_HOST);
        // WebKit marks a cookie HTTP-only whenever the HttpOnly key is there,
        // even as FALSE; sr_company must stay readable and writable by the
        // page (Ops' company picker), so leave the key out.
        if c.http_only() == Some(false) {
            c.set_http_only(None);
        }
        window.set_cookie(c).map_err(|e| eprintln!("Copying a cookie failed: {e}"))?;
        carried += 1;
    }
    if !names_at(&window, &new_url).iter().any(|n| n == SESSION_COOKIE) {
        eprintln!("The session copy didn't take; leaving the old address signed in");
        return Err(());
    }
    for c in old {
        let _ = window.delete_cookie(c);
    }
    Ok(if carried > 0 { "moved".into() } else { "already signed in at the new address".into() })
}

fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

/// Script injected into every page the window loads, before the page's own
/// scripts. On the local loading screen it hands over the target address; on
/// the Ops site it watches the ticket list and reports new tickets.
fn init_script(target: &Url, first_run: bool, solid: bool) -> String {
    let target_json = serde_json::to_string(target.as_str()).unwrap();
    let ops_hosts_json = serde_json::to_string(OPS_HOSTS).unwrap();
    // Mac: the menu bar owns Ctrl+Cmd+S and Cmd+Shift+A and sends
    // sr:toggle-sidebar / sr:attach; the page still sees the keydown, so it
    // must not act on those keys too (or it toggles twice).
    let menu_shortcuts = cfg!(target_os = "macos");
    let version_json = serde_json::to_string(env!("CARGO_PKG_VERSION")).unwrap();
    let live_host_json = serde_json::to_string(LIVE_HOST).unwrap();
    let old_host_json = serde_json::to_string(OLD_LIVE_HOST).unwrap();
    format!(
        r#"(() => {{
  if (window.top !== window) return;
  const TARGET = {target_json};
  // version and updater: 0.1.7 and later update themselves. A page that sees
  // __SR_DESKTOP__ without a version is on 0.1.6 or older and can offer the
  // download instead.
  window.__SR_DESKTOP__ = {{ target: TARGET, firstRun: {first_run}, menuShortcuts: {menu_shortcuts}, version: {version_json}, updater: true, computer: true, desk: true, solid: {solid} }};
  // Right-click: the browser's own menu (Back, Save as, Print) has no place in
  // the app. Keep it where it's useful: in text fields and on selected text,
  // for cut, copy and paste.
  window.addEventListener('contextmenu', e => {{
    const el = e.target instanceof Element ? e.target : null;
    const editable = el && el.closest('input, textarea, select, [contenteditable=""], [contenteditable="true"]');
    const selected = String(window.getSelection && window.getSelection() || '').trim() !== '';
    if (!editable && !selected) e.preventDefault();
  }});
  if (location.protocol === 'tauri:' || location.hostname === 'tauri.localhost') return;
  // Ops moved to app.serviceroad.ca. An old link or bookmark opened in the
  // window goes to the same page there (Ops' own move.ts leaves installed
  // apps alone). Not /api/: sign-in returns land on the old address on
  // purpose, and Ops passes them on.
  if (new URL(TARGET).hostname === {live_host_json} && location.protocol === 'https:' && location.hostname === {old_host_json} && !location.pathname.startsWith('/api/')) {{
    location.replace('https://' + {live_host_json} + location.pathname + location.search + location.hash);
    return;
  }}
  // The Wire watcher runs on the Ops app wherever the window is: the start
  // address, or the other workspace reached from inside the app.
  const OPS_HOSTS = {ops_hosts_json};
  if (location.origin !== new URL(TARGET).origin && !(location.protocol === 'https:' && OPS_HOSTS.includes(location.hostname))) return;

  const invoke = (cmd, args) => window.__TAURI_INTERNALS__ ? window.__TAURI_INTERNALS__.invoke(cmd, args) : Promise.resolve();
  // Mac: WKWebView does nothing on window.print(); open the native print panel.
  if ({menu_shortcuts}) window.print = () => {{ invoke('print_page').catch(() => {{}}); }};
  // Title bar follows the page's Paper or Night look (Settings > Appearance).
  {{
    let last = null;
    const tell = () => {{
      const look = document.documentElement.dataset, night = look.theme === 'night', solid = look.glass === 'off', now = `${{night}} ${{solid}}`;
      if (now !== last) {{ last = now; invoke('page_theme', {{ night, solid }}).catch(() => {{}}); }}
    }};
    // Watch the document, not <html>: WebView2 runs this before <html> exists, and
    // observing nothing throws, which stopped everything below it on Windows.
    new MutationObserver(tell).observe(document, {{ attributes: true, subtree: true, attributeFilter: ['data-theme', 'data-glass'] }});
    document.addEventListener('DOMContentLoaded', tell);
  }}

  const KEY = 'sr-desktop:wire-seen';
  const EVERY_MS = 30000;
  const RECENT_MS = 15 * 60 * 1000; // created in the last 15 minutes
  const BULK = 25;                  // more new at once than this is an import
  // Hold a Web Lock for the life of the page. Chromium (WebView2) does not
  // freeze or discard a page that holds one, so the 30-second check keeps
  // running while the window is closed to the tray. macOS uses Tauri's
  // background_throttling setting instead.
  if (navigator.locks) navigator.locks.request('sr-desktop:keep-awake', () => new Promise(() => {{}})).catch(() => {{}});
  let signedIn = null;
  const load = () => {{ try {{ return JSON.parse(localStorage.getItem(KEY) || 'null'); }} catch {{ return null; }} }};
  let seen = load();

  async function check() {{
    try {{
      const r = await fetch('/api/ops/tickets', {{ credentials: 'same-origin', headers: {{ accept: 'application/json' }} }});
      if (r.status === 401) {{
        // Was signed in, now isn't: the session ran out. Tell them once.
        if (signedIn === true) await invoke('wire_signed_out');
        signedIn = false;
        return;
      }}
      if (!r.ok) return; // this role can't read tickets, or a server hiccup
      if (signedIn !== true) {{ signedIn = true; await invoke('wire_signed_in'); }}
      const data = await r.json();
      const list = Array.isArray(data.tickets) ? data.tickets : [];
      const ids = list.map(t => t.id);
      if (!Array.isArray(seen)) {{ seen = ids; localStorage.setItem(KEY, JSON.stringify(ids)); return; }}
      const known = new Set(seen);
      const unseen = list.filter(t => !known.has(t.id));
      seen = ids.concat(seen.filter(id => !ids.includes(id))).slice(0, 2000);
      localStorage.setItem(KEY, JSON.stringify(seen));
      // Only real tickets written just now. Sample data (sample=1), tickets
      // created a while ago (an import, a sample reload with past dates) and
      // a big batch at once (a bulk load) are marked seen without a banner.
      const now = Date.now();
      // work_date is a plain day (YYYY-MM-DD); a ticket for work more than two
      // days back is paperwork catching up, not news from the field.
      const oldest = new Date(now - 2 * 86400000).toISOString().slice(0, 10);
      const recent = t => {{
        if (t.work_date && String(t.work_date).slice(0, 10) < oldest) return false;
        const when = Date.parse(t.created_at || t.updated_at || '');
        return Number.isNaN(when) || now - when < RECENT_MS;
      }};
      const fresh = unseen.length > BULK ? [] : unseen.filter(t => !Number(t.sample) && recent(t));
      if (fresh.length) {{
        await invoke('wire_new', {{
          tickets: fresh.slice(0, 20).map(t => ({{ number: String(t.number), customer: t.customer ?? null, status: t.status ?? null }}))
        }});
      }}
    }} catch (e) {{ /* offline or between pages; the next check retries */ }}
  }}
  setTimeout(check, 4000);
  setInterval(check, EVERY_MS);
}})();"#
    )
}

/// Mac menu bar icons are one flat shape the system colours for light and dark
/// bars; Windows shows the app icon.
fn tray_icon(app: &AppHandle) -> tauri::image::Image<'static> {
    #[cfg(target_os = "macos")]
    if let Ok(i) = tauri::image::Image::from_bytes(include_bytes!("../icons/tray-template@2x.png")) {
        return i;
    }
    app.default_window_icon().cloned().expect("app icon missing").to_owned()
}

pub fn run() {
    #[cfg(target_os = "macos")]
    if new_name::take() {
        return;
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main(app);
        }))
        .plugin(tauri_plugin_notification::init())
        // The opener plugin's own page script catches target="_blank" link
        // clicks and asks for `plugin:opener|open_url`, which the Ops pages are
        // not allowed to call, so every such link (Directions, Satellite,
        // cameras, photos) silently did nothing through 0.1.5. Off: WebKit
        // and WebView2 hand those links to `on_new_window` below instead.
        .plugin(tauri_plugin_opener::Builder::new().open_js_links_on_click(false).build())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_dialog::init())
        .manage(computer::Grant::default())
        .invoke_handler(tauri::generate_handler![wire_new, wire_signed_out, wire_signed_in, page_theme, choose_workspace, carry_session, updates::update_restart, print_page, computer::computer_pick, computer::computer_read,
            desk::desk_state, desk::desk_link, desk::desk_linked, desk::desk_open, desk::desk_scan, desk::desk_read, desk::desk_show,
            desk::desk_view, desk::desk_pick, desk::desk_save, desk::desk_close, desk::desk_forget, desk::desk_unlink, desk::desk_question, desk::desk_answer,
            local_tools::tools_open, local_tools::tools_view, local_tools::tools_find, local_tools::tools_import, local_tools::tools_add, local_tools::tools_switch, local_tools::tools_remove, local_tools::tools_forget, local_tools::tools_close])
        .setup(move |app| {
            let handle = app.handle().clone();
            let over = override_url();
            let saved = load_workspace(&handle);
            let target = target_url(over.as_ref(), saved);
            // No saved workspace and no override: a fresh install. The loading
            // screen asks where to start instead of opening the demo unasked.
            let first_run = over.is_none() && saved.is_none();
            let can_switch = over.is_none();
            let on_demo = target.host_str() == Some("demo.serviceroad.ca");
            let notify_on = read_setting(&handle, "notify").as_deref() != Some("off");
            let maps_app = MapsApp::from_setting(read_setting(&handle, "maps").as_deref());
            #[cfg(target_os = "macos")]
            app.manage(downloads::Staged::default());
            app.manage(Shell {
                target: target.clone(),
                notify: AtomicBool::new(notify_on),
                told_about_tray: AtomicBool::new(read_setting(&handle, "told-tray").is_some()),
                told_signed_out: AtomicBool::new(false),
                apple_maps: AtomicBool::new(maps_app == MapsApp::Apple),
                night: AtomicBool::new(false),
                solid: AtomicBool::new(false),
            });

            // Main window: native Windows 11 title bar (keeps Snap Layouts),
            // Mica backdrop behind it, light theme to match the Ops app.
            #[cfg_attr(not(any(target_os = "windows", target_os = "macos")), allow(unused_mut))]
            let mut builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title(PRODUCT)
                .inner_size(1600.0, 960.0)
                // Small enough for a 1366x768 laptop, or 1920x1080 at 150%.
                .min_inner_size(960.0, 600.0)
                .center()
                .visible(false)
                .theme(Some(tauri::Theme::Light))
                // Keep the Wire watcher's timer running while the window is
                // closed to the menu bar (macOS 14+; no effect elsewhere).
                .background_throttling(tauri::utils::config::BackgroundThrottlingPolicy::Disabled)
                // Let the page get HTML5 drag and drop (reorder dashboard
                // widgets, drop files from Finder or Explorer onto the
                // composer). With Tauri's own file-drop handler on, WebView2
                // never passes drops to the page on Windows. The shell doesn't
                // use Tauri's drop events.
                .disable_drag_drop_handler()
                .initialization_script(init_script(&target, first_run, solid(&handle)))
                // A page that loads while an update waits shows the update bar.
                .on_page_load(|w, p| {
                    if matches!(p.event(), tauri::webview::PageLoadEvent::Finished) {
                        updates::on_page_load(w.as_ref());
                    }
                })
                .on_navigation({
                    let handle = handle.clone();
                    move |u| {
                        if can_switch && is_live_page(u) && load_workspace(&handle) != Some(Workspace::Live) {
                            write_setting(&handle, "workspace", "live");
                            if let Some(t) = handle.try_state::<WorkspaceTicks>() {
                                let _ = t.live.set_checked(true);
                                let _ = t.demo.set_checked(false);
                            }
                        }
                        if stays_in_app(u) {
                            true
                        } else {
                            open_outside(&handle, u);
                            false
                        }
                    }
                })
                // Links that ask for a new window (target="_blank",
                // window.open): a Service Road page (a photo in a Team post,
                // a printable ticket) opens in its own viewer window signed in
                // as the same person, so the page underneath is kept (the app
                // has no Back button). Anything else leaves the app the same
                // way as above. Never a click that does nothing.
                .on_new_window({
                    let handle = handle.clone();
                    move |u, features| {
                        if matches!(u.scheme(), "http" | "https") && stays_in_app(&u) {
                            let start = if is_link_wait(&u) { Trip::Waiting } else { Trip::Plain };
                            match open_viewer(&handle, features, start) {
                                Ok(window) => return tauri::webview::NewWindowResponse::Create { window },
                                Err(e) => {
                                    eprintln!("Could not open a viewer window for {u} ({e}); opening it here");
                                    if let Some(w) = handle.get_webview_window("main") {
                                        let _ = w.navigate(u);
                                    }
                                }
                            }
                        } else if matches!(u.scheme(), "http" | "https" | "mailto" | "tel") {
                            open_outside(&handle, &u);
                        } else {
                            eprintln!("Ignoring a new-window request for {u}");
                        }
                        tauri::webview::NewWindowResponse::Deny
                    }
                });

            // Mac: downloads land in the cache folder first and move to
            // Downloads off the main thread, so macOS asking about the
            // Downloads folder can't freeze the window (src/downloads.rs).
            #[cfg(target_os = "macos")]
            {
                builder = builder.on_download(downloads::handle);
            }

            #[cfg(target_os = "windows")]
            {
                use tauri::utils::config::WindowEffectsConfig;
                use tauri::window::Effect;
                builder = builder.transparent(true).effects(WindowEffectsConfig {
                    effects: vec![Effect::Mica],
                    ..Default::default()
                });
            }

            let window = builder.build()?;

            // Mac: the page's alert/confirm/prompt (Void asks for a reason)
            // need native dialogs; WKWebView shows none on its own.
            #[cfg(target_os = "macos")]
            let _ = window.with_webview(|wv| unsafe { mac_dialogs::install(wv.inner()) });

            // On a screen smaller than the default window, open maximized
            // instead of hanging off the edges.
            if let Ok(Some(m)) = window.current_monitor() {
                let area = m.work_area().size.to_logical::<f64>(m.scale_factor());
                if area.width < 1640.0 || area.height < 1000.0 {
                    let _ = window.maximize();
                }
            }
            let _ = window.show();

            // This computer, for Ops: carries on if it was linked (src/desk.rs).
            desk::start(&handle);

            // Closing the window keeps the app in the tray so Wire
            // notifications keep coming. Quit from the tray menu.
            {
                let handle = handle.clone();
                let w = window.clone();
                window.on_window_event(move |e| {
                    if let WindowEvent::CloseRequested { api, .. } = e {
                        api.prevent_close();
                        let _ = w.hide();
                        let shell = handle.state::<Shell>();
                        if !shell.told_about_tray.swap(true, Ordering::Relaxed) {
                            write_setting(&handle, "told-tray", "1");
                            let body = if cfg!(target_os = "macos") {
                                "New tickets will still notify you. Quit from the OSMOSIS icon in the menu bar."
                            } else {
                                "New tickets will still notify you. Quit from the OSMOSIS icon in the taskbar tray."
                            };
                            let _ = handle
                                .notification()
                                .builder()
                                .title(format!("{PRODUCT} is still running"))
                                .body(body)
                                .show();
                        }
                    }
                });
            }

            // Mac menu bar: the standard menus, plus View > Hide/Show Sidebar
            // and File > Attach. The shortcut belongs to the menu, so the page
            // gets an event instead of the key (sr:toggle-sidebar, sr:attach).
            // Windows has no menu bar; there the page handles the keys itself.
            #[cfg(target_os = "macos")]
            {
                use tauri::menu::{MenuItemKind, Submenu};
                let bar = Menu::default(app.handle())?;
                let sidebar = MenuItem::with_id(app, "sidebar", "Hide/Show Sidebar", true, Some("Ctrl+Cmd+S"))?;
                let attach = MenuItem::with_id(app, "attach", "Attach…", true, Some("Cmd+Shift+A"))?;
                let sub = |name: &str| -> Option<Submenu<tauri::Wry>> {
                    bar.items().ok()?.into_iter().find_map(|k| match k {
                        MenuItemKind::Submenu(s) if s.text().ok().as_deref() == Some(name) => Some(s),
                        _ => None,
                    })
                };
                if let Some(v) = sub("View") {
                    v.insert(&sidebar, 0)?;
                    v.insert(&PredefinedMenuItem::separator(app)?, 1)?;
                }
                if let Some(f) = sub("File") {
                    f.insert(&attach, 0)?;
                    f.insert(&PredefinedMenuItem::separator(app)?, 1)?;
                }
                app.set_menu(bar)?;
                app.on_menu_event(|app, ev| {
                    let event = match ev.id().as_ref() {
                        "sidebar" => "sr:toggle-sidebar",
                        "attach" => "sr:attach",
                        _ => return,
                    };
                    // The focused window gets it (a viewer window or the main one).
                    let w = app
                        .webview_windows()
                        .into_values()
                        .find(|w| w.is_focused().unwrap_or(false))
                        .or_else(|| app.get_webview_window("main"));
                    if let Some(w) = w {
                        let _ = w.eval(format!("window.dispatchEvent(new CustomEvent('{event}'))"));
                    }
                });
            }

            // Tray icon and menu.
            let open = MenuItem::with_id(app, "open", format!("Open {PRODUCT}"), true, None::<&str>)?;
            let notify = CheckMenuItem::with_id(app, "notify", "Notify me about new tickets", true, notify_on, None::<&str>)?;
            // With --url or SR_URL set, the address is fixed for this run and
            // a restart would land on it again, so the switch is greyed out.
            let ws_live = CheckMenuItem::with_id(app, "ws-live", "My workspace (app.serviceroad.ca)", can_switch, can_switch && !on_demo, None::<&str>)?;
            let ws_demo = CheckMenuItem::with_id(app, "ws-demo", "Demo company (sample data)", can_switch, can_switch && on_demo, None::<&str>)?;
            let apple_label = if cfg!(target_os = "macos") { "Open maps in Apple Maps" } else { "Open maps in Apple Maps (web)" };
            let maps_apple = CheckMenuItem::with_id(app, "maps-apple", apple_label, true, maps_app == MapsApp::Apple, None::<&str>)?;
            let maps_google = CheckMenuItem::with_id(app, "maps-google", "Open maps in Google Maps", true, maps_app == MapsApp::Google, None::<&str>)?;
            let reload = MenuItem::with_id(app, "reload", "Reload", true, None::<&str>)?;
            let browser = MenuItem::with_id(app, "browser", "Open in browser", true, None::<&str>)?;
            let update = updates::menu_item(app.handle())?;
            let quit = MenuItem::with_id(app, "quit", format!("Quit {PRODUCT}"), true, None::<&str>)?;
            let sep1 = PredefinedMenuItem::separator(app)?;
            let sep2 = PredefinedMenuItem::separator(app)?;
            let sep3 = PredefinedMenuItem::separator(app)?;
            let sep4 = PredefinedMenuItem::separator(app)?;
            let access = MenuItem::with_id(app, "computer", "Computer access…", true, None::<&str>)?;
            let tools = MenuItem::with_id(app, "tools", "Local tools…", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &access, &tools, &notify, &sep1, &ws_live, &ws_demo, &sep2, &maps_apple, &maps_google, &sep4, &reload, &browser, &update, &sep3, &quit])?;
            updates::start(app.handle(), update.clone());
            let (ma, mg) = (maps_apple.clone(), maps_google.clone());
            let pick_maps = move |app: &AppHandle, m: MapsApp| {
                let _ = ma.set_checked(m == MapsApp::Apple);
                let _ = mg.set_checked(m == MapsApp::Google);
                app.state::<Shell>().apple_maps.store(m == MapsApp::Apple, Ordering::Relaxed);
                write_setting(app, "maps", m.setting());
            };
            app.manage(WorkspaceTicks { live: ws_live.clone(), demo: ws_demo.clone() });

            let notify_item = notify.clone();
            TrayIconBuilder::with_id("main")
                .icon_templated(tray_icon(app.handle()))
                .tooltip(PRODUCT)
                .menu(&menu)
                // Mac menu bar icons open their menu on click; on Windows a
                // left click opens the window and a right click the menu.
                .show_menu_on_left_click(cfg!(target_os = "macos"))
                .on_menu_event(move |app, ev| match ev.id().as_ref() {
                    "open" => show_main(app),
                    "computer" => drop(desk::show(app)),
                    "tools" => drop(local_tools::show(app)),
                    "notify" => {
                        let on = notify_item.is_checked().unwrap_or(true);
                        app.state::<Shell>().notify.store(on, Ordering::Relaxed);
                        write_setting(app, "notify", if on { "on" } else { "off" });
                    }
                    "reload" => {
                        if let Some(w) = app.get_webview_window("main") {
                            let _ = w.eval("location.reload()");
                        }
                        show_main(app);
                    }
                    "browser" => {
                        // The page they're on, if it's a Service Road page;
                        // otherwise the workspace's front door.
                        let url = app
                            .get_webview_window("main")
                            .and_then(|w| w.url().ok())
                            .filter(|u| matches!(u.scheme(), "http" | "https") && stays_in_app(u) && u.host_str() != Some("tauri.localhost"))
                            .unwrap_or_else(|| app.state::<Shell>().target.clone());
                        let _ = app.opener().open_url(url.as_str(), None::<&str>);
                    }
                    "maps-apple" => pick_maps(app, MapsApp::Apple),
                    "maps-google" => pick_maps(app, MapsApp::Google),
                    "ws-live" => switch_workspace(app, Workspace::Live),
                    "ws-demo" => switch_workspace(app, Workspace::Demo),
                    "update" => updates::tray_clicked(app),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, ev| {
                    if cfg!(target_os = "macos") {
                        return;
                    }
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = ev {
                        show_main(tray.app_handle());
                    }
                })
                .build(app)?;

            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while starting OSMOSIS")
        .run(|app, ev| {
            // Mac: clicking the Dock icon after closing the window brings it
            // back (the app keeps running so notifications keep coming).
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = ev {
                show_main(app);
            }
            if let tauri::RunEvent::Exit = ev {
                local_tools::quit(app);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn sign_in_window_keeps_the_service_inside_until_back_on_ops() {
        let mut t = Trip::Plain;
        let steps = [
            ("https://solutions.serviceroad.ca/link-wait", true, Trip::Waiting),
            ("https://solutions.serviceroad.ca/api/tools/start?x=1", true, Trip::Waiting),
            ("https://calendly.com/oauth/authorize?client_id=a", true, Trip::Out),
            ("about:blank", true, Trip::Out),
            ("https://accounts.google.com/o/oauth2/v2/auth", true, Trip::Out),
            ("https://solutions.serviceroad.ca/connections?outside=linked", true, Trip::Plain),
            ("https://calendly.com/help", false, Trip::Plain),
        ];
        for (addr, inside, next) in steps {
            let (i, n) = viewer_step(t, &u(addr));
            assert_eq!((i, n), (inside, next), "{addr}");
            t = n;
        }
    }

    #[test]
    fn plain_viewer_still_sends_other_sites_out() {
        assert_eq!(viewer_step(Trip::Plain, &u("https://calendly.com/")), (false, Trip::Plain));
        assert_eq!(viewer_step(Trip::Plain, &u("https://demo.serviceroad.ca/tickets/1")), (true, Trip::Plain));
    }

    #[test]
    fn sign_in_trip_takes_https_only() {
        assert_eq!(viewer_step(Trip::Waiting, &u("http://calendly.com/")), (false, Trip::Waiting));
        assert_eq!(viewer_step(Trip::Out, &u("mailto:a@b.c")), (false, Trip::Out));
        assert_eq!(viewer_step(Trip::Waiting, &u("file:///etc/passwd")), (false, Trip::Waiting));
    }

    #[test]
    fn link_wait_is_only_on_ops_hosts() {
        assert!(is_link_wait(&u("http://localhost:8792/link-wait")));
        assert!(!is_link_wait(&u("https://calendly.com/link-wait")));
        assert!(!is_link_wait(&u("https://solutions.serviceroad.ca.evil.com/link-wait")));
        // Reused window ("Open it again"): back on /link-wait starts a new trip.
        assert_eq!(viewer_step(Trip::Plain, &u("https://solutions.serviceroad.ca/link-wait")), (true, Trip::Waiting));
    }

    #[test]
    fn live_page_is_only_the_live_host_over_https() {
        assert!(is_live_page(&Url::parse("https://solutions.serviceroad.ca/login").unwrap()));
        assert!(is_live_page(&Url::parse("https://app.serviceroad.ca/").unwrap()));
        assert!(!is_live_page(&Url::parse("https://app.serviceroad.ca.evil.com/").unwrap()));
        assert!(!is_live_page(&Url::parse("http://solutions.serviceroad.ca/").unwrap()));
        assert!(!is_live_page(&Url::parse("https://demo.serviceroad.ca/try").unwrap()));
        assert!(!is_live_page(&Url::parse("https://solutions.serviceroad.ca.evil.com/").unwrap()));
    }

    #[test]
    fn override_wins_then_saved_then_demo() {
        let o = Url::parse("http://localhost:8792/").unwrap();
        assert_eq!(target_url(Some(&o), Some(Workspace::Live)), o);
        assert_eq!(target_url(None, Some(Workspace::Live)).as_str(), "https://app.serviceroad.ca/");
        assert_eq!(target_url(None, None).as_str(), DEMO_URL);
    }

    #[test]
    fn init_script_carries_first_run_and_ops_hosts() {
        let s = init_script(&Url::parse(DEMO_URL).unwrap(), true, false);
        assert!(s.contains("firstRun: true"));
        assert!(s.contains("\"solutions.serviceroad.ca\""));
        assert!(init_script(&Url::parse(LIVE_URL).unwrap(), false, false).contains("firstRun: false"));
    }

    /// On Windows the script runs before `<html>` exists: only callbacks may touch it.
    #[test]
    fn page_script_needs_no_html_element_to_start() {
        let s = init_script(&Url::parse(LIVE_URL).unwrap(), false, false);
        assert!(s.contains(".observe(document, "));
        assert_eq!(s.matches("document.documentElement").count(), 1, "only inside tell()");
    }

    #[test]
    fn print_goes_to_the_shell_on_mac() {
        let s = init_script(&Url::parse(LIVE_URL).unwrap(), false, false);
        assert!(s.contains("invoke('print_page')"));
        assert_eq!(s.contains("if (true) window.print"), cfg!(target_os = "macos"));
    }

    #[test]
    fn wire_watcher_skips_sample_old_and_bulk_tickets() {
        let s = init_script(&Url::parse(LIVE_URL).unwrap(), false, false);
        assert!(s.contains("!Number(t.sample)"));
        assert!(s.contains("unseen.length > BULK ? []"));
        assert!(s.contains("t.created_at || t.updated_at"));
        assert!(s.contains("t.work_date"));
    }

    #[test]
    fn new_address_stays_in_the_app_and_runs_the_sign_in_trip() {
        let u = |s: &str| Url::parse(s).unwrap();
        assert!(stays_in_app(&u("https://app.serviceroad.ca/connections")));
        assert!(is_link_wait(&u("https://app.serviceroad.ca/link-wait")));
        // A tool sign-in returns to the old address (the one registered with
        // the service), and Ops passes it on to the new one: all in the window.
        let mut trip = Trip::Waiting;
        for (addr, stay) in [
            ("https://app.serviceroad.ca/api/tools/start?x=1", true),
            ("https://calendly.com/oauth/authorize?x=1", true),
            ("https://solutions.serviceroad.ca/api/outside/back?code=1&state=2", true),
            ("https://app.serviceroad.ca/api/outside/back?code=1&state=2", true),
            ("https://app.serviceroad.ca/connections?outside=linked", true),
        ] {
            let (ok, next) = viewer_step(trip, &u(addr));
            assert_eq!(ok, stay, "{addr}");
            trip = next;
        }
        assert_eq!(trip, Trip::Plain);
        assert_eq!(viewer_step(trip, &u("https://calendly.com/x")), (false, Trip::Plain));
    }

    #[test]
    fn main_window_carries_old_links_to_the_new_address() {
        let s = init_script(&Url::parse(LIVE_URL).unwrap(), false, false);
        assert!(s.contains("location.hostname === \"solutions.serviceroad.ca\""));
        assert!(s.contains("!location.pathname.startsWith('/api/')"));
        assert!(s.contains("\"app.serviceroad.ca\""));
        // Only when the workspace is the new address: the check is on TARGET,
        // so --url https://solutions.serviceroad.ca still stays there.
        assert!(s.contains("new URL(TARGET).hostname === \"app.serviceroad.ca\""));
    }
}