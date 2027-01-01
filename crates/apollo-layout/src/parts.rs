//! One workspace with parts on several machines. Each machine has its own part, in its own document,
//! so each program is started, ended and repaired where it runs. A mark says which ones are one.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ids::split_pane_id;
use crate::intent::{Intent, Refused, not_found};
use crate::layout::{ENDED_MAX, Extra, Layout, Space};

/// The mark. Workspaces with the same id are parts of one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    /// `g-` and 16 hex digits.
    pub id: String,
    /// The name that all parts agreed on. A part with another one was renamed by a client that
    /// doesn't know marks.
    #[serde(default)]
    pub name: Option<String>,
    /// When it was given, in milliseconds. Only to see which one is newer: the clocks of two
    /// computers can differ, so a new one is always later than all that are known.
    #[serde(default)]
    pub named_ms: u64,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Group {
    pub(crate) fn new(id: String, name: Option<String>, named_ms: u64) -> Self {
        Self { id, name, named_ms, extra: Extra::new() }
    }

    /// The newest name wins, and of two at the same time everybody takes the same one.
    fn is_newer_than(&self, other: &Self) -> bool {
        self.order(other).is_gt()
    }

    fn order(&self, other: &Self) -> Ordering {
        (self.named_ms, &self.name).cmp(&(other.named_ms, &other.name))
    }
}

pub(crate) fn is_group_id(id: &str) -> bool {
    let is_digit = |sign: char| sign.is_ascii_digit() || ('a'..='f').contains(&sign);
    id.strip_prefix("g-").is_some_and(|number| number.len() == 16 && number.chars().all(is_digit))
}

/// No clock says this. A later one counts as no time at all, so that there is always a newer one.
const LAST_MS: u64 = 1 << 53;

fn a_name(name: Option<&String>) -> Option<String> {
    name.filter(|name| !name.trim().is_empty()).cloned()
}

impl Space {
    /// The mark. One of a form that this version doesn't know stays in the document and is none.
    pub fn group(&self) -> Option<Group> {
        let group = Group::deserialize(&self.group).ok().filter(|group| is_group_id(&group.id))?;
        let named_ms = if group.named_ms < LAST_MS { group.named_ms } else { 0 };
        Some(Group { name: a_name(group.name.as_ref()), named_ms, ..group })
    }

    /// With the name in it, which is that of the workspace then.
    pub(crate) fn set_group(&mut self, mut group: Group) {
        if let Some(old) = self.group().filter(|old| old.id == group.id) {
            group.extra = old.extra.into_iter().chain(group.extra).collect();
        }
        group.name = a_name(group.name.as_ref());
        self.name.clone_from(&group.name);
        self.group = serde_json::to_value(group).unwrap_or_default();
    }

    /// Gives it this mark if it has none. The name that it has goes into the mark, and that of the
    /// mark counts only when it has none.
    pub(crate) fn mark(&mut self, group: Group) -> Option<Group> {
        if self.group.is_null() && is_group_id(&group.id) {
            let name = a_name(self.name.as_ref()).or_else(|| a_name(group.name.as_ref()));
            self.set_group(Group { name, ..group });
        }
        self.group()
    }

    /// Another mark, or a newer name for the one that it has. `None` takes it away.
    pub(crate) fn change_group(&mut self, group: Option<Group>) -> Result<(), Refused> {
        let now = self.group();
        if now.is_none() && !self.group.is_null() {
            return Err(Refused::Invalid("its mark is of a later version".into()));
        }
        match group {
            Some(new) if now.as_ref().is_some_and(|now| now.id == new.id && now.is_newer_than(&new)) => {}
            Some(new) if !is_group_id(&new.id) => return Err(Refused::Invalid(format!("{} is no mark", new.id))),
            Some(new) => self.set_group(new),
            None => self.group = Value::Null,
        }
        Ok(())
    }
}

