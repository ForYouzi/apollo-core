//! Peer lines, call routing, forwarding, and address localization.

use super::{CALLS_BACK, Line, LineState, forward_once, put, save_peers};
use crate::machines::Machine;
use crate::rpc::RpcError;
use crate::runtime::{Core, State};
use crate::wire::Conn;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

/// Whether a non-network SSH peer currently owns core identity `id`:
/// active reverse line, queued outbox messages, or any terminal here that may
/// still report or notify back to that SSH peer.
pub(crate) fn ssh_peer_claims(st: &State, id: &str) -> bool {
    let Some(peer) = st.peers.get(id) else { return false };
    if peer.network {
        return false;
    }
    if st.peer_lines.contains_key(id) || !peer.outbox.is_empty() {
        return true;
    }
    st.reg.terminals.values().any(|t| {
        (t.is_live() || (t.notify && t.news > t.seen.max(t.noted)))
            && t.parent
                .as_deref()
                .and_then(|p| p.split_once('/'))
                .is_some_and(|(prefix, _)| prefix == id || (!peer.name.is_empty() && prefix == peer.name))
    })
}

fn unambiguous_id(st: &State, id: &str) -> bool {
    !st.peers.iter().any(|(other, p)| other != id && p.name == id)
        && !st.machines.iter().any(|m| m.id != id && m.name == id)
}

/// A stale peer can still hold a newly assigned name.
pub(crate) fn assign_peer_name(core: &Core, st: &mut State, id: &str, name: &str) {
    let displaced: Vec<_> =
        st.peers.iter().filter(|(other, p)| *other != id && p.name == name).map(|(other, _)| other.clone()).collect();
    for other in displaced {
        rename_peer(core, st, &other, &other);
    }
    rename_peer(core, st, id, name);
}

/// Use the machine's local spelling, including any network suffix.
pub(crate) fn rename_peer(core: &Core, st: &mut State, id: &str, name: &str) {
    let Some(peer) = st.peers.get_mut(id) else { return };
    if peer.name == name {
        return;
    }
    let old = std::mem::replace(&mut peer.name, name.to_owned());
    update_parents(core, st, id, &old, name);
    save_peers(core, st);
}

fn update_parents(core: &Core, st: &mut State, id: &str, old: &str, name: &str) {
    let sure = unambiguous_id(st, id);
    let mut changed = Vec::new();
    for t in st.reg.terminals.values_mut() {
        if let Some((prefix, rest)) = t.parent.as_deref().and_then(|p| p.split_once('/'))
            && prefix != name
            && if prefix == id { sure } else { prefix == old }
        {
            changed.push(t.clone());
            t.parent = Some(format!("{name}/{rest}"));
        }
    }
    if !changed.is_empty() {
        core.save(st);
        for was in changed {
            let id = was.id();
            let record = json!(crate::terminals::Public(st.reg.terminals[&id].clone()));
            core.emit_from(st, "created", id, record, Some(&was));
        }
        core.changed.notify_waiters();
    }
}

pub(crate) fn name_taken(core: &Core, st: &State, name: &str) -> bool {
    name == core.info.name || name == core.info.id || st.machines.iter().any(|m| m.name == name || m.id == name)
}

pub(crate) fn peer_conflict(st: &State, id: &str, name: &str) -> bool {
    st.peers
        .iter()
        .any(|(other, p)| other != id && (other == name || p.name == name) && (p.network || ssh_peer_claims(st, other)))
}

