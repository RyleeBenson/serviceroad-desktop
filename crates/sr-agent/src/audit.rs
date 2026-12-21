//! Local audit queue: an append-only JSON-lines file in the app data folder
//! that holds events until they are uploaded to Ops, where the owner reads
//! them. Each line carries the hash of the line before it, so a gap or an
//! edit is detected when the server (or `verify`) checks the chain.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Entry {
    pub seq: u64,
    /// Milliseconds since 1970-01-01 UTC.
    pub at_ms: u64,
    pub device: String,
    /// e.g. `tool.call`, `confirm.answer`, `policy.loaded`. See the plan, section 6.
    pub kind: String,
    pub data: Value,
    pub prev: String,
    pub hash: String,
}

#[derive(Debug, thiserror::Error)]
pub enum AuditError {
    #[error("audit log at {path}: {source}")]
    Io { path: PathBuf, source: std::io::Error },
    #[error("audit log line {line} is not valid: {msg}")]
    Corrupt { line: u64, msg: String },
    #[error("audit log chain breaks at entry {seq}")]
    Broken { seq: u64 },
}

pub struct AuditQueue {
    path: PathBuf,
    device: String,
    next_seq: u64,
    last_hash: String,
}

impl AuditQueue {
    /// Opens (or creates) the queue and checks the whole chain. A broken chain
    /// is an error, not something to paper over: the caller must report it.
    pub fn open(path: &Path, device: &str) -> Result<Self, AuditError> {
        let (next_seq, last_hash) = if path.exists() { verify(path)? } else { (0, GENESIS.to_string()) };
        Ok(Self { path: path.to_path_buf(), device: device.to_string(), next_seq, last_hash })
    }

    /// Opens the queue. A log that no longer adds up (a power cut half way through a line, or an edit) is set aside under
    /// a new name, never deleted, and the new log's first entry says which file, its hash and what was wrong with it.
    /// Without this, one damaged line would shut the computer off for good.
    pub fn open_or_restart(path: &Path, device: &str) -> Result<Self, AuditError> {
        let wrong = match Self::open(path, device) {
            Err(e @ (AuditError::Corrupt { .. } | AuditError::Broken { .. })) => e.to_string(),
            other => return other,
        };
        let io = |source| AuditError::Io { path: path.to_path_buf(), source };
        let old = std::fs::read(path).map_err(io)?;
        let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
        let aside = path.with_file_name(format!("{}-damaged-{at}.jsonl", path.file_stem().unwrap_or_default().to_string_lossy()));
        std::fs::rename(path, &aside).map_err(io)?;
        let mut q = Self::open(path, device)?;
        q.append("log_restarted", serde_json::json!({ "kept_as": aside.file_name().map(|n| n.to_string_lossy().to_string()), "sha256": hex::encode(Sha256::digest(&old)), "why": wrong }))?;
        Ok(q)
    }

    pub fn append(&mut self, kind: &str, data: Value) -> Result<Entry, AuditError> {
        let at_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let mut e = Entry {
            seq: self.next_seq,
            at_ms,
            device: self.device.clone(),
            kind: kind.to_string(),
            data,
            prev: self.last_hash.clone(),
            hash: String::new(),
        };
        e.hash = hash_of(&e);
        let line = serde_json::to_string(&e).expect("audit entry serializes");
        let io = |source| AuditError::Io { path: self.path.clone(), source };
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(io)?;
        }
        let mut f = OpenOptions::new().create(true).append(true).open(&self.path).map_err(io)?;
        writeln!(f, "{line}").map_err(io)?;
        f.sync_data().map_err(io)?;
        self.next_seq += 1;
        self.last_hash = e.hash.clone();
        Ok(e)
    }
}

/// Hash of everything in the entry except `hash` itself, over a canonical
/// form (object keys sorted at every level, no spaces) so the Ops server can
/// recompute it and key order never matters. sha256, hex.
pub fn hash_of(e: &Entry) -> String {
    let body = serde_json::json!({
        "seq": e.seq, "at_ms": e.at_ms, "device": e.device, "kind": e.kind, "data": e.data, "prev": e.prev,
    });
    let mut s = String::new();
    canonical(&body, &mut s);
    hex::encode(Sha256::digest(s.as_bytes()))
}

fn canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String((*k).clone()).to_string());
                out.push(':');
                canonical(&m[*k], out);
            }
            out.push('}');
        }
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical(x, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// Checks the chain from the start. Returns the next sequence number and the
/// last hash.
pub fn verify(path: &Path) -> Result<(u64, String), AuditError> {
    let f = File::open(path).map_err(|source| AuditError::Io { path: path.to_path_buf(), source })?;
    let mut prev = GENESIS.to_string();
    let mut seq = 0u64;
    for (i, line) in BufReader::new(f).lines().enumerate() {
        let line = line.map_err(|source| AuditError::Io { path: path.to_path_buf(), source })?;
        if line.trim().is_empty() {
            continue;
        }
        let e: Entry = serde_json::from_str(&line)
            .map_err(|err| AuditError::Corrupt { line: i as u64 + 1, msg: err.to_string() })?;
        if e.seq != seq || e.prev != prev || hash_of(&e) != e.hash {
            return Err(AuditError::Broken { seq });
        }
        prev = e.hash;
        seq += 1;
    }
    Ok((seq, prev))
}
