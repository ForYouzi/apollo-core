//! How results look to a person: rows, tables, one-line summaries.

use super::*;

/// The program's own status word, else live or how it ended, and its dot.
pub(super) fn status(t: &Value) -> (String, &'static str) {
    const HOLLOW: &str = "\x1b[2m\u{25cb}\x1b[22m";
    if t["state"] != "live" {
        let word = match (t["exit_code"].as_i64(), t["signal"].as_i64()) {
            (Some(code), _) => format!("exit {code}"),
            (_, Some(sig)) => format!("signal {sig}"),
            _ => "ended".into(),
        };
        return (word, HOLLOW);
    }
    if t["waiting"] == true {
        return ("waiting".into(), HOLLOW);
    }
    let Some(word) = crate::status::event_state(t) else { return ("running".into(), HOLLOW) };
    let dot = match word {
        "working" => "\x1b[33m\u{25cf}\x1b[39m",
        "blocked" | "error" => "\x1b[31m\u{25cf}\x1b[39m",
        "done" => "\x1b[32m\u{25cf}\x1b[39m",
        _ => "\u{25cf}",
    };
    (word.into(), dot)
}

/// Who runs in a terminal: the app it reports, else its program's name.
pub(super) fn agent(t: &Value) -> String {
    let program = t["argv"][0].as_str().unwrap_or_default();
    t["status"]["app"].as_str().unwrap_or_else(|| program.rsplit('/').next().unwrap_or_default()).into()
}

/// The current folder, falling back to where the terminal started.
fn cwd(t: &Value) -> Option<&str> {
    t["foreground"]["cwd"].as_str().or_else(|| t["cwd"].as_str())
}

/// The last folder of a terminal's current cwd, `~` for home.
pub(super) fn folder(t: &Value) -> String {
    let cwd = cwd(t).unwrap_or_default();
    let home = std::env::var("HOME").unwrap_or_default();
    if !home.is_empty() && cwd.trim_end_matches('/') == home.trim_end_matches('/') {
        return "~".into();
    }
    cwd.trim_end_matches('/').rsplit('/').next().filter(|f| !f.is_empty()).unwrap_or(cwd).into()
}

/// The picker's orders, Tab cycles them: last status change first (a program
/// that never reported counts from its start), what needs you first, by name.
pub(super) fn orders(terminals: &[Value]) -> Vec<(&'static str, Vec<Value>)> {
    fn recent(t: &Value) -> std::cmp::Reverse<u64> {
        std::cmp::Reverse(t["status_ms"].as_u64().or(t["created_ms"].as_u64()).unwrap_or(0))
    }
    fn need(t: &Value) -> u8 {
        match status(t).0.as_str() {
            "blocked" | "error" => 0,
            "working" => 1,
            // Done stays done after you looked (apc can't tell): no more urgent than idle.
            "done" | "idle" => 2,
            _ => 3,
        }
    }
    fn label(t: &Value) -> String {
        let name = t["name"].as_str().filter(|n| !n.is_empty()).map(String::from);
        name.or_else(|| place(t)).unwrap_or_else(|| folder(t)).to_lowercase()
    }
    let by = |order: fn(&Value, &Value) -> std::cmp::Ordering| {
        let mut sorted = terminals.to_vec();
        sorted.sort_by(order);
        sorted
    };
    vec![
        ("recent", by(|a, b| recent(a).cmp(&recent(b)))),
        ("status", by(|a, b| need(a).cmp(&need(b)).then(recent(a).cmp(&recent(b))))),
        ("name", by(|a, b| label(a).cmp(&label(b)))),
    ]
}

/// The `where` label: where a viewer put it, in words ("apollo-core / review").
pub(super) fn place(t: &Value) -> Option<String> {
    t["labels"]["where"].as_str().filter(|w| !w.is_empty()).map(Into::into)
}

/// The names clients keep in labels: what a person called the agent there, and its pane's name.
const AGENT_NAME: &str = "apollo.name";
const PANE_NAME: &str = "apollo.pane-name";

fn called<'a>(t: &'a Value, label: &str) -> Option<&'a str> {
    t["labels"][label].as_str().filter(|name| !name.trim().is_empty())
}

