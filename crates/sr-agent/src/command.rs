//! Running a command in a folder the person gave Full access to.
//!
//! On a Mac every command runs inside the system's own sandbox: it can write
//! only in that folder, can read only the folders the person granted (and the
//! computer's programs), and can't open password or key files, other people's
//! files, the Keychain or other apps. That holds whatever the command is, so
//! "run without asking" is safe to offer for commands. Windows has no such
//! sandbox for ordinary programs, so there a command always asks (desk.rs).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::paths::Denied;

pub const SANDBOXED: bool = cfg!(target_os = "macos");
const KEEP: usize = 30_000;

pub struct Fence {
    /// The one folder the command may write in.
    pub write: PathBuf,
    /// Everything it may read of the person's files.
    pub read: Vec<PathBuf>,
    /// Inside those, what stays shut for writing (a folder the person set lower).
    pub keep: Vec<PathBuf>,
    /// What stays shut altogether.
    pub never: Vec<PathBuf>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Ran {
    pub code: Option<i32>,
    pub output: String,
    pub cut: bool,
    pub timed_out: bool,
    pub stopped: bool,
    pub ms: u64,
}

#[cfg(target_os = "macos")]
fn quoted(p: &Path) -> String {
    format!("\"{}\"", p.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\""))
}

#[cfg(target_os = "macos")]
fn profile(f: &Fence, scratch: &Path) -> String {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/Users/nobody"));
    let set = |v: &[PathBuf]| v.iter().map(|p| format!("(subpath {})", quoted(p))).collect::<Vec<_>>().join(" ");
    let rx = |p: &str| format!("(regex #\"{p}\")");
    // The later rule wins, so the order is: shut everything of the person's, open what was granted, shut what is never open.
    let mut s = String::from("(version 1)\n(allow default)\n(deny file-write*)\n(deny file-read-data (subpath \"/Users\") (subpath \"/Volumes\"))\n");
    let tools: Vec<PathBuf> = [".nvm", ".volta", ".fnm", ".cargo", ".rustup", ".bun", ".deno", ".pyenv", ".rbenv", ".gitconfig"].iter().map(|d| home.join(d)).collect();
    s += &format!("(allow file-read-data {})\n", set(&f.read));
    s += &format!("(allow file-read* file-write* {})\n", set(&[f.write.clone(), scratch.to_path_buf()]));
    s += "(allow file-write* (literal \"/dev/null\") (literal \"/dev/tty\") (literal \"/dev/zero\") (literal \"/dev/dtracehelper\"))\n";
    if !f.keep.is_empty() {
        s += &format!("(deny file-write* {})\n", set(&f.keep));
    }
    let mut shut = vec![home.join("Library")];
    shut.extend(f.never.iter().cloned());
    s += &format!("(deny file-read-data file-write* {} {})\n", set(&shut), rx(&format!("^{}/\\.", regex::escape(&home.to_string_lossy()))));
    // Cloud drives sit inside Library: open again only when the person granted them.
    for c in crate::paths::cloud_folders() {
        for g in f.read.iter().filter(|g| crate::paths::norm_starts_with(g, &c)) {
            s += &format!("(allow file-read-data {})\n", set(std::slice::from_ref(g)));
            if crate::paths::norm_starts_with(&f.write, g) {
                s += &format!("(allow file-write* {})\n", set(std::slice::from_ref(&f.write)));
            }
        }
    }
    s += &format!("(allow file-read-data {} {})\n", set(&tools), set(&[scratch.to_path_buf()]));
    s += &format!("(allow file-write* {})\n", set(&[scratch.to_path_buf()]));
    // Password and key files, by name, anywhere.
    let ci = |w: &str| w.chars().map(|c| if c.is_ascii_alphabetic() { format!("[{}{}]", c.to_ascii_lowercase(), c.to_ascii_uppercase()) } else { c.to_string() }).collect::<String>();
    for e in ["kdbx", "kdb", "1pif", "1pux", "agilekeychain", "opvault", "key", "p12", "pfx", "ppk", "asc", "gpg", "keystore", "jks", "ovpn"] {
        s += &format!("(deny file-read-data {})\n", rx(&format!("^/(Users|Volumes|private)/.*\\.{}$", ci(e))));
    }
    // .pem too, except the public certificate lists that come with packages.
    s += &format!("(deny file-read-data {})\n", rx("^/(Users|Volumes|private)/.*\\.[pP][eE][mM]$"));
    s += &format!("(deny file-read-data {})\n", rx("/(\\.env[^/]*|\\.npmrc|\\.netrc|\\.pgpass|\\.git-credentials|\\.htpasswd|id_rsa|id_ed25519|id_ecdsa|credentials)$"));
    for w in ["password", "passwords", "passwd", "passcode", "login", "logins", "credentials", "secrets", "recovery code", "backup code", "private key", "seed phrase"] {
        s += &format!("(deny file-read-data {})\n", rx(&format!("^/(Users|Volumes|private)/.*{}[^/]*\\.({})$", ci(w), ["txt", "md", "csv", "tsv", "xlsx", "xlsm", "xls", "docx", "doc", "pdf", "rtf", "pages", "numbers", "text"].map(ci).join("|"))));
    }
    // No way out of the sandbox through another app, and no Keychain.
    s += "(deny lsopen)\n(deny appleevent-send)\n(deny process-exec (literal \"/usr/bin/open\") (literal \"/usr/bin/osascript\") (literal \"/bin/launchctl\") (literal \"/usr/bin/security\") (literal \"/usr/bin/crontab\") (literal \"/usr/bin/at\") (literal \"/usr/bin/shortcuts\") (literal \"/usr/bin/automator\"))\n";
    s += "(deny mach-lookup (global-name \"com.apple.SecurityServer\") (global-name \"com.apple.securityd.xpc\") (global-name \"com.apple.pasteboard.1\"))\n";
    s
}

