//! What core keeps in its state folder: screens for a power loss, and logs with a limit.
use super::*;
use std::io::Write;

fn state(s: &Session) -> PathBuf {
    s.root.join("state/apollo-core").join(&s.name)
}

/// Starts the core with a setting only tests use; its holders inherit it.
fn start(s: &Session, setting: &str, value: &str) {
    let out = cmd(&s.name, &s.root).env(setting, value).args(["server", "start"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

fn holder(s: &Session) -> String {
    s.json(&["server", "status"])["holder"]["pid"].to_string()
}

#[test]
fn a_power_loss_leaves_the_screen_saved_last_above_the_new_shell() {
    let s = Session::new();
    std::fs::create_dir_all(s.root.join("config/apollo-core")).unwrap();
    std::fs::write(s.root.join("config/apollo-core/config.toml"), "restore_screen = true\n").unwrap();
    start(&s, "APC_SCREENS_MS", "100");
    let t = s.bg(&["--keep", "cmd.exe", "/c", "echo left-on-screen& ping -n 120 127.0.0.1 >nul"]);
    let file = state(&s).join(format!("screens/{t}-live.snap"));
    wait_until("saved while it runs", || {
        let bytes = std::fs::read(&file).unwrap_or_default();
        let screen = bytes.get(16..).and_then(|bytes| ghostty_vt::Terminal::restore(bytes, 1 << 20));
        screen.is_some_and(|screen| screen.plain_text().contains("left-on-screen"))
    });
    let old = s.json(&["get", &t])["pid"].as_u64().unwrap();
    let core = s.json(&["server", "status"])["pid"].to_string();
    // Together: a holder left alone starts another core.
    Command::new("taskkill").args(["/F", "/PID", &core, "/PID", &holder(&s)]).output().unwrap();
    wait_until("new shell", || s.json(&["get", &t])["pid"].as_u64().is_some_and(|p| p != old));
    let text = s.out(&["read", &t, "--lines", "200"]).1;
    let at = |needle: &str| text.find(needle).unwrap_or_else(|| panic!("{needle:?} missing: {text:?}"));
    assert!(at("left-on-screen") < at("this is a new shell"), "{text:?}");
}

#[test]
fn a_full_log_moves_aside_and_both_processes_go_on_in_the_new_one() {
    let s = Session::new();
    std::fs::create_dir_all(s.root.join("config/apollo-core")).unwrap();
    std::fs::write(s.root.join("config/apollo-core/config.toml"), "log = \"debug\"\n").unwrap();
    start(&s, "APC_LOGS_MS", "50");
    s.bg(&["ping", "-t", "127.0.0.1"]);
    let logs = ["core.log", "holder.log"].map(|name| state(&s).join(name));
    let older = |log: &Path| log.with_extension("log.1");
    let read = |log: &Path| std::fs::read_to_string(log).unwrap_or_default();
    // Twice: the second time the older log is there already.
    for round in ["first", "second"] {
        for log in &logs {
            let mut file = std::fs::OpenOptions::new().create(true).append(true).open(log).unwrap();
            file.write_all(format!("{round} {}\n", "x".repeat(8 << 20)).as_bytes()).unwrap();
        }
        wait_until("both moved", || logs.iter().all(|log| read(&older(log)).contains(round)));
        wait_until("the holder writes to its new log", || {
            s.out(&["run", "--bg", "apc-missing-program"]);
            read(&logs[1]).contains("cannot start")
        });
    }
    Command::new("taskkill").args(["/F", "/PID", &holder(&s)]).output().unwrap();
    wait_until("the core writes to its new log", || read(&logs[0]).contains(" lost with 1 live terminal"));
    assert!(logs.iter().all(|log| !read(&older(log)).contains("first")));
}
