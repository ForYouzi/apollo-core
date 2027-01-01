//! One workspace with parts on several machines.

use apollo_layout::{
    Done, Group, Intent, Labels, Layout, LiveTerminal, Refused, Seen, Source, Space, join, joined, label_changes,
    late_names, missing_labels, rename, repair, start_labels,
};
use serde_json::{Value, json};

const ID: &str = "g-00000000000000a1";

fn group(name: &str, named_ms: u64) -> Value {
    json!({"id": ID, "name": name, "named_ms": named_ms})
}

/// A workspace with this id and name, each pane in a tab of its own.
fn space(id: &str, name: &str, group: Value, terminals: &[&str]) -> Value {
    let tabs = terminals.iter().enumerate().map(|(at, terminal)| {
        let pane = format!("{id}:p{}", at + 1);
        json!({"id": format!("{id}:t{}", at + 1), "root": pane, "layout": {"pane": pane},
            "panes": {&pane: {"terminal": terminal, "number": at + 1}}})
    });
    let mut space = json!({"id": id, "name": name, "cwd": "/src", "tabs": tabs.collect::<Vec<_>>()});
    if !group.is_null() {
        space["group"] = group;
    }
    space
}

fn read(spaces: &[Value]) -> Layout {
    Layout::read(json!({"schema": 1, "workspaces": spaces})).unwrap()
}

fn shop(name: &str, group: Value) -> Layout {
    read(&[space("w1", name, group, &["t1"])])
}

fn act(layout: &Layout, intent: Value) -> Result<Done, Refused> {
    let done = layout.apply(&serde_json::from_value::<Intent>(intent).unwrap())?;
    assert_eq!(Layout::read(json!(done.layout)).unwrap(), done.layout, "nothing in it is tidied away");
    Ok(done)
}

/// The name of the first workspace, and its mark.
fn name(layout: &Layout) -> (Option<&str>, Option<Group>) {
    (layout.workspaces[0].name.as_deref(), layout.workspaces[0].group())
}

fn marked(name: &str, named_ms: u64) -> Group {
    serde_json::from_value(group(name, named_ms)).unwrap()
}

fn source(layout: &Layout, fresh: bool) -> Source<'_> {
    Source { core: "", layout, fresh, now_ms: 0 }
}

fn fresh(layouts: &[Layout]) -> Vec<Source<'_>> {
    layouts.iter().map(|layout| source(layout, true)).collect()
}

/// Writes what is still missing until nothing is.
fn agree(layouts: &mut [Layout], now_ms: u64) {
    for round in 0.. {
        let late = late_names(&fresh(layouts), now_ms);
        if late.is_empty() {
            return;
        }
        assert!(round < 2, "{late:?}");
        for (at, intent) in late {
            layouts[at] = layouts[at].apply(&intent).unwrap().layout;
        }
    }
}

#[test]
fn a_mark_is_given_once_and_one_of_another_form_is_kept() {
    let plain = shop("Shop", Value::Null);
    let mark = |layout: &Layout, id: &str| {
        let group = json!({"id": id, "name": null, "named_ms": 5});
        act(layout, json!({"do": "mark", "workspace": "w1", "group": group})).unwrap()
    };
    let first = mark(&plain, ID);
    assert_eq!(first.made.group, Some(marked("Shop", 5)), "with the name that it has");
    let second = mark(&first.layout, "g-00000000000000b2");
    assert_eq!((second.layout, second.made.group), (first.layout.clone(), first.made.group), "the one that is there");
    assert_eq!(name(&first.layout), (Some("Shop"), Some(marked("Shop", 5))));

    let odd = json!({"do": "mark", "workspace": "w1", "group": {"id": "shop"}});
    let unmarked = act(&plain, odd).unwrap();
    assert_eq!((unmarked.layout, unmarked.made.group), (plain, None));
    for odd in [json!("later"), json!({"id": 5}), json!({"id": "shop"}), json!([1])] {
        let layout = shop("Shop", odd.clone());
        assert_eq!((name(&layout).1, &json!(layout)["workspaces"][0]["group"]), (None, &odd));
        assert!(joined(&fresh(&[layout]))[0].group.is_none());
    }
    let more = json!({"id": ID, "name": "Shop", "named_ms": 5, "later": true});
    assert_eq!(json!(shop("Shop", more.clone()))["workspaces"][0]["group"], more);
}

