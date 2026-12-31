use super::*;
use clap::CommandFactory;

fn parsed(args: &[&str]) -> Cmd {
    Cli::try_parse_from([&["apc"], args].concat()).unwrap().cmd.unwrap()
}

#[test]
fn network_cli_formats_invites_qr_and_status_and_parses_subcommands() {
    let invite_val = json!({
        "id": "deadbeef",
        "token": "apollo-invite/1:abc",
        "admin": true,
        "expires_at": (crate::runtime::now_ms() / 1000) + 600,
    });
    let piped = format_invite_created(&invite_val, None);
    assert!(piped.contains("Run 'apc join'") && piped.contains("  apollo-invite/1:abc"), "{piped}");
    assert!(!piped.contains('▀') && !piped.contains('▄') && !piped.contains('█'), "piped invite must not draw QR");

    let tty = format_invite_created(&invite_val, Some((100, 50)));
    assert!(tty.contains("  apollo-invite/1:abc"));
    assert!(tty.contains('▀') || tty.contains('▄') || tty.contains('█'), "tty invite must include QR");

    let small = format_invite_created(&invite_val, Some((20, 10)));
    assert!(small.contains("  apollo-invite/1:abc") && small.contains("make the window bigger to scan"), "{small}");
    assert!(!small.contains('▀') && !small.contains('▄') && !small.contains('█'));

    let mut warned = invite_val;
    warned["admin"] = false.into();
    warned["os_warning"] = "warning: shares OS account".into();
    assert!(format_invite_created(&warned, None).contains("warning: shares OS account"));

    assert_eq!(format_invite_list(&json!({"invites": []})), "No pending invitations.");
    let list = format_invite_list(&json!({"invites": [{
        "id": "deadbeef",
        "admin": false,
        "inbound": "nobody",
        "outbound": "everyone",
        "invite_expires_at": (crate::runtime::now_ms() / 1000) + 300,
    }]}));
    assert!(list.contains("deadbeef") && list.contains("member") && list.contains("in: nobody"), "{list}");

    let cancel = format_invite_cancel(&json!({"cancelled": 2, "note": "vouchers expire in 10m"}));
    assert!(
        cancel.contains("Cancelled 2 pending invitations.") && cancel.contains("vouchers expire in 10m"),
        "{cancel}"
    );

    let not_joined = format_network_status(&json!({"joined": false}));
    assert!(not_joined.contains("Not joined"), "{not_joined}");

    let qr = render_qr("apollo-invite/1:abc").unwrap();
    let lines: Vec<_> = qr.text.lines().collect();
    assert_eq!(qr.rows, lines.len());
    let top = lines[0].strip_prefix("\x1b[30;107m").unwrap().strip_suffix("\x1b[0m").unwrap();
    assert_eq!(top.chars().count(), qr.cols);
    assert!(top.chars().all(|c| c == ' '));
    assert!(lines[1].contains('█') || lines[1].contains('▀') || lines[1].contains('▄'));

    // Verify key network CLI flags parse cleanly.
    let Cmd::Invite(inv) = parsed(&["invite", "--cancel"]) else { panic!() };
    assert_eq!(inv.cancel.as_deref(), Some(""));
    let Cmd::Invite(inv) = parsed(&["invite", "--cancel", "dead"]) else { panic!() };
    assert_eq!(inv.cancel.as_deref(), Some("dead"));
    let Cmd::Machine { action: MachineCmd::Access(acc) } =
        parsed(&["machine", "access", "box", "--admin", "off", "--outbound", "off", "--extend", "2h"])
    else {
        panic!()
    };
    assert_eq!(
        (acc.machine.as_str(), acc.admin, acc.outbound.as_deref(), acc.extend.as_deref()),
        ("box", Some(false), Some("off"), Some("2h"))
    );
    let Cmd::Machine { action: MachineCmd::Block(blk) } = parsed(&["machine", "block", "box", "--off"]) else {
        panic!()
    };
    assert_eq!((blk.machine.as_str(), blk.off), ("box", true));
}

