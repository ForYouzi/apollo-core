//! Panes that show a program of another machine. So a tab can have programs of several machines.
//!
//! The program keeps its real pane, in the layout of its own machine: there it is started, named,
//! ended and repaired. That pane says where the program is seen: the field `shown`. A pane without
//! a program stands there, and says of which machine it shows one: `app.shows`. Both name the same
//! `view`, an id that no other pane ever has. Only `shown` counts, so a program is always seen in one
//! place, wherever a client dies.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::intent::{Intent, Made, Refused, Spot, What, not_found, part};
use crate::layout::{Extra, Layout, Pane, Split, Tree};
use crate::parts::Source;
use crate::repair::is_old;

/// A pane, by its layout among the sources and its id.
type At = (usize, String);

/// Where the program of a real pane is seen. Void when no pane there has this view, or when an older
/// client moved the real one into another workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shown {
    /// The id of the core that has the layout with that pane.
    pub core: String,
    pub view: String,
    /// The workspace of the real pane. Without one it gets that of the place where it is put.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
    /// By the clock of the real pane's core.
    #[serde(default)]
    pub since_ms: u64,
    #[serde(flatten)]
    pub extra: Extra,
}

/// What a pane without a program shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shows {
    /// The id of the core that runs the program. Which one it is says [`shown_panes`]. When nobody
    /// names this view, the program was moved away or is gone.
    pub core: String,
    pub view: String,
    /// By the clock of the layout that it is in.
    #[serde(default)]
    pub since_ms: u64,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Shown {
    /// For a program that starts to be seen in this view at once: the field `shown` of the pane in
    /// [`Intent::Begin`]. Write the pane that shows it before, with [`Pane::showing`].
    pub fn new(core: &str, view: &str, now_ms: u64) -> Self {
        Self { core: core.into(), view: view.into(), space: None, since_ms: now_ms, extra: Extra::new() }
    }
}

/// The id of a view. `random` has to be another number every time.
pub fn view_id(random: u64) -> String {
    format!("{random:016x}")
}

impl Pane {
    /// A pane that shows a program of the machine with this core, for [`Intent::Show`].
    pub fn showing(core: &str, view: &str, now_ms: u64) -> Self {
        let shows = Shows { core: core.into(), view: view.into(), since_ms: now_ms, extra: Extra::new() };
        Self { app: Some(json!({"shows": shows})), ..Self::default() }
    }

    pub fn shows(&self) -> Option<Shows> {
        self.terminal.is_none().then_some(())?;
        Shows::deserialize(self.app.as_ref()?.get("shows")?).ok()
    }

    pub fn shown(&self) -> Option<Shown> {
        self.terminal.is_some().then_some(())?;
        self.said_shown()
    }

    fn said_shown(&self) -> Option<Shown> {
        Shown::deserialize(self.extra.get("shown")?).ok()
    }

    /// What it starts beside can be in another workspace by now.
    pub(crate) fn leave_space_of_shown(&mut self) {
        if let Some(shown) = self.extra.get_mut("shown").and_then(|shown| shown.as_object_mut()) {
            shown.remove("space");
        }
    }

    /// Whoever starts a program in a new workspace doesn't know its id yet.
    pub(crate) fn set_space_of_shown(&mut self, workspace: &str) {
        if let Some(shown) = self.said_shown().filter(|shown| shown.space.is_none()) {
            let shown = Shown { space: Some(workspace.to_owned()), ..shown };
            self.extra.insert("shown".into(), json!(shown));
        }
    }
}

