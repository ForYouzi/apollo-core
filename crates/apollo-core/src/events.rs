//! Events: every fact change, in order, to anyone subscribed. A subscriber
//! that falls behind gets `missed` plus a fresh snapshot instead of a backlog.

use crate::runtime::{Core, State};
use crate::terminals::Terminal;
use crate::wire::Conn;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::mpsc;

/// Events queued for a plain-mode subscriber before it counts as behind.
pub const PLAIN_QUEUE: usize = 1024;

/// A subscriber with so many events queued counts as behind when another one this long comes.
const BIG_LINE: usize = 64 * 1024;
const BIG_QUEUE: usize = 16;

#[derive(Default)]
pub struct Events {
    pub seq: u64,
    pub(crate) subs: Vec<Sub>,
    /// The machines as subscribers know them: by id and target.
    machines: BTreeMap<(String, String), Value>,
}

#[derive(Clone, Default)]
pub struct Filter {
    /// One terminal, by its address here (`t7`, `rohan/t7`).
    pub terminal: Option<String>,
    /// Children of this terminal (`t3`).
    pub children_of: Option<String>,
    pub labels: BTreeMap<String, String>,
    /// Documents this subscriber asked for, by name or by a prefix ending in `*`
    /// (`piher.cmd.t7`, `piher.*`). Empty hears every document event, as it always
    /// has, but only while no terminal is selected: a document concerns no terminal.
    pub docs: Vec<String>,
    /// Topics it asked for, by the same rule. Nobody hears a topic unasked.
    pub topics: Vec<String>,
    /// Changes of machines too. It adds to the rest and narrows nothing.
    pub machines: bool,
    /// Effects of the terminals selected, or of all. It adds to the rest and narrows nothing.
    pub effects: bool,
    /// Another core wants only the effects of these.
    pub effects_of: Option<Vec<String>>,
    /// A core that dialed in: only what is here. What it hears from us it
    /// passes on, so two machines that added each other would echo forever.
    pub here_only: bool,
}

/// Whether `name` is one of `patterns`: a name, or a prefix ending in `*`.
fn named(patterns: &[String], name: &str) -> bool {
    patterns.iter().any(|pattern| match pattern.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => name == pattern,
    })
}

impl Filter {
    /// `record`: a terminal as clients see it (here or on another machine).
    fn matches(&self, record: &Value) -> bool {
        self.terminal.as_ref().is_none_or(|a| record["address"] == a.as_str())
            && self.children_of.as_ref().is_none_or(|p| record["parent"] == p.as_str())
            && self.labels.iter().all(|(k, v)| record["labels"][k] == v.as_str())
    }

    pub(crate) fn wants_effects(&self, record: &Value) -> bool {
        let named = |of: &Vec<String>| of.iter().any(|address| record["address"] == address.as_str());
        self.effects && self.matches(record) && self.effects_of.as_ref().is_none_or(named)
    }

    /// No terminal selection at all: this subscriber asked for everything.
    fn all_terminals(&self) -> bool {
        self.terminal.is_none() && self.children_of.is_none() && self.labels.is_empty()
    }

    /// Whether this subscriber hears the document event for `name`: the names it
    /// asked for, or every one when it asked for none and selected no terminal.
    fn wants_doc(&self, name: &str) -> bool {
        if self.docs.is_empty() { self.everything() } else { named(&self.docs, name) }
    }

    /// Nothing named and nothing selected.
    fn everything(&self) -> bool {
        self.all_terminals() && self.docs.is_empty() && self.topics.is_empty()
    }

    /// Whether a lost document stream concerns it: a document reader (it named
    /// names) or a subscriber that hears everything.
    fn wants_documents(&self) -> bool {
        !self.docs.is_empty() || self.everything()
    }

    /// Whether it wants terminal facts at all. Naming anything narrows, as it does
    /// in every other dimension of this filter, so naming documents or topics and no
    /// terminal asks for those alone; naming both asks for both.
    fn wants_terminals(&self) -> bool {
        self.everything() || !self.all_terminals()
    }
}

