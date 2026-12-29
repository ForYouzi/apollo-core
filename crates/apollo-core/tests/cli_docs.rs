//! Human docs use the shipped help, without starting a core or running examples.
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

type Reference = BTreeMap<String, String>;

fn read_help(words: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_apollo-core"))
        .args(words)
        .env("NO_COLOR", "1")
        .env("COLUMNS", "100")
        .output()
        .unwrap();
    assert!(output.status.success(), "help {words:?}: {}", String::from_utf8_lossy(&output.stderr));
    // The usage line has the name it was called by; the examples in the docs keep the short one.
    let help = String::from_utf8(output.stdout).unwrap().replace("\r\n", "\n");
    let called = Path::new(env!("CARGO_BIN_EXE_apollo-core"));
    let help = help.replace(&format!("Usage: {}", called.file_name().unwrap().display()), "Usage: apc");
    let bare = |name: &str| format!("       {name:<17} ");
    help.replace("Usage: apollo-core", "Usage: apc").replace(&bare("apollo-core"), &bare("apc"))
}

fn reference() -> Reference {
    let mut reference = Reference::new();
    let mut pending = vec![String::new()];
    while let Some(path) = pending.pop() {
        let mut words: Vec<_> = path.split_whitespace().collect();
        // The single --help form is the short human tour, not clap's tree.
        if path.is_empty() {
            words.push("--json");
        }
        words.push("--help");
        let help = read_help(&words);
        if let Some((_, commands)) = help.split_once("Commands:\n") {
            for line in commands.lines().take_while(|line| line.starts_with("  ")) {
                let child = line.split_whitespace().next().unwrap();
                if child != "help" {
                    pending.push(format!("{path} {child}").trim().to_owned());
                }
            }
        }
        reference.insert(path, help);
    }
    reference
}

fn flag_value(help: &str, name: &str) -> Option<bool> {
    help.lines().filter(|line| line.starts_with("  ")).find_map(|line| {
        let declaration = line.trim().split("  ").next().unwrap();
        declaration
            .split_whitespace()
            .any(|word| word.trim_end_matches(',') == name)
            .then(|| declaration.contains(['<', '[']))
    })
}

const ENGLISH: &str = "# Commands\n\n[简体中文](Commands-zh-CN)\n\n\
    Generated from the program's own help by `just docs`. Do not edit it by hand.\n\
    [Usage](Usage) is a short tour.\n";
const CHINESE: &str = "# 命令\n\n[English](Commands)\n\n\
    由 `just docs` 根据程序自带的帮助生成，请勿手动编辑。帮助文本只有英文。\n\
    [用法](Usage-zh-CN) 是简短的入门介绍。\n";

fn render(reference: &Reference, intro: &str) -> String {
    let mut doc = String::from(intro);
    for (path, help) in reference {
        let title = format!("apc {path}").trim().to_owned();
        let help = if path.is_empty() { read_help(&["--help"]) } else { help.clone() };
        doc.push_str(&format!("\n## {title}\n\n```text\n{help}```\n"));
    }
    doc
}

