#![cfg(unix)] // Windows: tests/windows.rs

//! Copying apc to another machine: `machine.update`, and `machine add --install`.

mod common;

use common::*;
use serde_json::{Value, json};

/// The events of one update, from its first step to the record without one.
fn update_events(c: &mut Conn) -> Vec<Value> {
    let mut heard = machine_events(c, |m| m.get("updating").is_some());
    heard.drain(..heard.len() - 1);
    heard.extend(machine_events(c, |m| m.get("updating").is_none()));
    heard
}

/// A machine with an apc of its own to replace.
fn with_own_apc() -> Session {
    let mut there = Session::new();
    there.bin = there.root.join(".local/bin/apollo-core");
    std::fs::create_dir_all(there.bin.parent().unwrap()).unwrap();
    std::fs::copy(BIN, &there.bin).unwrap();
    std::os::unix::fs::symlink("apollo-core", there.bin.with_file_name("apc")).unwrap();
    there
}

#[test]
fn core_updates_a_machine_and_says_how_far_it_is() {
    let bare = with_own_apc();
    let mut s = Session::new();
    s.env.push(gated_ssh(&s, &[("bare", &bare)], "uname*"));
    s.env.push(("APC_RELEASES_URL".into(), format!("file://{}/none", s.root.display())));
    touch(&s, "otp-ok");
    s.json(&["machine", "add", "otp-bare", "--name", "bare"]);
    let t = run(&s, &["--on", "bare", "cat"]);
    let (pid, core) = (get(&s, &t)["pid"].clone(), bare.json(&["server", "status"])["pid"].clone());
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"machines": true}));

    // One at a time, and it goes on when who asked for it is gone.
    touch(&s, "hold");
    let mut asked = s.connect();
    let request = json!({"jsonrpc": "2.0", "id": 1, "method": "machine.update", "params": {"machine": "bare"}});
    std::io::Write::write_all(&mut asked.writer, format!("{request}\n").as_bytes()).unwrap();
    wait_until("the update asks what runs there", || s.root.join("held").exists());
    drop(asked);
    assert_eq!(s.err(&["--json", "machine", "update", "bare"]).1["error"]["kind"], "busy");
    assert_eq!(s.json(&["machine", "ls"])["machines"][0]["updating"], "checking");
    assert_eq!(get(&s, &t)["pid"], pid, "other calls go on");
    std::fs::remove_file(s.root.join("hold")).unwrap();
    let heard = update_events(&mut events);
    assert_eq!(changes(&heard, "updating"), [json!("checking"), json!("copying"), json!("restarting"), json!(null)]);
    assert_eq!(heard[heard.len() - 1]["data"]["state"], "connected", "{heard:?}");
    assert_ne!(bare.json(&["server", "status"])["pid"], core, "its core restarted on the new binary");
    assert_eq!(get(&s, &t)["pid"], pid, "its terminals kept running");

    let updated = s.json(&["machine", "update", "bare"]);
    assert_eq!(updated, json!({"machine": "bare", "version": format!("apollo-core {}", env!("CARGO_PKG_VERSION"))}));
    update_events(&mut events);

    // Whatever ends it, the record doesn't keep the step.
    let mut refused = |kind: &str, steps: &[&str]| {
        let (_, error) = s.err(&["--json", "machine", "update", "bare"]);
        assert_eq!(error["error"]["kind"], kind, "{error}");
        let heard = update_events(&mut events);
        let mut expected: Vec<_> = steps.iter().map(|s| json!(s)).collect();
        expected.push(json!(null));
        assert_eq!(changes(&heard, "updating"), expected, "{heard:?}");
        error.to_string()
    };
    std::fs::remove_file(s.root.join("otp-ok")).unwrap();
    assert!(refused("needs_login", &["checking"]).contains("apc machine login bare"));
    touch(&s, "otp-ok");
    std::fs::create_dir(bare.root.join("fakebin")).unwrap();
    std::fs::write(bare.root.join("fakebin/uname"), "#!/bin/sh\necho Linux riscv64\n").unwrap();
    std::fs::set_permissions(bare.root.join("fakebin/uname"), std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .unwrap();
    refused("install_failed", &["checking", "downloading"]);
    s.json(&["machine", "disconnect", "bare"]);
    assert_eq!(s.err(&["--json", "machine", "update", "bare"]).1["error"]["kind"], "refused");
}

