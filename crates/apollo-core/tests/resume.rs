#![cfg(unix)]
mod common;

use common::*;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const REPORTER: &str = r#"
#!/bin/sh
set -eu

encode() { printf '%s' "$1" | base64 | tr -d '\r\n'; }
report() {
    body="pid=$$:time=$(date +%s):$1"
    mac=$(printf '%s:%s' "$body" "$OSC7577_TOKEN" | {
        if command -v sha256sum >/dev/null; then sha256sum; else shasum -a 256; fi
    })
    printf '\033]7577;%s:mac=%s\033\\' "$body" "${mac%% *}"
}
arm() {
    name=fixture-resume
    if [ "$1" = missing-exe ]; then name=fixture-missing; fi
    report "argv=$(encode "$name"),$(encode resumed),$(encode "two words"),$(encode "a'\"b"),$(encode '$(echo unexpected)'),:cwd=$(encode "$RESUME_CWD")"
}

case "$1" in
    resumed)
        shift
        if [ -r /proc/$$/status ]; then
            while read -r key value; do
                if [ "$key" = SigIgn: ]; then printf '%s\n' "$value" > "$RESUME_PROOF.sigign"; break; fi
            done < /proc/$$/status
        fi
        printf '%s\0' "$(pwd -P)" "$OSC7577_TOKEN" "$@" > "$RESUME_PROOF"
        arm normal
        echo RESUME_REARMED
        read -r line || :
        ;;
    *)
        printf '%s' "$OSC7577_TOKEN" > "$RESUME_INITIAL"
        arm "$1"
        if [ "$1" = clear ]; then report clear=1; fi
        echo REPORT_WRITTEN
        if [ "$1" = replay-clear ]; then
            while [ ! -f "$RESUME_TRIGGER" ]; do sleep 0.03; done
            report clear=1
            touch "$RESUME_CLEARED"
        fi
        if [ "$1" = clear-when-asked ]; then
            trap 'report clear=1; touch "$RESUME_CLEARED"; exit 0' HUP
            while :; do sleep 0.03; done
        fi
        if [ "$1" = survive ]; then
            exec env -u APC_SCOPE sh -c 'trap "" HUP; touch "$RESUME_TRIGGER"; while [ ! -f "$RESUME_CLEARED" ]; do sleep 0.03; done' </dev/null >/dev/null 2>&1
        fi
        read -r line || :
        ;;
esac
"#;

struct Fixture {
    session: Session,
    reporter: PathBuf,
    cwd: PathBuf,
}

impl Fixture {
    fn new(shell: &Path) -> Self {
        let mut session = Session::new();
        let root = &session.root;
        let bin = root.join("bin");
        let cwd = root.join("saved-cwd");
        let elsewhere = root.join("profile-cwd");
        for dir in [&bin, &cwd, &elsewhere] {
            fs::create_dir(dir).unwrap();
        }
        let reporter = bin.join("fixture-resume");
        fs::write(&reporter, REPORTER.trim_start()).unwrap();
        fs::set_permissions(&reporter, fs::Permissions::from_mode(0o700)).unwrap();
        for (key, value) in [
            ("SHELL", shell.to_path_buf()),
            ("RESUME_CWD", cwd.clone()),
            ("RESUME_PROOF", root.join("resumed")),
            ("RESUME_INITIAL", root.join("initial")),
            ("RESUME_TRIGGER", root.join("trigger")),
            ("RESUME_CLEARED", root.join("cleared")),
            ("ENV", root.join("sh-profile")),
            ("ZDOTDIR", root.clone()),
            ("APC_FOREGROUND_MS", PathBuf::from("30")),
            ("OSC7577_TOKEN", PathBuf::from("inherited-token")),
        ] {
            session.env.push((key.into(), value.to_str().unwrap().into()));
        }

        let profile = format!("export PATH='{}':\"$PATH\"\ncd '{}'\n", bin.display(), elsewhere.display());
        for profile_name in [".bashrc", ".bash_profile", ".zshrc", ".profile", "sh-profile"] {
            fs::write(root.join(profile_name), &profile).unwrap();
        }
        let fish = root.join("config/fish");
        fs::create_dir(&fish).unwrap();
        fs::write(
            fish.join("config.fish"),
            format!("set -gx PATH '{}' $PATH\ncd '{}'\n", bin.display(), elsewhere.display()),
        )
        .unwrap();
        Self { session, reporter, cwd }
    }

