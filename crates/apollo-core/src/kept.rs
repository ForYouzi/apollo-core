//! Lost kept terminals stay live without a holder until recovery starts.
use crate::holder_proto as proto;
use crate::logs::{self, Level, failing};
use crate::runtime::screens::{Lost, mark};
use crate::runtime::{Core, State, now_ms};
use crate::terminals::{KEEP_RETRY_MS, Recovery, Terminal};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Between two programs that core brings back to where they were.
const BETWEEN_RESUMES: std::time::Duration = std::time::Duration::from_millis(100);

/// Milliseconds until a holder is tried again after so many failures: a second at first, a minute at most.
fn between_holders(failed: u32) -> u64 {
    1000 * 2u64.pow(failed.min(6)).min(60)
}

impl Terminal {
    pub(crate) fn schedule_restart(&mut self, now: u64) {
        let stable = self.program_started_ms.is_some_and(|at| now.saturating_sub(at) >= 10_000);
        self.restart_delay_ms = if stable {
            KEEP_RETRY_MS
        } else {
            match self.restart_delay_ms {
                0 => KEEP_RETRY_MS,
                KEEP_RETRY_MS => 3000,
                3000 => 6000,
                6000 => 12_000,
                12_000 => 30_000,
                _ => 60_000,
            }
        };
        self.restart_after_ms = now + self.restart_delay_ms;
        self.program_started_ms = None;
    }
}

/// Under what the lost program left on screen, so it isn't taken for something still running.
const RESTORED: &[u8] = b"\x1b[0m\r\n\x1b[2m-- the program above ended; this is a new shell --\x1b[0m\r\n";
const RESUMING: &[u8] = b"\x1b[0m\r\n\x1b[2m-- the program above ended; starting it again --\x1b[0m\r\n";
const ENDED: &[u8] = b"\x1b[0m\r\n\x1b[2m-- the program above ended --\x1b[0m\r\n";

/// What `terminal.recover` said; the rest is as core does it by itself.
pub(crate) struct ByHand {
    pub argv: Option<Vec<String>>,
    pub cwd: Option<String>,
    pub env: BTreeMap<String, String>,
}

/// What core starts any lost terminal with.
pub(crate) struct Usual<'a> {
    pub shell: &'a [String],
    pub env: &'a BTreeMap<String, String>,
    pub restore_screen: bool,
}

impl Core {
    /// The program of a `terminal.recover` never ran: whether the terminal is as before, and stays.
    /// `sweep`: some of it may be running, its holder can't say.
    pub(crate) fn unclaim(&self, st: &mut State, id: u32, sweep: bool) -> bool {
        let Some(t) = st.reg.terminals.get_mut(&id).filter(|t| t.before.is_some()) else { return false };
        let launch = t.resume.as_mut().and_then(|resume| resume.launch.take());
        crate::resume::remove_launch(&self.paths.state, launch.as_deref());
        t.unclaim();
        if sweep {
            self.sweep_in_background(t.scope.clone().into_iter().collect());
        }
        let (waiting, folder) = (t.waiting, t.missing_folder.clone());
        let stays = t.keep && !st.killing.contains(&id);
        if let Some(old) = st.set_aside.remove(&id) {
            st.screens.remove(&id);
            st.screens.extend(old.map(|screen| (id, screen)));
        }
        if stays && waiting {
            let mut told = json!({"waiting": true});
            if let Some(folder) = folder {
                told["missing_folder"] = folder.into();
            }
            self.emit(st, "waiting", id, told);
        }
        stays
    }

    pub(crate) fn spawn_failed(&self, st: &mut State, id: u32) {
        if self.unclaim(st, id, false) {
            self.save(st);
            self.changed.notify_waiters();
            return;
        }
        let t = st.reg.terminals.get_mut(&id).expect("failed spawn");
        // What a client set stays for the next try.
        if let Some(resume) = &mut t.resume {
            crate::resume::remove_launch(&self.paths.state, resume.launch.take().as_deref());
        }
        t.holder = None;
        t.pid = None;
        if st.killing.contains(&id) || !t.keep || t.reason.as_deref().is_none_or(|r| r == "spawn_pending") {
            let reason = t.reason.clone().filter(|r| r != "spawn_pending").unwrap_or_else(|| "holder_lost".into());
            self.record_finish(st, id, proto::Exit { code: None, signal: None }, &reason);
        } else if t.recovery == Recovery::Manual {
            t.waiting = true;
            self.emit(st, "waiting", id, json!({"waiting": true}));
        } else {
            t.schedule_restart(now_ms());
        }
        self.save(st);
        self.changed.notify_waiters();
    }

