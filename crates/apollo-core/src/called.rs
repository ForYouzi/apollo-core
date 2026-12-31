//! What an agent, its tab and its workspace are called. Everybody shows these names: `ls`, messages,
//! notes and every client. They come from what a person called something, from the title of the
//! session and from the folder; core knows no list of agents and reads no layout, only labels.

use crate::terminals::{Registry, Terminal};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

/// What to call a terminal, and where it is.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Names {
    /// The whole name: `Fix login` that a person gave, else `shop · <title>` or `shop · api #2`.
    pub agent: String,
    /// The same without the workspace, for where that is seen anyway.
    pub short: String,
    /// A person gave it.
    pub given: bool,
    /// Of a terminal in a pane: its tab and its workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// The checkout it is in, else its folder; `~` for the home folder.
    pub folder: String,
    /// The folder it is in now, in full.
    pub cwd: String,
}

/// A folder, and what to call it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Checkout {
    cwd: String,
    name: String,
}

/// Whose name `apollo.name` is: it was given to a program, not to the terminal.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Named {
    counts: Counts,
    /// What that program says it is, once it said so: a later one that says the same has the name again.
    app: Option<String>,
    /// Its process group and the start of its leader, once somebody looked.
    front: Option<Process>,
}

/// A process group and the start of its leader, if that can be told: an old number can come again.
type Process = (i32, Option<u64>);

fn same(a: Process, b: Process) -> bool {
    a.0 == b.0 && (a.1 == b.1 || a.1.is_none() || b.1.is_none())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
enum Counts {
    /// Given at a shell's prompt, or before anybody looked what runs: the next program is meant.
    #[default]
    Next,
    /// That program runs.
    Now,
    /// It is over, or another one is in front of it.
    No,
}

const NAME: &str = "apollo.name";
/// The most characters of one part of a name.
const LONGEST: usize = 60;

/// Whether it is this account's home folder, also by the path that a link in it leads to: that is the
/// one the system gives. Asked for once, as names are worked out under the lock of the state.
fn is_home(path: &Path) -> bool {
    static HOME: std::sync::OnceLock<Vec<std::path::PathBuf>> = std::sync::OnceLock::new();
    let both =
        || std::env::home_dir().into_iter().flat_map(|home| [home.canonicalize().ok(), Some(home)]).flatten().collect();
    HOME.get_or_init(both).iter().any(|home| home == path)
}

impl Checkout {
    /// Reads the disk: not under the lock of the state.
    pub(crate) fn of(cwd: &str) -> Self {
        let path = Path::new(cwd);
        // Who keeps a home folder in git doesn't work on it in every folder below.
        let above = path.ancestors().take_while(|dir| *dir == path || !is_home(dir));
        let top = path.is_absolute().then(|| above.into_iter().find(|dir| dir.join(".git").exists())).flatten();
        Self { cwd: cwd.into(), name: folder_name(top.unwrap_or(path)) }
    }

    pub(crate) fn is_of(&self, cwd: &str) -> bool {
        self.cwd == cwd
    }
}

fn folder_name(path: &Path) -> String {
    if is_home(path) {
        return "~".into();
    }
    let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
    plain(&name, LONGEST).unwrap_or_else(|| "?".into())
}

/// Whether a character says nothing by itself or changes how others are shown: invisible ones, and
/// those that turn the direction of a line.
fn unseen(c: char) -> bool {
    matches!(c, '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
        | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
        | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}'
        | '\u{e0000}'..='\u{e0fff}')
}

/// The text as one line that shows as it is, if anything of it shows.
pub(crate) fn plain(text: &str, longest: usize) -> Option<String> {
    let seen = text.chars().filter(|c| !c.is_control() && !unseen(*c));
    let text = seen.skip_while(|c| c.is_whitespace()).take(longest).collect::<String>().trim_end().to_owned();
    (crate::picker::cells(&text) > 0).then_some(text)
}

/// A title without the spinner of an agent in front of it (`✳ Fix it`, braille dots), nor one after a
/// short prefix (`π ⠹ task`): it would change ten times a second.
fn without_spinner(title: &str) -> &str {
    let braille = |c: char| matches!(c, '\u{2800}'..='\u{28ff}');
    let spins = |c: char| {
        braille(c)
            || matches!(
                c,
                '\u{b7}' | '\u{2722}' | '\u{2733}' | '\u{2736}' | '\u{273b}' | '\u{273d}' | '\u{25d0}'..='\u{25d3}'
            )
    };
    let rest = title.trim_start_matches(|c: char| spins(c) || c.is_whitespace());
    if rest.len() < title.len() {
        return rest;
    }
    let mut words = title.splitn(3, ' ');
    match (words.next(), words.next(), words.next()) {
        (Some(prefix), Some(frame), rest)
            if prefix.chars().count() <= 3 && !frame.is_empty() && frame.chars().all(braille) =>
        {
            rest.unwrap_or_default().trim_start()
        }
        _ => title,
    }
}

