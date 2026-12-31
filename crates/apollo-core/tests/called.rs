//! What agents, tabs and workspaces are called, by a core that runs: everybody says the same.
#![cfg(unix)]

mod common;

use common::*;
use serde_json::{Value, json};

/// Prints what it gets, and says whatever a test puts into its file `say` in the home folder.
const AGENT: &str = "stty -echo; r state=idle:app=claude-code; (while :; do [ -e ~/$APC_TERMINAL_ID.say ] && cat ~/$APC_TERMINAL_ID.say && rm ~/$APC_TERMINAL_ID.say; sleep 0.05; done) & while read -r l; do echo \"got:$l\"; done";

fn session() -> Session {
    let mut s = Session::new();
    s.env.push(("APC_QUIET_MS".into(), "300".into()));
    s.env.push(("APC_STARTED_MS".into(), "1000".into()));
    s
}

fn agent(s: &Session, cwd: &str, extra: &[&str]) -> String {
    let script = script(s, AGENT);
    let args = [&["run", "--bg", "--cwd", cwd], extra, &["sh", "-c", &script]].concat();
    let t = s.json(&args)["address"].as_str().unwrap().to_string();
    wait_until("it reports", || get(s, &t)["status"]["state"] == "idle");
    t
}

/// Puts it into a pane, as a client does.
fn place(s: &Session, t: &str, tab: &str, number: u32, order: &str, more: &[&str]) {
    let labels = [
        format!("apollo.pane=w1:p{number}"),
        format!("apollo.tab-id=w1:{tab}"),
        format!("apollo.pane-number={number}"),
        format!("apollo.order={order}"),
    ];
    let labels: Vec<&str> = labels.iter().map(String::as_str).chain(more.iter().copied()).collect();
    s.json(&[&["label", t], &labels[..]].concat());
}

fn title(s: &Session, t: &str, title: &str) {
    let (part, file) = (s.root.join("title.part"), s.root.join(format!("{t}.say")));
    std::fs::write(&part, format!("\x1b]2;{title}\x07")).unwrap();
    std::fs::rename(part, file).unwrap();
    wait_until("its title", || get(s, t)["title"] == title);
}

/// What `ls` says of it: agent, tab, workspace and folder.
fn listed(s: &Session, t: &str) -> [String; 4] {
    let ls = s.json(&["ls"]);
    let t = ls["terminals"].as_array().unwrap().iter().find(|one| one["address"] == t).unwrap().clone();
    ["agent_name", "tab_name", "workspace_name", "folder"].map(|key| t[key].as_str().unwrap_or("-").to_string())
}

#[test]
fn ls_messages_the_record_and_the_event_say_the_same_after_each_change() {
    let s = session();
    let checkout = s.root.join("storefront");
    std::fs::create_dir_all(checkout.join("src")).unwrap();
    std::fs::create_dir_all(checkout.join(".git")).unwrap();
    // It works in a folder that is no checkout. The one of the test is its home folder.
    let folder = "desk";
    let desk = s.root.join(folder).display().to_string();
    std::fs::create_dir(&desk).unwrap();
    let (boss, other) = (agent(&s, &desk, &[]), agent(&s, &desk, &[]));
    let shell = run(&s, &["--cwd", &checkout.join("src").display().to_string(), "sh", "-c", "cat"]);
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": boss}));
    let mut says = |agent: &str, tab: &str, workspace: &str| {
        let names = next_event(&mut events, |m| {
            m["params"]["type"] == "names"
                && m["params"]["data"]["agent"] == agent
                && m["params"]["data"]["tab"] == tab
                && m["params"]["data"]["workspace"] == workspace
        });
        let names = &names["params"]["data"];
        assert_eq!(&get(&s, &boss)["names"], names);
        assert_eq!(listed(&s, &boss), [agent, tab, workspace, folder]);
        let sent = s.cmd().env("APC_TERMINAL_ID", &boss).args(["--json", "send", &other, "hi"]).output().unwrap();
        assert!(sent.status.success(), "{}", String::from_utf8_lossy(&sent.stderr));
        let tag = format!("got:<apc from=\"{agent}\" id=\"{boss}\">hi</apc>");
        wait_until(&tag, || text(&s, &other).replace('\n', "").contains(&tag));
    };
    place(&s, &shell, "t1", 1, "1.1", &[]);
    place(&s, &boss, "t2", 2, "2.1", &[]);
    let numbered = format!("{folder} #2");
    says(&format!("storefront · {numbered}"), &numbered, "storefront");
    title(&s, &boss, "⠹ Fix the login");
    says("storefront · Fix the login", "Fix the login", "storefront");
    s.json(&["label", &shell, "apollo.given-space=Shop"]);
    s.json(&["label", &boss, "apollo.given-space=Shop"]);
    says("Shop · Fix the login", "Fix the login", "Shop");
    s.json(&["label", &boss, "apollo.given-tab=Work"]);
    says("Work", "Work", "Shop");
    s.json(&["label", &boss, "apollo.name=App dev"]);
    says("App dev", "Work", "Shop");
    s.json(&["label", &boss, "apollo.name=", "apollo.given-tab=", "apollo.given-space="]);
    says("storefront · Fix the login", "Fix the login", "storefront");
    // Moved in front of the other one.
    s.json(&["label", &boss, "apollo.order=1.1"]);
    says(&format!("{folder} · Fix the login"), "Fix the login", folder);
}