#[test]
fn a_late_mark_does_not_take_the_name_that_a_person_gave_meanwhile() {
    let mark = |layout| act(&layout, json!({"do": "mark", "workspace": "w1", "group": group("Old", 2)})).unwrap();
    let renamed = mark(shop("New", Value::Null));
    assert_eq!(
        (name(&renamed.layout), renamed.made.group),
        ((Some("New"), Some(marked("New", 2))), Some(marked("New", 2)))
    );
    assert_eq!(name(&mark(shop("", Value::Null)).layout).0, Some("Old"), "the one that was shown");
}

#[test]
fn a_mark_changes_its_name_and_goes_and_never_over_a_newer_name() {
    let set = |layout: &Layout, group: Value| {
        act(layout, json!({"do": "group", "workspace": "w1", "group": group})).unwrap().layout
    };
    let now = shop("Shop", group("Shop", 5));
    assert_eq!(name(&set(&now, group("Store", 6))), (Some("Store"), Some(marked("Store", 6))));
    assert_eq!(set(&now, group("Older", 4)), now);
    let other = json!({"id": "g-00000000000000b2", "name": "Other", "named_ms": 1});
    assert_eq!(name(&set(&now, other)).0, Some("Other"), "it joins another one");
    let left = set(&now, Value::Null);
    assert_eq!(name(&left), (Some("Shop"), None), "it leaves, and keeps its name");
    assert!(joined(&fresh(std::slice::from_ref(&left)))[0].group.is_none());
    assert_eq!(name(&set(&left, group("Shop", 1))).1, Some(marked("Shop", 1)), "and can come again");
    let again = act(&left, json!({"do": "mark", "workspace": "w1", "group": group("", 1)})).unwrap().layout;
    assert_eq!(name(&again).1, Some(marked("Shop", 1)));
    assert_eq!(set(&shop("Shop", Value::Null), Value::Null), shop("Shop", Value::Null));
    let by_field = json!({"do": "set_workspace", "workspace": "w1", "fields": {"group": null}});
    assert!(matches!(act(&now, by_field), Err(Refused::Invalid(_))));
}

#[test]
fn parts_stand_together_where_the_first_one_stands() {
    let here = read(&[
        space("w1", "Docs", Value::Null, &["t1"]),
        space("w2", "Shop", group("Shop", 5), &["t2"]),
        space("w3", "Shop", Value::Null, &["t3"]),
    ]);
    let devbox =
        read(&[space("w1", "Shop", group("Shop", 5), &["t1"]), space("w4", "Shop", group("Shop", 5), &["t2"])]);
    let trainer = read(&[space("w9", "Docs", Value::Null, &["t1"]), space("w1", "Shop", group("Shop", 5), &["t2"])]);
    let all = [here, devbox, trainer];
    let seen: Vec<_> = joined(&fresh(&all))
        .into_iter()
        .map(|one| (one.name.unwrap(), one.parts.iter().map(|(at, space)| (*at, space.id.clone())).collect::<Vec<_>>()))
        .collect();
    let part = |at: usize, id: &str| (at, id.to_owned());
    assert_eq!(
        seen,
        [
            ("Docs".to_owned(), vec![part(0, "w1")]),
            ("Shop".to_owned(), vec![part(0, "w2"), part(1, "w1"), part(1, "w4"), part(2, "w1")]),
            ("Shop".to_owned(), vec![part(0, "w3")]), // the same name is not enough
            ("Docs".to_owned(), vec![part(2, "w9")]),
        ]
    );
    assert!(joined(&[]).is_empty());
    let unnamed = [shop("", json!({"id": ID, "named_ms": 1}))];
    assert_eq!(joined(&fresh(&unnamed))[0].name, None);
}

#[test]
fn the_newest_name_gets_to_all_parts() {
    // One was away when the name was given.
    let mut all = [shop("Market", group("Market", 9)), shop("Shop", group("Shop", 5))];
    agree(&mut all, 20);
    assert!(all.iter().all(|one| name(one) == (Some("Market"), Some(marked("Market", 9)))));

    // An older client renamed its part: that one is newest, and gets a time.
    let mut all = [shop("Shop", group("Shop", 5)), shop("Store", group("Shop", 5)), shop("Shop", group("Shop", 5))];
    agree(&mut all, 20);
    assert!(all.iter().all(|one| name(one) == (Some("Store"), Some(marked("Store", 20)))));
    // Also when the clock is far behind.
    let mut all = [shop("Shop", group("Shop", 500)), shop("Store", group("Shop", 500))];
    agree(&mut all, 20);
    assert!(all.iter().all(|one| name(one).1 == Some(marked("Store", 501))));
    // It took the name away.
    let mut all = [shop("Shop", group("Shop", 5)), shop("", group("Shop", 5))];
    agree(&mut all, 20);
    assert!(all.iter().all(|one| name(one).0.is_none_or(str::is_empty) && name(one).1.unwrap().name.is_none()));
    // At the same time: everybody takes the same one.
    let mut all = [shop("A", group("A", 5)), shop("B", group("B", 5))];
    agree(&mut all, 20);
    assert!(all.iter().all(|one| name(one).0 == Some("B")));
}