/// An emoji by itself, which can be the first word of a title. Status marks (`✓`, `●`) are none.
fn is_emoji(c: char) -> bool {
    matches!(c, '\u{1f000}'..='\u{1faff}' | '\u{231a}' | '\u{231b}' | '\u{23e9}'..='\u{23ec}' | '\u{23f0}'
        | '\u{2614}' | '\u{2615}' | '\u{267f}' | '\u{2693}' | '\u{26a1}' | '\u{26d4}' | '\u{2728}' | '\u{274c}'
        | '\u{274e}' | '\u{2753}'..='\u{2755}' | '\u{2757}' | '\u{2b50}' | '\u{2b55}')
}

/// A title without the status that some agents put in front of it: a mark, or `[ ! ] `.
fn without_marks(title: &str) -> &str {
    let mut rest = title;
    loop {
        rest = rest.trim_start();
        let boxed = ["[ ! ] ", "[ . ] "].iter().find_map(|mark| rest.strip_prefix(mark));
        if let Some(after) = boxed {
            rest = after;
            continue;
        }
        let mut chars = rest.chars();
        let Some(first) = chars.next() else { return rest };
        let after = chars.as_str();
        let waits =
            matches!(first, '✋' | '⏳') && after.trim_start_matches('\u{fe0f}').starts_with(char::is_whitespace);
        let shown_as_emoji = after.starts_with(['\u{fe0f}', '\u{20e3}']);
        let opens = "([{<\"'«‹“‘„「『【《〈（［｛".contains(first);
        if !waits && (first.is_alphanumeric() || opens || is_emoji(first) || shown_as_emoji) {
            return rest;
        }
        rest = after;
    }
}

fn letters(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn base(path: &str) -> &str {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    name.strip_suffix(".exe").unwrap_or(name)
}

impl Terminal {
    /// What its program says it is; a report can leave that out.
    fn app(&self) -> Option<&str> {
        let now = self.status.as_ref().map(|status| status.app.as_str()).filter(|app| !app.is_empty());
        now.or(self.said_app.as_deref())
    }

    /// Where its program is now, else was last.
    fn now_in(&self) -> &str {
        let now = self.foreground.as_ref().map(|program| &program.cwd);
        now.or(self.last_cwd.as_ref()).unwrap_or(&self.cwd)
    }

    fn folder(&self) -> String {
        let cwd = self.now_in();
        match &self.checkout {
            Some(checkout) if checkout.is_of(cwd) => checkout.name.clone(),
            _ => folder_name(Path::new(cwd)),
        }
    }

    fn label(&self, name: &str) -> Option<String> {
        self.labels.get(name).and_then(|text| plain(text, LONGEST))
    }

    /// The title of its session, when it says more than which program runs.
    fn telling_title(&self) -> Option<String> {
        self.status.as_ref()?;
        let title = without_spinner(self.title.trim());
        let bare = title.trim_start_matches(|c: char| !c.is_alphanumeric() && !matches!(c, '~' | '/'));
        let drive = bare.as_bytes().get(1..3) == Some(b":\\") && bare.starts_with(|c: char| c.is_ascii_alphabetic());
        if bare.starts_with(['~', '/']) || drive || title.contains('@') {
            return None;
        }
        let title = plain(without_marks(title), LONGEST)?;
        let front = self.foreground.as_ref();
        let programs = [self.app(), front.map(|f| base(&f.name)), front.and_then(|f| f.argv.first()).map(|a| base(a))];
        let own = [self.argv.first().map(|program| base(program)), Some(&*self.address)];
        let said = letters(&title);
        let only_the_program = programs.into_iter().chain(own).flatten().any(|program| letters(program) == said);
        (!only_the_program).then_some(title)
    }

    /// A person gave its agent a name, or takes it away.
    pub(crate) fn name_given(&mut self) {
        let app = self.app().map(String::from);
        let counts = if self.front.is_some() || app.is_some() { Counts::Now } else { Counts::Next };
        let front = self.front.map(|group| (group, None)); // the next look says when it started
        self.named = self.labels.contains_key(NAME).then_some(Named { counts, app, front });
    }

    /// The process group of the program that has the name, to look whether it is still there.
    pub(crate) fn named_group(&self) -> Option<i32> {
        self.named.as_ref()?.front.map(|(group, _)| group)
    }

    /// Somebody looked what is in front (`front`; None: a shell's prompt), and when that started.
    /// `over`: the program that ran before is, or that of `named_group`.
    pub(crate) fn name_looked(&mut self, over: bool, started: Option<u64>) {
        let stopped = self.job.as_ref().map(|job| job.group);
        if over || (self.front.is_none() && stopped.is_none()) {
            self.said_app = None;
        }
        // Only what was said since: Windows keeps the status of a program that is over.
        let app = self.said_app.clone();
        let Some(named) = &mut self.named else { return };
        let front = self.front.map(|group| (group, started));
        let its = |front: Process| named.front.is_some_and(|own| same(own, front));
        named.counts = match (named.counts, front) {
            (Counts::Next, None) => Counts::Next,
            (Counts::Next, Some(_)) => {
                (named.app, named.front) = (app, front);
                Counts::Now
            }
            // Stopped with Ctrl+Z it is still the one.
            (_, None) if stopped.is_some() && stopped == named.front.map(|own| own.0) => Counts::Now,
            (_, None) => Counts::No,
            (_, Some(process)) if its(process) => {
                named.front = front;
                named.app = named.app.take().or(app);
                Counts::Now
            }
            // Started while it is stopped: what is known is still of the stopped one.
            (_, Some(_)) if stopped.is_some() => Counts::No,
            (Counts::Now, Some(_)) if named.front.is_none() && !over => {
                named.front = front;
                Counts::Now
            }
            // The same program again, or something that it put in front.
            _ if app.is_some() && app == named.app => {
                named.front = front;
                Counts::Now
            }
            _ => Counts::No,
        };
    }

    /// Its program reported.
    pub(crate) fn name_reported(&mut self) {
        let Some(app) = self.app().map(String::from) else { return };
        self.said_app = Some(app.clone());
        let Some(named) = &mut self.named else { return };
        match (named.counts, &named.app) {
            (_, Some(was)) if *was == app => {
                // In front is what was there at the last look: the next one says what it is.
                if named.counts == Counts::No {
                    named.front = None;
                }
                named.counts = Counts::Now;
            }
            (_, Some(_)) => named.counts = Counts::No,
            // One that ended before it said what it is can't come back.
            (Counts::No, None) => {}
            // The next look says whether it is still the one that reported.
            (Counts::Now, None) if named.front.is_some() => {}
            (Counts::Now | Counts::Next, None) => {
                named.app = Some(app);
                named.counts = Counts::Now;
            }
        }
    }

    /// Its program is gone. Core may start it again: then it gets another process group.
    pub(crate) fn name_waits(&mut self) {
        if let Some(named) = &mut self.named {
            named.front = None;
        }
    }

    /// Something else is started in its place, which has to say first that it is the same.
    pub(crate) fn name_replaced(&mut self) {
        self.said_app = None;
        if let Some(named) = self.named.as_mut().filter(|named| named.counts == Counts::Now) {
            named.counts = Counts::No;
        }
    }

    /// Its name and its address, for a person and for commands: `Fix login (t7)`.
    pub(crate) fn called(&self) -> String {
        called(&self.names.agent, &self.address)
    }
}

pub(crate) fn called(name: &str, address: &str) -> String {
    if name.is_empty() { address.into() } else { format!("{name} ({address})") }
}

/// Its place in the layout, as a client wrote it.
struct Place<'a> {
    space: &'a str,
    tab: &'a str,
    /// The tab in the workspace, then the pane in the tab.
    order: (u32, u32),
}

