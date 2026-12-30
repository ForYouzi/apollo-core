//! The core daemon: one per session, guarded by a lock, serving a local socket
//! (a named pipe on Windows).

use crate::api::{self, CoreInfo};
use crate::logs::{Level, debug, error, failing, info};
use crate::paths::Paths;
use crate::platform::{self, AsyncListener};
use crate::rpc::{self, RpcError};
use crate::runtime::Core;
use crate::wire::{self, Conn};
use serde_json::Value;
use std::io;
use std::path::Path;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

tokio::task_local! {
    static CANCEL_ON_DISCONNECT: Arc<Cancellation>;
}

struct Cancellation {
    send: bool,
    cancelled: tokio::sync::watch::Sender<bool>,
}

impl Cancellation {
    fn for_request(request: &Value) -> Option<Arc<Self>> {
        let send = request["method"] == "terminal.send";
        (send || (request["method"] == "terminal.run" && request["params"]["wait"] == true))
            .then(|| Arc::new(Self { send, cancelled: tokio::sync::watch::Sender::new(false) }))
    }

    fn cancel(&self) {
        self.cancelled.send_replace(true);
    }
}

pub(crate) fn check_cancelled() -> Result<(), RpcError> {
    if CANCEL_ON_DISCONNECT.try_with(|c| c.send && *c.cancelled.borrow()).unwrap_or(false) {
        Err(RpcError::new("cancelled", "send cancelled before typing", "send again if still needed"))
    } else {
        Ok(())
    }
}

/// `f` as the handling of a `terminal.send`, and what its caller's leaving does.
#[cfg(test)]
pub(crate) fn as_send<F: Future>(f: F) -> (impl Future<Output = F::Output>, impl Fn()) {
    let call = Arc::new(Cancellation { send: true, cancelled: tokio::sync::watch::Sender::new(false) });
    (CANCEL_ON_DISCONNECT.scope(call.clone(), f), move || call.cancel())
}

pub(crate) fn cancelled() -> RpcError {
    RpcError::new("cancelled", "caller cancelled the request", "check the terminal before retrying")
}

pub(crate) async fn request_cancelled() {
    let Ok(mut cancelled) = CANCEL_ON_DISCONNECT.try_with(|c| c.cancelled.subscribe()) else {
        return std::future::pending().await;
    };
    let _ = cancelled.wait_for(|&cancelled| cancelled).await;
}

type Reader = BufReader<platform::AsyncRead>;
type Writer = platform::AsyncWrite;

pub fn serve() -> io::Result<()> {
    let paths = Paths::from_env().map_err(|e| io::Error::other(e.message))?;
    crate::logs::start("core", &paths);
    platform::raise_nofile_limit();
    paths.create_dirs()?;
    let path = paths.state.join("core.lock");
    let mut lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path)?;
    // Someone else holds the lock: they serve (or are handing over to whoever
    // starts the next core), or delete this session. Waiting here would start
    // an unwanted core after a stop.
    if !crate::paths::lock(&lock, &path) {
        return Ok(());
    }
    // A core of another state on this socket (another HOME or XDG_STATE_HOME):
    // adopting would take its holders and end their programs.
    if crate::client::connect_existing(&paths).is_some() {
        return Err(io::Error::other(format!("another core already listens at {}", paths.socket.display())));
    }
    // Where we listen, for clients whose env points elsewhere.
    lock.set_len(0)?;
    io::Write::write_all(&mut lock, paths.socket.as_os_str().as_encoded_bytes())?;
    if let Ok(exe) = crate::client::exe() {
        crate::names::complete(&exe);
    }
    // The winning serve is still single-threaded, including when launched by an old holder.
    let _ = platform::login_session();
    unsafe { crate::restart::restore(&paths) };
    crate::logs::follow_setting();
    let log = crate::logs::Log::new(&paths.state, crate::logs::CORE);
    log.limit();
    let info = load_identity(&paths.state, platform::machine_id())?;
    let socket = paths.socket.clone();
    let _shutdown_watch = platform::monitor_host_shutdown();
    // Adopt the holder's terminals before anyone can talk to us.
    let core = Core::start(paths, info)?;
    let bound = AsyncListener::bind(&socket)?;

    let mut starts = None;
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let stopped = runtime.block_on(async {
        let mut listener = AsyncListener::serve(bound)?;
        crate::logs::started(&core.paths);
        platform::start_logout_linger();
        crate::restart::discard(&core.paths);
        let kept = core.clone();
        tokio::spawn(async move {
            kept.clone().recover_kept(true).await;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                kept.clone().recover_kept(false).await;
            }
        });
        if let Some(jobs) = core.jobs_rx.lock().unwrap_or_else(|p| p.into_inner()).take() {
            tokio::spawn(core.clone().run_jobs(jobs));
        }
        crate::remote::start_all(&core);
        if let Err(err) = crate::network::reload(&core) {
            error!("the network is off: {}", crate::network::known(&err));
        }
        tokio::spawn(core.clone().watch_foreground());
        let agents = core.clone();
        tokio::spawn(async move { agents.ssh_agents.keep_looking().await });
        tokio::spawn(core.clone().save_when_due());
        tokio::spawn(core.clone().save_live_screens());
        tokio::spawn(core.clone().limit_logs(log));
        tokio::spawn(core.clone().expire_image_answers());
        tokio::spawn(core.clone().tell_progress_when_due());
        let term = platform::termination();
        tokio::pin!(term);
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    match accepted {
                        Ok((read, write)) => {
                            crate::logs::ended("accept");
                            tokio::spawn(connection(core.clone(), read, write));
                        }
                        Err(err) => {
                            failing("accept", Level::Error, format_args!("clients can't connect: {err}"));
                            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                        }
                    }
                }
                _ = core.stop.notified() => {
                    if core.restart.load(std::sync::atomic::Ordering::SeqCst) {
                        info!("restarting: a client asked for it, programs keep running");
                    }
                    break;
                }
                // Keep programs/screens, but only an explicit restart preserves environment.
                _ = &mut term => {
                    info!("stopping: the system asked for it, programs keep running");
                    crate::restart::on_sigterm(&core);
                    break;
                }
            }
        }
        if starts_next(&core) {
            starts = crate::client::hold_starts(&core.paths).await;
        }
        platform::remove_endpoint(&socket);
        // Programs that outlive a restart still have it as their agent.
        if !core.restart.load(std::sync::atomic::Ordering::SeqCst) {
            platform::remove_endpoint(&core.paths.ssh_agent());
        }
        let finished = finish(&core).await;
        crate::network::stop(&core).await;
        finished
    });
    // All that must be saved is saved. On Windows a thread may still read the pipe of a background program
    // that an exec left running, for as long as that runs.
    runtime.shutdown_timeout(std::time::Duration::from_secs(1));
    if starts_next(&core) {
        drop(lock); // The pipe closed with the runtime.
        let unelevated_clients = !core.restart_fresh.load(std::sync::atomic::Ordering::SeqCst);
        if let Err(e) = crate::client::spawn_core(&core.paths, true, unelevated_clients, starts) {
            error!("cannot start the next core: {}", e.message);
        }
    }
    stopped
}

