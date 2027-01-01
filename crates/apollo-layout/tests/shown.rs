//! Panes that show a program of another machine.

use std::collections::{BTreeMap, BTreeSet};

use apollo_layout::{
    Intent, Layout, LiveTerminal, Made, Pane, Refused, Seen, Shown, Source, Split, Spot, What, label_changes, repair,
    show, show_tab, shown_panes, start_labels, tidy, unshow, view_id,
};
use serde_json::{Value, json};

const CORES: [&str; 3] = ["c0", "c1", "c2"];
const PLACE: (Split, f32, bool) = (Split::Right, 0.5, false);
const OLD: u64 = 1_000_000;

fn sources(layouts: &[Layout], now_ms: u64) -> Vec<Source<'_>> {
    layouts.iter().zip(CORES).map(|(layout, core)| Source { core, layout, fresh: true, now_ms }).collect()
}

fn read(workspaces: Value) -> Layout {
    Layout::read(json!({"schema": 1, "workspaces": workspaces})).unwrap()
}

/// A workspace with one tab: these programs side by side.
fn one_tab(name: &str, terminals: &[&str]) -> Layout {
    let pane = |at: usize| format!("w1:p{}", at + 1);
    let tree = (1..terminals.len()).fold(
        json!({"pane": pane(0)}),
        |first, at| json!({"split": "right", "ratio": 0.5, "first": first, "second": {"pane": pane(at)}}),
    );
    let panes: serde_json::Map<_, _> =
        terminals.iter().enumerate().map(|(at, id)| (pane(at), json!({"terminal": id, "number": at + 1}))).collect();
    let tab = json!({"id": "w1:t1", "name": name, "root": "w1:p1", "layout": tree, "panes": panes});
    read(json!([{"id": "w1", "name": "Shop", "cwd": "/", "tabs": [tab]}]))
}

fn act(layout: &mut Layout, intent: &Intent) -> Made {
    let done = layout.apply(intent).unwrap();
    assert!(done.kill.is_empty());
    *layout = Layout::read(json!(done.layout)).unwrap();
    assert_eq!(*layout, done.layout, "nothing in it is tidied away");
    done.made
}

fn act_all(layouts: &mut [Layout], writes: Vec<(usize, Intent)>) {
    for (at, intent) in writes {
        act(&mut layouts[at], &intent);
    }
}

/// Where each program is seen that isn't at its real pane.
fn pairs(layouts: &[Layout]) -> Vec<((usize, String), (usize, String))> {
    shown_panes(&sources(layouts, 0))
}

/// Nothing changed since the first look.
fn tidy_now(from: &[Source]) -> Vec<(usize, Intent)> {
    tidy(from, from)
}

fn place(at: usize, pane: &str) -> (usize, String) {
    (at, pane.to_owned())
}

fn beside(pane: &str) -> Spot {
    serde_json::from_value(json!({"beside": {"pane": pane, "split": "right", "ratio": 0.5}})).unwrap()
}

fn own_workspace() -> Spot {
    serde_json::from_value(json!({"new_workspace": {"cwd": "/"}})).unwrap()
}

/// Checkout with t1 here. On devbox t4, which is seen beside it in `w1:p2`, and t5.
fn mixed() -> [Layout; 2] {
    let mut all = [one_tab("Checkout", &["t1"]), one_tab("api", &["t4", "t5"])];
    let writes = show(&sources(&all, 5), (1, "w1:p1"), (0, beside("w1:p1")), 1).unwrap();
    assert_eq!(writes.iter().map(|(at, _)| *at).collect::<Vec<_>>(), [0, 1]);
    act(&mut all[0], &writes[0].1);
    assert!(pairs(&all).is_empty(), "nobody sees it yet");
    act(&mut all[1], &writes[1].1);
    assert_eq!(pairs(&all), [(place(1, "w1:p1"), place(0, "w1:p2"))]);
    assert!(tidy_now(&sources(&all, OLD)).is_empty());
    all
}

