#![cfg(unix)]

mod common;

use apollo_core::wire;
use common::*;
use serde_json::{Value, json};
use std::io::{Read, Write};

/// What `doc.get` or `doc.set` answered, without the clock of the core, which is right.
fn plain(mut reply: Value) -> Value {
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_millis() as i64;
    let said = reply["result"].as_object_mut().unwrap().remove("now_ms").unwrap().as_i64().unwrap();
    assert!((now - said).abs() < 60_000, "{said} at {now}");
    reply["result"].take()
}

#[test]
fn a_subscription_can_ask_for_documents_by_name() {
    let s = Session::new();
    let live = run(&s, &["sleep", "100"]);
    let mut c = s.connect();
    // One subscriber names a document, the other asks for everything.
    let mut named = s.connect();
    let snapshot = named.call(1, "events.subscribe", json!({"docs": ["app"]}));
    assert_eq!(snapshot["result"]["terminals"], json!([]));
    let mut all = s.connect();
    let snapshot = all.call(1, "events.subscribe", json!({}));
    assert_eq!(snapshot["result"]["terminals"][0]["address"], live);
    c.call(2, "doc.set", json!({"name": "other", "value": 1, "version": 0}));
    c.call(3, "doc.set", json!({"name": "app", "value": 2, "version": 0}));
    // The named subscriber skipped `other`: its first document event is `app`.
    let named_event = next_event(&mut named, |m| m["params"]["type"] == "doc");
    assert_eq!(named_event["params"]["data"]["name"], "app");
    // The unfiltered one hears both, in order.
    let first = next_event(&mut all, |m| m["params"]["type"] == "doc");
    let second = next_event(&mut all, |m| m["params"]["type"] == "doc");
    assert_eq!(first["params"]["data"]["name"], "other");
    assert_eq!(second["params"]["data"]["name"], "app");
}

#[test]
fn documents_are_versioned_persisted_and_evented() {
    let s = Session::new();
    s.json(&["server", "status"]);
    let mut c = s.connect();
    assert_eq!(plain(c.call(1, "doc.get", json!({"name": "app"}))), json!({"value": null, "version": 0}));
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({}));
    let value = json!({"terminal": "t1", "nested": [1, true, null]});
    assert_eq!(
        plain(c.call(2, "doc.set", json!({"name": "app", "value": value, "version": 0}))),
        json!({"version": 1})
    );
    let event = next_event(&mut events, |m| m["params"]["type"] == "doc");
    assert_eq!(event["params"]["data"], json!({"name": "app", "version": 1}));
    assert!(event["params"].get("terminal").is_none());
    let stale = c.call(3, "doc.set", json!({"name": "app", "value": "stale", "version": 0}));
    assert_eq!(stale["error"]["data"]["kind"], "conflict");
    assert!(stale["error"]["message"].as_str().unwrap().contains('1'));
    s.apc(&["server", "restart"]);
    s.json(&["server", "status"]);
    let mut c = s.connect();
    assert_eq!(plain(c.call(4, "doc.get", json!({"name": "app"}))), json!({"value": value, "version": 1}));
    assert_eq!(plain(c.call(5, "doc.set", json!({"name": "app", "value": null, "version": 1}))), json!({"version": 2}));
    assert_eq!(plain(c.call(6, "doc.get", json!({"name": "app"}))), json!({"value": null, "version": 2}));
    s.apc(&["server", "stop"]);
    s.json(&["server", "status"]);
    assert_eq!(s.connect().call(7, "doc.get", json!({"name": "app"}))["result"]["version"], 2);
}

fn state(s: &Session) -> std::path::PathBuf {
    s.root.join("state/apollo-core/test")
}

fn set(s: &Session, name: &str, value: Value, version: u64) -> Value {
    s.connect().call(1, "doc.set", json!({"name": name, "value": value, "version": version}))
}

fn doc(s: &Session, name: &str) -> Value {
    plain(s.connect().call(1, "doc.get", json!({"name": name})))
}

/// How the documents of a new core came back, and what it says about them.
fn started(s: &Session) -> (String, String) {
    s.json(&["server", "stop"]);
    let status = s.json(&["server", "start"]);
    let text = |key: &str| status[key].as_str().unwrap_or_default().to_string();
    (text("documents"), text("documents_why"))
}

