//! `apc run` works like a bash tool: it waits until the program is not
//! working (it exits, or says it is idle, done, blocked or error) and hands
//! back the output, the exit code as its own. A timeout leaves it running.

#![cfg(unix)] // Windows: tests/windows.rs

mod common;

use common::*;

fn apc(s: &Session, args: &[&str]) -> (i32, String) {
    let out = s.apc(args);
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned())
}

#[test]
fn initial_size_is_optional_and_applies_before_the_program_starts() {
    use serde_json::{Value, json};
    let s = Session::new();
    s.json(&["server", "start"]);
    let mut conn = s.connect();
    for (id, size, expected) in [(1, Value::Null, "120 200"), (2, json!({"cols": 73, "rows": 19}), "19 73")] {
        let mut params = json!({"argv": ["sh", "-c", "stty size"], "wait": true});
        if !size.is_null() {
            params["size"] = size;
        }
        let reply = conn.call(id, "terminal.run", params);
        assert_eq!(reply["result"]["output"].as_str().unwrap().trim(), expected, "{reply}");
    }
    for size in [json!({"cols": 0, "rows": 19}), json!({"cols": 73, "rows": 0}), json!({"cols": 73})] {
        let reply = conn.call(3, "terminal.run", json!({"argv": ["sh", "-c", "stty size"], "size": size}));
        assert_eq!(reply["error"]["data"]["kind"], "invalid_params", "{reply}");
    }
}

#[test]
fn initial_display_answers_the_programs_first_color_query() {
    use serde_json::json;
    let s = Session::new();
    s.json(&["server", "start"]);
    let mut conn = s.connect();
    // Asks for the background at once, like a TUI at startup, before any viewer attaches.
    let probe = "stty raw -echo min 0 time 10; printf '\\033]11;?\\033\\\\'; r=$(dd bs=256 count=1 2>/dev/null); \
                 stty sane; printf '%s' \"$r\" | od -An -c | tr -d ' \\n'";
    let params = json!({"argv": ["sh", "-c", probe], "wait": true, "display": {"bg": "#fbfcfb"}});
    let reply = conn.call(1, "terminal.run", params);
    assert!(reply["result"]["output"].as_str().unwrap().contains("fbfb/fcfc/fbfb"), "{reply}");
}

#[test]
fn xtversion_matches_the_programs_terminal_identity() {
    use serde_json::json;
    let s = Session::new();
    s.json(&["server", "start"]);
    let mut conn = s.connect();
    let probe = r#"
        stty raw -echo min 0 time 10
        printf '\033[>0q'
        reply=$(dd bs=256 count=1 2>/dev/null)
        stty sane
        expected=$(printf '\033P>|%s%s\033\\' "$TERM_PROGRAM" "${TERM_PROGRAM_VERSION:+ $TERM_PROGRAM_VERSION}")
        if [ "$reply" = "$expected" ]; then printf 'matched'; else printf 'unexpected XTVERSION reply'; fi
        printf ' version=%s\n' "$TERM_PROGRAM_VERSION"
    "#;
    for (id, env, version) in [
        (1, json!({}), ghostty_vt::VERSION),
        (2, json!({"TERM_PROGRAM": "client"}), ""),
        (3, json!({"TERM_PROGRAM_VERSION": "custom"}), "custom"),
    ] {
        let params = json!({"argv": ["sh", "-c", probe], "env": env, "wait": true});
        let reply = conn.call(id, "terminal.run", params);
        assert_eq!(reply["result"]["output"].as_str().unwrap().trim(), format!("matched version={version}"), "{reply}");
    }
}