/// Whoever asks for a restart starts the next core, except when that may be a program that isn't
/// elevated: the core it starts could not reach the elevated holders, and their terminals.
fn starts_next(core: &Core) -> bool {
    platform::unelevated_clients() && core.restart.load(std::sync::atomic::Ordering::SeqCst)
}

/// Finish queued registry work before the runtime cancels its tasks (which still own Core).
pub(crate) async fn finish(core: &Core) -> io::Result<()> {
    if core.restart.load(std::sync::atomic::Ordering::SeqCst) {
        // What clients typed goes on to the programs before the holders are let go, and nothing more is
        // taken: a client sees its connection end at once, and keeps what comes after for the next core.
        core.leaving.send_replace(true);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), core.leaving.closed()).await;
        core.handover().await.inspect_err(|e| error!("the last changes are not saved: {e}"))?;
    }
    if let Err(e) = core.flush_saved().await {
        error!("the last changes are not saved: {}", e.message);
    }
    Ok(())
}

/// core.json: the identity, and the system's machine id it was made on.
#[derive(serde::Serialize, serde::Deserialize)]
struct Identity {
    #[serde(flatten)]
    info: CoreInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    machine_id: Option<String>,
}

/// What a copy of another machine's disk must not bring along: that
/// machine's terminals, screens, files, execs and the cores that dialed it.
/// Kept: the machines it reaches and the clients' docs (settings, not life).
const CLONE_FORGETS: &[&str] = &["terminals.json", "peers.json", "screens", "files", "execs"];

/// Permanent core identity: created on first start, kept until state is
/// wiped, or until the disk turns up under another machine id (a snapshot,
/// an image): then this is a new machine, with a new id and none of the
/// old one's life. A hostname change is no clone: people rename machines.
/// A file from before machine ids adopts the current one; with none
/// readable, the id stays.
fn load_identity(state: &Path, machine_id: Option<String>) -> io::Result<CoreInfo> {
    let path = state.join("core.json");
    let saved: Option<Identity> = crate::paths::read_state(&path)?;
    let info = match saved {
        Some(saved) if saved.machine_id.is_some() && machine_id.is_some() && saved.machine_id != machine_id => {
            info!(
                "this disk came from another machine: core has a new identity, and that machine's terminals are gone"
            );
            // All gone before the new identity is written, or the next start tries again.
            for name in CLONE_FORGETS {
                let p = state.join(name);
                let gone = if p.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
                if let Err(e) = gone.or_else(|e| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(e) }) {
                    return Err(io::Error::new(e.kind(), format!("forgetting the copied {name}: {e}")));
                }
            }
            CoreInfo { id: platform::random_hex(), name: hostname() }
        }
        Some(saved) if saved.machine_id == machine_id || machine_id.is_none() => return Ok(saved.info),
        Some(saved) => saved.info,
        None => CoreInfo { id: platform::random_hex(), name: hostname() },
    };
    let identity = Identity { info, machine_id };
    crate::paths::write_atomic(&path, &serde_json::to_vec_pretty(&identity).map_err(io::Error::other)?)?;
    Ok(identity.info)
}