#[test]
fn a_broken_document_file_is_put_aside_and_the_one_before_it_is_used() {
    let s = Session::new();
    assert_eq!(s.json(&["server", "start"])["documents"], "ok");
    set(&s, "app", json!("first"), 0);
    set(&s, "app", json!("second"), 1);
    assert_eq!(started(&s), ("ok".into(), String::new()));
    s.json(&["server", "stop"]);
    // Half of it, as after a full disk; then no text at all.
    for broken in [&b"{\"app\":"[..], b"\xff\xfe", b""] {
        std::fs::write(state(&s).join("docs.json"), broken).unwrap();
        let (documents, why) = started(&s);
        assert_eq!(documents, "recovered");
        assert!(why.contains("docs.json.bad"), "{why}");
        assert_eq!(std::fs::read(state(&s).join("docs.json.bad")).unwrap(), broken);
        assert_eq!(doc(&s, "app"), json!({"value": "first", "version": 1}));
        let file: Value = serde_json::from_slice(&std::fs::read(state(&s).join("docs.json")).unwrap()).unwrap();
        assert_eq!(file["app"]["value"], "first", "for an older core, which reads no backup");
    }
    let (documents, why) = started(&s);
    assert_eq!(documents, "recovered", "until somebody has written, the next core says so too");
    assert!(why.contains("docs.json.bad"), "{why}");
    assert_eq!(set(&s, "app", json!("third"), 1)["result"]["version"], 2);
    assert_eq!(started(&s).0, "ok");
    assert_eq!(doc(&s, "app"), json!({"value": "third", "version": 2}));
}

#[test]
fn documents_without_a_good_file_are_said_to_be_lost() {
    let s = Session::new();
    std::fs::create_dir_all(state(&s)).unwrap();
    // Without a backup, as v0.0.1 leaves it, and with one that is broken too.
    for (backup, names) in [(None, vec!["docs.json.bad"]), (Some("[1]"), vec!["docs.json.bad", "docs.json.bak.bad"])] {
        std::fs::write(state(&s).join("docs.json"), "{broken").unwrap();
        let _ = std::fs::remove_file(state(&s).join("docs.json.bak"));
        backup.inspect(|bytes| std::fs::write(state(&s).join("docs.json.bak"), bytes).unwrap());
        for start in ["first", "next"] {
            let (documents, why) = started(&s);
            assert_eq!(documents, "lost", "{start}");
            assert!(names.iter().all(|name| why.contains(&state(&s).join(name).display().to_string())), "{why}");
        }
        assert_eq!(std::fs::read(state(&s).join("docs.json.bad")).unwrap(), b"{broken");
        assert_eq!(doc(&s, "app"), json!({"value": null, "version": 0}));
        assert_eq!(set(&s, "app", json!(true), 0)["result"]["version"], 1);
        assert_eq!(started(&s).0, "ok");
        s.json(&["server", "stop"]);
    }
}

#[test]
fn documents_that_cannot_be_read_are_never_replaced() {
    use std::os::unix::fs::PermissionsExt;
    if unsafe { libc::geteuid() } == 0 {
        return; // root reads everything
    }
    let s = Session::new();
    s.json(&["server", "start"]);
    set(&s, "app", json!("first"), 0);
    set(&s, "app", json!("second"), 1);
    let file = state(&s).join("docs.json");
    let saved = std::fs::read(&file).unwrap();
    s.json(&["server", "stop"]);
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
    let (documents, why) = started(&s);
    assert_eq!(documents, "unreadable");
    assert!(why.contains(&file.display().to_string()), "{why}");
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"docs": ["app"]}));
    assert_eq!(kind(&set(&s, "app", json!("new"), 0)), "unavailable");
    for (method, params) in [("doc.get", json!({"name": "app"})), ("doc.list", json!({}))] {
        assert_eq!(kind(&s.connect().call(1, method, params)), "unavailable", "{method}: nobody knows");
    }
    let secret = json!({"name": "key", "value": 1, "version": 0, "ephemeral": true});
    assert_eq!(kind(&s.connect().call(1, "doc.set", secret)), "unavailable", "nor whether that name is taken");

    // From when it can be read, it is as it was.
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), saved);
    assert_eq!(kind(&set(&s, "app", json!("new"), 0)), "conflict");
    let missed = next_event(&mut events, |m| m["method"] == "missed");
    assert_eq!(missed["params"]["docs"], json!([{"name": "app", "version": 2}]));
    assert_eq!(doc(&s, "app"), json!({"value": "second", "version": 2}));
    assert_eq!(s.json(&["server", "status"])["documents"], "ok");
}

