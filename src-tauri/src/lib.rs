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

const LIVE_URL: &str = "https://solutions.serviceroad.ca";
/// Northbound Field Services: the made-up demo company with sample data.
const DEMO_URL: &str = "https://demo.serviceroad.ca/try";

/// Hosts that stay inside the app window. Everything else opens in the
/// default browser.
const APP_HOSTS: &[&str] = &[
    "solutions.serviceroad.ca",
    "demo.serviceroad.ca",
    "localhost",
    "127.0.0.1",
    "tauri.localhost",
];

struct Shell {
    target: Url,
    notify: AtomicBool,
    told_about_tray: AtomicBool,
}

/// Which Ops server to load: `--url <address>` on the command line, then the
/// `SR_URL` environment variable, then the workspace picked in the tray menu
/// (saved in the app's config folder), then the live workspace.
fn target_url(saved: Option<Workspace>) -> Url {
    let mut args = std::env::args().skip(1);
    let mut from_arg = None;
    while let Some(a) = args.next() {
        if a == "--url" {
            from_arg = args.next();
        } else if let Some(v) = a.strip_prefix("--url=") {
            from_arg = Some(v.to_string());
        }
    }
    let raw = from_arg
        .or_else(|| std::env::var("SR_URL").ok())
        .unwrap_or_else(|| saved.unwrap_or(Workspace::Live).url().to_string());
    match Url::parse(&raw) {
        Ok(u) if u.scheme() == "https" || u.scheme() == "http" => u,
        _ => panic!("Not a web address: {raw}. Use something like https://solutions.serviceroad.ca or http://localhost:8792"),
    }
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

fn workspace_file(app: &AppHandle) -> Option<std::path::PathBuf> {
    app.path().app_config_dir().ok().map(|d| d.join("workspace"))
}

fn load_workspace(app: &AppHandle) -> Option<Workspace> {
    match std::fs::read_to_string(workspace_file(app)?).ok()?.trim() {
        "demo" => Some(Workspace::Demo),
        "live" => Some(Workspace::Live),
        _ => None,
    }
}

/// Saves the choice and restarts, so the window, loading screen and ticket
/// watcher all start clean on the new address.
fn switch_workspace(app: &AppHandle, ws: Workspace) {
    if let Some(f) = workspace_file(app) {
        if let Some(dir) = f.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(f, if ws == Workspace::Demo { "demo" } else { "live" });
    }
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
fn init_script(target: &Url) -> String {
    let target_json = serde_json::to_string(target.as_str()).unwrap();
    format!(
        r#"(() => {{
  if (window.top !== window) return;
  const TARGET = {target_json};
  window.__SR_DESKTOP__ = {{ target: TARGET }};
  if (location.protocol === 'tauri:' || location.hostname === 'tauri.localhost') return;
  if (location.origin !== new URL(TARGET).origin) return;

  const KEY = 'sr-desktop:wire-seen';
  const EVERY_MS = 30000;
  const load = () => {{ try {{ return JSON.parse(localStorage.getItem(KEY) || 'null'); }} catch {{ return null; }} }};
  let seen = load();

  async function check() {{
    try {{
      const r = await fetch('/api/ops/tickets', {{ credentials: 'same-origin', headers: {{ accept: 'application/json' }} }});
      if (!r.ok) return; // signed out, or this role can't read tickets
      const data = await r.json();
      const list = Array.isArray(data.tickets) ? data.tickets : [];
      const ids = list.map(t => t.id);
      if (!Array.isArray(seen)) {{ seen = ids; localStorage.setItem(KEY, JSON.stringify(ids)); return; }}
      const known = new Set(seen);
      const fresh = list.filter(t => !known.has(t.id));
      seen = ids.concat(seen.filter(id => !ids.includes(id))).slice(0, 2000);
      localStorage.setItem(KEY, JSON.stringify(seen));
      if (fresh.length && window.__TAURI_INTERNALS__) {{
        await window.__TAURI_INTERNALS__.invoke('wire_new', {{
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
        .invoke_handler(tauri::generate_handler![wire_new])
        .setup(move |app| {
            let handle = app.handle().clone();
            let saved = load_workspace(&handle);
            let target = target_url(saved);
            let on_demo = target.host_str() == Some("demo.serviceroad.ca");
            app.manage(Shell {
                target: target.clone(),
                notify: AtomicBool::new(true),
                told_about_tray: AtomicBool::new(false),
            });

            // Main window: native Windows 11 title bar (keeps Snap Layouts),
            // Mica backdrop behind it, light theme to match the Ops app.
            #[cfg_attr(not(target_os = "windows"), allow(unused_mut))]
            let mut builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title("Service Road")
                .inner_size(1600.0, 960.0)
                .min_inner_size(1100.0, 700.0)
                .center()
                .theme(Some(tauri::Theme::Light))
                .initialization_script(&init_script(&target))
                .on_navigation({
                    let handle = handle.clone();
                    move |u| {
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
                            let _ = handle
                                .notification()
                                .builder()
                                .title("Service Road is still running")
                                .body("New tickets will still notify you. Quit from the tray icon.")
                                .show();
                        }
                    }
                });
            }

            // Tray icon and menu.
            let open = MenuItem::with_id(app, "open", "Open Service Road", true, None::<&str>)?;
            let notify = CheckMenuItem::with_id(app, "notify", "Notify me about new tickets", true, true, None::<&str>)?;
            let ws_live = CheckMenuItem::with_id(app, "ws-live", "My workspace (solutions.serviceroad.ca)", true, !on_demo, None::<&str>)?;
            let ws_demo = CheckMenuItem::with_id(app, "ws-demo", "Northbound demo (sample data)", true, on_demo, None::<&str>)?;
            let reload = MenuItem::with_id(app, "reload", "Reload", true, None::<&str>)?;
            let browser = MenuItem::with_id(app, "browser", "Open in browser", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit Service Road", true, None::<&str>)?;
            let sep1 = PredefinedMenuItem::separator(app)?;
            let sep2 = PredefinedMenuItem::separator(app)?;
            let sep3 = PredefinedMenuItem::separator(app)?;
            let menu = Menu::with_items(app, &[&open, &notify, &sep1, &ws_live, &ws_demo, &sep2, &reload, &browser, &sep3, &quit])?;

            let notify_item = notify.clone();
            TrayIconBuilder::with_id("main")
                .icon(app.default_window_icon().cloned().expect("app icon missing"))
                .tooltip("Service Road")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(move |app, ev| match ev.id().as_ref() {
                    "open" => show_main(app),
                    "notify" => {
                        let on = notify_item.is_checked().unwrap_or(true);
                        app.state::<Shell>().notify.store(on, Ordering::Relaxed);
                    }
                    "reload" => {
                        if let Some(w) = app.get_webview_window("main") {
                            let _ = w.eval("location.reload()");
                        }
                        show_main(app);
                    }
                    "browser" => {
                        let url = app.state::<Shell>().target.to_string();
                        let _ = app.opener().open_url(url, None::<&str>);
                    }
                    "ws-live" => switch_workspace(app, Workspace::Live),
                    "ws-demo" => switch_workspace(app, Workspace::Demo),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, ev| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = ev {
                        show_main(tray.app_handle());
                    }
                })
                .build(app)?;

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running Service Road");
}