/// A core dialed in on `conn`: calls to it go out on the same connection,
/// and whatever waited in its outbox goes now.
pub fn peer_joined(core: &Arc<Core>, conn: &Arc<Conn>, hello: &Value) -> bool {
    let (Some(id), Some(name)) = (hello["core"]["id"].as_str(), hello["core"]["name"].as_str()) else { return true };
    let mut st = core.lock();
    if conn.network
        && (id == core.info.id
            || st.machines.iter().any(|machine| machine.id == id && !machine.is_network())
            || ssh_peer_claims(&st, id))
    {
        return false;
    }
    if !unambiguous_id(&st, id) || conn.peer_id.get_or_init(|| id.to_owned()) != id {
        return false;
    }
    let (frames, mut out) = mpsc::unbounded_channel::<Vec<u8>>();
    let line = Line::new(frames, None);
    let c = conn.clone();
    tokio::spawn(async move {
        while let Some(frame) = out.recv().await {
            c.with(|o| o.control(frame));
        }
    });
    let name = if let Some(machine) = st.machines.iter().find(|m| m.id == id) {
        machine.name.clone()
    } else {
        let name = crate::addr::clean_name(name);
        if name_taken(core, &st, &name) || peer_conflict(&st, id, &name) { id.to_owned() } else { name }
    };
    let peer = st.peers.entry(id.into()).or_default();
    peer.network = conn.network;
    peer.calls_me = hello["calls_you"].as_str().unwrap_or(&core.info.name).into();
    for message in std::mem::take(&mut peer.outbox) {
        line.message(&message);
    }
    if let Some((previous, old)) = st.peer_lines.insert(id.into(), (conn.clone(), line)) {
        if !Arc::ptr_eq(&previous, conn) {
            previous.end.notify_one();
        }
        old.close();
    }
    if st.peers[id].name == name {
        // Peers and terminals are saved apart: a crash between the two leaves children under the ID.
        update_parents(core, &mut st, id, id, &name);
        save_peers(core, &st);
    }
    assign_peer_name(core, &mut st, id, &name);
    true
}

/// Keep callers and waits keyed by core ID across a rename. Translate only
/// when displaying a caller or recording a child's parent.
pub(crate) fn display_address(st: &State, address: &str) -> String {
    if let Some((id, rest)) = address.split_once('/')
        && let Some(name) =
            st.peers.get(id).map(|p| &p.name).or_else(|| st.machines.iter().find(|m| m.id == id).map(|m| &m.name))
    {
        return format!("{name}/{rest}");
    }
    address.to_owned()
}

/// Parent addresses travel by ID, which their own core recognizes.
pub(crate) fn stable_address(st: &State, address: &str) -> String {
    if let Some((name, rest)) = address.split_once('/')
        && let Some((id, _)) = st.peers.iter().find(|(_, p)| p.name == name)
    {
        return format!("{id}/{rest}");
    }
    address.to_owned()
}

pub(crate) fn wire_parent(st: &State, record: &mut Value) {
    if let Some(parent) = record["parent"].as_str().filter(|p| p.contains('/')) {
        record["parent"] = stable_address(st, parent).into();
    }
}

pub fn from_peer(core: &Core, conn: Option<&Arc<Conn>>, mut params: Value) -> Value {
    // Only a core says what somebody of its own is called.
    let nameless = |params: &mut Value| drop(params.as_object_mut().map(|params| params.remove("caller_name")));
    let Some(conn) = conn else {
        nameless(&mut params);
        return params;
    };
    let Some(id) = conn.peer_id.get() else {
        nameless(&mut params);
        if conn.network {
            params["caller"] = Value::Null;
        }
        return params;
    };
    let st = core.lock();
    let active = st.peer_lines.get(id).filter(|(current, _)| Arc::ptr_eq(current, conn));
    // Only the current connection can claim callers belonging to this core.
    if let Some(caller) = params["caller"].as_str()
        && (active.is_none() || caller.split_once('/').is_none_or(|(prefix, _)| prefix != id))
    {
        params["caller"] = Value::Null;
        nameless(&mut params);
    }
    params
}

pub fn peer_left(core: &Core, conn: &Arc<Conn>) {
    let Some(id) = conn.peer_id.get() else { return };
    let mut st = core.lock();
    if st.peer_lines.get(id).is_some_and(|(current, _)| Arc::ptr_eq(current, conn))
        && let Some((_, line)) = st.peer_lines.remove(id)
    {
        line.close();
    }
}

/// A reply from a peer to one of our calls. False: not a peer's connection.
pub fn reply_in(core: &Core, conn: &Arc<Conn>, reply: Value) -> bool {
    let Some(id) = conn.peer_id.get() else { return false };
    let line = core.lock().peer_lines.get(id).filter(|(current, _)| Arc::ptr_eq(current, conn)).map(|(_, l)| l.clone());
    line.map(|l| l.take_reply(reply)).is_some()
}

