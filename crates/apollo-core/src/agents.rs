//! Which agent runs in each terminal, and how one is that says nothing itself, by what its screen shows.
//! What an agent is and how to read its screen is known by the crate `apollo-agents`. This is when to look,
//! and what comes out of it: `agent` in the record, and a status that is only a guess.

use crate::api::{ProcessInfo, ProcessesResult};
use crate::runtime::Core;
use apollo_agents::processes::{Owner, Processes, Sight};
use apollo_agents::resume::{CONVERSATION_LABEL, Conversation, PID_LABEL};
use apollo_agents::rules::{AgentDetection, DetectionInput, Rules, shows_first_prompt};
use apollo_agents::{Agent, AgentState, System};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::time::Instant;

/// Who says what the screen shows.
const SOURCE: &str = "apollo.core-screen";
const TICK: Duration = Duration::from_millis(300);
/// How often the config is asked whether to look at all.
const SETTINGS: Duration = Duration::from_secs(2);
/// The first screens of an agent say nothing about it.
const GRACE: Duration = Duration::from_secs(3);
/// So long an agent that worked has to look idle, when nothing on its screen says that it is.
const SETTLE: Duration = Duration::from_millis(300);
/// How often to look: at an agent, and at another program that may start one.
const AGAIN: Duration = Duration::from_secs(5);
const SOON: Duration = Duration::from_millis(500);
/// So long an agent has to look like none before it is gone, unless its hook told a conversation.
const MISSED: Duration = Duration::from_secs(30);

/// The agent in a terminal.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug, PartialEq)]
pub struct Found {
    /// Its label in `apollo-agents`: `claude`, `codex`.
    pub kind: String,
    pub pid: u32,
    pub started_ms: u64,
    /// Its process group. Windows has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<u32>,
    /// The id of its conversation, once its hook told it.
    pub conversation: Option<String>,
}

impl Found {
    fn new(agent: Agent, owner: Owner, conversation: Option<Conversation>) -> Self {
        let conversation = conversation.filter(|told| told.agent() == agent).map(|told| told.id().to_owned());
        let Owner { pid, started_ms, group } = owner;
        Self { kind: agent.label().into(), pid, started_ms, group, conversation }
    }

    /// Whether it is what has the terminal: `front` is a process group, or a process where there are none.
    pub fn is_in_front(&self, front: i32) -> bool {
        [Some(self.pid), self.group].contains(&u32::try_from(front).ok())
    }

    fn known(&self) -> Option<(Agent, Owner)> {
        let owner = Owner { pid: self.pid, started_ms: self.started_ms, group: self.group };
        Some((Agent::from_label(&self.kind)?, owner))
    }

    fn is_same(&self, other: &Found) -> bool {
        (&self.kind, self.pid, self.started_ms) == (&other.kind, other.pid, other.started_ms)
    }
}

/// Whether the hook of this agent ran in process `pid`: its own one, or another of it, as a launcher has.
fn is_of(list: &ProcessesResult, owner: Owner, pid: u32) -> bool {
    let of = |pid| list.processes.iter().find(|process| process.pid == pid);
    let above = |from, to| {
        std::iter::successors(Some(from), |pid| of(*pid).map(|process| process.parent)).take(32).any(|pid| pid == to)
    };
    let same_group = owner.group.is_some() && of(pid).is_some_and(|process| process.group == owner.group);
    same_group || (owner.group.is_none() && (above(pid, owner.pid) || above(owner.pid, pid)))
}

struct Here;

impl System for Here {
    fn told(&self, pid: u32) -> Option<Agent> {
        let env = crate::sweep::environ(pid as i32)?;
        let told = env.split(|byte| *byte == 0).find_map(|entry| entry.strip_prefix(b"APOLLO_AGENT="))?;
        Agent::parse(std::str::from_utf8(told).ok()?)
    }

    fn real_path(&self, path: &str) -> Option<String> {
        std::fs::canonicalize(path).ok()?.into_os_string().into_string().ok()
    }
}

