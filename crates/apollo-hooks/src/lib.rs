//! Runs the hooks of plugins for Apollo TUI and the Apollo app, on the computer that the plugins are
//! on. That computer needs only apollo-core.
//!
//! A script does the work there, in a terminal of core that belongs to no client. So hooks run
//! without a window and without a client, and once each, however many clients there are. This crate
//! has the script, says what to do so that it runs with the hooks of a client ([`Hooks::set`]), notes
//! for it what a client did ([`Hooks::note`]), and reads what ran ([`Hooks::runs`]).
//!
//! It has no connection of its own: a client gives it [`Core`], one call that waits for its answer.

use std::time::Duration;

use serde_json::{Value, json};

mod document;
mod jobs;
pub mod manifest;
mod setup;
mod table;

pub use document::{DOCUMENT, Event, NAMES, STARTUP, TOLD, Teller};
pub use jobs::{Command, End, Found, MOST_AT_ONCE, OUTPUT_MAX_BYTES, Places, Run, Started, Text, VERSION};
pub use setup::{Again, NAME, Plan, Seen, Step, VERSION_LABEL};
pub use table::{About, Listed, Plugin, Table};

/// The core of the computer that the plugins are on.
pub trait Core {
    /// Calls a method and waits for its answer, which can take as long as `limit`.
    fn ask(&self, method: &str, params: Value, limit: Duration) -> Result<Value, Error>;
}

/// Why something was not done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    /// The word of core for it, such as `conflict`. [`FAILED`] when it is no error of core.
    pub kind: String,
    pub message: String,
}

pub const FAILED: &str = "failed";

impl Error {
    pub fn new(kind: impl Into<String>, message: impl Into<String>) -> Self {
        Self { kind: kind.into(), message: message.into() }
    }

    fn failed(message: impl Into<String>) -> Self {
        Self::new(FAILED, message)
    }

    fn unreadable() -> Self {
        Self::failed("the answer of the script is not readable")
    }

    fn is(&self, kinds: &[&str]) -> bool {
        kinds.contains(&self.kind.as_str())
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, to: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        to.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

/// How long a call may take that only looks or writes.
const SHORT: Duration = Duration::from_secs(30);
/// So often somebody else can be faster before this gives up.
const TRIES: usize = 20;
/// A document that nobody writes. Core says what time it is with every answer about one.
const CLOCK: &str = "apollo.clock";

/// The hooks and commands of plugins on one computer, for one client.
#[derive(Clone, Copy)]
pub struct Hooks<'a> {
    pub core: &'a dyn Core,
    /// The word of the client, such as `tui` or `app`: a table of hooks has this name. Only
    /// `a-z 0-9 -`.
    pub client: &'a str,
    /// The folder of Windows, when the plugins are on a computer with it: `SystemRoot` there, such as
    /// `C:\Windows`. Empty when nobody knows it.
    pub windows: Option<&'a str>,
}

impl Hooks<'_> {
    pub(crate) fn is_windows(&self) -> bool {
        self.windows.is_some()
    }

    /// PowerShell by its path, as the folder that is open can have a program with this name.
    pub(crate) fn powershell(&self) -> Vec<String> {
        let plain = |root: &&str| {
            !root.is_empty() && root.chars().all(|one| one.is_ascii_alphanumeric() || r":\/._-".contains(one))
        };
        let root = self.windows.filter(plain).unwrap_or("C:/Windows").replace('\\', "/");
        let program = format!("{}/System32/WindowsPowerShell/v1.0/powershell.exe", root.trim_end_matches('/'));
        let options = ["-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass"];
        std::iter::once(program).chain(options.map(str::to_owned)).collect()
    }

    fn ask(&self, method: &str, params: Value) -> Result<Value, Error> {
        self.core.ask(method, params, SHORT)
    }

    /// The time of core, by which all here is ordered. `answer` is one of `doc.get`: a client can
    /// answer that from a copy, which has no time.
    fn now(&self, answer: &Value) -> Result<u64, Error> {
        if let Some(now) = answer["now_ms"].as_u64() {
            return Ok(now);
        }
        let answer = self.ask("doc.get", json!({"name": CLOCK}))?;
        answer["now_ms"].as_u64().ok_or_else(|| Error::failed("core does not say what time it is"))
    }
}
