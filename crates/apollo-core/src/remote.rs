//! Lines to other machines: the core keeps one framed connection open to each
//! machine it added, and calls naming `machine/…` go over it. The other way,
//! a core that dialed in (a peer) may have parents of terminals here: they
//! hear from them over the same line, or later from an outbox kept here.

use crate::machines::Machine;
use crate::rpc::RpcError;
use crate::runtime::{Core, State, now_ms};
use crate::wire::{self, Conn};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, oneshot};

/// A viewer here that a stream there goes to: its connection and channel.
type Sink = (Arc<Conn>, u32);

struct Stream {
    sink: Sink,
    /// The last grid forwarded to a size-following viewer.
    remote_cols: Option<u16>,
    /// A REATTACHED that came before the viewer here was in `relayed`.
    early: Option<Vec<u8>>,
}

/// A pending reply and where a stream it opens goes.
type Waiting = (oneshot::Sender<Value>, Option<Sink>);

mod peers;
mod put;
mod records;
mod route;
mod run;
mod viewers;
pub use peers::Peer;
pub(crate) use peers::forget_network_peers;
use peers::save_peers;
pub use records::*;
pub use route::*;
use route::{deadline_for, line, line_lost, localize_error, localize_in, map_addresses};
use run::forward_once;
pub(crate) use run::grant_key;
pub use viewers::{Relayed, attach, conn_gone, relay_in};
use viewers::{confirmed, reattach, reattached_there};

#[cfg(test)]
mod tests;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// One open line: calls go out on channel 0, replies come back by id;
/// attach streams there are relayed to viewers here.
pub struct Line {
    frames: mpsc::UnboundedSender<Vec<u8>>,
    pending: Mutex<HashMap<u64, Waiting>>,
    /// Stream channel there -> the viewer here.
    streams: Mutex<HashMap<u32, Stream>>,
    next: AtomicU64,
    /// The events subscription that keeps this machine's mirror: its call id,
    /// then its channel, and a line of events not yet whole.
    mirror: Mutex<(u64, Option<u32>, Vec<u8>)>,
    /// The effects that subscription asks for.
    effects: Mutex<Value>,
    network_peer: Option<crate::network::Peer>,
    /// The core there knows `rows` and `scroll` of `terminal.read`; an older one would ignore them.
    read_modes: AtomicBool,
    /// The core there knows `recovery` and `outlive_parent` of `terminal.keep`; an older one would ignore them.
    recovery: AtomicBool,
    /// It knows `steps` and conditions of `terminal.write`, and `after_turn` of `terminal.wait`.
    write_steps: AtomicBool,
    /// It knows `input_id` of `terminal.attach`, and what goes with it on the stream.
    input_id: AtomicBool,
    /// It knows `key` of `terminal.resume` and `keep_background` of `machine.exec`.
    resume_key: AtomicBool,
    closed: AtomicBool,
    /// Closed for good: what still answers on it is too late.
    over: AtomicBool,
    /// The version its core gave in this line's hello.
    version: std::sync::OnceLock<String>,
    /// Puts in pieces take turns on it.
    bulk: put::Lane,
    /// Given up though it still hears from there (`remote/put.rs`): dialed again.
    pub(super) retired: tokio::sync::Notify,
}

impl Line {
    fn new(frames: mpsc::UnboundedSender<Vec<u8>>, network_peer: Option<crate::network::Peer>) -> Arc<Line> {
        Arc::new(Line {
            network_peer,
            frames,
            read_modes: AtomicBool::new(false),
            recovery: AtomicBool::new(false),
            write_steps: AtomicBool::new(false),
            input_id: AtomicBool::new(false),
            resume_key: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            over: AtomicBool::new(false),
            version: Default::default(),
            pending: Mutex::default(),
            streams: Mutex::default(),
            next: AtomicU64::new(2),
            mirror: Mutex::default(),
            effects: Mutex::new(json!({"on": false})),
            bulk: Default::default(),
            retired: Default::default(),
        })
    }

    /// Asks the other core for effects: `on`, and for which `terminals` if not for all. An older one
    /// ignores it. Until its subscription is answered nothing goes out: whoever takes the answer asks again.
    pub(crate) fn ask_for_effects(&self, asked: Value) {
        let Some(channel) = lock(&self.mirror).1 else { return };
        let mut effects = lock(&self.effects);
        if *effects != asked {
            effects.clone_from(&asked);
            let mut params = asked;
            params["channel"] = channel.into();
            self.message(&json!({"jsonrpc": "2.0", "method": "$/effects", "params": params}));
        }
    }

    fn close(&self) {
        if let Some(peer) = &self.network_peer {
            peer.finish();
        }
        let mut pending = lock(&self.pending);
        self.closed.store(true, Ordering::Relaxed);
        pending.clear();
    }

    /// A reply to one of our calls: to whoever waits for it.
    fn take_reply(&self, reply: Value) {
        let Some((waiter, sink)) = reply["id"].as_u64().and_then(|id| lock(&self.pending).remove(&id)) else { return };
        if let (Some(sink), Some(there)) = (sink, reply["result"]["channel"].as_u64()) {
            sink.0.with(|out| out.reattached(sink.1));
            lock(&self.streams).insert(there as u32, Stream { sink, remote_cols: None, early: None });
        }
        let _ = waiter.send(reply);
    }

    fn message(&self, message: &Value) {
        let _ = self.frames.send(wire::encode(0, wire::DATA, message.to_string().as_bytes()));
    }