/// Notes for a parent on a peer: sent now, or kept until its line is back.
pub fn tell_peer(core: &Core, st: &mut State, parent: &str, notes: &[String]) {
    let Some((prefix, local)) = parent.split_once('/') else { return };
    let Some(id) = st.peers.iter().find(|(id, p)| *id == prefix || p.name == prefix).map(|(id, _)| id.clone()) else {
        return;
    };
    let line = st.peer_lines.get(&id).map(|(_, l)| l.clone());
    let batch;
    let notes = if st.peers[&id].network {
        notes
    } else {
        batch = [notes.join("\n")];
        &batch
    };
    let mut queued = false;
    for note in notes {
        let message = json!({"jsonrpc": "2.0", "method": "notes", "params": {"parent": local, "text": note}});
        match &line {
            Some(line) => line.message(&message),
            None => {
                st.peers.get_mut(&id).expect("found").outbox.push(message);
                queued = true;
            }
        }
    }
    if queued {
        save_peers(core, st);
    }
}

/// A parent here finished: machines it started work on end its children that
/// asked to die with it (once the line is back, if it is down).
pub fn orphaned_afar(core: &Core, st: &mut State, parent: u32) {
    let afar = st.reg.terminals.get(&parent).map(|t| &t.afar | &t.reached).unwrap_or_default();
    let network_id = st.network_id;
    let message = json!({"jsonrpc": "2.0", "method": "$/orphaned", "params": {"parent": format!("{}/{}", core.info.id, crate::terminals::address(parent))}});
    let targets: Vec<String> = st
        .machines
        .iter()
        .filter(|m| crate::remote::grant_key(network_id, m).is_some_and(|k| afar.contains(&k)))
        .map(|m| m.id.clone())
        .collect();
    for id in targets {
        match st.lines.get(&id) {
            Some(LineState::Connected(line)) => line.message(&message),
            _ => st.machine_outbox.entry(id).or_default().push(message.clone()),
        }
    }
}

/// From a peer: its terminal `parent` finished. Children here that asked to
/// die with it end.
pub async fn orphaned(core: &Arc<Core>, conn: Option<&Arc<Conn>>, params: &Value) -> Result<Value, RpcError> {
    let denied = || RpcError::new("denied", "only a core that dialed in says its terminals finished", "");
    let (id, terminal) = params["parent"].as_str().and_then(|parent| parent.split_once('/')).ok_or_else(denied)?;
    let caller = conn.ok_or_else(denied)?;
    let kids: Vec<u32> = {
        let mut st = core.lock();
        if st.peer_lines.get(id).is_none_or(|(current, _)| !Arc::ptr_eq(current, caller)) {
            return Err(denied());
        }
        let peer = st.peers.get(id).ok_or_else(denied)?;
        let address = format!("{}/{terminal}", peer.name);
        // Under an ID that something else here is called, whose children they are is unknown.
        let sure = peer.name != id || unambiguous_id(&st, id);
        let kids: Vec<u32> = st
            .reg
            .terminals
            .values()
            .filter(|t| t.is_live() && t.die_with_parent && sure && t.parent.as_ref() == Some(&address))
            .map(|t| t.id())
            .collect();
        st.killing.extend(&kids);
        kids
    };
    core.kill(&kids).await;
    Ok(json!({}))
}

/// Resolve a parent on a dialing core directly to its stable wait key.
pub fn peer_address(core: &Core, address: &str) -> Option<String> {
    let (prefix, rest) = address.split_once('/')?;
    let st = core.lock();
    let id = match named(core, &st, prefix).ok()?? {
        To::Machine(m) => m.id,
        To::Peer { id, .. } => id,
    };
    st.peers.contains_key(&id).then(|| format!("{id}/{rest}"))
}

/// How terminals here are called on the peer `parent` lives on (`vps`).
pub fn called_there(st: &State, parent: &str) -> Option<(String, bool)> {
    let prefix = parent.split_once('/')?.0;
    st.peers.iter().find(|(id, p)| *id == prefix || p.name == prefix).map(|(_, p)| (p.calls_me.clone(), p.network))
}

pub fn conn_key(conn: &Arc<Conn>) -> usize {
    Arc::as_ptr(conn) as usize
}

