//! The layout in a real core: what a client does with it, and what core makes of its labels.
//!
//! `APOLLO_TEST_CORE=<folder with apollo-core>` turns it on.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use apollo_layout::{
    DOCUMENT, Group, Intent, Layout, Named, Seen, Side, Source, Split, Spot, What, Writer, fits, join, joined,
    label_changes, late_names, leaving_labels, rename, repair, show, shown_panes, start_labels, view_id,
};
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
        world.run(&["server", "start"]);
        Some(world)
    }

    fn run(&self, args: &[&str]) {
        let done = self.command().args(args).output().unwrap();
        assert!(done.status.success(), "{args:?}: {}", String::from_utf8_lossy(&done.stderr));
    }

    /// The other core is the machine `devbox` of this one, until the file `down` is there.
    fn reach(&self, other: &Self) {
        let variables = other.command();
        let variables = variables.get_envs().filter_map(|(name, value)| Some((name.to_str()?, value?.to_str()?)));
        let variables: String = variables.map(|(name, value)| format!("{name}='{value}' ")).collect();
        let down = self.folder.join("down");
        let way = self.folder.join("way");
        let (down, lines) = (down.display(), self.folder.join("lines"));
        let script = format!(
            "#!/bin/sh\n[ -e {down} ] && exit 255\necho $$ >> {}\nexec env -i {variables}sh -c \"$1\"\n",
            lines.display()
        );
        std::fs::write(&way, script).unwrap();
        std::fs::set_permissions(&way, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        self.run(&["machine", "add", "--via", way.to_str().unwrap(), "--name", "devbox"]);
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

fn source(layout: &Layout) -> Source<'_> {
    Source { core: "", layout, fresh: true, now_ms: 0 }
}

/// Where the programs are seen that are not seen in their real panes.
fn seen(line: &mut Line, cores: &[String; 2]) -> Vec<((usize, String), (usize, String))> {
    let (here, devbox) = (line.read().0, line.read_on(Some("devbox")).0);
    let of = |at: usize, layout| Source { core: &cores[at], layout, fresh: true, now_ms: 0 };
    shown_panes(&[of(0, &here), of(1, &devbox)])
}

fn address(on: Option<&str>, terminal: &str) -> String {
    on.map_or_else(|| terminal.to_owned(), |on| format!("{on}/{terminal}"))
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
        self.read_on(None)
    }

    /// The document of this core, or of a machine.
    fn read_on(&mut self, on: Option<&str>) -> (Layout, Value) {
        let mut answer = self.call("doc.get", json!({"name": DOCUMENT, "on": on}));
        (Layout::read(answer["value"].take()).unwrap(), answer["version"].take())
    }

    fn act(&mut self, intent: &Intent) -> Layout {
        let (layout, kill) = self.act_on(None, intent);
        assert!(kill.is_empty(), "nothing ends");
        layout
    }

    fn act_on(&mut self, on: Option<&str>, intent: &Intent) -> (Layout, Vec<String>) {
        let (before, version) = self.read_on(on);
        let done = before.apply(intent).unwrap();
        self.label(on, leaving_labels(&before, &done.layout, 1));
        self.call("doc.set", json!({"name": DOCUMENT, "version": version, "value": done.layout, "on": on}));
        let changes = label_changes(&before, &done.layout);
        self.label(on, changes.into_iter().filter(|(terminal, _)| !done.kill.contains(terminal)).collect());
        for terminal in &done.kill {
            self.call("terminal.kill", json!({"terminal": address(on, terminal)}));
        }
        (done.layout, done.kill)
    }

    fn label(&mut self, on: Option<&str>, changes: Vec<(String, apollo_layout::Labels)>) {
        for (terminal, labels) in changes {
            // An empty one is taken away.
            let labels: serde_json::Map<_, _> =
                labels.into_iter().map(|(name, value)| (name.into(), value.unwrap_or_default().into())).collect();
            self.call("terminal.label", json!({"terminal": address(on, &terminal), "labels": labels}));
        }
    }

    fn start(&mut self, op: &str, title: &str, to: Spot, by: &Writer) -> String {
        self.start_on(None, op, title, to, by)
    }

    /// An agent with this title, in a new tab. A program that only says that it is one.
    fn start_on(&mut self, on: Option<&str>, op: &str, title: &str, to: Spot, by: &Writer) -> String {
        let content = serde_json::from_value(json!({"number": 0})).unwrap();
        let begin = Intent::Begin { op: op.into(), content, to, by: by.clone(), now_ms: 1 };
        let begun = self.act_on(on, &begin).0;
        let says =
            format!("printf '\\033]2;{title}\\007'; apollo-core report working --app claude-code; exec sleep 600");
        let run = json!({"argv": ["sh", "-c", says], "labels": start_labels(&begun, op), "on": on});
        let terminal = self.call("terminal.run", run)["address"].as_str().unwrap().to_owned();
        let own = terminal.rsplit('/').next().unwrap().to_owned();
        self.act_on(on, &Intent::Started { op: op.into(), terminal: own, now_ms: 2 });
        terminal
    }

    /// Both documents, and what a person sees of them.
    fn names(&mut self) -> Vec<(Option<String>, usize)> {
        let (here, devbox) = (self.read().0, self.read_on(Some("devbox")).0);
        let from = [&here, &devbox].map(|layout| source(layout));
        joined(&from).into_iter().map(|one| (one.name, one.parts.len())).collect()
    }

    /// Does for both documents what comes out for them.
    fn write_all(&mut self, writes: impl FnOnce(&[Source]) -> Vec<(usize, Intent)>) {
        let (here, devbox) = (self.read().0, self.read_on(Some("devbox")).0);
        for (at, intent) in writes(&[&here, &devbox].map(|layout| source(layout))) {
            self.act_on([None, Some("devbox")][at], &intent);
        }
    }

    /// What a client does that finds this one gone: it repairs, and ends what is left to end.
    fn repair_on(&mut self, on: &str, gone: &Writer) -> Vec<String> {
        let mut answer = self.call("doc.get", json!({"name": DOCUMENT, "on": on}));
        let layout = Layout::read(answer["value"].take()).unwrap();
        let records = self.call("terminal.list", json!({"on": on}));
        let live = records["terminals"].as_array().unwrap().iter().map(|one| {
            let id = one["address"].as_str().unwrap().rsplit('/').next().unwrap();
            json!({"id": id, "created_ms": one["created_ms"], "cwd": one["cwd"], "labels": one["labels"]})
        });
        let seen = json!({"live": live.collect::<Vec<_>>(), "now_ms": answer["now_ms"], "gone": [gone]});
        let repaired = repair(&layout, &serde_json::from_value(seen).unwrap());
        for terminal in &repaired.kill {
            self.call("terminal.kill", json!({"terminal": address(Some(on), terminal)}));
        }
        repaired.kill
    }

    fn state(&mut self, terminal: &str) -> Value {
        self.call("terminal.get", json!({"terminal": terminal}))["state"].clone()
    }

    /// Until the machine is in this state.
    fn machine(&mut self, state: &str) {
        let end = Instant::now() + Duration::from_secs(20);
        while self.call("machine.list", json!({}))["machines"][0]["state"] != state {
            assert!(Instant::now() < end, "devbox is not {state}");
            std::thread::sleep(Duration::from_millis(50));
        }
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

/// The line to the machine breaks, or can be made again.
fn cut(here: &World, line: &mut Line) {
    std::fs::write(here.folder.join("down"), "").unwrap();
    // Each noted itself. Most are over, and another program can have the number of one. Some shells stay,
    // with the line as their child.
    let list = Command::new("ps").args(["-axo", "pid=,ppid=,command="]).output().unwrap();
    let list = String::from_utf8_lossy(&list.stdout);
    let noted = std::fs::read_to_string(here.folder.join("lines")).unwrap();
    for one in list.lines().filter(|one| one.contains(" connect")) {
        let mut ids = one.split_whitespace();
        let (pid, parent) = (ids.next().unwrap(), ids.next().unwrap());
        if noted.lines().any(|line| line == pid || line == parent) {
            let _ = Command::new("kill").arg(pid).status();
        }
    }
    line.machine("unreachable");
}

fn mend(here: &World, line: &mut Line) {
    std::fs::remove_file(here.folder.join("down")).unwrap();
    line.call("machine.connect", json!({"machine": "devbox"}));
    line.machine("connected");
}

fn spot(to: Value) -> Spot {
    serde_json::from_value(to).unwrap()
}

#[test]
fn a_workspace_has_parts_on_two_machines() {
    // The other way round `here` would start the other core again while that is taken away.
    let (Some(devbox), Some(here)) = (World::new("devbox"), World::new("here")) else { return };
    here.reach(&devbox);
    let mut line = Line::new(&here);
    let by = Writer::here("test");
    let on = Some("devbox");
    let first = line.start("op1", "Fix the login", spot(json!({"new_workspace": {"cwd": "/", "name": "Shop"}})), &by);

    // A start on a machine without a part.
    let group: Group = serde_json::from_value(json!({"id": "g-00000000000000a1", "named_ms": 5})).unwrap();
    let marked = line.act(&Intent::Mark { workspace: "w1".into(), group }).workspaces[0].group().unwrap();
    let to = spot(json!({"new_workspace": {"cwd": "/", "name": "Shop", "group": marked}}));
    let orders = line.start_on(on, "op2", "Orders API", to, &by);
    assert_eq!(orders, "devbox/t1");
    let (pid, labels) = line.called(&orders, "Shop · Orders API");
    assert_eq!(labels["apollo.group"], marked.id.as_str());
    assert_eq!(line.names(), [(Some("Shop".into()), 2)]);

    // A workspace that was there joins, and one client doesn't know marks.
    let api = line.start_on(on, "op3", "Cart tests", spot(json!({"new_workspace": {"cwd": "/", "name": "cart"}})), &by);
    let docs = line.start("op4", "Write the guide", spot(json!({"new_workspace": {"cwd": "/", "name": "Docs"}})), &by);
    assert_eq!(line.names().len(), 3);
    line.write_all(|from| join(from, (0, "w2"), (1, "w2"), None, 7, 10).unwrap());
    assert_eq!(line.names(), [(Some("Shop".into()), 2), (Some("Docs".into()), 2)]);
    line.act_on(on, &Intent::Rename { what: What::Workspace("w2".into()), name: Some("Wiki".into()) });
    line.write_all(|from| late_names(from, 20));
    line.called(&api, "Wiki · Cart tests");
    line.called(&docs, "Wiki · Write the guide");
    line.act_on(on, &Intent::Group { workspace: "w2".into(), group: None });
    assert_eq!(line.names().len(), 3, "it left");
    assert!(line.called(&api, "Wiki · Cart tests").1["apollo.group"].is_null());

    // Another client finds the same, and nothing to repair.
    let mut other = Line::new(&here);
    let (layout, version) = other.read_on(on);
    let records = other.call("terminal.list", json!({"on": "devbox"}));
    let live = records["terminals"].as_array().unwrap().iter().map(|one| {
        let id = one["address"].as_str().unwrap().rsplit('/').next().unwrap();
        json!({"id": id, "created_ms": one["created_ms"], "cwd": one["cwd"], "labels": one["labels"]})
    });
    let seen: Seen = serde_json::from_value(json!({"live": live.collect::<Vec<_>>(), "now_ms": 3})).unwrap();
    assert!(fits(&layout, &seen), "{layout:#?}");
    assert_eq!(line.read_on(on).1, version);

    // devbox is away. A name that is given meanwhile gets there later.
    cut(&here, &mut line);
    let mine = line.read().0;
    for (_, intent) in rename(&[source(&mine)], &marked.id, Some("Market"), 30) {
        line.act(&intent);
    }
    mend(&here, &mut line);
    line.write_all(|from| late_names(from, 40));
    assert_eq!(line.called(&orders, "Market · Orders API").0, pid, "it ran on");

    // And a close reaches only the part that is here.
    cut(&here, &mut line);
    let close = |named: &[&str]| Intent::Close {
        what: What::Workspace("w1".into()),
        layout: None,
        named: Some(Named { programs: named.iter().map(|one| (*one).to_owned()).collect(), starts: Vec::new() }),
        by: by.clone(),
        now_ms: 50,
    };
    assert!(line.read().0.apply(&close(&[])).is_err(), "the question did not name it");
    assert_eq!(line.act_on(None, &close(&[&first])).1, std::slice::from_ref(&first));
    mend(&here, &mut line);
    assert_eq!(line.called(&orders, "Market · Orders API").0, pid);
    assert_eq!(line.names()[1], (Some("Market".into()), 1));
}

#[test]
fn a_helper_on_another_machine_ends_with_its_starter_or_shows_that_it_is_gone() {
    let (Some(devbox), Some(here)) = (World::new("helper"), World::new("starter")) else { return };
    here.reach(&devbox);
    let mut line = Line::new(&here);
    let mark = json!({"apollo.group": "g-00000000000000a1"});
    for restarts in [false, true] {
        let name = |role: &str| format!("{role}{}", u8::from(restarts));
        let (helper, tab) = (name("helper"), name("tab"));
        let run = |name: &str| format!("apollo-core run --bg --on devbox --name {name} -- sleep 600 >/dev/null; ");
        let starts = run(&helper) + &run(&tab) + "exec sleep 600";
        let starter = line.call("terminal.run", json!({"argv": ["sh", "-c", starts], "name": name("starter")}));
        let starter = starter["address"].as_str().unwrap().to_owned();
        let on_devbox = |name: &str| format!("devbox/{name}");
        let end = Instant::now() + Duration::from_secs(20);
        while line.call("terminal.list", json!({}))["terminals"]
            .as_array()
            .unwrap()
            .iter()
            .all(|one| one["name"] != tab)
        {
            assert!(Instant::now() < end, "its helpers are not there");
            std::thread::sleep(Duration::from_millis(50));
        }
        for name in [&helper, &tab] {
            line.call("terminal.label", json!({"terminal": on_devbox(name), "labels": mark}));
            let record = line.call("terminal.get", json!({"terminal": on_devbox(name)}));
            assert_eq!(record["parent"], starter.as_str());
        }
        // A person keeps one as a tab.
        line.call("terminal.keep", json!({"terminal": on_devbox(&tab), "outlive_parent": true}));
        cut(&here, &mut line);
        line.call("terminal.kill", json!({"terminal": starter}));
        if restarts {
            here.run(&["server", "restart"]);
            line = Line::new(&here);
        }
        mend(&here, &mut line);
        let end = Instant::now() + Duration::from_secs(10);
        while !restarts && line.state(&on_devbox(&helper)) == "live" {
            assert!(Instant::now() < end, "it did not hear that its starter ended");
            std::thread::sleep(Duration::from_millis(50));
        }
        // Core forgot what devbox should hear. So it runs on, and its starter is no more.
        assert_eq!(line.state(&on_devbox(&helper)), if restarts { "live" } else { "finished" });
        assert_eq!(line.state(&on_devbox(&tab)), "live");
        let record = line.call("terminal.get", json!({"terminal": on_devbox(&tab)}));
        assert_eq!((&record["parent"], &record["labels"]["apollo.group"]), (&json!(starter), &mark["apollo.group"]));
        // Keep as a tab, after a restart for the one whose starter is gone. And close the other one.
        let (tab, other) = if restarts { (&helper, &tab) } else { (&tab, &helper) };
        line.call("terminal.keep", json!({"terminal": on_devbox(tab), "outlive_parent": true}));
        let record = line.call("terminal.get", json!({"terminal": on_devbox(tab)}));
        let (own, pid) = (record["address"].as_str().unwrap().rsplit('/').next().unwrap(), &record["pid"]);
        let group: Group = serde_json::from_value(json!({"id": mark["apollo.group"], "name": "Shop"})).unwrap();
        let to = spot(json!({"new_workspace": {"cwd": "/", "name": "Shop", "group": group}}));
        let content = serde_json::from_value(json!({"number": 0})).unwrap();
        line.act_on(Some("devbox"), &Intent::Adopt { terminal: own.to_owned(), content, to });
        let (same, labels) = line.called(&on_devbox(tab), tab);
        assert_eq!((&same, &labels["apollo.group"]), (pid, &mark["apollo.group"]));
        line.call("terminal.kill", json!({"terminal": on_devbox(other)}));
        assert_eq!((line.state(&on_devbox(tab)), line.state(&on_devbox(other))), (json!("live"), json!("finished")));
        let all = line.call("terminal.list", json!({}));
        assert!(all["terminals"].as_array().unwrap().iter().all(|one| one["address"] != starter.as_str()));
    }
}

#[test]
fn a_tab_has_programs_of_two_machines() {
    let (Some(devbox), Some(here)) = (World::new("there"), World::new("mixed")) else { return };
    here.reach(&devbox);
    let mut line = Line::new(&here);
    let by = Writer::here("test");
    let on = Some("devbox");
    let cores = [&here, &devbox].map(|world| {
        let status = Line::new(world).call("server.status", json!({}));
        status["core"]["id"].as_str().unwrap().to_owned()
    });
    let shop = || spot(json!({"new_workspace": {"cwd": "/", "name": "Shop"}}));
    let first = line.start("op1", "Fix the login", shop(), &by);
    let orders = line.start_on(on, "op2", "Orders API", shop(), &by);
    let (pid, labels) = line.called(&orders, "Shop · Orders API");

    // It is seen beside the one that is here: a pane without a program, then the switch.
    let beside = spot(json!({"beside": {"pane": "w1:p1", "split": "right", "ratio": 0.5}}));
    let (mine, others) = (line.read().0, line.read_on(on).0);
    let of = |at: usize, layout| Source { core: &cores[at], layout, fresh: true, now_ms: 1 };
    let writes = show(&[of(0, &mine), of(1, &others)], (1, "w1:p1"), (0, beside), 7).unwrap();
    for (at, intent) in &writes {
        assert!(seen(&mut line, &cores).is_empty());
        line.act_on([None, on][*at], intent);
    }
    let there = [((1, "w1:p1".to_owned()), (0, "w1:p2".to_owned()))];
    assert_eq!(seen(&mut line, &cores), there);
    assert_eq!(line.called(&orders, "Shop · Orders API"), (pid, labels), "the same program and name");

    // Both cores start again, and another client comes.
    drop(line);
    here.run(&["server", "restart"]);
    devbox.run(&["server", "restart"]);
    let mut line = Line::new(&here);
    line.call("machine.connect", json!({"machine": "devbox"}));
    line.machine("connected");
    assert_eq!(seen(&mut line, &cores), there);
    line.called(&orders, "Shop · Orders API");

    // A person closes it, and the line breaks when that is written and the program still runs. Nobody
    // sends the close again: what is written says enough.
    let named = Some(Named { programs: vec!["t1".into()], starts: Vec::new() });
    let close = Intent::Close { what: What::Pane("w1:p1".into()), layout: None, named, by: by.clone(), now_ms: 1 };
    let (mut layout, version) = line.read_on(on);
    layout = layout.apply(&close).unwrap().layout;
    let mark = layout.mark(7);
    line.call("doc.set", json!({"name": DOCUMENT, "version": version, "value": layout, "on": on}));
    cut(&here, &mut line);
    mend(&here, &mut line);
    assert!(line.read_on(on).0.has_mark(&mark) && line.state(&orders) == "live");
    assert_eq!(line.repair_on("devbox", &by), ["t1"]);
    assert!(seen(&mut line, &cores).is_empty());
    line.act(&Intent::Hide { view: view_id(7) });
    assert_eq!(line.state(&first), "live");
}
