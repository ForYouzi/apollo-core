//! The program is `apollo-core`, and `apc` beside it is a link to it. Here without a macOS bundle;
//! with one: tests/distribution.rs. From v0.0.1 and back: tests/upgrade.rs.

#![cfg(unix)] // Windows: tests/windows.rs

mod common;

use common::*;
use std::path::{Path, PathBuf};
use std::process::Command;

fn program(path: &Path, says: &str) {
    std::fs::write(path, format!("#!/bin/sh\necho {says}\n")).unwrap();
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
}

/// A folder with core in it as it is installed.
fn installed(s: &mut Session) -> PathBuf {
    let dir = s.root.join("bin");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(BIN, dir.join("apollo-core")).unwrap();
    std::os::unix::fs::symlink("apollo-core", dir.join("apc")).unwrap();
    s.bin = dir.join("apc");
    dir
}

/// Another build of this version.
fn new_build(s: &Session) -> PathBuf {
    let to = s.root.join("new-build");
    write_new_build(&to);
    if cfg!(target_os = "macos") {
        let args = ["--force", "--sign", "-", "--identifier", "another-build"];
        assert!(Command::new("/usr/bin/codesign").args(args).arg(&to).status().unwrap().success());
    }
    to
}

fn link(path: &Path) -> Option<String> {
    std::fs::read_link(path).ok().map(|to| to.display().to_string())
}

fn assert_both_names(dir: &Path, build: &Path) {
    let file = dir.join("apollo-core");
    assert!(file.symlink_metadata().unwrap().is_file(), "apollo-core is the file");
    assert!(std::fs::read(&file).unwrap() == std::fs::read(build).unwrap(), "and the new one");
    assert_eq!(link(&dir.join("apc")).as_deref(), Some("apollo-core"));
    let names: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names.len(), 2, "nothing left: {names:?}");
}

fn answers(s: &Session, t: &str, word: &str) {
    s.json(&["send", t, word]);
    wait_until("the terminal still answers", || text(s, t).contains(&format!("got-{word}")));
}

const ECHO: &str = "while read l; do echo got-$l; done";