#[test]
fn the_picker_orders_by_last_change_by_what_needs_you_and_by_name() {
    let t = |address: &str, name: &str, state: Option<&str>, ms: u64| {
        let status = state.map(|s| serde_json::json!({"state": s}));
        serde_json::json!({"address": address, "names": {"agent": name}, "state": "live", "created_ms": 1,
            "status": status, "status_ms": state.map(|_| ms)})
    };
    let all = [
        t("t1", "web", Some("working"), 30),
        t("t2", "api", Some("done"), 20),
        t("t3", "shell", None, 0),
        t("t4", "Docs", Some("blocked"), 10),
        t("t5", "cli", Some("idle"), 40),
    ];
    let orders: Vec<(&str, String)> = orders(&all)
        .into_iter()
        .map(|(name, ts)| (name, ts.iter().map(|t| t["address"].as_str().unwrap()).collect::<Vec<_>>().join(" ")))
        .collect();
    assert_eq!(
        orders,
        [("recent", "t5 t1 t2 t4 t3".into()), ("status", "t4 t1 t5 t2 t3".into()), ("name", "t2 t5 t4 t3 t1".into())]
    );
}

#[test]
fn picker_rows_narrower_than_the_headings_list_without_a_header() {
    let t = serde_json::json!({"address": "t1", "argv": ["pi"], "cwd": "/a"});
    assert_eq!(items(&[t], false).len(), 1);
}

#[test]
fn rows_say_what_an_agent_its_tab_and_its_workspace_are_called() {
    let t = |names: Value| json!({"address": "t1", "argv": ["pi"], "cwd": "/a/bliss", "state": "live", "names": names, "labels": {"ws": "x9"}});
    let (alone, placed) = (json!({"agent": "pi"}), json!({"agent": "Fix 登录", "tab": "review", "workspace": "shop"}));
    let rows = |all: &[Value]| -> Vec<_> { items(all, true).iter().map(|item| picker::plain(&item.rest)).collect() };
    let titles = |rows: &[String]| rows[0].split_whitespace().map(String::from).collect::<Vec<_>>();
    let table = rows(&[t(alone.clone()), t(placed.clone())]);
    assert_eq!(titles(&table), ["AGENT", "TAB", "WORKSPACE", "FOLDER", "PROGRAM", "STATUS"]);
    assert_eq!(
        table[2].split_whitespace().collect::<Vec<_>>(),
        ["Fix", "登录", "review", "shop", "bliss", "pi", "running"]
    );
    assert!(!table.concat().contains("x9"));
    assert_eq!(titles(&rows(&[t(alone)])), ["AGENT", "FOLDER", "PROGRAM", "STATUS"], "no column that is empty");
    // The next column starts at the same place under each name, however wide its characters are.
    let place = |row: &str| picker::cells(&row[..row.find("bliss").unwrap()]);
    assert_eq!(place(&table[1]), place(&table[2]));
    assert_eq!(items(&[t(placed)], false)[0].short, "Fix 登录 \u{b7} bliss");
    let odd = t(json!({"agent": "two\nlines\u{1b}[2J"}));
    assert_eq!(short(&odd)["agent_name"], "two\nlines\u{1b}[2J", "exact as data");
    assert!(!items(&[odd], false)[0].rest.contains("\n"));
}

#[test]
fn json_has_the_names_and_the_folder_it_is_in_now() {
    let names = json!({"agent": "shop · api #2", "short": "api #2", "given": false, "tab": "api #2", "workspace": "shop", "folder": "api", "cwd": "/src/api/lib"});
    let t = json!({"address": "t1", "argv": ["bash"], "cwd": "/launch/start", "names": names});
    let want = json!({"address": "t1", "agent": "bash", "agent_name": "shop · api #2", "tab_name": "api #2", "workspace_name": "shop", "folder": "api", "cwd": "/src/api/lib"});
    assert_eq!(short(&t), want);
}

