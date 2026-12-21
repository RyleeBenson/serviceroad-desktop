//! Is this path one the assistant may touch? Every device tool goes through
//! `check` first, and opens the file through `reopen_matches` right before
//! use, so a junction or symlink swapped in between is caught.

use std::path::{Component, Path, PathBuf};

use crate::policy::{plain_io, Access, ResolvedPolicy};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want {
    /// List a folder's contents.
    List,
    /// Read an existing file.
    Read,
    /// Create a new file. The file must not exist yet; phase 1 never overwrites.
    Create,
}

/// Why a path was refused. Each one reads as a plain sentence for the person
/// and for the audit log.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Denied {
    #[error("Give the full path, starting from a drive or a shared folder.")]
    NotAbsolute,
    #[error("\"{0}\" isn't a name Windows allows for a file or folder.")]
    BadName(String),
    #[error("That isn't in a folder your company has shared with the assistant.")]
    NotAllowed,
    #[error("Your company has blocked that folder.")]
    Blocked,
    #[error("System folders are off limits.")]
    SystemFolder,
    #[error("The assistant can only read and save these file types: {0}.")]
    FileType(String),
    #[error("That file is {size_mb} MB; the limit is {limit_mb} MB.")]
    TooLarge { size_mb: u64, limit_mb: u64 },
    #[error("That folder is shared read-only.")]
    ReadOnly,
    #[error("A file with that name is already there. Pick another name.")]
    Exists,
    #[error("Not found.")]
    NotFound,
    #[error("Expected a folder.")]
    NotAFolder,
    #[error("Expected a file.")]
    NotAFile,
    #[error("{0}")]
    Io(String),
}

/// A path that passed the policy, with what was decided about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    /// Canonical path (for Create: canonical parent joined with the new name).
    pub path: PathBuf,
    /// The policy folder rule that allowed it, for the audit log.
    pub rule: String,
    pub access: Access,
}

pub fn check(policy: &ResolvedPolicy, requested: &Path, want: Want) -> Result<Checked, Denied> {
    if !requested.is_absolute() {
        return Err(Denied::NotAbsolute);
    }
    for c in requested.components() {
        match c {
            Component::ParentDir => return Err(Denied::NotAllowed),
            Component::Normal(n) => check_name(&n.to_string_lossy())?,
            _ => {}
        }
    }

    let path = match want {
        Want::Create => {
            let name = requested.file_name().ok_or(Denied::NotAFile)?;
            let parent = requested.parent().ok_or(Denied::NotAllowed)?;
            let parent = canonical(parent)?;
            if !parent.is_dir() {
                return Err(Denied::NotAFolder);
            }
            let p = parent.join(name);
            if p.symlink_metadata().is_ok() {
                return Err(Denied::Exists);
            }
            p
        }
        _ => canonical(requested)?,
    };

    if is_system_folder(&path) {
        return Err(Denied::SystemFolder);
    }
    if policy.blocked.iter().any(|b| norm_starts_with(&path, b)) {
        return Err(Denied::Blocked);
    }
    // The most specific matching folder decides (a read-only subfolder of a
    // read-write share stays read-only).
    let folder = policy
        .folders
        .iter()
        .filter(|f| norm_starts_with(&path, &f.root))
        .max_by_key(|f| f.root.components().count())
        .ok_or(Denied::NotAllowed)?;

    match want {
        Want::List => {
            if !path.is_dir() {
                return Err(Denied::NotAFolder);
            }
        }
        Want::Read | Want::Create => {
            let ext = path
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if !policy.file_types.iter().any(|t| *t == ext) {
                return Err(Denied::FileType(policy.file_types.join(", ")));
            }
            if want == Want::Read {
                let md = std::fs::metadata(&path).map_err(|e| Denied::Io(plain_io(&e).into()))?;
                if !md.is_file() {
                    return Err(Denied::NotAFile);
                }
                if md.len() > policy.max_bytes {
                    return Err(Denied::TooLarge {
                        size_mb: md.len().div_ceil(1024 * 1024),
                        limit_mb: policy.max_bytes / (1024 * 1024),
                    });
                }
            } else if folder.access != Access::ReadWrite {
                return Err(Denied::ReadOnly);
            }
        }
    }

    Ok(Checked { path, rule: folder.rule.clone(), access: folder.access })
}

/// Right before opening: the path must still resolve to the same place. Closes
/// the gap where a folder is swapped for a junction after `check` passed.
pub fn reopen_matches(checked: &Checked) -> Result<(), Denied> {
    let now = canonical(&checked.path)?;
    if now == checked.path {
        Ok(())
    } else {
        Err(Denied::NotAllowed)
    }
}

pub(crate) fn canonical(p: &Path) -> Result<PathBuf, Denied> {
    dunce::canonicalize(p).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => Denied::NotFound,
        _ => Denied::Io(plain_io(&e).into()),
    })
}

