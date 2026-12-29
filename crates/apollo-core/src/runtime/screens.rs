//! What live kept terminals show, saved about once a minute for a loss nobody
//! sees coming (a power cut). Only a lost terminal's new shell ever shows it.

use super::*;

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
type Mark = [u8; 16];

fn mark(t: &crate::terminals::Terminal) -> Mark {
    (u128::from(t.created_ms) << 64 | u128::from(t.screen_epoch)).to_be_bytes()
}

struct Capture {
    mark: Mark,
    seq: Option<u64>,
    snapshot: Vec<u8>,
    held: Duration,
}

impl Core {
    /// Not `snapshot_path`: a planned restart writes that one, and it is used up when it is read.
    fn live_screen_path(&self, id: u32) -> PathBuf {
        self.paths.state.join("screens").join(format!("{}-live.snap", crate::terminals::address(id)))
    }

    pub async fn save_live_screens(self: Arc<Self>) {
        // What a power cut left half written.
        for file in std::fs::read_dir(self.paths.state.join("screens")).into_iter().flatten().flatten() {
            if file.file_name().to_str().is_some_and(|name| name.contains("-live.") && name.ends_with(".tmp")) {
                let _ = std::fs::remove_file(file.path());
            }
        }
        loop {
            tokio::select! {
                () = tokio::time::sleep(every()) => {}
                () = self.screens_due.notified() => {}
            }
            // While the config is being fixed, nothing changes.
            let Ok(settings) = crate::config::load(&self.paths.config) else { continue };
            let on = settings.restore_screen.unwrap_or(false);
            let kept: Vec<u32> = {
                let mut st = self.lock();
                let kept: Vec<u32> =
                    st.reg.terminals.values().filter(|t| t.is_live() && t.keep).map(|t| t.id()).collect();
                if !on {
                    kept.iter().for_each(|&id| self.discard_live_screen(&mut st, id));
                }
                kept
            };
            for id in kept.into_iter().filter(|_| on) {
                let core = self.clone();
                let save = move || {
                    let capture = core.capture(id)?;
                    let held = capture.held;
                    core.store_live_screen(id, capture);
                    Some(held)
                };
                if let Ok(Some(held)) = tokio::task::spawn_blocking(save).await {
                    tokio::time::sleep(held * PAUSE).await;
                }
            }
        }
    }

    /// The screen of a kept terminal that printed since it was saved.
    fn capture(&self, id: u32) -> Option<Capture> {
        let mut st = self.lock();
        let started = Instant::now();
        let seq = st.output_seq.get(&id).copied();
        // Until a recovered program runs, the screen before it is the one to have.
        let t = st.reg.terminals.get(&id).filter(|t| t.is_live() && t.keep && t.before.is_none())?;
        if st.live_screens.get(&id) == Some(&seq) || st.stitching.contains(&id) {
            return None;
        }
        let screen = st.screens.get(&id)?;
        if screen.memory() > MAX_MEMORY {
            // What it showed before it grew would pass for the last it showed.
            self.discard_live_screen(&mut st, id);
            return None;
        }
        let (mark, snapshot) = (mark(t), screen.snapshot()?);
        Some(Capture { mark, seq, snapshot, held: started.elapsed() })
    }