#[test]
fn human_folders_follow_the_foreground_but_get_keeps_the_launch_folder() {
    for foreground in [json!({"cwd": "/current/work"}), json!({"cwd": null}), Value::Null] {
        let t = json!({"address": "t1", "argv": ["bash"], "cwd": "/launch/start", "foreground": foreground});
        let original = t.clone();
        let cwd = if foreground["cwd"].is_string() { "/current/work" } else { "/launch/start" };
        assert_eq!(folder(&t), cwd.rsplit('/').next().unwrap());
        assert!(picker::plain(&items(std::slice::from_ref(&t), false)[0].rest).contains(&folder(&t)));
        assert!(describe(&t).contains(&format!("  cwd: {cwd}\n")));
        assert_eq!(t, original, "formatting must not change the full get record");
    }
}

#[test]
fn get_keeps_an_unsent_first_message_visible_to_people() {
    let mut t = json!({"address": "t1", "argv": ["pi"], "state": "live"});
    assert!(!describe(&t).contains("first message") && !describe(&t).contains("progress"));
    let mut busy =
        json!({"address": "t1", "state": "live", "turn": 2, "status": {"state": "working"}, "suspended": true});
    assert!(describe(&busy).starts_with("t1 live, working, suspended (turn 2)\n"), "{}", describe(&busy));
    for (progress, shown) in [
        (json!({"state": "normal", "percent": 40, "raw": "4;1;40"}), "40%"),
        (json!({"state": "error", "percent": 7, "raw": "4;2;7"}), "7% (error)"),
        (json!({"state": "indeterminate", "raw": "4;3"}), "indeterminate"),
    ] {
        busy["progress"] = progress;
        assert!(describe(&busy).ends_with(&format!("\n  progress: {shown}")), "{}", describe(&busy));
    }
    busy["progress"] = json!({"state": "none", "raw": "4;0"});
    assert!(!describe(&busy).contains("progress"));
    t["first_message"] = json!({"sent": false, "reason": "output did not settle"});
    assert!(describe(&t).contains("first message NOT sent: output did not settle"));
}

#[test]
fn help_and_manual_name_every_command() {
    let names =
        |text: &str, name: &str| text.split(|c: char| !c.is_ascii_alphanumeric() && c != '-').any(|word| word == name);
    let for_people = ["events", "connect", "server", "schema", "update"];
    let all = Cli::command();
    for name in all.get_subcommands().filter(|c| !c.is_hide_set()).map(|c| c.get_name()) {
        assert!(names(HELP, name), "help misses `{name}`");
        assert!(for_people.contains(&name) || names(SKILL, name), "skill misses `{name}`");
    }
}

/// Which API method each command calls. Methods missing here are API-only.
const COMMANDS: &[(&str, &str)] = &[
    ("run", "terminal.run"),
    ("ls", "terminal.list"),
    ("get", "terminal.get"),
    ("ps", "terminal.processes"),
    ("kill", "terminal.kill"),
    ("rm", "terminal.rm"),
    ("label", "terminal.label"),
    ("keep", "terminal.keep"),
    ("recover", "terminal.recover"),
    ("send", "terminal.send"),
    ("wait", "terminal.wait"),
    ("keys", "terminal.keys"),
    ("interrupt", "terminal.interrupt"),
    ("report", "terminal.report"),
    ("attach", "terminal.attach"),
    ("read", "terminal.read"),
    ("clear", "terminal.clear"),
    ("put", "terminal.put"),
    ("exec", "machine.exec"),
    ("stream", "stream.open"),
    ("forward", "stream.check"),
    ("forward", "stream.open"),
    ("file read", "file.read"),
    ("file write", "file.write"),
    ("file edit", "file.edit"),
    ("file ls", "file.list"),
    ("file stat", "file.stat"),
    ("events", "events.subscribe"),
    ("emit", "events.emit"),
    ("templates", "templates.list"),
    ("schema", "rpc.discover"),
    ("server start", "server.status"),
    ("server status", "server.status"),
    ("server ls", "server.status"),
    ("server rm", "server.status"),
    ("server stop", "server.stop"),
    ("server restart", "server.restart"),
    ("invite", "network.invite.create"),
    ("invite", "network.invite.list"),
    ("invite", "network.invite.cancel"),
    ("network login start", "network.login.start"),
    ("network login wait", "network.login.wait"),
    ("network login cancel", "network.login.cancel"),
    ("network status", "network.status"),
    ("network leave", "network.leave"),
    ("network relays", "network.relays"),
    ("machine add", "machine.add"),
    ("machine ls", "machine.list"),
    ("machine login", "machine.connect"),
    ("machine connect", "machine.connect"),
    ("machine disconnect", "machine.disconnect"),
    ("machine update", "machine.update"),
    ("machine rename", "machine.rename"),
    ("machine rm", "machine.rm"),
    ("machine access", "machine.access"),
    ("machine block", "machine.block"),
];
/// Methods without a command: handshake, exact input (a person has send and
/// keys), opaque document storage, what a client has recovery start and what it
/// parks, and the pieces of a put between cores.
const API_ONLY: &[&str] = &[
    "hello",
    "terminal.write",
    "doc.get",
    "doc.set",
    "doc.list",
    "terminal.resume",
    "terminal.park",
    "ssh_agent.register",
    "terminal.put_begin",
    "terminal.put_chunk",
    "terminal.put_finish",
    "terminal.put_abort",
];

