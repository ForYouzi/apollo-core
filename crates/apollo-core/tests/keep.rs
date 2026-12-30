#![cfg(unix)]
mod common;
use common::*;
use std::time::Duration;

#[test]
fn kept_terminals_close_only_on_exit_or_kill() {
    let s = Session::new();
    let t = run(&s, &["--keep", "sh", "-c", "exit 3"]);
    wait_until("exit", || get(&s, &t)["state"] == "finished");
    assert_eq!(get(&s, &t)["reason"], "exited");
    let t = run(&s, &["sleep", "100"]);
    assert_eq!(s.json(&["keep", &t])["keep"], true);
    assert_eq!(s.json(&["keep", &t, "--off"])["keep"], false);
    s.json(&["keep", &t]);
    assert_eq!(s.json(&["kill", &t])["reason"], "killed");
    let shell = run(&s, &["--keep"]);
    assert_eq!(get(&s, &shell)["keep"], true);
    assert!(get(&s, &shell)["pid"].is_number());
    s.json(&["kill", &shell]);
}

#[test]
fn lost_kept_terminal_restarts_in_place_in_its_last_folder() {
    let mut s = Session::new();
    s.env.push(("APC_FOREGROUND_MS".into(), "30".into()));
    s.env.push(("TERM".into(), "vt100".into()));
    s.env.push(("TERM_PROGRAM".into(), "keep-test".into()));
    s.env.push(("COLORTERM".into(), "".into()));
    s.env.push(("TERM_PROGRAM_VERSION".into(), "1".into()));
    s.env.push(("APC_KEEP_TEST".into(), "preserved".into()));
    s.json(&["server", "start"]);
    let dir = s.root.join("last");
    std::fs::create_dir(&dir).unwrap();
    let canonical_dir = std::fs::canonicalize(&dir).unwrap();
    let t = run(&s, &["--keep", "--name", "kept", "sh", "-c", &format!("cd {}; exec sleep 100", dir.display())]);
    wait_until("folder observed", || get(&s, &t)["foreground"]["cwd"] == canonical_dir.display().to_string());
    let mut events = s.connect();
    assert!(events.call(1, "events.subscribe", serde_json::json!({"terminal": t}))["result"].is_object());
    let mut viewer = framed::Viewer::attach(&s, &t, 91, 29, serde_json::json!({}));
    let old = get(&s, &t)["pid"].as_i64().unwrap();
    let holder = s.json(&["server", "status"])["holder"]["pid"].as_i64().unwrap();
    unsafe {
        libc::kill(holder as i32, libc::SIGKILL);
    }
    wait_until("replacement shell", || {
        let r = get(&s, &t);
        r["state"] == "live" && r["pid"].as_i64().is_some_and(|p| p != old)
    });
    viewer.until("loss closes the stream", |v| v.closed.is_some());
    assert_eq!(viewer.closed.as_ref().unwrap()["reason"], "holder_lost");
    let event = next_event(&mut events, |e| e["params"]["type"] == "restarted");
    assert_eq!(event["params"]["data"]["address"], t);
    let r = get(&s, &t);
    assert_eq!(r["cwd"], canonical_dir.display().to_string());
    assert_eq!(r["name"], "kept");
    let version = ghostty_vt::VERSION;
    assert_eq!(r["identity"], format!("ghostty {version}"));
    assert_eq!((r["cols"].as_u64(), r["rows"].as_u64()), (Some(91), Some(29)));
    let mut viewer = framed::Viewer::attach(&s, &t, 91, 29, serde_json::json!({}));
    s.json(&[
        "send",
        &t,
        "printf 'kept-env:%s:%s:%s:%s:%s\\n' \"$TERM\" \"$COLORTERM\" \"$TERM_PROGRAM\" \"${TERM_PROGRAM_VERSION-}\" \"$APC_KEEP_TEST\"",
    ]);
    viewer.shows(&format!("kept-env:xterm-256color:truecolor:ghostty:{version}:preserved"));
    assert_eq!(s.json(&["ls"])["terminals"].as_array().unwrap().len(), 1);
    assert!(!pid_alive(old));
}

