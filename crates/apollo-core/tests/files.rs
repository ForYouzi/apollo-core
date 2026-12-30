//! file read, write, edit: an agent's hands on files, here or on a machine.
//! file ls, stat: what is there.

#![cfg(unix)]

mod common;

use common::*;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;

fn source() -> String {
    (1..=6000).map(|i| format!("fn f{i}() -> u32 {{\n    {i}\n}}\n")).collect()
}

#[test]
fn files_are_written_read_and_edited_here_and_on_a_machine() {
    let rohan = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.json(&["machine", "add", "rohan"]);
    let src = source(); // ~150 KB: past one argument's limit
    let here = s.root.display().to_string();
    for (on, home) in [(&["--cwd", &here][..], &s), (&["--on", "rohan"][..], &rohan)] {
        let file = |args: &[&'static str]| [&["file"], &args[..1], on, &args[1..]].concat();
        let w = s.apc_input(&[&["--json"][..], &file(&["write", "src/lib.rs"])].concat(), src.as_bytes());
        assert!(w.status.success(), "{on:?}: {}", String::from_utf8_lossy(&w.stderr));
        let path = home.root.join("src/lib.rs");
        let w: serde_json::Value = serde_json::from_slice(&w.stdout).unwrap();
        assert_eq!((w["path"].as_str(), w["bytes"].as_u64()), (path.to_str(), Some(src.len() as u64)), "folder made");

        let read = s.apc(&file(&["read", "src/lib.rs"]));
        assert!(read.stdout == src.as_bytes() && read.stderr.is_empty(), "{on:?}: all of it, as is");
        let part = s.apc(&file(&["read", "src/lib.rs", "--offset", "4", "--limit", "3"]));
        assert_eq!(String::from_utf8_lossy(&part.stdout), "fn f2() -> u32 {\n    2\n}\n");
        assert_eq!(String::from_utf8_lossy(&part.stderr).trim(), "[apc] lines 4-6 of 18000");

        const NEW_FN: &str = "fn added() -> u32 {\n    0\n}\n\nfn f5000() -> u32 {";
        s.json(&file(&[
            "edit",
            "src/lib.rs",
            "--old",
            "fn f5000() -> u32 {",
            "--new",
            NEW_FN,
            "--old",
            "    7\n",
            "--new",
            "    70\n",
        ]));
        let edited = src.replace("fn f5000() -> u32 {", NEW_FN).replace("    7\n", "    70\n");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), edited, "{on:?}");

        // All or none: the second edit is ambiguous, so the first isn't made either.
        let (code, e) =
            s.err(&file(&["edit", "src/lib.rs", "--old", "fn f1(", "--new", "fn g1(", "--old", "u32", "--new", "u64"]));
        assert_eq!((code, e["error"]["kind"].as_str()), (1, Some("edit_failed")), "{e}");
        assert!(e["error"]["message"].as_str().unwrap().contains("6001 times"), "{e}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), edited, "untouched");
    }
}