/// Shows the program of this real pane in the layout `into.0`. All writes, in this order: the pane that
/// shows it, which nobody sees yet, then the switch, then the one where it was seen before goes.
pub fn show(
    from: &[Source],
    (at, real): (usize, &str),
    into: (usize, Spot),
    random: u64,
) -> Result<Vec<(usize, Intent)>, Refused> {
    let (source, there) = (fresh(from, at, real)?, fresh(from, into.0, real)?);
    let (real, terminal) = real_pane(source.layout, real)?;
    let view = view_id(random);
    let content = Box::new(Pane::showing(source.core, &view, there.now_ms));
    let shown = Shown::new(there.core, &view, source.now_ms);
    let mut writes = vec![(into.0, Intent::Show { content, to: into.1 }), (at, Intent::SeenIn { terminal, shown })];
    writes.extend(hide(from, &(at, real)));
    Ok(writes)
}

/// The program is seen in its real pane again, and the one that showed it goes.
pub fn unshow(from: &[Source], (at, real): (usize, &str)) -> Result<Vec<(usize, Intent)>, Refused> {
    let layout = fresh(from, at, real)?.layout;
    let (pane, _) = real_pane(layout, real)?;
    let shown = layout.panes().find(|(_, _, id, _)| *id == pane).and_then(|(.., pane)| pane.shown());
    let Some(shown) = shown else { return Ok(Vec::new()) };
    let home = (at, Intent::SeenHome { pane: pane.clone(), view: shown.view });
    Ok([home].into_iter().chain(hide(from, &(at, pane))).collect())
}

/// Shows all that a person sees in a tab of one machine in a tab of another one, with the same splits.
/// All writes, in the order of [`show`]; those next to each other for one layout can go in one write.
/// What only one client knows stays where it is.
pub fn show_tab(
    from: &[Source],
    (at, tab): (usize, &str),
    into: (usize, What),
    (split, ratio, before): (Split, f32, bool),
    random: u64,
) -> Result<Vec<(usize, Intent)>, Refused> {
    let (source, there) = (fresh(from, at, tab)?, fresh(from, into.0, tab)?);
    let mut tabs = source.layout.workspaces.iter().flat_map(|space| &space.tabs);
    let tab = tabs.find(|one| one.id == tab).ok_or_else(|| not_found(tab))?;
    let seen = shown_panes(from);
    let (mut of, mut switches, mut hides) = (BTreeMap::new(), Vec::new(), Vec::new());
    for id in tab.layout.panes() {
        let here = (at, id.to_owned());
        let real = match tab.panes.get(id).and_then(|pane| pane.terminal.as_ref()) {
            Some(_) => seen.iter().all(|(real, _)| *real != here).then(|| here.clone()),
            None => seen.iter().find(|(_, seen)| *seen == here).map(|(real, _)| real.clone()),
        };
        let Some((runs, real)) = real else { continue };
        let source = fresh(from, runs, &real)?;
        let view = format!("{}.{}", view_id(random), of.len() + 1);
        let core = source.core.to_owned();
        let shows = Shows { core, view: view.clone(), since_ms: there.now_ms, extra: Extra::new() };
        of.insert(id.to_owned(), shows);
        let shown = Shown::new(there.core, &view, source.now_ms);
        let (_, terminal) = real_pane(source.layout, &real)?;
        switches.push((runs, Intent::SeenIn { terminal, shown }));
        hides.extend(hide(from, &(runs, real)));
    }
    let layout = tab.layout.clone().retain(&mut |pane| of.contains_key(pane));
    let layout = layout.ok_or_else(|| Refused::Invalid("no program is seen there".into()))?;
    switches.sort_by_key(|(runs, _)| *runs);
    let show = (into.0, Intent::ShowTab { layout, of, into: into.1, split, ratio, before });
    Ok([show].into_iter().chain(switches).chain(hides).collect())
}

/// One that was just read, and can be written. `what` is not there otherwise.
fn fresh<'a>(from: &[Source<'a>], at: usize, what: &str) -> Result<Source<'a>, Refused> {
    from.get(at).filter(|source| source.fresh).copied().ok_or_else(|| not_found(what))
}