    fn start(&self, mode: &str, direct: bool) -> String {
        let s = &self.session;
        s.json(&["server", "start"]);
        let argv = if direct {
            vec![self.reporter.to_str().unwrap(), mode]
        } else {
            vec![
                "/bin/sh",
                "-c",
                "\"$@\"; echo CHILD_FINISHED; exec /bin/sh -i",
                "sh",
                self.reporter.to_str().unwrap(),
                mode,
            ]
        };
        let t = run(s, &[["--keep", "--cwd", s.root.to_str().unwrap(), "--"].as_slice(), &argv].concat());
        wait_until("report reached core", || text(s, &t).contains("REPORT_WRITTEN"));
        t
    }

    fn reg_record(&self, t: &str) -> Value {
        let registry: Value = serde_json::from_slice(&fs::read(self.state().join("terminals.json")).unwrap()).unwrap();
        registry["terminals"][apollo_core::terminals::parse_id(t).unwrap().to_string()].clone()
    }

    fn state(&self) -> PathBuf {
        self.session.root.join("state/apollo-core/test")
    }

    /// A kept shell whose own program reports nothing to resume.
    fn plain(&self) -> String {
        let s = &self.session;
        s.json(&["server", "start"]);
        let sleeper = "sleep 300 & echo $! > $HOME/sleeper; echo STARTED; wait; exec /bin/sh -i";
        let t = run(s, &["--keep", "--cwd", s.root.to_str().unwrap(), "--", "/bin/sh", "-c", sleeper]);
        wait_until("its program runs", || text(s, &t).contains("STARTED"));
        t
    }

    fn sleeper(&self) -> i32 {
        fs::read_to_string(self.session.root.join("sleeper")).unwrap().trim().parse().unwrap()
    }

    /// `terminal.resume` with the arguments `verify_resume` looks for.
    fn set(&self, t: &str, extra: Value) -> Value {
        let argv = ["fixture-resume", "resumed", "two words", "a'\"b", "$(echo unexpected)", ""];
        let mut params = json!({"terminal": t, "argv": argv, "cwd": self.cwd});
        params.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        self.session.connect().call(1, "terminal.resume", params)
    }

    fn has_word(&self, t: &str) -> bool {
        self.reg_record(t)["resume"]["words"].as_object().unwrap().values().any(|w| w["record"].is_object())
    }

    fn holder_loss(&self, t: &str) {
        let s = &self.session;
        let pid = get(s, t)["pid"].as_i64().unwrap();
        let holder = s.json(&["server", "status"])["holder"]["pid"].as_i64().unwrap();
        assert_eq!(unsafe { libc::kill(holder as i32, libc::SIGKILL) }, 0);
        wait_until("replacement terminal process", || get(s, t)["pid"].as_i64().is_some_and(|p| p != pid));
    }

    fn verify_resume(&self, t: &str) {
        let s = &self.session;
        wait_until("resumed program rearmed", || text(s, t).contains("RESUME_REARMED"));
        if cfg!(target_os = "linux") {
            let ignored = fs::read_to_string(s.root.join("resumed.sigign")).unwrap();
            let ignored = u64::from_str_radix(ignored.trim(), 16).unwrap();
            assert_eq!(ignored & (1 << (libc::SIGPIPE - 1)), 0, "the resumed program ignores SIGPIPE");
        }
        let proof = fs::read(s.root.join("resumed")).unwrap();
        let parts: Vec<_> = proof.split(|b| *b == 0).collect();
        let physical_cwd = fs::canonicalize(&self.cwd).unwrap();
        assert_eq!(parts[0], physical_cwd.as_os_str().as_encoded_bytes());
        assert_eq!(parts[1].len(), 32);
        assert_ne!(parts[1], fs::read(s.root.join("initial")).unwrap());
        assert_eq!(&parts[2..], [b"two words".as_slice(), b"a'\"b", b"$(echo unexpected)", b"", b""]);
        assert_eq!(get(s, t)["cwd"], self.cwd.to_str().unwrap());
    }

    fn verify_shell(&self, t: &str) {
        let s = &self.session;
        let mut viewer = framed::Viewer::attach(s, t, 80, 24, serde_json::json!({}));
        s.json(&["send", t, "printf 'SHELL_%s_READY\\n' FIXTURE"]);
        viewer.shows("SHELL_FIXTURE_READY");
    }
}

fn can_resume() -> bool {
    unsafe { libc::geteuid() != 0 }
}

fn bash() -> &'static Path {
    Path::new("/bin/bash")
}

