//! An update never breaks anything: terminals started by another build keep
//! running, stay readable and typeable after the swap, and machines on
//! different builds keep talking. `scripts/upgrade-test.sh` builds the other
//! one and runs these.

#![cfg(unix)] // Windows: tests/windows.rs

mod common;

use common::*;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// The build updates start from.
fn old_build() -> std::path::PathBuf {
    std::env::var_os("APC_OLD_BIN").expect("APC_OLD_BIN: run scripts/upgrade-test.sh").into()
}

#[test]
#[ignore = "needs another build: scripts/upgrade-test.sh"]
fn a_draft_outlasts_a_handover_to_another_build_and_back() {
    let mut s = Session::new();
    s.env.extend([("APC_QUIET_MS".into(), "0".into()), ("APC_DRAFT_MS".into(), "8000".into())]);
    install(&mut s, std::path::Path::new(BIN));
    let t = start(&s, &["sh", "-c", BYTES]);
    let mut person = common::framed::Viewer::attach(&s, &t, 80, 24, serde_json::json!({}));
    let typed = std::time::Instant::now();
    person.typed(b"draft");
    person.shows("74"); // its last letter arrived
    for build in [old_build(), BIN.into()] {
        install(&mut s, &build);
        s.json(&["server", "restart"]);
        assert_eq!(get(&s, &t)["screen"], "exact");
    }
    s.json(&["send", &t, "x"]);
    assert!(typed.elapsed() >= std::time::Duration::from_millis(7900), "the draft was forgotten");
    says(&s, &t, "78");
}

#[test]
#[ignore = "needs another build: scripts/upgrade-test.sh"]
fn an_old_retained_holder_restores_the_new_cores_environment_after_raw_restart() {
    let old = old_build();
    let mut s = Session::new();
    s.env.push(("APC_RESTART_VALUE".into(), "old-holder".into()));
    s.env.push(("APC_HOLDER_GRACE_MS".into(), "100".into()));
    install(&mut s, &old);
    s.json(&["server", "start"]); // keeps this environment, which an autostart may not
    let terminal = start(&s, &["sh", "-c", "echo ready; while read line; do echo got-$line; done"]);
    says(&s, &terminal, "ready");
    install(&mut s, std::path::Path::new(BIN));
    s.env.retain(|(key, _)| key != "APC_RESTART_VALUE");
    s.env.push(("APC_RESTART_VALUE".into(), "saved-core".into()));
    let pid = s.json(&["server", "restart"])["pid"].clone();
    let reply = s.connect().call(1, "server.restart", serde_json::json!({}));
    assert!(reply.get("error").is_none(), "{reply}");
    // No autostarting CLI: only the old holder can launch the successor.
    wait_until("old holder launches the new executable", || {
        let Ok(stream) = apollo_core::platform::connect(&s.socket()) else { return false };
        apollo_core::client::call(&stream, "server.status", serde_json::json!({}))
            .is_ok_and(|status| status["pid"] != pid)
    });
    let out = s.apc(&["exec", "printf '%s' \"$APC_RESTART_VALUE\""]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "old-holder", "a restart keeps the core's environment");
    s.json(&["send", &terminal, "after"]);
    says(&s, &terminal, "got-after");
}

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

fn done(cmd: &mut std::process::Command) -> std::process::Output {
    let out = output(cmd).unwrap();
    assert!(out.status.success(), "{cmd:?}: {out:?}");
    out
}

/// It is v0.0.1, which knows neither the name `apollo-core` nor recovery by hand.
fn is_first(old: &Path) -> bool {
    done(std::process::Command::new(old).arg("--version")).stdout == b"apollo-core 0.0.1\n"
}

/// The macOS bundle of `exe` as its own version packs it: v0.0.1 knows only `apc`.
fn bundle(s: &Session, exe: &Path, name: &str) -> PathBuf {
    let app = s.root.join(format!("{name} app/Apollo Core.app"));
    let programs = app.join("Contents/MacOS");
    std::fs::create_dir_all(&programs).unwrap();
    if name == "apollo-core" {
        done(s.program("sh").arg(format!("{ROOT}/scripts/mac-bundle")).args([exe, &app]));
        done(s.program("bash").arg(format!("{ROOT}/scripts/mac-sign")).arg(&app));
    } else {
        std::fs::copy(exe, programs.join(name)).unwrap();
        let plist = std::fs::read_to_string(format!("{ROOT}/distribution/macos-Info.plist")).unwrap();
        let plist = plist.replace("<string>apollo-core</string>", &format!("<string>{name}</string>"));
        std::fs::write(app.join("Contents/Info.plist"), plist).unwrap();
        let sign = ["--force", "--sign", "-", "--identifier", "io.github.foryouzi.apollo-core"];
        done(s.program("/usr/bin/codesign").args(sign).arg(&app));
    }
    app
}

