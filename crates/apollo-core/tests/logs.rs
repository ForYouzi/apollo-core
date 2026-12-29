//! `core.log` and `holder.log`: what is in them, and that nothing written to them is lost at their limit.
#![cfg(unix)] // Windows: tests/windows/state.rs

mod common;

use apollo_core::holder_proto as proto;
use common::*;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

const LIMIT: usize = 8 << 20;

fn state(s: &Session) -> PathBuf {
    s.root.join("state/apollo-core/test")
}

const LINES: usize = LIMIT / 20 + 1;

/// Adds lines until the log is over the limit.
fn fill(log: &Path, round: usize) {
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(log).unwrap();
    let lines: String = (0..LINES).map(|n| format!("round {round} line {n:06}\n")).collect();
    file.write_all(lines.as_bytes()).unwrap();
}

fn read(log: impl AsRef<Path>) -> String {
    std::fs::read_to_string(log).unwrap_or_default()
}

fn holder_socket(s: &Session) -> PathBuf {
    let found = std::fs::read_dir(s.root.join("run/apollo-core")).unwrap().flatten().map(|e| e.path());
    found.into_iter().find(|p| p.to_string_lossy().contains(".sock.h.")).expect("a holder")
}

/// Greets the holder with a protocol of that number: a `debug` line says it was refused.
fn probe(socket: &Path, n: usize) {
    let mut stream = UnixStream::connect(socket).unwrap();
    stream.write_all(&proto::json_frame(proto::HELLO, 0, &serde_json::json!({"version": 70_000 + n}))).unwrap();
    let _ = stream.read(&mut [0]);
}

fn probed(n: usize) -> String {
    format!("protocol {}", 70_000 + n)
}

