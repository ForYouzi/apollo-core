//! What a hook says about the agent in a terminal: its status, and what to start again.

use super::*;
use crate::status::Status;
use schemars::JsonSchema;
use serde::Deserialize;

#[derive(Clone, Copy, Default, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ResumeHow {
    /// A shell runs it, and is there when it ends.
    #[default]
    Shell,
    /// The program itself: the terminal finishes with it.
    Direct,
}

#[derive(Deserialize, JsonSchema)]
#[schemars(extend("required" = ["terminal", "argv"]))] // a null argv must be said
pub struct ResumeParams {
    /// The terminal: `t7`, a name, or `machine/t7`.
    pub terminal: String,
    /// Program and arguments, run as given; null forgets what was set or reported.
    #[serde(deserialize_with = "Option::deserialize")]
    pub argv: Option<Vec<String>>,
    /// Folder to start it in, absolute (default: where `pid` ran, else the terminal's last folder).
    /// If it is gone at recovery, the terminal waits until it is back.
    pub cwd: Option<String>,
    #[serde(default)]
    pub how: ResumeHow,
    /// The process it is for, running in this terminal: once that has ended, the command is
    /// forgotten, so a program that was closed isn't started again.
    pub pid: Option<u32>,
    /// What it brings back, at most 256 bytes, in a client's own words (`claude/<conversation>`): one
    /// terminal at most has a command with this key. Setting it takes it from the one that had it.
    pub key: Option<String>,
}

fn live(t: &Terminal) -> Result<(), RpcError> {
    if t.is_live() {
        return Ok(());
    }
    let hint = format!("read what it left: apc read {}", t.address);
    Err(RpcError::new("finished", format!("{} has finished", t.called()), hint))
}

/// The report as a program would print it, read by the parser that reads those: one set of rules.
fn parsed(p: &ReportParams) -> Option<ghostty_vt::StatusReport> {
    let text = |s: &Option<String>| s.clone().unwrap_or_default();
    let id = text(&p.id);
    let said = Status {
        state: word(&p.state),
        kind: p.kind.map(|kind| word(&kind)),
        progress: p.progress,
        app: text(&p.app),
        title: text(&p.title),
        msg: text(&p.message),
    };
    let mut parser = ghostty_vt::Terminal::new(1, 1, 0);
    parser.write(said.encode(&id).as_bytes());
    let report = parser.take_status_reports().pop()?;
    // Anything it dropped or read differently was not valid.
    let same = report.state == said.state
        && report.id == id
        && report.app == said.app
        && report.title == said.title
        && report.message == said.msg;
    same.then_some(report)
}

pub(super) async fn terminal_report(core: Ctx<'_>, p: ReportParams) -> Result<ReportResult, RpcError> {
    if p.source.as_deref().is_some_and(|name| !crate::addr::plain(name, 64)) {
        return Err(RpcError::invalid_params("source is 1-64 of a-z 0-9 - _ ."));
    }
    if p.source.as_deref() == Some(crate::status::PROGRAM) {
        return Err(RpcError::invalid_params("terminal is what the program itself said: name your source otherwise"));
    }
    let report = parsed(&p).filter(|_| p.progress.is_none_or(|n| n <= 100)).ok_or_else(|| {
        RpcError::invalid_params(
            "not a valid report: id is up to 8 names joined by / (128 bytes), a name and app are 1-32 of \
             A-Z a-z 0-9 _ . + -, title at most 192 bytes, message at most 2048, both on one line, progress 0-100",
        )
    })?;
    let source = crate::status::Source { name: p.source, seq: p.seq, weak: p.weak };
    let id = resolve(core, &p.terminal)?;
    let known = |st: &crate::runtime::State| {
        let t = st.reg.terminals.get(&id).ok_or_else(|| RpcError::new("not_found", "terminal removed", ""))?;
        live(t)?;
        t.check_program()?;
        Ok::<_, RpcError>(crate::foreground::unsure(t))
    };
    let unsure = known(&core.lock())?;
    if unsure {
        core.look_in_front(id).await;
    }
    let applied = {
        let mut st = core.lock();
        known(&st)?;
        core.report_status(&mut st, id, &[report], Some(&source))
    };
    let result = record(core, id).map(|t| ReportResult { applied, terminal: Public(t) });
    core.flush_observed().await?;
    result
}

pub(super) async fn terminal_resume(core: Ctx<'_>, p: ResumeParams) -> Result<Public, RpcError> {
    let id = resolve(core, &p.terminal)?;
    {
        if p.key.as_ref().is_some_and(|key| key.is_empty() || key.len() > 256 || key.contains(char::is_control)) {
            return Err(RpcError::invalid_params("key: 1 to 256 bytes, no control characters"));
        }
        let mut st = core.lock();
        let t = st.reg.terminals.get_mut(&id).expect("resolved");
        live(t)?;
        let private = crate::platform::secure_state_dir(&core.paths.state).is_ok();
        let asked = match (&t.resume, p.argv) {
            (Some(resume), Some(argv)) if private => {
                let direct = p.how == ResumeHow::Direct;
                let mut asked = resume.command(argv, p.cwd, direct, p.pid).map_err(RpcError::invalid_params)?;
                asked.key = p.key;
                Some(asked)
            }
            (Some(resume), None) => {
                p.pid.map(|pid| resume.may_forget(pid)).transpose().map_err(RpcError::invalid_params)?;
                None
            }
            (None, None) => None,
            _ => {
                return Err(RpcError::new(
                    "unavailable",
                    "this core can't keep a command to resume",
                    "it must run as an ordinary user whose state folder nobody else can open; see core.log",
                ));
            }
        };
        t.resumes().flatten().for_each(|resume| resume.ask(asked.clone()));
        let mut changed = vec![id];
        if let Some(key) = asked.and_then(|asked| asked.key) {
            let st = &mut *st;
            let others = st.reg.terminals.iter_mut().filter(|(other, _)| **other != id).map(|(_, t)| t);
            // Also one that a shutdown may have ended, which comes back as it was before.
            for t in others.chain(st.just_ended.iter_mut().map(|(_, t)| t)) {
                let other = t.id();
                let theirs =
                    |r: &&mut crate::resume::Resume| r.asked.as_ref().is_some_and(|a| a.key.as_ref() == Some(&key));
                for resume in t.resumes().flatten().filter(theirs) {
                    resume.asked = None;
                    changed.push(other);
                }
            }
        }
        for id in changed {
            core.look_for_folder(&mut st, id);
        }
        core.save(&st);
    }
    let result = record(core, id).map(Public);
    core.flush_saved().await?;
    result
}