pub(crate) fn hostname() -> String {
    let name = platform::hostname();
    crate::addr::clean_name(name.split('.').next().unwrap_or_default())
}

async fn connection(core: Arc<Core>, read: platform::AsyncRead, write: Writer) -> io::Result<()> {
    let plain = std::sync::Mutex::new(None);
    let result = messages(core.clone(), &plain, read, write).await;
    api::plain_ended(&core, &plain);
    drop(plain);
    core.unsubscribe_closed(&mut core.lock());
    result
}

/// A connection starts in plain mode (one JSON-RPC message per line);
/// a successful `hello` with `framed: true` switches it to frames.
async fn messages(
    core: Arc<Core>,
    plain: &std::sync::Mutex<Option<api::PlainSub>>,
    read: platform::AsyncRead,
    mut write: Writer,
) -> io::Result<()> {
    let mut read = BufReader::new(read);
    let mut line = String::new();
    let mut fresh = true;
    let mut stream_ready = false;
    let mut ahead = Vec::new(); // what came while an exec ran
    loop {
        line.clear();
        match ahead.iter().position(|b| *b == b'\n') {
            Some(at) => line = String::from_utf8_lossy(&ahead.drain(..=at).collect::<Vec<u8>>()).into_owned(),
            None => {
                if read.read_line(&mut line).await? == 0 && ahead.is_empty() {
                    return Ok(());
                }
                line.insert_str(0, &String::from_utf8_lossy(&std::mem::take(&mut ahead)));
            }
        }
        if line.trim().is_empty() {
            continue;
        }
        let handling = handle(&core, None, None, Some(plain), line.as_bytes());
        // An exec ends when its caller goes away.
        let request = serde_json::from_str::<Value>(&line).unwrap_or_default();
        if stream_ready && matches!(request["method"].as_str(), Some("stream.open" | "stream.check")) {
            return crate::stream::local(&core, request, read, write).await;
        }
        let handled = match request["method"].as_str() {
            Some("machine.exec") => tokio::select! {
                handled = handling => handled,
                () = closed(&mut read, &mut ahead) => return Ok(()),
            },
            Some("terminal.put" | "terminal.wait" | "network.login.start" | "network.login.wait") => tokio::select! {
                biased;
                () = disconnected(&mut read, &mut ahead) => return Ok(()),
                handled = handling => handled,
            },
            _ => match Cancellation::for_request(&request) {
                Some(cancelled) => {
                    let handling = CANCEL_ON_DISCONNECT.scope(cancelled.clone(), handling);
                    tokio::pin!(handling);
                    tokio::select! {
                        biased;
                        () = disconnected(&mut read, &mut ahead) => {
                            cancelled.cancel();
                            handling.await;
                            return Ok(());
                        }
                        handled = &mut handling => handled,
                    }
                }
                None => handling.await,
            },
        };
        // `apc connect` registers its agent before its caller's first message.
        if request["method"] != "ssh_agent.register" {
            stream_ready = fresh
                && request["method"] == "hello"
                && handled.reply.as_ref().is_some_and(|v| v["result"]["framed"] == false);
            fresh = false;
        }
        let wrote = match &handled.reply {
            Some(reply) => write.write_all(format!("{reply}\n").as_bytes()).await,
            None => Ok(()),
        };
        // Even if the caller is gone: `apc server stop` typed in one of our
        // terminals ends its own caller before the reply.
        handled.after(&core);
        wrote?;
        let sub = plain.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let Some(sub) = sub {
            return plain_events(&core, sub, read, write).await;
        }
        if handled.framed {
            break;
        }
    }
    // Another core dialing in says who it is in its hello.
    let hello: Value = serde_json::from_str(&line).unwrap_or_default();
    framed_connection(core, None, hello["params"].clone(), read, write).await
}

pub(crate) async fn network_hello(
    core: &Arc<Core>,
    peer: &crate::network::Peer,
    identity: Option<&CoreInfo>,
    message: Value,
    tx: &mut iroh::endpoint::SendStream,
) -> io::Result<(Value, Value, Option<CoreInfo>)> {
    let params = message["params"].clone();
    if !peer.trusted() || message["method"] != "hello" || params["framed"] != true {
        return Err(io::Error::other("invalid network hello"));
    }
    if message.get("id").is_none() || message.get("stream").is_some() || params.get("on").is_some() {
        return Err(io::Error::other("invalid network hello"));
    }
    let handled = handle(core, None, None, None, &serde_json::to_vec(&message)?).await;
    let reply = handled.reply.ok_or_else(|| io::Error::other("missing hello reply"))?;
    if !handled.framed {
        crate::stream::line(tx, &reply).await?;
        return Err(io::Error::other("network hello rejected"));
    }
    if params["core"].is_null() {
        return match identity {
            Some(_) => Err(io::Error::other("network hello missing core identity")),
            None => Ok((params, reply, None)),
        };
    }
    let incoming: CoreInfo = serde_json::from_value(params["core"].clone())
        .map_err(|_| io::Error::other("invalid network peer core identity"))?;
    if let Some(ssh_name) = crate::network::colliding_ssh_machine(core, &incoming.id) {
        let err = crate::rpc::RpcError::new(
            "denied",
            format!(
                "network member shares a core with SSH machine {ssh_name} on {}; run `apc machine rm --ssh {ssh_name}` on {} to switch",
                core.info.name, core.info.name
            ),
            format!("apc machine rm --ssh {ssh_name}"),
        );
        let reply = serde_json::json!({"jsonrpc": "2.0", "id": message["id"], "error": err.to_json()});
        let _ = tx.write_all(format!("{reply}\n").as_bytes()).await;
        return Err(io::Error::other("identity collision"));
    }
    if let Some(known) = identity
        && known.id != incoming.id
    {
        return Err(io::Error::other("network peer core identity changed"));
    }
    peer.verify_incoming_core(core, &incoming).map_err(io::Error::other)?;
    if !crate::network::identity_available(core, &incoming) {
        return Err(io::Error::other("identity unavailable"));
    }
    Ok((params, reply, Some(incoming)))
}