/// Settings core and holders read again for each line.
fn config(s: &Session, toml: &str) {
    let path = s.root.join("config/apollo-core/config.toml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, toml).unwrap();
}

/// The level, who wrote it, and the text of a line, which has the one format there is.
fn entry(line: &str) -> (&str, &str, &str) {
    let entry = (|| {
        let shape: String = line.get(..25)?.chars().map(|c| if c.is_ascii_digit() { '0' } else { c }).collect();
        let (level, rest) = line.get(25..)?.split_at_checked(6)?;
        let (who, text) = rest.split_once("]: ")?;
        let (who, pid) = who.split_once('[')?;
        let good = shape == "0000-00-00T00:00:00.000Z "
            && ["error ", "info  ", "debug "].contains(&level)
            && ["core", "holder", "apc"].contains(&who)
            && pid.parse::<u32>().is_ok()
            && !text.is_empty()
            && !text.contains(char::is_control);
        good.then_some((level.trim_end(), who, text))
    })();
    entry.unwrap_or_else(|| panic!("not a log line: {line:?}"))
}

/// The texts of that level in one of the session's logs.
fn said(s: &Session, log: &str, level: &str) -> Vec<String> {
    let log = read(state(s).join(log));
    log.lines().map(entry).filter(|entry| entry.0 == level).map(|entry| entry.2.to_string()).collect()
}

/// Core logs at `debug` that it refused this one.
fn refused_agent(s: &Session) {
    let r = s.connect().call(1, "ssh_agent.register", serde_json::json!({"path": "/nowhere"}));
    assert!(r["error"].is_object(), "{r}");
}

fn older(log: &Path) -> PathBuf {
    log.with_extension("log.1")
}

fn inode(log: &Path) -> Option<u64> {
    std::fs::metadata(log).ok().map(|log| std::os::unix::fs::MetadataExt::ino(&log))
}

fn quick() -> Session {
    let mut s = Session::new();
    s.env.push(("APC_LOGS_MS".into(), "40".into()));
    s
}

#[test]
fn a_full_log_moves_aside_and_its_writers_go_on_in_the_new_one_without_losing_a_line() {
    let s = quick();
    config(&s, "log = \"debug\"\n");
    run(&s, &["sleep", "100"]);
    let (core, holder) = (state(&s).join("core.log"), state(&s).join("holder.log"));
    let socket = holder_socket(&s);
    let (mut sent, mut seen) = (0, Vec::new());
    for round in 1..=2 {
        let (start, last) = (sent, inode(&older(&holder)));
        let mut after = 0;
        while after < 100 {
            if sent == start + 50 {
                fill(&core, round);
                fill(&holder, round);
            }
            probe(&socket, sent);
            sent += 1;
            // On until the holder has been writing to its new log for a while.
            after += usize::from(inode(&older(&holder)) != last && read(&holder).contains("protocol 7"));
            assert!(sent < 40_000, "the log never moved");
        }
        for log in [&core, &holder] {
            let moved = read(older(log));
            assert_eq!(moved.matches(&format!("round {round} line")).count(), LINES);
            assert!(!moved.contains(&format!("round {} line", round - 1)), "the older one is replaced");
            assert!(read(log).len() < LIMIT);
        }
        seen.extend(read(older(&holder)).lines().filter(|line| line.contains("protocol 7")).map(String::from));
    }
    let missing = |text: &str| (0..sent).filter(|n| text.matches(&probed(*n)).count() != 1).count();
    wait_until("every line, once", || missing(&(seen.concat() + &read(&holder))) == 0);
    read(&holder).lines().for_each(|line| assert!(entry(line).2.contains("protocol 7"), "{line}"));

    let status = s.json(&["server", "status"]);
    unsafe { libc::kill(status["holder"]["pid"].as_i64().unwrap() as i32, libc::SIGKILL) };
    wait_until("core goes on in its new log", || read(&core).contains(" lost with 1 live terminal"));
    let logs = std::fs::read_dir(state(&s)).unwrap().flatten().map(|e| e.file_name().into_string().unwrap());
    let mut logs: Vec<_> = logs.filter(|name| name.contains(".log")).collect();
    logs.sort();
    assert_eq!(logs, ["core.log", "core.log.1", "holder.log", "holder.log.1"]);
}

#[test]
fn the_log_of_a_holder_that_cannot_open_it_again_stays_until_that_holder_is_gone() {
    let s = quick();
    // One of v0.0.1: it says nothing about its log.
    std::fs::create_dir_all(s.root.join("run/apollo-core")).unwrap();
    let socket = s.root.join("run/apollo-core/test.sock.h.00000001.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let (gone, until) = std::sync::mpsc::channel::<()>();
    let old = std::thread::spawn(move || {
        let (mut core, _) = listener.accept().unwrap();
        assert_eq!(proto::read(&mut core).unwrap().unwrap().0, proto::HELLO);
        let welcome = serde_json::json!({
            "version": proto::VERSION, "instance": "old", "pid": 1, "build": "old",
            "draining": false, "previous": "crash", "terminals": [],
        });
        core.write_all(&proto::json_frame(proto::WELCOME, 0, &welcome)).unwrap();
        let _ = until.recv();
        std::fs::remove_file(socket).unwrap();
    });
    s.json(&["server", "start"]);
    let (core, holder) = (state(&s).join("core.log"), state(&s).join("holder.log"));
    fill(&holder, 1);
    // The core's own log moving shows that the logs were looked at, twice.
    for round in 1..=2 {
        fill(&core, round);
        wait_until("core.log moved", || read(older(&core)).contains(&format!("round {round} line")));
    }
    assert!(!older(&holder).exists());
    drop(gone);
    old.join().unwrap();
    wait_until("holder.log moved", || older(&holder).exists());
}

#[test]
fn a_log_that_was_moved_lately_is_not_moved_again_not_even_by_the_next_core() {
    // The writers of the older log may not have left it yet.
    for (age, moves) in [(60, false), (2 * 60 * 60, true)] {
        let s = Session::new();
        std::fs::create_dir_all(state(&s)).unwrap();
        let log = state(&s).join("core.log");
        fill(&log, 1);
        std::fs::write(older(&log), "moved before\n").unwrap();
        let moved = std::time::SystemTime::now() - std::time::Duration::from_secs(age);
        std::fs::File::options().append(true).open(older(&log)).unwrap().set_modified(moved).unwrap();
        s.json(&["server", "start"]);
        assert_eq!(read(older(&log)).contains("round 1 line"), moves, "moved {age} s ago");
        assert_eq!(read(&log).contains("round 1 line"), !moves);
    }
}

#[test]
fn a_starting_core_moves_full_logs() {
    let s = Session::new();
    std::fs::create_dir_all(state(&s)).unwrap();
    for name in ["core.log", "holder.log"] {
        fill(&state(&s).join(name), 1);
    }
    s.json(&["server", "start"]);
    for name in ["core.log.1", "holder.log.1"] {
        wait_until(name, || read(state(&s).join(name)).contains("round 1 line 000000"));
    }
    assert!(read(state(&s).join("core.log")).len() < LIMIT);
}

#[test]
fn a_days_work_is_a_few_lines_of_one_format_and_errors_only_for_what_was_lost() {
    let there = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &there)]));
    s.env.push(("APC_RECONNECT_MS".into(), "50".into()));
    s.json(&["server", "start"]);
    let kept = run(&s, &["sleep", "100"]);
    s.json(&["keep", &kept]);
    s.json(&["label", &kept, "apollo.name=修复 \"登录\""]);
    let t = run(&s, &["sleep", "100"]);
    s.json(&["machine", "add", "rohan"]);
    wait_until("connected", || machine_state(&s) == "connected");
    s.json(&["wait", &run(&s, &["true"]), "--timeout", "10"]);
    s.err(&["run", "--bg", "apc-no-such-program"]);
    refused_agent(&s);
    touch(&s, "down");
    there.apc(&["server", "restart"]);
    wait_until("out of reach", || machine_state(&s) == "unreachable");
    std::fs::remove_file(s.root.join("down")).unwrap();
    wait_until("back", || machine_state(&s) == "connected");
    s.json(&["machine", "disconnect", "rohan"]);
    s.json(&["server", "restart"]);
    for log in ["core.log", "holder.log"] {
        assert_eq!(said(&s, log, "error"), [""; 0], "it all went well");
    }

    let holder = s.json(&["server", "status"])["holder"]["pid"].as_i64().unwrap();
    unsafe { libc::kill(holder as i32, libc::SIGKILL) };
    wait_until("the lost one", || get(&s, &t)["reason"] == "holder_lost");
    wait_until("the kept one", || get(&s, &kept)["reason"].is_null() && get(&s, &kept)["pid"].is_u64());
    s.json(&["server", "stop"]);
    let (core, errors) = (said(&s, "core.log", "info"), said(&s, "core.log", "error"));
    assert_eq!(
        errors,
        [format!("holder {holder} lost with 2 live terminals: {kept} (agent \"修复 \\\"登录\\\"\"), {t}")]
    );
    let mut from = 0;
    for next in [
        concat!("started, apollo-core ", env!("CARGO_PKG_VERSION"), ", session test"),
        &format!("holder {holder} started"),
        "machine rohan connected",
        "machine rohan is out of reach",
        "machine rohan connected",
        "machine rohan paused",
        "restarting",
        "started",
        &format!("{kept} (agent \"修复 \\\"登录\\\"\") is back"),
        "stopping",
    ] {
        let at = core[from..].iter().position(|text| text.starts_with(next));
        from += 1 + at.unwrap_or_else(|| panic!("no {next:?} after line {from} of {core:#?}"));
    }
    assert!(core.len() <= 14, "{core:#?}");
    let holders = said(&s, "holder.log", "info");
    assert!(holders.len() <= 3 && holders[0].starts_with("started, apollo-core "), "{holders:#?}");
    assert_eq!(said(&s, "holder.log", "error"), [""; 0]);
    assert_eq!(said(&s, "core.log", "debug").len() + said(&s, "holder.log", "debug").len(), 0);
}