/// One row per terminal, children under their parent: a status dot, the
/// address, then name, what a person called it, agent, template and where (else folder) lined up, and
/// the status. With `header`, a dim title row goes first (for `apc ls`; the
/// picker's rows speak for themselves).
pub(super) fn items(terminals: &[Value], header: bool) -> Vec<picker::Item> {
    const TITLES: [&str; 5] = ["NAME", "CALLED", "AGENT", "TEMPLATE", "WHERE"];
    let cells: Vec<[String; 5]> = terminals
        .iter()
        .map(|t| {
            let place = place(t).unwrap_or_else(|| folder(t));
            [
                t["name"].as_str().unwrap_or_default().into(),
                called(t, AGENT_NAME)
                    .or(called(t, PANE_NAME))
                    .unwrap_or_default()
                    .chars()
                    .filter(|c| !c.is_control())
                    .collect(),
                agent(t),
                t["template"].as_str().unwrap_or_default().into(),
                place,
            ]
        })
        .collect();
    let widths: Vec<usize> = (0..5)
        .map(|c| match cells.iter().map(|row| row[c].chars().count()).max().unwrap_or(0) {
            0 => 0,
            w if header => w.max(TITLES[c].len()),
            w => w,
        })
        .collect();
    // Template and folder are context: dimmed.
    let line = |row: &[String], dim: [bool; 5], last: &str| {
        let mut rest = String::new();
        for (c, cell) in row.iter().enumerate().filter(|(c, _)| widths[*c] > 0) {
            let pad = " ".repeat(widths[c] - cell.chars().count());
            let (on, off) = if dim[c] { ("\x1b[2m", "\x1b[22m") } else { ("", "") };
            rest.push_str(&format!("{on}{cell}{off}{pad}  "));
        }
        rest + &format!("\x1b[2m{last}\x1b[22m")
    };
    // Only built with a header: the widths fit the titles only then.
    let title = (header && !terminals.is_empty()).then(|| picker::Item {
        value: String::new(),
        mark: " ".into(),
        head: String::new(),
        rest: line(&TITLES.map(String::from), [true; 5], "STATUS"),
        short: String::new(),
        tail: "\x1b[2mSTATUS\x1b[22m".into(),
        parent: None,
    });
    let rows = terminals.iter().zip(cells).map(|(t, row)| {
        let (word, dot) = status(t);
        let place = place(t).unwrap_or_else(|| format!("{} \u{b7} {}", row[2], row[4]));
        let short = [row[0].as_str(), &row[1], &place]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" \u{b7} ");
        picker::Item {
            value: t["address"].as_str().unwrap_or_default().into(),
            mark: dot.into(),
            head: t["address"].as_str().unwrap_or("?").into(),
            rest: line(&row, [false, false, false, true, false], &word),
            short,
            tail: format!("\x1b[2m{word}\x1b[22m"),
            parent: t["parent"].as_str().map(Into::into),
        }
    });
    title.into_iter().chain(rows).collect()
}

/// The facts an agent acts on; `apc get` has the full record.
pub(super) fn short(t: &Value) -> Value {
    let keep = ["address", "name", "template", "parent", "state", "turn", "exit_code", "signal", "reason", "cwd"];
    let mut out: serde_json::Map<String, Value> =
        keep.iter().filter_map(|k| t.get(*k).filter(|v| !v.is_null()).map(|v| (k.to_string(), v.clone()))).collect();
    if let Some(word) = crate::status::event_state(t) {
        out.insert("status".into(), word.into());
    }
    if t["waiting"] == true {
        out.insert("waiting".into(), true.into());
    }
    // What and where, as a person's ls shows them: agents find each other this way.
    out.insert("agent".into(), agent(t).into());
    for (key, label) in [("agent_name", AGENT_NAME), ("pane_name", PANE_NAME)] {
        if let Some(name) = called(t, label) {
            out.insert(key.into(), name.into());
        }
    }
    if let Some(place) = place(t) {
        out.insert("where".into(), place.into());
    }
    Value::Object(out)
}

pub(super) fn describe_wait(r: &Value) -> String {
    let t = r["terminal"].as_str().unwrap_or("?");
    let mut lines: Vec<String> = r["children"].as_array().into_iter().flatten().map(describe_wait).collect();
    if r["reason"] == "message" || !r["from"].is_null() {
        lines.insert(0, format!("a message from {} (already in your input)", r["from"].as_str().unwrap_or("a person")));
        // A wait on one terminal, cut short: say where that one stands.
        if r["ended"] == false && lines.len() == 1 {
            let word = r["status"].as_str().unwrap_or("no status");
            lines.push(format!("{t} still running: {word}, turn {} (wait again to keep waiting)", r["turn"]));
        }
    }
    if r["reason"] == "children" && lines.is_empty() {
        return "no children are working".into();
    }
    if !lines.is_empty() {
        return lines.join("\n");
    }
    let word = r["status"].as_str().unwrap_or("no status");
    match r["reason"].as_str() {
        Some("exit") => format!("{t} exited (exit {}, turn {})", r["exit_code"], r["turn"]),
        Some("timeout") => format!("{t} still running: {word}, turn {} (wait again to keep waiting)", r["turn"]),
        Some("output") => format!("{t} printed it ({word}, turn {})", r["turn"]),
        Some("not_started") => format!("{t} hasn't started on it ({word}): apc read {t}, then apc wait {t}"),
        Some("running") => format!("{t} still running: {word}, turn {}", r["turn"]),
        _ => format!("{t} {word}, turn {}. Read: apc read {t}", r["turn"]),
    }
}

