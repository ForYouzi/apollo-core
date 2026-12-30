//! What a hook must never do to the files of a person.

use std::cell::RefCell;

use serde_json::{Value, json};

use super::examples::Memory;
use super::*;

fn mac() -> Machine {
    Machine { os: Os::Macos, home: "/home/me".to_owned(), env: BTreeMap::new() }
}

/// Installs a hook, and answers what is in this file then.
fn installed(agent: Agent, path: &str, text: &str) -> Result<String, String> {
    let mut disk = Memory::with(&[(path, text)]);
    disk.carry_out(&install(agent, &mac(), &disk)?);
    // Once more changes nothing.
    let again = install(agent, &mac(), &disk)?;
    assert!(!again.steps.iter().any(|step| matches!(step, Step::Change { .. })), "{:?}", again.steps);
    Ok(disk.text(path).to_owned())
}

const CODEX: &str = "/home/me/.codex/config.toml";
const KIMI: &str = "/home/me/.kimi-code/config.toml";

#[test]
fn every_way_to_write_the_features_of_codex_is_known() {
    for (before, after) in [
        ("", "[features]\nhooks = true\n"),
        ("# mine\nmodel = \"x\"\n\n# last\n", "# mine\nmodel = \"x\"\n\n# last\n\n[features]\nhooks = true\n"),
        ("[ features ] # f\nother = true\n", "[ features ] # f\nother = true\nhooks = true\n"),
        ("[\"features\"]\nother = true\n\n[tui]\n", "[\"features\"]\nother = true\nhooks = true\n\n[tui]\n"),
        ("['features']\n'hooks' = false # why\n", "['features']\n'hooks' = true # why\n"),
        ("features = { other = true }\nb = 1\n", "features = { other = true , hooks = true }\nb = 1\n"),
        ("features.other = true\n[tui]\n", "features.other = true\nfeatures.hooks = true\n[tui]\n"),
        ("[features]\ncodex_hooks = true\n", "[features]\nhooks = true\n"),
        (
            "text = \"\"\"\n[features]\nhooks = true\n\"\"\"\n",
            "text = \"\"\"\n[features]\nhooks = true\n\"\"\"\n\n[features]\nhooks = true\n",
        ),
        // The ends of its lines, and what a file starts and ends with, stay.
        ("\u{feff}a = 1\r\n[features]\r\nb = 1", "\u{feff}a = 1\r\n[features]\r\nb = 1\r\nhooks = true\r\n"),
        ("a = 1\r\n[features]\r\nhooks = false\r\n[b]\r\nc = 1", "a = 1\r\n[features]\r\nhooks = true\r\n[b]\r\nc = 1"),
        ("a = 1\r\n", "a = 1\r\n\r\n[features]\r\nhooks = true\r\n"),
    ] {
        assert_eq!(installed(Agent::Codex, CODEX, before).as_deref(), Ok(after), "{before:?}");
        let read: toml::Table = toml::from_str(after.trim_start_matches('\u{feff}')).unwrap();
        assert_eq!(read["features"]["hooks"].as_bool(), Some(true));
    }
    for right in ["[ features ]\r\nhooks=true", "features = {hooks = true}\n", "features.hooks = true # yes\n"] {
        assert_eq!(installed(Agent::Codex, CODEX, right).as_deref(), Ok(right));
    }
}

#[test]
fn settings_that_nobody_can_read_are_not_changed() {
    for (agent, path, text) in [
        (Agent::Codex, CODEX, "model = \n"),
        (Agent::Codex, CODEX, "[features]\na = 1\n[features]\nb = 1\n"),
        (Agent::Codex, CODEX, "features = 3\n"),
        (Agent::Codex, CODEX, "[[features]]\na = 1\n"),
        (Agent::Codex, CODEX, "[features.hooks]\na = 1\n"),
        (Agent::Kimi, KIMI, "model = \n"),
        // A list in this form can't get another entry behind it.
        (Agent::Kimi, KIMI, "hooks = [{event = \"Stop\", command = \"say done\"}]\n"),
    ] {
        let why = installed(agent, path, text).unwrap_err();
        assert!(why.starts_with(path), "{why}");
        // It says where, and nothing of what is in the file.
        assert!(!why.contains("model") && !why.contains("say done"), "{why}");
    }
}