fn by() -> Value {
    json!({"computer": "c", "pid": 1, "started_ms": 1})
}

fn begin(content: Value, to: Value) -> Intent {
    let begin = json!({"do": "begin", "op": "o", "content": content, "to": to, "by": by(), "now_ms": 1});
    serde_json::from_value(begin).unwrap()
}

fn started() -> Intent {
    Intent::Started { op: "o".into(), terminal: "t9".into(), now_ms: 2 }
}

#[test]
fn a_program_is_seen_where_its_real_pane_says() {
    let all = mixed();
    // The showing pane goes into another workspace, and a thousand others move after it.
    let mut moved = all.clone();
    let there = act(&mut moved[0], &Intent::MovePane { pane: "w1:p2".into(), to: own_workspace() }).pane.unwrap();
    for number in 0..1100 {
        moved[0].add_moved(format!("w9:p{}", number + 1), "w1:p1".into());
    }
    assert_eq!(pairs(&moved), [(place(1, "w1:p1"), place(0, &there))]);
    assert!(tidy_now(&sources(&moved, OLD)).is_empty());
    // An older client moves the real pane to another workspace: it is seen there.
    let mut moved = all.clone();
    act(&mut moved[1], &Intent::MovePane { pane: "w1:p1".into(), to: own_workspace() });
    assert!(pairs(&moved).is_empty());
    // A window that doesn't know the machine of the tab shows the real pane.
    assert!(shown_panes(&sources(&all, 0)[1..]).is_empty());
    // Two name the same one, or it is for another machine.
    let mut two = all.clone();
    let shown = Shown::new("c0", &view_id(1), 5);
    act(&mut two[1], &Intent::SeenIn { terminal: "t5".into(), shown });
    assert_eq!(pairs(&two), [(place(1, "w1:p1"), place(0, "w1:p2"))], "the first one");
    let left = tidy_now(&sources(&two, OLD));
    assert_eq!(left, [(1, Intent::SeenHome { pane: "w1:p2".into(), view: view_id(1) })]);
    act_all(&mut two, left);
    assert_eq!(pairs(&two), pairs(&all));
    let other = [all[0].clone(), Layout::default(), all[1].clone()];
    assert!(pairs(&other).is_empty(), "a copy of that machine");
}

#[test]
fn it_moves_on_and_goes_home() {
    let all = mixed();
    let [here, devbox] = all.clone();
    let mut three = [here, devbox, one_tab("rank", &["t7"])];
    let writes = show(&sources(&three, 5), (1, "w1:p1"), (2, beside("w1:p1")), 2).unwrap();
    assert_eq!(writes.iter().map(|(at, _)| *at).collect::<Vec<_>>(), [2, 1, 0], "the old one goes last");
    for (at, intent) in writes {
        act(&mut three[at], &intent);
        assert_eq!(pairs(&three).len(), 1, "one place after each write");
    }
    assert_eq!(pairs(&three), [(place(1, "w1:p1"), place(2, "w1:p2"))]);
    assert_eq!(three[0].workspaces[0].tabs[0].panes.len(), 1);

    let mut back = all.clone();
    let writes = unshow(&sources(&all, 5), (1, "w1:p1")).unwrap();
    act_all(&mut back, writes);
    assert!(pairs(&back).is_empty() && back[0].panes().count() == 1);
    assert!(unshow(&sources(&back, 5), (1, "w1:p1")).unwrap().is_empty());

    // Away, or not there.
    let mut from = sources(&all, 5);
    from[1].fresh = false;
    for real in [(1, "w1:p1"), (0, "w1:p2"), (0, "w1:p9"), (7, "w1:p1")] {
        let refused = show(&from, real, (0, beside("w1:p1")), 3);
        assert!(matches!(refused, Err(Refused::NotFound(_))), "{real:?}");
    }
    assert!(matches!(show(&from, (0, "w1:p1"), (7, beside("w1:p1")), 3), Err(Refused::NotFound(_))));
}

