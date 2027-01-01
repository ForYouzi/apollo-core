//! A pane goes one step to a side.

use std::collections::{BTreeMap, BTreeSet};

use apollo_layout::{Intent, Layout, Refused, Side, Split, Tree};
use serde_json::{Value, json};

const SIDES: [Side; 4] = [Side::Left, Side::Right, Side::Up, Side::Down];

/// `1|2` are beside each other, `1/2` one above the other: `1|(2/3)`. Each place has an even share.
fn tree(text: &str) -> Value {
    let mut depth = 0;
    let cut = text.char_indices().find(|(_, sign)| {
        depth += i32::from(*sign == '(') - i32::from(*sign == ')');
        depth == 0 && "|/".contains(*sign)
    });
    let Some((at, sign)) = cut else {
        return match text.strip_prefix('(').and_then(|text| text.strip_suffix(')')) {
            Some(inner) => tree(inner),
            None => json!({"pane": format!("w1:p{text}"), "app": {"own": text}}),
        };
    };
    let (first, second) = (&text[..at], &text[at + 1..]);
    let mut depth = 0;
    let more = second.chars().filter(|sign| {
        depth += i32::from(*sign == '(') - i32::from(*sign == ')');
        depth == 0 && "|/".contains(*sign)
    });
    let ratio = 1.0 / (more.count() + 2) as f64;
    json!({"split": if sign == '|' { "right" } else { "down" }, "ratio": ratio, "first": tree(first), "second": tree(second)})
}

/// Rows and columns as a person sees them: how splits of one direction nest doesn't show.
fn seen(tree: &Tree) -> String {
    fn places<'a>(tree: &'a Tree, of: Split, all: &mut Vec<&'a Tree>) {
        match tree {
            Tree::Split { split, first, second, .. } if *split == of => {
                places(first, of, all);
                places(second, of, all);
            }
            tree => all.push(tree),
        }
    }
    match tree {
        Tree::Pane { pane, .. } => pane["w1:p".len()..].to_owned(),
        Tree::Split { split, .. } => {
            let mut all = Vec::new();
            places(tree, *split, &mut all);
            let all: Vec<_> = all.into_iter().map(seen).collect();
            format!("({})", all.join(if *split == Split::Right { "|" } else { "/" }))
        }
    }
}

/// The part of the tab that each pane has: width and height.
fn sizes(tree: &Tree) -> BTreeMap<String, (f32, f32)> {
    fn add(tree: &Tree, (width, height): (f32, f32), all: &mut BTreeMap<String, (f32, f32)>) {
        match tree {
            Tree::Pane { pane, .. } => drop(all.insert(pane["w1:p".len()..].to_owned(), (width, height))),
            Tree::Split { split, ratio, first, second, .. } => {
                let part =
                    |ratio| if *split == Split::Right { (width * ratio, height) } else { (width, height * ratio) };
                add(first, part(*ratio), all);
                add(second, part(1.0 - ratio), all);
            }
        }
    }
    let mut all = BTreeMap::new();
    add(tree, (1.0, 1.0), &mut all);
    all
}

fn layout(tree: Value) -> Layout {
    let panes: BTreeMap<_, _> = serde_json::from_value::<Tree>(tree.clone())
        .unwrap()
        .panes()
        .iter()
        .map(|id| ((*id).to_owned(), json!({"terminal": id.replace("w1:p", "t"), "number": 0})))
        .collect();
    let root = panes.keys().next().unwrap().clone();
    let tab = json!({"id": "w1:t1", "root": root, "layout": tree, "panes": panes});
    Layout::read(json!({"schema": 1, "workspaces": [{"id": "w1", "cwd": "/", "tabs": [tab]}]})).unwrap()
}

fn root(layout: &Layout) -> &Tree {
    &layout.workspaces[0].tabs[0].layout
}

/// `None` at the edge.
fn step(layout: &Layout, pane: &str, to: Side, unseen: &[&str]) -> Option<Layout> {
    let unseen = unseen.iter().map(|id| format!("w1:p{id}")).collect();
    match layout.apply(&Intent::StepPane { pane: format!("w1:p{pane}"), to, unseen }) {
        Ok(done) => {
            assert!(done.kill.is_empty());
            assert_eq!(Layout::read(json!(done.layout)).unwrap(), done.layout, "nothing in it is tidied away");
            assert_eq!(done.layout.terminals(), layout.terminals());
            assert_eq!(json!(done.layout.workspaces[0].tabs[0].panes), json!(layout.workspaces[0].tabs[0].panes));
            Some(done.layout)
        }
        Err(refused) => {
            assert_eq!(refused, Refused::Edge);
            None
        }
    }
}

