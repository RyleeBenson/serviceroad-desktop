//! Computer access: what Ask, setup and local builds may do on this computer.
//!
//! Two sides have to agree. The person at the computer picks the folders (or
//! the whole computer), a level for each, and whether to be asked. The
//! company's owner sets the most each member may grant; that arrives from the
//! server as `Limits` and is checked there too. The lower of the two decides.
//!
//! `judge` answers Go, Ask or No and changes nothing. `run` judges again right
//! before acting: if the file or the rules changed since the person said yes,
//! it stops. Password and key files are shut in every mode (secrets.rs).

use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::command::{self, Fence};
use crate::paths::{canonical, check_name, is_system_folder, norm_starts_with, Denied};
use crate::secrets;

const TEXT_MAX: u64 = 2 * 1024 * 1024;
const FILE_MAX: u64 = 20 * 1024 * 1024;
const TEXT_PAGE: usize = 60_000;
const LIST_MAX: usize = 500;
const FIND_MAX: usize = 200;
const FIND_TIME: Duration = Duration::from_secs(20);
const COPY_MAX: usize = 5000;
const SECRET: &str = "That looks like a file of passwords or keys. It is never opened or changed, and never leaves this computer.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// List, find and read.
    Look,
    /// Also make, edit, copy and move.
    Change,
    /// Also delete (to the bin) and run commands.
    Full,
}
impl Level {
    pub fn name(self) -> &'static str {
        match self {
            Level::Look => "Look only",
            Level::Change => "Look and change",
            Level::Full => "Full access",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FolderGrant {
    pub root: PathBuf,
    pub level: Level,
}

/// "Always allow", as the person answered it: one kind of action in one folder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Always {
    pub root: PathBuf,
    pub kind: Kind,
    /// For a command: exactly this one.
    #[serde(default)]
    pub command: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Look,
    Change,
    Delete,
    Run,
}

/// What the person at this computer chose. Kept on this computer.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rules {
    pub folders: Vec<FolderGrant>,
    /// Set when the person opened the whole computer, with its level.
    pub whole: Option<Level>,
    pub never: Vec<PathBuf>,
    /// Run without asking.
    pub skip: bool,
    pub always: Vec<Always>,
}

/// The most this member may grant, from the owner. Nothing until it arrives.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Limits {
    pub level: Option<Level>,
    pub may_skip: bool,
    pub whole: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "tool", rename_all = "snake_case")]