/// Names Windows refuses or treats specially. Checked on every platform so a
/// policy behaves the same on a Mac used for development.
pub(crate) fn check_name(n: &str) -> Result<(), Denied> {
    let bad = || Err(Denied::BadName(n.to_string()));
    // Alternate data streams (file.txt:hidden) and other reserved characters.
    if n.chars().any(|c| matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*') || (c as u32) < 32) {
        return bad();
    }
    if n.ends_with('.') || n.ends_with(' ') {
        return bad();
    }
    let stem = n.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        return bad();
    }
    Ok(())
}

/// Component-wise prefix test. Case-insensitive on Windows and macOS, whose
/// default file systems ignore case, so `documents\hr` can't slip past a block
/// on `Documents\HR`.
pub(crate) fn norm_starts_with(path: &Path, prefix: &Path) -> bool {
    let fold = cfg!(any(windows, target_os = "macos"));
    let mut a = path.components();
    for p in prefix.components() {
        match a.next() {
            Some(x) if eq_component(&x, &p, fold) => {}
            _ => return false,
        }
    }
    true
}

fn eq_component(a: &Component, b: &Component, fold: bool) -> bool {
    let (a, b) = (a.as_os_str().to_string_lossy(), b.as_os_str().to_string_lossy());
    if fold {
        a.to_lowercase() == b.to_lowercase()
    } else {
        a == b
    }
}

/// Folders the assistant never touches, whatever the policy says.
pub(crate) fn is_system_folder(p: &Path) -> bool {
    // Moving a file into the bin is deleting it, and that has its own level and its own question.
    if p.components().any(|c| is_bin(&c.as_os_str().to_string_lossy())) {
        return true;
    }
    if cloud_folders().iter().any(|c| norm_starts_with(p, c)) {
        return false;
    }
    system_folders().iter().any(|s| norm_starts_with(p, s)) || other_profile(p) || home_settings(p)
}

/// The Trash or Recycle Bin, on this disk or any drive plugged in.
fn is_bin(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n == ".trash" || n == ".trashes" || n.starts_with(".trash-") || n == "$recycle.bin"
}

/// Test builds only (SR_TEST_WHOLE_ROOT): a made-up computer that stands in for this one, so a whole-computer walk
/// never lists the real files. Always none in a release.
pub fn test_computer() -> Option<PathBuf> {
    if !cfg!(debug_assertions) {
        return None;
    }
    std::env::var_os("SR_TEST_WHOLE_ROOT").and_then(|p| dunce::canonicalize(p).ok())
}

/// Dropbox, OneDrive, Google Drive and iCloud Drive keep a company's files
/// under the Mac's Library folder. Those are the person's files, not the system's.
pub(crate) fn cloud_folders() -> Vec<PathBuf> {
    if !cfg!(target_os = "macos") || test_computer().is_some() {
        return Vec::new();
    }
    let Some(h) = dirs::home_dir() else { return Vec::new() };
    vec![h.join("Library/CloudStorage"), h.join("Library/Mobile Documents/com~apple~CloudDocs")]
}

/// Another person's files on a shared computer.
fn other_profile(p: &Path) -> bool {
    let Some(home) = dirs::home_dir() else { return false };
    let Some(all) = home.parent().filter(|a| a.components().count() > 1) else { return false };
    if !norm_starts_with(p, all) || norm_starts_with(p, &home) {
        return false;
    }
    match p.components().nth(all.components().count()) {
        Some(c) => !matches!(c.as_os_str().to_string_lossy().to_ascii_lowercase().as_str(), "shared" | "public"),
        None => false,
    }
}

/// `~/.ssh`, `~/.aws`, `~/.zshrc`: where sign-ins and start-up scripts live.
fn home_settings(p: &Path) -> bool {
    let Some(home) = dirs::home_dir() else { return false };
    norm_starts_with(p, &home)
        && p.components().nth(home.components().count()).is_some_and(|c| c.as_os_str().to_string_lossy().starts_with('.'))
}

pub(crate) fn system_folders() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = Vec::new();
    #[cfg(windows)]
    {
        for var in ["SystemRoot", "ProgramFiles", "ProgramFiles(x86)", "ProgramData", "APPDATA", "LOCALAPPDATA"] {
            if let Some(x) = std::env::var_os(var) {
                v.push(dunce::canonicalize(&x).unwrap_or_else(|_| PathBuf::from(x)));
            }
        }
    }
    #[cfg(not(windows))]
    {
        for s in ["/System", "/Library", "/usr", "/bin", "/sbin", "/etc", "/private/etc", "/Applications"] {
            v.push(PathBuf::from(s));
        }
        if let Some(h) = dirs::home_dir() {
            v.push(h.join("Library"));
            v.push(h.join(".ssh"));
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_names() {
        for n in ["CON", "nul.txt", "com1", "LPT9.csv", "a.txt:secret", "trailing.", "trailing ", "a|b"] {
            assert!(check_name(n).is_err(), "{n} should be refused");
        }
        for n in ["Fuel Nov.xlsx", "COM10.csv", "console.txt", "report.v2.docx"] {
            assert!(check_name(n).is_ok(), "{n} should be allowed");
        }
    }
}