#[test]
fn names_stay_after_a_restart_and_after_the_end() {
    let s = session();
    let t = agent(&s, "/", &[]);
    place(&s, &t, "t1", 1, "1.1", &["apollo.given-space=Shop"]);
    title(&s, &t, "Fix the login");
    let before = get(&s, &t)["names"].clone();
    assert_eq!(before["agent"], "Shop · Fix the login");
    s.json(&["label", &t, "apollo.name=App dev"]);
    s.json(&["server", "restart"]);
    assert_eq!(get(&s, &t)["names"]["agent"], "App dev");
    s.json(&["label", &t, "apollo.name="]);
    assert_eq!(get(&s, &t)["names"], before);
    s.json(&["kill", &t]);
    assert_eq!((get(&s, &t)["state"].as_str(), &get(&s, &t)["names"]), (Some("finished"), &before));
    let all = s.json(&["ls", "--all"]);
    assert_eq!(all["terminals"][0]["agent_name"], "Shop · Fix the login");
}

#[test]
fn what_core_prints_about_an_agent_has_its_name_and_its_address() {
    let s = session();
    let t = agent(&s, "/", &[]);
    title(&s, &t, "Fix the login");
    let human = |args: &[&str]| {
        let out = s.cmd().args(args).output().unwrap();
        format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
    };
    let called = format!("Fix the login ({t})");
    let sent = s.json(&["send", &t, "hi"]);
    assert_eq!((&sent["terminal"], &sent["name"]), (&json!(t), &json!("Fix the login")));
    let waited = s.connect().call(1, "terminal.wait", json!({"terminal": t}))["result"].clone();
    assert_eq!((&waited["terminal"], &waited["name"]), (&json!(t), &json!("Fix the login")));
    s.json(&["kill", &t]);
    let refused = human(&["send", &t, "hi"]);
    assert!(refused.contains(&format!("{called} has finished")), "{refused}");
    let (code, out) = {
        let out = s.cmd().args(["run", "--rm", "sh", "-c", "exit 7"]).output().unwrap();
        (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned())
    };
    assert_eq!((code, out.trim()), (Some(7), "[apc] sh (t2) exited (exit 7)"));
}

#[test]
fn no_title_is_ever_in_a_log() {
    let s = session();
    let config = s.root.join("config/apollo-core/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(config, "log = \"debug\"\n").unwrap();
    let (a, b) = (agent(&s, "/", &[]), agent(&s, "/", &[]));
    place(&s, &a, "t1", 1, "1.1", &["apollo.given-space=Shop"]);
    title(&s, &a, "A secret plan");
    s.cmd().env("APC_TERMINAL_ID", &a).args(["send", &b, "hi"]).output().unwrap();
    s.json(&["keep", &a]);
    s.json(&["server", "restart"]);
    s.json(&["kill", &a]);
    s.apc(&["send", &a, "hi"]);
    for log in ["core.log", "holder.log"] {
        let log = std::fs::read_to_string(s.root.join("state/apollo-core/test").join(log)).unwrap();
        assert!(!log.contains("secret plan"), "{log}");
    }
    let core = std::fs::read_to_string(s.root.join("state/apollo-core/test/core.log")).unwrap();
    assert!(core.contains("space \"Shop\""), "{core}");
}

