//! Tool servers that run on this computer (local MCP): which program a server starts, which files and folders its code is
//! in, and whether OSMO could change any of it.
//!
//! A command OSMO runs is held to one folder. A tool server is not: it runs with everything the person can do. So its code
//! must never sit where OSMO may change files, or OSMO could write what it isn't allowed to run. `at_risk` answers that, and
//! `print` tells whether what was allowed is still what is there. Neither can see what a program downloads by itself.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::desk::Desk;
use crate::paths::norm_starts_with;

/// The programs that may be named without saying where they are.
pub const RUNNERS: [&str; 8] = ["npx", "uvx", "node", "python3", "python", "docker", "bunx", "deno"];
const PROJECT: [&str; 12] = ["package.json", "pyproject.toml", "setup.py", "requirements.txt", "uv.lock", "deno.json", "deno.jsonc", "cargo.toml", "go.mod", "gemfile", "dockerfile", ".git"];
/// Can be settings or a server's own notebook. They count for where the code sits, but a server saves to its own, so a change
/// in one is no reason to ask again. OSMO can't have made it: `at_risk` comes first.
const EITHER: [&str; 5] = ["json", "yaml", "yml", "toml", "xml"];
/// What follows one of these is the folder a program is started from.
const FOLDER_FLAGS: [&str; 7] = ["--directory", "--project", "--prefix", "--cwd", "--root-dir", "-C", "--dir"];
/// Files a server works on, never code it runs. They change all the time.
const DATA: [&str; 23] = ["jsonl", "db", "sqlite", "sqlite3", "duckdb", "csv", "tsv", "xlsx", "xls", "xlsm", "docx", "doc", "pdf", "txt", "md", "rtf", "log", "png", "jpg", "jpeg", "pptx", "parquet", "mbox"];
/// Settings that name folders code is loaded from.
const CODE_ENV: [&str; 9] = ["PYTHONPATH", "PYTHONHOME", "NODE_PATH", "NODE_OPTIONS", "RUBYLIB", "PERL5LIB", "PYTHONSTARTUP", "DENO_DIR", "UV_PROJECT"];

/// The program a command starts: a full path, or a runner found where programs are installed.
pub fn program(command: &str) -> Result<PathBuf, String> {
    let c = command.trim();
    let p = Path::new(c);
    if p.is_absolute() {
        return if p.is_file() { Ok(p.to_path_buf()) } else { Err(format!("There is no program at {c}.")) };
    }
    if c.contains(['/', '\\']) || !RUNNERS.contains(&c) {
        return Err(format!("Give the full path of the program, starting with {}. Only {} can be named on their own.", if cfg!(windows) { "a drive" } else { "/" }, RUNNERS.join(", ")));
    }
    installed(c).ok_or_else(|| format!("{c} isn't installed on this computer."))
}
/// A program by its name alone, where programs are installed.
pub fn installed(name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains(['/', '\\']) {
        return None;
    }
    let ends: &[&str] = if cfg!(windows) { &[".exe", ".cmd", ".bat"] } else { &[""] };
    std::env::split_paths(&crate::command::path_var()).flat_map(|d| ends.iter().map(move |e| d.join(format!("{name}{e}")))).find(|p| p.is_absolute() && p.is_file())
}

/// Splits a line of arguments the way a terminal does: spaces between, quotes keep together. Nothing is expanded.
pub fn split(line: &str) -> Result<Vec<String>, String> {
    let (mut out, mut cur, mut open, mut has) = (Vec::new(), String::new(), None::<char>, false);
    let mut it = line.chars().peekable();
    while let Some(c) = it.next() {
        match (open, c) {
            (Some(q), c) if c == q => open = None,
            (None, '"' | '\'') => {
                open = Some(c);
                has = true;
            }
            // Windows paths are full of these, so there only a quote can be escaped.
            (o, '\\') if o != Some('\'') && it.peek().is_some_and(|n| matches!(n, '"' | '\\') || (!cfg!(windows) && o.is_none())) => {
                cur.push(it.next().unwrap_or('\\'));
                has = true;
            }
            (None, c) if c.is_whitespace() => {
                if has {
                    out.push(std::mem::take(&mut cur));
                }
                has = false;
            }
            (_, c) => {
                cur.push(c);
                has = true;
            }
        }
    }
    if open.is_some() {
        return Err("A quote in the arguments isn't closed.".into());
    }
    if has {
        out.push(cur);
    }
    Ok(out)
}
/// A command as it would be typed, so each argument can be told from the next.
pub fn shown(command: &str, args: &[String]) -> String {
    let one = |s: &str| if s.is_empty() || s.chars().any(|c| c.is_whitespace() || "\"'\\$`;&|<>()*?".contains(c)) && !(cfg!(windows) && !s.contains([' ', '"'])) { format!("\"{}\"", s.replace('"', "\\\"")) } else { s.to_string() };
    std::iter::once(one(command)).chain(args.iter().map(|a| one(a))).collect::<Vec<_>>().join(" ")
}