pub(crate) async fn framed_connection(
    core: Arc<Core>,
    network: Option<&crate::network::Peer>,
    hello: Value,
    mut read: impl tokio::io::AsyncRead + Unpin,
    write: impl tokio::io::AsyncWrite + Send + Unpin + 'static,
) -> io::Result<()> {
    let conn = Arc::new(if network.is_some() { Conn::for_network() } else { Conn::default() });
    let register = || crate::remote::peer_joined(&core, &conn, &hello);
    if !network.map_or_else(register, |peer| peer.while_trusted(register).unwrap_or(false)) {
        return Ok(());
    }
    let mut writer = tokio::spawn(write_frames(conn.clone(), write));
    let mut leaving = core.leaving.subscribe();
    // It ends when it closes, can't be written to, or stopped reading so long
    // that its replies passed `MAX_CONTROL`.
    let result = tokio::select! {
        result = read_frames(&core, &conn, &mut read, network, &mut leaving) => result,
        () = crate::network::peer_closed(network) => Ok(()),
        _ = &mut writer => Ok(()),
        () = conn.end.notified() => Ok(()),
        () = conn.overflowed.notified() => {
            debug!("a client stopped reading its replies: disconnected");
            Ok(())
        }
    };
    if *leaving.borrow() {
        // The next core has its terminals: here nothing changes any more. What a viewer typed to another
        // machine is confirmed by the core there, and must be, or it would be sent twice.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
        while crate::remote::unconfirmed(&core, &conn) && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        conn.last.store(true, std::sync::atomic::Ordering::SeqCst);
        conn.wake.notify_one();
        if tokio::time::timeout(std::time::Duration::from_millis(500), &mut writer).await.is_err() {
            writer.abort();
            let _ = writer.await;
        }
        return result;
    }
    core.detach(&conn, None);
    crate::remote::conn_gone(&core, &conn);
    crate::remote::peer_left(&core, &conn);
    conn.gone.store(true, std::sync::atomic::Ordering::SeqCst);
    let key = crate::remote::conn_key(&conn);
    crate::api::forget_puts(&mut core.lock(), |t| t.conn == key);
    core.ssh_agents.ended(key);
    writer.abort();
    result
}

/// A plain caller can finish sending while still waiting for its reply.
async fn disconnected(read: &mut Reader, ahead: &mut Vec<u8>) {
    closed(read, ahead).await;
    platform::reply_closed(read.get_ref()).await;
}

/// Returns once a plain connection is closed; what it sends meanwhile is
/// kept in `ahead` (up to a frame's worth, then it stops looking).
async fn closed(read: &mut Reader, ahead: &mut Vec<u8>) {
    while ahead.len() <= wire::MAX_PAYLOAD {
        let n = match read.fill_buf().await {
            Ok([]) | Err(_) => return,
            Ok(bytes) => {
                ahead.extend_from_slice(bytes);
                bytes.len()
            }
        };
        read.consume(n);
    }
    std::future::pending().await
}

