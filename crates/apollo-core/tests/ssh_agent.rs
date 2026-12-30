#![cfg(unix)] // Windows' agent is a named pipe and isn't forwarded this way.

mod common;

use apollo_core::wire;
use common::framed::Framed;
use common::*;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::Duration;

/// A fake agent: says its name to each connection, then serves nobody else until that one is
/// closed. So a connection core keeps open would block it.
fn agent(s: &Session, name: &'static str) -> PathBuf {
    let path = s.root.join(name);
    let listener = UnixListener::bind(&path).unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = writeln!(stream, "{name}");
            let _ = stream.read_to_end(&mut Vec::new());
        }
    });
    path
}

/// The path programs get: a link beside core's socket.
fn stable(s: &Session) -> PathBuf {
    s.root.join("run/apollo-core/test.sock.ssh-agent")
}

fn leads_somewhere(s: &Session) -> bool {
    stable(s).symlink_metadata().is_ok()
}

fn register(conn: &mut Conn, path: &Path) -> Value {
    conn.call(1, "ssh_agent.register", json!({"path": path}))
}

/// Starts a program that keeps asking the agent at its own `$SSH_AUTH_SOCK` for its name.
fn asks(s: &Session) {
    let ask = r#"
import os, socket, sys, time
while True:
    try:
        agent = socket.socket(socket.AF_UNIX)
        agent.connect(os.environ["SSH_AUTH_SOCK"])
        said = agent.makefile().readline().strip()
    except OSError:
        said = "nothing"
    agent.close()
    open(sys.argv[1] + ".new", "w").write(said)
    os.rename(sys.argv[1] + ".new", sys.argv[1])
    time.sleep(0.05)
"#;
    run(s, &["python3", "-c", ask, s.root.join("said").to_str().unwrap()]);
}

#[track_caller]
fn reaches(s: &Session, name: &str) {
    let said = || std::fs::read_to_string(s.root.join("said")).unwrap_or_default();
    let start = std::time::Instant::now();
    while said() != name {
        assert!(start.elapsed().as_secs() < 10, "it reaches {:?}, not {name:?}", said());
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// `$SSH_AUTH_SOCK` of a program started now.
fn given(s: &Session) -> String {
    let out = s.apc(&["exec", "printenv SSH_AUTH_SOCK"]);
    String::from_utf8(out.stdout).unwrap().trim().into()
}

#[test]
fn a_program_reaches_the_newest_agent_then_the_next_then_cores_own() {
    for (has_own, over_ssh, last) in [(true, false, "own"), (true, true, "nothing"), (false, false, "nothing")] {
        let mut s = Session::new();
        let own = agent(&s, "own");
        if has_own {
            s.env.push(("SSH_AUTH_SOCK".into(), own.display().to_string()));
        }
        if over_ssh {
            s.env.push(("SSH_CONNECTION".into(), "test".into())); // so the agent is a forwarded one
        }
        s.json(&["server", "start"]);
        let before = if has_own { own } else { s.root.join("no-agent") };
        assert_eq!(given(&s), before.display().to_string(), "nothing changes before an agent is registered");
        assert!(!leads_somewhere(&s));

        let mut first = s.connect();
        let reply = register(&mut first, &agent(&s, "one"));
        assert_eq!(reply["result"], json!({"path": stable(&s), "used": true}), "{reply}");
        assert_eq!(given(&s), stable(&s).display().to_string());
        asks(&s);
        reaches(&s, "one");

        let mut second = Framed::open(&s);
        let two = agent(&s, "two");
        assert_eq!(second.call("ssh_agent.register", json!({"path": two}))["result"]["used"], true);
        reaches(&s, "two");
        drop(second);
        reaches(&s, "one");
        drop(first);
        reaches(&s, last);
        assert_eq!(leads_somewhere(&s), last == "own");
    }
}

#[test]
fn an_agent_that_stopped_answering_is_passed_over() {
    let s = Session::new();
    s.json(&["server", "start"]);
    let (mut first, mut second, mut third) = (s.connect(), s.connect(), s.connect());
    register(&mut first, &agent(&s, "one"));
    let two = agent(&s, "two");
    register(&mut second, &two);
    asks(&s);
    reaches(&s, "two");

    std::fs::remove_file(two).unwrap();
    given(&s); // looked at again when a program starts
    reaches(&s, "one");

    let dead = s.root.join("dead");
    let listener = UnixListener::bind(&dead).unwrap();
    assert_eq!(register(&mut third, &dead)["result"]["used"], true);
    drop(listener); // and leaves its socket
    given(&s);
    reaches(&s, "one");
    assert_eq!(register(&mut third, &dead)["result"]["used"], false);
    reaches(&s, "one");
}

/// Like sshd's socket for an agent: while the far end is `gone`, it hangs up on whoever connects.
fn forwarded(s: &Session, name: &'static str, gone: &'static AtomicBool) -> PathBuf {
    let path = s.root.join(name);
    let listener = UnixListener::bind(&path).unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            if !gone.load(SeqCst) {
                let _ = writeln!(stream, "{name}");
                let _ = stream.read_to_end(&mut Vec::new());
            }
        }
    });
    path
}