    fn store_live_screen(&self, id: u32, capture: Capture) {
        let path = self.live_screen_path(id);
        let tmp = path.with_extension(format!("{}.tmp", &platform::random_hex()[..8]));
        let written = platform::open_state_temp(&tmp).and_then(|mut file| {
            file.write_all(&capture.mark)?;
            file.write_all(&capture.snapshot)?;
            file.sync_all()
        });
        let mut st = self.lock();
        // Cleared, ended or not kept any more since: nobody may see it.
        let valid = st.reg.terminals.get(&id).is_some_and(|t| mark(t) == capture.mark);
        match written.and_then(|()| if valid { std::fs::rename(&tmp, &path) } else { std::fs::remove_file(&tmp) }) {
            Ok(()) if valid => drop(st.live_screens.insert(id, capture.seq)),
            Ok(()) => {}
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                let address = crate::terminals::address(id);
                let _ = writeln!(io::stderr(), "core: cannot save screen of {address}: {e}");
            }
        }
    }

    /// None saved until now ever comes back, nor one still being written, once the registry is saved:
    /// a power loss can undo the removal of a file, so the record says too what doesn't count.
    pub(crate) fn forget_live_screen(&self, st: &mut State, id: u32) {
        st.live_screens.remove(&id);
        if let Some(t) = st.reg.terminals.get_mut(&id) {
            t.screen_epoch += 1;
        }
        let _ = std::fs::remove_file(self.live_screen_path(id));
    }

    fn discard_live_screen(&self, st: &mut State, id: u32) {
        if self.live_screen_path(id).exists() {
            self.forget_live_screen(st, id);
            self.save(st);
        }
    }

    /// The last that is known of a lost kept terminal's screen, read once. What a planned
    /// restart or the loss itself saved is newer than what was saved while it ran.
    pub(crate) fn take_lost_screen(&self, st: &mut State, id: u32, history: usize) -> Option<Screen> {
        let live = if self.snapshot_path(id).exists() { None } else { std::fs::read(self.live_screen_path(id)).ok() };
        let live = live.filter(|file| st.reg.terminals.get(&id).is_some_and(|t| file.starts_with(&mark(t))));
        self.forget_live_screen(st, id);
        self.take_saved_screen(id, history).or_else(|| Screen::restore(&live?[size_of::<Mark>()..], history))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::tests::test_core;

    fn kept(core: &Core, shows: &str) -> u32 {
        let mut st = core.lock();
        let new = crate::terminals::NewTerminal { argv: vec!["sh".into()], keep: true, ..Default::default() };
        let id = st.reg.create(new, 7).unwrap();
        let mut screen = Screen::new(40, 5, 0);
        screen.write(shows.as_bytes());
        st.screens.insert(id, screen);
        id
    }

    fn save(core: &Core, id: u32) {
        core.store_live_screen(id, core.capture(id).expect("something new"));
        assert!(core.live_screen_path(id).exists());
    }

    fn lost(core: &Core, id: u32) -> Option<String> {
        let screen = core.take_lost_screen(&mut core.lock(), id, 0);
        screen.map(|screen| screen.plain_text())
    }

    fn files(core: &Core) -> usize {
        std::fs::read_dir(core.paths.state.join("screens")).unwrap().count()
    }

    #[test]
    fn an_older_live_screen_never_comes_back_after_a_newer_one() {
        let (core, root) = test_core();
        let id = kept(&core, "older");
        save(&core, id);
        core.lock().screens.get_mut(&id).unwrap().write(b" newer");
        {
            let st = core.lock();
            core.save_screen(id, &st.screens[&id]); // a planned restart
        }
        assert_eq!(lost(&core, id).as_deref(), Some("older newer"));
        assert_eq!(lost(&core, id), None, "both are used up");

        save(&core, id);
        assert_eq!(lost(&core, id).as_deref(), Some("older newer"));
        assert_eq!(lost(&core, id), None);
        drop(core);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_screen_that_became_invalid_never_comes_back_not_even_from_a_late_write_or_an_undone_removal() {
        let (core, root) = test_core();
        let id = kept(&core, "secret");
        // A write still on its way when it happens.
        let late = core.capture(id).unwrap();
        core.forget_live_screen(&mut core.lock(), id);
        core.store_live_screen(id, late);
        assert_eq!(files(&core), 0, "nor its temporary file");
        // A power loss can bring back a file whose removal had not reached the disk.
        save(&core, id);
        let undone = std::fs::read(core.live_screen_path(id)).unwrap();
        core.forget_live_screen(&mut core.lock(), id);
        std::fs::write(core.live_screen_path(id), &undone).unwrap();
        assert_eq!(lost(&core, id), None);
        // Nor does it show in another terminal that got the same address.
        save(&core, id);
        core.lock().reg.terminals.get_mut(&id).unwrap().created_ms += 1;
        assert_eq!(lost(&core, id), None);
        drop(core);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_old_screen_stays_until_a_recovered_program_runs_and_is_gone_then() {
        let (core, root) = test_core();
        let id = kept(&core, "old");
        save(&core, id);
        {
            let mut st = core.lock();
            core.save_screen(id, &st.screens[&id]);
            st.output_seq.insert(id, 1);
            let t = st.reg.terminals.get_mut(&id).unwrap();
            t.before = Some(Box::new(t.clone()));
            t.holder = Some("fake".into());
        }
        assert!(core.capture(id).is_none(), "the start may still fail");
        core.spawn_result(&mut core.lock(), "fake", id, Ok(1));
        assert!(core.capture(id).is_some());
        assert_eq!(files(&core), 0);
        drop(core);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_screen_is_saved_only_when_it_is_new_small_enough_and_not_being_scrolled() {
        let (core, root) = test_core();
        let id = kept(&core, "text");
        core.lock().stitching.insert(id);
        assert!(core.capture(id).is_none(), "a read scrolls it");
        core.lock().stitching.remove(&id);
        save(&core, id);
        assert!(core.capture(id).is_none(), "nothing new");
        core.lock().output_seq.insert(id, 1);
        assert!(core.capture(id).is_some());

        let mut big = Screen::new(200, 50, 300 << 20);
        while big.memory() <= MAX_MEMORY {
            big.write("a line\r\n".repeat(10_000).as_bytes());
        }
        core.lock().screens.insert(id, big);
        assert!(core.capture(id).is_none(), "it would hold the lock for too long");
        assert!(!core.live_screen_path(id).exists(), "what it showed long ago is no help");
        drop(core);
        std::fs::remove_dir_all(root).unwrap();
    }
}
