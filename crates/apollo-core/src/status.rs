//! Status facts from OSC 7501, kept per terminal exactly as reported.
//! A report replaces its record; `clear` removes a record and its children.
//! The turn goes up each time the root record leaves `working`, for any reason.

use crate::terminals::Terminal;
use ghostty_vt::StatusReport;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

const MAX_RECORDS: usize = 256;

/// One 7501 record. Words are the program's own; nothing is translated.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug, PartialEq)]
pub struct Status {
    /// idle, working, done, blocked or error.
    pub state: String,
    /// permission, question or auth (blocked only, when the program said).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// 0..100 (working or blocked, when the program said).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<u8>,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub app: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub msg: String,
}

impl Status {
    fn from(r: &StatusReport) -> Status {
        Status {
            state: r.state.into(),
            kind: r.kind.map(Into::into),
            progress: r.progress,
            app: r.app.clone(),
            title: r.title.clone(),
            msg: r.message.clone(),
        }
    }

    /// The report again as OSC 7501, for a new viewer's first paint.
    pub fn encode(&self, id: &str) -> String {
        let mut fields = vec![format!("state={}", self.state)];
        let mut push = |key: &str, value: &str| {
            if !value.is_empty() {
                fields.push(format!("{key}={value}"));
            }
        };
        push("id", id);
        push("kind", self.kind.as_deref().unwrap_or(""));
        push("progress", &self.progress.map(|p| p.to_string()).unwrap_or_default());
        push("app", &self.app);
        push("title", &base64(self.title.as_bytes()));
        push("msg", &base64(self.msg.as_bytes()));
        format!("\x1b]7501;{}\x1b\\", fields.join(":"))
    }
}

/// The program itself, in `status_by`: its OSC 7501, or a report that names no source.
pub(crate) const PROGRAM: &str = "terminal";

/// Who reported a record from outside the terminal.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug, PartialEq)]
pub struct Reporter {
    by: String,
    weak: bool,
}

/// How a report from outside the terminal came (`terminal.report`).
#[derive(Default, Clone, Debug, PartialEq)]
pub struct Source {
    pub name: Option<String>,
    /// Its order among this source's reports.
    pub seq: Option<u64>,
    /// Never over what the program, or anyone sure of it, said.
    pub weak: bool,
}

/// What a report changed, for events and waiters.
#[derive(Default, Debug, PartialEq)]
pub struct Change {
    pub status: bool,
    /// A fresh root report, not a child record or an unchanged recovery replay.
    pub root_report: bool,
    pub turn_ended: bool,
    /// It just got stuck: blocked on the user or errored (wasn't that before).
    pub stuck: bool,
    /// `suspended` changed.
    pub suspended: bool,
}

/// Whether it reported anything that still stands.
pub fn stands(t: &Terminal) -> bool {
    t.status.is_some() || !t.records.is_empty()
}

/// The terminal's active status record: the root record if present, otherwise a
/// blocked child record (e.g. a startup trust dialog before the main session reports).
pub fn active(t: &Terminal) -> Option<&Status> {
    t.status.as_ref().or_else(|| t.records.values().find(|s| s.state == "blocked"))
}

/// Effective status word from a terminal: root if present, else `"blocked"` if any
/// child record is blocked, else `None`.
pub fn state(t: &Terminal) -> Option<&str> {
    active(t).map(|s| s.state.as_str())
}

/// Effective status word from a `status` event's `data` payload.
pub fn event_state(data: &serde_json::Value) -> Option<&str> {
    data["status"]["state"]
        .as_str()
        .or_else(|| data["records"].as_object()?.values().find_map(|s| s["state"].as_str().filter(|w| *w == "blocked")))
}

pub(crate) fn working(t: &Terminal) -> bool {
    t.status.as_ref().is_some_and(|s| s.state == "working")
}

fn end_turn(t: &mut Terminal, was_working: bool) -> bool {
    let ended = was_working && !working(t);
    if ended {
        t.turn += 1;
    }
    ended
}

fn stuck(t: &Terminal) -> Option<&str> {
    state(t).filter(|w| *w == "blocked" || *w == "error")
}

fn word(t: &Terminal) -> Option<String> {
    state(t).map(String::from)
}

fn stamp(t: &mut Terminal, was: Option<String>) {
    if word(t) != was {
        t.status_ms = Some(crate::runtime::now_ms());
    }
}

/// `change` made to the records, and what that means.
fn changed(t: &mut Terminal, root_report: bool, change: impl FnOnce(&mut Terminal)) -> Change {
    let (was_working, was_word) = (working(t), word(t));
    let was = stuck(t).map(String::from);
    t.reported = true;
    change(t);
    let Terminal { status, records, reporters, .. } = t;
    reporters.retain(|id, _| if id.is_empty() { status.is_some() } else { records.contains_key(id) });
    t.status_by = t.status.is_some().then(|| by(t, "").into());
    stamp(t, was_word);
    Change {
        status: true,
        root_report,
        turn_ended: end_turn(t, was_working),
        stuck: stuck(t).is_some() && stuck(t) != was.as_deref(),
        suspended: false,
    }
}

