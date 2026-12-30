//! What hooks have to hear, in two documents of core that are only in its memory. Clients write
//! `apollo.hooks`: what they did. The script writes `apollo.hooks.told`: what it told hooks. Then the
//! next client that writes removes that from the first one. So nothing gets lost with a client or with
//! the script. The id of an event is also the mark of its commands on the disk, and a mark is made only
//! once. So nothing runs twice when the script does it again.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::setup::NAME;
use crate::{Error, Hooks, TRIES};

pub const DOCUMENT: &str = "apollo.hooks";
/// What the script told already. Only the script writes it.
pub const TOLD: &str = "apollo.hooks.told";
/// What a hook is for that runs when a session begins.
pub const STARTUP: &str = "startup";

/// Who finds out that something happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Teller {
    /// The client that did it notes it.
    Client,
    /// The script hears it from core. A client never notes it.
    Script,
}

/// The events that a hook can be for. `examples/events.json` has one of each.
pub const NAMES: [(&str, Teller); 22] = [
    ("workspace.created", Teller::Client),
    ("workspace.updated", Teller::Client),
    ("workspace.closed", Teller::Client),
    ("workspace.renamed", Teller::Client),
    ("workspace.moved", Teller::Client),
    ("workspace.reordered", Teller::Client),
    ("workspace.focused", Teller::Client),
    ("worktree.created", Teller::Client),
    ("worktree.opened", Teller::Client),
    ("worktree.removed", Teller::Client),
    ("tab.created", Teller::Client),
    ("tab.closed", Teller::Client),
    ("tab.renamed", Teller::Client),
    ("tab.moved", Teller::Client),
    ("tab.focused", Teller::Client),
    ("pane.created", Teller::Client),
    ("pane.closed", Teller::Client),
    ("pane.focused", Teller::Client),
    ("pane.moved", Teller::Client),
    ("pane.exited", Teller::Script),
    ("pane.agent_detected", Teller::Script),
    ("pane.agent_status_changed", Teller::Script),
];

/// Something that a client did.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// What a hook gets as `APOLLO_PLUGIN_EVENT_JSON`: `{"event": "tab_created", "data": {...}}`.
    pub event: Value,
    /// What it gets as `APOLLO_PLUGIN_CONTEXT_JSON`. `None`: the script takes it from the layout.
    pub context: Option<Value>,
}

