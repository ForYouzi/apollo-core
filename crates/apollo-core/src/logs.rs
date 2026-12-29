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
use std::sync::atomic::{AtomicU8, Ordering};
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
/// Tells a core that the one before it didn't start, and that its starter has said so. Only `start` sees it.
pub(crate) const AGAIN: &str = "APC_START_AGAIN";
const START: &str = "core start";
const LEVELS: &str = "use error, info or debug; it counts as info";

struct Own {
    who: &'static str,
    config: PathBuf,
    /// Fixed by `APC_LOG`.
    fixed: bool,
}

static OWN: OnceLock<Own> = OnceLock::new();
/// The level of this process, as last read. A line only looks here: it can be written under a lock.
static WANTED: AtomicU8 = AtomicU8::new(Level::Info as u8);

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
    if std::env::var_os(AGAIN).is_some() {
        began(START);
    }
    unsafe {
        std::env::remove_var(VAR);
        std::env::remove_var(AGAIN);
    }
    let own = OWN.get_or_init(|| Own { who, config: paths.config.clone(), fixed: asked.is_some() });
    std::panic::set_hook(Box::new(|panic| {
        let at = panic.location().map(|at| format!(" at {}:{}", at.file(), at.line())).unwrap_or_default();
        // Only a text that is written in the source: any other can hold what was read or typed.
        match panic.payload().downcast_ref::<&'static str>() {
            Some(text) => error!("panic{at}: {text}"),
            None => error!("panic{at}"),
        }
    }));
    match asked {
        Some(name) => {
            WANTED.store(Level::named(&name).unwrap_or(Level::Info) as u8, Ordering::Relaxed);
            if Level::named(&name).is_none() {
                error!("{VAR} = {name:?}: {LEVELS}");
            }
        }
        None => read_setting(own, &crate::config::text(&own.config)),
    }
}

/// The first line of a process that does its work.
pub(crate) fn started(paths: &crate::paths::Paths) {
    let session = paths.state.file_name().unwrap_or_default().to_string_lossy();
    info!("started, apollo-core {}, session {session}", env!("CARGO_PKG_VERSION"));
    core_starts();
}

/// A changed setting counts within seconds. For a process that may have threads.
pub(crate) fn follow_setting() {
    let Some(own) = OWN.get().filter(|own| !own.fixed) else { return };
    std::thread::spawn(move || {
        let mut read = None;
        loop {
            std::thread::sleep(every().min(Duration::from_secs(2)));
            let text = crate::config::text(&own.config);
            if text.is_err() || text.as_ref().ok() != read.as_ref() {
                read_setting(own, &text);
                read = text.ok(); // after a failure the next look is a new one
            }
        }
    });
}

fn read_setting(own: &Own, text: &io::Result<String>) {
    let config = crate::config::parse(&own.config, text);
    // Holders read it too: only core says what is wrong with it.
    let core = own.who == "core";
    let config = if core { crate::config::or_defaults(config) } else { config.unwrap_or_default() };
    let level = config.log.as_deref().map(|name| (name, Level::named(name)));
    match level {
        Some((name, None)) if core && began("log setting") => {
            error!("log = {name:?} in {}: {LEVELS}", own.config.display());
        }
        Some((_, None)) => {}
        _ => drop(ended("log setting")),
    }
    WANTED.store(level.and_then(|(_, level)| level).unwrap_or(Level::Info) as u8, Ordering::Relaxed);
}

fn shown(level: Level) -> bool {
    if OWN.get().is_some() {
        return level as u8 <= WANTED.load(Ordering::Relaxed);
    }
    level <= std::env::var(VAR).ok().and_then(|name| Level::named(&name)).unwrap_or(Level::Info)
}

/// An error in words of ours, which quote nothing that was read: a log can have them.
#[derive(Debug)]
pub(crate) struct Known(pub String);

