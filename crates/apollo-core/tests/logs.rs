//! `core.log` and `holder.log` have a limit, and nothing written to them is lost at it.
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

/// The holder logs a greeting it can't read, with what it said.
fn probe(socket: &Path, n: usize) {
    let mut stream = UnixStream::connect(socket).unwrap();
    stream.write_all(&proto::frame(proto::HELLO, 0, format!("\"probe-{n:05}\"").as_bytes())).unwrap();
    let _ = stream.read(&mut [0]);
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
            after += usize::from(inode(&older(&holder)) != last && read(&holder).contains("probe-"));
            assert!(sent < 40_000, "the log never moved");
        }
        for log in [&core, &holder] {
            let moved = read(older(log));
            assert_eq!(moved.matches(&format!("round {round} line")).count(), LINES);
            assert!(!moved.contains(&format!("round {} line", round - 1)), "the older one is replaced");
            assert!(read(log).len() < LIMIT);
        }
        seen.extend(read(older(&holder)).lines().filter(|line| line.contains("probe-")).map(String::from));
    }
    let missing = |text: &str| (0..sent).filter(|n| text.matches(&format!("probe-{n:05}")).count() != 1).count();
    wait_until("every line, once", || missing(&(seen.concat() + &read(&holder))) == 0);
    assert!(read(&holder).lines().all(|line| line.starts_with("holder: ") && line.contains("probe-")), "a cut line");

    let status = s.json(&["server", "status"]);
    unsafe { libc::kill(status["holder"]["pid"].as_i64().unwrap() as i32, libc::SIGKILL) };
    wait_until("core goes on in its new log", || read(&core).contains("core: holder pid="));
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