pub fn heartbeat_every() -> std::time::Duration {
    let ms = std::env::var("APC_HEARTBEAT_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(15_000);
    std::time::Duration::from_millis(ms)
}

/// What a plain subscriber that fell behind gets in place of its queue. Under one lock: an event
/// that comes between the two would be told after the snapshot that has it.
fn caught_up(core: &Core, sub: &mut api::PlainSub) -> Option<String> {
    let st = core.lock();
    if !sub.behind.swap(false, std::sync::atomic::Ordering::SeqCst) {
        return None;
    }
    while sub.rx.try_recv().is_ok() {}
    Some(core.missed_line(&st, &sub.filter))
}

/// A plain connection after `events.subscribe`: notifications only, until it closes.
async fn plain_events(core: &Arc<Core>, mut sub: api::PlainSub, mut read: Reader, mut write: Writer) -> io::Result<()> {
    let stuck = std::time::Duration::from_secs(30);
    let mut tick = tokio::time::interval(heartbeat_every());
    tick.tick().await;
    let mut ignored = String::new();
    loop {
        let line = tokio::select! {
            line = sub.rx.recv() => match line {
                Some(line) => line,
                None => return Ok(()),
            },
            _ = tick.tick() => crate::events::heartbeat_line(core.lock().events.seq),
            n = read.read_line(&mut ignored) => {
                ignored.clear();
                if n? == 0 { return Ok(()) }
                continue;
            }
        };
        let line = caught_up(core, &mut sub).unwrap_or(line);
        // A client that stops reading for this long is dropped.
        match tokio::time::timeout(stuck, write.write_all(line.as_bytes())).await {
            Ok(result) => result?,
            Err(_) => return Ok(()),
        }
    }
}

/// Heartbeats on a framed event channel until it is gone.
pub fn heartbeat(core: Arc<Core>, conn: Arc<Conn>, channel: u32) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(heartbeat_every()).await;
            let st = core.lock();
            if !core.subscribed(&st, &conn, channel) {
                return;
            }
            let line = crate::events::heartbeat_line(st.events.seq);
            // Only into an empty queue: queued events already say it's alive, and a
            // full queue must overflow on an event (which brings `missed`).
            conn.with(|out| {
                if out.queued(channel) == 0 {
                    out.data(channel, line.as_bytes());
                }
            });
        }
    });
}

/// Sends whatever the outbox hands out: control first, then streams by credit.
async fn write_frames(conn: Arc<Conn>, mut write: impl tokio::io::AsyncWrite + Unpin) -> io::Result<()> {
    loop {
        conn.wake.notified().await;
        loop {
            let next = conn.outbox().next_frame();
            match next {
                Some(frame) => write.write_all(&frame).await?,
                None => break,
            }
        }
        if conn.last.load(std::sync::atomic::Ordering::SeqCst) {
            return write.flush().await;
        }
    }
}

/// The next frame; none once the client is gone, or core leaves and what came in was read: all of it,
/// unless the client goes on sending. What it isn't told of (`confirm_input`), it sends again.
async fn next_frame(
    read: &mut (impl tokio::io::AsyncRead + Unpin),
    leaving: &mut tokio::sync::watch::Receiver<bool>,
    until: &mut Option<tokio::time::Instant>,
) -> io::Result<Option<Result<wire::Frame, Vec<u8>>>> {
    let next = wire::read_frame_or_start(read);
    tokio::pin!(next);
    tokio::select! {
        biased;
        frame = &mut next, if until.is_none() => return frame,
        _ = leaving.wait_for(|leaving| *leaving) => {}
    }
    let now = tokio::time::Instant::now();
    let until = *until.get_or_insert(now + std::time::Duration::from_millis(20));
    let quiet = now + std::time::Duration::from_millis(1);
    if now >= until {
        return Ok(None);
    }
    tokio::time::timeout_at(quiet, next).await.unwrap_or(Ok(None))
}

