//! Bells, notifications and clipboard writes of a terminal, told to clients that ask.

#![cfg(unix)] // The PTY programs here are Unix ones.

mod common;

use common::framed::Viewer;
use common::*;
use serde_json::{Value, json};

fn subscribe(s: &Session, params: Value) -> Conn {
    let mut conn = s.connect();
    let reply = conn.call(1, "events.subscribe", params);
    assert!(!reply.to_string().contains("effect"), "never in a snapshot: {reply}");
    conn
}

fn until_end(events: &mut Conn) -> Vec<Value> {
    until(events, "end")
}

/// The events of a terminal up to the notification that says `end`.
fn until(events: &mut Conn, end: &str) -> Vec<Value> {
    let mut heard = Vec::new();
    loop {
        let event = next_event(events, |m| m["method"] == "event" && m["params"]["type"] != "foreground");
        heard.push(event["params"].clone());
        if heard[heard.len() - 1]["data"]["body"] == end {
            return heard;
        }
    }
}

fn effects(events: &[Value]) -> Vec<Value> {
    events.iter().filter(|e| e["type"] == "effect").map(|e| e["data"].clone()).collect()
}

const END: &str = "printf '\\033]9;end\\007'";

/// A program that reads a file name, then makes one effect of every kind among other events.
fn noisy(s: &Session) -> String {
    let body = format!(
        "w go; r state=working; printf '\\007'; r state=done; printf '\\033]777;notify;Build;it works\\033\\\\'; \
         printf '\\033]2;ready\\007'; printf '\\033]52;c;aGVsbG8=\\007'; {END}; exec cat"
    );
    executable(s, &format!("#!/bin/sh\n{}\n", script(s, &body)))
}

fn all_kinds() -> Vec<Value> {
    vec![
        json!({"kind": "bell"}),
        json!({"kind": "notify", "title": "Build", "body": "it works"}),
        json!({"kind": "clipboard", "data": "aGVsbG8="}),
        json!({"kind": "notify", "body": "end"}),
    ]
}

#[test]
fn a_terminal_nobody_looks_at_tells_its_effects_once_and_in_order_to_who_asked() {
    let s = Session::new();
    let t = run(&s, &["sh", "-c", &noisy(&s)]);
    let other = run(&s, &["cat"]);
    let mut asked = [json!({"effects": true}), json!({"effects": true, "terminal": t})].map(|p| subscribe(&s, p));
    let mut others = [json!({}), json!({"effects": true, "terminal": other})].map(|p| subscribe(&s, p));
    // Documents alone bring no terminals, but effects were asked for.
    let mut docs = subscribe(&s, json!({"effects": true, "docs": ["app"]}));
    touch(&s, "go");
    let heard = asked.each_mut().map(until_end);
    let kinds: Vec<&str> = heard[0].iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(
        kinds,
        ["status", "effect", "status", "turn", "effect", "title", "names", "effect", "effect"],
        "{heard:?}"
    );
    assert_eq!(effects(&heard[0]), all_kinds());
    assert_eq!(heard[0][1]["terminal"], t.as_str());
    let seqs = |events: &[Value]| -> Vec<u64> { events.iter().map(|e| e["seq"].as_u64().unwrap()).collect() };
    assert_eq!(seqs(&heard[0]), seqs(&heard[1]), "the same to both");
    assert!(seqs(&heard[0]).windows(2).all(|w| w[0] < w[1]));
    let only: Vec<Value> = heard[0].iter().filter(|e| e["type"] == "effect").cloned().collect();
    assert_eq!(until_end(&mut docs), only);

    s.json(&["label", &t, "a=1"]);
    s.json(&["label", &other, "a=1"]);
    for conn in &mut others {
        loop {
            let event = next_event(conn, |m| m["method"] == "event");
            assert_ne!(event["params"]["type"], "effect", "{event}");
            if event["params"]["type"] == "labels" {
                break;
            }
        }
    }
}

