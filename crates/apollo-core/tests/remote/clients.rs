//! `apc connect --on`: a client here of the core on another machine.

use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};

struct Client {
    child: Child,
    to: ChildStdin,
    from: BufReader<ChildStdout>,
}

impl Client {
    fn of(s: &Session, on: &str) -> Client {
        let mut cmd = s.cmd();
        cmd.args(["connect", "--on", on]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let (to, from) = (child.stdin.take().unwrap(), BufReader::new(child.stdout.take().unwrap()));
        Client { child, to, from }
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        writeln!(self.to, "{}", json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})).unwrap();
        let mut line = String::new();
        self.from.read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert!(reply["error"].is_null(), "{reply}");
        reply["result"].clone()
    }

    fn ended(&mut self) -> bool {
        let mut status = None;
        wait_until("the client's end", || {
            status = self.child.try_wait().unwrap();
            status.is_some()
        });
        status.unwrap().success()
    }
}

#[test]
fn a_client_of_another_machines_core_can_do_what_one_there_can() {
    let (rohan, s) = with_rohan();
    let id = rohan.json(&["server", "status"])["core"]["id"].as_str().unwrap().to_string();
    for on in ["rohan", id.as_str()] {
        let mut client = Client::of(&s, on);
        assert_eq!(client.call("hello", json!({}))["core"]["id"], *id);
        let run = json!({"argv": ["cat"], "name": format!("made-{}", on.len())});
        let t = client.call("terminal.run", run)["address"].clone();
        assert_eq!(rohan.json(&["get", t.as_str().unwrap()])["state"], "live", "an address as it is there");
        let doc = client.call(
            "doc.set",
            json!({"name": format!("lease-{}", on.len()), "version": 0, "value": 1, "ephemeral": true, "emit": [{"topic": "changed"}]}),
        );
        assert!(doc["version"].is_u64(), "{doc}");
        let Client { mut child, to, .. } = client;
        drop(to);
        assert!(child.wait().unwrap().success());
    }
    assert_eq!(s.err(&["connect", "--on", "nobody"]).1["error"]["kind"], "machine_unknown");
    s.json(&["machine", "disconnect", "rohan"]);
    assert_eq!(s.err(&["connect", "--on", "rohan"]).1["error"]["kind"], "unavailable");
}

#[test]
fn a_client_asks_nothing_of_another_core_than_the_one_that_was_added() {
    let (rohan, vps) = (Session::new(), Session::new());
    let mut s = Session::new();
    let (_, ssh) = fake_ssh(&s, &[("rohan", &rohan), ("vps", &vps)]);
    let leads = s.root.join("leads");
    // As ssh it gets the target too, as a command only the line.
    let command =
        executable(&s, &format!("#!/bin/sh\n[ $# = 2 ] && shift\nexec {ssh} \"$(cat {})\" \"$@\"\n", leads.display()));
    s.env.push(("APC_SSH".into(), command.clone()));
    for add in [vec!["box"], vec!["--via", &command, "--name", "box"]] {
        std::fs::write(&leads, "rohan").unwrap();
        s.json(&[&["machine", "add"], add.as_slice()].concat());
        std::fs::write(&leads, "vps").unwrap();
        for hello in [true, false] {
            let line = |id: u32, method: &str, params: Value| {
                format!("{}\n", json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            };
            let hello = if hello { line(1, "hello", json!({})) } else { String::new() };
            let asked = hello + &line(2, "terminal.run", json!({"argv": ["sleep", "100"]}));
            let out = s.apc_input(&["connect", "--on", "box"], asked.as_bytes());
            assert!(!out.status.success() && out.stdout.is_empty(), "{out:?}");
            let error: Value = serde_json::from_slice(&out.stderr).unwrap();
            assert_eq!(error["error"]["kind"], "unreachable", "{error}");
            assert!(error["error"]["message"].as_str().unwrap().contains("another core"), "{error}");
        }
        assert_eq!(vps.json(&["ls"])["terminals"], json!([]), "nothing reached it");
        s.json(&["machine", "rm", "box"]);
    }
}

#[test]
fn a_clients_own_hello_gets_the_first_answer_behind_a_banner_and_on_windows() {
    let rohan = Session::new();
    let mut s = Session::new();
    let (_, ssh) = fake_ssh(&s, &[("rohan", &rohan)]);
    // A Windows shell can't run the usual line, and a core of v0.0.1 doesn't say what it runs on.
    let windows = format!(
        "case \"$1\" in windows) case \"$2\" in sh\\ *) exit 0;; esac; exec {ssh} rohan '{} connect';; esac",
        rohan.bin.display()
    );
    s.env.push(("APC_SSH".into(), executable(&s, &format!("#!/bin/sh\n{windows}\nexec {ssh} \"$@\"\n"))));
    for on in ["noisy-rohan", "windows"] {
        s.json(&["machine", "add", on]);
        let mut client = Client::of(&s, on);
        // All at once: what follows the hello is the core's, byte for byte.
        let hello = json!({"jsonrpc": "2.0", "id": "mine", "method": "hello", "params": {"framed": true}});
        let list = json!({"jsonrpc": "2.0", "id": 2, "method": "terminal.list", "params": {}}).to_string();
        let sent = [format!("{hello}\n").into_bytes(), wire::encode(0, wire::DATA, list.as_bytes())].concat();
        client.to.write_all(&sent).unwrap();
        let mut line = String::new();
        client.from.read_line(&mut line).unwrap();
        let answer: Value = serde_json::from_str(&line).unwrap();
        assert_eq!((&answer["id"], &answer["result"]["framed"]), (&json!("mine"), &json!(true)), "{answer}");
        let mut header = [0; wire::HEADER];
        client.from.read_exact(&mut header).unwrap();
        let mut reply = vec![0; wire::decode_header(&header).unwrap().2];
        client.from.read_exact(&mut reply).unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&reply).unwrap()["id"], 2);
        drop(client.to);
        assert!(client.child.wait().unwrap().success());
        s.json(&["machine", "rm", on]);
    }
}

#[test]
fn a_client_of_another_core_and_its_line_end_together() {
    let rohan = Session::new();
    let mut s = Session::new();
    let (ssh, line_pid) = recording_ssh(&s, &rohan);
    s.env.push(("APC_SSH".into(), ssh));
    s.json(&["machine", "add", "rohan"]);
    wait_until("its line", || machine_state(&s) == "connected");
    for end in ["line", "input", "client"] {
        std::fs::remove_file(&line_pid).unwrap();
        let mut client = Client::of(&s, "rohan");
        client.call("hello", json!({}));
        let line = std::fs::read_to_string(&line_pid).unwrap().trim().parse().unwrap();
        match end {
            "line" => {
                unsafe { libc::kill(line as i32, libc::SIGKILL) };
                assert!(!client.ended());
            }
            "input" => {
                let Client { mut child, to, .. } = client;
                drop(to);
                assert!(child.wait().unwrap().success());
            }
            _ => {
                client.child.kill().unwrap();
                client.child.wait().unwrap();
            }
        }
        wait_until("the line's end", || !pid_alive(line));
    }
}
