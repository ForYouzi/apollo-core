//! `apc server ls` and `rm`: every session of this user; and who may open a session's sockets.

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

/// Everything there once each core has made its first save, which a start doesn't wait for.
fn settled(all: &Sessions) -> Vec<PathBuf> {
    let mut found = Vec::new();
    wait_until("the first saves", || {
        found = tree(&all.s.root);
        let saved = |p: &PathBuf| p.file_name().unwrap() != "core.json" || p.with_file_name("terminals.json").exists();
        found.iter().all(|p| saved(p) && p.extension().is_none_or(|e| e != "tmp"))
    });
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
    settled(&all); // killed before its first save, it would leave half of one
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

    let before = settled(&all);
    let started = Instant::now();
    let list = all.json(&session("elsewhere"), &["server", "ls"]);
    assert!(slow_runner() || started.elapsed() < Duration::from_secs(3), "took {:?}", started.elapsed());
    let expected = json!({"sessions": [
        {"session": "killed", "running": false, "state": "stopped", "socket": socket("killed")},
        {"session": "running", "running": true, "state": "running", "socket": socket("running"), "pid": running["pid"],
         "version": running["version"], "terminals": 1},
        {"session": "silent", "running": false, "state": "unknown", "why": "no answer in time",
         "socket": socket("silent")},
        {"session": "stopped", "running": false, "state": "stopped", "socket": socket("stopped")},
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

/// A lock another process would hold.
fn hold(path: &Path) -> std::fs::File {
    use std::os::fd::AsRawFd;
    let file = std::fs::File::options().create(true).truncate(false).write(true).open(path).unwrap();
    assert_eq!(unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }, 0, "{path:?} is held");
    file
}

fn row(all: &Sessions, name: &str) -> Value {
    let list = all.json(&session("elsewhere"), &["server", "ls"]);
    list["sessions"].as_array().unwrap().iter().find(|s| s["session"] == name).cloned().unwrap_or_default()
}

/// `server rm` must refuse, leaving everything as it is: the kind and message of its error.
fn refused(all: &Sessions, args: &[&str]) -> (String, String) {
    let before = settled(all);
    let out = common::output(&mut all.cmd(&session("elsewhere"), &[&["server", "rm"], args].concat())).unwrap();
    assert!(!out.status.success(), "{args:?} was removed");
    assert_eq!(tree(&all.s.root), before, "{args:?}");
    let error = serde_json::from_slice::<Value>(&out.stderr).unwrap()["error"].clone();
    (error["kind"].as_str().unwrap().into(), error["message"].as_str().unwrap().into())
}

#[test]
fn a_session_nobody_can_judge_is_unknown_and_never_removed() {
    let mut all = Sessions::new();
    all.start(&session("s"));
    all.json(&session("s"), &["server", "stop"]);
    let (state, sockets) = (all.s.root.join("state/apollo-core/s"), all.s.root.join("run/apollo-core"));
    let unknown = |what: &str| {
        let row = row(&all, "s");
        assert_eq!((&row["state"], &row["running"]), (&json!("unknown"), &json!(false)), "{what}: {row}");
        let why = row["why"].as_str().unwrap().to_string();
        for force in [&[][..], &["--force"]] {
            let (kind, message) = refused(&all, &[&["s"], force].concat());
            assert!(kind == "refused" && message.contains(&why), "{what}: {kind} {message}");
        }
        why
    };
    // It is just starting: a starter has the first lock, then its core the second.
    for lock in ["start.lock", "core.lock"] {
        let held = hold(&state.join(lock));
        assert!(unknown(lock).contains("starting"), "{lock}");
        drop(held);
    }
    // Something listens and doesn't answer, or hangs up.
    let socket = sockets.join("s.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    assert_eq!(unknown("silent"), "no answer in time");
    // Nobody may open it.
    if unsafe { libc::geteuid() } != 0 {
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o000)).unwrap();
        assert!(unknown("no access").contains("no access"));
    }
    drop(listener);
    std::fs::remove_file(&socket).unwrap();
    assert_eq!(row(&all, "s")["state"], "stopped");
    assert_eq!(all.json(&session("elsewhere"), &["server", "rm", "s"]), json!({"removed": "s"}));
    assert!(!state.exists());
}

#[test]
fn server_rm_deletes_a_stopped_session_and_nothing_else() {
    let mut all = Sessions::new();
    for name in ["old", "old2", "killed"] {
        all.start(&session(name));
    }
    let doc =
        json!({"jsonrpc": "2.0", "id": 1, "method": "doc.set", "params": {"name": "app", "value": 1, "version": 0}});
    let sockets = all.s.root.join("run/apollo-core");
    let mut stream = std::os::unix::net::UnixStream::connect(sockets.join("old2.sock")).unwrap();
    std::io::Write::write_all(&mut stream, format!("{doc}\n").as_bytes()).unwrap();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(&stream), &mut String::new()).unwrap();
    // One was killed with its programs: its sockets are still there.
    all.json(&session("killed"), &["run", "--bg", "sleep", "100"]);
    let status = all.json(&session("killed"), &["server", "status"]);
    for pid in [&status["holder"]["pid"], &status["pid"]] {
        unsafe { libc::kill(pid.as_i64().unwrap() as i32, libc::SIGKILL) };
        wait_until("it is dead", || !pid_alive(pid.as_i64().unwrap()));
    }
    all.json(&session("old"), &["server", "stop"]);
    std::os::unix::fs::symlink("/nowhere", sockets.join("old.sock.ssh-agent")).unwrap();
    let of = |name: &str| -> Vec<PathBuf> {
        let ours = |p: &PathBuf| {
            let state = all.s.root.join("state/apollo-core").join(name);
            p.starts_with(state) || p.to_string_lossy().contains(&format!("/{name}.sock"))
        };
        tree(&all.s.root).into_iter().filter(ours).collect()
    };
    assert!(of("killed").iter().any(|p| p.to_string_lossy().contains("killed.sock.h.")), "it left its holder's socket");
    let others = of("old2");
    for name in ["old", "killed"] {
        assert!(!of(name).is_empty());
        assert_eq!(all.json(&session("elsewhere"), &["server", "rm", name]), json!({"removed": name}));
        assert_eq!(of(name), Vec::<PathBuf>::new());
        assert_eq!(row(&all, name), Value::Null);
    }
    assert_eq!(of("old2"), others);
    for name in ["old", "never", "../old2", ""] {
        let kind = refused(&all, &[name]).0;
        assert!(["not_found", "usage"].contains(&kind.as_str()), "{name}: {kind}");
    }
    let (kind, message) = refused(&all, &["old2", "--force"]);
    assert!(kind == "refused" && message.contains("running"), "{kind} {message}");
    // The name is free again: a new core, with a new identity.
    assert_eq!(all.start(&session("old"))["live"], 0);
}

#[test]
fn server_rm_leaves_programs_alone_whose_core_is_gone() {
    let mut all = Sessions::new();
    let env = [session("s"), vec![("APC_HOLDER_GRACE_MS", "600000".into())]].concat();
    let core = all.start(&env)["pid"].as_i64().unwrap();
    let pid = all.json(&env, &["run", "--bg", "sleep", "100"])["address"].clone();
    unsafe { libc::kill(core as i32, libc::SIGKILL) };
    wait_until("it is dead", || !pid_alive(core));
    for force in [&["s"][..], &["s", "--force"]] {
        let (kind, message) = refused(&all, force);
        assert!(kind == "refused" && message.contains("programs"), "{kind} {message}");
    }
    let list = all.json(&env, &["ls"]);
    assert_eq!(list["terminals"][0]["address"], pid, "the next core has it: {list}");
}

#[test]
fn server_rm_asks_for_force_with_the_default_session_and_with_kept_terminals() {
    let mut all = Sessions::new();
    all.start(&session("default"));
    all.json(&session("default"), &["server", "stop"]);
    let (kind, message) = refused(&all, &["default"]);
    assert!(kind == "refused" && message.contains("default"), "{kind} {message}");
    all.json(&session("elsewhere"), &["server", "rm", "default", "--force"]);

    all.start(&session("kept"));
    all.json(&session("kept"), &["run", "--bg", "--keep", "sleep", "100"]);
    all.json(&session("kept"), &["server", "stop"]);
    let (kind, message) = refused(&all, &["kept"]);
    assert!(kind == "refused" && message.contains("1 kept terminal"), "{kind} {message}");
    // Not to be read: nobody knows whether some wait.
    let registry = all.s.root.join("state/apollo-core/kept/terminals.json");
    let saved = std::fs::read(&registry).unwrap();
    std::fs::write(&registry, "{broken").unwrap();
    assert_eq!(refused(&all, &["kept"]).0, "refused");
    std::fs::write(&registry, saved).unwrap();
    all.json(&session("elsewhere"), &["server", "rm", "kept", "--force"]);
    assert_eq!(all.json(&session("elsewhere"), &["server", "ls"]), json!({"sessions": []}));
}

#[test]
fn server_rm_leaves_a_socket_that_another_session_has_too() {
    let mut all = Sessions::new();
    let config = all.s.root.join("config/apollo-core/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, format!("socket = {:?}\n", all.s.root.join("shared.sock"))).unwrap();
    all.start(&session("first"));
    all.json(&session("first"), &["server", "stop"]);
    let second = all.start(&session("second"));
    all.json(&session("second"), &["run", "--bg", "sleep", "100"]);
    assert_eq!(all.json(&session("elsewhere"), &["server", "rm", "first"]), json!({"removed": "first"}));
    let now = all.json(&session("second"), &["server", "status"]);
    assert_eq!((&now["pid"], &now["live"]), (&second["pid"], &json!(1)));
}

#[test]
fn server_rm_deletes_nothing_behind_a_link() {
    let mut all = Sessions::new();
    for name in ["moved", "s"] {
        all.start(&session(name));
        all.json(&session(name), &["server", "stop"]);
    }
    let (sessions, outside) = (all.s.root.join("state/apollo-core"), all.s.root.join("outside"));
    std::fs::rename(sessions.join("moved"), &outside).unwrap();
    std::os::unix::fs::symlink(&outside, sessions.join("moved")).unwrap();
    for force in [&["moved"][..], &["moved", "--force"]] {
        let (kind, message) = refused(&all, force);
        assert!(kind == "refused" && message.contains("link"), "{kind} {message}");
    }
    let before = tree(&outside);
    std::os::unix::fs::symlink(&outside, sessions.join("s/files")).unwrap();
    assert_eq!(all.json(&session("elsewhere"), &["server", "rm", "s"]), json!({"removed": "s"}));
    assert!(!sessions.join("s").exists());
    assert_eq!(tree(&outside), before);
}

/// Its core is gone, and a program of it runs on for as long as the test needs.
fn orphaned(all: &mut Sessions, name: &str) -> (Vec<(&'static str, String)>, Value) {
    let env = [session(name), vec![("APC_HOLDER_GRACE_MS", "600000".into())]].concat();
    let core = all.start(&env)["pid"].as_i64().unwrap();
    let t = all.json(&env, &["run", "--bg", "sleep", "100"])["address"].clone();
    unsafe { libc::kill(core as i32, libc::SIGKILL) };
    wait_until("it is dead", || !pid_alive(core));
    (env, t)
}

#[test]
fn server_rm_finds_programs_that_run_behind_a_shared_socket_or_in_a_folder_it_cannot_list() {
    let mut all = Sessions::new();
    let config = all.s.root.join("config/apollo-core/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, format!("socket = {:?}\n", all.s.root.join("shared.sock"))).unwrap();
    all.start(&session("second"));
    all.json(&session("second"), &["server", "stop"]);
    let (first, t) = orphaned(&mut all, "first");
    for force in [&["first"][..], &["first", "--force"]] {
        let (kind, message) = refused(&all, force);
        assert!(kind == "refused" && message.contains("programs"), "{kind} {message}");
    }
    // The other one has none, and what is beside the socket isn't only its own.
    assert_eq!(all.json(&session("elsewhere"), &["server", "rm", "second"]), json!({"removed": "second"}));
    assert_eq!(all.json(&first, &["ls"])["terminals"][0]["address"], t, "the next core has it");

    all.json(&first, &["server", "stop"]); // while the config still says where it is
    std::fs::remove_file(&config).unwrap();
    let (hidden, t) = orphaned(&mut all, "hidden");
    // Its socket is gone, as when the system clears the folder, and the holder isn't.
    let holder = tree(&all.s.root).into_iter().find(|p| p.to_string_lossy().contains("/hidden.sock.h.")).unwrap();
    std::fs::rename(&holder, all.s.root.join("away")).unwrap();
    assert!(refused(&all, &["hidden", "--force"]).1.contains("programs"));
    std::fs::rename(all.s.root.join("away"), &holder).unwrap();
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let sockets = all.s.root.join("run/apollo-core");
    let mode = |mode| std::fs::set_permissions(&sockets, std::fs::Permissions::from_mode(mode)).unwrap();
    // Its records don't tell of the program, and the folder with its socket can't be listed.
    let registry = all.s.root.join("state/apollo-core/hidden/terminals.json");
    let saved = std::fs::read(&registry).unwrap();
    std::fs::write(&registry, "{broken").unwrap();
    mode(0o300);
    let (kind, message) = refused(&all, &["hidden", "--force"]);
    mode(0o700);
    std::fs::write(&registry, saved).unwrap();
    assert!(kind == "refused" && message.contains("cannot tell"), "{kind} {message}");
    assert_eq!(all.json(&hidden, &["ls"])["terminals"][0]["address"], t);
}

#[test]
fn server_rm_leaves_what_is_no_socket_and_says_so() {
    let mut all = Sessions::new();
    let place = all.s.root.join("own.sock");
    let env = [session("own"), vec![("APC_SOCKET", place.display().to_string())]].concat();
    all.start(&env);
    all.json(&env, &["server", "stop"]);
    let files = [place, all.s.root.join("own.sock.ssh-agent"), all.s.root.join("own.sock.h.01234567.sock")];
    for file in &files {
        std::fs::write(file, "notes").unwrap();
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let done = all.json(&session("elsewhere"), &["server", "rm", "own"]);
    assert_eq!(done["removed"], "own");
    for file in &files {
        assert_eq!(std::fs::read_to_string(file).unwrap(), "notes");
        let said = |left: &Value| left.as_str().unwrap().starts_with(&format!("{}: ", file.display()));
        assert_eq!(done["left"].as_array().unwrap().iter().filter(|left| said(left)).count(), 1, "{done}");
    }
}

#[test]
fn a_removal_that_broke_off_leaves_no_half_session_and_the_next_one_ends_it() {
    if unsafe { libc::geteuid() } == 0 {
        return; // nothing is in root's way
    }
    let mut all = Sessions::new();
    all.start(&session("s"));
    all.json(&session("s"), &["server", "stop"]);
    let sessions = all.s.root.join("state/apollo-core");
    std::fs::create_dir(sessions.join("s/stuck")).unwrap();
    std::fs::write(sessions.join("s/stuck/file"), "").unwrap();
    std::fs::set_permissions(sessions.join("s/stuck"), std::fs::Permissions::from_mode(0o500)).unwrap();
    let out = common::output(&mut all.cmd(&session("elsewhere"), &["server", "rm", "s"])).unwrap();
    let error = serde_json::from_slice::<Value>(&out.stderr).unwrap()["error"].clone();
    assert_eq!(error["kind"], "io", "{error}");
    assert!(!sessions.join("s").exists(), "not even its name is left");
    let left = row(&all, "s");
    assert_eq!((&left["state"], &left["running"]), (&json!("stopped"), &json!(false)));
    assert!(left["why"].as_str().unwrap().contains("server rm"), "{left}");
    // A new session of that name has nothing of the old one, and both can go.
    let new = all.start(&session("s"));
    assert_eq!((&row(&all, "s")["state"], &new["documents"]), (&json!("running"), &json!("ok")));
    all.json(&session("s"), &["server", "stop"]);
    let stuck = std::fs::read_dir(&sessions).unwrap().flatten().map(|e| e.path().join("stuck")).find(|p| p.exists());
    std::fs::set_permissions(stuck.unwrap(), std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(all.json(&session("elsewhere"), &["server", "rm", "s"]), json!({"removed": "s"}));
    assert_eq!(tree(&sessions), Vec::<PathBuf>::new());
}

#[test]
fn server_rm_leaves_a_folder_with_a_socket_of_another_session_in_it() {
    let mut all = Sessions::new();
    all.start(&session("s"));
    all.json(&session("s"), &["server", "stop"]);
    let within = |name: &str| ("APC_SOCKET", all.s.root.join("state/apollo-core/s").join(name).display().to_string());
    let guest = [session("guest"), vec![within("g.sock")]].concat();
    // This one is in another state home: nothing here tells of it but its socket.
    let far = ("XDG_STATE_HOME", all.s.root.join("far").display().to_string());
    let stranger = [session("stranger"), vec![within("f.sock"), far]].concat();
    let check = |all: &Sessions, socket: &str| {
        for force in [&["s"][..], &["s", "--force"]] {
            let (kind, message) = refused(all, force);
            assert!(kind == "refused" && message.contains(socket), "{kind} {message}");
        }
    };
    all.start(&stranger);
    all.json(&stranger, &["run", "--bg", "sleep", "100"]);
    check(&all, "f.sock");
    all.json(&stranger, &["server", "stop"]);
    all.start(&guest);
    check(&all, "g.sock");
    all.json(&guest, &["server", "stop"]);
    check(&all, "g.sock"); // it would listen there again
    // It may be there and not be seen.
    if unsafe { libc::geteuid() } != 0 {
        let sessions = all.s.root.join("state/apollo-core");
        let mode = |mode| std::fs::set_permissions(&sessions, std::fs::Permissions::from_mode(mode)).unwrap();
        mode(0o300);
        let out = common::output(&mut all.cmd(&session("elsewhere"), &["server", "rm", "s", "--force"])).unwrap();
        mode(0o700);
        assert!(String::from_utf8_lossy(&out.stderr).contains("cannot tell"), "{out:?}");
    }
    all.json(&session("elsewhere"), &["server", "rm", "guest"]);
    assert_eq!(all.json(&session("elsewhere"), &["server", "rm", "s"]), json!({"removed": "s"}));
}

#[test]
fn server_rm_deletes_only_what_is_surely_a_session() {
    let mut all = Sessions::new();
    let state = all.s.root.join("state/apollo-core");
    // Another program's folder with a lock of the same name.
    std::fs::create_dir_all(state.join("other")).unwrap();
    std::fs::write(state.join("other/notes"), "mine").unwrap();
    for lock in ["", "12345\n"] {
        std::fs::write(state.join("other/core.lock"), lock).unwrap();
        let (kind, message) = refused(&all, &["other", "--force"]);
        assert!(kind == "refused" && message.contains("core's"), "{kind} {message}");
    }
    // State and config in one folder: a session can be called like the folder of the templates.
    let both =
        [session("templates"), vec![("XDG_CONFIG_HOME", all.s.root.join("state").display().to_string())]].concat();
    all.start(&both);
    all.json(&both, &["server", "stop"]);
    std::fs::write(state.join("templates/reviewer.md"), "---\ncommand: cat\n---\n").unwrap();
    let out = common::output(&mut all.cmd(&both, &["server", "rm", "templates", "--force"])).unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("refused"), "{out:?}");
    assert!(state.join("templates/reviewer.md").exists() && state.join("templates/core.json").exists());
}

#[test]
fn what_only_looks_like_a_broken_off_removal_stays() {
    let mut all = Sessions::new();
    let state = all.s.root.join("state/apollo-core");
    let folder = state.join(" removing s");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("notes"), "mine").unwrap();
    assert_eq!(all.json(&session("elsewhere"), &["server", "ls"]), json!({"sessions": []}));
    assert_eq!(refused(&all, &["s"]).0, "not_found");
    all.start(&session("s"));
    all.json(&session("s"), &["server", "stop"]);
    let (kind, message) = refused(&all, &["s", "--force"]);
    assert!(kind == "refused" && message.contains("in the way"), "{kind} {message}");
    std::fs::remove_dir_all(&folder).unwrap();

    // Killed right after the mark: it is whole, and stays a session.
    std::fs::write(state.join("s/removing"), "s").unwrap();
    assert_eq!(row(&all, "s")["state"], "stopped");
    assert_eq!(all.start(&session("s"))["live"], 0);
    all.json(&session("s"), &["server", "stop"]);
    // Killed after everything but the folder was gone, and no name is not the default one.
    std::fs::create_dir(state.join(" removing default")).unwrap();
    assert_eq!(refused(&all, &[""]).0, "not_found");
    assert!(row(&all, "default")["why"].is_string());
    for name in ["default", "s"] {
        assert_eq!(all.json(&session("elsewhere"), &["server", "rm", name]), json!({"removed": name}));
    }
    assert_eq!(tree(&state), Vec::<PathBuf>::new());
}

#[test]
fn a_core_starts_where_it_cannot_list_the_folder_of_its_socket() {
    if unsafe { libc::geteuid() } == 0 {
        return; // root lists everything
    }
    let mut all = Sessions::new();
    all.start(&session("s"));
    all.json(&session("s"), &["server", "stop"]);
    let sockets = all.s.root.join("run/apollo-core");
    let mode = |mode| std::fs::set_permissions(&sockets, std::fs::Permissions::from_mode(mode)).unwrap();
    mode(0o300);
    let started = common::output(&mut all.cmd(&session("s"), &["server", "start"])).unwrap();
    all.started.push(session("s"));
    mode(0o700);
    assert!(started.status.success(), "{}", String::from_utf8_lossy(&started.stderr));
    let log = std::fs::read_to_string(all.s.root.join("state/apollo-core/s/core.log")).unwrap();
    assert_eq!(log.lines().filter(|line| line.contains(sockets.to_str().unwrap())).count(), 1, "{log}");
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
    let row = json!({"session": "own", "running": true, "state": "running", "socket": own.1, "pid": core["pid"],
        "version": core["version"], "terminals": 0});
    // Asked with the same socket, and by someone who knows only the state folder.
    for env in [&env, &session("x")] {
        assert_eq!(all.json(env, &["server", "ls"]), json!({"sessions": [row]}));
    }
    // A socket named by hand is shown too, also when nothing is there.
    let env = [session("x"), vec![nowhere.clone()]].concat();
    let missing = json!({"session": "x", "running": false, "state": "stopped", "socket": nowhere.1});
    assert_eq!(all.json(&env, &["server", "ls"]), json!({"sessions": [row, missing]}));

    // It stands for its session, not beside where that one last was.
    all.json(&env_of(&own), &["server", "stop"]);
    let moved = [session("own"), vec![nowhere.clone()]].concat();
    let missing = json!({"session": "own", "running": false, "state": "stopped", "socket": nowhere.1});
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

#[test]
fn the_schema_is_printed_without_a_core() {
    let sessions = Sessions::new();
    let env = session("schema");
    let schema = sessions.json(&env, &["schema"]);
    assert!(schema["methods"].as_array().is_some_and(|methods| !methods.is_empty()));
    let status = sessions.cmd(&env, &["server", "ls"]).output().unwrap();
    assert!(!String::from_utf8_lossy(&status.stdout).contains("\"schema\""), "a core runs: {status:?}");
}