#[test]
fn an_agent_on_another_machine_is_called_the_same_there_and_here() {
    let (rohan, mut s) = (session(), session());
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.json(&["machine", "add", "rohan"]);
    wait_until("rohan is connected", || s.json(&["machine", "ls"])["machines"][0]["state"] == "connected");
    let there = agent(&rohan, "/", &[]);
    title(&rohan, &there, "Fix the login");
    let here = format!("rohan/{there}");
    let name = |t: &str| get(&s, t)["names"]["agent"].clone();
    wait_until("its name is here", || name(&here) == "Fix the login");
    let on = s.json(&["ls", "--on", "rohan"]);
    assert_eq!(on["terminals"][0]["agent_name"], "Fix the login");
    // It has no line to this core, so the name comes with the message.
    let boss = agent(&s, "/", &[]);
    s.json(&["label", &boss, "apollo.name=Boss"]);
    let sent = s.cmd().env("APC_TERMINAL_ID", &boss).args(["--json", "send", &here, "hi"]).output().unwrap();
    let sent: Value = serde_json::from_slice(&sent.stdout).unwrap();
    assert_eq!((&sent["terminal"], &sent["name"]), (&json!(here), &json!("Fix the login")));
    wait_until("the message", || text(&rohan, &there).contains("got:<apc from=\"Boss\" id=\""));
    let wait = s.connect().call(1, "terminal.wait", json!({"terminal": here, "timeout": 5}));
    assert_eq!(
        (&wait["result"]["terminal"], &wait["result"]["name"]),
        (&json!(here), &json!("Fix the login")),
        "{wait}"
    );
    let both = json!({"terminal": here, "text": "and wait", "wait": true, "timeout": 5});
    let both = s.connect().call(1, "terminal.send", both)["result"].clone();
    assert_eq!((&both["terminal"], &both["name"]), (&json!(here), &json!("Fix the login")), "{both}");
    assert_eq!((&both["wait"]["terminal"], &both["wait"]["name"]), (&json!(here), &json!("Fix the login")), "{both}");
    rohan.connect().call(1, "terminal.report", json!({"terminal": there, "state": "blocked", "kind": "permission"}));
    let refused = String::from_utf8_lossy(&s.apc(&["send", &here, "hi"]).stderr).into_owned();
    assert!(refused.contains(&format!("Fix the login ({here}) is blocked (permission)")), "{refused}");
    // And back: an agent that this core started there tells the one that started it.
    let args = ["--json", "run", "--bg", "--on", "rohan", "sh", "-c", &script(&rohan, AGENT)];
    let child = s.cmd().env("APC_TERMINAL_ID", &boss).args(args).output().unwrap();
    let child: Value = serde_json::from_slice(&child.stdout).unwrap();
    let (child, parent) =
        (child["address"].as_str().unwrap(), get(&rohan, "t2")["parent"].as_str().unwrap().to_string());
    rohan.json(&["label", "t2", "apollo.name=Helper"]);
    wait_until("its name is here", || name(child) == "Helper");
    let back = rohan.cmd().env("APC_TERMINAL_ID", "t2").args(["send", &parent, "done"]).output().unwrap();
    assert!(back.status.success(), "{}", String::from_utf8_lossy(&back.stderr));
    let tag = format!("<apc from=\"Helper\" id=\"{child}\">done</apc>");
    wait_until(&tag, || text(&s, &boss).replace('\n', "").contains(&tag));
    rohan.json(&["kill", &there]);
    let refused = s.apc(&["send", &here, "hi"]);
    let refused = String::from_utf8_lossy(&refused.stderr).into_owned();
    assert!(refused.contains(&format!("Fix the login ({here}) has finished")), "{refused}");
}

