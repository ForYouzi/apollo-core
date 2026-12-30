//! The files in `examples`, which the clients read in their tests too. `UPDATE_EXAMPLES=1` writes what
//! comes out now: read the difference before you commit it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use apollo_hooks::manifest::{self, Os};
use apollo_hooks::{Core, Error, Event, Hooks, NAMES, Places, Plugin, Seen, Table, Teller, VERSION};
use serde_json::{Value, json};

/// A plan calls nobody.
struct Nobody;

impl Core for Nobody {
    fn ask(&self, method: &str, _: Value, _: Duration) -> Result<Value, Error> {
        panic!("{method}");
    }
}

fn folder(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("examples").join(name)
}

fn read(file: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
}

/// Runs every example of a folder. Its `result` is what comes out.
fn each(name: &str, least: usize, result: impl Fn(&Value) -> Value) {
    let files: Vec<_> = std::fs::read_dir(folder(name)).unwrap().map(|file| file.unwrap().path()).collect();
    let count = files.len();
    for file in files {
        let before = read(&file);
        let mut now = before.clone();
        now["result"] = result(&before);
        if std::env::var_os("UPDATE_EXAMPLES").is_some() {
            std::fs::write(&file, format!("{now:#}\n")).unwrap();
        } else {
            assert_eq!(before, now, "{}", file.display());
        }
    }
    assert!(count >= least);
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

#[test]
fn events() {
    let file = read(&folder("events.json"));
    let all = file.as_array().unwrap();
    assert_eq!(all.len(), NAMES.len());
    for (one, (name, teller)) in all.iter().zip(NAMES) {
        assert_eq!(one["name"], name);
        assert_eq!(one["told_by"], if teller == Teller::Client { "client" } else { "script" });
        let event = Event { event: one["event"].clone(), context: None };
        assert_eq!(event.name(), name);
        assert_eq!(one["event"]["data"]["type"], one["event"]["event"]);
    }
}

fn manifest_of(example: &Value) -> Result<manifest::Manifest, String> {
    let lines: Vec<_> = example["text"].as_array().unwrap().iter().map(text).collect();
    let os = Os::of(example["os"].as_str().unwrap()).unwrap();
    manifest::read(&lines.join("\n"), "/mods/notes/apollo-plugin.toml", "notes", os)
}

#[test]
fn manifests() {
    each("manifests", 5, |example| match manifest_of(example) {
        Ok(found) => json!({
            "id": found.id,
            "version": found.version,
            "hooks": found.hooks.iter()
                .map(|hook| json!({"event": hook.event, "place": hook.place, "argv": hook.argv}))
                .collect::<Vec<_>>(),
            "say": found.say,
        }),
        Err(why) => json!({"error": why}),
    });
}

fn table_of(client: &str, manifests: &Value, windows: bool) -> Table {
    let plugins: Vec<_> = manifests
        .as_array()
        .unwrap()
        .iter()
        .map(|example| {
            let found = manifest_of(example).unwrap();
            let folder = |name: &str| format!("/home/me/{client}/{name}/{}", found.id);
            Plugin {
                root: folder("mods"),
                config: folder("data"),
                state: folder("state"),
                bin: None,
                version: found.version.clone(),
                hooks: found.hooks.clone(),
                id: found.id,
            }
        })
        .collect();
    Table::of(client, &plugins, windows)
}

fn on_unix() -> Places {
    Places {
        state: "/home/me/.local/state".into(),
        base: "/home/me/.local/state/apollo.hooks".into(),
        session: "/home/me/.local/state/apollo.hooks/sessions/default".into(),
        script: format!("/home/me/.local/state/apollo.hooks/hooks-{VERSION}.sh"),
        version: VERSION,
    }
}

fn on_windows() -> Places {
    Places {
        state: r"C:\Users\me\AppData\Local".into(),
        base: r"C:\Users\me\AppData\Local\apollo.hooks".into(),
        session: r"C:\Users\me\AppData\Local\apollo.hooks\sessions\default".into(),
        script: format!(r"C:\Users\me\AppData\Local\apollo.hooks\hooks-{VERSION}.ps1"),
        version: VERSION,
    }
}

/// `tables` are the files that are there, each made from what another client has.
#[test]
fn plans() {
    each("plans", 6, |example| {
        let windows = example["windows"] == true;
        let places = if windows { on_windows() } else { on_unix() };
        let files = example["tables"].as_object().unwrap().iter();
        let tables: BTreeMap<_, _> = files.map(|(client, file)| (client.clone(), text(file).into_bytes())).collect();
        let document = &example["document"];
        let seen = Seen {
            places,
            document: (document["version"].as_u64().unwrap(), document["value"].clone()),
            tables,
            terminal: example["terminal"].clone(),
            now_ms: 1_790_000_000_000,
        };
        let hooks = Hooks { core: &Nobody, client: "app", windows: windows.then_some(r"C:\Windows") };
        let table = table_of("app", &example["wanted"], windows);
        json!({
            "is_set": hooks.is_set(&seen.terminal, &table),
            "plan": hooks.plan(&seen, &table, true).unwrap(),
        })
    });
}
