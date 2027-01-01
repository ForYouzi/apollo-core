use super::*;

/// PowerShell reads a path with brackets as a pattern, and that is the name of the other one.
#[test]
fn a_session_with_brackets_is_no_other() {
    let alone = Alone::new("brackets");
    let argv = does("echo $APOLLO_PLUGIN_ID", "$env:APOLLO_PLUGIN_ID");
    let args = alone.start("e1", &alone.path("root"), &argv);
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let says = |session: &str, args: &[&str]| {
        let output = alone.command(args).env("APC_SESSION", session).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    for session in ["s1", "s[1]"] {
        let run = |file: &str| read(alone.path(&format!("s/apollo.hooks/sessions/{session}/runs/1/{file}")));
        assert!(says(session, &args).starts_with("started 1 "));
        wait("it ends", || run("code"));
        assert_eq!(run("out").as_deref(), Some("x\n"));
        std::fs::create_dir_all(alone.path(&format!("s/apollo.hooks/sessions/{session}/tables"))).unwrap();
        std::fs::write(alone.path(&format!("s/apollo.hooks/sessions/{session}/tables/tui")), session).unwrap();
        assert!(says(session, &["logs", "99", "9"]).starts_with("1 "));
        assert!(says(session, &["tables"]).ends_with(session));
    }
    std::fs::write(alone.path("s/apollo.hooks/sessions/s[1]/tables/tui"), "").unwrap();
    says("s[1]", &["leave", "tui"]);
    assert_eq!(read(alone.path("s/apollo.hooks/sessions/s1/tables/tui")).as_deref(), Some("s1"));
    assert!(!Path::new(&alone.path("s/apollo.hooks/sessions/s[1]/tables")).exists());
}

/// No system starts a program with so much, however often this tries.
#[test]
fn a_hook_that_gets_too_much_fails_once_and_stops_no_other() {
    let alone = Alone::new("much");
    let much = "a".repeat(if cfg!(windows) { 40_000 } else { 3_000_000 });
    let event = |name: &str, more: &str| {
        format!(r#"{{"event":{{"event":"{name}","data":{{"type":"{name}","workspace_id":"w1"{more}}}}}}}"#)
    };
    let noted = format!(
        r#"{{"waiting":{{"1-a":{},"2-a":{}}}}}"#,
        event("workspace_created", &format!(r#","text":"{much}""#)),
        event("workspace_focused", "")
    );
    alone.core(r#"{"seq":1,"terminals":[]}"#, "", &noted, "null");
    let events = ["workspace.created", "workspace.focused"];
    alone.set(&[alone.plugin("a", "config", &events, &does("echo $APOLLO_PLUGIN_EVENT", "$env:APOLLO_PLUGIN_EVENT"))]);
    let follow = alone.follows();
    assert_eq!(alone.ended("2"), "0\n");
    assert_eq!(alone.run("2/out").as_deref(), Some("workspace.focused\n"));
    // It is not the hook that failed, and the list says so.
    assert_eq!(alone.ended("1"), "long\n");
    let why = "what this command gets is too long for this system, so it did not run\n";
    assert_eq!((alone.run("1/out").unwrap_or_default().as_str(), alone.run("1/err").as_deref()), ("", Some(why)));
    let said = alone.says(&["logs", "2", "9"]);
    assert_eq!((said.split(' ').nth(3), said.ends_with(why)), (Some("long"), true), "{said}");
    std::thread::sleep(NEXT_LOOK);
    assert_eq!((alone.count("once"), alone.run("3/about")), (2, None));
    drop(follow);
    nothing_is_left(&alone);
}

/// It ends with the code that a shell has for a program that it can not start.
#[test]
fn a_hook_that_fails_by_itself_does_not_get_too_much() {
    let alone = Alone::new("fails");
    let (_, number) = alone.started("e1", &alone.path("root"), &does("echo why >&2; exit 126", "exit 126"));
    assert_eq!(alone.ended(&number), "126\n");
    let why = if cfg!(windows) { "" } else { "why\n" };
    assert_eq!(alone.run(&format!("{number}/err")).as_deref(), Some(why));
}

const TAB: &str = r#"{"event":"tab_created","data":{"type":"tab_created","tab_id":"w1:t1","workspace_id":"w1"}}"#;

/// Core dies and this script lives on. A new core has the layout, and nothing that was only in its memory.
#[test]
fn a_change_that_waited_when_core_died_is_heard() {
    let alone = Alone::new("waited");
    // The layout has version 1 now: the first change is written, and the second one never was.
    let noted = format!(r#"{{"waiting":{{"1-a":{{"layout":1,"event":{TAB}}},"2-a":{{"layout":2,"event":{TAB}}}}}}}"#);
    let snapshot = r#"{"seq":1,"terminals":[]}"#;
    alone.core(snapshot, "", &noted, "null");
    alone.set(&[alone.plugin("a", "config", &["tab.created"], &does("echo $APOLLO_TAB_ID", "$env:APOLLO_TAB_ID"))]);
    let follow = alone.follows();
    // It writes twice: what it has to begin itself, and that it did. A new core would refuse the second one.
    wait("the script looked", || alone.told().filter(|told| told["waiting"] == serde_json::json!({})));
    std::fs::write(alone.path("forgot"), "").unwrap();
    std::fs::remove_file(alone.path("told")).unwrap();
    alone.tells(snapshot);
    let told = wait("it looked again", || alone.told());
    // One of the two scripts leaves out a terminal that nobody named.
    let waits = &told["waiting"]["1-a"];
    assert_eq!((&waits["layout"], &waits["event"]), (&serde_json::json!(1), &event_of_tab()));
    assert_eq!(waits["terminal"].as_str().unwrap_or_default(), "");
    assert_eq!(alone.run("1/about"), None, "a client can still write its change");
    std::fs::write(alone.path("clock"), "1020000\n").unwrap();
    alone.tells(snapshot);
    assert_eq!(alone.ended("1"), "0\n");
    assert_eq!(alone.run("1/out").as_deref(), Some("w1:t1\n"));
    wait("nothing waits", || alone.told().filter(|told| told["waiting"] == serde_json::json!({})));
    alone.tells(snapshot);
    std::thread::sleep(NEXT_LOOK);
    assert_eq!((alone.count("once"), alone.run("2/about")), (1, None));
    drop(follow);
    nothing_is_left(&alone);
}

fn event_of_tab() -> serde_json::Value {
    serde_json::from_str(TAB).unwrap()
}

/// Core died while it stopped, and the last program ends when the next core is there already. Or it ends
/// long after that: then it lived on, and nothing begins.
#[test]
fn a_session_begins_when_the_last_program_from_before_ends_soon() {
    for (name, soon) in [("soon", true), ("late", false)] {
        let alone = Alone::new(name);
        let terminal = r#"{"address":"t1","pid":7,"created_ms":1,"labels":{"apollo.pane":"w1:p1"}}"#;
        let noted = format!(r#"{{"waiting":{{"1-a":{{"event":{TAB}}}}}}}"#);
        alone.core(&format!(r#"{{"seq":1,"terminals":[{terminal}]}}"#), terminal, &noted, "null");
        let argv = does("echo $APOLLO_PLUGIN_EVENT", "$env:APOLLO_PLUGIN_EVENT");
        alone.set(&[alone.plugin("a", "config", &["startup", "tab.created"], &argv)]);
        let follow = alone.follows();
        // The others do not wait for that.
        assert_eq!(alone.ended("1"), "0\n");
        assert_eq!(alone.run("1/out").as_deref(), Some("tab.created\n"));
        let told = alone.told().unwrap();
        assert_eq!((&told["started"], &told["begun"]["tui"]), (&false.into(), &false.into()));
        std::fs::write(alone.path("gone"), "").unwrap();
        if !soon {
            std::fs::write(alone.path("long"), "").unwrap();
        }
        alone.tells(r#"{"params":{"seq":2,"type":"lost","terminal":"t1","data":{"reason":"signaled"}}}"#);
        wait("it knows", || alone.told().filter(|told| told["started"] == true && told["begun"]["tui"] == true));
        if soon {
            assert_eq!(alone.ended("2"), "0\n");
            assert_eq!(alone.run("2/out").as_deref(), Some("startup\n"));
        }
        std::thread::sleep(NEXT_LOOK);
        assert_eq!(alone.count("once"), if soon { 2 } else { 1 });
        drop(follow);
        nothing_is_left(&alone);
    }
}

#[test]
fn plugins_whose_names_differ_in_their_case_both_run() {
    let alone = Alone::new("case");
    alone.core(r#"{"seq":1,"terminals":[]}"#, "", "null", "null");
    let argv = does("echo $APOLLO_PLUGIN_ID", "$env:APOLLO_PLUGIN_ID");
    alone.set(&[alone.plugin("foo", "config", &["startup"], &argv)]);
    let table = Table::of("app", &[alone.plugin("Foo", "config", &["startup"], &argv)], cfg!(windows));
    std::fs::write(alone.here("tables/app"), table.file(6)).unwrap();
    let follow = alone.follows();
    let mut said = ["1", "2"].map(|number| {
        alone.ended(number);
        alone.run(&format!("{number}/out")).unwrap()
    });
    said.sort();
    assert_eq!(said, ["Foo\n", "foo\n"]);
    drop(follow);
}

/// What core tells, while its list of terminals is always further.
fn told(
    name: &str,
    events: &str,
    terminals: &str,
    layout: &str,
    hooks: &[&str],
    count: usize,
) -> Vec<(String, String)> {
    let alone = Alone::new(name);
    alone.core(events, terminals, "null", layout);
    let argv = does("printf %s \"$APOLLO_PLUGIN_EVENT_JSON\"", "[Console]::Write($env:APOLLO_PLUGIN_EVENT_JSON)");
    alone.set(&[alone.plugin("a", "config", hooks, &argv)]);
    let follow = alone.follows();
    for number in 1..=count {
        alone.ended(&number.to_string());
    }
    std::thread::sleep(NEXT_LOOK);
    drop(follow);
    let runs = (1..).map_while(|number| alone.run(&format!("{number}/out")));
    let said = runs.map(|out| {
        let event: serde_json::Value = serde_json::from_str(&out).unwrap();
        let text = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_owned();
        (text(&event["data"]["pane_id"]), text(&event["data"]["agent_status"]))
    });
    said.collect()
}

#[test]
fn a_turn_ends_once_when_core_is_further_than_what_it_tells() {
    let labels = r#""address":"t1","turn":1,"cwd":"/","labels":{"apollo.pane":"w1:p1"}"#;
    let status = |state: &str| {
        let status = format!(r#"{{"status":{{"state":"{state}","app":"claude"}}}}"#);
        format!(r#"{{"params":{{"seq":2,"type":"status","terminal":"t1","data":{status}}}}}"#)
    };
    let events = [
        format!(r#"{{"seq":1,"terminals":[{{{labels},"status":null}}]}}"#),
        status("working"),
        status("blocked"),
        status("idle"),
    ];
    let now = format!(r#"{{{labels},"status":{{"state":"idle","app":"claude"}}}}"#);
    let said = told("turn", &events.join("\n"), &now, "null", &["pane.agent_status_changed"], 3);
    let said: Vec<_> = said.iter().map(|(_, status)| status.as_str()).collect();
    assert_eq!(said, ["working", "blocked", "done"]);
}

/// Core forgot the terminal, and the client its pane.
#[test]
fn the_end_of_a_pane_with_an_agent_is_heard() {
    let events = r#"{"seq":1,"terminals":[{"address":"t1","turn":1,"cwd":"/","labels":{"apollo.pane":"w1:p1"},"status":{"state":"idle","app":"claude"}},{"address":"t2","state":"finished","reason":"exited","cwd":"/","labels":{"apollo.pane":"w1:p2"}}]}
{"params":{"seq":2,"type":"status","terminal":"t1","data":{"status":null}}}
{"params":{"seq":3,"type":"finished","terminal":"t1","data":{"reason":"exited"}}}
{"params":{"seq":4,"type":"finished","terminal":"t3","data":{"reason":"killed"}}}"#;
    let said = told("end", events, "", r#"{"workspaces":[]}"#, &["pane.exited"], 1);
    assert_eq!(said, [("w1:p1".to_owned(), String::new())]);
    // The pane is still there, and no client has noted its terminal. gawk 5.3.2 broke here, which is
    // the awk of Ubuntu 26.04.
    let layout = r#"{"workspaces":[{"id":"w1","cwd":"/","tabs":[{"id":"w1:t1","panes":{"w1:p1":{}}}]}]}"#;
    let said = told("end2", events, "", layout, &["pane.exited"], 1);
    assert_eq!(said, [("w1:p1".to_owned(), String::new())]);
}

/// As when Windows uses UTF-8 for all programs. What .NET writes there begins with a mark.
#[cfg(windows)]
#[test]
fn core_is_asked_in_plain_text_when_the_console_has_utf_8() {
    let alone = Alone::new("mark");
    alone.core(r#"{"seq":1,"terminals":[]}"#, "", "null", "null");
    alone.set(&[alone.plugin("a", "config", &["startup"], &does("", "exit 0"))]);
    alone.says(&["tables"]);
    let words = [
        powershell(),
        vec!["-File".into(), alone.path(&format!("s/apollo.hooks/hooks-{VERSION}.ps1")), "follow".into()],
    ]
    .concat();
    let line = words.iter().map(|word| format!("\"{word}\"")).collect::<Vec<_>>().join(" ");
    alone.program("follow", "", &format!("@chcp 65001 >nul\r\n@{line}\r\n"));
    let mut own = Command::new("cmd.exe");
    own.args(["/d", "/c"]).arg(alone.path("follow.cmd"));
    for (name, value) in alone.command(&["follow"]).get_envs() {
        if let Some(value) = value {
            own.env(name, value);
        }
    }
    let follow = Follows(own.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    assert_eq!(alone.ended("1"), "0\n");
    drop(follow);
}
