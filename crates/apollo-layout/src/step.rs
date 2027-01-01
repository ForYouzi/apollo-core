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
type Places = Vec<(f32, Tree)>;

enum Step {
    Done(Tree),
    /// The pane goes beside what is left here.
    Beside(Tree, Tree),
    /// It was the last on that side: it goes beside the group around this one.
    Edge(Tree, Tree),
}

fn add_places(tree: Tree, of: Split, share: f32, all: &mut Places) {
    match tree {
        Tree::Split { split, ratio, first, second, .. } if split == of => {
            let ratio = ratio.clamp(*RATIO.start(), *RATIO.end());
            add_places(*first, of, share * ratio, all);
            add_places(*second, of, share * (1.0 - ratio), all);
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
    let of_two = |(rest, second): (f32, Tree), (share, first): (f32, Tree)| {
        let ratio = (share / (share + rest)).clamp(*RATIO.start(), *RATIO.end());
        let ratio = (ratio * 1e6).round() / 1e6;
        let (first, second) = (Box::new(first), Box::new(second));
        (share + rest, Tree::Split { split: of, ratio, first, second, extra: Extra::new() })
    };
    all.into_iter().rev().fold(last, of_two).1
}

/// Gives the pane an even share of them, at this place.
fn insert(all: &mut Places, at: usize, pane: Tree) {
    let even = all.iter().map(|(share, _)| share).sum::<f32>() / all.len() as f32;
    all.insert(at, (even, pane));
}

/// The pane in the row or column `of`, which this tree can be already: its first or last place.
fn beside(of: Split, tree: Tree, pane: Tree, first: bool) -> Tree {
    let mut all = places(tree, of);
    let at = if first { 0 } else { all.len() };
    insert(&mut all, at, pane);
    group(of, all)
}

/// A step of the pane `id`, which is in the group `of`. `whole`: that is all of the tab.
fn step(tree: Tree, of: Split, id: &str, axis: Split, back: bool, whole: bool) -> Step {
    let mut all = places(tree, of);
    let at = all.iter().position(|(_, place)| place.panes().contains(&id)).expect("the pane is in it");
    let (share, place) = all.remove(at);
    if let Tree::Split { split, .. } = place {
        return match step(place, split, id, axis, back, false) {
            Step::Done(new) => {
                all.insert(at, (share, new));
                Step::Done(group(of, all))
            }
            Step::Beside(rest, pane) => {
                all.insert(at, (share, rest));
                insert(&mut all, if back { at } else { at + 1 }, pane);
                Step::Done(group(of, all))
            }
            Step::Edge(rest, pane) => {
                all.insert(at, (share, rest));
                Step::Beside(group(of, all), pane)
            }
        };
    }
    if of != axis {
        if !whole || all.len() == 1 {
            return Step::Beside(group(of, all), place);
        }
        // The one before it, or after the first one.
        let (share, near) = all.remove(at.saturating_sub(1));
        all.insert(at.saturating_sub(1), (share, beside(axis, near, place, back)));
        return Step::Done(group(of, all));
    }
    // Without the pane, what was after it is at its place.
    let Some(near) = (if back { at.checked_sub(1) } else { Some(at) }).filter(|near| *near < all.len()) else {
        return Step::Edge(group(of, all), place);
    };
    match all.remove(near) {
        (wide, there @ Tree::Split { split, .. }) => all.insert(near, (wide, beside(split, there, place, true))),
        pane => {
            all.insert(near, pane);
            all.insert(if back { near } else { near + 1 }, (share, place));
        }
    }
    Step::Done(group(of, all))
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
        let seen = self.clone().retain(&mut |one| !is_unseen(one))?;
        let Self::Split { split, .. } = seen else { return None };
        let mut new = match step(seen, split, id, axis, back, true) {
            Step::Done(new) => new,
            Step::Beside(rest, pane) => beside(axis, rest, pane, back),
            Step::Edge(..) => return None,
        };
        for one in self.panes().into_iter().filter(|one| is_unseen(one)) {
            self.put_back(one, id, &mut new);
        }
        Some(new)
    }

    /// Puts a pane of this tree into `new`: beside the smallest part that has all that it was beside.
    /// Where only the moved pane was, or some that are not back yet, the next larger part counts.
    /// Whether it is in `new` now; `None` when this tree doesn't have it.
    fn put_back(&self, one: &str, moved: &str, new: &mut Self) -> Option<bool> {
        let (split, ratio, first, second, extra) = match self {
            Self::Pane { pane, .. } => return (pane == one).then_some(false),
            Self::Split { split, ratio, first, second, extra } => (*split, *ratio, first, second, extra),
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
        *spot = Self::Split { split, ratio, first, second, extra: extra.clone() };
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
