//! Set up from this computer (slice 1, Rylee 2026-12-20).
//!
//! The Ops setup assistant asks for a folder with `computer_pick`: the app
//! shows the system's own folder chooser, and the folder the person picks
//! becomes a read-only grant until they pick another or quit. Nothing is read
//! by picking: the app lists the files (names and sizes) for the page's
//! review card. `computer_read` then hands over one file the person ticked
//! (base64),
//! by its path inside that folder. The checks are in `sr_agent::scan`: inside
//! the folder only, links not followed, system folders and password or key
//! files refused, reading types only, 40 MB. Each grant and each read goes in
//! the hash-chained audit queue in the app's data folder.
//!
//! Only the Ops pages in the main window can call these
//! (capabilities/ops-remote.json), and every grant starts with the person's
//! own click in a native dialog, the same bargain as a browser's folder input.

use std::sync::Mutex;

use serde::Serialize;
use serde_json::json;
use sr_agent::audit::AuditQueue;
use sr_agent::scan;
use sr_agent::ResolvedPolicy;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;

#[derive(Default)]
pub struct Grant(Mutex<Option<ResolvedPolicy>>);

#[derive(Serialize)]
pub struct Picked {
    name: String,
    files: Vec<scan::Found>,
    truncated: bool,
}

/// The one log this app writes. Setup reads several files at once: two writers that each opened the file would give
/// their lines the same number and break the chain.
static LOG: std::sync::Mutex<Option<AuditQueue>> = std::sync::Mutex::new(None);

pub fn audit(app: &AppHandle, kind: &str, data: serde_json::Value) -> Result<(), String> {
    let dir = app.path().app_data_dir().map_err(|e| format!("The app's data folder is missing: {e}"))?;
    write_log(&LOG, &dir.join("audit").join("device.jsonl"), kind, data)
}

fn write_log(log: &std::sync::Mutex<Option<AuditQueue>>, path: &std::path::Path, kind: &str, data: serde_json::Value) -> Result<(), String> {
    let device = std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_else(|_| "this computer".into());
    let mut held = log.lock().unwrap_or_else(|e| e.into_inner());
    if held.is_none() || !path.exists() {
        *held = Some(AuditQueue::open_or_restart(path, &device).map_err(|e| format!("The action log on this computer can't be opened: {e}"))?);
    }
    if let Err(e) = held.as_mut().expect("opened above").append(kind, data) {
        *held = None; // read it again from the disk next time
        return Err(format!("The action log on this computer can't be written: {e}"));
    }
    Ok(())
}

/// The folder chooser. `None` when the person cancels.
#[tauri::command]
pub async fn computer_pick(app: AppHandle, grant: State<'_, Grant>) -> Result<Option<Picked>, String> {
    // Debug builds only: a test run names the folder instead of clicking the dialog.
    #[cfg(debug_assertions)]
    let test_pick = std::env::var("SR_TEST_PICK_FOLDER").ok().filter(|v| !v.is_empty()).map(std::path::PathBuf::from);
    #[cfg(not(debug_assertions))]
    let test_pick: Option<std::path::PathBuf> = None;
    let folder = match test_pick {
        Some(p) => Some(p),
        None => {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let mut d = app.dialog().file().set_title("Choose the folder OSMO may look through");
            if let Some(w) = app.get_webview_window("main") {
                d = d.set_parent(&w);
            }
            if let Some(home) = dirs_home() {
                d = d.set_directory(home);
            }
            d.pick_folder(move |p| {
                let _ = tx.send(p);
            });
            match rx.await.map_err(|_| "The folder chooser closed unexpectedly.".to_string())? {
                Some(p) => Some(p.into_path().map_err(|e| format!("That folder can't be opened: {e}"))?),
                None => None,
            }
        }
    };
    let Some(folder) = folder else { return Ok(None) };
    let policy = scan::grant(&folder).map_err(|e| e.to_string())?;
    let w = scan::walk(&policy).map_err(|e| e.to_string())?;
    audit(&app, "folder_granted", json!({ "folder": w.root, "files": w.files.len(), "truncated": w.truncated, "access": "read" }))?;
    *grant.0.lock().map_err(|_| "Try again.".to_string())? = Some(policy);
    Ok(Some(Picked { name: w.name, files: w.files, truncated: w.truncated }))
}

/// One ticked file, by its path inside the picked folder, as base64. A page
/// on a remote address talks to the app over postMessage, where raw bytes
/// arrive as a JSON list of numbers (three to four times the size, found in
/// the first walk 2026-12-20); base64 is a third larger and decodes exactly.
#[tauri::command]
pub fn computer_read(app: AppHandle, grant: State<'_, Grant>, rel: String) -> Result<String, String> {
    let policy = grant.0.lock().map_err(|_| "Try again.".to_string())?.clone().ok_or("Pick the folder again: the app was restarted or another folder was picked.")?;
    match scan::read(&policy, &rel) {
        Ok(b) => {
            audit(&app, "file_read", json!({ "file": b.rel, "bytes": b.bytes.len(), "sha256": b.sha256, "for": "setup" }))?;
            use base64::Engine;
            Ok(base64::engine::general_purpose::STANDARD.encode(&b.bytes))
        }
        Err(e) => {
            audit(&app, "file_refused", json!({ "file": rel, "why": e.to_string() }))?;
            Err(e.to_string())
        }
    }
}

fn dirs_home() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(std::path::PathBuf::from)
}

#[cfg(test)]
mod log_tests {
    use super::*;

    #[test]
    fn files_read_at_the_same_time_keep_one_unbroken_log() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit/device.jsonl");
        let log = std::sync::Mutex::new(None);
        std::thread::scope(|s| {
            for t in 0..8 {
                let (log, path) = (&log, &path);
                s.spawn(move || (0..25).for_each(|n| write_log(log, path, "file_read", serde_json::json!({ "t": t, "n": n })).unwrap()));
            }
        });
        assert_eq!(sr_agent::audit::verify(&path).unwrap().0, 200);
    }
}
