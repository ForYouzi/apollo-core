//! Where the hook of each agent is, and how the agent is told to run it.

use serde_json::{Map, Value, json};

use super::command::{hook_command, is_hook_command, plain_shell_command};
use super::config_edit::*;
use super::draft::Draft;
use super::json_text::{json_file, rewrite_json};
use super::scripts::{HERMES_MANIFEST, Plugin, plugin, script, script_name, version, version_in};
use super::toml_text::{build_codex_config_with_hooks, build_kimi_config_with_hooks, remove_kimi_config_block};
use super::{Files, Hook, HookState, Machine, Plan, Step, name, opencode};
use crate::agent::{Agent, Os};

/// An event of an agent, and what its hook is told about it.
pub(super) type Event = (&'static str, Option<&'static str>);

/// How an agent writes a command in its settings.
#[derive(Clone, Copy)]
pub(super) enum Shape {
    /// `{matcher?, hooks: [{type, command, timeout}]}`. Only the start of a conversation has a
    /// matcher.
    Group { matcher: Option<&'static str>, timeout: u64 },
    /// The same, with `quiet`: Letta puts what a hook prints into the next message.
    QuietGroup,
    /// `{type, bash | powershell, timeoutSec}`
    Direct,
    /// `{command}`
    Simple,
    /// `{type, command, timeout, description}`, and the events are not below `hooks`.
    Flat,
    /// `{hooks: [{type, command, timeout}]}` in a file of its own: Grok reads every one in its folder.
    OwnFile,
    /// `{type, command, timeout}` below our name. Antigravity knows its hooks by names. With `matcher`
    /// and `hooks` in the list it would refuse the whole file.
    Named,
}

const OUR_NAME: &str = "apollo";

/// An agent whose settings name a command for each event.
pub(super) struct Commands {
    /// What the settings are called in messages.
    called: &'static str,
    shape: Shape,
    pub events: &'static [Event],
}

const GROUP: Shape = Shape::Group { matcher: None, timeout: 10 };

pub(super) fn commands(agent: Agent) -> Option<Commands> {
    const SESSION: &[Event] = &[("SessionStart", Some("session"))];
    Some(match agent {
        Agent::Claude => Commands {
            called: "settings",
            shape: Shape::Group {
                // Grok imports the hooks of Claude Code, and calls its sources `new` and `load`.
                matcher: Some("^(startup|resume|clear|compact|fork)$"),
                timeout: 10,
            },
            // It can't open a conversation without a message, and the hook sees the first one. The
            // other two come after it: they help when core was away just then.
            events: &[
                ("SessionStart", Some("session")),
                ("UserPromptSubmit", Some("session")),
                ("PostToolUse", Some("session")),
                ("Stop", Some("session")),
            ],
        },
        Agent::Codex => Commands { called: "hooks", shape: GROUP, events: SESSION },
        Agent::GithubCopilot => {
            Commands { called: "settings", shape: Shape::Direct, events: &[("SessionStart", None)] }
        }
        Agent::Devin => Commands {
            called: "settings",
            shape: GROUP,
            events: &[
                ("SessionStart", Some("session")),
                ("UserPromptSubmit", Some("session")),
                ("PreToolUse", Some("session")),
                ("PostToolUse", Some("session")),
                ("PermissionRequest", Some("session")),
                ("Stop", Some("session")),
            ],
        },
        Agent::Droid => Commands { called: "settings", shape: GROUP, events: SESSION },
        Agent::Qodercli => {
            Commands { called: "settings", shape: Shape::Group { matcher: Some("*"), timeout: 10 }, events: SESSION }
        }
        Agent::Qwen => Commands {
            called: "settings",
            shape: Shape::Group { matcher: Some("*"), timeout: 10_000 },
            events: SESSION,
        },
        Agent::Letta => Commands { called: "settings", shape: Shape::QuietGroup, events: SESSION },
        Agent::Cursor => {
            Commands { called: "hooks", shape: Shape::Simple, events: &[("sessionStart", Some("session"))] }
        }
        Agent::Mastracode => Commands {
            called: "hooks",
            shape: Shape::Flat,
            events: &[
                ("SessionStart", Some("session")),
                ("UserPromptSubmit", Some("working")),
                ("AgentStart", Some("working")),
                ("PreToolUse", Some("working")),
                ("PermissionRequest", Some("blocked")),
                ("PermissionResult", Some("working")),
                ("SubagentStart", Some("working")),
                ("SubagentEnd", Some("working")),
                ("Interrupt", Some("idle")),
                ("AgentEnd", Some("idle")),
                ("Stop", Some("idle")),
            ],
        },
        Agent::Grok => Commands { called: "hooks", shape: Shape::OwnFile, events: SESSION },
        // Only this event carries the conversation.
        Agent::Antigravity => {
            Commands { called: "hooks", shape: Shape::Named, events: &[("PreInvocation", Some("session"))] }
        }
        _ => return None,
    })
}

/// How an agent is called when it is not there: "claude directory ... install claude code first".
fn called(agent: Agent) -> (&'static str, &'static str) {
    match agent {
        Agent::Claude => ("claude directory", "claude code"),
        Agent::Codex => ("codex config directory", "codex"),
        Agent::Kimi => ("kimi code config directory", "kimi code"),
        Agent::GithubCopilot => ("copilot config directory", "github copilot cli"),
        Agent::Devin => ("devin config directory", "devin cli"),
        Agent::Droid => ("droid config directory", "droid"),
        Agent::OpenCode => ("opencode config directory", "opencode"),
        Agent::Kilo => ("kilo config directory", "kilo"),
        Agent::Hermes => ("hermes config directory", "hermes agent"),
        Agent::Qodercli => ("qodercli config directory", "qodercli"),
        Agent::Qwen => ("qwen code config directory", "qwen code"),
        Agent::Letta => ("letta code config directory", "letta code"),
        Agent::Cursor => ("cursor config directory", "cursor agent cli"),
        Agent::Antigravity => ("antigravity cli config directory", "antigravity cli"),
        Agent::Grok => ("grok config directory", "grok cli"),
        Agent::Pi => ("pi extension directory", "pi"),
        Agent::Omp => ("omp extension directory", "omp"),
        _ => ("agent directory", "it"),
    }
}

const HERMES_PLUGIN: &str = "plugins/apollo-agent-state";
const OPENCODE_TUI: &str = "apollo-tui-session.js";
const OPENCODE_TUI2: &str = "apollo-opencode";

/// The file that shows whether the hook is installed.
pub(super) fn hook_path(agent: Agent, machine: &Machine) -> String {
    let script = script_name(agent, machine.os);
    let rest = match agent {
        Agent::Pi => "apollo-agent-state.ts".to_owned(),
        Agent::Omp => "apollo-omp-agent-state.ts".to_owned(),
        Agent::OpenCode => "plugins/apollo-agent-state.js".to_owned(),
        Agent::Kilo => "plugin/apollo-agent-state.js".to_owned(),
        Agent::Hermes => format!("{HERMES_PLUGIN}/__init__.py"),
        Agent::Codex | Agent::Devin | Agent::Cursor => script.to_owned(),
        _ => format!("hooks/{script}"),
    };
    machine.join(&machine.folder(agent), &rest)
}

/// The settings of the person that a hook of this agent is written in.
pub(super) fn settings_paths(agent: Agent, machine: &Machine) -> Vec<String> {
    let names: &[&str] = match agent {
        Agent::Claude | Agent::Droid | Agent::GithubCopilot | Agent::Qodercli | Agent::Qwen | Agent::Letta => {
            &["settings.json"]
        }
        Agent::Codex => &["hooks.json", "config.toml"],
        Agent::Kimi => &["config.toml"],
        Agent::Devin => &["config.json"],
        Agent::OpenCode => &["tui.jsonc", "tui.json", "cli.json"],
        Agent::Hermes => &["config.yaml"],
        Agent::Cursor | Agent::Mastracode | Agent::Antigravity => &["hooks.json"],
        // Its own file: Grok reads every one in this folder.
        Agent::Grok => &["hooks/apollo.json"],
        _ => &[],
    };
    let folder = machine.folder(agent);
    names.iter().map(|name| machine.join(&folder, name)).collect()
}

pub(super) fn paths(agent: Agent, machine: &Machine) -> Vec<String> {
    if !super::AGENTS.contains(&agent) {
        return Vec::new();
    }
    let folder = machine.folder(agent);
    let hook = hook_path(agent, machine);
    let mut paths = settings_paths(agent, machine);
    match agent {
        Agent::OpenCode => {
            paths.extend(
                [OPENCODE_TUI.to_owned(), format!("{OPENCODE_TUI2}/tui.js")].map(|name| machine.join(&folder, &name)),
            );
            paths.push(machine.join(&machine.opencode_state(), "kv.json"));
        }
        Agent::Hermes => {
            paths.push(machine.join(&folder, &format!("{HERMES_PLUGIN}/plugin.yaml")));
        }
        _ => {}
    }
    paths.push(hook);
    paths.push(folder);
    paths
}

pub(super) fn check(agent: Agent, machine: &Machine, files: &dyn Files) -> Result<Hook, String> {
    let draft = Draft::new(machine, files);
    let path = hook_path(agent, machine);
    let expected = version(agent);
    let text = draft.text(&path);
    // A hook that can't be read is there, and has to be written again. One of a person is none.
    let there = !matches!(text, Ok(None)) && draft.is_ours(&path).unwrap_or(true);
    let installed = text.ok().flatten().and_then(|text| version_in(&text));
    let state = if !there {
        HookState::NotInstalled
    } else if installed.is_none_or(|version| version < expected) || !is_registered(agent, &draft)? {
        HookState::Outdated
    } else {
        HookState::Current
    };
    Ok(Hook { path, state, installed, expected })
}

/// Whether a hook that needs more than its own file has the rest too: what it is made of, and the
/// settings that start it. Settings that nobody can read don't.
fn is_registered(agent: Agent, draft: &Draft<'_>) -> Result<bool, String> {
    let machine = draft.machine;
    let folder = machine.folder(agent);
    match agent {
        Agent::OpenCode => {
            let current = |name: &str| -> Result<bool, String> {
                let text = draft.text(&machine.join(&folder, name))?;
                let installed = text.and_then(|text| version_in(&text));
                Ok(installed.is_some_and(|installed| installed >= version(agent)))
            };
            let cli = machine.join(&folder, "cli.json");
            Ok(current(OPENCODE_TUI)?
                && opencode::tui_plugin_is_configured(draft, &folder, &tui_plugin())
                && (!draft.exists(&cli)?
                    || opencode::cli_plugin_is_configured(draft, &folder, &tui2_plugin())
                        && current(&format!("{OPENCODE_TUI2}/tui.js"))?))
        }
        _ => {
            let manifest = machine.join(&folder, &format!("{HERMES_PLUGIN}/plugin.yaml"));
            let whole = agent != Agent::Hermes || draft.exists(&manifest)?;
            // They are right when installing would leave them as they are.
            let changes = |plan: Plan| plan.steps.iter().any(|step| matches!(step, Step::Change { .. }));
            Ok(whole && install(agent, draft.again()).is_ok_and(|plan| !changes(plan)))
        }
    }
}

fn tui_plugin() -> String {
    format!("./{OPENCODE_TUI}")
}

fn tui2_plugin() -> String {
    format!("./{OPENCODE_TUI2}")
}

fn read_json(draft: &Draft<'_>, path: &str) -> Result<Option<(String, Value)>, String> {
    let Some(text) = draft.text(path)? else {
        return Ok(None);
    };
    let value = serde_json::from_str(&text).map_err(|error| format!("failed to parse {path}: {error}"))?;
    Ok(Some((text, value)))
}

fn must_be_an_object(what: &str, path: &str) -> String {
    format!("{what} at {path} must be a JSON object")
}

impl Commands {
    fn command(&self, machine: &Machine, path: &str, action: Option<&str>) -> String {
        match (self.shape, action) {
            (Shape::OwnFile, Some(action)) => plain_shell_command(machine, path, action),
            _ => hook_command(machine, path, action),
        }
    }