pub(super) fn summary(t: &Value) -> String {
    match t["state"].as_str() {
        Some("live") if t["waiting"] == true => {
            format!("without a program ({}): apc recover starts it", t["reason"].as_str().unwrap_or("lost"))
        }
        Some("live") => match crate::status::event_state(t) {
            Some(word) => {
                let suspended = if t["suspended"] == true { ", suspended" } else { "" };
                format!("live, {word}{suspended} (turn {})", t["turn"])
            }
            None if t["suspended"] == true => "live, suspended".into(),
            None => "live".into(),
        },
        _ => {
            let reason = t["reason"].as_str().unwrap_or("finished");
            match (t["exit_code"].as_i64(), t["signal"].as_i64()) {
                (Some(code), _) => format!("finished ({reason}, exit {code})"),
                (_, Some(sig)) => format!("finished ({reason}, signal {sig})"),
                _ => format!("finished ({reason})"),
            }
        }
    }
}

pub(super) fn command(t: &Value) -> String {
    let argv: Vec<&str> = t["argv"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    argv.join(" ")
}

/// A terminal's processes, children under their parent: a filled dot is in front.
pub(super) fn process_tree(r: &Value) -> String {
    let word = |arg: &str| match arg.is_empty() || arg.contains(|c: char| c.is_whitespace() || c.is_control()) {
        true => format!("{arg:?}"),
        false => arg.into(),
    };
    let row = |p: &Value| {
        let argv: Vec<String> =
            p["argv"].as_array().into_iter().flatten().filter_map(Value::as_str).map(word).collect();
        let command = if argv.is_empty() { word(p["name"].as_str().unwrap_or("?")) } else { argv.join(" ") };
        picker::Item {
            value: p["pid"].to_string(),
            mark: if p["foreground"] == true { "\u{25cf}" } else { "\u{25cb}" }.into(),
            head: p["pid"].to_string(),
            rest: command.clone(),
            short: command,
            tail: String::new(),
            parent: Some(p["parent"].to_string()),
        }
    };
    let rows: Vec<picker::Item> = r["processes"].as_array().into_iter().flatten().map(row).collect();
    let cols = if std::io::stdout().is_terminal() { crate::attach::window_size().0 as usize } else { usize::MAX };
    let mut lines = picker::table(&rows, cols);
    if r["complete"] == false {
        lines.push("[apc] incomplete: there are more, or some could not be read".into());
    }
    lines.join("\n")
}

pub(super) fn table(r: &Value) -> String {
    let mut out = String::new();
    let cols = if std::io::stdout().is_terminal() { crate::attach::window_size().0 as usize } else { usize::MAX };
    for line in picker::table(&items(r["terminals"].as_array().map(Vec::as_slice).unwrap_or_default(), true), cols) {
        out.push_str(&line);
        out.push('\n');
    }
    if out.is_empty() {
        out.push_str("no live terminals\n");
    }
    for m in r["machines"].as_array().into_iter().flatten().filter(|m| m["state"] != "connected") {
        out.push_str(&format!("{}: {}\n", m["name"].as_str().unwrap_or("?"), line_state(m)));
    }
    match r["hidden_finished"].as_u64() {
        Some(n) if n > 0 => out.push_str(&format!("{n} finished hidden (--all)")),
        _ => {
            out.pop();
        }
    }
    out
}

/// How far its update is: "updating: copying 42%".
pub(super) fn updating(m: &Value) -> Option<String> {
    let percent = m["percent"].as_u64().map(|p| format!(" {p}%")).unwrap_or_default();
    m["updating"].as_str().map(|step| format!("updating: {step}{percent}"))
}

/// How a machine's line is: "connected", "unreachable since 14:02 (why)", ...
pub(super) fn line_state(m: &Value) -> String {
    let since = m["since_ms"].as_u64().map(|ms| {
        let ago = crate::runtime::now_ms().saturating_sub(ms) / 1000;
        match ago {
            0..60 => format!(" for {ago}s"),
            60..3600 => format!(" for {}m", ago / 60),
            _ => format!(" for {}h", ago / 3600),
        }
    });
    let why = m["why"].as_str().map(|w| format!(" ({w})")).unwrap_or_default();
    match m["state"].as_str() {
        Some("needs_login") => {
            let keys = if cfg!(windows) { "set up its SSH keys, then " } else { "" };
            format!(
                "needs login{}: {keys}apc machine login {}",
                since.unwrap_or_default(),
                m["name"].as_str().unwrap_or("?")
            )
        }
        Some("needs_update") => {
            let hint = crate::machines::update_hint(m["name"].as_str().unwrap_or("?"), m["network"] == true);
            format!("needs an apc update: {hint}")
        }
        Some("disconnected") => {
            format!("disconnected: apc machine connect {}", m["name"].as_str().unwrap_or("?"))
        }
        Some(state) => format!("{state}{}{why}", since.unwrap_or_default()),
        None => "?".into(),
    }
}

pub(super) fn describe(t: &Value) -> String {
    let labels: Vec<String> = t["labels"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or_default()))
        .collect();
    let mut description = format!(
        "{} {}\n  name: {}\n  parent: {}\n  command: {}\n  cwd: {}\n  pid: {}\n  labels: {}",
        t["address"].as_str().unwrap_or("?"),
        summary(t),
        t["name"].as_str().unwrap_or("-"),
        t["parent"].as_str().unwrap_or("-"),
        command(t),
        cwd(t).unwrap_or("-"),
        t["pid"],
        if labels.is_empty() { "-".into() } else { labels.join(" ") },
    );
    if let Some(state) = t["progress"]["state"].as_str().filter(|state| *state != "none") {
        let shown = match (t["progress"]["percent"].as_u64(), state) {
            (Some(percent), "normal") => format!("{percent}%"),
            (Some(percent), _) => format!("{percent}% ({state})"),
            (None, _) => state.into(),
        };
        description.push_str(&format!("\n  progress: {shown}"));
    }
    if let Some(first) = t.get("first_message").filter(|f| f["sent"] == false) {
        description.push_str(&format!("\n  first message NOT sent: {}", first["reason"].as_str().unwrap_or("?")));
    }
    description
}