#[test]
fn a_write_swaps_the_file_in_whole_and_keeps_what_it_was() {
    let s = Session::new();
    let dir = s.root.join("w");
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("run.sh");
    std::fs::write(&script, "old").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o750)).unwrap();
    std::os::unix::fs::symlink("run.sh", dir.join("link")).unwrap();
    let cwd = dir.display().to_string();

    assert!(s.apc_input(&["file", "write", "--cwd", &cwd, "link"], b"#!/bin/sh\n").status.success());
    assert_eq!(std::fs::read_to_string(&script).unwrap(), "#!/bin/sh\n", "through the link");
    assert!(dir.join("link").is_symlink(), "the link stays a link");
    assert_eq!(std::fs::metadata(&script).unwrap().permissions().mode() & 0o777, 0o750, "its mode kept");
    let names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names.len(), 2, "no temp file left: {names:?}");
    std::os::unix::fs::symlink("later.sh", dir.join("dangling")).unwrap();
    assert!(s.apc_input(&["file", "write", "--cwd", &cwd, "dangling"], b"x").status.success());
    assert_eq!(std::fs::read_to_string(dir.join("later.sh")).unwrap(), "x", "made where the link points");
    assert!(dir.join("dangling").is_symlink());

    // A relative --cwd starts where apc runs, not where the core does.
    let read = s.cmd().current_dir(&s.root).args(["file", "read", "--cwd", "w", "run.sh"]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&read.stdout), "#!/bin/sh\n");

    assert_eq!(s.err(&["--json", "file", "read", "--cwd", &cwd, "nope"]).0, 3, "not_found");
    std::fs::write(dir.join("bin"), b"\xff\xfe").unwrap();
    assert_eq!(s.err(&["--json", "file", "read", "--cwd", &cwd, "bin"]).1["error"]["kind"], "not_text");
    // Never what could block or never end, never past the limits.
    assert!(std::process::Command::new("mkfifo").arg(dir.join("fifo")).status().unwrap().success());
    std::fs::File::create(dir.join("huge")).unwrap().set_len(65 << 20).unwrap();
    for name in ["fifo", "huge"] {
        assert_eq!(s.err(&["--json", "file", "read", "--cwd", &cwd, name]).1["error"]["kind"], "invalid_params");
    }
    let big = s.apc_input(&["--json", "file", "write", "--cwd", &cwd, "big"], &vec![b'x'; (8 << 20) + 1]);
    assert!(String::from_utf8_lossy(&big.stderr).contains("invalid_params"), "8 MB at most");
}

fn with_rohan() -> (Session, Session) {
    let rohan = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.json(&["machine", "add", "rohan"]);
    (rohan, s)
}

fn api(s: &Session, method: &str, params: Value) -> Value {
    s.connect().call(1, method, params)
}

#[test]
fn a_write_that_says_what_it_replaces_never_undoes_somebody_elses_here_and_on_a_machine() {
    let (rohan, s) = with_rohan();
    let (old, new, mine) = ("b2xk", "bmV3", "bWluZQ==");
    for (on, home) in [(None, &s), (Some("rohan"), &rohan)] {
        let path = home.root.join("sub/settings");
        let write = |data: &str, more: Value| {
            let mut params = json!({"on": on, "path": path, "data": data});
            params.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            let r = api(&s, "file.write", params);
            r["error"]["data"]["kind"].as_str().map(str::to_string)
        };
        let is = |text: &str| assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        assert_eq!(write(mine, json!({"replaces": old})).as_deref(), Some("conflict"), "nothing is there");
        assert_eq!(write(old, json!({"create": true})), None);
        assert_eq!(write(mine, json!({"create": true})).as_deref(), Some("conflict"));
        is("old");
        assert_eq!(write(new, json!({"replaces": old})), None);
        assert_eq!(write(mine, json!({"replaces": old})).as_deref(), Some("conflict"));
        is("new");
        std::fs::write(&path, "new and more").unwrap();
        assert_eq!(write(mine, json!({"replaces": new})).as_deref(), Some("conflict"), "the whole file counts");
        is("new and more");
        assert_eq!(write(mine, json!({"replaces": new, "create": true})).as_deref(), Some("invalid_params"));
        let left = std::fs::read_dir(path.parent().unwrap()).unwrap().count();
        assert_eq!(left, 1, "nothing is left beside it");
    }
}

fn names(list: &Value) -> Vec<&str> {
    list["result"]["entries"]
        .as_array()
        .unwrap_or_else(|| panic!("{list}"))
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect()
}

/// A folder with one of everything.
fn full_folder(s: &Session) -> std::path::PathBuf {
    use std::os::unix::fs::symlink;
    let dir = s.root.join("full");
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::create_dir(dir.join("Zoo")).unwrap();
    std::fs::write(dir.join("b.txt"), "12345").unwrap();
    std::fs::write(dir.join(".hidden"), "").unwrap();
    std::fs::File::options()
        .write(true)
        .open(dir.join("b.txt"))
        .unwrap()
        .set_modified(at_ms(1_700_000_000_123))
        .unwrap();
    symlink("b.txt", dir.join("to-file")).unwrap();
    symlink(dir.join("sub"), dir.join("to-folder")).unwrap();
    symlink("nowhere", dir.join("broken")).unwrap();
    assert!(std::process::Command::new("mkfifo").arg(dir.join("pipe")).status().unwrap().success());
    dir
}