#[test]
fn kept_terminal_survives_core_crash_and_recovers_if_its_holder_is_also_lost() {
    let s = Session::new();
    let t = run(&s, &["--keep", "sleep", "100"]);
    let config = s.root.join("config/apollo-core/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, r#"shell = ["/bin/sh", "-c", "echo configured-restore; exec /bin/sh"]"#).unwrap();
    let old = get(&s, &t)["pid"].as_i64().unwrap();
    let status = s.json(&["server", "status"]);
    unsafe {
        libc::kill(status["pid"].as_i64().unwrap() as i32, libc::SIGKILL);
    }
    wait_until("core gone", || !s.connect_ok());
    assert_eq!(get(&s, &t)["pid"], old, "surviving holder is adopted, not replaced");
    let status = s.json(&["server", "status"]);
    unsafe {
        libc::kill(status["pid"].as_i64().unwrap() as i32, libc::SIGKILL);
        libc::kill(status["holder"]["pid"].as_i64().unwrap() as i32, libc::SIGKILL);
    }
    wait_until("core gone again", || !s.connect_ok());
    wait_until("replacement on start", || get(&s, &t)["pid"].as_i64().is_some_and(|p| p != old));
    assert_eq!(get(&s, &t)["state"], "live");
    wait_until("configured restored shell", || text(&s, &t).contains("configured-restore"));
    assert!(!pid_alive(old));
}

#[test]
fn failed_shell_restart_stays_live_and_retries() {
    use std::os::unix::fs::PermissionsExt;
    let mut s = Session::new();
    let shell = s.root.join("shell");
    s.env.push(("SHELL".into(), shell.display().to_string()));
    let t = run(&s, &["--keep", "--rm", "sleep", "100"]);
    s.json(&["server", "stop"]);
    let r = get(&s, &t);
    assert_eq!(r["state"], "live");
    assert!(r["finished_ms"].is_null());
    std::fs::write(&shell, "#!/bin/sh\nexec /bin/sh\n").unwrap();
    std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o700)).unwrap();
    // Failed attempts back off for 1.5, 3, then 6 seconds: already longer than wait_until allows.
    wait_until_for("retry succeeds", std::time::Duration::from_secs(30), || get(&s, &t)["pid"].is_number());
    assert_eq!(s.json(&["ls"])["terminals"].as_array().unwrap().len(), 1);
    let r = get(&s, &t);
    assert!(r["reason"].is_null());
    assert_eq!(s.json(&["kill", &t])["reason"], "killed", "--rm removes it once kill has its record");
    assert_eq!(s.err(&["get", &t]).1["error"]["kind"], "not_found");
}

#[test]
fn every_kill_of_an_rm_terminal_gets_its_last_record_and_nothing_stays() {
    let s = Session::new();
    // It takes its time to end, so that all of them wait for it.
    let t = run(&s, &["--rm", "sh", "-c", "trap 'sleep 0.3; exit' HUP TERM; echo up; while :; do sleep 0.05; done"]);
    wait_until("the trap", || text(&s, &t).contains("up"));
    let ends = std::thread::scope(|scope| {
        let kill = || s.connect().call(1, "terminal.kill", serde_json::json!({"terminal": t}));
        let calls: Vec<_> = (0..6).map(|_| scope.spawn(kill)).collect();
        calls.into_iter().map(|call| call.join().unwrap()).collect::<Vec<_>>()
    });
    assert!(ends.iter().all(|r| r["result"]["reason"] == "killed"), "{ends:#?}");
    assert_eq!(s.json(&["ls", "--all"])["terminals"], serde_json::json!([]));
    assert_eq!(s.err(&["kill", &t]).1["error"]["kind"], "not_found");
}

#[test]
fn an_rm_child_goes_when_the_wait_that_held_it_gives_up() {
    let s = Session::new();
    let parent = run(&s, &["sleep", "100"]);
    let child = |args: &[&str]| as_parent(&s, &parent, args)["address"].as_str().unwrap().to_owned();
    let gone = child(&["run", "--bg", "--rm", "sleep", "100"]);
    child(&["run", "--bg", "sleep", "100"]);
    std::thread::scope(|scope| {
        scope.spawn(|| as_parent(&s, &parent, &["wait", "--children", "all", "--timeout", "1"]));
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert_eq!(s.json(&["kill", &gone])["reason"], "killed");
    });
    assert_eq!(s.err(&["get", &gone]).1["error"]["kind"], "not_found");
}

#[test]
fn an_rm_child_stays_for_a_wait_that_still_needs_it() {
    let s = Session::new();
    let parent = run(&s, &["sleep", "100"]);
    let child = |args: &[&str]| as_parent(&s, &parent, args)["address"].as_str().unwrap().to_owned();
    let first = child(&["run", "--bg", "--rm", "sh", "-c", "sleep 0.8; exit 3"]);
    let last = child(&["run", "--bg", "sleep", "2"]);
    let all = std::thread::scope(|scope| {
        let all = scope.spawn(|| as_parent(&s, &parent, &["wait", "--children", "all"]));
        assert_eq!(as_parent(&s, &parent, &["wait", &first])["exit_code"], 3);
        all.join().unwrap()
    });
    let ended = |t: &str| all["children"].as_array().unwrap().iter().any(|c| c["terminal"] == t);
    assert!(ended(&first) && ended(&last), "{all:#}");
    assert_eq!(s.err(&["get", &first]).1["error"]["kind"], "not_found", "gone when nobody waits any more");
}

#[test]
fn recovery_saves_only_client_overrides_and_refreshes_the_core_environment() {
    let mut s = Session::new();
    s.env.push(("APC_KEEP_BASE".into(), "old-secret".into()));
    s.json(&["server", "start"]);
    let mut conn = s.connect();
    let started = conn.call(
        1,
        "terminal.run",
        serde_json::json!({
            "argv": ["sleep", "100"], "keep": true,
            "env": {"APC_KEEP_OVERRIDE": "saved", "TERM": "vt100"}
        }),
    );
    let t = started["result"]["address"].as_str().unwrap();
    let state = std::fs::read_to_string(s.root.join("state/apollo-core/test/terminals.json")).unwrap();
    assert!(!state.contains("APC_KEEP_BASE") && !state.contains("old-secret"), "{state}");
    let state: serde_json::Value = serde_json::from_str(&state).unwrap();
    assert_eq!(
        state["terminals"]["1"]["restart_env"],
        serde_json::json!({"APC_KEEP_OVERRIDE": "saved", "TERM": "vt100"})
    );
    s.json(&["server", "stop"]);
    s.env.retain(|(k, _)| k != "APC_KEEP_BASE");
    s.env.push(("APC_KEEP_BASE".into(), "fresh".into()));
    s.json(&["server", "start"]);
    wait_until("recovery with fresh environment", || get(&s, t)["pid"].is_number());
    s.json(&["send", t, "printf 'recovery:%s:%s:%s\\n' \"$APC_KEEP_BASE\" \"$APC_KEEP_OVERRIDE\" \"$TERM\""]);
    wait_until("fresh base and saved overrides", || text(&s, t).contains("recovery:fresh:saved:vt100"));
}

