//! The part of `apollo-plugin.toml` that names hooks. What else is in the file belongs to a client.
//!
//! ```toml
//! id = "example.notes"
//! platforms = ["macos", "linux"]
//!
//! [[startup]]
//! command = ["./begin.sh"]
//!
//! [[events]]
//! on = "tab.created"
//! platforms = ["macos"]
//! command = ["sh", "-c", "echo $APOLLO_TAB_ID"]
//! ```

use toml::{Table, Value};

use crate::document::{NAMES, STARTUP};

pub const FILE: &str = "apollo-plugin.toml";
/// Longer ones, and other signs in them, are no id.
const ID_MAX: usize = 120;

/// The system that a plugin is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Macos,
    Linux,
    Windows,
}

impl Os {
    /// The word of core and of a manifest.
    pub fn of(word: &str) -> Option<Self> {
        [("macos", Self::Macos), ("linux", Self::Linux), ("windows", Self::Windows)]
            .into_iter()
            .find_map(|(name, os)| (name == word).then_some(os))
    }
}

/// A command that runs for an event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hook {
    /// One of [`NAMES`], or [`STARTUP`].
    pub event: String,
    /// Its place among those of its plugin. Both clients have to count them the same way.
    pub place: usize,
    pub argv: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub id: String,
    pub version: Option<String>,
    /// Those for this system.
    pub hooks: Vec<Hook>,
    /// What a person should know, though it works.
    pub say: Vec<String>,
}

/// Whether this can be the id of a plugin.
pub fn is_id(id: &str) -> bool {
    let known = |byte: u8| byte.is_ascii_alphanumeric() || b":._-".contains(&byte);
    !["", ".", ".."].contains(&id) && id.len() <= ID_MAX && id.bytes().all(known)
}

/// Reads `text` of `file`. A plugin without an id is called `name`, as its folder. An error names the
/// file and the field.
pub fn read(text: &str, file: &str, name: &str, os: Os) -> Result<Manifest, String> {
    parts(text, name, os).map_err(|why| format!("{file}: {why}"))
}

fn parts(text: &str, name: &str, os: Os) -> Result<Manifest, String> {
    let all: Table = toml::from_str(text).map_err(|error| error.to_string().trim_end().to_owned())?;
    let id = word(&all, "id", "id")?.unwrap_or_else(|| name.to_owned());
    if !is_id(&id) {
        return Err(format!("id: `{id}` has other signs than letters, digits, colon, dot, _ and -, or is too long"));
    }
    let everywhere = platforms(&all, "")?;
    let mut hooks = Vec::new();
    let mut say = Vec::new();
    let mut startup = Vec::new();
    for (at, hook) in list(&all, "startup")? {
        startup.push((STARTUP.to_owned(), command(hook, &at)?, platforms(hook, &at)?));
    }
    let mut events = Vec::new();
    for (at, hook) in list(&all, "events")? {
        let on = word(hook, "on", &format!("{at}.on"))?.ok_or_else(|| format!("{at}.on: it is missing"))?;
        if !NAMES.iter().any(|(name, _)| *name == on) {
            say.push(format!("{at}.on: no event is called `{on}`"));
        }
        events.push((on, command(hook, &at)?, platforms(hook, &at)?));
    }
    let trimmed = |argv: &[String]| argv.iter().map(|word| word.trim().to_owned()).collect::<Vec<_>>();
    events.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| trimmed(&left.1).cmp(&trimmed(&right.1))));
    let is_known = |event: &str| NAMES.iter().any(|(name, _)| *name == event);
    let startup = startup.into_iter().enumerate();
    // One that nobody knows counts, too, so that both clients give the others the same place.
    let events = events.into_iter().enumerate().filter(|(_, (event, ..))| is_known(event));
    for (place, (event, argv, its)) in startup.chain(events) {
        if its.as_ref().or(everywhere.as_ref()).is_none_or(|all| all.contains(&os)) {
            hooks.push(Hook { event, place, argv });
        }
    }
    Ok(Manifest { id, version: word(&all, "version", "version")?, hooks, say })
}

/// A text without the spaces around it. `None` when there is none.
fn word(table: &Table, key: &str, at: &str) -> Result<Option<String>, String> {
    match table.get(key) {
        None => Ok(None),
        Some(Value::String(text)) if !text.trim().is_empty() => Ok(Some(text.trim().to_owned())),
        Some(_) => Err(format!("{at}: it must be a text that is not empty")),
    }
}

/// The tables of a list, each with what an error calls it.
fn list<'a>(all: &'a Table, key: &str) -> Result<Vec<(String, &'a Table)>, String> {
    let Some(list) = all.get(key) else { return Ok(Vec::new()) };
    let list = list.as_array().ok_or_else(|| format!("{key}: it must be `[[{key}]]`"))?;
    let entries = list.iter().enumerate().map(|(place, entry)| {
        let at = format!("{key}[{place}]");
        match entry {
            Value::Table(entry) => Ok((at, entry)),
            _ => Err(format!("{at}: it must be `[[{key}]]`")),
        }
    });
    entries.collect()
}

fn command(hook: &Table, at: &str) -> Result<Vec<String>, String> {
    let wrong = || format!("{at}.command: it must be a list of texts that are not empty");
    let words = hook.get("command").ok_or_else(|| format!("{at}.command: it is missing"))?;
    let words = words.as_array().filter(|words| !words.is_empty()).ok_or_else(wrong)?;
    let words = words.iter().map(|word| word.as_str().filter(|word| !word.is_empty()).map(str::to_owned));
    words.collect::<Option<_>>().ok_or_else(wrong)
}

fn platforms(table: &Table, at: &str) -> Result<Option<Vec<Os>>, String> {
    let at = if at.is_empty() { "platforms".to_owned() } else { format!("{at}.platforms") };
    let wrong = || format!("{at}: it must be a list of `macos`, `linux` and `windows`");
    let Some(list) = table.get("platforms") else { return Ok(None) };
    let list = list.as_array().filter(|list| !list.is_empty()).ok_or_else(wrong)?;
    let list = list.iter().map(|one| one.as_str().and_then(Os::of));
    list.collect::<Option<_>>().map(Some).ok_or_else(wrong)
}
