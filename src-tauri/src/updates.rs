//! In-app updates (tauri-plugin-updater).
//!
//! The app looks for a new version 15 seconds after it starts and every 6
//! hours after that, and when the tray item "Check for updates…" is clicked.
//! A new version is downloaded in the background and checked against the
//! Service Road update key (the signature is always required; the public key
//! is in tauri.conf.json, the private key in Key Vault). Nothing installs
//! until the person says so: a notification, a "Restart to update" item in
//! the tray menu and a small bar in the window offer it, and "Later" keeps
//! working on the current version.
//!
//! Where the updates come from: `latest.json` on the latest GitHub release of
//! the public repo (scripts/make-latest-json.sh writes it at release time).

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};
use std::time::Duration;

use tauri::{menu::MenuItem, AppHandle, Manager, Webview, Wry};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::PRODUCT;

const FIRST_CHECK: Duration = Duration::from_secs(15);
const EVERY: Duration = Duration::from_secs(6 * 60 * 60);
const CHECK_LABEL: &str = "Check for updates…";

pub struct Updates {
    /// A downloaded, signature-checked update waiting for a restart.
    pending: Mutex<Option<(Update, Vec<u8>)>>,
    busy: AtomicBool,
    item: MenuItem<Wry>,
}

pub fn menu_item(app: &AppHandle) -> tauri::Result<MenuItem<Wry>> {
    MenuItem::with_id(app, "update", CHECK_LABEL, true, None::<&str>)
}

/// Registers the state and starts the background checks.
pub fn start(app: &AppHandle, item: MenuItem<Wry>) {
    app.manage(Updates { pending: Mutex::new(None), busy: AtomicBool::new(false), item });
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST_CHECK).await;
        loop {
            check(&app, false).await;
            tokio::time::sleep(EVERY).await;
        }
    });
}

/// The tray item: restart onto a waiting update, or check now.
pub fn tray_clicked(app: &AppHandle) {
    let ready = app.state::<Updates>().pending.lock().map(|p| p.is_some()).unwrap_or(false);
    if ready {
        restart_to_update(app);
    } else {
        let app = app.clone();
        tauri::async_runtime::spawn(async move { check(&app, true).await });
    }
}

/// `manual`: the person asked, so "up to date" and errors are told too.
pub async fn check(app: &AppHandle, manual: bool) {
    let state = app.state::<Updates>();
    let waiting = state.pending.lock().ok().and_then(|p| p.as_ref().map(|(u, _)| u.version.clone()));
    if let Some(v) = waiting {
        if manual {
            show_bar_everywhere(app, &v);
        }
        return;
    }
    if state.busy.swap(true, Ordering::Relaxed) {
        return;
    }
    let _ = state.item.set_text("Checking for updates…");
    let _ = state.item.set_enabled(false);

    let result: Result<Option<(Update, Vec<u8>)>, tauri_plugin_updater::Error> = async {
        match app.updater()?.check().await? {
            None => Ok(None),
            Some(u) => {
                let bytes = u.download(|_, _| {}, || {}).await?;
                Ok(Some((u, bytes)))
            }
        }
    }
    .await;

    state.busy.store(false, Ordering::Relaxed);
    let _ = state.item.set_enabled(true);
    match result {
        Ok(Some((u, bytes))) => {
            let v = u.version.clone();
            let _ = state.item.set_text(format!("Restart to update to {v}"));
            if let Ok(mut p) = state.pending.lock() {
                *p = Some((u, bytes));
            }
            let _ = app
                .notification()
                .builder()
                .title(format!("{PRODUCT} {v} is ready"))
                .body(format!("Restart {PRODUCT} to update. It takes a few seconds."))
                .show();
            show_bar_everywhere(app, &v);
        }
        Ok(None) => {
            let _ = state.item.set_text(CHECK_LABEL);
            if manual {
                let current = app.package_info().version.to_string();
                let _ = app
                    .notification()
                    .builder()
                    .title(format!("{PRODUCT} is up to date"))
                    .body(format!("You have the newest version, {current}."))
                    .show();
            }
        }
        Err(e) => {
            let _ = state.item.set_text(CHECK_LABEL);
            eprintln!("Update check failed: {e}");
            if manual {
                let _ = app
                    .notification()
                    .builder()
                    .title("Couldn't check for updates")
                    .body("Check the internet connection and try again from the OSMOSIS menu.")
                    .show();
            }
        }
    }
}

/// Installs the waiting update and starts the new version. On Windows the
/// installer takes over (a small progress window) and the app exits by
/// itself; on a Mac the app is replaced in place and restarted here.
pub fn restart_to_update(app: &AppHandle) {
    let state = app.state::<Updates>();
    let Some((u, bytes)) = state.pending.lock().ok().and_then(|mut p| p.take()) else { return };
    let _ = state.item.set_text("Updating…");
    let _ = state.item.set_enabled(false);
    match u.install(&bytes) {
        Ok(()) => app.restart(),
        Err(e) => {
            eprintln!("Update install failed: {e}");
            let _ = state.item.set_text(CHECK_LABEL);
            let _ = state.item.set_enabled(true);
            let _ = app
                .notification()
                .builder()
                .title("The update didn't install")
                .body("OSMOSIS keeps working on this version. Try again later from the OSMOSIS menu.")
                .show();
        }
    }
}