#[test]
fn a_name_gets_through_whatever_time_the_mark_has() {
    // A repair gave the mark back, and then an older client gave a name that is earlier in the alphabet.
    for (new, now) in [("Alpha", Some("Alpha")), ("", None)] {
        let mut all = [shop(new, group("Zulu", 0))];
        agree(&mut all, 99);
        assert_eq!(name(&all[0]).1.map(|group| (group.name, group.named_ms)), Some((now.map(str::to_owned), 99)));
    }
    assert!(late_names(&fresh(&[shop("Zulu", group("Zulu", 0))]), 99).is_empty());
    // No clock says this.
    for odd in [u64::MAX, 1 << 53] {
        let all = [shop("Shop", group("Shop", odd)), shop("Shop", group("Shop", 5))];
        for (at, intent) in rename(&fresh(&all), ID, Some("Alpha"), 55) {
            assert_eq!(name(&all[at].apply(&intent).unwrap().layout).1, Some(marked("Alpha", 55)));
        }
        let mut old = [shop("Alpha", group("Shop", odd))];
        agree(&mut old, 55);
        assert_eq!(name(&old[0]).1, Some(marked("Alpha", 55)));
    }
}

#[test]
fn an_old_name_does_not_undo_a_newer_one() {
    // An older client called it Store on devbox, which went away. Then somebody here called it Market.
    let here = shop("Market", group("Market", 9));
    let devbox = shop("Store", group("Shop", 5));
    let saved = [source(&here, true), source(&devbox, false)];
    assert!(late_names(&saved, 20).is_empty() && late_names(&saved, 30).is_empty());
    assert_eq!(joined(&saved)[0].name.as_deref(), Some("Market"));
    let mut all = [here, devbox];
    agree(&mut all, 40);
    assert!(all.iter().all(|one| name(one).0 == Some("Market")), "also when it is back");

    // Nothing newer was given: it counts as soon as it is read, not from what was saved.
    let (here, devbox) = (shop("Shop", group("Shop", 5)), shop("Store", group("Shop", 5)));
    let saved = [source(&here, true), source(&devbox, false)];
    assert!(late_names(&saved, 20).is_empty());
}

#[test]
fn a_person_gives_a_name_to_all_that_are_reached() {
    let all = [shop("Shop", group("Shop", 5)), shop("Shop", group("Shop", 700)), shop("Shop", group("Shop", 5))];
    let mut from = fresh(&all);
    from[2].fresh = false;
    let writes = rename(&from, ID, Some("Store"), 20);
    assert_eq!(writes.iter().map(|(at, _)| *at).collect::<Vec<_>>(), [0, 1]);
    for (at, intent) in writes {
        assert_eq!(
            name(&all[at].apply(&intent).unwrap().layout).1,
            Some(marked("Store", 701)),
            "after every known one"
        );
    }
    assert!(rename(&from, "g-00000000000000b2", Some("Store"), 20).is_empty());
}

#[test]
fn two_workspaces_become_one_but_never_with_two_parts_on_one_machine() {
    let here = read(&[space("w1", "Shop", Value::Null, &["t1"]), space("w2", "Docs", Value::Null, &["t2"])]);
    let devbox = read(&[space("w3", "shop-api", Value::Null, &["t1"])]);
    let trainer = shop("rank", Value::Null);
    let mut all = [here, devbox, trainer];
    let write = |all: &mut [Layout], one: (usize, &str), other: (usize, &str), name: Option<&str>| {
        for (at, intent) in join(&fresh(all), one, other, name, 0xA1, 20).unwrap() {
            all[at] = all[at].apply(&intent).unwrap().layout;
        }
    };
    write(&mut all, (0, "w1"), (1, "w3"), None);
    assert_eq!(all.each_ref().map(|one| name(one).1), [Some(marked("Shop", 20)), Some(marked("Shop", 20)), None]);
    write(&mut all, (2, "w1"), (1, "w3"), Some("Store"));
    assert!(all.iter().all(|one| name(one).1.is_some_and(|group| group.name.as_deref() == Some("Store"))), "{all:?}");
    assert_eq!(joined(&fresh(&all))[0].parts.len(), 3);
    assert!(late_names(&fresh(&all), 30).is_empty());

    let refused = |one, other| join(&fresh(&all), one, other, None, 1, 30).unwrap_err();
    assert!(matches!(refused((0, "w2"), (1, "w3")), Refused::Invalid(_)), "a part is here already");
    assert!(matches!(refused((0, "w1"), (2, "w1")), Refused::Invalid(_)), "they are one");
    assert!(matches!(refused((0, "w1"), (2, "w7")), Refused::NotFound(_)));
    let mut from = fresh(&all);
    from[1].fresh = false;
    let lone = read(&[space("w5", "Lone", Value::Null, &["t5"])]);
    from.push(source(&lone, true));
    let writes = join(&from, (3, "w5"), (0, "w1"), None, 1, 30).unwrap();
    assert_eq!(writes.iter().map(|(at, _)| *at).collect::<Vec<_>>(), [3, 0, 2], "all that are reached");
}

