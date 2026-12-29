//! What a program that starts needs: why it could not, and the folder it starts in.

use super::*;

#[test]
fn a_program_that_cannot_start_says_why_in_a_terminal_and_with_exec() {
    let s = Session::new();
    let root = s.root.display().to_string();
    let (gone, file) = (s.root.join("gone").display().to_string(), s.file("file.txt", "text"));
    let denied = s.root.join("denied.exe");
    std::fs::copy(std::env::var("COMSPEC").unwrap(), &denied).unwrap();
    let denied = denied.display().to_string();
    let deny = Command::new("icacls").args([&denied, "/deny", "*S-1-1-0:(X)"]).output().unwrap();
    assert!(deny.status.success(), "{deny:?}");
    // In a folder whose files can neither be listed nor looked at.
    let locked = s.root.join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::copy(std::env::var("COMSPEC").unwrap(), locked.join("hidden.exe")).unwrap();
    let hidden = locked.join("hidden.exe").display().to_string();
    let locked = locked.display().to_string();
    let lock = Command::new("icacls").args([&locked, "/deny", "*S-1-1-0:(OI)(CI)(R)"]).output().unwrap();
    assert!(lock.status.success(), "{lock:?}");
    for (program, cwd, cause) in [
        ("apc-no-such-program", &root, "no_program"),
        (r"C:\no\such\program.exe", &root, "no_program"),
        ("cmd.exe", &gone, "no_folder"),
        ("cmd.exe", &file, "no_folder"),
        ("apc-no-such-program", &gone, "no_folder"),
        (&denied, &root, "denied"),
        (&hidden, &root, "denied"),
    ] {
        for how in [&["run", "--bg"][..], &["exec"]] {
            let args = [&["--json"], how, &["--cwd", cwd, program, "/c", "exit"]].concat();
            let out = cmd(&s.name, &s.root).args(&args).output().unwrap();
            assert!(!out.status.success(), "{args:?}: {out:?}");
            let err: Value = serde_json::from_slice(&out.stderr).unwrap();
            let got = (err["error"]["kind"].as_str(), err["error"]["cause"].as_str());
            assert_eq!(got, (Some("spawn_failed"), Some(cause)), "{args:?}: {err}");
        }
    }
    // Without its extension, as a terminal takes it.
    let out = cmd(&s.name, &s.root).args(["--json", "run", "--bg", hidden.trim_end_matches(".exe"), "/c"]).output();
    let out = out.unwrap();
    let err: Value = serde_json::from_slice(&out.stderr).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    assert_eq!(err["error"]["cause"], "denied", "{err}");
    // So the session can remove it.
    let _ = Command::new("icacls").args([&locked, "/remove:d", "*S-1-1-0"]).output();
}

/// One call as another machine's core makes it, over `apc connect`. The core this starts runs in
/// `elsewhere`, not in the profile folder.
fn from_another_machine(s: &Session, method: &str, params: Value) -> Value {
    use apollo_core::wire;
    use std::io::{BufRead, Read, Write};
    let elsewhere = s.root.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let mut line = cmd(&s.name, &s.root)
        .current_dir(elsewhere)
        .env("HOME", r"C:\") // a Unix habit some shells bring along
        .arg("connect")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let (mut to, mut from) = (line.stdin.take().unwrap(), std::io::BufReader::new(line.stdout.take().unwrap()));
    let hello = json!({"framed": true, "core": {"id": "far-away", "name": "far"}});
    writeln!(to, "{}", json!({"jsonrpc": "2.0", "id": 0, "method": "hello", "params": hello})).unwrap();
    from.read_line(&mut String::new()).unwrap();
    let call = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    to.write_all(&wire::encode(0, wire::DATA, call.to_string().as_bytes())).unwrap();
    let reply = loop {
        let mut header = [0; wire::HEADER];
        from.read_exact(&mut header).unwrap();
        let mut payload = vec![0; wire::decode_header(&header).unwrap().2];
        from.read_exact(&mut payload).unwrap();
        let message: Value = serde_json::from_slice(&payload).unwrap_or_default();
        if message["id"] == 1 {
            break message;
        }
    };
    drop(to);
    let _ = line.wait();
    reply
}

#[test]
fn a_run_from_another_machine_starts_in_the_profile_folder() {
    let s = Session::new();
    // The program leaves a mark in the folder it is really in.
    let run = json!({"line": "echo x> run-was-here", "wait": true, "timeout": 20.0});
    let run = from_another_machine(&s, "terminal.run", run);
    assert_eq!(run["result"]["wait"]["exit_code"], 0, "{run}");
    assert_eq!(run["result"]["cwd"], s.root.display().to_string(), "{run}");
    let exec = from_another_machine(&s, "machine.exec", json!({"line": "echo x> exec-was-here"}));
    assert_eq!(exec["result"]["code"], 0, "{exec}");
    for mark in ["run-was-here", "exec-was-here"] {
        assert!(s.root.join(mark).is_file() && !s.root.join("elsewhere").join(mark).exists(), "{mark}");
    }
    let home = from_another_machine(&s, "file.list", json!({"path": "~"}));
    assert_eq!(home["result"]["path"], s.root.display().to_string(), "{home}");
    // `C:work` would be below whatever folder core has on C:.
    for (method, params) in [
        ("terminal.run", json!({"argv": ["cmd.exe"], "cwd": "C:work"})),
        ("machine.exec", json!({"argv": ["cmd.exe"], "cwd": "C:work"})),
        ("file.stat", json!({"path": "C:work"})),
    ] {
        let refused = from_another_machine(&s, method, params);
        assert_eq!(refused["error"]["data"]["kind"], "invalid_params", "{method}: {refused}");
    }
}
