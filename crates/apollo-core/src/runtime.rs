//! The core's live side: its link to the holder, one parsed screen per live
//! terminal, adoption after a restart, and what happens when a program ends.

use crate::api::CoreInfo;
use crate::holder_proto::{self as proto, Exit, Goodbye};
use crate::paths::Paths;
use crate::paths::{read_state, write_secret};
use crate::platform::{self, Stream as UnixStream, signal};
use crate::relay::Relay;
use crate::terminals::{Recovery, Registry};
use crate::viewers::Viewer;
use ghostty_vt::Terminal as Screen;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::{Notify, oneshot};

mod holders;
mod persistence;
pub(crate) mod screens;
use persistence::RegistryWriter;

pub struct Core {
    pub info: CoreInfo,
    pub(crate) network: Mutex<Option<Arc<crate::network::Network>>>,
    pub(crate) network_enrollment: crate::network::Enrollment,
    pub(crate) network_login: crate::network::LoginFlow,
    pub login_session: Option<platform::LoginSession>,
    pub started: Instant,
    pub stop: Notify,
    /// Set by `server.restart`: on stop, hand over instead of ending programs.
    pub restart: std::sync::atomic::AtomicBool,
    /// True as a restart begins: framed clients here are read to the end and closed. Each has a receiver.
    pub(crate) leaving: tokio::sync::watch::Sender<bool>,
    /// That restart takes a new environment: what this core's start allowed ends with it.
    pub restart_fresh: std::sync::atomic::AtomicBool,
    pub paths: Paths,
    pub state: Mutex<State>,
    /// Woken on every lifecycle change; waiters re-check what they need.
    pub changed: Notify,
    /// Work for the runtime that the holder thread can't do itself.
    pub jobs: tokio::sync::mpsc::UnboundedSender<crate::notes::Job>,
    pub jobs_rx: Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<crate::notes::Job>>>,
    /// Sweeps of lost terminals in flight: stop and restart wait for them.
    pub(crate) sweeps: Arc<std::sync::atomic::AtomicUsize>,
    /// Holder startup and goodbye cannot cross, or a stop could leave a new holder behind.
    pub(crate) holder_start: Mutex<()>,
    /// How often no holder could be started for kept terminals, and when it is tried again.
    pub(crate) holder_failed: Mutex<(u32, u64)>,
    /// The registry changed in a way a crash may lose: `save_soon` writes it shortly.
    dirty: std::sync::atomic::AtomicBool,
    save_due: Notify,
    /// A screen was restored or cleared: remove what counts no more and save it, without waiting a minute.
    pub(crate) screens_due: Notify,
    pub(crate) image_due: Notify,
    pub(crate) progress_due: Notify,
    registry_writer: RegistryWriter,
    pub(crate) ssh_agents: platform::SshAgents,
}