#[test]
fn a_crash_between_the_backup_and_the_new_file_loses_nothing_that_was_saved() {
    let s = Session::new();
    s.json(&["server", "start"]);
    set(&s, "app", json!("first"), 0);
    let saved = std::fs::read(state(&s).join("docs.json")).unwrap();
    set(&s, "app", json!("second"), 1);
    assert_eq!(std::fs::read(state(&s).join("docs.json.bak")).unwrap(), saved, "the file before");
    s.json(&["server", "stop"]);
    // The new one was only half written, beside the old one; or the old one has gone already.
    std::fs::write(state(&s).join("docs.tmp"), "{\"app\":{\"val").unwrap();
    std::fs::write(state(&s).join("docs.json"), &saved).unwrap();
    assert_eq!(started(&s).0, "ok");
    assert_eq!(doc(&s, "app")["value"], "first");
    s.json(&["server", "stop"]);
    std::fs::remove_file(state(&s).join("docs.json")).unwrap();
    assert_eq!(started(&s).0, "recovered");
    assert_eq!(doc(&s, "app"), json!({"value": "first", "version": 1}));
}

#[test]
fn the_backup_is_what_core_saved_and_no_save_goes_without_one() {
    let s = Session::new();
    s.json(&["server", "start"]);
    set(&s, "app", json!("first"), 0);
    let (file, backup) = (state(&s).join("docs.json"), state(&s).join("docs.json.bak"));
    std::fs::write(&file, "{broken").unwrap(); // by somebody else, while core runs
    set(&s, "app", json!("second"), 1);
    let saved: Value = serde_json::from_slice(&std::fs::read(&backup).unwrap()).unwrap();
    assert_eq!(saved["app"], json!({"value": "first", "version": 1}));

    std::fs::remove_file(&backup).unwrap();
    std::fs::create_dir(&backup).unwrap();
    let before = std::fs::read(&file).unwrap();
    let refused = set(&s, "app", json!("third"), 2);
    assert!(refused["error"]["message"].as_str().unwrap().contains("docs.json.bak"), "{refused}");
    assert_eq!(std::fs::read(&file).unwrap(), before);
    assert_eq!(doc(&s, "app"), json!({"value": "second", "version": 2}));
    std::fs::remove_dir(&backup).unwrap();
    assert_eq!(set(&s, "app", json!("third"), 2)["result"]["version"], 3);
    assert_eq!(started(&s), ("ok".into(), String::new()));
}

#[test]
fn a_save_replaces_no_file_that_became_unreadable() {
    use std::os::unix::fs::PermissionsExt;
    if unsafe { libc::geteuid() } == 0 {
        return; // root reads everything
    }
    let s = Session::new();
    s.json(&["server", "start"]);
    set(&s, "app", json!("first"), 0);
    let file = state(&s).join("docs.json");
    let saved = std::fs::read(&file).unwrap();
    let mode = |mode| std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
    mode(0o000);
    assert_eq!(kind(&set(&s, "app", json!("second"), 1)), "unavailable");
    mode(0o600);
    assert_eq!(std::fs::read(&file).unwrap(), saved);
    assert_eq!(set(&s, "app", json!("second"), 1)["result"]["version"], 2);
    // One that is gone is simply written again.
    std::fs::remove_file(&file).unwrap();
    assert_eq!(set(&s, "app", json!("third"), 2)["result"]["version"], 3);
    assert_eq!(started(&s), ("ok".into(), String::new()));
}