/// What is known about one terminal between two looks.
struct Watch {
    front: Option<i32>,
    since: Instant,
    next: Instant,
    /// Since when nobody can tell what is in front, and how often it was looked at.
    unclear: Option<(Instant, u32)>,
    label: Option<String>,
    had_agent: bool,
    quiet_until: Option<Instant>,
    /// How far the output had come that was read last, and what it said.
    read: Option<u64>,
    /// How often in a row a copy said that it works, and it had printed more by then.
    stale: u32,
    state: AgentState,
    /// It worked, and looks idle since then.
    settling: Option<Instant>,
}

impl Watch {
    fn new(front: Option<i32>, now: Instant) -> Self {
        Self {
            front,
            since: now,
            next: now,
            unclear: None,
            label: None,
            had_agent: false,
            quiet_until: None,
            read: None,
            stale: 0,
            state: AgentState::Unknown,
            settling: None,
        }
    }

    fn starts_over(&mut self) {
        (self.read, self.stale, self.state, self.settling) = (None, 0, AgentState::Unknown, None);
    }

    /// When to look again, and what counts: one that looked like no agent for too long is gone.
    fn saw(&mut self, sight: Sight, known: Option<&Found>, now: Instant) -> Sight {
        let (since, looks) = self.unclear.unwrap_or((now, 0));
        self.unclear = matches!(sight, Sight::Unclear).then_some((since, looks + 1));
        let missed = known.is_some_and(|agent| agent.conversation.is_none()) && now - since >= MISSED;
        let sight = if self.unclear.is_some() && missed { Sight::Gone } else { sight };
        self.next = now
            + match sight {
                Sight::Unclear if known.is_some() => pause(looks).min(AGAIN),
                Sight::Unclear => pause(looks),
                Sight::Gone if now - self.since < Duration::from_millis(1500) => SOON,
                Sight::Gone if now - self.since < Duration::from_secs(8) => Duration::from_secs(2),
                _ => AGAIN,
            };
        sight
    }

    /// What to say after its screen was read. None: nothing new.
    fn shows(&mut self, seen: AgentDetection, now: Instant) -> Option<AgentState> {
        if seen.skip_state_update {
            self.settling = None;
            return None;
        }
        let only_quiet = self.state == AgentState::Working && seen.state == AgentState::Idle && !seen.visible_idle;
        if only_quiet && now - *self.settling.get_or_insert(now) < SETTLE {
            return None;
        }
        self.settling = None;
        self.state = seen.state;
        Some(seen.state)
    }
}

/// The pause after so many looks at what stays unclear: a launcher can take long, and tells no news.
fn pause(looks: u32) -> Duration {
    match looks.checked_sub(6) {
        None => SOON,
        Some(slow) => Duration::from_secs(1 << slow.min(5)).min(Duration::from_secs(30)),
    }
}

/// The rules for each agent: those of the person, else the ones that come with core.
struct Shelf {
    folder: PathBuf,
    /// The files of the person, and when each changed.
    files: Vec<(OsString, Option<SystemTime>)>,
    own: HashMap<&'static str, Option<Arc<Rules>>>,
    failed: HashSet<&'static str>,
}

impl Shelf {
    fn new(folder: PathBuf) -> Self {
        Self { folder, files: Vec::new(), own: HashMap::new(), failed: HashSet::new() }
    }

    /// Whether the files of the person are others than before.
    fn changed(&mut self) -> bool {
        let entries = std::fs::read_dir(&self.folder).into_iter().flatten().flatten();
        let mut files: Vec<_> =
            entries.map(|file| (file.file_name(), file.metadata().and_then(|file| file.modified()).ok())).collect();
        files.sort();
        let changed = files != self.files;
        if changed {
            (self.files, self.own, self.failed) = (files, HashMap::new(), HashSet::new());
        }
        changed
    }

    fn of(&mut self, agent: Agent) -> Option<Arc<Rules>> {
        let path = self.folder.join(format!("{}.toml", agent.label()));
        let own = self.own.entry(agent.label()).or_insert_with(|| {
            let text = std::fs::read_to_string(path).ok()?;
            let rules = Rules::read(agent, &text).ok().map(Arc::new);
            if rules.is_none() {
                crate::logs::error!("the rules in agents/{}.toml are not valid: core uses its own", agent.label());
            }
            rules
        });
        own.clone().or_else(|| Rules::built_in(agent))
    }