#[derive(Default)]
pub struct State {
    pub reg: Registry,
    pub docs: crate::documents::Docs,
    pub documents: crate::documents::Documents,
    /// Documents that must never reach the disk or another machine: apart from
    /// `docs`, so nothing that saves those can take them along.
    pub ephemeral_docs: std::collections::BTreeMap<String, crate::api::DocGetResult>,
    pub screens: HashMap<u32, Screen>,
    pub relays: HashMap<u32, Relay>,
    /// One deadline per terminal; image streams replace it instead of spawning timers.
    pub image_deadlines: HashMap<u32, (u64, tokio::time::Instant)>,
    /// How many times each terminal's program sent its progress: now, and at the last look at what is in front.
    pub progress_sent: HashMap<u32, (u64, u64)>,
    /// Terminals whose last `progress` event is recent.
    pub progress_told: HashMap<u32, crate::progress::Told>,
    pub viewers: HashMap<u32, Vec<Viewer>>,
    pub events: crate::events::Events,
    pub effects_told: HashMap<String, crate::effects::Told>,
    pub gates: HashMap<u32, crate::input::Gate>,
    pub queues: HashMap<u32, Arc<tokio::sync::Mutex<()>>>,
    pub sends: HashMap<u32, Arc<tokio::sync::Mutex<()>>>,
    /// Who asked a holder what is in front, in the order it answers, also those that gave up.
    pub foreground: HashMap<u32, VecDeque<oneshot::Sender<proto::Foreground>>>,
    /// Terminals with a `Job::Look` under way.
    pub looks: HashSet<u32>,
    /// Waits matching output: they get every byte viewers get.
    pub output_watch: HashMap<u32, Vec<tokio::sync::mpsc::UnboundedSender<Vec<u8>>>>,
    /// The turn of each caller's last send to a terminal, until a bare wait reports it.
    pub last_send: HashMap<(String, u32), u64>,
    /// Waits in progress by (caller, terminal): a parent waiting needs no note.
    pub waiting: HashMap<(String, u32), usize>,
    /// Kills in progress by terminal: how many, and the record it had when `--rm` removed it meanwhile.
    pub kills: HashMap<u32, (usize, Option<crate::terminals::Terminal>)>,
    /// Kept terminals that ended with an error a moment ago, as they were before.
    pub just_ended: Vec<(Instant, crate::terminals::Terminal)>,
    /// Ends of which the system is being asked whether it shuts down.
    pub asking: HashMap<u32, Exit>,
    /// Commands of ended programs, of which it is being asked too, before they are forgotten.
    pub asking_resume: HashSet<u32>,
    /// When it last said that it shuts down.
    pub shutdown_told: Option<Instant>,
    /// Waited runs holding their `--rm` terminal through output collection.
    pub waited_removals: HashSet<u32>,
    /// A message was typed into this agent while it worked (so it sits in its
    /// queue) and no wait of its has returned since: who sent it.
    pub messages: HashMap<u32, crate::wait::From>,
    /// Parents with a note delivery running.
    pub note_tasks: HashSet<u32>,
    /// When each terminal last printed anything, and how many times.
    pub last_output: HashMap<u32, Instant>,
    pub output_seq: HashMap<u32, u64>,
    /// The `output_seq` a live kept terminal's screen was last saved at.
    pub live_screens: HashMap<u32, Option<u64>>,
    /// Terminals whose file from then counts no more and is still to be removed.
    pub stale_screens: HashSet<u32>,
    /// What the last core was still parking when this one started: ended now, and then not parked
    /// any more, unless a client parks it again.
    pub unparking: HashSet<u32>,
    /// During a `terminal.recover`: the screen in memory it replaced, if there was one. Back when it fails.
    pub set_aside: HashMap<u32, Option<Screen>>,
    /// Terminals a read is scrolling right now (viewers paused).
    pub stitching: HashSet<u32>,
    /// The last stitched read per terminal, good while it prints nothing:
    /// (output count after it, what it captured).
    pub stitched: HashMap<u32, (u64, crate::stitch::Capture)>,
    /// Every holder we talk to: one of our build takes new terminals, older ones drain.
    pub holders: Vec<Link>,
    pub pending: HashMap<u32, oneshot::Sender<Result<crate::terminals::Terminal, proto::SpawnFailed>>>,
    pub killing: HashSet<u32>,
    pub stopping: bool,
    pub machines: Tracked<Vec<crate::machines::Machine>>,
    /// Each machine's update that runs now, by its core id.
    pub updating: Tracked<HashMap<String, crate::remote::Update>>,
    /// What the network adds to the list of machines.
    pub(crate) members: Tracked<Option<crate::network::Members>>,
    /// The line to each machine, by its core id, and the task keeping it up.
    pub lines: Tracked<HashMap<String, crate::remote::LineState>>,
    pub line_tasks: HashMap<String, tokio::task::AbortHandle>,
    /// Viewers here on terminals there, by (connection, channel here).
    pub relayed: HashMap<(usize, u32), crate::remote::Relayed>,
    /// Cores that dialed in, by id (kept), and the line to each while connected.
    pub peers: std::collections::BTreeMap<String, crate::remote::Peer>,
    pub peer_lines: HashMap<String, (Arc<crate::wire::Conn>, Arc<crate::remote::Line>)>,
    /// Notes from other machines for parents here, until typed.
    pub afar_notes: HashMap<u32, Vec<crate::notes::AfarNote>>,
    /// Monotonic sequence number for queued `afar_notes`.
    pub next_note_seq: u64,
    /// Active network id, mirrored here so state-locked paths never acquire `core.network`.
    pub network_id: Option<[u8; 32]>,
    /// Provisional callback grants: (parent, machine) -> (runs pending, keep after failure).
    pub afar_runs: HashMap<(u32, String), (usize, bool)>,
    /// What a machine must hear once its line is back (a parent here finished).
    pub machine_outbox: HashMap<String, Vec<serde_json::Value>>,
    /// When each holder was last reconnected to after our reading of it failed.
    pub relinked: HashMap<String, Instant>,
    /// Failed relinks still own programs; explicit stop must tell them to exit.
    pub disconnected: HashMap<String, PathBuf>,
    /// Each connected machine's terminals as seen from here, kept current by
    /// its events: machine id -> address (`rohan/t7`) -> record.
    pub mirrors: HashMap<String, std::collections::BTreeMap<String, serde_json::Value>>,
    /// Approximate retained JSON bytes per machine mirror (capped per machine).
    pub mirror_bytes: HashMap<String, usize>,
    /// Puts arriving in pieces from other cores, by transfer handle.
    pub puts: HashMap<String, crate::put::Transfer>,
}

/// What the records of machines are made of. Whatever may have changed it leaves a mark,
/// and the lock tells subscribers when it is let go: no change can be forgotten.
#[derive(Default)]
pub struct Tracked<T> {
    value: T,
    touched: bool,
}

impl<T> std::ops::Deref for Tracked<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T> std::ops::DerefMut for Tracked<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.touched = true;
        &mut self.value
    }
}

pub struct Link {
    /// Frames for the holder, written by their own thread: the core never
    /// blocks on the socket while holding its lock (the holder writes to us
    /// under its own lock; both waiting would freeze the session).
    writer: Writer,
    pub pid: u32,
    pub instance: String,
    /// Same build as this core: new terminals go here.
    pub current: bool,
    bye: mpsc::Sender<()>,
    bye_rx: Option<mpsc::Receiver<()>>,
}

type Writer = Box<dyn Fn(Vec<u8>, Vec<Receipt>) + Send + Sync>;