impl Layout {
    /// Changes the mark of this workspace, and notes which one it has since.
    pub(crate) fn regroup<T>(
        &mut self,
        workspace: &str,
        change: impl FnOnce(&mut Space) -> Result<T, Refused>,
    ) -> Result<T, Refused> {
        let space = self.space_mut(workspace).ok_or_else(|| not_found(workspace))?;
        let before = space.group.clone();
        let done = change(space)?;
        let (after, name) = (space.group.clone(), space.name.clone());
        if before != after {
            // Where a program was that ended, so that whoever puts it back makes the workspace of now.
            let places = self.ended.iter_mut().filter_map(|entry| entry.place.as_mut());
            for place in places.filter(|place| place.workspace.id == workspace) {
                (place.workspace.name, place.workspace.group) = (name.clone(), after.clone());
            }
            self.regrouped.insert(workspace.to_owned(), after);
            let over = self.regrouped.len() > ENDED_MAX;
            let old = self.regrouped.keys().find(|id| over && !self.can_come_back(id)).cloned();
            self.regrouped.retain(|id, _| Some(id) != old.as_ref());
        }
        Ok(done)
    }

    fn can_come_back(&self, workspace: &str) -> bool {
        let starting = self.pending.values().filter_map(|entry| split_pane_id(&entry.pane));
        let detached = self.detached.iter().filter_map(|entry| entry.workspace.as_deref());
        self.remembers_workspace(workspace) || starting.map(|(home, _)| home).chain(detached).any(|id| id == workspace)
    }

    /// A start from before, a place in `ended` or an older client can have made a workspace again with
    /// the mark that it had then. What was said last counts.
    pub(crate) fn settle_marks(&mut self) {
        for space in &mut self.workspaces {
            let Some(said) = self.regrouped.get(&space.id) else { continue };
            // One of a later version is not ours to change.
            let is_known = |group: &Value| group.is_null() || Group::deserialize(group).is_ok();
            if *said == space.group || !is_known(said) || !is_known(&space.group) {
                continue;
            }
            // A name that isn't the one of its mark was given by a client that doesn't know marks.
            let (name, old) = (a_name(space.name.as_ref()), space.group().and_then(|group| group.name));
            space.group = said.clone();
            if let Some(group) = space.group()
                && name == name.clone().and(old)
            {
                space.name = group.name;
            }
        }
    }
}

/// The layout of one machine. A client gives them in this order: its own computer, then the machines
/// as `machine.list` has them. So each client on the same core has the same order of tabs.
#[derive(Debug, Clone, Copy)]
pub struct Source<'a> {
    /// The id of its core.
    pub core: &'a str,
    pub layout: &'a Layout,
    /// It was read just now, and can be written. Else it is what was seen last of a machine that is away.
    pub fresh: bool,
    /// The clock of its core, as every time in the layout.
    pub now_ms: u64,
}

/// A workspace as a person sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct Joined<'a> {
    pub group: Option<String>,
    /// `None`: nobody gave one. Then core has one for the first part.
    pub name: Option<String>,
    /// Which of the layouts, and the workspace in it. Its tabs are those of the first part, then those
    /// of the next. One without a mark has one part.
    pub parts: Vec<(usize, &'a Space)>,
}

/// All workspaces, each where its first part is.
pub fn joined<'a>(from: &[Source<'a>]) -> Vec<Joined<'a>> {
    let mut all: Vec<Joined> = Vec::new();
    for (at, source) in from.iter().enumerate() {
        for space in &source.layout.workspaces {
            let group = space.group().map(|group| group.id);
            match all.iter_mut().find(|one| group.is_some() && one.group == group) {
                Some(one) => one.parts.push((at, space)),
                None => all.push(Joined { group, name: a_name(space.name.as_ref()), parts: vec![(at, space)] }),
            }
        }
    }
    for one in &mut all {
        if let Some((named, _)) = named(from, one) {
            one.name = named.name;
        }
    }
    all
}