#[test]
fn a_save_that_fails_after_a_loss_makes_nothing_of_it() {
    let s = Session::new();
    s.json(&["server", "start"]);
    set(&s, "app", json!("first"), 0);
    assert!(!state(&s).join("docs.json.bak").exists(), "there was nothing before it");
    std::fs::write(state(&s).join("docs.json"), "{broken").unwrap();
    assert_eq!(started(&s).0, "lost");
    std::fs::create_dir(state(&s).join("docs.tmp")).unwrap(); // where the new file is written first
    assert_eq!(kind(&set(&s, "app", json!("second"), 0)), "internal");
    assert_eq!(started(&s).0, "lost");
    std::fs::remove_dir(state(&s).join("docs.tmp")).unwrap();
    assert_eq!(set(&s, "app", json!("second"), 0)["result"]["version"], 1);
    assert_eq!(started(&s), ("ok".into(), String::new()));
}

#[test]
fn exactly_one_client_can_write_a_version() {
    let s = Session::new();
    s.json(&["server", "status"]);
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let writers: Vec<_> = (0..2)
        .map(|value| {
            let mut c = s.connect();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                c.call(1, "doc.set", json!({"name": "app", "value": value, "version": 0}))
            })
        })
        .collect();
    let replies: Vec<_> = writers.into_iter().map(|t| t.join().unwrap()).collect();
    assert_eq!(replies.iter().filter(|r| r["result"]["version"] == 1).count(), 1);
    assert_eq!(replies.iter().filter(|r| r["error"]["data"]["kind"] == "conflict").count(), 1);
}

#[test]
fn terminal_filtered_subscribers_do_not_hear_document_changes() {
    let s = Session::new();
    let terminal = s.json(&["run", "--bg", "sleep", "30"])["address"].as_str().unwrap().to_string();
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": terminal}));
    let mut c = s.connect();
    c.call(1, "doc.set", json!({"name": "app", "value": true, "version": 0}));
    c.call(2, "terminal.label", json!({"terminal": terminal, "labels": {"test": "yes"}}));
    let event = next_event(&mut events, |m| m["method"] == "event");
    assert_eq!(event["params"]["type"], "labels");
}

#[test]
fn documents_reject_invalid_names_and_oversized_values() {
    let s = Session::new();
    s.json(&["server", "status"]);
    let mut c = s.connect();
    for name in ["", "bad/name", "-x", ".x", "Up", &"a".repeat(129)] {
        assert_eq!(c.call(1, "doc.get", json!({"name": name}))["error"]["data"]["kind"], "invalid_params", "{name}");
        let emit = json!({"topic": name, "data": 1});
        assert_eq!(c.call(1, "events.emit", emit)["error"]["data"]["kind"], "invalid_params", "{name}");
    }
    // Longer than a terminal's name, and an address is nothing special here.
    for name in ["a".repeat(128), "t1".into()] {
        assert_eq!(
            c.call(1, "doc.set", json!({"name": name, "value": 1, "version": 0}))["result"]["version"],
            1,
            "{name}"
        );
    }
    let result = c.call(2, "doc.set", json!({"name": "app", "value": "x".repeat(1024 * 1024), "version": 0}));
    assert_eq!(result["error"]["data"]["kind"], "invalid_params");
    assert_eq!(c.call(3, "doc.get", json!({"name": "app"}))["result"]["version"], 0);
}

#[test]
fn reconnecting_a_machine_tells_document_readers_to_refetch() {
    let remote = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &remote)]));
    s.env.push(("APC_RECONNECT_MS".into(), "200".into()));
    s.json(&["machine", "add", "rohan"]);
    run(&s, &["sleep", "100"]);
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"docs": ["app"]}));
    let mut c = s.connect();
    c.call(1, "doc.set", json!({"on": "rohan", "name": "app", "value": "before", "version": 0}));
    next_event(&mut events, |m| m["params"]["type"] == "doc");

    std::fs::write(s.root.join("down"), "").unwrap();
    remote.apc(&["server", "restart"]);
    wait_until("remote unreachable", || s.json(&["machine", "ls"])["machines"][0]["state"] == "unreachable");
    remote.json(&["server", "status"]);
    assert_eq!(
        remote.connect().call(2, "doc.set", json!({"name": "app", "value": "during gap", "version": 1}))["result"]["version"],
        2
    );
    std::fs::remove_file(s.root.join("down")).unwrap();
    let missed = next_event(&mut events, |m| m["method"] == "missed");
    assert!(missed["params"]["seq"].is_u64());
    assert_eq!(missed["params"]["terminals"], json!([]));
    assert_eq!(
        plain(c.call(3, "doc.get", json!({"on": "rohan", "name": "app"}))),
        json!({"value": "during gap", "version": 2})
    );
}