#[test]
fn both_names_do_the_same_and_say_the_name_they_were_called_by() {
    let mut s = Session::new();
    let dir = installed(&mut s);
    for name in ["apollo-core", "apc"] {
        let run = |args: &[&str]| {
            let out = output(s.program(dir.join(name)).args(args)).unwrap();
            (String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
        };
        assert_eq!(run(&["--version"]).0, format!("apollo-core {}\n", env!("CARGO_PKG_VERSION")));
        assert!(run(&["ls", "--help"]).0.contains(&format!("\nUsage: {name} ls ")), "{}", run(&["ls", "--help"]).0);
        let help = run(&["--help"]).0;
        assert!(help.contains(&format!("\nUsage: {name} <command>")), "{help}");
        assert!(help.lines().take(2).any(|l| l == "The command is apollo-core; apc is short for it."), "{help}");
    }
}

#[test]
fn an_update_called_by_either_name_swaps_the_file_and_keeps_the_link() {
    let mut s = Session::new();
    let dir = installed(&mut s);
    let t = run(&s, &["sh", "-c", ECHO]);
    let pid = s.json(&["server", "status"])["pid"].to_string();
    let ps = output(Command::new("ps").args(["-o", "args=", "-p", &pid])).unwrap();
    let ps = String::from_utf8_lossy(&ps.stdout).into_owned();
    assert!(ps.split_whitespace().next().unwrap().ends_with("/apollo-core"), "started by `apc`, it is {ps}");

    let build = new_build(&s);
    for (name, build) in [("apc", build.as_path()), ("apollo-core", Path::new(BIN))] {
        s.bin = dir.join(name);
        let was = s.json(&["server", "status"])["pid"].clone();
        let updated = s.json(&["update", "--from", build.to_str().unwrap()]);
        assert_eq!(updated["path"], dir.canonicalize().unwrap().join("apollo-core").display().to_string());
        assert_both_names(&dir, build);
        assert_ne!(s.json(&["server", "status"])["pid"], was, "a new core runs");
        answers(&s, &t, name);
    }
}

/// What v0.0.1's own update leaves: only the file it knows.
#[test]
fn a_core_that_is_only_called_apc_puts_the_other_name_beside_it_and_an_update_turns_them_round() {
    let mut s = Session::new();
    let dir = s.root.join("bin");
    std::fs::create_dir(&dir).unwrap();
    s.bin = dir.join("apc");
    std::fs::copy(BIN, &s.bin).unwrap();
    s.json(&["ls"]);
    assert_eq!(link(&dir.join("apollo-core")).as_deref(), Some("apc"));
    assert!(s.bin.symlink_metadata().unwrap().is_file());
    let t = run(&s, &["sh", "-c", ECHO]);

    s.bin = dir.join("apollo-core");
    let build = new_build(&s);
    s.json(&["update", "--from", build.to_str().unwrap()]);
    assert_both_names(&dir, &build);
    answers(&s, &t, "turned");

    // A link that is gone comes back with an update.
    std::fs::remove_file(dir.join("apc")).unwrap();
    s.json(&["update", "--from", BIN]);
    assert_both_names(&dir, Path::new(BIN));
    answers(&s, &t, "repaired");
}

#[test]
fn an_update_never_replaces_another_program_in_the_place_of_the_other_name() {
    let mut s = Session::new();
    let dir = installed(&mut s);
    std::fs::remove_file(dir.join("apc")).unwrap();
    program(&dir.join("apc"), "apc 1.0 of another kind");
    s.bin = dir.join("apollo-core");
    s.json(&["update", "--from", new_build(&s).to_str().unwrap()]);
    assert!(std::fs::read_to_string(dir.join("apc")).unwrap().contains("another kind"));

    // One from before the name has only `apc`, and that place is taken.
    let older = s.root.join("older");
    program(&older, "apollo-core 0.0.1");
    let (_, e) = s.err(&["--json", "update", "--force", "--from", older.to_str().unwrap()]);
    assert_eq!(e["error"]["kind"], "refused", "{e}");
    assert!(e["error"]["message"].as_str().unwrap().contains("another program"), "{e}");
    assert!(dir.join("apollo-core").symlink_metadata().unwrap().len() > 1000, "nothing changed");

    // The other way round, core goes on as `apc`.
    s.json(&["server", "stop"]);
    std::fs::rename(dir.join("apollo-core"), dir.join("apc")).unwrap();
    program(&dir.join("apollo-core"), "something else");
    s.bin = dir.join("apc");
    s.json(&["ls"]);
    s.json(&["update", "--from", BIN]);
    assert!(std::fs::read(dir.join("apc")).unwrap() == std::fs::read(BIN).unwrap());
    assert!(std::fs::read_to_string(dir.join("apollo-core")).unwrap().contains("something else"));
}

/// Someone's own link on PATH, where they can't write: an update has nothing to do there.
#[test]
fn a_link_in_a_folder_that_is_not_writable_leads_to_the_new_one() {
    use std::os::unix::fs::PermissionsExt;
    let mut s = Session::new();
    let dir = installed(&mut s);
    let path = s.root.join("path");
    std::fs::create_dir(&path).unwrap();
    std::os::unix::fs::symlink(dir.join("apollo-core"), path.join("apc")).unwrap();
    std::fs::set_permissions(&path, PermissionsExt::from_mode(0o555)).unwrap();
    s.env.push(("PATH".into(), format!("{}:/usr/bin:/bin", path.display())));
    s.bin = path.join("apc");
    let t = run(&s, &["sh", "-c", ECHO]);
    let build = new_build(&s);
    s.json(&["update", "--from", build.to_str().unwrap()]);
    answers(&s, &t, "after");
    std::fs::set_permissions(&path, PermissionsExt::from_mode(0o755)).unwrap();
    assert_both_names(&dir, &build);
    assert_eq!(std::fs::read_dir(&path).unwrap().count(), 1, "and nothing was added");
}
