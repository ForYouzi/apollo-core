//! The holder: owns every PTY, is every program's parent, always reads output.
//! Spawn, pump, resize, signal, reap. No parsing, no policy. It keeps a ~1 MB
//! tail per terminal so a core that crashed can rebuild screens, and restarts
//! a crashed core itself.

mod output;

use self::output::{Abort, OutputQueue, TURN};
use crate::holder_proto::{self as proto, Exit, Goodbye, HeldTerminal};
use crate::logs::{Level, debug, error, failing, info};
use crate::paths::Paths;
use crate::platform::{self, Process, Pty, Stream};
use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long a core that lives has to end what it sends, once another one is there.
const LAST_WORDS: Duration = Duration::from_millis(500);
const TAIL_BYTES: usize = 1 << 20;
const EXIT_DRAIN: Duration = Duration::from_millis(200);
const BYE_DEADLINE: Duration = Duration::from_secs(5);

/// Adds to the last output, never holding more memory than `TAIL_BYTES`: a queue that grows by itself
/// would take twice that for every terminal. Answers how many of the oldest bytes went.
fn keep(tail: &mut VecDeque<u8>, bytes: &[u8]) -> usize {
    let excess = (tail.len() + bytes.len()).saturating_sub(TAIL_BYTES);
    tail.drain(..excess);
    let need = tail.len() + bytes.len();
    if need > tail.capacity() {
        tail.reserve_exact((tail.capacity() * 2).clamp(need, TAIL_BYTES) - tail.len());
    }
    tail.extend(bytes);
    excess
}

struct Term {
    serial: u64,
    pid: u32,
    pty: Arc<Pty>,
    /// Input goes through its own thread: a program that stops reading blocks only itself.
    input: std::sync::mpsc::Sender<Vec<u8>>,
    cols: u16,
    rows: u16,
    tail: VecDeque<u8>,
    raw_offset: u64,
    saved_offset: u64,
    exit: Option<Exit>,
    reader_done: bool,
    /// Since when its output could drain; None while its reader waits for a
    /// core that fell behind. An exit waits for its output from then on.
    drains_since: Option<Instant>,
    /// How much the program got from each viewer that counts.
    typed: proto::Counts,
}

/// The connected core. Frames go out through its own writer thread: a core
/// that stops reading must never block anyone holding the state lock.
struct Core {
    generation: u64,
    output: Arc<OutputQueue>,
    stream: Stream,
}

impl Core {
    /// Closing clones alone does not interrupt a blocked socket or pipe write.
    fn abort(&self, defer_finishing: bool) -> Abort {
        let result = self.output.abort(defer_finishing);
        if result == Abort::Aborted {
            let _ = self.stream.shutdown(std::net::Shutdown::Both);
        }
        result
    }
}

struct State {
    terms: HashMap<u32, Term>,
    core: Option<Core>,
    /// The connection whose input is still read: that of a core that is gone too, up to its end.
    reading: Option<(u64, Stream)>,
    handover: Option<Core>,
    stopping: bool,
    generation: u64,
    next_term: u64,
    previous: &'static str,
    core_left: Instant,
    restarts: Vec<Instant>,
}

struct Holder {
    login_session: Option<platform::LoginSession>,
    state: Mutex<State>,
    changed: Condvar,
    instance: String,
    grace: Duration,
    paths: Paths,
    socket: std::path::PathBuf,
    /// A newer build took over: exit once the last terminal is gone.
    draining: std::sync::atomic::AtomicBool,
}

/// Zero is how a terminal says it doesn't know.
fn pixels(x: Option<u16>, y: Option<u16>) -> (u16, u16) {
    (x.unwrap_or(0), y.unwrap_or(0))
}