#[test]
fn a_core_whose_file_was_replaced_sends_no_other_build() {
    let rohan = with_own_apc();
    let mut s = with_own_apc();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.json(&["machine", "add", "rohan"]);
    let next = s.root.join("next");
    write_new_build(&next);
    std::fs::rename(&next, &s.bin).unwrap();
    let before = std::fs::metadata(&rohan.bin).unwrap().modified().unwrap();
    let (_, error) = s.err(&["--json", "machine", "update", "rohan"]);
    assert_eq!(error["error"]["kind"], "refused", "{error}");
    assert!(error.to_string().contains("apc server restart"), "{error}");
    assert_eq!(std::fs::metadata(&rohan.bin).unwrap().modified().unwrap(), before);
    s.apc(&["server", "restart"]);
    s.json(&["machine", "update", "rohan"]);
}

#[test]
fn an_apc_too_old_to_talk_to_is_updated_and_connected() {
    let bare = with_own_apc();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("bare", &bare)]));
    s.json(&["machine", "add", "bare"]);
    bare.apc(&["server", "stop"]);
    let old = r#"[ "$1" = --version ] && echo apollo-core 0.0.1 && exit
echo '{"jsonrpc":"2.0","id":1,"error":{"data":{"kind":"unsupported_generation"}}}'
"#;
    put_aside(&bare, old);
    s.apc(&["server", "restart"]);
    wait_until("too old", || machine_state(&s) == "needs_update");
    s.json(&["machine", "update", "bare"]);
    assert_eq!(machine_state(&s), "connected", "it answers once the new core is connected");
}

