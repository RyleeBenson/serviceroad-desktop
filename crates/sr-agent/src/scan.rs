//! Set up from this computer (slice 1, 2026-12-20).
//!
//! The person picks a folder in the system's own folder chooser (their
//! Desktop, Documents, a shared drive). That one folder becomes a read-only
//! grant for this run of the app: `walk` lists what is in it, the Ops page
//! sorts and shows the list, the person ticks what may be read, and only then
//! does `read` hand over a file. Every read goes through `paths::check`, so a
//! path that leaves the folder, a link swapped in, a system folder or a type
//! the setup assistant doesn't read is refused here, whatever the page asks.
//!
//! Password and key files are refused by name here as well as on the page and
//! on the server: they never leave the computer, in any mode.

use std::io::Read;
use std::path::{Path, PathBuf};

use regex::Regex;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::paths::{check, is_system_folder, reopen_matches, Denied, Want};
use crate::policy::{Access, ResolvedFolder, ResolvedPolicy};

/// A folder is walked this far and no further (the page says so).
pub const WALK_MAX: usize = 5000;
/// Larger files are listed but never read. Photos are shrunk on the page.
pub const READ_MAX_BYTES: u64 = 40 * 1024 * 1024;
/// The kinds of file the setup assistant reads (worker/src/ops/folderscan.ts READ).
pub const READ_TYPES: &[&str] = &[
    "xlsx", "xlsm", "csv", "tsv", "pdf", "docx", "eml", "txt", "md", "text", "jpg", "jpeg", "png", "webp", "gif", "heic", "heif",
];

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Found {
    /// Path inside the picked folder, with `/` between folders on every system.
    pub rel: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Walk {
    pub name: String,
    pub root: String,
    pub files: Vec<Found>,
    /// True when the folder held more than `WALK_MAX` files.
    pub truncated: bool,
}

/// The grant for one picked folder: read only, the reading types, 40 MB.
pub fn grant(root: &Path) -> Result<ResolvedPolicy, Denied> {
    let root = dunce::canonicalize(root).map_err(|_| Denied::NotFound)?;
    if !root.is_dir() {
        return Err(Denied::NotAFolder);
    }
    if is_system_folder(&root) {
        return Err(Denied::SystemFolder);
    }
    Ok(ResolvedPolicy {
        version: 0,
        folders: vec![ResolvedFolder { rule: root.to_string_lossy().to_string(), root, access: Access::Read }],
        blocked: Vec::new(),
        file_types: READ_TYPES.iter().map(|s| s.to_string()).collect(),
        max_bytes: READ_MAX_BYTES,
        problems: Vec::new(),
    })
}

/// Folders a computer fills with its own files. Same list as the page's skipDir.
fn skip_dir(name: &str) -> bool {
    name.starts_with('.')
        || matches!(
            name.to_ascii_lowercase().as_str(),
            "node_modules" | "appdata" | "library" | "$recycle.bin" | "system volume information" | "__macosx" | "program files" | "program files (x86)" | "windows" | "applications"
        )
}

/// Every file under the granted folder, folders first-level-first. Links are
/// not followed (a link could point anywhere), hidden files are left out.
pub fn walk(policy: &ResolvedPolicy) -> Result<Walk, Denied> {
    let root = &policy.folders.first().ok_or(Denied::NotAllowed)?.root;
    let c = check(policy, root, Want::List)?;
    reopen_matches(&c)?;
    let mut files = Vec::new();
    let mut truncated = false;
    let mut todo: Vec<(PathBuf, String)> = vec![(c.path.clone(), String::new())];
    'outer: while let Some((dir, rel)) = todo.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        let mut subdirs = Vec::new();
        for de in entries {
            let name = de.file_name().to_string_lossy().to_string();
            let Ok(md) = de.path().symlink_metadata() else { continue };
            if md.file_type().is_symlink() {
                continue;
            }
            let child = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
            if md.is_dir() {
                if !skip_dir(&name) && !is_system_folder(&de.path()) {
                    subdirs.push((de.path(), child));
                }
            } else if md.is_file() && !name.starts_with('.') {
                if files.len() == WALK_MAX {
                    truncated = true;
                    break 'outer;
                }
                files.push(Found { rel: child, bytes: md.len() });
            }
        }
        // Popped from the end: push in reverse so folders are walked in name order.
        todo.extend(subdirs.into_iter().rev());
    }
    let name = c.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| c.path.to_string_lossy().to_string());
    Ok(Walk { name, root: c.path.to_string_lossy().to_string(), files, truncated })
}

/// Looks like passwords, logins or keys, by name. Same rules as the page
/// (folderscan.ts SECRET_NAME, SECRET_EXT, SECRET_FILE).
pub fn secret_name(name: &str) -> bool {
    use std::sync::OnceLock;
    static RE: OnceLock<[Regex; 3]> = OnceLock::new();
    let [file, ext, words] = RE.get_or_init(|| {
        [
            Regex::new(r"(?i)^(id_rsa|id_ed25519|id_ecdsa|\.env(\..*)?|\.npmrc|\.netrc|credentials|known_hosts)$").unwrap(),
            Regex::new(r"(?i)\.(kdbx|kdb|1pif|1pux|agilekeychain|opvault|pem|key|p12|pfx|ppk|asc|gpg|keystore|jks|ovpn)$").unwrap(),
            Regex::new(r"(?i)\b(pass ?words?|passwd|pwds?|passcodes?|logins?|log-?ins|credentials?|secrets?|2fa|recovery codes?|backup codes?|keychain|private keys?|seed phrase)\b").unwrap(),
        ]
    });
    let stem = Regex::new(r"\.[^.]+$").unwrap().replace(name, "");
    let stem = Regex::new(r"[_\-.]+").unwrap().replace_all(&stem, " ");
    file.is_match(name) || ext.is_match(name) || words.is_match(&stem)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Bytes {
    pub rel: String,
    pub bytes: Vec<u8>,
    pub sha256: String,
}

/// One file the person ticked, by its path inside the granted folder.
pub fn read(policy: &ResolvedPolicy, rel: &str) -> Result<Bytes, Denied> {
    let root = &policy.folders.first().ok_or(Denied::NotAllowed)?.root;
    if rel.is_empty() || rel.starts_with('/') || rel.starts_with('\\') || rel.contains('\\') {
        return Err(Denied::NotAllowed);
    }
    let name = rel.rsplit('/').next().unwrap_or(rel);
    if secret_name(name) {
        return Err(Denied::Io("That looks like a file of passwords or keys. It is never read and never leaves this computer.".into()));
    }
    let mut p = root.clone();
    for part in rel.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err(Denied::NotAllowed);
        }
        p.push(part);
    }
    let c = check(policy, &p, Want::Read)?;
    reopen_matches(&c)?;
    let mut bytes = Vec::new();
    std::fs::File::open(&c.path)
        .and_then(|f| f.take(policy.max_bytes + 1).read_to_end(&mut bytes))
        .map_err(|e| match e.raw_os_error() {
            Some(32) | Some(33) if cfg!(windows) => Denied::Io("Another program (often Excel) has that file open. Close it, then try again.".into()),
            _ => Denied::Io(e.to_string()),
        })?;
    if bytes.len() as u64 > policy.max_bytes {
        return Err(Denied::TooLarge { size_mb: bytes.len() as u64 / (1024 * 1024), limit_mb: policy.max_bytes / (1024 * 1024) });
    }
    Ok(Bytes { rel: rel.to_string(), sha256: hex::encode(Sha256::digest(&bytes)), bytes })
}