/// Methods whose `terminal` names the terminal they act on.
const ON_A_TERMINAL: &[&str] = &[
    "terminal.attach",
    "terminal.get",
    "terminal.kill",
    "terminal.rm",
    "terminal.label",
    "terminal.keep",
    "terminal.recover",
    "terminal.read",
    "terminal.processes",
    "terminal.clear",
    "terminal.send",
    "terminal.write",
    "terminal.keys",
    "terminal.interrupt",
    "terminal.wait",
    "terminal.put",
    "terminal.report",
    "terminal.resume",
];

/// Where a call goes when it isn't here.
pub enum To {
    /// A machine this core added.
    Machine(Machine),
    /// A core that dialed in: only to the parents of its terminals here.
    Peer { id: String, name: String },
}

impl To {
    fn id(to: &Option<To>) -> Option<&str> {
        to.as_ref().map(|to| match to {
            To::Machine(m) => m.id.as_str(),
            To::Peer { id, .. } => id,
        })
    }
}

/// A core that dialed in takes only the calls that answer its parents.
fn callable(to: &Option<To>, method: &str) -> Result<(), RpcError> {
    match to {
        Some(To::Peer { name, .. }) if !CALLS_BACK.contains(&method) => {
            Err(RpcError::new("denied", format!("{name} only takes send, read, get and wait from here"), ""))
        }
        _ => Ok(()),
    }
}

/// What an address prefix names: this core (`None`), a machine, or a peer.
fn named(core: &Core, st: &State, prefix: &str) -> Result<Option<To>, RpcError> {
    if prefix == core.info.id || prefix == core.info.name {
        return Ok(None);
    }
    if let Some(m) = st.machines.iter().find(|m| m.name == prefix || m.id == prefix) {
        return Ok(Some(To::Machine(m.clone())));
    }
    match st.peers.iter().find(|(id, p)| *id == prefix || p.name == prefix) {
        Some((id, p)) => Ok(Some(To::Peer { id: id.clone(), name: p.name.clone() })),
        None => Err(crate::machines::unknown(&st.machines, prefix)),
    }
}

/// Where a call goes: here (`None`), or elsewhere with the params to send,
/// addresses as they are seen there.
pub fn route(core: &Core, method: &str, params: &Value) -> Result<Option<(To, Value)>, RpcError> {
    let st = core.lock();
    let mut params = params.clone();
    let to = if matches!(
        method,
        "terminal.run"
            | "terminal.list"
            | "machine.exec"
            | "file.read"
            | "file.write"
            | "file.edit"
            | "file.list"
            | "file.stat"
            | "doc.get"
            | "doc.set"
            | "doc.list"
    ) {
        let Some(on) = params["on"].as_str().map(String::from) else { return Ok(None) };
        params.as_object_mut().map(|p| p.remove("on"));
        let to = match named(core, &st, &on)? {
            Some(To::Peer { name, .. }) => return Err(crate::machines::unknown(&st.machines, &name)),
            to => to,
        };
        // A parent is looked for there: one of there goes by the address it has here, too.
        if let Some((prefix, local)) = params["parent"].as_str().and_then(|p| p.split_once('/'))
            && To::id(&named(core, &st, prefix)?) == To::id(&to)
        {
            params["parent"] = local.to_owned().into();
        }
        to
    } else if ON_A_TERMINAL.contains(&method) && params["children"].is_null() {
        let Some((prefix, local)) =
            params["terminal"].as_str().and_then(|t| t.split_once('/')).map(|(a, b)| (a.to_string(), b.to_string()))
        else {
            return Ok(None);
        };
        let to = named(core, &st, &prefix)?;
        callable(&to, method)?;
        params["terminal"] = local.into();
        to
    } else if method == "terminal.park" {
        // All or none: so on one machine.
        let mut to = None;
        for (i, t) in params["terminals"].as_array_mut().into_iter().flatten().enumerate() {
            let (there, local) = match t.as_str().and_then(|t| t.split_once('/')) {
                Some((prefix, local)) => (named(core, &st, prefix)?, Some(local.to_string())),
                None => (None, None),
            };
            callable(&there, method)?;
            if i > 0 && To::id(&there) != To::id(&to) {
                return Err(RpcError::invalid_params("terminals of more than one machine")
                    .with_hint("park each machine's in a call of its own"));
            }
            if let (Some(_), Some(local)) = (&there, local) {
                *t = local.into();
            }
            to = there;
        }
        to
    } else {
        None
    };
    let Some(to) = to else { return Ok(None) };
    // It may not see our terminals, so it hears what the caller is called.
    if matches!(method, "terminal.send" | "terminal.run") {
        let caller = params["caller"].as_str().filter(|caller| crate::terminals::parse_id(caller).is_some());
        params["caller_name"] = json!(caller.and_then(|caller| st.name_of(caller)));
    }
    // Our callers travel by our id (the machine names them);
    // a peer names callers from here itself.
    if let To::Machine(_) = &to
        && let Some(caller) = params["caller"].as_str()
    {
        params["caller"] = format!("{}/{caller}", core.info.id).into();
    }
    Ok(Some((to, params)))
}