fn leads_to(s: &Session, agent: &Path) -> bool {
    stable(s).read_link().ok() == agent.canonicalize().ok()
}

#[test]
fn an_agent_that_hangs_up_is_passed_over_until_it_is_back() {
    static GONE: AtomicBool = AtomicBool::new(false);
    let s = Session::new();
    s.json(&["server", "start"]);
    let (mut first, mut second) = (s.connect(), s.connect());
    let (one, two) = (agent(&s, "one"), forwarded(&s, "two", &GONE));
    register(&mut first, &one);
    register(&mut second, &two);
    asks(&s);
    reaches(&s, "two");

    GONE.store(true, SeqCst); // its line is still up
    given(&s);
    reaches(&s, "one");
    given(&s);
    assert!(leads_to(&s, &one), "a program that starts doesn't bring it back");
    assert_eq!(register(&mut second, &two)["result"]["path"], json!(stable(&s)));
    wait_until("the one that is there, also after a new registration", || leads_to(&s, &one));

    GONE.store(false, SeqCst);
    given(&s);
    reaches(&s, "two");
}

#[test]
fn the_only_agent_can_come_back() {
    static GONE: AtomicBool = AtomicBool::new(false);
    let s = Session::new();
    s.json(&["server", "start"]);
    let mut conn = s.connect();
    register(&mut conn, &forwarded(&s, "only", &GONE));
    asks(&s);
    reaches(&s, "only");
    GONE.store(true, SeqCst);
    reaches(&s, "");
    assert_eq!(given(&s), stable(&s).display().to_string());
    std::thread::sleep(Duration::from_millis(1500)); // core has looked since
    GONE.store(false, SeqCst);
    reaches(&s, "only");
}

#[test]
fn an_agent_that_is_slow_or_busy_is_kept() {
    let s = Session::new();
    s.json(&["server", "start"]);
    let (mut first, mut second, mut third) = (s.connect(), s.connect(), s.connect());
    register(&mut first, &agent(&s, "one"));
    let (slow, busy) = (s.root.join("slow"), s.root.join("busy"));
    let listener = UnixListener::bind(&slow).unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(2));
                let _ = writeln!(stream, "slow");
            });
        }
    });
    let _takes_nobody = UnixListener::bind(&busy).unwrap();
    for (conn, agent) in [(&mut second, &slow), (&mut third, &busy)] {
        assert_eq!(register(conn, agent)["result"]["used"], true);
        given(&s);
        std::thread::sleep(Duration::from_millis(1500)); // longer than core waits for an end
        assert!(leads_to(&s, agent), "{agent:?}");
    }
    drop(third);
    asks(&s);
    reaches(&s, "slow");
}

#[test]
fn a_program_reaches_an_agent_registered_after_a_restart() {
    let s = Session::new();
    s.json(&["server", "start"]);
    let mut before = s.connect();
    register(&mut before, &agent(&s, "one"));
    asks(&s);
    reaches(&s, "one");

    s.json(&["server", "restart"]);
    reaches(&s, "nothing");
    let mut after = s.connect();
    register(&mut after, &agent(&s, "two"));
    reaches(&s, "two");

    // Killed, a core can't tidy up: the next one does, though that agent still answers.
    let pid = s.json(&["server", "status"])["pid"].as_i64().unwrap();
    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    wait_until("the core's end", || !pid_alive(pid));
    s.json(&["server", "status"]);
    assert_eq!(given(&s), s.root.join("no-agent").display().to_string());
    reaches(&s, "nothing");
    let mut last = s.connect();
    register(&mut last, &agent(&s, "three"));
    reaches(&s, "three");
    s.json(&["server", "stop"]);
    wait_until("nothing left behind", || !leads_somewhere(&s));
}

#[test]
fn a_run_gets_the_agent_unless_it_names_its_own() {
    let s = Session::new();
    s.json(&["server", "start"]);
    let mut conn = s.connect();
    register(&mut conn, &agent(&s, "one"));
    let shared = stable(&s).display().to_string();
    for (env, agent) in [(json!({}), shared.as_str()), (json!({"SSH_AUTH_SOCK": "/mine"}), "/mine")] {
        let argv = ["sh", "-c", "[ \"$SSH_AUTH_SOCK\" = \"$1\" ] && echo as expected", "sh", agent];
        let started = conn.call(2, "terminal.run", json!({"argv": argv, "env": env}));
        let t = started["result"]["address"].as_str().unwrap();
        wait_until(agent, || text(&s, t).contains("as expected"));
    }
}