#[test]
fn a_name_an_app_gave_comes_back_exactly_after_a_restart_and_a_loss() {
    let s = Session::new();
    let t = run(&s, &["--keep", "sleep", "100"]);
    let name = "Fix Login #2 \u{b7} 修复登录 🔴";
    s.json(&["label", &t, &format!("apollo.name={name}"), "apollo.name-kind=claude"]);
    s.json(&["server", "restart"]);
    assert_eq!(get(&s, &t)["labels"]["apollo.name"], name);
    let old = get(&s, &t)["pid"].as_i64().unwrap();
    let holder = s.json(&["server", "status"])["holder"]["pid"].as_i64().unwrap();
    unsafe { libc::kill(holder as i32, libc::SIGKILL) };
    wait_until("recovery", || get(&s, &t)["pid"].as_i64().is_some_and(|p| p != old));
    assert_eq!(get(&s, &t)["labels"], serde_json::json!({"apollo.name": name, "apollo.name-kind": "claude"}));
    s.json(&["label", &t, "apollo.name=", "apollo.name-kind="]);
    assert_eq!(get(&s, &t)["labels"], serde_json::json!({}));
}

/// As zsh does on a hangup: it exits with 1, which looks like any end of its own.
#[test]
fn what_a_shutdown_ended_just_before_core_comes_back() {
    let s = Session::new();
    let ends = |code: u8, extra: &[&str]| {
        let program =
            script(&s, &format!("trap 'exit {code}' HUP; touch {}/up; while :; do sleep 0.05; done", s.root.display()));
        let t = run(&s, &[extra, &["--label", "apollo.name=Fix 登录", "sh", "-c", &program]].concat());
        wait_until("the program", || s.root.join("up").exists());
        std::fs::remove_file(s.root.join("up")).unwrap();
        t
    };
    let hangup = |t: &str| {
        unsafe { libc::kill(get(&s, t)["pid"].as_i64().unwrap() as i32, libc::SIGHUP) };
        wait_until("its end", || get(&s, t)["state"] == "finished");
    };
    let long_ago = ends(1, &["--keep"]);
    hangup(&long_ago);
    std::thread::sleep(Duration::from_millis(5200));
    let [zsh, well, other] = [ends(1, &["--keep"]), ends(0, &["--keep"]), ends(1, &[])];
    for t in [&zsh, &well, &other] {
        hangup(t);
    }
    let taken = run(&s, &["--keep", "--name", "build", "sh", "-c", "exit 1"]);
    wait_until("its end", || get(&s, &taken)["state"] == "finished");
    let now = run(&s, &["--keep", "--name", "build", "sleep", "300"]);

    let status = s.json(&["server", "status"]);
    let [core, holder] = [&status["pid"], &status["holder"]["pid"]].map(|pid| pid.as_i64().unwrap() as i32);
    unsafe { libc::kill(core, libc::SIGTERM) };
    wait_until("core gone", || !s.connect_ok());
    unsafe { libc::kill(holder, libc::SIGKILL) };

    let back = get(&s, &zsh);
    assert_eq!((&back["state"], &back["reason"]), (&"live".into(), &"host_shutdown".into()), "{back}");
    assert_eq!(back["labels"]["apollo.name"], "Fix 登录");
    wait_until("its new shell", || get(&s, &zsh)["pid"].is_number());
    wait_until("the one that ran on", || get(&s, &now)["pid"].is_number());
    for t in [&long_ago, &well, &other, &taken] {
        assert_eq!(get(&s, t)["state"], "finished", "{t}");
    }
}

