//! `terminal.write` with `steps`: one piece of input with pauses, under conditions.

#![cfg(unix)] // The PTY programs here are Unix ones.

mod common;

use common::framed::Viewer;
use common::*;
use serde_json::{Value, json};
use std::time::Duration;

fn call(s: &Session, method: &str, params: Value) -> Value {
    s.connect().call(1, method, params)
}

fn data(text: &str) -> Value {
    json!({"data": apollo_core::put::encode(text.as_bytes())})
}

/// The pause is long enough for a program to act on what came before it, on a machine that isn't stuck.
fn around_a_pause(first: &str, last: &str) -> Value {
    json!([data(first), {"pause_ms": 1500}, data(last)])
}

fn write(s: &Session, t: &str, steps: Value, conditions: Value) -> Value {
    let mut params = json!({"terminal": t, "steps": steps});
    params.as_object_mut().unwrap().extend(conditions.as_object().unwrap().clone());
    call(s, "terminal.write", params)
}

fn refusal(reply: &Value) -> (&str, &Value) {
    (reply["error"]["data"]["kind"].as_str().unwrap_or_else(|| panic!("{reply}")), &reply["error"]["data"]["steps"])
}

fn shows(s: &Session, t: &str, needle: &str) {
    wait_until(needle, || text(s, t).contains(needle));
}

/// A local core with `rohan` added.
fn with_rohan() -> (Session, Session) {
    let rohan = Session::new();
    let mut s = Session::new();
    s.env.push(("APC_QUIET_MS".into(), "0".into()));
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.json(&["machine", "add", "rohan"]);
    (rohan, s)
}

const ON: [&[&str]; 2] = [&[], &["--on", "rohan"]];

#[test]
fn nothing_gets_between_the_steps_of_a_write() {
    let (_rohan, s) = with_rohan();
    for on in ON {
        let t = run(&s, &[on, &["sh", "-c", &format!("stty raw -echo; printf ready; {BYTES}")]].concat());
        let mut v = Viewer::attach(&s, &t, 80, 24, json!({}));
        v.shows("ready");
        std::thread::scope(|scope| {
            let steps = scope.spawn(|| write(&s, &t, around_a_pause("a", "\r"), json!({})));
            shows(&s, &t, "61");
            // During the pause: a person, another client, an agent.
            v.typed(b"v");
            let other = scope.spawn(|| call(&s, "terminal.write", json!({"terminal": t, "data": data("w")["data"]})));
            let keys = scope.spawn(|| s.json(&["keys", &t, "k"]));
            assert_eq!(steps.join().unwrap()["result"], json!({"written": 2, "turn": 0}));
            assert_eq!(other.join().unwrap()["result"]["written"], 1);
            keys.join().unwrap();
        });
        let bytes = || -> Vec<String> { text(&s, &t).split_whitespace().skip(1).map(String::from).collect() };
        wait_until("every byte", || bytes().len() == 5);
        let mut got = bytes();
        assert_eq!(got[..2], ["61", "0d"]);
        got[2..].sort();
        assert_eq!(got[2..], ["6b", "76", "77"]);
    }
}

#[test]
fn a_write_stops_where_its_condition_fails_and_says_how_far_it_got() {
    let (_rohan, s) = with_rohan();
    // The first line brings up another program, or a question, while the write pauses.
    let another = ("set -m; stty -echo; printf ready; IFS= read -r a; cat; :", "if_front");
    let blocked = ("stty -echo; printf ready; IFS= read -r a; r state=blocked:kind=permission; cat", "if_not_blocked");
    for (body, condition) in [another, blocked] {
        for on in ON {
            // A machine too busy to get there within the pause gets another try.
            let stopped = (0..5).find_map(|_| {
                let t = run(&s, &[on, &["sh", "-c", &script(&s, body)]].concat());
                shows(&s, &t, "ready");
                let pid = get(&s, &t)["pid"].clone();
                let conditions =
                    if condition == "if_front" { json!({"if_front": pid}) } else { json!({condition: true}) };
                let reply = write(&s, &t, around_a_pause("first\n", "late\n"), conditions.clone());
                reply["error"].is_object().then_some((t, conditions, reply))
            });
            let (t, conditions, reply) = stopped.expect("a write that was stopped");
            assert_eq!(refusal(&reply), ("refused", &json!(2)), "{reply}");
            assert!(reply["error"]["message"].as_str().unwrap().contains("2 of 3 steps"), "{reply}");
            // Now it fails before the first step, also for plain data.
            let mut plain = json!({"terminal": t, "data": data("late\n")["data"]});
            plain.as_object_mut().unwrap().extend(conditions.as_object().unwrap().clone());
            for reply in
                [write(&s, &t, around_a_pause("late\n", "late\n"), conditions), call(&s, "terminal.write", plain)]
            {
                assert_eq!(refusal(&reply), ("refused", &json!(0)), "{reply}");
            }
            assert_eq!(write(&s, &t, json!([data("end\n")]), json!({}))["result"]["written"], 4);
            shows(&s, &t, "end");
            assert!(!text(&s, &t).contains("late"), "{}", text(&s, &t));
        }
    }
}