#[test]
fn it_stays_when_the_program_is_another_one() {
    let mut all = mixed();
    act(&mut all[1], &begin(json!({"number": 0}), json!({"again": {"pane": "w1:p1"}})));
    all[1] = all[1].apply(&started()).unwrap().layout;
    assert_eq!(all[1].panes().next().unwrap().3.terminal.as_deref(), Some("t9"));
    assert_eq!(pairs(&all), [(place(1, "w1:p1"), place(0, "w1:p2"))]);
}

#[test]
fn a_program_can_start_right_there() {
    for to in [json!({"new_tab": {"workspace": "w1"}}), json!({"new_workspace": {"cwd": "/", "name": "Shop"}})] {
        let mut all = mixed();
        let content = Pane::showing("c1", &view_id(3), 5);
        act(&mut all[0], &Intent::Show { content: Box::new(content), to: beside("w1:p1") });
        let content = json!({"number": 0, "shown": Shown::new("c0", &view_id(3), 5)});
        act(&mut all[1], &begin(content, to));
        // So an older client can finish it, which doesn't know that it is missing.
        let said = all[1].pending["o"].content.as_ref().unwrap().extra["shown"]["space"].clone();
        assert_eq!(said, all[1].pending["o"].pane.split(':').next().unwrap());
        assert!(tidy_now(&sources(&all, OLD)).is_empty(), "it is on its way");
        act(&mut all[1], &started());
        assert_eq!(pairs(&all).len(), 2);
    }
}

#[test]
fn a_whole_tab_goes_into_one_of_another_machine() {
    let mut all = [one_tab("Checkout", &["t1", "t2"]), one_tab("api", &["t4", "t5"]), one_tab("rank", &["t7"])];
    // In it is one of trainer, and one that only a client knows.
    let writes = show(&sources(&all, 5), (2, "w1:p1"), (1, beside("w1:p2")), 1).unwrap();
    act_all(&mut all, writes);
    let notes = json!({"do": "show", "content": {"number": 0, "app": {"mod": "notes"}}, "to": {"beside": {"pane": "w1:p1", "split": "down", "ratio": 0.5}}});
    act(&mut all[1], &serde_json::from_value(notes).unwrap());

    let into = || (0, What::Tab("w1:t1".into()));
    let writes = show_tab(&sources(&all, 7), (1, "w1:t1"), into(), PLACE, 2).unwrap();
    assert_eq!(writes.iter().map(|(at, _)| *at).collect::<Vec<_>>(), [0, 1, 1, 2, 1]);
    for (at, intent) in writes {
        act(&mut all[at], &intent);
        let seen: BTreeSet<_> = pairs(&all).into_iter().map(|(_, seen)| seen).collect();
        assert_eq!(seen.len(), pairs(&all).len());
    }
    let tree = json!(all[0].workspaces[0].tabs[0].layout);
    let moved = &tree["second"];
    let all_three = [&moved["first"], &moved["second"]["first"], &moved["second"]["second"]];
    let seen: BTreeMap<_, _> = pairs(&all).into_iter().collect();
    let of = [place(1, "w1:p1"), place(1, "w1:p2"), place(2, "w1:p1")].map(|real| seen[&real].clone());
    assert_eq!(of, all_three.map(|leaf| place(0, leaf["pane"].as_str().unwrap())), "with its own splits: {tree}");
    assert!(tidy_now(&sources(&all, OLD)).is_empty());
    assert_eq!(all[1].workspaces[0].tabs[0].panes.len(), 3, "the real ones stay, and what one client knows");

    // All of it is seen elsewhere.
    let refused = |from: &[Source], tab, into| show_tab(from, tab, into, PLACE, 3).unwrap_err();
    assert!(matches!(refused(&sources(&all, 7), (1, "w1:t1"), into()), Refused::Invalid(_)));
    assert!(matches!(refused(&sources(&all, 7), (1, "w1:t9"), into()), Refused::NotFound(_)));
    assert!(matches!(refused(&sources(&all[..1], 7), (0, "w1:t1"), (1, into().1)), Refused::NotFound(_)));
    assert!(matches!(refused(&sources(&all[..1], 7), (1, "w1:t1"), into()), Refused::NotFound(_)));
    let mut from = sources(&all, 7);
    from[2].fresh = false;
    assert!(matches!(refused(&from, (0, "w1:t1"), (1, into().1)), Refused::NotFound(_)), "one in it is away");
}