    /// What the events are below.
    fn key(&self) -> &'static str {
        if matches!(self.shape, Shape::Named) { OUR_NAME } else { "hooks" }
    }

    /// The object with the events. `None`: there is none yet.
    fn events_in<'v>(
        &self,
        agent: Agent,
        settings: &'v mut Value,
        path: &str,
        make: bool,
    ) -> Result<Option<&'v mut Map<String, Value>>, String> {
        let label = agent.label();
        let what = if self.called == "hooks" { format!("{label} hooks file") } else { format!("{label} settings") };
        let root = settings.as_object_mut().ok_or_else(|| must_be_an_object(&what, path))?;
        if matches!(self.shape, Shape::Flat) {
            return Ok(Some(root));
        }
        let key = self.key();
        if make && !root.contains_key(key) {
            root.insert(key.to_owned(), json!({}));
        }
        let Some(events) = root.get_mut(key) else {
            return Ok(None);
        };
        // A person can have something else below our name, and then nothing of ours is there.
        if !make && key == OUR_NAME && !events.is_object() {
            return Ok(None);
        }
        events.as_object_mut().map(Some).ok_or_else(|| must_be_an_object(&format!("{what} {key}"), path))
    }

    fn entry(&self, os: Os, event: &str, command: &str) -> Value {
        let hook = |timeout: u64| json!({"type": "command", "command": command, "timeout": timeout});
        match self.shape {
            Shape::Group { matcher, timeout } => {
                let mut entry = json!({"hooks": [hook(timeout)]});
                if let Some(matcher) = matcher.filter(|_| event == "SessionStart") {
                    entry["matcher"] = json!(matcher);
                }
                entry
            }
            Shape::QuietGroup => {
                let mut hook = hook(10_000);
                hook["quiet"] = json!(true);
                json!({"hooks": [hook]})
            }
            Shape::Direct => {
                let shell = if os == Os::Windows { "powershell" } else { "bash" };
                json!({"type": "command", shell: command, "timeoutSec": 10})
            }
            Shape::Simple => json!({"command": command}),
            Shape::OwnFile => json!({"hooks": [hook(10)]}),
            Shape::Named => hook(10),
            Shape::Flat => {
                let mut hook = hook(10_000);
                hook["description"] = json!("Report MastraCode agent state to Apollo");
                hook
            }
        }
    }

    /// Takes every command of ours out. Whether there was one.
    fn take_out(&self, machine: &Machine, path: &str, events: &mut Map<String, Value>) -> Result<bool, String> {
        let mut removed = false;
        for (event, action) in self.events {
            let Some(entries) = events.get_mut(*event) else {
                continue;
            };
            let entries = entries.as_array_mut().ok_or_else(|| format!("hook entries for {event} must be an array"))?;
            let command = self.command(machine, path, *action);
            let is_ours = |entry: &Value| {
                let mut words = ["command", "bash", "powershell"].iter().filter_map(|field| entry[field].as_str());
                words.any(|own| own == command || machine.os == Os::Windows && is_hook_command(own, path))
            };
            let mut found = false;
            entries.retain_mut(|entry| {
                if is_ours(entry) {
                    found = true;
                    return false;
                }
                let Some(hooks) = entry.get_mut("hooks").and_then(Value::as_array_mut) else {
                    return true;
                };
                let all = hooks.len();
                hooks.retain(|hook| !is_ours(hook));
                found |= hooks.len() < all;
                hooks.len() == all || !hooks.is_empty()
            });
            if found && entries.is_empty() {
                events.remove(*event);
            }
            removed |= found;
        }
        Ok(removed)
    }

    /// Writes ours in, each once, behind those of the person.
    fn put_in(
        &self,
        agent: Agent,
        machine: &Machine,
        path: &str,
        events: &mut Map<String, Value>,
    ) -> Result<(), String> {
        let os = machine.os;
        let before = events.clone();
        self.take_out(machine, path, events)?;
        for (event, action) in self.events {
            // PowerShell needs about half a second, and Claude Code would wait for it after each tool.
            if (agent, os, *event) == (Agent::Claude, Os::Windows, "PostToolUse") {
                continue;
            }
            let entry = self.entry(os, event, &self.command(machine, path, *action));
            let entries = events
                .entry(*event)
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .ok_or_else(|| format!("hook entries for {event} must be an array"))?;
            if matches!(self.shape, Shape::OwnFile) {
                // Grok would refuse the whole event.
                entries.retain(|entry| *entry != json!({}));
            }
            entries.push(entry);
            // When all was right, it stays in the order that the person gave it.
            let old = before.get(*event).and_then(Value::as_array);
            if let Some(old) =
                old.filter(|old| old.len() == entries.len() && entries.iter().all(|entry| old.contains(entry)))
            {
                entries.clone_from(old);
            }
        }
        Ok(())
    }
}

