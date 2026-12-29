//! `core.log` and `holder.log` are the stderr of their processes, and have a
//! limit: a full one is renamed to `<name>.1`, in place of an older one.
//!
//! A process holds the file, not its name, whoever opened it (launchd, systemd,
//! apc): after a rename it goes on in the older file until it opens its log
//! again. That file is only replaced long after, when everybody has left it.
//! Several holders can share a log, so the core alone renames.

use crate::platform;
use crate::runtime::Core;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, TryLockError};
use std::time::{Duration, SystemTime};

pub(crate) const CORE: &str = "core.log";
pub(crate) const HOLDER: &str = "holder.log";
const LIMIT: u64 = 8 << 20;

/// Five minutes, or `APC_LOGS_MS` (tests can't wait that long).
fn every() -> Duration {
    Duration::from_millis(std::env::var("APC_LOGS_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(300_000))
}

fn older(log: &Path) -> PathBuf {
    log.with_extension("log.1")
}

/// Whether everybody had plenty of time to leave the older log: an hour, in which a process looks
/// at its log 24 times. The file tells when it was moved, also to the next core.
fn left(older: &Path) -> bool {
    let Ok(moved) = std::fs::metadata(older).and_then(|file| file.modified()) else { return true };
    // A clock set back must not hold it up for longer than that either.
    moved.elapsed().unwrap_or_else(|ahead| ahead.duration()) >= every() * 12
}

fn shorten(log: &Path) {
    if !std::fs::metadata(log).is_ok_and(|log| log.len() > LIMIT) || !left(&older(log)) {
        return;
    }
    let now = |file: std::fs::File| file.set_modified(SystemTime::now());
    let stamped = std::fs::OpenOptions::new().append(true).open(log).and_then(now);
    if let Err(e) = stamped.and_then(|()| std::fs::rename(log, older(log))) {
        let _ = writeln!(io::stderr(), "core: cannot move {} aside: {e}", log.display());
    }
}

/// This process's own log.
pub(crate) struct Log {
    path: PathBuf,
    /// Started by hand, it writes to somebody's terminal or file instead, and goes on there.
    used: bool,
}

impl Log {
    pub fn new(state: &Path, name: &str) -> Log {
        let path = state.join(name);
        Log { used: platform::stderr_is(&path) || platform::stderr_is(&older(&path)), path }
    }

    /// Opens it again if what it writes to was moved aside.
    fn reopen(&self) {
        if !self.used || platform::stderr_is(&self.path) {
            return;
        }
        let opened = std::fs::OpenOptions::new().create(true).append(true).open(&self.path);
        if let Err(e) = opened.and_then(platform::set_stderr) {
            let _ = writeln!(io::stderr(), "cannot open {} again: {e}", self.path.display());
        }
    }

    pub fn limit(&self) {
        shorten(&self.path);
        self.reopen();
    }

    /// Twice as often as the core looks.
    pub fn follow(self) {
        std::thread::spawn(move || {
            loop {
                self.reopen();
                std::thread::sleep(every() / 2);
            }
        });
    }
}

impl Core {
    pub(crate) async fn limit_logs(self: Arc<Self>, own: Log) {
        loop {
            own.limit();
            self.limit_holder_log();
            tokio::time::sleep(every()).await;
        }
    }

    /// A holder that can't open its log again (v0.0.1) goes on in this file: it stays until that
    /// one is gone, and as long as there may be one we don't know.
    fn limit_holder_log(&self) {
        // Held by whoever starts a holder or connects to one again.
        let _none_on_its_way = match self.holder_start.try_lock() {
            Ok(held) => held,
            Err(TryLockError::Poisoned(held)) => held.into_inner(),
            Err(TryLockError::WouldBlock) => return,
        };
        let all_follow = {
            let st = self.lock();
            // On its way out, core lets go of holders that live on.
            !st.stopping
                && !self.restart.load(Ordering::SeqCst)
                && !st.unknown_holder
                && st.disconnected.is_empty()
                && st.holders.iter().all(|holder| holder.follows_log)
        };
        if all_follow {
            shorten(&self.paths.state.join(HOLDER));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{Link, tests::test_core};

    #[test]
    fn the_holders_log_moves_only_when_every_holder_is_known_to_follow() {
        let (core, root) = test_core();
        let log = core.paths.state.join(HOLDER);
        std::fs::write(&log, vec![b'x'; LIMIT as usize + 1]).unwrap();
        let stays = |why: &str| {
            core.limit_holder_log();
            assert!(log.exists(), "{why}");
        };
        let starting = core.holder_start.lock().unwrap();
        stays("one starts, or is connected to again");
        drop(starting);
        core.lock().disconnected.insert("lost".into(), "socket".into());
        stays("one is out of reach");
        core.lock().disconnected.clear();
        core.lock().unknown_holder = true;
        stays("one didn't answer when the core started");
        core.lock().unknown_holder = false;
        let (mut old, _frames) = Link::fake("old");
        old.follows_log = false;
        core.lock().holders.push(old);
        stays("one is of v0.0.1");
        core.lock().holders[0].follows_log = true;
        core.restart.store(true, Ordering::SeqCst);
        stays("core lets go of its holders");
        core.restart.store(false, Ordering::SeqCst);
        core.lock().stopping = true;
        stays("core stops");
        core.lock().stopping = false;
        core.limit_holder_log();
        assert!(!log.exists() && older(&log).exists());
        drop(core);
        std::fs::remove_dir_all(root).unwrap();
    }
}