/// Another program in the place of apc there, which may be running.
fn put_aside(there: &Session, script: &str) {
    std::fs::rename(&there.bin, there.root.join("aside")).unwrap();
    std::fs::write(&there.bin, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(&there.bin, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
}

/// `machine update bare`, over an ssh that does `cut` with what a `case` on the command finds.
/// There `$real` runs the command as it is, and `$n` counts how often it was cut before.
fn update_over(cut: &str) -> (Session, Session) {
    let bare = with_own_apc();
    let s = over(&bare, cut);
    s.json(&["machine", "add", "bare"]);
    (bare, s)
}

fn over(bare: &Session, cut: &str) -> Session {
    let mut s = Session::new();
    let (_, real) = fake_ssh(&s, &[("bare", bare)]);
    let ssh = format!(
        "#!/bin/sh\nreal={real}; cuts={root}/cuts; n=$(cat $cuts 2> /dev/null | wc -l)\ncase \"$2\" in\n{cut}\nesac\nexec $real \"$@\"\n",
        root = s.root.display()
    );
    s.env.push(("APC_SSH".into(), executable(&s, &ssh)));
    s.env.push(("APC_RECONNECT_MS".into(), "20".into()));
    s
}

fn cuts(s: &Session) -> usize {
    std::fs::read_to_string(s.root.join("cuts")).unwrap_or_default().lines().count()
}

/// Only core by its two names, and nothing of a copy.
fn nothing_left(bare: &Session) {
    let mut names: Vec<_> =
        std::fs::read_dir(bare.bin.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
    names.sort();
    assert_eq!(names, ["apc", "apollo-core"]);
}

fn both_names(bare: &Session) {
    nothing_left(bare);
    let dir = bare.bin.parent().unwrap();
    assert!(dir.join("apollo-core").symlink_metadata().unwrap().is_file());
    assert_eq!(std::fs::read_link(dir.join("apc")).unwrap(), std::path::Path::new("apollo-core"));
}

#[test]
fn a_machine_is_found_by_either_name_and_has_both_after_an_update() {
    let foreign = "#!/bin/sh\necho apc 1.0 of another kind\n";
    let executable = |path: &std::path::Path, script: &str| {
        std::fs::write(path, script).unwrap();
        std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    };
    for there in ["apc", "apollo-core", "apollo-core and another apc on PATH"] {
        let mut bare = Session::new();
        let dir = bare.root.join(".local/bin");
        std::fs::create_dir_all(&dir).unwrap();
        bare.bin = dir.join(there.split(' ').next().unwrap());
        std::fs::copy(BIN, &bare.bin).unwrap();
        let taken = there.contains("another");
        // Not on PATH, as in a login over SSH: only the other program is.
        let mut on_path = Session::new();
        std::mem::swap(&mut on_path.root, &mut bare.root);
        on_path.bin = on_path.root.join("elsewhere/apc");
        std::fs::create_dir_all(on_path.bin.parent().unwrap()).unwrap();
        if taken {
            executable(&on_path.bin, foreign);
            executable(&dir.join("apc"), foreign);
        }
        let mut s = Session::new();
        s.env.push(fake_ssh(&s, &[("bare", &on_path)]));
        std::mem::swap(&mut on_path.root, &mut bare.root);
        on_path.bin = BIN.into();
        s.json(&["machine", "add", "bare"]);
        let t = run(&s, &["--on", "bare", "sh", "-c", "while read l; do echo got-$l; done"]);
        s.json(&["machine", "update", "bare"]);
        if taken {
            nothing_left(&bare);
            assert_eq!(std::fs::read_to_string(dir.join("apc")).unwrap(), foreign);
        } else {
            both_names(&bare);
        }
        s.json(&["send", &t, "after"]);
        wait_until("its terminal goes on", || text(&s, &t).contains("got-after"));
        bare.bin = dir.join("apollo-core");
    }
}

#[test]
fn an_install_beside_another_program_called_apc_says_so() {
    let mut bare = Session::new();
    let dir = bare.root.join(".local/bin");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("apc"), "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(dir.join("apc"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    bare.bin = bare.root.join("bin/apollo-core"); // nothing there
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("bare", &bare)]));
    let out = s.apc(&["--json", "machine", "add", "bare", "--install"]);
    bare.bin = dir.join("apollo-core");
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}");
    assert_eq!(said.lines().filter(|l| l.contains("another program")).count(), 1, "{said}");
    assert_eq!(std::fs::read_to_string(dir.join("apc")).unwrap(), "#!/bin/sh\nexit 0\n");
    nothing_left(&bare);
}

#[test]
fn a_copy_goes_on_where_a_broken_line_stopped_it() {
    let part = std::fs::metadata(BIN).unwrap().len() / 3 - 1;
    let (bare, s) =
        update_over(&format!(r#"*"dd of="*) echo cut >> $cuts; head -c {part} | $real "$@" > /dev/null; exit 255;;"#));
    put_aside(&bare, "echo apollo-core 0.0.1");
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"machines": true}));
    s.json(&["machine", "update", "bare"]);
    assert_eq!(cuts(&s), 4, "each time only the rest");
    assert!(std::fs::read(&bare.bin).unwrap() == std::fs::read(BIN).unwrap(), "whole");
    both_names(&bare);
    let mut copying = update_events(&mut events);
    copying.retain(|e| e["data"]["updating"] == "copying");
    let percent: Vec<_> = copying.iter().map(|e| e["data"]["percent"].as_u64().unwrap()).collect();
    assert_eq!((percent[0], *percent.iter().max().unwrap()), (0, 100), "{percent:?}");
}