#[test]
fn a_step_goes_past_a_pane_into_a_group_or_out_of_it() {
    use Side::{Down, Left, Right, Up};
    for (before, pane, to, after) in [
        ("1|2", "2", Left, "(2|1)"),
        ("1|2", "2", Down, "(1/2)"),
        ("1|2", "1", Down, "(2/1)"),
        ("1/2", "2", Right, "(1|2)"),
        ("1|(2/3)", "2", Left, "(1|2|3)"),
        ("1|(2/3)", "3", Down, "((1|2)/3)"),
        ("1|2|(3/4)", "2", Right, "(1|(2/3/4))"),
        ("1|2|(3/4)", "4", Right, "(1|2|3|4)"),
        ("(1|2)/3", "3", Up, "(3|1|2)"),
        // A row that fills the tab: first with its neighbour, then below all.
        ("1|2|3", "3", Down, "(1|(2/3))"),
        ("1|2|3", "2", Down, "((1/2)|3)"),
        ("1|2|3", "1", Up, "((1/2)|3)"),
        ("(1/2)|3|4", "4", Down, "((1/2)|(3/4))"),
        ("(1/2)|3", "3", Down, "(1/2/3)"),
    ] {
        let layout = layout(tree(before));
        let stepped = step(&layout, pane, to, &[]).unwrap();
        assert_eq!(seen(root(&stepped)), after, "{before}: {pane} {to:?}");
    }
}

#[test]
fn at_the_edge_nothing_changes() {
    use Side::{Down, Left, Right, Up};
    for (before, pane, to) in
        [("1", "1", Down), ("1|2", "2", Right), ("1|2", "1", Left), ("(1|2)/3", "3", Down), ("3/(1|2)", "3", Up)]
    {
        assert!(step(&layout(tree(before)), pane, to, &[]).is_none(), "{before}: {pane} {to:?}");
    }
    let gone = Intent::StepPane { pane: "w1:p9".into(), to: Left, unseen: Vec::new() };
    assert_eq!(layout(tree("1|2")).apply(&gone).unwrap_err(), Refused::NotFound("w1:p9".into()));
}

#[test]
fn past_a_pane_sizes_stay_and_else_the_pane_gets_an_even_share() {
    let pair = |ratio: f64| json!({"split": "right", "ratio": ratio, "first": tree("1"), "second": tree("2")});
    let near = |tree: &Tree, want: &[(&str, (f32, f32))]| {
        let sizes = sizes(tree);
        for (pane, (width, height)) in want {
            let (w, h) = sizes[*pane];
            assert!((w - width).abs() < 1e-4 && (h - height).abs() < 1e-4, "{pane}: {sizes:?}");
        }
    };
    let past = step(&layout(pair(0.7)), "2", Side::Left, &[]).unwrap();
    near(root(&past), &[("1", (0.7, 1.0)), ("2", (0.3, 1.0))]);
    assert_eq!(json!(root(&past))["first"], tree("2"), "what a client wrote on a pane goes along");
    let below = step(&layout(pair(0.7)), "2", Side::Down, &[]).unwrap();
    near(root(&below), &[("1", (1.0, 0.5)), ("2", (1.0, 0.5))]);
    // Half the width, and two above each other in the other half: the two beside it stay as wide as each other.
    let wide = json!({"split": "right", "ratio": 0.4, "first": tree("1"), "second": {
        "split": "right", "ratio": 0.5, "first": tree("2"), "second": tree("3/4")}});
    let out = step(&layout(wide), "4", Side::Right, &[]).unwrap();
    near(root(&out), &[("1", (0.3, 1.0)), ("2", (0.225, 1.0)), ("3", (0.225, 1.0)), ("4", (0.25, 1.0))]);
}

/// This tree with `app` on its outermost split.
fn with(mut tree: Value, gap: u64) -> Value {
    tree["app"] = json!({"gap": gap});
    tree
}

