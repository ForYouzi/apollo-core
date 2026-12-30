//! Parents and children: news about a child is typed into its parent agent
//! as a marked note, only when the parent can take it and hasn't seen it.

use crate::input::{Step, paste};
use crate::rpc::RpcError;
use crate::runtime::{Core, State, now_ms};
use crate::terminals::{Terminal, parse_id};
use std::sync::Arc;
use std::time::Duration;

/// Work that can't happen on the thread that noticed it.
pub enum Job {
    /// Try to type pending notes into this parent.
    Notes(u32),
    /// The parent finished: end children that asked to die with it.
    Orphaned(u32),
    /// News for a parent on a core that dialed in (`desktop/t3`).
    NotesAfar(String),
    /// See what is in front there.
    Look(u32),
}

fn parent_id(t: &Terminal) -> Option<u32> {
    t.parent.as_deref().and_then(parse_id)
}

fn says(t: &Terminal, word: &str) -> bool {
    t.is_live() && crate::status::state(t) == Some(word)
}

fn blocked(t: &Terminal) -> bool {
    says(t, "blocked")
}

/// Blocked or errored: stuck in a way it can't report itself.
fn stuck(t: &Terminal) -> bool {
    blocked(t) || says(t, "error")
}

/// The last lines a plain program wrote, for its exit note: blanks dropped,
/// long lines cut, no control characters (the note is typed in).
fn last_lines(text: &str) -> Vec<String> {
    const LINES: usize = 20;
    const WIDTH: usize = 300;
    let mut lines: Vec<String> = text
        .lines()
        .rev()
        .map(|l| l.chars().filter(|c| !c.is_control() || *c == '\t').take(WIDTH).collect::<String>())
        .filter(|l| !l.trim().is_empty())
        .take(LINES)
        .collect();
    lines.reverse();
    lines
}

/// A parent can take a note: a live agent with current status, not on a dialog
/// (typing could answer it) nor suspended (its shell would run it), with a program to type into. Never relies on the
/// sticky `reported` flag, which stays true after an agent exits back to a shell.
pub(crate) fn can_take_note(t: &Terminal) -> bool {
    t.is_live() && t.status.is_some() && !t.suspended && !blocked(t) && t.check_program().is_ok()
}

/// A queued remote note for a local parent terminal.
/// Retained in `State.afar_notes` until delivered or pruned so total queued + in-flight
/// notes stay bounded at `MAX_AFAR_NOTES_PER_PARENT`.
#[derive(Clone)]
pub struct AfarNote {
    pub seq: u64,
    pub text: String,
    pub grant: String,
    pub(crate) peer: Option<crate::network::Peer>,
}

/// What to call an agent, from its record: the name a person gave it, one from its run, its role,
/// its pane's, else its program's. Its address is its id; this can change, and two can have the same.
fn speaker(t: &serde_json::Value) -> String {
    let labels = &t["labels"];
    let names = [&labels["apollo.name"], &t["name"], &t["template"], &labels["apollo.pane-name"]];
    let mut names = names.into_iter().filter_map(|name| name.as_str()).map(in_a_tag);
    names.find(|name| crate::picker::cells(name) > 0).unwrap_or_else(|| in_a_tag(&crate::terminals::program(t)))
}

/// A name goes into a tag and a prompt: nothing that could end the one, act in the other, or show
/// it as something else (invisible characters, and those that turn the direction of a line).
fn in_a_tag(name: &str) -> String {
    let unseen = |c| {
        matches!(c, '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
            | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
            | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}'
            | '\u{e0000}'..='\u{e0fff}')
    };
    let plain = |c: &char| !c.is_control() && !unseen(*c) && !['<', '>', '"'].contains(c);
    name.chars().filter(plain).take(60).collect::<String>().trim().to_owned()
}

fn speaker_here(t: &Terminal) -> String {
    speaker(&serde_json::json!({
        "labels": t.labels, "name": t.name, "template": t.template, "argv": t.argv, "status": t.status,
    }))
}

fn tag(name: &str, id: &str, more: &str, text: &str) -> String {
    format!("<apc from=\"{name}\" id=\"{id}\"{more}>{text}</apc>")
}

