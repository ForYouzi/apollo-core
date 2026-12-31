//! `terminal.report`: a hook says what an agent does, without the agent's terminal.
#![cfg(unix)]

mod common;

use common::framed::Viewer;
use common::*;
use serde_json::{Value, json};

fn report(s: &Session, params: Value) -> Value {
    s.connect().call(1, "terminal.report", params)
}

#[test]
fn a_report_by_api_ends_waits_tells_the_parent_and_counts_turns_like_one_printed() {
    let mut s = Session::new();
    s.env.push(("APC_QUIET_MS".into(), "0".into()));
    let parent = run(&s, &["sh", "-c", &script(&s, "stty -echo; r state=idle; cat")]);
    wait_until("the parent reports", || get(&s, &parent)["reported"] == true);
    // A plain program: it prints no status itself.
    let t = as_parent(&s, &parent, &["run", "--bg", "sleep", "100"])["address"].as_str().unwrap().to_string();
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": t}));

    let record = report(&s, json!({"terminal": t, "state": "working", "app": "claude", "title": "Fix it"}));
    assert_eq!(record["result"]["terminal"]["address"], t.as_str(), "{record}");
    assert_eq!(record["result"]["terminal"]["status"], json!({"state": "working", "app": "claude", "title": "Fix it"}));
    assert_eq!(record["result"]["terminal"]["reported"], true);
    assert_eq!(record["result"]["applied"], true);
    let wait = s.cmd().args(["--json", "wait", &t]).stdout(std::process::Stdio::piped()).spawn().unwrap();
    // It waits while the agent works.
    std::thread::sleep(std::time::Duration::from_millis(300));
    let record = report(&s, json!({"terminal": t, "state": "done", "message": "all green"}));
    assert_eq!(record["result"]["terminal"]["turn"], 1, "{record}");
    assert_eq!(
        record["result"]["terminal"]["status"],
        json!({"state": "done", "msg": "all green"}),
        "a report replaces the last"
    );
    let waited: Value = serde_json::from_slice(&wait.wait_with_output().unwrap().stdout).unwrap();
    assert_eq!((&waited["ended"], &waited["status"]), (&json!(true), &json!("done")), "{waited}");

    let mut heard = Vec::new();
    while heard.last() != Some(&"turn".to_string()) {
        let event = next_event(&mut events, |m| m["method"] == "event");
        heard.push(event["params"]["type"].as_str().unwrap().to_string());
    }
    heard.retain(|kind| kind == "status" || kind == "turn");
    assert_eq!(heard, ["status", "status", "turn"]);

    // Stuck is what a parent gets a note about; a finished turn is the child's to tell.
    report(&s, json!({"terminal": t, "state": "blocked", "kind": "permission"}));
    wait_until("a note to the parent", || {
        text(&s, &parent).contains(&format!("<apc>claude ({t}) is blocked (permission)")) // as it said before
    });
}

#[test]
fn records_by_id_come_and_go_and_a_new_viewer_sees_them() {
    let s = Session::new();
    let t = run(&s, &["sleep", "100"]);
    report(&s, json!({"terminal": t, "state": "working"}));
    let record = report(&s, json!({"terminal": t, "state": "working", "id": "build/test", "progress": 40}));
    assert_eq!(record["result"]["terminal"]["records"], json!({"build/test": {"state": "working", "progress": 40}}));
    let mut viewer = Viewer::attach(&s, &t, 80, 24, json!({}));
    viewer.until("the records in the first paint", |v| {
        String::from_utf8_lossy(&v.raw).contains("7501;state=working:id=build/test:progress=40")
    });
    let record = report(&s, json!({"terminal": t, "state": "clear", "id": "build"}));
    assert!(record["result"]["terminal"].get("records").is_none(), "{record}");
    assert_eq!(record["result"]["terminal"]["status"]["state"], "working", "the root record stays");
    let record = report(&s, json!({"terminal": t, "state": "clear"}));
    assert_eq!(
        (&record["result"]["terminal"]["status"], &record["result"]["terminal"]["turn"]),
        (&Value::Null, &json!(1))
    );
}

