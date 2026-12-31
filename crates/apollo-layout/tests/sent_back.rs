//! A program that loses its pane and runs on gets none again, wherever its client dies.

use std::collections::BTreeMap;

use apollo_layout::{
    Intent, LIMIT_MS, Labels, Layout, LiveTerminal, PANE_LABEL, SENT_BACK_LABEL, Seen, label_changes, leaving_labels,
    missing_labels, repair, sent_back_labels,
};
use serde_json::json;

const NOW: u64 = 10_000_000;

/// A layout with two panes, and the same without the second one, which runs on.
fn layouts() -> (Layout, Layout) {
    let leaf = |pane: &str| json!({"pane": pane});
    let before = json!({"schema": 1, "next_ws": 2, "workspaces": [{"id": "w1", "cwd": "/w", "next_tab": 2, "next_pane": 3,
        "tabs": [{"id": "w1:t1", "root": "w1:p1", "layout": {"split": "right", "ratio": 0.5, "first": leaf("w1:p1"), "second": leaf("w1:p2")},
            "panes": {"w1:p1": {"terminal": "t1", "number": 1}, "w1:p2": {"terminal": "t2", "number": 2}}}]}]});
    let before = Layout::read(before).unwrap();
    assert_eq!(before.terminals().len(), 2);
    let after = before.apply(&Intent::Release { pane: "w1:p2".into() }).unwrap().layout;
    assert_eq!(after.terminals().len(), 1);
    (before, after)
}

struct Core(Vec<LiveTerminal>);

impl Core {
    fn new(layout: &Layout) -> Self {
        let terminal =
            |id: &str| LiveTerminal { id: id.into(), created_ms: 1, cwd: "/w".into(), labels: BTreeMap::new() };
        let mut core = Self(["t1", "t2"].map(terminal).into());
        core.label(missing_labels(layout, &core.0));
        core
    }

    fn label(&mut self, changes: Vec<(String, Labels)>) {
        for (id, labels) in changes {
            let terminal = self.0.iter_mut().find(|terminal| terminal.id == id).unwrap();
            for (name, value) in labels {
                match value {
                    Some(value) => terminal.labels.insert(name.into(), value),
                    None => terminal.labels.remove(name),
                };
            }
        }
    }

    /// What a client does that comes at this time. Gives the layout that it leaves.
    fn repaired(&mut self, layout: &Layout, now_ms: u64) -> Layout {
        let seen = Seen { live: self.0.clone(), now_ms, gone: Vec::new() };
        let layout = repair(layout, &seen).layout;
        self.label(missing_labels(&layout, &self.0));
        self.label(sent_back_labels(&layout, &self.0, now_ms));
        layout
    }

    fn has(&self, name: &str) -> bool {
        self.0[1].labels.contains_key(name)
    }
}

#[test]
fn it_gets_no_pane_again_though_another_one_repairs_in_between() {
    for another_repairs in [false, true] {
        for labels_after in [false, true] {
            let (before, after) = layouts();
            let mut core = Core::new(&before);
            core.label(leaving_labels(&before, &after, NOW));
            assert!(!core.has(PANE_LABEL) && core.has(SENT_BACK_LABEL));
            if another_repairs {
                assert_eq!(core.repaired(&before, NOW + 1), before);
                assert!(core.has(PANE_LABEL) && core.has(SENT_BACK_LABEL), "that one goes by the old layout");
            }
            // The write got in here. Its client can die before it gives the labels.
            if labels_after {
                core.label(label_changes(&before, &after));
                assert!(core.0[1].labels.is_empty());
            }
            for later in [2, LIMIT_MS * 2] {
                assert_eq!(core.repaired(&after, NOW + later), after, "{another_repairs}, {labels_after}");
                assert!(core.0[1].labels.is_empty(), "{:?}", core.0[1].labels);
            }
        }
    }
}

#[test]
fn it_keeps_its_pane_when_the_write_never_came() {
    let (before, after) = layouts();
    let mut core = Core::new(&before);
    let whole = core.0.clone();
    core.label(leaving_labels(&before, &after, NOW));
    assert_eq!(core.repaired(&before, NOW + LIMIT_MS - 1), before);
    assert!(core.has(PANE_LABEL) && core.has(SENT_BACK_LABEL));
    assert_eq!(core.repaired(&before, NOW + LIMIT_MS), before);
    assert_eq!(core.0, whole);

    // Refused: the client gives them back itself.
    core.label(leaving_labels(&before, &after, NOW));
    core.label(label_changes(&after, &before));
    assert_eq!(core.0, whole);

    // A time that is none counts as long ago.
    core.0[1].labels.insert(SENT_BACK_LABEL.into(), "soon".into());
    core.repaired(&before, NOW);
    assert_eq!(core.0, whole);
}