pub enum Call {
    List { path: String },
    Find { path: String, #[serde(default)] name: String, #[serde(default)] text: String },
    Read { path: String, #[serde(default)] from: usize },
    /// A new file. With `replace`, the whole of a text file that is there.
    Write { path: String, content: String, #[serde(default)] replace: bool },
    Edit { path: String, old: String, new: String },
    Folder { path: String },
    Copy { from: String, to: String },
    Move { from: String, to: String },
    Delete { path: String },
    Run { folder: String, command: String, #[serde(default)] seconds: u64 },
}

/// What would happen, in words and paths: shown on the card, then compared
/// with a fresh look right before acting.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Plan {
    pub kind: Kind,
    pub title: String,
    pub path: PathBuf,
    pub to: Option<PathBuf>,
    /// Before and after, or the command itself.
    pub detail: String,
    /// What was opened that this falls under.
    pub root: PathBuf,
    /// The folder an "always" answer covers, with what is inside it: where the change lands, never everything that is open.
    pub place: PathBuf,
    /// The file as it was when the person was asked.
    pub sha256: Option<String>,
    /// Can the person answer "always" to this one?
    pub can_always: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Go(Plan),
    Ask(Plan),
    No(Denied),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Seen {
    /// `~/Documents/Jobs.xlsx`, or the full path outside the home folder.
    pub path: String,
    pub bytes: u64,
    pub changed: u64,
    /// Passwords or keys, by name: shown, never read.
    pub shut: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Scan {
    pub files: Vec<Seen>,
    pub folders: usize,
    /// Every file passed on the way, readable or not.
    pub seen: usize,
    /// Folders this computer would not open.
    pub closed: usize,
    /// Software projects left out: their notes are about code, not the company. Picking one directly includes it.
    pub projects: usize,
    pub more: bool,
}

/// A path as people write it: `~/Desktop/Jobs.xlsx` on a Mac, the whole path on Windows, where nobody writes `~`.
pub fn short(p: &Path) -> String {
    if cfg!(windows) {
        return p.to_string_lossy().to_string();
    }
    let home = crate::paths::test_computer().or_else(|| dirs::home_dir().and_then(|h| dunce::canonicalize(h).ok()));
    match home.as_ref().and_then(|h| p.strip_prefix(h).ok()) {
        Some(r) if r.as_os_str().is_empty() => "~".into(),
        Some(r) => format!("~/{}", r.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/")),
        None => p.to_string_lossy().to_string(),
    }
}

pub struct Desk {
    pub rules: Rules,
    pub limits: Limits,
    /// Earlier versions of files this app changed, in the app's own folder.
    pub kept: PathBuf,
    pub scratch: PathBuf,
}

fn say<T>(s: impl Into<String>) -> Result<T, Denied> {
    Err(Denied::Io(s.into()))
}
fn io(e: std::io::Error) -> Denied {
    match e.raw_os_error() {
        Some(32) | Some(33) if cfg!(windows) => Denied::Io("Another program (often Excel) has that file open. Close it, then try again.".into()),
        _ if e.kind() == std::io::ErrorKind::PermissionDenied => Denied::Io("This computer won't let the app open that. On a Mac, check System Settings, Privacy & Security, Files and Folders.".into()),
        _ => Denied::Io(e.to_string()),
    }
}
fn sha(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}
fn leaf(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| p.to_string_lossy().to_string())
}

pub const BIN: &str = if cfg!(windows) { "Recycle Bin" } else { "Trash" };

/// The folder a file or folder sits in.
fn above(p: &Path) -> PathBuf {
    p.parent().unwrap_or(p).to_path_buf()
}

/// Asked to look everywhere, not in one folder: every folder that was opened, and nothing else.
fn everywhere(raw: &str) -> bool {
    matches!(raw.trim(), "" | "/" | "\\" | "everywhere")
}

/// `~/Desktop` or a full path; no `..`, no names Windows can't hold.
fn given(raw: &str) -> Result<PathBuf, Denied> {
    let raw = raw.trim();
    let p = match raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")).or(if raw == "~" { Some("") } else { None }) {
        Some(rest) => crate::paths::test_computer().or_else(dirs::home_dir).ok_or(Denied::NotFound)?.join(rest),
        None => PathBuf::from(raw),
    };
    if !p.is_absolute() {
        return Err(Denied::NotAbsolute);
    }
    for c in p.components() {
        match c {
            Component::ParentDir => return Err(Denied::NotAllowed),
            Component::Normal(n) => check_name(&n.to_string_lossy())?,
            _ => {}
        }
    }
    Ok(p)
}

/// The real place a new file or folder would land: the nearest folder that
/// exists, resolved, plus the names that don't exist yet.
fn landing(p: &Path) -> Result<PathBuf, Denied> {
    let mut rest = Vec::new();
    let mut at = p.to_path_buf();
    loop {
        if at.symlink_metadata().is_ok() {
            let mut real = canonical(&at)?;
            if !rest.is_empty() && !real.is_dir() {
                return Err(Denied::NotAFolder);
            }
            rest.reverse();
            real.extend(rest);
            return Ok(real);
        }
        rest.push(at.file_name().ok_or(Denied::NotFound)?.to_owned());
        at = at.parent().ok_or(Denied::NotFound)?.to_path_buf();
    }
}

/// Never overwrite: "Report.docx" that is taken becomes "Report (2).docx".
fn free_name(p: &Path) -> Result<PathBuf, Denied> {
    if p.symlink_metadata().is_err() {
        return Ok(p.to_path_buf());
    }
    let dir = p.parent().ok_or(Denied::NotAllowed)?;
    let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (2..1000).map(|n| dir.join(format!("{stem} ({n}){ext}"))).find(|c| c.symlink_metadata().is_err()).ok_or(Denied::Exists)
}

pub fn whole_roots() -> Vec<PathBuf> {
    if let Some(p) = crate::paths::test_computer() {
        return vec![p];
    }
    let mut v = Vec::new();
    #[cfg(windows)]
    for d in b'A'..=b'Z' {
        let p = PathBuf::from(format!("{}:\\", d as char));
        if p.is_dir() {
            v.push(p);
        }
    }
    #[cfg(not(windows))]
    {
        v.extend(dirs::home_dir().and_then(|h| dunce::canonicalize(h).ok()));
        v.push(PathBuf::from("/Users/Shared"));
        // External and shared drives. The Mac's own disk also shows here, as a link to "/".
        for e in std::fs::read_dir("/Volumes").into_iter().flatten().flatten() {
            if let Ok(p) = dunce::canonicalize(e.path()) {
                if p.starts_with("/Volumes") {
                    v.push(p);
                }
            }
        }
    }
    v
}

fn skip_dir(name: &str) -> bool {
    name.starts_with('.') || matches!(name.to_ascii_lowercase().as_str(), "node_modules" | "$recycle.bin" | "system volume information" | "__macosx" | "__pycache__" | "target")
}

/// What Windows, the PC's maker and Azure keep at the top of a drive. Not the person's files.
fn machine_dir(name: &str) -> bool {
    name.starts_with('$')
        || matches!(
            name.to_ascii_lowercase().as_str(),
            "windows" | "windows.old" | "windowsazure" | "packages" | "program files" | "program files (x86)" | "programdata" | "perflogs" | "recovery" | "msocache" | "config.msi" | "documents and settings" | "esd" | "inetpub"
                | "onedrivetemp" | "intel" | "amd" | "nvidia" | "dell" | "hp" | "swsetup" | "system.sav" | "lenovo" | "drivers" | "driver"
        )
}

/// Files that only sit at the top of a software project.
fn is_project(names: &[String]) -> bool {
    names.iter().any(|n| matches!(n.to_ascii_lowercase().as_str(), ".git" | "package.json" | "cargo.toml" | "pyproject.toml" | "composer.json" | "go.mod" | "pom.xml") || n.to_ascii_lowercase().ends_with(".sln"))
}

fn diff(old: &str, new: &str) -> String {
    let (old, new) = if old.lines().chain(new.lines()).any(|l| l.len() > LONG) { (pieces(old), pieces(new)) } else { (old.into(), new.into()) };
    let d = similar::TextDiff::from_lines(old.as_str(), new.as_str());
    let s = d.unified_diff().context_radius(2).to_string();
    clip(&s, 20_000)
}

/// Past this a line hides its own change, as in a page written on one line.
const LONG: usize = 240;
/// Long lines in short pieces, for the before and after only. Each cut is marked, so a real line end that was
/// added or taken out still shows as a change.
fn pieces(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + s.len() / 20);
    for line in s.split_inclusive('\n') {
        if line.len() <= LONG {
            out.push_str(line);
            continue;
        }
        let (mut n, mut it) = (0, line.chars().peekable());
        while let Some(c) = it.next() {
            out.push(c);
            n += 1;
            let end = it.peek().is_none_or(|x| *x == '\n' || *x == '\r');
            if c != '\n' && c != '\r' && !end && (matches!(c, '>' | ';' | '}' | '{') || (n > 60 && c == ' ') || n >= 160) {
                out.push_str(" \u{21a9}\n");
                n = 0;
            }
        }
    }
    out
}
fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n… and {} more characters", &s[..end], s.len() - end)
}

impl Desk {
    /// The folder rule that covers a real path, and the level both sides allow.
    fn cover(&self, p: &Path) -> Result<(PathBuf, Level), Denied> {
        let Some(most) = self.limits.level else { return say("The owner hasn't turned on computer access for you.") };
        if is_system_folder(p) {
            return Err(Denied::SystemFolder);
        }
        if self.rules.never.iter().any(|n| norm_starts_with(p, &dunce::canonicalize(n).unwrap_or_else(|_| n.clone()))) {
            return Err(Denied::Blocked);
        }
        let mut best: Option<(PathBuf, Level)> = None;
        for f in &self.rules.folders {
            let Ok(root) = canonical(&f.root) else { continue };
            if norm_starts_with(p, &root) && best.as_ref().is_none_or(|b| root.components().count() > b.0.components().count()) {
                best = Some((root, f.level));
            }
        }
        if best.is_none() && self.limits.whole {
            if let Some(l) = self.rules.whole {
                best = whole_roots().into_iter().filter(|r| norm_starts_with(p, r)).max_by_key(|r| r.components().count()).map(|r| (r, l));
            }
        }
        let (root, level) = best.ok_or_else(|| Denied::Io("That isn't in a folder you opened to OSMO.".into()))?;
        // A name anywhere below the folder that says passwords or keys shuts it.
        for c in p.components().skip(root.components().count()) {
            if secrets::by_name(&c.as_os_str().to_string_lossy()) {
                return say(SECRET);
            }
        }
        Ok((root, level.min(most)))
    }

    /// May OSMO change this real path as things are set now?
    pub fn may_change(&self, p: &Path) -> bool {
        self.cover(p).is_ok_and(|(_, l)| l >= Level::Change)
    }
    /// Is any folder inside `dir` open for changes, even when `dir` itself isn't?
    pub fn may_change_inside(&self, dir: &Path) -> bool {
        self.rules.folders.iter().filter_map(|f| canonical(&f.root).ok()).any(|r| norm_starts_with(&r, dir) && self.may_change(&r))
    }

    fn need(&self, p: &Path, want: Level) -> Result<PathBuf, Denied> {
        let (root, have) = self.cover(p)?;
        if have < want {
            return say(format!("{} is set to {} for that folder. This needs {}.", leaf(&root), have.name(), want.name()));
        }
        Ok(root)
    }

    fn existing(&self, raw: &str, want: Level) -> Result<(PathBuf, PathBuf), Denied> {
        let p = given(raw)?;
        // Moving or deleting through a link would act on what it points at.
        if want > Level::Look && p.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()) {
            return say("That is a link to somewhere else. Use the real file.");
        }
        let real = canonical(&p)?;
        let root = self.need(&real, want)?;
        Ok((real, root))
    }

    /// The rules inside a folder that a move, copy or delete of all of it would step over.
    fn holds_shut(&self, dir: &Path, want: Level) -> Result<(), Denied> {
        let inside = |p: &Path| dunce::canonicalize(p).is_ok_and(|c| c != dir && norm_starts_with(&c, dir));
        if self.rules.never.iter().any(|n| inside(n)) || self.rules.folders.iter().any(|f| f.level < want && inside(&f.root)) {
            return say("Part of that folder is set lower, so it can't be moved or deleted as a whole.");
        }
        Ok(())
    }

    fn whole_file(&self, p: &Path, max: u64) -> Result<Vec<u8>, Denied> {
        let md = std::fs::metadata(p).map_err(io)?;
        if !md.is_file() {
            return Err(Denied::NotAFile);
        }
        let too = |n: u64| Denied::TooLarge { size_mb: n.div_ceil(1 << 20), limit_mb: max >> 20 };
        if md.len() > max {
            return Err(too(md.len()));
        }
        let mut b = Vec::new();
        std::fs::File::open(p).and_then(|f| f.take(max + 1).read_to_end(&mut b)).map_err(io)?;
        if b.len() as u64 > max {
            return Err(too(b.len() as u64));
        }
        if secrets::in_bytes(&leaf(p), &b) {
            return say(SECRET);
        }
        Ok(b)
    }

    fn text_file(&self, p: &Path) -> Result<(String, String), Denied> {
        let b = self.whole_file(p, TEXT_MAX)?;
        let h = sha(&b);
        match String::from_utf8(b) {
            Ok(s) if !s.contains('\0') => Ok((s, h)),
            _ => say("Only plain text files can be edited here. Make a new file instead."),
        }
    }

    /// The new contents of a file that `call` would change, with its hash now.
    fn changed(&self, call: &Call, real: &Path) -> Result<(String, String, String), Denied> {
        let (old, h) = self.text_file(real)?;
        let new = match call {
            Call::Edit { old: o, new: n, .. } => match old.matches(o.as_str()).count() {
                _ if o.is_empty() => return say("Say which words to change."),
                1 => old.replacen(o.as_str(), n, 1),
                0 => return say("Those words aren't in the file. Read it again."),
                n => return say(format!("Those words are in the file {n} times. Give more of the text around them.")),
            },
            Call::Write { content, .. } => content.clone(),
            _ => return Err(Denied::NotAllowed),
        };
        Ok((old, new, h))
    }

    fn plan(&self, call: &Call) -> Result<Plan, Denied> {
        let mk = |kind, title: String, path: PathBuf, root: PathBuf| {
            let place = if matches!(kind, Kind::Change | Kind::Delete) { above(&path) } else { path.clone() };
            // "Always" straight in the home folder or a drive would be always, everywhere.
            Plan { can_always: !whole_roots().contains(&place), kind, title, path, to: None, detail: String::new(), root, place, sha256: None }
        };
        Ok(match call {
            Call::List { path } | Call::Find { path, .. } if everywhere(path) => {
                if let Call::Find { name, text, .. } = call {
                    if name.trim().is_empty() && text.trim().is_empty() {
                        return say("Say what to look for.");
                    }
                }
                let r = self.open_roots().into_iter().next().ok_or(Denied::NotAllowed)?;
                mk(Kind::Look, if matches!(call, Call::Find { .. }) { "Search everything that is open".into() } else { "Look at what is open".into() }, r.clone(), r)
            }
            Call::List { path } => {
                let (p, root) = self.existing(path, Level::Look)?;
                if !p.is_dir() {
                    return Err(Denied::NotAFolder);
                }
                mk(Kind::Look, format!("Look in {}", leaf(&p)), p, root)
            }
            Call::Find { path, name, text } => {
                let (p, root) = self.existing(path, Level::Look)?;
                if !p.is_dir() {
                    return Err(Denied::NotAFolder);
                }
                if name.trim().is_empty() && text.trim().is_empty() {
                    return say("Say what to look for.");
                }
                mk(Kind::Look, format!("Search {}", leaf(&p)), p, root)
            }
            Call::Read { path, .. } => {
                let (p, root) = self.existing(path, Level::Look)?;
                if !p.is_file() {
                    return Err(Denied::NotAFile);
                }
                mk(Kind::Look, format!("Read {}", leaf(&p)), p, root)
            }
            Call::Write { path, content, replace } => {
                if content.len() as u64 > TEXT_MAX {
                    return Err(Denied::TooLarge { size_mb: (content.len() as u64).div_ceil(1 << 20), limit_mb: TEXT_MAX >> 20 });
                }
                let g = given(path)?;
                if *replace && g.symlink_metadata().is_ok() {
                    return self.edit_plan(call, path);
                }
                let p = free_name(&landing(&g)?)?;
                let root = self.need(&p, Level::Change)?;
                Plan { detail: clip(content, 20_000), ..mk(Kind::Change, format!("Make {}", leaf(&p)), p, root) }
            }
            Call::Edit { path, .. } => return self.edit_plan(call, path),
            Call::Folder { path } => {
                let p = landing(&given(path)?)?;
                if p.exists() {
                    return Err(Denied::Exists);
                }
                let root = self.need(&p, Level::Change)?;
                mk(Kind::Change, format!("Make the folder {}", leaf(&p)), p, root)
            }
            Call::Copy { from, to } | Call::Move { from, to } => {
                let moving = matches!(call, Call::Move { .. });
                let (p, src) = self.existing(from, if moving { Level::Change } else { Level::Look })?;
                if moving && p == src {
                    return say("That is the folder you opened to OSMO. Move something inside it instead.");
                }
                if moving && p.is_dir() {
                    self.holds_shut(&p, Level::Change)?;
                }
                let t = given(to)?;
                // "to" a folder that is there means into it.
                let t = if t.is_dir() { t.join(leaf(&p)) } else { t };
                let t = free_name(&landing(&t)?)?;
                let root = self.need(&t, Level::Change)?;
                if norm_starts_with(&t, &p) {
                    return say("A folder can't go inside itself.");
                }
                if p.is_file() && !moving {
                    self.whole_file(&p, FILE_MAX.max(std::fs::metadata(&p).map_err(io)?.len().min(500 << 20)))?;
                }
                let verb = if moving { "Move" } else { "Copy" };
                let detail = format!("From {}\nTo {}", p.display(), t.display());
                // A move takes the file away from where it was, so both ends have to be inside what "always" covers.
                let (a, b) = (above(&p), above(&t));
                let place = if moving && norm_starts_with(&b, &a) { a.clone() } else { b.clone() };
                let both = !moving || (src == root && (norm_starts_with(&a, &b) || norm_starts_with(&b, &a)));
                Plan { to: Some(t), detail, can_always: both && !whole_roots().contains(&place), place, ..mk(Kind::Change, format!("{verb} {}", leaf(&p)), p, root) }
            }
            Call::Delete { path } => {
                let (p, root) = self.existing(path, Level::Full)?;
                if p == root {
                    return say("That is the folder you opened to OSMO. It can't be deleted from here.");
                }
                if p.is_dir() {
                    self.holds_shut(&p, Level::Full)?;
                    if holds_secret(&p) {
                        return say("That folder holds a file of passwords or keys, so it stays.");
                    }
                }
                mk(Kind::Delete, format!("Move {} to the {BIN}", leaf(&p)), p, root)
            }
            Call::Run { folder, command, .. } => {
                let (p, root) = self.existing(folder, Level::Full)?;
                if !p.is_dir() {
                    return Err(Denied::NotAFolder);
                }
                if command.trim().is_empty() || command.len() > 8000 || command.contains('\0') {
                    return say("That command can't be run.");
                }
                if whole_roots().contains(&p) || dirs::home_dir().is_some_and(|h| norm_starts_with(&h, &p)) {
                    return say("Commands run in one project folder, not the whole computer. Pick or make a folder first.");
                }
                Plan { detail: command.clone(), can_always: command::SANDBOXED, ..mk(Kind::Run, format!("Run a command in {}", leaf(&p)), p, root) }
            }
        })
    }

    fn edit_plan(&self, call: &Call, path: &str) -> Result<Plan, Denied> {
        let (p, root) = self.existing(path, Level::Change)?;
        // What git runs by itself is not a file to edit in passing.
        if p.components().any(|c| c.as_os_str().eq_ignore_ascii_case(".git")) {
            return say("Git's own files aren't edited directly. Run a git command instead.");
        }
        let (old, new, h) = self.changed(call, &p)?;
        if old == new {
            return say("That changes nothing.");
        }
        let place = above(&p);
        Ok(Plan { kind: Kind::Change, title: format!("Change {}", leaf(&p)), path: p, to: None, detail: diff(&old, &new), root, can_always: !whole_roots().contains(&place), place, sha256: Some(h) })
    }

    /// The real place of something the person may be shown in Finder: it has to be there, and open to look at.
    pub fn shown(&self, path: &str) -> Result<PathBuf, Denied> {
        Ok(self.existing(path, Level::Look)?.0)
    }

    pub fn judge(&self, call: &Call) -> Verdict {
        let plan = match self.plan(call) {
            Ok(p) => p,
            Err(e) => return Verdict::No(e),
        };
        if plan.kind == Kind::Look {
            return Verdict::Go(plan);
        }
        // Without a sandbox nothing limits a command, so a person reads each one.
        if plan.kind == Kind::Run && !command::SANDBOXED {
            return Verdict::Ask(plan);
        }
        if self.rules.skip && self.limits.may_skip {
            return Verdict::Go(plan);
        }
        let said = plan.can_always
            && self.rules.always.iter().any(|a| {
                a.kind == plan.kind
                    && dunce::canonicalize(&a.root).is_ok_and(|r| {
                        // A folder inside it that the person set on its own has its own answers.
                        self.cover(&r).is_ok_and(|(o, _)| o == plan.root) && if plan.kind == Kind::Run { r == plan.place } else { norm_starts_with(&plan.place, &r) }
                    })
                    && (plan.kind != Kind::Run || a.command.as_deref() == Some(plan.detail.as_str()))
            });
        if said {
            Verdict::Go(plan)
        } else {
            Verdict::Ask(plan)
        }
    }

    /// Acts on a plan that was judged Go, or that the person allowed.
    pub fn run(&self, call: &Call, ok: &Plan, stop: &AtomicBool) -> Result<Value, Denied> {
        let now = self.plan(call)?;
        if &now != ok {
            return say("That changed after you were asked, so nothing was done. Try it again.");
        }
        let p = &now.path;
        match call {
            Call::List { path } if everywhere(path) => Ok(json!({ "open": self.open_roots() })),
            Call::List { .. } => self.list(p),
            Call::Find { path, name, text } if everywhere(path) => self.find(self.open_roots(), name, text, stop),
            Call::Find { name, text, .. } => self.find(vec![p.to_path_buf()], name, text, stop),
            Call::Read { from, .. } => self.read(p, *from),
            Call::Write { content, .. } if now.sha256.is_none() => {
                std::fs::create_dir_all(p.parent().ok_or(Denied::NotAllowed)?).map_err(io)?;
                self.still(p)?;
                let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(p).map_err(io)?;
                f.write_all(content.as_bytes()).and_then(|_| f.sync_all()).map_err(io)?;
                Ok(json!({ "made": p, "bytes": content.len(), "sha256": sha(content.as_bytes()) }))
            }
            Call::Write { .. } | Call::Edit { .. } => {
                let (old, new, h) = self.changed(call, p)?;
                if Some(&h) != ok.sha256.as_ref() {
                    return say("That file changed after you were asked, so nothing was done. Try it again.");
                }
                let kept = self.keep(p, old.as_bytes())?;
                self.swap(p, new.as_bytes())?;
                Ok(json!({ "changed": p, "bytes": new.len(), "sha256": sha(new.as_bytes()), "earlier_version": kept }))
            }
            Call::Folder { .. } => {
                std::fs::create_dir_all(p).map_err(io)?;
                Ok(json!({ "made": p }))
            }
            Call::Copy { .. } => {
                let to = now.to.as_ref().ok_or(Denied::NotAllowed)?;
                std::fs::create_dir_all(to.parent().ok_or(Denied::NotAllowed)?).map_err(io)?;
                self.still(to)?;
                let mut n = (0, 0);
                self.copy(p, to, &mut n)?;
                Ok(json!({ "copied": p, "to": to, "files": n.0, "left_out": n.1 }))
            }
            Call::Move { .. } => {
                let to = now.to.as_ref().ok_or(Denied::NotAllowed)?;
                std::fs::create_dir_all(to.parent().ok_or(Denied::NotAllowed)?).map_err(io)?;
                self.still(to)?;
                std::fs::rename(p, to).map_err(|e| if e.kind() == std::io::ErrorKind::CrossesDevices { Denied::Io("That is on another drive. Copy it instead.".into()) } else { io(e) })?;
                Ok(json!({ "moved": p, "to": to }))
            }
            Call::Delete { .. } => {
                bin(p)?;
                Ok(json!({ "deleted": p, "to": BIN }))
            }
            Call::Run { command, seconds, .. } => {
                let real = |v: &[PathBuf]| v.iter().filter_map(|x| dunce::canonicalize(x).ok()).collect::<Vec<_>>();
                let mut read = real(&self.rules.folders.iter().map(|f| f.root.clone()).collect::<Vec<_>>());
                if self.rules.whole.is_some() && self.limits.whole {
                    read.extend(whole_roots());
                }
                let fence = Fence {
                    write: p.clone(),
                    read,
                    keep: real(&self.rules.folders.iter().filter(|f| f.level < Level::Full).map(|f| f.root.clone()).collect::<Vec<_>>()).into_iter().filter(|r| r != p && norm_starts_with(r, p)).collect(),
                    never: real(&self.rules.never),
                };
                let limit = Duration::from_secs(if *seconds == 0 { 120 } else { (*seconds).clamp(1, 900) });
                let r = command::run(p, command, &fence, &self.scratch, limit, stop)?;
                serde_json::to_value(r).map_err(|e| Denied::Io(e.to_string()))
            }
        }
    }

    /// The folders that are open now: the picked ones, and the person's own files, drives and cloud folders when all of it is.
    fn open_roots(&self) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> = self.rules.folders.iter().filter_map(|f| canonical(&f.root).ok()).collect();
        if self.limits.whole && self.rules.whole.is_some() {
            roots.extend(whole_roots());
            roots.extend(crate::paths::cloud_folders().iter().filter_map(|c| dunce::canonicalize(c).ok()));
        }
        roots.retain(|r| self.need(r, Level::Look).is_ok());
        roots
    }

