//! A whole tab goes into another tab.

use apollo_layout::{Intent, Layout, Made, Refused, Seen, label_changes, repair};
use serde_json::{Value, json};

fn leaf(pane: &str) -> Value {
    json!({"pane": pane})
}

fn split(split: &str, ratio: f64, first: Value, second: Value) -> Value {
    json!({"split": split, "ratio": ratio, "first": first, "second": second})
}

/// Shop has the tab `main` with two panes and `Orders API` with one, Docs has one tab: a program and a
/// pane that only one client shows.
fn layout() -> Value {
    json!({"schema": 1, "next_ws": 3, "workspaces": [
        {"id": "w1", "name": "Shop", "cwd": "/shop", "next_tab": 3, "next_pane": 4, "tabs": [
            {"id": "w1:t1", "name": "main", "root": "w1:p1",
                "layout": split("down", 0.3, leaf("w1:p1"), leaf("w1:p2")),
                "panes": {"w1:p1": {"terminal": "t1", "number": 1}, "w1:p2": {"terminal": "t2", "number": 2}}},
            {"id": "w1:t2", "name": "Orders API", "root": "w1:p3", "layout": {"pane": "w1:p3", "app": {"x": 1}},
                "panes": {"w1:p3": {"terminal": "t3", "number": 3}}}]},
        {"id": "w2", "name": "Docs", "cwd": "/docs", "next_tab": 2, "next_pane": 3, "tabs": [
            {"id": "w2:t1", "root": "w2:p1",
                "layout": {"split": "right", "ratio": 0.7, "first": leaf("w2:p1"), "second": leaf("w2:p2"), "app": {"y": 2}},
                "panes": {"w2:p1": {"terminal": "t4", "number": 1}, "w2:p2": {"app": {"mod": "notes"}, "number": 2}}}]}]})
}

fn read(layout: Value) -> Layout {
    Layout::read(layout).unwrap()
}

fn apply(layout: &Layout, intent: Value) -> Result<(Layout, Made), Refused> {
    let done = layout.apply(&serde_json::from_value::<Intent>(intent).unwrap())?;
    assert!(done.kill.is_empty() && done.layout.closing.is_empty(), "nothing ends");
    assert_eq!(read(json!(done.layout)), done.layout, "nothing in it is tidied away");
    Ok((done.layout, done.made))
}

fn merge(layout: &Layout, tab: &str, into: Value) -> Result<(Layout, Made), Refused> {
    apply(layout, json!({"do": "merge_tab", "tab": tab, "into": into, "split": "right", "ratio": 0.5}))
}

#[test]
fn it_stands_beside_all_that_the_tab_has_and_keeps_its_ids() {
    let before = read(layout());
    let (after, made) = merge(&before, "w1:t2", json!({"tab": "w1:t1"})).unwrap();
    let tab = &after.workspaces[0].tabs[0];
    let tree = split(
        "right",
        0.5,
        split("down", 0.3, leaf("w1:p1"), leaf("w1:p2")),
        json!({"pane": "w1:p3", "app": {"x": 1}}),
    );
    assert_eq!(json!(tab.layout), tree);
    assert_eq!((after.workspaces[0].tabs.len(), tab.name.as_deref(), tab.root.as_str()), (1, Some("main"), "w1:p1"));
    assert_eq!((tab.panes["w1:p3"].number, after.moved.len()), (3, 0));
    assert_eq!(
        made,
        Made { workspace: Some("w1".into()), tab: Some("w1:t1".into()), pane: Some("w1:p3".into()), ..Made::default() }
    );

    let down = json!({"do": "merge_tab", "tab": "w1:t2", "into": {"pane": "w1:p2"}, "split": "down", "ratio": 0.25, "before": true});
    let (after, _) = apply(&before, down).unwrap();
    let inner = split("down", 0.25, json!({"pane": "w1:p3", "app": {"x": 1}}), leaf("w1:p2"));
    assert_eq!(json!(after.workspaces[0].tabs[0].layout), split("down", 0.3, leaf("w1:p1"), inner));
}

#[test]
fn from_another_workspace_its_panes_get_new_ids_that_the_old_ones_find() {
    let before = read(layout());
    let (after, made) = merge(&before, "w2:t1", json!({"pane": "w1:p2"})).unwrap();
    assert_eq!(after.workspaces.len(), 1, "a workspace goes with its last tab");
    let tab = &after.workspaces[0].tabs[0];
    // With its own split, and what clients wrote on it.
    let came =
        json!({"split": "right", "ratio": 0.7, "first": leaf("w1:p4"), "second": leaf("w1:p5"), "app": {"y": 2}});
    assert_eq!(json!(tab.layout), split("down", 0.3, leaf("w1:p1"), split("right", 0.5, leaf("w1:p2"), came)));
    assert_eq!((after.resolve("w2:p1"), after.resolve("w2:p2")), ("w1:p4", "w1:p5"));
    assert_eq!(made.pane.as_deref(), Some("w1:p4"));
    let program = &tab.panes["w1:p4"];
    assert_eq!((program.terminal.as_deref(), program.cwd.as_deref(), program.number), (Some("t4"), Some("/docs"), 4));
    assert_eq!((&tab.panes["w1:p5"].app, tab.panes["w1:p5"].number), (&Some(json!({"mod": "notes"})), 5));
    let labels = label_changes(&before, &after).into_iter().find(|(terminal, _)| terminal == "t4").unwrap().1;
    for (name, value) in [("apollo.pane", "w1:p4"), ("apollo.tab-id", "w1:t1"), ("apollo.given-space", "Shop")] {
        assert_eq!(labels[name].as_deref(), Some(value), "{name}");
    }
}