#[test]
fn a_shared_state_directory_disables_resume_without_changing_its_mode() {
    let f = Fixture::new(bash());
    let s = &f.session;
    let existing = can_resume().then(|| {
        let t = f.start("replay-clear", true);
        wait_until("saved command", || f.has_word(&t));
        t
    });
    let state = f.state();
    fs::create_dir_all(&state).unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o750)).unwrap();
    s.json(&["server", if existing.is_some() { "restart" } else { "start" }]);
    if existing.is_some() {
        fs::write(s.root.join("trigger"), b"").unwrap();
        wait_until("the existing pane sent a report", || s.root.join("cleared").exists());
    }
    run(s, &["sh", "-c", "printf '%s\\n' \"${OSC7577_TOKEN-unset}\" > \"$HOME/token\""]);
    wait_until("probe records the token", || fs::read(s.root.join("token")).is_ok_and(|bytes| !bytes.is_empty()));
    assert_eq!(fs::read(s.root.join("token")).unwrap(), b"unset\n");
    assert_eq!(fs::metadata(&state).unwrap().permissions().mode() & 0o777, 0o750);
    if let Some(t) = existing {
        assert!(f.reg_record(&t)["resume"].is_null());
    }
    let log = fs::read_to_string(state.join("core.log")).unwrap();
    assert_eq!(log.matches("not resumed (OSC 7577)").count(), 1, "{log}");
}

#[test]
fn a_pane_discards_its_resume_record_when_state_becomes_shared() {
    if !can_resume() {
        return;
    }
    let f = Fixture::new(bash());
    let s = &f.session;
    let t = f.start("replay-clear", true);
    wait_until("saved command", || f.has_word(&t));
    let core = s.json(&["server", "status"])["pid"].clone();
    fs::set_permissions(f.state(), fs::Permissions::from_mode(0o750)).unwrap();
    fs::write(s.root.join("trigger"), b"").unwrap();
    wait_until("the core discarded the pane's resume state", || f.reg_record(&t)["resume"].is_null());
    fs::set_permissions(f.state(), fs::Permissions::from_mode(0o700)).unwrap();
    f.holder_loss(&t);
    f.verify_shell(&t);
    assert!(!s.root.join("resumed").exists());
    assert_eq!(s.json(&["server", "status"])["pid"], core);
}

#[cfg(target_os = "linux")]
#[test]
fn a_surviving_owner_is_not_started_a_second_time() {
    if !can_resume() {
        return;
    }
    let f = Fixture::new(bash());
    let s = &f.session;
    let t = f.start("survive", true);
    wait_until("owner can survive holder loss", || s.root.join("trigger").exists() && f.has_word(&t));
    let owner = get(s, &t)["pid"].as_i64().unwrap();
    f.holder_loss(&t);
    let survived = pid_alive(owner);
    let resumed = s.root.join("resumed").exists();
    fs::write(s.root.join("cleared"), b"").unwrap();
    wait_until("the original owner exits", || !pid_alive(owner));
    assert!(survived);
    assert!(!resumed);
    f.verify_shell(&t);
}

#[test]
fn a_first_process_resume_survives_shutdown_signals_only() {
    if !can_resume() {
        return;
    }
    std::thread::scope(|scope| {
        for signal in [libc::SIGKILL, libc::SIGTERM, libc::SIGHUP] {
            scope.spawn(move || {
                let f = Fixture::new(bash());
                let s = &f.session;
                let t = f.start("normal", true);
                wait_until("saved command", || f.has_word(&t));
                let pid = get(s, &t)["pid"].as_i64().unwrap();
                assert_eq!(unsafe { libc::kill(pid as i32, signal) }, 0);
                wait_until("replacement terminal process", || get(s, &t)["pid"].as_i64().is_some_and(|p| p != pid));
                if signal == libc::SIGKILL {
                    f.verify_shell(&t);
                    assert!(!s.root.join("resumed").exists());
                } else {
                    f.verify_resume(&t);
                }
            });
        }
    });
}

#[test]
fn parking_and_a_stop_keep_the_command_of_a_manual_program_that_clears_it_when_it_is_asked_to_end() {
    if !can_resume() {
        return;
    }
    for stop in [false, true] {
        let f = Fixture::new(bash());
        let s = &f.session;
        let t = f.start("clear-when-asked", true);
        wait_until("saved command", || f.has_word(&t));
        s.json(&["keep", &t, "--recovery", "manual"]);
        if stop {
            s.json(&["server", "stop"]);
            s.json(&["server", "start"]);
        } else {
            let parked = s.connect().call(1, "terminal.park", json!({"terminals": [t]}));
            assert_eq!(parked["result"]["terminals"][0]["waiting"], true, "{parked}");
        }
        assert!(s.root.join("cleared").exists());
        assert_eq!(s.json(&["recover", &t])["waiting"], false);
        f.verify_resume(&t);
    }
}

