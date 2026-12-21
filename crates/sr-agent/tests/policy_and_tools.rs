use std::fs;
use std::path::{Path, PathBuf};

use sr_agent::audit::{verify, AuditError, AuditQueue};
use sr_agent::policy::{Access, FolderRule, Placeholders, Policy, ResolvedPolicy};
use sr_agent::tools::{file_read_text, files_list};
use sr_agent::{check, Denied, Want};

/// A temp folder for a test. SR_TEST_TMP moves it: on Windows the SYSTEM
/// account's temp folder is C:\Windows\SystemTemp, which the device side
/// rightly refuses as a system folder (the Azure build runs tests as SYSTEM).
fn test_tmp() -> tempfile::TempDir {
    match std::env::var_os("SR_TEST_TMP") {
        Some(d) => tempfile::tempdir_in(d).unwrap(),
        None => tempfile::tempdir().unwrap(),
    }
}


struct Fixture {
    _tmp: tempfile::TempDir,
    docs: PathBuf,
    shared: PathBuf,
    outside: PathBuf,
    policy: ResolvedPolicy,
}

/// docs/            read-write   (as %DOCUMENTS%)
///   HR/            blocked
///   Archive/       read-only (more specific rule)
/// shared/          read-only
/// outside/         not shared
fn fixture() -> Fixture {
    let tmp = test_tmp();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let docs = root.join("docs");
    let shared = root.join("shared");
    let outside = root.join("outside");
    for d in [&docs, &docs.join("HR"), &docs.join("Archive"), &shared, &outside] {
        fs::create_dir_all(d).unwrap();
    }
    fs::write(docs.join("fuel.csv"), "unit,litres\nPU-901,80\n").unwrap();
    fs::write(docs.join("HR").join("pay.csv"), "secret").unwrap();
    fs::write(docs.join("notes.exe"), "x").unwrap();
    fs::write(docs.join(".hidden.csv"), "x").unwrap();
    fs::write(shared.join("rates.txt"), "rates").unwrap();
    fs::write(outside.join("private.csv"), "nope").unwrap();

    let mut ph = Placeholders::default();
    ph.0.insert("%DOCUMENTS%".into(), docs.clone());
    let p = Policy {
        version: 3,
        folders: vec![
            FolderRule { path: "%DOCUMENTS%".into(), access: Access::ReadWrite },
            FolderRule { path: "%DOCUMENTS%\\Archive".into(), access: Access::Read },
            FolderRule { path: shared.to_string_lossy().into(), access: Access::Read },
        ],
        blocked: vec!["%DOCUMENTS%/HR".into()],
        file_types: vec!["csv".into(), "txt".into(), ".XLSX".into()],
        max_file_mb: 1,
    };
    let policy = ResolvedPolicy::resolve(&p, &ph);
    assert!(policy.problems.is_empty(), "{:?}", policy.problems);
    Fixture { _tmp: tmp, docs, shared, outside, policy }
}

#[test]
fn reads_an_allowed_file_and_names_the_rule() {
    let f = fixture();
    let c = check(&f.policy, &f.docs.join("fuel.csv"), Want::Read).unwrap();
    assert_eq!(c.rule, "%DOCUMENTS%");
    let t = file_read_text(&f.policy, &f.docs.join("fuel.csv")).unwrap();
    assert!(t.text.contains("PU-901"));
    assert_eq!(t.sha256.len(), 64);
}

