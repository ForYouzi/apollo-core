//! Lost kept terminals stay live without a holder until recovery starts.
use crate::holder_proto as proto;
use crate::runtime::{Core, State, now_ms};
use crate::terminals::{KEEP_RETRY_MS, Recovery, Terminal};
use serde_json::json;
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::sync::Arc;
use std::sync::atomic::Ordering;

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

impl Core {
    /// From now on it waits, and its last screen can be read until somebody starts it: as last seen
    /// here (a start that failed leaves it), or as saved while it ran.
    pub(crate) fn rest(&self, st: &mut State, id: u32) {
        st.reg.terminals.get_mut(&id).expect("lost").waiting = true;
        let history = self.history_bytes(st, id);
        let last = match st.screens.remove(&id) {
            None if self.with_screen(st, id, |_| ()).is_none() => self.take_lost_screen(st, id, history),
            seen => seen,
        };
        if let Some(screen) = last {
            self.save_screen(id, &screen);
        }
    }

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
        let (waiting, stays) = (t.waiting, t.keep && !st.killing.contains(&id));
        st.screens.remove(&id); // what it showed before is still on disk
        if stays && waiting {
            self.emit(st, "waiting", id, json!({"waiting": true}));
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
            self.rest(st, id);
            self.emit(st, "waiting", id, json!({"waiting": true}));
        } else {
            t.schedule_restart(now_ms());
        }
        self.save(st);
        self.changed.notify_waiters();
    }

    /// What only the start of core does: it ends what the last one was still parking, and what was
    /// parked comes back, unless a client decides about it.
    async fn unpark(&self) {
        let parking: Vec<u32> = {
            let st = self.lock();
            st.reg.terminals.values().filter(|t| t.parking).map(Terminal::id).collect()
        };
        if !parking.is_empty() {
            self.kill(&parking).await;
        }
        let mut st = self.lock();
        for t in st.reg.terminals.values_mut().filter(|t| t.recovery == Recovery::Auto) {
            t.waiting = false;
        }
        self.save(&st);
    }

    pub(crate) async fn recover_kept(self: Arc<Self>, startup: bool) {
        if startup {
            self.unpark().await;
        }
        let pending = self.lock().reg.terminals.values().any(Terminal::comes_back);
        if !pending || crate::platform::host_shutdown_in_progress() {
            return;
        }
        if self.sweeps.load(Ordering::SeqCst) != 0 || self.lock().stopping || self.restart.load(Ordering::SeqCst) {
            return;
        }
        if let Err(e) = self.ensure_holder().await {
            let _ = writeln!(io::stderr(), "core: kept terminals waiting for a holder: {e}");
            return;
        }
        let (shell, restore_screen) = match crate::config::load(&self.paths.config)
            .and_then(|settings| settings.shell().map(|shell| (shell, settings.restore_screen.unwrap_or(false))))
        {
            Ok(settings) => settings,
            Err(e) => {
                let _ = writeln!(io::stderr(), "core: kept terminals waiting for a shell: {}", e.message);
                return;
            }
        };
        let base_env = self.program_env().await;
        let mut st = self.lock();
        if st.stopping
            || self.restart.load(Ordering::SeqCst)
            || self.sweeps.load(Ordering::SeqCst) != 0
            || crate::platform::host_shutdown_in_progress()
        {
            return;
        }
        let ids: Vec<u32> = st
            .reg
            .terminals
            .values()
            .filter(|t| t.comes_back() && (startup || t.restart_after_ms <= now_ms()))
            .map(|t| t.id())
            .collect();
        for id in ids {
            if !self.claim(&mut st, id, &shell, &base_env, restore_screen, None) {
                break;
            }
        }
    }

    /// Starts a lost terminal again. False: no holder takes it, and nothing changed.
    pub(crate) fn claim(
        &self,
        st: &mut State,
        id: u32,
        shell: &[String],
        base_env: &BTreeMap<String, String>,
        restore_screen: bool,
        by_hand: Option<ByHand>,
    ) -> bool {
        let Some(instance) = st.current().map(|holder| holder.instance.clone()) else { return false };
        let t = st.reg.terminals.get_mut(&id).expect("lost");
        // Until its program runs, all of this can be taken back.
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
        t.waiting = false;
        t.argv = command;
        t.cwd = cwd.clone();
        t.template = None;
        t.reported = false;
        if !resuming {
            t.afar.clear();
        }
        t.title.clear();
        t.full_screen = false;
        t.win32_input = false;
        t.printed = 0;
        t.screen = "exact".into();
        t.submit = None;
        t.stop = None;
        t.paste_gap_ms = None;
        let proto::Size { cols, rows, xpixel, ypixel } = t.grid(t.cols, t.rows);
        let spawn = proto::Spawn { argv, env, cwd, cols, rows, xpixel, ypixel };
        let identity = t.identity.clone();
        let cell = t.cell;
        if !restore_screen && !hand {
            self.forget_saved_screen(id);
            self.forget_live_screen(st, id);
        }
        let history = self.history_bytes(st, id);
        // A retry after a failed spawn keeps the screen the first try built.
        let mut screen = st.screens.remove(&id).filter(|_| restore_screen).unwrap_or_else(|| {
            let mut screen = ghostty_vt::Terminal::new(spawn.cols, spawn.rows, history);
            if restore_screen && let Some(old) = self.take_lost_screen(st, id, history) {
                if hand {
                    self.save_screen(id, &old); // until the program runs
                }
                screen.write(&old.replay());
                screen.write(divider);
                // ConPTY paints a new console from the top left: move what was there into history.
                if cfg!(windows) {
                    screen.write(&b"\n".repeat(spawn.rows as usize));
                    screen.write(b"\x1b[H");
                }
            }
            screen
        });
        screen.set_xtversion(&identity);
        if let Some(cell) = cell {
            screen.set_cell_size(cell.into());
        }
        st.screens.insert(id, screen);
        self.screens_due.notify_one();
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