#[test]
fn shell_profiles_supply_path_and_the_helper_restores_cwd_and_exact_arguments() {
    if !can_resume() {
        return;
    }
    let path = std::env::var_os("PATH").expect("PATH");
    std::thread::scope(|scope| {
        for name in ["bash", "zsh", "sh", "dash", "fish"] {
            let Some(shell) = std::env::split_paths(&path).map(|dir| dir.join(name)).find(|exe| exe.is_file()) else {
                continue;
            };
            scope.spawn(move || {
                let f = Fixture::new(&shell);
                let t = f.start("normal", false);
                wait_until("saved command", || f.has_word(&t));
                f.holder_loss(&t);
                f.verify_resume(&t);
                f.session.json(&["keys", &t, "enter"]);
                f.verify_shell(&t);
            });
        }
    });
}

#[test]
fn restart_preserves_the_program_and_stop_restores_a_first_process() {
    if !can_resume() {
        return;
    }
    let f = Fixture::new(bash());
    let s = &f.session;
    let t = f.start("normal", true);
    wait_until("saved command", || f.has_word(&t));
    let initial = fs::read_to_string(s.root.join("initial")).unwrap();
    assert_ne!(initial, "inherited-token");
    let pid = get(s, &t)["pid"].clone();
    s.json(&["server", "restart"]);
    assert_eq!(get(s, &t)["pid"], pid);
    assert_eq!(f.reg_record(&t)["resume"]["token"], initial);
    let exec = s.apc(&["exec", "--", "sh", "-c", "printf '%s' \"${OSC7577_TOKEN-unset}\""]);
    assert!(exec.status.success());
    assert_eq!(exec.stdout, b"unset");
    s.json(&["server", "stop"]);
    s.json(&["server", "start"]);
    f.verify_resume(&t);
    s.json(&["keys", &t, "enter"]);
    wait_until("direct program's ordinary exit ends the terminal", || get(s, &t)["state"] == "finished");
}

#[test]
fn explicit_clear_and_unseen_clear_on_adoption_remove_the_resume_command() {
    if !can_resume() {
        return;
    }
    for mode in ["clear", "replay-clear"] {
        let f = Fixture::new(bash());
        let s = &f.session;
        let t = f.start(mode, false);
        if mode == "replay-clear" {
            wait_until("saved command", || f.has_word(&t));
            let core = s.json(&["server", "status"])["pid"].as_i64().unwrap();
            assert_eq!(unsafe { libc::kill(core as i32, libc::SIGKILL) }, 0);
            wait_until("core gone", || !s.connect_ok());
            fs::write(s.root.join("trigger"), b"").unwrap();
            wait_until("clear written while core is down", || s.root.join("cleared").exists());
        }
        f.holder_loss(&t);
        f.verify_shell(&t);
        assert!(!s.root.join("resumed").exists());
    }
}

#[test]
fn owner_exit_grace_and_rapid_resume_loss() {
    if !can_resume() {
        return;
    }
    let f = Fixture::new(bash());
    let s = &f.session;
    let t = f.start("normal", false);
    wait_until("saved command", || f.has_word(&t));
    s.json(&["keys", &t, "enter"]);
    wait_until("owner exited", || text(s, &t).contains("CHILD_FINISHED"));
    f.holder_loss(&t);
    f.verify_resume(&t);
    wait_until("resumed program has reported again", || f.has_word(&t));
    fs::remove_file(s.root.join("resumed")).unwrap();
    f.holder_loss(&t);
    f.verify_shell(&t);
    assert!(!s.root.join("resumed").exists());
}

#[test]
fn long_gone_owner_missing_executable_and_kill() {
    if !can_resume() {
        return;
    }
    std::thread::scope(|scope| {
        for mode in ["long-gone", "missing-exe", "kill"] {
            scope.spawn(move || {
                let f = Fixture::new(bash());
                let s = &f.session;
                let t = f.start(mode, false);
                wait_until("saved command", || f.has_word(&t));
                match mode {
                    "long-gone" => {
                        s.json(&["keys", &t, "enter"]);
                        wait_until("owner's grace expires", || !f.has_word(&t));
                    }
                    "kill" => {
                        assert_eq!(s.json(&["kill", &t])["reason"], "killed");
                        assert!(f.reg_record(&t)["resume"].is_null());
                        return;
                    }
                    _ => {}
                }
                f.holder_loss(&t);
                f.verify_shell(&t);
                assert!(!s.root.join("resumed").exists());
            });
        }
    });
}

