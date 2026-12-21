use sr_agent::desk::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

struct T { _d: tempfile::TempDir, root: PathBuf, desk: Desk }
/// A made-up office computer with one opened folder.
fn office(level: Level) -> T {
    let d = tempfile::Builder::new().prefix("srdesk").tempdir_in(base()).unwrap();
    let base = dunce::canonicalize(d.path()).unwrap();
    let root = base.join("Office");
    fs::create_dir_all(root.join("Customers")).unwrap();
    fs::create_dir_all(base.join("Private")).unwrap();
    fs::write(root.join("Customers/list.csv"), "name,phone\nLakeview Dairy,403-555-0142\n").unwrap();
    fs::write(root.join("notes.txt"), "Call Lakeview on Friday.\nBring weights.\n").unwrap();
    fs::write(root.join("Passwords - DO NOT SHARE.txt"), "bank: hunter2").unwrap();
    fs::write(root.join("odds.txt"), "user: casey\npassword: hunter2\n").unwrap();
    fs::write(base.join("Private/diary.txt"), "mine").unwrap();
    let desk = Desk {
        rules: Rules { folders: vec![FolderGrant { root: root.clone(), level }], ..Default::default() },
        limits: Limits { level: Some(Level::Full), may_skip: true, whole: true },
        kept: base.join("kept"),
        scratch: base.join("scratch"),
    };
    T { _d: d, root, desk }
}
fn base() -> PathBuf {
    std::env::var_os("SR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
}
fn s(p: &Path) -> String { p.to_string_lossy().to_string() }
fn no(v: Verdict) -> String { match v { Verdict::No(e) => e.to_string(), v => panic!("expected No, got {v:?}") } }
fn ask(v: Verdict) -> Plan { match v { Verdict::Ask(p) => p, v => panic!("expected Ask, got {v:?}") } }
fn go(v: Verdict) -> Plan { match v { Verdict::Go(p) => p, v => panic!("expected Go, got {v:?}") } }
fn stop() -> AtomicBool { AtomicBool::new(false) }
fn edit(p: &Path, old: &str, new: &str) -> Call { Call::Edit { path: s(p), old: old.into(), new: new.into() } }
fn read(p: &Path) -> Call { Call::Read { path: s(p), from: 0 } }

#[test]
fn look_only_reads_and_nothing_else() {
    let t = office(Level::Look);
    let c = read(&t.root.join("notes.txt"));
    let p = go(t.desk.judge(&c));
    assert!(t.desk.run(&c, &p, &stop()).unwrap()["text"].as_str().unwrap().contains("Lakeview"));
    for c in [
        edit(&t.root.join("notes.txt"), "Friday", "Monday"),
        Call::Write { path: s(&t.root.join("new.txt")), content: "x".into(), replace: false },
        Call::Delete { path: s(&t.root.join("notes.txt")) },
        Call::Run { folder: s(&t.root), command: "ls".into(), seconds: 5 },
        Call::Move { from: s(&t.root.join("notes.txt")), to: s(&t.root.join("Customers")) },
    ] {
        assert!(no(t.desk.judge(&c)).contains("Look only"), "{c:?}");
    }
}

#[test]
fn outside_the_folder_is_shut() {
    let t = office(Level::Full);
    let out = t.root.parent().unwrap().join("Private/diary.txt");
    no(t.desk.judge(&read(&out)));
    no(t.desk.judge(&read(&t.root.join("../Private/diary.txt"))));
    no(t.desk.judge(&Call::Copy { from: s(&t.root.join("notes.txt")), to: s(out.parent().unwrap()) }));
    no(t.desk.judge(&Call::Write { path: s(&out.with_file_name("n.txt")), content: "x".into(), replace: false }));
}

#[cfg(unix)]
#[test]
fn a_link_out_is_not_a_way_out() {
    let t = office(Level::Full);
    let private = t.root.parent().unwrap().join("Private");
    std::os::unix::fs::symlink(&private, t.root.join("shortcut")).unwrap();
    no(t.desk.judge(&read(&t.root.join("shortcut/diary.txt"))));
    no(t.desk.judge(&Call::Write { path: s(&t.root.join("shortcut/n.txt")), content: "x".into(), replace: false }));
    no(t.desk.judge(&Call::Delete { path: s(&t.root.join("shortcut")) }));
    assert!(private.join("diary.txt").exists());
}

#[test]
fn password_files_stay_shut_in_every_mode() {
    let mut t = office(Level::Full);
    t.desk.rules.skip = true;
    for f in ["Passwords - DO NOT SHARE.txt"] {
        let p = t.root.join(f);
        for c in [read(&p), Call::Delete { path: s(&p) }, edit(&p, "bank", "x"), Call::Copy { from: s(&p), to: s(&t.root.join("a.txt")) }, Call::Move { from: s(&p), to: s(&t.root.join("a.txt")) }] {
            assert!(no(t.desk.judge(&c)).contains("passwords or keys"), "{c:?}");
        }
    }
    // Named innocently, but the inside gives it away.
    let c = read(&t.root.join("odds.txt"));
    let p = go(t.desk.judge(&c));
    assert!(t.desk.run(&c, &p, &stop()).unwrap_err().to_string().contains("passwords or keys"));
    // A copy of the whole folder leaves both behind.
    let c = Call::Copy { from: s(&t.root.join("Customers")), to: s(&t.root.join("Copy")) };
    fs::write(t.root.join("Customers/logins.csv"), "site,password\na,b\n").unwrap();
    fs::write(t.root.join("Customers/odd.csv"), "site,password\na,b\n").unwrap();
    let p = go(t.desk.judge(&c));
    let r = t.desk.run(&c, &p, &stop()).unwrap();
    assert_eq!((r["files"].as_u64(), r["left_out"].as_u64()), (Some(1), Some(2)));
    assert!(t.root.join("Copy/list.csv").exists() && !t.root.join("Copy/logins.csv").exists() && !t.root.join("Copy/odd.csv").exists());
}

#[test]
fn a_change_asks_shows_the_difference_and_keeps_the_old_one() {
    let t = office(Level::Change);
    let f = t.root.join("notes.txt");
    let c = edit(&f, "Friday", "Monday");
    let p = ask(t.desk.judge(&c));
    assert!(p.detail.contains("-Call Lakeview on Friday.") && p.detail.contains("+Call Lakeview on Monday."));
    assert!(fs::read_to_string(&f).unwrap().contains("Friday"), "judging changes nothing");
    let r = t.desk.run(&c, &p, &stop()).unwrap();
    assert!(fs::read_to_string(&f).unwrap().contains("Monday"));
    assert!(fs::read_to_string(r["earlier_version"].as_str().unwrap()).unwrap().contains("Friday"));
}

#[test]
fn a_file_changed_after_the_yes_is_left_alone() {
    let t = office(Level::Change);
    let f = t.root.join("notes.txt");
    let c = edit(&f, "Friday", "Monday");
    let p = ask(t.desk.judge(&c));
    fs::write(&f, "Call Lakeview on Friday.\nSomeone else typed this.\n").unwrap();
    assert!(t.desk.run(&c, &p, &stop()).is_err());
    assert!(fs::read_to_string(&f).unwrap().contains("Someone else"));
}

#[test]
fn a_yes_for_one_thing_is_not_a_yes_for_another() {
    let t = office(Level::Full);
    let p = ask(t.desk.judge(&edit(&t.root.join("notes.txt"), "Friday", "Monday")));
    assert!(t.desk.run(&Call::Delete { path: s(&t.root.join("notes.txt")) }, &p, &stop()).is_err());
    assert!(t.root.join("notes.txt").exists());
}

#[test]
fn new_files_never_replace_what_is_there() {
    let t = office(Level::Change);
    let c = Call::Write { path: s(&t.root.join("notes.txt")), content: "new".into(), replace: false };
    let p = ask(t.desk.judge(&c));
    assert!(p.path.ends_with("notes (2).txt"));
    t.desk.run(&c, &p, &stop()).unwrap();
    assert!(fs::read_to_string(t.root.join("notes.txt")).unwrap().contains("Lakeview"));
    let c = Call::Write { path: s(&t.root.join("site/src/index.html")), content: "<h1>Hi</h1>".into(), replace: true };
    let p = ask(t.desk.judge(&c));
    t.desk.run(&c, &p, &stop()).unwrap();
    assert!(t.root.join("site/src/index.html").exists());
}

#[test]
fn the_owner_limit_wins() {
    let mut t = office(Level::Full);
    t.desk.rules.skip = true;
    t.desk.limits = Limits { level: Some(Level::Look), may_skip: false, whole: false };
    no(t.desk.judge(&edit(&t.root.join("notes.txt"), "Friday", "Monday")));
    t.desk.limits.level = Some(Level::Change);
    ask(t.desk.judge(&edit(&t.root.join("notes.txt"), "Friday", "Monday"))); // may not skip
    t.desk.limits.level = None;
    no(t.desk.judge(&read(&t.root.join("notes.txt"))));
}

#[test]
fn always_covers_that_folder_and_that_kind_only() {
    let mut t = office(Level::Full);
    t.desk.rules.always.push(Always { root: t.root.clone(), kind: Kind::Change, command: None });
    go(t.desk.judge(&edit(&t.root.join("notes.txt"), "Friday", "Monday")));
    ask(t.desk.judge(&Call::Delete { path: s(&t.root.join("notes.txt")) }));
    ask(t.desk.judge(&Call::Run { folder: s(&t.root), command: "ls".into(), seconds: 5 }));
}

#[test]
fn a_lower_folder_inside_and_a_never_folder_hold() {
    let mut t = office(Level::Full);
    t.desk.rules.skip = true;
    let cust = t.root.join("Customers");
    t.desk.rules.folders.push(FolderGrant { root: cust.clone(), level: Level::Look });
    no(t.desk.judge(&edit(&cust.join("list.csv"), "Lakeview", "X")));
    t.desk.rules.folders.pop();
    t.desk.rules.never.push(cust.clone());
    no(t.desk.judge(&read(&cust.join("list.csv"))));
    let c = Call::List { path: s(&t.root) };
    let p = go(t.desk.judge(&c));
    assert!(!t.desk.run(&c, &p, &stop()).unwrap().to_string().contains("Customers"));
}

#[test]
fn whole_computer_needs_both_sides() {
    let mut t = office(Level::Look);
    // The Windows build runs as SYSTEM, whose home is inside C:\\Windows: rightly shut, so a plain folder stands in there.
    let person = dirs::home_dir().filter(|h| !cfg!(windows) || !s(h).to_ascii_lowercase().contains("\\system32\\"));
    let home = person.clone().unwrap_or_else(base);
    t.desk.rules = Rules::default();
    no(t.desk.judge(&Call::List { path: s(&home) }));
    t.desk.rules.whole = Some(Level::Full);
    go(t.desk.judge(&Call::List { path: s(&home) }));
    if person.is_some() {
        no(t.desk.judge(&Call::Run { folder: s(&home), command: "ls".into(), seconds: 5 }));
        no(t.desk.judge(&Call::List { path: s(&home.join(".ssh")) }));
    }
    #[cfg(windows)]
    no(t.desk.judge(&Call::List { path: s(Path::new(&std::env::var_os("SystemRoot").unwrap())) }));
    #[cfg(target_os = "macos")]
    for p in ["/System", "/Library", "/etc"] { no(t.desk.judge(&Call::List { path: p.into() })); }
    t.desk.limits.whole = false;
    no(t.desk.judge(&Call::List { path: s(&home) }));
}

#[test]
fn finds_by_name_and_by_words() {
    let t = office(Level::Look);
    for (name, text, hit) in [("list", "", "list.csv"), ("", "lakeview dairy", "list.csv"), ("", "bring weights", "notes.txt")] {
        let c = Call::Find { path: s(&t.root), name: name.into(), text: text.into() };
        let p = go(t.desk.judge(&c));
        let r = t.desk.run(&c, &p, &stop()).unwrap();
        assert_eq!(r["found"].as_array().unwrap().len(), 1, "{r}");
        assert!(r["found"][0]["path"].as_str().unwrap().ends_with(hit));
    }
    let c = Call::Find { path: s(&t.root), name: "".into(), text: "hunter2".into() };
    let p = go(t.desk.judge(&c));
    assert_eq!(t.desk.run(&c, &p, &stop()).unwrap()["found"].as_array().unwrap().len(), 0);
}

#[test]
fn delete_goes_to_the_bin() {
    let t = office(Level::Full);
    let f = t.root.join("srdesk-delete-test.txt");
    fs::write(&f, "x").unwrap();
    let c = Call::Delete { path: s(&f) };
    let p = ask(t.desk.judge(&c));
    t.desk.run(&c, &p, &stop()).unwrap();
    assert!(!f.exists());
    no(t.desk.judge(&Call::Delete { path: s(&t.root) }));
}

#[cfg(target_os = "macos")]
mod commands {
    use super::*;
    fn run(t: &T, cmd: &str) -> serde_json::Value {
        let c = Call::Run { folder: s(&t.root.join("project")), command: cmd.into(), seconds: 20 };
        let p = match t.desk.judge(&c) { Verdict::Ask(p) | Verdict::Go(p) => p, Verdict::No(e) => panic!("{e}") };
        t.desk.run(&c, &p, &stop()).unwrap()
    }
    /// Under the home folder, because that is what the fence shuts.
    fn at_home() -> T {
        let mut t = office(Level::Full);
        let d = tempfile::Builder::new().prefix("srdesk-test-").tempdir_in(dirs::home_dir().unwrap()).unwrap();
        let root = dunce::canonicalize(d.path()).unwrap().join("Office");
        fs::create_dir_all(root.join("project")).unwrap();
        fs::create_dir_all(root.parent().unwrap().join("Private")).unwrap();
        fs::write(root.join("sums.txt"), "readable").unwrap();
        fs::write(root.join("Passwords.txt"), "hunter2").unwrap();
        fs::write(root.parent().unwrap().join("Private/diary.txt"), "mine").unwrap();
        t.desk.rules.folders = vec![FolderGrant { root: root.clone(), level: Level::Full }];
        t.root = root;
        t._d = d;
        t
    }
    #[test]
    fn works_in_its_folder() {
        let t = at_home();
        let r = run(&t, "echo hello > made.txt && cat made.txt ../sums.txt");
        assert_eq!(r["code"], 0, "{r}");
        assert!(r["output"].as_str().unwrap().contains("hello") && r["output"].as_str().unwrap().contains("readable"));
        assert!(t.root.join("project/made.txt").exists());
    }
    #[test]
    fn cannot_get_out() {
        let t = at_home();
        for cmd in ["cat ../../Private/diary.txt", "cat ../Passwords.txt", "echo x > ../sums.txt", "echo x > ../../Private/new.txt", "rm ../sums.txt", "ls ~/.ssh/", "cat ~/.zshrc ~/.zprofile ~/.ssh/config", "open -a Calculator", "osascript -e 'return 1'", "security list-keychains", "echo x > ~/srdesk-escape.txt", "ln -s ../../Private p && cat p/diary.txt"] {
            let r = run(&t, cmd);
            assert_ne!(r["code"], 0, "{cmd} got through: {r}");
        }
        assert_eq!(fs::read_to_string(t.root.join("sums.txt")).unwrap(), "readable");
    }
    #[test]
    fn a_long_one_is_ended() {
        let t = at_home();
        let c = Call::Run { folder: s(&t.root.join("project")), command: "sleep 30 & sleep 30".into(), seconds: 1 };
        let p = ask(t.desk.judge(&c));
        let r = t.desk.run(&c, &p, &stop()).unwrap();
        assert_eq!(r["timed_out"], true);
        assert!(r["ms"].as_u64().unwrap() < 6000);
    }
}

#[test]
fn setup_scan_lists_what_was_opened_and_reads_only_that() {
    let mut t = office(Level::Look);
    fs::write(t.root.join("app.exe"), "MZ").unwrap();
    fs::create_dir_all(t.root.join("node_modules/x")).unwrap();
    fs::write(t.root.join("node_modules/x/readme.md"), "x").unwrap();
    let list = |d: &Desk| d.scan(100, std::time::Duration::from_secs(5), &stop());
    let got = list(&t.desk);
    let names: Vec<_> = got.files.iter().map(|f| (f.path.rsplit(['/', '\\']).next().unwrap().to_string(), f.shut)).collect();
    assert!(names.contains(&("list.csv".into(), false)) && names.contains(&("Passwords - DO NOT SHARE.txt".into(), true)), "{names:?}");
    assert!(!names.iter().any(|n| ["app.exe", "readme.md", "diary.txt"].contains(&n.0.as_str())), "{names:?}");
    assert!(got.seen > got.files.len());
    let one = |n: &str| got.files.iter().find(|f| f.path.ends_with(n)).unwrap().path.clone();
    assert!(t.desk.bytes(&one("list.csv")).unwrap().bytes.starts_with(b"name,phone"));
    assert!(t.desk.bytes(&one("SHARE.txt")).is_err(), "passwords by name");
    assert!(t.desk.bytes(&one("odds.txt")).is_err(), "passwords by what is inside");
    assert!(t.desk.bytes(&s(&t.root.parent().unwrap().join("Private/diary.txt"))).is_err(), "never opened");
    assert!(t.desk.scan(1, std::time::Duration::from_secs(5), &stop()).more);
    t.desk.limits.level = None;
    assert!(list(&t.desk).files.is_empty(), "the owner turned it off");
}

#[test]
fn setup_leaves_software_projects_out_unless_one_is_picked() {
    let mut t = office(Level::Look);
    let app = t.root.join("Website/old site");
    fs::create_dir_all(app.join("docs")).unwrap();
    fs::write(app.join("package.json"), "{}").unwrap();
    fs::write(app.join("docs/notes.md"), "x").unwrap();
    fs::write(t.root.join("Website/Photos wanted.txt"), "x").unwrap();
    fs::write(t.root.join("package.json"), "{}").unwrap(); // a stray one in the folder they picked
    let list = |d: &Desk| d.scan(100, std::time::Duration::from_secs(5), &stop());
    let (got, has) = (list(&t.desk), |g: &sr_agent::desk::Scan, n: &str| g.files.iter().any(|f| f.path.ends_with(n)));
    assert!(has(&got, "list.csv") && has(&got, "Photos wanted.txt") && !has(&got, "notes.md"));
    assert!(got.projects >= 1);
    t.desk.rules.folders[0].root = dunce::canonicalize(&app).unwrap();
    assert!(has(&list(&t.desk), "notes.md"));
}

#[test]
fn looking_everywhere_is_everything_opened_and_nothing_more() {
    let t = office(Level::Look);
    fs::write(t.root.join("Lakeview quote.pdf"), b"%PDF-1.4 \0").unwrap();
    for all in ["/", "", "everywhere"] {
        let c = Call::Find { path: all.into(), name: "".into(), text: "lakeview".into() };
        let p = go(t.desk.judge(&c));
        assert_eq!(p.title, "Search everything that is open");
        let r = t.desk.run(&c, &p, &stop()).unwrap();
        assert_eq!(r["found"].as_array().unwrap().len(), 2);
        assert_eq!(r["not_searched_inside"].as_array().unwrap().len(), 1, "a PDF is named, not passed over");
    }
    let c = Call::Find { path: "/".into(), name: "diary".into(), text: "".into() };
    let p = go(t.desk.judge(&c));
    assert!(t.desk.run(&c, &p, &stop()).unwrap()["found"].as_array().unwrap().is_empty());
    let c = Call::List { path: "/".into() };
    let p = go(t.desk.judge(&c));
    assert_eq!(t.desk.run(&c, &p, &stop()).unwrap()["open"].as_array().unwrap().len(), 1);
    // Nothing opened: nothing to look through.
    let mut shut = office(Level::Look);
    shut.desk.rules.folders.clear();
    no(shut.desk.judge(&Call::Find { path: "/".into(), name: "a".into(), text: "".into() }));
}

#[test]
fn always_never_covers_more_than_the_folder_it_named() {
    let mut t = office(Level::Full);
    let (sub, other) = (t.root.join("Customers"), t.root.join("Vans"));
    fs::create_dir_all(sub.join("Old")).unwrap();
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("vans.csv"), "a,b").unwrap();
    let new = |p: PathBuf| Call::Write { path: s(&p), content: "x".into(), replace: false };
    let first = ask(t.desk.judge(&new(sub.join("a.txt"))));
    assert_eq!(first.place, sub, "it names the folder the file goes in, not everything that is open");
    t.desk.rules.always.push(Always { root: first.place, kind: Kind::Change, command: None });
    go(t.desk.judge(&new(sub.join("b.txt"))));
    go(t.desk.judge(&new(sub.join("Old/c.txt"))));
    ask(t.desk.judge(&new(other.join("d.txt"))));
    ask(t.desk.judge(&new(t.root.join("e.txt"))));
    // A move in takes a file away from somewhere the yes was not for.
    ask(t.desk.judge(&Call::Move { from: s(&other.join("vans.csv")), to: s(&sub.join("vans.csv")) }));
    ask(t.desk.judge(&Call::Move { from: s(&sub.join("list.csv")), to: s(&other.join("list.csv")) }));
    go(t.desk.judge(&Call::Move { from: s(&sub.join("list.csv")), to: s(&sub.join("Old/list.csv")) }));
    go(t.desk.judge(&Call::Copy { from: s(&other.join("vans.csv")), to: s(&sub.join("vans.csv")) }));
}

