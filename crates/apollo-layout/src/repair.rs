//! Bring the layout and the living terminals together again.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::ids::{split_pane_id, workspace_id};
use crate::intent::Made;
use crate::layout::{Closing, Detached, Ended, Extra, Layout, Pane, Space, Tab, Tree, Writer};
use crate::parts::{Group, is_group_id};

/// The label with the id of the pane that a terminal belongs to. Its program has it from its
/// start. A terminal without it, and that no layout names, is somebody else's.
pub const PANE_LABEL: &str = "apollo.pane";
/// The label with the entry of `pending` that a terminal was started for.
pub const OP_LABEL: &str = "apollo.op";
/// An agent that runs on without its pane.
pub const DETACHED_LABEL: &str = "apollo.detached";
/// Somebody is taking its pane away, and the program runs on without one: the time since when, in
/// milliseconds by the clock of the core that has the document. See [`leaving_labels`].
pub const SENT_BACK_LABEL: &str = "apollo.sent-back";
/// Which client started it, `app` or `tui`.
pub const BY_LABEL: &str = "apollo.by";
/// Core works out from these what an agent, its tab and its workspace are called. They only say what
/// is in the layout, never an automatic name: so everybody writes the same.
pub const TAB_ID_LABEL: &str = "apollo.tab-id";
pub const PANE_NUMBER_LABEL: &str = "apollo.pane-number";
/// The place in the workspace, `2.1`: the tab, then the pane in it, both in the order of the screen.
pub const ORDER_LABEL: &str = "apollo.order";
/// The names that a person gave. Without one there is no label.
pub const GIVEN_PANE_LABEL: &str = "apollo.given-pane";
pub const GIVEN_TAB_LABEL: &str = "apollo.given-tab";
pub const GIVEN_SPACE_LABEL: &str = "apollo.given-space";
const FOR_NAMES: [&str; 6] =
    [TAB_ID_LABEL, PANE_NUMBER_LABEL, ORDER_LABEL, GIVEN_PANE_LABEL, GIVEN_TAB_LABEL, GIVEN_SPACE_LABEL];
/// The mark of its workspace, when that has parts on other machines. A client also gives it to a
/// helper without a pane, so that it stays with the workspace of its starter.
pub const GROUP_LABEL: &str = "apollo.group";
/// Whoever starts a program can ask for a workspace and a tab with these.
pub const FOR_SPACE_LABEL: &str = "apollo.space";
pub const FOR_TAB_LABEL: &str = "apollo.tab";
/// Terminals of one window or program of the TUI or the app, or of the hooks of plugins. They never
/// get a pane.
pub const PRIVATE_LABELS: [&str; 4] = ["tui.popup", "tui.helper", "apollo.popup", "apollo.hooks"];

/// How long core keeps a terminal whose program ended with an error, and with it its place here.
/// When the computer shuts down such a program can end long before core, which gives it back at its
/// next start.
pub const ENDED_MS: u64 = 60_000;

/// An operation that is younger may still be going on in another process.
pub const LIMIT_MS: u64 = 60_000;

/// A terminal that core has and that isn't finished. One that waits for
/// `terminal.recover` counts too.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LiveTerminal {
    pub id: String,
    pub created_ms: u64,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
}

impl LiveTerminal {
    fn label(&self, name: &str) -> Option<&str> {
        self.labels.get(name).map(String::as_str)
    }
}

/// What core and this computer know now.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Seen {
    /// Every terminal that has not finished. One that was lost with its holder, or waits to be
    /// started again, counts too: only `exited` and `killed` are gone. Listed after the layout was
    /// read, otherwise one that started in between would look gone.
    pub live: Vec<LiveTerminal>,
    /// The clock of the core that has the document, as every time in it: the clocks of two
    /// computers can be minutes apart.
    pub now_ms: u64,
    /// The writers in the layout that surely run no more.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gone: Vec<Writer>,
}