    /// What the core there can do, by its hello.
    fn learn(&self, hello: &Value) {
        let known = |name: &str| hello["features"].as_array().is_some_and(|all| all.iter().any(|f| f == name));
        self.read_modes.store(known("read_modes"), Ordering::Relaxed);
        self.recovery.store(known("recovery"), Ordering::Relaxed);
        self.write_steps.store(known("write_steps"), Ordering::Relaxed);
        self.input_id.store(known("input_id"), Ordering::Relaxed);
        self.resume_key.store(known("resume_key"), Ordering::Relaxed);
    }

    /// A call bounded by its deadline and the line's health.
    pub async fn call(
        &self,
        machine: &str,
        method: &str,
        params: Value,
        deadline: Duration,
    ) -> Result<Value, RpcError> {
        let modes = params["rows"] == true || params["scroll"].as_str().is_some_and(|scroll| scroll != "auto");
        if method == "terminal.read" && modes && !self.read_modes.load(Ordering::Relaxed) {
            return Err(RpcError::new(
                "needs_update",
                format!("{machine}'s apc is older: it can't read rows, nor leave a program unscrolled"),
                "update apc there, or read without `rows` and `scroll`",
            ));
        }
        let recovery = match method {
            "terminal.run" => !params["recovery"].is_null(),
            "terminal.keep" => !params["recovery"].is_null() || !params["outlive_parent"].is_null(),
            _ => false,
        };
        if recovery && !self.recovery.load(Ordering::Relaxed) {
            return Err(RpcError::new(
                "needs_update",
                format!(
                    "{machine}'s apc is older: it knows neither recovery by hand nor outlive_parent of a running one"
                ),
                "update apc there; nothing was changed",
            ));
        }
        let steps = match method {
            "terminal.write" => {
                params["steps"].is_array() || !params["if_front"].is_null() || params["if_not_blocked"] == true
            }
            "terminal.wait" => !params["after_turn"].is_null(),
            _ => false,
        };
        if steps && !self.write_steps.load(Ordering::Relaxed) {
            return Err(RpcError::new(
                "needs_update",
                format!("{machine}'s apc is older: it knows no steps or conditions of a write, nor the turn after it"),
                "nothing was typed; update apc there",
            ));
        }
        let ignored = match method {
            "terminal.resume" if !params["key"].is_null() => Some("the key of a command to resume"),
            "machine.exec" if params["keep_background"] == true => Some("keep_background"),
            _ => None,
        };
        if let Some(ignored) = ignored.filter(|_| !self.resume_key.load(Ordering::Relaxed)) {
            return Err(RpcError::new(
                "needs_update",
                format!("{machine}'s apc is older: it doesn't know {ignored}"),
                "nothing was done; update apc there",
            ));
        }
        self.call_into(machine, method, params, None, deadline).await
    }

    /// A call whose reply may open a stream (`channel`): it goes to `sink`
    /// from its first byte.
    async fn call_into(
        &self,
        machine: &str,
        method: &str,
        params: Value,
        sink: Option<Sink>,
        deadline: Duration,
    ) -> Result<Value, RpcError> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let req = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string();
        // Too big for one frame would end the whole line: refuse just this call.
        if req.len() > wire::MAX_PAYLOAD {
            return Err(RpcError::invalid_params(format!(
                "too big to send to {machine} ({} MB at most)",
                wire::MAX_PAYLOAD >> 20
            )));
        }
        let lost = || {
            RpcError::new(
                "unavailable",
                format!("lost the line to {machine} during the call"),
                "it may have happened there; check, then retry",
            )
        };
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = lock(&self.pending);
            if self.closed.load(Ordering::Relaxed) {
                return Err(lost());
            }
            pending.insert(id, (tx, sink));
        }
        let _asked = Asked { line: self, id };
        self.frames.send(wire::encode(0, wire::DATA, req.as_bytes())).map_err(|_| lost())?;
        let reply = tokio::select! {
            biased;
            () = crate::server::request_cancelled() => return Err(crate::server::cancelled()),
            reply = tokio::time::timeout(deadline, rx) => reply.map_err(|_| {
                RpcError::new(
                    "unavailable",
                    format!("{machine} didn't answer within {} s", deadline.as_secs()),
                    if method == "terminal.send" {
                        "it may still have been typed; check with apc read before retrying"
                    } else {
                        "it may be busy or stuck; apc machine ls shows its line"
                    },
                )
            })?,
        };
        let reply = reply.map_err(|_| lost())?;
        match reply.get("error") {
            Some(e) => {
                let mut e = RpcError::from_json(e);
                // A line it lost to a machine of its own is not ours: nothing to dial and ask again.
                if line_lost(&e) {
                    e.message = format!("{machine}: {}", e.message);
                }
                Err(e)
            }
            None => Ok(reply["result"].clone()),
        }
    }
}

/// A call on its way: given up on (its deadline passed, or its caller went
/// away) before the reply came, the other side hears so and can stop it. A
/// call no longer pending was answered, or its line is gone.
struct Asked<'a> {
    line: &'a Line,
    id: u64,
}

impl Drop for Asked<'_> {
    fn drop(&mut self) {
        if lock(&self.line.pending).remove(&self.id).is_some() {
            self.line.message(&json!({"jsonrpc": "2.0", "method": "$/cancelRequest", "params": {"id": self.id}}));
        }
    }
}

pub enum LineState {
    Connecting,
    Connected(Arc<Line>),
    NeedsLogin {
        since_ms: u64,
    },
    /// Its apc speaks another protocol generation.
    NeedsUpdate {
        since_ms: u64,
    },
    Unreachable {
        since_ms: u64,
        why: String,
    },
}