/// The lines between our marks go, and nothing else.
#[test]
fn a_block_without_its_end_takes_nothing_of_the_person_away() {
    let mut disk = Memory::with(&[(KIMI, "a = 1\r\n")]);
    disk.carry_out(&install(Agent::Kimi, &mac(), &disk).unwrap());
    let whole = format!("{}\r\n[mine]\r\nb = 2\r\n", disk.text(KIMI));
    let without = |mark: &str| whole.replace(&format!("{mark}\r\n"), "");
    let begin = "# >>> apollo kimi integration";
    let end = "# <<< apollo kimi integration";
    assert_eq!(whole.matches(begin).count() + whole.matches(end).count(), 2);
    for broken in [without(end), without(begin), whole.replace(end, begin), whole.replace(begin, end)] {
        disk.files.insert(KIMI.to_owned(), broken.into());
        for plan in [install(Agent::Kimi, &mac(), &disk), remove(Agent::Kimi, &mac(), &disk)] {
            let why = plan.unwrap_err();
            assert!(why.starts_with(KIMI) && why.contains(">>>"), "{why}");
        }
    }
    disk.files.insert(KIMI.to_owned(), whole.into());
    disk.carry_out(&remove(Agent::Kimi, &mac(), &disk).unwrap());
    assert_eq!(disk.text(KIMI), "a = 1\r\n\r\n[mine]\r\nb = 2\r\n");
    // Ours goes also when the rest of the file is broken already.
    let mut disk = Memory::with(&[(KIMI, "a = 1\n")]);
    disk.carry_out(&install(Agent::Kimi, &mac(), &disk).unwrap());
    let broken = format!("{}b =\n", disk.text(KIMI));
    disk.files.insert(KIMI.to_owned(), broken.into());
    disk.carry_out(&remove(Agent::Kimi, &mac(), &disk).unwrap());
    assert_eq!(disk.text(KIMI), "a = 1\nb =\n");
}

/// The settings of a person can have an example of our lines in a text or a list.
#[test]
fn marks_in_a_value_are_no_marks() {
    let begin = "# >>> apollo kimi integration";
    let end = "# <<< apollo kimi integration";
    let example = format!("{begin}\n[[hooks]]\nevent = \"Stop\"\ncommand = \"mine\"\n{end}\n");
    for mine in [
        format!("note = \"\"\"\n{example}\"\"\"\nb = 1\n"),
        format!("note = '''\n{example}'''\nb = 1\n"),
        // Ends that look like others: an escaped quote, two more quotes, a mark behind a text.
        format!("note = \"\"\"\\\"\"\"\n{example}\"\"\"\"\"\nb = 1\n").replace("\\\"\"\"", "\\\"\"x"),
        format!("a = \"# '''\" # \"\"\"\nnote = '''\n{example}''\n'''\nb = ['x', \"]\"]\n"),
        format!("[\"a\\\"b\"]\nnote = \"\"\"x\\\\\"\"\"\nother = \"\"\"\n{example}\"\"\"\n"),
        format!("list = [\n{begin}\n1,\n{end}\n]\nb = 1\n"),
        // Only one of them.
        format!("note = \"\"\"\n{begin}\n\"\"\"\n"),
    ] {
        let settings: toml::Table = toml::from_str(&mine).unwrap();
        let mut disk = Memory::with(&[(KIMI, &mine)]);
        // Installed, once more as an update, and removed.
        for _ in 0..2 {
            disk.carry_out(&install(Agent::Kimi, &mac(), &disk).unwrap());
            let mut now: toml::Table = toml::from_str(disk.text(KIMI)).unwrap();
            assert_eq!(now.remove("hooks").unwrap().as_array().unwrap().len(), 12);
            assert_eq!(now, settings, "{mine}");
            assert!(disk.text(KIMI).starts_with(&mine), "{mine}");
        }
        disk.carry_out(&remove(Agent::Kimi, &mac(), &disk).unwrap());
        assert_eq!(disk.text(KIMI), mine);
    }
}