#[test]
fn what_is_not_true_any_more_goes_but_only_after_a_fresh_read() {
    let all = mixed();
    let with = |all: &[Layout], now_ms: u64, fresh: [bool; 2]| {
        let mut from = sources(all, now_ms);
        (from[0].fresh, from[1].fresh) = (fresh[0], fresh[1]);
        tidy_now(&from)
    };
    // The window died before the real pane said so.
    let mut back = all.clone();
    act(&mut back[1], &Intent::SeenHome { pane: "w1:p1".into(), view: view_id(1) });
    assert!(with(&back, 60_004, [true, true]).is_empty(), "somebody can be about to name it");
    assert_eq!(with(&back, 60_005, [true, true]), [(0, Intent::Hide { view: view_id(1) })]);
    assert!(with(&back, 60_005, [true, false]).is_empty() && with(&back, 60_005, [false, true]).is_empty());

    // An older client closed the tab with the showing pane. Or this one read that tab before the pane was
    // in it, and the real pane after: so it waits here too.
    let mut closed = all.clone();
    act(&mut closed[0], &Intent::Release { pane: "w1:p2".into() });
    assert!(with(&closed, 60_004, [true, true]).is_empty());
    let home = Intent::SeenHome { pane: "w1:p1".into(), view: view_id(1) };
    assert_eq!(with(&closed, 60_005, [true, true]), [(1, home.clone())]);
    assert!(with(&closed, 60_005, [false, true]).is_empty());

    // Its program ended with the computer, and core can give it back.
    let ended = json!({"do": "ended", "terminal": "t4", "kept": true, "by": by(), "now_ms": 1});
    let mut gone = all.clone();
    act(&mut gone[1], &serde_json::from_value(ended).unwrap());
    assert!(with(&gone, OLD, [true, true]).is_empty());
    gone[1].ended.clear();
    assert_eq!(with(&gone, OLD, [true, true]).len(), 1);

    // What was worked out before somebody else wrote does nothing to what is there now.
    let mut other = back.clone();
    act(&mut other[0], &begin(json!({"number": 0}), json!({"again": {"pane": "w1:p2"}})));
    act(&mut other[0], &started());
    let refused = other[0].apply(&Intent::Hide { view: view_id(1) });
    assert!(matches!(refused, Err(Refused::NotFound(_))), "a program runs there now");
    let mut other = all;
    let writes = show(&sources(&other, 5), (1, "w1:p1"), (0, beside("w1:p1")), 2).unwrap();
    act_all(&mut other, writes);
    assert!(matches!(other[1].apply(&home), Err(Refused::NotFound(_))), "it is seen in another one now");
}

#[test]
fn a_late_switch_is_not_taken_for_a_void_one() {
    // Somebody worked out both writes, and wrote them a minute later. A window read the tab just before
    // the first, and the real pane after the second.
    let before = [one_tab("Checkout", &["t1"]), one_tab("api", &["t4", "t5"])];
    let after = mixed();
    let mut mixed_up = after.clone();
    mixed_up[0] = before[0].clone();
    let late = sources(&mixed_up, OLD);
    assert!(tidy(&late, &sources(&after, OLD)).is_empty(), "the second look has both");
    assert!(tidy(&sources(&before, OLD), &late).is_empty());
    assert_eq!(tidy(&late, &late).len(), 1);
    // The machines can have another order by then.
    let turned: Vec<_> = late.iter().rev().copied().collect();
    assert_eq!(tidy(&late, &turned), [(0, Intent::SeenHome { pane: "w1:p1".into(), view: view_id(1) })]);
}