#[test]
fn a_terminal_waits_for_the_folder_of_its_command() {
    if !can_resume() {
        return;
    }
    let f = Fixture::new(bash());
    let s = &f.session;
    let (back, elsewhere) = (f.start("normal", false), f.plain());
    f.set(&elsewhere, json!({"argv": ["sh", "-c", "pwd -P; echo HERE; read l"]}));
    wait_until("saved command", || f.has_word(&back));
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": back}));
    fs::remove_dir(&f.cwd).unwrap();
    let holder = s.json(&["server", "status"])["holder"]["pid"].as_i64().unwrap();
    assert_eq!(unsafe { libc::kill(holder as i32, libc::SIGKILL) }, 0);
    let folder = f.cwd.to_str().unwrap();
    let told = next_event(&mut events, |e| e["params"]["type"] == "waiting");
    assert_eq!(told["params"]["data"], json!({"waiting": true, "missing_folder": folder}));
    wait_until("both wait", || [&back, &elsewhere].iter().all(|t| get(s, t)["missing_folder"] == folder));

    // Nobody starts a shell in its place, but a person can start it elsewhere.
    s.json(&["server", "restart"]);
    let refused = s.connect().call(1, "terminal.recover", json!({"terminal": elsewhere}));
    assert_eq!(refused["error"]["data"]["cause"], "no_folder", "{refused}");
    let recovered = s.json(&["recover", &elsewhere, "--cwd", s.root.to_str().unwrap()]);
    assert_eq!((&recovered["waiting"], &recovered["missing_folder"]), (&json!(false), &Value::Null));
    wait_until("its command, elsewhere", || text(s, &elsewhere).contains("HERE"));
    assert_eq!(get(s, &back)["waiting"], true);

    fs::create_dir(&f.cwd).unwrap();
    f.verify_resume(&back);
    assert!(get(s, &back)["missing_folder"].is_null());
}

#[test]
fn what_waits_for_a_folder_follows_its_command_and_whoever_takes_over() {
    if !can_resume() {
        return;
    }
    let f = Fixture::new(bash());
    let s = &f.session;
    let [other, taken, parked] = [f.plain(), f.plain(), f.plain()];
    let command = |t: &str, cwd: &std::path::Path| {
        let argv = ["sh", "-c", "pwd -P; echo HERE; read l"];
        s.connect().call(1, "terminal.resume", json!({"terminal": t, "argv": argv, "cwd": cwd}))
    };
    let all = [&other, &taken, &parked];
    all.iter().for_each(|t| drop(command(t, &f.cwd)));
    fs::remove_dir(&f.cwd).unwrap();
    let holder = s.json(&["server", "status"])["holder"]["pid"].as_i64().unwrap();
    assert_eq!(unsafe { libc::kill(holder as i32, libc::SIGKILL) }, 0);
    wait_until("they wait", || all.iter().all(|t| get(s, t)["missing_folder"].is_string()));

    let free = f.plain();
    let keyed = json!({"terminal": free, "argv": ["cat"], "key": "of another conversation"});
    assert!(s.connect().call(1, "terminal.resume", keyed)["error"].is_null());
    assert!(all.iter().all(|t| get(s, t)["missing_folder"].is_string()), "it is none of theirs");

    command(&other, &s.root);
    wait_until("the new command, where that folder is", || text(s, &other).contains("HERE"));
    assert_eq!(s.json(&["keep", &taken, "--recovery", "manual"])["missing_folder"], Value::Null);
    for _ in 0..2 {
        s.json(&["server", "stop"]);
        s.json(&["server", "start"]);
        wait_until("it looks for the folder again", || get(s, &parked)["missing_folder"].is_string());
        let park = s.connect().call(1, "terminal.park", json!({"terminals": [parked]}));
        assert_eq!(park["result"]["terminals"][0]["reason"], "parked", "{park}");
        assert_eq!(get(s, &parked)["missing_folder"], Value::Null);
    }

    fs::create_dir(&f.cwd).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(2500)); // twice as long as core needs to look
    assert_eq!([&taken, &parked].map(|t| get(s, t)["waiting"].clone()), [json!(true), json!(true)]);
    assert_eq!(s.json(&["recover", &taken])["waiting"], false, "a person starts it");
    s.json(&["server", "stop"]);
    s.json(&["server", "start"]);
    wait_until("the next start", || get(s, &parked)["waiting"] == false);
}

