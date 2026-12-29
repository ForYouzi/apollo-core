//! What core and holder log: `error!`, `info!` and `debug!`, each one line written with one call.
//! Never what a program prints or a person types, a program's arguments or variables, documents,
//! labels (but those that name a terminal), keys or codes. In another process, such as `apc run`, they tell the person who runs it.
//!
//! `core.log` and `holder.log` are the stderr of their processes, and have a
//! limit: a full one is renamed to `<name>.1`, in place of an older one.
//!
//! A process holds the file, not its name, whoever opened it (launchd, systemd,
//! apc): after a rename it goes on in the older file until it opens its log
//! again. That file is only replaced long after, when everybody has left it.
//! Several holders can share a log, so the core alone renames.

mod names;

use crate::platform;
use crate::runtime::Core;
pub(crate) use names::{several, terminal, terminal_record, terminals};
use std::collections::BTreeSet;
use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock, TryLockError};
use std::time::{Duration, SystemTime};

pub(crate) const CORE: &str = "core.log";
pub(crate) const HOLDER: &str = "holder.log";
const LIMIT: u64 = 8 << 20;

/// Something didn't work, and a person lost something or may have to act.
macro_rules! error {
    ($($text:tt)*) => { $crate::logs::write($crate::logs::Level::Error, format_args!($($text)*)) };
}
/// The life of core: rare.
macro_rules! info {
    ($($text:tt)*) => { $crate::logs::write($crate::logs::Level::Info, format_args!($($text)*)) };
}
/// What helps to find a fault.
macro_rules! debug {
    ($($text:tt)*) => { $crate::logs::write($crate::logs::Level::Debug, format_args!($($text)*)) };
}
pub(crate) use {debug, error, info};

#[derive(Clone, Copy, PartialEq, PartialOrd)]
pub(crate) enum Level {
    Error,
    Info,
    Debug,
}

impl Level {
    fn named(name: &str) -> Option<Level> {
        Some(match name {
            "error" => Level::Error,
            "info" => Level::Info,
            "debug" => Level::Debug,
            _ => return None,
        })
    }
}

/// `APC_LOG`: the level of one process, whatever the setting says.
pub(crate) const VAR: &str = "APC_LOG";
const LEVELS: &str = "use error, info or debug; it counts as info";

struct Own {
    who: &'static str,
    config: PathBuf,
    level: Option<Level>,
}

static OWN: OnceLock<Own> = OnceLock::new();

/// Core or holder, if this process is one. Its arguments tell before `start`.
fn who() -> Option<&'static str> {
    OWN.get().map(|own| own.who).or_else(|| match std::env::args_os().nth(1)?.to_str()? {
        "serve" | "--apc-launchd" => Some("core"),
        "hold" => Some("holder"),
        _ => None,
    })
}

/// Whether this process writes a log, not to a person.
pub(crate) fn is_ours() -> bool {
    who().is_some()
}

/// From now on this process logs as `who`. Before it has threads: what it starts gets no `APC_LOG`.
pub(crate) fn start(who: &'static str, paths: &crate::paths::Paths) {
    let asked = std::env::var(VAR).ok().filter(|name| !name.is_empty());
    unsafe { std::env::remove_var(VAR) };
    let level = asked.as_deref().map(|name| Level::named(name).unwrap_or(Level::Info));
    let _ = OWN.set(Own { who, config: paths.config.clone(), level });
    if let Some(name) = asked.filter(|name| Level::named(name).is_none()) {
        error!("{VAR} = {name:?}: {LEVELS}");
    }
    std::panic::set_hook(Box::new(|panic| {
        let at = panic.location().map(|at| format!(" at {}:{}", at.file(), at.line())).unwrap_or_default();
        let why = panic.payload_as_str().unwrap_or("no text");
        // The two everybody knows have quotes of their own, before the value.
        let why = why.replace("`Result::unwrap()` on an `Err` value", "unwrap on an error");
        error!("panic{at}: {}", unquoted(why.replace("`Option::unwrap()` on a `None` value", "unwrap on nothing")));
    }));
}

/// An error up to a line break or a quote: parsers quote what they read, and that may be secret.
pub(crate) fn unquoted(error: impl fmt::Display) -> String {
    let text = error.to_string();
    let safe = text.split(['\n', '\r', '"', '\'', '`']).next().unwrap_or_default();
    safe.trim_end_matches([' ', ':', '(']).to_string()
}

/// The setting, read again for each line, so a change counts at once.
fn wanted() -> Level {
    let Some(own) = OWN.get() else {
        return std::env::var(VAR).ok().and_then(|name| Level::named(&name)).unwrap_or(Level::Info);
    };
    if let Some(level) = own.level {
        return level;
    }
    let config = crate::config::load(&own.config);
    // Holders read it too: only core says what is wrong with it.
    let core = own.who == "core";
    let config = if core { crate::config::or_defaults(config) } else { config.unwrap_or_default() };
    let Some(name) = config.log else {
        ended("log setting");
        return Level::Info;
    };
    let level = Level::named(&name);
    if level.is_some() {
        ended("log setting");
    } else if core && began("log setting") {
        error!("log = {name:?} in {}: {LEVELS}", own.config.display());
    }
    level.unwrap_or(Level::Info)
}