#[test]
fn what_a_person_put_between_our_marks_stays() {
    let mut disk = Memory::with(&[(KIMI, "a = 1\n")]);
    disk.carry_out(&install(Agent::Kimi, &mac(), &disk).unwrap());
    let ours = disk.text(KIMI).to_owned();
    let end = "# <<< apollo kimi integration";
    let own_hook = "[[hooks]]\nevent = \"Stop\"\ncommand = \"say done\"\n";
    for mine in [own_hook, "# a note\n", "[mine]\nb = 1\n", "[[hooks]]\n", "[[hooks]]\nmine = 1\n"] {
        disk.files.insert(KIMI.to_owned(), ours.replace(end, &format!("{mine}{end}")).into());
        for plan in [install(Agent::Kimi, &mac(), &disk), remove(Agent::Kimi, &mac(), &disk)] {
            let why = plan.unwrap_err();
            assert!(why.starts_with(KIMI) && why.contains("move it out"), "{why}");
        }
    }
    // Another version wrote another event, for a hook in another place.
    let old = "[[hooks]]\nevent = \"Old\"\ncommand = \"bash '/x/apollo-agent-state.sh' y\"\ntimeout = 5\n\n";
    let old = format!("a = 1\n\n# >>> apollo kimi integration\n{old}{end}\n");
    disk.files.insert(KIMI.to_owned(), old.into());
    disk.carry_out(&install(Agent::Kimi, &mac(), &disk).unwrap());
    assert_eq!(disk.text(KIMI), ours);
}

/// A person can write about our hook in a file that has its name.
#[test]
fn a_mark_further_down_makes_no_file_ours() {
    let path = "/home/me/.pi/agent/extensions/apollo-agent-state.ts";
    let far = format!("{}// APOLLO_INTEGRATION_ID=pi\n", "export {}\n".repeat(10));
    for mine in ["export const help = 'APOLLO_INTEGRATION_ID=pi'\n", &far] {
        let disk = Memory::with(&[(path, mine)]);
        assert!(install(Agent::Pi, &mac(), &disk).unwrap_err().contains(path), "{mine}");
        assert_eq!(remove(Agent::Pi, &mac(), &disk).unwrap().steps, []);
    }
}

fn text_of(disk: &Memory, path: &str) -> Option<String> {
    disk.files.contains_key(path).then(|| disk.text(path).to_owned())
}

#[test]
fn a_file_that_is_not_ours_is_never_replaced_or_removed() {
    let mine = "#!/bin/sh\necho mine\n";
    for agent in AGENTS {
        let hook = check(agent, &mac(), &Memory::default()).unwrap().unwrap().path;
        let others: Vec<String> = match agent {
            Agent::Hermes => vec!["/home/me/.hermes/plugins/apollo-agent-state/plugin.yaml".into()],
            Agent::OpenCode => ["apollo-tui-session.js", "apollo-opencode/tui.js"]
                .map(|name| format!("/home/me/.config/opencode/{name}"))
                .into(),
            _ => vec![],
        };
        for path in others.into_iter().chain([hook]) {
            let mut disk = Memory::with(&[(&path, mine), (&format!("{}/x", needs(agent, &mac()).pop().unwrap()), "")]);
            let why = install(agent, &mac(), &disk).unwrap_err();
            assert!(why.contains(&path), "{agent:?}: {why}");
            disk.carry_out(&remove(agent, &mac(), &disk).unwrap());
            assert_eq!(disk.text(&path), mine, "{agent:?}");
            assert_eq!(check(agent, &mac(), &disk).unwrap().unwrap().state, HookState::NotInstalled, "{agent:?}");
            // An empty one has nothing to lose, and one of another version is ours.
            for ours in ["", "# APOLLO_INTEGRATION_ID=x\n# APOLLO_INTEGRATION_VERSION=1\n"] {
                disk.files.insert(path.clone(), ours.into());
                assert!(install(agent, &mac(), &disk).is_ok(), "{agent:?}");
            }
        }
    }
}

