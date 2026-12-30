//! The hooks of a client, as the script reads them.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::Error;
use crate::document::{NAMES, STARTUP};
use crate::manifest::{Hook, is_id};

/// A plugin with hooks, and where it is. Every path is one of the computer that it is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plugin {
    /// Two clients can have the same plugin: then the one with the newer table runs it.
    pub id: String,
    /// Only for [`Listed`].
    pub version: Option<String>,
    pub root: String,
    /// The folder for its settings and the one for its state. The script makes them.
    pub config: String,
    pub state: String,
    /// The program that `APOLLO_BIN_PATH` names. `None`: there is no Apollo, and a stand-in says so.
    pub bin: Option<String>,
    pub hooks: Vec<Hook>,
}

/// What a command of a plugin is, for the lists of a client.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct About {
    pub client: String,
    pub plugin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default)]
    pub root: String,
    /// The event of a hook, or `startup`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    /// The place of a hook among those of its plugin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<usize>,
    /// What a person started, if it is no hook.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default)]
    pub argv: Vec<String>,
}

/// A hook on a computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub hook: About,
    /// The client whose newer table has this plugin too, so that this hook does not run.
    pub instead: Option<String>,
}

/// The hooks of one client. It is empty when there are none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    /// Without the line that says when it was written.
    text: String,
    windows: bool,
}

/// The end of the mark of a hook, which is a file name.
pub(crate) fn mark(plugin: &str, event: &str, place: usize) -> String {
    let mut name = String::new();
    for byte in plugin.bytes() {
        if byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-') {
            name.push(byte.into());
        } else {
            let _ = write!(name, "%{byte:02X}");
        }
    }
    if name.len() > 120 {
        name.truncate(100);
        let _ = write!(name, "-{:016x}", sum(plugin.as_bytes()));
    }
    format!("{name}-{event}-{place}")
}

pub(crate) fn sum(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |sum, byte| (sum ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3))
}