/// Who reported record `id` (empty: the root record).
fn by<'a>(t: &'a Terminal, id: &str) -> &'a str {
    t.reporters.get(id).map_or(PROGRAM, |r| r.by.as_str())
}

fn is_weak(t: &Terminal, id: &str) -> bool {
    t.reporters.get(id).is_some_and(|r| r.weak)
}

/// Nobody knows how it is: nothing was said, or only a guess. A question of a child is no guess.
pub(crate) fn is_guess(t: &Terminal) -> bool {
    let asks = t.records.iter().any(|(id, child)| child.state == "blocked" && !is_weak(t, id));
    !asks && (t.status.is_none() || is_weak(t, ""))
}

/// Whether anything was ever known about its state, if only by a guess. `reported`: it said so itself.
pub(crate) fn is_known(t: &Terminal) -> bool {
    t.reported || t.guessed
}

pub fn apply(t: &mut Terminal, r: &StatusReport) -> Change {
    changed(t, r.id.is_empty(), |t| {
        replace(t, r);
        question_wins(t, r);
    })
}

/// A child that asks for a person takes the place of a guess about the whole.
fn question_wins(t: &mut Terminal, r: &StatusReport) {
    if !r.id.is_empty() && r.state == "blocked" && is_weak(t, "") {
        t.status = None;
        t.reporters.remove("");
    }
}

/// A report from outside the terminal. `None`: it is late, less sure than what is there, or takes
/// back what its source didn't say, so nothing changed.
pub fn apply_from(t: &mut Terminal, r: &StatusReport, source: &Source) -> Option<Change> {
    let name = source.name.as_deref().unwrap_or(PROGRAM);
    if let Some(seq) = source.seq {
        if t.report_seqs.get(name).is_some_and(|last| seq <= *last) {
            return None;
        }
        if !t.report_seqs.contains_key(name) && t.report_seqs.len() >= MAX_RECORDS {
            t.report_seqs.pop_first();
        }
        t.report_seqs.insert(name.into(), seq);
    }
    let (clear, below) = (r.state == "clear", format!("{}/", r.id));
    let root = t.status.iter().map(|_| String::new());
    let mut touched: Vec<String> = root.chain(t.records.keys().cloned()).collect();
    touched.retain(|id| *id == r.id || (clear && (r.id.is_empty() || id.starts_with(&below))));
    let only_own = clear && source.name.is_some();
    if only_own {
        touched.retain(|id| by(t, id) == name);
    }
    let sure = |id: &String| !t.reporters.get(id).is_some_and(|r| r.weak);
    // A blocked child speaks for the terminal while there is no root record.
    let mut speaking = t.records.iter().filter(|(_, s)| r.id.is_empty() && s.state == "blocked").map(|(id, _)| id);
    if (clear && touched.is_empty()) || (source.weak && (touched.iter().any(sure) || speaking.any(sure))) {
        return None;
    }
    if only_own {
        let root = touched.iter().any(String::is_empty);
        let reported = t.reported;
        let change = changed(t, root, |t| {
            t.status.take_if(|_| root);
            t.records.retain(|id, _| !touched.contains(id));
        });
        t.reported = reported || !source.weak;
        return Some(change);
    }
    let reported = t.reported;
    let change = changed(t, r.id.is_empty(), |t| {
        replace(t, r);
        t.reporters.insert(r.id.clone(), Reporter { by: name.into(), weak: source.weak });
        if !source.weak {
            question_wins(t, r);
        }
    });
    (t.reported, t.guessed) = (reported || !source.weak, t.guessed || source.weak);
    Some(change)
}

fn replace(t: &mut Terminal, r: &StatusReport) {
    t.reporters.remove(&r.id);
    if r.state == "clear" {
        if r.id.is_empty() {
            t.status = None;
            t.records.clear();
        } else {
            let child = format!("{}/", r.id);
            t.records.retain(|id, _| *id != r.id && !id.starts_with(&child));
        }
    } else if r.id.is_empty() {
        t.status = Some(Status::from(r));
        t.name_reported();
    } else {
        // Over the limit, the record updated longest ago goes (approximated by first id).
        if !t.records.contains_key(&r.id) && t.records.len() >= MAX_RECORDS - 1 {
            let oldest = t.records.keys().next().cloned().expect("non-empty");
            t.records.remove(&oldest);
        }
        t.records.insert(r.id.clone(), Status::from(r));
    }
}