/// The name that counts for these parts, as the mark that all of them should have. One that a client
/// without marks gave has no time. It counts when it was just read, and when no newer one was given
/// since: then it is the newest, still has to get a time, and this says so.
fn named(from: &[Source], one: &Joined) -> Option<(Group, bool)> {
    let marks = || one.parts.iter().filter_map(|(at, space)| Some((from[*at].fresh, *space, space.group()?)));
    let newest = marks().map(|(.., group)| group).max_by(Group::order)?;
    let by_old = marks()
        .filter(|(fresh, space, group)| {
            *fresh && group.named_ms == newest.named_ms && a_name(space.name.as_ref()) != group.name
        })
        .map(|(_, space, _)| a_name(space.name.as_ref()))
        .max();
    match by_old {
        Some(name) => Some((Group::new(newest.id, name, newest.named_ms), true)),
        None => Some((newest, false)),
    }
}

fn newest_ms(one: &Joined) -> u64 {
    one.parts.iter().filter_map(|(_, space)| space.group()).map(|group| group.named_ms).max().unwrap_or(0)
}

fn write(at: usize, space: &Space, group: Group) -> (usize, Intent) {
    (at, Intent::Group { workspace: space.id.clone(), group: Some(group) })
}

/// What is still to write so that all parts that can be reached have the same name. For after each
/// read, and after a write that was refused: an old answer can be wrong by then.
pub fn late_names(from: &[Source], now_ms: u64) -> Vec<(usize, Intent)> {
    let mut writes = Vec::new();
    for one in joined(from) {
        let Some((named, is_new)) = named(from, &one) else { continue };
        let named_ms = if is_new { now_ms.max(named.named_ms + 1) } else { named.named_ms };
        let want = Group::new(named.id, named.name, named_ms);
        for (at, space) in one.parts.into_iter().filter(|(at, _)| from[*at].fresh) {
            let has = space.group().map(|group| (group.name, group.named_ms));
            if has != Some((want.name.clone(), named_ms)) || a_name(space.name.as_ref()) != want.name {
                writes.push(write(at, space, want.clone()));
            }
        }
    }
    writes
}

/// A person gives a workspace with this mark a name, or takes it away.
pub fn rename(from: &[Source], group: &str, name: Option<&str>, now_ms: u64) -> Vec<(usize, Intent)> {
    let Some(one) = joined(from).into_iter().find(|one| one.group.as_deref() == Some(group)) else {
        return Vec::new();
    };
    let new = Group::new(group.to_owned(), name.map(str::to_owned), now_ms.max(newest_ms(&one) + 1));
    let parts = one.parts.into_iter().filter(|(at, _)| from[*at].fresh);
    parts.map(|(at, space)| write(at, space, new.clone())).collect()
}

/// A person makes two workspaces one, each given by its layout and its id. It has the name of the
/// first one, if the person gives none. Refused when both have a part on the same machine. `random`
/// has to be another number every time.
pub fn join(
    from: &[Source],
    one: (usize, &str),
    other: (usize, &str),
    name: Option<&str>,
    random: u64,
    now_ms: u64,
) -> Result<Vec<(usize, Intent)>, Refused> {
    let all = joined(from);
    let find = |(at, id): (usize, &str)| {
        let has = |one: &&Joined| one.parts.iter().any(|(part, space)| (*part, space.id.as_str()) == (at, id));
        all.iter().find(has).filter(|_| from[at].fresh).ok_or_else(|| not_found(id))
    };
    let (one, other) = (find(one)?, find(other)?);
    if std::ptr::eq(one, other) {
        return Err(Refused::Invalid("they are one already".into()));
    }
    if one.parts.iter().any(|(at, _)| other.parts.iter().any(|(there, _)| there == at)) {
        return Err(Refused::Invalid("both have a part on the same machine".into()));
    }
    let id = one.group.as_ref().or(other.group.as_ref()).cloned().unwrap_or_else(|| format!("g-{random:016x}"));
    let name = name.map(str::to_owned).or_else(|| one.name.clone());
    let new = Group::new(id, name, now_ms.max(newest_ms(one).max(newest_ms(other)) + 1));
    let parts = one.parts.iter().chain(&other.parts).filter(|(at, _)| from[*at].fresh);
    Ok(parts.map(|(at, space)| write(*at, space, new.clone())).collect())
}
