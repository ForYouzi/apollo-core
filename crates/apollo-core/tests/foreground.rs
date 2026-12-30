#![cfg(unix)] // Windows: tests/windows.rs

mod common;

use common::*;
use serde_json::{Value, json};
use std::io::BufRead;

#[test]
fn what_runs_in_a_terminal_and_where_is_on_its_record_and_evented() {
    let mut s = Session::new();
    s.env.push(("APC_FOREGROUND_MS".into(), "50".into()));
    let sub = s.root.join("sub");
    std::fs::create_dir(&sub).unwrap();
    let t = run(&s, &["sh", "-c", &script(&s, &format!("w go; cd {}; exec sleep 100", sub.display()))]);
    let canonical = |p: &str| std::fs::canonicalize(p).unwrap();
    // By its argv: the OS names macOS's /bin/sh `bash`, and that's the fact we pass on.
    wait_until("the shell in front", || get(&s, &t)["foreground"]["argv"][0] == "sh");
    let fg = get(&s, &t)["foreground"].clone();
    assert_eq!(canonical(fg["cwd"].as_str().unwrap()), canonical(get(&s, &t)["cwd"].as_str().unwrap()), "{fg}");
    assert!(fg["pid"].as_i64().unwrap() > 0 && !fg["name"].as_str().unwrap().is_empty(), "{fg}");

    let mut conn = s.connect();
    conn.call(1, "events.subscribe", json!({"terminal": t}));
    touch(&s, "go");
    let event = loop {
        let mut line = String::new();
        conn.reader.read_line(&mut line).expect("an event within 10 s");
        let msg: Value = serde_json::from_str(&line).unwrap();
        if msg["params"]["type"] == "foreground" && msg["params"]["data"]["name"] == "sleep" {
            break msg["params"]["data"].clone();
        }
    };
    assert_eq!(event["argv"], json!(["sleep", "100"]));
    assert_eq!(canonical(event["cwd"].as_str().unwrap()), canonical(sub.to_str().unwrap()));
    assert_eq!(get(&s, &t)["foreground"], event, "the record says the same");
}

#[cfg(target_os = "linux")]
#[test]
fn reported_cwd_fills_in_when_process_cwd_is_unreadable() {
    const FOLDERS: [(&str, &str); 2] = [("first folder", "first%20folder"), ("second folder", "second%20folder")];
    if let Some(root) = std::env::var_os("APC_TEST_CWD_REPORT_ROOT") {
        let root = std::path::PathBuf::from(root);
        let next = || assert!(std::io::stdin().read_line(&mut String::new()).unwrap() > 0);
        println!("\x1b]7;file://localhost{}/first%20folder\x07ready to change folder", root.display());
        next();
        std::env::set_current_dir(root.join("readable")).unwrap();
        for (dir, encoded) in FOLDERS {
            next();
            // Reproduce denied /proc/<pid>/cwd without requiring a second group or privileges.
            assert_eq!(unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) }, 0);
            std::env::set_current_dir(root.join(dir)).unwrap();
            println!("\x1b]7;file://localhost{}/{encoded}\x1b\\reported {encoded}", root.display());
        }
        next();
        return;
    }

    let mut s = Session::new();
    s.env.push(("APC_FOREGROUND_MS".into(), "50".into()));
    let root = s.root.canonicalize().unwrap();
    let readable = root.join("readable");
    std::fs::create_dir(&readable).unwrap();
    for (dir, _) in FOLDERS {
        std::fs::create_dir(root.join(dir)).unwrap();
    }
    let exe = std::env::current_exe().unwrap();
    let t = run(
        &s,
        &[
            "env",
            &format!("APC_TEST_CWD_REPORT_ROOT={}", root.display()),
            exe.to_str().unwrap(),
            "--nocapture",
            "--exact",
            "reported_cwd_fills_in_when_process_cwd_is_unreadable",
        ],
    );
    wait_until("initial cwd report", || text(&s, &t).contains("ready to change folder"));
    let pid = get(&s, &t)["pid"].as_u64().unwrap();
    s.json(&["send", &t, "change readable folder"]);
    wait_until("readable process cwd takes precedence over the report", || {
        get(&s, &t)["foreground"]["cwd"] == readable.to_str().unwrap()
    });

    let mut conn = s.connect();
    conn.call(1, "events.subscribe", json!({"terminal": t}));
    for (dir, encoded) in FOLDERS {
        s.json(&["send", &t, "change folder"]);
        wait_until("the process reported its new folder", || text(&s, &t).contains(&format!("reported {encoded}")));
        match std::fs::read_link(format!("/proc/{pid}/cwd")) {
            Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied),
            Ok(_) => {
                eprintln!("skipping inaccessible cwd check: this test can inspect non-dumpable processes");
                return;
            }
        }
        let path = root.join(dir);
        let event = next_event(&mut conn, |m| {
            m["params"]["type"] == "foreground" && m["params"]["data"]["cwd"] == path.to_str().unwrap()
        });
        assert_eq!(event["params"]["data"]["pid"], pid);
        assert_eq!(get(&s, &t)["foreground"], event["params"]["data"]);
    }
}