/// Where programs a person installed themselves usually are. An app opened from the Dock isn't told.
#[cfg(target_os = "macos")]
pub fn path_var() -> String {
    let mut v = vec!["/opt/homebrew/bin".to_string(), "/usr/local/bin".into(), "/usr/bin".into(), "/bin".into(), "/usr/sbin".into(), "/sbin".into()];
    if let Some(h) = dirs::home_dir() {
        for d in [".local/bin", ".volta/bin", ".cargo/bin", ".bun/bin", ".deno/bin", ".pyenv/shims", ".rbenv/shims"] {
            v.push(h.join(d).to_string_lossy().to_string());
        }
        let mut node: Vec<PathBuf> = std::fs::read_dir(h.join(".nvm/versions/node")).map(|r| r.flatten().map(|e| e.path().join("bin")).collect()).unwrap_or_default();
        node.sort();
        v.extend(node.into_iter().rev().map(|p| p.to_string_lossy().to_string()));
    }
    v.push("/Library/Frameworks/Python.framework/Versions/Current/bin".into());
    v.join(":")
}

#[cfg(not(target_os = "macos"))]
pub fn path_var() -> String {
    std::env::var("PATH").unwrap_or_default()
}

#[cfg(target_os = "macos")]
fn build(cwd: &Path, command: &str, f: &Fence, scratch: &Path) -> Command {
    use std::os::unix::process::CommandExt;
    let mut c = Command::new("/usr/bin/sandbox-exec");
    c.arg("-p").arg(profile(f, scratch)).args(["/bin/zsh", "-f", "-c", command]);
    c.env_clear();
    c.env("PATH", path_var()).env("LANG", "en_US.UTF-8").env("SHELL", "/bin/zsh").env("CI", "1").env("NO_COLOR", "1");
    if let Some(h) = dirs::home_dir() {
        c.env("HOME", h);
    }
    // zsh keeps `<<` text in /tmp unless told otherwise, and that is outside the fence.
    c.env("TMPDIR", scratch).env("TMPPREFIX", scratch.join("zsh")).env("npm_config_cache", scratch.join("npm")).env("npm_config_userconfig", "/dev/null").env("XDG_CACHE_HOME", scratch.join("cache")).env("PIP_CONFIG_FILE", "/dev/null");
    c.env("GIT_TERMINAL_PROMPT", "0");
    c.current_dir(cwd).process_group(0);
    c
}