fn place(t: &Terminal) -> Option<Place<'_>> {
    let label = |name: &str| t.labels.get(name).map(String::as_str);
    let (tab_at, pane_at) = label("apollo.order")?.split_once('.')?;
    let order = (tab_at.parse().ok()?, pane_at.parse().ok()?);
    Some(Place { space: label("apollo.pane")?.split_once(':')?.0, tab: label("apollo.tab-id")?, order })
}

/// The name without the workspace, whether that belongs before it, and whether a person gave it.
fn short(t: &Terminal, alone: bool) -> (String, bool, bool) {
    let counts = t.named.as_ref().is_some_and(|named| match named.counts {
        Counts::Now => true,
        Counts::Next => t.foreground.is_none(),
        Counts::No => false,
    });
    let given = t.label(NAME).filter(|_| counts);
    // Without a pane it is what somebody forgot to take away.
    let pane = || t.label("apollo.given-pane").filter(|_| t.labels.contains_key("apollo.pane"));
    let given = given.or_else(pane);
    if let Some(name) = given.or_else(|| t.label("apollo.given-tab").filter(|_| alone)) {
        return (name, false, true);
    }
    if let Some(name) = t.name.as_deref().and_then(|name| plain(name, LONGEST)) {
        return (name, false, false);
    }
    if let Some(title) = t.telling_title() {
        return (title, true, false);
    }
    if place(t).is_some() {
        let folder = t.folder();
        let number = t.labels.get("apollo.pane-number").filter(|number| number.parse::<u32>().is_ok());
        return (number.map_or(folder.clone(), |number| format!("{folder} #{number}")), true, false);
    }
    let role = t.template.as_deref().and_then(|role| plain(role, LONGEST));
    (role.unwrap_or_else(|| program(t)), true, false)
}

/// The program's own word for itself, else what was started.
fn program(t: &Terminal) -> String {
    let started = t.argv.first().map(|program| base(program)).unwrap_or_default();
    plain(t.app().unwrap_or(started), LONGEST).unwrap_or_else(|| "?".into())
}