fn check_span(span: &str, reference: &Reference) -> Result<(), String> {
    // Quoted payloads are opaque; this is a docs check, not a shell parser.
    let unquoted =
        span.split(['\'', '"']).enumerate().map(|(i, s)| if i % 2 == 0 { s } else { "_" }).collect::<Vec<_>>().join("");
    let tokens: Vec<_> = unquoted.split_whitespace().collect();
    let start = tokens.iter().enumerate().position(|(i, w)| {
        *w == "apc" && (tokens[..i].iter().all(|w| w.contains('=')) || i > 0 && tokens[i - 1] == "|")
    });
    if start.is_none() && !tokens.first().is_some_and(|w| w.starts_with("--") && *w != "---") {
        return Ok(());
    }
    let mut path = String::new();
    let mut i = start.map_or(0, |i| i + 1);
    while i < tokens.len() {
        let word = tokens[i];
        if matches!(word, "--" | "#" | "|" | ";" | "&&") {
            break;
        }
        if word.starts_with("--") {
            let flag = word.split('=').next().unwrap();
            let known = if start.is_some() {
                flag_value(&reference[&path], flag).or_else(|| flag_value(&reference[""], flag))
            } else {
                reference.values().find_map(|help| flag_value(help, flag))
            }
            .or_else(|| ["--skill", "--licenses"].contains(&flag).then_some(false));
            let Some(takes_value) = known else {
                return Err(format!("unknown flag {flag} for apc {path}"));
            };
            if takes_value && !word.contains('=') {
                i += 1;
            }
        } else if start.is_some() && !word.starts_with('-') {
            if path.is_empty() || reference.keys().any(|p| p.starts_with(&format!("{path} "))) {
                if word.starts_with(['<', '[']) {
                    break;
                }
                path = format!("{path} {word}").trim().into();
                if !reference.contains_key(&path) {
                    return Err(format!("unknown command apc {path}"));
                }
            } else if matches!(path.as_str(), "run" | "exec") {
                break;
            }
        }
        i += 1;
    }
    Ok(())
}

fn check_markdown(path: &str, text: &str, reference: &Reference) -> Vec<String> {
    let mut errors = Vec::new();
    for (line, source) in text.lines().enumerate() {
        for span in source.split('`') {
            if let Err(error) = check_span(span, reference) {
                errors.push(format!("{path}:{}: {error}", line + 1));
            }
        }
    }
    errors
}

#[test]
fn help_reference_and_examples_are_current() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let reference = reference();
    for (page, intro) in [("wiki/Commands.md", ENGLISH), ("wiki/Commands-zh-CN.md", CHINESE)] {
        let (generated, rendered) = (root.join(page), render(&reference, intro));
        if std::env::var_os("APC_UPDATE_DOCS").is_some() {
            std::fs::write(&generated, &rendered).unwrap();
        }
        let have = std::fs::read_to_string(generated).unwrap_or_default().replace("\r\n", "\n");
        assert_eq!(have, rendered, "{page} is stale; run just docs");
    }
    let mut paths = vec![root.join("README.md")];
    paths.extend(std::fs::read_dir(root.join("wiki")).unwrap().map(|entry| entry.unwrap().path()).filter(|p| {
        let name = p.file_name().unwrap().to_str().unwrap();
        name.ends_with(".md") && !name.starts_with("Commands")
    }));
    paths.sort();
    let errors: Vec<_> = paths
        .into_iter()
        .flat_map(|path| {
            check_markdown(
                path.strip_prefix(&root).unwrap().to_str().unwrap(),
                &std::fs::read_to_string(&path).unwrap(),
                &reference,
            )
        })
        .collect();
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

#[test]
fn checker_catches_drift_without_treating_program_arguments_as_apc_flags() {
    let reference = reference();
    for good in [
        "apc machine add --via 'ssh -p 2222 host' --name box",
        "apc run --bg pi --provider whatever",
        "apc exec --on box git diff --stat",
        "apc file read --on box /srv/app/a.rs --limit 10",
        "apc send review 'check apc nonsense --not-an-apc-flag'",
        "--via",
        "--old X --new Y",
        "APC_SESSION=scratch apc ls",
        "printf hello | apc exec -i cat",
    ] {
        assert!(check_span(good, &reference).is_ok(), "{good}");
    }
    for bad in [
        "apc made-up",
        "apc machine nope",
        "apc run --bgg pi",
        "apc ls --via box",
        "apc --agent-help",
        "--agent-help",
        "--old X --typo Y",
    ] {
        assert!(check_span(bad, &reference).is_err(), "{bad}");
    }
    let errors = check_markdown("README.md", "prose apc nonsense\n`apc nope`\n```sh\napc ls --oops\n```", &reference);
    assert_eq!(errors.len(), 2);
    assert!(errors[0].starts_with("README.md:2:"));
    assert!(errors[1].starts_with("README.md:4:"));
}