#[test]
fn a_write_that_is_sent_twice_makes_one_pane() {
    let mut all = mixed();
    let writes = show(&sources(&all, 5), (1, "w1:p2"), (0, beside("w1:p1")), 2).unwrap();
    let first = act(&mut all[0], &writes[0].1);
    let once = all[0].clone();
    assert_eq!((act(&mut all[0], &writes[0].1), &all[0]), (first, &once));
    let mut all = mixed();
    let writes = show_tab(&sources(&all, 5), (1, "w1:t1"), (0, What::Tab("w1:t1".into())), PLACE, 2).unwrap();
    let first = act(&mut all[0], &writes[0].1);
    let once = all[0].clone();
    assert_eq!((act(&mut all[0], &writes[0].1), &all[0]), (first, &once));
}

#[test]
fn a_pane_id_that_is_used_again_shows_nothing_wrong() {
    // Core gives a workspace back as it was when its program ended, with the counters of then.
    let mut all = [one_tab("a", &["t1", "t2"]), one_tab("b", &["t4", "t5"])];
    let ended = json!({"do": "ended", "terminal": "t2", "kept": true, "by": by(), "now_ms": 1});
    act(&mut all[0], &serde_json::from_value(ended).unwrap());
    let writes = show(&sources(&all, 5), (1, "w1:p1"), (0, beside("w1:p1")), 1).unwrap();
    act_all(&mut all, writes);
    let first = pairs(&all)[0].1.1.clone();
    for pane in [&first, "w1:p1"] {
        act(&mut all[0], &Intent::Release { pane: pane.to_owned() });
    }
    let live = LiveTerminal { id: "t2".into(), created_ms: 1, ..LiveTerminal::default() };
    all[0] = repair(&all[0], &Seen { live: vec![live], now_ms: 2, gone: Vec::new() }).layout;
    let writes = show(&sources(&all, 5), (1, "w1:p2"), (0, beside("w1:p2")), 2).unwrap();
    act(&mut all[0], &writes[0].1);
    assert!(pairs(&all).is_empty(), "the one before is not seen in it");
    act(&mut all[1], &writes[1].1);
    assert_eq!(pairs(&all).iter().map(|(real, _)| real.clone()).collect::<Vec<_>>(), [place(1, "w1:p2")]);
}

/// Numbers that are the same in each run.
struct Dice(u64);

impl Dice {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit.max(1) as u64) as usize
    }

    fn one_of<T: Clone>(&mut self, all: &[T]) -> Option<T> {
        (!all.is_empty()).then(|| all[self.below(all.len())].clone())
    }
}

/// Three cores, each with its document and its programs.
struct World {
    docs: [Layout; 3],
    live: [BTreeMap<String, LiveTerminal>; 3],
    closed: BTreeSet<String>,
    now_ms: u64,
    next: usize,
}

impl World {
    fn write(&mut self, at: usize, intent: &Intent) -> Option<Made> {
        let done = self.docs[at].apply(intent).ok()?;
        self.put(at, done.layout);
        self.end(at, done.kill);
        Some(done.made)
    }

    fn write_some(&mut self, writes: Vec<(usize, Intent)>, steps: usize) {
        for (at, intent) in writes.into_iter().take(steps) {
            self.write(at, &intent).unwrap();
        }
    }

    fn put(&mut self, at: usize, layout: Layout) {
        assert_eq!(Layout::read(json!(layout)).unwrap(), layout, "nothing in it is tidied away");
        for (terminal, labels) in label_changes(&self.docs[at], &layout) {
            let Some(terminal) = self.live[at].get_mut(&terminal) else { continue };
            for (name, value) in labels {
                match value {
                    Some(value) => terminal.labels.insert(name.into(), value),
                    None => terminal.labels.remove(name),
                };
            }
        }
        self.docs[at] = layout;
    }

    fn end(&mut self, at: usize, kill: Vec<String>) {
        for terminal in kill {
            if self.live[at].remove(&terminal).is_some() {
                assert!(self.closed.contains(&format!("{at}/{terminal}")), "{at}/{terminal} was not closed");
            }
        }
    }