/// The "Restart now" button in the bar (ops-remote capability). It can only
/// install an update the app already downloaded and checked.
#[tauri::command]
pub fn update_restart(app: AppHandle) {
    restart_to_update(&app);
}

/// Called on every page load: a page that loads while an update waits shows
/// the bar again (unless "Later" was clicked in this window session).
pub fn on_page_load(webview: &Webview) {
    let app = webview.app_handle();
    let Some(state) = app.try_state::<Updates>() else { return };
    let waiting = state.pending.lock().ok().and_then(|p| p.as_ref().map(|(u, _)| u.version.clone()));
    if let Some(v) = waiting {
        let _ = webview.eval(bar_script(&v, false, crate::solid(app)));
    }
}

fn show_bar_everywhere(app: &AppHandle, version: &str) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.eval(bar_script(version, true, crate::solid(app)));
    }
}

/// A small bar in the bottom right corner, OSMOSIS dark colours. `force` shows it
/// even after "Later" (the person asked from the tray menu).
fn bar_script(version: &str, force: bool, solid: bool) -> String {
    let v = serde_json::to_string(version).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"(() => {{
  if (window.top !== window || !/^https?:$/.test(location.protocol)) return;
  const V = {v}, FORCE = {force}, SOLID = {solid};
  if (!FORCE && sessionStorage.getItem('sr-desktop:update-later') === V) return;
  const show = () => {{
    if (document.getElementById('sr-desktop-update')) return;
    const bar = document.createElement('div');
    bar.id = 'sr-desktop-update';
    bar.setAttribute('role', 'status');
    if (SOLID) bar.className = 'solid';
    bar.innerHTML = '<div class="t"><b>OSMOSIS ' + V.replace(/[^0-9A-Za-z.\-]/g, '') + ' is ready</b><span>Restart to update. It takes a few seconds.</span></div><button class="go" type="button">Restart now</button><button class="later" type="button">Later</button>';
    const css = document.createElement('style');
    css.textContent = `#sr-desktop-update{{position:fixed;right:20px;bottom:20px;z-index:2147483647;display:flex;align-items:center;gap:12px;max-width:440px;padding:14px 14px 14px 18px;background:linear-gradient(180deg,rgba(34,41,88,.89),rgba(15,19,45,.92));-webkit-backdrop-filter:blur(20px) saturate(1.6);backdrop-filter:blur(20px) saturate(1.6);color:#EEF0FA;border:0;border-radius:24px;box-shadow:inset 0 1px 0 rgba(214,221,255,.38),inset 0 0 0 .75px rgba(214,221,255,.16),inset 0 -14px 24px -18px rgba(120,138,255,.55),0 18px 44px -10px rgba(0,0,0,.5);font:14px/1.35 -apple-system,BlinkMacSystemFont,"Segoe UI",system-ui,sans-serif;animation:sr-up-in 200ms cubic-bezier(0.22,1,0.36,1)}}
#sr-desktop-update .t{{display:flex;flex-direction:column;gap:2px;flex:1}}#sr-desktop-update span{{color:#C3C9EA;font-size:13px}}
#sr-desktop-update button{{font:inherit;font-weight:600;border-radius:999px;padding:8px 14px;cursor:pointer;border:0;white-space:nowrap}}
#sr-desktop-update .go{{background:linear-gradient(180deg,#C6CEFF,#9DA9FF 55%,#8593F5);box-shadow:inset 0 1px 0 rgba(255,255,255,.8);color:#0C1238}}#sr-desktop-update .later{{background:transparent;color:#C3C9EA}}
[data-glass=off] #sr-desktop-update,#sr-desktop-update.solid{{background:#12152A;-webkit-backdrop-filter:none;backdrop-filter:none}}
@media (prefers-reduced-transparency:reduce),(prefers-contrast:more){{#sr-desktop-update{{background:#12152A;-webkit-backdrop-filter:none;backdrop-filter:none}}}}
#sr-desktop-update button:focus-visible{{outline:2px solid #9DA9FF;outline-offset:2px}}
@keyframes sr-up-in{{from{{opacity:0;transform:translateY(8px)}}to{{opacity:1;transform:none}}}}
@media (prefers-reduced-motion:reduce){{#sr-desktop-update{{animation:none}}}}`;
    bar.prepend(css);
    bar.querySelector('.go').addEventListener('click', e => {{
      e.currentTarget.textContent = 'Updating…'; e.currentTarget.disabled = true;
      const i = window.__TAURI_INTERNALS__;
      if (i) i.invoke('update_restart').catch(() => {{}});
    }});
    bar.querySelector('.later').addEventListener('click', () => {{
      sessionStorage.setItem('sr-desktop:update-later', V);
      bar.remove();
    }});
    document.body.appendChild(bar);
  }};
  if (document.body) show(); else document.addEventListener('DOMContentLoaded', show);
}})();"#
    )
}