const NETWORK_RECONNECT_MAX: Duration = Duration::from_secs(300);
const NETWORK_RECONNECT_JITTER_MS: u64 = 60_000;
const NETWORK_FALLBACK_INTERVAL: u32 = 6;

fn reconnect_max_override() -> Option<Duration> {
    std::env::var("APC_RECONNECT_MS").ok().and_then(|v| v.parse().ok()).map(Duration::from_millis)
}

pub(crate) fn reconnect_max() -> Duration {
    reconnect_max_override().unwrap_or(Duration::from_secs(30))
}

fn next_network_backoff(current: Duration) -> Duration {
    if let Some(cap) = reconnect_max_override() {
        return (current * 2).min(cap);
    }
    let next = (current * 4).min(NETWORK_RECONNECT_MAX);
    if next >= NETWORK_RECONNECT_MAX {
        let mut b = [0u8; 8];
        let _ = aws_lc_rs::rand::fill(&mut b);
        next + Duration::from_millis(u64::from_le_bytes(b) % NETWORK_RECONNECT_JITTER_MS)
    } else {
        next
    }
}

/// Keeps the line to every added machine up.
pub fn start_all(core: &Arc<Core>) {
    let ids: Vec<String> = core.lock().machines.iter().map(|m| m.id.clone()).collect();
    for id in ids {
        keep_up(core, id);
    }
}

/// Dials the machine, holds the line, and dials again after a drop (backing
/// off to 30 s, or more slowly when a login is needed) until it is paused or removed.
pub fn keep_up(core: &Arc<Core>, id: String) {
    let mut st = core.lock();
    if st.machines.iter().any(|m| m.id == id && m.paused) {
        return;
    }
    if let Some(LineState::Connected(old)) = st.lines.insert(id.clone(), LineState::Connecting) {
        old.close();
    }
    let task = tokio::spawn(supervise(core.clone(), id.clone()));
    if let Some(old) = st.line_tasks.insert(id, task.abort_handle()) {
        old.abort();
    }
}

/// Its line, to the log.
fn line_of(id: &str) -> String {
    format!("line {id}")
}

/// Ends the line to a machine for good: it was paused or removed. Viewers hear `why`.
pub fn forget(core: &Core, st: &mut State, id: &str, why: &[u8]) {
    crate::logs::ended(&line_of(id));
    st.mirror_bytes.remove(id);
    for (address, record) in st.mirrors.remove(id).unwrap_or_default() {
        core.deliver(st, "removed", &address, json!({}), &record, Some(&record));
    }
    if let Some(LineState::Connected(line)) = st.lines.remove(id) {
        line.over.store(true, Ordering::Relaxed);
        line.close();
    }
    if let Some(task) = st.line_tasks.remove(id) {
        task.abort();
    }
    // Viewers waiting for it won't get it back.
    let waiting: Vec<(usize, u32)> = st.relayed.iter().filter(|(_, r)| r.machine == id).map(|(k, _)| *k).collect();
    for key in waiting {
        if let Some(r) = st.relayed.remove(&key) {
            r.conn.with(|out| out.finish(key.1, why));
        }
    }
    core.changed.notify_waiters(); // whoever waits for the line
}