    fn by(&mut self) -> Value {
        self.next += 1;
        json!({"computer": "c", "pid": self.next, "started_ms": 1})
    }

    fn spot(&self, at: usize, dice: &mut Dice) -> Value {
        let panes: Vec<_> = self.docs[at].panes().map(|(_, _, id, _)| id.to_owned()).collect();
        let spaces: Vec<_> = self.docs[at].workspaces.iter().map(|space| space.id.clone()).collect();
        match (dice.below(5), dice.one_of(&panes), dice.one_of(&spaces)) {
            (0 | 1, _, Some(workspace)) => json!({"new_tab": {"workspace": workspace}}),
            (2 | 3, Some(pane), _) => json!({"beside": {"pane": pane, "split": "down", "ratio": 0.5}}),
            _ => json!({"new_workspace": {"cwd": "/n"}}),
        }
    }

    /// A start that is cut short after this many steps, and what it writes on its pane.
    fn start(&mut self, at: usize, to: &Value, shown: Option<Value>, steps: usize) {
        let by = self.by();
        let op = format!("op{}", self.next);
        let content = shown.map_or(json!({"number": 0}), |shown| json!({"number": 0, "shown": shown}));
        let begin = json!({"do": "begin", "op": op, "content": content, "to": to, "by": by, "now_ms": self.now_ms});
        self.write(at, &serde_json::from_value(begin).unwrap()).unwrap();
        if steps == 0 {
            return;
        }
        let id = format!("t{}", self.next);
        let labels = start_labels(&self.docs[at], &op);
        let terminal = LiveTerminal { id: id.clone(), created_ms: self.now_ms, cwd: "/x".into(), labels };
        self.live[at].insert(id.clone(), terminal);
        if steps > 1 {
            self.write(at, &Intent::Started { op, terminal: id, now_ms: self.now_ms });
        }
    }

    fn seen_at(&self, at: usize, pane: &str) -> Option<(usize, String)> {
        pairs(&self.docs).into_iter().find(|(real, _)| *real == place(at, pane)).map(|(_, seen)| seen)
    }