/// A holder that has everything at once.
#[cfg(test)]
fn writes_to(sent: mpsc::Sender<Vec<u8>>) -> Writer {
    Box::new(move |frame, of| {
        let _ = sent.send(frame);
        of.iter().for_each(Receipt::confirm);
    })
}

/// What a viewer typed. It hears of it (CREDIT) once the holder has it.
pub(crate) struct Receipt {
    /// What its input is counted under.
    pub input: Option<String>,
    pub bytes: u64,
    pub conn: std::sync::Weak<crate::wire::Conn>,
    pub channel: u32,
}

impl Receipt {
    /// Of a viewer that isn't there any more, as an earlier core noted it.
    pub(crate) fn counted(input: String, bytes: u64) -> Receipt {
        Receipt { input: Some(input), bytes, conn: std::sync::Weak::new(), channel: 0 }
    }

    pub(crate) fn confirm(&self) {
        if let Some(conn) = self.conn.upgrade() {
            conn.with(|out| out.took(self.channel, self.bytes as usize));
        }
    }
}

impl State {
    /// Gives a program what viewers typed, and counts it. False: its holder is gone.
    pub(crate) fn pass_on(&mut self, id: u32, bytes: &[u8], of: Vec<Receipt>) -> bool {
        let counts: Vec<_> = of.iter().filter_map(|of| Some((of.input.clone()?, of.bytes))).collect();
        let Some(link) = self.link(id) else { return false };
        if !bytes.is_empty() || !of.is_empty() {
            link.typed(id, bytes, &counts, of);
        }
        if let Some(t) = self.reg.terminals.get_mut(&id) {
            counts.iter().for_each(|(input, n)| proto::count(&mut t.typed, input, *n));
        }
        true
    }

    /// An agent's input is in: what viewers typed meanwhile follows.
    pub(crate) fn release(&mut self, id: u32) -> Vec<u8> {
        let gate = self.gates.entry(id).or_default();
        let (held, of) = (gate.set_busy(false), std::mem::take(&mut gate.held_of));
        self.pass_on(id, &held, of);
        held
    }

    /// Whether a machine's record may differ from when this was last asked.
    pub(crate) fn machines_touched(&mut self) -> bool {
        let marks = [
            &mut self.machines.touched,
            &mut self.updating.touched,
            &mut self.members.touched,
            &mut self.lines.touched,
        ];
        marks.map(std::mem::take).contains(&true)
    }

    /// The holder that runs terminal `id`.
    pub fn link(&self, id: u32) -> Option<&Link> {
        let instance = self.reg.terminals.get(&id)?.holder.as_deref()?;
        self.holders.iter().find(|l| l.instance == instance)
    }

    /// The holder's next answer about terminal `id`: for the oldest request.
    pub(crate) fn foreground_is(&mut self, id: u32, front: proto::Foreground) {
        if let Some(asked) = self.foreground.get_mut(&id).and_then(VecDeque::pop_front) {
            let _ = asked.send(front);
        }
    }

    /// The holder new terminals go to.
    pub fn current(&self) -> Option<&Link> {
        self.holders.iter().find(|l| l.current)
    }
}

impl Link {
    /// A holder whose frames a test reads.
    #[cfg(test)]
    pub(crate) fn fake(instance: &str) -> (Link, mpsc::Receiver<Vec<u8>>) {
        let (sent, frames) = mpsc::channel();
        let (bye, _) = mpsc::channel();
        let instance = instance.into();
        (Link { writer: writes_to(sent), pid: 0, instance, current: true, bye, bye_rx: None }, frames)
    }

    pub fn send(&self, frame: &[u8]) {
        (self.writer)(frame.to_vec(), Vec::new());
    }

    pub fn input(&self, id: u32, bytes: &[u8]) {
        for bytes in bytes.chunks(1 << 20) {
            self.send(&proto::frame(proto::INPUT, id, bytes)); // far below what a frame holds
        }
    }

    /// Input of viewers: counted with its last piece, and then confirmed.
    fn typed(&self, id: u32, bytes: &[u8], counts: &[(String, u64)], of: Vec<Receipt>) {
        let (before, last) = bytes.split_at(bytes.len().saturating_sub(1) >> 20 << 20);
        self.input(id, before);
        let frame =
            if counts.is_empty() { proto::frame(proto::INPUT, id, last) } else { proto::typed(id, counts, last) };
        (self.writer)(frame, of);
    }
}

#[cfg(debug_assertions)]
thread_local! {
    static STATE_LOCK_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Returns `true` if the current thread currently holds `Core`'s state lock.
/// Used by debug assertions to enforce the global `network.view` -> `core.state` lock order.
pub(crate) fn holding_state_lock() -> bool {
    #[cfg(debug_assertions)]
    {
        STATE_LOCK_DEPTH.with(|depth| depth.get() > 0)
    }
    #[cfg(not(debug_assertions))]
    {
        false
    }
}

/// Guard for `Core.state`: tells of changed machines when let go, and tracks lock nesting in
/// debug builds to catch lock-order inversions.
pub struct StateGuard<'a>(MutexGuard<'a, State>, &'a Core);

impl std::ops::Deref for StateGuard<'_> {
    type Target = State;
    fn deref(&self) -> &State {
        &self.0
    }
}