#[test]
fn a_report_osc_7501_would_not_take_is_refused() {
    let s = Session::new();
    let t = run(&s, &["sleep", "100"]);
    for bad in [
        json!({"state": "busy"}),
        json!({"state": "working", "progress": 101}),
        json!({"state": "blocked", "kind": "coffee"}),
        json!({"state": "done", "message": "two\nlines"}),
        json!({"state": "done", "message": "x".repeat(2049)}),
        json!({"state": "done", "title": "x".repeat(193)}),
        json!({"state": "done", "id": "a//b"}),
        json!({"state": "done", "id": "a:state=error"}),
        json!({"state": "done", "app": "two words"}),
        json!({"state": "done", "source": ""}),
        json!({"state": "done", "source": "My Hook"}),
        json!({"state": "done", "source": "x".repeat(65)}),
        json!({"state": "clear", "source": "terminal"}),
    ] {
        let mut params = bad.clone();
        params["terminal"] = t.as_str().into();
        assert_eq!(report(&s, params)["error"]["data"]["kind"], "invalid_params", "{bad}");
    }
    assert_eq!(get(&s, &t)["reported"], false);
    s.json(&["kill", &t]);
    let late = report(&s, json!({"terminal": t, "state": "done"}));
    assert_eq!(late["error"]["data"]["kind"], "finished", "{late}");
}

#[test]
fn a_hook_reports_on_the_terminal_it_runs_in() {
    let s = Session::new();
    let body = format!("{BIN} report blocked --kind question --message 'which one?' --app claude; exec sleep 100");
    let t = run(&s, &["sh", "-c", &body]);
    wait_until("the report", || get(&s, &t)["status"]["state"] == "blocked");
    assert_eq!(
        get(&s, &t)["status"],
        json!({"state": "blocked", "kind": "question", "app": "claude", "msg": "which one?"})
    );
    assert_eq!(s.json(&["report", "idle", "--terminal", &t])["terminal"]["status"]["state"], "idle");
    let (_, err) = s.err(&["report", "idle"]);
    assert_eq!(err["error"]["kind"], "needs_target", "outside a terminal it must say which");
}

#[test]
fn a_report_reaches_a_terminal_on_another_machine() {
    let rohan = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.json(&["machine", "add", "rohan"]);
    let t = run(&rohan, &["sleep", "100"]);
    let address = format!("rohan/{t}");
    let record = report(&s, json!({"terminal": address, "state": "working"}));
    assert_eq!(
        (&record["result"]["terminal"]["address"], &record["result"]["terminal"]["status"]["state"]),
        (&json!(address), &json!("working"))
    );
    assert_eq!(get(&rohan, &t)["status"]["state"], "working");
}

#[test]
fn a_weak_report_never_overrules_the_agent_and_an_old_one_changes_nothing() {
    let s = Session::new();
    let t = run(&s, &["sh", "-c", &script(&s, "w go; r state=working; exec sleep 100")]);
    let say = |state: &str, source: &str, extra: Value| {
        let mut params = json!({"terminal": t, "state": state, "source": source});
        params.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let r = report(&s, params)["result"].clone();
        (r["applied"].as_bool().unwrap(), r["terminal"]["status"]["state"].clone(), r["terminal"]["status_by"].clone())
    };
    let weak = || json!({"weak": true});
    // Nothing better is known: what a client reads off the screen counts.
    assert_eq!(say("idle", "screen", weak()), (true, json!("idle"), json!("screen")));
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": t}));
    touch(&s, "go");
    let event = next_event(&mut events, |m| m["params"]["type"] == "status");
    assert_eq!(event["params"]["data"]["status_by"], "terminal", "the agent's own word: {event}");
    assert_eq!(say("idle", "screen", weak()), (false, json!("working"), json!("terminal")));
    assert_eq!(say("clear", "screen", weak()), (false, json!("working"), json!("terminal")));
    assert_eq!(say("done", "hook", json!({"seq": 5})), (true, json!("done"), json!("hook")));
    assert_eq!(say("idle", "screen", weak()), (false, json!("done"), json!("hook")));
    // Late ones of the same source; another source counts for itself.
    assert_eq!(say("working", "hook", json!({"seq": 5})), (false, json!("done"), json!("hook")));
    assert_eq!(say("working", "hook", json!({"seq": 4})), (false, json!("done"), json!("hook")));
    assert_eq!(say("error", "other", json!({"seq": 1})), (true, json!("error"), json!("other")));
    assert_eq!(get(&s, &t)["turn"], 1, "refused reports are no turns");
    // A source takes back only its own word.
    assert_eq!(say("clear", "hook", json!({})), (false, json!("error"), json!("other")));
    assert_eq!(say("clear", "other", json!({})), (true, Value::Null, Value::Null));
    assert_eq!(say("working", "screen", weak()), (true, json!("working"), json!("screen")));
}