#[test]
fn root_agent_keeps_status_when_a_foreground_tool_returns() {
    let mut s = Session::new();
    s.env.push(("APC_FOREGROUND_MS".into(), "50".into()));
    let tool = executable(&s, &format!("#!/bin/sh\n{}", script(&s, "w finish")));
    let agent = executable(
        &s,
        &format!(
            "#!/bin/bash\nset -m\n{}",
            script(
                &s,
                &format!("r state=working; w tool; {tool}; touch {}/returned; read -r action", s.root.display())
            )
        ),
    );
    let t = run(&s, &["bash", &agent]);
    wait_until("root status", || get(&s, &t)["status"]["state"] == "working");
    touch(&s, "tool");
    wait_until("tool foreground", || {
        get(&s, &t)["foreground"]["argv"].as_array().is_some_and(|argv| argv.contains(&json!(tool)))
    });
    assert_eq!(get(&s, &t)["status"]["state"], "working");
    touch(&s, "finish");
    wait_until("tool returned", || s.root.join("returned").exists());
    wait_until("root foreground", || get(&s, &t)["foreground"]["pid"] == get(&s, &t)["pid"]);
    assert_eq!(get(&s, &t)["status"]["state"], "working");
}

#[test]
fn a_shell_that_execs_an_agent_keeps_its_status() {
    let mut s = Session::new();
    s.env.push(("APC_FOREGROUND_MS".into(), "50".into()));
    let agent = executable(&s, &format!("#!/bin/sh\n{}", script(&s, "r state=working; read -r action")));
    let t = run(&s, &["sh", "-c", &format!("exec {agent}")]);
    // Its argv is in front from the exec on, before it reports: wait for both.
    wait_until("agent status", || get(&s, &t)["status"]["state"] == "working");
    wait_until("agent is the root program", || {
        get(&s, &t)["foreground"]["argv"].as_array().is_some_and(|argv| argv.contains(&json!(agent)))
    });
    still_working_after_samples(&s, &t);
}

#[test]
fn a_template_command_wrapper_keeps_live_status() {
    let mut s = Session::new();
    s.env.push(("APC_FOREGROUND_MS".into(), "50".into()));
    let templates = s.root.join("config/apollo-core/templates");
    std::fs::create_dir_all(&templates).unwrap();
    std::fs::write(
        templates.join("agent.md"),
        "---\ncommand: printf '\\033]7501;state=idle\\033\\\\'; read -r action\n---\n",
    )
    .unwrap();
    let t = run(&s, &["agent"]);
    wait_until("wrapper is foreground", || get(&s, &t)["foreground"]["pid"] == get(&s, &t)["pid"]);
    assert_eq!(get(&s, &t)["status"]["state"], "idle");
}