#[test]
fn documents_work_through_another_core_without_rewriting_json() {
    let remote = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &remote)]));
    s.json(&["machine", "add", "rohan"]);
    wait_until("connected", || s.json(&["machine", "ls"])["machines"][0]["state"] == "connected");
    s.json(&["machine", "rename", "rohan", "desktop"]);
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({}));
    let mut c = s.connect();
    let value = json!({"terminal": "t1", "parent": "t2", "nested": {"address": "t3"}});
    assert_eq!(
        c.call(1, "doc.set", json!({"on": "desktop", "name": "app", "value": value, "version": 0}))["result"]["version"],
        1
    );
    assert_eq!(
        plain(c.call(2, "doc.get", json!({"on": "desktop", "name": "app"}))),
        json!({"value": value, "version": 1})
    );
    let event = next_event(&mut events, |m| m["params"]["type"] == "doc");
    assert_eq!(event["params"]["data"], json!({"name": "app", "version": 1}));
    assert_eq!(event["params"]["machine"], "desktop");
    assert_eq!(c.call(3, "doc.get", json!({"name": "app"}))["result"]["version"], 0);
}

/// Another core that dialed in: what it may ask is what any other machine may.
struct Afar(Conn);

impl Afar {
    fn dial(s: &Session) -> Afar {
        let mut conn = s.connect();
        let core = json!({"id": "f".repeat(32), "name": "elsewhere"});
        let hello = conn.call(1, "hello", json!({"framed": true, "core": core}));
        assert_eq!(hello["result"]["framed"], true, "{hello}");
        Afar(conn)
    }

    fn frame(&mut self) -> (u32, Vec<u8>) {
        let mut header = [0; wire::HEADER];
        self.0.reader.read_exact(&mut header).unwrap();
        let (channel, _, len) = wire::decode_header(&header).unwrap();
        let mut payload = vec![0; len];
        self.0.reader.read_exact(&mut payload).unwrap();
        (channel, payload)
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let request = json!({"jsonrpc": "2.0", "id": 2, "method": method, "params": params}).to_string();
        self.0.writer.write_all(&wire::encode(0, wire::DATA, request.as_bytes())).unwrap();
        loop {
            if let (0, payload) = self.frame() {
                return serde_json::from_slice(&payload).unwrap();
            }
        }
    }
}

fn kind(reply: &Value) -> &str {
    reply["error"]["data"]["kind"].as_str().unwrap_or("none")
}

#[test]
fn a_topic_reaches_only_those_who_asked_for_it() {
    let s = Session::new();
    run(&s, &["sleep", "100"]);
    let mut c = s.connect();
    let mut asked = s.connect();
    let snapshot = asked.call(1, "events.subscribe", json!({"topics": ["tui.*"]}));
    assert_eq!(snapshot["result"]["terminals"], json!([]), "topics alone bring no terminals");
    let mut all = s.connect();
    all.call(1, "events.subscribe", json!({}));
    let mut docs = s.connect();
    docs.call(1, "events.subscribe", json!({"docs": ["*"]}));

    c.call(1, "events.emit", json!({"topic": "app.other", "data": 0}));
    let data = json!({"pane": 3, "terminal": "t1"});
    let sent = c.call(2, "events.emit", json!({"topic": "tui.focus", "data": data}));
    c.call(3, "doc.set", json!({"name": "app", "value": 1, "version": 0}));
    c.call(4, "events.emit", json!({"topic": "tui.end", "data": null}));

    let is_event = |m: &Value| m["method"] == "event";
    let first = next_event(&mut asked, is_event);
    assert_eq!(
        first["params"],
        json!({"seq": sent["result"]["seq"], "type": "topic", "data": {"topic": "tui.focus", "data": data}})
    );
    assert_eq!(next_event(&mut asked, is_event)["params"]["data"]["topic"], "tui.end", "and no document");
    for other in [&mut all, &mut docs] {
        assert_eq!(
            next_event(other, |m| m["params"]["type"] == "doc" || m["params"]["type"] == "topic")["params"]["type"],
            "doc"
        );
    }
    let big = c.call(5, "events.emit", json!({"topic": "tui.big", "data": "x".repeat(64 * 1024)}));
    assert_eq!(kind(&big), "invalid_params");
}