#[test]
fn a_row_that_is_still_there_keeps_what_a_client_wrote_on_it() {
    let row = |first, second, gap| with(json!({"split": "right", "ratio": 0.5, "first": first, "second": second}), gap);
    let after = |before: Value, pane, to| json!(root(&step(&layout(before), pane, to, &[]).unwrap()));
    let gaps = |tree: &Value| (tree["app"]["gap"].as_u64(), tree["second"]["app"]["gap"].as_u64());
    let before = row(tree("1"), with(tree("2/3"), 2), 1);
    assert_eq!(gaps(&after(before.clone(), "3", Side::Up)), (Some(1), Some(2)), "past the other one in the column");
    assert_eq!(gaps(&after(before.clone(), "2", Side::Left)), (Some(1), None), "the column is gone");
    let below = after(before, "3", Side::Down);
    assert_eq!(
        (gaps(&below), &below["first"]["app"]),
        ((None, None), &json!({"gap": 1})),
        "a new column around the row"
    );
    let into = after(row(tree("1"), row(tree("2"), with(tree("3/4"), 2), 9), 1), "2", Side::Right);
    assert_eq!(gaps(&into), (Some(1), Some(2)), "both are smaller or larger now");
    // Also when its outermost split has a pane that this client does not show.
    for unseen in ["1", "2"] {
        let past = step(&layout(row(tree("1"), tree("2|3"), 8)), "3", Side::Left, &[unseen]).unwrap();
        assert_eq!(gaps(&json!(root(&past))).0, Some(8), "without {unseen}");
    }
    let away = step(&layout(row(tree("1"), tree("2|3"), 8)), "1", Side::Down, &["2"]).unwrap();
    assert_eq!((seen(root(&away)), gaps(&json!(root(&away))["first"])), ("((2|3)/1)".into(), (Some(8), None)));
    // Two rows are one for this person when a pane between them is not shown. They stay two.
    let inner = json!({"split": "down", "ratio": 0.5, "first": with(tree("2|3"), 3), "second": tree("4")});
    let top = row(tree("1"), inner, 8);
    let both = json!({"split": "down", "ratio": 0.5, "first": top, "second": tree("5|6")});
    let past = json!(root(&step(&layout(both), "6", Side::Left, &["1", "4"]).unwrap()));
    assert_eq!((&past["first"], &past["second"]["first"]), (&top, &tree("6")), "only the row below changes");
    let pair = after(row(tree("1"), tree("2|3"), 1), "3", Side::Down);
    assert_eq!(gaps(&pair), (Some(1), None), "with its neighbour in a new column");
}

#[test]
fn a_split_that_does_not_change_keeps_what_is_on_it() {
    let inner = json!({"split": "down", "ratio": 0.123, "first": tree("1"), "second": tree("2"), "app": {"gap": 4}});
    let before = json!({"split": "right", "ratio": 0.5, "first": inner, "second": tree("3|4")});
    let after = step(&layout(before), "4", Side::Left, &[]).unwrap();
    assert_eq!(seen(root(&after)), "((1/2)|4|3)");
    assert_eq!(json!(root(&after))["first"], inner);

    // Only the column changes, not the rows around it.
    let around = |last: Value| {
        let row = json!({"split": "right", "ratio": 0.5, "first": tree("2"), "second": last, "app": {"gap": 5}});
        json!({"split": "right", "ratio": 0.3, "first": tree("1"), "second": row, "app": {"gap": 6}})
    };
    let after = step(&layout(around(tree("3/4"))), "4", Side::Up, &[]).unwrap();
    assert_eq!(json!(root(&after)), around(tree("4/3")));
}

#[test]
fn a_long_row_of_narrow_panes_stays_readable() {
    let row = (2..=60).rev().fold(
        tree("1"),
        |rest, pane| json!({"split": "right", "ratio": 0.999, "first": tree(&pane.to_string()), "second": rest}),
    );
    let mut now = layout(row);
    for _ in 0..59 {
        now = step(&now, "2", Side::Right, &[]).unwrap();
    }
    assert!(step(&now, "2", Side::Right, &[]).is_none(), "it went past all of them");
}

#[test]
fn a_pane_that_a_client_does_not_show_counts_as_if_it_was_not_there() {
    // Seen are 1 and 3, side by side.
    let before = layout(tree("1|2|3"));
    let past = step(&before, "3", Side::Left, &["2"]).unwrap();
    assert_eq!(seen(root(&past)), "(3|1|2)", "past both, and it stays beside what it was beside");
    assert!(step(&layout(tree("1|2")), "1", Side::Right, &["2"]).is_none(), "nothing is there for this person");
    let below = step(&before, "3", Side::Down, &["2"]).unwrap();
    assert_eq!(seen(&root(&below).clone().retain(&mut |id| id != "w1:p2").unwrap()), "(1/3)");
}