#[test]
fn child_exit_before_a_foreground_sample_still_clears_status() {
    let mut s = Session::new();
    s.env.push(("APC_FOREGROUND_MS".into(), "1000".into()));
    let t = run(&s, &["sh", "-m"]);
    wait_until("root foreground", || !get(&s, &t)["foreground"].is_null());
    let path = s.root.join("quick.sh");
    std::fs::write(&path, script(&s, "r state=working; sleep 0.05")).unwrap();
    s.json(&["send", &t, &format!("sh {}", path.display())]);
    wait_until("reported", || get(&s, &t)["reported"] == true);
    wait_until("status cleared", || get(&s, &t)["status"].is_null());
}

#[test]
fn a_shell_script_root_keeps_its_agents_status() {
    let mut s = Session::new();
    s.env.push(("APC_FOREGROUND_MS".into(), "50".into()));
    let agent = executable(&s, &format!("#!/bin/sh\n{}", script(&s, "r state=working; read -r action")));
    let wrapper = executable(&s, &format!("#!/bin/bash\n{agent}\n"));
    let t = run(&s, &["bash", &wrapper]);
    wait_until("agent status", || get(&s, &t)["status"]["state"] == "working");
    wait_until("script root is foreground", || get(&s, &t)["foreground"]["pid"] == get(&s, &t)["pid"]);
    still_working_after_samples(&s, &t);
}

/// About four foreground samples (`APC_FOREGROUND_MS` 50) after the agent reported, its status stands.
fn still_working_after_samples(s: &Session, t: &str) {
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert_eq!(get(s, t)["status"]["state"], "working");
}

#[test]
fn an_app_command_wrapper_clears_status_after_execing_its_interactive_shell() {
    let mut s = Session::new();
    s.env.push(("APC_FOREGROUND_MS".into(), "50".into()));
    let agent = executable(&s, &format!("#!/bin/sh\n{}", script(&s, "r state=working; w done")));
    let t = run(&s, &["bash", "-lic", "\"$@\"; exec \"$0\" -li", "bash", &agent]);
    wait_until("agent status", || get(&s, &t)["status"]["state"] == "working");
    touch(&s, "done");
    wait_until("interactive shell returned", || get(&s, &t)["foreground"]["argv"] == json!(["bash", "-li"]));
    wait_until("status cleared", || get(&s, &t)["status"].is_null());
}

#[test]
fn an_agent_keeps_its_status_while_one_tool_after_the_other_is_in_front() {
    let mut s = Session::new();
    s.env.push(("APC_FOREGROUND_MS".into(), "20".into()));
    let t = run(&s, &["sh", "-i"]);
    // It waits with one `sleep` after the other, each in a group of its own.
    let agent = executable(&s, &format!("#!/bin/bash\nset -m\n{}", script(&s, "r state=working; w end")));
    s.json(&["send", &t, &agent]);
    wait_until("agent status", || get(&s, &t)["status"]["state"] == "working");
    for _ in 0..20 {
        std::thread::sleep(std::time::Duration::from_millis(40));
        assert_eq!(get(&s, &t)["status"]["state"], "working");
    }
    touch(&s, "end"); // a plain shell passes no hangup on to it
    wait_until("it ended", || get(&s, &t)["status"].is_null());
}

#[test]
fn a_program_that_follows_an_agent_at_once_does_not_get_its_status() {
    let mut s = Session::new();
    s.env.push(("APC_FOREGROUND_MS".into(), "100".into()));
    let agent = |name: &str| {
        let body = format!("r state=working:app={name}; r state=working:id=sub; w {name}");
        executable(&s, &format!("#!/bin/sh\n{}", script(&s, &body)))
    };
    let (first, second) = (agent("first"), agent("second"));
    let t = run(&s, &["sh", "-i"]);
    // Core hardly ever sees the shell in between.
    s.json(&["send", &t, &format!("{first}; {second}; sleep 100")]);
    for (name, program) in [("first", &first), ("second", &second)] {
        wait_until(name, || get(&s, &t)["status"]["app"] == name);
        in_front(&s, &t, program);
        std::thread::sleep(std::time::Duration::from_millis(300)); // and stays, look by look
        assert_eq!(get(&s, &t)["status"]["app"], name);
        touch(&s, name);
    }
    in_front(&s, &t, "sleep");
    wait_until("no status", || get(&s, &t)["status"].is_null());
    let stopped = s.json(&["interrupt", &t]);
    assert_eq!((&stopped["key"], &stopped["outcome"]), (&json!("ctrl+c"), &json!("stopped")), "{stopped}");
}