#[test]
fn topics_and_documents_arrive_in_the_order_they_were_sent() {
    let s = Session::new();
    s.json(&["server", "status"]);
    let mut c = s.connect();
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"docs": ["layout"], "topics": ["n"]}));
    c.call(1, "doc.set", json!({"name": "layout", "value": 1, "version": 0}));
    for n in 0..50 {
        c.call(2, "events.emit", json!({"topic": "n", "data": n}));
    }
    let emit = json!([{"topic": "n", "data": 50}, {"topic": "n", "data": 51}]);
    let stale =
        c.call(3, "doc.set", json!({"name": "layout", "value": 0, "version": 0, "emit": [{"topic": "n", "data": -1}]}));
    assert_eq!(kind(&stale), "conflict");
    let bad =
        c.call(4, "doc.set", json!({"name": "layout", "value": 0, "version": 1, "emit": [{"topic": "No", "data": 1}]}));
    assert_eq!(kind(&bad), "invalid_params");
    assert_eq!(
        c.call(5, "doc.set", json!({"name": "layout", "value": 2, "version": 1, "emit": emit}))["result"]["version"],
        2
    );
    let mut seen = Vec::new();
    let mut last = 0;
    while seen.len() < 54 {
        let p = next_event(&mut events, |m| m["method"] == "event")["params"].clone();
        assert!(p["seq"].as_u64().unwrap() > last);
        last = p["seq"].as_u64().unwrap();
        seen.push(if p["type"] == "doc" {
            json!({"version": p["data"]["version"]})
        } else {
            p["data"]["data"].clone()
        });
    }
    let mut want = vec![json!({"version": 1})];
    want.extend((0..50).map(|n| json!(n)));
    want.extend([json!({"version": 2}), json!(50), json!(51)]);
    assert_eq!(seen, want);
}

#[test]
fn documents_are_listed_by_prefix_without_deleted_ones_here_and_there() {
    let remote = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &remote)]));
    s.json(&["machine", "add", "rohan"]);
    let mut c = s.connect();
    for name in ["tui.b", "tui.a", "app", "tui.gone"] {
        c.call(1, "doc.set", json!({"name": name, "value": 1, "version": 0}));
    }
    c.call(2, "doc.set", json!({"name": "tui.a", "value": 2, "version": 1}));
    c.call(3, "doc.set", json!({"name": "tui.gone", "value": null, "version": 1}));
    let tui = json!([{"name": "tui.a", "version": 2}, {"name": "tui.b", "version": 1}]);
    assert_eq!(c.call(4, "doc.list", json!({"prefix": "tui."}))["result"], json!({"docs": tui}));
    let all = c.call(5, "doc.list", json!({}));
    assert_eq!(all["result"]["docs"][0], json!({"name": "app", "version": 1}));
    assert_eq!(all["result"]["docs"].as_array().unwrap().len(), 3);

    c.call(6, "doc.set", json!({"on": "rohan", "name": "there", "value": 1, "version": 0}));
    assert_eq!(
        c.call(7, "doc.list", json!({"on": "rohan"}))["result"],
        json!({"docs": [{"name": "there", "version": 1}]})
    );
}

