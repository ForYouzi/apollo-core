//! `apc server …`: starting, stopping and restarting the core.

use super::*;
use crate::paths::Session;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Subcommand)]
pub(super) enum ServerCmd {
    /// Start a stopped core using this shell's environment.
    Start {
        /// Windows, elevated: gives every program of this account the rights of the elevated core.
        ///
        /// Without it, an elevated core refuses programs that aren't elevated. It lasts through restarts
        /// and updates, until the core stops or restarts with --fresh. Refused on a core that isn't elevated.
        #[arg(long)]
        allow_unelevated_clients: bool,
    },
    Stop,
    Status,
    /// List every session of this user and whether its core runs. Starts none.
    Ls,
    /// Delete a stopped session: its documents, saved screens, machines and network credentials.
    ///
    /// Refused while its core or its programs run, while a core starts, and when that can't be told.
    Rm {
        session: String,
        /// Also the default session, and one whose kept terminals wait to come back.
        #[arg(long)]
        force: bool,
    },
    /// Restart the core with its existing environment. Running programs stay alive.
    ///
    /// If the core is stopped, it starts with the platform's default environment.
    /// Use --fresh to take this shell's environment.
    Restart {
        /// Take this shell's environment for new terminals; run from a terminal outside Apollo.
        #[arg(long)]
        fresh: bool,
    },
}

/// How long to look before a session is unknown.
const LOOK: Duration = Duration::from_secs(1);

/// The session's locks. A core that was just told to stop has them for a moment longer than its socket.
fn locks(s: &Session, deadline: Instant) -> Result<[Option<std::fs::File>; 2], String> {
    loop {
        match s.locks() {
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            result => return result,
        }
    }
}

/// What listens on each socket says of itself: None if nobody does. Err: why that can't be told.
fn ask(sockets: Vec<PathBuf>, deadline: Instant) -> Vec<Result<Option<Value>, String>> {
    let (tx, answers) = std::sync::mpsc::channel();
    let mut said = vec![Err("no answer in time".to_string()); sockets.len()];
    for (n, socket) in sockets.into_iter().enumerate() {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let answer = match crate::platform::connect(&socket) {
                Ok(stream) => client::call(&stream, "server.status", json!({})).map(Some).map_err(|e| e.message),
                Err(e) if nobody(&e) => Ok(None),
                Err(e) => Err(format!("no access to its socket: {e}")),
            };
            let _ = tx.send((n, answer));
        });
    }
    drop(tx);
    while let Ok((n, answer)) = answers.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        said[n] = answer;
    }
    said
}

/// Nobody listens there any more, or (over TCP) another program has the port now.
fn nobody(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::{ConnectionRefused, InvalidData, NotFound};
    matches!(e.kind(), ConnectionRefused | InvalidData | NotFound)
}

/// Whether the session's own core gave this answer. Sessions can share a socket set in the
/// config: only one core has it.
fn is_its_own(s: &Session, status: &Value) -> bool {
    s.core.as_ref().is_none_or(|id| status["core"]["id"] == id.as_str())
}

/// Every session, and what its core says of itself if it answers in time.
pub(super) fn sessions() -> Result<Out, RpcError> {
    let sessions = crate::paths::sessions()?;
    let deadline = Instant::now() + LOOK;
    let answers = ask(sessions.iter().map(|s| s.socket.clone()).collect(), deadline);
    let mut rows: Vec<Value> = sessions
        .iter()
        .zip(answers)
        .map(|(s, answer)| {
            let mut row = json!({"session": s.name, "running": false, "state": "stopped", "socket": s.socket});
            match answer {
                Ok(Some(r)) if is_its_own(s, &r) => {
                    (row["running"], row["state"]) = (true.into(), "running".into());
                    row["pid"] = r["pid"].clone();
                    row["version"] = r["version"].clone();
                    row["terminals"] = r["live"].clone();
                }
                answer => {
                    if let Err(why) = answer.and_then(|_| locks(s, deadline)) {
                        (row["state"], row["why"]) = ("unknown".into(), why.into());
                    }
                }
            }
            row
        })
        .collect();
    // A socket chosen by hand is where its session would start now: not at the one it last had, too.
    for chosen in sessions.iter().filter(|s| s.core.is_none()) {
        rows.retain(|r| {
            r["state"] != "stopped" || r["session"] != chosen.name.as_str() || r["socket"] == json!(chosen.socket)
        });
    }
    let human = session_table(&rows);
    Ok(Out { json: json!({"sessions": rows}), human })
}