#[test]
fn a_close_ends_only_what_its_question_named() {
    let close = |named: &[&str], of: Value| json!({"do": "close", "what": of, "named": {"programs": named, "starts": ["op1"]}, "by": {"computer": "c", "pid": 1, "started_ms": 1}, "now_ms": 1});
    let now = read(&[space("w1", "Shop", group("Shop", 5), &["t1", "t2"])]);
    let space = json!({"workspace": "w1"});
    assert_eq!(act(&now, close(&["t2", "t1", "gone"], space.clone())).unwrap().kill, ["t1", "t2"]);
    assert_eq!(act(&now, close(&["t1"], space.clone())).unwrap_err(), Refused::Changed);
    assert_eq!(act(&now, close(&["t1"], json!({"tab": "w1:t2"}))).unwrap_err(), Refused::Changed);
    assert_eq!(act(&now, close(&["t1"], json!({"pane": "w1:p1"}))).unwrap().kill, ["t1"]);
    for to in [json!({"new_tab": {"workspace": "w1"}}), json!({"again": {"pane": "w1:p1"}})] {
        let begin = |op: &str| {
            let begin = json!({"do": "begin", "op": op, "content": {"number": 0}, "to": to,
                "by": {"computer": "c", "pid": 1, "started_ms": 1}, "now_ms": 1});
            act(&now, begin).unwrap().layout
        };
        // Somebody started it after the question, also when it is called like a program.
        for op in ["op2", "t1"] {
            let close = close(&["t1", "t2"], space.clone());
            assert_eq!(act(&begin(op), close).unwrap_err(), Refused::Changed, "{op} {to}");
        }
        let closed = act(&begin("op1"), close(&["t1", "t2"], space.clone())).unwrap();
        assert!(closed.layout.pending["op1"].closed);
    }
}

fn start(to: Value) -> Value {
    json!({"do": "begin", "op": "o", "content": {"number": 0}, "to": to,
        "by": {"computer": "c", "pid": 1, "started_ms": 1}, "now_ms": 1})
}

fn live(id: &str, labels: Value) -> LiveTerminal {
    serde_json::from_value(json!({"id": id, "created_ms": 1, "cwd": "/src", "labels": labels})).unwrap()
}

fn seen(live: Vec<LiveTerminal>) -> Seen {
    Seen { live, now_ms: 1_000_000, gone: Vec::new() }
}

#[test]
fn a_start_on_another_machine_makes_a_part_with_the_mark() {
    let to = json!({"new_workspace": {"cwd": "/srv", "name": "Shop", "group": group("Shop", 5)}});
    let begun = act(&Layout::default(), start(to)).unwrap().layout;
    let labels = start_labels(&begun, "o");
    assert_eq!((labels["apollo.group"].as_str(), labels["apollo.given-space"].as_str()), (ID, "Shop"));
    let done = act(&begun, json!({"do": "started", "op": "o", "terminal": "t1", "now_ms": 2})).unwrap().layout;
    assert_eq!(name(&done), (Some("Shop"), Some(marked("Shop", 5))));
    // Who started it died: somebody else finishes.
    let came = live("t1", json!(labels));
    assert_eq!(name(&repair(&begun, &seen(vec![came])).layout).1, Some(marked("Shop", 5)));

    // Its workspace went meanwhile.
    let to = json!({"new_tab": {"workspace": "w1"}});
    let begun = act(&shop("Shop", group("Shop", 5)), start(to)).unwrap().layout;
    let release = act(&begun, json!({"do": "release", "pane": "w1:p1"})).unwrap().layout;
    assert!(release.workspaces.is_empty());
    let done = act(&release, json!({"do": "started", "op": "o", "terminal": "t2", "now_ms": 2})).unwrap().layout;
    assert_eq!(name(&done), (Some("Shop"), Some(marked("Shop", 5))));
}