impl std::ops::DerefMut for StateGuard<'_> {
    fn deref_mut(&mut self) -> &mut State {
        &mut self.0
    }
}

impl Drop for StateGuard<'_> {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.1.tell_machines(&mut self.0);
        }
        #[cfg(debug_assertions)]
        STATE_LOCK_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

const SAVE_SOON: Duration = Duration::from_secs(2);
/// How long before core programs may end when the system ends them all.
const ENDED_WITH_US: Duration = Duration::from_secs(5);
/// At most one reconnect per holder in this long: a failure that comes back is not retried.
const RELINK_GAP: Duration = Duration::from_secs(5);
/// How long a reconnect waits for the holder's welcome.
const RELINK_WAIT: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 5000 });

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn finish_reason(killed: bool, stopping: bool, host_shutdown: bool) -> &'static str {
    if killed {
        "killed"
    } else if stopping {
        "server_stop"
    } else if host_shutdown {
        "host_shutdown"
    } else {
        "exited"
    }
}

/// For whoever follows one terminal in the log.
fn log_end(t: &crate::terminals::Terminal, exit: Exit, reason: &str) {
    let lost = t.is_live() || crate::terminals::leaves_programs(reason);
    let how = match (exit.code, exit.signal, reason) {
        (Some(code), ..) => format!("exit code {code}"),
        (_, Some(signal), _) => format!("signal {signal}"),
        (.., "holder_lost") => "its holder is gone".into(),
        (.., "stopped_by_restart") => "its holder went while no core ran".into(),
        (.., "server_stop") => "core stopped".into(),
        (.., "host_shutdown") => "this machine shuts down".into(),
        (.., other) => other.into(),
    };
    crate::logs::debug!("{} {}: {how}", crate::logs::terminal(t), if lost { "is lost" } else { "ended" });
}

impl Core {
    pub fn start(paths: Paths, info: CoreInfo) -> io::Result<Arc<Core>> {
        let mut reg: Registry = read_state(&paths.state.join("terminals.json"))?;
        crate::resume::prepare_state(&paths.state, &mut reg);
        let (docs, documents) = crate::documents::load(&paths.state);
        if let Some(trouble) = documents.state.trouble() {
            crate::logs::error!("{trouble}");
        }
        std::fs::create_dir_all(paths.state.join("screens"))?;
        let mut machines: Vec<crate::machines::Machine> = read_state(&paths.state.join("machines.json"))?;
        machines.retain(|machine| !machine.is_network());
        let peers = read_state(&paths.state.join("peers.json"))?;
        let (jobs, jobs_rx) = tokio::sync::mpsc::unbounded_channel();
        let core = Arc::new(Core {
            info,
            network: Default::default(),
            network_enrollment: Default::default(),
            network_login: Default::default(),
            login_session: platform::login_session(),
            started: Instant::now(),
            stop: Notify::new(),
            restart: Default::default(),
            leaving: Default::default(),
            restart_fresh: Default::default(),
            registry_writer: RegistryWriter::new(paths.state.join("terminals.json"))?,
            ssh_agents: platform::SshAgents::new(paths.ssh_agent()),
            paths,
            state: Mutex::new(State {
                reg,
                docs,
                documents,
                machines: Tracked { value: machines, touched: false },
                peers,
                ..Default::default()
            }),
            changed: Notify::new(),
            jobs,
            jobs_rx: Mutex::new(Some(jobs_rx)),
            sweeps: Default::default(),
            holder_start: Default::default(),
            holder_failed: Mutex::default(),
            dirty: Default::default(),
            save_due: Notify::new(),
            screens_due: Notify::new(),
            image_due: Notify::new(),
            progress_due: Notify::new(),
        });
        core.attach_all()?;
        Ok(core)
    }

    /// Settings from config.toml, read fresh (a broken file means defaults here;
    /// `run` reports it).
    pub fn settings(&self) -> crate::config::Config {
        crate::config::load(&self.paths.config).unwrap_or_default()
    }

    /// Scrollback for this terminal, live or finished.
    pub fn history_bytes(&self, st: &State, id: u32) -> usize {
        self.settings().history_bytes(st.reg.terminals.get(&id).and_then(|t| t.history_mb))
    }

