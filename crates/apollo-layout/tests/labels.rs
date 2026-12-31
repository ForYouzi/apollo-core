//! The labels say what is in the layout and what a person called something, and nothing else.

use std::collections::BTreeMap;

use apollo_layout::{Intent, Labels, Layout, LiveTerminal, label_changes, missing_labels, start_labels};
use serde_json::{Value, json};

fn leaf(pane: &str) -> Value {
    json!({"pane": pane})
}

/// Two tabs: in the first two panes, in the second one that a client named after its program.
fn layout() -> Value {
    json!({"schema": 1, "next_ws": 2, "workspaces": [{"id": "w1", "cwd": "/src/shop", "next_tab": 3, "next_pane": 4, "tabs": [
        {"id": "w1:t1", "name": "main", "root": "w1:p1",
            "layout": {"split": "right", "ratio": 0.5, "first": leaf("w1:p3"), "second": leaf("w1:p1")},
            "panes": {"w1:p1": {"terminal": "t1", "number": 1}, "w1:p3": {"terminal": "t3", "number": 3, "label": "server"}}},
        {"id": "w1:t2", "name": "claude", "automatic": true, "root": "w1:p2", "layout": leaf("w1:p2"),
            "panes": {"w1:p2": {"terminal": "t2", "number": 2}}}]}]})
}

fn read(layout: Value) -> Layout {
    Layout::read(layout).unwrap()
}

/// What a terminal has when a client gave the labels it lacks.
fn labels_of(layout: &Layout, terminal: &str, has: &[(&str, &str)]) -> Labels {
    let labels = has.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect();
    let live = LiveTerminal { id: terminal.into(), created_ms: 1, cwd: "/".into(), labels };
    missing_labels(layout, &[live]).pop().map(|(_, labels)| labels).unwrap_or_default()
}

fn given(pairs: &[(&'static str, &str)]) -> Labels {
    pairs.iter().map(|(name, value)| (*name, Some((*value).to_owned()))).collect()
}

#[test]
fn they_have_places_and_given_names_and_no_automatic_ones() {
    let layout = read(layout());
    let facts = |pane, tab, number, order| {
        [("apollo.pane", pane), ("apollo.tab-id", tab), ("apollo.pane-number", number), ("apollo.order", order)]
    };
    let mut first = given(&facts("w1:p3", "w1:t1", "3", "1.1"));
    first.extend(given(&[("apollo.given-pane", "server"), ("apollo.given-tab", "main")]));
    assert_eq!(labels_of(&layout, "t3", &[]), first, "by its place on the screen, not by its id");
    let second = given(&facts("w1:p2", "w1:t2", "2", "2.1"));
    assert_eq!(labels_of(&layout, "t2", &[]), second, "a client called the tab so");
}

#[test]
fn a_client_from_before_can_write_its_names_beside_them_for_ever() {
    let layout = read(layout());
    let facts = labels_of(&layout, "t2", &[]);
    let mut has: Vec<_> = facts.iter().map(|(name, value)| (*name, value.as_deref().unwrap())).collect();
    has.extend([("apollo.pane-name", "shop #2"), ("apollo.space-name", "shop"), ("where", "shop / claude")]);
    assert_eq!(labels_of(&layout, "t2", &has), Labels::new());
}

#[test]
fn a_change_tells_only_what_is_new() {
    let before = read(layout());
    let changes = |change: fn(&mut Value)| {
        let mut after = layout();
        change(&mut after["workspaces"][0]);
        label_changes(&before, &read(after)).into_iter().collect::<BTreeMap<_, _>>()
    };
    let named = changes(|space| space["name"] = "Shop".into());
    assert_eq!(named.len(), 3);
    assert!(named.values().all(|labels| *labels == given(&[("apollo.given-space", "Shop")])), "{named:?}");
    let tabs = changes(|space| space["tabs"].as_array_mut().unwrap().reverse());
    let order = |terminal: &str| tabs[terminal]["apollo.order"].as_deref();
    assert_eq!((order("t2"), order("t3"), order("t1")), (Some("1.1"), Some("2.1"), Some("2.2")));
    assert!(tabs.values().all(|labels| labels.len() == 1), "{tabs:?}");
}

#[test]
fn an_agent_that_lost_its_pane_has_no_place() {
    let mut without = layout();
    without["workspaces"][0]["tabs"].as_array_mut().unwrap().pop();
    without["detached"] = json!([{"terminal": "t2", "pane": "w1:p2", "workspace": "w1", "label": "bot"}]);
    let changes: BTreeMap<_, _> = label_changes(&read(layout()), &read(without)).into_iter().collect();
    let agent = &changes["t2"];
    assert_eq!(agent["apollo.given-pane"].as_deref(), Some("bot"));
    for gone in ["apollo.tab-id", "apollo.pane-number", "apollo.order", "apollo.given-tab", "apollo.given-space"] {
        assert!(agent.get(gone).is_none_or(Option::is_none), "{gone}: {agent:?}");
    }
    assert_eq!(agent["apollo.order"], None, "it had one");
}

#[test]
fn a_program_without_a_pane_loses_what_came_late() {
    let mut without = layout();
    without["workspaces"][0]["tabs"].as_array_mut().unwrap().pop();
    let without = read(without);
    let late = [("apollo.order", "2.1"), ("apollo.given-space", "Shop"), ("note", "mine")];
    let gone = Labels::from([("apollo.given-space", None), ("apollo.order", None)]);
    assert_eq!(labels_of(&without, "t2", &late), gone);
    let comes = [&late[..], &[("apollo.pane", "w1:p9")]].concat();
    assert_eq!(labels_of(&without, "t2", &comes), Labels::new(), "it may just be starting");
}

#[test]
fn a_program_starts_with_its_place_behind_a_pane_of_one_client() {
    let mut before = layout();
    let tab = &mut before["workspaces"][0]["tabs"][1];
    tab["layout"] = json!({"split": "right", "ratio": 0.5, "first": leaf("w1:p4"), "second": leaf("w1:p2")});
    tab["panes"]["w1:p4"] = json!({"app": {"mod": "changes"}, "number": 4});
    before["workspaces"][0]["next_pane"] = 5.into();
    let by = json!({"computer": "c", "pid": 1, "started_ms": 1});
    let beside = json!({"beside": {"before": false, "pane": "w1:p2", "ratio": 0.5, "split": "right"}});
    let begin = json!({"do": "begin", "op": "op1", "content": {"number": 0}, "to": beside, "by": by, "now_ms": 1});
    let intent: Intent = serde_json::from_value(begin).unwrap();
    let begun = read(before).apply(&intent).unwrap().layout;
    let want = [
        ("apollo.op", "op1"),
        ("apollo.pane", "w1:p5"),
        ("apollo.tab-id", "w1:t2"),
        ("apollo.pane-number", "5"),
        ("apollo.order", "2.3"),
    ];
    let want: BTreeMap<_, _> = want.map(|(name, value)| (name.to_owned(), value.to_owned())).into();
    assert_eq!(start_labels(&begun, "op1"), want);
}

#[test]
fn a_name_that_a_client_made_up_does_not_come_back_as_given() {
    let detach = |pane: &str| read(layout()).apply(&Intent::Detach { pane: pane.into(), now_ms: 1 }).unwrap().layout;
    assert_eq!(detach("w1:p2").detached[0].tab_name, None);
    assert_eq!(detach("w1:p3").detached[0].tab_name.as_deref(), Some("main"));
}
