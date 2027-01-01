//! Panes that show a program of another machine.

use std::collections::{BTreeMap, BTreeSet};

use apollo_layout::{
    Intent, Layout, LiveTerminal, Made, Pane, Refused, Seen, Shown, Source, Split, What, label_changes, repair,
    shown_panes, start_labels, tidy,
};
use serde_json::{Value, json};

const CORES: [&str; 3] = ["c0", "c1", "c2"];
const PLACE: (Split, f32, bool) = (Split::Right, 0.5, false);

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

/// Where each program is seen that isn't at its real pane.
fn pairs(layouts: &[Layout]) -> Vec<((usize, String), (usize, String))> {
    shown_panes(&sources(layouts, 0))
}

fn place(at: usize, pane: &str) -> (usize, String) {
    (at, pane.to_owned())
}

/// Shows the real pane `of` beside `beside`: both writes.
fn show(layouts: &mut [Layout], of: (usize, &str), at: usize, beside: &str) -> String {
    let to = serde_json::from_value(json!({"beside": {"pane": beside, "split": "right", "ratio": 0.5}})).unwrap();
    let content = Box::new(Pane::showing(CORES[of.0], 5));
    let new = act(&mut layouts[at], &Intent::Show { content, to }).pane.unwrap();
    assert!(!pairs(layouts).iter().any(|(_, seen)| *seen == place(at, &new)), "nobody sees it yet");
    let switch = Shown::intent(&layouts[of.0], of.1, CORES[at], &new).unwrap();
    act(&mut layouts[of.0], &switch);
    new
}

#[test]
fn a_program_is_seen_where_its_real_pane_says() {
    let mut all = [one_tab("Checkout", &["t1"]), one_tab("api", &["t4", "t5"])];
    let new = show(&mut all, (1, "w1:p1"), 0, "w1:p1");
    assert_eq!(pairs(&all), [(place(1, "w1:p1"), place(0, &new))]);
    assert!(tidy(&sources(&all, 1_000_000)).is_empty());

    // The tab of the showing pane goes into another workspace: the old id leads there.
    let mut moved = all.clone();
    let to = serde_json::from_value(json!({"new_workspace": {"cwd": "/"}})).unwrap();
    let there = act(&mut moved[0], &Intent::MovePane { pane: new.clone(), to }).pane.unwrap();
    assert_eq!(pairs(&moved), [(place(1, "w1:p1"), place(0, &there))]);
    // An older client moves the real pane to another workspace: it is seen there.
    let mut moved = all.clone();
    let to = serde_json::from_value(json!({"new_workspace": {"cwd": "/"}})).unwrap();
    act(&mut moved[1], &Intent::MovePane { pane: "w1:p1".into(), to });
    assert!(pairs(&moved).is_empty());
    // A window that doesn't know the machine of the tab shows the real pane.
    assert!(shown_panes(&sources(&all, 0)[1..]).is_empty());
    // A showing pane that is for another machine, or two that name the same one.
    let mut two = all.clone();
    act(&mut two[1], &Shown::intent(&all[1], "w1:p2", CORES[0], &new).unwrap());
    assert_eq!(pairs(&two), [(place(1, "w1:p1"), place(0, &new))], "the first one");
    let other = [all[0].clone(), Layout::default(), all[1].clone()];
    assert!(pairs(&other).is_empty(), "a copy of that machine");
}

#[test]
fn it_stays_when_the_program_is_another_one() {
    let mut all = [one_tab("Checkout", &["t1"]), one_tab("api", &["t4"])];
    let new = show(&mut all, (1, "w1:p1"), 0, "w1:p1");
    let by = json!({"computer": "c", "pid": 1, "started_ms": 1});
    let again = json!({"do": "begin", "op": "o", "content": {"number": 0}, "to": {"again": {"pane": "w1:p1"}}, "by": by, "now_ms": 1});
    act(&mut all[1], &serde_json::from_value(again).unwrap());
    all[1] = all[1].apply(&Intent::Started { op: "o".into(), terminal: "t9".into(), now_ms: 2 }).unwrap().layout;
    assert_eq!(all[1].panes().next().unwrap().3.terminal.as_deref(), Some("t9"));
    assert_eq!(pairs(&all), [(place(1, "w1:p1"), place(0, &new))]);
}