#[test]
fn callers_use_the_cores_terminal_identity() {
    let mut s = Session::new();
    s.env.extend(
        [("TERM", "dumb"), ("COLORTERM", ""), ("TERM_PROGRAM", "agent"), ("TERM_PROGRAM_VERSION", "1")]
            .map(|(k, v)| (k.into(), v.into())),
    );
    let probe =
        r#"sh -c 'printf "identity=%s:%s:%s:%s\n" "$TERM" "$COLORTERM" "$TERM_PROGRAM" "${TERM_PROGRAM_VERSION-}"'"#;
    let expected = format!("identity=xterm-256color:truecolor:ghostty:{}", ghostty_vt::VERSION);
    let (code, out) = apc(&s, &["run", probe]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(out.trim(), expected, "{out:?}");

    // The outer pane supplies a real PTY to the nested CLI.
    let command =
        format!("TERM=xterm-kitty COLORTERM=24bit TERM_PROGRAM=kitty TERM_PROGRAM_VERSION=0.40 {BIN} run {probe}");
    let (code, out) = apc(&s, &["run", "sh", "-c", &command]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(out.trim(), expected, "{out:?}");

    let reply = s.connect().call(
        1,
        "terminal.run",
        serde_json::json!({
            "argv": ["sh", "-c", "printf '%s:%s:%s:%s' \"$TERM\" \"$COLORTERM\" \"$TERM_PROGRAM\" \"$TERM_PROGRAM_VERSION\""],
            "env": {"TERM": "vt100", "COLORTERM": "24bit", "TERM_PROGRAM": "client", "TERM_PROGRAM_VERSION": "2"},
            "wait": true
        }),
    );
    assert_eq!(reply["result"]["output"].as_str().unwrap().trim(), "vt100:24bit:client:2", "{reply}");
}

/// Prints `TERM:COLORTERM:TERM_PROGRAM:TERM_PROGRAM_VERSION`, then stays.
const IDENTITY: &str = r#"printf 'identity=%s:%s:%s:%s.\n' "$TERM" "$COLORTERM" "$TERM_PROGRAM" "${TERM_PROGRAM_VERSION-unset}"; exec cat"#;

/// A terminal as an app starts one: with the terminal type the app wants.
fn app_terminal(s: &Session) -> String {
    let env = serde_json::json!({
        "TERM": "xterm-app", "COLORTERM": "24bit", "TERM_PROGRAM": "kitty", "TERM_PROGRAM_VERSION": "apollo 1", "OTHER": "x",
    });
    let started = s.connect().call(1, "terminal.run", serde_json::json!({"argv": ["cat"], "env": env}));
    started["result"]["address"].as_str().unwrap().to_owned()
}

#[test]
fn helpers_get_the_terminal_type_an_app_gave_their_starter() {
    let s = Session::new();
    s.json(&["server", "start"]);
    let app = app_terminal(&s);
    let start = |caller: &str| {
        as_parent(&s, caller, &["run", "--bg", "sh", "-c", IDENTITY])["address"].as_str().unwrap().to_owned()
    };
    let helper = start(&app);
    wait_until("the app's type", || text(&s, &helper).contains("identity=xterm-app:24bit:kitty:apollo 1."));
    assert_eq!(get(&s, &helper)["identity"], "kitty apollo 1", "XTVERSION answers the same");
    let grandchild = start(&helper);
    wait_until("the helper's helper too", || {
        text(&s, &grandchild).contains("identity=xterm-app:24bit:kitty:apollo 1.")
    });
    let state = std::fs::read_to_string(s.root.join("state/apollo-core/test/terminals.json")).unwrap();
    let state: serde_json::Value = serde_json::from_str(&state).unwrap();
    let saved = &state["terminals"][helper.trim_start_matches('t')]["restart_env"];
    assert_eq!(saved["TERM_PROGRAM"], "kitty", "recovery starts it the same way: {saved}");
    assert!(saved.get("OTHER").is_none(), "only the terminal type is passed on: {saved}");

    // Without an app there is nothing to pass on.
    let plain = run(&s, &["cat"]);
    let child = start(&plain);
    let default = format!("identity=xterm-256color:truecolor:ghostty:{}.", ghostty_vt::VERSION);
    wait_until("core's default", || text(&s, &child).contains(&default));
}

#[test]
fn a_helpers_own_terminal_type_wins_over_its_starters() {
    let s = Session::new();
    s.json(&["server", "start"]);
    let app = app_terminal(&s);
    let mut conn = s.connect();
    let mut id = 1;
    let mut started = |env: serde_json::Value| {
        id += 1;
        let params = serde_json::json!({"argv": ["sh", "-c", IDENTITY], "caller": app, "env": env});
        conn.call(id, "terminal.run", params)
    };
    for (env, expected) in [
        (serde_json::json!({"TERM": "vt100"}), "vt100:24bit:kitty:apollo 1."),
        // A program and its version belong together: neither is filled in alone.
        (serde_json::json!({"TERM_PROGRAM": "mine"}), "xterm-app:24bit:mine:unset."),
        (serde_json::json!({"TERM_PROGRAM_VERSION": "7"}), "xterm-app:24bit:ghostty:7."),
        (serde_json::Value::Null, "xterm-app:24bit:kitty:apollo 1."),
    ] {
        let reply = started(env);
        let t = reply["result"]["address"].as_str().unwrap_or_else(|| panic!("{reply}")).to_owned();
        wait_until(expected, || text(&s, &t).contains(&format!("identity={expected}")));
    }
    let refused = started(serde_json::json!("TERM=x"));
    assert_eq!(refused["error"]["data"]["kind"], "invalid_params", "{refused}");
}

#[test]
fn a_quick_command_returns_its_output_and_exit_code_and_leaves_no_note() {
    let mut s = Session::new();
    s.env.push(("APC_QUIET_MS".into(), "0".into()));
    let parent = run(&s, &["sh", "-c", &script(&s, "r state=idle; cat")]);
    let out = s.cmd().env("APC_TERMINAL_ID", &parent).args(["run", "sh", "-c", "echo hi; exit 3"]).output().unwrap();
    assert_eq!(out.status.code(), Some(3), "the program's exit code");
    assert!(String::from_utf8_lossy(&out.stdout).contains("hi"));
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert!(!text(&s, &parent).contains("<apc>"), "it saw the exit itself: no note\n{}", text(&s, &parent));

    let (code, out) = apc(&s, &["run", "echo a && echo b | tr b c"]);
    assert_eq!(code, 0);
    assert!(out.contains("a\nc"), "one quoted string is a shell line: {out:?}");
}

#[test]
fn a_waited_run_with_rm_returns_output_and_exit_before_removing_the_terminal() {
    let s = Session::new();
    let (code, out) = apc(&s, &["run", "--rm", "sh", "-c", "echo finished; exit 7"]);
    assert_eq!(code, 7, "{out:?}");
    assert_eq!(out.trim(), "finished\n[apc] sh (t1) exited (exit 7)");
    assert!(!s.apc(&["get", "t1"]).status.success());
}

#[test]
fn restart_removes_a_saved_finished_rm_terminal() {
    let s = Session::new();
    s.json(&["run", "echo finished"]);
    s.json(&["server", "stop"]);

    // A core that exited before returning a waited run's result can leave this record behind.
    let state = s.root.join("state/apollo-core/test");
    let path = state.join("terminals.json");
    let snapshot = state.join("screens/t1.snap");
    let mut registry: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert!(snapshot.is_file());
    registry["terminals"]["1"]["rm"] = true.into();
    std::fs::write(&path, serde_json::to_vec(&registry).unwrap()).unwrap();

    s.json(&["server", "restart"]);
    assert_eq!(s.err(&["get", "t1"]).1["error"]["kind"], "not_found");
    assert!(!snapshot.exists());
}

#[test]
fn pagers_never_hold_a_run_and_huge_output_keeps_its_tail() {
    let s = Session::new();
    let repo = s.root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    let r = repo.display().to_string();
    let setup = format!(
        "cd {r} && git init -q && for i in $(seq 1 150); do git -c user.name=t -c user.email=t@t commit -q --allow-empty -m c$i; done"
    );
    assert!(std::process::Command::new("sh").args(["-c", &setup]).status().unwrap().success());
    // Longer than the 120-row screen: git would open less and wait.
    let (code, out) = apc(&s, &["run", "--timeout", "10", "--cwd", &r, "git", "log", "--oneline"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains(" c1\n") || out.trim_end().ends_with(" c1"), "all of it, no pager");

    let (code, out) = apc(&s, &["run", "awk 'BEGIN{for(i=1;i<=1000;i++) printf \"%0180d\\n\", i}'"]);
    assert_eq!(code, 0);
    assert!(out.len() < 60_000, "capped: {} bytes", out.len());
    assert!(out.starts_with("[apc] earlier output cut: apc read t"), "{}", &out[..100]);
    assert!(out.trim_end().ends_with(&format!("{:0180}", 1000)), "the tail is kept");
}

#[test]
fn a_program_that_says_it_stopped_working_returns_and_a_slow_one_keeps_running() {
    let s = Session::new();
    let (code, out) = apc(
        &s,
        &["run", "sh", "-c", &script(&s, "r state=working; echo busy; sleep 0.4; echo ready; r state=idle; cat")],
    );
    assert_eq!(code, 0);
    assert!(out.contains("ready") && out.contains("idle"), "back once idle, not at working: {out:?}");

    let (code, out) = apc(&s, &["run", "--timeout", "0.5", "sh", "-c", "echo started; sleep 100"]);
    assert_eq!(code, 124, "timed out, like timeout(1)");
    assert!(out.contains("started") && out.contains("still running as sh (t2)"), "{out:?}");
    assert_eq!(get(&s, "t2")["state"], "live");

    let started = s.json(&["run", "--bg", "sleep", "100"]);
    assert_eq!((started["address"].as_str(), started["state"].as_str()), (Some("t3"), Some("live")), "--bg: at once");
    let full = s.json(&["run", "sh", "-c", "echo json"]);
    assert_eq!(
        (full["wait"]["exit_code"].as_i64(), full["output"].as_str().map(str::trim)),
        (Some(0), Some("json")),
        "{full}"
    );
}

/// Two cores, `local` with `rohan` added, both started with these variables.
fn two_machines(env: &[(&str, &str)]) -> (Session, Session) {
    let (mut rohan, mut s) = (Session::new(), Session::new());
    for session in [&mut rohan, &mut s] {
        session.env.extend(env.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    }
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    // Started by hand, a core takes the environment it is given.
    rohan.json(&["server", "start"]);
    s.json(&["server", "start"]);
    s.json(&["machine", "add", "rohan"]);
    (rohan, s)
}

#[test]
fn literal_runs_the_program_even_when_a_template_has_its_name() {
    let (rohan, s) = two_machines(&[]);
    for session in [&rohan, &s] {
        let dir = session.root.join("config/apollo-core/templates");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("sleep.md"), "---\nready: quiet\ncommand: echo from-the-template; cat\n---\n").unwrap();
    }
    for on in [&[][..], &["--on", "rohan"]] {
        let t = run(&s, &[on, &["sleep", "100"]].concat());
        assert_eq!(get(&s, &t)["template"], "sleep");
        let t = run(&s, &[on, &["--literal", "sleep", "100"]].concat());
        let r = get(&s, &t);
        assert_eq!((&r["template"], &r["argv"]), (&serde_json::Value::Null, &serde_json::json!(["sleep", "100"])));
    }
    // What follows a program is its own, also what looks like a flag of apc.
    let (_, out) = apc(&s, &["run", "--literal", "echo", "--name", "x"]);
    assert_eq!(out.trim(), "--name x");
}

/// Prints these variables as `vars=A:B.`, `unset` for the missing ones, then stays.
fn print_vars(names: &[&str]) -> String {
    let values: Vec<String> = names.iter().map(|n| format!("${{{n}-unset}}")).collect();
    format!("echo \"vars={}.\"; exec cat", values.join(":"))
}

#[test]
fn unset_variables_are_missing_also_after_a_recovery() {
    let (_rohan, s) = two_machines(&[("LANE_SECRET", "of-the-core"), ("LANE_KEPT", "kept")]);
    let vars = print_vars(&["LANE_SECRET", "LANE_KEPT"]);
    for on in [&[][..], &["--on", "rohan"]] {
        let t = run(&s, &[on, &["sh", "-c", &vars]].concat());
        wait_until("the core's own", || text(&s, &t).contains("vars=of-the-core:kept."));
        let t = run(&s, &[on, &["--unset", "LANE_SECRET", "--unset", "LANE_NEVER", "sh", "-c", &vars]].concat());
        wait_until("one unset", || text(&s, &t).contains("vars=unset:kept."));
    }
    // Unset and set: set.
    let params =
        serde_json::json!({"argv": ["sh", "-c", vars], "unset_env": ["LANE_SECRET"], "env": {"LANE_SECRET": "mine"}});
    let t = s.connect().call(1, "terminal.run", params)["result"]["address"].as_str().unwrap().to_string();
    wait_until("set again", || text(&s, &t).contains("vars=mine:kept."));

    let params =
        serde_json::json!({"argv": ["sleep", "100"], "keep": true, "unset_env": ["LANE_SECRET"], "history_mb": 0});
    let t = s.connect().call(1, "terminal.run", params)["result"]["address"].as_str().unwrap().to_string();
    let old = get(&s, &t)["pid"].as_i64().unwrap();
    let holder = s.json(&["server", "status"])["holder"]["pid"].as_i64().unwrap();
    unsafe { libc::kill(holder as i32, libc::SIGKILL) };
    wait_until("recovery", || get(&s, &t)["pid"].as_i64().is_some_and(|p| p != old));
    s.json(&["send", &t, vars.trim_end_matches("; exec cat")]);
    wait_until("still unset", || text(&s, &t).contains("vars=unset:kept."));
    s.json(&["send", &t, "seq 20000; echo done-$((1+1))"]);
    let all = || s.json(&["read", &t, "--lines", "30000"])["text"].as_str().unwrap().to_string();
    wait_until("it printed all", || all().contains("done-2"));
    assert!(all().lines().count() < 1000, "its own scrollback limit too: {}", all().lines().count());

    for name in ["APC_SESSION", "APC_TERMINAL_ID", "TERM", "PWD", "OSC7577_TOKEN", "", "A=B"] {
        for on in [&[][..], &["--on", "rohan"]] {
            let (_, err) = s.err(&[&["run", "--bg", "--unset", name], on, &["true"]].concat());
            assert_eq!(err["error"]["kind"], "invalid_params", "{name}: {err}");
        }
    }
}

#[test]
fn an_unset_terminal_type_does_not_come_back_from_the_starter_or_the_defaults() {
    let (_rohan, s) = two_machines(&[]);
    let app = app_terminal(&s);
    let vars = print_vars(&["TERM", "COLORTERM", "TERM_PROGRAM", "TERM_PROGRAM_VERSION"]);
    for on in [&[][..], &["--on", "rohan"]] {
        let start = |unset: &[&str]| {
            let args = [&["run", "--bg"], on, unset, &["sh", "-c", &vars]].concat();
            as_parent(&s, &app, &args)["address"].as_str().unwrap().to_owned()
        };
        for (unset, expected) in [
            (&["--unset", "COLORTERM"][..], "xterm-app:unset:kitty:apollo 1."),
            (&["--unset", "TERM_PROGRAM"], "xterm-app:24bit:unset:unset."),
            // A program and its version belong together: without its version it isn't the starter's.
            (&["--unset", "TERM_PROGRAM_VERSION"], "xterm-app:24bit:ghostty:unset."),
        ] {
            let t = start(unset);
            wait_until(expected, || text(&s, &t).contains(&format!("vars={expected}")));
        }
        // Nor for the helpers of a terminal that was started without one.
        let without = ["--unset", "COLORTERM", "--unset", "TERM_PROGRAM"];
        let bare = as_parent(&s, &app, &[&["run", "--bg"], &without[..], &["sleep", "100"]].concat());
        // Those come on top of a value that is right, never in place of a wrong one.
        for wrong in [serde_json::json!("TMUX"), serde_json::Value::Null] {
            let params = serde_json::json!({"argv": ["true"], "caller": bare["address"], "unset_env": wrong});
            let reply = s.connect().call(1, "terminal.run", params);
            assert_eq!(reply["error"]["data"]["kind"], "invalid_params", "{reply}");
        }
        let args = [&["run", "--bg"], on, &["sh", "-c", &vars]].concat();
        let helper = as_parent(&s, bare["address"].as_str().unwrap(), &args)["address"].as_str().unwrap().to_owned();
        let expected = "xterm-app:unset:unset:unset.";
        wait_until(expected, || text(&s, &helper).contains(&format!("vars={expected}")));
    }
}

#[test]
fn each_terminal_keeps_as_much_history_as_it_was_given() {
    let (rohan, s) = two_machines(&[]);
    let start = |more: serde_json::Value| {
        let mut params = serde_json::json!({
            "argv": ["sh", "-c", "seq 100000; echo done; exec cat"], "size": {"cols": 16, "rows": 10},
        });
        params.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        s.connect().call(1, "terminal.run", params)
    };
    let kept = |t: &str| {
        let r = s.json(&["read", t, "--lines", "200000"]);
        let text = r["text"].as_str().unwrap();
        assert!(text.ends_with("100000\ndone"), "{t} has it all");
        (text.lines().count(), r["complete"].as_bool().unwrap())
    };
    for on in [serde_json::Value::Null, "rohan".into()] {
        let address = |mb: serde_json::Value| {
            let reply = start(serde_json::json!({"on": on, "history_mb": mb}));
            let t = reply["result"]["address"].as_str().unwrap_or_else(|| panic!("{reply}")).to_string();
            wait_until("it printed all", || s.json(&["read", &t])["text"].as_str().unwrap().ends_with("done"));
            t
        };
        let (small, large, none) = (address(1.into()), address(20.into()), address(0.into()));
        let before = [kept(&small), kept(&large), kept(&none)];
        assert!(before[0].0 < 50_000 && !before[0].1, "{before:?}");
        assert_eq!(before[1], (100_001, true));
        assert!(before[2].0 < 1000, "{before:?}");
        // More output after the restart: the limit holds, not only what was saved.
        let core = if on.is_null() { &s } else { &rohan };
        core.json(&["server", "restart"]);
        wait_until("the machine is back", || s.apc(&["get", &small]).status.success());
        assert_eq!([kept(&small), kept(&large), kept(&none)], before);
    }
    for bad in [serde_json::json!(-1), serde_json::json!(1025), serde_json::json!("10")] {
        let reply = start(serde_json::json!({"history_mb": bad}));
        assert_eq!(reply["error"]["data"]["kind"], "invalid_params", "{reply}");
    }
}