#[test]
fn every_api_method_has_a_command_or_is_api_only() {
    Cli::command().debug_assert();
    for method in crate::api::METHOD_NAMES {
        let covered = COMMANDS.iter().any(|(_, m)| m == method) || API_ONLY.contains(method);
        assert!(covered, "{method} has no command and is not marked API-only");
    }
    for (command, _) in COMMANDS {
        let mut cmd = Cli::command();
        for word in command.split(' ') {
            cmd = cmd.find_subcommand(word).unwrap_or_else(|| panic!("no command `{command}`")).clone();
        }
    }
}

#[test]
fn a_command_line_becomes_the_api_request() {
    let Cmd::Send(p) = parsed(&["send", "t3", "hi there", "--if", "idle", "--wait", "--timeout", "2.5"]) else {
        panic!()
    };
    let want = json!({"terminal": "t3", "text": "hi there", "if": "idle", "force": false, "wait": true, "timeout": 2.5, "caller": null, "if_front": null});
    assert_eq!(to(&p), want);
    assert!(serde_json::from_value::<SendParams>(want).is_ok(), "and the API reads it back");

    let Cmd::Wait(p) = parsed(&["wait", "t3", "--output", "ready"]) else { panic!() };
    assert_eq!(to(&p)["output"], "ready");

    let Cmd::Run(p) = parsed(&["run", "--label", "a=1", "--label", "b=x=y", "--label", "a=2", "sh", "-c", "true"])
    else {
        panic!()
    };
    assert_eq!(to(&p)["labels"], json!({"a": "2", "b": "x=y"}), "an object; values may hold =; the last repeat wins");
    assert_eq!(to(&p)["argv"], json!(["sh", "-c", "true"]));
}

#[test]
fn a_wait_prints_what_happened() {
    let one = |reason: &str| json!({"terminal": "t1", "name": "Fix it", "ended": reason != "timeout", "reason": reason, "status": "working", "turn": 2, "exit_code": 42, "children": []});
    assert!(describe_wait(&one("timeout")).starts_with("Fix it (t1) still running: working"));
    assert!(describe_wait(&one("exit")).starts_with("Fix it (t1) exited (exit 42"));
    let all = json!({"terminal": "t0", "reason": "children", "children": [one("exit")]});
    assert!(describe_wait(&all).starts_with("Fix it (t1) exited"));
    let none = json!({"terminal": "t0", "reason": "children", "children": []});
    assert_eq!(describe_wait(&none), "no children are working");
    let message = json!({"terminal": "t0", "reason": "message", "from": "t2", "children": []});
    assert!(describe_wait(&message).contains("t2"), "{}", describe_wait(&message));
    let mut interrupted = one("message");
    interrupted["ended"] = false.into();
    interrupted["from"] = "t2".into();
    interrupted["from_name"] = "Boss".into();
    assert_eq!(
        describe_wait(&interrupted),
        "a message from Boss (t2) (already in your input)\nFix it (t1) still running: working, turn 2 (wait again to keep waiting)"
    );
}

