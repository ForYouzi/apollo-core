//! What live kept terminals show, saved about once a minute for a loss nobody
//! sees coming (a power cut). Only a lost terminal's new shell ever shows it.
//!
//! A file counts only while its mark is that of the terminal's record, so what
//! must not be seen again is ruled out by the record, under the core's lock.
//! The files themselves are written and removed by one task, without the lock.

use super::*;
use crate::terminals::Terminal;
use std::io::Write;
use std::path::Path;

/// A capture holds the core's lock: after each, none for this many times as
/// long, so all of them together hold it for less than 1% of the time.
const PAUSE: u32 = 99;
/// A terminal that holds more memory isn't saved while it runs: a capture takes up to
/// 0.45 ms per MB (wide characters, on an Apple silicon Mac), and nobody should notice one.
const MAX_MEMORY: u64 = 110 << 20;

/// A minute, or `APC_SCREENS_MS` (tests can't wait that long).
fn every() -> Duration {
    Duration::from_millis(std::env::var("APC_SCREENS_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(60_000))
}

/// Stands before the snapshot in the file: which terminal's it is, and its `screen_epoch` then.
pub(crate) type Mark = [u8; 16];

pub(crate) fn mark(t: &Terminal) -> Mark {
    (u128::from(t.created_ms) << 64 | u128::from(t.screen_epoch)).to_be_bytes()
}

struct Capture {
    mark: Mark,
    seq: Option<u64>,
    snapshot: Vec<u8>,
    held: Duration,
}

/// What a lost terminal showed, already in the screen of its new shell.
pub(crate) struct Lost {
    pub mark: Mark,
    pub screen: Option<Screen>,
    /// Out of the file saved while it ran, which stays until the next save replaces it.
    pub live: bool,
}

/// What building that needs to know of the terminal.
pub(crate) struct Losing {
    pub id: u32,
    mark: Mark,
    grid: (u16, u16),
    history: usize,
}

impl Core {
    /// Not `snapshot_path`: a planned restart writes that one, and it is used up when it is read.
    fn live_screen_path(&self, id: u32) -> PathBuf {
        self.paths.state.join("screens").join(format!("{}-live.snap", crate::terminals::address(id)))
    }

    /// The setting now. `None` while the config is being fixed: nothing changes then.
    fn restores_screens(&self) -> Option<bool> {
        crate::config::load(&self.paths.config).ok().map(|config| config.restore_screen.unwrap_or(false))
    }

    pub async fn save_live_screens(self: Arc<Self>) {
        self.off_thread(|core| core.sweep_live_screens()).await;
        let mut tick = tokio::time::interval(every());
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tick.tick().await; // the first comes at once
        loop {
            let all = tokio::select! {
                _ = tick.tick() => true,
                () = self.screens_due.notified() => false,
            };
            self.live_screens_round(all).await;
        }
    }

    /// Saves what printed since it was saved, or only terminals nothing is saved of (not `all`).
    async fn live_screens_round(self: &Arc<Self>, all: bool) {
        let kept: Vec<u32> = {
            let st = self.lock();
            let kept = st.reg.terminals.values().filter(|t| t.is_live() && t.keep).map(|t| t.id());
            kept.filter(|id| all || !st.live_screens.contains_key(id)).collect()
        };
        self.off_thread(|core| {
            let stale = std::mem::take(&mut core.lock().stale_screens);
            stale.into_iter().for_each(|id| drop(std::fs::remove_file(core.live_screen_path(id))));
        })
        .await;
        let mut off = false;
        for id in kept {
            let save = move |core: &Core| match core.restores_screens() {
                Some(true) => core.save_live_screen(id),
                Some(false) => Err(()),
                None => Ok(None),
            };
            match self.off_thread(save).await {
                Some(Ok(Some(held))) => tokio::time::sleep(held * PAUSE).await,
                Some(Err(())) => {
                    off = true;
                    break;
                }
                _ => {}
            }
        }
        self.off_thread(move |core| core.end_live_screens_round(off)).await;
    }

    /// Disk work, away from the thread that serves everybody.
    async fn off_thread<T: Send + 'static>(
        self: &Arc<Self>,
        work: impl FnOnce(&Core) -> T + Send + 'static,
    ) -> Option<T> {
        let core = self.clone();
        tokio::task::spawn_blocking(move || work(&core)).await.ok()
    }

    /// The setting was seen `off` during this round, or is off now: nothing saved before counts any more.
    fn end_live_screens_round(&self, off: bool) {
        if off || self.restores_screens() == Some(false) {
            let kept = self.lock().reg.terminals.values().filter(|t| t.is_live() && t.keep).map(|t| t.id()).collect();
            self.discard_live_screens(kept);
        }
    }

    /// How long that held the lock. `Err`: the setting was turned off meanwhile.
    fn save_live_screen(&self, id: u32) -> Result<Option<Duration>, ()> {
        let Some(capture) = self.capture(id) else { return Ok(None) };
        let held = capture.held;
        self.store_live_screen(id, capture).map(|()| Some(held))
    }

    /// The screen of a kept terminal that printed since it was saved.
    fn capture(&self, id: u32) -> Option<Capture> {
        let st = self.lock();
        let started = Instant::now();
        let seq = st.output_seq.get(&id).copied();
        // Until a recovered program runs, the screen before it is the one to have.
        let t = st.reg.terminals.get(&id).filter(|t| t.is_live() && t.keep && t.before.is_none())?;
        if st.live_screens.get(&id) == Some(&seq) || st.stitching.contains(&id) {
            return None;
        }
        let screen = st.screens.get(&id)?;
        if screen.memory() > MAX_MEMORY {
            drop(st);
            // What it showed before it grew would pass for the last it showed.
            self.discard_live_screens(vec![id]);
            return None;
        }
        let (mark, snapshot) = (mark(t), screen.snapshot()?);
        Some(Capture { mark, seq, snapshot, held: started.elapsed() })
    }

    fn store_live_screen(&self, id: u32, capture: Capture) -> Result<(), ()> {
        let path = self.live_screen_path(id);
        let tmp = path.with_extension(format!("{}.tmp", &platform::random_hex()[..8]));
        let written = platform::open_secret_temp(&tmp).and_then(|mut file| {
            file.write_all(&capture.mark)?;
            file.write_all(&capture.snapshot)?;
            file.sync_all()
        });
        // Cleared, ended or not kept any more since: nobody may see it.
        let valid = |st: &State| st.reg.terminals.get(&id).is_some_and(|t| mark(t) == capture.mark);
        let off = self.restores_screens() == Some(false);
        let published = written.and_then(|()| {
            let publish = !off && {
                let st = self.lock();
                // `last_saved` takes the final screen first: one from before this program goes, or this doesn't come.
                if valid(&st) && !st.reg.terminals[&id].screen_kept {
                    self.forget_saved_screen(id)?;
                }
                valid(&st)
            };
            if publish { std::fs::rename(&tmp, &path) } else { std::fs::remove_file(&tmp) }.map(|()| publish)
        });
        let failure = format!("screen of {}", crate::terminals::address(id));
        if published.is_ok() {
            crate::logs::ended(&failure);
        }
        match published {
            Ok(true) => {
                let mut st = self.lock();
                // What became invalid just now is in `stale_screens`, and goes next.
                if valid(&st) {
                    st.live_screens.insert(id, capture.seq);
                    st.stale_screens.remove(&id);
                }
            }
            Ok(false) => {}
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                let named = crate::logs::terminals(&self.lock().reg, &[id]);
                let text = format_args!("cannot save the screen of {named}, a power loss would lose it: {e}");
                crate::logs::failing(&failure, crate::logs::Level::Error, text);
            }
        }
        if off { Err(()) } else { Ok(()) }
    }

    /// None saved until now ever comes back, nor one still being written, once the registry is saved.
    pub(crate) fn forget_live_screen(&self, st: &mut State, id: u32) {
        let Some(t) = st.reg.terminals.get_mut(&id).filter(|t| t.keep) else { return };
        t.screen_epoch += 1;
        if let Some(before) = &mut t.before {
            before.screen_epoch = t.screen_epoch; // also if its recovery fails
        }
        st.live_screens.remove(&id);
        st.stale_screens.insert(id);
    }

    fn discard_live_screens(&self, mut ids: Vec<u32>) {
        ids.retain(|&id| self.live_screen_path(id).exists());
        if ids.is_empty() {
            return;
        }
        {
            let mut st = self.lock();
            ids.iter().for_each(|&id| self.forget_live_screen(&mut st, id));
            self.save(&st);
        }
        ids.into_iter().for_each(|id| drop(std::fs::remove_file(self.live_screen_path(id))));
    }

    /// What a core that died left behind: half written files, and those that count no more.
    fn sweep_live_screens(&self) {
        let marks: HashMap<String, Mark> = {
            let st = self.lock();
            let kept = st.reg.terminals.values().filter(|t| t.is_live() && t.keep);
            kept.map(|t| (format!("{}-live.snap", t.address), mark(t.before.as_deref().unwrap_or(t)))).collect()
        };
        for file in std::fs::read_dir(self.paths.state.join("screens")).into_iter().flatten().flatten() {
            let Some(name) = file.file_name().to_str().map(String::from).filter(|name| name.contains("-live.")) else {
                continue;
            };
            if marks.get(&name).is_none_or(|mark| read_mark(&file.path()).as_ref() != Some(mark)) {
                let _ = std::fs::remove_file(file.path());
            }
        }
    }

    /// Lost kept terminals that need what they showed for their new shell.
    pub(crate) fn losing(&self, st: &State, ids: &[u32]) -> Vec<Losing> {
        let of = |&id: &u32| {
            let t = &st.reg.terminals[&id];
            let size = t.grid(t.cols, t.rows);
            let (grid, history) = ((size.cols, size.rows), self.history_bytes(st, id));
            Losing { id, mark: mark(t), grid, history }
        };
        ids.iter().filter(|id| !st.screens.contains_key(id)).map(of).collect()
    }

    /// The last that is known of its screen, rebuilt for a new shell.
    pub(crate) fn lost_screen(&self, losing: &Losing) -> Lost {
        let &Losing { id, mark, grid: (cols, rows), history } = losing;
        let Some((old, live)) = self.last_saved(id, mark, history) else {
            return Lost { mark, screen: None, live: false };
        };
        let mut screen = Screen::new(cols, rows, history);
        screen.write(&old.replay());
        Lost { mark, screen: Some(screen), live }
    }

    /// What the loss or a planned restart saved, or if that can't be read, what was saved while it ran
    /// (then true). The first is never the older one, whatever the record says after a crash: nothing is
    /// saved of a running program beside it.
    pub(crate) fn last_saved(&self, id: u32, mark: Mark, history: usize) -> Option<(Screen, bool)> {
        let files = [(self.snapshot_path(id), 0), (self.live_screen_path(id), size_of::<Mark>())];
        for (path, skip) in files {
            let is_live = skip > 0;
            let Ok(bytes) = std::fs::read(path) else { continue };
            if is_live && !bytes.starts_with(&mark) {
                continue;
            }
            if let Some(screen) = Screen::restore(&bytes[skip..], history) {
                return Some((screen, is_live));
            }
        }
        None
    }
}

