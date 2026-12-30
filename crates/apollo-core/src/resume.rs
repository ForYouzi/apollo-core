//! Private, per-PTY program resume state. A report is never a launch by itself.
mod launch;
mod protocol;

pub(crate) use launch::{helper, remove_launch};
use protocol::Stream;

use crate::platform::{self, ProcessState};
use crate::runtime::{Core, State};
use crate::terminals::{Recovery, Terminal};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::sync::Arc;

pub(crate) const TOKEN: &str = "OSC7577_TOKEN";
const EXIT_GRACE_MS: u64 = 2000;
/// How long the system's word that it shuts down counts without asking again.
const SHUTDOWN_COUNTS: std::time::Duration = std::time::Duration::from_secs(10);
const RAPID_LOSS_MS: u64 = 10_000;

pub(crate) fn prepare_state(state: &std::path::Path, registry: &mut crate::terminals::Registry) {
    let unavailable = platform::secure_state_dir(state)
        .err()
        .or_else(|| platform::resume_user().is_none().then(|| io::Error::other("core must run as an unelevated user")));
    if let Some(error) = unavailable {
        crate::logs::info!("lost programs are not resumed (OSC 7577): {error}");
        for terminal in registry.terminals.values_mut() {
            terminal.resumes().for_each(|resume| *resume = None);
        }
    } else {
        launch::remove_abandoned(state, |name| {
            registry.terminals.values().any(|t| t.resume.as_ref().and_then(|r| r.launch.as_deref()) == Some(name))
        });
    }
}