#[test]
fn who_left_is_not_brought_back() {
    let with = shop("Shop", group("Shop", 5));
    let leave = json!({"do": "group", "workspace": "w1", "group": null});
    let labels = json!({"apollo.pane": "w1:p1", "apollo.group": ID});
    // A second window gave the label back from what it had read before.
    let left = act(&with, leave.clone()).unwrap().layout;
    let late = [live("t1", labels)];
    assert_eq!(repair(&left, &seen(late.to_vec())).layout, left);
    assert_eq!(missing_labels(&left, &late)[0].1["apollo.group"], None);

    // A start that was on its way makes the workspace again, whoever finishes it.
    let begun = act(&with, start(json!({"new_tab": {"workspace": "w1"}}))).unwrap().layout;
    let came = live("t2", json!(start_labels(&begun, "o")));
    let left = act(&begun, leave).unwrap().layout;
    let left = act(&left, json!({"do": "release", "pane": "w1:p1"})).unwrap().layout;
    let done = act(&left, json!({"do": "started", "op": "o", "terminal": "t2", "now_ms": 2})).unwrap().layout;
    for done in [&repair(&left, &seen(vec![came.clone()])).layout, &repair(&done, &seen(vec![came])).layout] {
        assert!(done.workspaces.len() == 1 && name(done).1.is_none(), "{done:?}");
    }
    // And one that joined another one is a part of that.
    let other = json!({"id": "g-00000000000000b2", "name": "Other", "named_ms": 1});
    let joined = act(&begun, json!({"do": "group", "workspace": "w1", "group": other})).unwrap().layout;
    let alone = act(&joined, json!({"do": "release", "pane": "w1:p1"})).unwrap().layout;
    let done = act(&alone, json!({"do": "started", "op": "o", "terminal": "t2", "now_ms": 2})).unwrap().layout;
    assert_eq!(name(&done).1.unwrap().id, "g-00000000000000b2");
}