impl fmt::Display for Known {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Known {}

/// An error of ours. A text written in the source is known; one put together can quote anything.
pub(crate) fn said_by_us(kind: io::ErrorKind, text: std::borrow::Cow<'static, str>) -> io::Error {
    match text {
        std::borrow::Cow::Borrowed(text) => io::Error::new(kind, Known(text.into())),
        std::borrow::Cow::Owned(text) => io::Error::new(kind, text),
    }
}

/// Where a parser stopped. It would say what it found there too, which can be anything.
pub(crate) fn invalid(what: impl fmt::Display, e: &serde_json::Error) -> io::Error {
    let (line, column) = (e.line(), e.column());
    io::Error::new(io::ErrorKind::InvalidData, Known(format!("{what} isn't valid: line {line}, column {column}")))
}

/// What a log can have of an error that may come from anywhere: the words of the system, or ours,
/// else its kind.
pub(crate) fn known(e: &io::Error) -> String {
    match e.get_ref().map(|inner| inner.downcast_ref::<Known>()) {
        None | Some(Some(_)) => e.to_string(),
        Some(None) => e.kind().to_string(),
    }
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
    let who = who();
    let level = if who == Some("core") { of_start(level) } else { level };
    if !shown(level) {
        return;
    }
    let text = text.to_string();
    let line = match who {
        Some(who) => line(time::OffsetDateTime::now_utc(), level, who, &text),
        None => format!("apc: {}\n", one_line(&text)),
    };
    let _ = io::stderr().write_all(line.as_bytes()); // a full disk must not end core
}

/// An error in the log of the core that this process starts, which has none yet.
pub(crate) fn error_of_new_core(state: &Path, text: fmt::Arguments) {
    let level = of_start(Level::Error);
    if !shown(level) {
        return;
    }
    let line = line(time::OffsetDateTime::now_utc(), level, who().unwrap_or("apc"), &text.to_string());
    let log = std::fs::OpenOptions::new().create(true).append(true).open(state.join(CORE));
    let _ = log.and_then(|mut log| log.write_all(line.as_bytes()));
}

/// What goes on at the moment: things that fail and are tried again, a network that is joined.
static GOING_ON: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Notes that `what` goes on. Whether it is news.
pub(crate) fn began(what: &str) -> bool {
    GOING_ON.lock().unwrap_or_else(|p| p.into_inner()).insert(what.into())
}

/// Notes that `what` is over, and every `what: …`. Whether any went on until now.
pub(crate) fn ended(what: &str) -> bool {
    let mut going_on = GOING_ON.lock().unwrap_or_else(|p| p.into_inner());
    let before = going_on.len();
    going_on.retain(|name| !name.strip_prefix(what).is_some_and(|rest| rest.is_empty() || rest.starts_with(": ")));
    going_on.len() < before
}

/// A core that this process started didn't start. The next one it starts hears of it.
pub(crate) fn core_failed(why: &str) {
    failing(START, Level::Error, format_args!("cannot start core: {why}"));
}

pub(crate) fn core_starts() {
    ended(START);
}

pub(crate) fn core_failed_before() -> bool {
    GOING_ON.lock().unwrap_or_else(|p| p.into_inner()).contains(START)
}

/// The level of an error of a core that starts: the first try has said it already.
fn of_start(level: Level) -> Level {
    if level == Level::Error && core_failed_before() { Level::Debug } else { level }
}

/// A program by its file name. What doesn't look like one can be a whole command, or a variable.
pub(crate) fn program(first: &str) -> String {
    let name = Path::new(first).file_name().and_then(|name| name.to_str());
    let plain = !first.contains(|c: char| c == '=' || c.is_whitespace());
    name.filter(|_| plain).unwrap_or("its program").into()
}

/// What a holder says of a program that didn't start, with the program as `program` has it.
pub(crate) fn failed_start(error: &str) -> String {
    match error.strip_prefix("cannot start \"").and_then(|rest| rest.rsplit_once("\": ")) {
        Some((first, why)) => format!("cannot start {}: {why}", program(first)),
        None => error.into(),
    }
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
        for text in ["SECRET\nway", "SECRET without a quote"] {
            let _ = std::thread::spawn(move || panic!("{text}")).join();
        }
        let _ = std::thread::spawn(|| panic!("words of the source")).join();
    }

    #[test]
    fn a_panic_is_one_error_line_with_no_text_but_the_sources_own() {
        let tests = std::env::current_exe().unwrap();
        let mut child = std::process::Command::new(tests);
        child.args(["--exact", "logs::tests::panics", "--nocapture"]).env("APC_TEST_PANIC", "1");
        let said = String::from_utf8(child.output().unwrap().stderr).unwrap();
        let lines: Vec<_> = said.lines().filter(|line| !line.is_empty()).collect();
        assert_eq!(lines.len(), 3, "{said}");
        assert!(lines.iter().all(|line| line.contains(" error holder[") && line.contains("logs.rs:")), "{said}");
        assert!(!said.contains("SECRET") && lines[2].ends_with(": words of the source"), "{said}");
    }

    #[test]
    fn of_an_error_from_elsewhere_only_its_kind_is_known() {
        let secret = serde_json::from_str::<u32>(r#""SECRET""#).unwrap_err();
        assert_eq!(known(&invalid("a.json", &secret)), "a.json isn't valid: line 1, column 8");
        assert_eq!(known(&secret.into()), "invalid data");
        assert_eq!(known(&io::Error::other("SECRET")), "other error");
        let ours = |text: std::borrow::Cow<'static, str>| known(&said_by_us(io::ErrorKind::InvalidData, text));
        assert_eq!([ours("fixed".into()), ours(String::from("SECRET").into())], ["fixed", "invalid data"]);
        assert!(known(&io::Error::from_raw_os_error(2)).contains("os error 2"));
    }

    #[test]
    fn what_fails_again_and_again_begins_once_and_ends_once() {
        assert!(!ended("logs test"));
        assert_eq!([began("logs test"), began("logs test"), began("logs test 2")], [true, false, true]);
        assert_eq!([ended("logs test"), ended("logs test"), ended("logs test 2")], [true, false, true]);
        assert_eq!([began("logs test: a"), began("logs test: b"), began("logs test: a")], [true, true, false]);
        assert_eq!([ended("logs test"), ended("logs test")], [true, false]);
    }

    #[test]
    fn a_program_that_did_not_start_is_its_file_name_or_nothing() {
        for (first, said) in [
            ("/opt/x/tool", "tool"),
            ("TOKEN=SECRET", "its program"),
            ("tool --key=/a/SECRET", "its program"),
            ("/opt/tool SECRET", "its program"),
            ("a\": SECRET", "its program"),
            ("", "its program"),
        ] {
            let error = format!("cannot start {first:?}: No such file or directory (os error 2)");
            assert_eq!(failed_start(&error), format!("cannot start {said}: No such file or directory (os error 2)"));
        }
        assert_eq!(failed_start("the holder exited"), "the holder exited");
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