    /// Somebody does something, and dies after some of its writes. From 6 on it is a client that knows
    /// nothing of this.
    fn act(&mut self, dice: &mut Dice) {
        let (at, steps, now_ms) = (dice.below(3), dice.below(4), self.now_ms);
        let real = self.docs[at].panes().filter(|(.., pane)| pane.terminal.is_some());
        let real: Vec<_> = real.map(|(_, _, id, _)| id.to_owned()).collect();
        let all: Vec<_> = self.docs[at].panes().map(|(_, _, id, _)| id.to_owned()).collect();
        let what = dice.below(15);
        let elsewhere = (at + 1 + dice.below(2)) % 3;
        if what == 0 {
            let to = self.spot(at, dice);
            return self.start(at, &to, None, steps);
        }
        let Some(pane) = dice.one_of(&real) else { return };
        let before = self.seen_at(at, &pane);
        let terminal = self.docs[at].panes().find(|(_, _, id, _)| *id == pane).unwrap().3.terminal.clone().unwrap();
        match what {
            1..=3 => {
                let to = serde_json::from_value(self.spot(elsewhere, dice)).unwrap();
                self.next += 1;
                let from = sources(&self.docs, now_ms);
                let writes = show(&from, (at, &pane), (elsewhere, to), self.next as u64).unwrap();
                self.write_some(writes, steps);
                assert!(steps < 2 || self.seen_at(at, &pane).is_some_and(|(there, _)| there == elsewhere));
            }
            4 => {
                let writes = unshow(&sources(&self.docs, now_ms), (at, &pane)).unwrap();
                self.write_some(writes, steps);
            }
            5 => {
                self.next += 1;
                let view = view_id(self.next as u64);
                let to = serde_json::from_value(self.spot(elsewhere, dice)).unwrap();
                let content = Box::new(Pane::showing(CORES[at], &view, now_ms));
                self.write(elsewhere, &Intent::Show { content, to }).unwrap();
                if steps > 0 {
                    let shown = json!(Shown::new(CORES[elsewhere], &view, now_ms));
                    let to = self.spot(at, dice);
                    self.start(at, &to, Some(shown), steps - 1);
                }
            }
            14 => {
                let tab = self.docs[at].panes().find(|(_, _, id, _)| *id == pane).unwrap().1.id.clone();
                let Some(into) = self.docs[elsewhere].panes().next().map(|(_, tab, ..)| tab.id.clone()) else { return };
                self.next += 1;
                let from = sources(&self.docs, now_ms);
                let writes = show_tab(&from, (at, &tab), (elsewhere, What::Tab(into)), PLACE, self.next as u64);
                self.write_some(writes.unwrap_or_default(), dice.below(8));
            }
            6 => {
                self.closed.insert(format!("{at}/{terminal}"));
                let by = self.by();
                let close = json!({"do": "close", "what": {"pane": pane}, "by": by, "now_ms": now_ms});
                self.write(at, &serde_json::from_value(close).unwrap()).unwrap();
                if let Some((there, old)) = before.filter(|_| steps > 0) {
                    self.write(there, &Intent::Release { pane: old }).unwrap();
                }
            }
            7 | 8 => {
                let to = self.spot(at, dice);
                let pane = dice.one_of(&all).unwrap();
                self.write(at, &serde_json::from_value(json!({"do": "move_pane", "pane": pane, "to": to})).unwrap());
            }
            9 => drop(self.write(at, &Intent::Swap { one: pane, other: dice.one_of(&real).unwrap() })),
            10 => {
                self.write(at, &Intent::Detach { pane, now_ms }).unwrap();
                let to = self.spot(at, dice);
                if steps > 1 {
                    let attach = json!({"do": "attach", "terminal": terminal, "to": to, "now_ms": now_ms});
                    self.write(at, &serde_json::from_value(attach).unwrap()).unwrap();
                }
            }
            11 => {
                self.closed.insert(format!("{at}/{terminal}"));
                self.start(at, &json!({"again": {"pane": pane}}), None, steps);
                self.repair(at);
                self.now_ms += 61_000;
                self.repair(at);
                assert_eq!(self.seen_at(at, &pane), before, "the view follows the new program");
            }
            12 => {
                let (_, tab, ..) = self.docs[at].panes().find(|(_, _, id, _)| *id == pane).unwrap();
                let (tab, ends) = (tab.id.clone(), tab.panes.values().filter_map(|pane| pane.terminal.clone()));
                let ends: Vec<_> = ends.map(|terminal| format!("{at}/{terminal}")).collect();
                self.closed.extend(ends);
                let by = self.by();
                let close = json!({"do": "close", "what": {"tab": tab}, "by": by, "now_ms": now_ms});
                self.write(at, &serde_json::from_value(close).unwrap()).unwrap();
            }
            _ => {
                let all = std::mem::take(&mut self.live[at]);
                for terminal in all.keys() {
                    let by = self.by();
                    let ended = json!({"do": "ended", "terminal": terminal, "kept": true, "by": by, "now_ms": now_ms});
                    self.write(at, &serde_json::from_value(ended).unwrap()).unwrap();
                }
                self.live[at] = all;
                self.now_ms += 10;
            }
        }
    }

    fn repair(&mut self, at: usize) {
        let layout = &self.docs[at];
        let writers = layout.pending.values().filter_map(|entry| entry.by.clone());
        let gone = writers.chain(layout.closing.values().filter_map(|entry| entry.by.clone())).collect();
        let seen = Seen { live: self.live[at].values().cloned().collect(), now_ms: self.now_ms, gone };
        let repaired = repair(layout, &seen);
        self.put(at, repaired.layout);
        self.end(at, repaired.kill.clone());
        self.write(at, &Intent::Gone { terminals: repaired.kill });
    }

