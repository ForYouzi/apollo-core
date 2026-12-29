//! `core.log` and `holder.log` are the stderr of their processes, and have a
//! limit: a full one is renamed to `<name>.1`, in place of an older one.
//!
//! A process holds the file, not its name, whoever opened it (launchd, systemd,
//! apc): after a rename it goes on in the older file until it opens its log
//! again. So no line is lost in between. Several holders can share a log, so
//! the core alone renames: a log just begun never moves in turn.

use crate::platform;
use crate::runtime::Core;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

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

fn shorten(log: &Path) {
    if std::fs::metadata(log).is_ok_and(|log| log.len() > LIMIT)
        && let Err(e) = std::fs::rename(log, older(log))
    {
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

    /// Twice as often as the core renames: before a log moves again, everybody has left the older one.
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
            // A holder that can't open its log again (v0.0.1) goes on in this file: it stays until that one is gone.
            let all_follow = {
                let st = self.lock();
                st.disconnected.is_empty() && st.holders.iter().all(|holder| holder.follows_log)
            };
            if all_follow {
                shorten(&self.paths.state.join(HOLDER));
            }
            tokio::time::sleep(every()).await;
        }
    }
}