    /// Everything opened, for setup: names and sizes of the files it can read, top folders first. Reads nothing.
    /// Password and key files are listed as shut, so the person sees they were left alone.
    pub fn scan(&self, max: usize, limit: Duration, stop: &AtomicBool) -> Scan {
        let roots = self.open_roots();
        let mut out = Scan::default();
        let start = Instant::now();
        let mut done = std::collections::HashSet::new();
        // The person's own folders are never taken for a project, even with a stray package.json in them.
        let home = dirs::home_dir().and_then(|h| dunce::canonicalize(h).ok());
        let own = |d: &Path| roots.iter().any(|r| r == d) || home.as_ref().is_some_and(|h| h.starts_with(d) || ["Desktop", "Documents", "Downloads"].iter().any(|n| h.join(n) == d));
        let mut todo: std::collections::VecDeque<PathBuf> = roots.iter().cloned().collect();
        while let Some(dir) = todo.pop_front() {
            if !done.insert(dir.clone()) || self.cover(&dir).is_err() {
                continue;
            }
            if start.elapsed() > limit || stop.load(std::sync::atomic::Ordering::Relaxed) {
                out.more = true;
                break;
            }
            let Ok(rd) = std::fs::read_dir(&dir) else {
                out.closed += 1;
                continue;
            };
            let mut es: Vec<_> = rd.flatten().collect();
            es.sort_by_key(|e| e.file_name());
            if !own(&dir) && is_project(&es.iter().map(|e| e.file_name().to_string_lossy().to_string()).collect::<Vec<_>>()) {
                out.projects += 1;
                continue;
            }
            out.folders += 1;
            let drive = cfg!(windows) && dir.parent().is_none();
            for e in es {
                let name = e.file_name().to_string_lossy().to_string();
                let Ok(md) = e.path().symlink_metadata() else { continue };
                if md.file_type().is_symlink() || name.starts_with('.') || name.starts_with("~$") {
                    continue;
                }
                if md.is_dir() {
                    // A Mac app or photo library is a folder underneath, but one thing to the person.
                    let bundle = matches!(secrets::ext(&name).as_str(), "app" | "photoslibrary" | "musiclibrary" | "tvlibrary" | "fcpbundle" | "logicx" | "imovielibrary" | "framework" | "xcodeproj");
                    // Library itself is shut; the cloud drives inside it are the person's own files.
                    if !skip_dir(&name) && !(drive && machine_dir(&name)) && !bundle && !name.eq_ignore_ascii_case("applications") && !name.eq_ignore_ascii_case("appdata") {
                        todo.push_back(e.path());
                    }
                    continue;
                }
                out.seen += 1;
                let shut = secrets::by_name(&name);
                if !shut && !crate::scan::READ_TYPES.contains(&secrets::ext(&name).as_str()) {
                    continue;
                }
                if out.files.len() == max {
                    out.more = true;
                    return out;
                }
                out.files.push(Seen { path: short(&e.path()), bytes: md.len(), changed: ms(&md), shut });
            }
        }
        out
    }