fn at_ms(ms: u64) -> std::time::SystemTime {
    std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms)
}

#[test]
fn a_folder_is_listed_with_what_each_entry_is_here_and_on_a_machine() {
    let (rohan, s) = with_rohan();
    for (on, home) in [(None, &s), (Some("rohan"), &rohan)] {
        let dir = full_folder(home);
        let list = api(&s, "file.list", json!({"on": on, "path": dir}));
        let order = ["Zoo", "sub", ".hidden", "b.txt", "broken", "pipe", "to-file", "to-folder"];
        assert_eq!(names(&list), order, "folders first, then by name");
        let list = &list["result"];
        assert_eq!((list["path"].as_str(), list["truncated"].as_bool()), (dir.to_str(), Some(false)));
        let entry = |name: &str| {
            let mut entry = list["entries"].as_array().unwrap().iter().find(|e| e["name"] == name).unwrap().clone();
            if name != "b.txt" {
                let entry = entry.as_object_mut().unwrap();
                assert!(entry.remove("modified_ms").unwrap().is_u64() && entry.remove("size").unwrap().is_u64());
            }
            entry
        };
        let file = json!({"name": "b.txt", "kind": "file", "size": 5, "modified_ms": 1_700_000_000_123u64});
        assert_eq!(entry("b.txt"), file);
        assert_eq!(entry("sub"), json!({"name": "sub", "kind": "folder"}));
        assert_eq!(entry("pipe"), json!({"name": "pipe", "kind": "other"}));
        assert_eq!(entry("to-file"), json!({"name": "to-file", "kind": "link", "to": "b.txt", "to_kind": "file"}));
        let folder = json!({"name": "to-folder", "kind": "link", "to": dir.join("sub"), "to_kind": "folder"});
        assert_eq!(entry("to-folder"), folder);
        assert_eq!(entry("broken"), json!({"name": "broken", "kind": "link", "to": "nowhere", "to_kind": "missing"}));

        let empty = api(&s, "file.list", json!({"on": on, "path": dir.join("sub")}));
        assert_eq!((&empty["result"]["entries"], &empty["result"]["truncated"]), (&json!([]), &json!(false)));
        let some = api(&s, "file.list", json!({"on": on, "path": dir, "limit": 3}));
        assert_eq!(names(&some), order[..3], "the first in that order, not any");
        assert_eq!(some["result"]["truncated"], true);
        let all = api(&s, "file.list", json!({"on": on, "path": dir, "limit": 8}));
        assert_eq!(all["result"]["truncated"], false, "exactly as many as there are");
        for limit in [0, 10_001] {
            let e = api(&s, "file.list", json!({"on": on, "path": dir, "limit": limit}));
            assert_eq!(e["error"]["data"]["kind"], "invalid_params", "{e}");
        }
        let e = api(&s, "file.list", json!({"on": on, "path": dir.join("b.txt")}));
        assert_eq!(e["error"]["data"]["kind"], "invalid_params", "a file is no folder: {e}");
        let e = api(&s, "file.list", json!({"on": on, "path": dir.join("nope")}));
        assert_eq!(e["error"]["data"]["kind"], "not_found", "{e}");
    }
}

#[test]
fn a_path_is_looked_at_and_one_that_is_not_there_is_an_answer() {
    let (rohan, s) = with_rohan();
    for (on, home) in [(None, &s), (Some("rohan"), &rohan)] {
        let dir = full_folder(home);
        let stat = |name: &str| {
            let reply = api(&s, "file.stat", json!({"on": on, "path": name, "cwd": dir}));
            assert!(reply["result"].is_object(), "{name}: {reply}");
            reply["result"].clone()
        };
        let path = dir.join("b.txt");
        let file =
            json!({"path": path, "exists": true, "kind": "file", "size": 5, "modified_ms": 1_700_000_000_123u64});
        assert_eq!(stat("b.txt"), file, "a relative path starts at cwd");
        assert_eq!(stat("sub")["kind"], "folder");
        let link = stat("broken");
        assert_eq!((&link["exists"], &link["kind"]), (&json!(true), &json!("link")), "the link is there");
        assert_eq!((&link["to"], &link["to_kind"]), (&json!("nowhere"), &json!("missing")));
        for name in ["nope", "nope/below", "b.txt/below"] {
            assert_eq!(stat(name), json!({"path": dir.join(name), "exists": false}));
        }
        // The system is asked for just what was given: a file has nothing below it.
        for (name, kind) in
            [("b.txt/.", None), ("b.txt/", None), ("sub/.", Some("folder")), ("to-folder/", Some("folder"))]
        {
            let found = stat(name);
            assert_eq!(found["kind"].as_str(), kind, "{name}: {found}");
            assert_eq!(found["path"], dir.join(name.split('/').next().unwrap()).display().to_string());
        }
    }
}