#[test]
fn a_weak_report_does_not_hide_a_dialog_and_a_clear_of_nothing_is_no_report() {
    let s = Session::new();
    let t =
        run(&s, &["sh", "-c", &script(&s, "w go; r state=blocked:kind=permission:id=startup/trust; exec sleep 100")]);
    let say = |params: Value| {
        let mut all = json!({"terminal": t, "weak": true});
        all.as_object_mut().unwrap().extend(params.as_object().unwrap().clone());
        report(&s, all)["result"]["applied"].clone()
    };
    assert_eq!(say(json!({"state": "clear"})), false);
    assert_eq!(get(&s, &t)["reported"], false, "still a plain program");
    touch(&s, "go");
    wait_until("the dialog", || get(&s, &t)["records"]["startup/trust"]["state"] == "blocked");
    assert_eq!(say(json!({"state": "idle", "source": "screen"})), false);
    assert_eq!(get(&s, &t)["status"], Value::Null, "the dialog still speaks for it");
}

#[test]
fn a_source_clears_its_records_and_leaves_those_of_others() {
    let s = Session::new();
    let t = run(&s, &["sleep", "100"]);
    for (id, source) in [("", "hook"), ("build", "hook"), ("build/test", "ci"), ("lint", "hook")] {
        report(&s, json!({"terminal": t, "state": "working", "id": id, "source": source}));
    }
    let one = report(&s, json!({"terminal": t, "state": "clear", "id": "build", "source": "hook"}));
    let ids = |r: &Value| r["result"]["terminal"]["records"].as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(ids(&one), ["build/test", "lint"]);
    let all = report(&s, json!({"terminal": t, "state": "clear", "source": "hook"}));
    assert_eq!((ids(&all), &all["result"]["terminal"]["status"]), (vec!["build/test".to_string()], &Value::Null));
}

#[test]
fn the_shell_back_in_front_forgets_who_reported_and_how_far() {
    let mut s = Session::new();
    s.env.push(("APC_FOREGROUND_MS".into(), "30".into()));
    let t = run(&s, &["/bin/sh", "-i"]);
    s.json(&["send", &t, "sleep 100"]);
    let front = |name: &str| {
        wait_until(&format!("{name} in front"), || {
            get(&s, &t)["foreground"]["name"].as_str().is_some_and(|n| n.contains(name))
        })
    };
    front("sleep");
    for (state, seq) in [("working", 8), ("clear", 9)] {
        let r = report(&s, json!({"terminal": t, "state": state, "source": "hook", "seq": seq}));
        assert_eq!(r["result"]["applied"], true, "{r}");
    }
    let first = || {
        report(&s, json!({"terminal": t, "state": "working", "source": "hook", "seq": 1}))["result"]["applied"].clone()
    };
    assert_eq!(first(), false);
    s.json(&["keys", &t, "ctrl+c"]);
    front("sh");
    wait_until("the next agent's hook starts over", || first() == true);
}

/// A shell script with `p <report>` to send OSC 9;4, and what [`script`] has.
fn progressing(s: &Session, body: &str) -> String {
    script(s, &format!("p(){{ printf '\\033]9;4;%s\\007' \"$1\"; }}; {body}"))
}

