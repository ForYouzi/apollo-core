//! One step of a pane to the left, right, up or down.
//!
//! Splits of one direction inside each other are one row or one column with several places, as a
//! person sees it. The pane goes past the pane beside it, into the group beside it, or out of its
//! row or column. In a row that fills the tab and has three places or more it first goes together
//! with its neighbour: without that no steps would lead to two rows of two.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::layout::{Extra, RATIO, Split, Tree};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Left,
    Right,
    Up,
    Down,
}

/// The places of a row or column, each with its share of it.
type Places = Vec<(f64, Tree)>;

enum Step {
    Done,
    /// The pane goes beside what is left here.
    Beside(Tree),
    /// It was the last on that side: it goes beside the group around this one.
    Edge(Tree),
}

fn take(tree: &mut Tree) -> Tree {
    std::mem::replace(tree, Tree::leaf(String::new()))
}

fn add_places(tree: Tree, of: Split, share: f64, all: &mut Places) {
    match tree {
        Tree::Split { split, ratio, first, second, .. } if split == of => {
            let ratio = f64::from(ratio.clamp(*RATIO.start(), *RATIO.end()));
            // Never nothing, however many narrow ones are inside each other.
            add_places(*first, of, (share * ratio).max(f64::MIN_POSITIVE), all);
            add_places(*second, of, (share * (1.0 - ratio)).max(f64::MIN_POSITIVE), all);
        }
        tree => all.push((share, tree)),
    }
}

fn places(tree: Tree, of: Split) -> Places {
    let mut all = Places::new();
    add_places(tree, of, 1.0, &mut all);
    all
}

/// A row or column of these, whatever their shares add up to.
fn group(of: Split, parts: Places) -> Tree {
    let mut all = Places::new();
    for (share, tree) in parts {
        add_places(tree, of, share, &mut all);
    }
    let last = all.pop().expect("a group has a place left");
    let of_two = |(rest, second): (f64, Tree), (share, first): (f64, Tree)| {
        let ratio = ((share / (share + rest) * 1e6).round() / 1e6) as f32;
        let (ratio, first) = (ratio.clamp(*RATIO.start(), *RATIO.end()), Box::new(first));
        (share + rest, Tree::Split { split: of, ratio, first, second: Box::new(second), extra: Extra::new() })
    };
    all.into_iter().rev().fold(last, of_two).1
}

/// Gives the pane an even share of them, at this place.
fn insert(all: &mut Places, at: usize, pane: Tree) {
    let even = all.iter().map(|(share, _)| share).sum::<f64>() / all.len() as f64;
    all.insert(at, (even, pane));
}

/// The pane in the row or column `of`, which this tree can be already: its first or last place.
fn beside(of: Split, tree: Tree, pane: Tree, first: bool) -> Tree {
    let mut all = places(tree, of);
    let at = if first { 0 } else { all.len() };
    insert(&mut all, at, pane);
    group(of, all)
}

/// The place in the row or column `of` that has the pane, and how many are before it.
fn place_of<'a>(tree: &'a mut Tree, of: Split, id: &str) -> (&'a mut Tree, usize) {
    let in_first = match tree {
        Tree::Split { split, first, .. } if *split == of => Some(first.panes().contains(&id)),
        _ => None,
    };
    match (tree, in_first) {
        (Tree::Split { first, .. }, Some(true)) => place_of(first, of, id),
        (Tree::Split { first, second, .. }, Some(false)) => {
            let before = places((**first).clone(), of).len();
            let (place, at) = place_of(second, of, id);
            (place, before + at)
        }
        (tree, _) => (tree, 0),
    }
}

/// A step of the pane `id`, which is in this group. Groups that don't change stay as they are. `whole`: this is all of the tab.
fn step(tree: &mut Tree, of: Split, id: &str, axis: Split, back: bool, whole: bool) -> Step {
    let (place, at) = place_of(tree, of, id);
    if let Tree::Split { split, .. } = *place {
        return match step(place, split, id, axis, back, false) {
            Step::Done => Step::Done,
            // The group around it has this place still, with what is left.
            Step::Edge(pane) => Step::Beside(pane),
            Step::Beside(pane) => {
                // What is left can be a row itself, and is part of this one then.
                let left = places(place.clone(), of).len();
                let mut all = places(take(tree), of);
                insert(&mut all, if back { at } else { at + left }, pane);
                *tree = group(of, all);
                Step::Done
            }
        };
    }
    let mut all = places(take(tree), of);
    let (share, pane) = all.remove(at);
    if of != axis {
        if !whole || all.len() == 1 {
            *tree = group(of, all);
            return Step::Beside(pane);
        }
        // The one before it, or after the first one.
        let near = &mut all[at.saturating_sub(1)].1;
        *near = beside(axis, take(near), pane, back);
        *tree = group(of, all);
        return Step::Done;
    }
    // Without the pane, what was after it is at its place.
    let Some(near) = (if back { at.checked_sub(1) } else { Some(at) }).filter(|near| *near < all.len()) else {
        *tree = group(of, all);
        return Step::Edge(pane);
    };
    match all[near].1 {
        Tree::Split { split, .. } => all[near].1 = beside(split, take(&mut all[near].1), pane, true),
        Tree::Pane { .. } => all.insert(if back { near } else { near + 1 }, (share, pane)),
    }
    *tree = group(of, all);
    Step::Done
}