/// Runs a holder on `socket` (each holder has its own; the core picks the path).
pub fn run(socket: std::path::PathBuf) -> io::Result<()> {
    let paths = Paths::from_env().map_err(|e| io::Error::other(e.message))?;
    crate::logs::start("holder", &paths);
    let login_session = platform::login_session();
    platform::prepare_holder();
    platform::raise_nofile_limit();
    paths.create_dirs()?;
    crate::logs::Log::new(&paths.state, crate::logs::HOLDER).follow();
    // A taken path means another holder lives there; a stale file is removed by the core.
    let listener = platform::listen(&socket)?;
    crate::logs::follow_setting();
    crate::logs::started(&paths);
    let grace = std::env::var("APC_HOLDER_GRACE_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map_or(Duration::from_secs(3), Duration::from_millis);
    let holder = Arc::new(Holder {
        login_session,
        state: Mutex::new(State {
            terms: HashMap::new(),
            core: None,
            reading: None,
            handover: None,
            stopping: false,
            generation: 0,
            next_term: 0,
            previous: "none",
            core_left: Instant::now(),
            restarts: Vec::new(),
        }),
        changed: Condvar::new(),
        instance: crate::platform::random_hex(),
        grace,
        paths,
        socket,
        draining: Default::default(),
    });
    let supervisor = holder.clone();
    std::thread::spawn(move || supervisor.supervise());
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(stream) => stream,
            Err(err) => {
                failing("accept", Level::Error, format_args!("core can't connect: {err}"));
                std::thread::sleep(Duration::from_millis(25));
                continue;
            }
        };
        crate::logs::ended("accept");
        let holder = holder.clone();
        std::thread::spawn(move || {
            if let Err(e) = holder.serve(stream) {
                debug!("the connection of a core broke: {e}");
            }
        });
    }
    Ok(())
}

impl Holder {
    fn exit(&self, why: &str) -> ! {
        info!("ended: {why}");
        platform::remove_endpoint(&self.socket);
        std::process::exit(0);
    }