/// An exec's output as the program wrote it, then its exit code as ours.
pub(super) fn exec_out(r: &Value) -> ! {
    use std::io::Write;
    let bytes = |key: &str| crate::put::decode(r[key].as_str().unwrap_or_default()).unwrap_or_default();
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    let _ = out.write_all(&bytes("stdout")).and_then(|_| out.flush());
    let _ = err.write_all(&bytes("stderr"));
    if r["truncated"] == true {
        let _ = writeln!(err, "[apc] output cut: kept the first 8 MB of stdout, 1 MB of stderr");
    }
    let code = match (r["timed_out"].as_bool(), r["code"].as_i64(), r["signal"].as_i64()) {
        (Some(true), _, _) => {
            let _ = writeln!(err, "[apc] timed out after {} ms: ended", r["ms"]);
            124
        }
        (_, Some(code), _) => code as i32,
        (_, _, Some(signal)) => 128 + signal as i32,
        _ => 1,
    };
    let _ = err.flush();
    std::process::exit(code)
}

pub(super) struct RenderedQr {
    pub text: String,
    pub cols: usize,
    pub rows: usize,
}

/// Renders a QR code using Unicode half-block characters so two rows fit per
/// terminal line, with a 2-module quiet zone and black-on-bright-white ANSI
/// cells so phone cameras scan reliably on both dark and light terminal themes.
pub(super) fn render_qr(data: &str) -> Option<RenderedQr> {
    let code = qrcode::QrCode::with_error_correction_level(data.as_bytes(), qrcode::EcLevel::L).ok()?;
    let width = code.width();
    let margin = 2;
    let total = width + 2 * margin;
    let dark = |x: usize, y: usize| -> bool {
        x >= margin
            && y >= margin
            && x < margin + width
            && y < margin + width
            && code[(x - margin, y - margin)] == qrcode::Color::Dark
    };
    let mut lines = Vec::with_capacity(total.div_ceil(2));
    for y in (0..total).step_by(2) {
        let mut line = String::with_capacity(total * 3 + 16);
        line.push_str("\x1b[30;107m");
        for x in 0..total {
            let top = dark(x, y);
            let bot = y + 1 < total && dark(x, y + 1);
            let ch = match (top, bot) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            };
            line.push(ch);
        }
        line.push_str("\x1b[0m");
        lines.push(line);
    }
    let rows = lines.len();
    Some(RenderedQr { text: lines.join("\n"), cols: total, rows })
}
