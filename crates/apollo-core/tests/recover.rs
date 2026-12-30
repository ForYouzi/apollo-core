#![cfg(unix)] // Windows: tests/windows/recover.rs
//! A client decides how a kept terminal comes back: recovery by hand, parking, and its lifetime.

mod common;

use common::*;
use serde_json::{Value, json};
use std::io::Write;
use std::path::PathBuf;

fn started(config: &str) -> Session {
    let s = Session::new();
    configure(&s, config);
    s.json(&["server", "start"]);
    s
}

fn configure(s: &Session, config: &str) {
    let path = s.root.join("config/apollo-core/config.toml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("shell = ['/bin/sh']\n{config}")).unwrap();
}

fn ok(s: &Session, method: &str, params: Value) -> Value {
    let reply = s.connect().call(1, method, params);
    assert!(reply["result"].is_object(), "{method}: {reply}");
    reply["result"].clone()
}

/// The `data` of its error.
fn fails(s: &Session, method: &str, params: Value) -> Value {
    let reply = s.connect().call(1, method, params);
    assert!(reply["error"].is_object(), "{method}: {reply}");
    reply["error"]["data"].clone()
}

/// A kept terminal that shows `old-text`; `more` goes into its run.
fn kept(s: &Session, recovery: &str, more: Value) -> String {
    let mut params = json!({"argv": ["sh", "-c", "echo old-text; exec sleep 300"], "keep": true, "recovery": recovery});
    params.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    let t = ok(s, "terminal.run", params)["address"].as_str().unwrap().to_string();
    wait_until("its first output", || text(s, &t).contains("old-text"));
    t
}

fn pid(s: &Session, t: &str) -> Option<i64> {
    get(s, t)["pid"].as_i64()
}

fn signal(pid: i64, signal: i32) {
    assert_eq!(unsafe { libc::kill(pid as i32, signal) }, 0);
}

fn holder(s: &Session) -> i64 {
    s.json(&["server", "status"])["holder"]["pid"].as_i64().unwrap()
}

/// Its program dies by a signal; a manual one waits then.
fn lose(s: &Session, t: &str) {
    signal(pid(s, t).unwrap(), libc::SIGTERM);
    wait_until("its loss", || get(s, t)["waiting"] == true);
}

/// Core and holder at once, like a power loss.
fn crash(s: &Session) {
    let status = s.json(&["server", "status"]);
    signal(status["pid"].as_i64().unwrap(), libc::SIGKILL);
    signal(status["holder"]["pid"].as_i64().unwrap(), libc::SIGKILL);
    wait_until("core gone", || !s.connect_ok());
}

fn saved(s: &Session, t: &str) -> Value {
    let file = std::fs::read(s.root.join("state/apollo-core/test/terminals.json")).unwrap();
    let id = apollo_core::terminals::parse_id(t).unwrap().to_string();
    serde_json::from_slice::<Value>(&file).unwrap()["terminals"][id].clone()
}

/// Core keeps no command to resume for root.
fn root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

fn set_resume(s: &Session, t: &str) {
    if !root() {
        let argv = ["sh", "-c", "echo resumed-text; exec sleep 300"];
        ok(s, "terminal.resume", json!({"terminal": t, "argv": argv, "how": "direct"}));
    }
}

fn resumed(s: &Session, t: &str) {
    wait_until("the resume command", || root() || text(s, t).contains("resumed-text"));
}

/// A program that adds a line to `starts` each time it is started.
fn counted(s: &Session) -> (Value, impl Fn() -> usize) {
    let file = s.root.join("starts");
    let argv = json!(["sh", "-c", format!("echo started >> {}; exec sleep 300", file.display())]);
    (argv, move || std::fs::read_to_string(&file).unwrap_or_default().lines().count())
}

#[test]
fn a_manual_terminal_waits_after_every_loss_until_somebody_recovers_it() {
    std::thread::scope(|scope| {
        for loss in ["crash", "stop", "signal", "holder"] {
            scope.spawn(move || {
                let s = started("");
                let t = kept(&s, "manual", json!({"name": "kept", "labels": {"app": "x"}}));
                set_resume(&s, &t);
                let auto = kept(&s, "auto", json!({}));
                let was = pid(&s, &auto);
                let mut events = s.connect();
                events.call(1, "events.subscribe", json!({"terminal": t}));
                match loss {
                    "crash" => crash(&s),
                    "stop" => drop(s.json(&["server", "stop"])),
                    "signal" => {
                        lose(&s, &t);
                        signal(was.unwrap(), libc::SIGTERM);
                    }
                    _ => signal(holder(&s), libc::SIGKILL),
                }
                // Core brings both back in the same pass, or only this one.
                wait_until("the automatic one", || pid(&s, &auto).is_some_and(|now| Some(now) != was));
                let r = get(&s, &t);
                assert_eq!(
                    (&r["waiting"], &r["recovery"], &r["state"], &r["keep"]),
                    (&json!(true), &json!("manual"), &json!("live"), &json!(true)),
                    "{loss}: {r}"
                );
                assert_eq!((&r["pid"], &r["name"], &r["labels"]), (&Value::Null, &json!("kept"), &json!({"app": "x"})));
                assert_eq!(ok(&s, "terminal.list", json!({"labels": {"app": "x"}}))["terminals"][0]["waiting"], true);
                if matches!(loss, "signal" | "holder") {
                    let lost = next_event(&mut events, |e| e["params"]["type"] == "lost");
                    assert_eq!(lost["params"]["data"]["waiting"], true);
                }

                let was = pid(&s, &auto);
                s.json(&["server", "stop"]);
                wait_until("the automatic one again", || pid(&s, &auto).is_some_and(|now| Some(now) != was));
                assert_eq!(get(&s, &t)["waiting"], true, "{loss}: another start of core changes nothing");
                let r = s.json(&["recover", "kept"]);
                assert_eq!((&r["address"], &r["waiting"]), (&json!(t), &json!(false)));
                assert!(r["pid"].is_number() && r["reason"].is_null(), "{r}");
                resumed(&s, &t);
            });
        }
    });
}

#[test]
fn recover_starts_what_the_caller_says_where_it_says() {
    let s = started("");
    let folder = |name: &str| -> PathBuf {
        let dir = s.root.join(name);
        std::fs::create_dir(&dir).unwrap();
        std::fs::canonicalize(dir).unwrap()
    };
    let (home, other) = (folder("home"), folder("other"));
    let t = kept(&s, "manual", json!({"cwd": home, "env": {"ONE": "1", "TWO": "old"}}));
    set_resume(&s, &t);
    lose(&s, &t);
    let argv = json!(["sh", "-c", "echo \"in $(pwd -P) with $ONE $TWO\"; exec sleep 300"]);
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": t}));
    let recover = json!({"terminal": t, "argv": argv, "cwd": other, "env": {"TWO": "2"}});
    let r = ok(&s, "terminal.recover", recover);
    assert_eq!((&r["argv"], &r["cwd"]), (&argv, &json!(other)));
    next_event(&mut events, |e| e["params"]["type"] == "waiting" && e["params"]["data"] == json!({"waiting": false}));
    next_event(&mut events, |e| e["params"]["type"] == "restarted" && e["params"]["data"]["waiting"] == false);
    wait_until("its output", || text(&s, &t).contains(&format!("in {} with 1 2", other.display())));

    lose(&s, &t);
    ok(&s, "terminal.recover", json!({"terminal": t, "line": "echo \"line $TWO\"; exec sleep 300"}));
    wait_until("the line, with what was said before", || text(&s, &t).contains("line 2"));

    // Its command set before is still what comes when nothing is said.
    lose(&s, &t);
    ok(&s, "terminal.recover", json!({"terminal": t, "cwd": home}));
    resumed(&s, &t);
    assert_eq!(get(&s, &t)["cwd"], json!(home));
}

#[test]
fn a_recovery_that_fails_leaves_the_terminal_waiting_as_it_was() {
    let s = started("");
    let t = kept(&s, "manual", json!({"env": {"ONE": "1"}}));
    set_resume(&s, &t);
    lose(&s, &t);
    let was = get(&s, &t);
    let gone = s.root.join("gone");
    let file = s.root.join("config/apollo-core/config.toml");
    for folder in [&gone, &file] {
        let error = fails(&s, "terminal.recover", json!({"terminal": t, "cwd": folder}));
        assert_eq!((&error["kind"], &error["cause"]), (&json!("spawn_failed"), &json!("no_folder")));
    }
    let (_, error) = s.err(&["recover", &t, "--cwd", gone.to_str().unwrap()]);
    assert_eq!(error["error"]["cause"], "no_folder", "{error}");
    for bad in [json!({"cwd": "here"}), json!({"argv": ["sh"], "line": "sh"})] {
        let mut params = json!({"terminal": t});
        params.as_object_mut().unwrap().extend(bad.as_object().unwrap().clone());
        assert_eq!(fails(&s, "terminal.recover", params)["kind"], "invalid_params");
    }
    assert_eq!(get(&s, &t), was, "nothing changed");

    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": t}));
    let nothing = json!({"terminal": t, "argv": ["no-such-program"], "env": {"ONE": "2"}, "screen": false});
    let error = fails(&s, "terminal.recover", nothing);
    assert_eq!(error["kind"], "spawn_failed");
    assert!(error["cause"].is_string(), "{error}");
    next_event(&mut events, |e| e["params"]["type"] == "waiting" && e["params"]["data"] == json!({"waiting": true}));
    assert_eq!(get(&s, &t), was, "a failed start is taken back");
    assert_eq!(saved(&s, &t)["restart_env"], json!({"ONE": "1"}));
    let shown = text(&s, &t);
    assert!(shown.contains("old-text"), "its old screen too");
    fails(&s, "terminal.recover", json!({"terminal": t, "argv": ["no-such-program"], "screen": true}));
    assert_eq!(text(&s, &t), shown);
    s.json(&["recover", &t]);
    resumed(&s, &t);
}

#[test]
fn the_caller_or_else_the_setting_decides_about_the_old_screen() {
    for (setting, asked, shown) in
        [(false, None, false), (true, None, true), (false, Some(true), true), (true, Some(false), false)]
    {
        let s = started(&format!("restore_screen = {setting}\n"));
        let t = kept(&s, "manual", json!({}));
        lose(&s, &t);
        assert!(text(&s, &t).contains("old-text"), "it can be read while it waits");
        let mut params = json!({"terminal": t, "argv": ["sh", "-c", "echo new-text; exec sleep 300"]});
        if let Some(asked) = asked {
            params["screen"] = asked.into();
        }
        ok(&s, "terminal.recover", params);
        wait_until("new output", || text(&s, &t).contains("new-text"));
        let text = text(&s, &t);
        assert_eq!(text.contains("old-text"), shown, "setting {setting}, asked {asked:?}: {text:?}");
        // What was left out never comes back later either, not even after a crash that saves nothing.
        if !shown {
            crash(&s);
            assert_eq!(get(&s, &t)["waiting"], true);
            ok(&s, "terminal.recover", json!({"terminal": t, "screen": true}));
            assert!(!common::text(&s, &t).contains("old-text"));
        }
    }
}

#[test]
fn what_a_power_loss_leaves_of_a_screen_stays_until_a_recovered_program_runs() {
    let mut s = Session::new();
    s.env.push(("APC_SCREENS_MS".into(), "30".into())); // saved while it runs, otherwise each minute
    configure(&s, "restore_screen = true\n");
    s.json(&["server", "start"]);
    let t = kept(&s, "manual", json!({}));
    // What would be left of it now.
    let saved = || {
        let file = s.root.join(format!("state/apollo-core/test/screens/{t}-live.snap"));
        let bytes = std::fs::read(file).unwrap_or_default();
        let screen = bytes.get(16..).and_then(|bytes| ghostty_vt::Terminal::restore(bytes, 1 << 20));
        screen.map(|screen| screen.plain_text()).unwrap_or_default()
    };
    wait_until("its screen is saved", || saved().contains("old-text"));
    crash(&s);
    assert!(text(&s, &t).contains("old-text"), "it can be read while it waits");
    let read = ok(&s, "terminal.read", json!({"terminal": t}));
    assert_eq!(read["complete"], false, "it may have printed more since: {read}");
    fails(&s, "terminal.recover", json!({"terminal": t, "argv": ["no-such-program"], "screen": false}));
    assert!(text(&s, &t).contains("old-text"));
    let argv = json!(["sh", "-c", "echo new-text; exec sleep 300"]);
    ok(&s, "terminal.recover", json!({"terminal": t, "argv": argv}));
    wait_until("both", || text(&s, &t).contains("old-text") && text(&s, &t).contains("new-text"));
    wait_until("both are saved", || saved().contains("old-text") && saved().contains("new-text"));

    crash(&s);
    assert!(text(&s, &t).contains("old-text"));
    ok(&s, "terminal.recover", json!({"terminal": t, "argv": argv, "screen": false}));
    wait_until("only the new one", || saved().contains("new-text") && !saved().contains("old-text"));
    crash(&s);
    assert!(!text(&s, &t).contains("old-text"), "what was left out never comes back");
}

#[test]
fn cleared_text_comes_back_neither_after_parking_nor_after_a_recovery() {
    let mut s = Session::new();
    s.env.push(("APC_SCREENS_MS".into(), "30".into()));
    configure(&s, "restore_screen = true\n");
    s.json(&["server", "start"]);
    let argv = json!(["sh", "-c", "echo old-text; while read -r line; do echo \"got-$line\"; done"]);
    let kept = || kept(&s, "manual", json!({"argv": argv}));
    let (parked, lost, failed) = (kept(), kept(), kept());
    let all = [&parked, &lost, &failed];
    for t in all {
        s.json(&["send", t, "again"]);
        wait_until("a second line", || text(&s, t).contains("got-again"));
        assert_eq!(s.json(&["clear", t])["cleared"], true);
    }
    ok(&s, "terminal.park", json!({"terminals": [parked]}));
    fails(&s, "terminal.recover", json!({"terminal": parked, "argv": ["no-such-program"]}));
    crash(&s);
    for t in all {
        assert_eq!(get(&s, t)["waiting"], true);
        assert!(!text(&s, t).contains("old-text"), "{t} while it waits");
        fails(&s, "terminal.recover", json!({"terminal": t, "argv": ["no-such-program"], "screen": t == &failed}));
        ok(&s, "terminal.recover", json!({"terminal": t, "screen": true}));
        assert!(!text(&s, t).contains("old-text"), "{t} once it runs");
    }
}

#[test]
fn two_recoveries_at_once_start_one_program() {
    let s = started("");
    let t = kept(&s, "manual", json!({}));
    let (argv, starts) = counted(&s);
    lose(&s, &t);
    let recover = json!({"terminal": t, "argv": argv});
    // One is on its way: its holder doesn't answer yet.
    let holder = holder(&s);
    signal(holder, libc::SIGSTOP);
    let (first, second) = std::thread::scope(|scope| {
        let first = scope.spawn(|| s.connect().call(1, "terminal.recover", recover.clone()));
        wait_until("the first has it", || get(&s, &t)["waiting"] == false);
        let second = s.connect().call(1, "terminal.recover", recover.clone());
        let parked = s.connect().call(1, "terminal.park", json!({"terminals": [t]}));
        signal(holder, libc::SIGCONT);
        assert_eq!(parked["error"]["data"]["kind"], "refused", "{parked}");
        (first.join().unwrap(), second)
    });
    assert!(first["result"]["pid"].is_number(), "{first}");
    assert_eq!(second["error"]["data"]["kind"], "refused", "{second}");
    assert_eq!(fails(&s, "terminal.recover", recover.clone())["kind"], "refused", "it has a program");
    wait_until("the program", || starts() == 1);

    lose(&s, &t);
    let answers: Vec<Value> = std::thread::scope(|scope| {
        let calls: Vec<_> =
            (0..8).map(|_| scope.spawn(|| s.connect().call(1, "terminal.recover", recover.clone()))).collect();
        calls.into_iter().map(|call| call.join().unwrap()).collect()
    });
    assert_eq!(answers.iter().filter(|r| r["result"].is_object()).count(), 1, "{answers:?}");
    assert_eq!(answers.iter().filter(|r| r["error"]["data"]["kind"] == "refused").count(), 7, "{answers:?}");
    wait_until("the second program", || starts() >= 2);
    assert_eq!(starts(), 2);
}

#[test]
fn a_crash_during_a_recovery_loses_nothing_and_starts_nothing_twice() {
    for holder_lives in [false, true] {
        let s = started("");
        let t = kept(&s, "manual", json!({"name": "kept"}));
        set_resume(&s, &t);
        lose(&s, &t);
        let was = get(&s, &t);
        let (argv, starts) = counted(&s);
        let holder = holder(&s);
        signal(holder, libc::SIGSTOP);
        let request = json!({"jsonrpc": "2.0", "id": 1, "method": "terminal.recover",
            "params": {"terminal": t, "argv": argv, "cwd": s.root, "screen": false}});
        let mut conn = s.connect();
        writeln!(conn.writer, "{request}").unwrap();
        wait_until("the claim is saved", || saved(&s, &t)["holder"].is_string());
        let core = s.json(&["server", "status"])["pid"].as_i64().unwrap();
        signal(core, libc::SIGKILL);
        signal(holder, if holder_lives { libc::SIGCONT } else { libc::SIGKILL });
        wait_until("core gone", || !s.connect_ok());
        // Whether the holder got the order before core died is nobody's promise. If it did, the
        // next core finds that program; if not, it never comes.
        if holder_lives && get(&s, &t)["pid"].is_number() {
            assert_eq!(get(&s, &t)["waiting"], false);
            assert_eq!(fails(&s, "terminal.recover", json!({"terminal": t}))["kind"], "refused");
            wait_until("the program", || starts() == 1);
        } else {
            assert_eq!(get(&s, &t), was);
            assert!(text(&s, &t).contains("old-text"));
            s.json(&["recover", &t]);
            resumed(&s, &t);
            assert_eq!(starts(), 0);
        }
    }
}

#[test]
fn a_waiting_terminal_says_so_and_ends_with_kill_or_rm() {
    let s = started("");
    let t = kept(&s, "manual", json!({}));
    lose(&s, &t);
    let mut conn = framed::Framed::open(&s);
    for (method, mut params) in [
        ("terminal.send", json!({"text": "hello"})),
        ("terminal.keys", json!({"keys": ["enter"]})),
        ("terminal.attach", json!({"cols": 80, "rows": 24})),
        ("terminal.processes", json!({})),
    ] {
        params["terminal"] = t.clone().into();
        let reply = conn.call(method, params);
        assert_eq!(reply["error"]["data"]["kind"], "unavailable", "{method}: {reply}");
        assert!(reply["error"]["message"].as_str().unwrap().contains("waits for terminal.recover"), "{reply}");
    }
    assert_eq!(s.json(&["wait", &t, "--timeout", "5"])["reason"], "exit");
    assert_eq!(s.json(&["ls"])["terminals"][0]["waiting"], true);
    let r = s.json(&["kill", &t]);
    assert_eq!((&r["state"], &r["reason"], &r["waiting"]), (&json!("finished"), &json!("killed"), &json!(false)));
    assert_eq!(fails(&s, "terminal.recover", json!({"terminal": t}))["kind"], "finished");

    let t = kept(&s, "manual", json!({}));
    assert_eq!(s.err(&["rm", &t]).1["error"]["kind"], "live", "it has a program");
    lose(&s, &t);
    assert_eq!(s.json(&["rm", &t])["removed"], t);
    assert_eq!(s.err(&["get", &t]).1["error"]["kind"], "not_found");
}

#[test]
fn recovery_can_change_while_a_terminal_runs_and_while_it_waits() {
    let s = started("");
    let t = run(&s, &["sleep", "300"]);
    assert_eq!((&get(&s, &t)["recovery"], &get(&s, &t)["waiting"]), (&json!("auto"), &json!(false)));
    let r = s.json(&["keep", &t, "--recovery", "manual"]);
    assert_eq!((&r["keep"], &r["recovery"]), (&json!(true), &json!("manual")));
    assert_eq!(s.json(&["keep", &t])["recovery"], "manual", "what isn't said stays");
    lose(&s, &t);
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": t}));
    ok(&s, "terminal.keep", json!({"terminal": t, "recovery": "auto"}));
    let event = next_event(&mut events, |e| e["params"]["type"] == "keep");
    let now = json!({"keep": true, "recovery": "auto", "waiting": false, "die_with_parent": false});
    assert_eq!(event["params"]["data"], now);
    wait_until("core starts it now", || pid(&s, &t).is_some());

    // Lost and not yet back, because the shell setting is wrong: the client takes over.
    configure(&s, "");
    let config = s.root.join("config/apollo-core/config.toml");
    std::fs::write(&config, "shell = []").unwrap();
    signal(pid(&s, &t).unwrap(), libc::SIGKILL);
    wait_until("lost", || pid(&s, &t).is_none());
    let error = fails(&s, "terminal.recover", json!({"terminal": t}));
    assert_eq!(error["kind"], "refused", "core starts this one: {error}");
    assert_eq!(s.json(&["keep", &t, "--recovery", "manual"])["waiting"], true);
    configure(&s, "");
    assert!(s.json(&["recover", &t])["pid"].is_number());
    assert_eq!(fails(&s, "terminal.keep", json!({"terminal": t}))["kind"], "invalid_params");
}

#[test]
fn a_choice_made_during_a_recovery_counts_when_that_fails() {
    let s = started("");
    let kept = || kept(&s, "manual", json!({}));
    let (auto, dead, back) = (kept(), kept(), kept());
    let holder = holder(&s);
    for t in [&auto, &dead, &back] {
        lose(&s, t);
    }
    signal(holder, libc::SIGSTOP);
    std::thread::scope(|scope| {
        for t in [&auto, &dead, &back] {
            let recover = json!({"terminal": t, "argv": ["no-such-program"]});
            let s = &s;
            scope.spawn(move || s.connect().call(1, "terminal.recover", recover));
            wait_until("it is being started", || get(s, t)["waiting"] == false);
        }
        ok(&s, "terminal.keep", json!({"terminal": auto, "recovery": "auto"}));
        s.json(&["label", &auto, "app=y"]);
        s.json(&["keep", &dead, "--off"]);
        for recovery in ["auto", "manual"] {
            ok(&s, "terminal.keep", json!({"terminal": back, "recovery": recovery}));
        }
        signal(holder, libc::SIGCONT);
    });
    wait_until("core starts it now", || pid(&s, &auto).is_some());
    assert_eq!(get(&s, &auto)["labels"], json!({"app": "y"}));
    assert_eq!(get(&s, &dead)["state"], "finished", "it isn't kept any more");
    let r = get(&s, &back);
    assert_eq!((&r["recovery"], &r["waiting"], &r["pid"]), (&json!("manual"), &json!(true), &Value::Null), "{r}");
}

#[test]
fn a_terminal_recorded_before_there_was_a_choice_comes_back_by_itself() {
    let s = started("");
    let t = kept(&s, "auto", json!({}));
    s.json(&["server", "stop"]);
    let file = s.root.join("state/apollo-core/test/terminals.json");
    let mut state: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    for (_, t) in state["terminals"].as_object_mut().unwrap() {
        let t = t.as_object_mut().unwrap();
        assert!(t.remove("recovery").is_some() && t.remove("waiting").is_some());
    }
    std::fs::write(&file, state.to_string()).unwrap();
    wait_until("it is back", || pid(&s, &t).is_some());
    assert_eq!(get(&s, &t)["recovery"], "auto");
}

#[test]
fn parked_terminals_stay_away_while_the_others_run() {
    let s = started("");
    let manual = kept(&s, "manual", json!({"name": "one", "labels": {"app": "x"}}));
    // It exits by itself when it is asked to: that is no end of the terminal.
    let polite = json!(["sh", "-c", "trap 'exit 0' HUP; echo old-text; while :; do sleep 0.02; done"]);
    let auto = kept(&s, "auto", json!({"argv": polite}));
    let other = kept(&s, "auto", json!({}));
    let loose = run(&s, &["sleep", "300"]);
    for t in [&manual, &auto] {
        set_resume(&s, t);
    }
    let pids = || [&manual, &auto, &other, &loose].map(|t| pid(&s, t));
    let was = pids();
    // What is in front is read on a clock of its own.
    let facts = || {
        let mut r = get(&s, &manual);
        r.as_object_mut().unwrap().remove("foreground");
        r
    };
    let before = facts();
    let park = |terminals: Value| s.connect().call(1, "terminal.park", json!({"terminals": terminals}));
    assert_eq!(park(json!([manual, auto, loose]))["error"]["data"]["kind"], "refused");
    assert_eq!(park(json!([manual, "t99"]))["error"]["data"]["kind"], "not_found");
    assert_eq!(park(json!([]))["error"]["data"]["kind"], "invalid_params");
    assert_eq!((pids(), facts()), (was, before), "nothing was touched");

    let parked = park(json!([manual, auto, auto]));
    let parked = parked["result"]["terminals"].as_array().unwrap_or_else(|| panic!("{parked}"));
    assert_eq!(parked.len(), 2);
    for r in parked {
        assert_eq!((&r["waiting"], &r["reason"], &r["pid"]), (&json!(true), &json!("parked"), &Value::Null), "{r}");
        assert!(text(&s, r["address"].as_str().unwrap()).contains("old-text"));
    }
    assert_eq!((&parked[0]["name"], &parked[0]["labels"]), (&json!("one"), &json!({"app": "x"})));
    assert!(!pid_alive(was[0].unwrap()) && !pid_alive(was[1].unwrap()));
    assert_eq!((pid(&s, &other), pid(&s, &loose)), (was[2], was[3]));

    // Core brings back what is lost, and leaves what is parked.
    signal(was[2].unwrap(), libc::SIGTERM);
    wait_until("the lost one", || pid(&s, &other).is_some_and(|now| Some(now) != was[2]));
    assert_eq!((pid(&s, &manual), pid(&s, &auto)), (None, None));
    s.json(&["recover", &manual]);
    resumed(&s, &manual);
    ok(&s, "terminal.park", json!({"terminals": [manual]}));

    let running = (pid(&s, &other), pid(&s, &loose));
    s.json(&["server", "restart"]);
    wait_until("the automatic one, by itself", || pid(&s, &auto).is_some());
    resumed(&s, &auto);
    assert_eq!(get(&s, &manual)["waiting"], true);
    assert_eq!((pid(&s, &other), pid(&s, &loose)), running);
    s.json(&["recover", &manual]);
    resumed(&s, &manual);
}

#[test]
fn one_that_already_lost_its_program_is_parked_too() {
    let s = started("");
    let t = kept(&s, "manual", json!({}));
    lose(&s, &t);
    assert_eq!(get(&s, &t)["reason"], "signaled");
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": t}));
    let parked = ok(&s, "terminal.park", json!({"terminals": [t]}));
    assert_eq!(
        (&parked["terminals"][0]["waiting"], &parked["terminals"][0]["reason"]),
        (&json!(true), &json!("parked"))
    );
    next_event(&mut events, |e| e["params"]["type"] == "lost" && e["params"]["data"]["reason"] == "parked");
    // Not even `auto` starts it before core starts again.
    let auto = kept(&s, "auto", json!({}));
    let was = pid(&s, &auto);
    assert_eq!(ok(&s, "terminal.keep", json!({"terminal": t, "recovery": "auto"}))["waiting"], true);
    signal(was.unwrap(), libc::SIGTERM);
    wait_until("a lost one", || pid(&s, &auto).is_some_and(|now| Some(now) != was));
    assert_eq!(get(&s, &t)["waiting"], true);
    s.json(&["server", "restart"]);
    wait_until("the parked one, at the start", || pid(&s, &t).is_some());
}

#[test]
fn parking_leaves_a_program_alone_that_was_recovered_before_the_last_one_ended() {
    let s = started("");
    let hurt = s.root.join("hurt");
    let new = format!("trap 'touch {}' HUP TERM; echo ready; while :; do sleep 0.02; done", hurt.display());
    let stubborn = json!(["sh", "-c", "trap '' HUP TERM; echo old-text; while :; do sleep 0.02; done"]);
    // It says something only if the other one is still to be ended when the new one is ready: about
    // a second. A machine too slow for that now gets another try.
    let in_time = (0..20).any(|_| {
        let (quick, slow) = (kept(&s, "manual", json!({})), kept(&s, "manual", json!({"argv": stubborn})));
        let mut events = s.connect();
        events.call(1, "events.subscribe", json!({"terminal": quick}));
        let in_time = std::thread::scope(|scope| {
            let parking = scope.spawn(|| ok(&s, "terminal.park", json!({"terminals": [quick, slow]})));
            next_event(&mut events, |e| e["params"]["type"] == "lost");
            ok(&s, "terminal.recover", json!({"terminal": quick, "argv": ["sh", "-c", new]}));
            wait_until("its traps are set", || text(&s, &quick).contains("ready"));
            let in_time = pid(&s, &slow).is_some();
            let parked = parking.join().unwrap();
            assert_eq!(parked["terminals"][1]["waiting"], true, "{parked}");
            in_time
        });
        assert!(pid(&s, &quick).is_some() && !hurt.exists());
        in_time
    });
    assert!(in_time, "the other one never outlived the start of the new one");
}

#[test]
fn a_crash_while_parking_leaves_no_program_that_would_not_end() {
    let s = started("");
    // Python: macOS hides the environment of its own programs, by which a lost one is found.
    let asked = s.root.join("asked");
    let program = format!(
        "import signal, time\nsignal.signal(signal.SIGTERM, signal.SIG_IGN)\n\
         signal.signal(signal.SIGHUP, lambda *_: open({asked:?}, 'w').close())\n\
         print('old-text', flush=True)\nfor _ in range(3000): time.sleep(0.02)"
    );
    let t = kept(&s, "manual", json!({"argv": ["python3", "-c", program]}));
    let status = s.json(&["server", "status"]);
    let was = pid(&s, &t).unwrap();
    let mut conn = s.connect();
    let request = json!({"jsonrpc": "2.0", "id": 1, "method": "terminal.park", "params": {"terminals": [t]}});
    writeln!(conn.writer, "{request}").unwrap();
    wait_until("it is asked to end", || asked.exists());
    signal(status["pid"].as_i64().unwrap(), libc::SIGKILL);
    signal(status["holder"]["pid"].as_i64().unwrap(), libc::SIGKILL);
    wait_until("core gone", || !s.connect_ok());

    let r = get(&s, &t);
    assert_eq!((&r["waiting"], &r["reason"]), (&json!(true), &json!("parked")), "{r}");
    ok(&s, "terminal.recover", json!({"terminal": t}));
    assert!(!pid_alive(was), "it ends before another starts");
}

#[test]
fn a_crash_while_parking_loses_no_terminal() {
    let s = started("");
    // Asked to end, it takes its time, and then exits with a code: at any other time that is final.
    let slow =
        script(&s, "trap '' TERM; trap 'touch asked; w go; exit 3' HUP; echo old-text; while :; do w never; done");
    let slow = slow.replace("touch asked", &format!("touch {}/asked", s.root.display()));
    let ended = kept(&s, "manual", json!({"argv": ["sh", "-c", slow]}));
    let stubborn = json!(["sh", "-c", "trap '' HUP TERM; echo old-text; while :; do sleep 0.02; done"]);
    let ignores = [kept(&s, "manual", json!({"argv": stubborn})), kept(&s, "auto", json!({"argv": stubborn}))];
    let other = kept(&s, "auto", json!({}));
    let was = ignores.each_ref().map(|t| pid(&s, t).unwrap());
    let first = pid(&s, &ended).unwrap();
    let core = s.json(&["server", "status"])["pid"].as_i64().unwrap();
    let request = json!({"jsonrpc": "2.0", "id": 1, "method": "terminal.park",
        "params": {"terminals": [ended, ignores[0], ignores[1]]}});
    let mut conn = s.connect();
    writeln!(conn.writer, "{request}").unwrap();
    wait_until("they are asked to end", || s.root.join("asked").exists());
    signal(core, libc::SIGKILL);
    wait_until("core gone", || !s.connect_ok());
    touch(&s, "go");
    wait_until("it ended while no core ran", || !pid_alive(first));

    assert_eq!(get(&s, &ended)["state"], "live");
    // While the next core still ends those, a client parks another one: that isn't for this start.
    let parked = ok(&s, "terminal.park", json!({"terminals": [other]}));
    assert_eq!(parked["terminals"][0]["waiting"], true, "{parked}");
    wait_until("the next core goes on parking", || was.iter().all(|pid| !pid_alive(*pid)));
    for t in [&ended, &ignores[0]] {
        wait_until("a manual one waits", || get(&s, t)["waiting"] == true);
    }
    wait_until("an automatic one comes back at this start", || pid(&s, &ignores[1]).is_some_and(|pid| pid != was[1]));
    assert_eq!(get(&s, &other)["waiting"], true);
}

/// This core with `rohan` added.
fn with_rohan() -> (Session, Session) {
    let rohan = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.env.push(("APC_RECONNECT_MS".into(), "200".into()));
    s.json(&["machine", "add", "rohan"]);
    (rohan, s)
}

#[test]
fn a_helper_can_be_told_to_outlive_its_parent_here_and_from_afar() {
    let (_rohan, s) = with_rohan();
    for on in [&[][..], &["--on", "rohan"]] {
        let parent = run(&s, &["sleep", "300"]);
        let helper = |more: &[&str]| {
            let args = [&["run", "--bg"], on, more, &["sleep", "300"]].concat();
            as_parent(&s, &parent, &args)["address"].as_str().unwrap().to_string()
        };
        let (placed, hidden, tied) = (helper(&[]), helper(&[]), helper(&["--outlive-parent"]));
        let r = ok(&s, "terminal.keep", json!({"terminal": placed, "outlive_parent": true}));
        assert_eq!((&r["die_with_parent"], &r["keep"], &r["recovery"]), (&json!(false), &json!(false), &json!("auto")));
        let r = ok(&s, "terminal.keep", json!({"terminal": tied, "outlive_parent": false}));
        assert_eq!(r["die_with_parent"], true);
        assert_eq!(s.json(&["keep", &placed])["die_with_parent"], false, "keep says nothing about it");
        s.json(&["kill", &parent]);
        for t in [&hidden, &tied] {
            wait_until("it ends with its parent", || get(&s, t)["state"] == "finished");
        }
        assert!(pid(&s, &placed).is_some());
    }
}

#[test]
fn a_recovered_parent_still_ends_its_helpers_on_another_machine() {
    let (_rohan, s) = with_rohan();
    for recovery in ["manual", "auto"] {
        let parent = kept(&s, recovery, json!({}));
        let helper = |more: &[&str]| {
            let args = [&["run", "--bg", "--on", "rohan"], more, &["sleep", "300"]].concat();
            as_parent(&s, &parent, &args)["address"].as_str().unwrap().to_string()
        };
        let (tied, free) = (helper(&[]), helper(&["--outlive-parent"]));
        let was = pid(&s, &parent);
        signal(was.unwrap(), libc::SIGTERM);
        if recovery == "manual" {
            wait_until("lost", || get(&s, &parent)["waiting"] == true);
            s.json(&["recover", &parent]);
        }
        wait_until("a new shell", || pid(&s, &parent).is_some_and(|now| Some(now) != was));
        assert_eq!(get(&s, &tied)["state"], "live", "the terminal goes on, and so do they");
        s.json(&["kill", &parent]);
        wait_until("it ends with its parent", || get(&s, &tied)["state"] == "finished");
        assert_eq!(get(&s, &free)["state"], "live");
    }
}

#[test]
fn recovery_works_for_terminals_on_another_machine() {
    let (rohan, s) = with_rohan();
    configure(&rohan, "restore_screen = true\n");
    let on = json!({"on": "rohan"});
    let (t, auto) = (kept(&s, "manual", on.clone()), kept(&s, "auto", on));
    let there = t.strip_prefix("rohan/").unwrap();
    set_resume(&s, &t);
    let here = run(&s, &["--keep", "sleep", "300"]);
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": t}));

    let error = fails(&s, "terminal.park", json!({"terminals": [t, here]}));
    assert_eq!(error["kind"], "invalid_params", "one machine at a time");
    assert!(pid(&s, &t).is_some() && pid(&s, &here).is_some());
    let parked = ok(&s, "terminal.park", json!({"terminals": [t, auto]}));
    assert_eq!(parked["terminals"][0]["address"], json!(t));
    assert_eq!((&get(&s, &t)["waiting"], &get(&s, &auto)["waiting"]), (&json!(true), &json!(true)));
    let lost = next_event(&mut events, |e| e["params"]["type"] == "lost");
    assert_eq!(lost["params"]["data"]["waiting"], true);
    // What this core remembers of it has the same field.
    let known = || ok(&s, "terminal.list", json!({}))["terminals"].clone();
    let one = |list: Value| list.as_array().unwrap().iter().find(|r| r["address"] == json!(t)).cloned().unwrap();
    assert_eq!(one(known())["waiting"], true);

    let error = fails(&s, "terminal.recover", json!({"terminal": t, "cwd": rohan.root.join("gone")}));
    assert_eq!((&error["kind"], &error["cause"]), (&json!("spawn_failed"), &json!("no_folder")));
    assert_eq!(s.json(&["recover", &t])["address"], json!(t));
    next_event(&mut events, |e| e["params"]["type"] == "restarted" && e["params"]["data"]["waiting"] == false);
    resumed(&s, &t);
    assert!(text(&rohan, there).contains("old-text"), "that machine's setting decides");
    assert_eq!(fails(&s, "terminal.recover", json!({"terminal": t}))["kind"], "refused");
    let changed = kept(&s, "auto", json!({"on": "rohan"}));
    ok(&s, "terminal.park", json!({"terminals": [changed]}));
    let r = s.json(&["keep", &changed, "--recovery", "manual"]);
    assert_eq!((&r["recovery"], &r["waiting"]), (&json!("manual"), &json!(true)));

    // Core there stops and starts: only then the parked automatic one comes back.
    assert_eq!(get(&s, &auto)["waiting"], true);
    rohan.json(&["server", "stop"]);
    wait_until("the automatic one there", || pid(&rohan, auto.strip_prefix("rohan/").unwrap()).is_some());
    wait_until("the line", || s.json(&["machine", "ls"])["machines"][0]["state"] == "connected");
    wait_until("this core knows", || get(&s, &auto)["waiting"] == false);
    assert_eq!((&get(&s, &t)["waiting"], &get(&s, &changed)["waiting"]), (&json!(true), &json!(true)));
    let (argv, starts) = counted(&rohan);
    let recover = json!({"terminal": t, "argv": argv});
    let answers: Vec<Value> = std::thread::scope(|scope| {
        let calls: Vec<_> =
            (0..4).map(|_| scope.spawn(|| s.connect().call(1, "terminal.recover", recover.clone()))).collect();
        calls.into_iter().map(|call| call.join().unwrap()).collect()
    });
    assert_eq!(answers.iter().filter(|r| r["result"].is_object()).count(), 1, "{answers:?}");
    assert_eq!(answers.iter().filter(|r| r["error"]["data"]["kind"] == "refused").count(), 3, "{answers:?}");
    wait_until("its program", || starts() == 1);
}

#[test]
fn core_says_whether_it_can_keep_a_command_to_resume() {
    use std::os::unix::fs::PermissionsExt;
    let s = started("");
    let says = || {
        (
            ok(&s, "server.status", json!({}))["resume_commands"].clone(),
            ok(&s, "hello", json!({}))["resume_commands"].clone(),
        )
    };
    assert_eq!(says(), (json!(!root()), json!(!root())));
    let state = s.root.join("state/apollo-core/test");
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o750)).unwrap();
    assert_eq!(says(), (json!(false), json!(false)), "others can open its state folder");
}

#[test]
fn kept_terminals_come_along_to_another_machine() {
    let s = Session::new();
    let t = run(&s, &["--keep", "--name", "work", "--cwd", s.root.to_str().unwrap(), "sleep", "100"]);
    let id = s.json(&["server", "status"])["core"]["id"].clone();
    s.json(&["server", "stop"]);
    let core = s.root.join("state/apollo-core/test/core.json");
    let mut identity: Value = serde_json::from_slice(&std::fs::read(&core).unwrap()).unwrap();
    identity["machine_id"] = "the old one".into();
    std::fs::write(&core, identity.to_string()).unwrap();
    s.json(&["server", "start"]);
    assert_ne!(s.json(&["server", "status"])["core"]["id"], id);
    wait_until("it is back", || get(&s, &t)["pid"].is_number());
    assert_eq!(get(&s, &t)["name"], "work");
}