#[test]
fn a_tab_with_one_pane_gives_it_the_name_that_a_person_gave() {
    let name = |change: fn(&mut Value)| {
        let mut before = layout();
        change(&mut before["workspaces"][0]["tabs"][1]);
        let (after, _) = merge(&read(before), "w1:t2", json!({"tab": "w1:t1"})).unwrap();
        after.workspaces[0].tabs[0].panes["w1:p3"].label.clone()
    };
    assert_eq!(name(|_| ()).as_deref(), Some("Orders API"), "core calls an agent alone in a tab so");
    assert_eq!(name(|tab| tab["panes"]["w1:p3"]["label"] = "api".into()).as_deref(), Some("api"));
    assert_eq!(name(|tab| tab["panes"]["w1:p3"]["label"] = "".into()).as_deref(), Some("Orders API"));
    assert_eq!(name(|tab| tab["automatic"] = true.into()), None, "a client made it up");
    assert_eq!(name(|tab| tab["name"] = "".into()), None);
    let (two, _) = merge(&read(layout()), "w1:t1", json!({"tab": "w1:t2"})).unwrap();
    assert!(two.workspaces[0].tabs[0].panes.values().all(|pane| pane.label.is_none()), "it was the name of both");
}

#[test]
fn it_is_refused_when_it_makes_no_sense_or_something_is_gone() {
    let before = read(layout());
    for into in
        [json!({"tab": "w1:t1"}), json!({"pane": "w1:p2"}), json!({"workspace": "w2"}), json!({"detached": "t1"})]
    {
        assert!(matches!(merge(&before, "w1:t1", into.clone()), Err(Refused::Invalid(_))), "{into}");
    }
    let (merged, _) = merge(&before, "w1:t2", json!({"tab": "w1:t1"})).unwrap();
    let gone = |layout: &Layout, tab: &str, into: &str| {
        assert!(matches!(merge(layout, tab, json!({"tab": into})), Err(Refused::NotFound(_))), "{tab} into {into}");
    };
    gone(&before, "w1:t9", "w1:t1");
    gone(&before, "w1:t1", "w1:t9");
    // Sent once more after a lost answer, and the other way round by somebody else.
    gone(&merged, "w1:t2", "w1:t1");
    gone(&merged, "w1:t1", "w1:t2");
}

#[test]
fn a_program_that_starts_in_that_tab_gets_its_place_and_its_old_id_finds_it() {
    let by = json!({"computer": "c", "pid": 1, "started_ms": 1});
    let beside = json!({"beside": {"pane": "w2:p1", "split": "right", "ratio": 0.5}});
    for (to, home, ends) in [
        (beside, "w1", vec![]),
        (json!({"again": {"pane": "w2:p1"}}), "w1", vec!["t4"]),
        (json!({"new_tab": {"workspace": "w2"}}), "w2", vec![]),
    ] {
        let begin = json!({"do": "begin", "op": "o", "content": {"number": 0}, "to": to, "by": by, "now_ms": 1});
        let (begun, made) = apply(&read(layout()), begin).unwrap();
        let known = made.pane.unwrap();
        let (merged, _) = merge(&begun, "w2:t1", json!({"tab": "w1:t1"})).unwrap();
        let started = Intent::Started { op: "o".into(), terminal: "t9".into(), now_ms: 2 };
        let done = merged.apply(&started).unwrap();
        assert_eq!(
            (done.made.workspace.as_deref(), done.kill),
            (Some(home), ends.into_iter().map(str::to_owned).collect())
        );
        // Its program knows it by this id.
        assert_eq!(Some(done.layout.resolve(&known)), done.made.pane.as_deref(), "{to}");
    }
}

#[test]
fn a_start_that_lost_its_place_takes_no_id_that_leads_to_another_program() {
    let by = json!({"computer": "c", "pid": 1, "started_ms": 1});
    let again = json!({"do": "begin", "op": "o", "content": {"number": 0}, "to": {"again": {"pane": "w2:p1"}}, "by": by, "now_ms": 1});
    let started = json!({"do": "started", "op": "o", "terminal": "t9", "now_ms": 3});
    let detach = |pane: &str| json!({"do": "detach", "pane": pane, "now_ms": 2});
    let (begun, _) = apply(&read(layout()), again).unwrap();
    let (merged, _) = merge(&begun, "w2:t1", json!({"tab": "w1:t1"})).unwrap();
    // The program that it was to replace runs on without a pane: with a merge before, and without one.
    for (without, old) in [(detach("w1:p4"), merged), (detach("w2:p1"), begun)] {
        let (detached, _) = apply(&old, without).unwrap();
        let (after, made) = apply(&detached, started.clone()).unwrap();
        let (place, kept) = (after.pane_of("t9").unwrap(), after.detached[0].pane.clone().unwrap());
        assert_eq!(made.pane.as_ref(), Some(&place));
        assert_eq!((after.resolve(&place), after.resolve("w2:p1")), (place.as_str(), kept.as_str()));
        assert_ne!(place, kept, "two programs, two ids");
    }
}

