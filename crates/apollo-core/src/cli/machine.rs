//! `apc machine …`: adding, listing, logging in to, updating other machines.

use super::*;
use crate::api::{
    MachineAccessParams, MachineAddParams, MachineBlockParams, MachineParams, MachineRenameParams, MachineRmParams,
};
use std::io;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[derive(Subcommand)]
pub(super) enum MachineCmd {
    /// Add a machine you reach with ssh: apc machine add vps.
    Add {
        #[command(flatten)]
        machine: MachineAddParams,
        #[command(flatten)]
        ask: Ask,
    },
    /// List machines.
    Ls,
    /// Log in again (a password or code) after the machine says it needs one.
    /// On Windows: reconnect once its SSH keys work.
    Login {
        #[command(flatten)]
        machine: MachineParams,
        #[command(flatten)]
        ask: Ask,
    },
    /// Connect to a machine now, and end its pause.
    Connect(MachineParams),
    /// Pause a machine: close the line and don't dial it until `apc machine connect`.
    /// Its terminals keep running there.
    Disconnect(MachineParams),
    /// Copy this apc there and restart apc there (its terminals keep running).
    Update(MachineParams),
    /// Give a machine a new name here.
    Rename(MachineRenameParams),
    /// Forget a machine.
    Rm(MachineRmParams),
    /// Update a network device's inbound/outbound scope, admin role, or expiry (admins only).
    #[command(hide = true)]
    Access(MachineAccessParams),
    /// Block or unblock a network device locally on this core.
    #[command(hide = true)]
    Block(MachineBlockParams),
}

#[derive(clap::Args)]
pub(super) struct Ask {
    /// Let ssh ask this program for a password, a code or a new host key, instead of this terminal: it
    /// gets the question as its argument and prints the answer (SSH_ASKPASS). Not on Windows.
    #[arg(long, value_name = "PROGRAM")]
    askpass: Option<std::path::PathBuf>,
}

pub(super) fn linger_user(m: &Value) -> String {
    let user = m["logout_linger_user"].as_str().unwrap_or("<user>");
    if user.bytes().all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c)) {
        user.to_owned()
    } else {
        format!("'{}'", user.replace('\'', "'\\''"))
    }
}

/// A person who can answer ssh's questions (a password, a code, a host key).
fn at_terminal() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

/// How a listed machine is reached.
fn reach_of(m: &Value) -> crate::machines::Reach<'_> {
    crate::machines::Reach { target: m["target"].as_str().unwrap_or_default(), via: m["via"] == true }
}

/// Copies bytes between stdin/stdout and the core of a machine this core has. Returns only when it can't.
pub(super) fn connect_on(
    paths: &Paths,
    on: &str,
    json: bool,
    call: impl Fn(&str, Value) -> Result<Value, RpcError>,
) -> RpcError {
    let machines = match call("machine.list", json!({})) {
        Ok(list) => list["machines"].as_array().cloned().unwrap_or_default(),
        Err(e) => return e,
    };
    let Some(m) = machines.iter().find(|m| m["name"] == on).or_else(|| machines.iter().find(|m| m["id"] == on)) else {
        return RpcError::new("machine_unknown", format!("unknown machine {on:?}"), "see `apc machine ls`");
    };
    let name = m["name"].as_str().unwrap_or_default();
    if m["state"] == "disconnected" {
        return crate::remote::disconnected(name);
    }
    let (session, windows) = (m["session"].as_str(), m["facts"]["os"] == "windows");
    if m["network"] == true {
        let line = vec![crate::machines::connect_line(session, windows)];
        match Paths::from_env() {
            Ok(paths) => super::streams::run(json, super::streams::command(paths, name.into(), None, line)),
            Err(e) => return e,
        }
    }
    if windows {
        crate::machines::note_windows(reach_of(m).target);
    }
    super::streams::run(json, relay(paths, m))
}

