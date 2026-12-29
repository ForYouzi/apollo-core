//! `apc server ls`: every session of this user; and who may open a session's sockets.

#![cfg(unix)] // Unix sockets and their modes; Windows pipes carry their own access rules.

mod common;

use common::*;
use serde_json::{Value, json};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// Cores of their own sessions in one place, stopped at the end.
struct Sessions {
    s: Session,
    started: Vec<Vec<(&'static str, String)>>,
}

impl Sessions {
    fn new() -> Sessions {
        Sessions { s: Session::new(), started: Vec::new() }
    }

    fn cmd(&self, env: &[(&'static str, String)], args: &[&str]) -> Command {
        let mut cmd = self.s.cmd();
        cmd.arg("--json").args(args).envs(env.iter().cloned());
        cmd
    }

    fn json(&self, env: &[(&'static str, String)], args: &[&str]) -> Value {
        output(self.cmd(env, args))
    }

    fn start(&mut self, env: &[(&'static str, String)]) -> Value {
        self.started.push(env.to_vec());
        self.json(env, &["server", "start"])
    }
}

impl Drop for Sessions {
    fn drop(&mut self) {
        for env in &self.started {
            let _ = self.cmd(env, &["server", "stop"]).output();
        }
    }
}

fn output(mut cmd: Command) -> Value {
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{cmd:?}: {}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}

fn session(name: &str) -> Vec<(&'static str, String)> {
    vec![("APC_SESSION", name.into())]
}

/// Every file and folder below `dir`.
fn tree(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        found.push(entry.path());
        if entry.file_type().unwrap().is_dir() {
            found.extend(tree(&entry.path()));
        }
    }
    found.sort();
    found
}

#[test]
fn server_ls_shows_running_stopped_and_killed_sessions_and_starts_nothing() {
    let mut all = Sessions::new();
    let running = all.start(&session("running"));
    all.json(&session("running"), &["run", "--bg", "sleep", "100"]);
    all.start(&session("stopped"));
    all.json(&session("stopped"), &["server", "stop"]);
    let killed = all.start(&session("killed"))["pid"].as_i64().unwrap();
    unsafe { libc::kill(killed as i32, libc::SIGKILL) };
    wait_until("it is dead", || !pid_alive(killed));
    let sockets = all.s.root.join("run/apollo-core");
    let socket = |name: &str| sockets.join(format!("{name}.sock"));
    assert!(socket("killed").exists(), "it left its socket");
    // Something that takes connections and never answers.
    let silent = all.s.root.join("state/apollo-core/silent");
    std::fs::create_dir_all(&silent).unwrap();
    std::fs::write(silent.join("core.lock"), socket("silent").as_os_str().as_encoded_bytes()).unwrap();
    let _listener = std::os::unix::net::UnixListener::bind(socket("silent")).unwrap();
    // Not a session: no core ever ran on it.
    std::fs::create_dir_all(all.s.root.join("state/apollo-core/other")).unwrap();

    let before = tree(&all.s.root);
    let started = Instant::now();
    let list = all.json(&session("elsewhere"), &["server", "ls"]);
    assert!(slow_runner() || started.elapsed() < Duration::from_secs(3), "took {:?}", started.elapsed());
    let expected = json!({"sessions": [
        {"session": "killed", "running": false, "socket": socket("killed")},
        {"session": "running", "running": true, "socket": socket("running"), "pid": running["pid"],
         "version": running["version"], "terminals": 1},
        {"session": "silent", "running": false, "socket": socket("silent")},
        {"session": "stopped", "running": false, "socket": socket("stopped")},
    ]});
    assert_eq!(list, expected);
    assert_eq!(tree(&all.s.root), before, "nothing made");
    for name in ["killed", "stopped", "elsewhere"] {
        assert!(std::os::unix::net::UnixStream::connect(socket(name)).is_err(), "{name} was started");
    }

    // As over ssh, where the runtime folder may be unknown: the same.
    let mut cmd = all.cmd(&session("elsewhere"), &["server", "ls"]);
    cmd.env_remove("XDG_RUNTIME_DIR");
    assert_eq!(output(cmd), expected);
}

#[test]
fn a_session_cannot_be_named_like_a_socket_of_another() {
    let all = Sessions::new();
    let socket = all.s.root.join("custom.h.01234567.sock").display().to_string();
    for env in [session("pair.sock.h.01234567"), vec![("APC_SOCKET", socket)]] {
        let refused = all.cmd(&env, &["server", "start"]).output().unwrap();
        assert!(String::from_utf8_lossy(&refused.stderr).contains("another session"), "{refused:?}");
    }
}

#[test]
fn server_ls_works_where_the_own_session_could_not_run() {
    let mut all = Sessions::new();
    let deep = all.s.root.join("s".repeat(90)).display().to_string();
    let env = [session("near"), vec![("XDG_STATE_HOME", deep)]].concat();
    all.start(&env);
    let elsewhere = [session(&"x".repeat(64)), env[1..].to_vec()].concat();
    let ask = |args: &[&str]| {
        let mut cmd = all.cmd(&elsewhere, args);
        cmd.env_remove("XDG_RUNTIME_DIR");
        cmd
    };
    let refused = ask(&["server", "status"]).output().unwrap();
    assert!(String::from_utf8_lossy(&refused.stderr).contains("too long"), "{refused:?}");
    let list = output(ask(&["server", "ls"]));
    assert_eq!(
        (list["sessions"][0]["session"].as_str(), list["sessions"][0]["running"].as_bool()),
        (Some("near"), Some(true)),
        "{list}"
    );
}

#[test]
fn server_ls_finds_a_core_on_a_socket_of_its_own() {
    let mut all = Sessions::new();
    assert_eq!(all.json(&session("none"), &["server", "ls"]), json!({"sessions": []}));
    let place = |name: &str| ("APC_SOCKET", all.s.root.join(name).display().to_string());
    let (own, nowhere) = (place("own.sock"), place("nowhere.sock"));
    let env = [session("own"), vec![own.clone()]].concat();
    let env_of = |socket: &(&'static str, String)| [session("own"), vec![socket.clone()]].concat();
    let core = all.start(&env);
    let row = json!({"session": "own", "running": true, "socket": own.1, "pid": core["pid"],
        "version": core["version"], "terminals": 0});
    // Asked with the same socket, and by someone who knows only the state folder.
    for env in [&env, &session("x")] {
        assert_eq!(all.json(env, &["server", "ls"]), json!({"sessions": [row]}));
    }
    // A socket named by hand is shown too, also when nothing is there.
    let env = [session("x"), vec![nowhere.clone()]].concat();
    let missing = json!({"session": "x", "running": false, "socket": nowhere.1});
    assert_eq!(all.json(&env, &["server", "ls"]), json!({"sessions": [row, missing]}));

    // It stands for its session, not beside where that one last was.
    all.json(&env_of(&own), &["server", "stop"]);
    let moved = [session("own"), vec![nowhere.clone()]].concat();
    let missing = json!({"session": "own", "running": false, "socket": nowhere.1});
    assert_eq!(all.json(&moved, &["server", "ls"]), json!({"sessions": [missing]}));
    all.start(&env_of(&own));

    // One socket for all sessions in the config: only the core that has it runs.
    let config = all.s.root.join("config/apollo-core/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, format!("socket = {:?}\n", all.s.root.join("shared.sock"))).unwrap();
    all.start(&session("first"));
    all.json(&session("first"), &["server", "stop"]);
    all.start(&session("second"));
    let list = all.json(&session("first"), &["server", "ls"]);
    let running: Vec<_> = list["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| (s["session"].as_str().unwrap(), s["running"].as_bool().unwrap()))
        .collect();
    assert_eq!(running, [("first", false), ("own", true), ("second", true)]);
}

#[test]
fn sockets_that_differ_only_after_a_dot_keep_their_own_programs() {
    let mut all = Sessions::new();
    let env = |name: &str| {
        let socket = all.s.root.join(format!("core.{name}")).display().to_string();
        [session(name), vec![("APC_SOCKET", socket)]].concat()
    };
    let (one, two) = (env("one"), env("two"));
    all.start(&one);
    all.json(&one, &["run", "--bg", "sleep", "100"]);
    all.start(&two);
    all.json(&two, &["run", "--bg", "sleep", "100"]);
    for env in [&one, &two] {
        assert_eq!(all.json(env, &["server", "status"])["live"], 1);
    }
}

#[test]
fn both_sockets_are_private_even_in_an_open_folder_with_an_open_umask() {
    use std::os::unix::process::CommandExt;
    let mut s = Session::new();
    let open = s.root.join("open");
    std::fs::create_dir(&open).unwrap();
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
    s.env.push(("APC_SOCKET".into(), open.join("c.sock").display().to_string()));
    let mut start = s.cmd();
    start.args(["--json", "server", "start"]);
    unsafe {
        start.pre_exec(|| {
            libc::umask(0);
            Ok(())
        })
    };
    output(start);
    let t = run(&s, &["sh", "-c", "umask; exec cat"]);
    let sockets = || {
        let mut found: Vec<(String, u32)> = std::fs::read_dir(&open)
            .unwrap()
            .flatten()
            .map(|entry| {
                let meta = entry.metadata().unwrap();
                assert!(meta.file_type().is_socket(), "{entry:?} was left there");
                (entry.file_name().into_string().unwrap(), meta.permissions().mode() & 0o777)
            })
            .collect();
        found.sort();
        found
    };
    let first = sockets();
    assert_eq!(first.iter().map(|(_, mode)| *mode).collect::<Vec<_>>(), [0o600, 0o600], "{first:?}");
    assert!(first[0].0.starts_with("c.sock") && first[1].0.starts_with("c.sock.h."), "{first:?}");
    // Programs keep the umask core was started with, and the next core finds the holder.
    wait_until("its umask", || text(&s, &t).lines().next().is_some_and(|l| l.trim_start_matches('0').is_empty()));
    let pid = get(&s, &t)["pid"].clone();
    s.json(&["server", "restart"]);
    assert_eq!((get(&s, &t)["pid"].clone(), sockets()), (pid, first));
}