#[test]
fn what_a_person_said_last_about_the_mark_counts_whoever_makes_the_workspace_again() {
    let with = read(&[space("w1", "Shop", group("Shop", 5), &["t1", "t2"])]);
    let by = json!({"computer": "c", "pid": 1, "started_ms": 1});
    let ended = json!({"do": "ended", "terminal": "t2", "kept": true, "by": by, "now_ms": 1});
    let other = json!({"id": "g-00000000000000b2", "name": "Other", "named_ms": 1});
    for (group, want) in [(Value::Null, None), (other, Some("g-00000000000000b2"))] {
        let set = json!({"do": "group", "workspace": "w1", "group": group});
        let id = |layout: &Layout| name(layout).1.map(|group| group.id);
        // Core gives a program back that ended before.
        let gone = act(&with, ended.clone()).unwrap().layout;
        let left = act(&gone, set.clone()).unwrap().layout;
        let left = act(&left, json!({"do": "release", "pane": "w1:p1"})).unwrap().layout;
        assert!(left.workspaces.is_empty());
        let back = repair(&left, &Seen { now_ms: 2, ..seen(vec![live("t2", json!({}))]) }).layout;
        assert_eq!(id(&back).as_deref(), want);
        // 0.0.4 does that, and puts there what it finds in `ended`.
        let mut by_old = json!(left);
        by_old["ended"] = json!([]);
        by_old["workspaces"] = json!([space("w1", "Shop", self::group("Shop", 5), &["t2"])]);
        assert_eq!(id(&Layout::read(by_old).unwrap()).as_deref(), want);

        // 0.0.4 finishes a start that had its labels before. It keeps only what it doesn't know in the layout.
        let begun = act(&with, start(json!({"new_tab": {"workspace": "w1"}}))).unwrap().layout;
        let came = live("t9", json!(start_labels(&begun, "o")));
        let mut by_old = json!(act(&begun, set).unwrap().layout);
        by_old["pending"] = json!({});
        by_old["workspaces"] = json!([space("w1", "Shop", Value::Null, &["t9"])]);
        let repaired = repair(&Layout::read(by_old).unwrap(), &seen(vec![came])).layout;
        assert_eq!(id(&repaired).as_deref(), want);
    }
    // A name that was given while the start was on its way.
    let begun = act(&with, start(json!({"new_tab": {"workspace": "w1"}}))).unwrap().layout;
    let set = json!({"do": "group", "workspace": "w1", "group": group("Store", 10)});
    let mut now = act(&begun, set).unwrap().layout;
    for pane in ["w1:p1", "w1:p2"] {
        now = act(&now, json!({"do": "release", "pane": pane})).unwrap().layout;
    }
    let done = act(&now, json!({"do": "started", "op": "o", "terminal": "t9", "now_ms": 2})).unwrap().layout;
    assert_eq!(name(&done), (Some("Store"), Some(marked("Store", 10))));

    // And then it left: its old name doesn't come back.
    let mut now = act(&begun, json!({"do": "group", "workspace": "w1", "group": group("Store", 10)})).unwrap().layout;
    now = act(&now, json!({"do": "group", "workspace": "w1", "group": null})).unwrap().layout;
    for pane in ["w1:p1", "w1:p2"] {
        now = act(&now, json!({"do": "release", "pane": pane})).unwrap().layout;
    }
    let done = act(&now, json!({"do": "started", "op": "o", "terminal": "t9", "now_ms": 2})).unwrap().layout;
    assert_eq!(name(&done), (None, None));

    // 0.0.4 made it again, and somebody gave it a name there: that is the newest one.
    let mut by_old =
        json!(act(&begun, json!({"do": "group", "workspace": "w1", "group": group("Shop", 6)})).unwrap().layout);
    by_old["workspaces"] = json!([space("w1", "Latest", Value::Null, &["t9"])]);
    let mut all = [Layout::read(by_old.clone()).unwrap(), shop("Shop", group("Shop", 6))];
    agree(&mut all, 20);
    assert!(all.iter().all(|one| name(one) == (Some("Latest"), Some(marked("Latest", 20)))));
    // Without one it has that of the mark.
    by_old["workspaces"][0]["name"] = Value::Null;
    assert_eq!(name(&Layout::read(by_old).unwrap()), (Some("Shop"), Some(marked("Shop", 6))));
    // This one ended before the workspace had a mark, under its name of then.
    let plain = read(&[space("w1", "Api", Value::Null, &["t1", "t2"])]);
    let mut gone = act(&plain, ended.clone()).unwrap().layout;
    gone = act(&gone, json!({"do": "group", "workspace": "w1", "group": group("Shop", 5)})).unwrap().layout;
    gone = act(&gone, json!({"do": "release", "pane": "w1:p1"})).unwrap().layout;
    // An older client puts back what is written there.
    let place = &gone.ended[0].place.as_ref().unwrap().workspace;
    assert_eq!((place.name.as_deref(), place.group()), (Some("Shop"), Some(marked("Shop", 5))));
    let back = repair(&gone, &Seen { now_ms: 2, ..seen(vec![live("t2", json!({}))]) }).layout;
    assert_eq!(name(&back), (Some("Shop"), Some(marked("Shop", 5))));

    // An older client gave a name, and then the computer went down.
    for (given, want) in [(json!("Latest"), Some("Latest")), (Value::Null, None)] {
        let now = act(&plain, json!({"do": "group", "workspace": "w1", "group": group("Shop", 5)})).unwrap().layout;
        let now = act(&now, json!({"do": "release", "pane": "w1:p1"})).unwrap().layout;
        let now = act(&now, json!({"do": "rename", "what": {"workspace": "w1"}, "name": given})).unwrap().layout;
        let gone = act(&now, ended.clone()).unwrap().layout;
        assert!(gone.workspaces.is_empty());
        let back = repair(&gone, &Seen { now_ms: 2, ..seen(vec![live("t2", json!({}))]) }).layout;
        assert_eq!(name(&back), (want, Some(marked("Shop", 5))));
    }

    // No list grows without end, and what can still be needed stays.
    let mut full = json!(act(&begun, json!({"do": "group", "workspace": "w1", "group": null})).unwrap().layout);
    for number in 3..=502 {
        full["regrouped"][format!("w{number}")] = Value::Null;
    }
    full["workspaces"].as_array_mut().unwrap().push(space("w2", "Docs", Value::Null, &["t5"]));
    let mut full = Layout::read(full).unwrap();
    for pane in ["w1:p1", "w1:p2"] {
        full = act(&full, json!({"do": "release", "pane": pane})).unwrap().layout;
    }
    full = act(&full, json!({"do": "mark", "workspace": "w2", "group": group("Docs", 5)})).unwrap().layout;
    assert!(full.regrouped.contains_key("w1") && full.regrouped.contains_key("w2"));
    assert!(full.regrouped.len() <= 501);
    full = act(&full, json!({"do": "started", "op": "o", "terminal": "t9", "now_ms": 2})).unwrap().layout;
    assert!(full.space("w1").unwrap().group().is_none());

    let mut layout = shop("Shop", group("Shop", 5));
    for _ in 0..2 {
        layout = act(&layout, json!({"do": "group", "workspace": "w1", "group": null})).unwrap().layout;
        layout = act(&layout, json!({"do": "mark", "workspace": "w1", "group": group("Shop", 5)})).unwrap().layout;
    }
    assert_eq!((name(&layout).1, layout.regrouped.len()), (Some(marked("Shop", 5)), 1));
}