    /// Global lock order: `network.view` MUST always be acquired before `core.state`.
    pub fn lock(&self) -> StateGuard<'_> {
        let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        #[cfg(debug_assertions)]
        STATE_LOCK_DEPTH.with(|depth| depth.set(depth.get() + 1));
        StateGuard(guard, self)
    }

    /// What a program starts with, before what its run asks for.
    pub(crate) async fn program_env(&self) -> std::collections::BTreeMap<String, String> {
        let mut env = platform::program_env().await;
        self.ssh_agents.give(&mut env);
        env
    }

    pub(crate) fn snapshot_path(&self, id: u32) -> PathBuf {
        self.paths.state.join("screens").join(format!("{}.snap", crate::terminals::address(id)))
    }

    /// The images, which Ghostty's snapshot leaves out.
    fn saved_images_path(&self, id: u32) -> PathBuf {
        self.snapshot_path(id).with_extension("images")
    }

    /// Before a planned restart. A half-received upload is lost: Ghostty can't give it out.
    fn save_screen(&self, id: u32, st: &mut State) {
        let Some((screen, snapshot)) = st.screens.get(&id).and_then(|s| Some((s, s.snapshot()?))) else { return };
        let images = screen.saved_images();
        if !images.is_empty() {
            let _ = write_secret(&self.saved_images_path(id), &images);
        }
        let saved = write_secret(&self.snapshot_path(id), &snapshot).is_ok();
        if let Some(t) = st.reg.terminals.get_mut(&id) {
            t.screen_kept = saved;
        }
    }

    /// A live terminal's saved screen, read once: a later loss must not bring back an older one.
    pub(crate) fn take_saved_screen(&self, id: u32, history: usize) -> Option<Screen> {
        let [bytes, images] = [self.snapshot_path(id), self.saved_images_path(id)].map(|p| std::fs::read(p).ok());
        let _ = self.forget_saved_screen(id);
        let mut screen = Screen::restore(&bytes?, history)?;
        screen.restore_images(&images.unwrap_or_default());
        Some(screen)
    }

    /// Both are tried, whatever comes of the first.
    pub(crate) fn forget_saved_screen(&self, id: u32) -> io::Result<()> {
        let gone = |path| {
            std::fs::remove_file(path).or_else(|e| match e.kind() {
                io::ErrorKind::NotFound => Ok(()),
                _ => Err(e),
            })
        };
        [self.snapshot_path(id), self.saved_images_path(id)].map(gone).into_iter().collect()
    }

    pub fn save(&self, st: &State) {
        self.dirty.store(false, std::sync::atomic::Ordering::SeqCst);
        let bytes = serde_json::to_vec(&st.reg).expect("registry serializes");
        self.registry_writer.save(bytes);
    }

    /// Acknowledged mutations wait here without holding the state lock or blocking the executor.
    /// Attach, events.subscribe snapshots, forwarded run `afar`, and NotesAfar replies do not wait.
    /// A failed write is reported here and retried in the background.
    pub async fn flush_saved(&self) -> Result<(), crate::rpc::RpcError> {
        self.wait_for_save().await?.map_err(|e| {
            crate::rpc::RpcError::new(
                "unavailable",
                format!("cannot save terminals: {e}; the operation may already have completed"),
                "check the terminal and disk before retrying",
            )
        })
    }

    /// Return the action's observed result even when a registry write failed.
    pub async fn flush_observed(&self) -> Result<(), crate::rpc::RpcError> {
        self.wait_for_save().await.map(drop)
    }

    async fn wait_for_save(&self) -> Result<io::Result<()>, crate::rpc::RpcError> {
        tokio::time::timeout(Duration::from_secs(10), self.registry_writer.flush()).await.map_err(|_| {
            crate::rpc::RpcError::new(
                "unavailable",
                "registry persistence timed out; the operation may already have completed",
                "check the terminal and disk before retrying",
            )
        })
    }

    /// For frequent changes a crash may lose (the next start rebuilds them):
    /// saved within `SAVE_SOON`, once for a burst. Call with the lock held.
    pub fn save_soon(&self) {
        if !self.dirty.swap(true, std::sync::atomic::Ordering::SeqCst) {
            self.save_due.notify_one();
        }
    }

    pub async fn save_when_due(self: Arc<Self>) {
        loop {
            self.save_due.notified().await;
            tokio::time::sleep(SAVE_SOON).await;
            let st = self.lock();
            if self.dirty.load(std::sync::atomic::Ordering::SeqCst) {
                self.save(&st);
            }
        }
    }

    /// Snapshot the active Network handle without retaining the mutex across calls.
    pub(crate) fn network(&self) -> Option<Arc<crate::network::Network>> {
        self.network.lock().unwrap().clone()
    }

    /// A program ended: record it, keep its final screen on disk, let the holder forget it.
    pub fn finish(self: &Arc<Self>, st: &mut State, id: u32, exit: Exit) {
        // Only a kept one that didn't end well can be lost to a shutdown: the others needn't wait for the answer.
        let asks = |t: &&crate::terminals::Terminal| t.is_live() && t.keep && exit.code != Some(0);
        let known = !platform::HOST_SHUTDOWN_IS_ASKED || st.killing.contains(&id) || st.stopping;
        let Some(t) = st.reg.terminals.get(&id).filter(asks).filter(|_| !known) else {
            return self.finish_as(st, id, exit, platform::host_shutdown_in_progress());
        };
        // That program in that holder, whatever becomes of the terminal meanwhile.
        let ended = |t: &crate::terminals::Terminal| (t.scope.clone(), t.holder.clone(), t.pid);
        let (core, was) = (self.clone(), ended(t));
        st.asking.insert(id, exit);
        std::thread::spawn(move || {
            let shutdown = platform::ask_host_shutdown();
            let mut st = core.lock();
            // A core that was told to end meanwhile leaves it to the next one: the holder, if it is still
            // there, says it again.
            let ending = core.restart.load(std::sync::atomic::Ordering::SeqCst);
            if ending {
                return;
            }
            st.asking.remove(&id);
            if st.reg.terminals.get(&id).is_some_and(|t| ended(t) == was) {
                core.finish_as(&mut st, id, exit, shutdown);
            }
        });
    }

    fn finish_as(&self, st: &mut State, id: u32, exit: Exit, host_shutdown: bool) {
        let reason = finish_reason(st.killing.contains(&id), st.stopping, host_shutdown);
        if let Some(link) = st.link(id) {
            link.send(&proto::frame(proto::RELEASE, id, &[]));
        }
        self.record_finish(st, id, exit, reason);
        self.save(st);
        self.changed.notify_waiters();
    }

    /// The system ends everybody, in any order. A shell that catches the hangup, as zsh does, exits
    /// with an error before core is told: it is lost like the others, not finished.
    pub(crate) fn lose_just_ended(&self) {
        let mut st = self.lock();
        for (id, exit) in std::mem::take(&mut st.asking) {
            self.finish_as(&mut st, id, exit, true);
        }
        for (at, mut was) in std::mem::take(&mut st.just_ended) {
            let id = was.id();
            let Some(now) = st.reg.terminals.get(&id).filter(|t| !t.is_live()) else { continue };
            let taken = was.name.as_deref().is_some_and(|name| st.reg.live_named(name).is_some());
            if at.elapsed() >= ENDED_WITH_US || taken {
                continue;
            }
            let code = now.exit_code;
            was.screen_kept = now.screen_kept;
            st.reg.terminals.insert(id, was);
            st.reg.finish(id, code, None, "host_shutdown", now_ms());
        }
        self.save(&st);
    }

    pub(crate) fn record_finish(&self, st: &mut State, id: u32, exit: Exit, reason: &str) {
        if !st.reg.terminals.get(&id).is_some_and(|t| t.is_live()) {
            return;
        }
        if self.unclaim(st, id, true) {
            return; // no program ended
        }
        let parking = std::mem::take(&mut st.reg.terminals.get_mut(&id).expect("live").parking);
        let t = &st.reg.terminals[&id];
        let abandoned = parking && (t.leaves_programs() || crate::terminals::leaves_programs(reason));
        let reason = if st.killing.remove(&id) {
            "killed"
        } else if parking {
            "parked"
        } else if reason == "exited" && st.reg.terminals[&id].keep && exit.code.is_none() && exit.signal.is_some() {
            "signaled"
        } else {
            reason
        };
        if let Some(t) = st.reg.terminals.get_mut(&id) {
            if let Some(resume) = &mut t.resume {
                crate::resume::remove_launch(&self.paths.state, resume.launch.take().as_deref());
            }
            t.first_task_turn = None;
            t.ending = true; // it is called as it was when it ran
            let change = crate::status::reset(t);
            self.status_changed(st, id, change);
        }
        if reason == "exited" && exit.code != Some(0) && st.reg.terminals[&id].keep {
            st.just_ended.retain(|(at, _)| at.elapsed() < ENDED_WITH_US);
            let was = st.reg.terminals[&id].clone();
            st.just_ended.push((Instant::now(), was));
        }
        st.reg.finish(id, exit.code, exit.signal, reason, now_ms());
        let t = st.reg.terminals.get_mut(&id).expect("just finished");
        (t.abandoned, t.ending) = (abandoned, false);
        if st.unparking.remove(&id)
            && let Some(t) = st.reg.terminals.get_mut(&id).filter(|t| t.recovery == Recovery::Auto)
        {
            t.waiting = false;
        }
        st.progress_sent.remove(&id);
        st.progress_told.remove(&id); // nothing of it is due any more
        st.foreground.remove(&id); // the holder forgets it, and what it was asked
        let finished_ms = st.reg.terminals.get(&id).and_then(|t| t.finished_ms);
        let end = serde_json::json!({"reason": reason, "exit_code": exit.code, "signal": exit.signal, "finished_ms": finished_ms});
        let pending = st.reg.terminals[&id].is_live();
        let mut told = end.clone();
        told["waiting"] = st.reg.terminals[&id].waiting.into();
        self.emit(st, if pending { "lost" } else { "finished" }, id, told);
        log_end(&st.reg.terminals[&id], exit, reason);
        if pending {
            let t = st.reg.terminals.get_mut(&id).expect("lost");
            t.news += 1;
            t.told_parent = false;
        } else {
            self.news(st, id);
            let _ = self.jobs.send(crate::notes::Job::Orphaned(id));
            crate::remote::orphaned_afar(self, st, id); // before `--rm` forgets where it reached
        }
        if let (Some(relay), Some(screen)) = (st.relays.get_mut(&id), st.screens.get_mut(&id)) {
            relay.flush(screen);
        }
        self.queue_last_paints(st, id);
        for v in st.viewers.remove(&id).unwrap_or_default() {
            v.conn.with(|out| out.finish(v.channel, end.to_string().as_bytes()));
        }
        st.relays.remove(&id);
        if let Some(gate) = st.gates.get_mut(&id) {
            gate.forget_held();
        }
        if let Some(snapshot) = st.screens.remove(&id).and_then(|s| s.snapshot()) {
            let saved = write_secret(&self.snapshot_path(id), &snapshot);
            st.reg.terminals.get_mut(&id).expect("just finished").screen_kept = saved.is_ok();
            if let Err(e) = saved {
                crate::logs::error!("cannot save the last screen of {}: {e}", crate::logs::terminals(&st.reg, &[id]));
            }
        }
        if !pending {
            self.forget_live_screen(st, id);
            self.screens_due.notify_one();
        }
        self.remove_unawaited(st, id);
        self.prune(st);
    }

    /// A finished `--rm` terminal goes, unless a run or its parent still waits for the result.
    pub(crate) fn remove_unawaited(&self, st: &mut State, id: u32) {
        let rm = st.reg.terminals.get(&id).is_some_and(|t| {
            let awaited = |parent: &String| st.waiting.contains_key(&(crate::remote::stable_address(st, parent), id));
            !t.is_live() && t.rm && !st.waited_removals.contains(&id) && !t.parent.as_ref().is_some_and(awaited)
        });
        if rm {
            self.remove(st, id);
        }
    }

    /// Forgets finished terminals past their retention. Runs when one finishes,
    /// at startup and on every list, so a quiet core keeps nothing too long.
    pub fn prune(&self, st: &mut State) {
        for gone in st.reg.expired(now_ms()) {
            if !st.waited_removals.contains(&gone) {
                self.remove(st, gone);
            }
        }
    }

    /// Looks at the screen of a live or finished terminal, which is its last one (true) unless what
    /// is left was saved while its program ran, or may be made of that.
    pub fn with_screen<T>(&self, st: &State, id: u32, look: impl FnOnce(&Screen, bool) -> T) -> Option<T> {
        match st.screens.get(&id) {
            Some(screen) => Some(look(screen, !st.reg.terminals.get(&id)?.is_lost())),
            None => {
                let t = st.reg.terminals.get(&id)?;
                let last = self.last_saved(id, screens::mark(t), self.history_bytes(st, id));
                last.map(|(screen, live)| look(&screen, !live))
            }
        }
    }

    pub fn remove(&self, st: &mut State, id: u32) {
        // Gone before it is announced: a fresh snapshot for a subscriber that
        // fell behind must not bring it back.
        let Some(was) = st.reg.terminals.remove(&id) else { return };
        if let Some((_, last)) = st.kills.get_mut(&id) {
            *last = Some(was.clone());
        }
        self.emit_from(st, "removed", id, serde_json::json!({}), Some(&was));
        let _ = self.forget_saved_screen(id);
        st.foreground.remove(&id);
        crate::api::forget_puts(st, |t| matches!(t.to, crate::put::Target::Here(terminal) if terminal == id));
        let _ = std::fs::remove_dir_all(crate::put::dir(&self.paths.state, id));
        self.save(st);
    }

    pub fn signal(&self, st: &State, id: u32, signal: i32) {
        if let Some(link) = st.link(id) {
            link.send(&proto::json_frame(proto::SIGNAL, id, &proto::Signal { signal }));
        }
    }

    /// Waits until `done` holds or the timeout passes; returns whether it held.
    pub async fn wait_for(&self, timeout: Duration, done: impl Fn(&State) -> bool) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if done(&self.lock()) {
                return true;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return done(&self.lock());
            }
        }
    }

    /// Hang up, then escalate. Returns once the program ended or KILL timed out.
    pub async fn kill(&self, ids: &[u32]) {
        // By scope: a terminal whose program ended may have a new one before the last of these ends.
        let programs: Vec<(u32, Option<String>)> = {
            let mut st = self.lock();
            for &id in ids {
                if st.killing.contains(&id)
                    && let Some(resume) = st.reg.terminals.get_mut(&id).and_then(|t| t.resume.take())
                {
                    crate::resume::remove_launch(&self.paths.state, resume.launch.as_deref());
                }
                if st
                    .reg
                    .terminals
                    .get(&id)
                    .is_some_and(|t| t.is_live() && (t.holder.is_none() || (t.reason.is_some() && t.pid.is_none())))
                {
                    let reason = if st.killing.contains(&id) { "killed" } else { "server_stop" };
                    if let Some(link) = st.link(id) {
                        link.send(&proto::json_frame(proto::SIGNAL, id, &proto::Signal { signal: signal::KILL }));
                        link.send(&proto::frame(proto::RELEASE, id, &[]));
                    }
                    self.record_finish(&mut st, id, Exit { code: None, signal: None }, reason);
                }
            }
            self.save(&st);
            ids.iter().filter_map(|id| Some((*id, st.reg.terminals.get(id)?.scope.clone()))).collect()
        };
        let runs = |st: &State, (id, scope): &(u32, Option<String>)| {
            st.reg.terminals.get(id).is_some_and(|t| t.is_live() && t.holder.is_some() && t.scope == *scope)
        };
        for (signal, wait) in [(signal::HUP, 500), (signal::TERM, 500), (signal::KILL, 2000)] {
            {
                let st = self.lock();
                for program in programs.iter().filter(|program| runs(&st, program)) {
                    self.signal(&st, program.0, signal);
                }
            }
            if self.wait_for(Duration::from_millis(wait), |st| !programs.iter().any(|p| runs(st, p))).await {
                return;
            }
        }
    }

    /// Ends every link on purpose and waits until each holder confirms.
    fn goodbye(&self, mode: Goodbye) {
        let _starting = self.holder_start.lock().unwrap_or_else(|p| p.into_inner());
        let byes: Vec<mpsc::Receiver<()>> = {
            let mut st = self.lock();
            st.holders
                .iter_mut()
                .filter_map(|link| {
                    link.send(&proto::json_frame(proto::GOODBYE, 0, &mode));
                    link.bye_rx.take()
                })
                .collect()
        };
        if mode == Goodbye::Shutdown {
            let sockets: Vec<_> = self.lock().disconnected.drain().map(|(_, path)| path).collect();
            for path in sockets {
                if let Ok(mut stream) = platform::connect(&path) {
                    let Ok(watch) = stream.try_clone() else { continue };
                    let (done, waiting) = mpsc::channel::<()>();
                    std::thread::spawn(move || {
                        if waiting.recv_timeout(Duration::from_secs(6)) == Err(mpsc::RecvTimeoutError::Timeout) {
                            let _ = watch.shutdown(std::net::Shutdown::Both);
                        }
                    });
                    // The welcome may be unreadable (the reason relink failed).
                    // Shutdown needs no inventory: the holder ends its own programs.
                    let hello = proto::json_frame(proto::HELLO, 0, &proto::Hello { version: proto::VERSION });
                    if io::Write::write_all(&mut stream, &hello).is_ok()
                        && io::Write::write_all(&mut stream, &proto::json_frame(proto::GOODBYE, 0, &mode)).is_ok()
                    {
                        let _ = io::copy(&mut stream, &mut io::sink());
                    }
                    drop(done);
                }
            }
        }
        for rx in byes {
            // A holder told to shut down ends any unacknowledged programs first.
            let _ = rx.recv_timeout(Duration::from_secs(6));
        }
    }

    /// Crash-only cleanup after losing a holder, never a normal terminal end.
    /// Stop and restart wait for it. Tokens avoid signaling reused session IDs.
    pub(crate) fn sweep_in_background(&self, scopes: Vec<String>) {
        if scopes.is_empty() {
            return;
        }
        self.sweeps.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let sweeps = self.sweeps.clone();
        std::thread::spawn(move || {
            crate::sweep::sweep(&scopes);
            sweeps.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        });
    }

    fn wait_for_sweeps(&self) {
        let deadline = Instant::now() + Duration::from_secs(6);
        while self.sweeps.load(std::sync::atomic::Ordering::SeqCst) > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// Planned restart: the holder keeps programs; we save every screen exactly.
    pub async fn handover(&self) -> io::Result<()> {
        self.wait_for_sweeps();
        self.goodbye(Goodbye::Handover);
        self.wait_for_sweeps(); // a holder that died during goodbye left one
        {
            let mut st = self.lock();
            st.holders.clear();
            // Goodbye has consumed all output before the holder's cutoff. Carry
            // replies taken out of the screen, including those from that last output.
            st.reg.replies = st
                .relays
                .iter_mut()
                .filter_map(|(id, relay)| {
                    let replies = relay.end_wait();
                    (!replies.is_empty()).then_some((*id, replies))
                })
                .collect();
            st.reg.drafts = st
                .gates
                .iter()
                .filter(|(id, _)| st.reg.terminals.get(*id).is_some_and(|t| t.is_live()))
                .filter_map(|(id, gate)| Some((*id, gate.snapshot()?)))
                .collect();
            let State { screens, relays, .. } = &mut *st;
            for (id, screen) in screens.iter_mut() {
                if let Some(relay) = relays.get_mut(id) {
                    relay.flush(screen);
                }
            }
            for id in st.screens.keys().copied().collect::<Vec<_>>() {
                self.save_screen(id, &mut st);
            }
            self.save(&st);
        }
        self.registry_writer.flush().await
    }

    /// Server stop: end every program, then let the holder exit.
    pub async fn shutdown(&self) -> Result<(), crate::rpc::RpcError> {
        crate::logs::info!("stopping: a client asked for it, every program ends");
        let live: Vec<u32> = {
            let mut st = self.lock();
            st.stopping = true;
            // One that waits has no program, and why it lost it stays.
            st.reg.terminals.values().filter(|t| t.is_live() && !t.waiting).map(|t| t.id()).collect()
        };
        self.changed.notify_waiters(); // execs end
        self.kill(&live).await;
        crate::exec::wait_all().await;
        self.wait_for_sweeps();
        self.goodbye(Goodbye::Shutdown);
        self.wait_for_sweeps(); // a holder that died during goodbye left one
        {
            let mut st = self.lock();
            for id in live {
                if !st.reg.terminals.get(&id).is_some_and(|t| t.waiting) {
                    self.record_finish(&mut st, id, Exit { code: None, signal: None }, "server_stop");
                }
            }
            // Only a waiting one still has its screen here: a start that failed left it.
            for id in st.screens.keys().copied().collect::<Vec<_>>() {
                self.save_screen(id, &mut st);
            }
            self.save(&st);
        }
        self.flush_saved().await
    }
}

#[cfg(test)]
pub(crate) mod tests;