#[test]
fn two_with_one_name_are_told_apart_by_their_address() {
    let s = session();
    let (boss, a, b) = (agent(&s, "/", &[]), agent(&s, "/", &[]), agent(&s, "/", &[]));
    for t in [&a, &b] {
        title(&s, t, "Fix the login");
        let sent = s.cmd().env("APC_TERMINAL_ID", t).args(["--json", "send", &boss, "hi"]).output().unwrap();
        assert!(sent.status.success());
        let tag = format!("got:<apc from=\"Fix the login\" id=\"{t}\">hi</apc>");
        wait_until(&tag, || text(&s, &boss).replace('\n', "").contains(&tag));
    }
}

#[test]
fn a_waited_call_and_a_snapshot_have_the_last_names() {
    let s = session();
    s.json(&["ls"]); // starts its core
    let mut events = s.connect();
    let body = "printf '\\033]7501;state=working:app=x\\033\\\\\\033]2;Fix the login\\007'; sleep 1; exit 3";
    let run = json!({"argv": ["sh", "-c", body], "wait": true, "rm": true, "timeout": 20});
    let run = events.call(1, "terminal.run", run)["result"].clone();
    assert_eq!((&run["wait"]["exit_code"], &run["wait"]["name"]), (&json!(3), &json!("Fix the login")), "{run}");
    assert_eq!(run["names"]["agent"], "Fix the login");
    let t = agent(&s, "/", &[]);
    title(&s, &t, "Another one");
    let snapshot = events.call(2, "events.subscribe", json!({}))["result"].clone();
    assert_eq!(snapshot["terminals"][0]["names"], get(&s, &t)["names"], "{snapshot}");
    assert_eq!(snapshot["terminals"][0]["names"]["agent"], "Another one");
    // A message cuts the wait short, and says from whom.
    let boss = agent(&s, "/", &["--name", "boss"]);
    title(&s, &t, "Busy");
    s.connect().call(1, "terminal.report", json!({"terminal": t, "state": "working"}));
    s.connect().call(1, "terminal.report", json!({"terminal": boss, "state": "working"}));
    let wait =
        s.cmd().env("APC_TERMINAL_ID", &t).args(["--json", "wait", &boss]).stdout(std::process::Stdio::piped()).spawn();
    std::thread::sleep(std::time::Duration::from_millis(400));
    s.cmd().env("APC_TERMINAL_ID", &boss).args(["send", &t, "stop"]).output().unwrap();
    let out = wait.unwrap().wait_with_output().unwrap();
    let said: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        (&said["from"], &said["from_name"], &said["name"]),
        (&json!(boss), &json!("boss"), &json!("boss")),
        "{said}"
    );
}

#[test]
fn nobody_can_make_up_the_name_of_somebody_elsewhere() {
    let s = session();
    let t = agent(&s, "/", &[]);
    let send = json!({"terminal": t, "text": "hi", "caller": "box/t7", "caller_name": "Boss"});
    s.connect().call(1, "terminal.send", send);
    wait_until("the message", || text(&s, &t).contains("hi</apc>"));
    assert!(text(&s, &t).contains("<apc from=\"box/t7\" id=\"box/t7\">hi</apc>"), "{}", text(&s, &t));
}

#[test]
fn a_title_that_changed_while_no_core_ran_is_known_at_once() {
    let s = session();
    let t = agent(&s, "/", &[]);
    title(&s, &t, "Before");
    let core = s.json(&["server", "status"])["pid"].as_i64().unwrap();
    unsafe { libc::kill(core as i32, libc::SIGKILL) };
    wait_until("core is gone", || !s.connect_ok());
    let said = s.root.join(format!("{t}.say"));
    std::fs::write(s.root.join("title.part"), "\x1b]2;After\x07").unwrap();
    std::fs::rename(s.root.join("title.part"), &said).unwrap();
    wait_until("it said so", || !said.exists());
    assert_eq!(get(&s, &t)["names"]["agent"], "After");
}