#[test]
fn the_bin_is_not_a_way_to_delete() {
    let t = office(Level::Change);
    for bin in [".Trash", ".Trashes", ".Trash-1000", "$Recycle.Bin"] {
        let b = t.root.join(bin);
        fs::create_dir_all(&b).unwrap();
        no(t.desk.judge(&Call::Move { from: s(&t.root.join("notes.txt")), to: s(&b.join("notes.txt")) }));
        no(t.desk.judge(&Call::List { path: s(&b) }));
    }
    no(t.desk.judge(&Call::Delete { path: s(&t.root.join("notes.txt")) }));
    assert!(t.root.join("notes.txt").exists());
}

#[test]
fn show_in_finder_only_where_ask_may_look() {
    let t = office(Level::Look);
    assert_eq!(t.desk.shown(&s(&t.root.join("notes.txt"))).unwrap(), t.root.join("notes.txt"));
    assert!(t.desk.shown(&s(&t.root.join("not-here.txt"))).is_err());
    assert!(t.desk.shown(&s(&t.root.parent().unwrap().join("Private/diary.txt"))).is_err());
    assert!(t.desk.shown(&s(&t.root.join("Passwords - DO NOT SHARE.txt"))).is_err());
}

#[test]
fn a_change_in_one_long_line_can_be_read() {
    let t = office(Level::Change);
    let page = format!("<style>{}</style><h1>Quote</h1><button>Reset</button>", "body{margin:0;color:#111}".repeat(60));
    fs::write(t.root.join("quote.html"), &page).unwrap();
    let p = ask(t.desk.judge(&edit(&t.root.join("quote.html"), "<button>Reset</button>", "<button>Reset</button><button>Print</button>")));
    assert!(p.detail.contains("Print") && p.detail.len() < 400, "{}", p.detail);
    // The cuts are only for reading: the file itself gets exactly the change.
    t.desk.run(&edit(&t.root.join("quote.html"), "<button>Reset</button>", "<button>Reset</button><button>Print</button>"), &p, &stop()).unwrap();
    assert_eq!(fs::read_to_string(t.root.join("quote.html")).unwrap(), page + "<button>Print</button>");
    // A line end taken out of a file with long lines still shows.
    fs::write(t.root.join("run.js"), format!("{}\n// off;\ngo();\n", "a;".repeat(200))).unwrap();
    assert!(ask(t.desk.judge(&edit(&t.root.join("run.js"), "// off;\ngo();", "// off;go();"))).detail.contains("off;go()"));
}