/// Grok reads every file in its folder, so a person can have put something into ours.
#[test]
fn what_a_person_wrote_into_the_file_for_grok_stays() {
    let path = "/home/me/.grok/hooks/apollo.json";
    let mine = r#"{"hooks": {"SessionStart": [{"hooks": [{"type": "command", "command": "echo mine"}]}], "Stop": [{"hooks": [{"type": "command", "command": "say done"}]}]}}"#;
    let mut disk = Memory::with(&[(path, mine)]);
    disk.carry_out(&install(Agent::Grok, &mac(), &disk).unwrap());
    let state = |disk: &Memory| check(Agent::Grok, &mac(), disk).unwrap().unwrap().state;
    assert_eq!(state(&disk), HookState::Current);
    let settings: Value = serde_json::from_str(disk.text(path)).unwrap();
    assert_eq!(settings["hooks"]["SessionStart"].as_array().unwrap().len(), 2);
    assert_eq!(settings["hooks"]["Stop"][0]["hooks"][0]["command"], "say done");
    disk.carry_out(&remove(Agent::Grok, &mac(), &disk).unwrap());
    assert_eq!(disk.text(path), mine);
    // Without anything of a person the file goes.
    let mut disk = Memory::with(&[("/home/me/.grok/x", "")]);
    disk.carry_out(&install(Agent::Grok, &mac(), &disk).unwrap());
    assert!(text_of(&disk, path).is_some());
    disk.carry_out(&remove(Agent::Grok, &mac(), &disk).unwrap());
    assert_eq!(text_of(&disk, path), None);
    // What nobody can read is not thrown away.
    let broken = Memory::with(&[(path, "{not json")]);
    assert!(install(Agent::Grok, &mac(), &broken).unwrap_err().contains(path));
}

