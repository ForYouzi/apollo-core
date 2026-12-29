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

#[test]
fn a_machine_sends_effects_only_while_a_client_here_asks() {
    let root = crate::test_tmp().join(format!("apc-effects-asked-{}", crate::platform::random_hex()));
    let paths = Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, crate::api::CoreInfo { id: "here".into(), name: "here".into() }).unwrap();
    let (frames, mut rx) = mpsc::unbounded_channel();
    let line = Line::new(frames, None);
    core.lock().lines.insert("remote".into(), LineState::Connected(line.clone()));
    let mut asked = || {
        let frame = rx.try_recv().ok()?;
        let message: Value = serde_json::from_slice(&frame[wire::HEADER..]).unwrap();
        assert_eq!((&message["method"], &message["params"]["channel"]), (&json!("$/effects"), &json!(3)));
        message["params"]["on"].as_bool()
    };
    let subscribe = |here_only: bool| {
        let conn = Arc::new(Conn::default());
        let filter = Filter { effects: true, here_only, ..Default::default() };
        core.subscribe(&mut core.lock(), filter, Sink::Framed { conn: conn.clone(), channel: 1 });
        conn
    };
    let first = subscribe(false);
    assert_eq!(asked(), None, "its subscription there isn't answered yet");
    lock(&line.mirror).1 = Some(3);
    core.ask_for_effects(&core.lock());
    assert_eq!(asked(), Some(true));
    let (second, third) = (subscribe(false), subscribe(true));
    core.detach(&first, None);
    assert_eq!(asked(), None, "one still asks");
    core.detach(&second, None);
    assert_eq!(asked(), Some(false), "another core gets only what is here");
    core.detach(&third, None);
    // One that never knew it left says so by its closed queue.
    let (tx, closed) = mpsc::channel(1);
    let filter = Filter { effects: true, ..Default::default() };
    core.subscribe(&mut core.lock(), filter, Sink::Plain { tx, behind: Arc::default() });
    assert_eq!(asked(), Some(true));
    drop(closed);
    core.unsubscribe_closed(&mut core.lock());
    assert_eq!(asked(), Some(false));
    drop(core);
    std::fs::remove_dir_all(root).unwrap();
}