pub(super) fn session_table(sessions: &[Value]) -> String {
    if sessions.is_empty() {
        return "no sessions".into();
    }
    let text = |v: &Value| v.as_str().map_or_else(|| v.to_string().replace("null", "-"), String::from);
    let mut rows = vec![["SESSION", "CORE", "TERMINALS", "PID", "VERSION", "SOCKET"].map(String::from)];
    rows.extend(sessions.iter().map(|s| {
        [
            text(&s["session"]),
            text(&s["state"]),
            text(&s["terminals"]),
            text(&s["pid"]),
            text(&s["version"]),
            text(&s["socket"]),
        ]
    }));
    let width = |c: usize| rows.iter().map(|row| row[c].chars().count()).max().unwrap_or(0);
    let widths: Vec<usize> = (0..5).map(width).collect();
    let line = |row: &[String; 6]| {
        let cells: String = widths.iter().zip(row).map(|(w, cell)| format!("{cell:<w$}  ")).collect();
        cells + &row[5]
    };
    let whys = sessions.iter().filter_map(|s| Some(format!("{}: {}", s["session"].as_str()?, s["why"].as_str()?)));
    rows.iter().map(line).chain(whys).collect::<Vec<_>>().join("\n")
}

/// Deletes a session that has stopped. Its locks are held from the look that counts to the end, so
/// no core of it starts meanwhile; whatever can't be told counts as running.
pub(super) fn remove(name: &str, force: bool) -> Result<Out, RpcError> {
    let s = crate::paths::saved_session(name)?;
    let refused =
        |message: String, hint: &str| RpcError::new("refused", format!("{message}: nothing was removed"), hint);
    let unknown = |why: String| refused(format!("cannot tell whether session {} runs: {why}", s.name), "try again");
    // Whether another session's core is there.
    let look = || match ask(vec![s.socket.clone()], Instant::now() + LOOK).remove(0) {
        Ok(Some(r)) if is_its_own(&s, &r) => {
            let hint = "end it and its programs first: apc server stop in that APC_SESSION";
            Err(refused(format!("session {} is running", s.name), hint))
        }
        answer => answer.map(|r| r.is_some()).map_err(unknown),
    };
    look()?; // a core that runs has its locks: no need to wait for them
    let [_start, Some(_core)] = locks(&s, Instant::now() + LOOK).map_err(unknown)? else {
        return Err(crate::paths::no_session(name)); // another rm was faster
    };
    // Another session's, if they share it: then what is beside it is that one's too.
    let shared = look()? || crate::paths::sessions()?.iter().any(|o| o.state != s.state && o.socket == s.socket);
    let mut endpoints = Vec::new();
    if !shared {
        let paths = Paths::of(&s.name, Some(s.socket.clone()))?;
        endpoints = crate::platform::holder_endpoints(&paths.holder_prefix()).map_err(|e| unknown(e.to_string()))?;
        // Hearing nothing, a holder drops the connection and goes on.
        for holder in &endpoints {
            match crate::platform::connect(holder) {
                Err(e) if nobody(&e) => {}
                Err(e) => return Err(unknown(format!("no access to {}: {e}", holder.display()))),
                Ok(_) => {
                    let message = format!("the programs of session {} still run, though its core is gone", s.name);
                    return Err(refused(message, "start it to have them back, or to stop them: apc server start"));
                }
            }
        }
        endpoints.extend([paths.ssh_agent(), paths.socket]);
    }
    if !force {
        if s.name.eq_ignore_ascii_case("default") {
            return Err(refused("this is the default session".into(), "--force removes it anyway"));
        }
        let registry = crate::paths::read_state::<crate::terminals::Registry>(&s.state.join("terminals.json"));
        let kept = registry.map(|r| r.terminals.values().filter(|t| t.is_live() && t.keep).count());
        match kept {
            Ok(0) => {}
            Ok(n) => {
                let message = format!("{n} kept terminal{} would not come back", if n == 1 { "" } else { "s" });
                return Err(refused(message, "--force removes the session anyway"));
            }
            Err(e) => {
                let message = format!("cannot tell whether kept terminals wait to come back: {e}");
                return Err(refused(message, "--force removes the session anyway"));
            }
        }
    }
    endpoints.iter().for_each(|endpoint| crate::platform::remove_endpoint(endpoint));
    clear(&s.state).map_err(|e| {
        let message = format!("session {} is only partly removed: {e}", s.name);
        RpcError::new("io", message, "remove what is in the way, then run it again")
    })?;
    Ok(Out { json: json!({"removed": s.name}), human: format!("removed session {}", s.name) })
}

