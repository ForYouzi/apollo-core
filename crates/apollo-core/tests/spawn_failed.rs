//! Why a program could not start, as data a client can use: in a terminal and
//! with exec, here and on another machine.

#![cfg(unix)] // Windows: tests/windows.rs

mod common;

use common::*;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;

/// A core with another machine, both started with `env`.
fn with_rohan(env: &[(&str, &str)]) -> (Session, Session) {
    let (mut rohan, mut s) = (Session::new(), Session::new());
    for session in [&mut rohan, &mut s] {
        session.env.extend(env.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    }
    rohan.json(&["server", "start"]); // over ssh it would get none of that
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.json(&["machine", "add", "rohan"]);
    (rohan, s)
}

/// The error of a call that must fail.
fn refused(s: &Session, method: &str, params: Value) -> Value {
    let reply = s.connect().call(1, method, params.clone());
    assert!(reply["error"].is_object(), "{method} {params}: {reply}");
    reply["error"].clone()
}

fn file(s: &Session, name: &str, mode: u32) -> String {
    let path = s.root.join(name);
    std::fs::write(&path, "#!/no/such/interpreter\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    path.display().to_string()
}

#[test]
fn a_program_that_cannot_start_says_why_in_a_terminal_and_with_exec_here_and_there() {
    let (rohan, s) = with_rohan(&[]);
    for (on, home) in [(None, &s), (Some("rohan"), &rohan)] {
        let script = file(home, "script", 0o755);
        let plain = file(home, "plain", 0o644);
        let locked = home.root.join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let (locked, gone) = (locked.display().to_string(), home.root.join("gone").display().to_string());
        let circle = home.root.join("circle").display().to_string();
        std::os::unix::fs::symlink("circle", &circle).unwrap();
        let mut cases = vec![
            (circle.as_str(), "/", "unknown"),
            ("/no/such/program", "/", "no_program"),
            ("no-such-program-here", "/", "no_program"),
            (script.as_str(), "/", "no_program"),
            ("/etc/passwd/program", "/", "no_program"),
            ("true", gone.as_str(), "no_folder"),
            ("true", plain.as_str(), "no_folder"),
            ("/no/such/program", gone.as_str(), "no_folder"),
            (plain.as_str(), "/", "denied"),
        ];
        if unsafe { libc::geteuid() } != 0 {
            cases.push(("true", locked.as_str(), "denied")); // root may enter it
        }
        for (program, cwd, cause) in cases {
            for method in ["terminal.run", "machine.exec"] {
                let e = refused(&s, method, json!({"on": on, "argv": [program], "cwd": cwd}));
                // macOS 15 calls a circle of links "not found" in posix_spawn; elsewhere it is an error of its own.
                let not_found = program == circle && e["message"].as_str().unwrap().ends_with("(os error 2)");
                let cause = if not_found { "no_program" } else { cause };
                assert_eq!(
                    (e["data"]["kind"].as_str(), e["data"]["cause"].as_str()),
                    (Some("spawn_failed"), Some(cause)),
                    "{method} {program} in {cwd}, on {on:?}: {e}"
                );
                assert!(e["message"].as_str().unwrap().starts_with("cannot start"), "{e}");
                assert!(e["data"]["started"].is_null() && e["data"]["terminal"].is_null(), "it did not start: {e}");
            }
        }
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let printed = s.err(&["--json", "exec", "--on", "rohan", "no-such-program-here"]).1;
    assert_eq!(printed["error"]["cause"], "no_program", "the command shows it too: {printed}");
}

/// Stopped, so it can't answer, until dropped.
struct Paused(i32);

impl Paused {
    fn holder(s: &Session) -> Paused {
        let pid = s.json(&["server", "status"])["holder"]["pid"].as_i64().unwrap() as i32;
        unsafe { libc::kill(pid, libc::SIGSTOP) };
        Paused(pid)
    }
}

impl Drop for Paused {
    fn drop(&mut self) {
        unsafe { libc::kill(self.0, libc::SIGCONT) };
    }
}

#[test]
fn a_run_that_may_have_started_says_so_and_names_the_terminal_that_stays() {
    let (rohan, s) = with_rohan(&[("APC_SPAWN_MS", "200")]);
    for (on, home) in [(None, &s), (Some("rohan"), &rohan)] {
        // Whether it answers in time or not, this one starts the holder.
        home.connect().call(1, "terminal.run", json!({"argv": ["true"]}));
        let paused = Paused::holder(home);
        let e = refused(&s, "terminal.run", json!({"on": on, "argv": ["sleep", "100"], "keep": true}));
        assert_eq!(
            (e["data"]["kind"].as_str(), e["data"]["cause"].as_str(), e["data"]["started"].as_str()),
            (Some("spawn_failed"), Some("unknown"), Some("unknown")),
            "{e}"
        );
        let terminal = e["data"]["terminal"].as_str().unwrap_or_else(|| panic!("no address: {e}")).to_string();
        assert_eq!(terminal.rsplit_once('/').map(|(machine, _)| machine), on, "as the caller says it: {e}");
        let found = s.connect().call(1, "terminal.get", json!({"terminal": terminal}));
        assert_eq!(found["result"]["reason"], "spawn_pending", "{found}");

        // One that isn't kept is given up for good: core ends it, should it still start.
        let e = refused(&s, "terminal.run", json!({"on": on, "argv": ["sleep", "100"]}));
        assert_eq!((&e["data"]["cause"], &e["data"]["started"]), (&json!("unknown"), &json!("unknown")), "{e}");
        assert!(e["data"]["terminal"].is_null(), "nothing is left to look at: {e}");
        drop(paused);
        wait_until("it runs after all", || get(&s, &terminal)["pid"].is_number());
        assert_eq!(s.json(&["kill", &terminal])["state"], "finished");
    }
}

#[test]
fn a_run_from_another_machine_starts_at_home_there_whoever_asked() {
    let (rohan, s) = with_rohan(&[]);
    let started = |params: Value| {
        let reply = s.connect().call(1, "terminal.run", params);
        reply["result"]["cwd"].as_str().unwrap_or_else(|| panic!("{reply}")).to_string()
    };
    let home = rohan.root.display().to_string();
    assert_eq!(started(json!({"on": "rohan", "argv": ["true"]})), home, "an app names no caller");
    assert_eq!(started(json!({"on": "rohan", "argv": ["true"], "caller": "t1"})), home);
    assert_eq!(started(json!({"on": "rohan", "argv": ["true"], "cwd": "config"})), format!("{home}/config"));
    let here = std::env::current_dir().unwrap().display().to_string();
    assert_eq!(started(json!({"argv": ["true"]})), here, "here it is core's folder, as before");
    assert_eq!(started(json!({"argv": ["true"], "caller": "t1"})), here);
}