    /// What the screen of one agent says. A rule that fails costs that, and nothing else.
    fn read(&mut self, page: &Page) -> Option<AgentDetection> {
        let seen = safely(|| {
            let input = DetectionInput { screen: &page.screen, osc_title: &page.title, osc_progress: &page.progress };
            let mut seen = self.of(page.agent).map_or(AgentDetection::UNKNOWN, |rules| rules.detect(input));
            if page.first && seen.state == AgentState::Unknown && shows_first_prompt(page.agent, &page.screen) {
                seen.state = AgentState::Idle; // it waits for its first message
            }
            seen
        });
        if seen.is_none() && self.failed.insert(page.agent.label()) {
            crate::logs::error!("the rules for {} failed: its state is missing", page.agent.label());
        }
        seen
    }
}

fn safely<T>(read: impl FnOnce() -> T) -> Option<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(read)).ok()
}

/// A look at the processes that is due.
struct Look {
    id: u32,
    front: Option<i32>,
    known: Option<Found>,
    labels: BTreeMap<String, String>,
}

/// A copy of what an agent shows.
struct Page {
    id: u32,
    agent: Agent,
    pid: u32,
    output: u64,
    screen: String,
    title: String,
    /// How long after its start the title came. None: it is from before.
    title_age: Option<u64>,
    progress: String,
    /// It had no state yet.
    first: bool,
}

fn grace() -> Duration {
    let ms = std::env::var("APC_AGENT_GRACE_MS").ok().and_then(|ms| ms.parse().ok());
    ms.map_or(GRACE, Duration::from_millis)
}

impl Core {
    /// Whether it looks for agents at all: `agents` in the config.
    pub(crate) fn finds_agents(&self) -> bool {
        self.settings().agents != Some(false)
    }

    /// Keeps `agent` of every live terminal current, and the status of agents that say nothing.
    pub async fn watch_agents(self: Arc<Self>) {
        let (grace, folder) = (grace(), self.paths.config.with_file_name("agents"));
        let mut watches: HashMap<u32, Watch> = HashMap::new();
        let mut shelf = Shelf::new(folder.clone());
        let (mut on, mut asked) = (true, None::<Instant>);
        loop {
            if asked.is_none_or(|asked| asked.elapsed() >= SETTINGS) {
                (on, asked) = (self.finds_agents(), Some(Instant::now()));
                if shelf.changed() {
                    watches.values_mut().for_each(|watch| watch.read = None);
                }
            }
            if on {
                for look in self.looks_due(&mut watches, grace) {
                    self.look_for_agent(look, &mut watches, grace).await;
                }
                shelf = self.read_screens(&mut watches, shelf, &folder).await;
            } else {
                watches.clear();
                self.forget_agents();
            }
            let settling = watches.values().any(|watch| watch.settling.is_some());
            tokio::time::sleep(if settling { TICK / 3 } else { TICK }).await;
        }
    }

    async fn read_screens(&self, watches: &mut HashMap<u32, Watch>, mut shelf: Shelf, folder: &Path) -> Shelf {
        let pages = self.pages(watches);
        if pages.is_empty() {
            return shelf;
        }
        // Away from everything else, on copies.
        let read = tokio::task::spawn_blocking(move || {
            let early = crate::platform::starts_early_ms();
            let read = |mut page: Page| {
                if page.title_age.is_none_or(|age| age < early) {
                    page.title.clear(); // it is of another program
                }
                (shelf.read(&page), page)
            };
            let seen: Vec<_> = pages.into_iter().map(read).collect();
            (shelf, seen)
        });
        let Ok((shelf, seen)) = read.await else { return Shelf::new(folder.into()) };
        for (seen, page) in seen {
            let Some(watch) = watches.get_mut(&page.id) else { continue };
            let seen = seen.unwrap_or(AgentDetection::UNKNOWN);
            let mut st = self.lock();
            // It went on meanwhile: what isn't there any more must end no turn.
            // One that never stops printing is working, if that is what each copy says.
            let stale = st.output_seq.get(&page.id).copied().unwrap_or_default() != page.output;
            let works = seen.state == AgentState::Working;
            watch.stale = if stale && works { watch.stale + 1 } else { 0 };
            if stale && (!works || watch.stale < 3) {
                continue;
            }
            watch.read = Some(page.output);
            if let Some(state) = watch.shows(seen, Instant::now()) {
                self.say_what_it_shows(&mut st, &page, state);
            }
        }
        shelf
    }

