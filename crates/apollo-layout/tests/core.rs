//! The layout in a real core: what a client does with it, and what core makes of its labels.
//!
//! `APOLLO_TEST_CORE=<folder with apollo-core>` turns it on.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use apollo_layout::{DOCUMENT, Intent, Layout, Side, Split, Spot, What, Writer, label_changes, start_labels};
use serde_json::{Value, json};

/// A core with a home, a session and a folder of its own.
struct World {
    folder: PathBuf,
    core: PathBuf,
}

impl World {
    /// `None`: no core to test with.
    fn new(name: &str) -> Option<Self> {
        let bin = PathBuf::from(std::env::var_os("APOLLO_TEST_CORE")?);
        // Short: the path of a socket has a limit.
        let folder = PathBuf::from(format!("/var/tmp/apla-{name}-{}", std::process::id()));
        for part in ["r", "c", "s"] {
            std::fs::create_dir_all(folder.join(part)).unwrap();
        }
        let private = std::os::unix::fs::PermissionsExt::from_mode(0o700);
        std::fs::set_permissions(folder.join("r"), private).unwrap();
        let world = Self { folder, core: bin.join("apollo-core") };
        assert!(world.command().args(["server", "start"]).output().unwrap().status.success());
        Some(world)
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.core);
        command
            .env_clear()
            .env("HOME", &self.folder)
            .env("SHELL", "/bin/sh")
            .env("LANG", "en_US.UTF-8")
            .env("XDG_CONFIG_HOME", self.folder.join("c"))
            .env("XDG_STATE_HOME", self.folder.join("s"))
            .env("XDG_RUNTIME_DIR", self.folder.join("r"))
            .env("APC_SESSION", "layout")
            .env("PATH", format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", self.core.parent().unwrap().display()))
            .current_dir(&self.folder);
        command
    }
}

impl Drop for World {
    fn drop(&mut self) {
        // Not `stop` alone: that parks what runs.
        let mut line = Line::new(self);
        for terminal in line.call("terminal.list", json!({}))["terminals"].as_array().into_iter().flatten() {
            line.call("terminal.kill", json!({"terminal": terminal["address"]}));
        }
        let _ = self.command().args(["server", "stop"]).output();
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

/// What a client does: it reads the layout, applies an intent, writes, and gives the labels.
struct Line {
    core: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Line {
    fn new(world: &World) -> Self {
        let mut core = world.command().arg("connect").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let (input, output) = (core.stdin.take().unwrap(), BufReader::new(core.stdout.take().unwrap()));
        Self { core, input, output }
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        writeln!(self.input, "{}", json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})).unwrap();
        let mut answer = String::new();
        self.output.read_line(&mut answer).unwrap();
        let mut answer: Value = serde_json::from_str(&answer).unwrap();
        assert!(answer["error"].is_null(), "{method}: {answer}");
        answer["result"].take()
    }

    fn read(&mut self) -> (Layout, Value) {
        let mut answer = self.call("doc.get", json!({"name": DOCUMENT}));
        (Layout::read(answer["value"].take()).unwrap(), answer["version"].take())
    }

    fn act(&mut self, intent: &Intent) -> Layout {
        let (before, version) = self.read();
        let done = before.apply(intent).unwrap();
        assert!(done.kill.is_empty(), "nothing ends");
        self.call("doc.set", json!({"name": DOCUMENT, "version": version, "value": done.layout}));
        for (terminal, labels) in label_changes(&before, &done.layout) {
            // An empty one is taken away.
            let labels: serde_json::Map<_, _> =
                labels.into_iter().map(|(name, value)| (name.into(), value.unwrap_or_default().into())).collect();
            self.call("terminal.label", json!({"terminal": terminal, "labels": labels}));
        }
        done.layout
    }

    /// An agent with this title, in a new tab. A program that only says that it is one.
    fn start(&mut self, op: &str, title: &str, to: Spot, by: &Writer) -> String {
        let content = serde_json::from_value(json!({"number": 0})).unwrap();
        let begun = self.act(&Intent::Begin { op: op.into(), content, to, by: by.clone(), now_ms: 1 });
        let says =
            format!("printf '\\033]2;{title}\\007'; apollo-core report working --app claude-code; exec sleep 600");
        let run = json!({"argv": ["sh", "-c", says], "labels": start_labels(&begun, op)});
        let terminal = self.call("terminal.run", run)["address"].as_str().unwrap().to_owned();
        self.act(&Intent::Started { op: op.into(), terminal: terminal.clone(), now_ms: 2 });
        terminal
    }

    /// Its process and its labels, once core calls it `name`.
    fn called(&mut self, terminal: &str, name: &str) -> (Value, Value) {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let record = self.call("terminal.get", json!({"terminal": terminal}));
            if record["names"]["agent"] == name {
                assert!(record["pid"].is_u64() && record["state"] == "live", "{record}");
                return (record["pid"].clone(), record["labels"].clone());
            }
            assert!(Instant::now() < end, "{terminal} is not {name}: {}", record["names"]);
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        let _ = self.core.kill();
        let _ = self.core.wait();
    }
}

#[test]
fn a_tab_goes_into_another_and_its_program_runs_on_under_its_name() {
    let Some(world) = World::new("merge") else { return };
    let mut line = Line::new(&world);
    let by = Writer::here("test");
    let shop: Spot = serde_json::from_value(json!({"new_workspace": {"cwd": "/", "name": "Shop"}})).unwrap();
    let first = line.start("op1", "Fix the login", shop, &by);
    let tab: Spot = serde_json::from_value(json!({"new_tab": {"workspace": "w1", "name": "Orders API"}})).unwrap();
    let second = line.start("op2", "Something", tab, &by);
    // Alone in its tab it is called after that.
    let (pid, labels) = line.called(&second, "Orders API");
    assert_eq!((&labels["apollo.tab-id"], &labels["apollo.given-tab"]), (&json!("w1:t2"), &json!("Orders API")));
    let (other, _) = line.called(&first, "Shop · Fix the login");

    let into = What::Tab("w1:t1".into());
    let merged =
        line.act(&Intent::MergeTab { tab: "w1:t2".into(), into, split: Split::Right, ratio: 0.5, before: false });
    assert_eq!(merged.workspaces[0].tabs.len(), 1);
    assert_eq!(Line::new(&world).read().0, merged, "what another client reads");
    // By its pane now: the tab has no name.
    let (same, labels) = line.called(&second, "Orders API");
    assert_eq!(same, pid, "the same program");
    for (name, value) in [("tab-id", "w1:t1"), ("order", "1.2"), ("given-pane", "Orders API"), ("pane", "w1:p2")] {
        assert_eq!(labels[format!("apollo.{name}")], value, "{name}");
    }
    assert!(labels["apollo.given-tab"].is_null(), "{labels}");
    assert_eq!(line.called(&first, "Shop · Fix the login").0, other);

    let pane = merged.pane_of(&second).unwrap();
    let stepped = line.act(&Intent::StepPane { pane, to: Side::Up, unseen: Vec::new() });
    let (same, labels) = line.called(&second, "Orders API");
    assert_eq!((same, &labels["apollo.order"]), (pid, &json!("1.1")));
    assert_eq!(Line::new(&world).read().0, stepped);
}