#[test]
fn a_tilde_is_the_home_of_the_machine_that_is_asked() {
    let (rohan, s) = with_rohan();
    for (on, home) in [(None, &s), (Some("rohan"), &rohan)] {
        std::fs::create_dir_all(home.root.join("app/~odd")).unwrap();
        std::fs::write(home.root.join("app/x.txt"), "").unwrap();
        let path = |method: &str, path: &str, cwd: Option<&str>| {
            let reply = api(&s, method, json!({"on": on, "path": path, "cwd": cwd}));
            assert_ne!(reply["result"]["exists"], false, "{reply}");
            std::path::PathBuf::from(reply["result"]["path"].as_str().unwrap_or_else(|| panic!("{path}: {reply}")))
        };
        assert_eq!(path("file.list", "~", None), home.root);
        assert_eq!(path("file.list", "~/app", None), home.root.join("app"));
        assert_eq!(path("file.stat", "~/app/x.txt", Some("/")), home.root.join("app/x.txt"));
        assert_eq!(path("file.stat", "x.txt", Some("~/app")), home.root.join("app/x.txt"));
        assert_eq!(path("file.stat", "~odd", Some("~/app")), home.root.join("app/~odd"), "only ~ alone");
    }
    // Without a folder: there from its home, here from where the command runs.
    let there = s.json(&["file", "ls", "--on", "rohan"]);
    assert_eq!(there["path"], rohan.root.display().to_string());
    let here = output(s.cmd().current_dir(s.root.join("app")).args(["file", "ls"])).unwrap();
    let here: Value = serde_json::from_slice(&here.stdout).unwrap();
    assert_eq!(here["path"], std::fs::canonicalize(s.root.join("app")).unwrap().display().to_string());
    assert_eq!(s.json(&["file", "stat", "--on", "rohan", "nope"])["exists"], false);
    assert_eq!(s.json(&["file", "ls", "--cwd", "~/app"])["path"], s.root.join("app").display().to_string());
    assert_eq!(s.json(&["file", "stat", "--cwd", "~/app", "x.txt"])["exists"], true);
    // A machine behind another one: add it here, as for the other file calls.
    let e = api(&s, "file.list", json!({"on": "rohan/vps", "path": "~"}));
    assert_eq!(e["error"]["data"]["kind"], "machine_unknown", "{e}");
}

