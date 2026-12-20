//! Device tools the Ops server can relay to this computer. Phase 1 starts with
//! listing folders and reading plain-text files; spreadsheets, PDFs, Word
//! files and `file_write` follow (see docs/pro-phase1-plan.md, section 4).

use std::io::Read;
use std::path::Path;
use std::time::UNIX_EPOCH;

use serde::Serialize;

use crate::paths::{check, reopen_matches, Denied, Want};
use crate::policy::ResolvedPolicy;

pub const MAX_LIST: usize = 500;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct FileEntry {
    pub path: String,
    pub name: String,
    pub is_folder: bool,
    pub bytes: u64,
    pub modified_ms: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Listing {
    pub folder: String,
    pub entries: Vec<FileEntry>,
    /// True when the folder had more than `MAX_LIST` entries. The model is
    /// told, so it narrows the request instead of guessing.
    pub truncated: bool,
}

/// One folder level. Hidden entries (dot files, `desktop.ini`, `~$` Office
/// lock files) and entries that would fail the policy are left out; blocked
/// subfolders are not even named.
pub fn files_list(policy: &ResolvedPolicy, folder: &Path) -> Result<Listing, Denied> {
    let c = check(policy, folder, Want::List)?;
    reopen_matches(&c)?;
    let rd = std::fs::read_dir(&c.path).map_err(|e| Denied::Io(e.to_string()))?;
    let mut entries = Vec::new();
    let mut truncated = false;
    for de in rd.flatten() {
        let name = de.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || name.starts_with("~$") || name.eq_ignore_ascii_case("desktop.ini") {
            continue;
        }
        let p = de.path();
        let Ok(md) = std::fs::metadata(&p) else { continue };
        let ok = if md.is_dir() {
            check(policy, &p, Want::List).is_ok()
        } else {
            check(policy, &p, Want::Read).is_ok()
        };
        if !ok {
            continue;
        }
        if entries.len() == MAX_LIST {
            truncated = true;
            break;
        }
        entries.push(FileEntry {
            path: p.to_string_lossy().to_string(),
            name,
            is_folder: md.is_dir(),
            bytes: if md.is_dir() { 0 } else { md.len() },
            modified_ms: md
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0),
        });
    }
    entries.sort_by(|a, b| b.is_folder.cmp(&a.is_folder).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(Listing { folder: c.path.to_string_lossy().to_string(), entries, truncated })
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct TextFile {
    pub path: String,
    pub text: String,
    pub bytes: u64,
    /// sha256 of the file's bytes, for the audit log.
    pub sha256: String,
}

/// Reads a .csv, .txt or .md file the policy allows. Other types have their own
/// readers (coming next).
pub fn file_read_text(policy: &ResolvedPolicy, file: &Path) -> Result<TextFile, Denied> {
    let c = check(policy, file, Want::Read)?;
    let ext = c.path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if !matches!(ext.as_str(), "csv" | "txt" | "md") {
        return Err(Denied::Io(format!("Reading .{ext} files isn't built yet.")));
    }
    reopen_matches(&c)?;
    let mut bytes = Vec::new();
    std::fs::File::open(&c.path)
        .and_then(|f| f.take(policy.max_bytes + 1).read_to_end(&mut bytes))
        .map_err(|e| match e.raw_os_error() {
            // ERROR_SHARING_VIOLATION / ERROR_LOCK_VIOLATION: Excel has it open.
            Some(32) | Some(33) if cfg!(windows) => Denied::Io("Another program (often Excel) has that file open. Close it or save a copy, then ask again.".into()),
            _ => Denied::Io(e.to_string()),
        })?;
    if bytes.len() as u64 > policy.max_bytes {
        return Err(Denied::TooLarge { size_mb: bytes.len() as u64 / (1024 * 1024), limit_mb: policy.max_bytes / (1024 * 1024) });
    }
    // Strip a UTF-8 byte-order mark (Excel's "CSV UTF-8" adds one). Older
    // Excel CSVs are Windows-1252; decode those byte by byte rather than fail.
    let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF][..]).unwrap_or(&bytes);
    let text = match std::str::from_utf8(body) {
        Ok(s) => s.to_string(),
        Err(_) => body.iter().map(|&b| cp1252(b)).collect(),
    };
    use sha2::{Digest, Sha256};
    Ok(TextFile {
        path: c.path.to_string_lossy().to_string(),
        sha256: hex::encode(Sha256::digest(&bytes)),
        bytes: bytes.len() as u64,
        text,
    })
}

fn cp1252(b: u8) -> char {
    const HI: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8D}', 'Ž', '\u{8F}',
        '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9D}', 'ž', 'Ÿ',
    ];
    match b {
        0x80..=0x9F => HI[(b - 0x80) as usize],
        _ => b as char,
    }
}

/// What `file_write_csv` saved, for the confirm card and the audit log.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Written {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
}

/// Saves a new .csv from rows the model sent. Call only after the person has
/// confirmed the card. Never overwrites: `check(.., Want::Create)` refuses an
/// existing name. Writes a temp file in the same folder, then renames, so a
/// crash never leaves half a file. Cells that start with `=`, `+`, `-` or `@`
/// get a leading apostrophe so Excel shows them as text instead of running
/// them as formulas.
pub fn file_write_csv(policy: &ResolvedPolicy, file: &Path, rows: &[Vec<String>]) -> Result<Written, Denied> {
    let c = check(policy, file, Want::Create)?;
    if c.path.extension().map(|e| !e.eq_ignore_ascii_case("csv")).unwrap_or(true) {
        return Err(Denied::Io("Use file_write_csv for .csv files only.".into()));
    }
    let mut out = String::from("\u{FEFF}"); // Excel opens UTF-8 CSVs correctly with a BOM.
    for row in rows {
        let line: Vec<String> = row.iter().map(|cell| csv_cell(cell)).collect();
        out.push_str(&line.join(","));
        out.push_str("\r\n");
    }
    if out.len() as u64 > policy.max_bytes {
        return Err(Denied::TooLarge { size_mb: out.len() as u64 / (1024 * 1024), limit_mb: policy.max_bytes / (1024 * 1024) });
    }
    let dir = c.path.parent().ok_or(Denied::NotAllowed)?;
    let tmp = dir.join(format!(".sr-{}.tmp", std::process::id()));
    std::fs::write(&tmp, out.as_bytes()).map_err(|e| Denied::Io(e.to_string()))?;
    // Re-check right before the rename: the name must still be free and the
    // folder must still be where the policy said.
    let still_ok = check(policy, &c.path, Want::Create).map(|again| again.path == c.path);
    if !matches!(still_ok, Ok(true)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(still_ok.err().unwrap_or(Denied::NotAllowed));
    }
    if let Err(e) = std::fs::hard_link(&tmp, &c.path).or_else(|_| std::fs::rename(&tmp, &c.path)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(Denied::Io(e.to_string()));
    }
    let _ = std::fs::remove_file(&tmp);
    use sha2::{Digest, Sha256};
    Ok(Written { path: c.path.to_string_lossy().to_string(), bytes: out.len() as u64, sha256: hex::encode(Sha256::digest(out.as_bytes())) })
}

fn csv_cell(s: &str) -> String {
    let s = if s.starts_with(['=', '+', '-', '@']) && s.parse::<f64>().is_err() { format!("'{s}") } else { s.to_string() };
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s
    }
}