/// Keeps the trailing lines that fit in `budget` bytes (trimming from the front
/// so the final diagnostic survives). If even the last line alone exceeds `budget`,
/// keeps its valid UTF-8 suffix.
fn fit_tail_lines(lines: &[String], budget: usize) -> Vec<&str> {
    if lines.is_empty() || budget == 0 {
        return Vec::new();
    }
    let mut kept = Vec::new();
    let mut used = 0usize;
    for line in lines.iter().rev() {
        let sep = usize::from(!kept.is_empty());
        if used + sep + line.len() <= budget {
            kept.push(line.as_str());
            used += sep + line.len();
        } else {
            if kept.is_empty() {
                let mut start = line.len().saturating_sub(budget);
                while start < line.len() && !line.is_char_boundary(start) {
                    start += 1;
                }
                if start < line.len() {
                    kept.push(&line[start..]);
                }
            }
            break;
        }
    }
    kept.reverse();
    kept
}

/// What a child can't say itself: it is blocked, it hit an error, or it is
/// gone. Everything else it reports with apc send. `address`: the child as
/// its parent calls it (`rohan/t7` from another machine). `last`: the last
/// lines of a plain program that ended, shown before where to read more.
fn note(t: &Terminal, address: &str, last: &[String], max_bytes: Option<usize>) -> String {
    let status = crate::status::active(t);
    let (what, look) = if blocked(t) {
        let kind = status.and_then(|s| s.kind.as_deref()).unwrap_or("waiting");
        (format!("is blocked ({kind})"), "See")
    } else if stuck(t) {
        match status.and_then(|s| s.msg.lines().next()).map(|m| m.trim_end_matches('.')).filter(|m| !m.is_empty()) {
            Some(msg) => (format!("hit an error: {}", msg.chars().take(200).collect::<String>()), "See"),
            None => ("hit an error".into(), "See"),
        }
    } else {
        let how = match (t.exit_code, t.signal) {
            (Some(code), _) => format!("exit {code}"),
            (_, Some(sig)) => format!("signal {sig}"),
            _ => t.reason.clone().unwrap_or_else(|| "ended".into()),
        };
        (format!("exited ({how})"), "Read")
    };
    let head = format!("<apc>{} ({address}) {what}", speaker_here(t));
    let tail = format!("{look}: apc read {address}</apc>");
    let kept: Vec<&str> = match max_bytes {
        Some(limit) => {
            let overhead = head.len() + ". Last lines:\n\n".len() + tail.len();
            fit_tail_lines(last, limit.saturating_sub(overhead))
        }
        None => last.iter().map(String::as_str).collect(),
    };
    if kept.is_empty() {
        format!("{head}. {tail}")
    } else {
        format!("{head}. Last lines:\n{}\n{tail}", kept.join("\n"))
    }
}

impl Core {
    /// The note about child `id`, called `address` by its parent.
    fn note_for(&self, st: &State, id: u32, address: &str, max_bytes: Option<usize>) -> String {
        let t = &st.reg.terminals[&id];
        // Any end the parent hasn't seen is news, a success too: a background
        // build that worked is what it waits to hear. A plain program's shows its last lines.
        let last = match !t.is_live() && !t.reported {
            true => last_lines(&self.with_screen(st, id, |s, _| s.plain_text()).unwrap_or_default()),
            false => Vec::new(),
        };
        note(t, address, &last, max_bytes)
    }

    /// Something notable happened to `id` (a turn ended, it got stuck, it exited).
    pub fn news(&self, st: &mut State, id: u32) {
        let Some(t) = st.reg.terminals.get_mut(&id) else { return };
        t.news += 1;
        if std::mem::take(&mut t.told_parent) && !stuck(t) && t.is_live() {
            t.seen = t.news; // a turn that ended after reporting to the parent
        }
        match (parent_id(t), &t.parent) {
            (Some(p), _) if t.notify => drop(self.jobs.send(Job::Notes(p))),
            (None, Some(afar)) if t.notify => {
                let parent = afar.clone();
                drop(self.jobs.send(Job::NotesAfar(crate::remote::stable_address(st, &parent))));
            }
            _ => {}
        }
    }