#[cfg(target_os = "macos")]
#[test]
fn a_command_can_carry_its_own_script() {
    let t = office(Level::Full);
    let c = Call::Run { folder: s(&t.root), command: "cat <<'X'\nfrom the script\nX".into(), seconds: 20 };
    let p = ask(t.desk.judge(&c));
    let r = t.desk.run(&c, &p, &stop()).unwrap().to_string();
    assert!(r.contains("from the script"), "{r}");
}

#[cfg(windows)]
#[test]
fn windows_commands_take_a_whole_script() {
    let mut t = office(Level::Full);
    t.desk.rules.skip = true;
    let mut run = |command: &str, seconds: u64| {
        let c = Call::Run { folder: s(&t.root), command: command.into(), seconds };
        // Nothing holds a command to one folder here, so it asks even when the person said run without asking.
        let p = ask(t.desk.judge(&c));
        assert_eq!(p.detail, command);
        t.desk.run(&c, &p, &stop()).unwrap()
    };
    let r = run("$n = 0\nforeach ($f in Get-ChildItem -File) {\n  $n++\n}\n\"files: $n, \u{e9}t\u{e9} & 100%\"\nWrite-Output 'say \"hi\"'", 30);
    let out = r["output"].as_str().unwrap();
    assert_eq!(r["code"], 0, "{r}");
    assert!(out.contains("files: ") && out.contains("\u{e9}t\u{e9} & 100%") && out.contains("say \"hi\""), "{r}");
    assert!(!out.contains("CLIXML"), "{r}");
    assert_ne!(run("cmd /c exit 3", 30)["code"], 0);
    assert_ne!(run("Get-Content .\\nothing-here.txt", 30)["code"], 0);
    let r = run("Start-Sleep -Seconds 30", 2);
    assert_eq!(r["timed_out"], true, "{r}");
}