/// An interactive shell with `agent` in front, once it reported that it works.
fn shell_with(s: &Session, agent: &str) -> String {
    let t = run(s, &["sh", "-i"]);
    s.json(&["send", &t, agent]);
    wait_until("agent status", || get(s, &t)["status"]["state"] == "working");
    in_front(s, &t, agent);
    t
}

fn in_front(s: &Session, t: &str, program: &str) {
    wait_until(&format!("{program} in front"), || {
        get(s, t)["foreground"]["argv"].as_array().is_some_and(|argv| argv.contains(&json!(program)))
    });
}

fn working_agent(s: &Session) -> String {
    let body = "r state=working; r state=working:id=sub; while :; do sleep 0.05; done";
    executable(s, &format!("#!/bin/sh\n{}", script(s, body)))
}

#[test]
fn a_suspended_agent_keeps_its_status_until_it_ends_or_runs_on_behind() {
    let mut s = Session::new();
    s.env.push(("APC_FOREGROUND_MS".into(), "50".into()));
    let agent = working_agent(&s);
    let t = shell_with(&s, &agent);
    let before = get(&s, &t);
    assert_eq!(before["suspended"], false, "{before}");
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": t}));
    let mut suspended =
        || next_event(&mut events, |m| m["params"]["type"] == "suspended")["params"]["data"]["suspended"].clone();

    s.json(&["keys", &t, "ctrl+z"]);
    assert_eq!(suspended(), true);
    still_working_after_samples(&s, &t);
    // A planned restart changes nothing about it.
    s.json(&["server", "restart"]);
    still_working_after_samples(&s, &t);
    let now = get(&s, &t);
    assert_eq!(now["foreground"]["pid"], now["pid"], "the shell is in front: {now}");
    for key in ["status", "records", "status_ms", "status_by", "turn"] {
        assert_eq!(now[key], before[key], "{key}: {now}");
    }
    assert_eq!(now["suspended"], true);
    let waited = s.json(&["wait", &t, "--timeout", "0.3"]);
    assert_eq!((&waited["reason"], &waited["status"]), (&json!("timeout"), &json!("working")), "its turn is not over");

    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": t}));
    let mut suspended =
        || next_event(&mut events, |m| m["params"]["type"] == "suspended")["params"]["data"]["suspended"].clone();
    s.json(&["send", "--force", &t, "fg"]);
    assert_eq!(suspended(), false);
    in_front(&s, &t, &agent);
    still_working_after_samples(&s, &t);

    let gone = |t: &str| {
        wait_until("no status", || get(&s, t)["status"].is_null());
        let now = get(&s, t);
        assert_eq!((&now["suspended"], now.get("records"), &now["turn"]), (&json!(false), None, &json!(1)), "{now}");
    };
    s.json(&["keys", &t, "ctrl+z"]);
    assert_eq!(suspended(), true);
    s.json(&["send", "--force", &t, "bg"]);
    assert_eq!(suspended(), false);
    gone(&t);
    // Not every shell hangs up what runs behind it.
    let kill = |group: &Value| unsafe { libc::killpg(group.as_i64().unwrap() as i32, libc::SIGKILL) };
    kill(&before["foreground"]["pid"]);

    let t = shell_with(&s, &agent);
    let agent = get(&s, &t)["foreground"]["pid"].clone();
    s.json(&["keys", &t, "ctrl+z"]);
    wait_until("suspended", || get(&s, &t)["suspended"] == true);
    kill(&agent);
    gone(&t);
}