#[test]
fn steps_reach_every_arrangement() {
    for (start, count) in [("1|2", 4), ("1|2|3", 36), ("1|2|3|4", 528)] {
        let start = layout(tree(start));
        let panes: Vec<String> = root(&start).panes().iter().map(|id| id.replace("w1:p", "")).collect();
        // The number of all arrangements: with this many, each was reached.
        let mut reached = BTreeSet::from([seen(root(&start))]);
        let mut leads_to: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut left = vec![start.clone()];
        while let Some(layout) = left.pop() {
            for (pane, side) in panes.iter().flat_map(|pane| SIDES.map(|side| (pane, side))) {
                let Some(next) = step(&layout, pane, side, &[]) else { continue };
                let (from, to) = (seen(root(&layout)), seen(root(&next)));
                assert_ne!(from, to, "{pane} {side:?}");
                leads_to.entry(to.clone()).or_default().push(from);
                if reached.insert(to) {
                    left.push(next);
                }
            }
        }
        assert_eq!(reached.len(), count);
        // And from each one a way leads back.
        let mut back = BTreeSet::from([seen(root(&start))]);
        let mut left = vec![seen(root(&start))];
        while let Some(to) = left.pop() {
            left.extend(leads_to[&to].iter().filter(|from| back.insert((*from).clone())).cloned());
        }
        assert_eq!(back.len(), count);
    }
}

/// Every split of it, each as it is with and without what clients wrote on splits, and whether it is
/// the outermost one of its row or column. `of`: what this tree is a part of.
fn splits(tree: &Value, of: &Value, all: &mut Vec<(Value, (Value, bool))>) -> Value {
    if tree["pane"].is_string() {
        return tree.clone();
    }
    let (first, second) = (splits(&tree["first"], &tree["split"], all), splits(&tree["second"], &tree["split"], all));
    let bare = json!({"split": tree["split"], "ratio": tree["ratio"], "first": first, "second": second});
    all.push((tree.clone(), (bare.clone(), tree["split"] != *of)));
    bare
}

fn all_splits(tree: &Tree) -> Vec<(Value, (Value, bool))> {
    let mut all = Vec::new();
    splits(&json!(tree), &Value::Null, &mut all);
    all
}

/// Another mark on each split.
fn marked(tree: &mut Value, next: &mut u64) {
    if tree["pane"].is_null() {
        *next += 1;
        tree["app"] = json!({"gap": next});
        marked(&mut tree["first"], next);
        marked(&mut tree["second"], next);
    }
}

#[test]
fn with_panes_that_are_not_shown_a_step_looks_the_same_as_without_them() {
    let mut number = 88_172_645_463_325_252_u64;
    let mut below = |limit: usize| {
        number ^= number << 13;
        number ^= number >> 7;
        number ^= number << 17;
        (number % limit as u64) as usize
    };
    for start in ["1|2|3|4|5", "1|2|3", "1|(2/(3|4))|5", "1"] {
        let mut now = layout(tree(start));
        let all: Vec<String> = root(&now).panes().iter().map(|id| id.replace("w1:p", "")).collect();
        for _ in 0..400 {
            let (pane, side) = (all[below(all.len())].as_str(), SIDES[below(4)]);
            let unseen: Vec<&str> = all.iter().map(String::as_str).filter(|id| *id != pane && below(3) == 0).collect();
            let shown = |tree: &Tree| tree.clone().retain(&mut |id| !unseen.contains(&&id["w1:p".len()..])).unwrap();
            let alone = step(&layout(json!(shown(root(&now)))), pane, side, &[]);
            let with = step(&now, pane, side, &unseen);
            let texts = (with.as_ref().map(|one| seen(&shown(root(one)))), alone.map(|one| seen(root(&one))));
            assert_eq!(texts.0, texts.1, "{} {pane} {side:?} without {unseen:?}", seen(root(&now)));
            let Some(with) = with else { continue };
            // What is as it was has all that clients wrote on it.
            let after = all_splits(root(&with));
            for (full, bare) in all_splits(root(&now)) {
                let same = after.iter().find(|(_, one)| *one == bare);
                assert!(same.is_none_or(|(one, _)| *one == full), "{full} {pane} {side:?} without {unseen:?}");
            }
            let mut tree = json!(root(&with));
            marked(&mut tree, &mut 0);
            now = layout(tree);
        }
    }
}