#[test]
fn a_command_set_by_api_is_what_recovery_starts() {
    if !can_resume() {
        return;
    }
    std::thread::scope(|scope| {
        for how in ["shell", "direct", "forgotten"] {
            scope.spawn(move || {
                let f = Fixture::new(bash());
                let s = &f.session;
                let t = f.plain();
                // What the program had before is only for telling the tokens apart.
                fs::write(s.root.join("initial"), "").unwrap();
                let extra = if how == "direct" { json!({"how": "direct"}) } else { json!({}) };
                let set = f.set(&t, extra);
                assert_eq!(set["result"]["address"], t.as_str(), "{set}");
                assert!(!set.to_string().contains("two words"), "the command is not part of the record");
                // A program that core adopts still runs: nothing is started again.
                let pid = get(s, &t)["pid"].clone();
                s.json(&["server", "restart"]);
                assert_eq!(get(s, &t)["pid"], pid);
                assert!(!s.root.join("resumed").exists());
                if how == "forgotten" {
                    let forgot = f.set(&t, json!({"argv": null, "cwd": null}));
                    assert_eq!(forgot["result"]["address"], t.as_str(), "{forgot}");
                }
                f.holder_loss(&t);
                if how == "forgotten" {
                    f.verify_shell(&t);
                    assert!(!s.root.join("resumed").exists());
                    return;
                }
                f.verify_resume(&t);
                s.json(&["keys", &t, "enter"]);
                if how == "direct" {
                    wait_until("the program was the terminal's own", || get(s, &t)["state"] == "finished");
                } else {
                    f.verify_shell(&t);
                }
            });
        }
    });
}

#[test]
fn many_agents_come_back_one_after_the_other() {
    if !can_resume() {
        return;
    }
    let f = Fixture::new(bash());
    let all: Vec<String> = (0..5).map(|_| f.plain()).collect();
    let started = |t: &String| f.reg_record(t)["program_started_ms"].as_u64();
    let before: Vec<_> = all.iter().map(started).collect();
    for t in &all {
        let set = f.set(t, json!({"argv": ["/bin/cat"], "how": "direct"}));
        assert_eq!(set["result"]["address"], t.as_str(), "{set}");
    }
    f.holder_loss(&all[0]);
    let again = || all.iter().zip(&before).filter_map(|(t, was)| started(t).filter(|at| Some(*at) != *was));
    wait_until("all are back", || again().count() == all.len());
    let mut times: Vec<u64> = again().collect();
    times.sort();
    assert!(times.windows(2).all(|two| two[1] - two[0] > 50), "each about 100 ms after the last: {times:?}");
}

#[test]
fn one_conversation_comes_back_in_one_terminal() {
    if !can_resume() {
        return;
    }
    let f = Fixture::new(bash());
    let (first, second) = (f.plain(), f.plain());
    for t in [&first, &second] {
        let set = f.set(t, json!({"key": "agent/one"}));
        assert_eq!(set["result"]["address"], t.as_str(), "{set}");
    }
    assert!(f.reg_record(&first)["resume"]["asked"].is_null(), "the last one has it, in one step");
    assert_eq!(f.reg_record(&second)["resume"]["asked"]["key"], "agent/one");
    let other = f.set(&first, json!({"key": "agent/two"}));
    assert_eq!(other["result"]["address"], first.as_str(), "{other}");
    assert_eq!(f.reg_record(&second)["resume"]["asked"]["key"], "agent/one", "another key takes nothing");
    assert_eq!(f.set(&first, json!({"key": ""}))["error"]["code"], -32602);
}

/// The system ends the shell of the first terminal, which exits with an error, right before core.
#[test]
fn a_conversation_that_moved_right_before_a_shutdown_comes_back_once() {
    if !can_resume() {
        return;
    }
    let f = Fixture::new(bash());
    let s = &f.session;
    let second = f.plain();
    let shell = "trap 'exit 1' HUP; echo READY; while :; do sleep 0.05; done";
    let first = run(s, &["--keep", "--", "/bin/sh", "-c", shell]);
    wait_until("its trap", || text(s, &first).contains("READY"));
    let launches = s.root.join("launches");
    let argv = json!(["/bin/sh", "-c", format!("echo started >> {}; exec cat", launches.display())]);
    let take = |t: &str| {
        let set = f.set(t, json!({"argv": argv, "how": "direct", "key": "agent/one"}));
        assert_eq!(set["result"]["address"], t, "{set}");
    };
    take(&first);
    assert_eq!(unsafe { libc::kill(get(s, &first)["pid"].as_i64().unwrap() as i32, libc::SIGHUP) }, 0);
    wait_until("its end", || get(s, &first)["state"] == "finished");
    take(&second);

    let status = s.json(&["server", "status"]);
    let [core, holder] = [&status["pid"], &status["holder"]["pid"]].map(|pid| pid.as_i64().unwrap() as i32);
    assert_eq!(unsafe { libc::kill(core, libc::SIGTERM) }, 0);
    wait_until("core gone", || !s.connect_ok());
    assert_eq!(unsafe { libc::kill(holder, libc::SIGKILL) }, 0);
    assert_eq!(get(s, &first)["reason"], "host_shutdown", "it is lost too, and gets a shell");
    wait_until("both are back", || [&first, &second].iter().all(|t| get(s, t)["pid"].is_number()));
    f.verify_shell(&first);
    let launched = || fs::read_to_string(&launches).unwrap_or_default().lines().count();
    wait_until("the conversation", || launched() > 0);
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert_eq!(launched(), 1);
}