#[test]
fn a_parent_reads_the_names_of_its_children() {
    let s = session();
    let boss = agent(&s, "/", &[]);
    for title in ["One", "Two"] {
        let body = format!("printf '\\033]7501;state=working:app=x\\033\\\\\\033]2;{title}\\007'; sleep 0.5; exit 0");
        let run =
            s.cmd().env("APC_TERMINAL_ID", &boss).args(["--json", "run", "--bg", "sh", "-c", &body]).output().unwrap();
        assert!(run.status.success());
    }
    let wait = s.connect().call(1, "terminal.wait", json!({"terminal": boss, "children": "all", "timeout": 20}));
    let names: Vec<_> =
        wait["result"]["children"].as_array().unwrap().iter().map(|child| child["name"].clone()).collect();
    assert_eq!(names, ["One", "Two"], "{wait}");
}

#[test]
fn a_record_from_before_gets_the_name_of_its_checkout_by_itself() {
    let s = session();
    let folder = s.root.join("shop/src");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::create_dir_all(s.root.join("shop/.git")).unwrap();
    let t = run(&s, &["--cwd", &folder.display().to_string(), "sleep", "100"]);
    wait_until("it was looked at", || get(&s, &t)["foreground"]["name"] == "sleep");
    let core = s.json(&["server", "status"])["pid"].as_i64().unwrap();
    std::thread::sleep(std::time::Duration::from_secs(3)); // saved a while after a change
    unsafe { libc::kill(core as i32, libc::SIGKILL) };
    wait_until("core is gone", || !s.connect_ok());
    let file = s.root.join("state/apollo-core/test/terminals.json");
    let mut saved: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let record = saved["terminals"]["1"].as_object_mut().unwrap();
    assert!(record.remove("checkout").is_some() && record.remove("names").is_some(), "{record:?}");
    std::fs::write(&file, saved.to_string()).unwrap();
    wait_until("its checkout", || get(&s, &t)["names"]["folder"] == "shop");
}

#[test]
fn notes_about_two_with_one_name_have_their_addresses() {
    let s = session();
    let boss = agent(&s, "/", &[]);
    let children = [3, 4].map(|code| {
        let body = format!(
            "printf '\\033]7501;state=working:app=x\\033\\\\\\033]2;Fix the login\\007'; sleep 0.5; exit {code}"
        );
        let run =
            s.cmd().env("APC_TERMINAL_ID", &boss).args(["--json", "run", "--bg", "sh", "-c", &body]).output().unwrap();
        let run: Value = serde_json::from_slice(&run.stdout).unwrap();
        (run["address"].as_str().unwrap().to_string(), code)
    });
    for (t, code) in children {
        let note = format!("<apc>Fix the login ({t}) exited (exit {code})");
        wait_until(&note, || text(&s, &boss).replace('\n', "").contains(&note));
    }
}

#[test]
fn a_waited_send_to_one_that_ends_at_once_still_says_to_whom() {
    let s = session();
    let body = "r state=idle:app=x; read -r l; exit 0";
    let t = run(&s, &["--rm", "--name", "short", "sh", "-c", &script(&s, body)]);
    wait_until("it reports", || get(&s, &t)["reported"] == true);
    let sent = s.connect().call(1, "terminal.send", json!({"terminal": t, "text": "go", "wait": true, "timeout": 10}));
    assert_eq!((&sent["result"]["terminal"], &sent["result"]["name"]), (&json!(t), &json!("short")), "{sent}");
    assert_eq!(
        (&sent["result"]["wait"]["terminal"], &sent["result"]["wait"]["name"]),
        (&json!(t), &json!("short")),
        "{sent}"
    );
}

#[test]
fn the_home_folder_is_a_tilde_and_no_checkout_of_what_is_below() {
    let s = session();
    std::fs::create_dir(s.root.join(".git")).unwrap();
    std::fs::create_dir_all(s.root.join("notes/today")).unwrap();
    let below = s.root.join("notes/today").display().to_string();
    let (home, below) = (agent(&s, &s.root.display().to_string(), &[]), agent(&s, &below, &[]));
    place(&s, &home, "t1", 1, "1.1", &[]);
    wait_until("looked at", || {
        get(&s, &home)["foreground"]["name"].is_string() && get(&s, &below)["foreground"]["name"].is_string()
    });
    let folder = |t: &str| get(&s, t)["names"]["folder"].as_str().unwrap().to_string();
    assert_eq!((folder(&home), folder(&below)), ("~".into(), "today".into()));
    assert_eq!(get(&s, &home)["names"]["agent"], "~ · ~ #1");
}