#[test]
fn a_new_program_that_reports_replaces_the_suspended_one() {
    let mut s = Session::new();
    s.env.push(("APC_FOREGROUND_MS".into(), "50".into()));
    let t = shell_with(&s, &working_agent(&s));
    let pid = get(&s, &t)["foreground"]["pid"].as_i64().unwrap();
    s.json(&["keys", &t, "ctrl+z"]);
    wait_until("suspended", || get(&s, &t)["suspended"] == true);

    // It resets the screen, which takes back its own reports: it has none.
    let body = "printf '\\033creset'; w report; r state=idle:app=second; w end";
    let second = executable(&s, &format!("#!/bin/sh\n{}", script(&s, body)));
    s.json(&["send", "--force", &t, &second]);
    in_front(&s, &t, &second);
    wait_until("the reset", || text(&s, &t).contains("reset"));
    still_working_after_samples(&s, &t);
    assert_eq!(get(&s, &t)["suspended"], true);

    touch(&s, "report");
    wait_until("the second's status", || get(&s, &t)["status"]["app"] == "second");
    let now = get(&s, &t);
    assert_eq!((&now["suspended"], now.get("records")), (&json!(false), None), "{now}");
    touch(&s, "end");
    wait_until("no status", || get(&s, &t)["status"].is_null());
    assert!(pid_alive(pid) && get(&s, &t)["suspended"] == false, "one is all core knows");
}

#[test]
fn a_suspended_pipeline_counts_after_its_leader_is_gone() {
    let mut s = Session::new();
    s.env.push(("APC_FOREGROUND_MS".into(), "50".into()));
    let agent = working_agent(&s);
    let t = run(&s, &["sh", "-i"]);
    s.json(&["send", &t, &format!("true | {agent}")]);
    wait_until("agent status", || get(&s, &t)["status"]["state"] == "working");
    // Its leader, `true`, gave the group its number and is gone: nothing by that number is left.
    let mut group = Value::Null;
    wait_until("the leader's end", || {
        let all = s.json(&["ps", &t])["processes"].as_array().unwrap().clone();
        let of_agent = all.iter().find(|p| p["argv"].as_array().is_some_and(|argv| argv.contains(&json!(agent))));
        group = of_agent.map_or(Value::Null, |p| p["group"].clone());
        !group.is_null() && all.iter().all(|p| p["pid"] != group) && !pid_alive(group.as_i64().unwrap())
    });
    saw_in_front(&s, &t, &group);
    s.json(&["keys", &t, "ctrl+z"]);
    wait_until("suspended", || get(&s, &t)["suspended"] == true);
    s.json(&["server", "restart"]);
    still_working_after_samples(&s, &t);
    assert_eq!(get(&s, &t)["suspended"], true);
    s.json(&["send", "--force", &t, "fg"]);
    wait_until("it runs again", || get(&s, &t)["suspended"] == false);
    still_working_after_samples(&s, &t);
}

/// Waits until core has seen this process group in front, which only its saved record tells.
fn saw_in_front(s: &Session, t: &str, group: &Value) {
    let id = apollo_core::terminals::parse_id(t).unwrap().to_string();
    wait_until("core saw it in front", || {
        let saved = std::fs::read(s.root.join("state/apollo-core/test/terminals.json")).unwrap();
        serde_json::from_slice::<Value>(&saved).is_ok_and(|saved| saved["terminals"][&id]["front"] == *group)
    });
}

/// Core looks by itself never: only when something makes it.
fn looks_only_when_asked() -> Session {
    let mut s = Session::new();
    s.env.push(("APC_FOREGROUND_MS".into(), "3600000".into()));
    s.env.push(("APC_QUIET_MS".into(), "0".into()));
    s.env.push(("APC_STARTED_MS".into(), "100".into()));
    s
}

fn shell_in_front(s: &Session, t: &str) {
    let shell = get(s, t)["pid"].clone();
    wait_until("the shell in front", || {
        let all = s.json(&["ps", t])["processes"].as_array().unwrap().clone();
        all.iter().any(|p| p["pid"] == shell && p["foreground"] == true)
    });
}