fn install_commands(agent: Agent, commands: &Commands, draft: &mut Draft<'_>) -> Result<(), String> {
    let os = draft.machine.os;
    let path = hook_path(agent, draft.machine);
    let settings_path = settings_paths(agent, draft.machine)[0].clone();
    let before = read_json(draft, &settings_path)?;
    let mut settings = before.as_ref().map_or_else(|| json!({}), |(_, settings)| settings.clone());
    if matches!(commands.shape, Shape::Simple) {
        let root = settings
            .as_object_mut()
            .ok_or_else(|| must_be_an_object(&format!("{} hooks file", agent.label()), &settings_path))?;
        root.entry("version").or_insert(json!(1));
    }
    let Some(events) = commands.events_in(agent, &mut settings, &settings_path, true)? else {
        return Ok(());
    };
    commands.put_in(agent, draft.machine, &path, events)?;

    draft.put(&path, &script(agent, os), true)?;
    write_json(draft, &settings_path, before, &settings)?;
    let name = name(agent);
    draft.say(format!("installed {name} integration hook to {path}"));
    draft.say(match agent {
        Agent::Cursor => format!("updated cursor hooks at {settings_path}"),
        Agent::Droid => format!("ensured droid hooks at {settings_path}"),
        _ => format!("ensured {name} {} at {settings_path}", commands.called),
    });
    Ok(())
}