#[test]
fn what_may_not_be_looked_at_is_denied_and_a_locked_entry_still_listed() {
    if unsafe { libc::geteuid() } == 0 {
        return; // root may look at everything
    }
    let s = Session::new();
    s.json(&["server", "start"]);
    let dir = full_folder(&s);
    std::fs::create_dir(s.root.join("locked")).unwrap();
    std::os::unix::fs::symlink("../locked/x", s.root.join("full/sub/secret")).unwrap();
    std::os::unix::fs::symlink("circle", s.root.join("full/sub/circle")).unwrap();
    std::os::unix::fs::symlink("../../locked/x", s.root.join("full/sub/secret2")).unwrap();
    std::fs::set_permissions(s.root.join("locked"), std::fs::Permissions::from_mode(0o000)).unwrap();
    let links = api(&s, "file.list", json!({"path": dir.join("sub")}));
    std::fs::set_permissions(s.root.join("locked"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let leads: Vec<_> = links["result"]["entries"].as_array().unwrap().iter().map(|e| e["to_kind"].clone()).collect();
    assert_eq!(leads, ["unknown", "missing", "unknown"], "a circle, nothing, a locked folder: {links}");
    let mode = |mode| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
    mode(0o000);
    let list = api(&s, "file.list", json!({"path": dir}));
    let stat = api(&s, "file.stat", json!({"path": dir.join("b.txt")}));
    mode(0o400); // its names can be read, nothing in it looked at
    let names_only = api(&s, "file.list", json!({"path": dir}));
    mode(0o755);
    assert_eq!(list["error"]["data"]["kind"], "denied", "{list}");
    assert_eq!(stat["error"]["data"]["kind"], "denied", "{stat}");
    let first = &names_only["result"]["entries"][0];
    assert_eq!(first, &json!({"name": "Zoo", "kind": "folder"}), "{names_only}");
    assert_eq!(names(&names_only).len(), 8);
}

#[test]
fn a_name_that_is_no_text_is_marked_unreadable() {
    use std::os::unix::ffi::OsStrExt;
    let s = Session::new();
    s.json(&["server", "start"]);
    let dir = s.root.join("odd");
    std::fs::create_dir(&dir).unwrap();
    if std::fs::write(dir.join(std::ffi::OsStr::from_bytes(b"a\xff")), "x").is_err() {
        return; // macOS takes no such names
    }
    let list = api(&s, "file.list", json!({"path": dir}));
    let entry = &list["result"]["entries"][0];
    assert_eq!((&entry["name"], &entry["unreadable"], &entry["size"]), (&json!("a\u{fffd}"), &json!(true), &json!(1)));
}

#[test]
fn a_list_too_big_for_one_message_is_cut_and_the_line_lives_on() {
    let (rohan, s) = with_rohan();
    let dir = rohan.root.join("links");
    std::fs::create_dir(&dir).unwrap();
    // Each control character takes six bytes in JSON: 18 MB in all.
    let target = "\u{1}".repeat(1000);
    for i in 0..3000 {
        std::os::unix::fs::symlink(&target, dir.join(format!("{i:04}"))).unwrap();
    }
    let list = api(&s, "file.list", json!({"on": "rohan", "path": dir, "limit": 3000}));
    assert_eq!(list["result"]["truncated"], true, "{:.200}", list.to_string());
    let names = names(&list);
    assert!(names.len() > 1000 && list.to_string().len() < 9 << 20, "about 8 MB of it, not {}", names.len());
    assert!(names.iter().enumerate().all(|(i, name)| *name == format!("{i:04}")), "the first in order");
    assert_eq!(api(&s, "file.stat", json!({"on": "rohan", "path": "~"}))["result"]["exists"], true);
}

#[test]
fn a_person_reads_a_folder_line_by_line() {
    let s = Session::new();
    let dir = full_folder(&s);
    std::fs::write(dir.join("\u{1b}[2J"), "").unwrap();
    let shown = |args: &[&str]| {
        let out = s.apc(&[&["run", "--rm", BIN, "file"], args].concat());
        String::from_utf8_lossy(&out.stdout).lines().map(|l| l.trim_end().to_string()).collect::<Vec<_>>()
    };
    let path = dir.display().to_string();
    let to_folder = format!("to-folder -> {path}/sub");
    let lines = ["Zoo/", "sub/", "?[2J", ".hidden", "b.txt", "broken -> nowhere (missing)", "pipe", "to-file -> b.txt"];
    assert_eq!(shown(&["ls", &path]), [&lines[..], &[to_folder.as_str()]].concat(), "no name acts on the terminal");
    let cut = shown(&["ls", "--limit", "1", &path]);
    assert_eq!(cut, ["Zoo/", "[apc] there are more: --limit, at most 10000"]);
    assert_eq!(shown(&["stat", &format!("{path}/b.txt")]), [format!("{path}/b.txt: file, 5 bytes")]);
    assert_eq!(shown(&["stat", &format!("{path}/broken")]), [format!("{path}/broken: link -> nowhere (missing)")]);
    assert_eq!(shown(&["stat", &format!("{path}/nope")]), [format!("{path}/nope: not there")]);
}