#[test]
fn a_report_makes_core_look_who_is_in_front() {
    let s = looks_only_when_asked();
    let agent = working_agent(&s);
    let t = shell_with(&s, &agent); // in front as its own report made core look
    let first = get(&s, &t)["foreground"]["pid"].clone();
    s.json(&["keys", &t, "ctrl+z"]);
    shell_in_front(&s, &t);
    assert_eq!(s.err(&["send", &t, "typed into the shell"]).1["error"]["kind"], "refused");

    // Another agent starts, and prints nothing: its hook reports.
    let second = executable(&s, &format!("#!/bin/sh\n{}", script(&s, "touch $HOME/started; w end")));
    s.json(&["send", "--force", &t, &second]);
    wait_until("the second runs", || s.root.join("started").exists());
    let hook = json!({"terminal": t, "state": "idle", "app": "second", "source": "hook"});
    let now = s.connect().call(1, "terminal.report", hook)["result"]["terminal"].clone();
    assert_eq!((&now["status"]["app"], &now["suspended"]), (&json!("second"), &json!(false)), "{now}");
    assert_eq!(now.get("records"), None, "those were the first's: {now}");
    touch(&s, "end");
    unsafe { libc::killpg(first.as_i64().unwrap() as i32, libc::SIGKILL) };
}

/// A shell started from a template that waits this long between a text and its Enter.
fn shell_with_a_gap(s: &Session) -> String {
    let templates = s.root.join("config/apollo-core/templates");
    std::fs::create_dir_all(&templates).unwrap();
    std::fs::write(templates.join("gap.md"), "---\ncommand: exec sh -i\npaste_gap_ms: 3000\n---\n").unwrap();
    let t = run(s, &["gap"]);
    let body = "r state=idle; while :; do read -r line && echo \"got:$line\"; done";
    let agent = executable(s, &format!("#!/bin/sh\n{}", script(s, body)));
    s.json(&["send", &t, &agent]);
    wait_until("agent status", || get(s, &t)["status"]["state"] == "idle");
    in_front(s, &t, &agent);
    t
}

/// Stops the agent without a key: those wait while something is typed.
fn suspend(s: &Session, t: &str) {
    let group = get(s, t)["foreground"]["pid"].as_i64().unwrap() as i32;
    unsafe { libc::killpg(group, libc::SIGTSTP) };
    shell_in_front(s, t);
}

#[test]
fn an_agent_suspended_between_a_text_and_its_enter_gets_no_enter() {
    let s = looks_only_when_asked();
    let t = shell_with_a_gap(&s);
    std::thread::scope(|scope| {
        let send = scope.spawn(|| s.err(&["send", &t, "echo ran-$((40+2))"]).1);
        wait_until("the text", || text(&s, &t).contains("echo ran-"));
        suspend(&s, &t);
        let refused = send.join().unwrap();
        assert_eq!(refused["error"]["kind"], "refused", "{refused}");
        assert!(refused["error"]["message"].as_str().unwrap().contains("Enter"), "{refused}");
    });
    s.json(&["send", "--force", &t, "echo then"]);
    let shown = text(&s, &t);
    assert!(!shown.contains("got:echo ran-"), "{shown}");
    assert_eq!(get(&s, &t)["suspended"], true);
}

#[test]
fn what_a_forced_send_gives_the_shell_the_suspended_agent_did_not_get() {
    let s = looks_only_when_asked();
    let t = shell_with(&s, &working_agent(&s));
    let sender = run(&s, &["sh", "-c", &script(&s, "r state=idle; sleep 100")]);
    wait_until("the sender reports", || get(&s, &sender)["reported"] == true);
    s.json(&["keys", &t, "ctrl+z"]);
    shell_in_front(&s, &t);
    std::thread::scope(|scope| {
        // The agent's own wait for something else: a message to it would end that.
        let wait = scope.spawn(|| as_parent(&s, &t, &["wait", &sender, "--output", "never", "--timeout", "3"]));
        std::thread::sleep(std::time::Duration::from_millis(500));
        let sent = as_parent(&s, &sender, &["send", "--force", "--wait", &t, "echo to-$((40+2))"]);
        assert_eq!((&sent["status"], &sent["started"]), (&Value::Null, &json!(false)), "{sent}");
        assert_eq!(sent["wait"]["reason"], "not_started", "{sent}");
        wait_until("the shell ran it as it was", || text(&s, &t).contains("to-42"));
        assert_eq!(wait.join().unwrap()["reason"], "timeout");
    });
}