/// Its id now, and its program.
fn real_pane(layout: &Layout, id: &str) -> Result<(String, String), Refused> {
    let id = layout.resolve(id);
    let found = layout.panes().find(|(_, _, one, _)| *one == id);
    found.and_then(|(_, _, id, pane)| Some((id.to_owned(), pane.terminal.clone()?))).ok_or_else(|| not_found(id))
}

/// Takes away the pane where this program is seen now. If that machine is away, [`tidy`] does it later.
fn hide(from: &[Source], real: &At) -> Option<(usize, Intent)> {
    let (_, (at, pane)) = shown_panes(from).into_iter().find(|(one, _)| one == real)?;
    let layout = fresh(from, at, &pane).ok()?.layout;
    let (.., pane) = layout.panes().find(|(_, _, id, _)| *id == pane)?;
    Some((at, Intent::Hide { view: pane.shows()?.view }))
}

/// For each program that is not seen in its real pane: that pane, and the one where it is seen. All
/// other real panes are seen where they are. A tab with only real panes that are seen elsewhere isn't
/// there for a person.
pub fn shown_panes(from: &[Source]) -> Vec<(At, At)> {
    let mut views = BTreeMap::new();
    for (at, source) in from.iter().enumerate() {
        for (_, _, id, pane) in source.layout.panes() {
            if let Some(shows) = pane.shows() {
                views.entry((source.core.to_owned(), shows.core, shows.view)).or_insert((at, id.to_owned()));
            }
        }
    }
    let mut all = Vec::new();
    for (at, source) in from.iter().enumerate() {
        for (space, _, id, pane) in source.layout.panes() {
            let Some(shown) = pane.shown().filter(|shown| shown.space.as_ref() == Some(&space.id)) else { continue };
            // Of two that name the same one, everybody takes the first.
            if let Some(seen) = views.remove(&(shown.core, source.core.to_owned(), shown.view)) {
                all.push(((at, id.to_owned()), seen));
            }
        }
    }
    all
}

/// What an older client, or one that died, left behind: a `shown` that is void, and panes that show
/// nothing any more. It takes two looks at all layouts: each one in `now` was read after all those in
/// `first`. So what is written between two reads of one look is not taken for left. And only what is
/// older than a minute: a client can be between two writes. For `now`; each of these does nothing when
/// something else is there by then.
pub fn tidy(first: &[Source], now: &[Source]) -> Vec<(usize, Intent)> {
    let before: Vec<_> = left(first).into_iter().map(|(at, intent)| (first[at].core, intent)).collect();
    let is_same = |(at, intent): &(usize, Intent)| before.iter().any(|one| *one == (now[*at].core, intent.clone()));
    left(now).into_iter().filter(is_same).collect()
}

fn left(from: &[Source]) -> Vec<(usize, Intent)> {
    let seen = shown_panes(from);
    let known = |core: &str| from.iter().find(|source| source.core == core && source.fresh);
    let mut left = Vec::new();
    for (at, source) in from.iter().enumerate().filter(|(_, source)| source.fresh) {
        for (_, _, id, pane) in source.layout.panes() {
            let here = (at, id.to_owned());
            if let Some(shown) = pane.shown() {
                if is_old(shown.since_ms, source.now_ms)
                    && known(&shown.core).is_some()
                    && seen.iter().all(|(real, _)| *real != here)
                {
                    left.push((at, Intent::SeenHome { pane: here.1, view: shown.view }));
                }
            } else if let Some(shows) = pane.shows()
                && is_old(shows.since_ms, source.now_ms)
                && seen.iter().all(|(_, seen)| *seen != here)
                && known(&shows.core).is_some_and(|there| !comes_back(there.layout, &shows.view))
            {
                left.push((at, Intent::Hide { view: shows.view }));
            }
        }
    }
    left
}