    /// One whole file the person ticked in setup's list.
    pub fn bytes(&self, path: &str) -> Result<crate::scan::Bytes, Denied> {
        let (p, _) = self.existing(path, Level::Look)?;
        if !crate::scan::READ_TYPES.contains(&secrets::ext(&leaf(&p)).as_str()) {
            return say("That kind of file isn't read in setup.");
        }
        let bytes = self.whole_file(&p, crate::scan::READ_MAX_BYTES)?;
        Ok(crate::scan::Bytes { rel: short(&p), sha256: sha(&bytes), bytes })
    }

    /// Making the parent folders took a moment: is this still the same place?
    fn still(&self, p: &Path) -> Result<(), Denied> {
        let parent = p.parent().ok_or(Denied::NotAllowed)?;
        if canonical(parent)? != parent {
            return Err(Denied::NotAllowed);
        }
        Ok(())
    }

    fn list(&self, dir: &Path) -> Result<Value, Denied> {
        let mut v = Vec::new();
        let mut more = false;
        let mut es: Vec<_> = std::fs::read_dir(dir).map_err(io)?.flatten().collect();
        es.sort_by_key(|e| e.file_name().to_string_lossy().to_lowercase());
        for e in es {
            let name = e.file_name().to_string_lossy().to_string();
            let Ok(md) = e.path().symlink_metadata() else { continue };
            if name.starts_with('.') || name.starts_with("~$") || name.eq_ignore_ascii_case("desktop.ini") || md.file_type().is_symlink() {
                continue;
            }
            if secrets::by_name(&name) {
                v.push(json!({ "name": name, "shut": "passwords or keys, never opened" }));
                continue;
            }
            if self.cover(&e.path()).is_err() {
                continue;
            }
            if v.len() == LIST_MAX {
                more = true;
                break;
            }
            v.push(if md.is_dir() { json!({ "name": name, "folder": true }) } else { json!({ "name": name, "bytes": md.len(), "changed": ms(&md) }) });
        }
        Ok(json!({ "folder": dir, "entries": v, "more": more }))
    }