/// What the shell behind a suspended agent would do with a message is anyone's guess.
#[test]
fn a_suspended_agent_is_sent_nothing_until_it_runs_again() {
    let mut s = Session::new();
    // Core looks only when it has to: right before it types.
    s.env.push(("APC_FOREGROUND_MS".into(), "3600000".into()));
    s.env.push(("APC_QUIET_MS".into(), "0".into()));
    s.env.push(("APC_STARTED_MS".into(), "100".into()));
    let body = "r state=idle; while :; do read -r line && echo \"got:$line\"; done";
    let agent = executable(&s, &format!("#!/bin/sh\n{}", script(&s, body)));
    let t = run(&s, &["sh", "-i"]);
    s.json(&["send", &t, &agent]);
    wait_until("agent status", || get(&s, &t)["status"]["state"] == "idle");
    s.json(&["send", &t, "first"]);
    wait_until("the message", || text(&s, &t).contains("got:first"));

    s.json(&["keys", &t, "ctrl+z"]);
    let shell = get(&s, &t)["pid"].clone();
    wait_until("the shell in front", || {
        let all = s.json(&["ps", &t])["processes"].as_array().unwrap().clone();
        all.iter().any(|p| p["pid"] == shell && p["foreground"] == true)
    });
    // A child of it ends: its note waits, though nobody looked since.
    let child = as_parent(&s, &t, &["run", "--bg", "true"])["address"].as_str().unwrap().to_string();
    wait_until("the child's end", || get(&s, &child)["state"] == "finished");
    std::thread::sleep(std::time::Duration::from_millis(600));
    for args in [&["send", &t, "second"][..], &["send", &t, "second", "--if", "idle"], &["interrupt", &t]] {
        let refused = s.err(args).1;
        assert_eq!(refused["error"]["kind"], "refused", "{args:?}: {refused}");
        assert!(refused["error"]["hint"].as_str().unwrap().contains("fg"), "{refused}");
    }
    let shown = text(&s, &t);
    assert!(!shown.contains("<apc>") && !shown.contains("second"), "{shown}");
    s.json(&["send", "--force", &t, "echo forced-$((40+2))"]);
    wait_until("the shell got it", || text(&s, &t).contains("forced-42"));

    // A person types on, into the shell.
    s.json(&["keys", &t, "f", "g", "enter"]);
    let shown = || text(&s, &t).replace('\n', "");
    let in_front = || {
        let all = s.json(&["ps", &t])["processes"].as_array().unwrap().clone();
        all.iter().all(|p| p["pid"] != shell || p["foreground"] == false)
    };
    wait_until("the agent in front", in_front);
    s.json(&["send", &t, "third"]);
    wait_until("the message", || shown().contains("got:third"));
    wait_until("the note", || shown().contains("got:<apc>"));
    std::thread::sleep(std::time::Duration::from_millis(600));
    assert_eq!(shown().matches("got:<apc>").count(), 1, "once: {}", shown());
}

#[test]
fn a_suspended_agent_on_another_machine_shows_as_such_here() {
    let mut rohan = Session::new();
    rohan.env.push(("APC_FOREGROUND_MS".into(), "50".into()));
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    let t = shell_with(&rohan, &working_agent(&rohan));
    s.json(&["machine", "add", "rohan"]);
    let address = format!("rohan/{t}");
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": address}));
    s.json(&["keys", &address, "ctrl+z"]);
    let event = next_event(&mut events, |m| m["params"]["type"] == "suspended");
    assert_eq!(event["params"]["data"]["suspended"], true, "{event}");
    let snapshot = s.connect().call(1, "events.subscribe", json!({"terminal": address}));
    assert_eq!(s.err(&["send", &address, "typed into the shell"]).1["error"]["kind"], "refused");
    let record = &snapshot["result"]["terminals"][0];
    assert_eq!((&record["suspended"], &record["status"]["state"]), (&json!(true), &json!("working")), "{record}");
    s.json(&["send", "--force", &address, "fg"]);
    wait_until("it runs again", || get(&s, &address)["suspended"] == false);
}