/// The program ended, or another took its place: its status facts reset.
pub fn reset(t: &mut Terminal) -> Change {
    let (was_working, was_word) = (working(t), word(t));
    let had = stands(t);
    t.status = None;
    t.records.clear();
    t.status_by = None;
    t.reporters.clear();
    t.report_seqs.clear();
    t.job = None;
    t.status_of = None;
    t.said_app = None;
    let suspended = std::mem::take(&mut t.suspended);
    stamp(t, was_word);
    Change { status: had, turn_ended: end_turn(t, was_working), suspended, ..Default::default() }
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (*b as u32) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() { TABLE[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminals::{NewTerminal, Registry};

    fn terminal() -> Terminal {
        let mut r = Registry::default();
        let new = NewTerminal { argv: vec!["x".into()], cwd: "/".into(), ..Default::default() };
        let id = r.create(new, 0).unwrap();
        r.terminals.remove(&id).unwrap()
    }

    fn report(state: &'static str, id: &str) -> StatusReport {
        StatusReport {
            state,
            kind: None,
            progress: None,
            id: id.into(),
            app: String::new(),
            title: String::new(),
            message: String::new(),
        }
    }

    #[test]
    fn the_turn_counts_every_way_of_leaving_working() {
        let mut t = terminal();
        assert!(!apply(&mut t, &report("idle", "")).turn_ended);
        apply(&mut t, &report("working", ""));
        assert!(apply(&mut t, &report("done", "")).turn_ended); // finished
        apply(&mut t, &report("working", ""));
        assert!(apply(&mut t, &report("idle", "")).turn_ended); // interrupted
        apply(&mut t, &report("working", ""));
        assert!(apply(&mut t, &report("blocked", "")).turn_ended); // asks permission
        apply(&mut t, &report("working", ""));
        assert!(apply(&mut t, &report("clear", "")).turn_ended); // cleared
        apply(&mut t, &report("working", ""));
        assert!(!apply(&mut t, &report("working", "sub")).turn_ended, "child records don't count");
        assert!(reset(&mut t).turn_ended); // exited
        assert_eq!(t.turn, 5);
        assert!(t.status.is_none() && t.reported);
    }

    #[test]
    fn the_status_time_moves_only_when_the_word_changes() {
        let mut t = terminal();
        assert_eq!(t.status_ms, None, "never said anything");
        apply(&mut t, &report("working", ""));
        let since = t.status_ms.expect("its first word");
        t.status_ms = Some(1);
        apply(&mut t, &report("working", ""));
        apply(&mut t, &report("done", "sub"));
        assert_eq!(t.status_ms, Some(1), "the same word again, or a child record");
        apply(&mut t, &report("done", ""));
        assert!(t.status_ms >= Some(since));
        t.status_ms = Some(1);
        reset(&mut t);
        assert!(t.status_ms > Some(1), "exiting clears the word");
    }

    #[test]
    fn getting_stuck_is_news_even_outside_a_turn() {
        let mut t = terminal();
        apply(&mut t, &report("idle", ""));
        assert!(apply(&mut t, &report("error", "")).stuck, "e.g. it failed while starting");
        assert!(!apply(&mut t, &report("error", "")).stuck, "once");
        assert!(apply(&mut t, &report("blocked", "")).stuck);
        assert!(!apply(&mut t, &report("idle", "")).stuck);
    }

    #[test]
    fn clear_removes_a_record_and_its_children() {
        let mut t = terminal();
        for id in ["build", "build/test", "buildx", "deploy"] {
            apply(&mut t, &report("working", id));
        }
        apply(&mut t, &report("clear", "build"));
        assert_eq!(t.records.keys().collect::<Vec<_>>(), ["buildx", "deploy"]);
    }

    #[test]
    fn reports_encode_back_to_what_the_parser_reads() {
        let mut screen = ghostty_vt::Terminal::new(80, 24, 1 << 20);
        let sent = StatusReport {
            state: "blocked",
            kind: Some("permission"),
            progress: Some(40),
            id: "a/b".into(),
            app: "claude-code".into(),
            title: "Run tests".into(),
            message: "Apply these changes?".into(),
        };
        screen.write(Status::from(&sent).encode("a/b").as_bytes());
        assert_eq!(screen.take_status_reports(), vec![sent]);
        assert_eq!(base64(b"Apply?"), "QXBwbHk/");
        assert_eq!(base64(b"ab"), "YWI=");
    }

    #[test]
    fn a_blocked_child_counts_only_when_root_is_absent() {
        let mut t = terminal();
        let mut trust = report("blocked", "startup/trust");
        trust.kind = Some("permission");

        let c = apply(&mut t, &trust);
        assert!(c.stuck && !c.root_report && !c.turn_ended);
        assert_eq!(state(&t), Some("blocked"));
        assert_eq!(active(&t).and_then(|s| s.kind.as_deref()), Some("permission"));
        assert!(!apply(&mut t, &trust).stuck, "stuck fires once");

        // A child error never makes a rootless terminal stuck.
        let mut t2 = terminal();
        assert!(!apply(&mut t2, &report("error", "sub")).stuck);
        assert_eq!(state(&t2), None);

        // Once root reports, root wins over child records and child changes never end turns.
        apply(&mut t, &report("working", ""));
        assert_eq!(state(&t), Some("working"));
        let c = apply(&mut t, &report("blocked", "sub"));
        assert!(!c.stuck && !c.turn_ended);
        assert_eq!(state(&t), Some("working"));
        assert_eq!(t.turn, 0);

        assert_eq!(
            event_state(&serde_json::json!({"status": null, "records": {"startup/trust": {"state": "blocked"}}})),
            Some("blocked")
        );
        assert_eq!(
            event_state(&serde_json::json!({"status": {"state": "working"}, "records": {"sub": {"state": "blocked"}}})),
            Some("working")
        );
    }
}
