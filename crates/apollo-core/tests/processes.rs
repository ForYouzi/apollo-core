#![cfg(unix)] // Windows: tests/windows.rs

mod common;

use common::*;
use serde_json::{Value, json};

fn processes(s: &Session, t: &str) -> Vec<Value> {
    s.json(&["ps", t])["processes"].as_array().unwrap().clone()
}

/// Those called `name`, by the OS or by their first argument.
fn called(processes: &[Value], name: &str) -> Vec<Value> {
    processes.iter().filter(|p| p["name"] == name || p["argv"][0] == name).cloned().collect()
}

#[test]
fn a_pipeline_is_in_front_of_its_shell_until_it_is_suspended() {
    let s = Session::new();
    let t = run(&s, &["sh", "-i"]);
    let before = apollo_core::runtime::now_ms();
    s.json(&["send", &t, "sleep 100 | sleep 100"]);
    wait_until("both in front", || {
        called(&processes(&s, &t), "sleep").iter().filter(|p| p["foreground"] == true).count() == 2
    });

    let all = s.json(&["ps", &t]);
    assert_eq!(all["complete"], true, "{all}");
    let all = all["processes"].as_array().unwrap();
    assert_eq!(all.len(), 3, "{all:?}");
    assert!(all.windows(2).all(|p| p[0]["pid"].as_u64() < p[1]["pid"].as_u64()), "by pid: {all:?}");
    let shell = all.iter().find(|p| p["pid"] == get(&s, &t)["pid"]).unwrap();
    assert_eq!((&shell["foreground"], &shell["group"]), (&json!(false), &shell["pid"]), "{shell}");
    let sleeps = called(all, "sleep");
    assert_eq!(sleeps[0]["group"], sleeps[1]["group"]);
    for sleep in &sleeps {
        assert_eq!((&sleep["parent"], &sleep["argv"]), (&shell["pid"], &json!(["sleep", "100"])), "{sleep}");
        assert!(sleep.get("argv0").is_none() && sleep.get("command_line").is_none(), "{sleep}");
        // Linux counts starts in ticks from a boot time in whole seconds.
        let started = sleep["started_ms"].as_u64().unwrap();
        assert!((before - 2000..=apollo_core::runtime::now_ms() + 2000).contains(&started), "{started} {before}");
    }

    s.json(&["keys", &t, "ctrl+z"]);
    wait_until("the shell in front", || {
        let all = processes(&s, &t);
        let sleeps = called(&all, "sleep");
        let shell = all.iter().find(|p| p["pid"] == shell["pid"]).unwrap();
        sleeps.len() == 2 && sleeps.iter().all(|p| p["foreground"] == false) && shell["foreground"] == true
    });
}

#[test]
fn the_folder_of_a_shell_is_known_while_its_program_runs() {
    let s = Session::new();
    let t = run(&s, &["sh", "-i"]);
    s.json(&["send", &t, "cd /tmp"]);
    s.json(&["send", &t, "(cd /; exec sleep 100)"]);
    wait_until("the program", || called(&processes(&s, &t), "sleep").iter().any(|p| p["cwd"] == "/"));
    let shell = get(&s, &t)["pid"].clone();
    let shell = processes(&s, &t).into_iter().find(|p| p["pid"] == shell).unwrap();
    assert_eq!(shell["cwd"], json!(std::fs::canonicalize("/tmp").unwrap()));
}

#[test]
fn arguments_are_listed_as_they_were_given() {
    let mut s = Session::new();
    s.env.push(("APC_FOREGROUND_MS".into(), "50".into()));
    let args = r#"sh -c 'sleep 100; :' name '' 'two words' "$(printf 'bad\377')" ''"#;
    let t = run(&s, &["bash", "-c", &format!("{args} & exec -a other sleep 100")]);
    wait_until("both sleeps", || called(&processes(&s, &t), "sleep").len() == 2);
    let all = processes(&s, &t);
    let sh = &called(&all, "sh")[0];
    assert_eq!(sh["argv"], json!(["sh", "-c", "sleep 100; :", "name", "", "two words", "bad\u{fffd}", ""]));
    let other = &called(&all, "other")[0];
    assert_eq!((&other["name"], &other["argv0"]), (&json!("sleep"), &json!("other")), "{other}");

    let t = run(&s, &["sh", "-c", "sleep 100; :", "name", "", "last"]);
    let argv = json!(["sh", "-c", "sleep 100; :", "name", "", "last"]);
    wait_until("the record keeps an empty argument too", || get(&s, &t)["foreground"]["argv"] == argv);
}