#[test]
fn progress_is_in_the_record_and_in_events_until_its_program_is_over() {
    let mut s = Session::new();
    s.env.push(("APC_FOREGROUND_MS".into(), "30".into()));
    let t = run(&s, &["sh", "-i"]);
    assert_eq!(get(&s, &t).get("progress"), Some(&Value::Null));
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": t}));
    let mut event = || next_event(&mut events, |m| m["params"]["type"] == "progress")["params"]["data"].clone();

    let body = "p '1;40'; w error; p '2;40'; w spin; p 3; w pause; printf '\\033]9;4;4;2'; w half; printf '50\\007'; \
                w remove; p 0; w count; i=0; while [ $i -lt 99 ]; do i=$((i+1)); p \"1;$i\"; done; w end";
    let program = executable(&s, &format!("#!/bin/sh\n{}", progressing(&s, body)));
    s.json(&["send", &t, &program]);
    let first = json!({"state": "normal", "percent": 40, "raw": "4;1;40"});
    assert_eq!(event(), first);
    let now = get(&s, &t);
    assert_eq!(now["progress"], first);
    assert_eq!((&now["status"], &now["reported"]), (&Value::Null, &json!(false)), "it is no status: {now}");
    for (step, want) in [
        ("error", json!({"state": "error", "percent": 40, "raw": "4;2;40"})),
        ("spin", json!({"state": "indeterminate", "raw": "4;3"})),
        ("pause", Value::Null),
        ("half", json!({"state": "paused", "raw": "4;4;250"})),
        ("remove", json!({"state": "none", "raw": "4;0"})),
    ] {
        touch(&s, step);
        if step != "pause" {
            assert_eq!(event(), want, "{step}");
            assert_eq!(get(&s, &t)["progress"], want, "{step}");
        }
    }
    touch(&s, "count");
    while event() != json!({"state": "normal", "percent": 99, "raw": "4;1;99"}) {}
    touch(&s, "end");
    assert_eq!(event(), json!({"state": "none", "raw": ""}), "the shell is in front again");
    assert_eq!(get(&s, &t)["progress"], Value::Null);

    let t = run(&s, &["sh", "-c", &progressing(&s, "p '1;5'; w exit")]);
    wait_until("progress", || get(&s, &t)["progress"]["percent"] == 5);
    // A planned restart loses nothing of it.
    s.json(&["server", "restart"]);
    assert_eq!(get(&s, &t)["progress"], json!({"state": "normal", "percent": 5, "raw": "4;1;5"}));
    touch(&s, "exit");
    wait_until("the end", || get(&s, &t)["state"] == "finished");
    assert_eq!(get(&s, &t)["progress"], Value::Null);
}

#[test]
fn progress_on_another_machine_shows_here() {
    let rohan = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.json(&["machine", "add", "rohan"]);
    let t = run(
        &s,
        &[
            "--on",
            "rohan",
            "sh",
            "-c",
            &progressing(&rohan, "w go; p '1;-1'; w stop; p '0;0'; w reset; printf '\\033c'; w exit"),
        ],
    );
    let mut events = s.connect();
    let here = |s: &Session| {
        let snapshot = s.connect().call(1, "events.subscribe", json!({"terminal": t}));
        snapshot["result"]["terminals"][0]["progress"].clone()
    };
    events.call(1, "events.subscribe", json!({"terminal": t}));
    let mut event = || next_event(&mut events, |m| m["params"]["type"] == "progress")["params"]["data"].clone();
    let sentinel = json!({"state": "normal", "raw": "4;1;-1"});
    let removed = json!({"state": "none", "raw": "4;0;0"});
    for (step, want, record) in [
        ("go", &sentinel, &sentinel),
        ("stop", &removed, &removed),
        ("reset", &json!({"state": "none", "raw": ""}), &Value::Null),
    ] {
        touch(&rohan, step);
        assert_eq!(event(), *want);
        assert_eq!(here(&s), *record, "the record here");
        assert_eq!(get(&s, &t)["progress"], *record, "and there");
    }
}