    /// The caller looked at `id`; if it is the parent, that news is seen.
    pub fn saw(&self, caller: Option<&str>, id: u32) {
        let mut st = self.lock();
        let caller = caller.map(|c| crate::remote::display_address(&st, c));
        if let Some(t) = st.reg.terminals.get_mut(&id)
            && caller.is_some()
            && t.parent == caller
            && t.seen < t.news
        {
            t.seen = t.news;
            t.seen_ms = Some(now_ms());
            self.save(&st);
        }
    }

    /// Text from the agent `from` (a caller address) to the agent `to`, wrapped in
    /// a tag that says who sent it. As is when either isn't an agent: a person,
    /// a shell, a dialog. `reach`: also say how to answer (a worker's first message).
    pub fn tagged(&self, from: Option<&str>, to: u32, text: &str, reach: bool) -> String {
        // `notes = false`: nothing apc adds on its own, tags included.
        if !self.notes_on() {
            return text.to_string();
        }
        let st = self.lock();
        let sender = from.and_then(parse_id).filter(|f| *f != to).and_then(|f| st.reg.terminals.get(&f));
        let target = st.reg.terminals.get(&to).filter(|t| !t.suspended); // else its shell gets it
        // A child on another machine calling back (`rohan/t7`), not a shell there (`rohan/ppid:12`).
        if let Some((core, id)) = from.and_then(|f| f.split_once('/')).and_then(|(c, t)| Some((c, parse_id(t)?)))
            && target.is_some_and(|t| t.status.is_some())
        {
            // Only the machine it is on says what it is called.
            let on = st.machines.iter().find(|m| m.id == core || m.name == core);
            let address = crate::terminals::address(id);
            let afar = in_a_tag(&crate::remote::display_address(&st, &format!("{core}/{address}")));
            let records = on.and_then(|m| st.mirrors.get(&m.id)?.get(&format!("{}/{address}", m.name)));
            return tag(&records.map_or_else(|| afar.clone(), speaker), &afar, "", text);
        }
        match sender.filter(|s| s.reported && target.is_some_and(|t| t.reported)) {
            Some(s) => {
                let more = format!(" reach=\"apc send {} when done or stuck\"", s.address);
                tag(&speaker_here(s), &s.address, if reach { &more } else { "" }, text)
            }
            None => text.to_string(),
        }
    }

    /// Children of `parent` that are stuck or gone with news it hasn't seen,
    /// been told, or isn't already waiting for.
    fn unseen(&self, st: &State, address: &str) -> Vec<u32> {
        let key = crate::remote::stable_address(st, address);
        st.reg
            .terminals
            .values()
            .filter(|t| t.parent.as_deref() == Some(address) && t.notify)
            .filter(|t| t.news > t.seen.max(t.noted) && (stuck(t) || !t.is_live()))
            .filter(|t| !st.waited_removals.contains(&t.id()) && !st.waiting.contains_key(&(key.clone(), t.id())))
            .map(Terminal::id)
            .collect()
    }