fn ext(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}
fn is_project(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|r| r.flatten().any(|e| PROJECT.contains(&e.file_name().to_string_lossy().to_ascii_lowercase().as_str())))
}
/// Full paths in one argument: all of it, what follows an =, or a word inside a longer line.
fn paths_in(arg: &str) -> Vec<PathBuf> {
    let plain = |s: &str| PathBuf::from(s.strip_prefix("file://").unwrap_or(s));
    let real = |p: &PathBuf| p.is_absolute() && p.exists();
    for whole in [Some(arg), arg.split_once('=').map(|x| x.1)].into_iter().flatten().map(plain) {
        if real(&whole) {
            return vec![whole];
        }
    }
    let mut v: Vec<PathBuf> = std::env::split_paths(arg).filter(real).collect();
    v.extend(arg.split(|c: char| c.is_whitespace() || "'\"=;,&|()".contains(c)).map(plain).filter(real));
    v
}

/// Where a server's code is.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Code {
    pub files: Vec<PathBuf>,
    pub folders: Vec<PathBuf>,
}
impl Code {
    fn add(&mut self, p: PathBuf, sure: bool) {
        let list = if p.is_dir() {
            if !sure && !is_project(&p) {
                return; // a folder it works on, not one it runs from
            }
            &mut self.folders
        } else if !sure && DATA.contains(&ext(&p).as_str()) {
            return;
        } else {
            &mut self.files
        };
        if !list.contains(&p) {
            list.push(p);
        }
    }
    /// From the settings a server is given: only the ones that name code.
    pub fn from_env<'a>(env: impl IntoIterator<Item = (&'a String, &'a String)>) -> Code {
        let mut c = Code::default();
        for (k, v) in env {
            let sure = CODE_ENV.contains(&k.to_ascii_uppercase().as_str());
            for p in paths_in(v) {
                c.add(p, sure);
            }
        }
        c
    }
    pub fn of(program: &Path, args: &[String], env: &Code) -> Code {
        let mut c = env.clone();
        c.add(program.to_path_buf(), true);
        for (i, a) in args.iter().enumerate() {
            let flagged = a.split_once('=').map(|x| x.0).or_else(|| i.checked_sub(1).map(|j| args[j].as_str())).is_some_and(|f| FOLDER_FLAGS.contains(&f));
            for p in paths_in(a) {
                let folder = p.is_dir();
                c.add(p, flagged && folder);
            }
        }
        c
    }

    /// The first part of this code that sits where OSMO may change files.
    pub fn at_risk(&self, desk: &Desk) -> Option<PathBuf> {
        let home = dirs::home_dir().and_then(|h| dunce::canonicalize(h).ok());
        let real = |p: &Path| dunce::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        for f in &self.files {
            // A link can be changed where it is as well as where it points.
            let link = f.parent().map(real).and_then(|d| f.file_name().map(|n| d.join(n)));
            for p in link.into_iter().chain([real(f)]) {
                if desk.may_change(&p) {
                    return Some(f.clone());
                }
                let Some(near) = p.parent() else { continue };
                let up = |d: &&Path| home.as_deref() != Some(*d) && d.parent().is_some();
                let root = near.ancestors().take_while(up).find(|d| is_project(d)).or(Some(near).filter(up));
                if let Some(r) = root.filter(|r| desk.may_change(r) || desk.may_change_inside(r)) {
                    return Some(r.to_path_buf());
                }
            }
        }
        self.folders.iter().find(|d| {
            let r = real(d);
            desk.may_change(&r) || desk.may_change_inside(&r) || home.as_ref().is_some_and(|h| norm_starts_with(h, &r))
        }).cloned()
    }
}

/// What was allowed to run: the command, the names of its settings, and what its own files hold right now.
pub fn print(command: &str, args: &[String], env_names: &[String], code: &Code) -> String {
    let mut h = Sha256::new();
    h.update(serde_json::to_vec(&(command, args, env_names)).unwrap_or_default());
    for f in &code.files {
        h.update(f.to_string_lossy().as_bytes());
        // A runner is the computer's own program and gets updates of its own.
        if EITHER.contains(&ext(f).as_str()) || RUNNERS.contains(&f.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default().as_str()) {
            continue;
        }
        match std::fs::metadata(f) {
            Ok(m) if m.len() <= 64 * 1024 * 1024 => h.update(std::fs::read(f).map(|b| Sha256::digest(&b).to_vec()).unwrap_or_default()),
            Ok(m) => h.update(format!("{} {:?}", m.len(), m.modified().ok()).as_bytes()),
            Err(_) => h.update(b"gone"),
        }
    }
    hex::encode(h.finalize())
}