/// Takes our commands out of a file of the person. Whether there was one.
fn take_out_of(agent: Agent, commands: &Commands, draft: &mut Draft<'_>, settings_path: &str) -> Result<bool, String> {
    let path = hook_path(agent, draft.machine);
    let Some((text, mut settings)) = read_json(draft, settings_path)? else {
        return Ok(false);
    };
    let Some(events) = commands.events_in(agent, &mut settings, settings_path, false)? else {
        return Ok(false);
    };
    let removed = commands.take_out(draft.machine, &path, events)?;
    // Without an event in it, it says nothing.
    if removed && events.is_empty() && !matches!(commands.shape, Shape::Flat) {
        settings.as_object_mut().into_iter().for_each(|root| drop(root.remove(commands.key())));
    }
    if removed && matches!(commands.shape, Shape::OwnFile) && settings == json!({}) {
        return draft.remove_settings(settings_path);
    }
    if removed {
        write_json(draft, settings_path, Some((text, Value::Null)), &settings)?;
    }
    Ok(removed)
}

/// Writes settings with their form, their order and all that is not ours as they were.
fn write_json(
    draft: &mut Draft<'_>,
    path: &str,
    before: Option<(String, Value)>,
    settings: &Value,
) -> Result<bool, String> {
    let after = match before {
        Some((text, _)) => {
            rewrite_json(&text, settings).map_err(|error| format!("failed to update {path}: {error}"))?
        }
        None => json_file(settings),
    };
    draft.change(path, after)
}