#[test]
fn a_block_of_antigravity_that_has_our_name_keeps_what_a_person_wrote() {
    let path = "/home/me/.gemini/config/hooks.json";
    let mine = json!({"apollo": {
        "PreInvocation": [{"type": "command", "command": "echo mine"}],
        "Stop": [{"type": "command", "command": "say done"}],
    }});
    let mut disk = Memory::with(&[(path, &mine.to_string())]);
    disk.carry_out(&install(Agent::Antigravity, &mac(), &disk).unwrap());
    let settings: Value = serde_json::from_str(disk.text(path)).unwrap();
    assert_eq!(settings["apollo"]["PreInvocation"].as_array().unwrap().len(), 2);
    assert_eq!(settings["apollo"]["Stop"], mine["apollo"]["Stop"]);
    disk.carry_out(&remove(Agent::Antigravity, &mac(), &disk).unwrap());
    assert_eq!(serde_json::from_str::<Value>(disk.text(path)).unwrap(), mine);
    // One that is no block at all.
    let other = Memory::with(&[(path, r#"{"apollo": "11"}"#)]);
    assert!(install(Agent::Antigravity, &mac(), &other).unwrap_err().contains(path));
    assert_eq!(remove(Agent::Antigravity, &mac(), &other).unwrap().steps, []);
}

/// After a write that failed, a person has to see that something is missing, and an update repairs it.
#[test]
fn a_hook_that_no_setting_starts_is_out_of_date() {
    for agent in AGENTS {
        let mut disk = Memory::with(&[(&format!("{}/x", needs(agent, &mac()).pop().unwrap()), "")]);
        let state = |disk: &Memory| check(agent, &mac(), disk).unwrap().unwrap().state;
        let plan = install(agent, &mac(), &disk).unwrap();
        disk.carry_out(&plan);
        assert_eq!(state(&disk), HookState::Current, "{agent:?}");
        let settings = plan.steps.iter().filter_map(|step| match step {
            Step::Change { path, .. } => Some(path),
            _ => None,
        });
        for path in settings {
            let mut without = disk.clone();
            without.files.remove(path);
            // Only the second OpenCode has this one, and it writes it itself.
            let expected = if path.ends_with("/cli.json") { HookState::Current } else { HookState::Outdated };
            assert_eq!(state(&without), expected, "{agent:?} without {path}");
            without.carry_out(&install(agent, &mac(), &without).unwrap());
            assert_eq!(state(&without), HookState::Current, "{agent:?}");
            // What nobody can read is no reason to fail: the list of all hooks needs an answer.
            without.files.insert(path.clone(), "{".into());
            assert_eq!(state(&without), HookState::Outdated, "{agent:?} with a broken {path}");
        }
    }
    // One of two parts is missing, or it is turned off.
    let mut disk = Memory::with(&[("/home/me/.codex/x", "")]);
    disk.carry_out(&install(Agent::Codex, &mac(), &disk).unwrap());
    disk.files.insert(CODEX.to_owned(), "[features]\nhooks = false\n".into());
    assert_eq!(check(Agent::Codex, &mac(), &disk).unwrap().unwrap().state, HookState::Outdated);
}

/// A machine where somebody saves a file each time after it was read.
struct Busy(Memory, RefCell<BTreeMap<String, usize>>);

impl Files for Busy {
    fn read(&self, path: &str) -> Result<Option<Vec<u8>>, String> {
        let mut read = self.1.borrow_mut();
        let times = read.entry(path.to_owned()).or_default();
        *times += 1;
        if *times == 1 { self.0.read(path) } else { Ok(Some(b"saved meanwhile".to_vec())) }
    }

    fn is_folder(&self, path: &str) -> Result<bool, String> {
        self.0.is_folder(path)
    }
}

/// What a plan says was there is what it was made from. Else a client would write over what somebody
/// saved in between.
#[test]
fn a_plan_looks_at_every_file_once() {
    for agent in AGENTS {
        let clean = Memory::with(&[(&format!("{}/x", needs(agent, &mac()).pop().unwrap()), "")]);
        let mut done = clean.clone();
        done.carry_out(&install(agent, &mac(), &clean).unwrap());
        type Do = fn(Agent, &Machine, &dyn Files) -> Result<Plan, String>;
        for (disk, plan) in [(&clean, install as Do), (&done, install), (&done, remove)] {
            let busy = Busy(disk.clone(), RefCell::default());
            let plan = plan(agent, &mac(), &busy).unwrap();
            for step in plan.steps {
                match step {
                    Step::Change { path, before, .. } | Step::Put { path, before, .. } => {
                        assert_eq!(before, disk.files.get(&path).cloned(), "{agent:?}: {path}");
                    }
                    Step::Remove { path, before } => {
                        assert_eq!(Some(&before), disk.files.get(&path), "{agent:?}: {path}");
                    }
                    Step::RemoveFolder { .. } => {}
                }
            }
            let often: Vec<_> = busy.1.into_inner().into_iter().filter(|(_, times)| *times > 1).collect();
            assert_eq!(often, [], "{agent:?}");
        }
        let busy = Busy(done, RefCell::default());
        assert_eq!(check(agent, &mac(), &busy).unwrap().unwrap().state, HookState::Current, "{agent:?}");
    }
}

/// Core decides whether an agent that ended comes back: when the computer stops, it has to. So no
/// hook may say anything at an end.
#[test]
fn no_hook_runs_when_its_agent_ends() {
    let is_end = |event: &str| {
        let event = event.to_lowercase().replace(['_', '-', '.'], "");
        ["sessionend", "sessionstop", "shutdown", "exit", "quit", "terminat", "dispose", "finalize"]
            .iter()
            .any(|end| event.contains(end))
    };
    for agent in AGENTS {
        let events: Vec<&str> = match agent {
            Agent::Kimi => config_edit::KIMI_HOOK_EVENTS.iter().map(|(event, ..)| *event).collect(),
            // These listen in their own plugin, which has a test of its own.
            Agent::Pi | Agent::Omp | Agent::OpenCode | Agent::Kilo | Agent::Hermes => continue,
            _ => agents::commands(agent).unwrap().events.iter().map(|(event, _)| *event).collect(),
        };
        assert!(!events.is_empty() && !events.iter().any(|event| is_end(event)), "{agent:?}: {events:?}");
    }
    for plugin in [scripts::Plugin::Pi, scripts::Plugin::Kilo, scripts::Plugin::OpenCode, scripts::Plugin::Hermes] {
        let text = scripts::plugin(plugin);
        for end in ["shutdown", "session_end", "session_finalize", "SIGTERM", "beforeExit", "process.on("] {
            assert!(!text.contains(end), "{plugin:?}: {end}");
        }
    }
}
