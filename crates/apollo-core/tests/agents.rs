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
    assert_eq!(get(&s, &t).get("agent"), Some(&Value::Null), "a shell is no agent, and the field is there");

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
fn a_suspended_agent_keeps_what_was_read_and_its_shell_gets_no_message() {
    let (s, amp) = with("amp");
    std::fs::write(s.root.join("line"), script(&s, "echo 'waiting for approval'; w end")).unwrap();
    let t = run(&s, &["sh", "-i"]);
    s.json(&["send", &t, &format!("{amp} {}", s.root.join("line").display())]);
    wait_until("its screen", || said(&s, &t) == [json!("blocked"), json!(BY)]);
    assert_eq!(get(&s, &t)["reported"], false, "it said nothing itself");
    s.json(&["keys", &t, "ctrl+z"]);
    wait_until("suspended", || get(&s, &t)["suspended"] == true);
    let now = get(&s, &t);
    assert_eq!((&now["agent"], &now["status"]["state"]), (&Value::Null, &json!("blocked")), "{now}");
    let (_, refused) = s.err(&["send", &t, "rm -rf everything"]);
    assert_eq!(refused["error"]["kind"], "refused", "{refused}");
    s.json(&["keys", &t, "f", "g", "Enter"]);
    wait_until("back", || get(&s, &t)["agent"]["kind"] == "amp" && get(&s, &t)["suspended"] == false);
    assert_eq!(said(&s, &t), [json!("blocked"), json!(BY)]);
}

#[test]
fn its_first_screens_say_nothing_and_its_shell_gets_a_plain_line_after_it() {
    let (mut s, amp) = with("amp");
    s.env.retain(|(name, _)| name != "APC_AGENT_GRACE_MS");
    s.env.push(("APC_AGENT_GRACE_MS".into(), "1500".into()));
    std::fs::write(s.root.join("line"), script(&s, "echo 'esc to cancel'; w end")).unwrap();
    let t = run(&s, &["sh", "-i"]);
    s.json(&["send", &t, &format!("{amp} {}", s.root.join("line").display())]);
    wait_until("the agent", || get(&s, &t)["agent"]["kind"] == "amp");
    let start = std::time::Instant::now();
    assert!(get(&s, &t)["status"].is_null());
    wait_until("its screen", || said(&s, &t)[0] == "working");
    assert!(start.elapsed() > std::time::Duration::from_millis(900), "{:?}", start.elapsed());
    touch(&s, "end");
    wait_until("the shell", || get(&s, &t)["agent"].is_null() && get(&s, &t)["status"].is_null());
    let other = run(&s, &["sh", "-c", &script(&s, "r state=idle; w never")]);
    wait_until("another agent", || get(&s, &other)["reported"] == true);
    as_parent(&s, &other, &["send", &t, "echo typed-$((40+2))"]);
    wait_until("the line", || text(&s, &t).contains("typed-42"));
    assert!(!text(&s, &t).contains("<apc"), "{}", text(&s, &t));
}

#[test]
fn a_question_of_a_child_takes_the_place_of_a_guess() {
    let (s, amp) = with("amp");
    let own = script(&s, "echo 'esc to cancel'; w ask; r id=trust:state=blocked:app=amp; w end");
    std::fs::write(s.root.join("line"), own).unwrap();
    let t = run(&s, &[&amp, s.root.join("line").to_str().unwrap()]);
    wait_until("its screen", || said(&s, &t) == [json!("working"), json!(BY)]);
    let mut conn = s.connect();
    conn.call(1, "events.subscribe", json!({"terminal": t}));
    touch(&s, "ask");
    let turn = next_event(&mut conn, |e| e["params"]["type"] == "turn");
    assert_eq!(turn["params"]["data"]["state"], "blocked", "the turn ended with the question: {turn}");
    std::thread::sleep(std::time::Duration::from_millis(900));
    assert!(get(&s, &t)["status"].is_null(), "and it stays: {}", get(&s, &t));
}

#[test]
fn a_conversation_belongs_to_the_agent_whose_hook_told_it() {
    let (s, claude) = with("claude");
    std::fs::write(s.root.join("line"), script(&s, "w end")).unwrap();
    let t = run(&s, &["sh", "-i"]);
    let line = format!("{claude} {}", s.root.join("line").display());
    s.json(&["send", &t, &line]);
    wait_until("the first", || get(&s, &t)["agent"]["kind"] == "claude");
    let first = get(&s, &t)["agent"].clone();
    let labels = json!({"apollo.conversation": "claude/one", "apollo.conversation-pid": first["pid"].to_string()});
    let mut conn = s.connect();
    conn.call(1, "hello", json!({"generation": 2}));
    conn.call(2, "terminal.label", json!({"terminal": t, "labels": labels}));
    wait_until("its conversation", || get(&s, &t)["agent"]["conversation"] == "one");
    // Another one, while the first is suspended and lives.
    s.json(&["keys", &t, "ctrl+z"]);
    wait_until("suspended", || get(&s, &t)["suspended"] == true);
    s.json(&["send", &t, "--force", &line]);
    wait_until("the second", || {
        let agent = get(&s, &t)["agent"].clone();
        agent["kind"] == "claude" && agent["pid"] != first["pid"]
    });
    assert!(get(&s, &t)["agent"]["conversation"].is_null(), "{}", get(&s, &t)["agent"]);
}

#[test]
fn a_title_from_before_it_began_says_nothing() {
    let (s, amp) = with("amp");
    let own = script(&s, "w title; printf '\\033]2;Plugin confirmation needed\\007'; w end");
    std::fs::write(s.root.join("line"), own).unwrap();
    let t = run(&s, &["sh", "-i"]);
    s.json(&["send", &t, "printf '\\033]2;Plugin confirmation needed\\007'"]);
    wait_until("the title", || get(&s, &t)["title"] == "Plugin confirmation needed");
    s.json(&["send", &t, &format!("clear; {amp} {}", s.root.join("line").display())]);
    wait_until("read", || said(&s, &t)[0] == "idle");
    touch(&s, "title");
    wait_until("its own title", || said(&s, &t) == [json!("blocked"), json!(BY)]);
}

#[test]
fn the_end_of_a_silent_agent_is_told_as_one_of_an_agent() {
    let (s, amp) = with("amp");
    std::fs::write(s.root.join("line"), script(&s, "echo 'esc to cancel, private words'; w end")).unwrap();
    let reader = script(&s, "stty -echo; r state=idle; while read -r l; do echo \"got:$l\"; done");
    let parent = run(&s, &["sh", "-c", &reader]);
    let child = as_parent(&s, &parent, &["run", "--bg", &amp, s.root.join("line").to_str().unwrap()]);
    let child = child["address"].as_str().unwrap().to_owned();
    wait_until("its screen", || said(&s, &child)[0] == "working");
    touch(&s, "end");
    wait_until("the note", || text(&s, &parent).contains(&format!("({child})")));
    assert!(!text(&s, &parent).contains("private words"), "{}", text(&s, &parent));
}

#[test]
fn codex_waits_for_its_first_message() {
    let (s, codex) = with("codex");
    let prompt = "printf '\\033[2J\\033[H\\342\\200\\272 Ask Codex to do anything\\n\\n  gpt-6 default \\302\\267 ~/x\\n'; w end";
    std::fs::write(s.root.join("line"), script(&s, prompt)).unwrap();
    let t = run(&s, &[&codex, s.root.join("line").to_str().unwrap()]);
    wait_until("ready", || said(&s, &t) == [json!("idle"), json!(BY)]);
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
    wait_until("the rule that core has, on a screen that didn't change", || said(&s, &t)[0] == "working");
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