async fn read_frames(
    core: &Arc<Core>,
    conn: &Arc<Conn>,
    read: &mut (impl tokio::io::AsyncRead + Unpin),
    network: Option<&crate::network::Peer>,
    leaving: &mut tokio::sync::watch::Receiver<bool>,
) -> io::Result<()> {
    let u16_at = |p: &[u8], i: usize| u16::from_le_bytes([p[i], p[i + 1]]);
    let mut inflight = Inflight::default();
    let mut until = None;
    while let Some(frame) = next_frame(read, leaving, &mut until).await? {
        let (channel, kind, payload) = match frame {
            Ok(frame) => frame,
            Err(start) => {
                conn.with(|out| out.control(wire::encode(0, wire::DATA, too_big(&start).to_string().as_bytes())));
                continue;
            }
        };
        if network.is_some_and(|peer| !peer.trusted()) {
            break;
        }
        if channel != 0 && crate::remote::relay_in(core, conn, channel, kind, &payload) {
            continue;
        }
        match (channel, kind) {
            // Calls run side by side so a slow one (kill, wait) never holds up typing.
            (0, wire::DATA) => {
                // A peer's reply to a call of ours, not a call.
                if let Ok(reply) = serde_json::from_slice::<Value>(&payload)
                    && reply.get("method").is_none()
                    && crate::remote::reply_in(core, conn, reply)
                {
                    continue;
                }
                let request = serde_json::from_slice::<Value>(&payload).unwrap_or_default();
                if request["method"] == "$/cancelRequest" {
                    let id = request["params"]["id"].to_string();
                    inflight.cancel(Some(&id));
                    continue;
                }
                // Another core: at once, so what it asks last is what counts.
                if request["method"] == "$/effects" {
                    core.effects_wanted(conn, &request["params"]);
                    continue;
                }
                let pending = crate::api::begin_read(conn, &request);
                let (core, conn) = (core.clone(), conn.clone());
                let call_peer = network.cloned();
                let lifecycle = matches!(request["method"].as_str(), Some("server.stop" | "server.restart"));
                let call = async move {
                    if lifecycle && call_peer.as_ref().is_some_and(|peer| !peer.trusted()) {
                        return;
                    }
                    let handled = handle(&core, Some(&conn), call_peer.as_ref(), None, &payload).await;
                    drop(pending);
                    finish_handled(
                        &core,
                        &conn,
                        handled,
                        call_peer.as_ref().is_some_and(crate::network::Peer::is_ended),
                    )
                    .await;
                };
                // Abort only affects begins already read on this connection. Its
                // local handler never waits for a piece or for the network.
                if request["method"] == "terminal.put_abort" {
                    call.await;
                    continue;
                }
                // Once an authorized stop/restart starts, finish it locally even if the network peer leaves.
                // A piece of a put too: cut off, it would leave its file.
                let piece = matches!(request["method"].as_str(), Some("terminal.put_begin" | "terminal.put_chunk"));
                // Nor may a write end between its steps.
                let write = request["method"] == "terminal.write";
                let peer_closed =
                    (!lifecycle && !piece && !write).then_some(network).flatten().map(crate::network::Peer::closed);
                inflight.spawn(request, |_| async move {
                    if let Some(peer_closed) = peer_closed {
                        tokio::select! { biased; () = peer_closed => {}, () = call => {} }
                    } else {
                        call.await;
                    }
                });
            }
            (0, _) => {}
            (ch, wire::DATA) if core.viewer_input(conn, ch, &payload, false) => {
                conn.with(|out| out.took(ch, payload.len()));
            }
            (ch, wire::AUTOMATIC_INPUT) => {
                core.viewer_input(conn, ch, &payload, true);
            }
            (ch, wire::CREDIT) if payload.len() == 4 => {
                let n = u32::from_le_bytes(payload[..4].try_into().unwrap()) as usize;
                conn.with(|out| out.credit(ch, n));
            }
            (ch, wire::RESIZE) if payload.len() == 4 => {
                core.viewer_resize(conn, ch, u16_at(&payload, 0), u16_at(&payload, 2))
            }
            (ch, wire::FOCUS) => core.viewer_focus(conn, ch, payload.first() == Some(&1)),
            (ch, wire::FACTS) => {
                if let Ok(facts) = serde_json::from_slice(&payload) {
                    core.viewer_facts(conn, ch, facts);
                }
            }
            (ch, wire::CLOSE) => {
                core.detach(conn, Some(ch));
                conn.with(|out| out.close(ch, b""));
            }
            _ => {}
        }
    }
    if *leaving.borrow() {
        std::mem::forget(inflight); // nobody cancelled them: they end with this core
    }
    Ok(())
}

/// The answer to a message that didn't fit in a frame, to its id if its start says it.
fn too_big(start: &[u8]) -> Value {
    let find = |key: &[u8]| start.windows(key.len()).position(|w| w == key);
    let id = find(b"\"id\"")
        .filter(|at| find(b"\"params\"").is_none_or(|params| *at < params))
        .and_then(|at| start[at + 4..].trim_ascii_start().strip_prefix(b":"))
        .and_then(|value| serde_json::Deserializer::from_slice(value).into_iter::<Value>().next()?.ok())
        .filter(|id| id.is_number() || id.is_string());
    let err = RpcError::invalid_params(format!("a framed message holds at most {} MiB", wire::MAX_PAYLOAD >> 20))
        .with_hint("send a big file in pieces: terminal.put_begin, terminal.put_chunk, terminal.put_finish");
    rpc::response(id.unwrap_or_default(), Err(err))
}

enum Pending {
    Abort(tokio::task::AbortHandle),
    // Program startup and input already being typed must finish.
    Cooperative(std::sync::Weak<Cancellation>),
}

/// Requests that observe explicit cancellation or the end of their connection.
#[derive(Default)]
pub(crate) struct Inflight(Vec<(String, Pending)>);

impl Inflight {
    pub(crate) fn spawn<F>(&mut self, request: Value, call: impl FnOnce(Value) -> F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let (id, pending) = if let Some(cancelled) = Cancellation::for_request(&request) {
            let id = request["id"].to_string();
            let pending = Pending::Cooperative(Arc::downgrade(&cancelled));
            tokio::spawn(CANCEL_ON_DISCONNECT.scope(cancelled, call(request)));
            (id, pending)
        } else if matches!(
            request["method"].as_str(),
            Some(
                "machine.exec"
                    | "terminal.put"
                    | "terminal.put_finish"
                    | "terminal.wait"
                    | "network.login.start"
                    | "network.login.wait"
            )
        ) {
            let id = request["id"].to_string();
            (id, Pending::Abort(tokio::spawn(call(request)).abort_handle()))
        } else {
            tokio::spawn(call(request));
            return;
        };
        self.0.retain(|(_, pending)| match pending {
            Pending::Abort(task) => !task.is_finished(),
            Pending::Cooperative(flag) => flag.strong_count() > 0,
        });
        self.0.push((id, pending));
    }

    pub(crate) fn cancel(&self, id: Option<&str>) {
        for (_, pending) in self.0.iter().filter(|(of, _)| id.is_none_or(|id| id == of)) {
            match pending {
                Pending::Abort(task) => task.abort(),
                Pending::Cooperative(flag) => {
                    if let Some(flag) = flag.upgrade() {
                        flag.cancel();
                    }
                }
            }
        }
    }
}

