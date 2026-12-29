//! `apc file …`: read, write, edit and look at files here or on a machine.

use super::*;
use crate::api::{Edit, FileAt, FileEditParams, FileListParams, FileReadParams, FileWriteParams};

#[derive(Subcommand)]
pub(super) enum FileCmd {
    /// Print a text file, or lines of it (--offset, --limit).
    Read(FileReadParams),
    /// Write what is piped in as the file, making missing folders.
    Write(FileWriteParams),
    /// Replace exact text found once (--old X --new Y, repeatable); all or none.
    Edit(FileEditParams),
    /// List a folder, folders first (JSON: with kinds, sizes and times).
    Ls(FileListParams),
    /// Say what a path is, or that it isn't there.
    Stat(FileAt),
}

/// A name as a person can read it, whatever is in it.
fn shown(name: &Value) -> String {
    name.as_str().unwrap_or_default().replace(char::is_control, "?")
}

/// Where a link leads, or nothing.
fn leads(entry: &Value) -> String {
    let missing = if entry["to_kind"] == "missing" { " (missing)" } else { "" };
    if entry["kind"] == "link" { format!(" -> {}{missing}", shown(&entry["to"])) } else { String::new() }
}

/// What is piped into apc, at most `max` bytes.
pub(super) fn piped(max: usize) -> Result<Vec<u8>, RpcError> {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return Err(RpcError::new("usage", "nothing piped in", "pipe it in: apc ... < file"));
    }
    let mut bytes = Vec::new();
    stdin.lock().take(max as u64 + 1).read_to_end(&mut bytes).map_err(|e| RpcError::internal(e.to_string()))?;
    if bytes.len() > max {
        return Err(RpcError::invalid_params(format!("at most {} MB piped in", max >> 20)));
    }
    Ok(bytes)
}

/// Like `here_unless_on`, for the calls that know `~`.
fn here_or_home_unless_on(at: &mut FileAt) {
    if at.cwd.as_deref().and_then(crate::files::below_home).is_none() {
        here_unless_on(at);
    }
}

/// The caller's folder for a path here (the core's may be elsewhere).
fn here_unless_on(at: &mut FileAt) {
    if at.on.is_none() {
        at.cwd = from_here(at.cwd.take());
    }
}

pub(super) fn file(
    action: FileCmd,
    asked: bool,
    call: impl Fn(&str, Value) -> Result<Value, RpcError>,
) -> Result<Option<Out>, RpcError> {
    Ok(Some(match action {
        FileCmd::Read(mut p) => {
            here_unless_on(&mut p.at);
            let r = call("file.read", to(&p))?;
            if asked {
                return Ok(Some(Out { json: r, human: String::new() }));
            }
            // Text, even when piped, as `apc read` does.
            use std::io::Write;
            let _ = std::io::stdout().write_all(r["text"].as_str().unwrap_or_default().as_bytes());
            let (first, last, lines) = (r["first"].as_u64(), r["last"].as_u64(), r["lines"].as_u64());
            if first > Some(1) || last < lines {
                eprintln!("[apc] lines {}-{} of {}", r["first"], r["last"], r["lines"]);
            }
            return Ok(None);
        }
        FileCmd::Write(mut p) => {
            here_unless_on(&mut p.at);
            p.data = crate::put::encode(&piped(crate::files::MAX_BYTES)?);
            let r = call("file.write", to(&p))?;
            let human = format!("wrote {} ({} bytes)", r["path"].as_str().unwrap_or_default(), r["bytes"]);
            Out { json: r, human }
        }
        FileCmd::Edit(mut p) => {
            here_unless_on(&mut p.at);
            if p.old.len() != p.new.len() {
                return Err(RpcError::new("usage", "give a --new for each --old", "--old X --new Y"));
            }
            p.edits = p.old.drain(..).zip(p.new.drain(..)).map(|(old, new)| Edit { old, new }).collect();
            let r = call("file.edit", to(&p))?;
            let human = format!("edited {}", r["path"].as_str().unwrap_or_default());
            Out { json: r, human }
        }
        FileCmd::Ls(mut p) => {
            here_or_home_unless_on(&mut p.at);
            let r = call("file.list", to(&p))?;
            let mut lines: Vec<String> = Vec::new();
            for e in r["entries"].as_array().into_iter().flatten() {
                let folder = if e["kind"] == "folder" { "/" } else { "" };
                lines.push(format!("{}{folder}{}", shown(&e["name"]), leads(e)));
            }
            if r["truncated"] == true {
                lines.push("[apc] there are more: --limit, at most 10000".into());
            }
            Out { human: lines.join("\n"), json: r }
        }
        FileCmd::Stat(mut p) => {
            here_or_home_unless_on(&mut p);
            let r = call("file.stat", to(&p))?;
            let what = match r["kind"].as_str() {
                Some("file") => format!("file, {} bytes", r["size"]),
                Some(kind) => format!("{kind}{}", leads(&r)),
                None => "not there".into(),
            };
            Out { human: format!("{}: {what}", shown(&r["path"])), json: r }
        }
    }))
}