    pub(crate) async fn recover_kept(self: Arc<Self>, startup: bool) {
        if startup {
            let unfinished: Vec<u32> = self.lock().unparking.iter().copied().collect();
            if !unfinished.is_empty() {
                self.kill(&unfinished).await;
            }
        }
        self.folders_back().await;
        let pending = self.lock().reg.terminals.values().any(Terminal::comes_back);
        if !pending || crate::platform::host_shutdown_in_progress() {
            return;
        }
        if self.sweeps.load(Ordering::SeqCst) != 0 || self.lock().stopping || self.restart.load(Ordering::SeqCst) {
            return;
        }
        let due = |st: &crate::runtime::State| -> Vec<u32> {
            let due = |t: &&Terminal| t.comes_back() && (startup || t.restart_after_ms <= now_ms());
            st.reg.terminals.values().filter(due).map(|t| t.id()).collect()
        };
        // What the shutdown ended waits for the next start.
        let some_due = !due(&self.lock()).is_empty();
        if some_due && tokio::task::spawn_blocking(crate::platform::ask_host_shutdown).await.unwrap_or(false) {
            return;
        }
        let waiting = || {
            let st = self.lock();
            logs::several(st.reg.terminals.values().filter(|t| t.comes_back()).map(logs::terminal))
        };
        let again_at = self.holder_failed.lock().unwrap_or_else(|p| p.into_inner()).1;
        if !startup && now_ms() < again_at && self.lock().current().is_none() {
            return;
        }
        if let Err(e) = self.ensure_holder().await {
            // A program that was replaced under a running core can't start one until core restarts.
            let mut failed = self.holder_failed.lock().unwrap_or_else(|p| p.into_inner());
            *failed = (failed.0 + 1, now_ms() + between_holders(failed.0));
            let text = format_args!("kept terminals wait: {}; no holder can be started: {e}", waiting());
            failing("kept: holder", Level::Error, text);
            return;
        }
        *self.holder_failed.lock().unwrap_or_else(|p| p.into_inner()) = (0, 0);
        logs::ended("kept: holder");
        let settings = crate::config::read(&self.paths.config).map_err(|wrong| wrong.known);
        let (shell, restore_screen) = match settings.and_then(|settings| {
            let shell = settings.shell().map_err(|_| "shell names no program".to_string())?;
            Ok((shell, settings.restore_screen.unwrap_or(false)))
        }) {
            Ok(settings) => settings,
            Err(why) => {
                let text = format_args!("kept terminals wait: {}; the config is wrong: {why}", waiting());
                failing("kept: shell", Level::Error, text);
                return;
            }
        };
        logs::ended("kept: shell");
        let base_env = self.program_env().await;
        // Read and rebuilt without the lock: that can be a hundred megabytes.
        let (ids, losing) = {
            let st = self.lock();
            let ids = due(&st);
            let losing = if restore_screen { self.losing(&st, &ids) } else { Vec::new() };
            (ids, losing)
        };
        let core = self.clone();
        let lost = move || losing.iter().map(|losing| (losing.id, core.lost_screen(losing))).collect();
        let mut lost: std::collections::HashMap<u32, Lost> =
            tokio::task::spawn_blocking(lost).await.unwrap_or_default();
        let usual = Usual { shell: &shell, env: &base_env, restore_screen };
        for id in ids {
            let resumes = {
                let mut st = self.lock();
                if st.stopping
                    || self.restart.load(Ordering::SeqCst)
                    || self.sweeps.load(Ordering::SeqCst) != 0
                    || crate::platform::host_shutdown_in_progress()
                {
                    return;
                }
                if !due(&st).contains(&id) {
                    continue;
                }
                let resume = st.reg.terminals[&id].resume.as_ref();
                if let Some(folder) = st.reg.terminals[&id].folder_gone() {
                    let t = st.reg.terminals.get_mut(&id).expect("due");
                    logs::info!("{} waits: the folder of its command is gone", logs::terminal(t));
                    (t.waiting, t.missing_folder) = (true, Some(folder.clone()));
                    self.emit(&mut st, "waiting", id, json!({"waiting": true, "missing_folder": folder}));
                    self.save(&st);
                    continue;
                }
                let resumes = resume.is_some_and(crate::resume::Resume::has_command);
                if !self.claim(&mut st, id, &usual, lost.remove(&id), None) {
                    return;
                }
                resumes
            };
            // Twenty agents that load their conversations at the same moment would stall the machine.
            if resumes {
                tokio::time::sleep(BETWEEN_RESUMES).await;
            }
        }
    }

