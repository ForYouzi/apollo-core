//! Panes that show a program of another machine. So a tab can have programs of several machines.
//!
//! The program keeps its real pane, in the layout of its own machine: there it is started, named,
//! ended and repaired. That pane says where the program is seen: the field `shown`. A pane without
//! a program stands there, and only says of which machine it shows one: `app.shows`. Only `shown`
//! counts, so a program is always seen in one place, wherever a client dies.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::intent::{Intent, Made, Refused, What, not_found, part};
use crate::layout::{Extra, Layout, Pane, Space, Split, Tree};
use crate::parts::Source;
use crate::repair::is_old;

/// A pane, by its layout among the sources and its id.
type At = (usize, String);

/// Where the program of a real pane is seen. Void when that pane is gone or shows no program of this
/// machine, or when an older client moved the real one into another workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shown {
    /// The id of the core that has the layout with that pane.
    pub core: String,
    pub pane: String,
    /// The workspace of the real pane.
    pub space: String,
}

impl Shown {
    fn of(pane: &Pane) -> Option<Self> {
        Self::deserialize(pane.extra.get("shown")?).ok()
    }

    /// From now on the program of the real pane `real` is seen in `pane` of the layout of `core`. Write
    /// that one first: nobody sees it before. Then this. Then the one that showed it before goes, with
    /// [`Intent::Release`].
    pub fn intent(layout: &Layout, real: &str, core: &str, pane: &str) -> Result<Intent, Refused> {
        let real = layout.resolve(real);
        let found = layout.panes().find(|(_, _, id, pane)| *id == real && pane.terminal.is_some());
        let (space, ..) = found.ok_or_else(|| not_found(real))?;
        let shown = json!({"core": core, "pane": pane, "space": space.id});
        Ok(Intent::SetPane { pane: real.to_owned(), fields: Extra::from_iter([("shown".to_owned(), shown)]) })
    }

    /// The program is seen in its real pane again. Then the one that showed it goes.
    pub fn none(real: &str) -> Intent {
        Intent::SetPane { pane: real.to_owned(), fields: Extra::from_iter([("shown".to_owned(), Value::Null)]) }
    }

    /// After [`Intent::ShowTab`] with [`Intent::show_tab`] of the tab `from[tab.0]`, `tab.1`: its
    /// programs are seen in `shown`, which is that of [`Made`], of the layout `to`. Those for one
    /// layout go in one write.
    pub fn intents(
        from: &[Source],
        tab: (usize, &str),
        (to, shown): (usize, &BTreeMap<String, String>),
    ) -> Vec<(usize, Intent)> {
        let programs = programs(from, tab).into_iter();
        let intents = programs.filter_map(|(pane, (at, real))| {
            let new = shown.get(&pane)?;
            Some((at, Self::intent(from[at].layout, &real, from[to].core, new).ok()?))
        });
        intents.collect()
    }
}

impl Pane {
    /// A pane that shows a program of the machine with this core, for [`Intent::Show`]. The time is by
    /// the clock of the layout that it goes into.
    pub fn showing(core: &str, now_ms: u64) -> Self {
        Self { app: Some(json!({"shows": {"core": core, "since_ms": now_ms}})), ..Self::default() }
    }

    /// The id of the core that runs the program which this pane shows. Which one it is says
    /// [`shown_panes`]. When nobody names this pane, the program was moved away or is gone.
    pub fn shows(&self) -> Option<&str> {
        self.terminal.is_none().then_some(())?;
        self.app.as_ref()?.get("shows")?.get("core")?.as_str()
    }

    fn shows_since_ms(&self) -> u64 {
        let since_ms = || self.app.as_ref()?.get("shows")?.get("since_ms")?.as_u64();
        since_ms().unwrap_or(0)
    }
}

impl Intent {
    /// Shows all that a person sees in a tab of one machine in a tab of another one, with the same
    /// splits: each tab by its layout and id. Apply it to the layout `into.0`, then write
    /// [`Shown::intents`]. What only one client knows stays where it is.
    pub fn show_tab(
        from: &[Source],
        tab: (usize, &str),
        into: (usize, What),
        (split, ratio, before): (Split, f32, bool),
    ) -> Result<Self, Refused> {
        let spaces = from[tab.0].layout.workspaces.iter();
        let found = spaces.flat_map(|space| &space.tabs).find(|one| one.id == tab.1);
        let found = found.ok_or_else(|| not_found(tab.1))?;
        let programs = programs(from, tab).into_iter();
        let of: BTreeMap<_, _> = programs.map(|(pane, (at, _))| (pane, from[at].core.to_owned())).collect();
        let layout = found.layout.clone().retain(&mut |pane| of.contains_key(pane));
        let layout = layout.ok_or_else(|| Refused::Invalid("no program is seen there".into()))?;
        Ok(Self::ShowTab { layout, of, into: into.1, split, ratio, before, now_ms: from[into.0].now_ms })
    }
}