    fn exit_if_drained(&self, st: &State) {
        if self.draining.load(std::sync::atomic::Ordering::SeqCst) && st.terms.is_empty() {
            self.exit("another holder takes new terminals, and the last one here is gone");
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn respond(&self, st: &mut State, id: u32, frame: Vec<u8>) {
        if st.core.as_ref().is_some_and(|core| !core.output.respond(id, frame)) {
            self.core_gone(st);
            if let Some((_, stream)) = &st.reading {
                let _ = stream.shutdown(std::net::Shutdown::Write); // it lives, and has to notice
            }
        }
    }

    /// Its connection stays: what people typed can still be in it.
    fn core_gone(&self, st: &mut State) {
        if let Some(core) = st.core.take() {
            core.output.abort(false);
            st.previous = "crash";
            st.core_left = Instant::now();
        }
    }

    /// Waits until everything that the core before typed is with the programs. A dead one's connection
    /// has an end; one that lives gets a moment.
    fn read_to_the_end<'a>(&'a self, st: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        if let Some((_, stream)) = st.reading.as_ref().filter(|(_, stream)| stream.supports_half_close()) {
            let _ = stream.shutdown(std::net::Shutdown::Write);
        }
        let waiting = self.changed.wait_timeout_while(st, LAST_WORDS, |st| st.reading.is_some());
        let mut st = waiting.unwrap_or_else(|p| p.into_inner()).0;
        if let Some((_, stream)) = st.reading.take() {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        st
    }

    fn finish_handover<'a>(&'a self, mut st: MutexGuard<'a, State>, deadline_expired: bool) -> MutexGuard<'a, State> {
        let Some(core) = &st.handover else { return st };
        let generation = core.generation;
        // At expiry, mark the handover aborted before shutting down the
        // transport. Disconnecting a Windows pipe can discard an unread BYE.
        let delivered = match core.abort(!deadline_expired) {
            Abort::Finished => true,
            Abort::Aborted => false,
            Abort::Deferred => {
                let output = core.output.clone();
                drop(st);
                let delivered = output.wait_for_bye_result();
                st = self.lock();
                if st.handover.as_ref().is_none_or(|core| core.generation != generation) {
                    return st;
                }
                delivered
            }
        };
        st.previous = if delivered { "handover" } else { "crash" };
        st.handover = None;
        st.core_left = Instant::now();
        st
    }

    fn write_to_core(&self, generation: u64, mut stream: Stream, output: Arc<OutputQueue>) {
        while let Some(write) = output.next() {
            if stream.write_all(write.frame()).is_err() {
                output.abort(false);
                let mut st = self.lock();
                if st.core.as_ref().is_some_and(|c| c.generation == generation) {
                    self.core_gone(&mut st);
                }
                break;
            }
            output.complete(write);
        }
    }

    fn serve(self: &Arc<Self>, mut stream: Stream) -> io::Result<()> {
        match proto::read(&mut stream)? {
            Some((proto::HELLO, _, payload)) => {
                // Checked before the core it has is let go.
                let version = proto::parse::<proto::Hello>(&payload)?.version;
                if version != proto::VERSION {
                    debug!("refused a core of protocol {version}, this holder has {}", proto::VERSION);
                    return Ok(());
                }
            }
            _ => return Ok(()),
        }
        let (writer, kept, reading) = (stream.try_clone()?, stream.try_clone()?, stream.try_clone()?);
        let (generation, output) = {
            let mut st = self.lock();
            if st.stopping {
                return Ok(());
            }
            self.core_gone(&mut st);
            let previous_generation = st.generation;
            st = self.finish_handover(st, false);
            st = self.read_to_the_end(st);
            if st.stopping || st.generation != previous_generation {
                return Ok(());
            }
            st.generation += 1;
            let mut ids: Vec<u32> = st.terms.keys().copied().collect();
            ids.sort();
            let welcome = proto::Welcome {
                version: proto::VERSION,
                instance: self.instance.clone(),
                pid: std::process::id(),
                build: crate::client::build_id(),
                login_session: self.login_session,
                draining: self.draining.load(std::sync::atomic::Ordering::SeqCst),
                previous: st.previous.into(),
                terminals: ids
                    .iter()
                    .map(|id| {
                        let t = &st.terms[id];
                        HeldTerminal {
                            id: *id,
                            pid: t.pid,
                            cols: t.cols,
                            rows: t.rows,
                            exit: t.exit,
                            raw_offset: t.raw_offset,
                            saved_offset: t.saved_offset,
                            typed: t.typed.clone(),
                        }
                    })
                    .collect(),
            };
            let mut out = proto::json_frame(proto::WELCOME, 0, &welcome);
            for id in &ids {
                let t = &st.terms[id];
                let (a, b) = t.tail.as_slices();
                out.extend(proto::frame(proto::TAIL, *id, &[a, b].concat()));
            }
            let output = Arc::new(OutputQueue::new(out));
            let generation = st.generation;
            st.core = Some(Core { generation, output: output.clone(), stream: kept });
            st.reading = Some((generation, reading));
            (generation, output)
        };
        debug!("core connected");
        crate::logs::core_starts();
        if crate::logs::ended("no core") {
            info!("a core is connected again");
        }
        let holder = self.clone();
        std::thread::spawn(move || holder.write_to_core(generation, writer, output));

        let result = self.commands(&mut stream, generation);
        let mut st = self.lock();
        if st.reading.take_if(|(reading, _)| *reading == generation).is_some() {
            self.changed.notify_all();
        }
        if st.core.as_ref().is_some_and(|c| c.generation == generation) {
            self.core_gone(&mut st);
        }
        result
    }

    fn commands(self: &Arc<Self>, stream: &mut Stream, generation: u64) -> io::Result<()> {
        while let Some((kind, id, payload)) = proto::read(stream)? {
            let mut st = self.lock();
            if st.core.as_ref().is_none_or(|core| core.generation != generation) {
                if st.reading.as_ref().is_none_or(|(reading, _)| *reading != generation) {
                    return Ok(());
                }
                match kind {
                    proto::INPUT | proto::TYPED => {}
                    proto::GOODBYE => return Ok(()),
                    _ => continue, // the next core decides
                }
            }
            match kind {
                proto::SPAWN => self.spawn(&mut st, id, proto::parse(&payload)?),
                proto::INPUT => {
                    if let Some(t) = st.terms.get(&id) {
                        let _ = t.input.send(payload);
                    }
                }
                proto::TYPED => {
                    let (counts, bytes) = proto::read_typed(&payload)?;
                    if let Some(t) = st.terms.get_mut(&id) {
                        let _ = t.input.send(bytes.to_vec());
                        counts.iter().for_each(|(input, n)| proto::count(&mut t.typed, input, *n));
                    }
                }
                proto::RESIZE => {
                    let size: proto::Size = proto::parse(&payload)?;
                    if let Some(t) = st.terms.get_mut(&id) {
                        t.cols = size.cols;
                        t.rows = size.rows;
                        let pty = t.pty.clone();
                        drop(st);
                        pty.resize(size.cols, size.rows, pixels(size.xpixel, size.ypixel));
                    }
                }
                proto::SIGNAL => {
                    let sig: proto::Signal = proto::parse(&payload)?;
                    if let Some(t) = st.terms.get(&id).filter(|t| t.exit.is_none()) {
                        // A Windows interrupt can block on the PTY input pipe.
                        let (pty, pid) = (t.pty.clone(), t.pid);
                        drop(st);
                        pty.signal(pid, sig.signal);
                    }
                }
                proto::FOREGROUND => {
                    let t = st.terms.get(&id).filter(|t| t.exit.is_none());
                    let front = t.map_or(proto::Foreground::UNKNOWN, |t| proto::Foreground {
                        pgid: t.pty.foreground(),
                        members: t.pty.members(),
                    });
                    self.respond(&mut st, id, proto::json_frame(proto::FOREGROUND_IS, id, &front));
                }
                proto::RELEASE => {
                    st.core.as_ref().expect("current core").output.retire(id);
                    if let Some(t) = st.terms.remove(&id) {
                        // Leftover jobs may still hold the PTY (or, on macOS,
                        // survive after XNU revokes the PTY on leader exit).
                        t.pty.hang_up(t.pid, !t.reader_done);
                        self.changed.notify_all();
                    }
                    self.exit_if_drained(&st);
                }
                proto::DRAIN => {
                    self.draining.store(true, std::sync::atomic::Ordering::SeqCst);
                    self.exit_if_drained(&st);
                }
                proto::GOODBYE => {
                    let mode: Goodbye = proto::parse(&payload)?;
                    let output = st.core.as_ref().expect("current core").output.clone();
                    if mode == Goodbye::Shutdown {
                        st.stopping = true;
                        // A spawn may have completed after the core gave up waiting.
                        // End its program and foreground job, not detached descendants.
                        for t in st.terms.values().filter(|t| t.exit.is_none()) {
                            t.pty.signal(t.pid, platform::signal::KILL);
                        }
                    } else {
                        // The old core saves screens up to here. Keep the covered bytes
                        // too, in case the next core needs the full tail after a crash.
                        st.terms.values_mut().for_each(|t| t.saved_offset = t.raw_offset + t.tail.len() as u64);
                        st.handover = st.core.take();
                    }
                    output.seal();
                    drop(st);
                    let delivered = output.wait_for_bye(BYE_DEADLINE);
                    let mut st = self.lock();
                    if mode == Goodbye::Shutdown {
                        if !delivered {
                            self.core_gone(&mut st);
                        }
                        self.exit("core stopped");
                    }
                    if st.handover.as_ref().is_some_and(|core| core.generation == generation) {
                        drop(self.finish_handover(st, !delivered));
                    }
                    return Ok(());
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn spawn(self: &Arc<Self>, st: &mut State, id: u32, spec: proto::Spawn) {
        if let Some(t) = st.terms.get(&id) {
            return self.respond(st, id, proto::json_frame(proto::SPAWNED, id, &proto::Spawned { pid: t.pid }));
        }
        if self.draining.load(std::sync::atomic::Ordering::SeqCst) {
            return self.respond(
                st,
                id,
                proto::json_frame(
                    proto::SPAWN_FAILED,
                    id,
                    &proto::SpawnFailed::new(
                        "holder is draining; start a terminal through the current core",
                        proto::Cause::Unknown,
                    ),
                ),
            );
        }
        let pixels = pixels(spec.xpixel, spec.ypixel);
        let started = platform::spawn_pty(&spec.argv, &spec.env, &spec.cwd, (spec.cols, spec.rows), pixels)
            .and_then(|(pty, child)| Ok((pty.reader()?, pty.writer()?, pty, child)));
        let frame = match started {
            Err(e) => {
                let error = format!("cannot start {:?}: {e}", spec.argv.first().map_or("", |s| s.as_str()));
                let cause = proto::Cause::of(&e, &spec.cwd);
                debug!("{}: {}", crate::terminals::address(id), crate::logs::failed_start(&error));
                proto::json_frame(proto::SPAWN_FAILED, id, &proto::SpawnFailed::new(error, cause))
            }
            Ok((reader, mut writer, pty, child)) => {
                let pid = child.id();
                let (input, queued) = std::sync::mpsc::channel::<Vec<u8>>();
                std::thread::spawn(move || {
                    for bytes in queued {
                        if writer.write_all(&bytes).is_err() {
                            break;
                        }
                    }
                });
                st.next_term += 1;
                let serial = st.next_term;
                st.terms.insert(
                    id,
                    Term {
                        serial,
                        pid,
                        input,
                        pty: Arc::new(pty),
                        cols: spec.cols,
                        rows: spec.rows,
                        tail: VecDeque::new(),
                        raw_offset: 0,
                        saved_offset: 0,
                        exit: None,
                        reader_done: false,
                        drains_since: Some(Instant::now()),
                        typed: Vec::new(),
                    },
                );
                let (holder, waiter) = (self.clone(), self.clone());
                std::thread::spawn(move || holder.pump(id, serial, reader));
                std::thread::spawn(move || waiter.reap(id, serial, child));
                proto::json_frame(proto::SPAWNED, id, &proto::Spawned { pid })
            }
        };
        self.respond(st, id, frame);
    }

    /// Reads into the recovery tail even while between cores.
    fn pump(&self, id: u32, serial: u64, mut reader: impl Read) {
        let mut buf = [0; TURN];
        loop {
            let n = match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break, // EIO: every slave side closed
            };
            let mut st = self.lock();
            let Some(t) = st.terms.get_mut(&id).filter(|t| t.serial == serial) else { return };
            t.raw_offset += keep(&mut t.tail, &buf[..n]) as u64;
            if t.exit.is_some() {
                continue;
            }
            let Some(core) = &st.core else { continue };
            let Some(ticket) = core.output.push_output(id, &buf[..n]) else { continue };
            let output = core.output.clone();
            st.terms.get_mut(&id).expect("just found").drains_since = None;
            drop(st);
            output.wait_to_resume(ticket);
            let mut st = self.lock();
            let Some(t) = st.terms.get_mut(&id).filter(|t| t.serial == serial) else { return };
            // The next read uses the then-current connection, even if this wait
            // ended because the previous one was sealed or replaced.
            t.drains_since = Some(Instant::now());
            self.changed.notify_all();
        }
        if let Some(t) = self.lock().terms.get_mut(&id).filter(|t| t.serial == serial) {
            t.reader_done = true;
        }
        self.changed.notify_all();
    }

    /// The exit code comes from here, after the last output has been forwarded.
    fn reap(&self, id: u32, serial: u64, mut child: Process) {
        let (code, signal) = match platform::wait(&mut child) {
            Ok(ended) => ended,
            Err(e) => {
                error!("the end of the program of {} can't be seen: {e}", crate::terminals::address(id));
                return;
            }
        };
        let exit = Exit { code, signal };
        let exited = Instant::now();
        let mut st = self.lock();
        while let Some(t) = st.terms.get(&id).filter(|t| t.serial == serial && !t.reader_done) {
            // Its output goes first: time a slow core holds the reader back doesn't count.
            let Some(since) = t.drains_since else {
                st = self.changed.wait(st).unwrap_or_else(|p| p.into_inner());
                continue;
            };
            let deadline = since.max(exited) + EXIT_DRAIN;
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            st = self.changed.wait_timeout(st, left).unwrap_or_else(|p| p.into_inner()).0;
        }
        if let Some(t) = st.terms.get_mut(&id).filter(|t| t.serial == serial) {
            // A descendant can still hold the PTY after the drain deadline.
            // Setting exit seals this terminal against any further output.
            t.exit = Some(exit);
            if let Some(core) = &st.core {
                core.output.exited(id, proto::json_frame(proto::EXITED, id, &exit));
            }
        }
    }

    /// Starts a core when the last one crashed and none came back in time.
    fn supervise(&self) {
        loop {
            std::thread::sleep(self.grace.min(Duration::from_millis(100)));
            let mut st = self.lock();
            if st.stopping || st.core.is_some() || st.handover.is_some() || st.core_left.elapsed() < self.grace {
                continue;
            }
            if st.terms.is_empty() {
                self.exit("no core is connected, and no terminal is left");
            }
            let now = Instant::now();
            st.restarts.retain(|t| now.duration_since(*t) < Duration::from_secs(300));
            let backoff = self.grace * 2u32.pow(st.restarts.len().min(6) as u32);
            if st.restarts.last().is_some_and(|t| now.duration_since(*t) < backoff.min(Duration::from_secs(60))) {
                continue;
            }
            st.restarts.push(now);
            st.core_left = now;
            drop(st);
            if !platform::holder_can_start_core(self.login_session) {
                let text =
                    format_args!("no core is connected, and its login is over: the next apc in a new login starts one");
                failing("no core", Level::Info, text);
                continue;
            }
            failing("no core", Level::Info, format_args!("no core is connected: starting one"));
            match crate::client::spawn_core(&self.paths, false, false, None) {
                Ok(_) => crate::logs::core_starts(),
                Err(e) => crate::logs::core_failed(&e.message),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_output_of_a_terminal_takes_no_more_memory_than_its_limit() {
        for piece in [1000, 1024, 4096, TURN] {
            let (mut tail, mut gone, mut sent) = (VecDeque::new(), 0, 0);
            while sent < 3 * TAIL_BYTES {
                let bytes: Vec<u8> = (sent..sent + piece).map(|at| (at % 251) as u8).collect();
                gone += keep(&mut tail, &bytes);
                sent += piece;
            }
            assert_eq!((tail.len(), gone), (TAIL_BYTES, sent - TAIL_BYTES));
            assert!(tail.iter().enumerate().all(|(at, byte)| *byte == ((gone + at) % 251) as u8));
            assert!(tail.capacity() <= TAIL_BYTES, "{piece}: {}", tail.capacity());
        }
    }
}