fn read_mark(path: &Path) -> Option<Mark> {
    let mut mark = Mark::default();
    io::Read::read_exact(&mut std::fs::File::open(path).ok()?, &mut mark).ok()?;
    Some(mark)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::tests::test_core;

    fn restoring_core() -> (Arc<Core>, PathBuf) {
        let (core, root) = test_core();
        set_restore(&core, true);
        (core, root)
    }

    fn set_restore(core: &Core, on: bool) {
        std::fs::write(&core.paths.config, format!("restore_screen = {on}")).unwrap();
    }

    fn end(core: Arc<Core>, root: PathBuf) {
        drop(core);
        std::fs::remove_dir_all(root).unwrap();
    }

    fn kept(core: &Core, shows: &str) -> u32 {
        let mut st = core.lock();
        let argv = vec!["sh".into()];
        let new = crate::terminals::NewTerminal { argv, keep: true, cols: 40, rows: 5, ..Default::default() };
        let id = st.reg.create(new, 7).unwrap();
        let mut screen = Screen::new(40, 5, 0);
        screen.write(shows.as_bytes());
        st.screens.insert(id, screen);
        id
    }

    fn prints(core: &Core, id: u32, text: &str) {
        let mut st = core.lock();
        st.screens.get_mut(&id).unwrap().write(text.as_bytes());
        *st.output_seq.entry(id).or_default() += 1;
    }

    fn save(core: &Core, id: u32) {
        core.save_live_screen(id).unwrap().expect("something new");
        assert!(core.live_screen_path(id).exists());
    }

    /// What its new shell would show above itself.
    fn lost(core: &Core, id: u32) -> Option<String> {
        let losing = {
            let mut st = core.lock();
            let screen = st.screens.remove(&id);
            let losing = core.losing(&st, &[id]).remove(0);
            st.screens.extend(screen.map(|screen| (id, screen)));
            losing
        };
        core.lost_screen(&losing).screen.map(|screen| screen.plain_text())
    }

    fn files(core: &Core) -> usize {
        std::fs::read_dir(core.paths.state.join("screens")).unwrap().count()
    }

    #[test]
    fn the_newest_saved_screen_is_shown_or_the_other_if_it_cannot_be_read() {
        let (core, root) = restoring_core();
        let id = kept(&core, "first");
        // Still being written when the last screen is saved: later on the disk, and older.
        let late = core.capture(id).unwrap();
        prints(&core, id, " second");
        core.save_screen(id, &mut core.lock());
        core.store_live_screen(id, late).unwrap();
        assert_eq!(lost(&core, id).as_deref(), Some("first second"));
        // The next core read that file, but couldn't remove it, and saved its own.
        core.lock().reg.terminals.get_mut(&id).unwrap().screen_kept = false;
        prints(&core, id, " third");
        save(&core, id);
        assert_eq!(lost(&core, id).as_deref(), Some("first second third"));
        // It stays until the next save: another power loss before that finds it again.
        assert_eq!(lost(&core, id).as_deref(), Some("first second third"));
        std::fs::write(core.snapshot_path(id), "of another version").unwrap();
        core.lock().reg.terminals.get_mut(&id).unwrap().screen_kept = true;
        assert_eq!(lost(&core, id).as_deref(), Some("first second third"));
        end(core, root);
    }

    #[test]
    fn a_write_that_a_loss_overtook_does_not_win_over_the_final_screen() {
        let (core, root) = restoring_core();
        let id = kept(&core, "first");
        let late = core.capture(id).unwrap();
        prints(&core, id, " and last");
        let screen = core.lock().screens[&id].plain_text();
        core.record_finish(&mut core.lock(), id, Exit { code: None, signal: None }, "holder_lost");
        core.store_live_screen(id, late).unwrap();
        assert_eq!(lost(&core, id), Some(screen));
        end(core, root);
    }

    #[test]
    fn the_final_screen_wins_also_if_the_crash_came_before_the_record_said_so() {
        let (core, root) = restoring_core();
        let id = kept(&core, "first");
        save(&core, id);
        prints(&core, id, " and last");
        let before = core.lock().reg.terminals[&id].clone();
        core.record_finish(&mut core.lock(), id, Exit { code: None, signal: None }, "holder_lost");
        core.lock().reg.terminals.insert(id, before);
        assert_eq!(lost(&core, id).as_deref(), Some("first and last"));
        end(core, root);
    }

    #[test]
    fn no_screen_is_saved_beside_an_older_final_one_that_cannot_be_removed() {
        let (core, root) = restoring_core();
        let id = kept(&core, "new");
        std::fs::create_dir(core.snapshot_path(id)).unwrap();
        core.save_live_screen(id).unwrap();
        assert_eq!(files(&core), 1, "the older one would win");
        std::fs::remove_dir(core.snapshot_path(id)).unwrap();
        save(&core, id);
        assert_eq!(lost(&core, id).as_deref(), Some("new"), "the next round tries again");
        end(core, root);
    }

    #[test]
    fn a_screen_that_became_invalid_never_comes_back_not_even_from_a_late_write_or_an_undone_removal() {
        let (core, root) = restoring_core();
        let id = kept(&core, "secret");
        // A write still on its way when it happens.
        let late = core.capture(id).unwrap();
        core.forget_live_screen(&mut core.lock(), id);
        core.store_live_screen(id, late).unwrap();
        assert_eq!(files(&core), 0, "nor its temporary file");
        // A power loss can bring back a file whose removal had not reached the disk.
        save(&core, id);
        core.forget_live_screen(&mut core.lock(), id);
        assert_eq!(lost(&core, id), None);
        // The next core removes it, and what a dead one was writing.
        std::fs::write(core.paths.state.join("screens/t1-live.0123abcd.tmp"), "half").unwrap();
        core.sweep_live_screens();
        assert_eq!(files(&core), 0);
        // Nor does it show in another terminal that got the same address.
        save(&core, id);
        core.sweep_live_screens();
        assert_eq!(files(&core), 1, "a valid one stays");
        core.lock().reg.terminals.get_mut(&id).unwrap().created_ms += 1;
        assert_eq!(lost(&core, id), None);
        end(core, root);
    }

    #[tokio::test]
    async fn turning_the_setting_off_stops_a_round_and_a_write_on_its_way() {
        let (core, root) = restoring_core();
        let ids = [kept(&core, "one"), kept(&core, "two")];
        core.live_screens_round(true).await;
        assert_eq!(files(&core), 2);
        ids.iter().for_each(|&id| prints(&core, id, " more"));
        let late = core.capture(ids[0]).unwrap();
        set_restore(&core, false);
        assert!(core.store_live_screen(ids[0], late).is_err());
        assert_eq!(lost(&core, ids[0]).as_deref(), Some("one"), "nothing newer was published");
        // Seen off once is enough, also when it is on again by the end of the round.
        set_restore(&core, true);
        core.end_live_screens_round(true);
        assert_eq!(files(&core), 0);
        set_restore(&core, false);
        assert!(ids.iter().all(|id| core.lock().reg.terminals[id].screen_epoch == 1));
        core.live_screens_round(true).await;
        assert!(ids.iter().all(|id| core.lock().reg.terminals[id].screen_epoch == 1), "once is enough");
        assert_eq!(files(&core), 0);
        // On again: what was saved before doesn't count, what is there now does.
        set_restore(&core, true);
        core.live_screens_round(false).await;
        assert_eq!(lost(&core, ids[0]).as_deref(), Some("one more"));
        end(core, root);
    }

    /// What `terminal.recover` does to a lost terminal, up to its order to the holder.
    fn claim(core: &Core, id: u32, show: bool) {
        let losing = core.losing(&core.lock(), &[id]).pop().filter(|_| show);
        let lost = losing.map(|losing| core.lost_screen(&losing));
        let mut st = core.lock();
        if st.holders.is_empty() {
            st.holders.push(Link::fake("fake").0);
        }
        let shell = ["sh".to_string()];
        let usual = crate::kept::Usual { shell: &shell, env: &Default::default(), restore_screen: show };
        let by_hand = crate::kept::ByHand { argv: None, cwd: None, env: Default::default() };
        assert!(core.claim(&mut st, id, &usual, lost, Some(by_hand)));
    }

    fn waits(core: &Core, id: u32) {
        let mut st = core.lock();
        let t = st.reg.terminals.get_mut(&id).unwrap();
        (t.waiting, t.reason) = (true, Some("parked".into()));
        st.screens.remove(&id);
    }

    fn shown(core: &Core, id: u32) -> String {
        core.with_screen(&core.lock(), id, |screen, _| screen.plain_text()).unwrap_or_default()
    }

    #[tokio::test]
    async fn a_recovery_by_hand_gives_up_no_file_until_its_program_runs() {
        for show in [true, false] {
            for planned in [true, false] {
                let (core, root) = restoring_core();
                let id = kept(&core, "old");
                if planned {
                    core.save_screen(id, &mut core.lock())
                } else {
                    save(&core, id)
                }
                waits(&core, id);
                claim(&core, id, show);
                assert_eq!(shown(&core, id).contains("old"), show);
                core.lock().output_seq.insert(id, 1);
                assert!(core.capture(id).is_none(), "the start may still fail");
                core.live_screens_round(true).await;
                core.sweep_live_screens();
                core.spawn_failed(&mut core.lock(), id);
                assert_eq!((shown(&core, id).as_str(), files(&core)), ("old", 1));

                claim(&core, id, show);
                core.spawn_result(&mut core.lock(), "fake", id, Ok(1));
                // Read from the file it stays, for a power loss before the next save.
                assert_eq!(files(&core), usize::from(!planned));
                core.lock().screens.remove(&id);
                assert_eq!(shown(&core, id).contains("old"), show && !planned);
                core.live_screens_round(true).await;
                assert_eq!(files(&core), usize::from(show && !planned), "one left out is removed");
                end(core, root);
            }
        }
    }

    #[tokio::test]
    async fn a_screen_only_in_memory_comes_back_when_a_recovery_fails() {
        let (core, root) = restoring_core();
        let id = kept(&core, "old");
        waits(&core, id);
        let mut screen = Screen::new(40, 5, 0);
        screen.write(b"tried");
        core.lock().screens.insert(id, screen);
        for show in [false, true] {
            claim(&core, id, show);
            assert_eq!(shown(&core, id).contains("tried"), show);
            core.spawn_failed(&mut core.lock(), id);
            assert_eq!(shown(&core, id), "tried");
        }
        assert!(core.lock().set_aside.is_empty());
        core.shutdown().await.unwrap();
        core.lock().screens.clear();
        assert_eq!(shown(&core, id), "tried", "a stop saves it");
        end(core, root);
    }

    #[test]
    fn a_screen_that_became_invalid_during_a_recovery_stays_so_when_that_fails() {
        let (core, root) = restoring_core();
        let id = kept(&core, "secret");
        save(&core, id);
        waits(&core, id);
        claim(&core, id, false);
        core.forget_live_screen(&mut core.lock(), id);
        core.spawn_failed(&mut core.lock(), id);
        assert_eq!(lost(&core, id), None);
        end(core, root);
    }

    #[test]
    fn a_screen_is_saved_only_when_it_is_new_small_enough_and_not_being_scrolled() {
        let (core, root) = restoring_core();
        let id = kept(&core, "text");
        core.lock().stitching.insert(id);
        assert!(core.capture(id).is_none(), "a read scrolls it");
        core.lock().stitching.remove(&id);
        save(&core, id);
        assert!(core.capture(id).is_none(), "nothing new");
        prints(&core, id, "more");
        assert!(core.capture(id).is_some());

        let mut big = Screen::new(200, 50, 300 << 20);
        while big.memory() <= MAX_MEMORY {
            big.write("a line\r\n".repeat(10_000).as_bytes());
        }
        core.lock().screens.insert(id, big);
        assert!(core.capture(id).is_none(), "it would hold the lock for too long");
        assert!(!core.live_screen_path(id).exists(), "what it showed long ago is no help");
        end(core, root);
    }
}