#[test]
fn a_viewer_gets_the_same_bytes_whether_or_not_somebody_asked_for_effects() {
    let s = Session::new();
    let t = run(&s, &["sh", "-c", &noisy(&s)]);
    let mut v = Viewer::attach(&s, &t, 80, 24, json!({}));
    let mut events = subscribe(&s, json!({"effects": true}));
    touch(&s, "go");
    until_end(&mut events);
    v.until("the end", |v| v.raw.ends_with(b"\x1b]9;end\x07"));
    let raw = String::from_utf8_lossy(&v.raw).into_owned();
    for part in ["\x07", "\x1b]777;notify;Build;it works\x1b\\", "\x1b]52;c;aGVsbG8=\x07"] {
        assert!(raw.contains(part), "{raw:?}");
    }
}

#[test]
fn effects_are_never_told_again_after_a_restart_a_crash_or_a_gap() {
    let s = Session::new();
    // Rings before each line it reads, then says it.
    let body = "while read -r line; do printf '\\007\\033]9;%s\\007' \"$line\"; done";
    let t = run(&s, &["sh", "-c", &format!("stty -echo; {body}")]);
    let say = |s: &Session, line: &str| {
        let data = apollo_core::put::encode(format!("{line}\n").as_bytes());
        let reply = s.connect().call(1, "terminal.write", json!({"terminal": t, "data": data}));
        assert!(reply["result"].is_object(), "{reply}");
    };
    let new = |line: &str| vec![json!({"kind": "bell"}), json!({"kind": "notify", "body": line})];
    let mut events = subscribe(&s, json!({"effects": true}));
    say(&s, "old");
    next_event(&mut events, |m| m["params"]["data"]["body"] == "old");
    drop(events);

    s.json(&["server", "restart"]);
    let mut events = subscribe(&s, json!({"effects": true}));
    say(&s, "restarted");
    assert_eq!(effects(&until(&mut events, "restarted")), new("restarted"), "after a planned restart");

    let core = s.json(&["server", "status"])["pid"].as_i64().unwrap();
    unsafe { libc::kill(core as i32, libc::SIGKILL) };
    wait_until("it is dead", || !pid_alive(core));
    s.json(&["server", "start"]); // it reads again what the holder kept
    let mut events = subscribe(&s, json!({"effects": true}));
    say(&s, "recovered");
    assert_eq!(effects(&until(&mut events, "recovered")), new("recovered"), "after a crash");

    // It reads nothing until its queue is full, with an effect in it.
    let mut slow = subscribe(&s, json!({"effects": true, "topics": ["n"]}));
    let mut quick = subscribe(&s, json!({"effects": true}));
    let mut c = s.connect();
    let data = "x".repeat(4096);
    let flood = |c: &mut Conn| {
        for _ in 0..apollo_core::events::PLAIN_QUEUE {
            c.call(1, "events.emit", json!({"topic": "n", "data": data}));
        }
    };
    flood(&mut c);
    say(&s, "old");
    next_event(&mut quick, |m| m["params"]["data"]["body"] == "old");
    flood(&mut c);
    next_event(&mut slow, |m| m["method"] == "missed");
    say(&s, "end");
    assert_eq!(effects(&until_end(&mut slow)), new("end"), "after a gap");
}

#[test]
fn effects_come_from_another_machine_while_somebody_here_asks() {
    let rohan = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.json(&["machine", "add", "rohan"]);
    // A clipboard of 1 MiB, the most there is, goes through whole.
    let big = "head -c 1048575 /dev/zero | base64 | tr -d '\\n'";
    let body = format!("w go; printf '\\033]52;c;'; {big}; printf '\\007'; exec {}", noisy(&rohan));
    let t = run(&s, &["--on", "rohan", "sh", "-c", &script(&rohan, &body)]);
    let mut without = subscribe(&s, json!({}));
    let mut events = subscribe(&s, json!({"effects": true, "terminal": t}));
    // The one there hears what this core asked for, before anything else happens.
    s.json(&["get", &t]);
    touch(&rohan, "go");
    let heard = until_end(&mut events);
    let mut told = effects(&heard);
    let clipboard = told.remove(0);
    assert_eq!(clipboard["kind"], "clipboard");
    assert_eq!(clipboard["data"].as_str().map(str::len), Some(1_398_100));
    assert_eq!(told, all_kinds());
    assert!(heard.iter().all(|e| e["terminal"] == t.as_str()));
    s.json(&["label", &t, "a=1"]);
    loop {
        let event = next_event(&mut without, |m| m["method"] == "event");
        assert_ne!(event["params"]["type"], "effect", "it didn't ask");
        if event["params"]["type"] == "labels" {
            break;
        }
    }
}