#[test]
fn a_terminal_can_be_followed_in_cores_log_by_the_names_people_know() {
    let s = Session::new();
    config(&s, "log = \"debug\"\n");
    let names = ["--name", "web", "--label", "apollo.name=Fix login", "--label", "apollo.space-name=店面\nerror"];
    let web = run(&s, &[&names[..], &["sh", "-c", "exit 3", "not-this"]].concat());
    s.json(&["wait", &web, "--timeout", "10"]);
    let (plain, kept) = (run(&s, &["sleep", "100"]), run(&s, &["--label", "apollo.pane-name=old", "sleep", "100"]));
    s.json(&["keep", &kept]);
    s.json(&["label", &kept, "apollo.pane-name=new"]);
    s.json(&["kill", &plain]);
    let holder = s.json(&["server", "status"])["holder"]["pid"].as_i64().unwrap();
    // It waits for a shell, so what it says then has a name too.
    config(&s, "log = \"debug\"\nshell = []\n");
    unsafe { libc::kill(holder as i32, libc::SIGKILL) };
    let waits = |text: &String| text.starts_with(&format!("kept terminals wait: {kept} (pane \"new\"); "));
    wait_until("it waits", || said(&s, "core.log", "error").iter().any(waits));
    config(&s, "log = \"debug\"\n");
    wait_until("it is back", || {
        said(&s, "core.log", "info").contains(&format!("{kept} (pane \"new\") is back: its program was started again"))
    });
    let debug = said(&s, "core.log", "debug");
    let web = format!("{web} (web, agent \"Fix login\", space \"店面\\nerror\")");
    for line in [
        format!("{web} started: sh"),
        format!("{web} ended: exit code 3"),
        format!("{plain} started: sleep"),
        format!("{kept} (pane \"old\") started: sleep"),
        format!("{kept} (pane \"new\") is lost: its holder is gone"),
    ] {
        assert_eq!(debug.iter().filter(|text| **text == line).count(), 1, "{line}: {debug:#?}");
    }
    assert!(debug.iter().any(|text| text.starts_with(&format!("{plain} ended: signal "))), "{debug:#?}");
    assert!(said(&s, "holder.log", "debug").iter().all(|text| !text.contains("Fix") && !text.contains("pane")));
}