#[test]
fn refuses_escapes() {
    let f = fixture();
    let p = &f.policy;
    assert_eq!(check(p, Path::new("fuel.csv"), Want::Read), Err(Denied::NotAbsolute));
    assert_eq!(check(p, &f.docs.join("..").join("outside").join("private.csv"), Want::Read), Err(Denied::NotAllowed));
    assert_eq!(check(p, &f.outside.join("private.csv"), Want::Read), Err(Denied::NotAllowed));
    assert_eq!(check(p, &f.docs.join("HR").join("pay.csv"), Want::Read), Err(Denied::Blocked));
    assert_eq!(check(p, &f.docs.join("HR"), Want::List), Err(Denied::Blocked));
    assert!(matches!(check(p, &f.docs.join("fuel.csv:stream"), Want::Read), Err(Denied::BadName(_))));
    assert!(matches!(check(p, &f.docs.join("NUL.csv"), Want::Create), Err(Denied::BadName(_))));
    assert!(matches!(check(p, &f.docs.join("notes.exe"), Want::Read), Err(Denied::FileType(_))));
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn block_ignores_case_where_the_file_system_does() {
    let f = fixture();
    let sneaky = f.docs.join("hr").join("pay.csv");
    // On a case-insensitive disk this opens the blocked file; it must be refused.
    if sneaky.exists() {
        assert_eq!(check(&f.policy, &sneaky, Want::Read), Err(Denied::Blocked));
    }
}

#[cfg(unix)]
#[test]
fn refuses_a_link_that_points_outside() {
    let f = fixture();
    std::os::unix::fs::symlink(&f.outside, f.docs.join("shortcut")).unwrap();
    std::os::unix::fs::symlink(f.outside.join("private.csv"), f.docs.join("looks-fine.csv")).unwrap();
    assert_eq!(check(&f.policy, &f.docs.join("shortcut").join("private.csv"), Want::Read), Err(Denied::NotAllowed));
    assert_eq!(check(&f.policy, &f.docs.join("looks-fine.csv"), Want::Read), Err(Denied::NotAllowed));
    let names: Vec<String> = files_list(&f.policy, &f.docs).unwrap().entries.into_iter().map(|e| e.name).collect();
    assert!(!names.contains(&"shortcut".to_string()) && !names.contains(&"looks-fine.csv".to_string()));
}

#[test]
fn create_respects_access_and_never_overwrites() {
    let f = fixture();
    let p = &f.policy;
    assert!(check(p, &f.docs.join("Fuel by truck.xlsx"), Want::Create).is_ok());
    assert_eq!(check(p, &f.docs.join("fuel.csv"), Want::Create), Err(Denied::Exists));
    assert_eq!(check(p, &f.shared.join("new.csv"), Want::Create), Err(Denied::ReadOnly));
    // The more specific read-only rule wins inside a read-write share.
    assert_eq!(check(p, &f.docs.join("Archive").join("new.csv"), Want::Create), Err(Denied::ReadOnly));
    assert!(matches!(check(p, &f.docs.join("new.pdf"), Want::Create), Err(Denied::FileType(_))));
}

#[test]
fn refuses_files_over_the_size_limit() {
    let f = fixture();
    fs::write(f.docs.join("big.csv"), vec![b'a'; 1024 * 1024 + 1]).unwrap();
    assert!(matches!(check(&f.policy, &f.docs.join("big.csv"), Want::Read), Err(Denied::TooLarge { .. })));
}

#[test]
fn listing_hides_blocked_hidden_and_disallowed() {
    let f = fixture();
    let l = files_list(&f.policy, &f.docs).unwrap();
    let names: Vec<&str> = l.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["Archive", "fuel.csv"]);
    assert!(!l.truncated);
}

#[test]
fn reads_excel_style_csv_encodings() {
    let f = fixture();
    fs::write(f.docs.join("bom.csv"), b"\xEF\xBB\xBFunit\nPU-901\n").unwrap();
    assert!(file_read_text(&f.policy, &f.docs.join("bom.csv")).unwrap().text.starts_with("unit"));
    fs::write(f.docs.join("old.csv"), b"price\n\x80100 \x96 caf\xE9\n").unwrap();
    assert_eq!(file_read_text(&f.policy, &f.docs.join("old.csv")).unwrap().text, "price\n€100 – café\n");
}