#[test]
fn the_mark_outlives_all_programs_and_an_older_client() {
    // The computer went down, and core gives the programs back.
    let with = shop("Shop", group("Shop", 5));
    let ended = json!({"do": "ended", "terminal": "t1", "kept": true, "by": {"computer": "c", "pid": 1, "started_ms": 1}, "now_ms": 1});
    let gone = act(&with, ended).unwrap().layout;
    assert!(gone.workspaces.is_empty());
    let back = repair(&gone, &Seen { now_ms: 2, ..seen(vec![live("t1", json!({}))]) }).layout;
    assert_eq!(name(&back), (Some("Shop"), Some(marked("Shop", 5))));

    // What 0.0.4 writes after `started` of a start that this version began: it knows no marks.
    let to = json!({"new_workspace": {"cwd": "/srv", "name": "Shop", "group": group("Shop", 5)}});
    let begun = act(&Layout::default(), start(to)).unwrap().layout;
    let labels = json!(start_labels(&begun, "o"));
    let by_old: Value = serde_json::from_str(include_str!("started-by-0.0.4.json")).unwrap();
    let by_old = Layout::read(by_old).unwrap();
    assert_eq!(name(&by_old), (Some("Shop"), None));
    let repaired = repair(&by_old, &seen(vec![live("t1", labels)])).layout;
    assert_eq!(name(&repaired), (Some("Shop"), Some(marked("Shop", 0))));

    // A form that is not known is no reason to read nothing.
    let mut odd = json!(begun);
    odd["pending"]["o"]["to"]["new_workspace"]["group"] = json!("future");
    odd["pending"]["o"]["group"] = json!("future");
    let odd = Layout::read(odd).unwrap();
    let done = act(&odd, json!({"do": "started", "op": "o", "terminal": "t1", "now_ms": 2})).unwrap().layout;
    assert_eq!(name(&done), (Some("Shop"), None));
    assert_eq!(done.workspaces[0].group, json!("future"));
}

#[test]
fn a_repair_gives_a_lost_mark_back_but_not_to_who_left() {
    let labels = json!({"apollo.pane": "w1:p1", "apollo.group": ID, "apollo.given-space": "Shop"});
    // A released client finished the start, or the workspace had to be made again.
    for before in [shop("Shop", Value::Null), Layout::default()] {
        let repaired = repair(&before, &seen(vec![live("t1", labels.clone())])).layout;
        assert_eq!(name(&repaired), (Some("Shop"), Some(marked("Shop", 0))), "any other part has a newer name");
        assert!(apollo_layout::fits(&repaired, &seen(vec![live("t1", labels.clone())])));
    }
    // Only some of its programs say so, or a person moved it out.
    let two = read(&[space("w1", "Shop", Value::Null, &["t1", "t2"])]);
    let only_one = seen(vec![live("t1", labels.clone()), live("t2", json!({"apollo.pane": "w1:p2"}))]);
    assert_eq!(name(&repair(&two, &only_one).layout).1, None);
    let all = read(&[space("w1", "Shop", group("Shop", 5), &["t1", "t2"])]);
    let moved = act(&all, json!({"do": "move_pane", "pane": "w1:p2", "to": {"new_workspace": {"cwd": "/"}}})).unwrap();
    let late = json!({"apollo.pane": "w1:p2", "apollo.group": ID});
    let repaired = repair(&moved.layout, &seen(vec![live("t1", labels.clone()), live("t2", late)])).layout;
    assert_eq!(repaired.workspaces.iter().map(|space| space.group().is_some()).collect::<Vec<_>>(), [true, false]);
    // A helper has no pane. Its label alone does nothing, and stays.
    let helper = live("t9", json!({"apollo.group": ID}));
    let with = seen(vec![live("t1", labels), helper.clone()]);
    let now = shop("Shop", group("Shop", 5));
    assert!(apollo_layout::fits(&now, &with));
    assert!(missing_labels(&now, &[helper]).is_empty());
}

