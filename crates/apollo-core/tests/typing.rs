//! What a person types while a core restarts arrives whole and once, for a client that keeps it until
//! core confirms it.
#![cfg(unix)]

mod common;

use apollo_core::wire;
use common::*;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
struct Seen {
    confirmed: usize,
    reattached: bool,
    ended: bool,
    channel: Option<u32>,
}

/// A client over `apc connect`, as the Apollo app and TUI are.
struct Client {
    process: Child,
    seen: Arc<Mutex<Seen>>,
    /// Sent, not confirmed.
    kept: VecDeque<u8>,
}

impl Client {
    fn attach(s: &Session, terminal: &str) -> Client {
        let mut cmd: Command = s.cmd();
        let mut process = cmd.arg("connect").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let mut from = BufReader::new(process.stdout.take().unwrap());
        let to = process.stdin.as_mut().unwrap();
        writeln!(to, r#"{{"jsonrpc":"2.0","id":0,"method":"hello","params":{{"framed":true}}}}"#).unwrap();
        from.read_line(&mut String::new()).unwrap();
        let params = json!({"terminal": terminal, "cols": 80, "rows": 24, "confirm_input": true});
        let call = json!({"jsonrpc": "2.0", "id": 1, "method": "terminal.attach", "params": params}).to_string();
        to.write_all(&wire::encode(0, wire::DATA, call.as_bytes())).unwrap();
        let seen = Arc::new(Mutex::new(Seen::default()));
        let shared = seen.clone();
        std::thread::spawn(move || {
            let mut header = [0; wire::HEADER];
            while from.read_exact(&mut header).is_ok() {
                let (channel, kind, len) = wire::decode_header(&header).unwrap();
                let mut payload = vec![0; len];
                if from.read_exact(&mut payload).is_err() {
                    break;
                }
                let mut seen = shared.lock().unwrap();
                match (channel, kind) {
                    (0, wire::DATA) => {
                        let reply: Value = serde_json::from_slice(&payload).unwrap();
                        if reply["id"] == 1 {
                            assert_eq!(reply["result"]["confirms_input"], true, "{reply}");
                            seen.channel = Some(reply["result"]["channel"].as_u64().unwrap() as u32);
                        }
                    }
                    (_, wire::CREDIT) => seen.confirmed += u32::from_le_bytes(payload.try_into().unwrap()) as usize,
                    (_, wire::REATTACHED) => seen.reattached = true,
                    _ => {}
                }
            }
            shared.lock().unwrap().ended = true;
        });
        let client = Client { process, seen, kept: VecDeque::new() };
        wait_until("the attach", || client.seen.lock().unwrap().channel.is_some());
        client
    }

    fn write(&mut self, kind: u8, bytes: &[u8]) {
        let channel = self.seen.lock().unwrap().channel.unwrap();
        let to = self.process.stdin.as_mut().unwrap();
        let _ = to.write_all(&wire::encode(channel, kind, bytes)).and_then(|()| to.flush());
    }

    /// Drops what is confirmed. Then whatever the client must do after a gap; how many gaps there were.
    fn settle(&mut self, s: &Session, terminal: &str) -> usize {
        let (confirmed, reattached, ended) = {
            let mut seen = self.seen.lock().unwrap();
            (std::mem::take(&mut seen.confirmed), std::mem::take(&mut seen.reattached), seen.ended)
        };
        self.kept.drain(..confirmed);
        if ended {
            let _ = self.process.wait();
            let kept = std::mem::take(&mut self.kept);
            *self = Client { kept, ..Client::attach(s, terminal) };
        } else if reattached {
            self.write(wire::REATTACHED, b"");
        } else {
            return 0;
        }
        let kept: Vec<u8> = self.kept.iter().copied().collect();
        if !kept.is_empty() {
            self.write(wire::DATA, &kept);
        }
        1
    }
}

/// Types numbered keys into `terminal`, whose program writes them to a file on `there`, while
/// `restart` runs three times. All of them arrive, once and in order.
fn typed_across(s: &Session, terminal: &str, there: &Session, restart: impl Fn() + Sync) {
    let keys: Vec<u8> = (0..500).flat_map(|n| format!("{n:03}.").into_bytes()).collect();
    let got = || std::fs::read(there.root.join("got")).unwrap_or_default();
    let mut client = Client::attach(s, terminal);
    let mut gaps = 0;
    std::thread::scope(|scope| {
        let restarts = scope.spawn(|| {
            for _ in 0..3 {
                std::thread::sleep(Duration::from_millis(300));
                restart();
            }
        });
        for key in keys.chunks(1) {
            gaps += client.settle(s, terminal);
            client.kept.extend(key);
            client.write(wire::DATA, key);
            std::thread::sleep(Duration::from_millis(1));
        }
        restarts.join().unwrap();
    });
    wait_until("every key confirmed", || {
        gaps += client.settle(s, terminal);
        client.kept.is_empty()
    });
    wait_until("every key", || got().len() >= keys.len());
    assert!(gaps >= 3, "each restart was noticed: {gaps}");
    assert_eq!(String::from_utf8_lossy(&got()), String::from_utf8_lossy(&keys));
    drop(client.process.stdin.take());
    let _ = client.process.wait();
}

fn catcher(there: &Session) -> String {
    format!("stty raw -echo; echo ready; exec cat > {}", there.root.join("got").display())
}

#[test]
fn nothing_typed_is_lost_or_doubled_when_core_restarts() {
    let s = Session::new();
    let t = run(&s, &["--keep", "sh", "-c", &catcher(&s)]);
    wait_until("the program", || text(&s, &t).contains("ready"));
    typed_across(&s, &t, &s, || drop(s.json(&["server", "restart"])));
}

#[test]
fn nothing_typed_is_lost_or_doubled_when_either_core_of_two_restarts() {
    let rohan = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.env.push(("APC_RECONNECT_MS".into(), "50".into()));
    s.json(&["machine", "add", "rohan"]);
    let t = run(&s, &["--keep", "--on", "rohan", "sh", "-c", &catcher(&rohan)]);
    wait_until("the program", || text(&s, &t).contains("ready"));
    typed_across(&s, &t, &rohan, || drop(rohan.json(&["server", "restart"])));

    std::fs::write(rohan.root.join("got"), "").unwrap();
    let t = run(&s, &["--keep", "--on", "rohan", "sh", "-c", &catcher(&rohan)]);
    wait_until("the program", || text(&s, &t).contains("ready"));
    typed_across(&s, &t, &rohan, || drop(s.json(&["server", "restart"])));
}
