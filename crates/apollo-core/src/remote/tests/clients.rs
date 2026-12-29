//! What a client asks of a machine that may be older, or only while it asks.

use super::*;

#[tokio::test]
async fn a_condition_an_older_core_would_ignore_is_refused() {
    let (frames, mut sent) = mpsc::unbounded_channel();
    let line = Line::new(frames, None);
    line.learn(&json!({"features": ["framed", "read_modes"]}));
    let call = |method: &'static str, params: Value| line.call("away", method, params, Duration::from_millis(1));
    let new = [
        ("terminal.write", json!({"terminal": "t1", "data": "YQ==", "if_front": 7})),
        ("terminal.write", json!({"terminal": "t1", "data": "YQ==", "if_not_blocked": true})),
        ("terminal.write", json!({"terminal": "t1", "steps": [{"data": "YQ=="}]})),
        ("terminal.wait", json!({"terminal": "t1", "after_turn": 0})),
    ];
    for (method, params) in new.clone() {
        assert_eq!(call(method, params).await.unwrap_err().kind, "needs_update");
        assert!(sent.try_recv().is_err());
    }
    let plain = json!({"terminal": "t1", "data": "YQ==", "steps": null, "if_front": null, "if_not_blocked": false});
    let _ = call("terminal.write", plain).await;
    assert!(sent.try_recv().is_ok(), "a plain write goes on as before");
    line.learn(&json!({"features": crate::api::FEATURES}));
    for (method, params) in new {
        while sent.try_recv().is_ok() {}
        let _ = call(method, params).await;
        assert!(sent.try_recv().is_ok());
    }
}

fn core(name: &str) -> (Arc<Core>, std::path::PathBuf) {
    let root = crate::test_tmp().join(format!("apc-{name}-{}", crate::platform::random_hex()));
    let paths = Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    (Core::start(paths, crate::api::CoreInfo { id: "here".into(), name: "here".into() }).unwrap(), root)
}

fn machine(name: &str) -> Machine {
    let machine = json!({"name": name, "target": name, "id": format!("{name}-id"), "host": name, "version": "0", "session": null});
    serde_json::from_value(machine).unwrap()
}