pub(super) fn install(agent: Agent, mut draft: Draft<'_>) -> Result<Plan, String> {
    let machine = draft.machine;
    let os = machine.os;
    let folder = machine.folder(agent);
    let name = name(agent);
    if agent == Agent::Omp && folder == machine.folder(Agent::Pi) {
        return Err(format!(
            "Pi and OMP resolve to the same extension directory at {folder}; configure separate agent directories before installing OMP"
        ));
    }
    // The folder of extensions can be missing when the one above is there.
    let parent = folder.rfind(['/', '\\']).map_or("", |at| &folder[..at]);
    let there = match agent {
        Agent::Mastracode => true,
        Agent::Pi | Agent::Omp => draft.is_folder(&folder)? || draft.is_folder(parent)?,
        _ => draft.is_folder(&folder)?,
    };
    if !there {
        let (what, program) = called(agent);
        return Err(format!("{what} not found at {folder}. install {program} first"));
    }
    let path = hook_path(agent, machine);
    let settings = settings_paths(agent, machine);

    if let Some(commands) = commands(agent) {
        install_commands(agent, &commands, &mut draft)?;
    }
    match agent {
        Agent::Codex => {
            let config = &settings[1];
            let before = draft.text(config)?.unwrap_or_default();
            let after = build_codex_config_with_hooks(&before).map_err(|why| format!("{config}: {why}"))?;
            draft.change(config, after)?;
            draft.say(format!("ensured codex config at {config}"));
        }
        Agent::Kimi => {
            let before = draft.text(&settings[0])?.unwrap_or_default();
            let after = build_kimi_config_with_hooks(&before, machine, &path);
            let after = after.map_err(|why| format!("{}: {why}", settings[0]))?;
            draft.put(&path, &script(agent, os), true)?;
            draft.change(&settings[0], after)?;
            draft.say(format!("installed kimi integration hook to {path}"));
            draft.say(format!("ensured kimi config at {}", settings[0]));
            if let Some(needed) = super::needed_version(agent) {
                draft.say(format!("requires kimi code {} or newer", needed.at_least));
            }
        }
        Agent::Pi => {
            draft.put(&path, &plugin(Plugin::Pi), false)?;
            draft.say(format!("installed pi integration to {path}"));
        }
        Agent::Omp => {
            draft.put(&path, &plugin(Plugin::Omp), false)?;
            draft.say(format!("installed omp integration to {path}"));
        }
        Agent::Kilo => {
            draft.put(&path, &plugin(Plugin::Kilo), false)?;
            draft.say(format!("installed kilo integration plugin to {path}"));
        }
        Agent::Hermes => {
            let plugin_folder = machine.join(&folder, HERMES_PLUGIN);
            let before = draft.text(&settings[0])?.unwrap_or_default();
            draft.put(&machine.join(&plugin_folder, "plugin.yaml"), HERMES_MANIFEST, false)?;
            draft.put(&path, &plugin(Plugin::Hermes), false)?;
            let after = with_hermes_plugin(&before, true).map_err(|why| format!("{}: {why}", settings[0]))?;
            draft.change(&settings[0], after)?;
            draft.say(format!("installed hermes integration plugin to {plugin_folder}"));
            draft.say(format!("enabled hermes plugin in {}", settings[0]));
        }
        Agent::OpenCode => {
            opencode::validate_tui_plugin_config(&draft, &folder)?;
            let tui = machine.join(&folder, OPENCODE_TUI);
            let tui2 = machine.join(&folder, &format!("{OPENCODE_TUI2}/tui.js"));
            draft.put(&path, &plugin(Plugin::OpenCode), false)?;
            draft.put(&tui, &plugin(Plugin::OpenCodeTui), false)?;
            let config = opencode::add_tui_plugin(&mut draft, &folder, &tui_plugin())?;
            draft.put(&tui2, &plugin(Plugin::OpenCodeTui2), false)?;
            let state = machine.opencode_state();
            let cli = opencode::add_cli_plugin(&mut draft, &folder, &state, &tui2_plugin())?;
            draft.say(format!("installed opencode integration plugin to {path}"));
            draft.say(format!("installed opencode tui integration plugin to {tui}"));
            draft.say(format!("ensured opencode tui plugin config at {config}"));
            if !cli {
                draft.say("to enable OpenCode V2, start opencode2 once, then reinstall this integration".to_owned());
            }
        }
        _ if commands(agent).is_none() => return Err(format!("{name} has no hook")),
        _ => {}
    }
    Ok(draft.done())
}