/// The client's hello is what the machine is dialed with. Nothing else it says goes there before
/// the core that answers is known to be the one that was added; from then on every byte goes through as it is.
async fn relay(paths: &Paths, m: &Value) -> io::Result<i32> {
    let mut stdin = BufReader::new(tokio::io::stdin());
    let mut first = Vec::new();
    stdin.read_until(b'\n', &mut first).await?;
    let hello = serde_json::from_slice::<Value>(&first).ok().filter(|r| r["method"] == "hello" && !r["id"].is_null());
    let (to, session) = (reach_of(m), m["session"].as_str());
    let dialed = match &hello {
        Some(hello) => crate::machines::dial_saying(paths, to, session, hello).await,
        None => crate::machines::dial(paths, to, session, json!({})).await,
    };
    let crate::machines::Dialed { child, stdin: mut there, mut stdout, stderr, hello: answer, .. } =
        dialed.map_err(|e| io::Error::other(*e.error))?;
    if answer["core"]["id"] != m["id"] {
        let (name, id) = (m["name"].as_str().unwrap_or_default(), answer["core"]["id"].as_str().unwrap_or("?"));
        return Err(io::Error::other(RpcError::new(
            "unreachable",
            format!("another core answers at {}: {id}, not the one added as {name}", to.target),
            format!("if that is right: apc machine rm {name}, then add it again"),
        )));
    }
    let (mut child, mut stderr) = (child.expect("its own"), stderr.expect("its own"));
    let mut out = tokio::io::stdout();
    match hello {
        Some(hello) => {
            let answer = json!({"jsonrpc": "2.0", "id": hello["id"], "result": answer});
            out.write_all(format!("{answer}\n").as_bytes()).await?;
            out.flush().await?;
        }
        None => there.write_all(&first).await?,
    }
    let said = tokio::spawn(async move { tokio::io::copy(&mut stderr, &mut tokio::io::stderr()).await });
    // The other way alone ends nothing: who is done asking still gets the answers.
    tokio::spawn(async move { tokio::io::copy(&mut stdin, &mut there).await });
    // Not `copy_buf`: that leaves what doesn't end a line in stdout's buffer.
    tokio::io::copy(&mut stdout, &mut out).await?;
    let soon = std::time::Duration::from_secs(1);
    let (status, _) = tokio::join!(tokio::time::timeout(soon, child.wait()), tokio::time::timeout(soon, said));
    Ok(status.ok().and_then(Result::ok).and_then(|status| status.code()).unwrap_or(1))
}