/// For each program that is not seen in its real pane: that pane, and the one where it is seen. All
/// other real panes are seen where they are. A tab with only real panes that are seen elsewhere isn't
/// there for a person.
pub fn shown_panes(from: &[Source]) -> Vec<(At, At)> {
    let mut taken = HashSet::new();
    let mut all = Vec::new();
    for (at, source) in from.iter().enumerate() {
        for (space, _, id, pane) in source.layout.panes() {
            // Of two that name the same pane, everybody takes the first.
            if let Some(seen) = seen_at(from, source.core, space, pane).filter(|seen| taken.insert(seen.clone())) {
                all.push(((at, id.to_owned()), seen));
            }
        }
    }
    all
}

fn seen_at(from: &[Source], core: &str, space: &Space, pane: &Pane) -> Option<At> {
    pane.terminal.as_ref()?;
    let shown = Shown::of(pane).filter(|shown| shown.space == space.id)?;
    let at = from.iter().position(|source| source.core == shown.core)?;
    let layout = from[at].layout;
    let id = layout.resolve(&shown.pane);
    let (_, _, id, there) = layout.panes().find(|(_, _, there, _)| *there == id)?;
    (there.shows() == Some(core)).then(|| (at, id.to_owned()))
}

/// The programs that are seen in this tab: the pane in it, and the real one.
fn programs(from: &[Source], (at, tab): (usize, &str)) -> Vec<(String, At)> {
    let shown = shown_panes(from);
    let panes = from[at].layout.panes().filter(|(_, one, ..)| one.id == tab);
    let programs = panes.filter_map(|(_, _, id, pane)| {
        let here = (at, id.to_owned());
        let real = match &pane.terminal {
            Some(_) => shown.iter().all(|(real, _)| *real != here).then(|| here.clone()),
            None => shown.iter().find(|(_, seen)| *seen == here).map(|(real, _)| real.clone()),
        };
        Some((here.1, real?))
    });
    programs.collect()
}

/// What an older client, or one that died, left behind: a `shown` that is void, and panes that show
/// nothing any more. Only from layouts that were just read, and for a minute nothing is taken for
/// left: a client can be between two writes.
pub fn tidy(from: &[Source]) -> Vec<(usize, Intent)> {
    let shown = shown_panes(from);
    let fresh: HashMap<&str, &Source> =
        from.iter().filter(|source| source.fresh).map(|source| (source.core, source)).collect();
    let mut left = Vec::new();
    for (at, source) in from.iter().enumerate().filter(|(_, source)| source.fresh) {
        for (_, _, id, pane) in source.layout.panes() {
            let here = (at, id.to_owned());
            if pane.terminal.is_some() {
                let void = |shown_at: &Shown| {
                    fresh.contains_key(shown_at.core.as_str()) && shown.iter().all(|(real, _)| *real != here)
                };
                if Shown::of(pane).as_ref().is_some_and(void) {
                    left.push((at, Shown::none(id)));
                }
            } else if let Some(there) = pane.shows().and_then(|core| fresh.get(core))
                && is_old(pane.shows_since_ms(), source.now_ms)
                && shown.iter().all(|(_, seen)| *seen != here)
                && !comes_back(there.layout, source, id)
            {
                left.push((at, Intent::Release { pane: id.to_owned() }));
            }
        }
    }
    left
}

/// Whether a program will be seen in this pane that is being started, or that core can still give back.
fn comes_back(layout: &Layout, at: &Source, id: &str) -> bool {
    let places = layout.ended.iter().filter_map(|entry| entry.place.as_ref());
    let ended = places.flat_map(|place| &place.workspace.tabs).flat_map(|tab| tab.panes.values());
    let starting = layout.pending.values().filter_map(|entry| entry.content.as_deref());
    let mut all = ended.chain(starting).filter_map(Shown::of);
    all.any(|shown| shown.core == at.core && at.layout.resolve(&shown.pane) == id)
}

impl Layout {
    pub(crate) fn show_tab(
        &mut self,
        mut tree: Tree,
        of: &BTreeMap<String, String>,
        into: &What,
        (split, ratio, before): (Split, f32, bool),
        now_ms: u64,
        made: &mut Made,
    ) -> Result<(), Refused> {
        let ratio = part(ratio)?;
        let (target, beside) = self.target(into)?;
        let order: Vec<String> = tree.panes().into_iter().map(str::to_owned).collect();
        if order.iter().collect::<HashSet<_>>().len() != order.len() || order.iter().any(|pane| !of.contains_key(pane))
        {
            return Err(Refused::Invalid("its tree has other panes".into()));
        }
        let space = self.space_of_tab(&target)?;
        let shown: BTreeMap<String, String> = order.iter().map(|pane| (pane.clone(), space.take_pane_id())).collect();
        tree.rename(&shown);
        let tab = self.tab_mut(&target)?;
        tab.layout.put_tree(beside.as_deref(), &mut Some(tree), split, ratio, before);
        tab.panes.extend(shown.iter().map(|(old, new)| (new.clone(), Pane::showing(&of[old], now_ms))));
        self.name_places(&shown[&order[0]], made);
        made.shown = shown;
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