fn all(terminals: &BTreeMap<u32, Terminal>) -> Vec<(u32, Names)> {
    // One that ended, or is just ending, counts for no other, and keeps its last names. One that
    // ended before core had names gets them now.
    let live = terminals.iter().filter(|(_, t)| t.is_live() && !t.ending);
    let old = terminals.iter().filter(|(_, t)| !t.is_live() && t.names.agent.is_empty());
    let mut placed: Vec<_> = live.clone().filter_map(|(id, t)| Some((place(t)?, *id, t))).collect();
    placed.sort_by_key(|(place, id, _)| (place.order, *id));
    let (mut spaces, mut tabs) = (HashMap::new(), HashMap::<_, (&Terminal, Vec<&Terminal>)>::new());
    for (place, _, t) in &placed {
        spaces.entry(place.space).or_insert(*t);
        let (_, agents) = tabs.entry(place.tab).or_insert((*t, Vec::new()));
        if t.status.is_some() {
            agents.push(*t);
        }
    }
    let own = |t: &Terminal| {
        let agents = place(t).and_then(|place| tabs.get(place.tab)).map_or(0, |(_, agents)| agents.len());
        short(t, t.status.is_some() && agents == 1)
    };
    let named = live.chain(old).map(|(id, t)| {
        let (short, belongs, given) = own(t);
        let mut names = Names {
            agent: short.clone(),
            short,
            given,
            folder: t.folder(),
            cwd: t.now_in().into(),
            ..Default::default()
        };
        if let Some(place) = place(t) {
            let first = spaces.get(place.space).copied().unwrap_or(t);
            let workspace = t.label("apollo.given-space").unwrap_or_else(|| first.folder());
            names.tab = Some(t.label("apollo.given-tab").unwrap_or_else(|| match tabs.get(place.tab) {
                Some((first, agents)) => own(agents.first().unwrap_or(first)).0,
                None => own(t).0,
            }));
            if belongs {
                names.agent = format!("{workspace} · {}", names.short);
            }
            names.workspace = Some(workspace);
        }
        (*id, names)
    });
    named.collect()
}

impl crate::runtime::State {
    /// Its name and its address, for an error.
    pub(crate) fn called(&self, id: u32) -> String {
        let address = crate::terminals::address(id);
        self.reg.terminals.get(&id).map_or_else(|| address.clone(), Terminal::called)
    }

    /// What the terminal at this address is called, here or on a machine that is connected.
    pub(crate) fn name_of(&self, address: &str) -> Option<String> {
        let name = match crate::terminals::parse_id(address) {
            Some(id) => self.reg.terminals.get(&id)?.names.agent.clone(),
            None => {
                let (machine, _) = address.split_once('/')?;
                let machine = self.machines.iter().find(|m| m.name == machine || m.id == machine)?;
                let record = self.mirrors.get(&machine.id)?.get(&crate::remote::display_address(self, address))?;
                plain(record["names"]["agent"].as_str()?, 2 * LONGEST + 10)?
            }
        };
        (!name.is_empty()).then_some(name)
    }
}

impl Registry {
    /// Records of a core that had no names yet: who has the name that a person gave?
    pub(crate) fn name_old(&mut self) {
        for t in self.terminals.values_mut().filter(|t| t.named.is_none()) {
            t.said_app = t.app().map(String::from);
            t.name_given();
        }
    }