/// Returns once the machine's line is past dialing (or `machine_timeout` passed).
pub async fn dialed(core: &Core, id: &str) {
    let wait = crate::config::load(&core.paths.config).unwrap_or_default().machine_timeout();
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let changed = core.changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        if !matches!(core.lock().lines.get(id), Some(LineState::Connecting)) || tokio::time::Instant::now() >= deadline
        {
            return;
        }
        let _ = tokio::time::timeout_at(deadline, changed).await;
    }
}

pub(super) fn paused(st: &State, id: &str) -> bool {
    st.machines.iter().any(|m| m.id == id && m.paused)
}

pub(crate) fn disconnected(name: &str) -> RpcError {
    RpcError::new("unavailable", format!("{name} is disconnected"), format!("apc machine connect {name}"))
}

/// Waits for the line to the core that took over there: not `old`, which led to the one before it.
/// Then the version its core gave in that hello, else why it didn't come.
pub(crate) async fn redialed(core: &Arc<Core>, id: &str, old: Option<&Arc<Line>>) -> Result<Option<String>, String> {
    let is_old = |line: &Arc<Line>| old.is_some_and(|old| Arc::ptr_eq(old, line));
    let dial = match core.lock().lines.get(id) {
        Some(LineState::Connected(line)) => {
            if is_old(line) {
                line.retired.notify_one();
            }
            false
        }
        state => !matches!(state, Some(LineState::Connecting)),
    };
    if dial {
        super::keep_up(core, id.into());
    }
    let wait = crate::config::load(&core.paths.config).unwrap_or_default().machine_timeout();
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let changed = core.changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        let why = match core.lock().lines.get(id) {
            Some(LineState::Connected(line)) if !is_old(line) => return Ok(line.version.get().cloned()),
            Some(LineState::NeedsLogin { .. }) => "it needs a login typed by a person".into(),
            Some(LineState::NeedsUpdate { .. }) => "the one that answers speaks another protocol generation".into(),
            Some(LineState::Unreachable { why, .. }) => why.clone(),
            Some(_) => format!("no answer within {} s", wait.as_secs()),
            None => return Err("it was disconnected or removed meanwhile".into()),
        };
        if tokio::time::timeout_at(deadline, changed).await.is_err() {
            return Err(why);
        }
    }
}

/// The open line to `m` (waiting while it is first dialed), or why there is none.
pub(super) async fn line(core: &Core, m: &Machine) -> Result<Arc<Line>, RpcError> {
    dialed(core, &m.id).await;
    let st = core.lock();
    if paused(&st, &m.id) {
        return Err(disconnected(&m.name));
    }
    match st.lines.get(&m.id) {
        Some(LineState::Connected(line)) => Ok(line.clone()),
        Some(LineState::NeedsLogin { .. }) => Err(RpcError::new(
            "unavailable",
            format!("{} needs a login typed by a person", m.name),
            if cfg!(windows) {
                format!("set up its SSH keys, then: apc machine login {}", m.name)
            } else {
                format!("in a terminal: apc machine login {}", m.name)
            },
        )),
        Some(LineState::NeedsUpdate { .. }) => Err(RpcError::new(
            "needs_update",
            format!("{}'s apc speaks another protocol generation", m.name),
            crate::machines::update_hint(&m.name, m.is_network()),
        )),
        Some(LineState::Unreachable { why, .. }) => Err(RpcError::new(
            "unavailable",
            format!("{} is unreachable: {why}", m.name),
            "apc machine ls shows when it comes back",
        )),
        _ => Err(RpcError::new("unavailable", format!("still connecting to {}", m.name), "try again in a moment")),
    }
}

