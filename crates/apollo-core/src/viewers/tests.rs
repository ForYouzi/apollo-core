use super::*;
use std::cell::Cell;

thread_local! {
    pub(super) static PAINTS: Cell<usize> = const { Cell::new(0) };
}

#[test]
fn resize_drags_serialize_no_paints() {
    let root = crate::test_tmp().join(format!("apc-resize-{}", crate::platform::random_hex()));
    let paths = crate::paths::Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, crate::api::CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
    let id = {
        let mut st = core.lock();
        let id = st
            .reg
            .create(
                crate::terminals::NewTerminal { argv: vec!["sh".into()], cols: 80, rows: 24, ..Default::default() },
                0,
            )
            .unwrap();
        st.screens.insert(id, ghostty_vt::Terminal::new(80, 24, 1 << 20));
        id
    };
    let leader = Arc::new(Conn::default());
    let request = |observe| AttachRequest {
        caller: None,
        observe,
        size_control: true,
        snapshot: false,
        history: 0,
        size: (80, 24),
        display: Display::default(),
        resumed: false,
        input_id: None,
    };
    let (channel, _) = core.attach(&leader, id, request(false)).unwrap();
    core.attach(&Arc::new(Conn::default()), id, request(true)).unwrap();
    PAINTS.set(0);
    for cols in 81..100 {
        core.viewer_resize(&leader, channel, cols, 24);
    }
    assert_eq!(PAINTS.get(), 0, "who follows the grid needs no paint");
    drop(core);
    std::fs::remove_dir_all(root).unwrap();
}

/// A core with one terminal, whose program is this test.
struct Rig {
    core: Arc<Core>,
    id: u32,
    holder: std::sync::mpsc::Receiver<Vec<u8>>,
    /// Last, so that the core has written its last file when it goes.
    _root: Root,
}

struct Root(std::path::PathBuf);

/// A viewer that renders what it is sent, as far as it gave credit.
struct Screen {
    conn: Arc<Conn>,
    channel: u32,
    vt: ghostty_vt::Terminal,
    raw: String,
    snapshot: Vec<u8>,
    closed: bool,
    /// Frames that reached it and wait for `reads`.
    unread: std::cell::RefCell<Vec<Vec<u8>>>,
}

const QUERY: &str = "\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\";
const OK: &str = "\x1b_Gi=31;OK\x1b\\";
const DA1: &str = "\x1b[?62;22c";

