//! The company's folder policy, as served by Ops (`GET /api/agent/policy`),
//! and its resolution to real folders on this computer.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::paths::{is_system_folder, norm_starts_with};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Access {
    Read,
    ReadWrite,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FolderRule {
    /// A path, optionally starting with a placeholder such as `%DOCUMENTS%`.
    pub path: String,
    pub access: Access,
}

/// The policy as the owner wrote it in Ops. JSON on the wire.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Policy {
    pub version: u64,
    pub folders: Vec<FolderRule>,
    #[serde(default)]
    pub blocked: Vec<String>,
    /// Lower-case extensions without the dot, e.g. `["xlsx", "csv", "pdf"]`.
    pub file_types: Vec<String>,
    pub max_file_mb: u64,
}

/// Placeholder names to real folders. `Placeholders::for_this_computer()`
/// uses the operating system's known folders, which on Windows follow
/// OneDrive redirection of Documents and Desktop.
#[derive(Debug, Clone, Default)]
pub struct Placeholders(pub BTreeMap<String, PathBuf>);

impl Placeholders {
    pub fn for_this_computer() -> Self {
        let mut m = BTreeMap::new();
        let mut put = |k: &str, v: Option<PathBuf>| {
            if let Some(v) = v {
                m.insert(k.to_string(), v);
            }
        };
        put("%DOCUMENTS%", dirs::document_dir());
        put("%DESKTOP%", dirs::desktop_dir());
        put("%DOWNLOADS%", dirs::download_dir());
        put("%HOME%", dirs::home_dir());
        Placeholders(m)
    }

    fn expand(&self, raw: &str) -> Result<PathBuf, String> {
        let raw = raw.trim();
        if let Some(rest) = raw.strip_prefix('%') {
            let Some(end) = rest.find('%') else {
                return Err(format!("{raw}: unfinished placeholder"));
            };
            let key = format!("%{}%", &rest[..end]);
            let Some(base) = self.0.get(&key.to_ascii_uppercase()) else {
                return Err(format!("{raw}: {key} is not a folder this computer has"));
            };
            let tail = rest[end + 1..].trim_start_matches(['/', '\\']);
            return Ok(if tail.is_empty() { base.clone() } else { base.join(tail) });
        }
        Ok(PathBuf::from(raw))
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedFolder {
    pub rule: String,
    pub root: PathBuf,
    pub access: Access,
}

/// The policy with every folder resolved to a real, canonical path on this
/// computer. Folders that could not be resolved are left out and listed in
/// `problems`, which the Ask window shows to the person (never silently).
#[derive(Debug, Clone)]
pub struct ResolvedPolicy {
    pub version: u64,
    pub folders: Vec<ResolvedFolder>,
    pub blocked: Vec<PathBuf>,
    pub file_types: Vec<String>,
    pub max_bytes: u64,
    pub problems: Vec<String>,
}

impl ResolvedPolicy {
    pub fn resolve(p: &Policy, ph: &Placeholders) -> ResolvedPolicy {
        let mut problems = Vec::new();
        let mut folders = Vec::new();
        for f in &p.folders {
            match ph.expand(&f.path).and_then(|raw| canonical_dir(&raw)) {
                Ok(root) if is_system_folder(&root) => {
                    problems.push(format!("{}: system folders can't be shared with the assistant", f.path))
                }
                Ok(root) => folders.push(ResolvedFolder { rule: f.path.clone(), root, access: f.access }),
                Err(e) => problems.push(e),
            }
        }
        let mut blocked = Vec::new();
        for b in &p.blocked {
            match ph.expand(b) {
                // A blocked folder that doesn't exist yet is still blocked:
                // keep the expanded path so it applies if it is created later.
                Ok(raw) => blocked.push(dunce::canonicalize(&raw).unwrap_or(raw)),
                Err(e) => problems.push(format!("blocked {e}")),
            }
        }
        // A folder that sits entirely inside a blocked folder is useless and
        // confusing; report it.
        folders.retain(|f| {
            let inside = blocked.iter().any(|b| norm_starts_with(&f.root, b));
            if inside {
                problems.push(format!("{}: inside a blocked folder", f.rule));
            }
            !inside
        });
        ResolvedPolicy {
            version: p.version,
            folders,
            blocked,
            file_types: p.file_types.iter().map(|t| t.trim_start_matches('.').to_ascii_lowercase()).collect(),
            max_bytes: p.max_file_mb.saturating_mul(1024 * 1024),
            problems,
        }
    }
}

fn canonical_dir(raw: &Path) -> Result<PathBuf, String> {
    if !raw.is_absolute() {
        return Err(format!("{}: needs a full path", raw.display()));
    }
    let c = dunce::canonicalize(raw).map_err(|e| format!("{}: {}", raw.display(), plain_io(&e)))?;
    if !c.is_dir() {
        return Err(format!("{}: not a folder", raw.display()));
    }
    Ok(c)
}

pub(crate) fn plain_io(e: &std::io::Error) -> &'static str {
    match e.kind() {
        std::io::ErrorKind::NotFound => "not found (is the drive connected?)",
        std::io::ErrorKind::PermissionDenied => "Windows or macOS won't let this app open it",
        _ => "can't be opened",
    }
}
