//! Service Road desktop shell.
//!
//! One native window that loads the Ops app (solutions.serviceroad.ca by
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
mod mac_dialogs;

const LIVE_URL: &str = "https://solutions.serviceroad.ca";
/// Northbound Field Services: the made-up demo company with sample data.
const DEMO_URL: &str = "https://demo.serviceroad.ca/try";

/// Hosts that run the Ops app itself: the Wire watcher runs on these (and on
/// a `--url` override), whichever one the window is on.
const OPS_HOSTS: &[&str] = &["solutions.serviceroad.ca", "demo.serviceroad.ca"];

/// Hosts that stay inside the app window. Everything else opens in the
/// default browser.
const APP_HOSTS: &[&str] = &[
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
            eprintln!("Ignoring {raw:?}: not a web address. Use something like https://solutions.serviceroad.ca or http://localhost:8792");
            None
        }
    }
}

/// Which Ops server to load: `--url <address>` on the command line, then the
/// `SR_URL` environment variable, then the workspace picked in the tray menu
/// (saved in the app's config folder), then the Northbound demo (fresh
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
/// `workspace` (demo/live), `notify` (on/off), `told-tray` (present once the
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
        .title("Signed out of Service Road")
        .body("New-ticket alerts are paused. Open Service Road and sign in to turn them back on.")
        .show();
}

