use crate::agent::{Agent, Os};

const HOOK_SH: &str = include_str!("assets/hook.sh");
const HOOK_PS1: &str = include_str!("assets/hook.ps1");
const APC: &str = include_str!("assets/apc.js");

pub(super) const HERMES_MANIFEST: &str = include_str!("assets/hermes/plugin.yaml");

/// Goes up with each change of a hook: then what is installed counts as old.
pub(super) fn version(agent: Agent) -> u32 {
    match agent {
        Agent::Pi => 12,
        Agent::Omp => 13,
        Agent::Claude => 15,
        Agent::Codex => 13,
        Agent::Kimi => 11,
        Agent::GithubCopilot => 7,
        Agent::Devin => 6,
        Agent::Droid => 7,
        Agent::OpenCode => 16,
        Agent::Kilo => 7,
        Agent::Hermes => 8,
        Agent::Qodercli => 7,
        Agent::Qwen => 5,
        Agent::Letta => 5,
        Agent::Cursor => 5,
        Agent::Antigravity => 7,
        Agent::Mastracode => 6,
        Agent::Grok => 6,
        Agent::Gemini | Agent::Cline | Agent::Kiro | Agent::Amp | Agent::Maki | Agent::Muse => 0,
    }
}

/// The name of the file.
pub(super) fn script_name(agent: Agent, os: Os) -> &'static str {
    match (agent, os) {
        (Agent::Letta | Agent::Qwen, Os::Windows) => "apollo-agent-session.ps1",
        (Agent::Letta | Agent::Qwen, _) => "apollo-agent-session.sh",
        (_, Os::Windows) => "apollo-agent-state.ps1",
        _ => "apollo-agent-state.sh",
    }
}

/// The variable that moves the folder of an agent and has to come back with it.
pub(super) fn folder_variable(agent: Agent) -> &'static str {
    match agent {
        Agent::Claude => "CLAUDE_CONFIG_DIR",
        Agent::Codex => "CODEX_HOME",
        _ => "",
    }
}

/// The hook of an agent that runs a command for each event.
pub(super) fn script(agent: Agent, os: Os) -> String {
    let text = if os == Os::Windows { HOOK_PS1 } else { HOOK_SH };
    let id = super::name(agent).replace('-', "_");
    text.replace("@ID@", &id)
        .replace("@VERSION@", &version(agent).to_string())
        .replace("@AGENT@", agent.label())
        .replace("@FOLDER@", folder_variable(agent))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Plugin {
    Pi,
    Omp,
    Kilo,
    OpenCode,
    OpenCodeTui,
    /// The folder that version 2 of OpenCode loads. It points to the plugin of the TUI.
    OpenCodeTui2,
    Hermes,
}

/// The hook of an agent that loads it into its own process.
pub(super) fn plugin(plugin: Plugin) -> String {
    let (agent, text) = match plugin {
        Plugin::Pi => (Agent::Pi, include_str!("assets/pi/apollo-agent-state.ts")),
        Plugin::Omp => (Agent::Omp, include_str!("assets/omp/apollo-agent-state.ts")),
        Plugin::Kilo => (Agent::Kilo, include_str!("assets/kilo/apollo-agent-state.js")),
        Plugin::OpenCode => (Agent::OpenCode, include_str!("assets/opencode/apollo-agent-state.js")),
        Plugin::OpenCodeTui => (Agent::OpenCode, include_str!("assets/opencode/apollo-tui-session.js")),
        Plugin::OpenCodeTui2 => (Agent::OpenCode, include_str!("assets/opencode/tui.js")),
        Plugin::Hermes => (Agent::Hermes, include_str!("assets/hermes/__init__.py")),
    };
    text.replace("//= apc.js\n", APC).replace("@VERSION@", &version(agent).to_string())
}

/// Whether a file says at its start that it is ours, in any version. Further down, a person can have
/// written about it.
pub(super) fn has_our_mark(bytes: &[u8]) -> bool {
    bytes.split(|byte| *byte == b'\n').take(10).any(|line| {
        let line = String::from_utf8_lossy(line);
        let line = line.trim();
        let comment = line.strip_prefix("//").or_else(|| line.strip_prefix('#'));
        // The manifest of the plugin for Hermes has only its name.
        line == "name: apollo-agent-state"
            || comment.is_some_and(|text| text.trim_start().starts_with("APOLLO_INTEGRATION_ID="))
    })
}

/// The version that an installed hook says of itself.
pub(super) fn version_in(text: &str) -> Option<u32> {
    text.lines().find_map(|line| {
        line.trim()
            .trim_start_matches(['/', '#'])
            .trim()
            .strip_prefix("APOLLO_INTEGRATION_VERSION=")?
            .trim()
            .parse()
            .ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_hook_is_filled_in_and_says_its_version() {
        for agent in super::super::AGENTS {
            for os in [Os::Macos, Os::Windows] {
                let text = script(agent, os);
                assert!(has_our_mark(text.as_bytes()));
                assert_eq!(version_in(&text), Some(version(agent)));
                let id = super::super::name(agent).replace('-', "_");
                assert!(text.contains(&format!("APOLLO_INTEGRATION_ID={id}\n")));
                assert!(!text.contains("@A") && !text.contains("@F"), "{agent:?}");
            }
        }
        for (which, agent) in [
            (Plugin::Pi, Agent::Pi),
            (Plugin::Omp, Agent::Omp),
            (Plugin::Kilo, Agent::Kilo),
            (Plugin::OpenCode, Agent::OpenCode),
            (Plugin::OpenCodeTui, Agent::OpenCode),
            (Plugin::OpenCodeTui2, Agent::OpenCode),
            (Plugin::Hermes, Agent::Hermes),
        ] {
            let text = plugin(which);
            assert!(has_our_mark(text.as_bytes()), "{which:?}");
            assert_eq!(version_in(&text), Some(version(agent)), "{which:?}");
            assert!(!text.contains("//= apc.js"), "{which:?}");
        }
    }

    #[test]
    fn no_hook_needs_a_program_of_apollo() {
        let mut texts: Vec<_> = [Os::Linux, Os::Windows].map(|os| script(Agent::Claude, os)).into();
        texts.extend([Plugin::Pi, Plugin::Omp, Plugin::Kilo, Plugin::OpenCode].map(plugin));
        texts.extend([Plugin::OpenCodeTui, Plugin::Hermes].map(plugin));
        for text in texts {
            for word in ["APOLLO_BIN_PATH", "APOLLO_PANE_ID", "APOLLO_ENV", "python3"] {
                assert!(!text.contains(word), "{word}");
            }
            assert!(text.contains("APC_TERMINAL_ID"));
        }
    }
}
