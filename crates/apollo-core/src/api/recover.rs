//! What a client decides about a kept terminal: whether it comes back by itself, when and as what.

use super::*;
use crate::kept::{ByHand, Usual};
use crate::terminals::Recovery;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering;

#[derive(clap::Args, Serialize, Deserialize, JsonSchema)]
pub struct KeepParams {
    /// The terminal: `t7`, a name, or `machine/t7`.
    pub terminal: String,
    /// Keep this live terminal after loss. Existing streams end with the loss reason; reattach after `restarted`.
    /// Left out: as it was.
    #[arg(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep: Option<bool>,
    /// Don't keep it any more.
    #[arg(long)]
    #[serde(skip)]
    #[schemars(skip)]
    pub off: bool,
    /// After a loss, core starts it again (auto), or it waits for terminal.recover (manual).
    /// Left out: as it was.
    #[arg(long)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<Recovery>,
    /// Whether it goes on when its parent's program ends. Says nothing about recovery.
    /// Left out: as it was.
    #[arg(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outlive_parent: Option<bool>,
}

#[derive(clap::Args, Serialize, Deserialize, JsonSchema)]
pub struct RecoverParams {
    /// The terminal: `t7`, a name, or `machine/t7`.
    pub terminal: String,
    /// Program and arguments (default: its resume command if it has one, else that machine's shell).
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub argv: Vec<String>,
    /// A shell line instead of argv, as in `terminal.run`.
    #[arg(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
    /// Folder to start in, absolute on that machine; never another one (default: its last folder, or
    /// where that is gone the one it started in, else home).
    #[arg(long)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Set on top of the environment it was run with, key=value (repeatable). Later recoveries have it too.
    #[arg(long = "env", value_name = "K=V")]
    #[serde(default, with = "label_map")]
    #[schemars(with = "BTreeMap<String, String>")]
    pub env: Vec<Label>,
    /// Show its old screen above (default: `restore_screen` in that machine's config).
    #[arg(long, value_name = "true|false")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen: Option<bool>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct ParkParams {
    /// Kept terminals of one machine: `t7`, names, or all `machine/t7`.
    pub terminals: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct ParkResult {
    /// Each as it is now: `waiting`, unless its program could not be ended.
    pub terminals: Vec<Public>,
}

pub(super) async fn terminal_keep(core: Ctx<'_>, p: KeepParams) -> Result<Public, RpcError> {
    if p.keep.is_none() && p.recovery.is_none() && p.outlive_parent.is_none() {
        return Err(RpcError::invalid_params("give keep, recovery or outlive_parent"));
    }
    let id = resolve(core, &p.terminal)?;
    {
        let mut st = core.lock();
        let t = st.reg.terminals.get_mut(&id).expect("resolved");
        if !t.is_live() {
            return Err(RpcError::invalid_params("only live terminals can be kept"));
        }
        if p.outlive_parent == Some(true) && st.killing.contains(&id) {
            let message = format!("{} is being ended already", crate::terminals::address(id));
            return Err(RpcError::new("refused", message, "start it again with outlive_parent"));
        }
        let t = st.reg.terminals.get_mut(&id).expect("resolved");
        // Of a lost one, also while it is being recovered, it is the last screen.
        let runs = t.holder.is_some() && t.before.is_none();
        if p.keep == Some(false) {
            core.forget_live_screen(&mut st, id);
            core.screens_due.notify_one();
            if runs {
                let _ = core.forget_saved_screen(id);
            }
        }
        let t = st.reg.terminals.get_mut(&id).expect("resolved");
        t.keep = p.keep.unwrap_or(t.keep);
        let was = t.recovery;
        t.recovery = p.recovery.unwrap_or(was);
        if let Some(outlive) = p.outlive_parent {
            t.die_with_parent = t.parent.is_some() && !outlive;
        }
        let lost = (!t.keep && t.holder.is_none()).then(|| t.reason.clone().unwrap_or_else(|| "holder_lost".into()));
        let folder = t.missing_folder.is_some();
        match t.recovery {
            Recovery::Manual if t.is_lost() => (t.waiting, t.missing_folder) = (true, None),
            // Parked: only the next start of core brings it back.
            Recovery::Auto if was == Recovery::Manual && t.reason.as_deref() != Some("parked") => {
                (t.waiting, t.missing_folder) = (false, None);
                if let Some(before) = &mut t.before {
                    before.waiting = false; // if the recovery on its way fails
                }
            }
            _ => {}
        }
        if folder && st.reg.terminals[&id].missing_folder.is_none() {
            let waiting = st.reg.terminals[&id].waiting;
            core.emit(&mut st, "waiting", id, json!({"waiting": waiting}));
        }
        let t = &st.reg.terminals[&id];
        let now =
            json!({"keep": t.keep, "recovery": t.recovery, "waiting": t.waiting, "die_with_parent": t.die_with_parent});
        core.emit(&mut st, "keep", id, now);
        if let Some(reason) = lost {
            core.record_finish(&mut st, id, proto::Exit { code: None, signal: None }, &reason);
            core.changed.notify_waiters();
        }
        core.save(&st);
    }
    let result = record(core, id).map(Public);
    core.flush_saved().await?;
    result
}

/// Whether `terminal.recover` may start it now.
fn waits(st: &crate::runtime::State, id: u32) -> Result<(), RpcError> {
    let t = st.reg.terminals.get(&id).ok_or_else(|| removed(id))?;
    let refused = |why: &str, hint: &str| Err(RpcError::new("refused", format!("{} {why}", t.address), hint));
    if !t.is_live() {
        let hint = format!("read what it left: apc read {}", t.address);
        return Err(RpcError::new("finished", format!("{} has finished", t.address), hint));
    }
    match (t.waiting, t.pid, &t.holder) {
        (true, ..) => Ok(()),
        (_, Some(_), _) => refused("has a program", "it is only started again after that is gone"),
        (_, None, Some(_)) => refused("is being started already", "wait for its restarted event"),
        (_, None, None) => refused("is started again by core", "to do it yourself: terminal.keep with recovery manual"),
    }
}

pub(super) async fn terminal_recover(core: Ctx<'_>, p: RecoverParams) -> Result<Public, RpcError> {
    let id = resolve(core, &p.terminal)?;
    let argv = match (p.line, p.argv) {
        (None, argv) => Some(argv).filter(|argv| !argv.is_empty()),
        (Some(line), argv) if argv.is_empty() => Some(crate::platform::shell_line(&line)),
        _ => return Err(RpcError::invalid_params("give argv or line, not both")),
    };
    let as_it_says = argv.is_none() && p.cwd.is_none();
    let its_folder = |t: &crate::terminals::Terminal| match t.folder_gone().filter(|_| as_it_says) {
        Some(folder) => Err(no_folder(&folder)),
        None => Ok(()),
    };
    // Every start gives the terminal a new scope: with another one than now, somebody else's program
    // came and went meanwhile, and what it waits for is no longer what this caller saw.
    let scope = {
        let st = core.lock();
        waits(&st, id)?;
        its_folder(&st.reg.terminals[&id])?;
        st.reg.terminals[&id].scope.clone()
    };
    if let Some(cwd) = p.cwd.clone() {
        if !std::path::Path::new(&cwd).is_absolute() {
            return Err(RpcError::invalid_params(format!("cwd must be an absolute path, not {cwd:?}")));
        }
        blocking(move || folder_is_there(&cwd)).await?;
    }
    let settings = crate::config::load(&core.paths.config)?;
    let shell = if argv.is_none() { settings.shell()? } else { Vec::new() };
    let screen = p.screen.or(settings.restore_screen).unwrap_or(false);
    let by_hand = ByHand { argv, cwd: p.cwd, env: labels(&p.env) };
    let started = {
        // What the lost holder left must be gone first, as when core does it.
        let sweeping = || core.sweeps.load(Ordering::SeqCst) != 0;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
        while sweeping() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        core.ensure_holder().await.map_err(no_holder)?;
        let env = core.program_env().await;
        let usual = Usual { shell: &shell, env: &env, restore_screen: screen };
        // Read and rebuilt without the lock, as when core does it.
        let losing = {
            let st = core.lock();
            waits(&st, id)?;
            if screen { core.losing(&st, &[id]).pop() } else { None }
        };
        let reading = core.core.clone();
        let lost = blocking(move || Ok(losing.map(|losing| reading.lost_screen(&losing)))).await?;
        let mut st = core.lock();
        not_stopping(&st)?;
        let ending = core.restart.load(Ordering::SeqCst) || crate::platform::host_shutdown_in_progress();
        if ending || sweeping() {
            let why = if ending { "the core is stopping or restarting" } else { "lost programs are still being ended" };
            return Err(RpcError::new("unavailable", why, "nothing was started; try again in a moment"));
        }
        waits(&st, id)?;
        if st.reg.terminals[&id].scope != scope {
            let message = format!("{} was started by another call meanwhile", crate::terminals::address(id));
            return Err(RpcError::new("refused", message, "it waits again; look at it before starting it once more"));
        }
        its_folder(&st.reg.terminals[&id])?;
        if !core.claim(&mut st, id, &usual, lost, Some(by_hand)) {
            return Err(no_holder("it disconnected"));
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        st.pending.insert(id, tx);
        rx
    };
    let result = match tokio::time::timeout(spawn_timeout(), started).await {
        Ok(Ok(started)) => started,
        _ => Err(proto::SpawnFailed::uncertain("the holder did not answer")),
    };
    core.flush_saved().await?;
    result.map(Public).map_err(not_started)
}

fn folder_is_there(cwd: &str) -> Result<(), RpcError> {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    match std::fs::metadata(cwd) {
        Err(e) if !matches!(e.kind(), NotFound | NotADirectory) => Ok(()), // its start says what is wrong
        Ok(folder) if folder.is_dir() => Ok(()),
        _ => Err(no_folder(cwd)),
    }
}

fn no_folder(folder: &str) -> RpcError {
    not_started(proto::SpawnFailed::new(format!("no folder {folder:?}"), proto::Cause::NoFolder))
}

pub(super) async fn terminal_park(core: Ctx<'_>, p: ParkParams) -> Result<ParkResult, RpcError> {
    let ids = p.terminals.iter().map(|t| resolve(core, t)).collect::<Result<std::collections::BTreeSet<_>, _>>()?;
    if ids.is_empty() {
        return Err(RpcError::invalid_params("name at least one terminal"));
    }
    {
        let mut st = core.lock();
        not_stopping(&st)?;
        for id in &ids {
            let t = st.reg.terminals.get(id).ok_or_else(|| removed(*id))?;
            let refused = |why: &str, hint: String| Err(RpcError::new("refused", format!("{} {why}", t.address), hint));
            if !t.is_live() {
                return refused("has finished", format!("read what it left: apc read {}", t.address));
            }
            if !t.keep {
                return refused("isn't kept: ending it would lose it", format!("apc keep {}", t.address));
            }
            if t.pid.is_none() && t.holder.is_some() {
                return refused("is being started", "try again once it has".into());
            }
        }
        for id in &ids {
            st.unparking.remove(id);
            let t = st.reg.terminals.get_mut(id).expect("checked");
            if t.waiting && t.missing_folder.is_none() && t.reason.as_deref() == Some("parked") {
                continue;
            }
            t.parking = true;
            if t.pid.is_none() {
                let last = proto::Exit { code: t.exit_code, signal: t.signal };
                core.record_finish(&mut st, *id, last, "parked");
            }
        }
        core.save(&st);
    }
    // To its end even if the caller goes away. What is to happen is saved first: after a crash the
    // next core goes on with it, and takes no end meanwhile for the end of the terminal.
    let (parking, all) = (core.core.clone(), ids.clone());
    let done = tokio::spawn(async move {
        let saved = parking.flush_saved().await;
        let mut left = Vec::new();
        {
            let mut st = parking.lock();
            for t in st.reg.terminals.values_mut().filter(|t| all.contains(&t.id()) && t.parking) {
                t.parking = saved.is_ok();
                left.push(t.id());
            }
            parking.save(&st);
        }
        saved?;
        if !left.is_empty() {
            parking.kill(&left).await;
        }
        Ok(())
    });
    done.await.map_err(|e| RpcError::internal(e.to_string()))??;
    let terminals = ids.into_iter().filter_map(|id| record(core, id).ok()).map(Public).collect();
    core.flush_saved().await?;
    Ok(ParkResult { terminals })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_helper_already_being_ended_cannot_be_told_to_outlive_its_parent() {
        let (core, root) = crate::runtime::tests::test_core();
        let id = {
            let mut st = core.lock();
            let parent = st.reg.create(NewTerminal { argv: vec!["sh".into()], ..Default::default() }, 0).unwrap();
            let parent = Some(crate::terminals::address(parent));
            let new = NewTerminal { argv: vec!["sh".into()], parent, die_with_parent: true, ..Default::default() };
            let id = st.reg.create(new, 0).unwrap();
            st.reg.terminals.get_mut(&id).unwrap().holder = Some("fake".into());
            st.killing.insert(id);
            id
        };
        let call = Call { core: &core, conn: None, peer: None, plain: None, can_wait: false };
        let keep = |params: serde_json::Value| dispatch(&call, "terminal.keep", params);
        let t = crate::terminals::address(id);
        let refused = keep(json!({"terminal": t, "keep": true, "outlive_parent": true})).await.unwrap_err();
        assert_eq!(refused.kind, "refused");
        let was = core.lock().reg.terminals[&id].clone();
        assert_eq!((was.keep, was.die_with_parent), (false, true), "nothing changed");
        core.lock().killing.clear();
        assert_eq!(keep(json!({"terminal": t, "outlive_parent": true})).await.unwrap()["die_with_parent"], false);
        drop(core);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A manual terminal without a program, and a holder that never answers.
    fn waiting() -> (std::sync::Arc<crate::runtime::Core>, std::path::PathBuf, u32) {
        let (core, root) = crate::runtime::tests::test_core();
        std::fs::write(&core.paths.config, "shell = ['/bin/sh']\nrestore_screen = true").unwrap();
        let id = {
            let mut st = core.lock();
            st.holders.push(crate::runtime::Link::fake("fake").0);
            let argv = vec!["sh".into()];
            let id =
                st.reg.create(NewTerminal { argv, keep: true, cols: 80, rows: 24, ..Default::default() }, 0).unwrap();
            let t = st.reg.terminals.get_mut(&id).unwrap();
            (t.recovery, t.waiting, t.reason) = (Recovery::Manual, true, Some("holder_lost".into()));
            id
        };
        (core, root, id)
    }

    fn ends(core: &crate::runtime::Core, id: u32, reason: &str) {
        core.record_finish(&mut core.lock(), id, proto::Exit { code: None, signal: None }, reason);
    }

    #[tokio::test]
    async fn a_recovery_does_not_start_a_second_program_when_another_ones_came_and_went_meanwhile() {
        let (core, root, id) = waiting();
        let call = Call { core: &core, conn: None, peer: None, plain: None, can_wait: false };
        core.sweeps.store(1, Ordering::SeqCst); // the first is held up
        let first = dispatch(&call, "terminal.recover", json!({"terminal": crate::terminals::address(id)}));
        let second = async {
            tokio::task::yield_now().await;
            let usual = Usual { shell: &["sh".into()], env: &Default::default(), restore_screen: false };
            let by_hand = ByHand { argv: None, cwd: None, env: Default::default() };
            assert!(core.claim(&mut core.lock(), id, &usual, None, Some(by_hand)));
            core.spawn_result(&mut core.lock(), "fake", id, Ok(1));
            ends(&core, id, "signaled");
            assert!(core.lock().reg.terminals[&id].waiting);
            core.sweeps.store(0, Ordering::SeqCst);
        };
        let (first, ()) = tokio::join!(first, second);
        let error = first.unwrap_err();
        assert_eq!(error.kind, "refused", "{}", error.message);
        assert!(core.lock().reg.terminals[&id].waiting);
        drop(core);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn what_a_parked_terminal_may_have_left_is_known_until_it_has_a_program_again() {
        let (core, root, id) = waiting();
        let park = |reason| {
            core.lock().reg.terminals.get_mut(&id).unwrap().parking = true;
            ends(&core, id, reason);
            let st = core.lock();
            assert_eq!(st.reg.terminals[&id].reason.as_deref(), Some("parked"));
            st.reg.terminals[&id].leaves_programs()
        };
        assert!(park("parked"), "its holder was lost before that");
        assert!(park("parked"), "and once more");
        let usual = Usual { shell: &["sh".into()], env: &Default::default(), restore_screen: false };
        assert!(core.claim(&mut core.lock(), id, &usual, None, None));
        assert!(!park("exited"), "as after any normal end, what left the terminal may stay");
        drop(core);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn a_read_is_complete_only_with_the_screen_saved_at_the_end() {
        let (core, root, id) = waiting();
        let call = Call { core: &core, conn: None, peer: None, plain: None, can_wait: false };
        let read = || dispatch(&call, "terminal.read", json!({"terminal": crate::terminals::address(id)}));
        let screen = |text: &str| {
            let mut screen = ghostty_vt::Terminal::new(80, 24, 0);
            screen.write(text.as_bytes());
            screen
        };
        // Built for a start that failed: maybe out of a file saved while the program ran.
        core.lock().screens.insert(id, screen("tried"));
        let r = read().await.unwrap();
        assert_eq!((&r["text"], &r["complete"]), (&json!("tried"), &json!(false)));
        core.lock().reg.terminals.get_mut(&id).unwrap().holder = Some("fake".into());
        assert_eq!(read().await.unwrap()["complete"], true, "of a program that runs");
        ends(&core, id, "holder_lost");
        assert_eq!(read().await.unwrap()["complete"], true);
        drop(core);
        std::fs::remove_dir_all(root).unwrap();
    }
}