/// What a delivered event is about, which is what a subscriber's filter is read
/// against: a terminal (with the record it had, when it changed), a document, a topic, a machine or an effect.
pub(crate) enum Target<'a> {
    Terminal {
        record: &'a Value,
        was: Option<&'a Value>,
    },
    /// A document fact concerns a name, not a terminal: `record` is `Null`.
    Doc {
        name: &'a str,
        /// Only for this core's own clients: an ephemeral document.
        own: bool,
    },
    /// Something a client told the others that asked for it.
    Topic(&'a str),
    Machine,
    /// What a program did, with its terminal's record.
    Effect(&'a Value),
}

fn record(t: &Terminal) -> Value {
    json!(crate::terminals::Public(t.clone()))
}

fn known_machines(st: &State) -> BTreeMap<(String, String), Value> {
    let records = crate::remote::records(st).into_iter();
    records.map(|m| ((m.machine.id.clone(), m.machine.target.clone()), json!(m))).collect()
}

pub enum Sink {
    Framed {
        conn: Arc<Conn>,
        channel: u32,
    },
    Plain {
        tx: mpsc::Sender<String>,
        behind: Arc<AtomicBool>,
    },
    /// The core's own waits: every event, unbounded (they live for one call).
    Waiter(mpsc::UnboundedSender<Value>),
}

pub(crate) struct Sub {
    pub(crate) filter: Filter,
    sink: Sink,
}

impl Sub {
    /// Whether it is on this connection, and on this channel if one is given.
    pub(crate) fn is(&self, conn: &Arc<Conn>, on: Option<u32>) -> bool {
        matches!(&self.sink, Sink::Framed { conn: c, channel } if Arc::ptr_eq(c, conn) && on.is_none_or(|on| on == *channel))
    }
}

fn notification(method: &str, params: Value) -> String {
    format!("{}\n", json!({"jsonrpc": "2.0", "method": method, "params": params}))
}

impl Core {
    /// Terminals the filter matches: here, then those mirrored from machines.
    pub fn matching(&self, st: &State, filter: &Filter) -> Vec<Value> {
        if !filter.wants_terminals() {
            return Vec::new();
        }
        let here = st.reg.terminals.values().map(record);
        let afar = st.mirrors.values().filter(|_| !filter.here_only).flat_map(|m| m.values().cloned());
        here.chain(afar)
            .filter(|r| filter.matches(r))
            .map(|mut r| {
                if filter.here_only {
                    crate::remote::wire_parent(st, &mut r);
                }
                r
            })
            .collect()
    }

    /// Every terminal the filter matches, with the sequence it is current at.
    pub fn snapshot(&self, st: &State, filter: &Filter) -> Value {
        let mut snapshot =
            json!({"seq": st.events.seq, "terminals": self.matching(st, filter), "docs": self.named_docs(st, filter)});
        if filter.machines {
            snapshot["machines"] = json!(crate::remote::records(st));
        }
        snapshot
    }

    /// The documents here that the filter names, so a subscriber sees which changed while it was away.
    pub fn named_docs(&self, st: &State, filter: &Filter) -> Vec<crate::api::DocVersion> {
        crate::api::doc_versions(st, filter.here_only, |name| named(&filter.docs, name))
    }

    pub fn subscribe(&self, st: &mut State, filter: Filter, sink: Sink) {
        if filter.machines {
            st.events.machines = known_machines(st);
        }
        let effects = filter.effects;
        st.events.subs.push(Sub { filter, sink });
        if effects {
            self.ask_for_effects(st);
        }
    }

    pub fn unsubscribe(&self, st: &mut State, conn: &Arc<Conn>, channel: Option<u32>) {
        st.events.subs.retain(|s| !s.is(conn, channel));
        self.ask_for_effects(st);
    }

    /// A plain connection ended, maybe a subscriber's.
    pub fn unsubscribe_closed(&self, st: &mut State) {
        st.events.subs.retain(|s| !matches!(&s.sink, Sink::Plain { tx, .. } if tx.is_closed()));
        self.ask_for_effects(st);
    }

    /// A wait that is over, however it ended: nothing else would clear it from
    /// a terminal that is done or quiet.
    pub fn unsubscribe_waiter(&self, st: &mut State, tx: &mpsc::UnboundedSender<Value>) {
        st.events.subs.retain(|s| !matches!(&s.sink, Sink::Waiter(w) if w.same_channel(tx)));
    }

    pub fn subscribed(&self, st: &State, conn: &Arc<Conn>, channel: u32) -> bool {
        st.events.subs.iter().any(|s| s.is(conn, Some(channel)))
    }

    /// Records one fact change about terminal `id` (call before removing it).
    pub fn emit(&self, st: &mut State, kind: &str, id: u32, data: Value) {
        self.emit_from(st, kind, id, data, None);
    }

    /// A change that may move a terminal into or out of a filter (labels), or
    /// a removal (the record is already gone): subscribers that matched it as
    /// it `was` hear about it too, or they'd keep it forever. One it newly
    /// matches gets the whole record with it, to add.
    pub fn emit_from(&self, st: &mut State, kind: &str, id: u32, data: Value, was: Option<&Terminal>) {
        // What only says how far it is, or how big, changes no name.
        if !matches!(kind, "progress" | "size" | "turn") {
            st.reg.name_all();
        }
        if matches!(kind, "created" | "restarted") {
            st.reg.renamed.remove(&id); // its record is in the event
        }
        if let Some(t) = st.reg.terminals.get(&id).or(was).map(record) {
            self.deliver(st, kind, &crate::terminals::address(id), data, &t, was.map(record).as_ref());
        }
        self.tell_names(st);
    }

    /// Tells the names that changed: after what changed them.
    pub(crate) fn tell_names(&self, st: &mut State) {
        while let Some(id) = st.reg.renamed.pop_first() {
            let Some(t) = st.reg.terminals.get(&id).map(record) else { continue };
            self.deliver(st, "names", &crate::terminals::address(id), t["names"].clone(), &t, None);
        }
    }

    /// One fact change about the terminal at `address` to every subscriber it
    /// concerns: `record` is it now (or as it was, when removed), `was` before.
    pub fn deliver(&self, st: &mut State, kind: &str, address: &str, data: Value, record: &Value, was: Option<&Value>) {
        let params = json!({"type": kind, "terminal": address, "data": data});
        self.deliver_event(st, params, Target::Terminal { record, was });
    }

    /// Documents concern the subscribers that named them, every subscriber while
    /// nobody names any, and never a terminal selection on its own.
    pub fn doc_event(&self, st: &mut State, name: &str, data: Value, machine: Option<&str>) {
        let mut params = json!({"type": "doc", "data": data});
        if let Some(machine) = machine {
            params["machine"] = machine.into();
        }
        let own = machine.is_none() && st.ephemeral_docs.contains_key(name);
        self.deliver_event(st, params, Target::Doc { name, own });
    }

    /// A topic is for this core's own clients that asked for it. Nothing keeps it. Returns its `seq`.
    pub fn topic_event(&self, st: &mut State, topic: &str, data: &Value) -> u64 {
        let params = json!({"type": "topic", "data": {"topic": topic, "data": data}});
        self.deliver_event(st, params, Target::Topic(topic));
        st.events.seq
    }

    /// Every machine that is new, changed or gone since subscribers last heard. The state's lock
    /// calls it when it is let go, so a change and what follows from it are told once.
    pub(crate) fn tell_machines(&self, st: &mut State) {
        if !st.machines_touched() || !st.events.subs.iter().any(|sub| sub.filter.machines) {
            return;
        }
        let now = known_machines(st);
        let was = std::mem::replace(&mut st.events.machines, now.clone());
        // What went first: another may have its name now.
        let gone = was.iter().filter(|(key, _)| !now.contains_key(*key));
        let gone = gone.map(|(_, m)| json!({"name": m["name"], "id": m["id"], "removed": true}));
        let changed = now.iter().filter(|(key, m)| was.get(*key) != Some(*m)).map(|(_, m)| m.clone());
        for data in gone.chain(changed) {
            self.deliver_event(st, json!({"type": "machine", "data": data}), Target::Machine);
        }
    }

    /// Something the program at `address` did: for who asked, and kept nowhere.
    pub(crate) fn effect_event(&self, st: &mut State, address: &str, data: Value, record: &Value) {
        let params = json!({"type": "effect", "terminal": address, "data": data});
        self.deliver_event(st, params, Target::Effect(record));
    }

    fn deliver_event(&self, st: &mut State, mut params: Value, target: Target<'_>) {
        st.events.seq += 1;
        params["seq"] = st.events.seq.into();
        let afar = params["machine"].is_string() || params["terminal"].as_str().is_some_and(|a| a.contains('/'));
        let plain = notification("event", params.clone());
        let mut subs = std::mem::take(&mut st.events.subs);
        subs.retain(|sub| {
            // `record` is `Some` only for a terminal the subscriber newly matches, which
            // is also the only case that carries the record along with the fact.
            let (now, before, added) = match target {
                Target::Terminal { record, was } => (
                    sub.filter.wants_terminals() && sub.filter.matches(record),
                    sub.filter.wants_terminals() && was.is_some_and(|w| sub.filter.matches(w)),
                    (was.is_some() && sub.filter.wants_terminals() && sub.filter.matches(record)).then_some(record),
                ),
                Target::Doc { name, own } => {
                    (sub.filter.wants_doc(name) && !(own && sub.filter.here_only), false, None)
                }
                Target::Machine => (sub.filter.machines && !sub.filter.here_only, false, None),
                Target::Topic(name) => (named(&sub.filter.topics, name) && !sub.filter.here_only, false, None),
                Target::Effect(record) => (sub.filter.wants_effects(record), false, None),
            };
            if !now && !before {
                return true;
            }
            if afar && sub.filter.here_only {
                return true;
            }
            let added = added.filter(|_| !before);
            let peer = sub.filter.here_only && matches!(target, Target::Terminal { .. });
            let line = if added.is_some() || (peer && params["data"]["parent"].is_string()) {
                let mut event = params.clone();
                if let Some(record) = added {
                    event["data"]["record"] = record.clone();
                }
                if peer {
                    crate::remote::wire_parent(st, &mut event["data"]);
                    if let Some(record) = event["data"].get_mut("record") {
                        crate::remote::wire_parent(st, record);
                    }
                }
                notification("event", event)
            } else {
                plain.clone()
            };
            match &sub.sink {
                Sink::Framed { conn, channel } => {
                    let fresh = || notification("missed", self.snapshot(st, &sub.filter));
                    conn.with(|out| {
                        if !out.data_lines(*channel, line.as_bytes()) {
                            out.data(*channel, fresh().as_bytes());
                        }
                    });
                    true
                }
                // Big lines (a clipboard) would fill the memory long before the queue.
                Sink::Plain { tx, behind }
                    if line.len() > BIG_LINE && tx.max_capacity() - tx.capacity() >= BIG_QUEUE =>
                {
                    behind.store(true, Ordering::SeqCst);
                    !tx.is_closed()
                }
                Sink::Plain { tx, behind } => match tx.try_send(line) {
                    Ok(()) => true,
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        behind.store(true, Ordering::SeqCst);
                        true
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => false,
                },
                Sink::Waiter(tx) => tx.send(params.clone()).is_ok(),
            }
        });
        st.events.subs = subs;
        self.changed.notify_waiters();
    }

    /// A machine lost changes: document readers must refetch, with our sequence,
    /// not the remote stream's. Terminal mirrors have already been refreshed.
    pub fn documents_missed(&self, st: &mut State) {
        let mut subs = std::mem::take(&mut st.events.subs);
        subs.retain(|sub| {
            if !sub.filter.wants_documents() || sub.filter.here_only {
                return true;
            }
            let line = notification("missed", self.snapshot(st, &sub.filter));
            match &sub.sink {
                Sink::Framed { conn, channel } => {
                    conn.with(|out| {
                        if !out.data_lines(*channel, line.as_bytes()) {
                            out.data(*channel, line.as_bytes());
                        }
                    });
                    true
                }
                Sink::Plain { tx, behind } => match tx.try_send(line) {
                    Ok(()) => true,
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        behind.store(true, Ordering::SeqCst);
                        true
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => false,
                },
                Sink::Waiter(_) => true,
            }
        });
        st.events.subs = subs;
    }

    /// The line a plain subscriber that fell behind gets instead of its backlog.
    pub fn missed_line(&self, st: &State, filter: &Filter) -> String {
        notification("missed", self.snapshot(st, filter))
    }
}

pub fn heartbeat_line(seq: u64) -> String {
    notification("heartbeat", json!({"seq": seq}))
}

#[cfg(test)]
mod tests {
    use super::Filter;

    fn filter(docs: &[&str], terminal: Option<&str>) -> Filter {
        Filter {
            terminal: terminal.map(String::from),
            docs: docs.iter().map(|p| (*p).to_string()).collect(),
            ..Filter::default()
        }
    }

    #[test]
    fn a_document_subscriber_hears_the_names_it_named() {
        let f = filter(&["app", "job.*"], None);
        assert!(f.wants_doc("app"));
        assert!(!f.wants_doc("app2"), "an exact name is not a prefix");
        assert!(f.wants_doc("job.7"), "a trailing star is a prefix");
        assert!(f.wants_doc("job."), "an empty tail still matches the prefix");
        assert!(!f.wants_doc("jobs"), "the prefix includes its dot");
    }

    #[test]
    fn no_names_means_every_document_unless_a_terminal_is_selected() {
        assert!(filter(&[], None).wants_doc("anything"));
        assert!(!filter(&[], Some("t7")).wants_doc("anything"));
        assert!(filter(&["app"], Some("t7")).wants_doc("app"), "a named document is heard beside a terminal");
    }

    #[test]
    fn naming_documents_alone_asks_for_documents_alone() {
        let docs_only = filter(&["app"], None);
        assert!(!docs_only.wants_terminals(), "nothing asked for terminals");
        assert!(docs_only.wants_doc("app"));
        let both = filter(&["app"], Some("t7"));
        assert!(both.wants_terminals(), "a terminal was named too");
        assert!(both.wants_doc("app"));
        let terminals_only = filter(&[], Some("t7"));
        assert!(terminals_only.wants_terminals());
        assert!(!terminals_only.wants_doc("app"), "it named no document");
        let everything = filter(&[], None);
        assert!(everything.wants_terminals() && everything.wants_doc("app"));
    }

    #[test]
    fn naming_topics_narrows_like_naming_documents() {
        let topics = |docs, terminal| Filter { topics: vec!["tui.*".into()], ..filter(docs, terminal) };
        let alone = topics(&[], None);
        assert!(!alone.wants_terminals() && !alone.wants_doc("app") && !alone.wants_documents());
        assert!(topics(&["app"], None).wants_doc("app"));
        assert!(topics(&[], Some("t7")).wants_terminals());
    }

    #[test]
    fn a_document_reader_cares_about_a_lost_stream() {
        assert!(filter(&[], None).wants_documents());
        assert!(!filter(&[], Some("t7")).wants_documents());
        assert!(filter(&["app"], Some("t7")).wants_documents());
    }
}