    fn repair_all(&mut self) {
        for at in [0, 1, 2, 0, 1, 2] {
            self.repair(at);
        }
        if self.docs.iter().any(|layout| !layout.pending.is_empty()) {
            self.now_ms += 61_000;
            (0..3).for_each(|at| self.repair(at));
        }
    }

    fn tidy(&mut self) {
        let from = sources(&self.docs, self.now_ms);
        for (at, intent) in tidy(&from, &from) {
            self.write(at, &intent).unwrap();
        }
    }

    /// Each program has its real pane, and no two are seen in one place.
    fn check(&self) {
        let seen = pairs(&self.docs);
        assert_eq!(seen.iter().map(|(_, at)| at).collect::<BTreeSet<_>>().len(), seen.len());
        for (layout, live) in self.docs.iter().zip(&self.live) {
            let named: BTreeSet<_> = layout.terminals().into_iter().map(str::to_owned).collect();
            assert_eq!(named, live.keys().cloned().collect());
        }
    }
}

#[test]
fn each_program_has_one_place_wherever_a_window_dies() {
    let mut elsewhere = 0;
    for seed in 1..=150 {
        let mut dice = Dice(0x9E37_79B9_7F4A_7C15_u64.wrapping_mul(seed));
        let mut world = World {
            docs: Default::default(),
            live: Default::default(),
            closed: BTreeSet::new(),
            now_ms: 1_000_000,
            next: 0,
        };
        for _ in 0..60 {
            world.act(&mut dice);
            world.now_ms += [10, 1000, 61_000][dice.below(3)];
            world.repair_all();
            world.check();
            if dice.below(3) == 0 {
                world.tidy();
                world.check();
            }
            elsewhere += pairs(&world.docs).len();
        }
        world.now_ms += 61_000;
        world.tidy();
        assert!(tidy_now(&sources(&world.docs, world.now_ms)).is_empty(), "once is enough");
        let views = world.docs.iter().flat_map(Layout::panes).filter(|(.., pane)| pane.shows().is_some()).count();
        assert_eq!(views, pairs(&world.docs).len(), "seed {seed}: a view without a program");
    }
    assert!(elsewhere > 1000, "{elsewhere}");
}

#[test]
fn only_the_program_that_was_chosen_is_seen_elsewhere() {
    let mut all = mixed();
    let writes = show(&sources(&all, 5), (1, "w1:p2"), (0, beside("w1:p1")), 2).unwrap();
    // Another one runs in that pane by now.
    act(&mut all[1], &begin(json!({"number": 0}), json!({"again": {"pane": "w1:p2"}})));
    all[1] = all[1].apply(&started()).unwrap().layout;
    assert!(matches!(all[1].apply(&writes[1].1), Err(Refused::NotFound(_))));
}

#[test]
fn a_start_is_seen_there_though_its_neighbour_moved_meanwhile() {
    let mut all = mixed();
    act(&mut all[0], &Intent::Show { content: Box::new(Pane::showing("c1", &view_id(3), 5)), to: beside("w1:p1") });
    let content = json!({"number": 0, "shown": Shown::new("c0", &view_id(3), 5)});
    act(&mut all[1], &begin(content, json!(beside("w1:p2"))));
    act(&mut all[1], &Intent::MovePane { pane: "w1:p2".into(), to: own_workspace() });
    let real = act(&mut all[1], &started());
    assert_eq!(real.workspace.as_deref(), Some("w2"));
    assert!(pairs(&all).iter().any(|((at, pane), _)| *at == 1 && Some(pane) == real.pane.as_ref()));
}

#[test]
fn a_tab_that_is_only_partly_there_is_not_shown_again() {
    let mut all = [one_tab("Checkout", &["t1"]), one_tab("api", &["t4", "t5"])];
    let writes = show_tab(&sources(&all, 5), (1, "w1:t1"), (0, What::Tab("w1:t1".into())), PLACE, 2).unwrap();
    act(&mut all[0], &writes[0].1);
    act(&mut all[0], &Intent::Release { pane: "w1:p2".into() });
    assert_eq!(all[0].apply(&writes[0].1).unwrap_err(), Refused::Changed);
}