/// One line, with everything escaped that could make it two.
fn line(at: time::OffsetDateTime, level: Level, who: &str, text: &str) -> String {
    let level = match level {
        Level::Error => "error",
        Level::Info => "info",
        Level::Debug => "debug",
    };
    let (year, month, day) = (at.year(), u8::from(at.month()), at.day());
    let (hour, minute, second, ms) = (at.hour(), at.minute(), at.second(), at.millisecond());
    let pid = std::process::id();
    let text = one_line(text);
    format!("{year}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{ms:03}Z {level:<5} {who}[{pid}]: {text}\n")
}

fn one_line(text: &str) -> String {
    let mut line = String::with_capacity(text.len());
    for c in text.chars() {
        // Line breaks, and what turns the rest of a line around.
        let odd = matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
        if c.is_control() || odd { line.extend(c.escape_default()) } else { line.push(c) }
    }
    line
}

/// What the macros call.
pub(crate) fn write(level: Level, text: fmt::Arguments) {
    if level != Level::Error && level > wanted() {
        return;
    }
    let text = text.to_string();
    let line = match who() {
        Some(who) => line(time::OffsetDateTime::now_utc(), level, who, &text),
        None => format!("apc: {}\n", one_line(&text)),
    };
    let _ = io::stderr().write_all(line.as_bytes()); // a full disk must not end core
}

/// An error in the log of the core that this process starts, which has none yet.
pub(crate) fn error_of_new_core(state: &Path, text: fmt::Arguments) {
    let line = line(time::OffsetDateTime::now_utc(), Level::Error, "core", &text.to_string());
    let log = std::fs::OpenOptions::new().create(true).append(true).open(state.join(CORE));
    let _ = log.and_then(|mut log| log.write_all(line.as_bytes()));
}

/// What goes on at the moment: things that fail and are tried again, a network that is joined.
static GOING_ON: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Notes that `what` goes on. Whether it is news.
pub(crate) fn began(what: &str) -> bool {
    GOING_ON.lock().unwrap_or_else(|p| p.into_inner()).insert(what.into())
}

/// Notes that `what` is over. Whether it went on until now.
pub(crate) fn ended(what: &str) -> bool {
    GOING_ON.lock().unwrap_or_else(|p| p.into_inner()).remove(what)
}

/// `what` failed and is tried again: one line when that begins, and `debug` ones until it `ended`.
pub(crate) fn failing(what: &str, level: Level, text: fmt::Arguments) {
    write(if began(what) { level } else { Level::Debug }, text);
}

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
        failing("log limit", Level::Error, format_args!("cannot move {} aside: {e}", log.display()));
    } else {
        ended("log limit");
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
            failing("log", Level::Error, format_args!("cannot open {} again: {e}", self.path.display()));
        } else {
            ended("log");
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
    fn an_entry_is_one_line_whatever_is_in_its_text() {
        let at = time::OffsetDateTime::from_unix_timestamp_nanos(1_798_565_412_007_900_000).unwrap();
        let text = "cannot save: a\nb\r\u{1b}[31m\u{2028}c: No space";
        assert_eq!(
            line(at, Level::Info, "core", text),
            format!(
                "2026-12-29T17:30:12.007Z info  core[{}]: cannot save: a\\nb\\r\\u{{1b}}[31m\\u{{2028}}c: No space\n",
                std::process::id()
            )
        );
    }

    /// What the test below runs in a process of its own: a hook and stderr are everybody's.
    #[test]
    fn panics() {
        if std::env::var_os("APC_TEST_PANIC").is_none() {
            return;
        }
        let paths = crate::paths::Paths::from_env().unwrap();
        start("holder", &paths);
        for text in ["no\nway", "it is inside `SECRET` of it"] {
            let _ = std::thread::spawn(move || panic!("{text}")).join();
        }
    }

    #[test]
    fn a_panic_is_one_error_line_that_quotes_nothing() {
        let tests = std::env::current_exe().unwrap();
        let mut child = std::process::Command::new(tests);
        child.args(["--exact", "logs::tests::panics", "--nocapture"]).env("APC_TEST_PANIC", "1");
        let said = String::from_utf8(child.output().unwrap().stderr).unwrap();
        let lines: Vec<_> = said.lines().filter(|line| !line.is_empty()).collect();
        assert_eq!(lines.len(), 2, "{said}");
        assert!(lines.iter().all(|line| line.contains(" error holder[") && line.contains("logs.rs:")), "{said}");
        assert!(lines[0].ends_with(": no") && lines[1].ends_with(": it is inside"), "{said}");
    }

    #[test]
    fn what_fails_again_and_again_begins_once_and_ends_once() {
        assert!(!ended("logs test"));
        assert_eq!([began("logs test"), began("logs test"), began("logs test 2")], [true, false, true]);
        assert_eq!([ended("logs test"), ended("logs test"), ended("logs test 2")], [true, false, true]);
    }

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