#[test]
fn a_machine_that_stays_out_of_reach_is_one_line_and_each_try_is_debug() {
    let there = Session::new();
    let mut s = Session::new();
    s.env.push(gated_ssh(&s, &[("rohan", &there)], "none"));
    s.env.push(("APC_RECONNECT_MS".into(), "20".into()));
    config(&s, "log = \"debug\"\n");
    s.json(&["machine", "add", "rohan"]);
    wait_until("connected", || machine_state(&s) == "connected");
    touch(&s, "down");
    there.apc(&["server", "restart"]);
    wait_until("out of reach", || machine_state(&s) == "unreachable");
    let (dialed, before) = (dials(&s).len(), said(&s, "core.log", "debug").len());
    wait_until("many tries", || dials(&s).len() > dialed + 10);
    let lost = |level: &str| said(&s, "core.log", level).iter().filter(|text| text.contains("rohan is")).count();
    assert_eq!((lost("error"), lost("info")), (0, 1));
    assert!(said(&s, "core.log", "debug").len() >= before + 9);
    std::fs::remove_file(s.root.join("down")).unwrap();
    wait_until("back", || machine_state(&s) == "connected");
    let connected = said(&s, "core.log", "info").iter().filter(|text| *text == "machine rohan connected").count();
    assert_eq!(connected, 2, "when it was added, and now");
}

#[test]
fn terminals_that_cannot_be_saved_are_one_error_and_one_line_when_they_can_again() {
    let s = Session::new();
    config(&s, "log = \"debug\"\n");
    run(&s, &["sleep", "100"]);
    let in_the_way = state(&s).join("terminals.tmp");
    std::fs::create_dir(&in_the_way).unwrap();
    assert_eq!(s.err(&["run", "--bg", "--name", "web", "sleep", "100"]).1["error"]["kind"], "unavailable");
    let failed = |level: &str| {
        let said = said(&s, "core.log", level);
        said.iter().filter(|text| text.starts_with("cannot save terminals: ")).count()
    };
    wait_until("more tries", || failed("debug") > 2);
    assert_eq!(failed("error"), 1);
    std::fs::remove_dir(&in_the_way).unwrap();
    wait_until("saved", || said(&s, "core.log", "info").iter().any(|text| text == "terminals can be saved again"));
    std::fs::create_dir(&in_the_way).unwrap();
    let core = s.json(&["server", "status"])["pid"].as_i64().unwrap();
    unsafe { libc::kill(core as i32, libc::SIGTERM) };
    let lost = "the last changes are not saved: ";
    wait_until("the end", || said(&s, "core.log", "error").iter().any(|text| text.starts_with(lost)));
    std::fs::remove_dir(&in_the_way).unwrap();
}