/// However long before core: systemd says that it is shutting down, and core asks at each end.
#[cfg(target_os = "linux")]
#[test]
fn what_ends_while_systemd_shuts_down_is_lost_and_waits_for_the_next_start() {
    use std::os::unix::fs::PermissionsExt;
    let mut s = Session::new();
    let bin = s.root.join("fakebin");
    std::fs::create_dir(&bin).unwrap();
    let systemctl = |says: &str| {
        std::fs::write(bin.join("new"), format!("#!/bin/sh\n{says}\n")).unwrap();
        std::fs::set_permissions(bin.join("new"), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::rename(bin.join("new"), bin.join("systemctl")).unwrap();
    };
    systemctl("echo running");
    s.env.push(("PATH".into(), format!("{}:/usr/bin:/bin", bin.display())));
    s.json(&["server", "start"]); // with this PATH as it is; a core that starts by itself puts the login's first
    let ends = |how: &str| run(&s, &["--keep", "sh", "-c", &format!("read x; {how}")]);
    let end = |t: &str| {
        s.json(&["keys", t, "enter"]);
    };
    let [before, failed, ended, killed, hung] = ["exit 1", "exit 1", "kill -TERM $$", "sleep 300", "exit 1"].map(ends);
    let well = ends("exit 0");
    end(&before);
    wait_until("its end", || get(&s, &before)["state"] == "finished");

    systemctl("echo stopping; exit 1");
    for t in [&failed, &ended, &well] {
        end(t);
    }
    for t in [&failed, &ended] {
        wait_until("its loss", || get(&s, t)["reason"] == "host_shutdown");
    }
    wait_until("the one closed well", || get(&s, &well)["state"] == "finished");
    assert_eq!(s.json(&["kill", &killed])["reason"], "killed");
    std::thread::sleep(Duration::from_millis(2500)); // a loss is made good after 1.5 s
    for t in [&failed, &ended] {
        let lost = get(&s, t);
        assert_eq!((&lost["state"], lost["pid"].is_null()), (&"live".into(), true), "{lost}");
    }

    systemctl("exec sleep 30");
    end(&hung);
    let asked = std::time::Instant::now();
    s.json(&["ls"]);
    assert!(asked.elapsed() < Duration::from_millis(700), "core waited for systemd");
    wait_until("an end without an answer", || get(&s, &hung)["state"] == "finished");

    systemctl("echo running");
    for t in [&failed, &ended] {
        wait_until("its new shell", || get(&s, t)["pid"].is_number());
    }
    assert_eq!(get(&s, &before)["state"], "finished");
}

#[test]
fn signal_death_is_lost_only_when_kept() {
    let s = Session::new();
    let t = run(&s, &["--keep", "sleep", "100"]);
    let old = get(&s, &t)["pid"].as_i64().unwrap();
    let mut events = s.connect();
    events.call(1, "events.subscribe", serde_json::json!({"terminal": t}));
    unsafe {
        libc::kill(old as i32, libc::SIGTERM);
    }
    let event = next_event(&mut events, |e| e["params"]["type"] == "lost");
    assert_eq!(event["params"]["data"]["reason"], "signaled");
    assert_pending_input(&s, &t);
    wait_until("fresh shell after signal", || get(&s, &t)["pid"].as_i64().is_some_and(|p| p != old));
    let t = run(&s, &["sleep", "100"]);
    unsafe {
        libc::kill(get(&s, &t)["pid"].as_i64().unwrap() as i32, libc::SIGTERM);
    }
    wait_until("non-kept signal stays final", || get(&s, &t)["state"] == "finished");
    assert_eq!(get(&s, &t)["reason"], "exited");
}

struct PausedHolder(i32);
impl Drop for PausedHolder {
    fn drop(&mut self) {
        unsafe {
            libc::kill(self.0, libc::SIGCONT);
        }
    }
}

fn paused_replacement() -> (Session, String, PausedHolder) {
    let mut s = Session::new();
    s.env.push(("SHELL".into(), s.root.join("missing-shell").display().to_string()));
    let t = run(&s, &["--keep", "sleep", "100"]);
    s.json(&["server", "stop"]);
    get(&s, &t); // Startup's first replacement fails; pause its holder before the retry.
    let mut holder = 0;
    wait_until("replacement holder", || {
        holder = s.json(&["server", "status"])["holder"]["pid"].as_i64().unwrap_or(0) as i32;
        holder != 0
    });
    unsafe {
        libc::kill(holder, libc::SIGSTOP);
    }
    let holder = PausedHolder(holder);
    // The claim comes after two failed tries' backoff (1.5 s + 3 s) and a 1 s tick:
    // about 5 s here, past wait_until's 10 s on a slow runner.
    let claimed = || {
        let state: serde_json::Value =
            serde_json::from_slice(&std::fs::read(s.root.join("state/apollo-core/test/terminals.json")).unwrap())
                .unwrap();
        state["terminals"]["1"]["holder"].is_string()
    };
    let start = std::time::Instant::now();
    while !claimed() {
        assert!(start.elapsed() < std::time::Duration::from_secs(30), "timed out waiting for replacement claimed");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    (s, t, holder)
}

fn assert_pending_input(s: &Session, t: &str) {
    let mut conn = framed::Framed::open(s);
    for (method, extra) in [
        ("terminal.send", serde_json::json!({"text": "hello"})),
        ("terminal.keys", serde_json::json!({"keys": ["enter"]})),
        ("terminal.interrupt", serde_json::json!({})),
        ("terminal.attach", serde_json::json!({"cols": 80, "rows": 24})),
    ] {
        let mut p = extra;
        p["terminal"] = t.into();
        let reply = conn.call(method, p);
        assert_eq!(reply["error"]["data"]["kind"], "unavailable", "{method}: {reply}");
        assert!(reply["error"]["message"].as_str().unwrap().contains("lost, waiting for its new shell"));
    }
}

#[test]
fn pending_programs_refuse_input_and_attach_and_can_be_killed() {
    let (s, t, holder) = paused_replacement();
    assert_pending_input(&s, &t);
    // The queued replacement can actually spawn after cancellation; it must not revive the record.
    use std::os::unix::fs::PermissionsExt;
    let shell = s.root.join("missing-shell");
    std::fs::write(&shell, "#!/bin/sh\nexec /bin/sh\n").unwrap();
    std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o700)).unwrap();
    let r = s.json(&["kill", &t]);
    unsafe {
        libc::kill(holder.0, libc::SIGCONT);
    }
    assert_eq!(r["state"], "finished");
    assert_eq!(r["reason"], "killed");
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert_eq!(get(&s, &t)["reason"], "killed");
}

