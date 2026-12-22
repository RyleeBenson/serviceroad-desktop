use sr_agent::desk::*;
use sr_agent::local::*;
use std::fs;
use std::path::{Path, PathBuf};

struct T { _d: tempfile::TempDir, base: PathBuf }
fn place() -> T {
    let d = tempfile::Builder::new().prefix("srlocal").tempdir_in(std::env::var_os("SR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir)).unwrap();
    let base = dunce::canonicalize(d.path()).unwrap();
    fs::create_dir_all(base.join("Work/notes-server/dist/lib")).unwrap();
    fs::create_dir_all(base.join("Work/Quotes")).unwrap();
    fs::create_dir_all(base.join("Safe")).unwrap();
    fs::write(base.join("Work/notes-server/package.json"), "{}").unwrap();
    fs::write(base.join("Work/notes-server/dist/index.js"), "1").unwrap();
    fs::write(base.join("Work/Quotes/jobs.db"), "data").unwrap();
    fs::write(base.join("Safe/tool"), "bin").unwrap();
    T { _d: d, base }
}
fn desk(folders: &[(&Path, Level)], most: Level) -> Desk {
    Desk { rules: Rules { folders: folders.iter().map(|(p, l)| FolderGrant { root: p.to_path_buf(), level: *l }).collect(), ..Default::default() }, limits: Limits { level: Some(most), may_skip: true, whole: true }, kept: "/kept".into(), scratch: "/scratch".into() }
}
fn s(p: &Path) -> String { p.to_string_lossy().to_string() }
fn code(t: &T, args: &[String]) -> Code { Code::of(&t.base.join("Safe/tool"), args, &Code::default()) }

#[test]
fn a_script_osmo_could_change_is_at_risk_and_look_only_is_not() {
    let t = place();
    let c = code(&t, &[s(&t.base.join("Work/notes-server/dist/index.js"))]);
    assert!(c.at_risk(&desk(&[], Level::Full)).is_none());
    assert!(c.at_risk(&desk(&[(&t.base.join("Work"), Level::Look)], Level::Full)).is_none());
    for l in [Level::Change, Level::Full] {
        assert!(c.at_risk(&desk(&[(&t.base.join("Work"), l)], Level::Full)).is_some());
        // The owner's limit counts: a folder set to Full when only looking is allowed can't be changed.
        assert!(c.at_risk(&desk(&[(&t.base.join("Work"), l)], Level::Look)).is_none());
    }
    // One folder set lower inside one that is open.
    assert!(c.at_risk(&desk(&[(&t.base.join("Work"), Level::Full), (&t.base.join("Work/notes-server"), Level::Look)], Level::Full)).is_none());
}

#[test]
fn files_the_script_loads_count_too() {
    let t = place();
    let c = code(&t, &[s(&t.base.join("Work/notes-server/dist/index.js"))]);
    // Only a folder beside or under the script is open: the script can't be changed, but what it loads can.
    assert!(c.at_risk(&desk(&[(&t.base.join("Work/notes-server/dist/lib"), Level::Change)], Level::Full)).is_some());
    assert!(c.at_risk(&desk(&[(&t.base.join("Work/Quotes"), Level::Change)], Level::Full)).is_none());
}

#[test]
fn a_program_a_project_flag_and_a_line_for_a_shell_are_seen() {
    let t = place();
    let work = t.base.join("Work");
    let d = desk(&[(&work, Level::Change)], Level::Full);
    assert!(Code::of(&work.join("notes-server/dist/index.js"), &[], &Code::default()).at_risk(&d).is_some());
    let plain = s(&work.join("Quotes"));
    assert!(code(&t, &["--directory".into(), plain.clone()]).at_risk(&d).is_some());
    assert!(code(&t, &[format!("--directory={plain}")]).at_risk(&d).is_some());
    assert!(code(&t, &["-c".into(), format!("cd {} && node dist/index.js", s(&work.join("notes-server")))]).at_risk(&d).is_some());
    let env = |k: &str, v: &Path| Code::from_env([(&k.to_string(), &s(v))]);
    assert!(Code::of(&t.base.join("Safe/tool"), &[], &env("PYTHONPATH", &work.join("Quotes"))).at_risk(&d).is_some());
    assert!(Code::of(&t.base.join("Safe/tool"), &[], &env("NOTES_DIR", &work.join("Quotes"))).at_risk(&d).is_none());
}

#[test]
fn what_a_server_works_on_is_not_its_code() {
    let t = place();
    let d = desk(&[(&t.base.join("Work"), Level::Full)], Level::Full);
    let c = code(&t, &[s(&t.base.join("Work/Quotes")), s(&t.base.join("Work/Quotes/jobs.db"))]);
    assert_eq!(c.files, vec![t.base.join("Safe/tool")]);
    assert!(c.at_risk(&d).is_none());
}

#[cfg(unix)]
#[test]
fn a_link_is_judged_where_it_is_and_where_it_points() {
    let t = place();
    let d = desk(&[(&t.base.join("Work"), Level::Change)], Level::Full);
    std::os::unix::fs::symlink(t.base.join("Work/notes-server/dist/index.js"), t.base.join("Safe/out.js")).unwrap();
    std::os::unix::fs::symlink(t.base.join("Safe/tool"), t.base.join("Work/Quotes/in")).unwrap();
    assert!(code(&t, &[s(&t.base.join("Safe/out.js"))]).at_risk(&d).is_some());
    assert!(code(&t, &[s(&t.base.join("Work/Quotes/in"))]).at_risk(&d).is_some());
}

#[test]
fn a_changed_script_no_longer_matches_what_was_allowed() {
    let t = place();
    let js = t.base.join("Work/notes-server/dist/index.js");
    let args = vec![s(&js)];
    let now = || print("/x/tool", &args, &["TOKEN".into()], &code(&t, &args));
    let was = now();
    assert_eq!(was, now());
    fs::write(&js, "2").unwrap();
    assert_ne!(was, now());
    fs::write(&js, "1").unwrap();
    assert_eq!(was, now());
    assert_ne!(was, print("/x/tool", &args, &[], &code(&t, &args)));
}

#[test]
fn a_server_saving_its_own_notes_is_not_a_change() {
    let t = place();
    let data = t.base.join("Safe/notes.json");
    fs::write(&data, "[]").unwrap();
    let args = vec![s(&t.base.join("Work/notes-server/dist/index.js")), s(&data)];
    let was = print("node", &args, &[], &code(&t, &args));
    fs::write(&data, "[1]").unwrap();
    assert_eq!(was, print("node", &args, &[], &code(&t, &args)));
    // It still counts for where it sits: a settings file OSMO could change is refused.
    assert!(code(&t, &args[1..]).at_risk(&desk(&[(&t.base.join("Safe"), Level::Change)], Level::Full)).is_some());
}

#[test]
fn only_a_full_path_or_a_known_runner() {
    let t = place();
    assert!(program(&s(&t.base.join("Safe/tool"))).is_ok());
    for c in ["bash", "./tool", "tool", "", "rm", "../node"] {
        assert!(program(c).is_err(), "{c}");
    }
    assert!(program(&s(&t.base.join("Safe/none"))).unwrap_err().contains("no program"));
}

#[test]
fn arguments_split_and_show_the_same() {
    assert_eq!(split(r#"-y @a/b "/My Files/x" --t='a b' """#).unwrap(), vec!["-y", "@a/b", "/My Files/x", "--t=a b", ""]);
    assert!(split("\"open").is_err());
    let a = split(r#"-y "/My Files/x""#).unwrap();
    assert_eq!(shown("npx", &a), r#"npx -y "/My Files/x""#);
}