#[test]
fn a_changed_level_counts_without_a_restart_and_a_wrong_one_is_said_once() {
    let s = quick();
    config(&s, "log = \"error\"\n");
    let t = run(&s, &["sleep", "100"]);
    let socket = holder_socket(&s);
    let both = |level: &str| [said(&s, "core.log", level), said(&s, "holder.log", level)].map(|texts| texts.len());
    let ask = || {
        let before = both("debug");
        refused_agent(&s);
        probe(&socket, 1);
        let after = both("debug");
        [after[0] > before[0], after[1] > before[1]]
    };
    ask();
    assert_eq!([both("error"), both("info"), both("debug")], [[0, 0]; 3]);
    config(&s, "log = \"debug\"\n");
    wait_until("both say more", || ask() == [true, true]);
    config(&s, "log = \"loud\"\n");
    wait_until("both say less", || ask() == [false, false]);
    for _ in 0..3 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(ask(), [false, false]);
    }
    assert_eq!(both("error"), [1, 0]);
    assert!(said(&s, "core.log", "error")[0].contains("\"loud\""));
    s.json(&["kill", &t]);
    s.json(&["server", "stop"]);
    wait_until("the last line of both, as with \"info\"", || both("info") == [1, 1]);
}

#[test]
fn a_core_started_again_after_a_failed_try_says_why_at_debug() {
    let s = Session::new();
    config(&s, "log = \"debug\"\n");
    s.json(&["server", "start"]);
    s.json(&["server", "stop"]);
    let terminals = state(&s).join("terminals.json");
    let good = std::fs::read(&terminals).unwrap();
    std::fs::write(&terminals, "{").unwrap();
    let start = |again: bool| {
        let direct = [("SSH_CONNECTION", "test"), ("APC_LAUNCHD_DIRECT", &std::process::id().to_string())];
        // As the holder says it that tries again.
        let again = again.then_some(("APC_START_AGAIN", "1"));
        let failed = output(s.cmd().envs(direct).envs(again).arg("serve")).unwrap();
        assert!(!failed.status.success());
        let failed = String::from_utf8(failed.stderr).unwrap();
        failed.lines().map(|line| entry(line).0.to_string()).collect::<Vec<_>>()
    };
    assert_eq!([start(false), start(true), start(true), start(false)], [["error"], ["debug"], ["debug"], ["error"]]);
    std::fs::write(&terminals, &good).unwrap();
}

#[test]
fn a_kept_terminal_with_a_long_delay_from_before_is_said_to_be_back_by_the_next_core() {
    let s = Session::new();
    let t = run(&s, &["sleep", "100"]);
    s.json(&["keep", &t]);
    s.json(&["server", "stop"]);
    let terminals = state(&s).join("terminals.json");
    let mut saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&terminals).unwrap()).unwrap();
    saved["terminals"]["1"]["restart_delay_ms"] = 60_000.into();
    std::fs::write(&terminals, saved.to_string()).unwrap();
    s.json(&["server", "start"]);
    wait_until("it is back", || get(&s, &t)["pid"].is_u64());
    let back = format!("{t} is back: its program was started again");
    assert_eq!(said(&s, "core.log", "info").iter().filter(|text| **text == back).count(), 1);
}

#[test]
fn a_kept_terminal_that_could_not_come_back_says_so_once_and_once_that_it_did() {
    let s = Session::new();
    config(&s, "log = \"debug\"\n");
    let t = run(&s, &["sleep", "100"]);
    s.json(&["keep", &t]);
    config(&s, "log = \"debug\"\nshell = [\"/nonexistent/shell\"]\n");
    let holder = s.json(&["server", "status"])["holder"]["pid"].as_i64().unwrap();
    unsafe { libc::kill(holder as i32, libc::SIGKILL) };
    let count = |level: &str, start: &str| {
        said(&s, "core.log", level).iter().filter(|text| text.starts_with(&format!("{start}{t} "))).count()
    };
    wait_until("two tries", || count("debug", "cannot bring ") > 0);
    config(&s, "log = \"debug\"\n");
    wait_until("it is back", || get(&s, &t)["pid"].is_u64());
    assert_eq!([count("error", "cannot bring "), count("info", "")], [1, 1]);
}

