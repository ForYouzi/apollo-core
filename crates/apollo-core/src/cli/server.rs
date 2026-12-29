//! `apc server …`: starting, stopping and restarting the core.

use super::*;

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

/// Every session, and what its core says of itself if it answers in time.
pub(super) fn sessions() -> Result<Out, RpcError> {
    let sessions = crate::paths::sessions()?;
    let (tx, answers) = std::sync::mpsc::channel();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    for (n, socket) in sessions.iter().map(|s| s.socket.clone()).enumerate() {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let status = crate::platform::connect(&socket)
                .ok()
                .and_then(|stream| client::call(&stream, "server.status", json!({})).ok());
            let _ = tx.send((n, status));
        });
    }
    drop(tx);
    let mut statuses = vec![None; sessions.len()];
    while let Ok((n, status)) = answers.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())) {
        statuses[n] = status;
    }
    let mut rows: Vec<Value> = sessions
        .iter()
        .zip(statuses)
        .map(|(s, status)| {
            // Sessions can share a socket set in the config: only one core has it.
            let status = status.filter(|r| s.core.as_ref().is_none_or(|id| r["core"]["id"] == id.as_str()));
            let mut row = json!({"session": s.name, "running": status.is_some(), "socket": s.socket});
            if let Some(r) = status {
                row["pid"] = r["pid"].clone();
                row["version"] = r["version"].clone();
                row["terminals"] = r["live"].clone();
            }
            row
        })
        .collect();
    // A socket chosen by hand is where its session would start now: not at the one it last had, too.
    for chosen in sessions.iter().filter(|s| s.core.is_none()) {
        rows.retain(|r| {
            r["running"] == true || r["session"] != chosen.name.as_str() || r["socket"] == json!(chosen.socket)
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
        let core = if s["running"] == true { "running" } else { "stopped" };
        [
            text(&s["session"]),
            core.into(),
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
    rows.iter().map(line).collect::<Vec<_>>().join("\n")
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
    stream.set_read_timeout(Some(std::time::Duration::from_secs(30))).ok();
    let _ = (&*stream).read_to_end(&mut Vec::new());
}