/// Sends a call to `m` and returns the reply with addresses as this core sees them.
/// How long a call there may take: `machine_timeout`, plus the wait it asks
/// for when it waits (`wait`, a waited `run` or `send`), and template readiness.
pub(super) fn deadline_for(core: &Core, method: &str, params: &Value) -> Duration {
    let config = crate::config::load(&core.paths.config).unwrap_or_default();
    if method == "machine.exec" {
        // Its own timeout, then the time to end everything it started.
        let secs = params["timeout"].as_f64().unwrap_or(crate::exec::DEFAULT_TIMEOUT).clamp(0.0, 600.0);
        return config.machine_timeout() + Duration::from_secs_f64(secs) + Duration::from_secs(5);
    }
    let waits =
        method == "terminal.wait" || (params["wait"] == true && matches!(method, "terminal.run" | "terminal.send"));
    let wait = match params["timeout"].as_f64() {
        Some(secs) => secs,
        None => config.wait_timeout.unwrap_or(180.0),
    };
    // Only the remote core knows whether argv names one of its templates.
    let ready = if method == "terminal.run" { crate::templates::ready_timeout() } else { Duration::ZERO };
    let pauses = if params["steps"].is_array() { crate::api::MAX_PAUSE } else { Duration::ZERO };
    config.machine_timeout()
        + ready
        + pauses
        + if waits { Duration::from_secs_f64(wait.clamp(0.0, 86_400.0)) } else { Duration::ZERO }
}

fn waits(method: &str, params: &Value) -> bool {
    method == "terminal.wait" || (params["wait"] == true && matches!(method, "terminal.run" | "terminal.send"))
}

pub(super) fn line_lost(e: &RpcError) -> bool {
    e.message.starts_with("lost the line")
}

/// A wait there outlives a dropped line: once the line is back it waits
/// again, until its own deadline. A run is found again by a label it was
/// started with; its output is read once it is done.
async fn forward_waiting(core: &Core, m: &Machine, method: &str, mut params: Value) -> Result<Value, RpcError> {
    let deadline = tokio::time::Instant::now() + deadline_for(core, method, &params);
    let mark = (method == "terminal.run").then(crate::platform::random_hex);
    if let Some(mark) = &mark {
        params["labels"]["apc.run"] = mark.clone().into();
    }
    let first = match forward_once(core, m, method, params.clone()).await {
        Err(e) if line_lost(&e) && method != "terminal.send" => e,
        done => return done,
    };
    let caller = params["caller"].clone();
    let mut target = params["terminal"].as_str().map(String::from);
    loop {
        if tokio::time::Instant::now() >= deadline || !core.lock().machines.iter().any(|x| x.id == m.id && !x.paused) {
            return Err(first);
        }
        tokio::select! {
            biased;
            () = crate::server::request_cancelled() => return Err(crate::server::cancelled()),
            () = dialed(core, &m.id) => {}
        }
        if line(core, m).await.is_err() {
            tokio::time::sleep(Duration::from_millis(200)).await;
            continue;
        }
        if target.is_none()
            && let Some(mark) = &mark
        {
            let found = forward_once(core, m, "terminal.list", json!({"all": true, "labels": {"apc.run": mark}})).await;
            // Seen from here it has the machine's name in front.
            target = found.ok().and_then(|r| {
                r["terminals"][0]["address"].as_str()?.split_once('/').map(|(_, there)| there.to_string())
            });
            if target.is_none() {
                return Err(first); // it never started there
            }
        }
        let Some(local) = target.as_deref() else { return Err(first) };
        let left = deadline.saturating_duration_since(tokio::time::Instant::now()).as_secs_f64();
        // All it asked, but for the time that is left.
        let mut wait = if method == "terminal.wait" { params.clone() } else { json!({"caller": caller}) };
        wait["terminal"] = local.into();
        wait["timeout"] = left.into();
        let r = match forward_once(core, m, "terminal.wait", wait).await {
            Err(e) if line_lost(&e) => continue,
            other => other?,
        };
        return Ok(match method {
            "terminal.run" => {
                let mut record = forward_once(core, m, "terminal.get", json!({"terminal": local})).await?;
                let read = json!({"terminal": local, "lines": crate::api::FINISHED_LINES});
                let text =
                    forward_once(core, m, "terminal.read", read).await.map(|r| r["text"].clone()).unwrap_or_default();
                let id = crate::terminals::parse_id(local).unwrap_or_default();
                record["wait"] = r;
                record["output"] = crate::api::tail(text.as_str().unwrap_or_default().to_string(), id).into();
                record
            }
            "terminal.send" => json!({"status": r["status"], "turn": r["turn"], "wait": r}),
            _ => r,
        });
    }
}