/// A releases site in a folder: this build as the latest, and v0.0.1 as it was packed.
fn releases(s: &mut Session, old: &Path, old_app: Option<&Path>, new_app: Option<&Path>) {
    let site = s.root.join("site");
    let archive = format!("apollo-core-{}-{}.tar.gz", std::env::consts::OS, std::env::consts::ARCH);
    let new = env!("CARGO_PKG_VERSION");
    for version in ["0.0.1", new] {
        let dir = site.join("core").join(version);
        std::fs::create_dir_all(&dir).unwrap();
        if version == new {
            if let Some(app) = new_app {
                // The bare one is packed from beside it.
                std::fs::copy(BIN, app.with_file_name("apollo-core")).unwrap();
            }
            let pack = format!("{ROOT}/scripts/package");
            done(s.program("sh").arg(pack).arg(new_app.unwrap_or(Path::new(BIN))).arg(dir.join(&archive)));
        } else {
            let mut tar = s.program("tar");
            tar.arg("-czf").arg(dir.join(&archive)).arg("-C").arg(old.parent().unwrap()).arg("apc");
            if let Some(app) = old_app {
                tar.arg("-C").arg(app.parent().unwrap()).arg("Apollo Core.app");
            }
            done(&mut tar);
        }
        let url = format!("file://{}", site.display());
        let list = done(s.program(format!("{ROOT}/scripts/manifest")).arg(&dir).env("RELEASES_URL", &url));
        let list = String::from_utf8(list.stdout).unwrap().replace(new, version);
        std::fs::write(dir.join("manifest.json"), &list).unwrap();
        std::fs::write(site.join("core/latest.json"), &list).unwrap();
        s.env.push(("APC_RELEASES_URL".into(), url));
    }
}

/// By what v0.0.1 itself does and by the installer, as a bare program and as a macOS bundle; then
/// back to v0.0.1, and forward once more.
#[test]
#[ignore = "needs another build: scripts/upgrade-test.sh"]
fn a_version_only_called_apc_becomes_apollo_core_and_can_come_back() {
    let old = old_build();
    if !is_first(&old) {
        println!("skipped: only v0.0.1 has no other name");
        return;
    }
    let this = env!("CARGO_PKG_VERSION");
    for (bundled, by_installer) in [(false, false), (false, true), (true, false), (true, true)] {
        if bundled && !cfg!(target_os = "macos") {
            continue;
        }
        let mut s = Session::new();
        let dir = s.root.join(".local/bin");
        std::fs::create_dir_all(&dir).unwrap();
        let [name, short] = ["apollo-core", "apc"].map(|name| dir.join(name));
        let apps = bundled.then(|| (bundle(&s, &old, "apc"), bundle(&s, Path::new(BIN), "apollo-core")));
        releases(&mut s, &old, apps.as_ref().map(|a| a.0.as_path()), apps.as_ref().map(|a| a.1.as_path()));
        s.env.push(("PATH".into(), "/usr/bin:/bin".into()));
        s.env.push(("APC_HOLDER_GRACE_MS".into(), "100".into()));
        if let Some((app, _)) = &apps {
            let exe = app.join("Contents/MacOS/apc");
            done(s.program(&exe).arg("--apc-install-bundle").args([&exe, &short]));
        } else {
            std::fs::copy(&old, &short).unwrap();
        }
        s.bin = short.clone();
        let t = start(&s, &["sh", "-c", "while read l; do echo got-$l; done"]);
        let answers = |s: &Session, word: &str, version: &str| {
            assert_eq!(s.json(&["server", "status"])["version"], version, "{word}");
            s.json(&["send", &t, word]);
            says(s, &t, &format!("got-{word}"));
        };
        let both = |s: &Session| {
            for name in [&name, &short] {
                let says = done(s.program(name).arg("--version")).stdout;
                assert_eq!(String::from_utf8(says).unwrap(), format!("apollo-core {this}\n"), "{}", name.display());
            }
        };

        if by_installer {
            done(s.program("sh").arg(format!("{ROOT}/distribution/install.sh")));
        } else {
            assert_eq!(s.json(&["update"])["now"], format!("apollo-core {this}"));
        }
        both(&s);
        answers(&s, "updated", this);
        // The next one puts them the right way round, by the name that was not there before.
        s.bin = name.clone();
        s.json(&["update", "--force"]);
        both(&s);
        assert_eq!(name.canonicalize().unwrap().file_name().unwrap(), "apollo-core");
        assert_eq!(short.canonicalize().unwrap(), name.canonicalize().unwrap());
        answers(&s, "again", this);
        let later = start(&s, &["sh", "-c", "while read l; do echo got-$l; done"]);

        s.json(&["update", "--version", "0.0.1", "--force"]);
        assert!(name.symlink_metadata().is_err(), "no name for a version that doesn't know it");
        s.bin = short.clone();
        assert_eq!(s.apc(&["--version"]).stdout, b"apollo-core 0.0.1\n");
        answers(&s, "back", "0.0.1");
        // Its holder was started as `apollo-core`, which is gone: it finds the one that is there.
        let core = s.json(&["server", "status"])["pid"].as_i64().unwrap();
        s.connect().call(1, "terminal.kill", serde_json::json!({"terminal": t}));
        unsafe { libc::kill(core as i32, libc::SIGKILL) };
        wait_until("a holder starts the next core", || !pid_alive(core) && s.connect_ok());
        s.json(&["send", &later, "still"]);
        says(&s, &later, "got-still");
        assert_eq!(s.json(&["update"])["now"], format!("apollo-core {this}"));
        both(&s);
        s.json(&["send", &later, "forward"]);
        says(&s, &later, "got-forward");
    }
}

