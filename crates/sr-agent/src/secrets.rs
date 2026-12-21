//! Files of passwords, keys and logins. They are never read, never changed and
//! never leave the computer, whatever the folder's level, whoever asks, and
//! with "run without asking" on. Checked by name and by what is inside.

use std::io::Read;
use std::path::Path;
use std::sync::OnceLock;

use regex::Regex;

use crate::scan::secret_name;

/// Source files are named after what they do (`login.tsx`, `password_reset.py`),
/// so the word rules don't apply to them. Key files and keys inside still do.
const CODE: &[&str] = &[
    "ts", "tsx", "js", "jsx", "mjs", "cjs", "css", "scss", "html", "vue", "svelte", "py", "rs", "go", "java", "kt", "swift", "c", "h", "cpp", "hpp", "cs", "php", "rb", "sql", "sh",
];

pub fn ext(name: &str) -> String {
    Path::new(name).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}
pub fn is_code(name: &str) -> bool {
    CODE.contains(&ext(name).as_str())
}

/// By name alone.
pub fn by_name(name: &str) -> bool {
    if is_code(name) {
        return false;
    }
    let low = name.to_ascii_lowercase();
    // A folder of a project (`login`, `secrets`) is caught by the word rules on purpose.
    secret_name(name) || low.starts_with(".env") || low == ".git-credentials" || low == ".pgpass" || low == ".htpasswd"
}

fn key_inside(text: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"-----BEGIN [A-Z ]*PRIVATE KEY|\bAKIA[0-9A-Z]{16}\b|\b[sr]k_live_[0-9A-Za-z]{16,}|\bgh[pousr]_[0-9A-Za-z]{30,}|\bgithub_pat_[0-9A-Za-z_]{30,}|\bxox[abprs]-[0-9A-Za-z-]{20,}|\bsk-(ant-|proj-)?[0-9A-Za-z_-]{30,}|\bAIza[0-9A-Za-z_-]{35}").unwrap()
    })
    .is_match(text)
}

/// Same rule as the page and the server (worker/src/ops/folderscan.ts holdsPasswords).
fn holds_passwords(text: &str) -> bool {
    static RE: OnceLock<[Regex; 4]> = OnceLock::new();
    let [a, b, c, who] = RE.get_or_init(|| {
        [
            Regex::new(r"(?i)\b(password|passwd|pwd|passcode|pin)\b\s*[:=]").unwrap(),
            Regex::new(r"(?i)/\s*(password|pass)\s+\S{3,}").unwrap(),
            Regex::new(r"(?i)\b(password|passwd)\s+(is\s+)?\S*\d\S*").unwrap(),
            Regex::new(r"(?i)\b(user(name)?|login|email|account)\b").unwrap(),
        ]
    });
    let hits = text.lines().filter(|l| a.is_match(l) || b.is_match(l) || c.is_match(l)).take(2).count();
    hits >= 2 || (hits == 1 && who.is_match(text))
}

/// A table with a column of passwords: the heading alone in its own cell.
fn password_column(cells: &[&str]) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?i)^(pass ?words?|passwd|pwd|passcode|pass ?phrase|recovery codes?|api keys?|secret keys?)$").unwrap());
    cells.iter().any(|c| re.is_match(c.trim().trim_matches('"').trim()))
}

pub fn in_text(name: &str, text: &str) -> bool {
    if key_inside(text) {
        return true;
    }
    if is_code(name) || ext(name) == "json" {
        return false;
    }
    if matches!(ext(name).as_str(), "csv" | "tsv") {
        let head: Vec<&str> = text.lines().take(5).flat_map(|l| l.split([',', '\t', ';'])).collect();
        if password_column(&head) {
            return true;
        }
    }
    holds_passwords(text)
}

/// Looks inside a file about to be read. Word and Excel files are opened here,
/// on this computer; a PDF or a photo can't be read here, and the server looks
/// at its text before the AI does.
pub fn in_bytes(name: &str, bytes: &[u8]) -> bool {
    match ext(name).as_str() {
        "xlsx" | "xlsm" | "docx" | "pptx" => {
            let Ok(mut z) = zip::ZipArchive::new(std::io::Cursor::new(bytes)) else { return false };
            let names: Vec<String> = z.file_names().filter(|n| n.ends_with(".xml") && (n.contains("sharedStrings") || n.contains("worksheets/") || n.contains("word/document") || n.contains("slides/slide"))).map(String::from).collect();
            for n in names {
                let mut xml = String::new();
                if z.by_name(&n).map(|f| f.take(20_000_000).read_to_string(&mut xml).is_err()).unwrap_or(true) {
                    continue;
                }
                static TAG: OnceLock<Regex> = OnceLock::new();
                let end = xml.replace("</si>", "\n").replace("</w:p>", "\n").replace("</is>", "\n").replace("</a:p>", "\n");
                let text = TAG.get_or_init(|| Regex::new(r"<[^>]*>").unwrap()).replace_all(&end, "");
                let cells: Vec<&str> = text.lines().collect();
                if password_column(&cells) || key_inside(&text) || holds_passwords(&text) {
                    return true;
                }
            }
            false
        }
        _ => match std::str::from_utf8(bytes) {
            Ok(t) => in_text(name, t),
            Err(_) if bytes.contains(&0) => false,
            Err(_) => in_text(name, &String::from_utf8_lossy(bytes)),
        },
    }
}