#[test]
fn older_compares_versions_as_numbers() {
    assert!(older("apollo-core 0.1.9", "apollo-core 0.2.0") && older("apollo-core 0.2.0", "apollo-core 0.10.0"));
    assert!(
        !older("apollo-core 0.2.0", "apollo-core 0.2.0")
            && !older("apollo-core 0.10.0", "apollo-core 0.9.9")
            && !older("apollo-core dev", "apollo-core 0.2.0")
    );
}

#[test]
fn labels_need_a_key() {
    assert!(Cli::try_parse_from(["apc", "label", "t1", "nokey"]).is_err());
    assert!(Cli::try_parse_from(["apc", "label", "t1", "=v"]).is_err());
    let Cmd::Label(p) = parsed(&["label", "t1", "gone="]) else { panic!() };
    assert_eq!(to(&p)["labels"], json!({"gone": ""}), "an empty value removes it");
}

#[test]
fn connect_counts_the_plain_lines_the_core_answers() {
    for (line, answered, last) in [
        (r#"{"jsonrpc":"2.0","id":1,"method":"doc.get"}"#, true, false),
        (r#"{"jsonrpc":"2.0","id":null,"method":"doc.get"}"#, true, false),
        (r#"{"jsonrpc":"2.0","method":"doc.get"}"#, false, false),
        (r#"{"foo":1}"#, true, false),
        ("[1,2]", true, false),
        ("not json", true, false),
        (" \r", false, false),
        (r#"{"id":1,"method":"events.subscribe","params":{}}"#, true, true),
        (r#"{"id":1,"method":"hello","params":{"framed":true}}"#, true, true),
        (r#"{"id":1,"method":"hello","params":{"framed":false}}"#, true, false),
    ] {
        assert_eq!(plain_line(format!("{line}\n").as_bytes()), (answered, last), "{line}");
    }
}

#[test]
fn processes_are_a_tree_with_what_is_in_front_marked() {
    let p = |pid: u32, parent: u32, foreground: bool, argv: &[&str]| json!({"pid": pid, "parent": parent, "foreground": foreground, "name": "sh", "argv": argv});
    let refused = json!({"pid": 90, "parent": 1, "foreground": false, "name": "sudo"});
    // Numbers wrap around: a child can have a lower one than its parent.
    let list = [p(7, 80, true, &["cat", "", "two words", "\u{1b}[2J"]), p(80, 1, false, &["-zsh"]), refused];
    let tree = picker::plain(&process_tree(&json!({"processes": list, "complete": false})));
    let lines: Vec<&str> = tree.lines().collect();
    assert_eq!(lines[0], "\u{25cb} 80    -zsh");
    assert_eq!(lines[1], "\u{25cf} \u{2514}\u{2500} 7  cat \"\" \"two words\" \"\\u{1b}[2J\"");
    assert_eq!(lines[2], "\u{25cb} 90    sudo");
    assert!(lines[3].starts_with("[apc] incomplete"), "{tree}");
}

#[test]
fn sessions_line_up_for_a_person() {
    let table = session_table(&[
        json!({"session": "default", "running": true, "state": "running", "socket": "/run/default.sock", "pid": 7, "version": "0.1.0", "terminals": 12}),
        json!({"session": "x", "running": false, "state": "stopped", "socket": "/run/x.sock"}),
        json!({"session": "y", "running": false, "state": "unknown", "why": "no answer in time", "socket": "/run/y.sock"}),
    ]);
    assert_eq!(
        table,
        "SESSION  CORE     TERMINALS  PID  VERSION  SOCKET\n\
         default  running  12         7    0.1.0    /run/default.sock\n\
         x        stopped  -          -    -        /run/x.sock\n\
         y        unknown  -          -    -        /run/y.sock\n\
         y: no answer in time"
    );
    assert_eq!(session_table(&[]), "no sessions");
}