async fn supervise(core: Arc<Core>, mut id: String) {
    let mut backoff = Duration::from_millis(250);
    let mut login_backoff = Duration::ZERO;
    let mut attempt = 0u32;
    let mut net_target: Option<String> = None;
    let mut first = true;
    loop {
        let Some(mut m) = core
            .lock()
            .machines
            .iter()
            .find(|m| m.id == id || net_target.as_deref().is_some_and(|t| m.target == t))
            .cloned()
        else {
            return;
        };
        id.clone_from(&m.id);
        if m.is_network() {
            net_target = Some(m.target.clone());
        }
        let down = |st: &mut State, why: String, known: &str| {
            let text = format_args!("machine {} is out of reach: {known}", m.name);
            crate::logs::failing(&line_of(&m.id), crate::logs::Level::Info, text);
            let since_ms = match st.lines.get(&id) {
                Some(
                    LineState::Unreachable { since_ms, .. }
                    | LineState::NeedsLogin { since_ms }
                    | LineState::NeedsUpdate { since_ms },
                ) => *since_ms,
                _ => now_ms(),
            };
            let unchanged = match (st.lines.get(&id), why.as_str()) {
                (Some(LineState::NeedsLogin { .. }), "needs_login")
                | (Some(LineState::NeedsUpdate { .. }), "needs_update") => true,
                (Some(LineState::Unreachable { why: prev, .. }), cur) => prev == cur,
                _ => false,
            };
            let state = match why.as_str() {
                "needs_login" => LineState::NeedsLogin { since_ms },
                "needs_update" => LineState::NeedsUpdate { since_ms },
                _ => LineState::Unreachable { since_ms, why },
            };
            st.lines.insert(id.clone(), state);
            if !unchanged {
                core.changed.notify_waiters();
            }
        };
        let hello = json!({"framed": true, "core": core.info, "calls_you": m.name, "features": crate::api::FEATURES});
        let network_before_dial = m.is_network().then(|| core.network()).flatten();
        let wake_token = network_before_dial.as_ref().map_or((None, 0), |n| n.peer_link_token(&m.target));
        let allow_fallback =
            attempt == 0 || (backoff >= NETWORK_RECONNECT_MAX && attempt.is_multiple_of(NETWORK_FALLBACK_INTERVAL));
        let dialed = if m.is_network() {
            match &network_before_dial {
                Some(network) => {
                    network.dial(&core, &m, hello, allow_fallback).await.map_err(|error| crate::machines::Unreached {
                        known: crate::network::known_dial_failure(&error).into(),
                        error: error.into(),
                    })
                }
                None => {
                    let error = RpcError::new("unavailable", "network is unavailable", "see core.log");
                    Err(crate::machines::Unreached { known: "the network is off".into(), error: error.into() })
                }
            }
        } else {
            crate::machines::dial(&core.paths, m.reach(), m.session.as_deref(), hello).await
        };
        match dialed {
            Ok(d) if !m.is_network() && d.hello["core"]["id"] != m.id.as_str() => {
                let why = format!("a different core answers there ({})", d.hello["core"]["id"]);
                down(&mut core.lock(), why, "another core answers there");
            }
            Ok(d) => {
                if crate::logs::ended(&line_of(&id)) | std::mem::take(&mut first) {
                    crate::logs::info!("machine {} connected", m.name);
                }
                // `network.dial` already verified the peer's QUIC-authenticated EndpointId and migrated `m.id`.
                if m.is_network()
                    && let Some(real_id) = d.hello["core"]["id"].as_str()
                    && real_id != id
                {
                    id = real_id.to_string();
                    m.id = id.clone();
                    if let Some(host) = d.hello["core"]["name"].as_str() {
                        m.host = host.to_string();
                    }
                }
                backoff = Duration::from_millis(250);
                login_backoff = Duration::ZERO;
                // It may have been updated since it was added, or got other settings.
                {
                    let version = d.hello["version"].as_str().unwrap_or(&m.version);
                    let facts = serde_json::from_value(d.hello["facts"].clone()).ok();
                    let mut st = core.lock();
                    if let Some(saved) = st.machines.iter_mut().find(|x| x.id == id)
                        && (saved.version != version || saved.facts != facts)
                    {
                        (saved.version, saved.facts) = (version.into(), facts);
                        if d.network.is_none() {
                            crate::machines::save(&core.paths.state, &st.machines);
                        }
                    }
                }
                hold(&core, &m, d).await;
                crate::logs::debug!("the line to machine {} ended: dialing again", m.name);
                attempt = 0;
                // Dial again at once: most drops are a restart there. Calls meanwhile
                // wait for that dial instead of failing; only a failed one is "down".
                core.lock().lines.insert(id.clone(), LineState::Connecting);
                core.changed.notify_waiters();
                continue;
            }
            Err(e) if e.error.kind == "needs_login" => {
                down(&mut core.lock(), "needs_login".into(), &e.known);
                // Slow enough that a failing key doesn't get the person banned (fail2ban, CrowdSec),
                // but an ssh-agent unlocked later still reconnects on its own.
                login_backoff = Duration::from_secs(match login_backoff.as_secs() {
                    0 => 120,
                    120 => 300,
                    _ => 600,
                });
                tokio::time::sleep(login_backoff).await;
                continue;
            }
            Err(e) if e.error.kind == "incompatible" => down(&mut core.lock(), "needs_update".into(), &e.known),
            Err(e) => down(&mut core.lock(), e.error.message, &e.known),
        }
        let network = m.is_network().then(|| core.network()).flatten();
        tokio::select! {
            _ = tokio::time::sleep(backoff) => {
                if m.is_network() {
                    backoff = next_network_backoff(backoff);
                    attempt = attempt.wrapping_add(1).max(1);
                } else {
                    backoff = (backoff * 2).min(reconnect_max());
                }
            }
            _ = async {
                match &network {
                    Some(network) => network.wait_for_peer_link(&m.target, wake_token).await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                backoff = Duration::from_millis(250);
                attempt = 0;
            }
        }
    }
}

async fn refresh_status(core: &Arc<Core>, m: &Machine, line: &Arc<Line>, interval: Duration) {
    loop {
        if let Ok(status) = line.call(&m.name, "server.status", json!({}), Duration::from_secs(2)).await {
            let mut st = core.lock();
            let Some(saved) = st.machines.iter_mut().find(|saved| saved.id == m.id) else { return };
            saved.keeps_running_after_logout = status["keeps_running_after_logout"].as_bool();
            saved.logout_linger_user = status["logout_linger_user"].as_str().map(String::from);
        }
        tokio::time::sleep(interval).await;
    }
}

/// Serves one open line until it closes.
async fn hold(core: &Arc<Core>, m: &Machine, mut d: crate::machines::Dialed) {
    let (frames, mut out) = mpsc::unbounded_channel::<Vec<u8>>();
    let line = Line::new(frames, d.network.clone());
    if let Some(version) = d.hello["version"].as_str() {
        let _ = line.version.set(version.into());
    }
    line.learn(&d.hello);
    {
        let mut st = core.lock();
        st.lines.insert(m.id.clone(), LineState::Connected(line.clone()));
        for message in st.machine_outbox.remove(&m.id).unwrap_or_default() {
            line.message(&message);
        }
    }
    core.changed.notify_waiters();
    tokio::spawn(reattach(core.clone(), m.clone(), line.clone()));
    let network = d.network.is_some();
    let refresh = refresh_status(core, m, &line, Duration::from_secs(if network { 300 } else { 3 }));
    tokio::pin!(refresh);
    // Everything that happens there, to keep its mirror here and tell subscribers.
    let id = line.next.fetch_add(1, Ordering::Relaxed);
    lock(&line.mirror).0 = id;
    line.message(&json!({"jsonrpc": "2.0", "id": id, "method": "events.subscribe", "params": {}}));
    let mut stdin = d.stdin;
    let writer = tokio::spawn(async move {
        while let Some(frame) = out.recv().await {
            if stdin.write_all(&frame).await.is_err() {
                return;
            }
        }
    });
    // ssh's own messages must not fill its pipe.
    let drain = d
        .stderr
        .take()
        .map(|mut stderr| tokio::spawn(async move { tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await }));
    // It sends heartbeats: a machine silent this long is stuck, not quiet.
    let silence = crate::config::load(&core.paths.config).unwrap_or_default().machine_timeout()
        + crate::server::heartbeat_every();
    // Silence is no bytes at all: a big frame on a slow link keeps flowing.
    let heard = wire::Heard::default();
    let mut stdout = heard.watch(&mut d.stdout);
    let mut inflight = crate::server::Inflight::default();
    let call_slots = Arc::new(tokio::sync::Semaphore::new(MAX_CALLBACK_TASKS));
    let closed = crate::network::peer_closed(d.network.as_ref());
    tokio::pin!(closed);
    loop {
        let (channel, kind, payload) = tokio::select! {
            () = &mut refresh => break,
            frame = wire::read_frame(&mut stdout) => match frame {
                Ok(Some(frame)) => frame,
                _ => break,
            },
            () = line.retired.notified() => break,
            () = &mut closed => break,
            () = heard.silent_for(silence), if !network => {
                crate::logs::debug!("machine {} sent nothing for {} s", m.name, silence.as_secs());
                break;
            }
        };
        if d.network.as_ref().is_some_and(|peer| !peer.trusted()) {
            break;
        }
        match (channel, kind) {
            (0, wire::DATA) => {
                let Ok(message) = serde_json::from_slice::<Value>(&payload) else { continue };
                let mirror_call = lock(&line.mirror).0;
                match message["method"].as_str() {
                    None if message["id"] == mirror_call => {
                        lock(&line.mirror).1 = message["result"]["channel"].as_u64().map(|c| c as u32);
                        mirror_replace(core, m, message["result"]["terminals"].as_array().cloned().unwrap_or_default());
                        if message["result"]["channel"].is_u64() {
                            // Docs are not in terminal snapshots: readers must refetch after a gap.
                            core.documents_missed(&mut core.lock());
                        }
                        core.ask_for_effects(&core.lock());
                    }
                    None => line.take_reply(message),
                    Some("$/cancelRequest") => {
                        let id = message["params"]["id"].to_string();
                        inflight.cancel(Some(&id));
                    }
                    Some(_) => {
                        let restricted = d.network.as_ref().is_some_and(crate::network::Peer::restricted);
                        let grant = d.network.as_ref().map_or_else(|| m.id.clone(), crate::network::Peer::grant_key);
                        let peer = d.network.clone();
                        let (core, m, line) = (core.clone(), m.clone(), line.clone());
                        if network && message["method"] == "notes" {
                            from_machine(core, m, line, message, grant, restricted, peer).await;
                            continue;
                        }
                        let permit = if !network {
                            None
                        } else if let Ok(permit) = call_slots.clone().try_acquire_owned() {
                            Some(permit)
                        } else {
                            if let Some(id) = message.get("id") {
                                line.message(&crate::rpc::response(
                                    id.clone(),
                                    Err(RpcError::new("busy", "too many concurrent callback requests", "")),
                                ));
                            }
                            continue;
                        };
                        let peer_closed = d.network.as_ref().map(crate::network::Peer::closed);
                        inflight.spawn(message, |message| async move {
                            let _permit = permit;
                            let work = from_machine(core, m, line, message, grant, restricted, peer);
                            if let Some(peer_closed) = peer_closed {
                                tokio::select! { biased; () = peer_closed => {}, () = work => {} }
                            } else {
                                work.await;
                            }
                        });
                    }
                }
            }
            (0, _) => {}
            (there, wire::DATA) if lock(&line.mirror).1 == Some(there) => {
                if !mirror_events(core, m, &line, &payload) {
                    break;
                }
                let _ = line.frames.send(wire::encode(there, wire::CREDIT, &(payload.len() as u32).to_le_bytes()));
            }
            (there, wire::DATA) => {
                if let Some(Stream { sink: (conn, here), .. }) = lock(&line.streams).get(&there) {
                    conn.with(|out| {
                        // Empty: it cancels a snapshot, for this viewer too.
                        if payload.is_empty() {
                            out.paint(*here, wire::DATA, b"");
                        } else {
                            out.data(*here, &payload);
                        }
                    });
                }
            }
            (there, wire::SNAPSHOT) => {
                if let Some(Stream { sink: (conn, here), .. }) = lock(&line.streams).get(&there) {
                    conn.with(|out| out.paint(*here, wire::SNAPSHOT, &payload));
                }
            }
            (there, wire::SIZE_CONTROL) if payload.len() == 5 => {
                if let Some(stream) = lock(&line.streams).get_mut(&there) {
                    stream.remote_cols = Some(u16::from_le_bytes([payload[0], payload[1]]));
                    let (conn, here) = &stream.sink;
                    conn.with(|out| out.size_marker(*here, &payload));
                }
            }
            (there, wire::CREDIT) if payload.len() == 4 => {
                confirmed(core, &line, there, u32::from_le_bytes(payload[..4].try_into().unwrap()) as usize);
            }
            (there, wire::REATTACHED) => reattached_there(core, &line, there, payload),
            (there, wire::CLOSE) => {
                let mut st = core.lock();
                if let Some(Stream { sink: (conn, here), .. }) = lock(&line.streams).remove(&there) {
                    st.relayed.remove(&(conn_key(&conn), here));
                    conn.with(|out| out.finish(here, &payload));
                }
            }
            _ => {}
        }
    }
    writer.abort();
    if let Some(drain) = drain {
        drain.abort();
    }
    // No longer the line to use, before anyone waiting hears it is lost (a
    // retry must not pick this dead line up again).
    {
        let mut st = core.lock();
        if matches!(st.lines.get(&m.id), Some(LineState::Connected(l)) if Arc::ptr_eq(l, &line)) {
            st.lines.insert(m.id.clone(), LineState::Connecting);
        }
    }
    // Calls still waiting on it fail now ("lost the line"), not at their deadline.
    line.close();
    // Viewers here hear that the line is gone and stay open; the programs keep
    // running there, and the viewers get them back with the line.
    let streams = std::mem::take(&mut *lock(&line.streams));
    for Stream { sink: (conn, here), remote_cols, .. } in streams.into_values() {
        let cols = remote_cols
            .map(u64::from)
            .or_else(|| {
                core.lock()
                    .relayed
                    .get(&(conn_key(&conn), here))
                    .filter(|viewer| viewer.params["size_control"] != true)
                    .and_then(|viewer| viewer.params["cols"].as_u64())
            })
            .unwrap_or(1);
        let notice = lost_notice(&m.name, cols);
        conn.with(|out| {
            out.data(here, notice.as_bytes());
        });
    }
    // Killed, not waited for: a Mac core once never heard the old ssh had
    // died and stayed "connecting" for good. It is reaped in the background.
    if let Some(mut child) = d.child {
        let _ = child.start_kill();
    }
}

/// CAN first: the line may have dropped mid-sequence, which would swallow this.
fn lost_notice(machine: &str, cols: u64) -> String {
    // Machine names are ASCII, so each byte of the notice takes one cell.
    let full = format!("[line to {machine} lost; reconnecting...]");
    let text = [full.as_str(), "[line lost]", "lost"].into_iter().find(|s| s.len() as u64 <= cols).unwrap_or("!");
    format!("\x18\r\x1b[0m\x1b[2K{text}")
}

const MAX_MIRROR_TERMINALS: usize = 1024;
/// Room for a clipboard write, 1 MiB in base64.
const MAX_MIRROR_LINE_BYTES: usize = 2 * 1024 * 1024;
const MAX_MIRROR_TOTAL_BYTES: usize = 4 * 1024 * 1024;
const MAX_CALLBACK_TASKS: usize = 16;
const MAX_AFAR_NOTES_PER_PARENT: usize = 32;
pub(crate) const MAX_AFAR_NOTE_BYTES: usize = 4096;

fn cap_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn json_bytes(v: &Value) -> usize {
    match v {
        Value::Null => 4,
        Value::Bool(b) => {
            if *b {
                4
            } else {
                5
            }
        }
        Value::Number(_) => 16,
        Value::String(s) => s.len() + 2,
        Value::Array(a) => 2 + a.iter().map(json_bytes).sum::<usize>(),
        Value::Object(m) => 2 + m.iter().map(|(k, v)| k.len() + 4 + json_bytes(v)).sum::<usize>(),
    }
}

/// A machine's terminals now (after a connect, or after it says we missed
/// some): subscribers here hear what appeared, changed or went.
fn mirror_replace(core: &Core, m: &Machine, terminals: Vec<Value>) {
    let mut st = core.lock();
    let Some(name) = st.machines.iter().find(|current| current.id == m.id).map(|m| m.name.clone()) else { return };
    let mut fresh = std::collections::BTreeMap::new();
    let mut total_bytes = 0usize;
    for t in terminals {
        if m.is_network() && fresh.len() >= MAX_MIRROR_TERMINALS {
            break;
        }
        if !t.is_object() {
            continue;
        }
        // Only bare local terminal IDs from this peer; never accept a `/`-qualified
        // address that could localize to this core or a third machine.
        let Some(raw) = t["address"].as_str().filter(|a| crate::terminals::parse_id(a).is_some()) else {
            continue;
        };
        let address = format!("{name}/{raw}");
        let mut t = localize_in(core, &st, &name, &[], t);
        t["address"] = address.clone().into();
        let entry_bytes = json_bytes(&t);
        if m.is_network() && total_bytes.saturating_add(entry_bytes) > MAX_MIRROR_TOTAL_BYTES {
            break;
        }
        total_bytes += entry_bytes;
        fresh.insert(address, t);
    }
    // In place before anyone hears of it: a subscriber that is behind gets a snapshot instead.
    st.mirror_bytes.insert(m.id.clone(), total_bytes);
    let old = st.mirrors.insert(m.id.clone(), fresh.clone()).unwrap_or_default();
    for (address, record) in old.iter().filter(|(a, _)| !fresh.contains_key(*a)) {
        core.deliver(&mut st, "removed", address, json!({}), record, Some(record));
    }
    for (address, record) in fresh.iter().filter(|(a, r)| old.get(*a) != Some(*r)) {
        core.deliver(&mut st, "created", address, record.clone(), record, None);
    }
}

pub fn rename_mirror(core: &Core, st: &mut State, id: &str, old: &str, new: &str) {
    let Some(records) = st.mirrors.remove(id) else { return };
    let mut renamed = std::collections::BTreeMap::new();
    let mut total_bytes = 0usize;
    for record in records.values() {
        let mut record = record.clone();
        map_addresses(&mut record, &|s| match s.split_once('/') {
            Some((prefix, rest)) if prefix == old => format!("{new}/{rest}"),
            _ => s.to_owned(),
        });
        let address = record["address"].as_str().unwrap_or_default().to_owned();
        total_bytes = total_bytes.saturating_add(json_bytes(&record));
        renamed.insert(address, record);
    }
    st.mirror_bytes.insert(id.to_owned(), total_bytes);
    st.mirrors.insert(id.to_owned(), renamed.clone());
    for (address, record) in records {
        core.deliver(st, "removed", &address, json!({}), &record, Some(&record));
    }
    for (address, record) in renamed {
        core.deliver(st, "created", &address, record.clone(), &record, None);
    }
    core.ask_for_effects(st); // by its new name
}

/// Event lines from a machine: applied to its mirror, passed on as seen from here.
/// Returns `false` if the peer exceeded the line buffer limit so the line is closed.
fn mirror_events(core: &Core, m: &Machine, line: &Line, payload: &[u8]) -> bool {
    let lines: Vec<Vec<u8>> = {
        let mut mirror = lock(&line.mirror);
        if m.is_network() && mirror.2.len().saturating_add(payload.len()) > MAX_MIRROR_LINE_BYTES {
            mirror.2.clear();
            return false;
        }
        mirror.2.extend_from_slice(payload);
        let whole = mirror.2.iter().rposition(|b| *b == b'\n').map_or(0, |at| at + 1);
        let done: Vec<u8> = mirror.2.drain(..whole).collect();
        done.split(|b| *b == b'\n').filter(|l| !l.is_empty()).map(<[u8]>::to_vec).collect()
    };
    for l in lines {
        let Ok(msg) = serde_json::from_slice::<Value>(&l) else { continue };
        match msg["method"].as_str() {
            Some("event") => mirror_event(core, m, msg["params"].clone()),
            Some("missed") => {
                mirror_replace(core, m, msg["params"]["terminals"].as_array().cloned().unwrap_or_default());
                core.documents_missed(&mut core.lock());
            }
            _ => {}
        }
    }
    true
}

fn mirror_event(core: &Core, m: &Machine, p: Value) {
    let mut st = core.lock();
    let Some(name) = st.machines.iter().find(|current| current.id == m.id).map(|m| m.name.clone()) else { return };
    let kind = p["type"].as_str().unwrap_or_default().to_owned();
    if kind == "doc" {
        // Only this machine, not docs it in turn watches on a third core.
        if p.get("machine").is_none() {
            let data = p["data"].clone();
            let doc = data["name"].as_str().unwrap_or_default().to_string();
            core.doc_event(&mut st, &doc, data, Some(&name));
        }
        return;
    }
    // Reject spoofed `/`-containing addresses before localization: a peer may
    // only report events for its own bare `tN` terminals.
    let Some(raw) = p["terminal"].as_str().filter(|a| crate::terminals::parse_id(a).is_some()) else {
        return;
    };
    let address = format!("{name}/{raw}");
    if kind == "effect" {
        // It changes nothing in the record, and who asked may be gone by now.
        if let Some(data) = crate::effects::from_afar(&p["data"])
            && let Some(record) = st.mirrors.get(&m.id).and_then(|mirror| mirror.get(&address)).cloned()
        {
            core.tell_effect(&mut st, &address, data, &record);
        }
        return;
    }
    let p = localize_in(core, &st, &name, &[], p);
    let mut data = p["data"].clone();
    let used_bytes = st.mirror_bytes.get(&m.id).copied().unwrap_or(0);
    let (record, was, next_bytes) = {
        let mirror = st.mirrors.entry(m.id.clone()).or_default();
        match kind.as_str() {
            "created" | "restarted" => {
                if !data.is_object() {
                    return;
                }
                if m.is_network() && !mirror.contains_key(&address) && mirror.len() >= MAX_MIRROR_TERMINALS {
                    return;
                }
                data["address"] = address.clone().into();
                let prev_bytes = mirror.get(&address).map_or(0, json_bytes);
                let add_bytes = json_bytes(&data);
                let next = used_bytes.saturating_sub(prev_bytes).saturating_add(add_bytes);
                if m.is_network() && next > MAX_MIRROR_TOTAL_BYTES {
                    return;
                }
                mirror.insert(address.clone(), data.clone());
                (data.clone(), None, next)
            }
            "removed" => match mirror.remove(&address) {
                Some(record) => {
                    let next = used_bytes.saturating_sub(json_bytes(&record));
                    (record.clone(), Some(record), next)
                }
                None => return,
            },
            _ => {
                if !data.is_object() && kind != "foreground" {
                    return;
                }
                let Some(record) = mirror.get_mut(&address) else { return };
                let was = record.clone();
                let prev_bytes = json_bytes(&was);
                let mut updated = was.clone();
                apply(&mut updated, &kind, &data);
                let next = used_bytes.saturating_sub(prev_bytes).saturating_add(json_bytes(&updated));
                if m.is_network() && next > MAX_MIRROR_TOTAL_BYTES {
                    return;
                }
                *record = updated.clone();
                (updated, Some(was), next)
            }
        }
    };
    st.mirror_bytes.insert(m.id.clone(), next_bytes);
    core.deliver(&mut st, &kind, &address, data, &record, was.as_ref());
}

/// An event's change, applied to a terminal record (see wiki/API.md).
fn apply(record: &mut Value, kind: &str, data: &Value) {
    let set = |record: &mut Value, keys: &[&str]| keys.iter().for_each(|k| record[*k] = data[*k].clone());
    match kind {
        "finished" | "lost" => {
            record["state"] = if kind == "lost" { "live" } else { "finished" }.into();
            if kind == "lost" {
                record["pid"] = Value::Null;
            }
            set(record, &["reason", "exit_code", "signal", "finished_ms"]);
            record["waiting"] = (data["waiting"] == true).into();
            record.as_object_mut().map(|r| r.remove("foreground"));
            record["progress"] = Value::Null;
        }
        "status" => set(record, &["status", "records", "reported", "status_by", "status_ms"]),
        "suspended" => set(record, &["suspended"]),
        "turn" => set(record, &["turn"]),
        "title" => set(record, &["title"]),
        "labels" => set(record, &["labels"]),
        "waiting" => set(record, &["waiting", "missing_folder"]),
        // A core of v0.0.1 only tells `keep`.
        "keep" => ["keep", "recovery", "waiting", "die_with_parent"]
            .iter()
            .filter(|k| data.get(**k).is_some())
            .for_each(|k| record[*k] = data[*k].clone()),
        "size" => set(record, &["cols", "rows"]),
        "foreground" => record["foreground"] = data.clone(),
        "progress" => record["progress"] = crate::progress::told(data),
        _ => {}
    }
}

/// What a machine may ask of terminals here that are parents of its own.
const CALLS_BACK: &[&str] = &["terminal.send", "terminal.get", "terminal.read", "terminal.wait"];

/// A call or a note from a machine we dialed. It reaches only terminals here
/// that started work there: adding a machine gives it no say over the rest.
/// When `restricted` (reverse direction not allowed on a network member), only
/// `terminal.send` to its parent terminal (without `--force`) and automatic
/// child `notes` are allowed; everything else is refused.
async fn from_machine(
    core: Arc<Core>,
    m: Machine,
    line: Arc<Line>,
    message: Value,
    grant: String,
    restricted: bool,
    peer: Option<crate::network::Peer>,
) {
    let method = message["method"].as_str().unwrap_or_default();
    let mut params = message["params"].clone();
    let key = if method == "notes" { "parent" } else { "terminal" };
    let parent = params[key].as_str().and_then(|t| {
        let st = core.lock();
        let id = st.reg.resolve(crate::addr::local(t, &core.info.id, &core.info.name).ok()?).ok()?;
        st.reg.terminals.get(&id).is_some_and(|t| t.afar.contains(&grant)).then_some(id)
    });
    if method == "notes" {
        if let (Some(id), Some(text)) = (parent, params["text"].as_str()) {
            let mut st = core.lock();
            if st.reg.terminals.get(&id).is_none_or(|t| !t.afar.contains(&grant)) {
                return;
            }
            if m.is_network()
                && st.afar_notes.get(&id).is_some_and(|q| {
                    q.iter().filter(|note| note.grant.starts_with(crate::network::TARGET)).count()
                        >= MAX_AFAR_NOTES_PER_PARENT
                })
            {
                return;
            }
            st.next_note_seq = st.next_note_seq.wrapping_add(1);
            let seq = st.next_note_seq;
            st.afar_notes.entry(id).or_default().push(crate::notes::AfarNote {
                seq,
                text: if m.is_network() { cap_utf8(text, MAX_AFAR_NOTE_BYTES) } else { text }.to_owned(),
                grant,
                peer,
            });
            drop(st);
            let _ = core.jobs.send(crate::notes::Job::Notes(id));
        }
        return;
    }
    let allowed = if restricted { method == "terminal.send" } else { CALLS_BACK.contains(&method) };
    let result = match parent.filter(|_| allowed) {
        None => Err(RpcError::new(
            "denied",
            if restricted {
                format!("{} has outbound restricted and can only send to its parent terminal", m.name)
            } else {
                format!("{} may only reach the terminals here that started its own", m.name)
            },
            "",
        )),
        Some(id) => {
            params["terminal"] = crate::terminals::address(id).into();
            if m.is_network() && method == "terminal.wait" && !params["children"].is_null() {
                Err(RpcError::new("denied", "remote callbacks cannot wait on children", ""))
            } else if restricted && method == "terminal.send" && params["force"] == true {
                Err(RpcError::new("denied", "remote callbacks cannot use --force", ""))
            } else {
                if let Some(caller) = params["caller"].as_str() {
                    params["caller"] = format!("{}/{caller}", m.id).into();
                }
                let call = crate::api::Call { core: &core, conn: None, peer: None, plain: None, can_wait: !restricted };
                crate::api::dispatch(&call, method, params).await
            }
        }
    };
    if !peer.as_ref().is_some_and(crate::network::Peer::is_ended)
        && let Some(id) = message.get("id")
    {
        line.message(&crate::rpc::response(id.clone(), result));
    }
}

pub(crate) async fn stream_peer(core: &Core, on: &str) -> Result<crate::network::Peer, RpcError> {
    let m = core
        .lock()
        .machines
        .iter()
        .find(|m| m.name == on || m.id == on)
        .filter(|m| m.is_network() && on != core.info.name && on != core.info.id)
        .cloned()
        .ok_or_else(|| RpcError::new("denied", "streams require an Apollo Network machine", "apc machine ls"))?;
    let line = route::line(core, &m).await?;
    let peer = line
        .network_peer
        .as_ref()
        .filter(|p| Some(p.remote_id()) == crate::network::peer_key(&m.target) && p.trusted())
        .ok_or_else(|| RpcError::new("denied", "network access lost", ""))?;
    if peer.session.is_none() {
        return Err(RpcError::new(
            "needs_update",
            format!("update the remote Core on {on} for network streams"),
            "apc update",
        ));
    }
    Ok(peer.clone())
}