#[test]
fn a_whole_tab_goes_into_one_of_another_machine() {
    let mut all = [one_tab("Checkout", &["t1", "t2"]), one_tab("api", &["t4", "t5"]), one_tab("rank", &["t7"])];
    // In it is one of trainer, and one that only a client knows.
    let rank = show(&mut all, (2, "w1:p1"), 1, "w1:p2");
    let notes = json!({"do": "show", "content": {"number": 0, "app": {"mod": "notes"}}, "to": {"beside": {"pane": "w1:p1", "split": "down", "ratio": 0.5}}});
    act(&mut all[1], &serde_json::from_value(notes).unwrap());

    let intent = Intent::show_tab(&sources(&all, 7), (1, "w1:t1"), (0, What::Tab("w1:t1".into())), PLACE);
    let Intent::ShowTab { of, now_ms, .. } = intent.as_ref().unwrap() else { panic!() };
    assert_eq!(
        *of,
        BTreeMap::from(
            [("w1:p1", "c1"), ("w1:p2", "c1"), (&rank, "c2")].map(|(pane, core)| (pane.into(), core.into()))
        )
    );
    assert_eq!(*now_ms, 7);
    let made = act(&mut all[0], intent.as_ref().unwrap());
    let tree = json!(all[0].workspaces[0].tabs[0].layout);
    let moved = &tree["second"];
    let all_three = [&moved["first"], &moved["second"]["first"], &moved["second"]["second"]];
    assert!(all_three.iter().all(|leaf| leaf["pane"].is_string()), "with its own splits: {tree}");
    assert_eq!(pairs(&all).len(), 1, "nobody sees them yet");

    // The switch: one write for each machine.
    let writes = Shown::intents(&sources(&all, 7), (1, "w1:t1"), (0, &made.shown));
    assert_eq!(writes.iter().map(|(at, _)| *at).collect::<Vec<_>>(), [1, 1, 2]);
    for (at, intent) in writes {
        act(&mut all[at], &intent);
    }
    let seen = pairs(&all);
    assert_eq!(
        seen.iter().map(|(real, _)| real.clone()).collect::<Vec<_>>(),
        [place(1, "w1:p1"), place(1, "w1:p2"), place(2, "w1:p1")]
    );
    assert!(seen.iter().all(|(_, (at, _))| *at == 0));
    // The old view of trainer's is not named any more, and is old enough.
    let left = tidy(&sources(&all, 1_000_000));
    assert_eq!(left, [(1, Intent::Release { pane: rank })]);
    assert_eq!(all[1].workspaces[0].tabs[0].panes.len(), 4, "the real ones stay");
    // All of it is seen elsewhere.
    let empty = Intent::show_tab(&sources(&all, 7), (1, "w1:t1"), (0, What::Tab("w1:t1".into())), PLACE);
    assert!(matches!(empty, Err(Refused::Invalid(_))));
    assert!(matches!(
        Intent::show_tab(&sources(&all, 7), (1, "w1:t9"), (0, What::Tab("w1:t1".into())), PLACE),
        Err(Refused::NotFound(_))
    ));
}

