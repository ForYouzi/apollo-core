//! What a hook says about the agent in a terminal: its status, and what to start again.

use super::*;
use crate::status::Status;

fn live(t: &Terminal) -> Result<(), RpcError> {
    if t.is_live() {
        return Ok(());
    }
    let hint = format!("read what it left: apc read {}", t.address);
    Err(RpcError::new("finished", format!("{} has finished", t.address), hint))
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
        let mut st = core.lock();
        let t = st.reg.terminals.get_mut(&id).expect("resolved");
        live(t)?;
        let private = crate::platform::secure_state_dir(&core.paths.state).is_ok();
        match (&mut t.resume, p.argv) {
            (Some(resume), Some(argv)) if private => {
                let direct = p.how == ResumeHow::Direct;
                let command = resume.command(argv, p.cwd, direct, p.pid).map_err(RpcError::invalid_params)?;
                resume.ask(Some(command));
            }
            (Some(resume), None) => resume.ask(None),
            (None, None) => {}
            _ => {
                return Err(RpcError::new(
                    "unavailable",
                    "this core can't keep a command to resume",
                    "it must run as an ordinary user whose state folder nobody else can open; see core.log",
                ));
            }
        }
        core.save(&st);
    }
    let result = record(core, id).map(Public);
    core.flush_saved().await?;
    result
}