#[test]
fn disabling_keep_during_a_failed_spawn_finishes_the_record() {
    let (s, t, holder) = paused_replacement();
    s.json(&["keep", &t, "--off"]);
    unsafe {
        libc::kill(holder.0, libc::SIGCONT);
    }
    wait_until("failed spawn closes after keep off", || get(&s, &t)["state"] == "finished");
}

#[test]
fn kill_intent_wins_over_holder_loss() {
    use std::process::Stdio;
    let s = Session::new();
    let t = run(&s, &["--keep", "sleep", "100"]);
    let holder = s.json(&["server", "status"])["holder"]["pid"].as_i64().unwrap() as i32;
    unsafe {
        libc::kill(holder, libc::SIGSTOP);
    }
    let kill = s.cmd().args(["--json", "kill", &t]).stdout(Stdio::piped()).spawn().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(150));
    unsafe {
        libc::kill(holder, libc::SIGKILL);
    }
    let out = kill.wait_with_output().unwrap();
    assert!(out.status.success());
    let r: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["state"], "finished");
    assert_eq!(r["reason"], "killed");
}

#[test]
fn waits_end_when_a_kept_program_is_lost() {
    let s = Session::new();
    s.json(&["server", "start"]);
    let mut conn = s.connect();
    let reply = conn.call(
        1,
        "terminal.run",
        serde_json::json!({
            "argv": ["sh", "-c", "sleep 0.1; kill -9 $$"], "keep": true, "wait": true, "timeout": 1.0
        }),
    );
    assert_eq!(reply["result"]["wait"]["ended"], true, "{reply}");
    assert_eq!(reply["result"]["wait"]["reason"], "exit");
    assert_eq!(reply["result"]["wait"]["signal"], 9);
    let t = reply["result"]["address"].as_str().unwrap();
    let waited = s.json(&["wait", t, "--timeout", "1"]);
    assert_eq!(waited["ended"], true, "{waited}");
    assert_eq!(waited["reason"], "exit");
}

#[test]
fn a_kept_run_timeout_retains_the_claim_until_the_holder_answers() {
    let mut s = Session::new();
    s.env.push(("APC_SPAWN_MS".into(), "50".into()));
    run(&s, &["sleep", "100"]);
    let holder = s.json(&["server", "status"])["holder"]["pid"].as_i64().unwrap() as i32;
    unsafe {
        libc::kill(holder, libc::SIGSTOP);
    }
    let paused = PausedHolder(holder);
    s.err(&["run", "--bg", "--keep", "sleep", "100"]);
    assert_eq!(get(&s, "t2")["state"], "live");
    assert!(get(&s, "t2")["pid"].is_null());
    assert_eq!(get(&s, "t2")["reason"], "spawn_pending");
    assert_pending_input(&s, "t2");
    drop(paused);
    wait_until("late spawn is still addressable", || get(&s, "t2")["pid"].is_number());
    s.json(&["kill", "t2"]);
}

#[test]
fn children_waits_also_end_on_program_loss() {
    let s = Session::new();
    let parent = run(&s, &["sleep", "100"]);
    let child = run(&s, &["--keep", "--parent", &parent, "sleep", "100"]);
    let mut events = s.connect();
    events.call(1, "events.subscribe", serde_json::json!({"terminal": child}));
    unsafe {
        libc::kill(get(&s, &child)["pid"].as_i64().unwrap() as i32, libc::SIGTERM);
    }
    next_event(&mut events, |e| e["params"]["type"] == "lost");
    let mut conn = s.connect();
    for (id, mode) in [(1, "any"), (2, "all")] {
        let reply = conn.call(
            id,
            "terminal.wait",
            serde_json::json!({
                "terminal": parent, "caller": parent, "children": mode, "timeout": 0.1
            }),
        );
        let r = &reply["result"];
        assert_eq!(r["ended"], true, "{reply}");
        assert_eq!(r["children"][0]["reason"], "exit", "{reply}");
    }
}

#[test]
fn late_initial_spawn_failure_is_handled_after_timeout_even_after_keep_off() {
    for keep in [false, true] {
        let mut s = Session::new();
        s.env.push(("APC_SPAWN_MS".into(), "50".into()));
        run(&s, &["sleep", "100"]);
        let holder = s.json(&["server", "status"])["holder"]["pid"].as_i64().unwrap() as i32;
        unsafe {
            libc::kill(holder, libc::SIGSTOP);
        }
        let paused = PausedHolder(holder);
        s.err(&["run", "--bg", "--keep", "nonexistent-keep-program"]);
        if !keep {
            s.json(&["keep", "t2", "--off"]);
        }
        drop(paused);
        wait_until("late failed spawn reconciled", || {
            let r = get(&s, "t2");
            if keep { r["pid"].is_number() } else { r["state"] == "finished" }
        });
        assert_eq!(get(&s, "t2")["keep"], keep);
    }
}

