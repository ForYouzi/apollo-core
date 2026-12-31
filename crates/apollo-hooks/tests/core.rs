//! Hooks in a real core, with two clients that are only a name each. No program of Apollo is needed.
//!
//! `APOLLO_TEST_CORE=<folder with apollo-core>` turns it on.
#![cfg(unix)]

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use apollo_hooks::manifest::{self, Hook, Os};
use apollo_hooks::{Again, Core, DOCUMENT, End, Error, Event, FAILED, Hooks, NAME, Plugin, Run, TOLD, Table};
use serde_json::{Value, json};

/// A connection to a core of its own, with a home, a session and a folder of its own.
struct World {
    folder: PathBuf,
    core: PathBuf,
    line: RefCell<Option<(Child, ChildStdin, BufReader<ChildStdout>)>>,
}

impl Core for World {
    fn ask(&self, method: &str, params: Value, _: Duration) -> Result<Value, Error> {
        let mut line = self.line.borrow_mut();
        let (_, input, output) = line.get_or_insert_with(|| {
            let mut core = self.command();
            core.arg("connect").stdin(Stdio::piped()).stdout(Stdio::piped());
            let mut core = core.spawn().unwrap();
            let (input, output) = (core.stdin.take().unwrap(), core.stdout.take().unwrap());
            (core, input, BufReader::new(output))
        });
        let failed = |error: std::io::Error| Error::new(FAILED, error.to_string());
        writeln!(input, "{}", json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
            .map_err(failed)?;
        let mut answer = String::new();
        output.read_line(&mut answer).map_err(failed)?;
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
    /// `None`: no core to test with.
    fn new(name: &str) -> Option<Self> {
        let bin = PathBuf::from(std::env::var_os("APOLLO_TEST_CORE")?);
        // Short: the path of a socket has a limit. With a space, as many people have one in theirs.
        let folder = PathBuf::from(format!("/var/tmp/apho {name}-{}", std::process::id()));
        for part in ["r", "c", "s", "mods"] {
            std::fs::create_dir_all(folder.join(part)).unwrap();
        }
        let private = std::os::unix::fs::PermissionsExt::from_mode(0o700);
        std::fs::set_permissions(folder.join("r"), private).unwrap();
        Some(Self { folder, core: bin.join("apollo-core"), line: RefCell::new(None) })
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
            .env("APC_SESSION", "hooks")
            .env("PATH", format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", self.core.parent().unwrap().display()))
            .current_dir(&self.folder);
        command
    }

    fn hooks<'a>(&'a self, client: &'a str) -> Hooks<'a> {
        Hooks { core: self, client, windows: None }
    }

    fn path(&self, path: &str) -> String {
        self.folder.join(path).display().to_string()
    }

    /// The table of a client with these plugins, each an id and hooks: an event and what `sh` runs.
    fn table(&self, client: &str, plugins: &[(&str, &[(&str, &str)])]) -> Table {
        let os = if cfg!(target_os = "macos") { Os::Macos } else { Os::Linux };
        let plugins: Vec<_> = plugins
            .iter()
            .map(|(id, hooks)| {
                let root = self.path(&format!("mods/{client} {id}"));
                std::fs::create_dir_all(&root).unwrap();
                let mut text = format!("id = \"{id}\"\n");
                for (event, line) in *hooks {
                    let words = json!(["sh", "-c", line]);
                    if *event == "startup" {
                        text += &format!("[[startup]]\ncommand = {words}\n");
                    } else {
                        text += &format!("[[events]]\non = \"{event}\"\ncommand = {words}\n");
                    }
                }
                let hooks = manifest::read(&text, "test", id, os).unwrap().hooks;
                Plugin {
                    id: (*id).to_owned(),
                    version: None,
                    config: self.path(&format!("data/{client}/{id}")),
                    state: self.path(&format!("state/{client}/{id}")),
                    root,
                    bin: None,
                    hooks,
                }
            })
            .collect();
        Table::of(client, &plugins, false)
    }

    fn set(&self, client: &str, plugins: &[(&str, &[(&str, &str)])]) {
        let table = self.table(client, plugins);
        self.hooks(client).set(|| Ok(table.clone())).unwrap();
        assert!(self.hooks(client).is_set(&self.terminal(), &table));
    }

    fn terminal(&self) -> Value {
        self.ask("terminal.get", json!({"terminal": NAME}), Duration::ZERO).unwrap_or_default()
    }

    /// The runs of hooks for an event, once there are so many of them and they are over.
    fn runs(&self, event: &str, count: usize) -> Vec<Run> {
        wait(event, || {
            let mut runs = self.hooks("tui").runs(None, 200).unwrap();
            runs.retain(|run| run.about.as_ref().unwrap().event.as_deref() == Some(event));
            let over = runs.iter().all(|run| run.end != End::Running);
            (runs.len() >= count && over).then_some(runs)
        })
    }

    fn document(&self) -> Value {
        self.ask("doc.get", json!({"name": DOCUMENT}), Duration::ZERO).unwrap()["value"].take()
    }

    /// What the script told.
    fn told(&self) -> Value {
        self.ask("doc.get", json!({"name": TOLD}), Duration::ZERO).unwrap()["value"].take()
    }

    fn version(&self) -> Value {
        self.ask("doc.get", json!({"name": DOCUMENT}), Duration::ZERO).unwrap()["version"].take()
    }

    fn stop(&self) {
        *self.line.borrow_mut() = None;
        self.command().args(["server", "stop"]).output().unwrap();
    }
}

impl Drop for World {
    fn drop(&mut self) {
        self.stop();
        if std::thread::panicking() && std::env::var_os("APOLLO_TEST_KEEP").is_some() {
            return;
        }
        std::fs::remove_dir_all(&self.folder).unwrap();
    }
}

fn wait<T>(what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(30) {
        if let Some(found) = look() {
            return found;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("never came: {what}");
}

fn tab_created(tab: &str) -> Event {
    let data = json!({"type": "tab_created", "tab": {"tab_id": tab, "workspace_id": "w1"}});
    Event { event: json!({"event": "tab_created", "data": data}), context: None }
}

/// Long enough for something that comes twice to be seen.
const QUIET: Duration = Duration::from_secs(2);

#[test]
fn hooks_run_once_for_what_clients_do() {
    let Some(world) = World::new("once") else { return };
    let say = "echo $APOLLO_PLUGIN_EVENT $APOLLO_TAB_ID $APOLLO_PLUGIN_ID";
    // The first time that a client comes to this core: the session begins for it.
    world.set("tui", &[("a.One", &[("startup", say), ("tab.created", say)])]);
    assert_eq!(world.runs("startup", 1)[0].stdout.text, "startup a.One\n");
    world.set("app", &[("b", &[("tab.created", "echo \"$APOLLO_PLUGIN_EVENT_JSON\"; echo \"$APOLLO_PLUGIN_ROOT\"")])]);

    let app = world.hooks("app");
    let started = Instant::now();
    // Nobody wants to hear the second one.
    let mut closed = tab_created("w1:t1");
    closed.event["event"] = json!("tab_closed");
    assert_eq!(app.note("app 1", &[tab_created("w1:t1"), closed], None).unwrap().len(), 1);
    let runs = world.runs("tab.created", 2);
    eprintln!("both hooks were over after {:?}", started.elapsed());
    let mut said: Vec<_> = runs.iter().map(|run| run.stdout.text.clone()).collect();
    said.sort();
    assert_eq!(said[0], "tab.created w1:t1 a.One\n");
    let event = json!({"event": "tab_created", "data": tab_created("w1:t1").event["data"]});
    let (first, second) = said[1].split_once('\n').unwrap();
    assert_eq!(serde_json::from_str::<Value>(first).unwrap(), event);
    assert_eq!(second.trim_end(), world.path("mods/app b"));

    // A change of the layout that is not written has no hooks, and one that is has them at once.
    let tui = world.hooks("tui");
    let lost = tui.note("tui-1", &[tab_created("w1:t2")], Some(1)).unwrap();
    let written = tui.note("tui-1", &[tab_created("w1:t3")], Some(1)).unwrap();
    tui.forget(&lost).unwrap();
    std::thread::sleep(QUIET);
    assert_eq!(world.runs("tab.created", 2).len(), 2);
    tui.happened(&written).unwrap();
    world.runs("tab.created", 4);

    // This client dies in between. The layout says that one of the two happened.
    let layout = json!({"name": "apollo.layout", "version": 0, "value": {"workspaces": []}});
    world.ask("doc.set", layout, Duration::ZERO).unwrap();
    tui.note("tui-2", &[tab_created("w1:t4")], Some(1)).unwrap();
    tui.note("tui-2", &[tab_created("w1:t5")], Some(2)).unwrap();
    // The script looks every 15 seconds, and after 10 it counts.
    wait("nothing waits", || {
        let over = world.told()["over"].as_array().unwrap().clone();
        world.document()["waiting"].as_object().unwrap().keys().all(|id| over.contains(&json!(id))).then_some(())
    });
    // Whoever notes the next one removes them.
    std::thread::sleep(QUIET);
    let tabs: Vec<_> = world.runs("tab.created", 6).iter().map(|run| run.stdout.text.clone()).collect();
    assert_eq!(tabs.len(), 6);
    assert!(tabs.iter().any(|text| text.contains("w1:t4")) && !tabs.iter().any(|text| text.contains("w1:t5")));
    assert_eq!(world.runs("startup", 1).len(), 1);
    tui.note("tui-3", &[tab_created("w1:t6")], None).unwrap();
    assert_eq!(world.document()["waiting"].as_object().unwrap().len(), 1);
}

#[test]
fn two_clients_have_their_own_hooks_and_the_newest_of_the_same_one_runs() {
    let Some(world) = World::new("two") else { return };
    let hooks = |client: &str| {
        let hooks = world.hooks(client).hooks().unwrap();
        let hooks = hooks.into_iter().map(|one| (one.hook.client, one.hook.plugin, one.instead));
        hooks.collect::<Vec<_>>()
    };
    let hook = |client: &str, plugin: &str| (client.to_owned(), plugin.to_owned(), None);
    world.set(
        "tui",
        &[("a", &[("tab.created", "echo old"), ("tab.created", "echo old2")]), ("c", &[("tab.closed", "true")])],
    );
    world.set("app", &[("a", &[("tab.created", "echo new")])]);
    let replaced = ("tui".to_owned(), "a".to_owned(), Some("app".to_owned()));
    assert_eq!(hooks("tui"), [hook("app", "a"), replaced.clone(), replaced, hook("tui", "c")]);
    assert_eq!(world.document()["wants"], json!(["tab.closed", "tab.created"]));
    let terminal = world.terminal()["address"].clone();
    world.hooks("tui").note("x", &[tab_created("w1:t1")], None).unwrap();
    std::thread::sleep(QUIET);
    let runs = world.runs("tab.created", 1);
    assert_eq!((runs.len(), runs[0].stdout.text.as_str()), (1, "new\n"));

    // One takes only its own away.
    world.set("app", &[]);
    assert_eq!(hooks("app"), [hook("tui", "a"), hook("tui", "a"), hook("tui", "c")]);
    assert_eq!(world.terminal()["address"], terminal, "it is the same all the time");
    world.hooks("app").note("x", &[tab_created("w1:t2")], None).unwrap();
    world.runs("tab.created", 3);
    world.set("tui", &[]);
    assert_eq!(world.terminal(), Value::Null);
    assert_eq!(hooks("tui"), []);
    assert_eq!(world.hooks("tui").note("x", &[tab_created("w1:t3")], None).unwrap(), Vec::<String>::new());
    assert_eq!(world.runs("tab.created", 3).len(), 3, "what ran stays in the list");
}

#[test]
fn nothing_is_left_when_nothing_ran() {
    let Some(world) = World::new("gone") else { return };
    world.set("app", &[("a", &[("tab.created", "true")])]);
    let folder = world.folder.join("s/apollo.hooks");
    assert!(folder.exists());
    world.set("app", &[]);
    assert!(!folder.exists());
    assert!(Path::new(&world.path("mods/app a")).exists());
}

#[test]
fn many_clients_that_set_at_once_all_have_their_hooks() {
    let Some(world) = World::new("many") else { return };
    // The first call starts core.
    world.terminal();
    let names: Vec<_> = (0..6).map(|number| format!("c{number}")).collect();
    std::thread::scope(|scope| {
        for name in &names {
            let world = World { folder: world.folder.clone(), core: world.core.clone(), line: RefCell::new(None) };
            scope.spawn(move || {
                world.set(name, &[(name, &[("tab.created", "true")])]);
                // Only the first one removes the folder.
                std::mem::forget(world);
            });
        }
    });
    let mut listed: Vec<_> = world.hooks("tui").hooks().unwrap().into_iter().map(|one| one.hook.client).collect();
    listed.sort();
    assert_eq!(listed, names);
    world.hooks("tui").note("x", &[tab_created("w1:t1")], None).unwrap();
    std::thread::sleep(QUIET);
    assert_eq!(world.runs("tab.created", 6).len(), 6);
}

#[test]
fn a_script_or_a_core_that_dies_loses_nothing() {
    let Some(world) = World::new("dies") else { return };
    let say = "echo $APOLLO_TAB_ID $APOLLO_PANE_ID $APC_TERMINAL_ID";
    world.set("tui", &[("a", &[("startup", "true"), ("tab.created", say), ("pane.exited", say)])]);
    world.runs("startup", 1);
    let layout = json!({"workspaces": [{"id": "w1", "cwd": "/", "tabs": [{"id": "w1:t1", "panes": {"w1:p1": {}}}]}]});
    world.ask("doc.set", json!({"name": "apollo.layout", "version": 0, "value": layout}), Duration::ZERO).unwrap();

    // The end of a program comes from core, and one that a person ended is no news.
    let run = |labels: Value| {
        let run = json!({"argv": ["sleep", "100"], "labels": labels});
        world.ask("terminal.run", run, Duration::ZERO).unwrap()
    };
    let pane = run(json!({"apollo.pane": "w1:p1"}));
    let other = run(json!({"apollo.pane": "w1:p2"}));
    wait("the script knows them", || {
        let kill = json!({"terminal": other["address"]});
        world.ask("terminal.kill", kill, Duration::ZERO).ok()
    });
    let end = |pid: &Value| {
        let pid = pid.as_u64().unwrap().to_string();
        assert!(Command::new("kill").args(["-9", &pid]).status().unwrap().success());
    };
    std::thread::sleep(QUIET);
    end(&pane["pid"]);
    let said = format!("w1:t1 w1:p1 {}\n", pane["address"].as_str().unwrap());
    assert_eq!(world.runs("pane.exited", 1)[0].stdout.text, said);

    let before = world.terminal();
    end(&before["pid"]);
    let noted = world.hooks("app").note("x", &[tab_created("w1:t1")], None).unwrap();
    assert_eq!(noted.len(), 1);
    assert_eq!(world.runs("tab.created", 1)[0].stdout.text, "w1:t1\n");

    // Core gives up a program that dies twice in 10 seconds, and starts a shell there. A client that
    // comes finds that and starts the script again. With a new core and no other program a new
    // session begins.
    world.stop();
    let table = world.table("tui", &[("a", &[("startup", "true"), ("tab.created", say), ("pane.exited", say)])]);
    wait("core started a shell", || world.terminal()["foreground"].is_object().then_some(()));
    assert!(!world.hooks("tui").is_set(&world.terminal(), &table));
    world.hooks("tui").set(|| Ok(table.clone())).unwrap();
    world.runs("startup", 2);
    world.hooks("app").note("x", &[tab_created("w1:t2")], None).unwrap();
    world.runs("tab.created", 2);
    std::thread::sleep(QUIET);
    assert_eq!((world.runs("startup", 2).len(), world.runs("tab.created", 2).len()), (2, 2));
    assert_eq!(world.runs("pane.exited", 1).len(), 1);
}

#[test]
fn hooks_hear_what_an_agent_does_and_how_it_is_shown() {
    let Some(world) = World::new("agent") else { return };
    let say = "echo \"$APOLLO_PLUGIN_EVENT_JSON\"";
    world.set("tui", &[("a", &[("pane.agent_detected", say), ("pane.agent_status_changed", say)])]);
    let run = json!({"argv": ["sleep", "100"], "labels": {"apollo.pane": "w1:p1"}});
    let terminal = world.ask("terminal.run", run, Duration::ZERO).unwrap()["address"].clone();
    // How it is at the beginning is no news.
    wait("the script looked", || world.told()["agents"].is_object().then_some(()));
    let report = |state: &str| {
        let report = json!({"terminal": terminal, "state": state, "app": "claude"});
        world.ask("terminal.report", report, Duration::ZERO).unwrap();
    };
    report("working");
    let said = |event: &str, count: usize| {
        let runs = world.runs(event, count);
        let said = runs.iter().map(|run| serde_json::from_str::<Value>(&run.stdout.text).unwrap()["data"].take());
        said.collect::<Vec<_>>()
    };
    let detected = json!({"type": "pane_agent_detected", "pane_id": "w1:p1", "workspace_id": "w1", "agent": "claude"});
    assert_eq!(said("pane.agent_detected", 1), [detected]);
    let changed = |state: &str, title: Option<&str>| {
        let mut changed = json!({
            "type": "pane_agent_status_changed", "pane_id": "w1:p1", "workspace_id": "w1",
            "agent": "claude", "agent_status": state,
        });
        if let Some(title) = title {
            changed["title"] = json!(title);
        }
        changed
    };
    assert_eq!(said("pane.agent_status_changed", 1), [changed("working", None)]);

    // Two processes find out the title. One of them tells it.
    let id = terminal.as_str().unwrap();
    let event = json!({"event": "pane_agent_status_changed", "data": changed("working", Some("tests"))});
    let event = || Some(Event { event: event.clone(), context: None });
    let shown = json!({"title": "tests"});
    assert!(world.hooks("tui").show("x-1", id, shown.clone(), event()).unwrap());
    assert!(!world.hooks("tui").show("x-2", id, shown, event()).unwrap());
    assert_eq!(said("pane.agent_status_changed", 2)[1], changed("working", Some("tests")));
    report("blocked");
    assert_eq!(said("pane.agent_status_changed", 3)[2], changed("blocked", Some("tests")));
    std::thread::sleep(QUIET);
    assert_eq!((said("pane.agent_detected", 1).len(), said("pane.agent_status_changed", 3).len()), (1, 3));
}

/// One plugin, called as its client.
fn argv_table(client: &str, world: &World, hooks: &[(&str, &[&str])]) -> Table {
    let hook = |(place, (event, argv)): (usize, &(&str, &[&str]))| Hook {
        event: (*event).to_owned(),
        place,
        argv: argv.iter().map(|word| (*word).to_owned()).collect(),
    };
    let plugin = Plugin {
        id: client.to_owned(),
        version: None,
        root: world.path("mods"),
        config: world.path("data"),
        state: world.path("own"),
        bin: None,
        hooks: hooks.iter().enumerate().map(hook).collect(),
    };
    Table::of(client, &[plugin], false)
}

/// The script has functions with these names, and the shell has some of its own.
#[test]
fn a_command_is_always_a_program() {
    let Some(world) = World::new("program") else { return };
    let names = ["start", "logs", "tables", "tell", "hear", "carry", "forget", "type"];
    let mut hooks: Vec<(&str, &[&str])> =
        names.iter().map(|name| ("tab.created", std::slice::from_ref(name))).collect();
    hooks.push(("tab.created", &["echo", "a\\tb"]));
    hooks.push(("tab.created", &["-a", "x", "echo"]));
    let table = argv_table("tui", &world, &hooks);
    world.hooks("tui").set(|| Ok(table.clone())).unwrap();
    world.hooks("tui").note("x", &[tab_created("w1:t1")], None).unwrap();
    let runs = world.runs("tab.created", names.len() + 2);
    for run in runs {
        let argv = &run.about.as_ref().unwrap().argv;
        if argv[0] == "echo" {
            assert_eq!((run.end, run.stdout.text.as_str()), (End::Code(0), "a\\tb\n"));
        } else if argv[0] != "type" {
            assert_eq!((run.end, run.stdout.text.as_str()), (End::Code(127), ""), "{argv:?}");
        }
    }
}

#[test]
fn an_event_that_nobody_knows_stops_no_other() {
    let Some(world) = World::new("unknown") else { return };
    let echo: &[&str] = &["echo", "ran"];
    let table =
        argv_table("tui", &world, &[("a\"b", echo), ("a\\", echo), ("tab.painted", echo), ("tab.created", echo)]);
    world.hooks("tui").set(|| Ok(table.clone())).unwrap();
    // A newer client can write one that this script doesn't know.
    let file = format!("{}/s/apollo.hooks/sessions/hooks/tables/newer", world.folder.display());
    let text =
        "# 5\nhook 'c\"d' 'n' 'n-0' '/' '/' '/' '' '{}' 'true'\nhook 'e\\' 'n' 'n-0' '/' '/' '/' '' '{}' 'true'\n";
    std::fs::write(file, text).unwrap();
    world
        .ask(
            "doc.set",
            json!({"name": DOCUMENT, "ephemeral": true, "value": null, "version": world.version()}),
            Duration::ZERO,
        )
        .unwrap();
    world.command().args(["kill", NAME]).output().unwrap();
    world.hooks("tui").set(|| Ok(table.clone())).unwrap();
    world.hooks("tui").note("x", &[tab_created("w1:t1")], None).unwrap();
    assert_eq!(world.runs("tab.created", 1)[0].stdout.text, "ran\n");
}

/// A client ends the terminal of an agent and notes something at the same time.
#[test]
fn a_change_beside_the_news_of_a_terminal_is_heard() {
    let Some(world) = World::new("beside") else { return };
    world.set("tui", &[("a", &[("tab.created", "echo $APOLLO_TAB_ID")])]);
    let say = |method: &str, params: Value| world.ask(method, params, Duration::ZERO).unwrap();
    for round in 0..12 {
        let run = json!({"argv": ["sleep", "100"], "labels": {"apollo.pane": "w1:p1"}});
        let terminal = say("terminal.run", run)["address"].clone();
        say("terminal.report", json!({"terminal": terminal, "state": "working", "app": "claude"}));
        wait("the script knows the agent", || {
            world.told()["agents"][terminal.as_str().unwrap()].is_object().then_some(())
        });
        say("terminal.kill", json!({"terminal": terminal}));
        std::thread::sleep(Duration::from_millis(round * 4));
        world.hooks("tui").note("x", &[tab_created(&format!("w1:t{round}"))], None).unwrap();
        world.runs("tab.created", round as usize + 1);
    }
}

/// Both looked before either wrote.
#[test]
fn hooks_that_two_clients_set_at_once_are_all_wanted() {
    let Some(world) = World::new("both") else { return };
    let (tui, app) = (world.hooks("tui"), world.hooks("app"));
    let table = |client: &str, events: &[&'static str]| {
        let hooks: Vec<(&str, &[&str])> = events.iter().map(|event| (*event, &["true"] as &[&str])).collect();
        argv_table(client, &world, &hooks)
    };
    let first = table("tui", &["tab.created", "tab.closed"]);
    tui.set(|| Ok(first.clone())).unwrap();
    let (less, new) = (table("tui", &["tab.closed"]), table("app", &["tab.created"]));
    let seen = (tui.look().unwrap(), app.look().unwrap());
    let plans = (tui.plan(&seen.0, &less, true).unwrap(), app.plan(&seen.1, &new, true).unwrap());
    // Whoever is not done looks and plans again.
    if app.carry_out(plans.1).unwrap() == Again::Look {
        app.set(|| Ok(new.clone())).unwrap();
    }
    if tui.carry_out(plans.0).unwrap() == Again::Look {
        tui.set(|| Ok(less.clone())).unwrap();
    }
    assert_eq!(world.document()["wants"], json!(["tab.closed", "tab.created"]));
}

#[test]
fn hooks_hear_what_happened_while_core_was_away() {
    let Some(world) = World::new("away") else { return };
    world.set("tui", &[("a", &[("tab.created", "echo $APOLLO_TAB_ID"), ("pane.exited", "echo $APOLLO_PANE_ID")])]);
    let ask = |method: &str, params: Value| world.ask(method, params, Duration::ZERO).unwrap();
    let run = json!({"argv": ["sh", "-c", "while [ ! -e go ]; do sleep 0.1; done"], "cwd": world.folder, "labels": {"apollo.pane": "w1:p1"}});
    let terminal = ask("terminal.run", run)["address"].clone();
    let layout = json!({"workspaces": [{"id": "w1", "cwd": "/", "tabs": [{"id": "w1:t1", "panes": {"w1:p1": {"terminal": terminal}}}]}]});
    ask("doc.set", json!({"name": "apollo.layout", "version": 0, "value": layout}));
    wait("the script looked", || world.told()["agents"].is_object().then_some(()));
    std::thread::sleep(QUIET);
    // Core restarts and its programs live on. One ends before the script is back.
    let pid = ask("server.status", json!({}))["pid"].as_u64().unwrap().to_string();
    *world.line.borrow_mut() = None;
    assert!(Command::new("kill").args(["-9", &pid]).status().unwrap().success());
    std::fs::write(world.folder.join("go"), "").unwrap();
    std::thread::sleep(Duration::from_millis(300));
    world.terminal();
    let started = Instant::now();
    world.hooks("tui").note("x", &[tab_created("w1:t2")], None).unwrap();
    world.runs("tab.created", 1);
    assert!(started.elapsed() < Duration::from_secs(8), "{:?}", started.elapsed());
    world.runs("pane.exited", 1);
    std::thread::sleep(QUIET);
    assert_eq!(world.runs("pane.exited", 1).len(), 1);
}

#[test]
fn a_script_that_another_client_removes_comes_back() {
    let Some(world) = World::new("back") else { return };
    let table = |client: &str| argv_table(client, &world, &[("tab.created", &["true"])]);
    for round in 0..6 {
        world.hooks("app").set(|| Ok(table("app"))).unwrap();
        std::thread::scope(|scope| {
            let new = |client: &'static str, table: Table| {
                let line = World { folder: world.folder.clone(), core: world.core.clone(), line: RefCell::new(None) };
                scope.spawn(move || {
                    line.hooks(client).set(|| Ok(table.clone())).unwrap();
                    std::mem::forget(line);
                });
            };
            new("app", Table::of("app", &[], false));
            new("tui", table("tui"));
        });
        let id = format!("w1:t{round}");
        world.hooks("tui").note("x", &[tab_created(&id)], None).unwrap();
        world.runs("tab.created", round + 1);
        world.hooks("tui").set(|| Ok(Table::of("tui", &[], false))).unwrap();
    }
}

/// A client that comes while another one looks at what is there: what that one saw is old then.
#[test]
fn a_client_never_takes_the_hooks_of_another_away() {
    struct Slow<'a>(&'a World, RefCell<Option<Box<dyn FnOnce() + 'a>>>);
    impl Core for Slow<'_> {
        fn ask(&self, method: &str, params: Value, limit: Duration) -> Result<Value, Error> {
            if method == "terminal.get" {
                self.1.take().into_iter().for_each(|meanwhile| meanwhile());
            }
            self.0.ask(method, params, limit)
        }
    }
    let Some(world) = World::new("slow") else { return };
    let table = |client: &str| world.table(client, &[("a", &[("tab.created", "true")])]);
    world.hooks("app").set(|| Ok(table("app"))).unwrap();
    let slow = Slow(&world, RefCell::new(Some(Box::new(|| world.hooks("tui").set(|| Ok(table("tui"))).unwrap()))));
    Hooks { core: &slow, ..world.hooks("app") }.set(|| Ok(table("app"))).unwrap();
    for client in ["app", "tui"] {
        assert!(world.hooks(client).is_set(&world.terminal(), &table(client)), "{client}: {}", world.terminal());
    }
}

/// The terminal of the script ends while a hook runs, as when a newer script takes its place.
#[test]
fn a_hook_goes_on_when_the_script_ends() {
    let Some(world) = World::new("on") else { return };
    let table = world.table("tui", &[("a", &[("tab.created", "echo begins; sleep 4; echo ends")])]);
    let set = || world.hooks("tui").set(|| Ok(table.clone())).unwrap();
    set();
    world.hooks("tui").note("x", &[tab_created("w1:t1")], None).unwrap();
    wait("it begins", || {
        let runs = world.hooks("tui").runs(None, 9).unwrap();
        runs.first().is_some_and(|run| run.stdout.text == "begins\n").then_some(())
    });
    world.command().args(["kill", NAME]).output().unwrap();
    set();
    let runs = world.runs("tab.created", 1);
    assert_eq!((runs.len(), runs[0].end, runs[0].stdout.text.as_str()), (1, End::Code(0), "begins\nends\n"));
}

/// A person deletes the hooks by hand, and a client sets them again at any moment after that.
#[test]
fn hooks_that_were_away_for_a_moment_run_again() {
    let Some(world) = World::new("moment") else { return };
    let table = world.table("tui", &[("a", &[("tab.created", "sleep 2")])]);
    let set = || world.hooks("tui").set(|| Ok(table.clone())).unwrap();
    set();
    let file = world.folder.join("s/apollo.hooks/sessions/hooks/tables/tui");
    for round in 0..8 {
        std::fs::remove_file(&file).unwrap();
        // The script hears something without any hook.
        world.hooks("app").note("x", &[tab_created("w1:t0")], None).unwrap();
        std::thread::sleep(Duration::from_millis(round * 60));
        set();
        world.hooks("tui").note("x", &[tab_created("w1:t1")], None).unwrap();
        let count = round as usize + 1;
        wait("a hook begins", || (world.hooks("tui").runs(None, 99).unwrap().len() >= count).then_some(()));
    }
}

/// Core is stopped with programs in it that take two seconds to end, and a client comes back at once.
/// Core ends them after one, and none counts as a program from before.
#[test]
fn a_session_begins_again_after_every_stop() {
    let Some(world) = World::new("again") else { return };
    let table = world.table("tui", &[("a", &[("startup", "echo begins"), ("tab.created", "echo $APOLLO_TAB_ID")])]);
    let set = || world.hooks("tui").set(|| Ok(table.clone())).unwrap();
    set();
    world.runs("startup", 1);
    for round in 1..=6 {
        let slow = "trap 'sleep 2; exit' TERM HUP; echo ready; while :; do sleep 0.1; done";
        for keep in [true, false] {
            let run = json!({"argv": ["sh", "-c", slow], "keep": keep, "labels": {"apollo.pane": "w1:p1"}});
            let terminal = world.ask("terminal.run", run, Duration::ZERO).unwrap()["address"].clone();
            wait("it takes signals", || {
                let read = world.command().args(["read", terminal.as_str().unwrap()]).output().unwrap();
                String::from_utf8_lossy(&read.stdout).contains("ready").then_some(())
            });
        }
        world.stop();
        set();
        world.hooks("tui").note("x", &[tab_created(&format!("w1:t{round}"))], None).unwrap();
        world.runs("tab.created", round);
        world.runs("startup", round + 1);
    }
    std::thread::sleep(QUIET);
    assert_eq!((world.runs("startup", 7).len(), world.runs("tab.created", 6).len()), (7, 6));
}

const START: &str = "echo $APOLLO_PLUGIN_EVENT $APOLLO_PLUGIN_ID";

/// The first hook of a client comes when that has been there for a while, as after an upgrade.
#[test]
fn a_hook_that_comes_later_begins_no_session() {
    let Some(world) = World::new("later") else { return };
    let tui = world.hooks("tui");
    assert!(!tui.is_begun().unwrap());
    world.set("tui", &[]);
    assert!(tui.is_begun().unwrap());
    let plugins: &[(&str, &[(&str, &str)])] = &[("a", &[("startup", START), ("tab.created", START)])];
    for round in 1..=2 {
        world.set("tui", plugins);
        tui.note("x", &[tab_created("w1:t1")], None).unwrap();
        world.runs("tab.created", round);
        // It goes and comes again.
        world.set("tui", &[]);
    }
    world.set("tui", plugins);
    std::thread::sleep(QUIET);
    assert_eq!(world.runs("startup", 0).len(), 0);
    world.stop();
    world.set("tui", plugins);
    world.runs("startup", 1);
    std::thread::sleep(QUIET);
    assert_eq!(world.runs("startup", 1).len(), 1);
}

/// Somebody runs programs in core for long, and then a client comes.
#[test]
fn a_session_begins_with_the_first_client() {
    let Some(world) = World::new("first") else { return };
    let program = world.ask("terminal.run", json!({"argv": ["sleep", "100"]}), Duration::ZERO).unwrap();
    std::thread::sleep(QUIET);
    world.set("tui", &[("a", &[("startup", START)])]);
    world.runs("startup", 1);

    // The same hooks again, and more of them later: that begins nothing.
    let more: &[(&str, &[(&str, &str)])] = &[("a", &[("startup", START)]), ("b", &[("startup", START)])];
    world.set("tui", &[("a", &[("startup", START)])]);
    world.set("tui", more);
    std::thread::sleep(QUIET);
    // Core dies and its programs live on, and after that only the script does.
    for lives in [true, false] {
        if !lives {
            world.ask("terminal.kill", json!({"terminal": program["address"]}), Duration::ZERO).unwrap();
        }
        let pid = world.ask("server.status", json!({}), Duration::ZERO).unwrap()["pid"].to_string();
        *world.line.borrow_mut() = None;
        assert!(Command::new("kill").args(["-9", &pid]).status().unwrap().success());
        std::thread::sleep(Duration::from_millis(300));
        world.set("tui", more);
        wait("the script looked", || world.told()["started"].as_bool());
        std::thread::sleep(QUIET);
        assert_eq!(world.runs("startup", 1).len(), 1, "with other programs: {lives}");
    }
}

/// One has hooks and the other has none, or both have some, and two of them are the same plugin.
#[test]
fn start_hooks_run_once_when_clients_come_at_the_same_moment() {
    let Some(world) = World::new("moments") else { return };
    let mine = world.table("app", &[("a", &[("startup", START)]), ("b", &[("startup", START)])]);
    let same = world.table("tui", &[("a", &[("startup", START)]), ("c", &[("startup", START)])]);
    let none = world.table("tui", &[]);
    let mut before = 0;
    for round in 0..6 {
        world.stop();
        // Nothing is left of the last round, as when they never were here.
        let _ = std::fs::remove_dir_all(world.folder.join("s/apollo.hooks/sessions/hooks/tables"));
        world.terminal();
        let other = if round % 2 == 0 { &none } else { &same };
        std::thread::scope(|scope| {
            for (client, table) in [("app", &mine), ("tui", other)] {
                let line = World { folder: world.folder.clone(), core: world.core.clone(), line: RefCell::new(None) };
                scope.spawn(move || {
                    line.hooks(client).set(|| Ok(table.clone())).unwrap();
                    *line.line.borrow_mut() = None;
                    std::mem::forget(line);
                });
            }
        });
        let count = if round % 2 == 0 { 2 } else { 3 };
        world.runs("startup", before + count);
        std::thread::sleep(QUIET);
        let runs = world.runs("startup", before + count);
        let mut said: Vec<_> = runs[before..].iter().map(|run| run.stdout.text.as_str()).collect();
        said.sort_unstable();
        assert_eq!(said, ["startup a\n", "startup b\n", "startup c\n"][..count], "round {round}");
        before += count;
    }
}

/// Ends core at once. Its programs live on.
fn crash(world: &World) {
    let pid = world.ask("server.status", json!({}), Duration::ZERO).unwrap()["pid"].to_string();
    *world.line.borrow_mut() = None;
    assert!(Command::new("kill").args(["-9", &pid]).status().unwrap().success());
}

/// Core gives up the script when it was lost twice in ten seconds, and starts a shell there. A client
/// that comes with the second core looks only once.
#[test]
fn hooks_run_at_once_after_two_stops() {
    let Some(world) = World::new("stops") else { return };
    let table = world.table("tui", &[("a", &[("startup", "true"), ("tab.created", "echo $APOLLO_TAB_ID")])]);
    let tui = world.hooks("tui");
    tui.set(|| Ok(table.clone())).unwrap();
    world.runs("startup", 1);
    for round in 1..=2 {
        world.stop();
        // The moment in which core has a program there and does not say which one.
        let terminal = wait("a program", || Some(world.terminal()).filter(|terminal| terminal["pid"].is_u64()));
        if !tui.is_set(&terminal, &table) {
            tui.set(|| Ok(table.clone())).unwrap();
        }
        let started = Instant::now();
        tui.note("x", &[tab_created(&format!("w1:t{round}"))], None).unwrap();
        world.runs("tab.created", round);
        world.runs("startup", round + 1);
        assert!(started.elapsed() < Duration::from_secs(8), "{:?}", started.elapsed());
    }
}

/// The client that noted it died with core, or before.
#[test]
fn a_hook_that_waited_when_core_died_runs_once() {
    let Some(world) = World::new("waited") else { return };
    world.set("tui", &[("a", &[("tab.created", "echo $APOLLO_TAB_ID")])]);
    let layout = json!({"name": "apollo.layout", "version": 0, "value": {"workspaces": []}});
    world.ask("doc.set", layout, Duration::ZERO).unwrap();
    let tui = world.hooks("tui");
    // One change is written, and the other one never was.
    for (tab, layout) in [("w1:t1", 1), ("w1:t2", 2)] {
        tui.note("x", &[tab_created(tab)], Some(layout)).unwrap();
    }
    std::thread::sleep(QUIET);
    crash(&world);
    std::thread::sleep(Duration::from_millis(300));
    // Another client does something in the new core.
    world.hooks("app").note("y", &[tab_created("w1:t3")], None).unwrap();
    world.runs("tab.created", 2);
    wait("nothing waits", || (world.told()["waiting"] == json!({})).then_some(()));
    std::thread::sleep(QUIET);
    let mut tabs: Vec<_> = world.runs("tab.created", 2).iter().map(|run| run.stdout.text.clone()).collect();
    tabs.sort();
    assert_eq!(tabs, ["w1:t1\n", "w1:t3\n"]);
}

/// Core dies while it stops, and a program that takes longer to end is still there for the next core.
#[test]
fn a_session_begins_when_core_died_while_it_stopped() {
    let Some(world) = World::new("ends") else { return };
    let table = world.table("tui", &[("a", &[("startup", "true"), ("tab.created", "true")])]);
    let set = || world.hooks("tui").set(|| Ok(table.clone())).unwrap();
    set();
    world.runs("startup", 1);
    let slow = "trap 'sleep 3; exit' TERM HUP; echo ready; while :; do sleep 0.1; done";
    let run = json!({"argv": ["sh", "-c", slow], "keep": true, "labels": {"apollo.pane": "w1:p1"}});
    let terminal = world.ask("terminal.run", run, Duration::ZERO).unwrap()["address"].clone();
    wait("it takes signals", || {
        let read = world.command().args(["read", terminal.as_str().unwrap()]).output().unwrap();
        String::from_utf8_lossy(&read.stdout).contains("ready").then_some(())
    });
    let mut stop = world.command().args(["server", "stop"]).stderr(Stdio::null()).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(400));
    crash(&world);
    stop.wait().unwrap();
    set();
    // The others do not wait for that.
    world.hooks("tui").note("x", &[tab_created("w1:t1")], None).unwrap();
    world.runs("tab.created", 1);
    world.runs("startup", 2);
    std::thread::sleep(QUIET);
    assert_eq!((world.runs("startup", 2).len(), world.runs("tab.created", 1).len()), (2, 1));
}