pub async fn forward(core: &Core, m: &Machine, method: &str, params: Value) -> Result<Value, RpcError> {
    if method == "terminal.put" {
        return put::forward(core, m, params).await;
    }
    match waits(method, &params) {
        true => forward_waiting(core, m, method, params).await,
        false => forward_once(core, m, method, params).await,
    }
}

pub async fn forward_to(core: &Core, to: &To, method: &str, params: Value) -> Result<Value, RpcError> {
    match to {
        To::Machine(m) => forward(core, m, method, params).await,
        To::Peer { id, name } => {
            let found = core.lock().peer_lines.get(id).map(|(_, l)| l.clone());
            let line = found
                .ok_or_else(|| RpcError::new("unavailable", format!("{name} is not connected"), "try again later"))?;
            let calls_me = core.lock().peers.get(id).map(|p| p.calls_me.clone()).unwrap_or_default();
            // Reverse calls have no incoming heartbeat monitor: leave room for
            // a walked-away draft, but still bound a stuck peer. Its config may
            // differ: never shorten the default allowance using our local cap.
            let draft = if method == "terminal.send" {
                crate::input::draft_timeout(&core.paths.config)
                    .max(crate::input::default_draft_timeout())
                    .max(crate::input::quiet())
                    + crate::server::heartbeat_every().min(Duration::from_secs(5))
            } else {
                Duration::ZERO
            };
            let deadline = deadline_for(core, method, &params) + draft;
            let reply = line.call(name, method, params, deadline).await.map_err(|e| localize_error(name, e))?;
            Ok(if method.starts_with("doc.") { reply } else { localize(core, name, &[calls_me.as_str()], reply) })
        }
    }
}

/// Addresses from the core called `name`: its `t7` is `name/t7` here; ours
/// (by our id, our name, or an `alias` it calls us) are bare again.
pub fn localize(core: &Core, name: &str, aliases: &[&str], v: Value) -> Value {
    localize_in(core, &core.lock(), name, aliases, v)
}

/// An error from the core called `name`. As in events, it speaks only for terminals of its own.
pub(super) fn localize_error(name: &str, mut e: RpcError) -> RpcError {
    // `Fix login (t7) has finished`: its commands need the address that it has here.
    // The last one: a name can have the like in it.
    let address = |at: &usize| {
        e.message[at + 2..].split_once(')').is_some_and(|(it, _)| crate::terminals::parse_id(it).is_some())
    };
    if let Some(at) = e.message.rmatch_indices(" (t").map(|(at, _)| at).find(address) {
        e.message.insert_str(at + 2, &format!("{name}/"));
    }
    match e.more.remove("terminal") {
        Some(Value::String(t)) if crate::terminals::parse_id(&t).is_some() => e.with("terminal", format!("{name}/{t}")),
        _ => e,
    }
}

pub(super) fn map_addresses(v: &mut Value, map: &dyn Fn(&str) -> String) {
    match v {
        Value::Object(o) => {
            for (k, v) in o.iter_mut() {
                match v {
                    Value::String(s) if ["address", "parent", "terminal", "from", "removed"].contains(&k.as_str()) => {
                        *s = map(s)
                    }
                    _ => map_addresses(v, map),
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|v| map_addresses(v, map)),
        _ => {}
    }
}

pub(super) fn localize_in(core: &Core, st: &State, name: &str, aliases: &[&str], mut v: Value) -> Value {
    let map = |s: &str| match s.split_once('/') {
        None => format!("{name}/{s}"),
        Some((prefix, rest)) if prefix == core.info.id || prefix == core.info.name || aliases.contains(&prefix) => {
            rest.to_string()
        }
        Some((prefix, rest)) => match st.machines.iter().find(|m| m.id == prefix) {
            Some(m) => format!("{}/{rest}", m.name),
            None => s.to_string(),
        },
    };
    map_addresses(&mut v, &map);
    v
}