#[test]
fn ordinary_exit_stays_finished_across_a_core_restart_in_the_same_boot() {
    let s = Session::new();
    let t = run(&s, &["--keep", "sh", "-c", "exit 1"]);
    wait_until("ordinary exit", || get(&s, &t)["state"] == "finished");
    s.json(&["server", "stop"]);
    assert_eq!(get(&s, &t)["state"], "finished");
    assert_eq!(get(&s, &t)["exit_code"], 1);
}

#[test]
fn stopped_kept_terminal_returns_at_next_start() {
    let s = Session::new();
    let t = run(&s, &["--keep", "sleep", "100"]);
    s.json(&["server", "stop"]);
    let r = get(&s, &t);
    assert_eq!(r["state"], "live");
    wait_until("shell after start", || get(&s, &t)["pid"].is_number());
}

#[test]
fn keep_off_on_a_lost_terminal_reports_it_finished() {
    let s = Session::new();
    let t = run(&s, &["--keep", "sleep", "100"]);
    // A bad shell setting holds recovery, so the record stays lost without a holder.
    let config = s.root.join("config/apollo-core/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "shell = []").unwrap();
    let holder = s.json(&["server", "status"])["holder"]["pid"].as_i64().unwrap();
    unsafe {
        libc::kill(holder as i32, libc::SIGKILL);
    }
    wait_until("lost", || get(&s, &t)["pid"].is_null());
    let r = s.json(&["keep", &t, "--off"]);
    assert_eq!(r["state"], "finished", "{r}");
    assert_eq!(r["reason"], "holder_lost");
}

#[test]
fn a_kept_terminal_lost_to_a_reboot_or_its_holder_shows_what_its_program_left_above_the_new_shell() {
    // As a reboot ends them: the service manager stops the core (a planned handover), then the rest.
    shows_what_was_left(Some(true), |s, status| {
        unsafe { libc::kill(status["pid"].as_i64().unwrap() as i32, libc::SIGTERM) };
        wait_until("core gone", || !s.connect_ok());
        unsafe { libc::kill(status["holder"]["pid"].as_i64().unwrap() as i32, libc::SIGKILL) };
    });
    // The holder alone dies while the core runs.
    shows_what_was_left(Some(true), |_, status| unsafe {
        libc::kill(status["holder"]["pid"].as_i64().unwrap() as i32, libc::SIGKILL);
    });
}

#[test]
fn screen_restore_is_opt_in_and_enabling_it_later_does_not_replay_a_discarded_screen() {
    for setting in [None, Some(false)] {
        shows_what_was_left(setting, |s, status| {
            unsafe { libc::kill(status["pid"].as_i64().unwrap() as i32, libc::SIGTERM) };
            wait_until("core gone", || !s.connect_ok());
            unsafe { libc::kill(status["holder"]["pid"].as_i64().unwrap() as i32, libc::SIGKILL) };
        });
        shows_what_was_left(setting, |_, status| unsafe {
            libc::kill(status["holder"]["pid"].as_i64().unwrap() as i32, libc::SIGKILL);
        });
    }
}

fn shows_what_was_left(setting: Option<bool>, lose: impl Fn(&Session, &serde_json::Value)) {
    let s = Session::new();
    let config = s.root.join("config/apollo-core/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    let shell = "shell = ['/bin/sh']\n";
    let restore = setting.map_or_else(String::new, |setting| format!("restore_screen = {setting}\n"));
    std::fs::write(&config, format!("{shell}{restore}")).unwrap();
    let t = run(&s, &["--keep", "sh", "-c", "printf 'left-on-screen\\n'; exec sleep 100"]);
    wait_until("output", || text(&s, &t).contains("left-on-screen"));
    let old = get(&s, &t)["pid"].as_i64().unwrap();
    lose(&s, &s.json(&["server", "status"]));
    wait_until("new shell", || get(&s, &t)["pid"].as_i64().is_some_and(|p| p != old));
    s.json(&["send", &t, "echo after-$((1+1))"]);
    wait_until("new shell answers", || text(&s, &t).contains("after-2"));
    let text = text(&s, &t);
    if setting == Some(true) {
        let at = |needle: &str| text.find(needle).unwrap_or_else(|| panic!("{needle:?} missing: {text:?}"));
        assert!(
            at("left-on-screen") < at("this is a new shell") && at("this is a new shell") < at("after-2"),
            "{text:?}"
        );
        assert_eq!(text.matches("left-on-screen").count(), 1, "{text:?}");
        assert_eq!(text.matches("this is a new shell").count(), 1, "{text:?}");
    } else {
        assert!(!text.contains("left-on-screen") && !text.contains("this is a new shell"), "{text:?}");
        std::fs::write(&config, format!("{shell}restore_screen = true\n")).unwrap();
        let status = s.json(&["server", "status"]);
        let old = get(&s, &t)["pid"].as_i64().unwrap();
        unsafe {
            libc::kill(status["pid"].as_i64().unwrap() as i32, libc::SIGKILL);
            libc::kill(status["holder"]["pid"].as_i64().unwrap() as i32, libc::SIGKILL);
        }
        wait_until("core gone", || !s.connect_ok());
        wait_until("new shell", || get(&s, &t)["pid"].as_i64().is_some_and(|p| p != old));
        s.json(&["send", &t, "echo after-$((2+1))"]);
        wait_until("new shell answers", || common::text(&s, &t).contains("after-3"));
        let text = common::text(&s, &t);
        assert!(!text.contains("left-on-screen") && !text.contains("this is a new shell"), "{text:?}");
    }
}

#[test]
fn a_planned_restart_leaves_no_minute_in_which_a_power_loss_takes_the_screen() {
    let s = Session::new();
    set_restore(&s, true);
    let t = run(&s, &["--keep", "sh", "-c", "printf 'before-the-update\\n'; exec sleep 100"]);
    wait_until("output", || text(&s, &t).contains("before-the-update"));
    // An update hands the screen to the next core, which uses the file up and saves its own at once.
    s.json(&["server", "restart"]);
    assert_eq!(get(&s, &t)["screen"], "exact");
    wait_until("saved, long before the minute is over", || saved(&s, &t).contains("before-the-update"));
    let shown = &after_power_loss(&s, &[&t])[0];
    assert_eq!(shown.matches("before-the-update").count(), 1, "{shown:?}");
    assert!(shown.contains("this is a new shell"), "{shown:?}");
}

#[test]
fn restarts_in_a_row_lose_nothing_that_a_kept_terminal_showed() {
    let s = restoring_session(true);
    let t = run(&s, &["--keep"]);
    let mut shown = Vec::new();
    for round in 0..4 {
        s.json(&["send", &t, &format!("echo round-{round}-$((1+1))")]);
        shown.push(format!("round-{round}-2"));
        wait_until("printed", || text(&s, &t).contains(shown.last().unwrap()));
        s.json(&["server", "restart"]);
        let now = text(&s, &t);
        assert!(shown.iter().all(|line| now.matches(line).count() == 1), "{shown:?}: {now:?}");
        assert_eq!(get(&s, &t)["screen"], "exact");
    }
    let after = &after_power_loss(&s, &[&t])[0];
    assert!(shown.iter().all(|line| after.matches(line).count() == 1), "{shown:?}: {after:?}");
}

#[test]
fn a_clear_says_so_when_an_old_screen_cannot_be_deleted() {
    let s = Session::new();
    let t = run(&s, &["--keep"]);
    // A folder in its place: nobody can delete that like a file.
    std::fs::create_dir_all(s.root.join(format!("state/apollo-core/test/screens/{t}.snap/x"))).unwrap();
    assert_eq!(s.err(&["clear", &t]).1["error"]["kind"], "unavailable");
}

/// Where a live kept terminal's screen is saved about once a minute.
fn live_screen(s: &Session, t: &str) -> std::path::PathBuf {
    s.root.join(format!("state/apollo-core/test/screens/{t}-live.snap"))
}

/// What the saved screen shows, after the 16 bytes that say whose it is; empty when there is none.
fn saved(s: &Session, t: &str) -> String {
    let bytes = std::fs::read(live_screen(s, t)).unwrap_or_default();
    let screen = bytes.get(16..).and_then(|bytes| ghostty_vt::Terminal::restore(bytes, 1 << 20));
    screen.map(|screen| screen.plain_text()).unwrap_or_default()
}

/// Nobody gets to save anything.
fn power_loss(s: &Session) {
    let status = s.json(&["server", "status"]);
    for pid in [&status["pid"], &status["holder"]["pid"]] {
        unsafe { libc::kill(pid.as_i64().unwrap() as i32, libc::SIGKILL) };
    }
    wait_until("core gone", || !s.connect_ok());
}

fn restoring_session(setting: bool) -> Session {
    let mut s = Session::new();
    s.env.push(("APC_SCREENS_MS".into(), "50".into()));
    set_restore(&s, setting);
    s
}

fn set_restore(s: &Session, setting: bool) {
    let config = s.root.join("config/apollo-core/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(config, format!("shell = ['/bin/sh']\nrestore_screen = {setting}\n")).unwrap();
}

/// A power loss, and what the terminals show once they have new shells.
fn after_power_loss(s: &Session, terminals: &[&str]) -> Vec<String> {
    let pids = |s: &Session| terminals.iter().map(|t| get(s, t)["pid"].as_i64()).collect::<Vec<_>>();
    let old = pids(s);
    power_loss(s);
    wait_until("new shells", || pids(s).iter().zip(&old).all(|(new, old)| new.is_some() && new != old));
    terminals.iter().map(|t| text(s, t)).collect()
}

#[test]
fn a_power_loss_leaves_the_screen_saved_last_above_the_new_shell() {
    let s = restoring_session(true);
    let t = run(&s, &["--keep", "sh", "-c", "printf 'first-output\\n'; exec sleep 100"]);
    wait_until("first save", || saved(&s, &t).contains("first-output"));
    let mode = std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(live_screen(&s, &t)).unwrap().permissions());
    assert_eq!(mode & 0o777, 0o600);
    let shown = &after_power_loss(&s, &[&t])[0];
    let at = |needle: &str| shown.find(needle).unwrap_or_else(|| panic!("{needle:?} missing: {shown:?}"));
    assert!(at("first-output") < at("this is a new shell"), "{shown:?}");

    s.json(&["send", &t, "echo more-$((1+1))"]);
    wait_until("second save", || saved(&s, &t).contains("more-2"));
    let shown = &after_power_loss(&s, &[&t])[0];
    assert_eq!((shown.matches("first-output").count(), shown.contains("more-2")), (1, true), "{shown:?}");
}

#[test]
fn cleared_text_never_comes_back_after_a_power_loss() {
    let s = restoring_session(true);
    // One is lost right after its clear, one after it was saved again.
    let terminals = [run(&s, &["--keep"]), run(&s, &["--keep"])];
    for t in &terminals {
        s.json(&["send", t, "echo secret-$((1+1))"]);
        wait_until("saved", || saved(&s, t).contains("secret-2"));
        assert_eq!(s.json(&["clear", t])["cleared"], true);
    }
    s.json(&["send", &terminals[1], "echo later-$((1+1))"]);
    wait_until("save after the clear", || saved(&s, &terminals[1]).contains("later-2"));
    s.json(&["send", &terminals[0], "echo secret-$((1+1))"]);
    wait_until("saved", || saved(&s, &terminals[0]).contains("secret-2"));
    s.json(&["clear", &terminals[0]]);
    let shown = after_power_loss(&s, &[&terminals[0], &terminals[1]]);
    assert!(!shown[0].contains("secret-2"), "{shown:?}");
    assert!(shown[1].contains("later-2") && !shown[1].contains("secret-2"), "{shown:?}");
}

#[test]
fn live_screens_are_saved_only_while_the_setting_is_on_and_the_terminal_is_kept() {
    let s = restoring_session(true);
    let kept = |name: &str| {
        let t = run(&s, &["--keep", "sh", "-c", &format!("echo {name}; exec cat")]);
        wait_until("saved", || saved(&s, &t).contains(name));
        t
    };
    let t = kept("unkept");
    s.json(&["keep", &t, "--off"]);
    wait_until("no longer kept", || !live_screen(&s, &t).exists());
    let t = kept("killed");
    s.json(&["kill", &t]);
    wait_until("ended", || !live_screen(&s, &t).exists());

    let t = kept("setting");
    set_restore(&s, false);
    wait_until("gone with the setting", || !live_screen(&s, &t).exists());
}

#[test]
fn cleared_text_never_comes_back_when_the_core_dies_and_its_holder_lives_on() {
    let s = restoring_session(true);
    let terminals = [run(&s, &["--keep"]), run(&s, &["--keep"])];
    for t in &terminals {
        s.json(&["send", t, "echo secret-$((1+1))"]);
        wait_until("printed", || text(&s, t).contains("secret-2"));
        assert_eq!(s.json(&["clear", t])["cleared"], true);
    }
    // One printed again, one did not.
    s.json(&["send", &terminals[1], "echo later-$((1+1))"]);
    wait_until("printed", || text(&s, &terminals[1]).contains("later-2"));
    let pid = get(&s, &terminals[0])["pid"].clone();
    // Twice: the second core starts from what the first one recorded.
    for _ in 0..2 {
        unsafe { libc::kill(s.json(&["server", "status"])["pid"].as_i64().unwrap() as i32, libc::SIGKILL) };
        wait_until("core gone", || !s.connect_ok());
        let shown = terminals.each_ref().map(|t| text(&s, t));
        assert!(!shown.concat().contains("secret"), "{shown:?}");
        assert!(shown[1].contains("later-2"), "{shown:?}");
        wait_until("saved", || saved(&s, &terminals[1]).contains("later-2") && live_screen(&s, &terminals[0]).exists());
        assert!(!terminals.each_ref().map(|t| saved(&s, t)).concat().contains("secret"));
    }
    assert_eq!(get(&s, &terminals[0])["pid"], pid, "the same program all along");
}

#[test]
fn a_clear_and_an_unkeep_delete_what_a_planned_restart_saved() {
    let s = Session::new();
    for args in [&["clear"][..], &["keep", "--off"]] {
        let t = run(&s, &["--keep"]);
        // One whose removal a power loss undid.
        let file = s.root.join(format!("state/apollo-core/test/screens/{t}.snap"));
        std::fs::write(&file, "old").unwrap();
        s.json(&[&args[..1], &[&t], &args[1..]].concat());
        assert!(!file.exists(), "{args:?}");
    }
}

#[test]
fn a_kept_terminal_that_printed_nothing_new_is_not_saved_again() {
    use std::os::unix::fs::MetadataExt;
    let s = restoring_session(true);
    let quiet = run(&s, &["--keep", "sh", "-c", "echo quiet; exec sleep 100"]);
    let busy = run(&s, &["--keep", "cat"]);
    wait_until("both saved", || saved(&s, &quiet).contains("quiet") && live_screen(&s, &busy).exists());
    let file = std::fs::metadata(live_screen(&s, &quiet)).unwrap();
    // Every save of the other shows that another round is over.
    for round in ["one", "two", "three"] {
        s.json(&["send", &busy, round]);
        wait_until(round, || saved(&s, &busy).contains(round));
    }
    let now = std::fs::metadata(live_screen(&s, &quiet)).unwrap();
    assert_eq!((now.ino(), now.mtime_nsec()), (file.ino(), file.mtime_nsec()));
}
