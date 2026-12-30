//! Edits of settings in TOML. All text of the person stays, with the ends of its lines.

use toml_edit::{DocumentMut, Item, Value, value};

use super::command::hook_command;
use super::config_edit::{KIMI_CONFIG_BLOCK_BEGIN, KIMI_CONFIG_BLOCK_END, KIMI_HOOK_EVENTS};
use crate::agent::Os;

const MARK: char = '\u{feff}';

/// The reason says where, and nothing of what is written there: it can end up in a log.
fn parse(text: &str) -> Result<DocumentMut, String> {
    text.strip_prefix(MARK).unwrap_or(text).parse().map_err(|error: toml_edit::TomlError| {
        let line = error.span().map_or(1, |span| text[..span.start.min(text.len())].matches('\n').count() + 1);
        format!("line {line} is not valid TOML")
    })
}

/// How the lines of a text end.
fn line_end(text: &str) -> &'static str {
    match text.find('\n') {
        Some(at) if text[..at].ends_with('\r') => "\r\n",
        _ => "\n",
    }
}

/// `after` with the line ends that `before` has. The parser has only one kind.
fn with_line_ends(before: &str, after: &str) -> String {
    fn parts(line: &str) -> (&str, &str) {
        let text = line.trim_end_matches('\n').trim_end_matches('\r');
        (text, &line[text.len()..])
    }
    let end = line_end(before);
    let mut old = before.split_inclusive('\n').map(parts);
    let mut lines = after.split_inclusive('\n').map(|line| parts(line).0).peekable();
    let mut out = String::with_capacity(before.len() + 32);
    while let Some(line) = lines.next() {
        out.push_str(line);
        let mut rest = old.clone();
        let own = rest.find(|(text, _)| *text == line).map(|(_, own)| own);
        if own.is_some() {
            old = rest;
        }
        // Only the last line can have none.
        out.push_str(own.filter(|own| !own.is_empty() || lines.peek().is_none()).unwrap_or(end));
    }
    out
}

/// Sets `[features] hooks = true`, in whatever way the person wrote that table.
pub(super) fn build_codex_config_with_hooks(content: &str) -> Result<String, String> {
    let mut document = parse(content)?;
    let after = match document.get_mut("features") {
        None => {
            let end = line_end(content);
            let mut text = content.trim_end_matches(['\r', '\n']).to_owned();
            if !text.trim_start_matches(MARK).is_empty() {
                text.push_str(end);
                text.push_str(end);
            }
            text + &format!("[features]{end}hooks = true{end}")
        }
        Some(features) => {
            let features = features.as_table_like_mut().ok_or("`features` is no table")?;
            let old_name = features.remove("codex_hooks").is_some();
            match features.get_mut("hooks").map(Item::as_value_mut) {
                Some(Some(hooks)) if hooks.as_bool() == Some(true) && !old_name => return Ok(content.to_owned()),
                Some(Some(hooks)) => {
                    let decor = hooks.decor().clone();
                    *hooks = Value::from(true);
                    *hooks.decor_mut() = decor;
                }
                Some(None) => return Err("`features.hooks` is a table".to_owned()),
                None => {
                    features.insert("hooks", value(true));
                }
            }
            let text = content.trim_start_matches(MARK);
            let mark = &content[..content.len() - text.len()];
            format!("{mark}{}", with_line_ends(text, &document.to_string()))
        }
    };
    let is_right = parse(&after)?.get("features").and_then(|features| features.get("hooks")?.as_bool()) == Some(true);
    is_right.then_some(after).ok_or_else(|| "`features.hooks` can't be set".to_owned())
}

/// The settings with a table for each event at their end, between two marks.
pub(super) fn build_kimi_config_with_hooks(content: &str, os: Os, hook_path: &str) -> Result<String, String> {
    parse(content)?;
    let end = line_end(content);
    let mut after = remove_kimi_config_block(content)?.trim_end_matches(['\r', '\n']).to_owned();
    if !after.is_empty() {
        after.push_str(end);
        after.push_str(end);
    }
    let mut block = format!("{KIMI_CONFIG_BLOCK_BEGIN}\n");
    for (event, matcher, action) in KIMI_HOOK_EVENTS {
        block.push_str(&kimi_hook_table(event, matcher, os, hook_path, action));
    }
    block.push_str(KIMI_CONFIG_BLOCK_END);
    block.push('\n');
    after.push_str(&block.replace('\n', end));
    match parse(&after) {
        Ok(_) => Ok(after),
        Err(_) => Err("`hooks` is written in a form that nothing can be added to: use [[hooks]]".to_owned()),
    }
}

fn kimi_hook_table(event: &str, matcher: Option<&str>, os: Os, hook_path: &str, action: &str) -> String {
    let command = hook_command(os, hook_path, Some(action));
    let matcher = matcher.map(|matcher| format!("matcher = {}\n", toml_basic_string(matcher))).unwrap_or_default();
    format!(
        "[[hooks]]\nevent = {}\n{matcher}command = {}\ntimeout = 10\n\n",
        toml_basic_string(event),
        toml_basic_string(&command)
    )
}

/// Takes out what is between our two marks. With only one of them, nobody can tell what is ours.
pub(super) fn remove_kimi_config_block(content: &str) -> Result<String, String> {
    let (mut kept, mut inside, mut removed) = (String::with_capacity(content.len()), false, false);
    for line in content.split_inclusive('\n') {
        let mark = [KIMI_CONFIG_BLOCK_BEGIN, KIMI_CONFIG_BLOCK_END].iter().position(|mark| line.trim() == *mark);
        match (mark, inside) {
            (Some(0), false) => {
                (inside, removed) = (true, true);
                // The empty line before it is ours too.
                for end in ["\r\n", "\n"] {
                    if kept.ends_with(&end.repeat(2)) {
                        kept.truncate(kept.len() - end.len());
                    }
                }
            }
            (Some(1), true) => inside = false,
            (Some(_), _) => return Err(unpaired()),
            (None, true) => {}
            (None, false) => kept.push_str(line),
        }
    }
    if inside {
        return Err(unpaired());
    }
    if !removed {
        return Ok(content.to_owned());
    }
    // As if there never was one at its end.
    for end in ["\r\n", "\n"] {
        while kept.ends_with(&end.repeat(2)) {
            kept.truncate(kept.len() - end.len());
        }
    }
    if kept.trim_matches(['\r', '\n']).is_empty() {
        kept.clear();
    }
    if parse(content).is_ok() && parse(&kept).is_err() {
        return Err("what is left would not be valid TOML".to_owned());
    }
    Ok(kept)
}

fn unpaired() -> String {
    format!(
        "only one of the lines `{KIMI_CONFIG_BLOCK_BEGIN}` and `{KIMI_CONFIG_BLOCK_END}` is there: remove the hooks of apollo and that line by hand"
    )
}

fn toml_basic_string(value: &str) -> String {
    let mut result = String::with_capacity(value.len() + 2);
    result.push('"');
    for ch in value.chars() {
        match ch {
            '"' => result.push_str("\\\""),
            '\\' => result.push_str("\\\\"),
            '\u{08}' => result.push_str("\\b"),
            '\t' => result.push_str("\\t"),
            '\n' => result.push_str("\\n"),
            '\u{0c}' => result.push_str("\\f"),
            '\r' => result.push_str("\\r"),
            ch if ch <= '\u{1f}' || ch == '\u{7f}' => {
                result.push_str(&format!("\\u{:04X}", ch as u32));
            }
            ch => result.push(ch),
        }
    }
    result.push('"');
    result
}