#[test]
fn what_left_the_session_is_listed_but_never_another_terminals_process() {
    let s = Session::new();
    let detach = "import os, time; os.fork() and os._exit(0); os.setsid(); time.sleep(60)";
    let other = format!("{BIN} run --bg --name other sleep 100");
    let t =
        run(&s, &["sh", "-c", &format!("{other}; python3 -c '{detach}'; touch {}/up; sleep 100", s.root.display())]);
    let shell = get(&s, &t)["pid"].clone();
    let detached = |all: &[Value]| {
        let python = all.iter().find(|p| p["argv"].as_array().is_some_and(|a| a.contains(&json!(detach))))?;
        (python["group"] == python["pid"] && python["group"] != shell).then(|| python.clone())
    };
    wait_until("all of them started", || {
        s.root.join("up").exists() && detached(&processes(&s, &t)).is_some() && processes(&s, &t).len() == 3
    });
    let all = processes(&s, &t);
    assert_eq!(called(&all, "sleep").len(), 1, "only its own: {all:?}");
    let detached = detached(&all).unwrap();
    assert_eq!(detached["foreground"], false, "{detached}");
    let others = processes(&s, "other");
    assert_eq!((others.len(), &others[0]["argv"]), (1, &json!(["sleep", "100"])), "{others:?}");
    // It outlives its terminal, by design: end it here.
    unsafe { libc::kill(detached["pid"].as_i64().unwrap() as i32, libc::SIGKILL) };
}

/// Another account's process on macOS (`top` runs as root), one that can't be
/// inspected on Linux.
#[test]
fn what_the_os_refuses_is_left_out() {
    let s = Session::new();
    let hide =
        "import ctypes, time; ctypes.CDLL(None).prctl(4, 0, 0, 0, 0); print('hidden', flush=True); time.sleep(60)";
    let program: &[&str] = if cfg!(target_os = "macos") { &["top"] } else { &["python3", "-c", hide] };
    let t = run(&s, program);
    wait_until("it runs", || !text(&s, &t).is_empty());
    let pid = get(&s, &t)["pid"].as_u64().unwrap();
    if std::fs::read_link(format!("/proc/{pid}/cwd")).is_ok() {
        eprintln!("skipping: this test can inspect every process");
        return;
    }
    let all = s.json(&["ps", &t]);
    assert_eq!(all["complete"], false, "{all}");
    let one = &all["processes"][0];
    assert_eq!((one["pid"].as_u64(), &one["foreground"]), (Some(pid), &json!(true)), "{all}");
    assert!(one["name"].as_str().unwrap().starts_with(&program[0][..3]) && one.get("cwd").is_none(), "{all}");
}

#[test]
fn a_terminal_on_another_machine_answers_and_a_finished_one_refuses() {
    let there = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &there)]));
    s.json(&["machine", "add", "rohan"]);
    let t = run(&there, &["sleep", "100"]);
    let all = s.json(&["ps", &format!("rohan/{t}")]);
    assert_eq!(all, there.json(&["ps", &t]));
    assert_eq!(all["processes"][0]["argv"], json!(["sleep", "100"]), "{all}");

    there.json(&["kill", &t]);
    assert_eq!(there.err(&["ps", &t]).1["error"]["kind"], "finished");
}

#[test]
fn a_core_and_its_programs_keep_no_descriptor_of_whoever_starts_them() {
    let mut s = Session::new();
    s.env.push(("SSH_CONNECTION".into(), "test".into())); // on macOS launchd starts it otherwise
    let mut ends = [0; 2];
    assert_eq!(unsafe { libc::pipe(ends.as_mut_ptr()) }, 0); // neither is marked to close
    let t = run(&s, &["sleep", "100"]);
    unsafe { libc::close(ends[1]) };
    let mut closed = libc::pollfd { fd: ends[0], events: libc::POLLIN, revents: 0 };
    assert_eq!(unsafe { libc::poll(&mut closed, 1, 3000) }, 1, "somebody still has it");
    unsafe { libc::close(ends[0]) };
    assert_eq!(get(&s, &t)["state"], "live");
}