/// Puts `bin` in place as this session's `apollo-core` (a rename, as an update does).
fn install(s: &mut Session, bin: &std::path::Path) {
    let dir = s.root.join("bin");
    std::fs::create_dir_all(&dir).unwrap();
    let tmp = dir.join("apc.new");
    std::fs::copy(bin, &tmp).unwrap();
    std::fs::rename(&tmp, dir.join("apc")).unwrap();
    s.bin = dir.join("apc");
}

fn start(s: &Session, args: &[&str]) -> String {
    s.json(&[&["run", "--bg"], args].concat())["address"].as_str().unwrap().to_string()
}

fn says(s: &Session, t: &str, what: &str) {
    wait_until(&format!("{t} shows {what}"), || text(s, t).contains(what));
}

#[cfg(target_os = "linux")]
#[test]
fn a_materialized_or_replaced_executable_can_start_its_first_holder() {
    for retain_old in [true, false] {
        let mut s = Session::new();
        s.env.push(("APC_HOLDER_GRACE_MS".into(), "100".into()));
        install(&mut s, std::path::Path::new(BIN));
        let pid = s.json(&["server", "status"])["pid"].clone();
        if retain_old {
            std::fs::rename(&s.bin, s.root.join("retired-core")).unwrap();
        }
        install(&mut s, std::path::Path::new(BIN));
        let t = start(&s, &["sh", "-c", "echo first-holder; sleep 100"]);
        says(&s, &t, "first-holder");
        let status = s.json(&["server", "status"]);
        assert_eq!(status["pid"], pid, "the running core did not need a restart");
        assert_eq!(status["holder"]["current"], true);

        unsafe { libc::kill(pid.as_i64().unwrap() as i32, libc::SIGKILL) };
        wait_until("the isolated core exited", || !pid_alive(pid.as_i64().unwrap()));
        // Only the holder may restart it: no CLI autostart during this wait.
        wait_until("holder recovery from the installed executable", || s.connect_ok());
        let recovered = s.json(&["server", "status"]);
        let recovered_pid = recovered["pid"].as_u64().unwrap();
        assert_ne!(recovered["pid"], pid);
        assert_eq!(
            std::fs::read_link(format!("/proc/{recovered_pid}/exe")).unwrap(),
            s.bin,
            "recovery runs the installed executable, never the retired build"
        );
        assert_eq!(get(&s, &t)["state"], "live");
    }
}