/// Its locks go last: while core's is there, the session can be found, and removed again.
fn clear(state: &Path) -> std::io::Result<()> {
    let locks = ["start.lock", "core.lock"].map(|name| state.join(name));
    for entry in std::fs::read_dir(state)? {
        let entry = entry?;
        if locks.contains(&entry.path()) {
            continue;
        }
        let folder = entry.file_type()?.is_dir();
        if folder { std::fs::remove_dir_all(entry.path()) } else { std::fs::remove_file(entry.path()) }?;
    }
    for lock in &locks {
        match std::fs::remove_file(lock) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    std::fs::remove_dir(state)
}

/// The core, started if none runs. One that runs already can't be opened to normal programs.
pub(super) fn start(paths: &Paths, unelevated_clients: bool) -> Result<crate::platform::Stream, RpcError> {
    if !unelevated_clients {
        return client::connect_or_start_explicit(paths, false);
    }
    crate::platform::allow_unelevated_clients()?;
    let stream = client::connect_or_start_explicit(paths, true)?;
    if client::call(&stream, "server.status", json!({}))?["unelevated_clients"] != true {
        return Err(RpcError::new(
            "refused",
            "a core runs already that was started without --allow-unelevated-clients: nothing changed",
            "end it and its programs with apc server stop, then start it again with the option",
        ));
    }
    Ok(stream)
}

/// False: no core ran.
pub(super) fn restart(paths: &Paths, fresh: bool) -> Result<bool, RpcError> {
    if fresh && std::env::var_os("APC_TERMINAL_ID").is_some() {
        eprintln!(
            "apc: this shell carries Apollo's environment; run --fresh from a terminal outside Apollo or unset unwanted variables first"
        );
    }
    let environment: std::collections::BTreeMap<_, _> =
        crate::platform::utf8_vars().filter(|(k, _)| !k.starts_with('=')).collect();
    let Some(stream) = client::connect_existing(paths) else {
        if fresh {
            crate::restart::prepare_start(paths, environment).map_err(|e| {
                RpcError::new("unavailable", e.to_string(), "retry apc server restart --fresh once the core is running")
            })?;
        }
        return Ok(false);
    };
    let params = if fresh {
        let hello = client::call(&stream, "hello", json!({}))?;
        if !hello["features"].as_array().is_some_and(|f| f.contains(&json!("restart_environment"))) {
            return Err(RpcError::new(
                "refused",
                "--fresh needs a newer running core",
                "run apc update, then retry apc server restart --fresh",
            ));
        }
        json!({"environment": environment})
    } else {
        json!({})
    };
    client::call(&stream, "server.restart", params)?;
    wait_closed(&stream);
    Ok(true)
}

/// Stops the core and returns once it has exited (its connection closes).
pub(super) fn stop(paths: &Paths) -> Result<Out, RpcError> {
    let Some(stream) = client::connect_existing(paths) else {
        crate::restart::discard_if_stopped(paths);
        return Ok(Out { json: json!({"stopped": false}), human: "no core running".into() });
    };
    let r = client::call(&stream, "server.stop", json!({}))?;
    wait_closed(&stream);
    Ok(Out { json: r, human: "core stopped".into() })
}

/// The core closes every connection when its process exits.
pub(super) fn wait_closed(stream: &crate::platform::Stream) {
    stream.set_read_timeout(Some(Duration::from_secs(30))).ok();
    let _ = (&*stream).read_to_end(&mut Vec::new());
}
