//! Hooks in a real core on Windows, with its own PowerShell, as `tests/core.rs` does it elsewhere.
//!
//! `APOLLO_TEST_CORE=<folder with apollo-core.exe>` turns it on. The PATH of the account has to have
//! that folder too: core starts a terminal with the variables of the account, not with those of a test.
#![cfg(windows)]

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use apollo_hooks::manifest::Hook;
use apollo_hooks::{Core, End, Error, Event, FAILED, Hooks, NAME, Plugin, Run, Table};
use serde_json::{Value, json};

struct World {
    folder: PathBuf,
    core: PathBuf,
    system: String,
}

/// One connection for each call: a script that kept it open would stop the test here.
impl Core for World {
    fn ask(&self, method: &str, params: Value, _: Duration) -> Result<Value, Error> {
        let mut core = self.command();
        let mut core = core.arg("connect").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let ask = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        writeln!(core.stdin.as_mut().unwrap(), "{ask}").unwrap();
        let mut answer = String::new();
        BufReader::new(core.stdout.as_mut().unwrap()).read_line(&mut answer).unwrap();
        drop(core.stdin.take());
        core.wait().unwrap();
        let mut answer: Value = serde_json::from_str(&answer).map_err(|_| Error::new(FAILED, "no answer"))?;
        let error = &answer["error"];
        if error.is_object() {
            let kind = error["data"]["kind"].as_str().unwrap_or(FAILED);
            return Err(Error::new(kind, error["message"].as_str().unwrap_or_default()));
        }
        Ok(answer["result"].take())
    }
}

impl World {
    fn command(&self) -> Command {
        let mut command = Command::new(&self.core);
        // A core of its own, that takes nothing of the one around this test.
        for name in ["APC_TERMINAL_ID", "APC_SOCKET", "SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"] {
            command.env_remove(name);
        }
        command
            .current_dir(&self.folder)
            .env("LOCALAPPDATA", self.folder.join("local"))
            .env("USERPROFILE", &self.folder)
            .env("XDG_STATE_HOME", self.folder.join("state"))
            .env("XDG_CONFIG_HOME", self.folder.join("config"))
            .env("APC_SESSION", self.folder.file_name().unwrap());
        command
    }

    fn hooks(&self) -> Hooks<'_> {
        Hooks { core: self, client: "tui", windows: Some(&self.system) }
    }

    fn terminal(&self) -> Value {
        self.ask("terminal.get", json!({"terminal": NAME}), Duration::ZERO).unwrap_or_default()
    }

    fn set(&self, table: &Table) {
        self.hooks().set(|| Ok(table.clone())).unwrap();
        assert!(self.hooks().is_set(&self.terminal(), table), "{}", self.terminal());
    }

    fn runs(&self, event: &str, count: usize) -> Vec<Run> {
        self.wait(event, || {
            let mut runs = self.hooks().runs(None, 200).unwrap();
            runs.retain(|run| run.about.as_ref().unwrap().event.as_deref() == Some(event));
            let over = runs.iter().all(|run| run.end != End::Running);
            (runs.len() >= count && over).then_some(runs)
        })
    }

    fn wait<T>(&self, what: &str, mut look: impl FnMut() -> Option<T>) -> T {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(60) {
            if let Some(found) = look() {
                return found;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        let shown = self.command().args(["read", NAME]).output().unwrap();
        panic!("never came: {what}: {} {}", self.terminal(), String::from_utf8_lossy(&shown.stdout));
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = self.command().args(["server", "stop"]).output();
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

#[test]
fn a_hook_runs_and_goes_on_after_a_restart_of_core() {
    let Some(bin) = std::env::var_os("APOLLO_TEST_CORE") else { return };
    let folder = std::env::temp_dir().join(format!("apho-{}", std::process::id()));
    std::fs::create_dir_all(folder.join("my mod")).unwrap();
    let system = std::env::var("SystemRoot").unwrap();
    let world = World { core: PathBuf::from(bin).join("apollo-core.exe"), folder, system };
    let path = |name: &str| world.folder.join(name).display().to_string();
    let cmd = format!(r"{}\System32\cmd.exe", world.system);
    let hook = |event: &str, line: &str| Hook {
        event: event.to_owned(),
        place: 0,
        argv: [cmd.as_str(), "/d", "/c", line].map(str::to_owned).to_vec(),
    };
    let plugin = Plugin {
        id: "a".to_owned(),
        version: None,
        root: path("my mod"),
        config: path("data"),
        state: path("own"),
        bin: None,
        hooks: vec![
            hook("startup", "echo %APOLLO_PLUGIN_ID%"),
            hook("tab.created", "echo %APOLLO_PLUGIN_EVENT%/%APOLLO_TAB_ID%/%APOLLO_WORKSPACE_ID%"),
            hook("tab.closed", r"%SystemRoot%\System32\ping.exe -n 8 127.0.0.1 >nul & echo ends"),
        ],
    };
    let table = Table::of("tui", &[plugin], true);
    let note = |kind: &str, tab: &str| {
        let data = json!({"type": kind, "tab": {"tab_id": tab, "workspace_id": "w1"}});
        let event = Event { event: json!({"event": kind, "data": data}), context: None };
        assert_eq!(world.hooks().note("test 1", &[event], None).unwrap().len(), 1);
    };
    let created = |tab: &str| note("tab_created", tab);
    let said = |runs: Vec<Run>| -> Vec<_> { runs.iter().map(|run| run.stdout.text.trim().to_owned()).collect() };

    world.set(&table);
    assert_eq!(said(world.runs("startup", 1)), ["a"]);
    created("w1:t1");
    assert_eq!(said(world.runs("tab.created", 1)), ["tab.created/w1:t1/w1"]);

    // Core gives up a program that dies twice in 10 seconds.
    std::thread::sleep(Duration::from_secs(11));
    world.command().args(["server", "stop"]).output().unwrap();
    assert_eq!(said(world.runs("startup", 2)), ["a", "a"]);
    created("w1:t2");
    assert_eq!(said(world.runs("tab.created", 2)), ["tab.created/w1:t1/w1", "tab.created/w1:t2/w1"]);

    // The terminal of the script ends while a hook runs, and Windows ends all that began in it.
    note("tab_closed", "w1:t1");
    world.wait("a hook that runs", || {
        let runs = world.hooks().runs(None, 200).unwrap();
        runs.iter().any(|run| run.end == End::Running).then_some(())
    });
    std::thread::sleep(Duration::from_secs(1));
    world.command().args(["kill", NAME]).output().unwrap();
    world.set(&table);
    let runs = world.runs("tab.closed", 1);
    assert_eq!((runs.len(), runs[0].end, runs[0].stdout.text.trim()), (1, End::Code(0), "ends"));

    world.set(&Table::of("tui", &[], true));
    assert_eq!(world.terminal(), Value::Null);
    assert_eq!(world.hooks().hooks().unwrap(), []);
}
