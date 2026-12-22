//! The settings tool servers need (tokens, passwords), kept by the computer itself: the Keychain on a Mac, and on Windows a
//! file only this person's sign-in can open (DPAPI). All servers share one entry: until the Mac app is signed by Apple,
//! macOS asks for the Mac's password once after every update before it hands an entry over.

use std::collections::BTreeMap;

pub type All = BTreeMap<String, BTreeMap<String, String>>;

#[cfg(target_os = "macos")]
const ACCOUNT: &str = "local-tools";

#[cfg(target_os = "macos")]
pub fn read(app: &str, _dir: &std::path::Path) -> Result<All, String> {
    use security_framework::passwords::get_generic_password;
    match get_generic_password(app, ACCOUNT) {
        Ok(b) => serde_json::from_slice(&b).map_err(|_| "The saved settings can't be read. Remove the server and add it again.".into()),
        Err(e) if e.code() == -25300 => Ok(All::new()), // nothing saved
        Err(_) => Err("macOS didn't hand over the saved settings. Try again and allow it when the Mac asks.".into()),
    }
}
#[cfg(target_os = "macos")]
pub fn write(app: &str, _dir: &std::path::Path, all: &All) -> Result<(), String> {
    use security_framework::passwords::{delete_generic_password, set_generic_password};
    if all.values().all(|m| m.is_empty()) {
        let _ = delete_generic_password(app, ACCOUNT);
        return Ok(());
    }
    let b = serde_json::to_vec(all).map_err(|e| e.to_string())?;
    set_generic_password(app, ACCOUNT, &b).map_err(|_| "The settings couldn't be saved in the Keychain, so nothing was added.".into())
}

#[cfg(windows)]
fn seal(b: &[u8], open: bool) -> Option<Vec<u8>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};
    let from = CRYPT_INTEGER_BLOB { cbData: b.len() as u32, pbData: b.as_ptr() as *mut u8 };
    let mut to = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    unsafe {
        let ok = if open { CryptUnprotectData(&from, std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut to) } else { CryptProtectData(&from, std::ptr::null(), std::ptr::null(), std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut to) };
        if ok == 0 || to.pbData.is_null() {
            return None;
        }
        let v = std::slice::from_raw_parts(to.pbData, to.cbData as usize).to_vec();
        LocalFree(to.pbData as _);
        Some(v)
    }
}
#[cfg(not(target_os = "macos"))]
fn at(dir: &std::path::Path) -> std::path::PathBuf {
    dir.join("tools.keep")
}
#[cfg(windows)]
pub fn read(_app: &str, dir: &std::path::Path) -> Result<All, String> {
    match std::fs::read(at(dir)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(All::new()),
        b => b.ok().and_then(|b| seal(&b, true)).and_then(|b| serde_json::from_slice(&b).ok()).ok_or_else(|| "The saved settings can't be read. Remove the server and add it again.".into()),
    }
}
#[cfg(windows)]
pub fn write(_app: &str, dir: &std::path::Path, all: &All) -> Result<(), String> {
    let no = || "The settings couldn't be saved on this computer, so nothing was added.".to_string();
    let b = serde_json::to_vec(all).ok().and_then(|b| seal(&b, false)).ok_or_else(no)?;
    std::fs::create_dir_all(dir).and_then(|_| std::fs::write(at(dir), b)).map_err(|_| no())
}
#[cfg(not(any(windows, target_os = "macos")))]
pub fn read(_app: &str, dir: &std::path::Path) -> Result<All, String> {
    let _ = at(dir);
    Ok(All::new())
}
#[cfg(not(any(windows, target_os = "macos")))]
pub fn write(_app: &str, _dir: &std::path::Path, all: &All) -> Result<(), String> {
    if all.values().all(|m| m.is_empty()) { Ok(()) } else { Err("This computer has no safe place for a server's settings.".into()) }
}

#[cfg(all(test, any(windows, target_os = "macos")))]
mod tests {
    use super::*;

    #[test]
    fn settings_come_back_and_go_away() {
        let (app, d) = (format!("ca.serviceroad.desktop.unittest.{}", std::process::id()), tempfile::tempdir().unwrap());
        assert_eq!(read(&app, d.path()).unwrap(), All::new());
        let mut all = All::from([("notes-1".into(), BTreeMap::from([("NOTES_TOKEN".into(), "S3CRET".into())]))]);
        write(&app, d.path(), &all).unwrap();
        assert_eq!(read(&app, d.path()).unwrap(), all);
        // Whatever is in the folder never holds the value as it is.
        for f in std::fs::read_dir(d.path()).unwrap().flatten() {
            assert!(!String::from_utf8_lossy(&std::fs::read(f.path()).unwrap()).contains("S3CRET"));
        }
        all.clear();
        write(&app, d.path(), &all).unwrap();
        assert_eq!(read(&app, d.path()).unwrap(), All::new());
    }
}