    /// Works the names out again. Those that changed are told with the next event.
    pub(crate) fn name_all(&mut self) {
        for (id, names) in all(&self.terminals) {
            let t = self.terminals.get_mut(&id).expect("listed just now");
            if t.names != names {
                t.names = names;
                self.renamed.insert(id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::foreground::Foreground;
    use crate::terminals::NewTerminal;

    /// A pane of the workspace w1: its tab, number and place, what runs there, and where.
    fn pane(reg: &mut Registry, tab: &str, number: u32, order: &str, app: &str, cwd: &str) -> u32 {
        let new =
            NewTerminal { argv: vec!["/bin/zsh".into(), "-l".into()], cwd: "/start".into(), ..Default::default() };
        let id = reg.create(new, 0).unwrap();
        let labels = [
            ("apollo.pane", format!("w1:p{number}")),
            ("apollo.tab-id", format!("w1:{tab}")),
            ("apollo.pane-number", number.to_string()),
            ("apollo.order", order.into()),
        ];
        label(reg, id, &labels.each_ref().map(|(name, value)| (*name, value.as_str())));
        runs(reg, id, app, cwd);
        id
    }

    fn label(reg: &mut Registry, id: u32, labels: &[(&str, &str)]) {
        reg.label(id, &labels.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect()).unwrap();
        reg.name_all();
    }

    fn says(reg: &mut Registry, id: u32, app: Option<&str>) {
        let status = |app: &str| crate::status::Status {
            state: "idle".into(),
            kind: None,
            progress: None,
            app: app.into(),
            title: String::new(),
            msg: String::new(),
        };
        let t = reg.terminals.get_mut(&id).unwrap();
        t.status = app.map(status);
        t.name_reported();
        reg.name_all();
    }

    /// What somebody finds in front: a program with this process group, or the shell.
    fn looked(reg: &mut Registry, id: u32, front: Option<i32>, name: &str, cwd: &str, over: bool) {
        let t = reg.terminals.get_mut(&id).unwrap();
        t.foreground = Some(Foreground { pid: 7, name: name.into(), argv: vec![name.into()], cwd: cwd.into() });
        t.front = front;
        if over {
            crate::status::reset(t);
        }
        t.name_looked(over, None);
        reg.name_all();
    }

    /// `app` is in front in `cwd` and says so; an empty one is the shell.
    fn runs(reg: &mut Registry, id: u32, app: &str, cwd: &str) {
        if app.is_empty() {
            return looked(reg, id, None, "zsh", cwd, true);
        }
        looked(reg, id, Some(app.len() as i32), app.split('-').next().unwrap(), cwd, false);
        says(reg, id, Some(app));
    }

    fn title(reg: &mut Registry, id: u32, title: &str) {
        reg.terminals.get_mut(&id).unwrap().title = title.into();
        reg.name_all();
    }

    fn names(reg: &Registry, id: u32) -> &Names {
        &reg.terminals[&id].names
    }

    #[test]
    fn an_agent_is_its_folder_then_its_title_then_what_a_person_calls_it() {
        let mut reg = Registry::default();
        let id = pane(&mut reg, "t1", 2, "1.1", "claude-code", "/code/apollo-app");
        label(&mut reg, id, &[("apollo.given-space", "Apollo Suite")]);
        let agent = |reg: &Registry| (names(reg, id).agent.clone(), names(reg, id).short.clone(), names(reg, id).given);
        assert_eq!(agent(&reg), ("Apollo Suite · apollo-app #2".into(), "apollo-app #2".into(), false));
        title(&mut reg, id, "✳ Claude Code");
        assert_eq!(agent(&reg).1, "apollo-app #2", "only the program");
        title(&mut reg, id, "✳ Command palette styles");
        let titled = ("Apollo Suite · Command palette styles".into(), "Command palette styles".into(), false);
        assert_eq!(agent(&reg), titled);
        assert_eq!(names(&reg, id).tab.as_deref(), Some("Command palette styles"));
        for (label_name, name) in
            [("apollo.given-tab", "Tab"), ("apollo.given-pane", "Pane"), ("apollo.name", "App dev")]
        {
            label(&mut reg, id, &[(label_name, name)]);
            assert_eq!(agent(&reg), (name.into(), name.into(), true));
        }
        label(&mut reg, id, &[("apollo.given-tab", ""), ("apollo.given-pane", ""), ("apollo.name", "")]);
        assert_eq!(agent(&reg), titled);
        assert_eq!((names(&reg, id).folder.as_str(), names(&reg, id).cwd.as_str()), ("apollo-app", "/code/apollo-app"));
    }

    #[test]
    fn a_workspace_and_a_tab_are_called_by_their_first() {
        let mut reg = Registry::default();
        let shell = pane(&mut reg, "t1", 1, "1.1", "", "/code/shop");
        let agent = pane(&mut reg, "t1", 2, "1.2", "codex", "/code/api");
        let other = pane(&mut reg, "t2", 3, "2.1", "", "/code/web");
        let shown =
            |reg: &Registry, id| (names(reg, id).workspace.clone().unwrap(), names(reg, id).tab.clone().unwrap());
        assert_eq!(shown(&reg, shell), ("shop".into(), "api #2".into()));
        assert_eq!(shown(&reg, other), ("shop".into(), "web #3".into()), "without an agent: its first terminal");
        assert_eq!(names(&reg, agent).agent, "shop · api #2");
        runs(&mut reg, shell, "", "/code/blog");
        assert_eq!(shown(&reg, other).0, "blog", "it went to another folder");
        label(&mut reg, other, &[("apollo.order", "1.1")]);
        label(&mut reg, shell, &[("apollo.order", "2.1")]);
        assert_eq!(shown(&reg, shell).0, "web", "another tab is the first one");
    }

    #[test]
    fn two_agents_in_a_tab_with_a_name_are_not_called_by_it() {
        let mut reg = Registry::default();
        let first = pane(&mut reg, "t1", 1, "1.1", "claude-code", "/code/shop");
        label(&mut reg, first, &[("apollo.given-tab", "main")]);
        assert_eq!(names(&reg, first).agent, "main");
        let second = pane(&mut reg, "t1", 2, "1.2", "", "/code/shop");
        label(&mut reg, second, &[("apollo.given-tab", "main")]);
        assert_eq!(
            (&*names(&reg, first).agent, &*names(&reg, second).agent),
            ("main", "shop · shop #2"),
            "a shell is no agent"
        );
        runs(&mut reg, second, "codex", "/code/shop");
        assert_eq!((&*names(&reg, first).agent, &*names(&reg, second).agent), ("shop · shop #1", "shop · shop #2"));
        assert_eq!(names(&reg, second).tab.as_deref(), Some("main"));
    }

    #[test]
    fn a_name_belongs_to_the_program_it_was_given_to() {
        const UNNAMED: &str = "shop · shop #1";
        let mut reg = Registry::default();
        let id = pane(&mut reg, "t1", 1, "1.1", "claude-code", "/code/shop");
        let agent = |reg: &Registry| names(reg, id).agent.clone();
        let look =
            |reg: &mut Registry, front: Option<i32>, over: bool| looked(reg, id, front, "node", "/code/shop", over);
        says(&mut reg, id, Some(""));
        label(&mut reg, id, &[("apollo.name", "Dev")]);
        assert_eq!(agent(&reg), "Dev", "its last report didn't say of whom");
        look(&mut reg, None, true);
        assert_eq!(agent(&reg), UNNAMED, "the shell");
        look(&mut reg, Some(20), false);
        assert_eq!(agent(&reg), UNNAMED, "another one that said nothing yet");
        says(&mut reg, id, Some("codex"));
        assert_eq!(agent(&reg), UNNAMED);
        look(&mut reg, None, true);
        look(&mut reg, Some(30), false);
        says(&mut reg, id, Some("claude-code"));
        assert_eq!(agent(&reg), "Dev", "the same is back");
        look(&mut reg, Some(30), false);
        assert_eq!(agent(&reg), "Dev");
        // Nobody saw the shell in between.
        look(&mut reg, Some(40), true);
        assert_eq!(agent(&reg), UNNAMED, "another process, and nothing said");
        look(&mut reg, None, true);
        look(&mut reg, Some(50), false);
        says(&mut reg, id, Some("claude-code"));
        says(&mut reg, id, Some("codex"));
        assert_eq!(agent(&reg), UNNAMED, "said before anybody looked");
    }

    #[test]
    fn a_named_agent_that_is_stopped_or_has_an_editor_in_front_stays_the_one() {
        let mut reg = Registry::default();
        let id = pane(&mut reg, "t1", 1, "1.1", "claude-code", "/code/shop");
        label(&mut reg, id, &[("apollo.name", "Dev")]);
        let own = reg.terminals[&id].front;
        let look = |reg: &mut Registry, front: Option<i32>, stopped: Option<i32>| {
            let job = stopped.map(|group| crate::foreground::Job { group, stopped: Vec::new() });
            reg.terminals.get_mut(&id).unwrap().job = job;
            looked(reg, id, front, "node", "/code/shop", false);
            names(reg, id).agent.clone()
        };
        assert_eq!(look(&mut reg, Some(77), None), "Dev", "its editor");
        assert_eq!(look(&mut reg, own, None), "Dev");
        // Stopped with Ctrl+Z, and something else is started meanwhile that says nothing: the status is
        // still that of the stopped one.
        assert!(reg.terminals[&id].status.is_some());
        assert_eq!(look(&mut reg, None, own), "Dev");
        assert_eq!(look(&mut reg, Some(88), own), "shop · shop #1");
        assert_eq!(look(&mut reg, own, None), "Dev", "back with fg");
    }

    #[test]
    fn programs_that_never_say_what_they_are_share_no_name() {
        let mut reg = Registry::default();
        let id = pane(&mut reg, "t1", 1, "1.1", "", "/code/shop");
        let look =
            |reg: &mut Registry, front: Option<i32>, over: bool| looked(reg, id, front, "node.exe", "/code/shop", over);
        look(&mut reg, Some(20), false);
        label(&mut reg, id, &[("apollo.name", "Quiet")]);
        assert_eq!(names(&reg, id).agent, "Quiet");
        look(&mut reg, None, true);
        look(&mut reg, Some(30), false);
        assert_eq!(names(&reg, id).agent, "shop · shop #1");
        says(&mut reg, id, Some("codex"));
        assert_eq!(names(&reg, id).agent, "shop · shop #1", "it isn't the one, whatever it says");
        // Given at the prompt, for what comes.
        look(&mut reg, None, true);
        label(&mut reg, id, &[("apollo.name", "Next one")]);
        assert_eq!(names(&reg, id).agent, "shop · shop #1");
        runs(&mut reg, id, "codex", "/code/shop");
        assert_eq!(names(&reg, id).agent, "Next one");
        look(&mut reg, Some(5), false); // the look after its report: it is still that one
        look(&mut reg, None, true);
        look(&mut reg, Some(40), false);
        says(&mut reg, id, Some("codex"));
        assert_eq!(names(&reg, id).agent, "Next one", "core knows what it was");
    }

    /// There no look says that a program is over, and its status stays until the next one reports.
    #[test]
    fn on_windows_a_status_that_is_left_gives_no_name_away() {
        let mut reg = Registry::default();
        let id = pane(&mut reg, "t1", 1, "1.1", "claude", "/code/shop");
        label(&mut reg, id, &[("apollo.name", "Dev")]);
        looked(&mut reg, id, None, "powershell.exe", "/code/shop", false);
        assert!(reg.terminals[&id].status.is_some());
        assert_eq!(names(&reg, id).agent, "shop · shop #1");
        looked(&mut reg, id, Some(55), "node.exe", "/code/shop", false);
        assert_eq!(names(&reg, id).agent, "shop · shop #1");
        says(&mut reg, id, Some("claude"));
        assert_eq!(names(&reg, id).agent, "Dev", "the same is back");
        looked(&mut reg, id, Some(55), "claude.exe", "/code/shop", false);
        // Another one took its place, and nobody saw the shell in between.
        let t = reg.terminals.get_mut(&id).unwrap();
        assert_eq!(t.named_group(), Some(55));
        t.front = Some(66);
        t.name_looked(true, None);
        reg.name_all();
        assert_eq!(names(&reg, id).agent, "shop · shop #1");
    }

    #[test]
    fn a_number_of_a_process_that_comes_again_is_another_process() {
        let mut reg = Registry::default();
        let id = pane(&mut reg, "t1", 1, "1.1", "", "/code/shop");
        let look = |reg: &mut Registry, front: Option<i32>, started: u64| {
            let t = reg.terminals.get_mut(&id).unwrap();
            t.front = front;
            t.name_looked(false, front.map(|_| started));
            reg.name_all();
            names(reg, id).agent.clone()
        };
        look(&mut reg, Some(20), 1);
        label(&mut reg, id, &[("apollo.name", "Dev")]);
        assert_eq!(look(&mut reg, Some(20), 1), "Dev");
        look(&mut reg, None, 0);
        assert_eq!(look(&mut reg, Some(20), 2), "shop · shop #1");
    }

    #[test]
    fn a_program_that_core_starts_again_keeps_its_name() {
        let mut reg = Registry::default();
        let id = pane(&mut reg, "t1", 1, "1.1", "claude-code", "/code/shop");
        reg.terminals.get_mut(&id).unwrap().keep = true;
        label(&mut reg, id, &[("apollo.name", "Dev")]);
        crate::status::reset(reg.terminals.get_mut(&id).unwrap());
        reg.finish(id, None, None, "holder_lost", 1);
        reg.name_all();
        looked(&mut reg, id, Some(99), "claude", "/code/shop", false);
        assert_eq!(names(&reg, id).agent, "Dev");
        // By hand, another program: it has to say that it is the same.
        reg.finish(id, None, None, "holder_lost", 2);
        reg.terminals.get_mut(&id).unwrap().name_replaced();
        looked(&mut reg, id, Some(98), "node", "/code/shop", false);
        assert_eq!(names(&reg, id).agent, "shop · shop #1");
        says(&mut reg, id, Some("claude-code"));
        assert_eq!(names(&reg, id).agent, "Dev");
    }

    #[test]
    fn records_of_a_core_without_names_get_them() {
        let mut reg = Registry::default();
        let id = pane(&mut reg, "t1", 1, "1.1", "claude-code", "/code/shop");
        let ended = pane(&mut reg, "t2", 2, "2.1", "codex", "/code/api");
        for id in [id, ended] {
            label(&mut reg, id, &[("apollo.name", "Dev")]);
        }
        reg.finish(ended, Some(0), None, "exited", 1);
        for t in reg.terminals.values_mut() {
            (t.names, t.named, t.said_app) = Default::default();
        }
        reg.name_old();
        reg.name_all();
        assert_eq!((&*names(&reg, id).agent, &*names(&reg, ended).agent), ("Dev", "Dev"));
    }

    #[test]
    fn panes_that_trade_places_and_long_names_are_right_too() {
        let mut reg = Registry::default();
        let first = pane(&mut reg, "t1", 1, "1.1", "claude-code", "/code/shop");
        let second = pane(&mut reg, "t1", 2, "1.2", "codex", "/code/api");
        let shown =
            |reg: &Registry| (names(reg, first).tab.clone().unwrap(), names(reg, first).workspace.clone().unwrap());
        assert_eq!(shown(&reg), ("shop #1".into(), "shop".into()));
        label(&mut reg, first, &[("apollo.order", "1.2")]);
        label(&mut reg, second, &[("apollo.order", "1.1")]);
        assert_eq!(shown(&reg), ("api #2".into(), "api".into()));
        label(&mut reg, first, &[("apollo.tab-id", "w2:t1"), ("apollo.pane", "w2:p1"), ("apollo.order", "1.1")]);
        assert_eq!(shown(&reg), ("shop #1".into(), "shop".into()), "in another workspace");
        title(&mut reg, first, &"t".repeat(99));
        label(&mut reg, first, &[("apollo.given-space", &"w".repeat(99))]);
        assert_eq!(names(&reg, first).agent, format!("{} · {}", "w".repeat(60), "t".repeat(60)));
        runs(&mut reg, second, "codex", &format!("/{}\u{1b}[2J", "f".repeat(99)));
        assert_eq!(names(&reg, second).folder, "f".repeat(60));
    }

    #[test]
    fn without_a_pane_it_is_its_role_or_its_program() {
        let mut reg = Registry::default();
        let new = |name: Option<&str>| NewTerminal {
            name: name.map(Into::into),
            argv: vec!["/bin/sh".into()],
            cwd: "/code/shop".into(),
            ..Default::default()
        };
        let plain = reg.create(new(None), 0).unwrap();
        assert_eq!(
            names(&reg, plain),
            &Names {
                agent: "sh".into(),
                short: "sh".into(),
                folder: "shop".into(),
                cwd: "/code/shop".into(),
                ..Default::default()
            }
        );
        let named = reg.create(new(Some("boss")), 0).unwrap();
        assert_eq!((&*names(&reg, named).agent, names(&reg, named).given), ("boss", false));
        reg.terminals.get_mut(&plain).unwrap().template = Some("reviewer".into());
        reg.name_all();
        assert_eq!(names(&reg, plain).agent, "reviewer");
        runs(&mut reg, plain, "claude-code", "/code/shop");
        title(&mut reg, plain, "Check the diff");
        assert_eq!(names(&reg, plain).agent, "Check the diff");
        assert!(names(&reg, plain).workspace.is_none() && names(&reg, plain).tab.is_none());
    }

    #[test]
    fn only_a_title_that_tells_something_is_a_name() {
        let mut reg = Registry::default();
        let id = pane(&mut reg, "t1", 1, "1.1", "claude-code", "/code/shop");
        for (text, want) in [
            ("⠹ Fix it", "Fix it"),
            ("⠹  ✳ Fix it", "Fix it"),
            ("π ⠹ Fix it", "Fix it"),
            ("✓ Fix it", "Fix it"),
            ("[ ! ] Fix it", "Fix it"),
            ("✋ Fix it", "Fix it"),
            ("[web] login", "[web] login"),
            ("🔴 login", "🔴 login"),
            ("❤\u{fe0f} deploy", "❤ deploy"),
            ("fix a/b in x", "fix a/b in x"),
            ("修复登录", "修复登录"),
            ("claude", ""),
            ("CLAUDE code", ""),
            ("claude-code", ""),
            ("zsh", ""),
            ("t1", ""),
            ("~/code", ""),
            ("✳ /code/shop", ""),
            ("C:\\code", ""),
            ("me@box: ~", ""),
            ("⠹", ""),
            ("  ", ""),
            ("\u{200b}", ""),
        ] {
            title(&mut reg, id, text);
            assert_eq!(names(&reg, id).short, if want.is_empty() { "shop #1" } else { want }, "{text:?}");
        }
        title(&mut reg, id, "Fix it");
        reg.renamed.clear();
        for frame in ["⠹ Fix it", "⠸ Fix it", "✳ Fix it", "✶ Fix it", "π ⠸ Fix it"] {
            title(&mut reg, id, frame);
        }
        assert!(reg.renamed.is_empty(), "a spinner is no news");
        title(&mut reg, id, &format!("a\u{1b}[2J\u{202e}{}", "é".repeat(99)));
        assert_eq!(names(&reg, id).short, format!("a[2J{}", "é".repeat(56)));
    }

    #[test]
    fn what_ended_keeps_its_names_and_counts_for_no_other() {
        let mut reg = Registry::default();
        let first = pane(&mut reg, "t1", 1, "1.1", "claude-code", "/code/shop");
        let second = pane(&mut reg, "t2", 2, "2.1", "codex", "/code/api");
        title(&mut reg, first, "Fix it");
        assert_eq!(names(&reg, second).agent, "shop · api #2");
        reg.finish(first, Some(0), None, "exited", 1);
        reg.name_all();
        assert_eq!((&*names(&reg, first).agent, &*names(&reg, second).agent), ("shop · Fix it", "api · api #2"));
    }

    #[test]
    fn a_folder_is_called_by_its_checkout() {
        let root = std::env::temp_dir().join(format!("apc-called-{}", crate::platform::random_hex()));
        let (inner, tree) = (root.join("shop/src/deep"), root.join("login/src"));
        for dir in [&inner, &tree, &root.join("shop/.git"), &root.join("plain")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(root.join("login/.git"), "gitdir: elsewhere").unwrap(); // a worktree
        let name = |path: &Path| Checkout::of(&path.display().to_string()).name;
        assert_eq!(
            (name(&inner), name(&tree), name(&root.join("plain"))),
            ("shop".into(), "login".into(), "plain".into())
        );
        assert_eq!(name(&std::env::home_dir().unwrap()), "~");
        std::fs::remove_dir_all(root).unwrap();
    }
}