#[test]
fn a_command_set_for_a_process_is_forgotten_once_that_process_ended() {
    if !can_resume() {
        return;
    }
    std::thread::scope(|scope| {
        for ended in [false, true] {
            scope.spawn(move || {
                let f = Fixture::new(bash());
                let s = &f.session;
                let t = f.plain();
                fs::write(s.root.join("initial"), "").unwrap();
                let set = f.set(&t, json!({"pid": f.sleeper()}));
                assert_eq!(set["result"]["address"], t.as_str(), "{set}");
                let stored = || !f.reg_record(&t)["resume"]["asked"].is_null();
                assert!(stored());
                if ended {
                    assert_eq!(unsafe { libc::kill(f.sleeper(), libc::SIGTERM) }, 0);
                    wait_until("the command is forgotten", || !stored());
                }
                f.holder_loss(&t);
                if ended {
                    f.verify_shell(&t);
                    assert!(!s.root.join("resumed").exists());
                } else {
                    f.verify_resume(&t);
                }
            });
        }
    });
}

#[test]
fn a_command_does_not_wait_out_its_grace_behind_another_program() {
    if !can_resume() {
        return;
    }
    let f = Fixture::new(bash());
    let s = &f.session;
    s.json(&["server", "start"]);
    let t = run(s, &["--keep", "--cwd", s.root.to_str().unwrap(), "--", "/bin/bash", "-i"]);
    s.json(&["send", &t, "sleep 301; sleep 302"]);
    wait_until("the first is in front", || get(s, &t)["foreground"]["argv"][1] == "301");
    let first = get(s, &t)["foreground"]["pid"].as_i64().unwrap();
    assert!(f.set(&t, json!({"pid": first}))["error"].is_null());
    let ended = std::time::Instant::now();
    assert_eq!(unsafe { libc::kill(first as i32, libc::SIGKILL) }, 0);
    wait_until("the command is forgotten", || f.reg_record(&t)["resume"]["asked"].is_null());
    assert!(ended.elapsed() < std::time::Duration::from_millis(1900), "{:?}", ended.elapsed());
}

#[test]
fn an_agent_that_ended_takes_no_command_back() {
    if !can_resume() {
        return;
    }
    let f = Fixture::new(bash());
    let s = &f.session;
    s.json(&["server", "start"]);
    let t = run(s, &["--keep", "--cwd", s.root.to_str().unwrap(), "--", "/bin/bash", "-i"]);
    s.json(&["send", &t, "sleep 301; sleep 302"]);
    let front = |seconds: &str| {
        wait_until("it is in front", || get(s, &t)["foreground"]["argv"][1] == seconds);
        get(s, &t)["foreground"]["pid"].as_i64().unwrap()
    };
    let forget = |pid: i64| {
        let none = json!({"terminal": t, "argv": null, "pid": pid});
        s.connect().call(1, "terminal.resume", none)["error"]["data"]["kind"].clone()
    };
    let stored = || !f.reg_record(&t)["resume"]["asked"].is_null();
    let first = front("301");
    assert_eq!(unsafe { libc::kill(first as i32, libc::SIGKILL) }, 0);
    let second = front("302");
    assert!(f.set(&t, json!({"pid": second}))["error"].is_null());
    assert_eq!(forget(first), "invalid_params");
    assert!(stored(), "the next one keeps its own");
    assert_eq!(forget(second), Value::Null);
    assert!(!stored());
}

/// In a shutdown an agent ends long before a shell that ignores the signal.
#[cfg(target_os = "linux")]
#[test]
fn a_command_outlives_an_agent_that_a_shutdown_ended_before_its_shell() {
    let mut f = Fixture::new(bash());
    let bin = f.session.root.join("fakebin");
    fake_systemctl(&bin, "echo running");
    f.session.env.push(("PATH".into(), format!("{}:/usr/bin:/bin", bin.display())));
    let s = &f.session;
    s.json(&["server", "start"]);
    let ends = |f: &Fixture, seconds: &str| {
        let t = run(s, &["--keep", "--cwd", s.root.to_str().unwrap(), "--", "/bin/bash", "-i"]);
        s.json(&["send", &t, &format!("sleep {seconds}")]);
        wait_until("the agent is in front", || get(s, &t)["foreground"]["argv"][1] == seconds);
        let agent = get(s, &t)["foreground"]["pid"].as_i64().unwrap();
        assert!(f.set(&t, json!({"pid": agent}))["error"].is_null());
        assert_eq!(unsafe { libc::kill(agent as i32, libc::SIGTERM) }, 0);
        t
    };
    let asked = |t: &str| f.reg_record(t)["resume"]["asked"].clone();
    let before = ends(&f, "301");
    wait_until("the command is forgotten", || asked(&before).is_null());
    fake_systemctl(&bin, "echo stopping; exit 1");
    let t = ends(&f, "302");
    std::thread::sleep(std::time::Duration::from_millis(4500)); // twice the grace, and the question
    assert!(!asked(&t).is_null(), "it was the shutdown that ended it");
}