/// Whether this core can keep a command to start again.
pub(crate) fn available(state: &std::path::Path) -> bool {
    platform::resume_user().is_some() && platform::secure_state_dir(state).is_ok()
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(crate) struct Identity {
    pub pid: u32,
    pub start: u64,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub(crate) struct Resume {
    token: String,
    user: String,
    root: Option<Identity>,
    words: BTreeMap<u32, Word>,
    /// What a client set (`terminal.resume`): then nothing in `words` counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked: Option<Asked>,
    #[serde(skip)]
    stream: Stream,
    pub launch: Option<String>,
    pub rearmed: bool,
}

impl fmt::Debug for Resume {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Resume([private])")
    }
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
struct Word {
    time: u64,
    offset: u64,
    record: Option<Record>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
struct Record {
    owner: Identity,
    ancestors: Vec<Identity>,
    argv: Vec<String>,
    reported_cwd: Option<String>,
    owner_cwd: Option<String>,
    gone_since: Option<u64>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub(crate) struct Asked {
    argv: Vec<String>,
    cwd: Option<String>,
    /// The program itself, not a shell that runs it.
    direct: bool,
    /// The process it is for, if the client said: once that is gone, so is this.
    owner: Option<Identity>,
    owner_cwd: Option<String>,
    gone_since: Option<u64>,
    /// What it brings back: no other terminal has a command with the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

/// Its owner is `gone` or not: whether the grace after that is over, `None` if nothing changed.
/// There is none once `another` program is in front: it must not come back as the one before.
fn grace_over(gone_since: &mut Option<u64>, gone: bool, another: bool, now: u64) -> Option<bool> {
    match *gone_since {
        _ if gone && another => return Some(true),
        Some(ms) if gone && now.saturating_sub(ms) >= EXIT_GRACE_MS => return Some(true),
        Some(_) if !gone => *gone_since = None,
        None if gone => *gone_since = Some(now),
        _ => return None,
    }
    Some(false)
}

impl Resume {
    pub(crate) fn new(state: &std::path::Path) -> Option<Self> {
        let user = platform::resume_user()?;
        platform::secure_state_dir(state).ok()?;
        Some(Self {
            token: platform::random_hex(),
            user,
            root: None,
            words: BTreeMap::new(),
            asked: None,
            stream: Stream::default(),
            launch: None,
            rearmed: false,
        })
    }

    /// A client's command, by the rules for a reported one, or what is wrong with it.
    pub(crate) fn command(
        &self,
        argv: Vec<String>,
        cwd: Option<String>,
        direct: bool,
        pid: Option<u32>,
    ) -> Result<Asked, String> {
        if !protocol::runnable(&argv, cwd.as_deref()) {
            return Err("argv: 1 to 64 arguments, first a program's name or absolute path; cwd: an absolute path; \
                        no control characters"
                .into());
        }
        if argv.iter().map(String::len).sum::<usize>() > protocol::LIMIT {
            return Err(format!("argv exceeds {} bytes", protocol::LIMIT));
        }
        let (owner, owner_cwd) = match pid {
            None => (None, None),
            Some(pid) => {
                let (owner, _, cwd) = self.runs(pid)?;
                (Some(owner), cwd)
            }
        };
        Ok(Asked { argv, cwd, direct, owner, owner_cwd, gone_since: None, key: None })
    }

    fn runs(&self, pid: u32) -> Result<(Identity, Vec<Identity>, Option<String>), String> {
        self.owner(pid).ok_or_else(|| format!("no process {pid} of yours runs in this terminal"))
    }

    /// Whether `pid` may take the command back: one that ended since could take that of the next one.
    pub(crate) fn may_forget(&self, pid: u32) -> Result<(), String> {
        self.runs(pid).map(drop)
    }

    /// The last word on what to start again (`None`: nothing), until a program reports a newer one.
    pub(crate) fn ask(&mut self, asked: Option<Asked>) {
        self.words.values_mut().for_each(|word| word.record = None);
        self.asked = asked;
    }

    pub(crate) fn has_command(&self) -> bool {
        self.asked.is_some() || self.choice().is_some()
    }

    pub(crate) fn token(&self) -> &str {
        &self.token
    }

    pub(crate) fn set_root(&mut self, pid: u32) {
        if self.root.is_none()
            && let ProcessState::Alive(p) = platform::resume_process(pid)
            && p.user == self.user
        {
            self.root = Some(p.identity);
        }
    }

    pub(crate) fn adopt(&mut self, pid: u32, raw_offset: u64) {
        self.set_root(pid);
        self.stream = Stream::at(raw_offset);
    }

    fn owner(&self, pid: u32) -> Option<(Identity, Vec<Identity>, Option<String>)> {
        let root = self.root?;
        let ProcessState::Alive(owner) = platform::resume_process(pid) else { return None };
        if owner.user != self.user {
            return None;
        }
        let mut p = &owner;
        let mut parent;
        let mut ancestors = Vec::new();
        while p.identity != root {
            if p.identity.pid == root.pid || p.parent == 0 || ancestors.len() == 128 {
                return None;
            }
            let ProcessState::Alive(next) = platform::resume_parent(p, pid, root) else { return None };
            if next.identity.start > p.identity.start || next.identity.pid == p.identity.pid {
                return None;
            }
            ancestors.push(next.identity);
            parent = next;
            p = &parent;
        }
        let cwd = crate::foreground::process_cwd(pid as i32);
        Some((owner.identity, ancestors, cwd))
    }

    fn apply(
        &mut self,
        offset: u64,
        report: protocol::Report,
        now: u64,
        find_owner: impl FnOnce(&Self, u32) -> Option<(Identity, Vec<Identity>, Option<String>)>,
    ) -> bool {
        let len = self.words.len();
        self.words.retain(|_, word| word.record.is_some() || now.saturating_sub(word.time) <= 60);
        let pruned = self.words.len() != len;
        let previous = self.words.get(&report.pid);
        if previous.map_or(self.words.len() >= 256, |word| offset <= word.offset || report.time < word.time) {
            return pruned;
        }
        let clear = matches!(report.action, Some(protocol::Action::Clear));
        let record = match report.action {
            Some(protocol::Action::Set { argv, cwd }) => {
                find_owner(self, report.pid).map(|(owner, ancestors, owner_cwd)| Record {
                    owner,
                    ancestors,
                    argv,
                    reported_cwd: cwd,
                    owner_cwd,
                    gone_since: None,
                })
            }
            _ => None,
        };
        // Rejecting is a removal, but only accepted reports advance the time gate.
        let accepted = record.is_some() || clear;
        // A program that clears speaks for itself: not for the process a client named.
        let speaks = |asked: &Asked| record.is_some() || asked.owner.is_none_or(|owner| owner.pid == report.pid);
        if accepted && self.asked.as_ref().is_some_and(speaks) {
            self.asked = None;
        }
        let time = if accepted { report.time } else { previous.map_or(0, |word| word.time) };
        self.words.insert(report.pid, Word { time, offset, record });
        true
    }

    pub(crate) fn lost(&mut self, started: Option<u64>, now: u64, drop_root: bool) {
        if self.rearmed && started.is_some_and(|ms| now.saturating_sub(ms) < RAPID_LOSS_MS) {
            self.words.clear();
            self.asked = None;
        } else if drop_root && let Some(root) = self.root {
            self.words.remove(&root.pid);
            self.asked.take_if(|asked| asked.owner == Some(root));
        }
    }

    fn choice(&self) -> Option<&Record> {
        let records = || self.words.values().filter_map(|w| Some((w.offset, w.record.as_ref()?)));
        records()
            .filter(|(_, r)| !records().any(|(_, ancestor)| r.ancestors.contains(&ancestor.owner)))
            .max_by_key(|(offset, _)| *offset)
            .map(|(_, record)| record)
    }

    /// Where its command starts, if that is known.
    pub(crate) fn folder(&self) -> Option<&str> {
        let folder = match &self.asked {
            Some(asked) => asked.cwd.as_ref().or(asked.owner_cwd.as_ref()),
            None => self.choice().and_then(|r| r.reported_cwd.as_ref().or(r.owner_cwd.as_ref())),
        };
        folder.map(String::as_str)
    }

    /// `given`: somebody chose `cwd`, whatever the command says.
    pub(crate) fn prepare(
        &self,
        state: &std::path::Path,
        id: u32,
        shell: &[String],
        cwd: &str,
        given: bool,
    ) -> Option<(String, Vec<String>, String)> {
        if platform::resume_user().as_ref() != Some(&self.user) {
            return None;
        }
        let (argv, said, was, owner, first) = match &self.asked {
            Some(a) => (&a.argv, &a.cwd, &a.owner_cwd, a.owner, a.direct),
            None => {
                let r = self.choice()?;
                (&r.argv, &r.reported_cwd, &r.owner_cwd, Some(r.owner), r.ancestors.is_empty())
            }
        };
        if owner.is_some_and(
            |owner| matches!(platform::resume_process(owner.pid), ProcessState::Alive(p) if p.identity == owner),
        ) {
            return None;
        }
        let is_dir = |dir: &&str| std::path::Path::new(dir).is_dir();
        let cwd = match said.as_deref() {
            _ if given => cwd,
            Some(dir) => Some(dir).filter(is_dir)?,
            None => was.as_deref().filter(is_dir).unwrap_or(cwd),
        };
        launch::prepare(state, id, shell, cwd, argv, first).ok()
    }

    fn owners(&self) -> impl Iterator<Item = Identity> + '_ {
        let reported = self.words.values().filter_map(|w| w.record.as_ref().map(|r| r.owner));
        reported.chain(self.asked.as_ref().and_then(|asked| asked.owner))
    }

    fn check_exit(&mut self, owner: Identity, gone: bool, front: Option<Identity>, now: u64) -> bool {
        let another = front.is_some_and(|front| front.start > owner.start);
        if let Some(asked) = self.asked.as_mut().filter(|a| a.owner == Some(owner)) {
            let over = grace_over(&mut asked.gone_since, gone, another, now);
            self.asked.take_if(|_| over == Some(true));
            return over.is_some();
        }
        let Some(word) = self.words.get_mut(&owner.pid) else { return false };
        let Some(record) = word.record.as_mut().filter(|r| r.owner == owner) else { return false };
        let over = grace_over(&mut record.gone_since, gone, another, now);
        word.record.take_if(|_| over == Some(true));
        over.is_some()
    }
}

impl Core {
    pub(crate) fn resume_output(&self, st: &mut State, id: u32, bytes: &[u8], now: u64) {
        // Its program clears because it is asked to end, which a client wants to take back: the command
        // stays. With `auto`, a stop of the core lets it clear.
        let ending = |t: &Terminal| t.parking || (st.stopping && t.recovery == Recovery::Manual);
        let Some(t) = st.reg.terminals.get_mut(&id).filter(|t| t.is_live() && !ending(t) && !st.killing.contains(&id))
        else {
            return;
        };
        let Some(resume) = &mut t.resume else { return };
        let seconds = now / 1000;
        let mut changed = false;
        for (offset, bytes) in resume.stream.feed(bytes) {
            if let Some(report) = protocol::authenticate(&bytes, resume.token(), seconds) {
                if platform::secure_state_dir(&self.paths.state).is_err() {
                    let launch = t.resume.take().and_then(|resume| resume.launch);
                    remove_launch(&self.paths.state, launch.as_deref());
                    self.save(st);
                    return;
                }
                changed |= resume.apply(offset, report, seconds, Resume::owner);
            }
        }
        if changed {
            self.save(st);
        }
    }

    /// Forgets the command of a program that ended while its terminal goes on.
    pub(crate) fn reconcile_resume(self: &Arc<Self>, id: u32) {
        self.reconcile(id, !platform::HOST_SHUTDOWN_IS_ASKED);
    }

    /// `sure`: this is no shutdown that ended the program before its shell.
    fn reconcile(self: &Arc<Self>, id: u32, sure: bool) {
        let healthy = |st: &State| {
            !st.stopping
                && st.shutdown_told.is_none_or(|at| at.elapsed() > SHUTDOWN_COUNTS)
                && !st.killing.contains(&id)
                && st.link(id).is_some()
                && !self.restart.load(std::sync::atomic::Ordering::SeqCst)
                && !platform::host_shutdown_in_progress()
        };
        let (scope, owners, front) = {
            let st = self.lock();
            let Some(t) = st.reg.terminals.get(&id).filter(|t| !t.parking && healthy(&st)) else { return };
            let Some(resume) = &t.resume else { return };
            (t.scope.clone(), resume.owners().collect::<Vec<_>>(), t.front)
        };
        let observations = owners
            .into_iter()
            .filter_map(|owner| {
                let gone = match platform::resume_process(owner.pid) {
                    ProcessState::Alive(p) => p.identity != owner,
                    ProcessState::Gone => true,
                    ProcessState::Unknown => return None,
                };
                Some((owner, gone))
            })
            .collect::<Vec<_>>();
        if observations.is_empty() {
            return;
        }
        let front = front.and_then(|leader| match platform::resume_process(leader as u32) {
            ProcessState::Alive(p) => Some(p.identity),
            _ => None,
        });
        let mut st = self.lock();
        if !healthy(&st) {
            return;
        }
        let Some(t) = st.reg.terminals.get_mut(&id).filter(|t| !t.parking && t.scope == scope) else { return };
        let Some(resume) = &mut t.resume else { return };
        let now = crate::runtime::now_ms();
        let mut next = resume.clone();
        let mut changed = false;
        for (owner, gone) in observations {
            changed |= next.check_exit(owner, gone, front, now);
        }
        if !changed {
            return;
        }
        let forgets = t.keep && next.owners().count() < resume.owners().count();
        if sure || !forgets {
            *resume = next;
            self.save(&st);
        } else if st.asking_resume.insert(id) {
            let core = self.clone();
            std::thread::spawn(move || {
                let shutdown = platform::ask_host_shutdown();
                let mut st = core.lock();
                st.asking_resume.remove(&id);
                if shutdown {
                    st.shutdown_told = Some(std::time::Instant::now());
                } else {
                    drop(st);
                    core.reconcile(id, true);
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{Action, Report};

    fn state() -> Resume {
        Resume {
            token: "private-token".into(),
            user: "user".into(),
            root: None,
            words: BTreeMap::new(),
            asked: None,
            stream: Stream::default(),
            launch: None,
            rearmed: false,
        }
    }

    fn asked(owner: Option<Identity>) -> Option<Asked> {
        let argv = vec!["asked-command".into()];
        Some(Asked { argv, cwd: None, direct: false, owner, owner_cwd: None, gone_since: None, key: None })
    }

    #[test]
    fn the_last_word_wins_between_a_client_and_the_program() {
        let mut s = state();
        let (agent, editor) = (owner(1, 1), owner(2, 2));
        let clear = |pid| Report { pid, time: 60, action: Some(Action::Clear) };
        assert!(set(&mut s, 10, 60, agent, &[]));
        s.ask(asked(Some(agent)));
        assert!(s.choice().is_none() && s.asked.is_some());
        assert!(!set(&mut s, 10, 60, agent, &[]), "a repeated older report is no newer word");
        assert!(s.apply(20, clear(2), 60, |_, _| None));
        assert!(s.asked.is_some(), "another program's clear is not about the client's process");
        assert!(set(&mut s, 30, 60, editor, &[agent]));
        assert!(s.asked.is_none() && s.choice().unwrap().owner == editor);
        s.ask(asked(None));
        assert!(s.apply(40, clear(1), 60, |_, _| None));
        assert!(s.asked.is_none() && s.choice().is_none());
        assert!(set(&mut s, 50, 60, agent, &[]));
        s.ask(None);
        assert!(s.choice().is_none(), "the client forgets a reported one too");
    }

    fn owner(pid: u32, start: u64) -> Identity {
        Identity { pid, start }
    }

    fn set(state: &mut Resume, offset: u64, time: u64, owner: Identity, ancestors: &[Identity]) -> bool {
        let action = Some(Action::Set { argv: vec!["private-command".into()], cwd: None });
        state.apply(offset, Report { pid: owner.pid, time, action }, 60, |_, _| Some((owner, ancestors.to_vec(), None)))
    }

    #[test]
    fn replay_preserves_the_last_word_and_related_owners_prefer_an_ancestor() {
        let mut s = state();
        let (parent, child, other) = (owner(1, 1), owner(2, 2), owner(3, 3));
        let clear = || Report { pid: 1, time: 60, action: Some(Action::Clear) };
        assert!(set(&mut s, 10, 60, parent, &[]));
        assert!(set(&mut s, 20, 60, child, &[parent]));
        assert_eq!(s.choice().unwrap().owner, parent);
        assert!(set(&mut s, 30, 60, other, &[]));
        assert_eq!(s.choice().unwrap().owner, other);
        assert!(s.apply(40, Report { pid: 3, time: 60, action: None }, 60, |_, _| None));
        assert_eq!(s.choice().unwrap().owner, parent);
        assert!(s.apply(50, clear(), 60, |_, _| None));
        assert!(!set(&mut s, 10, 60, parent, &[]), "the tail repeats an already consumed report");
        assert!(!s.apply(50, clear(), 60, |_, _| None), "it repeats the clear too");
        assert!(!set(&mut s, 60, 59, parent, &[]), "older time is ignored even when emitted later");
        assert_eq!(s.choice().unwrap().owner, child);
        let reused = owner(1, 70);
        assert!(set(&mut s, 70, 60, reused, &[]), "new reports in the same second still apply");
        assert!(set(&mut s, 80, 60, child, &[parent]));
        assert_eq!(s.choice().unwrap().owner, child, "a reused PID is not its ancestor");
    }

    #[test]
    fn owner_exit_gets_grace_and_rapid_loss_clears_rearmed_records() {
        let mut s = state();
        let owner = owner(1, 1);
        set(&mut s, 10, 60, owner, &[]);
        assert!(s.check_exit(owner, true, None, 60_000));
        assert!(!s.check_exit(owner, true, None, 61_999));
        assert!(s.choice().is_some(), "loss during the grace can resume");
        assert!(s.check_exit(owner, true, None, 62_000));
        assert!(s.choice().is_none());

        set(&mut s, 11, 60, owner, &[]);
        s.rearmed = true;
        s.lost(Some(60_000), 70_000, false);
        assert!(s.choice().is_some());
        s.lost(Some(60_000), 69_999, false);
        assert!(s.choice().is_none());
    }

    #[test]
    fn terminal_projection_never_serializes_resume_data() {
        let mut s = state();
        set(&mut s, 10, 60, owner(1, 1), &[]);
        let mut reg = crate::terminals::Registry::default();
        let id =
            reg.create(crate::terminals::NewTerminal { argv: vec!["sh".into()], ..Default::default() }, 0).unwrap();
        reg.terminals.get_mut(&id).unwrap().resume = Some(s);
        let saved = serde_json::to_string(&reg).unwrap();
        let reg: crate::terminals::Registry = serde_json::from_str(&saved).unwrap();
        assert!(saved.contains("private-token") && saved.contains("private-command"));
        let t = &reg.terminals[&id];
        assert!(!format!("{t:?}").contains("private-token"));
        let public = serde_json::to_string(&crate::terminals::Public(t.clone())).unwrap();
        assert!(!public.contains("resume") && !public.contains("private-command") && !public.contains("private-token"));
    }
}
