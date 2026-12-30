//! `terminal.write` with steps, and the wait for the turn after it.

use super::*;
use crate::viewers::{AttachRequest, Display};

type Reply = tokio::task::JoinHandle<Result<Value, RpcError>>;

fn call(rig: &Rig, method: &'static str, mut params: Value) -> Reply {
    let core = rig.core.clone();
    params["terminal"] = json!(crate::terminals::address(rig.id));
    tokio::spawn(async move {
        let call = crate::api::Call { core: &core, conn: None, peer: None, plain: None, can_wait: true };
        crate::api::dispatch(&call, method, params).await
    })
}

fn data(text: &str) -> Value {
    json!({"data": crate::put::encode(text.as_bytes())})
}

/// A write that has typed `first`, and is in the pause before `last`.
async fn paused_before(rig: &Rig, last: &str, mut params: Value) -> Reply {
    params["steps"] = json!([data("first"), {"pause_ms": 1500}, data(last)]);
    let write = call(rig, "terminal.write", params);
    rig.once_typed(1).await;
    a_moment().await; // it has looked before the pause, too
    write
}

fn viewer(rig: &Rig) -> impl Fn(&[u8]) + use<> {
    let conn = Arc::new(crate::wire::Conn::default());
    let request = AttachRequest {
        caller: None,
        observe: false,
        size_control: false,
        snapshot: false,
        history: 0,
        size: (80, 24),
        display: Display::default(),
        resumed: false,
        input_id: None,
    };
    let (channel, _) = rig.core.attach(&conn, rig.id, request).unwrap();
    let core = rig.core.clone();
    move |bytes| assert!(core.viewer_input(&conn, channel, bytes, false))
}

fn says(rig: &Rig, state: &str) {
    rig.core.output(&mut rig.core.lock(), rig.id, format!("\x1b]7501;state={state}\x07").as_bytes());
}

#[tokio::test(start_paused = true)]
async fn what_others_type_during_a_pause_waits_for_the_last_step() {
    let rig = Rig::new(None);
    let types = viewer(&rig);
    let write = paused_before(&rig, "\r", json!({})).await;
    types(b"person");
    let other = call(&rig, "terminal.write", data("other"));
    a_moment().await;
    assert!(rig.typed() == ["first"] && !write.is_finished() && !other.is_finished(), "both wait");
    assert_eq!(write.await.unwrap().unwrap(), json!({"written": 6, "turn": 0}));
    other.await.unwrap().unwrap();
    rig.once_typed(4).await;
    assert_eq!(rig.typed(), ["first", "\r", "person", "other"]);
    rig.end();
}

#[tokio::test(start_paused = true)]
async fn a_write_stops_at_the_step_whose_condition_fails() {
    let change = |rig: &Rig, change: &str| match change {
        "front" => rig.put_in_front(OTHER),
        "nobody knows" => rig.put_in_front(-1),
        "blocked" => says(rig, "blocked"),
        "program" => rig.core.lock().reg.terminals.get_mut(&rig.id).unwrap().pid = Some(7),
        _ => rig.core.lock().holders.clear(),
    };
    for (what, conditions, kind) in [
        ("front", json!({"if_front": AGENT}), "refused"),
        ("nobody knows", json!({"if_front": AGENT}), "refused"),
        ("blocked", json!({"if_not_blocked": true}), "refused"),
        // A kept terminal got a new shell: what is left was meant for the program before it.
        ("program", json!({}), "refused"),
        ("holder", json!({}), "unavailable"),
    ] {
        let rig = Rig::new(Some("idle"));
        let write = paused_before(&rig, "late", conditions).await;
        change(&rig, what);
        let e = write.await.unwrap().unwrap_err();
        assert_eq!((e.kind.as_str(), &e.more["steps"]), (kind, &json!(2)), "{what}: {e:?}");
        assert!(e.message.contains("2 of 3 steps"), "{what}: {e:?}");
        assert_eq!(rig.typed(), ["first"], "{what}");
        rig.end();
    }
}

#[tokio::test(start_paused = true)]
async fn the_turn_a_write_answers_is_the_one_before_its_first_byte() {
    let rig = Rig::new(Some("idle"));
    let write = call(&rig, "terminal.write", json!({"steps": [{"pause_ms": 1500}, data("a"), {"pause_ms": 100}]}));
    a_moment().await;
    says(&rig, "working");
    says(&rig, "done");
    rig.once_typed(1).await;
    says(&rig, "working");
    says(&rig, "done");
    assert_eq!(write.await.unwrap().unwrap(), json!({"written": 1, "turn": 1}));
    rig.end();
}

#[tokio::test(start_paused = true)]
async fn a_wait_after_a_turn_ends_with_a_later_one_and_with_nothing_else() {
    let rig = Rig::new(Some("blocked"));
    let wait = call(&rig, "terminal.wait", json!({"after_turn": 0, "timeout": 30}));
    a_moment().await;
    for state in ["idle", "blocked", "error", "working"] {
        says(&rig, state);
        a_moment().await;
        assert!(!wait.is_finished(), "{state} ends no turn");
    }
    says(&rig, "done");
    let ended = wait.await.unwrap().unwrap();
    assert_eq!((&ended["reason"], &ended["status"], &ended["turn"]), (&json!("status"), &json!("done"), &json!(1)));
    let late = call(&rig, "terminal.wait", json!({"after_turn": 1, "timeout": 1})).await.unwrap().unwrap();
    assert_eq!((&late["reason"], &late["ended"]), (&json!("timeout"), &json!(false)));
    rig.end();
}

#[tokio::test(start_paused = true)]
async fn a_write_that_stops_before_its_enter_leaves_the_draft_of_a_person() {
    let rig = Rig::new(Some("blocked"));
    let types = viewer(&rig);
    types(b"draft");
    let steps = json!({"steps": [data("more"), data("\r")], "if_not_blocked": true});
    let e = call(&rig, "terminal.write", steps).await.unwrap().unwrap_err();
    assert_eq!((e.kind.as_str(), &e.more["steps"]), ("refused", &json!(0)));
    let send = rig.send(true);
    a_moment().await;
    assert!(rig.typed() == ["draft"] && !send.is_finished(), "a send waits for the draft");
    types(b"\r");
    send.await.unwrap().unwrap();
    assert_eq!(rig.typed(), ["draft", "\r", "text", "\r"]);
    rig.end();
}

#[tokio::test(start_paused = true)]
async fn a_wait_after_a_turn_sees_one_that_was_counted_without_its_event() {
    let rig = Rig::new(Some("working"));
    let wait = call(&rig, "terminal.wait", json!({"after_turn": 0, "timeout": 30}));
    a_moment().await;
    // The holder is connected again, and its tail says that the turn is over.
    let welcome = crashed_with(rig.id);
    let instance = welcome.instance.clone();
    let mut st = rig.core.lock();
    st.reg.terminals.get_mut(&rig.id).unwrap().holder = Some(instance.clone());
    st.holders.iter_mut().for_each(|link| link.instance = instance.clone());
    let tail = b"\x1b]7501;state=done\x07".to_vec();
    rig.core.adopt(&mut st, &welcome, HashMap::from([(rig.id, tail)]));
    drop(st);
    let ended = wait.await.unwrap().unwrap();
    assert_eq!((&ended["reason"], &ended["status"], &ended["turn"]), (&json!("status"), &json!("done"), &json!(1)));
    rig.end();
}