#[test]
#[ignore = "needs another build: scripts/upgrade-test.sh"]
fn an_update_keeps_terminals_and_machines_running() {
    let old = old_build();
    let new = std::path::PathBuf::from(BIN);
    let mut rohan = Session::new();
    let mut s = Session::new();
    install(&mut rohan, &old);
    install(&mut s, &old);
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));

    let echo = "echo before; while read l; do echo got-$l; done";
    let live = start(&s, &["--name", "echo", "sh", "-c", echo]);
    let done = start(&s, &["sh", "-c", "echo finished-early; exit 5"]);
    says(&s, &live, "before");
    wait_until("the early one finished", || get(&s, &done)["state"] == "finished");
    s.json(&["machine", "add", "rohan"]);
    let afar = start(&s, &["--on", "rohan", "sh", "-c", echo]);
    says(&s, &afar, "before");

    // This machine updates; rohan stays on the old build.
    let was = s.json(&["server", "status"]);
    install(&mut s, &new);
    s.apc(&["server", "restart"]);
    let now = s.json(&["server", "status"]);
    assert_ne!(now["pid"], was["pid"], "a new core runs");
    assert_eq!(now["holders"][0]["instance"], was["holder"]["instance"], "the same holder runs the terminals");
    assert_eq!(now["holders"][0]["current"], false, "and is of another build");
    let t = get(&s, &live);
    assert_eq!((t["state"].as_str(), t["name"].as_str()), (Some("live"), Some("echo")), "{t}");
    says(&s, &live, "before");
    s.json(&["send", &live, "after"]);
    says(&s, &live, "got-after");
    let d = get(&s, &done);
    assert_eq!((d["state"].as_str(), d["exit_code"].as_i64()), (Some("finished"), Some(5)), "{d}");
    assert!(text(&s, &done).contains("finished-early"));

    let connected = || s.json(&["machine", "ls"])["machines"][0]["state"] == "connected";
    wait_until("the line to the old rohan", connected);
    s.json(&["send", &afar, "mixed"]);
    says(&s, &afar, "got-mixed");
    // Then rohan updates too, under its running terminal.
    install(&mut rohan, &new);
    rohan.apc(&["server", "restart"]);
    wait_until("the line back", || connected() && s.apc(&["--json", "send", &afar, "both"]).status.success());
    says(&s, &afar, "got-both");
    let list: Value = s.json(&["ls"]);
    assert!(list["terminals"].as_array().unwrap().iter().any(|t| t["address"] == live.as_str()), "{list}");
}

#[test]
#[ignore = "needs another build: scripts/upgrade-test.sh"]
fn recovery_by_hand_works_for_what_an_older_build_started_and_is_refused_by_an_older_machine() {
    let (old, new) = (old_build(), std::path::PathBuf::from(BIN));
    if !is_first(&old) {
        println!("skipped: only v0.0.1 knows no recovery by hand");
        return;
    }
    let mut rohan = Session::new();
    let mut s = Session::new();
    install(&mut rohan, &old);
    install(&mut s, &old);
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    let kept = || start(&s, &["--keep", "sh", "-c", "echo before; exec sleep 300"]);
    let (hand, auto) = (kept(), kept());
    s.json(&["machine", "add", "rohan"]);
    let afar = start(&s, &["--on", "rohan", "sleep", "300"]);
    install(&mut s, &new);
    // The new command, while the older core still runs.
    let was = s.json(&["ls"]);
    for args in [
        &["keep", &hand, "--recovery", "manual"][..],
        &["run", "--bg", "--keep", "--recovery", "manual", "sleep", "300"],
    ] {
        assert_eq!(s.err(args).1["error"]["kind"], "needs_update", "{args:?}");
    }
    assert_eq!(s.json(&["ls"]), was, "nothing happened");
    s.apc(&["server", "restart"]);

    // Their records and their holder are of the older build.
    assert_eq!(get(&s, &auto)["recovery"], "auto");
    assert_eq!(s.json(&["keep", &hand, "--recovery", "manual"])["recovery"], "manual");
    let pids = [&hand, &auto].map(|t| get(&s, t)["pid"].as_i64().unwrap());
    let park = |terminals: &[&str]| s.connect().call(1, "terminal.park", serde_json::json!({"terminals": terminals}));
    let parked = park(&[&hand]);
    assert_eq!(parked["result"]["terminals"][0]["waiting"], true, "{parked}");
    unsafe { libc::kill(pids[1] as i32, libc::SIGTERM) };
    wait_until("the automatic one", || get(&s, &auto)["pid"].as_i64().is_some_and(|pid| pid != pids[1]));
    assert!(get(&s, &hand)["pid"].is_null() && !pid_alive(pids[0]));
    assert!(s.json(&["recover", &hand])["pid"].is_number());

    // rohan would leave out what it doesn't know: it isn't even asked.
    wait_until("the line to the old rohan", || s.json(&["machine", "ls"])["machines"][0]["state"] == "connected");
    let was = rohan.json(&["ls"]);
    for args in [
        &["keep", &afar, "--recovery", "manual"][..],
        &["run", "--bg", "--on", "rohan", "--keep", "--recovery", "manual", "sleep", "300"],
        &["recover", &afar],
    ] {
        assert_eq!(s.err(args).1["error"]["kind"], "needs_update", "{args:?}");
    }
    assert_eq!(park(&[&afar])["error"]["data"]["kind"], "needs_update");
    assert_eq!(rohan.json(&["ls"]), was);
    assert_eq!(s.json(&["keep", &afar])["keep"], true, "what it knows still works");
}