#[test]
fn bad_folders_are_reported_not_hidden() {
    let ph = Placeholders::default();
    let p = Policy {
        version: 1,
        folders: vec![
            FolderRule { path: "%DOCUMENTS%".into(), access: Access::Read },
            FolderRule { path: "/no/such/folder".into(), access: Access::Read },
            FolderRule { path: "relative/path".into(), access: Access::Read },
            FolderRule { path: "/usr".into(), access: Access::Read },
        ],
        blocked: vec![],
        file_types: vec!["csv".into()],
        max_file_mb: 5,
    };
    let r = ResolvedPolicy::resolve(&p, &ph);
    assert!(r.folders.is_empty());
    // On Windows "/usr" is not a full path, so it is the same kind of problem as
    // the others; %DOCUMENTS% is only a problem where this account has no
    // Documents folder (the SYSTEM account on the Windows build machine).
    let docs_missing = dirs::document_dir().map_or(true, |d| !d.is_dir());
    let want = if cfg!(windows) { 3 + usize::from(docs_missing) } else { 4 };
    assert_eq!(r.problems.len(), want, "{:?}", r.problems);
}

#[test]
fn audit_chain_detects_edits() {
    let tmp = test_tmp();
    let path = tmp.path().join("audit.jsonl");
    let mut q = AuditQueue::open(&path, "desk-1").unwrap();
    q.append("policy.loaded", serde_json::json!({"version": 3})).unwrap();
    q.append("tool.call", serde_json::json!({"tool": "file_read", "path": "C:\\Docs\\fuel.csv"})).unwrap();
    assert_eq!(verify(&path).unwrap().0, 2);

    // Reopening continues the chain.
    let mut q = AuditQueue::open(&path, "desk-1").unwrap();
    assert_eq!(q.append("run.end", serde_json::json!({})).unwrap().seq, 2);

    // Editing a past line breaks it.
    let s = fs::read_to_string(&path).unwrap().replace("fuel.csv", "pay.csv");
    fs::write(&path, s).unwrap();
    assert!(matches!(verify(&path), Err(AuditError::Broken { seq: 1 })));
    assert!(AuditQueue::open(&path, "desk-1").is_err());
}

#[test]
fn writes_a_new_csv_safely() {
    use sr_agent::tools::file_write_csv;
    let f = fixture();
    let rows = vec![
        vec!["Unit".to_string(), "Litres".to_string(), "Note".to_string()],
        vec!["PU-901".into(), "-80".into(), "=HYPERLINK(\"x\")".into()],
        vec!["HV-202".into(), "120".into(), "tow, then shop".into()],
    ];
    let w = file_write_csv(&f.policy, &f.docs.join("Fuel by truck.csv"), &rows).unwrap();
    let s = fs::read_to_string(&w.path).unwrap();
    assert!(s.starts_with('\u{FEFF}'));
    assert!(s.contains("PU-901,-80,\"'=HYPERLINK(\"\"x\"\")\""), "{s}");
    assert!(s.contains("\"tow, then shop\""));
    // Second save with the same name is refused, and nothing temp is left behind.
    assert_eq!(file_write_csv(&f.policy, &f.docs.join("Fuel by truck.csv"), &rows), Err(Denied::Exists));
    assert_eq!(file_write_csv(&f.policy, &f.shared.join("x.csv"), &rows), Err(Denied::ReadOnly));
    assert!(fs::read_dir(&f.docs).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().ends_with(".tmp")));
}

#[test]
fn a_damaged_log_is_kept_and_a_new_one_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("device.jsonl");
    let mut q = AuditQueue::open(&path, "pc").unwrap();
    q.append("file_read", serde_json::json!({ "n": 1 })).unwrap();
    // Two writers with the same number, as 0.1.12 could write.
    AuditQueue::open(&path, "pc").unwrap().append("file_read", serde_json::json!({ "n": 2 })).unwrap();
    q.append("file_read", serde_json::json!({ "n": 3 })).unwrap();
    assert!(matches!(verify(&path), Err(AuditError::Broken { .. })));
    let before = std::fs::read(&path).unwrap();
    AuditQueue::open_or_restart(&path, "pc").unwrap().append("file_read", serde_json::json!({ "n": 4 })).unwrap();
    assert_eq!(verify(&path).unwrap().0, 2);
    let kept = std::fs::read_dir(dir.path()).unwrap().flatten().find(|e| e.file_name().to_string_lossy().contains("damaged")).unwrap();
    assert_eq!(std::fs::read(kept.path()).unwrap(), before);
    assert!(std::fs::read_to_string(&path).unwrap().lines().next().unwrap().contains("log_restarted"));
}