#[test]
fn a_copy_that_gets_nowhere_ends_with_the_reason_and_leaves_nothing() {
    // Some connection wrappers say 0 even then.
    for (at, code, says) in [
        ("dd of=", 255, "the connection to bare broke while copying (0.0 of "),
        ("dd of=", 0, "the connection to bare broke while copying (0.0 of "),
        ("sha256sum", 255, "the connection to bare broke"),
        ("sha256sum", 0, "the connection to bare broke"),
    ] {
        let (bare, s) = update_over(&format!(r#"*"{at}"*) echo cut >> $cuts; exit {code};;"#));
        let (_, error) = s.err(&["--json", "machine", "update", "bare"]);
        assert_eq!(error["error"]["kind"], "install_failed", "{error}");
        assert!(error["error"]["message"].as_str().unwrap().contains(says), "{error}");
        assert_eq!(cuts(&s), 5, "{at}");
        nothing_left(&bare);
        assert!(s.json(&["machine", "ls"])["machines"][0].get("updating").is_none());
    }
}

#[test]
fn a_line_that_breaks_between_the_copy_and_the_swap_costs_nothing() {
    // Once before it does anything, once when it is done but can't say so.
    let (bare, s) = update_over(
        r#"*sha256sum*) case $((n)) in
  0) echo cut >> $cuts; exit 255;;
  1) echo cut >> $cuts; $real "$@" > /dev/null; exit 255;;
esac;;"#,
    );
    let core = bare.json(&["server", "status"])["pid"].clone();
    s.json(&["machine", "update", "bare"]);
    assert_eq!(cuts(&s), 2);
    assert_ne!(bare.json(&["server", "status"])["pid"], core);
    nothing_left(&bare);
}

#[test]
fn an_update_counts_once_the_new_core_says_hello() {
    let (bare, s) = update_over(r#"*connect*) if [ -e $HOME/other ]; then . $HOME/other; fi;;"#);
    let id = s.json(&["machine", "ls"])["machines"][0]["id"].as_str().unwrap().to_owned();
    std::fs::create_dir_all(s.root.join("config/apollo-core")).unwrap();
    std::fs::write(s.root.join("config/apollo-core/config.toml"), "machine_timeout = 1\n").unwrap();
    let hello = |id: &str, version: Value| {
        let hello = json!({"id": 1, "result": {"version": version, "core": {"id": id, "name": "bare"}}});
        format!("echo '{hello}'; cat > /dev/null; exit 0\n")
    };
    for (instead, why) in [
        (hello(&id, json!("0.0.1")), "the one that answers is 0.0.1"),
        (hello(&id, json!(null)), "the one that answers doesn't say its version"),
        (hello("other", json!(env!("CARGO_PKG_VERSION"))), "a different core answers there"),
        ("echo gone >&2; exit 255\n".into(), "gone"),
    ] {
        // Back to the real core first, on a line it ends when it restarts.
        let _ = std::fs::remove_file(s.root.join("other"));
        wait_until("connected", || s.json(&["machine", "connect", "bare"])["state"] == "connected");
        s.json(&["machine", "disconnect", "bare"]);
        s.json(&["machine", "connect", "bare"]);
        std::fs::write(s.root.join("other"), instead).unwrap();
        let (_, error) = s.err(&["--json", "machine", "update", "bare"]);
        assert_eq!(error["error"]["kind"], "unavailable", "{error}");
        let message = error["error"]["message"].as_str().unwrap();
        assert!(message.contains("has apollo-core") && message.contains(why), "{error}");
        assert!(s.json(&["machine", "ls"])["machines"][0].get("updating").is_none());
    }
    std::fs::remove_file(s.root.join("other")).unwrap();
    nothing_left(&bare);
}

#[test]
fn two_names_for_one_target_are_not_updated_at_once() {
    // The twin's line never opens: it would start a core of its own there.
    let (_bare, s) = update_over(
        r#"*APC_SESSION=other*) exit 255;;
uname*) while [ -e $HOME/hold ]; do touch $HOME/held; sleep 0.02; done;;"#,
    );
    s.apc(&["server", "stop"]);
    let saved = s.root.join("state/apollo-core/test/machines.json");
    let mut machines: Value = serde_json::from_slice(&std::fs::read(&saved).unwrap()).unwrap();
    let mut twin = machines[0].clone();
    (twin["name"], twin["id"], twin["session"]) = (json!("twin"), json!("x"), json!("other"));
    twin["paused"] = json!(false);
    machines.as_array_mut().unwrap().push(twin);
    std::fs::write(&saved, machines.to_string()).unwrap();
    touch(&s, "hold");
    let mut first = s.cmd().args(["machine", "update", "bare"]).stdout(std::process::Stdio::null()).spawn().unwrap();
    wait_until("the first is at it", || s.root.join("held").exists());
    assert_eq!(s.err(&["--json", "machine", "update", "twin"]).1["error"]["kind"], "busy");
    std::fs::remove_file(s.root.join("hold")).unwrap();
    assert!(first.wait().unwrap().success());
}