    /// Runs jobs for as long as the core runs.
    pub async fn run_jobs(self: Arc<Self>, mut jobs: tokio::sync::mpsc::UnboundedReceiver<Job>) {
        // What a parent here was not told before core restarted.
        {
            let st = self.lock();
            let parents: std::collections::BTreeSet<u32> =
                st.reg.terminals.values().filter(|t| t.news > t.seen.max(t.noted)).filter_map(parent_id).collect();
            for parent in parents {
                if !self.unseen(&st, &crate::terminals::address(parent)).is_empty() {
                    let _ = self.jobs.send(Job::Notes(parent));
                }
            }
        }
        while let Some(job) = jobs.recv().await {
            match job {
                Job::Notes(parent) => {
                    let start = self.lock().note_tasks.insert(parent);
                    if start {
                        tokio::spawn(self.clone().deliver_notes(parent));
                    }
                }
                Job::Look(id) => {
                    let core = self.clone();
                    tokio::spawn(async move {
                        core.lock().looks.remove(&id);
                        core.look_in_front(id).await;
                    });
                }
                Job::NotesAfar(parent) => {
                    let mut st = self.lock();
                    let parent = crate::remote::display_address(&st, &parent);
                    let Some((called, network)) = crate::remote::called_there(&st, &parent) else { continue };
                    let kids = self.unseen(&st, &parent);
                    if kids.is_empty() {
                        continue;
                    }
                    let notes: Vec<String> = kids
                        .iter()
                        .map(|id| {
                            self.note_for(
                                &st,
                                *id,
                                &format!("{called}/{}", crate::terminals::address(*id)),
                                network.then_some(crate::remote::MAX_AFAR_NOTE_BYTES),
                            )
                        })
                        .collect();
                    for id in &kids {
                        let t = st.reg.terminals.get_mut(id).expect("listed");
                        t.noted = t.noted.max(t.news);
                    }
                    self.save(&st);
                    crate::remote::tell_peer(&self, &mut st, &parent, &notes);
                }
                Job::Orphaned(parent) => {
                    let address = crate::terminals::address(parent);
                    let kids: Vec<u32> = {
                        let mut st = self.lock();
                        let kids: Vec<u32> = st
                            .reg
                            .terminals
                            .values()
                            .filter(|t| {
                                t.is_live() && t.die_with_parent && t.parent.as_deref() == Some(address.as_str())
                            })
                            .map(Terminal::id)
                            .collect();
                        st.killing.extend(&kids);
                        kids
                    };
                    let core = self.clone();
                    tokio::spawn(async move { core.kill(&kids).await });
                }
            }
        }
    }

    /// Types notes into `parent` whenever it can take them, until there are none.
    fn notes_on(&self) -> bool {
        crate::config::load(&self.paths.config).map(|c| c.notes.unwrap_or(true)).unwrap_or(true)
    }

    async fn deliver_notes(self: Arc<Self>, parent: u32) {
        let enabled = self.notes_on();
        loop {
            let ready = |st: &State| st.reg.terminals.get(&parent).is_none_or(|t| !t.is_live() || can_take_note(t));
            while !self.wait_for(Duration::from_secs(60), ready).await {}
            let alive = self.lock().reg.terminals.get(&parent).is_some_and(|t| t.is_live());
            if !alive || !enabled {
                break;
            }
            match self.type_note(parent).await {
                Ok(true) => continue,
                Ok(false) => {}
                Err(_) => continue, // it got busy while we waited for quiet: try again
            }
            let mut st = self.lock();
            if self.unseen(&st, &crate::terminals::address(parent)).is_empty() && !st.afar_notes.contains_key(&parent) {
                st.note_tasks.remove(&parent);
                return;
            }
        }
        self.lock().note_tasks.remove(&parent);
    }