#[test]
fn only_a_local_client_can_register_and_only_a_socket_in_a_private_folder() {
    let s = Session::new();
    s.json(&["server", "start"]);
    let one = agent(&s, "one");
    let file = s.root.join("file");
    std::fs::write(&file, "").unwrap();
    let mut conn = s.connect();
    let kind = |reply: Value| reply["error"]["data"]["kind"].as_str().unwrap_or("accepted").to_string();
    for bad in [&file, Path::new("one"), &s.root.join("missing"), &stable(&s)] {
        assert_eq!(kind(register(&mut conn, bad)), "invalid_params", "{bad:?}");
    }
    assert!(!leads_somewhere(&s));
    register(&mut conn, &one);
    assert_eq!(kind(register(&mut conn, &stable(&s))), "invalid_params", "nor while it leads to an agent");

    // Another core, once it said who it is.
    let mut peer = s.connect();
    let core = json!({"id": "f".repeat(32), "name": "peer"});
    assert_eq!(peer.call(1, "hello", json!({"framed": true, "core": core}))["result"]["framed"], true);
    let call = json!({"jsonrpc": "2.0", "id": 2, "method": "ssh_agent.register", "params": {"path": one}});
    peer.writer.write_all(&wire::encode(0, wire::DATA, call.to_string().as_bytes())).unwrap();
    let mut header = [0; wire::HEADER];
    let reply = loop {
        peer.reader.read_exact(&mut header).unwrap();
        let mut payload = vec![0; wire::decode_header(&header).unwrap().2];
        peer.reader.read_exact(&mut payload).unwrap();
        let message: Value = serde_json::from_slice(&payload).unwrap_or_default();
        if message["id"] == 2 && message.get("method").is_none() {
            break message;
        }
    };
    assert_eq!(kind(reply), "denied");

    let folder = stable(&s).parent().unwrap().to_path_buf();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(kind(register(&mut conn, &one)), "unavailable");
    assert!(stable(&s).is_symlink());
    assert_ne!(given(&s), stable(&s).display().to_string(), "others could have put that there");
}

/// `apc connect` with `env`, once it answered a plain `hello`.
fn connect(s: &Session, env: &[(&str, &Path)]) -> (Child, BufReader<std::process::ChildStdout>) {
    let mut cmd = s.cmd();
    cmd.arg("connect").envs(env.iter().copied()).stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let hello = ask(&mut child, &mut out, json!({"jsonrpc": "2.0", "id": 7, "method": "hello"}));
    assert_eq!((&hello["id"], &hello["result"]["generation"]), (&json!(7), &json!(2)), "{hello}");
    (child, out)
}

fn ask(child: &mut Child, out: &mut impl BufRead, request: Value) -> Value {
    writeln!(child.stdin.as_mut().unwrap(), "{request}").unwrap();
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

#[test]
fn connect_registers_the_agent_of_an_ssh_login_while_it_runs() {
    let s = Session::new();
    s.json(&["server", "start"]);
    let one = agent(&s, "one");

    let (mut here, _out) = connect(&s, &[("SSH_AUTH_SOCK", &one)]);
    assert!(!leads_somewhere(&s), "not in an SSH login");
    here.kill().unwrap();
    here.wait().unwrap();

    let (mut login, mut out) = connect(&s, &[("SSH_AUTH_SOCK", &one), ("SSH_CONNECTION", Path::new("test"))]);
    assert!(leads_somewhere(&s));
    asks(&s);
    reaches(&s, "one");
    // The connection is still as good as new to what needs a fresh one.
    let check = json!({"jsonrpc": "2.0", "id": 8, "method": "stream.check", "params": {"on": "nowhere"}});
    let check = ask(&mut login, &mut out, check);
    assert_eq!(check["error"]["message"], "streams require an Apollo Network machine", "{check}");
    login.kill().unwrap();
    login.wait().unwrap();
    reaches(&s, "nothing");
}

#[test]
fn a_machine_line_brings_its_agent_and_takes_it_along() {
    let (there, mut s) = (Session::new(), Session::new());
    let (_, ssh) = fake_ssh(&s, &[("rohan", &there)]);
    // The login sshd makes when the person's SSH config forwards the agent.
    let login = format!("exec env -i SSH_CONNECTION=test SSH_AUTH_SOCK={} HOME=", agent(&there, "forwarded").display());
    let script = std::fs::read_to_string(&ssh).unwrap().replace("exec env -i HOME=", &login);
    std::fs::write(&ssh, script).unwrap();
    s.env.push(("APC_SSH".into(), ssh));
    s.json(&["machine", "add", "rohan"]); // also starts the core there, from that login
    wait_until("the line", || s.json(&["machine", "ls"])["machines"][0]["state"] == "connected");
    let out = s.apc(&["exec", "--on", "rohan", "printenv SSH_AUTH_SOCK"]);
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), stable(&there).display().to_string());
    asks(&there);
    reaches(&there, "forwarded");

    s.json(&["machine", "rm", "rohan"]);
    reaches(&there, "nothing");
}