#[test]
fn the_label_follows_the_mark() {
    let of = |changes: Vec<(String, Labels)>| -> Vec<_> {
        changes.into_iter().map(|(_, labels)| labels.get("apollo.group").cloned()).collect()
    };
    let (plain, with) = (shop("Shop", Value::Null), shop("Shop", group("Shop", 5)));
    assert_eq!(of(label_changes(&plain, &with)), [Some(Some(ID.to_owned()))]);
    assert_eq!(of(label_changes(&with, &plain)), [Some(None)]);

    // An agent without a pane stays with its workspace, as long as that is a part.
    let all = read(&[space("w1", "Shop", group("Shop", 5), &["t1", "t2"])]);
    let detached = act(&all, json!({"do": "detach", "pane": "w1:p2", "now_ms": 1})).unwrap().layout;
    assert_eq!(of(label_changes(&all, &detached)), [None]);
    let left = act(&detached, json!({"do": "group", "workspace": "w1", "group": null})).unwrap().layout;
    assert_eq!(of(label_changes(&detached, &left)), [Some(None), Some(None)]);
}

#[test]
fn whoever_starts_a_program_for_a_mark_finds_its_part() {
    let now = read(&[space("w1", "Other", Value::Null, &["t1"]), space("w2", "Shop", group("Shop", 5), &["t2"])]);
    let asks = |layout: &Layout, space: &str| {
        let asked = live("t7", json!({"apollo.space": space}));
        let all = ["t1", "t2"].map(|id| live(id, json!({}))).into_iter().chain([asked]).collect();
        let layout = repair(layout, &seen(all)).layout;
        let id = layout.panes().find(|(_, _, _, pane)| pane.has("t7")).unwrap().0.id.clone();
        (layout.space(&id).unwrap().clone(), layout.workspaces.len())
    };
    let (found, _): (Space, _) = asks(&now, ID);
    assert_eq!(found.id, "w2");
    assert_eq!(asks(&now, "w1").0.id, "w1");
    let (made, count) = asks(&read(&[space("w1", "Other", Value::Null, &["t1"])]), ID);
    assert_eq!(
        (count, made.group().map(|group| (group.id, group.named_ms)), made.asked_for),
        (2, Some((ID.into(), 0)), None)
    );
}

/// Three parts, lines that go and come, clocks that are wrong, older clients, and two windows that each
/// remember what they saw last.
#[test]
fn parts_agree_on_a_name_in_any_order() {
    let mut number = 88_172_645_463_325_252_u64;
    let mut below = |limit: usize| {
        number ^= number << 13;
        number ^= number >> 7;
        number ^= number << 17;
        (number % limit as u64) as usize
    };
    for run in 0..3000 {
        let mut all: Vec<Layout> = (0..3).map(|_| shop("n0", group("n0", 1))).collect();
        let mut saved = [all.clone(), all.clone()];
        let (mut up, mut now_ms) = ([true; 3], 10);
        // The name given last, as long as each one reached all parts and no older one was on its way.
        let mut last = Some("n0".to_owned());
        for step in 1..14 {
            now_ms += 1 + below(5) as u64;
            let window = below(2);
            let agreed =
                all.iter().all(|one| name(one) == name(&all[0]) && name(one).1.unwrap().name.as_deref() == name(one).0);
            for at in 0..3 {
                if up[at] {
                    saved[window][at] = all[at].clone();
                }
            }
            let from: Vec<_> = (0..3).map(|at| source(&saved[window][at], up[at])).collect();
            let given = format!("n{step}");
            let writes = match below(5) {
                0 => {
                    let at = below(3);
                    up[at] = !up[at];
                    continue;
                }
                1 => {
                    last = last.filter(|_| up == [true; 3]).map(|_| given.clone());
                    rename(&from, ID, Some(&given), now_ms + [0, 500, 1000][below(3)])
                }
                2 => {
                    last = last.filter(|_| up == [true; 3] && agreed).map(|_| given.clone());
                    let old = json!({"do": "rename", "what": {"workspace": "w1"}, "name": given});
                    vec![(below(3), serde_json::from_value(old).unwrap())]
                }
                _ => late_names(&from, now_ms),
            };
            for (at, intent) in writes {
                all[at] = all[at].apply(&intent).unwrap().layout;
            }
        }
        agree(&mut all, now_ms + 2000);
        assert!(all.iter().all(|one| name(one) == name(&all[0])), "run {run}");
        assert!(last.is_none() || name(&all[0]).0 == last.as_deref(), "run {run}: {last:?} {:?}", name(&all[0]));
    }
}