impl Seen {
    fn is_over(&self, since_ms: u64, by: Option<&Writer>) -> bool {
        is_old(since_ms, self.now_ms) || by.is_some_and(|by| self.gone.contains(by))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Repaired {
    pub layout: Layout,
    /// Kill these. Each stays in `closing` until it is gone.
    pub kill: Vec<String>,
}

pub fn is_old(since_ms: u64, now_ms: u64) -> bool {
    // A time far ahead comes from a wrong clock: don't wait for it.
    now_ms.abs_diff(since_ms) >= LIMIT_MS
}

pub type Labels = BTreeMap<&'static str, Option<String>>;

/// The labels to change after a write: `None` removes one. A pane has its id,
/// and what core needs to name it: its tab, number and place, and the names that a person gave. An
/// agent without a pane has `apollo.detached`. A program that is in no layout any more, and does not end, loses all of them.
pub fn label_changes(before: &Layout, after: &Layout) -> Vec<(String, Labels)> {
    let mut before = labels(before);
    let mut changes = Vec::new();
    for (terminal, mut labels) in labels(after) {
        if let Some(before) = before.remove(&terminal) {
            labels.retain(|name, value| before.get(name) != Some(value));
        }
        if !labels.is_empty() {
            changes.push((terminal, labels));
        }
    }
    for (terminal, labels) in before {
        let ends = after.closing.contains_key(&terminal) || after.ended.iter().any(|entry| entry.terminal == terminal);
        if !ends {
            let none = labels.into_keys().map(|name| (name, None)).collect();
            changes.push((terminal, none));
        }
    }
    changes
}

/// The labels to give before a write that takes the pane of a program which runs on: another one could
/// find `apollo.pane` when this client dies right after the write, and give it a pane again. With
/// `apollo.sent-back` nobody does, even if somebody gave it its old labels meanwhile.
/// [`label_changes`] takes that away after the write. When the write is refused, the changes from
/// `after` to `before` give all of them back.
pub fn leaving_labels(before: &Layout, after: &Layout, now_ms: u64) -> Vec<(String, Labels)> {
    let placed = after.terminals();
    let mut changes = label_changes(before, after);
    changes.retain(|(terminal, _)| !placed.contains(terminal.as_str()));
    for (_, labels) in &mut changes {
        labels.insert(SENT_BACK_LABEL, Some(now_ms.to_string()));
    }
    changes
}

/// What is left of programs that were sent back when a client died with it. One without a place loses
/// all its labels here. One that still has its place was not sent back after all, once that is long
/// enough ago. For after a repair, with [`missing_labels`].
pub fn sent_back_labels(layout: &Layout, live: &[LiveTerminal], now_ms: u64) -> Vec<(String, Labels)> {
    let of_a_pane = [
        PANE_LABEL,
        DETACHED_LABEL,
        FOR_SPACE_LABEL,
        FOR_TAB_LABEL,
        TAB_ID_LABEL,
        PANE_NUMBER_LABEL,
        ORDER_LABEL,
        GIVEN_PANE_LABEL,
        GIVEN_TAB_LABEL,
        GIVEN_SPACE_LABEL,
        GROUP_LABEL,
        SENT_BACK_LABEL,
    ];
    let left = live.iter().filter_map(|terminal| {
        let since = terminal.label(SENT_BACK_LABEL)?;
        let names: &[&'static str] = if !is_named(layout, &terminal.id) {
            &of_a_pane
        } else if since.parse().is_ok_and(|since| !is_old(since, now_ms)) {
            return None;
        } else {
            &[SENT_BACK_LABEL]
        };
        let has = names.iter().filter(|name| terminal.label(name).is_some());
        Some((terminal.id.clone(), has.map(|name| (*name, None)).collect()))
    });
    left.collect()
}

/// The labels that living programs should have and don't: whoever wrote the layout may have died
/// before it gave them. And those for its name that a program without a pane should not have: a client
/// that doesn't know them took the pane away, or they came late. For after a repair.
pub fn missing_labels(layout: &Layout, live: &[LiveTerminal]) -> Vec<(String, Labels)> {
    let mut wanted = labels(layout);
    let missing = live.iter().filter_map(|terminal| {
        let Some(mut labels) = wanted.remove(&terminal.id) else {
            // With `apollo.pane` it can be on its way into the layout.
            let left = FOR_NAMES.iter().filter(|name| terminal.label(name).is_some()).map(|name| (*name, None));
            let left: Labels = left.collect();
            return (terminal.label(PANE_LABEL).is_none() && !left.is_empty()).then(|| (terminal.id.clone(), left));
        };
        // Whoever sends it back needs that label, see `sent_back_labels`.
        labels.remove(SENT_BACK_LABEL);
        labels.retain(|name, value| terminal.label(name).unwrap_or_default() != value.as_deref().unwrap_or_default());
        (!labels.is_empty()).then(|| (terminal.id.clone(), labels))
    });
    missing.collect()
}

/// The labels for the program of `op`, for the call that starts it.
pub fn start_labels(layout: &Layout, op: &str) -> BTreeMap<String, String> {
    let mut started = layout.clone();
    let Some(pane) = layout.pending.get(op).map(|entry| entry.pane.clone()) else {
        return BTreeMap::new();
    };
    let mut start = BTreeMap::from([(OP_LABEL.into(), op.into()), (PANE_LABEL.into(), pane)]);
    // As if it ran: so its name is the one that it will have.
    const COMING: &str = "?";
    if started.started(op, COMING, 0, &mut Made::default()).is_ok() {
        started.number_all();
        let named = labels(&started).remove(COMING).unwrap_or_default().into_iter();
        start.extend(named.filter_map(|(name, value)| Some((name.to_owned(), value?))));
    }
    start
}

fn labels(layout: &Layout) -> BTreeMap<String, Labels> {
    let given = |name: &Option<String>| name.clone().filter(|name| !name.trim().is_empty());
    let mut all = BTreeMap::new();
    for space in &layout.workspaces {
        let group = space.group().map(|group| group.id);
        for (tab_at, tab) in space.tabs.iter().enumerate() {
            for (pane_at, id) in tab.layout.panes().into_iter().enumerate() {
                let Some((pane, terminal)) = tab.panes.get(id).and_then(|pane| Some((pane, pane.terminal.clone()?)))
                else {
                    continue;
                };
                let labels = BTreeMap::from([
                    (PANE_LABEL, Some(id.to_owned())),
                    (DETACHED_LABEL, None),
                    (SENT_BACK_LABEL, None),
                    (FOR_SPACE_LABEL, None),
                    (FOR_TAB_LABEL, None),
                    (TAB_ID_LABEL, Some(tab.id.clone())),
                    (PANE_NUMBER_LABEL, Some(pane.number.to_string())),
                    (ORDER_LABEL, Some(format!("{}.{}", tab_at + 1, pane_at + 1))),
                    (GIVEN_PANE_LABEL, given(&pane.label)),
                    (GIVEN_TAB_LABEL, given(&tab.name).filter(|_| !tab.automatic)),
                    (GIVEN_SPACE_LABEL, given(&space.name)),
                    (GROUP_LABEL, group.clone()),
                ]);
                all.insert(terminal, labels);
            }
        }
    }
    for entry in &layout.detached {
        let mut labels = BTreeMap::from([
            (PANE_LABEL, entry.pane.clone()),
            (DETACHED_LABEL, Some("1".to_owned())),
            (SENT_BACK_LABEL, None),
            (TAB_ID_LABEL, None),
            (PANE_NUMBER_LABEL, None),
            (ORDER_LABEL, None),
            (GIVEN_PANE_LABEL, given(&entry.label)),
            (GIVEN_TAB_LABEL, None),
            (GIVEN_SPACE_LABEL, None),
        ]);
        // When its workspace is gone here it keeps the label: then it belongs to the other parts.
        if let Some(space) = entry.workspace.as_deref().and_then(|home| layout.space(home)) {
            labels.insert(GROUP_LABEL, space.group().map(|group| group.id));
        }
        all.insert(entry.terminal.clone(), labels);
    }
    all
}

pub fn repair(layout: &Layout, seen: &Seen) -> Repaired {
    let Seen { live, now_ms, .. } = seen;
    let now_ms = *now_ms;
    let mut layout = layout.clone();
    let alive: HashMap<&str, &LiveTerminal> = live.iter().map(|terminal| (terminal.id.as_str(), terminal)).collect();
    let by_op: HashMap<&str, &LiveTerminal> =
        live.iter().filter_map(|terminal| Some((terminal.label(OP_LABEL)?, terminal))).collect();

    // The last that ended comes back first, so each finds its tab as it was.
    for entry in std::mem::take(&mut layout.ended).into_iter().rev() {
        if !alive.contains_key(entry.terminal.as_str()) {
            layout.ended.insert(0, entry);
        } else if !is_named(&layout, &entry.terminal) {
            layout.put_back(entry);
        }
    }

    let mut kill = Vec::new();
    for (op, entry) in layout.pending.clone() {
        if !seen.is_over(entry.since_ms, entry.by.as_ref()) {
            continue;
        }
        let terminal = by_op.get(op.as_str());
        // Its writer died, but core can still be starting the program.
        if terminal.is_none() && !is_old(entry.since_ms, now_ms) {
            continue;
        }
        let Some(terminal) = terminal else {
            layout.pending.remove(&op);
            continue;
        };
        if is_named(&layout, &terminal.id) {
            layout.pending.remove(&op);
            continue;
        }
        let home = split_pane_id(&entry.pane).map(|(home, _)| home);
        if home.is_some_and(|home| layout.space(home).is_none()) && !terminal.cwd.is_empty() {
            // Its workspace is gone, and is made again in this folder.
            if let Some(entry) = layout.pending.get_mut(&op) {
                let content = entry.content.get_or_insert_with(|| Pane::new(String::new()).into());
                content.cwd.get_or_insert_with(|| terminal.cwd.clone());
            }
        }
        match layout.started(&op, &terminal.id, now_ms, &mut Made::default()) {
            Ok(ended) => kill.extend(ended),
            Err(_) => adopt(&mut layout, terminal, &entry.pane, now_ms),
        }
    }

    let starting: HashSet<String> =
        layout.pending.values().map(|entry| layout.resolve(&entry.pane).to_owned()).collect();
    let gone: Vec<(String, String)> = layout
        .panes()
        .filter_map(|(_, _, id, pane)| {
            let terminal = pane.terminal.as_deref()?;
            (!alive.contains_key(terminal) && !starting.contains(id)).then(|| (id.to_owned(), terminal.to_owned()))
        })
        .collect();
    for (pane, terminal) in &gone {
        let before = layout.clone();
        layout.remove_pane(pane);
        layout.note_ended(&before, terminal, now_ms);
    }
    let before = layout.clone();
    let (kept, ended): (Vec<_>, Vec<_>) =
        std::mem::take(&mut layout.detached).into_iter().partition(|entry| alive.contains_key(entry.terminal.as_str()));
    layout.detached = kept;
    for entry in &ended {
        layout.note_ended(&before, &entry.terminal, now_ms);
    }
    let gone = gone.into_iter().map(|(pane, _)| pane).chain(ended.into_iter().filter_map(|entry| entry.pane)).collect();
    layout.drop_moved_to(&gone);

    let named: HashSet<String> = layout.terminals().into_iter().map(str::to_owned).collect();
    layout.closing.retain(|terminal, entry| {
        if !seen.is_over(entry.since_ms, entry.by.as_ref()) {
            return true;
        }
        // Whatever happened, a program that has a pane is not ended.
        if named.contains(terminal) {
            return false;
        }
        // Only what belongs to a layout is ended, whatever this one says.
        let ours = alive.get(terminal.as_str()).is_some_and(|terminal| terminal.label(PANE_LABEL).is_some());
        if ours {
            kill.push(terminal.clone());
        }
        ours
    });

    // Core was asked: these don't come back, so it can forget them.
    let over = |entry: &Ended| now_ms.abs_diff(entry.since_ms) >= ENDED_MS;
    for entry in layout.ended.iter().filter(|entry| over(entry)) {
        kill.push(entry.terminal.clone());
        let closing = Closing { since_ms: now_ms, by: None, extra: Extra::new() };
        layout.closing.insert(entry.terminal.clone(), closing);
    }
    layout.ended.retain(|entry| !over(entry));

    // Started for a workspace by an agent or a script. It gets its pane at once.
    let mut asked: Vec<&LiveTerminal> = live
        .iter()
        .filter(|terminal| {
            terminal.label(PANE_LABEL).is_none()
                && terminal.label(FOR_SPACE_LABEL).is_some()
                && may_have_a_pane(terminal)
                && !is_named(&layout, &terminal.id)
        })
        .collect();
    asked.sort_by(|a, b| (a.created_ms, &a.id).cmp(&(b.created_ms, &b.id)));
    for terminal in asked {
        let space = terminal.label(FOR_SPACE_LABEL).unwrap_or_default();
        let mut content = Pane::new(terminal.id.clone());
        content.cwd = (!terminal.cwd.is_empty()).then(|| terminal.cwd.clone());
        let to = layout.place_for(space, terminal.label(FOR_TAB_LABEL), content.cwd.clone());
        // This place is there, so it is never refused.
        let _ = layout.adopt(&terminal.id, content, to, &mut Made::default());
    }

    let mut lost: Vec<&LiveTerminal> = live
        .iter()
        .filter(|terminal| {
            is_old(terminal.created_ms, now_ms)
                && may_have_a_pane(terminal)
                && !is_named(&layout, &terminal.id)
                && !terminal.label(OP_LABEL).is_some_and(|op| layout.pending.contains_key(op))
                && terminal.label(PANE_LABEL).is_some_and(|pane| !starting.contains(layout.resolve(pane)))
        })
        .collect();
    lost.sort_by(|a, b| (a.created_ms, &a.id).cmp(&(b.created_ms, &b.id)));
    layout.number_all();
    for terminal in lost {
        if let Some(pane) = terminal.label(PANE_LABEL) {
            adopt(&mut layout, terminal, pane, now_ms);
        }
    }
    give_marks_back(&mut layout, &alive);
    Repaired { layout, kill }
}

/// A workspace loses its mark when a client that doesn't know marks finishes the start that makes it,
/// or when it has to be made again. Then all its programs have the label still. One that a person
/// moved out of a part can have it too, but it has another id now.
/// What a person said last is in the layout, and counts before any label.
fn give_marks_back(layout: &mut Layout, alive: &HashMap<&str, &LiveTerminal>) {
    let moved: HashSet<&String> = layout.moved.values().collect();
    for space in layout.workspaces.iter_mut().filter(|space| space.group.is_null()) {
        let panes = space.tabs.iter().flat_map(|tab| &tab.panes);
        let mut programs = panes.filter_map(|(id, pane)| Some((id, alive.get(pane.terminal.as_deref()?)?)));
        let Some((_, first)) = programs.clone().next() else { continue };
        let id = match layout.regrouped.get(&space.id) {
            Some(said) => said.as_str(),
            None => first.label(GROUP_LABEL).filter(|id| {
                programs.all(|(pane, program)| program.label(GROUP_LABEL) == Some(*id) && !moved.contains(pane))
            }),
        };
        let Some(id) = id.filter(|id| is_group_id(id)) else { continue };
        let name = first.label(GIVEN_SPACE_LABEL).map(str::to_owned);
        space.name = space.name.take().or(name);
        // Any other part has a newer name.
        space.mark(Group::new(id.to_owned(), None, 0));
    }
}

/// Whether there is nothing to repair.
pub fn fits(layout: &Layout, seen: &Seen) -> bool {
    let repaired = repair(layout, seen);
    repaired.layout == *layout && repaired.kill.is_empty()
}

fn may_have_a_pane(terminal: &LiveTerminal) -> bool {
    let is_kept_out = |label: &&str| terminal.label(label).is_some();
    !PRIVATE_LABELS.iter().chain([&SENT_BACK_LABEL]).any(is_kept_out)
}

fn is_named(layout: &Layout, terminal: &str) -> bool {
    layout.terminals().contains(terminal) || layout.closing.contains_key(terminal)
}

/// Give a terminal that nothing names a pane in its workspace. It keeps its
/// id, which its program knows as `APOLLO_PANE_ID`, unless a pane has it.
fn adopt(layout: &mut Layout, terminal: &LiveTerminal, pane: &str, now_ms: u64) {
    let home = split_pane_id(pane).map(|(workspace, _)| workspace.to_owned());
    let cwd = (!terminal.cwd.is_empty()).then(|| terminal.cwd.clone());
    if terminal.label(DETACHED_LABEL).is_some() {
        layout.reserve(pane);
        layout.detached.push(Detached {
            terminal: terminal.id.clone(),
            pane: home.is_some().then(|| pane.to_owned()),
            workspace: home,
            tab_name: None,
            since_ms: now_ms,
            app: None,
            label: None,
            right_click: Pane::default().right_click,
            plugin: None,
            cwd,
            argv: None,
            resume: None,
            extra: Extra::new(),
        });
        return;
    }
    let home = home.unwrap_or_else(|| workspace_id(layout.next_ws));
    let taken = layout.is_taken(pane) || split_pane_id(pane).is_none();
    if layout.space(&home).is_none() {
        let folder = cwd.clone().unwrap_or_else(|| "/".into());
        layout.workspaces.push(Space::new(home.clone(), folder));
        // It knows nothing of the ids that it gave before.
        layout.raise_counters();
    }
    let Some(space) = layout.space_mut(&home) else {
        return;
    };
    let id = if taken { space.take_pane_id() } else { pane.to_owned() };
    let tab = space.take_tab_id();
    let mut entry = Pane::new(terminal.id.clone());
    entry.cwd = cwd.filter(|cwd| *cwd != space.cwd);
    space.tabs.push(Tab {
        id: tab,
        name: None,
        automatic: false,
        asked_for: None,
        root: id.clone(),
        layout: Tree::leaf(id.clone()),
        panes: BTreeMap::from([(id.clone(), entry)]),
        extra: Extra::new(),
    });
    space.number_panes();
    layout.reserve(&id);
}