#[test]
fn a_subscriber_sees_the_versions_of_its_documents_at_the_start_and_after_falling_behind() {
    let s = Session::new();
    s.json(&["server", "status"]);
    let mut c = s.connect();
    for name in ["app", "tui.a", "other"] {
        c.call(1, "doc.set", json!({"name": name, "value": 1, "version": 0}));
    }
    assert_eq!(s.connect().call(1, "events.subscribe", json!({}))["result"]["docs"], json!([]), "it named none");
    let mut slow = s.connect();
    let start = slow.call(1, "events.subscribe", json!({"docs": ["app", "tui.*"], "topics": ["n"]}));
    assert_eq!(start["result"]["docs"], json!([{"name": "app", "version": 1}, {"name": "tui.a", "version": 1}]));
    // It reads nothing until more is queued than it is kept.
    let data = "x".repeat(4096);
    for _ in 0..apollo_core::events::PLAIN_QUEUE + 200 {
        c.call(2, "events.emit", json!({"topic": "n", "data": data}));
    }
    c.call(3, "doc.set", json!({"name": "app", "value": 2, "version": 1}));
    let missed = next_event(&mut slow, |m| m["method"] == "missed");
    assert_eq!(missed["params"]["docs"], json!([{"name": "app", "version": 2}, {"name": "tui.a", "version": 1}]));
    assert_eq!(missed["params"]["terminals"], json!([]));
}

#[test]
fn an_ephemeral_document_never_reaches_the_disk_or_another_machine() {
    let remote = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &remote)]));
    s.json(&["machine", "add", "rohan"]);
    let mut there = remote.connect();
    let secret = json!({"name": "team.keys", "value": "tok-12345", "version": 0, "ephemeral": true});
    assert_eq!(there.call(1, "doc.set", secret.clone())["result"]["version"], 1);
    // Another client of this core reads it, and can tell it is not saved.
    let mut other = remote.connect();
    assert_eq!(
        plain(other.call(1, "doc.get", json!({"name": "team.keys"}))),
        json!({"value": "tok-12345", "version": 1})
    );
    other.call(2, "doc.set", json!({"name": "team.names", "value": 1, "version": 0}));
    let listed = json!([{"name": "team.keys", "version": 1, "ephemeral": true}, {"name": "team.names", "version": 1}]);
    assert_eq!(other.call(3, "doc.list", json!({"prefix": "team."}))["result"]["docs"], listed);
    // A name is one or the other.
    let mut wrong = secret;
    (wrong["ephemeral"], wrong["version"]) = (json!(false), json!(1));
    assert_eq!(kind(&other.call(4, "doc.set", wrong)), "conflict");
    let wrong = json!({"name": "team.names", "value": 1, "version": 1, "ephemeral": true});
    assert_eq!(kind(&other.call(5, "doc.set", wrong)), "conflict");
    let saved = std::fs::read_to_string(remote.root.join("state/apollo-core/test/docs.json")).unwrap();
    assert!(saved.contains("team.names") && !saved.contains("team.keys") && !saved.contains("tok-12345"), "{saved}");

    // From another machine: not read, not written, not listed.
    let mut c = s.connect();
    assert_eq!(kind(&c.call(1, "doc.get", json!({"on": "rohan", "name": "team.keys"}))), "denied");
    for ephemeral in [false, true] {
        let write = json!({"on": "rohan", "name": "team.keys", "value": 0, "version": 1, "ephemeral": ephemeral});
        assert_eq!(kind(&c.call(2, "doc.set", write)), "denied");
    }
    let new = json!({"on": "rohan", "name": "mine", "value": 0, "version": 0, "ephemeral": true});
    assert_eq!(kind(&c.call(3, "doc.set", new)), "denied");
    let listed = c.call(4, "doc.list", json!({"on": "rohan"}));
    assert_eq!(listed["result"]["docs"], json!([{"name": "team.names", "version": 1}]));

    remote.json(&["server", "restart"]);
    let mut there = remote.connect();
    assert_eq!(plain(there.call(2, "doc.get", json!({"name": "team.keys"}))), json!({"value": null, "version": 0}));
}