    /// What waits for its folder is due again once that is there.
    async fn folders_back(&self) {
        let missing = |t: &Terminal| t.missing_folder.clone().filter(|_| t.is_lost());
        let all: Vec<_> = self.lock().reg.terminals.values().filter_map(|t| Some((t.id(), missing(t)?))).collect();
        if all.is_empty() {
            return;
        }
        let there = move || all.into_iter().filter(|(_, dir)| std::path::Path::new(dir).is_dir()).collect::<Vec<_>>();
        for (id, folder) in tokio::task::spawn_blocking(there).await.unwrap_or_default() {
            let mut st = self.lock();
            if st.reg.terminals.get(&id).and_then(missing).as_ref() == Some(&folder) {
                self.look_for_folder(&mut st, id);
                self.save(&st);
            }
        }
    }

    /// One that waits for a folder is started again, or waits for the folder of its command now.
    pub(crate) fn look_for_folder(&self, st: &mut State, id: u32) {
        if let Some(t) = st.reg.terminals.get_mut(&id).filter(|t| t.missing_folder.is_some()) {
            (t.waiting, t.missing_folder) = (false, None);
            self.emit(st, "waiting", id, json!({"waiting": false}));
        }
    }

    /// Starts a lost terminal again. False: no holder takes it, and nothing changed. By hand it can
    /// be taken back until the program runs: until then nothing of the old screen is given up.
    pub(crate) fn claim(
        &self,
        st: &mut State,
        id: u32,
        &Usual { shell, env: base_env, restore_screen }: &Usual<'_>,
        lost: Option<Lost>,
        by_hand: Option<ByHand>,
    ) -> bool {
        let Some(instance) = st.current().map(|holder| holder.instance.clone()) else { return false };
        let t = st.reg.terminals.get_mut(&id).expect("lost");
        t.before = by_hand.is_some().then(|| Box::new(t.clone()));
        let hand = by_hand.is_some();
        let (given, folder) = match by_hand {
            Some(ByHand { argv, cwd, env }) => {
                crate::platform::merge_env(&mut t.restart_env, env);
                (argv, cwd)
            }
            None => (None, None),
        };
        let env = crate::api::child_env(base_env.clone(), &t.unset_env, t.restart_env.clone());
        t.identity = crate::api::terminal_identity(&env);
        let chosen = folder.is_some();
        if chosen {
            t.last_cwd = None;
        }
        let is_dir = |dir: &&String| std::path::Path::new(dir).is_dir();
        let cwd = folder
            .or_else(|| t.last_cwd.as_ref().filter(is_dir).or(Some(&t.cwd).filter(is_dir)).cloned())
            .or_else(|| env.get("HOME").or_else(|| env.get("USERPROFILE")).cloned())
            .unwrap_or_else(|| "/".into());
        let mut resume = crate::resume::Resume::new(&self.paths.state);
        let old = t.resume.take().filter(|_| resume.is_some());
        let attempt = old
            .as_ref()
            .filter(|_| given.is_none())
            .and_then(|old| old.prepare(&self.paths.state, id, shell, &cwd, chosen));
        let divider = match (&attempt, &given) {
            (Some(_), _) => RESUMING,
            (None, Some(_)) => ENDED,
            (None, None) => RESTORED,
        };
        let command = given.unwrap_or_else(|| shell.to_vec());
        let (launch, argv, cwd) = match attempt {
            Some((file, argv, cwd)) => (Some(file), argv, cwd),
            None => (None, command.clone(), cwd),
        };
        let resuming = launch.is_some();
        let (env, scope) = crate::api::terminal_env(self, id, &cwd, env, resume.as_ref());
        if let Some(resume) = &mut resume {
            resume.rearmed = resuming;
            resume.launch = launch;
            // A program reports its own again; what a client set stays until that changes.
            resume.asked = old.and_then(|old| old.asked);
        }
        t.resume = resume;
        t.scope = Some(scope);
        t.holder = Some(instance);
        (t.waiting, t.missing_folder) = (false, None);
        t.abandoned = false;
        t.argv = command;
        t.cwd = cwd.clone();
        t.template = None;
        (t.reported, t.guessed) = (false, false);
        if !resuming {
            t.name_replaced();
            // They may not type into this program. Their helpers still end with the terminal.
            t.reached.append(&mut t.afar);
        }
        t.title.clear();
        t.full_screen = false;
        t.win32_input = false;
        t.printed = 0;
        t.cleared_at = None;
        t.screen_kept = false;
        t.screen = "exact".into();
        t.submit = None;
        t.stop = None;
        t.paste_gap_ms = None;
        let proto::Size { cols, rows, xpixel, ypixel } = t.grid(t.cols, t.rows);
        let spawn = proto::Spawn { argv, env, cwd, cols, rows, xpixel, ypixel };
        let identity = t.identity.clone();
        let cell = t.cell;
        let history = self.history_bytes(st, id);
        let lost = lost.filter(|lost| st.reg.terminals.get(&id).is_some_and(|t| mark(t) == lost.mark));
        // A retry after a failed spawn keeps the screen the first try built.
        let mut tried = st.screens.remove(&id);
        let from_file = lost.as_ref().is_some_and(|lost| lost.live);
        let kept = restore_screen && (tried.is_some() || from_file);
        if hand {
            // The file is ruled out for the new program only: `before` still has the mark it counts by.
            if !kept {
                st.reg.terminals.get_mut(&id).expect("lost").screen_epoch += 1;
            }
            if !restore_screen || tried.is_none() {
                st.set_aside.insert(id, tried.take());
            }
        } else {
            // The file a screen came from stays until the next save replaces it.
            if !kept {
                self.forget_live_screen(st, id);
            }
            let _ = self.forget_saved_screen(id);
            st.live_screens.remove(&id);
            self.screens_due.notify_one();
        }
        let old = lost.and_then(|lost| lost.screen);
        let above = tried.or(old.map(|mut screen| {
            screen.resize(spawn.cols, spawn.rows);
            screen.write(divider);
            // ConPTY paints a new console from the top left: move what was there into history.
            if cfg!(windows) {
                screen.write(&b"\n".repeat(spawn.rows as usize));
                screen.write(b"\x1b[H");
            }
            screen
        }));
        let blank = || ghostty_vt::Terminal::new(spawn.cols, spawn.rows, history);
        let mut screen = above.filter(|_| restore_screen).unwrap_or_else(blank);
        screen.set_xtversion(&identity);
        if let Some(cell) = cell {
            screen.set_cell_size(cell.into());
        }
        st.screens.insert(id, screen);
        if !resuming && !hand {
            st.afar_notes.remove(&id); // by hand: dropped when typed, without a place in `afar`
        }
        // Claim and queue the snapshot before sending: a slow holder never gets a second spawn.
        // If a crash leaves the spawn unrecorded, the next start kills it.
        self.save(st);
        if hand {
            self.emit(st, "waiting", id, json!({"waiting": false}));
        }
        if let Some(link) = st.link(id) {
            link.send(&proto::json_frame(proto::SPAWN, id, &spawn));
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use crate::terminals::{NewTerminal, Registry};

    #[test]
    fn a_holder_that_never_starts_is_tried_less_and_less_often() {
        let waits: Vec<u64> = (0..9).map(super::between_holders).collect();
        assert_eq!(waits, [1000, 2000, 4000, 8000, 16_000, 32_000, 60_000, 60_000, 60_000]);
    }

    #[test]
    fn retries_back_off_forever_and_reset_only_after_a_stable_program() {
        let mut reg = Registry::default();
        let id = reg.create(NewTerminal { argv: vec!["sh".into()], keep: true, ..Default::default() }, 0).unwrap();
        let t = reg.terminals.get_mut(&id).unwrap();
        for delay in [1500, 3000, 6000, 12_000, 30_000, 60_000, 60_000] {
            t.schedule_restart(100_000);
            assert_eq!(t.restart_delay_ms, delay);
            assert_eq!(t.restart_after_ms, 100_000 + delay);
        }
        t.program_started_ms = Some(90_001);
        t.schedule_restart(100_000);
        assert_eq!(t.restart_delay_ms, 60_000, "a short-lived program does not reset retries");
        t.program_started_ms = Some(90_000);
        t.schedule_restart(100_000);
        assert_eq!(t.restart_delay_ms, 1500);
        t.schedule_restart(100_000);
        assert_eq!(t.restart_delay_ms, 3000);
        assert!(t.is_live());
    }
}