    fn forget_agents(&self) {
        let mut st = self.lock();
        let guessed = |t: &crate::terminals::Terminal| t.status_by.as_deref() == Some(SOURCE);
        let of = |t: &&crate::terminals::Terminal| t.is_live() && (t.agent.is_some() || guessed(t));
        let known: Vec<u32> = st.reg.terminals.values().filter(of).map(|t| t.id()).collect();
        for id in known {
            self.agent_is(&mut st, id, None);
            let t = &st.reg.terminals[&id];
            if guessed(t) && !t.suspended {
                self.guess(&mut st, id, "clear", "");
            }
        }
    }

    /// Notes the agent of a terminal, and takes back what only its screen said. While the agent is
    /// suspended, that stays as what it said itself would: a memory, which keeps text from its shell.
    pub(crate) fn agent_is(&self, st: &mut crate::runtime::State, id: u32, agent: Option<Found>) {
        let Some(t) = st.reg.terminals.get_mut(&id).filter(|t| t.agent != agent) else { return };
        // One that is found again, as after `fg`, is still what was read last.
        let over = t.agent.as_ref().is_some_and(|old| !agent.as_ref().is_some_and(|new| old.is_same(new)));
        t.agent = agent;
        let guessed = t.status_by.as_deref() == Some(SOURCE) && !t.suspended;
        let told = serde_json::json!(t.agent);
        self.save(st);
        self.emit(st, "agent", id, told);
        if guessed && over {
            self.guess(st, id, "clear", "");
        }
    }

    fn guess(&self, st: &mut crate::runtime::State, id: u32, state: &'static str, app: &str) {
        let report = ghostty_vt::StatusReport {
            state,
            kind: None,
            progress: None,
            id: String::new(),
            app: app.into(),
            title: String::new(),
            message: String::new(),
        };
        let source = crate::status::Source { name: Some(SOURCE.into()), seq: None, weak: true };
        self.report_status(st, id, &[report], Some(&source));
    }

    fn looks_due(&self, watches: &mut HashMap<u32, Watch>, grace: Duration) -> Vec<Look> {
        let (now, st) = (Instant::now(), self.lock());
        let running = |id: &u32| st.reg.terminals.get(id).is_some_and(|t| t.is_live() && t.pid.is_some());
        watches.retain(|id, _| running(id));
        let mut due = Vec::new();
        for t in st.reg.terminals.values().filter(|t| running(&t.id())) {
            let watch = watches.entry(t.id()).or_insert_with(|| {
                // One that was known before a restart may have begun just before it.
                let age = t.agent.as_ref().map(|agent| crate::runtime::now_ms().saturating_sub(agent.started_ms));
                let left = age.and_then(|age| grace.checked_sub(Duration::from_millis(age)));
                Watch { quiet_until: left.map(|left| now + left), ..Watch::new(t.front, now) }
            });
            if watch.had_agent && t.agent.is_none() {
                watch.next = now;
            }
            watch.had_agent = t.agent.is_some();
            if watch.front != t.front {
                *watch = Watch { had_agent: watch.had_agent, ..Watch::new(t.front, now) };
            }
            let label = t.labels.get(CONVERSATION_LABEL);
            if watch.label.as_ref() != label {
                (watch.label, watch.next) = (label.cloned(), now);
            }
            // A shell at its prompt starts nothing without another program coming in front.
            if (t.front.is_some() || t.agent.is_some()) && watch.next <= now {
                due.push(Look { id: t.id(), front: t.front, known: t.agent.clone(), labels: t.labels.clone() });
            }
        }
        due
    }