#[cfg(windows)]
fn build(cwd: &Path, command: &str, _f: &Fence, scratch: &Path) -> Command {
    use std::os::windows::process::CommandExt;
    // PowerShell, because cmd stops at the first line break. Every Windows PC has 5.1. The text goes in as one argument,
    // exactly as the person was shown it. Bypass is for this one process: npm and friends are .ps1 files, shut by default.
    let mut c = Command::new("powershell.exe");
    c.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-OutputFormat", "Text", "-Command"]);
    c.arg(format!("$ProgressPreference='SilentlyContinue'; try {{ [Console]::OutputEncoding=[Text.Encoding]::UTF8 }} catch {{}}\n{command}"));
    c.creation_flags(0x0800_0000); // no console window
    c.env("CI", "1").env("NO_COLOR", "1").env("npm_config_cache", scratch.join("npm"));
    c.current_dir(cwd);
    c
}

#[cfg(not(any(target_os = "macos", windows)))]
fn build(cwd: &Path, command: &str, _f: &Fence, _scratch: &Path) -> Command {
    use std::os::unix::process::CommandExt;
    let mut c = Command::new("/bin/sh");
    c.args(["-c", command]).current_dir(cwd).process_group(0);
    c
}

fn kill(id: u32) {
    #[cfg(unix)]
    unsafe {
        libc::killpg(id as i32, libc::SIGKILL);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("taskkill").args(["/T", "/F", "/PID", &id.to_string()]).creation_flags(0x0800_0000).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
}

/// Runs to the end, to the time limit, or until `stop` is set. Whatever the
/// command started is ended with it.
pub fn run(cwd: &Path, command: &str, f: &Fence, scratch: &Path, limit: Duration, stop: &AtomicBool) -> Result<Ran, Denied> {
    std::fs::create_dir_all(scratch).map_err(|e| Denied::Io(e.to_string()))?;
    let scratch = crate::paths::canonical(scratch)?;
    let start = Instant::now();
    let mut child = build(cwd, command, f, &scratch).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| Denied::Io(format!("The command could not start: {e}")))?;
    let id = child.id();
    let buf = Arc::new(std::sync::Mutex::new((Vec::<u8>::new(), false)));
    let mut readers = Vec::new();
    let pipes: [Option<Box<dyn Read + Send>>; 2] = [child.stdout.take().map(|x| Box::new(x) as _), child.stderr.take().map(|x| Box::new(x) as _)];
    for mut p in pipes.into_iter().flatten() {
        let buf = buf.clone();
        readers.push(std::thread::spawn(move || {
            let mut b = [0u8; 8192];
            while let Ok(n) = p.read(&mut b) {
                if n == 0 {
                    break;
                }
                let mut g = buf.lock().unwrap_or_else(|e| e.into_inner());
                g.0.extend_from_slice(&b[..n]);
                // Keep the end: that is where a build says what went wrong.
                if g.0.len() > KEEP * 2 {
                    let cut = g.0.len() - KEEP;
                    g.0.drain(..cut);
                    g.1 = true;
                }
            }
        }));
    }
    let (mut timed_out, mut stopped) = (false, false);
    let code = loop {
        match child.try_wait().map_err(|e| Denied::Io(e.to_string()))? {
            Some(s) => break s.code(),
            None if stop.load(Ordering::Relaxed) => {
                stopped = true;
                kill(id);
                let _ = child.wait();
                break None;
            }
            None if start.elapsed() > limit => {
                timed_out = true;
                kill(id);
                let _ = child.wait();
                break None;
            }
            None => std::thread::sleep(Duration::from_millis(40)),
        }
    };
    #[cfg(unix)]
    kill(id); // anything it left running in the background
    let t = Instant::now();
    while readers.iter().any(|r| !r.is_finished()) && t.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let g = buf.lock().unwrap_or_else(|e| e.into_inner());
    let from = g.0.len().saturating_sub(KEEP);
    Ok(Ran { code, output: String::from_utf8_lossy(&g.0[from..]).to_string(), cut: g.1 || from > 0, timed_out, stopped, ms: start.elapsed().as_millis() as u64 })
}
