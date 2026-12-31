//! What to do so that the script runs with the hooks of a client.

use std::collections::BTreeMap;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::Serialize;
use serde_json::{Value, json};

use crate::document::DOCUMENT;
use crate::jobs::Places;
use crate::table::{Table, listed, wanted};
use crate::{Error, Hooks, TRIES};

/// The terminal in which the script runs. Core gives a name to one terminal only.
pub const NAME: &str = "apollo-hooks";
/// The label of that terminal, with the version of its script. `0`: it isn't ready. No client shows a
/// terminal with it. For the table of each client it has one more label, `apollo.hooks.<client>`.
pub const VERSION_LABEL: &str = "apollo.hooks";

/// What is on the computer now.
#[derive(Debug, Clone, PartialEq)]
pub struct Seen {
    pub places: Places,
    /// The version of `apollo.hooks` before the tables were read, and what is in it.
    pub document: (u64, Value),
    /// The file of each client.
    pub tables: BTreeMap<String, Vec<u8>>,
    /// The terminal of the script, as `terminal.get` gives it. `null`: there is none.
    pub terminal: Value,
    pub now_ms: u64,
}

/// Something to do, in the order of the plan.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    /// Writes a file that still is `before`, or is not there without one. Core says `conflict` when it
    /// is not: then plan again, on what is there now.
    Put {
        path: String,
        #[serde(serialize_with = "text")]
        before: Option<Vec<u8>>,
        #[serde(serialize_with = "text_of")]
        bytes: Vec<u8>,
    },
    /// Writes `apollo.hooks` over this version. On `conflict` as with `Put`.
    Note {
        version: u64,
        value: Value,
    },
    /// Starts the terminal of the script: `run` are the params of `terminal.run`, `again` is the
    /// command with which core starts it after a loss, and with `labels` it is ready.
    Start {
        run: Value,
        again: Vec<String>,
        labels: BTreeMap<String, String>,
    },
    Label {
        terminal: String,
        labels: BTreeMap<String, String>,
    },
    /// Ends the terminal of the script, when its label `apollo.hooks` still is `version`. Then look and
    /// plan again.
    End {
        terminal: String,
        version: String,
    },
    /// Another process is starting it. Look again a little later.
    Wait,
    /// Removes what is there for this client, and all when nobody else uses it.
    Leave,
}

fn text<S: serde::Serializer>(bytes: &Option<Vec<u8>>, to: S) -> Result<S::Ok, S::Error> {
    bytes.as_deref().map(String::from_utf8_lossy).serialize(to)
}

fn text_of<S: serde::Serializer>(bytes: &[u8], to: S) -> Result<S::Ok, S::Error> {
    String::from_utf8_lossy(bytes).serialize(to)
}

pub type Plan = Vec<Step>;

/// Whether a plan did all, or something was not as it was when it was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Again {
    Done,
    Look,
}

fn label_of(client: &str) -> String {
    format!("{VERSION_LABEL}.{client}")
}

/// The terminal of the script, and the version of the script that runs in it: 0 as long as somebody
/// starts it, also before core has a program there. `None` in place of the version: it does not run any
/// more.
fn running(terminal: &Value) -> Option<(String, Option<u64>)> {
    let id = terminal["address"].as_str().filter(|_| terminal["state"] == "live")?;
    let version = terminal["labels"][VERSION_LABEL].as_str()?;
    // Core starts a shell in place of a program that died twice in a short time.
    let front = &terminal["foreground"];
    let words = front["argv"].as_array();
    let is_shell =
        front["pid"] == terminal["pid"] && words.is_some_and(|words| !words.iter().any(|word| word == "follow"));
    let version = version.parse().ok().filter(|version| *version == 0 || terminal["pid"].is_u64() && !is_shell);
    Some((id.to_owned(), version))
}

/// Whether core says what runs there. The record of one that it started again has a shell as `argv`,
/// whatever it started.
fn is_known(terminal: &Value) -> bool {
    let argv = terminal["argv"].as_array();
    terminal["foreground"].is_object() || argv.is_none_or(|words| words.iter().any(|word| word == "follow"))
}