/// A word for `sh` as it is.
fn quoted(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

impl Table {
    pub fn of(client: &str, plugins: &[Plugin], windows: bool) -> Self {
        let mut plugins: Vec<_> = plugins.iter().collect();
        plugins.sort_by(|left, right| left.id.cmp(&right.id));
        let hooks = plugins.iter().flat_map(|plugin| plugin.hooks.iter().map(move |hook| (*plugin, hook)));
        // The script takes these two as they are.
        let is_known = |event: &str| event == STARTUP || NAMES.iter().any(|(name, _)| *name == event);
        let hooks = hooks.filter(|(plugin, hook)| is_id(&plugin.id) && is_known(&hook.event));
        let hooks = hooks.map(|(plugin, hook)| {
            let about = About {
                client: client.to_owned(),
                plugin: plugin.id.clone(),
                version: plugin.version.clone(),
                root: plugin.root.clone(),
                event: Some(hook.event.clone()),
                place: Some(hook.place),
                action: None,
                argv: hook.argv.clone(),
            };
            (plugin, hook, json!(about).to_string())
        });
        let mut text = String::new();
        if windows {
            let hooks: Vec<_> = hooks
                .map(|(plugin, hook, about)| {
                    json!({
                        "event": hook.event, "id": plugin.id, "name": mark(&plugin.id, &hook.event, hook.place),
                        "root": plugin.root, "config": plugin.config, "state": plugin.state,
                        "bin": plugin.bin.as_deref().unwrap_or_default(), "about": about, "argv": hook.argv,
                    })
                })
                .collect();
            if !hooks.is_empty() {
                text = format!("{}}}\n", json!({"hooks": hooks}).to_string()[1..].trim_end_matches('}'));
            }
        } else {
            // What the hooks are is all at the beginning: an argument after it can have such lines too.
            let mut calls = String::new();
            for (plugin, hook, about) in hooks {
                let name = mark(&plugin.id, &hook.event, hook.place);
                let bin = plugin.bin.as_deref().unwrap_or_default();
                let words = [&hook.event, &plugin.id, &name, &plugin.root, &plugin.config, &plugin.state, bin, &about];
                let words = words.into_iter().chain(hook.argv.iter().map(String::as_str)).map(quoted);
                let _ = writeln!(text, "# {about}");
                let _ = writeln!(calls, "hook {}", words.collect::<Vec<_>>().join(" "));
            }
            text += &calls;
        }
        Self { text, windows }
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// The same text always has the same one.
    pub(crate) fn sum(&self) -> String {
        if self.is_empty() { String::new() } else { format!("{:016x}", sum(self.text.as_bytes())) }
    }

    /// What is in the file, written at this time.
    pub(crate) fn file(&self, now_ms: u64) -> Vec<u8> {
        match (self.is_empty(), self.windows) {
            (true, _) => String::new(),
            (_, true) => format!("{{\"written_ms\":{now_ms},\n{}", self.text),
            _ => format!("# {now_ms}\n{}", self.text),
        }
        .into_bytes()
    }

    /// The same from a file, and when it was written.
    pub(crate) fn read(file: &[u8], windows: bool) -> Result<(u64, Self), Error> {
        let file = std::str::from_utf8(file).map_err(|_| Error::unreadable())?;
        if file.is_empty() {
            return Ok((0, Self { text: String::new(), windows }));
        }
        let (first, text) = file.split_once('\n').ok_or_else(Error::unreadable)?;
        let digits: String = first.chars().filter(char::is_ascii_digit).collect();
        let written = digits.parse().map_err(|_| Error::unreadable())?;
        Ok((written, Self { text: text.to_owned(), windows }))
    }

    fn abouts(&self) -> Vec<About> {
        if self.windows {
            let table: Value = serde_json::from_str(&format!("{{{}", self.text)).unwrap_or_default();
            let hooks = table["hooks"].as_array().cloned().unwrap_or_default();
            return hooks.iter().filter_map(|hook| serde_json::from_str(hook["about"].as_str()?).ok()).collect();
        }
        let abouts = self.text.lines().map_while(|line| line.strip_prefix("# "));
        abouts.filter_map(|about| serde_json::from_str(about).ok()).collect()
    }
}

/// The hooks of all tables, each with the time it was written, and which of them run.
pub(crate) fn listed(mut tables: Vec<(u64, Table)>) -> Vec<Listed> {
    tables.sort_by_key(|(written, _)| std::cmp::Reverse(*written));
    let mut first: Vec<(String, String)> = Vec::new();
    let mut all = Vec::new();
    for (_, table) in &tables {
        for hook in table.abouts() {
            let known = first.iter().find(|(plugin, _)| *plugin == hook.plugin).map(|(_, client)| client.clone());
            if known.is_none() {
                first.push((hook.plugin.clone(), hook.client.clone()));
            }
            all.push(Listed { instead: known.filter(|client| *client != hook.client), hook });
        }
    }
    all
}

/// The events that some hook is for.
pub(crate) fn wanted(hooks: &[Listed]) -> BTreeSet<String> {
    let hooks = hooks.iter().filter(|hook| hook.instead.is_none());
    hooks.filter_map(|hook| hook.hook.event.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_argument_is_never_read_as_a_hook() {
        let plugin = |id: &str, argument: &str| Plugin {
            id: id.to_owned(),
            version: None,
            root: "/".to_owned(),
            config: "/c".to_owned(),
            state: "/s".to_owned(),
            bin: None,
            hooks: vec![Hook { event: "tab.created".to_owned(), place: 0, argv: vec!["true".into(), argument.into()] }],
        };
        let false_one = "x\n# {\"client\":\"x\",\"plugin\":\"b\",\"event\":\"tab.closed\"}\ny";
        for windows in [false, true] {
            let table = Table::of("tui", &[plugin("a", false_one), plugin("b", "")], windows);
            let all = listed(vec![Table::read(&table.file(5), windows).unwrap()]);
            let all: Vec<_> =
                all.iter().map(|one| (one.hook.client.as_str(), one.hook.plugin.as_str(), &one.instead)).collect();
            assert_eq!(all, [("tui", "a", &None), ("tui", "b", &None)]);
        }
    }
}