#[test]
fn topics_and_ephemeral_documents_stay_between_this_cores_own_clients() {
    let s = Session::new();
    s.json(&["server", "status"]);
    let mut afar = Afar::dial(&s);
    let mut own = s.connect();
    own.call(1, "events.subscribe", json!({"docs": ["app"], "topics": ["*"]}));
    assert_eq!(kind(&afar.call("events.emit", json!({"topic": "tui.focus", "data": 1}))), "denied");
    let write = json!({"name": "app", "value": 1, "version": 0, "emit": [{"topic": "tui.focus", "data": 1}]});
    assert_eq!(kind(&afar.call("doc.set", write)), "denied");
    assert_eq!(kind(&afar.call("events.subscribe", json!({"topics": ["*"]}))), "denied");
    assert_eq!(kind(&afar.call("events.subscribe", json!({"machines": true}))), "denied");
    let named = afar.call("events.subscribe", json!({"docs": ["*"]}));
    let channel = named["result"]["channel"].as_u64().unwrap() as u32;
    let mut c = s.connect();
    c.call(1, "doc.set", json!({"name": "keys", "value": 1, "version": 0, "ephemeral": true}));
    c.call(2, "doc.set", json!({"name": "app", "value": 1, "version": 0}));
    let first = next_event(&mut own, |m| m["method"] == "event");
    assert_eq!(first["params"]["data"], json!({"name": "app", "version": 1}), "nothing it refused was written or sent");
    let heard = loop {
        if let (at, payload) = afar.frame()
            && at == channel
        {
            break String::from_utf8(payload).unwrap();
        }
    };
    assert!(heard.contains("\"app\"") && !heard.contains("keys"), "{heard}");
}

#[test]
fn a_topic_can_be_sent_and_followed_from_a_shell() {
    use std::io::{BufRead, BufReader};
    let s = Session::new();
    s.json(&["server", "start"]);
    let mut follow = s.cmd().args(["events", "--topic", "tui.*"]).stdout(std::process::Stdio::piped()).spawn().unwrap();
    let mut lines = BufReader::new(follow.stdout.take().unwrap()).lines();
    lines.next().unwrap().unwrap(); // the snapshot: it listens now
    assert!(s.json(&["emit", "tui.focus", "{\"pane\": 3}"])["seq"].is_u64());
    s.json(&["emit", "tui.bell"]);
    let mut next = || serde_json::from_str::<Value>(&lines.next().unwrap().unwrap()).unwrap()["params"]["data"].clone();
    assert_eq!(next(), json!({"topic": "tui.focus", "data": {"pane": 3}}));
    assert_eq!(next(), json!({"topic": "tui.bell", "data": null}));
    follow.kill().unwrap();
    follow.wait().unwrap();
    assert_eq!(s.err(&["emit", "tui.focus", "{pane"]).1["error"]["kind"], "usage");
}

#[test]
fn one_client_goes_on_where_another_stopped() {
    let s = Session::new();
    let t = run(&s, &["--keep", "sh", "-c", "stty -echo; echo ready; while read l; do echo \"$$ got $l\"; done"]);
    let layout = |tabs: Value| json!({"name": "apollo.layout", "value": {"tabs": tabs}, "version": 0});
    let mut other = s.connect();
    let start = other.call(1, "events.subscribe", json!({"docs": ["apollo.layout"]}));
    assert_eq!(start["result"]["docs"], json!([]));

    // Both are open: the other hears of it at once and reads the same.
    let mut one = framed::Viewer::attach(&s, &t, 80, 24, json!({}));
    let at = std::time::Instant::now();
    let set = one.conn.call("doc.set", layout(json!([{"name": "Fix login", "panes": [t]}])));
    assert_eq!(set["result"]["version"], 1, "{set}");
    let heard = next_event(&mut other, |m| m["params"]["type"] == "doc");
    assert_eq!(heard["params"]["data"]["version"], 1);
    let read = plain(s.connect().call(2, "doc.get", json!({"name": "apollo.layout"})));
    assert!(at.elapsed() < std::time::Duration::from_millis(500), "{:?}", at.elapsed());
    assert_eq!(read["value"]["tabs"][0]["name"], "Fix login");
    one.typed(b"first\n");
    one.shows("got first");
    let pid = get(&s, &t)["pid"].clone();
    drop(one);

    // The first is closed: the other finds its terminal by the layout, with its screen and its program.
    let terminal = read["value"]["tabs"][0]["panes"][0].as_str().unwrap();
    let mut two = framed::Viewer::attach(&s, terminal, 100, 30, json!({}));
    two.shows("got first");
    two.typed(b"second\n");
    two.shows("got second");
    assert_eq!(get(&s, &t)["pid"], pid);
}