impl Drop for Inflight {
    fn drop(&mut self) {
        self.cancel(None);
    }
}

struct Handled {
    reply: Option<Value>,
    framed: bool,
    stop: bool,
}

impl Handled {
    /// Effects that must follow the reply on the wire.
    fn after(&self, core: &Core) {
        if self.stop {
            core.stop.notify_one();
        }
    }
}

async fn finish_handled(core: &Core, conn: &Conn, handled: Handled, peer_ended: bool) {
    if !peer_ended && let Some(reply) = &handled.reply {
        conn.with(|out| {
            out.control(wire::encode(0, wire::DATA, reply.to_string().as_bytes()));
            if let Some(channel) = reply["result"]["channel"].as_u64() {
                out.resume(channel as u32);
            }
        });
    }
    if handled.stop && !peer_ended {
        // Give the writer a moment to put the reply on the wire before we exit.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    handled.after(core);
}

async fn handle(
    core: &Arc<Core>,
    conn: Option<&Arc<Conn>>,
    peer: Option<&crate::network::Peer>,
    plain: Option<&std::sync::Mutex<Option<api::PlainSub>>>,
    message: &[u8],
) -> Handled {
    let reply = |reply| Handled { reply: Some(reply), framed: false, stop: false };
    let request: Value = match serde_json::from_slice(message) {
        Ok(v) => v,
        Err(e) => return reply(rpc::response(Value::Null, Err(RpcError::parse_error(e.to_string())))),
    };
    let Some(method) = request["method"].as_str() else {
        let err = RpcError::invalid_request("missing method");
        return reply(rpc::response(request["id"].clone(), Err(err)));
    };
    let call = api::Call { core, conn, peer, plain, can_wait: true };
    let mut params = crate::remote::from_peer(core, conn, request["params"].clone());
    if method == "terminal.run" {
        api::inherit_identity(core, &mut params);
    }
    let network = conn.is_some_and(|conn| conn.network);
    let admin_invite = matches!(method, "network.invite.create" | "network.invite.list" | "network.invite.cancel");
    let route = crate::remote::route(core, method, &params);
    let result = match route {
        _ if matches!(method, "stream.open" | "stream.check") => {
            Err(RpcError::new("denied", "streams require a fresh local hello", ""))
        }
        _ if method == "network.reload" => match plain {
            Some(_) => {
                crate::network::reload(core).map(|()| Value::Null).map_err(|e| RpcError::internal(e.to_string()))
            }
            None => Err(RpcError::new("denied", "network reload requires the local control socket", "")),
        },
        Ok(Some(_)) if network => Err(RpcError::new("denied", "a network line can only reach this core", "")),
        _ if network
            && !admin_invite
            && (method == "hello"
                || method.starts_with("network.")
                || (method.starts_with("machine.") && method != "machine.exec")) =>
        {
            Err(RpcError::new("denied", "this method is unavailable over a network line", ""))
        }
        _ if method == "$/orphaned" => crate::remote::orphaned(core, conn, &params).await,
        Ok(Some((crate::remote::To::Machine(machine), params))) if method == "terminal.attach" => match conn {
            Some(conn) => crate::remote::attach(core, conn, &machine, params).await,
            None => Err(RpcError::new(
                "needs_framed",
                "attach needs a framed connection",
                "send hello with framed: true first, or use `apc attach`",
            )),
        },
        Ok(Some((to, forwarded))) => {
            let result = crate::remote::forward_to(core, &to, method, forwarded).await;
            result.map_err(|err| match (method, err.kind.as_str(), params["terminal"].as_str()) {
                ("terminal.rm", "live", Some(address)) => err.with_hint(format!("kill it first: apc kill {address}")),
                _ => err,
            })
        }
        Ok(None) => api::dispatch(&call, method, params).await,
        Err(e) => Err(e),
    };
    let ok = result.is_ok();
    let framed = ok && method == "hello" && result.as_ref().is_ok_and(|r| r["framed"] == true);
    let stop = ok && (method == "server.stop" || method == "server.restart");
    // Requests without an id are notifications: no reply.
    let reply = request.get("id").map(|id| rpc::response(id.clone(), result));
    Handled { reply, framed, stop }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[tokio::test]
    async fn startup_skips_core_sockets_with_holder_names() -> io::Result<()> {
        let id = platform::random_hex();
        let root = std::env::temp_dir().join(format!("apc-holder-alias-{id}"));
        let stem = format!(r"\\.\pipe\apc-holder-alias-{id}");
        let paths = |suffix: &str| Paths {
            socket: format!("{stem}{suffix}.sock").into(),
            holder_socket: format!("{stem}{suffix}.holder.sock").into(),
            state: root.join(format!("core{suffix}")),
            config: root.join("config.toml"),
        };
        let mut servers = Vec::new();
        for suffix in [".holder", ".holder.01234567"] {
            let alias = paths(suffix);
            alias.create_dirs()?;
            let mut listener = AsyncListener::serve(alias.socket.clone())?;
            let core = Core::start(alias, api::CoreInfo { id: id.clone(), name: suffix.into() })?;
            servers.push(tokio::spawn(async move {
                let (read, write) = listener.accept().await?;
                connection(core, read, write).await
            }));
        }
        let own = paths("");
        own.create_dirs()?;
        let starter = tokio::task::spawn_blocking(move || Core::start(own, api::CoreInfo { id, name: "test".into() }));
        let started = tokio::time::timeout(std::time::Duration::from_secs(5), starter).await;
        for server in servers {
            server.abort(); // Release the client read before reporting a timeout.
            let _ = server.await;
        }
        drop(started.expect("a core endpoint must not hold up holder discovery").unwrap()?);
        let _ = std::fs::remove_dir_all(root);
        Ok(())
    }

    #[test]
    fn nothing_the_snapshot_after_a_gap_has_is_told_again() {
        let root = crate::test_tmp().join(format!("apc-caught-up-{}", platform::random_hex()));
        let paths = Paths {
            socket: root.join("core.sock"),
            holder_socket: root.join("holder.sock"),
            state: root.clone(),
            config: root.join("config.toml"),
        };
        paths.create_dirs().unwrap();
        let core = Core::start(paths, CoreInfo { id: "here".into(), name: "here".into() }).unwrap();
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let behind = Arc::new(std::sync::atomic::AtomicBool::new(true));
        tx.try_send("old".into()).unwrap();
        let mut sub = api::PlainSub { rx, behind, filter: Default::default() };
        std::thread::scope(|scope| {
            // Whoever has the lock can still send: until it is free, neither the queue nor the mark changes.
            let st = core.lock();
            let (core, taken) = (&core, sub.behind.clone());
            let missed = scope.spawn(|| (caught_up(core, &mut sub), sub.rx.try_recv().is_err()));
            std::thread::sleep(std::time::Duration::from_millis(50));
            assert!(taken.load(std::sync::atomic::Ordering::SeqCst) && tx.capacity() == 3);
            tx.try_send("late".into()).unwrap();
            drop(st);
            let (missed, empty) = missed.join().unwrap();
            assert!(missed.unwrap().contains("missed") && empty);
        });
        drop(core);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_too_big_message_is_answered_to_the_id_before_its_params() {
        for (start, id) in [
            (r#"{"id":42,"method":"terminal.put","params":{"#, 42.into()),
            (r#"{ "id" : "a", "params": {"#, "a".into()),
            (r#"{"params":{"id":42"#, Value::Null),
        ] {
            assert_eq!(too_big(start.as_bytes())["id"], id, "{start}");
        }
    }

    #[test]
    fn a_disk_under_another_machine_id_is_a_new_machine_without_the_old_ones_life() {
        let dir = std::env::temp_dir().join(format!("apc-identity-{}", platform::random_hex()));
        std::fs::create_dir_all(dir.join("screens")).unwrap();
        let id = |m: Option<&str>| load_identity(&dir, m.map(String::from)).unwrap().id;
        let first = id(Some("a"));
        assert_eq!(id(Some("a")), first, "the same machine keeps its id");
        assert_eq!(id(None), first, "none readable: kept");

        for f in ["terminals.json", "peers.json", "machines.json", "docs.json"] {
            std::fs::write(dir.join(f), "{}").unwrap();
        }
        let copy = id(Some("b"));
        assert_ne!(copy, first, "a copy is another machine");
        assert_eq!(id(Some("b")), copy);
        let left = |f: &str| dir.join(f).exists();
        assert!(!left("terminals.json") && !left("peers.json") && !left("screens"), "its life forgotten");
        assert!(left("machines.json") && left("docs.json"), "its settings kept");

        // A core.json from before machine ids adopts the current one, same id.
        std::fs::write(dir.join("core.json"), r#"{"id":"old","name":"x"}"#).unwrap();
        assert_eq!(id(Some("c")), "old");
        assert_eq!(id(Some("c")), "old");
        assert_ne!(id(Some("d")), "old", "and from then on a copy is told apart");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn committed_lifecycle_stop_still_signals_shutdown_after_peer_ends() {
        let dir = crate::test_tmp().join(format!("apc-lifecycle-{}", platform::random_hex()));
        let paths = Paths {
            socket: dir.join("core.sock"),
            holder_socket: dir.join("holder.sock"),
            state: dir.join("state"),
            config: dir.join("config.toml"),
        };
        paths.create_dirs().unwrap();
        let core = Core::start(paths, api::CoreInfo { id: "0".repeat(32), name: "test".into() }).unwrap();
        let conn = Arc::new(Conn::default());
        {
            let stopped = core.stop.notified();
            tokio::pin!(stopped);
            stopped.as_mut().enable();
            let handled = Handled {
                reply: Some(serde_json::json!({"id": 1, "result": {"stopped": true}})),
                framed: false,
                stop: true,
            };
            finish_handled(&core, &conn, handled, true).await;
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(200), stopped).await.is_ok(),
                "committed stop/restart must still signal core.stop when peer ended"
            );
        }
        assert!(conn.outbox().next_frame().is_none(), "reply must be suppressed when peer already ended");
        drop(core);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
