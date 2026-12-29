//! Lost kept terminals stay live without a holder until recovery starts.
use crate::holder_proto as proto;
use crate::runtime::screens::{Lost, mark};
use crate::runtime::{Core, now_ms};
use crate::terminals::{KEEP_RETRY_MS, Terminal};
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

impl Core {
    pub(crate) fn spawn_failed(&self, st: &mut crate::runtime::State, id: u32) {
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
        } else {
            t.schedule_restart(now_ms());
        }
        self.save(st);
        self.changed.notify_waiters();
    }

    pub(crate) async fn recover_kept(self: Arc<Self>, startup: bool) {
        let pending = self.lock().reg.terminals.values().any(|t| t.is_live() && t.keep && t.holder.is_none());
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
        let due = |st: &crate::runtime::State| -> Vec<u32> {
            let due = |t: &&Terminal| {
                t.is_live() && t.keep && t.holder.is_none() && (startup || t.restart_after_ms <= now_ms())
            };
            st.reg.terminals.values().filter(due).map(|t| t.id()).collect()
        };
        // Read and rebuilt without the lock: that can be a hundred megabytes.
        let (mut ids, losing) = {
            let st = self.lock();
            let ids = due(&st);
            let losing = if restore_screen { self.losing(&st, &ids) } else { Vec::new() };
            (ids, losing)
        };
        let core = self.clone();
        let lost = move || losing.iter().map(|losing| (losing.id, core.lost_screen(losing))).collect();
        let mut lost: std::collections::HashMap<u32, Lost> =
            tokio::task::spawn_blocking(lost).await.unwrap_or_default();
        let mut st = self.lock();
        if st.stopping
            || self.restart.load(Ordering::SeqCst)
            || self.sweeps.load(Ordering::SeqCst) != 0
            || crate::platform::host_shutdown_in_progress()
        {
            return;
        }
        let still = due(&st);
        ids.retain(|id| still.contains(id));
        for id in ids {
            let Some(holder) = st.current() else { break };
            let instance = holder.instance.clone();
            let t = st.reg.terminals.get_mut(&id).expect("pending");
            let env = crate::api::child_env(base_env.clone(), &t.unset_env, t.restart_env.clone());
            t.identity = crate::api::terminal_identity(&env);
            let cwd = t
                .last_cwd
                .as_ref()
                .filter(|p| std::path::Path::new(p).is_dir())
                .or_else(|| std::path::Path::new(&t.cwd).is_dir().then_some(&t.cwd))
                .cloned()
                .unwrap_or_else(|| {
                    env.get("HOME").or_else(|| env.get("USERPROFILE")).cloned().unwrap_or_else(|| "/".into())
                });
            let mut resume = crate::resume::Resume::new(&self.paths.state);
            let old = t.resume.take().filter(|_| resume.is_some());
            let attempt = old.as_ref().and_then(|old| old.prepare(&self.paths.state, id, &shell, &cwd));
            let (launch, argv, cwd) = match attempt {
                Some((file, argv, cwd)) => (Some(file), argv, cwd),
                None => (None, shell.clone(), cwd),
            };
            let resuming = launch.is_some();
            let (env, scope) = crate::api::terminal_env(&self, id, &cwd, env, resume.as_ref());
            if let Some(resume) = &mut resume {
                resume.rearmed = resuming;
                resume.launch = launch;
                // A program reports its own again; what a client set stays until that changes.
                resume.asked = old.and_then(|old| old.asked);
            }
            t.resume = resume;
            t.scope = Some(scope);
            t.holder = Some(instance);
            t.argv = shell.clone();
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
            let history = self.history_bytes(&st, id);
            let lost = lost.remove(&id).filter(|lost| st.reg.terminals.get(&id).is_some_and(|t| mark(t) == lost.mark));
            // A retry after a failed spawn keeps the screen the first try built.
            let tried = st.screens.remove(&id).filter(|_| restore_screen);
            // The file a screen came from stays until the next save replaces it.
            if tried.is_none() && !lost.as_ref().is_some_and(|lost| lost.live) {
                self.forget_live_screen(&mut st, id);
            }
            let _ = self.forget_saved_screen(id);
            st.live_screens.remove(&id);
            let mut screen = tried.unwrap_or_else(|| match lost.and_then(|lost| lost.screen) {
                Some(mut screen) => {
                    screen.resize(spawn.cols, spawn.rows);
                    screen.write(if resuming { RESUMING } else { RESTORED });
                    // ConPTY paints a new console from the top left: move what was there into history.
                    if cfg!(windows) {
                        screen.write(&b"\n".repeat(spawn.rows as usize));
                        screen.write(b"\x1b[H");
                    }
                    screen
                }
                None => ghostty_vt::Terminal::new(spawn.cols, spawn.rows, history),
            });
            screen.set_xtversion(&identity);
            if let Some(cell) = cell {
                screen.set_cell_size(cell.into());
            }
            st.screens.insert(id, screen);
            self.screens_due.notify_one();
            if !resuming {
                st.afar_notes.remove(&id);
            }
            // Claim and queue the snapshot before sending: a slow holder never gets a second spawn.
            // If a crash leaves the spawn unrecorded, the next start kills it.
            self.save(&st);
            if let Some(link) = st.link(id) {
                link.send(&proto::json_frame(proto::SPAWN, id, &spawn));
            }
        }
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
