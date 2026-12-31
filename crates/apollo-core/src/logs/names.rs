//! How a line says which terminal it is about: by address, and by what a person calls it.

use crate::terminals::{Registry, Terminal, address};
use serde_json::Value;

/// What a line calls each name, and the label a client keeps it in: those that a person gave. Never
/// `names`, which can be the title of a session.
const NAMES: [(&str, &str); 3] =
    [("agent", "apollo.name"), ("pane", "apollo.given-pane"), ("space", "apollo.given-space")];
const LONGEST: usize = 60;
const MOST: usize = 10;

/// `t7 (web, agent "Fix login", pane "server", space "storefront")`, with the names there are.
fn known_as<'a>(address: &str, name: Option<&str>, label: impl Fn(&str) -> Option<&'a str>) -> String {
    let labels = NAMES.iter().filter_map(|(what, key)| {
        let text = label(key).filter(|text| !text.trim().is_empty())?;
        Some(format!("{what} {}", quoted(text)))
    });
    let names: Vec<_> = name.map(String::from).into_iter().chain(labels).collect();
    if names.is_empty() { address.into() } else { format!("{address} ({})", names.join(", ")) }
}

/// Clients set these: whatever is in one, it ends at its last quote.
fn quoted(text: &str) -> String {
    let mut short: String = text.chars().take(LONGEST).collect();
    if short.len() < text.len() {
        short.push('…');
    }
    format!("\"{}\"", short.replace('\\', "\\\\").replace('"', "\\\""))
}

pub(crate) fn terminal(t: &Terminal) -> String {
    known_as(&t.address, t.name.as_deref(), |key| t.labels.get(key).map(String::as_str))
}

/// The same from a record as JSON: one of another machine (`box/t7`), or a saved one.
pub(crate) fn terminal_record(t: &Value) -> String {
    known_as(t["address"].as_str().unwrap_or("?"), t["name"].as_str(), |key| t["labels"][key].as_str())
}

pub(crate) fn terminals(reg: &Registry, ids: &[u32]) -> String {
    several(ids.iter().map(|id| reg.terminals.get(id).map_or_else(|| address(*id), terminal)))
}

pub(crate) fn several(names: impl IntoIterator<Item = String>) -> String {
    let mut names = names.into_iter();
    let named = names.by_ref().take(MOST).collect::<Vec<_>>().join(", ");
    match names.count() {
        0 => named,
        more => format!("{named} and {more} more"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_terminal_has_the_names_there_are_in_one_order() {
        let named =
            |name: Value, labels: Value| terminal_record(&json!({"address": "box/t7", "name": name, "labels": labels}));
        assert_eq!(named(json!(null), json!({"note": "private", "apollo.name-kind": "claude"})), "box/t7");
        assert_eq!(named(json!(null), json!({"apollo.name": " ", "apollo.given-pane": ""})), "box/t7");
        let all =
            json!({"apollo.given-space": "storefront", "apollo.given-pane": "server", "apollo.name": "Fix login"});
        assert_eq!(named(json!("web"), all), r#"box/t7 (web, agent "Fix login", pane "server", space "storefront")"#);
        assert_eq!(named(json!(null), json!({"apollo.name": "修复登录"})), r#"box/t7 (agent "修复登录")"#);
        assert_eq!(named(json!(null), json!({"apollo.name": r#"a "b" \n"#})), r#"box/t7 (agent "a \"b\" \\n")"#);
        for (long, short) in [("界".repeat(60), "界".repeat(60)), ("界".repeat(61), "界".repeat(60) + "…")] {
            assert_eq!(named(json!(null), json!({"apollo.given-pane": long})), format!("box/t7 (pane \"{short}\")"));
        }
    }

    #[test]
    fn ten_terminals_are_named_and_the_others_counted() {
        let names = |n: usize| several((1..=n).map(|n| format!("t{n}")));
        assert_eq!(names(2), "t1, t2");
        assert_eq!(names(10), "t1, t2, t3, t4, t5, t6, t7, t8, t9, t10");
        assert_eq!(names(22), "t1, t2, t3, t4, t5, t6, t7, t8, t9, t10 and 12 more");
    }
}