/// Whether a program will be seen in this view that is being started, or that core can still give back.
fn comes_back(layout: &Layout, view: &str) -> bool {
    let places = layout.ended.iter().filter_map(|entry| entry.place.as_ref());
    let ended = places.flat_map(|place| &place.workspace.tabs).flat_map(|tab| tab.panes.values());
    let starting = layout.pending.values().filter_map(|entry| entry.content.as_deref());
    ended.chain(starting).filter_map(Pane::said_shown).any(|shown| shown.view == view)
}

impl Layout {
    pub(crate) fn show_tab(
        &mut self,
        mut tree: Tree,
        of: &BTreeMap<String, Shows>,
        into: &What,
        (split, ratio, before): (Split, f32, bool),
        made: &mut Made,
    ) -> Result<(), Refused> {
        let ratio = part(ratio)?;
        let there: Vec<_> = of.values().filter_map(|shows| self.pane_with(&shows.view)).collect();
        if let Some(pane) = there.first() {
            // The write is sent twice. Somebody can have taken away some of them in between.
            self.name_places(pane, made);
            return if there.len() == of.len() { Ok(()) } else { Err(Refused::Changed) };
        }
        let (target, beside) = self.target(into)?;
        let order: Vec<String> = tree.panes().into_iter().map(str::to_owned).collect();
        if order.iter().collect::<HashSet<_>>().len() != order.len() || order.iter().any(|pane| !of.contains_key(pane))
        {
            return Err(Refused::Invalid("its tree has other panes".into()));
        }
        let space = self.space_of_tab(&target)?;
        let ids: BTreeMap<String, String> = order.iter().map(|pane| (pane.clone(), space.take_pane_id())).collect();
        tree.rename(&ids);
        let tab = self.tab_mut(&target)?;
        tab.layout.put_tree(beside.as_deref(), &mut Some(tree), split, ratio, before);
        let panes = ids
            .iter()
            .map(|(old, new)| (new.clone(), Pane { app: Some(json!({"shows": of[old]})), ..Pane::default() }));
        tab.panes.extend(panes);
        self.name_places(&ids[&order[0]], made);
        Ok(())
    }

    /// The pane with this view. A view is made once, also when its write is sent twice.
    pub(crate) fn pane_with(&self, view: &str) -> Option<String> {
        let has = |pane: &Pane| pane.shows().is_some_and(|shows| shows.view == view);
        self.panes().find(|(.., pane)| has(pane)).map(|(_, _, id, _)| id.to_owned())
    }

    pub(crate) fn seen_in(&mut self, terminal: &str, shown: Shown) -> Result<(), Refused> {
        let found = self.panes().find(|(.., pane)| pane.has(terminal));
        let found = found.map(|(space, _, id, _)| (space.id.clone(), id.to_owned()));
        let (space, pane) = found.ok_or_else(|| not_found(terminal))?;
        if let Some(entry) = self.pane_mut(&pane) {
            entry.extra.insert("shown".into(), json!(Shown { space: Some(space), ..shown }));
        }
        Ok(())
    }

    pub(crate) fn seen_home(&mut self, pane: &str, view: &str) -> Result<(), Refused> {
        let pane = self.resolve(pane).to_owned();
        let entry = self.pane_mut(&pane).filter(|entry| entry.said_shown().is_some_and(|shown| shown.view == view));
        entry.ok_or_else(|| not_found(view))?.extra.remove("shown");
        Ok(())
    }

    pub(crate) fn hide(&mut self, view: &str) -> Result<(), Refused> {
        let pane = self.pane_with(view).ok_or_else(|| not_found(view))?;
        self.remove_pane(&pane);
        self.drop_moved_to(&HashSet::from([pane]));
        Ok(())
    }
}

impl Tree {
    fn rename(&mut self, names: &BTreeMap<String, String>) {
        match self {
            Self::Pane { pane, .. } => pane.clone_from(&names[pane.as_str()]),
            Self::Split { first, second, .. } => {
                first.rename(names);
                second.rename(names);
            }
        }
    }
}