#[test]
fn apc_log_wins_for_one_process() {
    let mut s = Session::new();
    s.env.push(("APC_LOG".into(), "debug".into()));
    config(&s, "log = \"error\"\n");
    let t = run(&s, &["env"]);
    refused_agent(&s);
    assert!(!said(&s, "core.log", "info").is_empty() && !said(&s, "core.log", "debug").is_empty());
    assert_eq!(read(state(&s).join("holder.log")), "", "not for the holders it starts");
    wait_until("env", || text(&s, &t).contains("APC_TERMINAL_ID"));
    assert!(!text(&s, &t).contains("APC_LOG="), "nor for programs");
}

#[test]
fn secrets_are_in_no_log_at_any_level() {
    let (there, other) = (Session::new(), Session::new());
    let mut s = quick();
    s.env.push(("APC_RECONNECT_MS".into(), "50".into()));
    config(&s, "log = \"debug\"\n");
    let (_, ssh) = fake_ssh(&s, &[("rohan", &there), ("moria", &other)]);
    // One that says something of its own, as a wrapper or a remote shell can.
    let leak = format!(
        "#!/bin/sh\n[ -e {}/down ] && {{ echo 'bash: SECRET-ssh' >&2; exit 7; }}\nexec {ssh} \"$@\"\n",
        s.root.display()
    );
    s.env.push(("APC_SSH".into(), executable(&s, &leak)));
    let via = format!("env TOKEN=SECRET-via {ssh} rohan");
    s.json(&["machine", "add", "--via", &via, "--name", "box"]);
    s.json(&["machine", "add", "moria"]);
    touch(&s, "down");
    there.apc(&["server", "restart"]);
    other.apc(&["server", "restart"]);
    wait_until("out of reach", || {
        let said = said(&s, "core.log", "info");
        ["box", "moria"].iter().all(|name| said.iter().any(|text| text.contains(&format!("{name} is out of reach: "))))
    });
    // The first try after the cut may have met a core that was still restarting; the next ones didn't.
    let moria = "machine moria is out of reach: ssh ended with 7; apc machine ls shows what it said";
    wait_until("ssh's own end", || {
        ["info", "debug"].iter().any(|at| said(&s, "core.log", at).iter().any(|t| t == moria))
    });
    wait_until("a person sees it", || s.json(&["machine", "ls"]).to_string().contains("SECRET-ssh"));

    let t = run(&s, &["--label", "note=SECRET-label", "sh", "-c", "echo SECRET-printed; cat", "SECRET-argument"]);
    s.json(&["keep", &t]);
    s.json(&["send", &t, "SECRET-typed"]);
    s.err(&["run", "--bg", "apc-no-such-program", "SECRET-argument"]);
    s.err(&["run", "--bg", "TOKEN=SECRET-assigned", "apc-no-such-program"]);
    let holder = said(&s, "holder.log", "debug");
    for program in ["apc-no-such-program", "its program"] {
        assert!(holder.iter().any(|text| text.contains(&format!(": cannot start {program}: "))), "{holder:#?}");
    }
    s.apc(&["exec", "--env", "NAME=SECRET-variable", "true"]);
    let mut c = s.connect();
    c.call(1, "doc.set", serde_json::json!({"name": "app", "value": "SECRET-document", "version": 0}));
    for code in ["SECRET-invite", "apc-invite-SECRET-invite"] {
        assert!(!s.apc(&["join", code]).status.success());
    }
    // What core and holder can't read is quoted by the libraries that read it.
    let mut stream = UnixStream::connect(holder_socket(&s)).unwrap();
    stream.write_all(&proto::frame(proto::HELLO, 0, b"\"SECRET-frame\"")).unwrap();
    let _ = stream.read(&mut [0]);
    config(&s, "log = \"debug\"\nshell = \"SECRET-shell --token\"\n");
    s.json(&["server", "stop"]);
    std::fs::write(state(&s).join("docs.json"), r#"{"app": "SECRET-document"}"#).unwrap();
    s.json(&["server", "start"]);
    wait_until("the kept one waits for a right config", || {
        said(&s, "core.log", "error").iter().any(|text| text.contains("kept terminals"))
    });
    let wrong = said(&s, "core.log", "error").into_iter().find(|text| text.starts_with("the config is wrong"));
    assert!(wrong.as_ref().is_some_and(|text| text.ends_with("config.toml, line 2, column 9")), "{wrong:?}");
    assert!(said(&s, "core.log", "error").iter().any(|text| text.contains("documents")));
    config(&s, "log = \"debug\"\nshell = [\"SECRET-shell --token\"]\n");
    let failed = format!("cannot bring {t} back: cannot start its program: ");
    wait_until("no such shell", || said(&s, "core.log", "error").iter().any(|text| text.starts_with(&failed)));
    config(&s, "log = \"debug\"\n");
    s.json(&["server", "stop"]);
    std::fs::write(state(&s).join("network.json"), r#"{"version": "SECRET-key"}"#).unwrap();
    s.json(&["server", "start"]);
    assert!(said(&s, "core.log", "error").iter().any(|text| text.starts_with("the network is off: ")
        && text.ends_with("network.json isn't valid: line 1, column 24")));
    s.json(&["server", "stop"]);
    let terminals = state(&s).join("terminals.json");
    let good = std::fs::read(&terminals).unwrap();
    std::fs::write(&terminals, r#"{"terminals": "SECRET-label"}"#).unwrap();
    // By hand, or its caller waits for a core that doesn't come.
    let by_hand = [("SSH_CONNECTION", "test"), ("APC_LAUNCHD_DIRECT", &std::process::id().to_string())];
    let ended = output(s.cmd().envs(by_hand).arg("serve")).unwrap();
    std::fs::write(&terminals, good).unwrap();
    let ended = String::from_utf8(ended.stderr).unwrap();
    assert!(entry(ended.lines().last().unwrap()).2.starts_with("ended: "), "{ended}");
    for (log, text) in [
        ("by hand", ended),
        ("core.log", read(state(&s).join("core.log"))),
        ("holder.log", read(state(&s).join("holder.log"))),
    ] {
        text.lines().for_each(|line| assert!(!entry(line).2.is_empty()));
        assert!(!text.contains("SECRET"), "{log}: {text}");
    }
    assert!(!said(&s, "core.log", "debug").is_empty() && !said(&s, "holder.log", "debug").is_empty());
}

/// Like the check for old names: what isn't said to a person at a terminal goes through the log.
#[test]
fn core_and_holder_write_to_stderr_only_through_the_log() {
    fn sources(folder: &Path, found: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(folder).unwrap().flatten() {
            if entry.path().is_dir() { sources(&entry.path(), found) } else { found.push(entry.path()) }
        }
    }
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&src, &mut files);
    let mut wrong = Vec::new();
    for file in files.iter().filter(|file| file.extension().is_some_and(|e| e == "rs")) {
        let name = file.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
        if name.starts_with("cli/") || name.ends_with("tests.rs") || ["cli.rs", "logs.rs"].contains(&&*name) {
            continue;
        }
        let text = std::fs::read_to_string(file).unwrap();
        let mut in_tests = false;
        for (n, line) in text.lines().enumerate() {
            in_tests |= line == "mod tests {";
            // Which file stderr is, and another file in its place: not writing to it.
            let asks = [
                "io::stderr().as_fd().try_clone_to_owned()",
                "io::stderr().as_handle().try_clone_to_owned()",
                "let _whole_lines = io::stderr().lock();",
                "libc::dup2(file.as_raw_fd(), libc::STDERR_FILENO)",
            ];
            let found = ["eprint", "dbg!(", "stderr()", "STDERR_FILENO", "\"core.log\"", "\"holder.log\""];
            if !in_tests && found.iter().any(|what| line.contains(what)) && !asks.iter().any(|what| line.contains(what))
            {
                wrong.push(format!("{name}:{}: {}", n + 1, line.trim()));
            }
            in_tests &= line != "}";
        }
    }
    assert!(wrong.is_empty(), "use the macros of logs.rs:\n{}", wrong.join("\n"));
}
