//! Mac downloads that can't freeze the window.
//!
//! WebKit asks for write access to a download's destination on the app's
//! main thread. When that destination is in ~/Downloads, macOS may first ask
//! the person whether Service Road can use their Downloads folder, and WebKit
//! waits for the answer with the window frozen. On 2026-12-13 nobody was at
//! the Mac when that question came up, the screen locked, and the app stopped
//! answering until it was quit (docs/review-checks/0000137.md).
//!
//! So WebKit now saves into the app's own cache folder, which macOS never
//! asks about, and a background thread moves the finished file to Downloads.
//! If macOS asks about Downloads then, only that thread waits: the window
//! keeps working, and a notification says what macOS is waiting for. If the
//! move can't be done, the file stays where it is and Finder shows it.
//!
//! Windows doesn't use this: WebView2 has its own download bar and no such
//! question.

use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Mutex,
    },
    time::Duration,
};

use tauri::{webview::DownloadEvent, AppHandle, Manager, Runtime, Webview};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;

/// Files WebKit is saving into the cache folder, by download address. A list
/// per address, oldest first, since the same export can be downloaded twice.
#[derive(Default)]
pub struct Staged(Mutex<HashMap<String, VecDeque<PathBuf>>>);

static NEXT: AtomicU64 = AtomicU64::new(0);

/// How long a move may wait before the notification about macOS's question.
const ASKING_AFTER: Duration = Duration::from_secs(8);

/// The `on_download` handler for every window.
pub fn handle<R: Runtime>(webview: Webview<R>, event: DownloadEvent<'_>) -> bool {
    let app = webview.app_handle();
    match event {
        DownloadEvent::Requested { url, destination } => {
            // WebKit's suggested name; wry has already numbered it if a file
            // of that name is in Downloads.
            let name = destination
                .file_name()
                .map(|n| n.to_os_string())
                .unwrap_or_else(|| "download".into());
            let dir = match stage_dir(app) {
                Ok(d) => d,
                Err(e) => {
                    // Without a cache folder, fall back to WebKit's own
                    // choice: the old behaviour, which works when macOS
                    // already allows Downloads.
                    eprintln!("download: no cache folder ({e}); saving straight to {}", destination.display());
                    return true;
                }
            };
            let staged = dir.join(name);
            *destination = staged.clone();
            if let Some(s) = app.try_state::<Staged>() {
                s.0.lock().unwrap().entry(url.to_string()).or_default().push_back(staged);
            }
            true
        }
        DownloadEvent::Finished { url, success, .. } => {
            let staged = app
                .try_state::<Staged>()
                .and_then(|s| {
                    let mut map = s.0.lock().unwrap();
                    let list = map.get_mut(url.as_str())?;
                    let first = list.pop_front();
                    if list.is_empty() {
                        map.remove(url.as_str());
                    }
                    first
                });
            let Some(staged) = staged else { return true };
            if success {
                let app = app.clone();
                std::thread::spawn(move || deliver(&app, staged));
            } else if let Some(dir) = staged.parent() {
                let _ = std::fs::remove_dir_all(dir);
            }
            true
        }
        _ => true,
    }
}

/// A new, empty folder for one download inside the app's cache folder, so the
/// file keeps its own name even when two downloads share one.
fn stage_dir<R: Runtime>(app: &AppHandle<R>) -> std::io::Result<PathBuf> {
    let base = app
        .path()
        .app_cache_dir()
        .map_err(|e| std::io::Error::other(e.to_string()))?
        .join("downloads");
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let dir = base.join(format!("{stamp}-{}", NEXT.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Where finished files go: Downloads, or SR_DOWNLOAD_DIR for tests.
fn target_dir<R: Runtime>(app: &AppHandle<R>) -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("SR_DOWNLOAD_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(d));
    }
    app.path().download_dir().ok()
}

/// Background thread: move the finished file into Downloads. Only this
/// thread ever touches Downloads, so a question from macOS can't freeze the
/// window.
fn deliver<R: Runtime>(app: &AppHandle<R>, staged: PathBuf) {
    let Some(target) = target_dir(app) else {
        kept_here(app, &staged, "Service Road couldn't find your Downloads folder.");
        return;
    };
    let name = staged.file_name().map(|n| n.to_os_string()).unwrap_or_else(|| "download".into());
    let (tx, rx) = mpsc::channel();
    {
        let staged = staged.clone();
        let target = target.clone();
        std::thread::spawn(move || {
            let _ = tx.send(move_into(&staged, &target));
        });
    }
    let result = match rx.recv_timeout(ASKING_AFTER) {
        Ok(r) => r,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            notify(
                app,
                "Allow Service Road to use Downloads",
                &format!(
                    "{} is ready. macOS is asking whether Service Road may save to your Downloads folder: choose Allow to finish.",
                    name.to_string_lossy()
                ),
            );
            rx.recv().unwrap_or_else(|_| Err(std::io::Error::other("the move stopped")))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(std::io::Error::other("the move stopped")),
    };
    match result {
        Ok(saved) => {
            if let Some(dir) = staged.parent() {
                let _ = std::fs::remove_dir(dir);
            }
            let shown = saved.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let place = if std::env::var_os("SR_DOWNLOAD_DIR").is_some() { "the download folder" } else { "Downloads" };
            notify(app, "Download finished", &format!("{shown} is in {place}."));
        }
        Err(e) => {
            eprintln!("download: could not move {} to {} ({e})", staged.display(), target.display());
            kept_here(app, &staged, "macOS didn't let Service Road save to Downloads, so the file is in Finder instead.");
        }
    }
}

/// Moves `file` into `dir` under a name that's free there ("name (1).csv"
/// and so on), and returns where it went.
fn move_into(file: &Path, dir: &Path) -> std::io::Result<PathBuf> {
    let name = file.file_name().ok_or_else(|| std::io::Error::other("no file name"))?;
    let mut dest = dir.join(name);
    let stem = Path::new(name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = Path::new(name).extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let mut n = 1;
    while dest.try_exists()? {
        dest = dir.join(format!("{stem} ({n}){ext}"));
        n += 1;
    }
    match std::fs::rename(file, &dest) {
        Ok(()) => Ok(dest),
        Err(_) => {
            // Another volume: copy, then remove the cached copy.
            std::fs::copy(file, &dest)?;
            let _ = std::fs::remove_file(file);
            Ok(dest)
        }
    }
}

fn kept_here<R: Runtime>(app: &AppHandle<R>, staged: &Path, why: &str) {
    notify(app, "Download kept in Finder", why);
    let _ = app.opener().reveal_item_in_dir(staged);
}

fn notify<R: Runtime>(app: &AppHandle<R>, title: &str, body: &str) {
    let _ = app.notification().builder().title(title).body(body).show();
}

#[cfg(test)]
mod tests {
    use super::move_into;

    #[test]
    fn moves_and_numbers_clashing_names() {
        let root = std::env::temp_dir().join(format!("sr-dl-test-{}", std::process::id()));
        let (from, to) = (root.join("from"), root.join("to"));
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        for (i, want) in ["batch.csv", "batch (1).csv", "batch (2).csv"].iter().enumerate() {
            let f = from.join("batch.csv");
            std::fs::write(&f, format!("row {i}")).unwrap();
            let got = move_into(&f, &to).unwrap();
            assert_eq!(got, to.join(want));
            assert_eq!(std::fs::read_to_string(&got).unwrap(), format!("row {i}"));
            assert!(!f.exists());
        }
        let f = from.join("README");
        std::fs::write(&f, "x").unwrap();
        assert_eq!(move_into(&f, &to).unwrap(), to.join("README"));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