    /// One batch of notes, built at typing time so stale news is dropped.
    /// Keeps pending remote notes in `State.afar_notes` until delivered so the per-parent
    /// cap covers in-flight retries, and drops notes whose sender peer has ended.
    pub(crate) async fn type_note(&self, parent: u32) -> Result<bool, RpcError> {
        let quiet = crate::config::delivery(&self.paths.config).notes_quiet.unwrap_or_else(crate::input::quiet);
        let to = self.meant(parent).await;
        let typed = self
            .type_in(parent, quiet, true, to, |st, t| {
                if !can_take_note(t) {
                    return Err(RpcError::new("busy", "the parent got busy", ""));
                }
                let kids = self.unseen(st, &crate::terminals::address(parent));
                let mut text: Vec<String> =
                    kids.iter().map(|id| self.note_for(st, *id, &st.reg.terminals[id].address, None)).collect();
                let mut delivered_seqs = Vec::new();
                let mut stale_seqs = Vec::new();
                if let Some(notes) = st.afar_notes.get(&parent) {
                    for note in notes {
                        if !t.afar.contains(&note.grant)
                            || note.peer.as_ref().is_some_and(crate::network::Peer::is_ended)
                        {
                            stale_seqs.push(note.seq);
                            continue;
                        }
                        text.push(note.text.clone());
                        delivered_seqs.push(note.seq);
                    }
                }
                if kids.is_empty() && delivered_seqs.is_empty() {
                    return Ok(((Vec::new(), delivered_seqs, stale_seqs), Vec::new()));
                }
                let told = kids.iter().map(|id| (*id, st.reg.terminals[id].news)).collect();
                let bracketed = st.screens.get(&parent).is_some_and(|s| s.dec_mode(2004));
                let steps = vec![
                    Step::Write(paste(bracketed, &text.join("\n"))),
                    Step::Pause(crate::input::PASTE_GAP),
                    Step::Submit(b"\r".to_vec()),
                ];
                Ok(((told, delivered_seqs, stale_seqs), steps))
            })
            .await;
        let (told, delivered_seqs, stale_seqs) = match typed {
            Ok(out) => out,
            Err(e) => {
                {
                    let mut st = self.lock();
                    let afar = st.reg.terminals.get(&parent).map(|t| t.afar.clone());
                    if let Some(queue) = st.afar_notes.get_mut(&parent) {
                        match afar {
                            Some(afar) => queue.retain(|n| {
                                afar.contains(&n.grant) && !n.peer.as_ref().is_some_and(crate::network::Peer::is_ended)
                            }),
                            None => queue.clear(),
                        }
                        if queue.is_empty() {
                            st.afar_notes.remove(&parent);
                        }
                    }
                }
                if matches!(e.kind.as_str(), "busy" | "refused") {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                return Err(e);
            }
        };
        let sent_afar = !delivered_seqs.is_empty();
        let mut st = self.lock();
        if (!delivered_seqs.is_empty() || !stale_seqs.is_empty())
            && let Some(queue) = st.afar_notes.get_mut(&parent)
        {
            queue.retain(|n| !delivered_seqs.contains(&n.seq) && !stale_seqs.contains(&n.seq));
            if queue.is_empty() {
                st.afar_notes.remove(&parent);
            }
        }
        for (id, news) in &told {
            if let Some(t) = st.reg.terminals.get_mut(id) {
                t.noted = t.noted.max(*news);
            }
        }
        self.save(&st);
        Ok(!told.is_empty() || sent_afar)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminals::{NewTerminal, Registry};

    #[test]
    fn notes_say_what_happened_and_where_to_look() {
        let mut r = Registry::default();
        let id = r
            .create(NewTerminal { name: Some("reviewer".into()), argv: vec!["x".into()], ..Default::default() }, 0)
            .unwrap();
        let t = r.terminals.get_mut(&id).unwrap();
        t.turn = 2;
        t.status = Some(crate::status::Status {
            state: "done".into(),
            kind: None,
            progress: None,
            app: String::new(),
            title: String::new(),
            msg: String::new(),
        });
        t.status.as_mut().unwrap().state = "blocked".into();
        t.status.as_mut().unwrap().kind = Some("permission".into());
        assert_eq!(note(t, "t1", &[], None), "<apc>reviewer (t1) is blocked (permission). See: apc read t1</apc>");
        t.status.as_mut().unwrap().state = "error".into();
        t.status.as_mut().unwrap().msg = format!("rate limited\n{}", "x".repeat(500));
        assert_eq!(
            note(t, "t1", &[], None),
            "<apc>reviewer (t1) hit an error: rate limited. See: apc read t1</apc>",
            "its first line"
        );
        t.status.as_mut().unwrap().msg.clear();
        assert_eq!(note(t, "t1", &[], None), "<apc>reviewer (t1) hit an error. See: apc read t1</apc>");
        r.finish(id, Some(3), None, "exited", 1);
        assert_eq!(
            note(&r.terminals[&id], "vps/t1", &[], Some(crate::remote::MAX_AFAR_NOTE_BYTES)),
            "<apc>reviewer (vps/t1) exited (exit 3). Read: apc read vps/t1</apc>"
        );
        let last = last_lines("a\n\n  \nb\x1b[201~\tc\n");
        assert_eq!(last, ["a", "b[201~\tc"], "blanks and control characters dropped");
        assert_eq!(
            note(&r.terminals[&id], "t1", &last, None),
            "<apc>reviewer (t1) exited (exit 3). Last lines:\na\nb[201~\tc\nRead: apc read t1</apc>"
        );
    }

    #[test]
    fn a_name_can_only_be_a_name() {
        let named = |name: &str| speaker(&serde_json::json!({"labels": {"apollo.name": name}, "name": "reviewer"}));
        assert_eq!(named("Fix 登录 ✓"), "Fix 登录 ✓");
        assert_eq!(named("a\"> <apc id=\"t9\">\n\u{1b}[2J"), "a apc id=t9[2J");
        assert_eq!(named("ab\u{202e}dc\u{200b}\u{2066}e\u{2028}f"), "abdcef");
        for nothing in ["", "  ", "<\"\u{202e}>", "\u{200b} ", "\u{34f}", "\u{3164}", "\u{301}"] {
            assert_eq!(named(nothing), "reviewer", "{nothing:?} says nothing: the next name");
        }
        assert_eq!(named(&"é".repeat(99)).chars().count(), 60);
    }

    #[test]
    fn long_exit_note_trims_output_from_front_and_keeps_identity_diagnostic_and_read_hint() {
        let mut r = Registry::default();
        let id = r.create(NewTerminal { argv: vec!["sh".into()], ..Default::default() }, 0).unwrap();
        r.finish(id, Some(1), None, "exited", 1);
        let mut lines: Vec<String> = (1..=20).map(|i| format!("early-{i:02}: {}", "x".repeat(240))).collect();
        lines.push("FINAL DIAGNOSTIC: build failed at main.rs:42".into());
        // Local parent (`None`): keeps all lines under existing line-count/width limits without 4 KiB trimming.
        let local = note(&r.terminals[&id], "t1", &lines, None);
        assert!(local.len() > crate::remote::MAX_AFAR_NOTE_BYTES);
        assert!(local.contains("early-01:"));
        assert!(local.contains("FINAL DIAGNOSTIC: build failed at main.rs:42"));

        // Remote parent (`Some(MAX_AFAR_NOTE_BYTES)`): trims from the front so identity, diagnostic, and read hint fit.
        let rendered = note(&r.terminals[&id], "vps/t1", &lines, Some(crate::remote::MAX_AFAR_NOTE_BYTES));
        assert!(rendered.len() <= crate::remote::MAX_AFAR_NOTE_BYTES, "len={}", rendered.len());
        assert!(rendered.starts_with("<apc>sh (vps/t1) exited (exit 1). Last lines:\n"));
        assert!(rendered.contains("FINAL DIAGNOSTIC: build failed at main.rs:42"));
        assert!(rendered.ends_with("\nRead: apc read vps/t1</apc>"));
        assert!(!rendered.contains("early-01:"), "earliest lines should be trimmed from the front");

        // Even a single oversized multibyte line keeps its valid UTF-8 suffix plus identity and read hint.
        let huge_single = vec![format!("{}TAIL_OK", "é".repeat(3000))];
        let rendered_huge = note(&r.terminals[&id], "vps/t1", &huge_single, Some(crate::remote::MAX_AFAR_NOTE_BYTES));
        assert!(rendered_huge.len() <= crate::remote::MAX_AFAR_NOTE_BYTES);
        assert!(rendered_huge.contains("TAIL_OK"));
        assert!(rendered_huge.ends_with("\nRead: apc read vps/t1</apc>"));
    }

    #[test]
    fn a_kept_parent_without_a_program_takes_no_note_until_it_has_one() {
        let mut r = Registry::default();
        let id = r.create(NewTerminal { argv: vec!["x".into()], keep: true, ..Default::default() }, 0).unwrap();
        let idle = crate::status::Status {
            state: "idle".into(),
            kind: None,
            progress: None,
            app: String::new(),
            title: String::new(),
            msg: String::new(),
        };
        let t = r.terminals.get_mut(&id).unwrap();
        t.reported = true;
        t.pid = Some(42);
        // Sticky `reported` without a live status (agent exited back to shell) must NOT take notes.
        assert!(!can_take_note(t));
        t.status = Some(idle.clone());
        assert!(can_take_note(t));
        for reason in ["signaled", "spawn_pending"] {
            t.pid = None;
            t.reason = Some(reason.into());
            assert!(!can_take_note(t), "{reason}: typing would fail, and the delivery loop would retry at once");
        }
        t.pid = Some(43);
        t.reason = None;
        t.reported = false; // a fresh shell, as recovery leaves it
        t.status = None;
        assert!(!can_take_note(t));
        t.reported = true;
        t.status = Some(idle);
        assert!(can_take_note(t), "its new program reported");
    }
}
