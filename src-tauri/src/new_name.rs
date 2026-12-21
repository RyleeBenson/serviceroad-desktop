//! Mac only. The updater swaps the app in place and keeps its file name, so a
//! copy that was installed as "Service Road.app" would go on showing that name
//! in Finder and the Dock. The first start of a renamed version moves it to
//! "OSMOSIS.app" beside itself and opens it from there. Sign-in and settings
//! belong to the app identifier, which hasn't changed.

use std::path::{Path, PathBuf};
use std::process::Command;

const OLD: &str = "Service Road.app";
const NEW: &str = "OSMOSIS.app";

/// Where this copy should move to, if it still has the old name and nothing
/// is already there. A copy the person renamed themselves is left alone.
fn target(exe: &Path) -> Option<(PathBuf, PathBuf)> {
    let app = exe.ancestors().nth(3)?;
    if app.file_name()? != OLD || !exe.starts_with(app.join("Contents/MacOS")) {
        return None;
    }
    let new = app.with_file_name(NEW);
    // symlink_metadata: a broken link still counts as something being there.
    std::fs::symlink_metadata(&new).is_err().then(|| (app.to_path_buf(), new))
}

/// True when the renamed copy is opening and this one should stop. Any failure
/// leaves the old name in place and the app starts as usual.
pub fn take() -> bool {
    let Some((old, new)) = std::env::current_exe().ok().and_then(|e| target(&e)) else { return false };
    if let Err(e) = std::fs::rename(&old, &new) {
        eprintln!("Kept the old app name: {e}");
        return false;
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let mut open = Command::new("/usr/bin/open");
    open.arg("-n").arg(&new);
    if !args.is_empty() {
        open.arg("--args").args(args);
    }
    if open.status().is_ok_and(|s| s.success()) {
        return true;
    }
    let _ = std::fs::rename(&new, &old);
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_old_name_moves_and_never_over_another_app() {
        let d = tempfile::tempdir().unwrap();
        let exe = |n: &str| d.path().join(n).join("Contents/MacOS/serviceroad-desktop");
        assert_eq!(target(&exe(OLD)), Some((d.path().join(OLD), d.path().join(NEW))));
        assert_eq!(target(&exe(NEW)), None);
        assert_eq!(target(&exe("My Service Road.app")), None);
        assert_eq!(target(Path::new("/usr/local/bin/serviceroad-desktop")), None);
        std::fs::create_dir(d.path().join(NEW)).unwrap();
        assert_eq!(target(&exe(OLD)), None);
    }
}
