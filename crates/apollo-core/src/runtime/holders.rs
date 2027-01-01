use super::*;
use crate::logs::{Level, debug, error, failing, info, terminals};
use std::io::{BufRead, BufReader};

fn nobody_listens(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound)
}

/// `2 live terminals`
fn live(ids: &[u32]) -> String {
    format!("{} live terminal{}", ids.len(), if ids.len() == 1 { "" } else { "s" })
}

fn start_of(id: u32) -> String {
    format!("start of {}", crate::terminals::address(id))
}

impl Core {
    /// A holder of our build for new terminals, started if there is none.
    pub async fn ensure_holder(self: &Arc<Self>) -> io::Result<()> {
        let core = self.clone();
        tokio::task::spawn_blocking(move || core.start_holder()).await.map_err(io::Error::other)?
    }

    fn start_holder(self: &Arc<Self>) -> io::Result<()> {
        let _starting = self.holder_start.lock().unwrap_or_else(|p| p.into_inner());
        if self.lock().stopping || self.restart.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(io::Error::other("the core is stopping or restarting"));
        }
        if self.lock().current().is_some() {
            return Ok(());
        }
        // 8 hex: unique enough among one session's holders, and socket paths are short (macOS: 104 bytes).
        let socket =
            format!("{}{}.sock", self.paths.holder_prefix(), &crate::platform::random_hex()[..crate::paths::HOLDER_ID]);
        crate::client::spawn_detached(&self.paths, &["hold", "--socket", &socket], crate::logs::HOLDER)?;
        let stream = crate::client::wait_for_socket(socket.as_ref(), "holder").map_err(io::Error::other)?;
        self.take_over(stream, true, socket.as_ref(), None)?
            .ok_or_else(|| io::Error::other("holder socket is a core endpoint"))
            .map(drop)
    }

    /// At startup: adopt from every holder still running. Live records no holder
    /// runs any more ended with it (a reboot, a killed holder).
    pub(super) fn attach_all(self: &Arc<Self>) -> io::Result<()> {
        let prefix = self.paths.holder_prefix();
        let sockets = platform::holder_endpoints(&prefix)?;
        let mut adopted = HashSet::new();
        crate::called::Checkout::of("/"); // the home folder is known then, before anybody holds the lock
        self.lock().reg.name_old();
        for socket in sockets {
            let connected = match platform::connect(&socket) {
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                            | io::ErrorKind::ConnectionReset
                            | io::ErrorKind::UnexpectedEof
                    ) =>
                {
                    std::thread::sleep(Duration::from_millis(50));
                    platform::connect(&socket)
                }
                other => other,
            };
            let at = socket.display();
            match connected {
                Ok(stream) => adopted.extend(self.take_over(stream, false, &socket, None)?.unwrap_or_default()),
                Err(err) if nobody_listens(&err) || err.kind() == io::ErrorKind::InvalidData => {
                    platform::remove_endpoint(&socket); // holder is gone or stale port reused
                }
                Err(err) => error!("the holder at {at} doesn't answer: {err}"),
            }
        }
        let mut st = self.lock();
        // Kept records already waiting for a shell retain why they stopped.
        // A normal stop must not turn into crash cleanup on the next start.
        // A replacement still claimed by a holder (holder set, no pid yet) is
        // not waiting: if that holder is gone, it was lost like any other.
        let lost: Vec<u32> = st
            .reg
            .terminals
            .values()
            .filter(|t| t.is_live() && !(t.program_lost() && t.holder.is_none()) && !adopted.contains(&t.id()))
            .map(|t| t.id())
            .collect();
        let mut lost_by = std::collections::BTreeMap::new();
        for id in &lost {
            let pid = st.reg.terminals[id].holder.as_ref().and_then(|instance| st.reg.holder_pids.get(instance));
            lost_by.entry(pid.copied()).or_insert_with(Vec::new).push(*id);
        }
        for (pid, lost) in lost_by {
            let pid = pid.map_or("of an unknown pid".into(), |pid| pid.to_string());
            let names = terminals(&st.reg, &lost);
            error!("holder {pid} was lost with {} while no core ran: {names}", live(&lost));
        }
        let State { reg, holders, disconnected, .. } = &mut *st;
        reg.holder_pids
            .retain(|id, _| disconnected.contains_key(id) || holders.iter().any(|link| &link.instance == id));
        for id in lost {
            self.record_finish(&mut st, id, Exit { code: None, signal: None }, "stopped_by_restart");
        }
        // Before anybody can ask for something: what was parked until now comes back at this start.
        for t in st.reg.terminals.values_mut().filter(|t| t.is_lost()) {
            t.waiting = t.recovery == crate::terminals::Recovery::Manual || t.missing_folder.is_some();
        }
        st.unparking = st.reg.terminals.values().filter(|t| t.parking).map(|t| t.id()).collect();
        // Whatever lost holders left running, even if a crash cut an earlier
        // cleanup short: sweeping again is harmless.
        let leftovers = st.reg.terminals.values().filter(|t| t.leaves_programs());
        self.sweep_in_background(leftovers.filter_map(|t| t.scope.clone()).collect());
        crate::exec::sweep_leftovers(&self.paths.state);
        crate::put::sweep(&self.paths.state);
        // Waits don't survive a core restart, so nothing can still hold these results.
        let removed: Vec<_> = st.reg.terminals.values().filter(|t| t.rm && !t.is_live()).map(|t| t.id()).collect();
        for id in removed {
            self.remove(&mut st, id);
        }
        self.prune(&mut st);
        st.reg.name_all();
        st.reg.renamed.clear(); // nobody listens yet
        self.save(&st);
        Ok(())
    }

    /// Takes over one holder and adopts what it runs; a core endpoint is skipped.
    /// `answered` is dropped once the holder's welcome and tails are in.
    pub(super) fn take_over(
        self: &Arc<Self>,
        mut stream: UnixStream,
        require_current: bool,
        path: &std::path::Path,
        answered: Option<mpsc::Sender<()>>,
    ) -> io::Result<Option<Vec<u32>>> {
        let mut hello = serde_json::to_vec(&proto::Hello { version: proto::VERSION })?;
        // Trailing JSON whitespace lets an aliased line-based core reply without changing holder compatibility.
        if platform::HOLDER_CAN_ALIAS_CORE {
            hello.push(b'\n');
        }
        std::io::Write::write_all(&mut stream, &proto::frame(proto::HELLO, 0, &hello))?;
        let mut reader = BufReader::with_capacity(64 << 10, stream);
        if platform::HOLDER_CAN_ALIAS_CORE && reader.fill_buf()?.starts_with(b"{") {
            return Ok(None);
        }
        let welcome: proto::Welcome = match proto::read(&mut reader)? {
            Some((proto::WELCOME, _, payload)) => proto::parse(&payload)?,
            _ => return Err(io::Error::other("holder sent no welcome: it may be of another apc version")),
        };
        if welcome.version != proto::VERSION {
            let (theirs, ours) = (welcome.version, proto::VERSION);
            return Err(io::Error::other(format!("holder speaks protocol {theirs}, this apc speaks {ours}")));
        }
        let mut tails = HashMap::new();
        for _ in &welcome.terminals {
            match proto::read(&mut reader)? {
                Some((proto::TAIL, id, bytes)) => tails.insert(id, bytes),
                _ => return Err(io::Error::other("holder sent no tail")),
            };
        }
        let again = answered.is_some();
        drop(answered);
        let (bye, bye_rx) = mpsc::channel();
        let build = crate::client::build_id();
        let current = platform::holder_current(
            &welcome.build,
            &build,
            welcome.draining,
            self.login_session,
            welcome.login_session,
        );
        if require_current && !current {
            io::Write::write_all(reader.get_mut(), &proto::frame(proto::DRAIN, 0, &[]))?;
            let (pid, theirs) = (welcome.pid, &welcome.build);
            let why = format!("holder {pid} of build {theirs} takes no terminals of this core, of build {build}");
            return Err(io::Error::other(why));
        }
        let (sent, frames) = mpsc::channel::<(Vec<u8>, Vec<Receipt>)>();
        let mut socket = reader.get_ref().try_clone()?;
        std::thread::spawn(move || {
            for (frame, of) in frames {
                if io::Write::write_all(&mut socket, &frame).is_err() {
                    break;
                }
                of.iter().for_each(Receipt::confirm);
            }
        });
        let writer = Box::new(move |frame, of| drop(sent.send((frame, of))));
        let link =
            Link { writer, pid: welcome.pid, instance: welcome.instance.clone(), current, bye, bye_rx: Some(bye_rx) };
        if !current {
            // Another build/login or already draining: retain its programs, take no new work.
            link.send(&proto::frame(proto::DRAIN, 0, &[]));
        }
        let (adopted, nudge, names) = {
            let mut st = self.lock();
            st.disconnected.remove(&welcome.instance);
            st.reg.holder_pids.insert(welcome.instance.clone(), welcome.pid);
            st.holders.push(link);
            let (adopted, nudge) = self.adopt(&mut st, &welcome, tails);
            self.save(&st);
            let names = terminals(&st.reg, &adopted);
            (adopted, nudge, names)
        };
        match welcome.pid {
            pid if require_current => info!("holder {pid} started"),
            pid if !again && adopted.is_empty() => info!("holder {pid} runs on without a terminal"),
            pid if !again => info!("holder {pid} runs on with {}: {names}", live(&adopted)),
            _ => {}
        }
        for &id in &adopted {
            self.reconcile_resume(id);
        }
        let core = self.clone();
        let (instance, path) = (welcome.instance, path.to_path_buf());
        std::thread::spawn(move || core.read_holder(reader, instance, path));
        if !nudge.is_empty() {
            let core = self.clone();
            std::thread::spawn(move || core.nudge(nudge));
        }
        Ok(Some(adopted))
    }

    /// Matches saved records with what one holder runs. Returns the adopted ids,
    /// and the terminals whose screens were rebuilt from the tail and need
    /// their program to redraw.
    pub(super) fn adopt(
        self: &Arc<Self>,
        st: &mut State,
        welcome: &proto::Welcome,
        mut tails: HashMap<u32, Vec<u8>>,
    ) -> (Vec<u32>, Vec<(u32, u16, u16)>) {
        let instance = welcome.instance.as_str();
        let handover = welcome.previous == "handover";
        let ours = |t: &crate::terminals::Terminal| t.is_live() && t.holder.as_deref() == Some(instance);
        let mut nudge = Vec::new();
        let mut exited = Vec::new();
        let mut adopted = Vec::new();
        for h in &welcome.terminals {
            let id = h.id;
            if !st.reg.terminals.get(&id).is_some_and(ours) {
                // Spawned for a core that never recorded it: nobody can address it.
                let link = st.holders.iter().find(|l| l.instance == instance).expect("attached");
                link.send(&proto::json_frame(proto::SIGNAL, id, &proto::Signal { signal: signal::KILL }));
                link.send(&proto::frame(proto::RELEASE, id, &[]));
                continue;
            }
            adopted.push(id);
            st.foreground.remove(&id); // asked over a link that is gone
            // The holder's count is right, also after a crash.
            st.reg.terminals.get_mut(&id).expect("adopted").typed = h.typed.clone();
            if let Some(saved) = st.reg.drafts.remove(&id)
                && handover
            {
                st.gates.insert(id, crate::input::Gate::restore(saved));
            }
            let replies = st.reg.replies.remove(&id).unwrap_or_default();
            if handover {
                st.release(id);
                if let Some(link) = st.link(id).filter(|_| !replies.is_empty()) {
                    link.input(id, &replies);
                }
            }
            let tail = tails.remove(&id).unwrap_or_default();
            if let Some(resume) = &mut st.reg.terminals.get_mut(&id).expect("adopted").resume {
                resume.adopt(h.pid, h.raw_offset);
                self.resume_output(st, id, &tail, now_ms());
            }
            let history = self.history_bytes(st, id);
            // One saved while it ran counts until it is replaced, which is asked for below.
            let saved = if handover { self.take_saved_screen(id, history) } else { None };
            let _ = self.forget_saved_screen(id);
            st.reg.terminals.get_mut(&id).expect("adopted").screen_kept = false;
            let exact = saved.is_some();
            let mut screen = saved.unwrap_or_else(|| Screen::new(h.cols, h.rows, history));
            screen.set_xtversion(&st.reg.terminals[&id].identity);
            if let Some(cell) = st.reg.terminals[&id].cell {
                screen.set_cell_size(cell.into());
            }
            if let Some(dark) = st.reg.terminals[&id].dark {
                screen.set_dark(dark);
            }
            let within = |offset: u64| offset.saturating_sub(h.raw_offset).min(tail.len() as u64) as usize;
            let mut replay_from = if exact { within(h.saved_offset) } else { 0 };
            // Through a relay, like live output, so requests the screen doesn't keep are seen.
            let mut relay = Relay::default();
            relay.win32_input = st.reg.terminals[&id].win32_input;
            relay.received = h.raw_offset + tail.len() as u64;
            // What was cleared leaves its modes, and no text.
            let cleared = st.reg.terminals[&id].cleared_at.map_or(0, within);
            if !exact && cleared > 0 {
                relay.feed(&mut screen, &tail[..cleared]);
                relay.flush(&mut screen);
                screen.wipe();
                replay_from = cleared;
            }
            relay.feed(&mut screen, &tail[replay_from..]);
            relay.flush(&mut screen);
            // After a handover the tail is new output nobody answered yet; after a
            // crash it was answered long ago and replies would be typed as garbage.
            let replies = Relay::take_responses(&mut screen);
            if exact && let Some(link) = st.link(id) {
                link.input(id, &replies);
            }
            let reports = screen.take_status_reports();
            let progress = screen.take_progress();
            let rec = st.reg.terminals.get_mut(&id).expect("live id");
            if rec.title != screen.title() {
                (rec.title, rec.title_ms) = (screen.title(), crate::runtime::now_ms());
            }
            rec.win32_input = relay.win32_input;
            st.screens.insert(id, screen);
            // Half a sequence from the old link must not prefix the new: it is flushed.
            relay.resume(&st.screens[&id]);
            st.relays.insert(id, relay);
            rec.pid = Some(h.pid);
            rec.cols = h.cols;
            rec.rows = h.rows;
            rec.screen = if exact { "exact" } else { "inexact" }.into();
            let spawning = rec.reason.is_some() || st.pending.contains_key(&id);
            if exact {
                // Every handover report is fresh, including endpoints followed by idle.
                self.report_status(st, id, &reports, None);
            } else {
                // A crash tail repeats reports we already counted: take its final word,
                // but count at most the one turn that may have ended while we were down.
                let (turn, was, since) = (rec.turn, rec.status.as_ref().map(|s| s.state.clone()), rec.status_ms);
                let facts = |t: &crate::terminals::Terminal| {
                    (t.status.clone(), t.records.clone(), t.reported, t.status_by.clone())
                };
                let heard = facts(rec);
                // A suspended agent has said nothing since: what is new is of its shell or others.
                if !crate::foreground::still_suspended(rec) {
                    for r in &reports {
                        crate::status::apply(rec, r);
                    }
                }
                let now = rec.status.as_ref().map(|s| s.state.clone());
                rec.turn = turn + (was.as_deref() == Some("working") && now.as_deref() != Some("working")) as u64;
                if now == was {
                    rec.status_ms = since;
                }
                // Only a changed final word/turn proves new activity in a crash replay.
                // A repeated done, or done -> idle, entirely during downtime can remain unobservable.
                let root_report = rec.turn != turn || now != was;
                // Subscribers hear the final facts once, and only if the replay changed them.
                let status = facts(rec) != heard;
                self.status_changed(st, id, crate::status::Change { status, root_report, ..Default::default() });
            }
            match progress {
                Some(progress) if exact => self.progress_sent(st, id, progress),
                // Nobody knows when it was sent.
                Some(progress) => self.set_progress(st, id, crate::progress::Progress::sent(progress)),
                None if !exact => self.set_progress(st, id, None), // it may have changed unheard
                None => {}
            }
            if spawning {
                self.spawn_result(st, instance, id, Ok(h.pid));
            }
            match h.exit {
                Some(exit) => exited.push((id, exit)),
                None if !exact => nudge.push((id, h.cols, h.rows)),
                None => {}
            }
        }
        st.reg.name_all(); // a title can be another one than before, and no event says so
        for (id, exit) in exited {
            self.finish(st, id, exit);
        }
        self.tell_names(st);
        self.screens_due.notify_one();
        (adopted, nudge)
    }

    /// Resize down and back so full-screen programs repaint.
    fn nudge(&self, terminals: Vec<(u32, u16, u16)>) {
        let send = |id, cols, rows| {
            let st = self.lock();
            if let Some((link, t)) = st.link(id).zip(st.reg.terminals.get(&id)) {
                link.send(&proto::json_frame(proto::RESIZE, id, &t.grid(cols, rows)));
            }
        };
        for &(id, cols, rows) in &terminals {
            send(id, cols, rows.saturating_sub(1).max(1));
        }
        std::thread::sleep(Duration::from_millis(50));
        for &(id, cols, rows) in &terminals {
            send(id, cols, rows);
        }
    }

    fn read_holder(self: Arc<Self>, mut reader: BufReader<UnixStream>, instance: String, socket: PathBuf) {
        let ended =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.holder_frames(&mut reader, &instance)));
        if matches!(ended, Ok(Ok(true))) {
            return;
        }
        // Never leave the link open with nobody reading: the holder would wait on us.
        let _ = reader.get_ref().shutdown(std::net::Shutdown::Both);
        // Only our reading failed (a panic, a bad frame): a holder still there takes us
        // back. Not while stopping: the goodbye holds `holder_start` until this link ends.
        let stopping = || self.lock().stopping || self.restart.load(std::sync::atomic::Ordering::SeqCst);
        let mut relink = !matches!(ended, Ok(Ok(false))) && !stopping();
        let _starting = relink.then(|| self.holder_start.lock().unwrap_or_else(|p| p.into_inner()));
        relink &= !stopping(); // a stop that began meanwhile
        let mut st = self.lock();
        let Some(at) = st.holders.iter().position(|l| l.instance == instance) else { return };
        // Kept to the end: dropping it wakes a goodbye, which must find the sweep below counted.
        let link = st.holders.remove(at);
        let current = link.current;
        let pid = link.pid;
        let cause = match &ended {
            Ok(Ok(_)) => std::borrow::Cow::Borrowed("its connection ended"),
            Ok(Err(error)) => format!("its connection broke: {error}").into(),
            Err(_) => "reading from it failed".into(),
        };
        if relink {
            drop(st);
            // Fully closed first (its writer holds a copy): a holder stuck
            // writing to us only lets go when our end is gone, not just shut down.
            drop(link);
            drop(reader);
            if let Ok(stream) = platform::connect(&socket)
                && self.relink(stream, &instance, &socket, pid, &cause)
            {
                return;
            }
            st = self.lock();
        }
        // The holder is gone (drained, or died), and with it every program it ran.
        let theirs: Vec<u32> = st
            .reg
            .terminals
            .values()
            .filter(|t| t.is_live() && t.holder.as_deref() == Some(instance.as_str()))
            .map(|t| t.id())
            .collect();
        match theirs.len() {
            0 if !current && matches!(ended, Ok(Ok(_))) => info!("holder {pid} ended: its last terminal is gone"),
            0 => info!("holder {pid} lost, no terminal was live in it: {cause}"),
            _ => {
                // Linux calls it a reset when one is killed with something unread.
                let killed = |e: &std::io::Error| e.kind() == std::io::ErrorKind::ConnectionReset;
                let plain = ended.as_ref().is_ok_and(|read| read.as_ref().err().is_none_or(killed));
                let why = if plain { String::new() } else { format!("; {cause}") };
                error!("holder {pid} lost with {}: {}{why}", live(&theirs), terminals(&st.reg, &theirs));
            }
        }
        st.reg.holder_pids.remove(&instance);
        // Its programs may have outlived it (closing the PTY is only a hangup).
        self.sweep_in_background(theirs.iter().filter_map(|id| st.reg.terminals[id].scope.clone()).collect());
        for id in theirs {
            self.record_finish(&mut st, id, Exit { code: None, signal: None }, "holder_lost");
        }
        if current {
            for (_, tx) in st.pending.drain() {
                let _ = tx.send(Err(proto::SpawnFailed::uncertain("the holder exited")));
            }
        }
        self.save(&st);
        self.changed.notify_waiters();
    }

    /// Takes over a holder that still answers after our reading of it failed. If
    /// that fails too (a panic replaying its tails), or keeps happening, it is left
    /// alone: its programs run on, for the next core start to adopt. False: it is gone.
    fn relink(
        self: &Arc<Self>,
        stream: UnixStream,
        instance: &str,
        socket: &std::path::Path,
        pid: u32,
        cause: &str,
    ) -> bool {
        let last = self.lock().relinked.insert(instance.into(), Instant::now());
        let ours = stream.try_clone();
        // A holder that doesn't answer must not keep `holder_start` (runs, stops) waiting:
        // past the deadline its link is cut, which ends the wait (no read timeouts on Windows).
        // Only the handshake is timed: what follows it is ours, however slow.
        let (answered, waiting) = mpsc::channel::<()>();
        if let Ok(watch) = stream.try_clone() {
            std::thread::spawn(move || {
                if waiting.recv_timeout(RELINK_WAIT) == Err(mpsc::RecvTimeoutError::Timeout) {
                    let _ = watch.shutdown(std::net::Shutdown::Both);
                }
            });
        }
        let taken = last.is_none_or(|at| at.elapsed() >= RELINK_GAP)
            && matches!(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.take_over(
                    stream,
                    false,
                    socket,
                    Some(answered)
                ))),
                Ok(Ok(Some(_)))
            );
        if taken {
            info!("holder {pid} was lost for a moment and is back: {cause}");
            return true;
        }
        // One that was killed can take a connection while the system still closes what it had open.
        let gone = |_| {
            std::thread::sleep(Duration::from_millis(100));
            platform::connect(socket).is_err()
        };
        if (0..3).any(gone) {
            return false;
        }
        let names = {
            let st = self.lock();
            let theirs = |t: &&crate::terminals::Terminal| t.is_live() && t.holder.as_deref() == Some(instance);
            crate::logs::several(st.reg.terminals.values().filter(theirs).map(crate::logs::terminal))
        };
        error!("holder {pid} doesn't answer, what it runs waits for the next core: {names}; {cause}");
        // Closed, so the holder sees us leave instead of waiting on a link nobody reads.
        if let Ok(ours) = ours {
            let _ = ours.shutdown(std::net::Shutdown::Both);
        }
        let mut st = self.lock();
        st.holders.retain(|l| l.instance != instance);
        st.disconnected.insert(instance.into(), socket.to_path_buf());
        true
    }

    /// Handles the holder's frames until it says goodbye (true) or the link ends (false).
    fn holder_frames(self: &Arc<Self>, reader: &mut BufReader<UnixStream>, instance: &str) -> io::Result<bool> {
        while let Some((kind, id, payload)) = proto::read(reader)? {
            let mut st = self.lock();
            match kind {
                proto::OUTPUT => self.output(&mut st, id, &payload),
                proto::SPAWNED | proto::SPAWN_FAILED => {
                    let unread = |e: io::Error| proto::SpawnFailed::uncertain(e.to_string());
                    let result = if kind == proto::SPAWNED {
                        proto::parse::<proto::Spawned>(&payload).map(|s| s.pid).map_err(unread)
                    } else {
                        Err(proto::parse(&payload).unwrap_or_else(unread))
                    };
                    self.spawn_result(&mut st, instance, id, result);
                }
                proto::EXITED => {
                    if let Ok(exit) = proto::parse::<Exit>(&payload) {
                        self.finish(&mut st, id, exit);
                    }
                }
                proto::FOREGROUND_IS => {
                    let front = proto::parse(&payload).unwrap_or(proto::Foreground::UNKNOWN);
                    st.foreground_is(id, front);
                }
                proto::BYE => {
                    // It said goodbye: it takes no more work from us.
                    if let Some(at) = st.holders.iter().position(|l| l.instance == instance) {
                        let _ = st.holders.remove(at).bye.send(());
                    }
                    return Ok(true);
                }
                _ => {}
            }
        }
        Ok(false)
    }

    pub(crate) fn spawn_result(
        &self,
        st: &mut State,
        instance: &str,
        id: u32,
        result: Result<u32, proto::SpawnFailed>,
    ) {
        // Recorded here, on the thread that also handles exits, so `created`
        // always comes before `finished`.
        let waiting = st.pending.get(&id).is_some_and(|tx| !tx.is_closed());
        let result = match (result, st.reg.terminals.get_mut(&id)) {
            (Ok(pid), Some(t)) if t.is_live() && t.holder.as_deref() == Some(instance) => {
                let restarted = t.reason.is_some();
                let before = t.before.take();
                t.pid = Some(pid);
                if let Some(resume) = &mut t.resume {
                    resume.set_root(pid);
                }
                t.program_started_ms = Some(now_ms());
                t.reason = None;
                t.exit_code = None;
                t.signal = None;
                st.reg.name_all();
                let created = st.reg.terminals[&id].clone();
                if let Some(before) = before {
                    // The new screen has the old one, or was asked to leave it out.
                    st.set_aside.remove(&id);
                    let _ = self.forget_saved_screen(id);
                    st.live_screens.remove(&id);
                    if before.screen_epoch != created.screen_epoch {
                        st.stale_screens.insert(id);
                    }
                    self.screens_due.notify_one();
                }
                let public = serde_json::to_value(crate::terminals::Public(created.clone())).unwrap_or_default();
                self.emit(st, if restarted { "restarted" } else { "created" }, id, public);
                let named = crate::logs::terminal(&created);
                // One lost again and again is said to be back once by each core, as is one that could not start.
                let failed = crate::logs::ended(&start_of(id));
                let first = restarted && crate::logs::began(&format!("return of {}", created.address));
                if restarted && (first || failed || created.restart_delay_ms <= crate::terminals::KEEP_RETRY_MS) {
                    info!("{named} is back: its program was started again");
                } else if restarted {
                    debug!("{named} is back once more: its programs don't last");
                } else {
                    let first = created.argv.first().map_or("", String::as_str);
                    debug!("{named} started: {}", crate::logs::program(first));
                }
                self.save(st);
                Ok(created)
            }
            (Ok(_), _) => {
                // Its run gave up waiting: nobody can address it, so it must not live.
                if let Some(link) = st.holders.iter().find(|l| l.instance == instance) {
                    link.send(&proto::json_frame(proto::SIGNAL, id, &proto::Signal { signal: signal::KILL }));
                    link.send(&proto::frame(proto::RELEASE, id, &[]));
                }
                Err(proto::SpawnFailed::uncertain("removed while starting"))
            }
            (Err(e), Some(t))
                if t.is_live() && t.holder.as_deref() == Some(instance) && (t.reason.is_some() || !waiting) =>
            {
                if t.reason.as_deref().is_some_and(|reason| reason != "spawn_pending") {
                    let why = crate::logs::failed_start(&e.error);
                    let text = format_args!("cannot bring {} back: {why}", crate::logs::terminal(t));
                    failing(&start_of(id), Level::Error, text);
                }
                self.spawn_failed(st, id);
                Err(e)
            }
            (Err(e), _) => Err(e),
        };
        if let Some(tx) = st.pending.remove(&id) {
            let _ = tx.send(result);
        }
    }
}
