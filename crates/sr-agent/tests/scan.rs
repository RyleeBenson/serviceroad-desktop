//! Set up from this computer: walk a picked folder, read only inside it, never a password file.
use std::fs;
use sr_agent::scan::{grant, read, secret_name, walk};

/// A temp folder for a test. SR_TEST_TMP moves it: on Windows the SYSTEM
/// account's temp folder is C:\Windows\SystemTemp, which the device side
/// rightly refuses as a system folder (the Azure build runs tests as SYSTEM).
fn test_tmp() -> tempfile::TempDir {
    match std::env::var_os("SR_TEST_TMP") {
        Some(d) => tempfile::tempdir_in(d).unwrap(),
        None => tempfile::tempdir().unwrap(),
    }
}


fn company() -> tempfile::TempDir {
    let d = test_tmp();
    let r = d.path();
    fs::create_dir_all(r.join("Documents/Customers")).unwrap();
    fs::create_dir_all(r.join(".hidden")).unwrap();
    fs::create_dir_all(r.join("node_modules/x")).unwrap();
    fs::write(r.join("Documents/Customers/List.csv"), "Name\nLakeview\n").unwrap();
    fs::write(r.join("Passwords - DO NOT SHARE.txt"), "bank: hunter2").unwrap();
    fs::write(r.join("To do.txt"), "call Lakeview").unwrap();
    fs::write(r.join("setup.exe"), "MZ").unwrap();
    fs::write(r.join(".DS_Store"), "x").unwrap();
    fs::write(r.join(".hidden/a.txt"), "x").unwrap();
    fs::write(r.join("node_modules/x/b.txt"), "x").unwrap();
    d
}

#[test]
fn walks_everything_but_hidden_and_skipped_folders() {
    let d = company();
    let w = walk(&grant(d.path()).unwrap()).unwrap();
    let rels: Vec<_> = w.files.iter().map(|f| f.rel.as_str()).collect();
    assert_eq!(rels, ["Passwords - DO NOT SHARE.txt", "To do.txt", "setup.exe", "Documents/Customers/List.csv"]);
    assert!(!w.truncated);
}

#[test]
fn reads_inside_the_folder_only() {
    let d = company();
    let g = grant(d.path()).unwrap();
    assert_eq!(read(&g, "Documents/Customers/List.csv").unwrap().bytes, b"Name\nLakeview\n");
    for bad in ["../x.txt", "Documents/../../x.txt", "/etc/hosts", "Documents\\Customers\\List.csv", "", "setup.exe"] {
        assert!(read(&g, bad).is_err(), "{bad} should be refused");
    }
}

#[test]
fn password_files_never_read() {
    let d = company();
    let g = grant(d.path()).unwrap();
    assert!(read(&g, "Passwords - DO NOT SHARE.txt").is_err());
    for n in ["Passwords - DO NOT SHARE.txt", "logins.xlsx", "id_rsa", "vault.kdbx", "bank-credentials.csv", "Recovery codes.txt"] {
        assert!(secret_name(n), "{n}");
    }
    for n in ["Price list 2027.xlsx", "To do.txt", "Passage report.pdf"] {
        assert!(!secret_name(n), "{n}");
    }
}

#[cfg(unix)]
#[test]
fn links_out_of_the_folder_are_not_followed() {
    let d = company();
    let outside = test_tmp();
    fs::write(outside.path().join("secret.csv"), "x").unwrap();
    std::os::unix::fs::symlink(outside.path().join("secret.csv"), d.path().join("link.csv")).unwrap();
    std::os::unix::fs::symlink(outside.path(), d.path().join("linked dir")).unwrap();
    let g = grant(d.path()).unwrap();
    let w = walk(&g).unwrap();
    assert!(w.files.iter().all(|f| !f.rel.contains("link")));
    assert!(read(&g, "link.csv").is_err());
    assert!(read(&g, "linked dir/secret.csv").is_err());
}

#[test]
fn system_folders_cant_be_granted() {
    #[cfg(target_os = "macos")]
    assert!(grant(std::path::Path::new("/System")).is_err());
    #[cfg(windows)]
    {
        assert!(grant(std::path::Path::new(r"C:\Windows")).is_err());
        assert!(grant(std::path::Path::new(r"C:\Program Files")).is_err());
    }
}
