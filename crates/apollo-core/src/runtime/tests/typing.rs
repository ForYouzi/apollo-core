//! What reaches a program, and what is held back once another one is in front.

use super::*;
use crate::rpc::RpcError;
use std::sync::atomic::{AtomicI32, Ordering};

mod writing;

const AGENT: i32 = i32::MAX - 1;
const OTHER: i32 = i32::MAX - 2;

/// A terminal with an agent in front, under a holder that answers with `front`. Time is paused,
/// so a sleep here ends once everything else waits.
struct Rig {
    core: Arc<Core>,
    root: PathBuf,
    id: u32,
    front: Arc<AtomicI32>,
    /// The kinds of the frames for the holder, and what they carry.
    sent: Arc<Mutex<Vec<(u8, String)>>>,
    holder: tokio::task::JoinHandle<()>,
}

impl Rig {
    fn new(status: Option<&str>) -> Rig {
        let (core, root) = test_core();
        let (id, frames) = super::foreground::held_terminal(&core, std::process::id());
        {
            let mut st = core.lock();
            st.screens.insert(id, Screen::new(80, 24, 1 << 20));
            let t = st.reg.terminals.get_mut(&id).unwrap();
            t.created_ms = 0; // long settled
            t.reported = status.is_some();
            t.status = status.map(|state| serde_json::from_value(json!({"state": state})).unwrap());
        }
        let (front, sent) = (Arc::new(AtomicI32::new(AGENT)), Arc::new(Mutex::new(Vec::new())));
        let holder = tokio::spawn({
            let (core, front, sent) = (core.clone(), front.clone(), sent.clone());
            async move {
                loop {
                    for frame in frames.try_iter() {
                        sent.lock().unwrap().push((frame[0], String::from_utf8_lossy(&frame[9..]).into_owned()));
                        if frame[0] == proto::FOREGROUND {
                            let pgid = front.load(Ordering::SeqCst);
                            core.lock().foreground_is(id, proto::Foreground { pgid, members: vec![] });
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            }
        });
        Rig { core, root, id, front, sent, holder }
    }

    fn put_in_front(&self, group: i32) {
        self.front.store(group, Ordering::SeqCst);
    }

    fn typed(&self) -> Vec<String> {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .filter(|(kind, _)| *kind == proto::INPUT)
            .map(|(_, text)| text.clone())
            .collect()
    }

    fn looks(&self) -> usize {
        self.sent.lock().unwrap().iter().filter(|(kind, _)| *kind == proto::FOREGROUND).count()
    }

    async fn once_typed(&self, count: usize) {
        while self.typed().len() < count {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    /// Whoever types waits for its turn until this is dropped.
    async fn hold_turn(&self) -> tokio::sync::OwnedMutexGuard<()> {
        let queue = self.core.lock().queues.entry(self.id).or_default().clone();
        queue.lock_owned().await
    }

    fn send(&self, force: bool) -> tokio::task::JoinHandle<Result<crate::input::Sent, RpcError>> {
        let (core, id) = (self.core.clone(), self.id);
        tokio::spawn(async move { core.send(id, "text", force, None, None).await })
    }

    fn end(self) {
        self.holder.abort();
        let root = self.root;
        drop(self.core);
        let _ = std::fs::remove_dir_all(root);
    }
}

async fn a_moment() {
    tokio::time::sleep(Duration::from_millis(50)).await;
}

#[tokio::test(start_paused = true)]
async fn an_agent_in_front_gets_the_text_and_its_enter() {
    let rig = Rig::new(Some("idle"));
    let sent = rig.send(false).await.unwrap().unwrap();
    assert_eq!((sent.status.as_deref(), sent.started, sent.to_shell), (Some("idle"), Some(false), false));
    assert_eq!(rig.typed(), ["text", "\r"]);
    // It hands the terminal to a tool of its own when the call comes in, and has it back since.
    let turn = rig.hold_turn().await;
    let send = rig.send(false);
    a_moment().await;
    rig.put_in_front(std::process::id() as i32);
    drop(turn);
    send.await.unwrap().unwrap();
    assert_eq!(rig.typed().len(), 4);
    rig.end();
}

#[tokio::test(start_paused = true)]
async fn a_send_can_say_for_which_process_it_is() {
    for status in [Some("idle"), None] {
        let rig = Rig::new(status);
        for force in [false, true] {
            let refused = rig.core.send(rig.id, "text", force, None, Some(OTHER as u32)).await.err().unwrap();
            assert_eq!(refused.kind, "refused", "{refused:?}");
        }
        assert!(rig.typed().is_empty());
        rig.core.send(rig.id, "text", false, None, Some(AGENT as u32)).await.unwrap();
        rig.once_typed(2).await;
        assert_eq!(rig.typed(), ["text", "\r"]);
        rig.put_in_front(OTHER);
        assert!(rig.core.send(rig.id, "text", true, None, Some(AGENT as u32)).await.is_err());
        assert_eq!(rig.typed().len(), 2);
        rig.end();
    }
}

#[tokio::test(start_paused = true)]
async fn a_send_that_waits_is_for_the_program_it_was_meant_for() {
    let rig = Rig::new(Some("idle"));
    let turn = rig.hold_turn().await;
    let send = rig.send(false);
    a_moment().await;
    rig.put_in_front(OTHER);
    drop(turn);
    let refused = send.await.unwrap().err().expect("another program is in front");
    assert_eq!(refused.kind, "refused", "{refused:?}");
    assert!(refused.hint.contains("nothing was typed"), "{refused:?}");
    assert!(rig.typed().is_empty());
    // Forced, it is for whatever is there.
    rig.send(true).await.unwrap().unwrap();
    assert_eq!(rig.typed(), ["text", "\r"]);
    rig.end();
}

#[tokio::test(start_paused = true)]
async fn another_program_in_front_gets_no_enter() {
    let rig = Rig::new(Some("idle"));
    let send = rig.send(false);
    rig.once_typed(1).await;
    rig.put_in_front(OTHER);
    let refused = send.await.unwrap().err().expect("another program is in front");
    assert_eq!(refused.kind, "refused");
    assert!(refused.message.contains("Enter was not pressed"), "{refused:?}");
    assert_eq!(rig.typed(), ["text"]);
    rig.end();
}

#[tokio::test(start_paused = true)]
async fn a_program_without_a_status_is_typed_to_without_a_look() {
    let rig = Rig::new(None);
    let send = rig.send(false);
    rig.once_typed(1).await;
    rig.put_in_front(OTHER);
    assert_eq!(send.await.unwrap().unwrap().started, None);
    assert_eq!((rig.typed(), rig.looks()), (vec!["text".to_owned(), "\r".to_owned()], 0));
    rig.end();
}

#[tokio::test(start_paused = true)]
async fn a_send_that_fails_leaves_the_first_task_of_another_alone() {
    let rig = Rig::new(Some("idle"));
    let first_task = |rig: &Rig| rig.core.lock().reg.terminals[&rig.id].first_task_turn;
    let core = rig.core.clone();
    let id = rig.id;
    let own = tokio::spawn(async move { core.send_first_task(id, "task").await.map(drop) });
    rig.once_typed(1).await;
    assert_eq!(first_task(&rig), Some(0));
    rig.put_in_front(OTHER);
    assert_eq!(own.await.unwrap().unwrap_err().kind, "refused");
    assert_eq!(first_task(&rig), None, "it never got it");

    rig.put_in_front(AGENT);
    let send = rig.send(false);
    rig.once_typed(2).await;
    rig.core.lock().reg.terminals.get_mut(&id).unwrap().first_task_turn = Some(0);
    rig.put_in_front(OTHER);
    assert_eq!(send.await.unwrap().err().unwrap().kind, "refused");
    assert_eq!(first_task(&rig), Some(0));
    rig.end();
}

#[tokio::test(start_paused = true)]
async fn a_call_given_up_during_the_look_types_nothing() {
    let rig = Rig::new(Some("idle"));
    let turn = rig.hold_turn().await;
    let (core, id) = (rig.core.clone(), rig.id);
    let (send, cancel) = crate::server::as_send(async move { core.send(id, "text", false, None, None).await });
    let send = tokio::spawn(send);
    a_moment().await;
    let looks = rig.looks();
    drop(turn);
    // Its turn came, and it asked what is in front: nobody has read that yet.
    while rig.core.lock().foreground.get(&id).is_none_or(|asked| asked.is_empty()) {
        tokio::task::yield_now().await;
    }
    cancel();
    assert_eq!(send.await.unwrap().err().unwrap().kind, "cancelled");
    assert!(rig.looks() > looks && rig.typed().is_empty());
    rig.end();
}

#[tokio::test(start_paused = true)]
async fn a_holder_lost_before_the_enter_is_an_error() {
    for (status, force) in [(Some("idle"), false), (Some("idle"), true), (None, false)] {
        let rig = Rig::new(status);
        let send = rig.send(force);
        rig.once_typed(1).await;
        rig.core.lock().holders.clear();
        let lost = send.await.unwrap().err().expect("nobody pressed Enter");
        assert_eq!(lost.kind, "unavailable", "{lost:?}");
        assert!(lost.message.contains("Enter was not pressed"), "{lost:?}");
        rig.end();
    }
}

#[tokio::test(start_paused = true)]
async fn a_note_whose_enter_failed_is_still_to_be_told() {
    for lost in [false, true] {
        let rig = Rig::new(Some("idle"));
        let child = {
            let mut st = rig.core.lock();
            let parent = Some(crate::terminals::address(rig.id));
            let new =
                crate::terminals::NewTerminal { argv: vec!["x".into()], parent, notify: true, ..Default::default() };
            let child = st.reg.create(new, 0).unwrap();
            st.reg.finish(child, Some(0), None, "exited", 1);
            st.reg.terminals.get_mut(&child).unwrap().news = 1;
            child
        };
        let noted = |rig: &Rig| rig.core.lock().reg.terminals[&child].noted;
        let (core, id) = (rig.core.clone(), rig.id);
        let note = tokio::spawn(async move { core.type_note(id).await });
        rig.once_typed(1).await;
        if lost {
            rig.core.lock().holders.clear();
        } else {
            rig.put_in_front(OTHER);
        }
        assert!(note.await.unwrap().is_err());
        assert_eq!(noted(&rig), 0);
        if !lost {
            rig.put_in_front(AGENT);
            assert!(rig.core.type_note(id).await.unwrap());
            rig.once_typed(3).await;
            assert_eq!((noted(&rig), rig.typed().last().unwrap().as_str()), (1, "\r"));
        }
        rig.end();
    }
}

#[tokio::test(start_paused = true)]
async fn an_interrupt_looks_when_its_turn_to_type_comes() {
    let rig = Rig::new(Some("working"));
    let turn = rig.hold_turn().await;
    let (core, id) = (rig.core.clone(), rig.id);
    let interrupt = tokio::spawn(async move { core.interrupt(id, None, Duration::from_millis(10)).await.map(drop) });
    a_moment().await;
    assert_eq!(rig.looks(), 0, "it is not its turn");
    drop(turn);
    interrupt.await.unwrap().unwrap();
    let kinds: Vec<u8> = rig.sent.lock().unwrap().iter().map(|(kind, _)| *kind).collect();
    assert_eq!(kinds, [proto::FOREGROUND, proto::INPUT]);
    rig.end();
}

#[tokio::test(start_paused = true)]
async fn progress_that_came_since_the_last_look_is_of_what_is_in_front_now() {
    let rig = Rig::new(None);
    let look = async |group| {
        rig.put_in_front(group);
        rig.core.look_in_front(rig.id).await;
    };
    let say = |percent: u8| {
        rig.core.output(&mut rig.core.lock(), rig.id, format!("\x1b]9;4;1;{percent}\x07").as_bytes());
    };
    let percent = || rig.core.lock().reg.terminals[&rig.id].progress.as_ref().and_then(|p| p.percent);
    look(AGENT).await;
    say(40);
    look(AGENT).await;
    look(OTHER).await;
    assert_eq!(percent(), None, "it was there before the other came");
    say(10);
    look(OTHER).await;
    say(60);
    look(AGENT).await;
    assert_eq!(percent(), Some(60), "it came since");
    say(60);
    look(OTHER).await;
    assert_eq!(percent(), Some(60), "the same again");
    look(AGENT).await;
    assert_eq!(percent(), None);
    rig.end();
}

#[tokio::test(start_paused = true)]
async fn a_write_to_a_terminal_that_lost_its_holder_is_an_error() {
    let rig = Rig::new(Some("idle"));
    let write = async || {
        let call = crate::api::Call { core: &rig.core, conn: None, peer: None, plain: None, can_wait: true };
        let params = json!({"terminal": crate::terminals::address(rig.id), "data": "aGk="});
        crate::api::dispatch(&call, "terminal.write", params).await
    };
    assert_eq!(write().await.unwrap()["written"], 2);
    rig.once_typed(1).await;
    rig.core.lock().holders.clear();
    let lost = write().await.unwrap_err();
    assert_eq!(lost.kind, "unavailable", "{lost:?}");
    assert_eq!((lost.hint.as_str(), rig.typed()), ("nothing was typed", vec!["hi".to_owned()]));
    rig.end();
}