#[test]
fn a_program_that_comes_late_or_comes_back_has_an_id_of_its_own() {
    let by = json!({"computer": "c", "pid": 1, "started_ms": 1});
    let again = json!({"do": "begin", "op": "o", "content": {"number": 0}, "to": {"again": {"pane": "w2:p1"}}, "by": by, "now_ms": 1});
    let started = json!({"do": "started", "op": "o", "terminal": "t9", "now_ms": 3});
    let live = |ids: &[&str], now_ms: u64| {
        let live = ids.iter().map(|id| {
            let late = *id == "t9";
            let labels = if late { json!({"apollo.op": "o", "apollo.pane": "w2:p1"}) } else { json!({}) };
            json!({"id": id, "created_ms": if late { 71_000 } else { 1 }, "labels": labels})
        });
        serde_json::from_value::<Seen>(json!({"live": live.collect::<Vec<_>>(), "now_ms": now_ms})).unwrap()
    };
    let own = |layout: &Layout, kept: &str| {
        let place = layout.pane_of("t9").unwrap();
        assert_eq!(layout.resolve(&place), place);
        assert_eq!(layout.detached[0].pane.as_deref(), Some(kept));
        assert_ne!(place, kept);
    };
    let (begun, _) = apply(&read(layout()), again).unwrap();

    // The start was given up, and its program came after that.
    let (merged, _) = merge(&begun, "w2:t1", json!({"tab": "w1:t1"})).unwrap();
    let (detached, _) = apply(&merged, json!({"do": "detach", "pane": "w1:p4", "now_ms": 2})).unwrap();
    let given_up = repair(&detached, &live(&["t1", "t2", "t3", "t4"], 70_000)).layout;
    own(&repair(&given_up, &live(&["t1", "t2", "t3", "t4", "t9"], 140_000)).layout, "w1:p4");

    // The program without a pane ended with the computer, and core gives it back.
    let (detached, _) = apply(&begun, json!({"do": "detach", "pane": "w2:p1", "now_ms": 2})).unwrap();
    let ended = json!({"do": "ended", "terminal": "t4", "kept": true, "by": by, "now_ms": 3});
    let (ended, _) = apply(&detached, ended).unwrap();
    let (with_new, _) = apply(&ended, started).unwrap();
    own(&repair(&with_new, &live(&["t1", "t2", "t3", "t4", "t9"], 10_000)).layout, "w2:p1");
}

#[test]
fn a_program_that_comes_back_does_not_answer_for_the_one_that_took_its_place() {
    let by = json!({"computer": "c", "pid": 1, "started_ms": 1});
    let again = json!({"do": "begin", "op": "o", "content": {"number": 0}, "to": {"again": {"pane": "w2:p1"}}, "by": by, "now_ms": 1});
    let ended = json!({"do": "ended", "terminal": "t4", "kept": true, "by": by, "now_ms": 2});
    let (now, _) = apply(&read(layout()), again).unwrap();
    let (now, _) = apply(&now, ended).unwrap();
    let (now, made) = apply(&now, json!({"do": "started", "op": "o", "terminal": "t9", "now_ms": 3})).unwrap();
    let tab = made.tab.unwrap();
    // Beside the old pane of that tab, it is the other program that is the first one.
    let (beside, _) = merge(&now, &tab, json!({"pane": "w2:p2"})).unwrap();
    let (now, _) = merge(&now, &tab, json!({"tab": "w1:t1"})).unwrap();
    // At once, and without a label that could tell where it was.
    let live = ["t1", "t2", "t3", "t4", "t9"].map(|id| json!({"id": id, "created_ms": 1}));
    let seen: Seen = serde_json::from_value(json!({"live": live, "now_ms": 10_000})).unwrap();
    let back = repair(&now, &seen).layout;
    let root = |layout: &Layout| layout.space("w2").unwrap().tabs[0].root.clone();
    let with = repair(&beside, &seen).layout;
    assert_eq!(Some(root(&with)), with.pane_of("t4"), "it was the first one");
    let pane = back.pane_of("t4").expect("it has a place again");
    assert_eq!(back.resolve(&pane), pane);
    assert_eq!(read(json!(back)), back);
    let close = json!({"do": "close", "what": {"pane": pane}, "by": by, "now_ms": 5});
    let done = back.apply(&serde_json::from_value::<Intent>(close).unwrap()).unwrap();
    assert_eq!(done.kill, ["t4"]);
}