/// The folder that a hook was in can be ours too. One with something else in it stays, and so does
/// that of the agent itself.
fn remove_folder_of(agent: Agent, draft: &mut Draft<'_>, hook: &str) {
    let above = hook.rfind(['/', '\\']).map_or("", |at| &hook[..at]);
    if above != draft.machine.folder(agent) || matches!(agent, Agent::Pi | Agent::Omp) {
        draft.remove_folder(above);
    }
}

/// Says what was removed, or that there was nothing.
fn say_removed(draft: &mut Draft<'_>, removed: bool, what: &str, at: &str) {
    draft.say(if removed { format!("removed {what} at {at}") } else { format!("no {what} found at {at}") });
}

fn say_taken_out(draft: &mut Draft<'_>, removed: bool, what: &str, from: &str) {
    draft.say(if removed { format!("removed {what} from {from}") } else { format!("no {what} found in {from}") });
}

pub(super) fn remove(agent: Agent, mut draft: Draft<'_>) -> Result<Plan, String> {
    let machine = draft.machine;
    let folder = machine.folder(agent);
    let name = name(agent);
    let path = hook_path(agent, machine);
    let settings = settings_paths(agent, machine);
    // First the settings: an agent must not start a hook that is gone.
    let mut taken_out = Vec::new();
    if let Some(commands) = commands(agent) {
        for settings in &settings {
            if agent == Agent::Codex && settings.ends_with(".toml") {
                continue;
            }
            taken_out.push(take_out_of(agent, &commands, &mut draft, settings)?);
        }
    }
    match agent {
        Agent::Kimi | Agent::Hermes => {
            taken_out.push(match draft.text(&settings[0])? {
                Some(before) if agent == Agent::Kimi => {
                    let after = remove_kimi_config_block(&before).map_err(|why| format!("{}: {why}", settings[0]))?;
                    draft.change(&settings[0], after)?
                }
                Some(before) => {
                    let after = with_hermes_plugin(&before, false).map_err(|why| format!("{}: {why}", settings[0]))?;
                    draft.change(&settings[0], after)?
                }
                None => false,
            });
        }
        Agent::OpenCode => return remove_opencode(draft),
        _ => {}
    }
    let removed = draft.remove(&path)?;
    if removed && agent != Agent::Hermes {
        remove_folder_of(agent, &mut draft, &path);
    }
    let entries = format!("apollo {name} hook entries");
    match agent {
        Agent::Pi | Agent::Omp => {
            say_removed(&mut draft, removed, &format!("{name} integration extension"), &path);
        }
        Agent::Kilo => say_removed(&mut draft, removed, "kilo integration plugin", &path),
        Agent::Hermes => {
            let plugin_folder = machine.join(&folder, HERMES_PLUGIN);
            let manifest = draft.remove(&machine.join(&plugin_folder, "plugin.yaml"))?;
            if removed || manifest {
                draft.remove_folder(&plugin_folder);
                draft.remove_folder(&machine.join(&folder, "plugins"));
            }
            say_removed(&mut draft, removed || manifest, "hermes integration plugin", &plugin_folder);
            draft.say(if taken_out == [true] {
                format!("disabled hermes plugin in {}", settings[0])
            } else {
                format!("no hermes plugin entry found in {}", settings[0])
            });
        }
        Agent::Grok => {
            say_removed(&mut draft, removed, "grok hook", &path);
            say_removed(&mut draft, taken_out == [true], "grok hook config", &settings[0]);
        }
        _ if taken_out.is_empty() => return Err(format!("{name} has no hook")),
        _ => {
            say_removed(&mut draft, removed, &format!("{name} hook"), &path);
            let entries = if agent == Agent::Letta { "apollo letta hook entry" } else { &entries };
            say_taken_out(&mut draft, taken_out[0], entries, &settings[0]);
            if agent == Agent::Codex {
                draft.say(format!("left codex config unchanged at {}", settings[1]));
            }
        }
    }
    Ok(draft.done())
}

fn remove_opencode(mut draft: Draft<'_>) -> Result<Plan, String> {
    let machine = draft.machine;
    let folder = machine.folder(Agent::OpenCode);
    let path = hook_path(Agent::OpenCode, machine);
    let tui = machine.join(&folder, OPENCODE_TUI);
    let tui2 = machine.join(&folder, OPENCODE_TUI2);
    let configs = opencode::remove_plugins(&mut draft, &folder, &tui_plugin(), &tui2_plugin());
    if draft.remove(&machine.join(&tui2, "tui.js"))? {
        draft.remove_folder(&tui2);
    }
    let removed = draft.remove(&path)?;
    if removed {
        remove_folder_of(Agent::OpenCode, &mut draft, &path);
    }
    say_removed(&mut draft, removed, "opencode integration plugin", &path);
    let removed = draft.remove(&tui)?;
    say_removed(&mut draft, removed, "opencode tui integration plugin", &tui);
    for config in configs {
        draft.say(format!("removed apollo opencode plugin entry from {config}"));
    }
    Ok(draft.done())
}