pub(super) fn machine(
    paths: &Paths,
    action: MachineCmd,
    call: impl Fn(&str, Value) -> Result<Value, RpcError>,
) -> Result<Out, RpcError> {
    let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
    Ok(match action {
        MachineCmd::Add { machine: p, ask } => {
            let target =
                p.via.clone().or_else(|| p.target.clone().map(crate::machines::ssh_target)).unwrap_or_default();
            let reach = crate::machines::Reach { target: &target, via: p.via.is_some() };
            let person = ask.askpass.is_none() && at_terminal();
            if person || ask.askpass.is_some() {
                crate::machines::login(paths, reach, ask.askpass.as_deref())?;
            }
            let m = match call("machine.add", to(&p)) {
                Err(e) if (p.install || person) && matches!(e.kind.as_str(), "apc_missing" | "incompatible") => {
                    let what = if e.kind == "apc_missing" { "has no apc" } else { "has an apc too old to talk to" };
                    if !p.install {
                        eprint!("{target} {what}. Copy this apc ({}) there? [Y/n] ", env!("CARGO_PKG_VERSION"));
                        let mut answer = String::new();
                        std::io::stdin().read_line(&mut answer).map_err(|err| RpcError::internal(err.to_string()))?;
                        if answer.trim().to_lowercase().starts_with('n') {
                            return Err(e);
                        }
                    }
                    let put = crate::machines::install(paths, reach, p.session.as_deref(), &|_, _| ())?;
                    eprintln!("{target} now has {}", put.version);
                    if put.apc_is_another {
                        eprintln!("apc there is another program and stays: core there is only called apollo-core");
                    }
                    call("machine.add", to(&p))?
                }
                other => other?,
            };
            let mut human = format!("added {}: {} answers, apc {}", s(&m["name"]), s(&m["target"]), s(&m["version"]));
            if m["keeps_running_after_logout"] == false {
                human.push_str(&format!(
                    "\nwarning: programs on {} stop when your last login there ends. To fix it, run this on {} once: sudo loginctl enable-linger -- {}",
                    s(&m["name"]), s(&m["name"]), linger_user(&m)
                ));
            }
            Out { json: m, human }
        }
        MachineCmd::Ls => {
            let r = call("machine.list", json!({}))?;
            let rows: Vec<String> = r["machines"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|m| {
                    let session = m["session"].as_str().map(|x| format!(" session {x}")).unwrap_or_default();
                    let state = line_state(m);
                    let logout = if m["keeps_running_after_logout"] == false { "  ! stops at logout" } else { "" };
                    let updating = updating(m).map(|step| format!("  {step}")).unwrap_or_default();
                    let state = format!("{state}{updating}");
                    let mut row = if m["network"] == true {
                        let role = if m["admin"] == true { "admin" } else { "member" };
                        let inbound = m["inbound"].as_str().unwrap_or("everyone");
                        let outbound = m["outbound"].as_str().unwrap_or("everyone");
                        let ver = m["version"].as_str().filter(|v| !v.is_empty()).map(|v| format!(" \u{b7} apc {v}")).unwrap_or_default();
                        let exp = m["expires_at"]
                            .as_u64()
                            .map(|e| match format_remaining(e).as_str() {
                                "expired" => " \u{b7} expired".into(),
                                rem => format!(" \u{b7} ttl {rem}"),
                            })
                            .unwrap_or_default();
                        format!(
                            "{:<16} {state}{logout}  \x1b[2mnetwork ({role}, in: {inbound}, out: {outbound}{exp}){ver}\x1b[22m",
                            s(&m["name"])
                        )
                    } else {
                        format!(
                            "{:<16} {state}{logout}  \x1b[2m{}{session} \u{b7} apc {}\x1b[22m",
                            s(&m["name"]),
                            s(&m["target"]),
                            s(&m["version"])
                        )
                    };
                    if let Some(member) = m["shadows_network"].as_str() {
                        row.push_str(&format!(
                            "\n  hides network member {member}; run `apc machine rm --ssh {}` to switch",
                            s(&m["name"])
                        ));
                    }
                    row
                })
                .collect();
            let human = if rows.is_empty() {
                "no machines yet: apc machine add <ssh-target> or apc login".into()
            } else {
                rows.join("\n")
            };
            Out { json: r, human }
        }
        MachineCmd::Login { machine: p, ask } => {
            if ask.askpass.is_none() && !at_terminal() {
                return Err(RpcError::new(
                    "usage",
                    "logging in needs a terminal",
                    "a person types the password or code, or --askpass names a program that asks",
                ));
            }
            let r = call("machine.list", json!({}))?;
            let found = r["machines"].as_array().into_iter().flatten().find(|m| m["name"] == p.machine.as_str());
            let Some(m) = found else {
                return Err(RpcError::new(
                    "machine_unknown",
                    format!("unknown machine {:?}", p.machine),
                    "see `apc machine ls`",
                ));
            };
            if m["network"] == true {
                let m = call("machine.connect", to(&p))?;
                let human = format!("{}: {}", p.machine, line_state(&m));
                return Ok(Out { json: m, human });
            }
            crate::machines::login(paths, reach_of(m), ask.askpass.as_deref())?;
            let m = call("machine.connect", to(&p))?;
            let human = format!("logged in to {}: {}", p.machine, line_state(&m));
            Out { json: m, human }
        }
        MachineCmd::Connect(p) => {
            let m = call("machine.connect", to(&p))?;
            Out { human: format!("{}: {}", p.machine, line_state(&m)), json: m }
        }
        MachineCmd::Disconnect(p) => {
            let m = call("machine.disconnect", to(&p))?;
            Out { human: format!("{}: {}", p.machine, line_state(&m)), json: m }
        }
        MachineCmd::Update(p) => {
            let r = call("machine.update", to(&p))?;
            let human = format!("{} now runs {}; its terminals kept running", p.machine, s(&r["version"]));
            Out { json: r, human }
        }
        MachineCmd::Rename(p) => {
            let m = call("machine.rename", to(&p))?;
            let human = format!("{} is now {}", p.machine, s(&m["name"]));
            Out { json: m, human }
        }
        MachineCmd::Rm(p) => {
            let r = call("machine.rm", to(&p))?;
            let human = format!("removed {}; its terminals keep running there", s(&r["removed"]));
            Out { json: r, human }
        }
        MachineCmd::Access(p) => {
            let r = call("machine.access", to(&p))?;
            let role = if r["admin"] == true { "admin" } else { "member" };
            let exp = r["expires_at"].as_u64().map(|e| format!(", expires_at {e}")).unwrap_or_default();
            let human = format!(
                "{} updated (rev {}): {role}, in: {}, out: {}{exp}",
                s(&r["name"]),
                r["rev"],
                s(&r["inbound"]),
                s(&r["outbound"]),
            );
            Out { json: r, human }
        }
        MachineCmd::Block(p) => {
            let r = call("machine.block", to(&p))?;
            let human = if r["blocked"] == true {
                format!("blocked {} locally", p.machine)
            } else {
                format!("unblocked {}", p.machine)
            };
            Out { json: r, human }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logout_warning_is_human_only_and_requires_observed_false() {
        let paths = Paths {
            socket: "unused".into(),
            holder_socket: "unused".into(),
            state: "unused".into(),
            config: "unused".into(),
        };
        for state in [json!(false), json!(true), Value::Null] {
            let remote = json!({"name":"cloud", "target":"user@cloud", "version":"test",
                "keeps_running_after_logout":state, "logout_linger_user":"-remote-user"});
            let params = serde_json::from_value(json!({"via":"ssh user@cloud", "name":"cloud"})).unwrap();
            let add = MachineCmd::Add { machine: params, ask: Ask { askpass: None } };
            let added = machine(&paths, add, |_, _| Ok(remote.clone())).unwrap();
            assert_eq!(added.json, remote);
            assert_eq!(added.human.contains("warning:"), state == false);
            if state == false {
                assert!(added.human.contains("sudo loginctl enable-linger -- -remote-user"));
            }
            let listed = machine(&paths, MachineCmd::Ls, |_, _| Ok(json!({"machines":[remote]}))).unwrap();
            assert_eq!(listed.human.contains("stops at logout"), state == false);
        }
    }
}