/// Its holder is of the old build, and answers what is in front as it always did.
#[test]
#[ignore = "needs another build: scripts/upgrade-test.sh"]
fn an_agent_under_an_old_holder_is_refused_a_send_while_suspended() {
    let mut s = Session::new();
    s.env.push(("APC_QUIET_MS".into(), "0".into()));
    s.env.push(("APC_FOREGROUND_MS".into(), "50".into()));
    install(&mut s, &old_build());
    let agent = executable(&s, &format!("#!/bin/sh\n{}", script(&s, "r state=idle; while :; do sleep 0.05; done")));
    let t = start(&s, &["sh", "-i"]);
    s.json(&["send", &t, &agent]);
    wait_until("agent status", || get(&s, &t)["status"]["state"] == "idle");
    install(&mut s, std::path::Path::new(BIN));
    s.json(&["server", "restart"]);
    wait_until("the agent in front", || {
        get(&s, &t)["foreground"]["argv"].as_array().is_some_and(|argv| argv.contains(&agent.as_str().into()))
    });
    s.json(&["keys", &t, "ctrl+z"]);
    wait_until("suspended", || get(&s, &t)["suspended"] == true);
    assert_eq!(s.err(&["send", &t, "typed into the shell"]).1["error"]["kind"], "refused");
    s.json(&["send", "--force", &t, "fg"]);
    wait_until("it runs again", || get(&s, &t)["suspended"] == false);
    assert_eq!(get(&s, &t)["status"]["state"], "idle");
}

/// Everything it showed is there after the update, a power loss included, and what is cleared then stays
/// away, although its holder is of the old build and has all of its output.
#[test]
#[ignore = "needs another build: scripts/upgrade-test.sh"]
fn an_update_keeps_a_kept_terminals_screen_and_a_later_clear() {
    let mut s = Session::new();
    install(&mut s, &old_build());
    let config = s.root.join("config/apollo-core/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(config, "shell = ['/bin/sh']\nrestore_screen = true\n").unwrap();
    let echo = "i=0; while [ $i -lt 90 ]; do echo old-$i-line; i=$((i+1)); done; while read l; do echo got-$l; done";
    let terminals = [(); 2].map(|()| start(&s, &["--keep", "sh", "-c", echo]));
    terminals.iter().for_each(|t| says(&s, t, "old-89-line"));
    install(&mut s, std::path::Path::new(BIN));
    s.apc(&["server", "restart"]);
    let whole = |text: &str| (0..90).all(|n| text.matches(&format!("old-{n}-line")).count() == 1);
    for t in &terminals {
        assert_eq!(get(&s, t)["screen"], "exact");
        assert!(whole(&text(&s, t)), "{}", text(&s, t));
        let saved = s.root.join(format!("state/apollo-core/test/screens/{t}-live.snap"));
        wait_until("saved at once", || saved.exists());
    }
    assert_eq!(s.json(&["clear", &terminals[0]])["cleared"], true);
    s.json(&["send", &terminals[0], "new"]);
    says(&s, &terminals[0], "got-new");
    // The core alone dies, then everything.
    let status = s.json(&["server", "status"]);
    let kill = |pid: &Value| unsafe { libc::kill(pid.as_i64().unwrap() as i32, libc::SIGKILL) };
    kill(&status["pid"]);
    wait_until("core gone", || !s.connect_ok());
    let shown = text(&s, &terminals[0]);
    assert!(shown.contains("got-new") && !shown.contains("old-"), "{shown}");
    assert!(whole(&text(&s, &terminals[1])));
    let old = terminals.each_ref().map(|t| get(&s, t)["pid"].clone());
    kill(&s.json(&["server", "status"])["pid"]);
    kill(&status["holders"][0]["pid"]);
    wait_until("core gone", || !s.connect_ok());
    let news = || terminals.iter().zip(&old).all(|(t, old)| get(&s, t)["pid"].is_number() && get(&s, t)["pid"] != *old);
    wait_until("new shells", news);
    assert!(!text(&s, &terminals[0]).contains("old-"));
    assert!(whole(&text(&s, &terminals[1])), "{}", text(&s, &terminals[1]));
}