#[test]
fn a_write_that_stops_before_its_enter_leaves_the_draft_of_a_person() {
    let mut s = Session::new();
    s.env.push(("APC_QUIET_MS".into(), "0".into()));
    let body = "stty raw -echo; printf ready; head -c 1 >/dev/null; r state=blocked:kind=permission; exec cat";
    let t = run(&s, &["sh", "-c", &script(&s, body)]);
    let mut v = Viewer::attach(&s, &t, 80, 24, json!({}));
    v.shows("ready");
    v.typed(b"draft");
    wait_until("the question", || get(&s, &t)["status"]["state"] == "blocked");
    let reply = write(&s, &t, around_a_pause("more", "\r"), json!({"if_not_blocked": true}));
    assert_eq!(refusal(&reply), ("refused", &json!(0)));
    std::thread::scope(|scope| {
        let send = scope.spawn(|| s.json(&["send", &t, "message", "--force"]));
        std::thread::sleep(Duration::from_millis(700));
        assert!(!text(&s, &t).contains("message"), "a send waits for the draft");
        v.typed(b"\r");
        send.join().unwrap();
    });
    shows(&s, &t, "message");
}

#[test]
fn the_turn_that_follows_a_write_is_found_by_a_wait() {
    let (rohan, s) = with_rohan();
    for (on, home) in [(ON[0], &s), (ON[1], &rohan)] {
        let body = "stty -echo; r state=idle; printf ready; read -r a; w go; r state=working; r state=done; exec cat";
        let t = run(&s, &[on, &["sh", "-c", &script(home, body)]].concat());
        shows(&s, &t, "ready");
        let reply = write(&s, &t, json!([data("task"), {"pause_ms": 10}, data("\n")]), json!({}));
        assert_eq!(reply["result"], json!({"written": 5, "turn": 0}));
        let wait = |more: Value| {
            let mut params = json!({"terminal": t, "timeout": 30, "after_turn": 0});
            params.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            call(&s, "terminal.wait", params)
        };
        let found = std::thread::scope(|scope| {
            let waiting = scope.spawn(|| wait(json!({})));
            // Still idle from the turn before: a wait that ended now would be wrong.
            std::thread::sleep(Duration::from_millis(300));
            touch(home, "go");
            waiting.join().unwrap()
        });
        let ended = |r: &Value| {
            let r = &r["result"];
            (r["ended"].clone(), r["reason"].clone(), r["status"].clone(), r["turn"].clone())
        };
        let done = (json!(true), json!("status"), json!("done"), json!(1));
        assert_eq!(ended(&found), done, "{found}");
        assert_eq!(ended(&wait(json!({}))), done, "also when it is over already");
        for more in [json!({"output": "x"}), json!({"children": "all"})] {
            let reply = wait(more);
            assert_eq!(reply["error"]["data"]["kind"], "invalid_params", "{reply}");
        }
    }
}

#[test]
fn a_write_whose_steps_make_no_sense_types_nothing() {
    let s = Session::new();
    let t = run(&s, &["sh", "-c", "stty -echo; printf ready; exec cat"]);
    shows(&s, &t, "ready");
    let half = "z".repeat((1 << 19) + 1);
    let (some, pause) = (data("bad"), |ms: u32| json!({"pause_ms": ms}));
    for steps in [
        json!([]),
        json!(vec![&some; 17]),
        json!([some, pause(1000), pause(1001)]),
        json!([some, {}]),
        json!([some, {"data": some["data"], "pause_ms": 1}]),
        json!([some, {"data": "not base64!"}]),
        json!([data(&half), data(&half)]),
    ] {
        let reply = write(&s, &t, steps, json!({}));
        assert_eq!(reply["error"]["data"]["kind"], "invalid_params", "{reply}");
    }
    for params in [json!({"terminal": t}), json!({"terminal": t, "data": some["data"], "steps": [some]})] {
        assert_eq!(call(&s, "terminal.write", params)["error"]["data"]["kind"], "invalid_params");
    }
    let all: Vec<Value> = (0..15).map(|_| data("y")).chain([data("\n")]).collect();
    assert_eq!(write(&s, &t, json!(all), json!({}))["result"]["written"], 16);
    shows(&s, &t, &"y".repeat(15));
    assert!(!text(&s, &t).contains("bad"));
    s.json(&["kill", &t]);
    assert_eq!(refusal(&write(&s, &t, json!([some]), json!({}))), ("finished", &json!(0)));
}
