//! Edits of settings in TOML. All text of the person stays, with the ends of its lines.

use toml_edit::{DocumentMut, Item, Value, value};

use super::Machine;
use super::command::{hook_command, words_of};
use super::config_edit::{KIMI_CONFIG_BLOCK_BEGIN, KIMI_CONFIG_BLOCK_END, KIMI_HOOK_EVENTS};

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
pub(super) fn with_line_ends(before: &str, after: &str) -> String {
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
pub(super) fn build_kimi_config_with_hooks(
    content: &str,
    machine: &Machine,
    hook_path: &str,
) -> Result<String, String> {
    parse(content)?;
    let end = line_end(content);
    let mut after = remove_kimi_config_block(content)?.trim_end_matches(['\r', '\n']).to_owned();
    if !after.is_empty() {
        after.push_str(end);
        after.push_str(end);
    }
    let mut block = format!("{KIMI_CONFIG_BLOCK_BEGIN}\n");
    for (event, matcher, action) in KIMI_HOOK_EVENTS {
        block.push_str(&kimi_hook_table(event, matcher, machine, hook_path, action));
    }
    block.push_str(KIMI_CONFIG_BLOCK_END);
    block.push('\n');
    after.push_str(&block.replace('\n', end));
    match parse(&after) {
        Ok(_) => Ok(after),
        Err(_) => Err("`hooks` is written in a form that nothing can be added to: use [[hooks]]".to_owned()),
    }
}

fn kimi_hook_table(event: &str, matcher: Option<&str>, machine: &Machine, hook_path: &str, action: &str) -> String {
    let command = hook_command(machine, hook_path, Some(action));
    let matcher = matcher.map(|matcher| format!("matcher = {}\n", toml_basic_string(matcher))).unwrap_or_default();
    format!(
        "[[hooks]]\nevent = {}\n{matcher}command = {}\ntimeout = 10\n\n",
        toml_basic_string(event),
        toml_basic_string(&command)
    )
}

/// The lines of a text, each with whether it begins outside of every value. A text of several lines or
/// a list can hold what looks like a line of ours.
fn lines_and_places(content: &str) -> impl Iterator<Item = (&str, bool)> {
    // The quotes of the text of several lines that is open, and how many lists and tables are.
    let (mut open, mut depth) = (None::<&str>, 0_usize);
    content.split_inclusive('\n').map(move |line| {
        let outside = open.is_none() && depth == 0;
        let mut rest = line;
        while let Some(first) = rest.chars().next() {
            let next = match (open, first) {
                (Some(quotes), _) if rest.starts_with(quotes) => {
                    open = None;
                    // Up to two more belong to the text.
                    let more = rest[quotes.len()..].chars().take(2).take_while(|ch| quotes.starts_with(*ch));
                    quotes.len() + more.count()
                }
                (Some(quotes), _) => in_text(rest, first, quotes),
                (None, '#') => break,
                (None, '"' | '\'') => {
                    let quotes = if first == '"' { "\"\"\"" } else { "'''" };
                    if rest.starts_with(quotes) {
                        open = Some(quotes);
                        quotes.len()
                    } else {
                        // It ends in this line.
                        let mut at = 1;
                        while let Some(ch) = rest[at..].chars().next().filter(|ch| *ch != first) {
                            at += in_text(&rest[at..], ch, quotes);
                        }
                        (at + 1).min(rest.len())
                    }
                }
                (None, _) => {
                    match first {
                        '[' | '{' => depth += 1,
                        ']' | '}' => depth = depth.saturating_sub(1),
                        _ => {}
                    }
                    first.len_utf8()
                }
            };
            rest = &rest[next..];
        }
        (line, outside)
    })
}

/// How far to go on in a text with these quotes. Between `"`, a `\` takes the next one with it.
fn in_text(rest: &str, first: char, quotes: &str) -> usize {
    let escaped = rest.chars().nth(1).filter(|_| first == '\\' && quotes.starts_with('"'));
    first.len_utf8() + escaped.map_or(0, char::len_utf8)
}

/// Whether nothing but hooks of ours is there, as any version wrote them.
fn is_ours(block: &str) -> bool {
    let is_known = |line: &str| {
        let field = line.split_once('=').map_or("", |(field, _)| field.trim());
        line.is_empty() || line == "[[hooks]]" || ["event", "matcher", "command", "timeout"].contains(&field)
    };
    let Ok(document) = parse(block) else {
        return false;
    };
    let hooks = document.get("hooks").and_then(Item::as_array_of_tables);
    block.lines().all(|line| is_known(line.trim()))
        && hooks.is_none_or(|hooks| {
            hooks.iter().all(|hook| {
                let command = hook.get("command").and_then(Item::as_str);
                command.is_some_and(|command| words_of(command).contains("apollo-agent-state."))
            })
        })
}

/// Takes out what is between our two marks. With only one of them, or with something else in between,
/// nobody can tell what is ours.
pub(super) fn remove_kimi_config_block(content: &str) -> Result<String, String> {
    let (mut kept, mut block, mut removed) = (String::with_capacity(content.len()), None::<String>, false);
    for (line, outside) in lines_and_places(content) {
        let marks = [KIMI_CONFIG_BLOCK_BEGIN, KIMI_CONFIG_BLOCK_END];
        match (marks.iter().position(|mark| outside && line.trim() == *mark), &mut block) {
            (Some(0), None) => {
                (block, removed) = (Some(String::new()), true);
                // The empty line before it is ours too.
                for end in ["\r\n", "\n"] {
                    if kept.ends_with(&end.repeat(2)) {
                        kept.truncate(kept.len() - end.len());
                    }
                }
            }
            (Some(1), Some(ours)) if is_ours(ours) => block = None,
            (Some(1), Some(_)) => {
                return Err(format!(
                    "something that is not of apollo is between the lines `{KIMI_CONFIG_BLOCK_BEGIN}` and `{KIMI_CONFIG_BLOCK_END}`: move it out"
                ));
            }
            (Some(_), _) => return Err(unpaired()),
            (None, Some(ours)) => ours.push_str(line),
            (None, None) => kept.push_str(line),
        }
    }
    if block.is_some() {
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