/// What clients wrote on a split, and the panes on its two sides.
struct Wrote<'a> {
    of: Split,
    /// It is the outermost one of its row or column.
    outer: bool,
    sides: [HashSet<&'a str>; 2],
    extra: &'a Extra,
}

impl Tree {
    /// The tree after this step, or `None` at the edge. What is in `unseen` counts as if it was not
    /// there, and stays beside what it was beside.
    pub(crate) fn stepped(&self, id: &str, to: Side, unseen: &HashSet<&str>) -> Option<Self> {
        let (axis, back) = match to {
            Side::Left => (Split::Right, true),
            Side::Right => (Split::Right, false),
            Side::Up => (Split::Down, true),
            Side::Down => (Split::Down, false),
        };
        let is_unseen = |one: &str| one != id && unseen.contains(one);
        let mut new = self.clone().retain(&mut |one| !is_unseen(one))?;
        let Self::Split { split, .. } = new else { return None };
        match step(&mut new, split, id, axis, back, true) {
            Step::Done => {}
            Step::Beside(pane) => new = beside(axis, new, pane, back),
            Step::Edge(_) => return None,
        }
        for one in self.panes().into_iter().filter(|one| is_unseen(one)) {
            self.put_back(one, id, &mut new);
        }
        let mut old = Vec::new();
        self.add_splits(None, &mut old);
        new.keep_wrote(None, &old, id, &is_unseen);
        Some(new)
    }

    /// All splits, each row or column before those in it. `of`: what this tree is a part of.
    fn add_splits<'a>(&'a self, of: Option<Split>, all: &mut Vec<Wrote<'a>>) {
        if let Self::Split { split, first, second, extra, .. } = self {
            let panes = |tree: &'a Self| tree.panes().into_iter().collect();
            all.push(Wrote { of: *split, outer: of != Some(*split), sides: [panes(first), panes(second)], extra });
            first.add_splits(Some(*split), all);
            second.add_splits(Some(*split), all);
        }
    }

    /// Gives each split what is on the one with the same panes on its sides. But the outermost one stands
    /// for its row or column: it gets what is on that with the same panes, not counting the one that
    /// moved, or at least with the same ones that are seen.
    fn keep_wrote(&mut self, of: Option<Split>, old: &[Wrote], moved: &str, is_unseen: &impl Fn(&str) -> bool) {
        let Self::Split { split, first, second, extra, .. } = self else { return };
        let sides = [&first, &second].map(|side| side.panes().into_iter().collect::<HashSet<_>>());
        let same = || old.iter().filter(|one| one.of == *split);
        let outer = || same().filter(|one| one.outer && of != Some(*split));
        let alike = |one: &Wrote, counts: &dyn Fn(&str) -> bool| {
            let (now, was) = (&sides[0] | &sides[1], &one.sides[0] | &one.sides[1]);
            now.symmetric_difference(&was).all(|pane| *pane == moved || !counts(pane))
        };
        let found = outer()
            .find(|one| alike(one, &|_| true))
            .or_else(|| same().find(|one| one.sides == sides))
            .or_else(|| outer().find(|one| alike(one, &|pane| !is_unseen(pane))));
        *extra = found.map(|one| one.extra.clone()).unwrap_or_default();
        first.keep_wrote(Some(*split), old, moved, is_unseen);
        second.keep_wrote(Some(*split), old, moved, is_unseen);
    }

    /// Puts a pane of this tree into `new`: beside the smallest part that has all that it was beside.
    /// Where only the moved pane was, or some that are not back yet, the next larger part counts.
    /// Whether it is in `new` now; `None` when this tree doesn't have it.
    fn put_back(&self, one: &str, moved: &str, new: &mut Self) -> Option<bool> {
        let (split, ratio, first, second) = match self {
            Self::Pane { pane, .. } => return (pane == one).then_some(false),
            Self::Split { split, ratio, first, second, .. } => (*split, *ratio, first, second),
        };
        let (is_back, other, before) = match first.put_back(one, moved, new) {
            Some(is_back) => (is_back, second, true),
            None => (second.put_back(one, moved, new)?, first, false),
        };
        if is_back {
            return Some(true);
        }
        let there: HashSet<String> = new.panes().into_iter().map(str::to_owned).collect();
        let mut near = other.panes();
        near.retain(|pane| *pane != moved && there.contains(*pane));
        if near.is_empty() {
            return Some(false);
        }
        let leaf = self.clone().retain(&mut |pane| pane == one)?;
        let spot = new.smallest_with(&near);
        let old = Box::new(std::mem::replace(spot, Self::leaf(String::new())));
        let (first, second) = if before { (Box::new(leaf), old) } else { (old, Box::new(leaf)) };
        *spot = Self::Split { split, ratio, first, second, extra: Extra::new() };
        Some(true)
    }

    fn smallest_with(&mut self, panes: &[&str]) -> &mut Self {
        let has_all = |tree: &Self| panes.iter().all(|pane| tree.panes().contains(pane));
        let side = match self {
            Self::Split { first, second, .. } => (has_all(first), has_all(second)),
            Self::Pane { .. } => (false, false),
        };
        match (self, side) {
            (Self::Split { first, .. }, (true, _)) => first.smallest_with(panes),
            (Self::Split { second, .. }, (_, true)) => second.smallest_with(panes),
            (tree, _) => tree,
        }
    }
}