impl Event {
    /// Its name in [`NAMES`]: `tab_created` is `tab.created`.
    pub fn name(&self) -> String {
        self.event["event"].as_str().unwrap_or_default().replacen('_', ".", 1)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Waiting {
    /// The version of the layout that this comes with, until that is written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    layout: Option<u64>,
    event: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    context: Option<Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Document {
    /// The events that some hook is for. `None`: core began since a client looked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wants: Option<Vec<String>>,
    /// By ids that are in the order of time.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    waiting: BTreeMap<String, Waiting>,
    /// How clients show the agent of a terminal, such as its title.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    shown: BTreeMap<String, Value>,
    /// What a newer client wrote.
    #[serde(flatten)]
    others: Map<String, Value>,
}

impl Document {
    fn wants(&self, name: &str) -> bool {
        self.wants.as_ref().is_none_or(|all| all.iter().any(|one| one == name))
    }

    /// Puts an event there and gives its id: the time, a number and the process, all plain, as it is a
    /// word of the script and a part of a file name.
    fn put(&mut self, now: u64, process: &str, event: &Event, layout: Option<u64>) -> String {
        let plain = |one: char| if one.is_ascii_alphanumeric() { one.to_ascii_lowercase() } else { '-' };
        let process: String = process.chars().take(40).map(plain).collect();
        let id = format!("{now:013}-{:06}-{process}", COUNT.fetch_add(1, Ordering::Relaxed));
        let waiting = Waiting { layout, event: event.event.clone(), context: event.context.clone() };
        self.waiting.insert(id.clone(), waiting);
        id
    }
}

/// So that ids of one process differ.
static COUNT: AtomicU64 = AtomicU64::new(1);

impl Hooks<'_> {
    /// Notes what this client did, and gives the ids of it. Nothing is noted that no hook is for.
    ///
    /// `layout` is the version that `apollo.layout` will have with this change. Call this before the
    /// change is written, and [`Self::happened`] after that, or [`Self::forget`] when it was not.
    /// The hooks run after `happened`. When this client dies in between, they run when the layout
    /// got this version. Without `layout` it happened already, and they run at once.
    ///
    /// `process` is a name that no other process has now.
    pub fn note(&self, process: &str, events: &[Event], layout: Option<u64>) -> Result<Vec<String>, Error> {
        let events: Vec<_> = events.iter().filter(|event| self.is_mine(&event.name())).collect();
        if events.is_empty() {
            return Ok(Vec::new());
        }
        self.change(|document, now| {
            let events = events.iter().filter(|event| document.wants(&event.name())).copied();
            let events: Vec<_> = events.collect();
            Ok(events.into_iter().map(|event| document.put(now, process, event, layout)).collect())
        })
    }

    fn is_mine(&self, name: &str) -> bool {
        NAMES.contains(&(name, Teller::Client))
    }

    /// The change of the layout is written: the hooks run now.
    pub fn happened(&self, ids: &[String]) -> Result<(), Error> {
        self.each(ids, |waiting| waiting.layout = None)
    }

    /// Another client wrote the layout first, and the same change comes with this version now.
    pub fn moved(&self, ids: &[String], layout: u64) -> Result<(), Error> {
        self.each(ids, |waiting| waiting.layout = waiting.layout.map(|_| layout))
    }

    /// The change of the layout is not written, and will not be: no hook runs.
    pub fn forget(&self, ids: &[String]) -> Result<(), Error> {
        if ids.is_empty() {
            return Ok(());
        }
        self.change(|document, _| {
            document.waiting.retain(|id, _| !ids.contains(id));
            Ok(())
        })
    }

    fn each(&self, ids: &[String], change: impl Fn(&mut Waiting)) -> Result<(), Error> {
        if ids.is_empty() {
            return Ok(());
        }
        self.change(|document, _| {
            document.waiting.iter_mut().filter(|(id, _)| ids.contains(id)).for_each(|(_, waiting)| change(waiting));
            Ok(())
        })
    }

    /// Notes how clients show the agent of a terminal: `title`, `display_agent` and `state_labels`,
    /// each when there is one. Hooks for `pane.agent_status_changed` get it with the state. When only
    /// this changed, `event` is that event, and hooks hear it. False when another process did it
    /// already.
    pub fn show(&self, process: &str, terminal: &str, shown: Value, event: Option<Event>) -> Result<bool, Error> {
        let shown = shown.as_object().filter(|shown| !shown.is_empty()).cloned().map(Value::Object);
        self.change(|document, now| {
            if document.shown.get(terminal) == shown.as_ref() {
                return Ok(false);
            }
            match &shown {
                Some(shown) => document.shown.insert(terminal.to_owned(), shown.clone()),
                None => document.shown.remove(terminal),
            };
            if let Some(event) = event.as_ref().filter(|event| document.wants(&event.name())) {
                document.put(now, process, event, None);
            }
            Ok(true)
        })
    }

    /// Whether the terminal of the script is there.
    fn is_there(&self) -> Result<bool, Error> {
        match self.ask("terminal.get", json!({"terminal": NAME})) {
            Ok(record) => Ok(record["labels"][crate::VERSION_LABEL].is_string()),
            Err(error) if error.is(&["not_found"]) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// `change` runs again when somebody else wrote meanwhile. Without a change nothing is written, and
    /// nothing at all when nobody runs hooks.
    fn change<R: Default>(&self, mut change: impl FnMut(&mut Document, u64) -> Result<R, Error>) -> Result<R, Error> {
        for round in 0..TRIES {
            let answer = self.ask("doc.get", json!({"name": DOCUMENT}))?;
            let before: Document = match &answer["value"] {
                Value::Null => Document::default(),
                value => serde_json::from_value(value.clone()).map_err(|error| Error::failed(error.to_string()))?,
            };
            if match &before.wants {
                Some(wants) => wants.is_empty(),
                None => !self.is_there()?,
            } {
                return Ok(R::default());
            }
            let mut document = before.clone();
            let result = change(&mut document, self.now(&answer)?)?;
            if document == before {
                return Ok(result);
            }
            let told = self.ask("doc.get", json!({"name": TOLD}))?;
            let over = told["value"]["over"].as_array().map(Vec::as_slice).unwrap_or_default();
            document.waiting.retain(|id, _| !over.iter().any(|over| over == id));
            let write = json!({
                "name": DOCUMENT, "ephemeral": true, "version": answer["version"].as_u64().unwrap_or(0),
                "value": document,
            });
            match self.ask("doc.set", write) {
                Ok(_) => return Ok(result),
                Err(error) if error.is(&["conflict"]) => std::thread::sleep(Duration::from_millis(1 + round as u64)),
                Err(error) => return Err(error),
            }
        }
        Err(Error::failed("others keep changing the hooks that wait"))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    struct Core(RefCell<Value>);

    impl crate::Core for Core {
        fn ask(&self, method: &str, mut params: Value, _: Duration) -> Result<Value, Error> {
            if method == "doc.set" {
                *self.0.borrow_mut() = params["value"].take();
            }
            Ok(json!({"version": 1, "now_ms": 7, "value": *self.0.borrow()}))
        }
    }

    /// The id of a hook is a word of the script and a part of a file name.
    #[test]
    fn an_id_is_plain_whoever_makes_it() {
        let core = Core(json!({"wants": ["pane.agent_status_changed", "tab.created"]}).into());
        let hooks = Hooks { core: &core, client: "tui", windows: None };
        let event = |name: &str| Event { event: json!({"event": name}), context: None };
        let process = format!("App 1/2:{}", "é".repeat(300));
        hooks.note(&process, &[event("tab_created")], None).unwrap();
        hooks.show(&process, "t1", json!({"title": "a"}), Some(event("pane_agent_status_changed"))).unwrap();
        let document = core.0.borrow();
        let ids: Vec<_> = document["waiting"].as_object().unwrap().keys().collect();
        assert_eq!(ids.len(), 2);
        for id in ids {
            assert!(id.len() < 80 && id.contains("-app-1-2-"), "{id}");
            assert!(id.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'), "{id}");
        }
    }
}
