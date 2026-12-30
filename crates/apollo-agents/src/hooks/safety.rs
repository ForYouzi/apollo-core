//! What a hook must never do to the files of a person.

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