impl Rig {
    fn new() -> Rig {
        let root = crate::test_tmp().join(format!("apc-view-{}", crate::platform::random_hex()));
        let paths = crate::paths::Paths {
            socket: root.join("core.sock"),
            holder_socket: root.join("holder.sock"),
            state: root.clone(),
            config: root.join("config.toml"),
        };
        paths.create_dirs().unwrap();
        let core = Core::start(paths, crate::api::CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
        let (link, holder) = crate::runtime::Link::fake("fake");
        let id = {
            let mut st = core.lock();
            let new =
                crate::terminals::NewTerminal { argv: vec!["sh".into()], cols: 80, rows: 24, ..Default::default() };
            let id = st.reg.create(new, 0).unwrap();
            st.reg.terminals.get_mut(&id).unwrap().holder = Some("fake".into());
            st.screens.insert(id, ghostty_vt::Terminal::new(80, 24, 1 << 20));
            st.holders.push(link);
            id
        };
        Rig { core, id, holder, _root: Root(root) }
    }

    fn attach(&self, graphics: bool, snapshot: bool) -> Screen {
        self.attach_as(graphics, snapshot, false)
    }

    fn attach_as(&self, graphics: bool, snapshot: bool, resumed: bool) -> Screen {
        let conn = Arc::new(Conn::default());
        let display = Display { graphics: graphics.then_some(true), ..Default::default() };
        let request = AttachRequest {
            caller: None,
            observe: false,
            size_control: true,
            snapshot,
            history: 0,
            size: (80, 24),
            display,
            resumed,
            input_id: None,
        };
        let (channel, _) = self.core.attach(&conn, self.id, request).unwrap();
        conn.with(|out| out.resume(channel));
        let vt = ghostty_vt::Terminal::new(80, 24, 1 << 20);
        let mut screen = Screen {
            conn,
            channel,
            vt,
            raw: String::new(),
            snapshot: Vec::new(),
            closed: false,
            unread: Default::default(),
        };
        screen.reads();
        screen
    }

    fn prints(&self, bytes: impl AsRef<[u8]>) {
        self.core.output(&mut self.core.lock(), self.id, bytes.as_ref());
    }

    fn answers(&self, from: &Screen, bytes: &str) {
        from.receives();
        self.core.viewer_input(&from.conn, from.channel, bytes.as_bytes(), true);
    }

    fn types(&self, from: &Screen, bytes: &str) {
        from.receives();
        self.core.viewer_input(&from.conn, from.channel, bytes.as_bytes(), false);
    }

    /// What the program was given since the last look.
    fn input(&self) -> String {
        let frames: Vec<_> = self.holder.try_iter().filter(|f| f[0] == proto::INPUT).collect();
        String::from_utf8(frames.iter().flat_map(|f| f[9..].to_vec()).collect()).unwrap()
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Screen {
    /// Everything its credit lets through, without giving more.
    fn receives(&self) {
        while let Some(frame) = { self.conn.outbox().next_frame() } {
            self.unread.borrow_mut().push(frame);
        }
    }

    fn reads(&mut self) {
        self.raw.clear();
        self.receives();
        for frame in self.unread.take() {
            let payload = &frame[wire::HEADER..];
            match frame[4] {
                wire::DATA => {
                    self.raw.push_str(&String::from_utf8_lossy(payload));
                    self.vt.write(payload);
                }
                wire::SNAPSHOT => {
                    self.snapshot.extend(payload);
                    let length = u32::from_le_bytes(self.snapshot[..4].try_into().unwrap()) as usize;
                    if self.snapshot.len() == length + 4 {
                        self.vt = ghostty_vt::Terminal::restore(&self.snapshot[4..], 1 << 20).unwrap();
                        self.snapshot.clear();
                    }
                }
                wire::CLOSE => self.closed = true,
                _ => {}
            }
        }
    }

    fn gives_credit(&mut self) {
        self.conn.with(|out| out.credit(self.channel, 1 << 30));
        self.reads();
    }
}

#[test]
fn an_answer_is_whole_when_its_query_came_in_two_reads() {
    for viewer in [false, true] {
        let rig = Rig::new();
        let viewer = viewer.then(|| rig.attach(true, false));
        rig.input();
        rig.prints("\x1b[6n\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AA");
        assert_eq!(rig.input(), "\x1b[1;1R");
        rig.prints("AA\x1b\\\x1b[c");
        if let Some(viewer) = &viewer {
            assert_eq!(rig.input(), "", "DA1 waits");
            rig.answers(viewer, OK);
        }
        assert_eq!(rig.input(), format!("{OK}{DA1}"));
    }
}

#[test]
fn an_upload_in_pieces_gets_one_answer_before_the_replies_behind_it() {
    let rig = Rig::new();
    let (first, second) = (rig.attach(true, false), rig.attach(true, true));
    rig.input();
    // Only the first piece names the image. It says OK, or the number it asked for.
    for (name, answer) in [("i=7,p=2", "\x1b_Gi=7,p=2;OK\x1b\\"), ("I=5", "\x1b_Gi=90,I=5;OK\x1b\\")] {
        rig.prints(format!("\x1b_Ga=T,{name},f=24,s=1,v=3,m=1;AAAA\x1b\\"));
        rig.prints("\x1b_Gm=1;AAAA\x1b\\");
        rig.prints("\x1b_Gm=0;AAAA\x1b\\\x1b[c");
        assert_eq!(rig.input(), "", "{name}: DA1 waits");
        rig.answers(&second, answer);
        rig.answers(&first, answer);
        assert_eq!(rig.input(), format!("{answer}{DA1}"), "{name}");
    }
}

#[test]
fn an_answer_counts_only_from_a_viewer_that_shows_images() {
    let rig = Rig::new();
    let (shows, other) = (rig.attach(true, false), rig.attach(false, false));
    rig.input();
    rig.prints(format!("{QUERY}\x1b[c"));
    rig.answers(&other, "\x1b_Gi=31;ENOTSUP:no\x1b\\");
    assert_eq!(rig.input(), "");
    rig.answers(&shows, OK);
    assert_eq!(rig.input(), format!("{OK}{DA1}"));
    // A probe of a feature may stay without an answer; it must not take the next one.
    rig.prints("\x1b_Ga=q,i=31,e=T,U=1\x1b\\");
    rig.prints(format!("{QUERY}\x1b[c"));
    rig.answers(&shows, OK);
    assert_eq!(rig.input(), format!("{OK}{DA1}"));
}

#[test]
fn core_answers_when_the_only_viewer_could_not_see_the_image() {
    let rig = Rig::new();
    // In the middle of a sequence too long to replay.
    rig.prints(format!("\x1b_Ga=T,i=31,f=24,s=160,v=200;{}", "A".repeat(100_000)));
    let mut viewer = rig.attach(true, true);
    rig.input();
    rig.prints(format!("{}\x1b\\\x1b[c{QUERY}", "A".repeat(28_000)));
    // The first image came with the paint; the query behind it is the viewer's.
    assert_eq!(rig.input(), format!("{OK}{DA1}"));
    viewer.gives_credit();
    assert_eq!(viewer.vt.images(false).len(), 1);
    rig.answers(&viewer, OK);
    assert_eq!(rig.input(), OK);

    // While a read scrolls the program, viewers see nothing of it.
    rig.core.lock().stitching.insert(rig.id);
    rig.prints(format!("{QUERY}\x1b[c"));
    assert_eq!(rig.input(), format!("{OK}{DA1}"));
    rig.core.lock().stitching.clear();
    viewer.reads();
    rig.answers(&viewer, OK);
    assert_eq!(rig.input(), OK, "nobody asked it, so this is typing");
}

#[test]
fn core_answers_what_a_slow_viewer_never_gets_to_see() {
    let rig = Rig::new();
    let mut slow = rig.attach(true, false);
    rig.input();
    rig.prints(format!("{QUERY}\x1b[c"));
    slow.reads(); // this one it saw
    rig.prints("x".repeat(wire::WINDOW));
    rig.prints(format!("{QUERY}\x1b[c"));
    assert_eq!(rig.input(), "");
    for _ in 0..5 {
        rig.prints("x".repeat(1 << 20));
    }
    assert_eq!(rig.input(), "", "in order: the one it saw comes first");
    rig.answers(&slow, OK);
    assert_eq!(rig.input(), format!("{OK}{DA1}{OK}{DA1}"));
    // Nothing is left over that would take the answer to a later query.
    slow.gives_credit();
    rig.prints(format!("{QUERY}\x1b[c"));
    assert_eq!(rig.input(), "");
    rig.answers(&slow, "\x1b_Gi=31;EPERM:mine\x1b\\");
    assert_eq!(rig.input(), format!("\x1b_Gi=31;EPERM:mine\x1b\\{DA1}"));
}

#[tokio::test(start_paused = true)]
async fn core_answers_for_a_viewer_that_leaves_or_stays_silent() {
    let rig = Rig::new();
    let (silent, leaves) = (rig.attach(true, false), rig.attach(true, false));
    let timer = tokio::spawn(rig.core.clone().expire_image_answers());
    rig.input();
    rig.prints(format!("{QUERY}\x1b[c"));
    rig.core.detach(&leaves.conn, None);
    assert_eq!(rig.input(), "", "the other can still answer");
    tokio::task::yield_now().await;
    tokio::time::advance(image_answer_wait() + std::time::Duration::from_millis(1)).await;
    tokio::task::yield_now().await;
    assert_eq!(rig.input(), format!("{OK}{DA1}"));
    rig.answers(&silent, OK);
    assert_eq!(rig.input(), "", "too late: it has its answer");
    rig.prints(format!("{QUERY}\x1b[c"));
    rig.core.detach(&silent.conn, None);
    assert_eq!(rig.input(), format!("{OK}{DA1}"));
    timer.abort();
}

const PROBE: &str = "\x1b_Ga=q,i=31,e=T,U=1\x1b\\";
const NO: &str = "\x1b_Gi=31;EINVAL:no\x1b\\";

/// Lets a timer that is due run.
async fn pass(time: std::time::Duration) {
    tokio::task::yield_now().await;
    tokio::time::advance(time + std::time::Duration::from_millis(1)).await;
    tokio::task::yield_now().await;
}

#[tokio::test(start_paused = true)]
async fn a_feature_probe_is_answered_in_its_place_or_not_at_all() {
    let rig = Rig::new();
    let timer = tokio::spawn(rig.core.clone().expire_image_answers());
    rig.prints(format!("{PROBE}\x1b[c"));
    assert_eq!(rig.input(), DA1, "core can't say what a viewer could do");
    let viewer = rig.attach(true, false);
    rig.input();
    rig.prints(format!("{PROBE}\x1b[c"));
    assert_eq!(rig.input(), "", "DA1 waits");
    rig.answers(&viewer, NO);
    assert_eq!(rig.input(), format!("{NO}{DA1}"));
    // Silence is an answer too: what comes later is too late.
    rig.prints(format!("{PROBE}\x1b[c"));
    pass(image_answer_wait()).await;
    assert_eq!(rig.input(), DA1);
    rig.answers(&viewer, NO);
    assert_eq!(rig.input(), "", "it would come behind DA1");
    rig.prints(PROBE);
    rig.answers(&viewer, NO);
    assert_eq!(rig.input(), NO);
    rig.prints(PROBE);
    pass(image_answer_wait()).await;
    rig.answers(&viewer, NO);
    assert_eq!(rig.input(), "", "too late, with nothing behind it as well");
    // An ordinary query with the same id: two answers are for both, one is for the query.
    rig.prints(format!("{PROBE}{QUERY}\x1b[c"));
    rig.answers(&viewer, &format!("{NO}{OK}"));
    assert_eq!(rig.input(), format!("{NO}{OK}{DA1}"));
    rig.prints(format!("{PROBE}{QUERY}\x1b[c"));
    rig.answers(&viewer, OK);
    assert_eq!(rig.input(), format!("{OK}{DA1}"));
    // One behind a query has its time too, whatever else happens.
    let second = |text: &str| text.replace("31", "32");
    rig.prints(format!("{QUERY}{}\x1b[c", second(PROBE)));
    rig.answers(&viewer, OK);
    assert_eq!(rig.input(), OK);
    pass(image_answer_wait()).await;
    assert_eq!(rig.input(), DA1);
    rig.prints(format!("{QUERY}{}", second(PROBE)));
    rig.answers(&viewer, OK);
    assert_eq!(rig.input(), OK);
    rig.prints("\x1b[c\x1b[6n");
    rig.types(&viewer, "x");
    assert_eq!(rig.input(), "\x1b[1;1Rx");
    rig.answers(&viewer, &second(NO));
    assert_eq!(rig.input(), format!("{}{DA1}", second(NO)));
    // An error that an upload with q=1 has to tell doesn't hold anything up.
    let upload = "\x1b_Ga=T,i=31,q=1,f=24,s=1,v=1;AAAA\x1b\\";
    rig.prints(format!("{upload}\x1b[c"));
    assert_eq!(rig.input(), DA1);
    rig.answers(&viewer, NO);
    assert_eq!(rig.input(), "", "too late");
    rig.prints(upload);
    rig.answers(&viewer, NO);
    assert_eq!(rig.input(), NO);
    timer.abort();
}

#[tokio::test(start_paused = true)]
async fn an_answer_is_for_the_oldest_query_that_has_none() {
    let rig = Rig::new();
    let viewer = rig.attach(true, false);
    let timer = tokio::spawn(rig.core.clone().expire_image_answers());
    rig.input();
    let mine = "\x1b_Gi=31;EPERM:mine\x1b\\";
    for answers in [mine.to_string(), format!("{NO}{mine}")] {
        rig.prints(format!("{QUERY}\x1b[c"));
        pass(image_answer_wait()).await;
        assert_eq!(rig.input(), format!("{OK}{DA1}"), "core's");
        rig.prints(format!("{QUERY}\x1b[c"));
        // One answer is for the query that is open. Of two, the first is the late one.
        rig.answers(&viewer, &answers);
        assert_eq!(rig.input(), format!("{mine}{DA1}"));
        rig.answers(&viewer, mine);
        assert_eq!(rig.input(), if answers == mine { "" } else { mine }, "nothing is expected of it any more");
    }
    rig.prints(format!("{QUERY}{QUERY}\x1b[c"));
    rig.answers(&viewer, NO);
    assert_eq!(rig.input(), NO);
    rig.answers(&viewer, mine);
    assert_eq!(rig.input(), format!("{mine}{DA1}"));
    timer.abort();
}

#[test]
fn a_viewer_that_comes_back_answers_nothing_twice() {
    let rig = Rig::new();
    let before = rig.attach(true, false);
    rig.input();
    rig.prints(format!("{QUERY}\x1b[c"));
    // The line to it is lost, so core answers; its own answer comes over the next line.
    rig.core.detach(&before.conn, None);
    assert_eq!(rig.input(), format!("{OK}{DA1}"));
    let back = rig.attach_as(true, false, true);
    rig.input();
    rig.answers(&back, OK);
    assert_eq!(rig.input(), "");
    rig.prints(format!("{QUERY}\x1b[c"));
    rig.answers(&back, NO);
    assert_eq!(rig.input(), format!("{NO}{DA1}"));
}

#[test]
fn typing_goes_between_the_parts_of_an_answer_without_touching_it() {
    let rig = Rig::new();
    let viewer = rig.attach(true, false);
    for cut in 1..OK.len() {
        rig.prints(format!("{QUERY}\x1b[c"));
        rig.input();
        rig.answers(&viewer, &OK[..cut]);
        assert_eq!(rig.input(), "");
        rig.types(&viewer, "x\x1b[A");
        assert_eq!(rig.input(), "x\x1b[A", "typing never waits");
        rig.answers(&viewer, &OK[cut..]);
        assert_eq!(rig.input(), format!("{OK}{DA1}"), "cut at {cut}");
    }
}

#[tokio::test(start_paused = true)]
async fn no_number_of_unanswered_queries_makes_core_answer_one_twice() {
    for same in [false, true] {
        let rig = Rig::new();
        let viewer = rig.attach(true, false);
        let timer = tokio::spawn(rig.core.clone().expire_image_answers());
        let ids: Vec<_> = (1..=5000).map(|n| if same { 31 } else { n }).collect();
        for ids in ids.chunks(500) {
            rig.prints(ids.iter().map(|id| format!("\x1b_Gi={id},s=1,v=1,a=q,f=24;AAAA\x1b\\")).collect::<String>());
        }
        pass(image_answer_wait()).await;
        pass(image_answer_wait()).await;
        let answers: String = ids.iter().map(|id| format!("\x1b_Gi={id};OK\x1b\\")).collect();
        assert!(rig.input() == answers, "each once and in order");
        for ids in ids.chunks(500) {
            rig.answers(&viewer, &ids.iter().map(|id| format!("\x1b_Gi={id};OK\x1b\\")).collect::<String>());
        }
        let input = rig.input();
        assert!(input.is_empty(), "the same id: {same}: {} more", input.matches("OK").count());
        // The next one is answered as ever.
        rig.prints(format!("{QUERY}\x1b[c"));
        rig.answers(&viewer, &format!("{NO}{OK}"));
        assert_eq!(rig.input(), format!("{NO}{DA1}"));
        timer.abort();
    }
}

#[test]
fn an_answer_waits_for_the_ones_before_it_and_shows_which_will_not_come() {
    let rig = Rig::new();
    let first = rig.attach(true, false);
    rig.input();
    let second = |answer: &str| answer.replace("31", "32");
    let (query, mine) = (second(QUERY), second(NO));
    // A viewer answers in order: this one has nothing to say to the first query.
    rig.prints(format!("{QUERY}\x1b[c{query}\x1b[c"));
    assert_eq!(rig.input(), "");
    rig.answers(&first, &mine);
    assert_eq!(rig.input(), format!("{OK}{DA1}{mine}{DA1}"));
    rig.prints(format!("{QUERY}\x1b[c{query}\x1b[5n"));
    rig.answers(&first, &mine);
    assert_eq!(rig.input(), format!("{OK}{DA1}{mine}\x1b[0n"));
    rig.answers(&first, OK);
    assert_eq!(rig.input(), "", "it had one");
    // Another viewer can still answer it.
    let other = rig.attach(true, false);
    rig.input();
    rig.prints(format!("{QUERY}\x1b[c{query}\x1b[c"));
    rig.answers(&first, &mine);
    assert_eq!(rig.input(), "");
    rig.answers(&other, NO);
    assert_eq!(rig.input(), format!("{NO}{DA1}{mine}{DA1}"));
    rig.answers(&other, &second(OK));
    assert_eq!(rig.input(), "", "the other one's came first");
    // Until it goes past that query as well.
    rig.prints(format!("{QUERY}\x1b[c{query}\x1b[c"));
    rig.answers(&first, &mine);
    assert_eq!(rig.input(), "");
    rig.answers(&other, &second(OK));
    assert_eq!(rig.input(), format!("{OK}{DA1}{mine}{DA1}"));
}

#[test]
fn what_comes_between_two_answers_stays_there() {
    let rig = Rig::new();
    let viewer = rig.attach(true, false);
    rig.input();
    let second = |text: &str| text.replace("31", "32");
    let name = "\x1bP1+r544e=78\x1b\\";
    for (typed, [a, b, c]) in [(true, ["a", "b", "c"]), (false, [name; 3])] {
        rig.prints(format!("{QUERY}{}\x1b[c", second(QUERY)));
        let frame = format!("{a}{OK}{b}{}{c}", second(OK));
        if typed {
            rig.types(&viewer, &frame)
        } else {
            rig.answers(&viewer, &frame)
        }
        assert_eq!(rig.input(), format!("{a}{OK}{b}{}{DA1}{c}", second(OK)));
    }
}

#[tokio::test(start_paused = true)]
async fn an_answer_is_for_no_query_that_came_after_its_start() {
    let rig = Rig::new();
    let viewer = rig.attach(true, false);
    let timer = tokio::spawn(rig.core.clone().expire_image_answers());
    rig.input();
    for cut in 1..OK.len() {
        rig.prints(format!("{QUERY}\x1b[c"));
        pass(image_answer_wait()).await;
        assert_eq!(rig.input(), format!("{OK}{DA1}"));
        rig.answers(&viewer, &OK[..cut]);
        rig.prints(format!("{QUERY}\x1b[c"));
        rig.answers(&viewer, &OK[cut..]);
        assert_eq!(rig.input(), "", "cut at {cut}");
        rig.answers(&viewer, NO);
        assert_eq!(rig.input(), format!("{NO}{DA1}"), "cut at {cut}");
    }
    timer.abort();
}

#[tokio::test(start_paused = true)]
async fn an_answer_is_for_no_query_that_the_viewer_has_not_got_yet() {
    let rig = Rig::new();
    let mut viewer = rig.attach(true, false);
    let timer = tokio::spawn(rig.core.clone().expire_image_answers());
    rig.input();
    rig.prints(format!("{QUERY}\x1b[c"));
    viewer.reads();
    pass(image_answer_wait()).await;
    assert_eq!(rig.input(), format!("{OK}{DA1}"));
    // No credit is left for the second one.
    rig.prints("x".repeat(wire::WINDOW));
    rig.prints(format!("{QUERY}\x1b[c"));
    rig.answers(&viewer, OK);
    assert_eq!(rig.input(), "", "that was for the first");
    viewer.gives_credit();
    rig.answers(&viewer, NO);
    assert_eq!(rig.input(), format!("{NO}{DA1}"));
    timer.abort();
}

#[test]
fn the_rest_of_an_answer_comes_over_a_new_line_in_any_pieces_and_is_dropped() {
    for (rest, frames) in [(&OK[1..], 1), ("K\x1b\\", 1), ("\x1b\\", 1), (&"x".repeat(4000), 700)] {
        let rig = Rig::new();
        let back = rig.attach_as(true, false, true);
        rig.input();
        rig.prints(format!("{QUERY}\x1b[c"));
        let end = if rest.ends_with('\\') { "" } else { "\x1b\\" };
        for frame in format!("{rest}{end}").as_bytes().chunks(frames) {
            rig.answers(&back, std::str::from_utf8(frame).unwrap());
            assert_eq!(rig.input(), "", "{rest:?}");
        }
        rig.answers(&back, NO);
        assert_eq!(rig.input(), format!("{NO}{DA1}"), "{rest:?}");
    }
    // What has no end isn't one.
    let rig = Rig::new();
    let back = rig.attach_as(true, false, true);
    rig.input();
    rig.answers(&back, &"x".repeat(5000));
    assert_eq!(rig.input().len(), 5000 - 4096);
}

#[test]
fn the_rest_of_an_answer_over_a_new_line_is_dropped() {
    for cut in 1..OK.len() {
        let rig = Rig::new();
        let before = rig.attach(true, false);
        rig.input();
        rig.prints(format!("{QUERY}\x1b[c"));
        rig.answers(&before, &OK[..cut]);
        rig.core.detach(&before.conn, None);
        assert_eq!(rig.input(), format!("{OK}{DA1}"));
        let back = rig.attach_as(true, false, true);
        rig.prints(format!("{QUERY}\x1b[c"));
        rig.answers(&back, &format!("{}{NO}", &OK[cut..]));
        assert_eq!(rig.input(), format!("{NO}{DA1}"), "cut at {cut}");
    }
}

#[test]
fn an_answer_with_a_long_error_is_like_any_other() {
    let rig = Rig::new();
    let viewer = rig.attach(true, false);
    rig.input();
    for length in [600, 4000] {
        let long = format!("\x1b_Gi=31;EINVAL:{}\x1b\\", "x".repeat(length));
        rig.prints(format!("{QUERY}\x1b[c"));
        for cut in [500, 550] {
            assert_eq!(rig.input(), "");
            rig.answers(&viewer, if cut == 500 { &long[..500] } else { &long[500..550] });
            rig.types(&viewer, "key");
            assert_eq!(rig.input(), "key");
        }
        rig.answers(&viewer, &long[550..]);
        assert_eq!(rig.input(), format!("{long}{DA1}"));
    }
    rig.core.detach(&viewer.conn, None);
    let back = rig.attach_as(true, false, true);
    rig.input();
    rig.answers(&back, &format!("\x1b_Gi=31;EINVAL:{}\x1b\\", "x".repeat(4000)));
    assert_eq!(rig.input(), "", "nor does it come twice");
}

#[test]
fn an_answer_that_names_a_placement_is_for_the_command_that_did() {
    let rig = Rig::new();
    let viewer = rig.attach(true, false);
    rig.input();
    let placed = "\x1b_Gi=31,p=2;EPERM:mine\x1b\\";
    rig.prints(format!("{QUERY}\x1b_Ga=p,i=31,p=2\x1b\\\x1b[c"));
    rig.answers(&viewer, placed);
    assert_eq!(rig.input(), format!("{OK}{placed}{DA1}"));
}

#[test]
fn replies_keep_their_order_while_an_agent_types() {
    let rig = Rig::new();
    rig.core.lock().gates.entry(rig.id).or_default().set_busy(true);
    let query = QUERY.replace("31", "32");
    rig.prints(format!("{QUERY}\x1b[c"));
    rig.prints(format!("{query}\x1b[c"));
    rig.prints("\x1b[c\x1b[5n");
    let mut input = rig.input();
    let held = rig.core.lock().gates.get_mut(&rig.id).unwrap().set_busy(false);
    input.push_str(std::str::from_utf8(&held).unwrap());
    assert_eq!(input, format!("{OK}{DA1}{}{DA1}{DA1}\x1b[0n", OK.replace("31", "32")));
}

#[test]
fn typing_that_waits_for_an_agents_input_is_confirmed_when_it_goes_in() {
    let rig = Rig::new();
    let conn = Arc::new(Conn::default());
    let attach = || {
        let request = AttachRequest {
            caller: None,
            observe: false,
            size_control: false,
            snapshot: false,
            history: 0,
            size: (80, 24),
            display: Display::default(),
            resumed: false,
            input_id: Some("a view".into()),
        };
        rig.core.attach(&conn, rig.id, request).unwrap()
    };
    let confirmed = || {
        let frames = std::iter::from_fn(|| conn.outbox().next_frame());
        let credits = frames.filter(|frame| frame[4] == wire::CREDIT);
        credits.map(|frame| u32::from_le_bytes(frame[wire::HEADER..].try_into().unwrap())).sum::<u32>()
    };
    let (channel, received) = attach();
    assert_eq!(received, Some(0));
    rig.core.viewer_input(&conn, channel, b"ab", false);
    assert_eq!(confirmed(), 2);
    rig.core.lock().gates.entry(rig.id).or_default().set_busy(true);
    rig.core.viewer_input(&conn, channel, b"cde", false);
    assert_eq!(confirmed(), 0, "a crash now would lose it");
    assert_eq!(attach().1, Some(5), "who comes back must not send it again");
    assert_eq!(rig.core.lock().release(rig.id), b"cde");
    let given: Vec<_> = rig.holder.try_iter().filter(|frame| frame[0] == proto::TYPED).collect();
    let given: Vec<_> = given.iter().map(|frame| proto::read_typed(&frame[9..]).unwrap()).collect();
    assert_eq!(given, [(vec![("a view".into(), 2)], &b"ab"[..]), (vec![("a view".into(), 3)], &b"cde"[..])]);
    assert_eq!(attach().1, Some(5));
}

#[test]
fn an_image_without_a_place_can_still_get_one_on_a_later_viewer() {
    for snapshot in [false, true] {
        let rig = Rig::new();
        rig.prints("\x1b_Ga=t,i=6,f=24,s=1,v=1,q=2;AAAA\x1b\\\x1b_Ga=t,i=7,f=24,s=1,v=2,m=1,q=2;AAAA\x1b\\");
        let mut viewer = rig.attach(true, snapshot);
        rig.prints("\x1b_Gm=0;AAAA\x1b\\\x1b_Ga=p,i=7,c=4,r=3,q=2\x1b\\");
        rig.prints("\x1b_Ga=p,i=6,c=1,r=1,q=2\x1b\\");
        viewer.gives_credit();
        let at = |vt: &ghostty_vt::Terminal| {
            vt.images(false).iter().map(|i| (i.id, i.placements.clone())).collect::<std::collections::BTreeMap<_, _>>()
        };
        let core = rig.core.lock();
        assert_eq!(at(&viewer.vt).len(), 2, "snapshot: {snapshot}");
        assert_eq!(at(&viewer.vt), at(&core.screens[&rig.id]), "snapshot: {snapshot}");
    }
}

#[test]
fn a_viewer_that_missed_the_start_of_an_upload_is_painted_when_it_ends() {
    for snapshot in [false, true] {
        let rig = Rig::new();
        rig.prints("one\x1b_Ga=T,i=7,f=24,s=1,v=2,c=4,r=3,m=1,q=2;AAAA\x1b\\");
        let mut viewer = rig.attach(true, snapshot);
        assert!(viewer.vt.images(false).is_empty());
        rig.prints("\x1b_Gm=0;AAAA\x1b\\two");
        viewer.reads();
        rig.prints("three");
        viewer.reads();
        let st = rig.core.lock();
        assert_eq!(viewer.vt.plain_text(), st.screens[&rig.id].plain_text());
        let at = |vt: &ghostty_vt::Terminal| vt.images(false).iter().map(|i| i.placements.clone()).collect::<Vec<_>>();
        assert_eq!((at(&viewer.vt).len(), at(&viewer.vt)), (1, at(&st.screens[&rig.id])));
    }
}

#[test]
fn the_end_of_a_missed_upload_brings_its_image_and_every_line_behind_it() {
    let lines = |name: &str| (0..40).map(|n| format!("\r\n{name} {n}")).collect::<String>();
    // The image is 160 by 200 pixels in two pieces. The viewer comes between them, or inside
    // the first one, which is too long to replay.
    let first = format!("\x1b_Ga=T,i=7,f=24,s=160,v=200,c=4,r=3,m=1,q=2;{}", "A".repeat(100_000));
    for snapshot in [false, true] {
        for inside in [false, true] {
            let rig = Rig::new();
            rig.prints(format!("one{first}{}", if inside { "" } else { "\x1b\\" }));
            let mut viewer = rig.attach(true, snapshot);
            // The same read begins the next upload, and has more lines than fit on the screen.
            rig.prints(format!(
                "{}{}\x1b_Gm=0;{}\x1b\\{QUERY}{}\x1b_Ga=T,i=8,f=24,s=1,v=2,m=1,q=2;AAAA\x1b\\",
                if inside { "\x1b\\" } else { "" },
                lines("before"),
                "A".repeat(28_000),
                lines("after"),
            ));
            viewer.gives_credit();
            let what = format!("snapshot: {snapshot}, inside: {inside}");
            let ids = |vt: &ghostty_vt::Terminal| vt.images(false).iter().map(|i| i.id).collect::<Vec<_>>();
            assert_eq!(ids(&viewer.vt), [7], "{what}");
            rig.input();
            rig.answers(&viewer, OK);
            assert_eq!(rig.input(), OK, "{what}: it saw the query behind the image");
            rig.prints("\x1b_Gm=0;AAAA\x1b\\end");
            viewer.reads();
            let core = rig.core.lock();
            let at = |vt: &ghostty_vt::Terminal| {
                vt.images(false).iter().map(|i| (i.id, i.placements.clone())).collect::<Vec<_>>()
            };
            assert_eq!((ids(&viewer.vt), at(&viewer.vt)), (vec![7, 8], at(&core.screens[&rig.id])), "{what}");
            let ours = core.screens[&rig.id].plain_text();
            let theirs = viewer.vt.plain_text();
            // Without history in the first paint, it has what came since.
            let since = ours.find("before 0").unwrap();
            assert!(theirs.ends_with(&ours[since..]), "{what}: {theirs:?}");
        }
    }
}

#[test]
fn every_viewer_gets_the_last_screen_before_the_end() {
    let rig = Rig::new();
    let mut viewers = vec![rig.attach(false, false), rig.attach(true, true)];
    // One that skips the rest of a long sequence, and all while a read holds the output back.
    rig.prints(format!("\x1b_Gm=1;{}", "A".repeat(100_000)));
    viewers.push(rig.attach(false, false));
    rig.core.lock().stitching.insert(rig.id);
    rig.prints("\x1b\\last words");
    rig.core.record_finish(&mut rig.core.lock(), rig.id, proto::Exit { code: Some(0), signal: None }, "exited");
    for (n, viewer) in viewers.iter_mut().enumerate() {
        viewer.gives_credit();
        assert!(viewer.closed && viewer.vt.plain_text().contains("last words"), "viewer {n}");
    }
}

#[test]
fn a_paint_has_the_status_that_came_in_the_same_read() {
    let rig = Rig::new();
    let mut viewer = rig.attach(false, true);
    rig.prints("\x1b]7501;state=working\x1b\\");
    viewer.reads();
    rig.prints(vec![b'x'; wire::WINDOW]);
    viewer.reads();
    rig.prints(vec![b'x'; wire::MAX_PENDING - 4096]);
    rig.prints(format!("{}\x1b]7501;state=done\x1b\\", "x".repeat(8192)));
    viewer.vt.take_status_reports();
    viewer.gives_credit();
    let states: Vec<_> = viewer.vt.take_status_reports().iter().map(|r| r.state).collect();
    assert_eq!(states, ["done"]);
}

#[test]
fn a_snapshot_after_a_dropped_backlog_has_links_the_keyboard_and_the_unfinished_sequence() {
    for (cut, rest, title) in [("\x1b]2;cut", " title\x07after", "cut title"), ("price \u{20ac}\x1b[3", "1mafter", "")]
    {
        let rig = Rig::new();
        let mut viewer = rig.attach(false, true);
        rig.prints(vec![b'x'; wire::WINDOW]);
        viewer.reads();
        rig.prints("\x1b]8;;https://example.com/target\x1b\\link\x1b]8;;\x1b\\\r\n\x1b[>1u\x1b[>1u");
        PAINTS.set(0);
        rig.prints(format!("{}\r\n{cut}", "\x1b[m".repeat(wire::MAX_PENDING / 3 + 1)));
        assert_eq!(PAINTS.get(), 1, "its backlog was dropped");
        viewer.gives_credit();
        let find =
            |vt: &ghostty_vt::Terminal, what: &[u8]| vt.snapshot().unwrap().windows(what.len()).any(|w| w == what);
        assert!(find(&viewer.vt, b"https://example.com/target"));
        rig.prints(rest);
        viewer.reads();
        let ours = rig.core.lock().screens[&rig.id].plain_text();
        assert!(ours.ends_with("after"), "{:?}", &ours[ours.len() - 80..]);
        assert_eq!(viewer.vt.plain_text(), ours);
        assert_eq!(viewer.vt.title(), title);
        let escape = |vt: &ghostty_vt::Terminal| vt.encode_key(120, 0, "", 0);
        for level in [b"\x1b[27u".as_slice(), b"\x1b[27u", b"\x1b"] {
            assert_eq!(escape(&viewer.vt), level);
            viewer.vt.write(b"\x1b[<u");
        }
    }
}

#[test]
fn an_effect_comes_after_what_was_before_it_and_moves_nothing_else() {
    use crate::events::{Filter, Sink};
    let rig = Rig::new();
    let subscribe = |effects: bool| {
        let (tx, rx) = tokio::sync::mpsc::channel(crate::events::PLAIN_QUEUE);
        let filter = Filter { effects, ..Default::default() };
        rig.core.subscribe(&mut rig.core.lock(), filter, Sink::Plain { tx, behind: Default::default() });
        rx
    };
    let (mut with, mut without) = (subscribe(true), subscribe(false));
    let kinds = |rx: &mut tokio::sync::mpsc::Receiver<String>| -> Vec<String> {
        let lines = std::iter::from_fn(|| rx.try_recv().ok());
        let events = lines.map(|line| serde_json::from_str::<serde_json::Value>(&line).unwrap()["params"].clone());
        events.map(|e| e["data"]["kind"].as_str().or(e["type"].as_str()).unwrap().to_string()).collect()
    };
    let (working, done) = ("\x1b]7501;state=working\x07", "\x1b]7501;state=done\x07");
    for (said, plain, all) in [
        // A title is told after every status of the same read.
        (
            format!("\x1b]2;one\x07\x07{working}"),
            vec!["status", "title", "names"],
            vec!["status", "title", "names", "bell"],
        ),
        (
            format!("\x07\x1b]2;two\x07{done}"),
            vec!["status", "turn", "title", "names"],
            vec!["bell", "status", "turn", "title", "names"],
        ),
        (format!("\x1b]9;4;1;40\x07\x07{working}"), vec!["status", "progress"], vec!["status", "progress", "bell"]),
        (format!("{done}\x07{working}"), vec!["status", "turn", "status"], vec!["status", "turn", "bell", "status"]),
    ] {
        rig.prints(&said);
        assert_eq!(
            (kinds(&mut without), kinds(&mut with)),
            (
                plain.into_iter().map(String::from).collect::<Vec<_>>(),
                all.into_iter().map(String::from).collect::<Vec<_>>()
            ),
            "{said:?}"
        );
    }
}

#[test]
fn effects_are_what_a_program_does_now_and_big_ones_never_pile_up() {
    use crate::events::{Filter, Sink};
    let rig = Rig::new();
    let (tx, mut rx) = tokio::sync::mpsc::channel(crate::events::PLAIN_QUEUE);
    let behind = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut st = rig.core.lock();
    let filter = Filter { effects: true, ..Default::default() };
    rig.core.subscribe(&mut st, filter, Sink::Plain { tx, behind: behind.clone() });
    let mut said = |st: &mut State, bytes: &[u8]| -> Vec<serde_json::Value> {
        rig.core.output(st, rig.id, bytes);
        let lines = std::iter::from_fn(|| rx.try_recv().ok()).filter(|line| line.contains("effect"));
        lines.map(|line| serde_json::from_str::<serde_json::Value>(&line).unwrap()["params"]["data"].clone()).collect()
    };
    let bell = serde_json::json!({"kind": "bell"});
    // Replayed into it, as after a crash.
    st.screens.get_mut(&rig.id).unwrap().write(b"\x07\x1b]9;half ");
    assert_eq!(said(&mut st, b"done\x07\x07"), [serde_json::json!({"kind": "notify", "body": "half done"}), bell]);
    // A read scrolls it: a ring is an answer to that, the rest is not.
    st.stitching.insert(rig.id);
    assert_eq!(said(&mut st, b"\x07\x1b]9;done\x07"), [serde_json::json!({"kind": "notify", "body": "done"})]);
    st.stitching.clear();
    let many: Vec<_> = (0..20).flat_map(|_| said(&mut st, b"\x07")).collect();
    assert_eq!(many.len(), 7, "ten in this second");

    let record = serde_json::json!({});
    let clipboard = serde_json::json!({"kind": "clipboard", "data": "A".repeat(1 << 20)});
    for n in 0..17 {
        assert!(!behind.load(std::sync::atomic::Ordering::SeqCst), "{n}");
        rig.core.effect_event(&mut st, "t1", clipboard.clone(), &record);
    }
    assert!(behind.load(std::sync::atomic::Ordering::SeqCst), "it gets `missed`, not all of them");
}