#[test]
fn what_is_not_true_any_more_goes_but_only_after_a_fresh_read() {
    let mut all = [one_tab("Checkout", &["t1"]), one_tab("api", &["t4", "t5"])];
    let new = show(&mut all, (1, "w1:p1"), 0, "w1:p1");
    let with = |all: &[Layout], now_ms: u64, fresh: [bool; 2]| {
        let mut from = sources(all, now_ms);
        (from[0].fresh, from[1].fresh) = (fresh[0], fresh[1]);
        tidy(&from)
    };
    // It gets its own tab back, and the window dies before the second write.
    let mut back = all.clone();
    act(&mut back[1], &Shown::none("w1:p1"));
    assert!(with(&back, 60_004, [true, true]).is_empty(), "somebody can be about to name it");
    assert_eq!(with(&back, 60_005, [true, true]), [(0, Intent::Release { pane: new.clone() })]);
    assert!(with(&back, 60_005, [true, false]).is_empty() && with(&back, 60_005, [false, true]).is_empty());

    // An older client closed the tab with the showing pane.
    let mut closed = all.clone();
    act(&mut closed[0], &Intent::Release { pane: new.clone() });
    assert_eq!(with(&closed, 5, [true, true]), [(1, Shown::none("w1:p1"))]);
    assert!(with(&closed, 5, [false, true]).is_empty());

    // Its program ended with the computer, and core can give it back. Or it is being started.
    let by = json!({"computer": "c", "pid": 1, "started_ms": 1});
    let ended = json!({"do": "ended", "terminal": "t4", "kept": true, "by": by, "now_ms": 1});
    let mut gone = all.clone();
    act(&mut gone[1], &serde_json::from_value(ended).unwrap());
    assert!(with(&gone, 1_000_000, [true, true]).is_empty());
    gone[1].ended.clear();
    assert_eq!(with(&gone, 1_000_000, [true, true]).len(), 1);
    let shown = json!({"core": "c0", "pane": new, "space": "w1"});
    let begin = json!({"do": "begin", "op": "o", "content": {"number": 0, "shown": shown}, "to": {"new_tab": {"workspace": "w1"}}, "by": by, "now_ms": 1});
    act(&mut gone[1], &serde_json::from_value(begin).unwrap());
    assert!(with(&gone, 1_000_000, [true, true]).is_empty());
    act(&mut gone[1], &Intent::Started { op: "o".into(), terminal: "t9".into(), now_ms: 2 });
    assert_eq!(pairs(&gone).len(), 1, "it starts right there");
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

    /// The pane that shows one of machine `of`, in the document `at`.
    fn showing(&mut self, at: usize, of: usize, dice: &mut Dice) -> String {
        let to = serde_json::from_value(self.spot(at, dice)).unwrap();
        let content = Box::new(Pane::showing(CORES[of], self.now_ms));
        self.write(at, &Intent::Show { content, to }).unwrap().pane.unwrap()
    }

    fn seen_at(&self, at: usize, pane: &str) -> Option<(usize, String)> {
        pairs(&self.docs).into_iter().find(|(real, _)| *real == place(at, pane)).map(|(_, seen)| seen)
    }

    /// Somebody does something, and dies after some of its writes. From 6 on it is a client that knows
    /// nothing of this.
    fn act(&mut self, dice: &mut Dice) {
        let (at, steps, now_ms) = (dice.below(3), dice.below(4), self.now_ms);
        let real = self.docs[at].panes().filter(|(.., pane)| pane.terminal.is_some());
        let real: Vec<_> = real.map(|(space, _, id, _)| (id.to_owned(), space.id.clone())).collect();
        let all: Vec<_> = self.docs[at].panes().map(|(_, _, id, _)| id.to_owned()).collect();
        let what = dice.below(14);
        let elsewhere = (at + 1 + dice.below(2)) % 3;
        if what == 0 {
            let to = self.spot(at, dice);
            return self.start(at, &to, None, steps);
        }
        let Some((pane, space)) = dice.one_of(&real) else { return };
        let before = self.seen_at(at, &pane);
        let terminal = self.docs[at].panes().find(|(_, _, id, _)| *id == pane).unwrap().3.terminal.clone().unwrap();
        match what {
            1..=3 => {
                let new = self.showing(elsewhere, at, dice);
                if steps == 0 {
                    return;
                }
                let switch = Shown::intent(&self.docs[at], &pane, CORES[elsewhere], &new).unwrap();
                self.write(at, &switch).unwrap();
                assert_eq!(self.seen_at(at, &pane), Some((elsewhere, new)));
                if let Some((there, old)) = before.filter(|_| steps > 1) {
                    self.write(there, &Intent::Release { pane: old }).unwrap();
                }
            }
            4 => {
                self.write(at, &Shown::none(&pane)).unwrap();
                if let Some((there, old)) = before.filter(|_| steps > 0) {
                    self.write(there, &Intent::Release { pane: old }).unwrap();
                }
            }
            5 => {
                let new = self.showing(elsewhere, at, dice);
                if steps > 0 {
                    let shown = json!({"core": CORES[elsewhere], "pane": new, "space": space});
                    self.start(at, &json!({"new_tab": {"workspace": space}}), Some(shown), steps - 1);
                }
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
            9 => drop(self.write(at, &Intent::Swap { one: pane, other: dice.one_of(&real).unwrap().0 })),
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
        for (at, intent) in tidy(&sources(&self.docs, self.now_ms)) {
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
        assert!(tidy(&sources(&world.docs, world.now_ms)).is_empty(), "once is enough");
        let views = world.docs.iter().flat_map(Layout::panes).filter(|(.., pane)| pane.shows().is_some()).count();
        assert_eq!(views, pairs(&world.docs).len(), "seed {seed}: a view without a program");
    }
    assert!(elsewhere > 1000, "{elsewhere}");
}
