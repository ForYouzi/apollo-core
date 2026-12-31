//! Core knows which agent runs in a terminal, and reads the screen of one that says nothing itself.
#![cfg(unix)] // The agents are links to sh.

mod common;

use common::*;
use serde_json::{Value, json};

const BY: &str = "apollo.core-screen";

/// A session with a program called `name`, that is a shell.
fn with(name: &str) -> (Session, String) {
    let mut s = Session::new();
    s.env.push(("APC_FOREGROUND_MS".into(), "50".into()));
    s.env.push(("APC_AGENT_GRACE_MS".into(), "0".into()));
    let program = s.root.join(name);
    std::os::unix::fs::symlink("/bin/sh", &program).unwrap();
    (s, program.display().to_string())
}

fn said(s: &Session, t: &str) -> [Value; 2] {
    let t = get(s, t);
    [t["status"]["state"].clone(), t["status_by"].clone()]
}

/// Works, asks, and is done, each time that a file comes.
fn silent(s: &Session) -> String {
    script(
        s,
        "echo 'esc to cancel'; w ask; printf '\\033[2J\\033[Hwaiting for approval\\n'; w end; printf '\\033[2J\\033[H'",
    )
}

#[test]
fn a_silent_agent_is_found_and_has_the_state_that_its_screen_shows() {
    let (s, amp) = with("amp");
    let t = run(&s, &["sh"]);
    let mut conn = s.connect();
    assert_eq!(conn.call(1, "hello", json!({"generation": 2}))["result"]["agents"], true);
    conn.call(2, "events.subscribe", json!({"terminal": t}));
    assert_eq!(get(&s, &t)["agent"], Value::Null, "a shell is no agent, and the field is there");

    std::fs::write(s.root.join("line"), silent(&s)).unwrap();
    s.json(&["send", &t, &format!("{amp} {}", s.root.join("line").display())]);
    wait_until("the agent", || get(&s, &t)["agent"]["kind"] == "amp");
    let agent = get(&s, &t)["agent"].clone();
    assert_eq!(agent["pid"], get(&s, &t)["foreground"]["pid"], "{agent}");
    assert_eq!(agent["group"], agent["pid"], "{agent}");
    assert!(agent["started_ms"].as_u64().unwrap() > 0 && agent["conversation"].is_null(), "{agent}");
    let told = next_event(&mut conn, |e| e["params"]["type"] == "agent")["params"].clone();
    assert_eq!(told["data"], agent, "the event has what the record has");

    wait_until("working", || said(&s, &t) == [json!("working"), json!(BY)]);
    assert_eq!(get(&s, &t)["status"]["app"], "amp");
    touch(&s, "ask");
    wait_until("blocked", || said(&s, &t) == [json!("blocked"), json!(BY)]);

    // It ends: both are gone, and the agent before anybody hears that the shell is back.
    touch(&s, "end");
    let first = next_event(&mut conn, |e| {
        let e = &e["params"];
        e["type"] == "agent" || (e["type"] == "foreground" && e["data"]["pid"] != agent["pid"])
    })["params"]
        .clone();
    assert_eq!((&first["type"], &first["data"]), (&json!("agent"), &Value::Null));
    wait_until("no state", || get(&s, &t)["status"].is_null());
    assert!(get(&s, &t)["agent"].is_null());
}

#[test]
fn what_an_agent_says_itself_always_wins() {
    let (s, amp) = with("amp");
    let own = script(&s, "echo 'waiting for approval'; w say; r state=working:app=amp; w end");
    std::fs::write(s.root.join("line"), own).unwrap();
    let t = run(&s, &[&amp, s.root.join("line").to_str().unwrap()]);
    wait_until("its screen", || said(&s, &t) == [json!("blocked"), json!(BY)]);
    touch(&s, "say");
    wait_until("its own word", || said(&s, &t) == [json!("working"), json!("terminal")]);
    std::thread::sleep(std::time::Duration::from_millis(900));
    assert_eq!(said(&s, &t), [json!("working"), json!("terminal")], "the screen still asks");
}

#[test]
fn a_guess_of_an_older_client_is_taken_over() {
    let (s, amp) = with("amp");
    std::fs::write(s.root.join("line"), script(&s, "w show; echo 'waiting for approval'; w end")).unwrap();
    let t = run(&s, &[&amp, s.root.join("line").to_str().unwrap()]);
    wait_until("the agent", || get(&s, &t)["agent"]["kind"] == "amp");
    s.json(&["report", "working", "--terminal", &t, "--source", "apollo.screen", "--weak"]);
    assert_eq!(said(&s, &t), [json!("working"), json!("apollo.screen")]);
    touch(&s, "show");
    wait_until("read by core", || said(&s, &t) == [json!("blocked"), json!(BY)]);
}

#[test]
fn a_person_can_have_other_rules_and_a_broken_file_harms_nothing() {
    let (s, amp) = with("amp");
    let folder = s.root.join("config/apollo-core/agents");
    std::fs::create_dir_all(&folder).unwrap();
    let rule = "id = \"amp\"\n[[rules]]\nid = \"mine\"\nstate = \"blocked\"\nregion = \"whole_recent\"\ncontains = [\"my word\"]\n";
    std::fs::write(folder.join("amp.toml"), rule).unwrap();
    std::fs::write(s.root.join("line"), script(&s, "echo 'my word, esc to cancel'; w end")).unwrap();
    let t = run(&s, &[&amp, s.root.join("line").to_str().unwrap()]);
    wait_until("the person's rule", || said(&s, &t)[0] == "blocked");

    std::fs::write(folder.join("amp.toml"), "id = [broken").unwrap();
    let again = run(&s, &[&amp, s.root.join("line").to_str().unwrap()]);
    wait_until("the rule that core has", || said(&s, &again)[0] == "working");
    assert_eq!(get(&s, &t)["state"], "live");
}

#[test]
fn it_can_be_turned_off_and_a_restart_of_core_keeps_what_is_known() {
    let (s, amp) = with("amp");
    std::fs::write(s.root.join("line"), script(&s, "echo 'waiting for approval'; w end")).unwrap();
    let t = run(&s, &[&amp, s.root.join("line").to_str().unwrap()]);
    wait_until("the agent", || said(&s, &t)[0] == "blocked");
    let agent = get(&s, &t)["agent"].clone();
    let core = s.json(&["server", "status"])["pid"].as_i64().unwrap();
    unsafe { libc::kill(core as i32, libc::SIGKILL) };
    wait_until("core again", || s.apc(&["get", &t, "--json"]).status.success());
    assert_eq!(get(&s, &t)["agent"], agent, "known at once after a crash");

    std::fs::create_dir_all(s.root.join("config/apollo-core")).unwrap();
    std::fs::write(s.root.join("config/apollo-core/config.toml"), "agents = false\n").unwrap();
    wait_until("nothing is said any more", || get(&s, &t)["agent"].is_null() && get(&s, &t)["status"].is_null());
    let mut conn = s.connect();
    assert_eq!(conn.call(1, "hello", json!({"generation": 2}))["result"]["agents"], false);
}