#[test]
fn a_machine_is_asked_for_effects_of_what_clients_here_want_and_nothing_else() {
    let (core, root) = core("effects-asked");
    let lines = ["box", "vps"].map(|name| {
        let (frames, rx) = mpsc::unbounded_channel();
        let line = Line::new(frames, None);
        let machine = machine(name);
        let mut st = core.lock();
        st.lines.insert(machine.id.clone(), LineState::Connected(line.clone()));
        st.machines.push(machine);
        (line, rx)
    });
    let [(line, mut rx), (other, mut other_rx)] = lines;
    let read = |rx: &mut mpsc::UnboundedReceiver<Vec<u8>>| {
        let frame = rx.try_recv().ok()?;
        let mut message: Value = serde_json::from_slice(&frame[wire::HEADER..]).unwrap();
        let mut params = message["params"].take();
        assert_eq!(
            (&message["method"], params.as_object_mut().unwrap().remove("channel")),
            (&json!("$/effects"), Some(json!(3)))
        );
        Some(params)
    };
    let subscribe = |terminal: Option<&str>, here_only: bool| {
        let conn = Arc::new(Conn::default());
        let filter = Filter { effects: true, here_only, terminal: terminal.map(String::from), ..Default::default() };
        core.subscribe(&mut core.lock(), filter, Sink::Framed { conn: conn.clone(), channel: 1 });
        conn
    };
    let first = subscribe(None, false);
    assert_eq!(read(&mut rx), None, "its subscription there isn't answered yet");
    lock(&line.mirror).1 = Some(3);
    lock(&other.mirror).1 = Some(3);
    core.ask_for_effects(&core.lock());
    assert_eq!([read(&mut rx), read(&mut other_rx)], [Some(json!({"on": true})), Some(json!({"on": true}))]);
    let (second, third) = (subscribe(None, false), subscribe(None, true));
    core.detach(&first, None);
    assert_eq!(read(&mut rx), None, "one still asks");
    core.detach(&second, None);
    assert_eq!([read(&mut rx), read(&mut other_rx)], [Some(json!({"on": false})), Some(json!({"on": false}))]);
    core.detach(&third, None);

    // One terminal here is nobody else's business; one there is only that machine's.
    let here = subscribe(Some("t1"), false);
    assert_eq!([read(&mut rx), read(&mut other_rx)], [None, None]);
    let there = [subscribe(Some("box/t2"), false), subscribe(Some("box/t1"), false)];
    assert_eq!(read(&mut rx), Some(json!({"on": true, "terminals": ["t2"]})));
    assert_eq!(read(&mut rx), Some(json!({"on": true, "terminals": ["t1", "t2"]})));
    assert_eq!(read(&mut other_rx), None);
    there.iter().chain([&here]).for_each(|conn| core.detach(conn, None));
    while read(&mut rx).is_some_and(|asked| asked["on"] != false) {}
    // One that never knew it left says so by its closed queue.
    let (tx, closed) = mpsc::channel(1);
    let filter = Filter { effects: true, ..Default::default() };
    core.subscribe(&mut core.lock(), filter, Sink::Plain { tx, behind: Arc::default() });
    assert_eq!(read(&mut rx), Some(json!({"on": true})));
    drop(closed);
    core.unsubscribe_closed(&mut core.lock());
    assert_eq!(read(&mut rx), Some(json!({"on": false})));
    drop(core);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn another_core_hears_the_effects_of_the_terminals_it_asked_for() {
    let (core, root) = core("effects-wanted");
    let conn = Arc::new(Conn::default());
    let filter = Filter { here_only: true, ..Default::default() };
    core.subscribe(&mut core.lock(), filter, Sink::Framed { conn: conn.clone(), channel: 3 });
    let heard = |terminal: &str| {
        let before = conn.outbox().queued(3);
        let record = json!({"address": terminal});
        core.effect_event(&mut core.lock(), terminal, json!({"kind": "bell"}), &record);
        conn.outbox().queued(3) > before
    };
    conn.with(|out| out.open(3));
    for (asked, hears) in [
        (json!({"on": true}), [true, true]),
        (json!({"on": true, "terminals": ["t2"]}), [false, true]),
        (json!({"on": false}), [false, false]),
    ] {
        let mut params = asked.clone();
        params["channel"] = json!(3);
        core.effects_wanted(&conn, &params);
        assert_eq!(["t1", "t2"].map(heard), hears, "{asked}");
    }
    drop(core);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn effects_of_a_machine_have_the_same_limit_and_only_known_kinds() {
    let (core, root) = core("effects-afar");
    let m = machine("box");
    core.lock().machines.push(m.clone());
    core.lock().mirrors.entry(m.id.clone()).or_default().insert("box/t1".into(), json!({"address": "box/t1"}));
    let (tx, mut rx) = mpsc::channel(100);
    let filter = Filter { effects: true, ..Default::default() };
    core.subscribe(&mut core.lock(), filter, Sink::Plain { tx, behind: Arc::default() });
    for n in 0..30 {
        let kind = if n % 2 == 0 { "bell" } else { "run" };
        mirror_event(&core, &m, json!({"type": "effect", "terminal": "t1", "data": {"kind": kind}}));
    }
    let heard: Vec<String> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
    assert_eq!(heard.len(), 10, "{heard:?}");
    assert!(heard.iter().all(|line| line.contains(r#""kind":"bell""#)));
    drop(core);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn a_subscription_of_a_connection_that_has_ended_is_not_kept() {
    let (core, root) = core("late-subscription");
    let conn = Arc::new(Conn::default());
    core.detach(&conn, None);
    conn.gone.store(true, Ordering::SeqCst); // the call was read, but runs only now
    let call = crate::api::Call { core: &core, conn: Some(&conn), peer: None, plain: None, can_wait: true };
    let reply = crate::api::dispatch(&call, "events.subscribe", json!({"effects": true})).await;
    assert_eq!(reply.unwrap_err().kind, "unavailable");
    assert!(core.lock().events.subs.is_empty());
    drop(core);
    std::fs::remove_dir_all(root).unwrap();
}