    fn find(&self, dirs: Vec<PathBuf>, name: &str, text: &str, stop: &AtomicBool) -> Result<Value, Denied> {
        let words: Vec<String> = name.to_lowercase().split_whitespace().map(String::from).collect();
        let text = text.to_lowercase();
        let start = Instant::now();
        let (mut hits, mut seen, mut more) = (Vec::new(), 0usize, false);
        // Not plain text, so the words weren't looked for inside them: named, so they can be opened and read instead.
        let mut closed: Vec<PathBuf> = Vec::new();
        let mut done = std::collections::HashSet::new();
        let mut todo: std::collections::VecDeque<PathBuf> = dirs.iter().cloned().collect();
        'all: while let Some(d) = todo.pop_front() {
            if !done.insert(d.clone()) {
                continue;
            }
            let Ok(rd) = std::fs::read_dir(&d) else { continue };
            for e in rd.flatten() {
                if hits.len() == FIND_MAX || start.elapsed() > FIND_TIME || stop.load(std::sync::atomic::Ordering::Relaxed) {
                    more = true;
                    break 'all;
                }
                let n = e.file_name().to_string_lossy().to_string();
                let Ok(md) = e.path().symlink_metadata() else { continue };
                if md.file_type().is_symlink() || n.starts_with('.') || n.starts_with("~$") || secrets::by_name(&n) {
                    continue;
                }
                let p = e.path();
                let low = n.to_lowercase();
                if md.is_dir() {
                    if !skip_dir(&n) && self.cover(&p).is_ok() {
                        todo.push_back(p);
                    }
                    continue;
                }
                seen += 1;
                if !words.iter().all(|w| low.contains(w)) || self.cover(&p).is_err() {
                    continue;
                }
                let mut line = None;
                if !text.is_empty() {
                    if matches!(secrets::ext(&n).as_str(), "pdf" | "docx" | "xlsx" | "xls" | "pptx" | "jpg" | "jpeg" | "png" | "heic") {
                        if closed.len() < 60 {
                            closed.push(p);
                        }
                        continue;
                    }
                    if md.len() > TEXT_MAX {
                        continue;
                    }
                    let Ok((t, _)) = self.text_file(&p) else { continue };
                    line = t.lines().find(|l| l.to_lowercase().contains(&text)).map(|l| clip(l.trim(), 300));
                    if line.is_none() {
                        continue;
                    }
                }
                hits.push(json!({ "path": p, "bytes": md.len(), "changed": ms(&md), "line": line }));
            }
        }
        Ok(json!({ "searched": dirs, "files_seen": seen, "found": hits, "not_searched_inside": closed, "more": more }))
    }

    fn read(&self, p: &Path, from: usize) -> Result<Value, Denied> {
        let b = self.whole_file(p, FILE_MAX)?;
        let h = sha(&b);
        if !b.contains(&0) && !matches!(secrets::ext(&leaf(p)).as_str(), "pdf" | "eml") {
            // Older Excel files in Windows letters still read; odd letters show as marks.
            let t = String::from_utf8_lossy(&b);
            let t = t.strip_prefix('\u{feff}').unwrap_or(&t);
            let total = t.chars().count();
            let part: String = t.chars().skip(from).take(TEXT_PAGE).collect();
            let end = from.saturating_add(part.chars().count());
            return Ok(json!({ "path": p, "text": part, "from": from, "next": if end < total { Some(end) } else { None }, "bytes": b.len(), "sha256": h }));
        }
        use base64::Engine;
        Ok(json!({ "path": p, "name": leaf(p), "base64": base64::engine::general_purpose::STANDARD.encode(&b), "bytes": b.len(), "sha256": h }))
    }

    fn keep(&self, p: &Path, b: &[u8]) -> Result<PathBuf, Denied> {
        std::fs::create_dir_all(&self.kept).map_err(io)?;
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
        let k = free_name(&self.kept.join(format!("{t}-{}", leaf(p))))?;
        std::fs::write(&k, b).map_err(io)?;
        Ok(k)
    }

    /// Whole file or nothing: written beside it, then swapped in.
    fn swap(&self, p: &Path, b: &[u8]) -> Result<(), Denied> {
        self.still(p)?;
        let tmp = p.with_file_name(format!(".sr-{}-{}.tmp", std::process::id(), leaf(p)));
        let done = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp).and_then(|mut f| {
            f.write_all(b)?;
            f.sync_all()?;
            std::fs::set_permissions(&tmp, std::fs::metadata(p)?.permissions())?;
            std::fs::rename(&tmp, p)
        });
        if done.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        done.map_err(io)
    }

    fn copy(&self, from: &Path, to: &Path, n: &mut (usize, usize)) -> Result<(), Denied> {
        let md = from.symlink_metadata().map_err(io)?;
        if md.file_type().is_symlink() || self.cover(from).is_err() {
            n.1 += 1;
            return Ok(());
        }
        if md.is_dir() {
            std::fs::create_dir(to).map_err(io)?;
            for e in std::fs::read_dir(from).map_err(io)?.flatten() {
                self.copy(&e.path(), &to.join(e.file_name()), n)?;
            }
            return Ok(());
        }
        if n.0 == COPY_MAX {
            return say(format!("Stopped after {COPY_MAX} files. Copy a smaller folder."));
        }
        // A password file inside a folder being copied stays where it is.
        if md.len() <= FILE_MAX && std::fs::read(from).is_ok_and(|b| secrets::in_bytes(&leaf(from), &b)) {
            n.1 += 1;
            return Ok(());
        }
        std::fs::copy(from, to).map_err(io)?;
        n.0 += 1;
        Ok(())
    }
}

fn ms(md: &std::fs::Metadata) -> u64 {
    md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn holds_secret(dir: &Path) -> bool {
    std::fs::read_dir(dir).into_iter().flatten().flatten().any(|e| {
        let n = e.file_name().to_string_lossy().to_string();
        secrets::by_name(&n) || (e.file_type().is_ok_and(|t| t.is_dir()) && n != "node_modules" && holds_secret(&e.path()))
    })
}

fn bin(p: &Path) -> Result<(), Denied> {
    #[allow(unused_mut)]
    let mut c = trash::TrashContext::default();
    // Finder's own way asks for control of Finder; the system call doesn't.
    #[cfg(target_os = "macos")]
    {
        use trash::macos::{DeleteMethod, TrashContextExtMacos};
        c.set_delete_method(DeleteMethod::NsFileManager);
    }
    c.delete(p).map_err(|e| Denied::Io(format!("It couldn't go to the {BIN}, so it was left alone: {e}")))
}