    async fn look_for_agent(&self, look: Look, watches: &mut HashMap<u32, Watch>, grace: Duration) {
        let Look { id, front, known, labels } = look;
        let Some(watch) = watches.get_mut(&id) else { return };
        watch.next = Instant::now() + SOON;
        let Ok(list) = crate::api::processes_of(self, id).await else { return };
        // Something else can be in front since then.
        let is_front = |process: &ProcessInfo| Some(process.group.unwrap_or(process.pid) as i32) == front;
        if !list.processes.iter().any(|process| process.foreground && is_front(process)) {
            return;
        }
        let before = known.as_ref().and_then(Found::known);
        let seen = tokio::task::spawn_blocking(move || {
            let sight = Processes::read(&serde_json::json!(list));
            let told = Conversation::of_terminal(&labels, &sight);
            let told_by = labels.get(PID_LABEL).and_then(|pid| pid.parse().ok());
            let sight = sight.look_for(before, &Here);
            let of = |owner| told_by.is_some_and(|pid| is_of(&list, owner, pid));
            let conversation = told.filter(|_| matches!(sight, Sight::InFront(_, owner) if of(owner)));
            (sight, conversation)
        });
        let Ok((sight, conversation)) = seen.await else { return };
        let now = Instant::now();
        let agent = match watch.saw(sight, known.as_ref(), now) {
            Sight::InFront(agent, owner) => Some(Found::new(agent, owner, conversation)),
            Sight::Unclear => return,
            Sight::Behind | Sight::Gone => None,
        };
        let mut st = self.lock();
        // Something else came in front meanwhile, or another program was started here.
        let Some(t) = st.reg.terminals.get(&id).filter(|t| t.is_live() && t.front == front && t.agent == known) else {
            watch.next = now;
            return;
        };
        if let Some(new) = agent.as_ref().filter(|new| t.agent.as_ref().is_none_or(|old| !old.is_same(new))) {
            crate::logs::debug!("{} runs in {}", new.kind, crate::logs::terminals(&st.reg, &[id]));
            watch.starts_over();
            watch.quiet_until = Some(now + grace);
        }
        self.agent_is(&mut st, id, agent);
    }

    /// The screens that say something new, of agents whose state is not known or only guessed.
    fn pages(&self, watches: &mut HashMap<u32, Watch>) -> Vec<Page> {
        let (now, st) = (Instant::now(), self.lock());
        let mut pages = Vec::new();
        for (id, watch) in watches {
            let Some(t) = st.reg.terminals.get(id).filter(|t| t.is_live() && !t.suspended) else { continue };
            let Some((agent, owner)) = t.agent.as_ref().and_then(Found::known) else { continue };
            if !crate::status::is_guess(t) || crate::foreground::unsure(t) {
                watch.starts_over();
                continue;
            }
            if st.stitching.contains(id) {
                continue; // core scrolls through its history to read it: that isn't now
            }
            if watch.quiet_until.is_some_and(|until| now < until) {
                continue;
            }
            if t.status.as_ref().is_some_and(|status| status.state == "working") {
                watch.state = AgentState::Working; // somebody else's guess, or ours before a restart
            }
            let output = st.output_seq.get(id).copied().unwrap_or_default();
            let stands = t.status_by.as_deref() == Some(SOURCE) || watch.state == AgentState::Unknown;
            if watch.read == Some(output) && stands && watch.settling.is_none() {
                continue;
            }
            let Some(screen) = st.screens.get(id) else { continue };
            let (title, title_age) = (t.title.clone(), t.title_ms.checked_sub(owner.started_ms));
            let progress = t.progress.as_ref().map(|progress| progress.raw.clone()).unwrap_or_default();
            let rows: Vec<_> = screen.rows().iter().map(|row| row.text.trim_end().to_owned()).collect();
            let (screen, first) = (rows.join("\n").trim_end().to_owned(), watch.state == AgentState::Unknown);
            pages.push(Page { id: *id, agent, pid: owner.pid, output, screen, title, title_age, progress, first });
        }
        pages
    }