#[test]
fn a_machine_without_apc_gets_it_over_a_line_that_cuts_every_copy() {
    let part = std::fs::metadata(BIN).unwrap().len() / 3 - 1;
    let mut bare = Session::new();
    bare.bin = bare.root.join(".local/bin/apc");
    let s =
        over(&bare, &format!(r#"*"dd of="*) echo cut >> $cuts; head -c {part} | $real "$@" > /dev/null; exit 255;;"#));
    assert_eq!(s.json(&["machine", "add", "bare", "--install"])["name"], "bare");
    assert_eq!(cuts(&s), 4);
    assert!(std::fs::read(&bare.bin).unwrap() == std::fs::read(BIN).unwrap(), "whole");
    both_names(&bare);
}

#[test]
fn what_took_the_place_of_apc_during_the_copy_stays() {
    for theirs in ["apc 1.0 of another kind", "apollo-core 99.0.0"] {
        let (bare, s) = update_over(
            r#"*"server restart"*) [ -e $HOME/theirs ] && { b=$(cat $HOME/theirs); mv $b $b.was; cp $HOME/new $b; rm $HOME/theirs; };;"#,
        );
        std::fs::write(s.root.join("new"), format!("#!/bin/sh\necho {theirs}\n")).unwrap();
        std::fs::set_permissions(s.root.join("new"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        std::fs::write(s.root.join("theirs"), bare.bin.display().to_string()).unwrap();
        let (_, error) = s.err(&["--json", "machine", "update", "bare"]);
        assert_eq!(error["error"]["kind"], "refused", "{error}");
        assert!(std::fs::read_to_string(&bare.bin).unwrap().contains(theirs));
        std::fs::rename(bare.bin.with_extension("was"), &bare.bin).unwrap();
        nothing_left(&bare);
    }
}

#[test]
fn a_copy_nothing_can_check_there_is_refused() {
    let (bare, s) = update_over("never) ;;");
    let fake = bare.root.join("fakebin");
    std::fs::create_dir(&fake).unwrap();
    let missing = |tool: &str| {
        std::fs::write(fake.join(tool), "#!/bin/sh\nexit 127\n").unwrap();
        std::fs::set_permissions(fake.join(tool), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    };
    ["sha256sum", "shasum", "openssl"].iter().for_each(|tool| missing(tool));
    s.json(&["machine", "update", "bare"]);
    missing("cksum");
    let before = std::fs::metadata(&bare.bin).unwrap().modified().unwrap();
    let (_, error) = s.err(&["--json", "machine", "update", "bare"]);
    assert_eq!(error["error"]["kind"], "install_failed", "{error}");
    assert!(error.to_string().contains("cksum"), "{error}");
    assert_eq!(std::fs::metadata(&bare.bin).unwrap().modified().unwrap(), before);
    nothing_left(&bare);
}