/// Called by the Wire watcher once a tickets check works again.
#[tauri::command]
fn wire_signed_in(app: AppHandle) {
    app.state::<Shell>().told_signed_out.store(false, Ordering::Relaxed);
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
fn is_live_page(u: &Url) -> bool {
    u.scheme() == "https" && u.host_str() == Some("solutions.serviceroad.ca")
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
fn init_script(target: &Url, first_run: bool) -> String {
    let target_json = serde_json::to_string(target.as_str()).unwrap();
    let ops_hosts_json = serde_json::to_string(OPS_HOSTS).unwrap();
    format!(
        r#"(() => {{
  if (window.top !== window) return;
  const TARGET = {target_json};
  window.__SR_DESKTOP__ = {{ target: TARGET, firstRun: {first_run} }};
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
  // The Wire watcher runs on the Ops app wherever the window is: the start
  // address, or the other workspace reached from inside the app.
  const OPS_HOSTS = {ops_hosts_json};
  if (location.origin !== new URL(TARGET).origin && !(location.protocol === 'https:' && OPS_HOSTS.includes(location.hostname))) return;

  const KEY = 'sr-desktop:wire-seen';
  const EVERY_MS = 30000;
  const invoke = (cmd, args) => window.__TAURI_INTERNALS__ ? window.__TAURI_INTERNALS__.invoke(cmd, args) : Promise.resolve();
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
      const fresh = list.filter(t => !known.has(t.id));
      seen = ids.concat(seen.filter(id => !ids.includes(id))).slice(0, 2000);
      localStorage.setItem(KEY, JSON.stringify(seen));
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

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main(app);
        }))
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![wire_new, wire_signed_out, wire_signed_in, choose_workspace])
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
            app.manage(Shell {
                target: target.clone(),
                notify: AtomicBool::new(notify_on),
                told_about_tray: AtomicBool::new(read_setting(&handle, "told-tray").is_some()),
                told_signed_out: AtomicBool::new(false),
            });

            // Main window: native Windows 11 title bar (keeps Snap Layouts),
            // Mica backdrop behind it, light theme to match the Ops app.
            #[cfg_attr(not(target_os = "windows"), allow(unused_mut))]
            let mut builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title("Service Road")
                .inner_size(1600.0, 960.0)
                // Small enough for a 1366x768 laptop, or 1920x1080 at 150%.
                .min_inner_size(960.0, 600.0)
                .center()
                .visible(false)
                .theme(Some(tauri::Theme::Light))
                // Keep the Wire watcher's timer running while the window is
                // closed to the menu bar (macOS 14+; no effect elsewhere).
                .background_throttling(tauri::utils::config::BackgroundThrottlingPolicy::Disabled)
                .initialization_script(init_script(&target, first_run))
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
                            let _ = handle.opener().open_url(u.as_str(), None::<&str>);
                            false
                        }
                    }
                });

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
                                "New tickets will still notify you. Quit from the Service Road icon in the menu bar."
                            } else {
                                "New tickets will still notify you. Quit from the Service Road icon in the taskbar tray."
                            };
                            let _ = handle
                                .notification()
                                .builder()
                                .title("Service Road is still running")
                                .body(body)
                                .show();
                        }
                    }
                });
            }

            // Tray icon and menu.
            let open = MenuItem::with_id(app, "open", "Open Service Road", true, None::<&str>)?;
            let notify = CheckMenuItem::with_id(app, "notify", "Notify me about new tickets", true, notify_on, None::<&str>)?;
            // With --url or SR_URL set, the address is fixed for this run and
            // a restart would land on it again, so the switch is greyed out.
            let ws_live = CheckMenuItem::with_id(app, "ws-live", "My workspace (solutions.serviceroad.ca)", can_switch, can_switch && !on_demo, None::<&str>)?;
            let ws_demo = CheckMenuItem::with_id(app, "ws-demo", "Northbound demo (sample data)", can_switch, can_switch && on_demo, None::<&str>)?;
            let reload = MenuItem::with_id(app, "reload", "Reload", true, None::<&str>)?;
            let browser = MenuItem::with_id(app, "browser", "Open in browser", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit Service Road", true, None::<&str>)?;
            let sep1 = PredefinedMenuItem::separator(app)?;
            let sep2 = PredefinedMenuItem::separator(app)?;
            let sep3 = PredefinedMenuItem::separator(app)?;
            let menu = Menu::with_items(app, &[&open, &notify, &sep1, &ws_live, &ws_demo, &sep2, &reload, &browser, &sep3, &quit])?;
            app.manage(WorkspaceTicks { live: ws_live.clone(), demo: ws_demo.clone() });

            let notify_item = notify.clone();
            TrayIconBuilder::with_id("main")
                .icon(app.default_window_icon().cloned().expect("app icon missing"))
                .tooltip("Service Road")
                .menu(&menu)
                // Mac menu bar icons open their menu on click; on Windows a
                // left click opens the window and a right click the menu.
                .show_menu_on_left_click(cfg!(target_os = "macos"))
                .on_menu_event(move |app, ev| match ev.id().as_ref() {
                    "open" => show_main(app),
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
                    "ws-live" => switch_workspace(app, Workspace::Live),
                    "ws-demo" => switch_workspace(app, Workspace::Demo),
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
        .expect("error while starting Service Road")
        .run(|app, ev| {
            // Mac: clicking the Dock icon after closing the window brings it
            // back (the app keeps running so notifications keep coming).
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = ev {
                show_main(app);
            }
            let _ = (app, ev);
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_page_is_only_the_live_host_over_https() {
        assert!(is_live_page(&Url::parse("https://solutions.serviceroad.ca/login").unwrap()));
        assert!(!is_live_page(&Url::parse("http://solutions.serviceroad.ca/").unwrap()));
        assert!(!is_live_page(&Url::parse("https://demo.serviceroad.ca/try").unwrap()));
        assert!(!is_live_page(&Url::parse("https://solutions.serviceroad.ca.evil.com/").unwrap()));
    }

    #[test]
    fn override_wins_then_saved_then_demo() {
        let o = Url::parse("http://localhost:8792/").unwrap();
        assert_eq!(target_url(Some(&o), Some(Workspace::Live)), o);
        assert_eq!(target_url(None, Some(Workspace::Live)).as_str(), "https://solutions.serviceroad.ca/");
        assert_eq!(target_url(None, None).as_str(), DEMO_URL);
    }

    #[test]
    fn init_script_carries_first_run_and_ops_hosts() {
        let s = init_script(&Url::parse(DEMO_URL).unwrap(), true);
        assert!(s.contains("firstRun: true"));
        assert!(s.contains("\"solutions.serviceroad.ca\""));
        assert!(init_script(&Url::parse(LIVE_URL).unwrap(), false).contains("firstRun: false"));
    }
}