    fn say_what_it_shows(&self, st: &mut crate::runtime::State, page: &Page, state: AgentState) {
        let Page { id, pid, agent, .. } = *page;
        let Some(t) = st.reg.terminals.get(&id).filter(|t| t.is_live() && !t.suspended) else { return };
        if t.agent.as_ref().is_none_or(|now| now.pid != pid) || !crate::status::is_guess(t) {
            return;
        }
        let word = match state {
            AgentState::Working => "working",
            AgentState::Blocked => "blocked",
            AgentState::Idle => "idle",
            AgentState::Unknown => "clear",
        };
        let ours = t.status_by.as_deref() == Some(SOURCE);
        let stands = ours && t.status.as_ref().is_some_and(|status| status.state == word);
        if !stands && (ours || word != "clear") {
            self.guess(st, id, word, agent.label());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(conversation: Option<&str>) -> Found {
        Found { kind: "amp".into(), pid: 7, started_ms: 1, group: Some(7), conversation: conversation.map(Into::into) }
    }

    /// The seconds between the looks at what stays unclear, and what it is at the end.
    fn looks(known: Option<&Found>, seconds: u64) -> (Vec<f32>, Sight) {
        let start = Instant::now();
        let (mut watch, mut now, mut pauses) = (Watch::new(Some(7), start), start, Vec::new());
        loop {
            let sight = watch.saw(Sight::Unclear, known, now);
            if sight == Sight::Gone || watch.next > start + Duration::from_secs(seconds) {
                return (pauses, sight);
            }
            pauses.push((watch.next - now).as_secs_f32());
            now = watch.next;
        }
    }

    #[test]
    fn what_is_unclear_is_looked_at_again_soon_and_never_forgotten() {
        let (pauses, sight) = looks(None, 200);
        assert_eq!(pauses, [&[0.5; 6][..], &[1.0, 2.0, 4.0, 8.0, 16.0, 30.0, 30.0, 30.0, 30.0, 30.0]].concat());
        assert_eq!(sight, Sight::Unclear, "an agent that comes late is still found");
        let (pauses, sight) = looks(Some(&found(None)), 200);
        assert_eq!(sight, Sight::Gone);
        assert!((30.0..36.0).contains(&pauses.iter().sum::<f32>()), "{pauses:?}");
        assert_eq!(looks(Some(&found(Some("one"))), 200).1, Sight::Unclear, "it told a conversation");
    }

    #[test]
    fn a_hook_speaks_for_the_agent_that_it_belongs_to() {
        let process = |pid, parent, group| ProcessInfo { pid, parent, group, ..Default::default() };
        let owner = |pid, group| Owner { pid, started_ms: 1, group };
        // Two of the same kind below one shell: 20 with its child is suspended, 30 is in front.
        let unix = [(10, 1, 10), (20, 10, 20), (21, 20, 20), (30, 10, 30)];
        let list = unix.map(|(pid, parent, group)| process(pid, parent, Some(group))).into();
        let list = ProcessesResult { processes: list, complete: true };
        assert!(is_of(&list, owner(20, Some(20)), 21) && is_of(&list, owner(30, Some(30)), 30));
        assert!(!is_of(&list, owner(30, Some(30)), 21), "not what the first one's hook said");
        let list = [(10, 1), (20, 10), (21, 20), (30, 10)].map(|(pid, parent)| process(pid, parent, None)).into();
        let list = ProcessesResult { processes: list, complete: true };
        assert!(is_of(&list, owner(20, None), 21) && is_of(&list, owner(21, None), 20));
        assert!(!is_of(&list, owner(30, None), 21));
    }

    #[test]
    fn a_rule_that_fails_costs_one_reading() {
        assert_eq!([1, 0, 2].map(|n| safely(|| 2 / n)), [Some(2), None, Some(1)]);
    }

    #[test]
    fn one_that_worked_has_to_look_idle_for_a_while() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let seen = |state, visible_idle| AgentDetection { state, visible_idle, ..AgentDetection::UNKNOWN };
        let mut watch = Watch::new(None, start);
        assert_eq!(watch.shows(seen(AgentState::Working, false), at(0)), Some(AgentState::Working));
        assert_eq!(watch.shows(seen(AgentState::Idle, false), at(100)), None);
        assert_eq!(watch.shows(seen(AgentState::Working, false), at(200)), Some(AgentState::Working));
        assert_eq!(watch.shows(seen(AgentState::Idle, false), at(300)), None, "it counts from here again");
        assert_eq!(watch.shows(seen(AgentState::Idle, false), at(500)), None);
        assert_eq!(watch.shows(seen(AgentState::Idle, false), at(600)), Some(AgentState::Idle));
        watch.state = AgentState::Working;
        assert_eq!(watch.shows(seen(AgentState::Idle, true), at(700)), Some(AgentState::Idle), "its screen says so");
        let history = AgentDetection { skip_state_update: true, ..seen(AgentState::Working, false) };
        assert_eq!(watch.shows(history, at(800)), None);
    }
}