impl Hooks<'_> {
    /// Whether the script runs with this table. `terminal` is the record of the terminal called
    /// [`NAME`] in this core, `null` when there is none: a client that follows the terminals has it
    /// and asks nothing. Ask again when the record changes. When core just began, it says a moment later
    /// what runs in it, which can be a shell. Until then this says no, and [`Self::set`] waits for it.
    pub fn is_set(&self, terminal: &Value, table: &Table) -> bool {
        let label = terminal["labels"][label_of(self.client)].as_str().unwrap_or_default();
        match running(terminal) {
            _ if label != table.sum() || !is_known(terminal) => false,
            Some((_, version)) => version.is_some_and(|version| version >= crate::VERSION),
            None => table.is_empty(),
        }
    }

    /// Whether this client was here since core started, though it had no hooks. When its table is empty
    /// and [`Self::is_set`] says yes, ask this too, and call [`Self::set`] when it says no: that notes
    /// it. Else start hooks that this client gets later take that moment for the beginning.
    pub fn is_begun(&self) -> Result<bool, Error> {
        Ok(self.ask("doc.get", json!({"name": DOCUMENT}))?["value"]["began"][self.client] == true)
    }

    /// Makes the script run with the hooks of this client, or without them. `table` gives them: it is
    /// asked again when another process wrote meanwhile, and has to read the plugins anew for that.
    /// The hooks of other clients stay.
    pub fn set(&self, mut table: impl FnMut() -> Result<Table, Error>) -> Result<(), Error> {
        // How often this waited for a terminal that another process starts.
        let mut waited = (Value::Null, 0);
        for _ in 0..TRIES * 2 {
            let table = table()?;
            let seen = self.look()?;
            let terminal = &seen.terminal["address"];
            waited = (terminal.clone(), if waited.0 == *terminal { waited.1 + 1 } else { 0 });
            let plan = self.plan(&seen, &table, waited.1 < TRIES / 2)?;
            if self.carry_out(plan)? == Again::Done {
                return Ok(());
            }
        }
        Err(Error::failed("others keep changing who runs hooks"))
    }

    /// Reads what [`Self::plan`] needs.
    pub fn look(&self) -> Result<Seen, Error> {
        // This first: who writes a table changes the document after that.
        let document = self.ask("doc.get", json!({"name": DOCUMENT}))?;
        let now_ms = self.now(&document)?;
        let (places, tables) = self.tables()?;
        let terminal = match self.ask("terminal.get", json!({"terminal": NAME})) {
            Ok(record) => record,
            Err(error) if error.is(&["not_found"]) => Value::Null,
            Err(error) => return Err(error),
        };
        let document = (document["version"].as_u64().unwrap_or(0), document["value"].clone());
        Ok(Seen { places, document, tables, terminal, now_ms })
    }

    /// What to do so that the script runs with this table. Nothing: all is as it should be.
    /// `patient`: another process that is starting it gets the time to do so.
    pub fn plan(&self, seen: &Seen, table: &Table, patient: bool) -> Result<Plan, Error> {
        let mut plan = Vec::new();
        let mut tables = Vec::new();
        for (client, file) in seen.tables.iter().filter(|(client, _)| *client != self.client) {
            tables.push((client.clone(), Table::read(file, self.is_windows())?));
        }
        let file = seen.tables.get(self.client);
        // One that is not readable is ours, and it gets a new one.
        let before = file.and_then(|file| Table::read(file, self.is_windows()).ok());
        let is_same = before.as_ref().is_some_and(|(_, before)| before == table);
        if !is_same && !(table.is_empty() && file.is_none()) {
            let slash = if self.is_windows() { '\\' } else { '/' };
            let path = format!("{}{slash}tables{slash}{}", seen.places.session, self.client);
            plan.push(Step::Put { path, before: file.cloned(), bytes: table.file(seen.now_ms) });
        }
        let written = before.filter(|_| is_same).map_or(seen.now_ms, |(written, _)| written);
        tables.push((self.client.to_owned(), (written, table.clone())));
        tables.retain(|(_, (_, table))| !table.is_empty());

        let wants = wanted(&listed(tables.iter().map(|(_, table)| table.clone()).collect()));
        let (version, document) = &seen.document;
        // Also when only the file changes: another client that looked before it would leave out what is
        // in there, and writes over this version of the document.
        let puts = !plan.is_empty();
        // With hooks the script finds out whether a session begins.
        let begins = table.is_empty() && document["began"][self.client] != true;
        if puts || begins || (document["wants"] != json!(wants) && !(wants.is_empty() && document.is_null())) {
            let mut value = if document.is_object() { document.clone() } else { json!({}) };
            value["wants"] = json!(wants);
            if begins {
                value["began"][self.client] = json!(true);
            }
            plan.push(Step::Note { version: *version, value });
        }

        let labels = tables.iter().map(|(client, (_, table))| (label_of(client), table.sum()));
        let mut labels: BTreeMap<_, _> = labels.collect();
        labels.insert(VERSION_LABEL.to_owned(), seen.places.version.to_string());
        match running(&seen.terminal) {
            None if tables.is_empty() => {}
            None => plan.push(self.begin(&seen.places, labels)),
            // Core says a moment later what runs in it, and that can be a shell.
            Some((_, Some(version)))
                if patient && !tables.is_empty() && (version == 0 || seen.terminal["foreground"].is_null()) =>
            {
                plan.push(Step::Wait);
            }
            Some((terminal, Some(version))) if version >= seen.places.version && !tables.is_empty() => {
                // Only its own. The others write theirs, and what was seen of them can be old by now. One
                // of an empty table stays, as core forgets none, and is empty too.
                let label = label_of(self.client);
                let sum = labels.remove(&label).unwrap_or_default();
                if seen.terminal["labels"][&label].as_str().unwrap_or_default() != sum {
                    plan.push(Step::Label { terminal, labels: BTreeMap::from([(label, sum)]) });
                }
            }
            Some((terminal, _)) => {
                let version = seen.terminal["labels"][VERSION_LABEL].as_str().unwrap_or_default().to_owned();
                plan.push(Step::End { terminal, version });
            }
        }
        let ends = plan.iter().any(|step| matches!(step, Step::End { .. }));
        if table.is_empty() && !ends && (file.is_some() || tables.is_empty()) {
            plan.push(Step::Leave);
        }
        Ok(plan)
    }

    fn begin(&self, places: &Places, labels: BTreeMap<String, String>) -> Step {
        let mut again = if self.is_windows() { self.powershell() } else { vec!["/bin/sh".to_owned()] };
        again.extend(self.is_windows().then(|| "-File".to_owned()));
        again.extend([places.script.clone(), "follow".to_owned()]);
        let run = json!({
            "argv": again,
            "literal": true,
            "name": NAME,
            "keep": true,
            "rm": true,
            "no_parent": true,
            "no_notify": true,
            "history_mb": 0.1,
            "labels": {VERSION_LABEL: "0"},
        });
        Step::Start { run, again, labels }
    }

    /// Does what a plan says.
    pub fn carry_out(&self, plan: Plan) -> Result<Again, Error> {
        let soon = || {
            std::thread::sleep(Duration::from_millis(200));
            Ok(Again::Look)
        };
        for step in plan {
            let done = match step {
                Step::Put { path, before, bytes } => {
                    let mut write = json!({"path": path, "data": BASE64.encode(bytes)});
                    match before {
                        Some(before) => write["replaces"] = json!(BASE64.encode(before)),
                        None => write["create"] = json!(true),
                    }
                    self.ask("file.write", write).map(drop)
                }
                Step::Note { version, value } => {
                    let write = json!({"name": DOCUMENT, "ephemeral": true, "version": version, "value": value});
                    self.ask("doc.set", write).map(drop)
                }
                Step::Label { terminal, labels } => self.label(&terminal, &labels),
                // Another client that left can have removed the script. Every job puts it back.
                Step::Start { run, again, labels } => match self.places().and_then(|_| self.ask("terminal.run", run)) {
                    Ok(record) => {
                        // Core starts it again after a loss. Without that it isn't ready.
                        let terminal = record["address"].as_str().unwrap_or_default();
                        let again = json!({"terminal": terminal, "argv": again, "how": "direct"});
                        self.ask("terminal.resume", again).and_then(|_| self.label(terminal, &labels))
                    }
                    Err(error) => Err(error),
                },
                Step::End { terminal, version } => {
                    // Whoever starts it can be ready by now.
                    let now = self.ask("terminal.get", json!({"terminal": terminal}));
                    if now.is_ok_and(|record| record["labels"][VERSION_LABEL] == json!(version)) {
                        match self.ask("terminal.kill", json!({"terminal": terminal})) {
                            Err(error) if !error.is(&["not_found", "finished"]) => return Err(error),
                            _ => {}
                        }
                    }
                    return soon();
                }
                Step::Wait => return soon(),
                Step::Leave => self.leave(),
            };
            match done {
                Ok(()) => {}
                Err(error) if error.is(&["conflict"]) => return Ok(Again::Look),
                // Another process was faster, or somebody ended it.
                Err(error) if error.is(&["name_taken", "not_found", "finished"]) => return soon(),
                Err(error) => return Err(error),
            }
        }
        Ok(Again::Done)
    }

    fn label(&self, terminal: &str, labels: &BTreeMap<String, String>) -> Result<(), Error> {
        self.ask("terminal.label", json!({"terminal": terminal, "labels": labels})).map(drop)
    }
}