#[test]
fn a_suspended_owner_keeps_its_command() {
    if !can_resume() {
        return;
    }
    let f = Fixture::new(bash());
    let s = &f.session;
    s.json(&["server", "start"]);
    let t = run(s, &["--keep", "--cwd", s.root.to_str().unwrap(), "--", "/bin/sh", "-i"]);
    s.json(&["send", &t, &format!("{} normal", f.reporter.display())]);
    wait_until("the report", || text(s, &t).contains("REPORT_WRITTEN") && f.has_word(&t));
    wait_until("core saw it in front", || f.reg_record(&t)["front"].is_i64());
    s.json(&["keys", &t, "ctrl+z"]);
    wait_until("suspended", || get(s, &t)["suspended"] == true);
    std::thread::sleep(std::time::Duration::from_millis(2500)); // longer than the grace of one that ended
    assert!(f.has_word(&t));
    f.holder_loss(&t);
    f.verify_resume(&t);
    assert_eq!(get(s, &t)["suspended"], false);
}

#[test]
fn a_command_that_osc_7577_would_not_take_is_refused() {
    if !can_resume() {
        return;
    }
    let f = Fixture::new(bash());
    let s = &f.session;
    let t = f.plain();
    for bad in [
        json!({"argv": []}),
        json!({"argv": ["claude", "a\nrm -rf x"]}),
        json!({"argv": ["claude", "\x1b[A"]}),
        json!({"argv": ["-c", "x"]}),
        json!({"argv": ["./claude"]}),
        json!({"argv": vec!["a"; 65]}),
        json!({"argv": ["a", "x".repeat(8192)]}),
        json!({"cwd": "relative"}),
        json!({"cwd": "/tmp/\n"}),
        json!({"how": "twice"}),
        json!({"pid": 0}),
        json!({"pid": std::process::id()}),
    ] {
        assert_eq!(f.set(&t, bad.clone())["error"]["data"]["kind"], "invalid_params", "{bad}");
    }
    let unsaid = s.connect().call(1, "terminal.resume", json!({"terminal": t}));
    assert_eq!(unsaid["error"]["data"]["kind"], "invalid_params", "forgetting is said, not left out: {unsaid}");
    assert!(f.reg_record(&t)["resume"]["asked"].is_null());
    s.json(&["kill", &t]);
    assert_eq!(f.set(&t, json!({}))["error"]["data"]["kind"], "finished");
}

#[test]
fn a_command_can_be_set_for_a_terminal_on_another_machine() {
    if !can_resume() {
        return;
    }
    let f = Fixture::new(bash());
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &f.session)]));
    let t = f.plain();
    fs::write(f.session.root.join("initial"), "").unwrap();
    s.json(&["machine", "add", "rohan"]);
    let argv = ["fixture-resume", "resumed", "two words", "a'\"b", "$(echo unexpected)", ""];
    let address = format!("rohan/{t}");
    let set = s.connect().call(1, "terminal.resume", json!({"terminal": address, "argv": argv, "cwd": f.cwd}));
    assert_eq!(set["result"]["address"], address.as_str(), "{set}");
    f.holder_loss(&t);
    f.verify_resume(&t);
}

#[test]
fn a_command_set_by_api_waits_out_a_shell_that_cannot_start() {
    if !can_resume() {
        return;
    }
    let f = Fixture::new(bash());
    let s = &f.session;
    let t = f.plain();
    fs::write(s.root.join("initial"), "").unwrap();
    f.set(&t, json!({}));
    let config = s.root.join("config/apollo-core/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    // Named like a shell core can resume in, but not there.
    fs::write(&config, "shell = ['/nonexistent/bash']\n").unwrap();
    let holder = s.json(&["server", "status"])["holder"]["pid"].as_i64().unwrap();
    assert_eq!(unsafe { libc::kill(holder as i32, libc::SIGKILL) }, 0);
    let log = f.state().join("core.log");
    wait_until("a failed try", || {
        f.reg_record(&t)["restart_delay_ms"] == 3000
            || fs::read_to_string(&log).is_ok_and(|l| l.contains("nonexistent"))
    });
    fs::write(&config, "shell = ['/bin/bash']\n").unwrap();
    f.verify_resume(&t);
}
