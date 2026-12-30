use super::*;
use crate::events::{Filter, Sink};
use crate::paths::Paths;
use std::sync::atomic::AtomicBool;

mod clients;
mod peers;

#[tokio::test]
async fn orphan_notifications_require_the_parent_cores_current_connection() {
    let root = crate::test_tmp().join(format!("apc-orphan-{}", crate::platform::random_hex()));
    let paths = Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, crate::api::CoreInfo { id: "here".into(), name: "here".into() }).unwrap();
    let parent = Arc::new(Conn::default());
    let neighbor = Arc::new(Conn::default());
    for (conn, id, name) in [(&parent, "parent-id", "parent"), (&neighbor, "neighbor-id", "neighbor")] {
        assert!(peer_joined(&core, conn, &json!({"core": {"id": id, "name": name}})));
    }
    let notice = json!({"parent": "parent-id/t3"});
    assert_eq!(orphaned(&core, Some(&neighbor), &notice).await.unwrap_err().kind, "denied");
    assert!(orphaned(&core, Some(&parent), &notice).await.is_ok());
    let replacement = Arc::new(Conn::default());
    assert!(peer_joined(&core, &replacement, &json!({"core": {"id": "parent-id", "name": "parent"}})));
    assert!(from_peer(&core, Some(&parent), json!({"caller":"parent-id/t1"}))["caller"].is_null());
    tokio::time::timeout(Duration::from_secs(1), parent.end.notified()).await.unwrap();
    assert_eq!(orphaned(&core, Some(&parent), &notice).await.unwrap_err().kind, "denied");
    assert!(orphaned(&core, Some(&replacement), &notice).await.is_ok());
    for conn in [&neighbor, &replacement] {
        peer_left(&core, conn);
    }
    drop(core);
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn removing_or_replacing_a_machine_drops_its_status_poll() {
    for replacement in [false, true] {
        let root = std::path::PathBuf::from(format!("/var/tmp/apc-poll-{}", crate::platform::random_hex()));
        let paths = Paths {
            socket: root.join("core.sock"),
            holder_socket: root.join("holder.sock"),
            state: root.clone(),
            config: root.join("config.toml"),
        };
        paths.create_dirs().unwrap();
        let core = Core::start(paths, crate::api::CoreInfo { id: "here".into(), name: "here".into() }).unwrap();
        let machine: Machine = serde_json::from_value(json!({
            "name": "away", "target": "away", "id": "away", "host": "away",
            "version": "test", "session": null
        }))
        .unwrap();
        core.lock().machines.push(machine.clone());
        let mut child = tokio::process::Command::new("cat")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let dialed = crate::machines::Dialed {
            stdin: Box::new(child.stdin.take().unwrap()),
            stdout: tokio::io::BufReader::new(Box::new(child.stdout.take().unwrap())),
            stderr: Some(child.stderr.take().unwrap()),
            child: Some(child),
            network: None,
            hello: json!({}),
        };
        let owner = core.clone();
        let task = tokio::spawn(async move { hold(&owner, &machine, dialed).await });
        core.lock().line_tasks.insert("away".into(), task.abort_handle());
        let line = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some(LineState::Connected(line)) = core.lock().lines.get("away")
                    && !lock(&line.pending).is_empty()
                {
                    break line.clone();
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let weak = Arc::downgrade(&line);
        drop(line);
        {
            let mut st = core.lock();
            forget(&core, &mut st, "away", b"");
            if replacement {
                st.lines.insert("away".into(), LineState::Connecting);
            } else {
                st.machines.clear();
            }
        }
        assert!(task.await.unwrap_err().is_cancelled());
        tokio::time::timeout(Duration::from_secs(1), async {
            while weak.upgrade().is_some() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("removed line is still retained by a detached poll");
        drop(core);
        let _ = std::fs::remove_dir_all(root);
    }
}

#[tokio::test]
async fn a_read_an_older_core_would_do_differently_is_refused() {
    let (frames, mut sent) = mpsc::unbounded_channel();
    let line = Line::new(frames, None);
    line.learn(&json!({"features": ["framed"]}));
    let read = |more: Value| {
        let mut params = json!({"terminal": "t1", "lines": 100, "rows": false, "scroll": "auto"});
        params.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        line.call("away", "terminal.read", params, Duration::from_millis(1))
    };
    for more in [json!({"rows": true}), json!({"scroll": "never"}), json!({"scroll": "idle"})] {
        assert_eq!(read(more).await.unwrap_err().kind, "needs_update");
        assert!(sent.try_recv().is_err());
    }
    let _ = read(json!({})).await;
    assert!(sent.try_recv().is_ok(), "an ordinary read goes on as before");
    line.learn(&json!({"features": crate::api::FEATURES}));
    let _ = read(json!({"rows": true})).await;
    assert!(sent.try_recv().is_ok());
}

#[tokio::test]
async fn what_an_older_core_would_leave_out_is_refused_before_it_is_sent() {
    let (frames, mut sent) = mpsc::unbounded_channel();
    let line = Line::new(frames, None);
    line.learn(&json!({"features": ["framed"]}));
    let call = |method: &'static str, params: Value| line.call("away", method, params, Duration::from_millis(1));
    for (method, params) in [
        ("terminal.run", json!({"argv": ["x"], "keep": true, "recovery": "manual"})),
        ("terminal.keep", json!({"terminal": "t1", "keep": true, "recovery": "manual"})),
        ("terminal.keep", json!({"terminal": "t1", "keep": true, "outlive_parent": true})),
        ("terminal.resume", json!({"terminal": "t1", "argv": ["x"], "key": "k"})),
        ("machine.exec", json!({"argv": ["x"], "keep_background": true})),
    ] {
        assert_eq!(call(method, params).await.unwrap_err().kind, "needs_update");
        assert!(sent.try_recv().is_err());
    }
    // It has known these from the start.
    let _ = call("terminal.run", json!({"argv": ["x"], "outlive_parent": true})).await;
    let _ = call("terminal.keep", json!({"terminal": "t1", "keep": true})).await;
    let _ = call("machine.exec", json!({"argv": ["x"], "keep_background": false})).await;
    assert!((0..3).all(|_| sent.try_recv().is_ok()));
    while sent.try_recv().is_ok() {}
    line.learn(&json!({"features": crate::api::FEATURES}));
    let _ = call("terminal.keep", json!({"terminal": "t1", "recovery": "manual"})).await;
    let _ = call("terminal.resume", json!({"terminal": "t1", "argv": ["x"], "key": "k"})).await;
    assert!(sent.try_recv().is_ok() && sent.try_recv().is_ok());
}

#[tokio::test]
async fn a_send_on_an_already_closed_line_fails_without_waiting() {
    for writer_gone in [false, true] {
        let (frames, mut rx) = mpsc::unbounded_channel();
        let line = Line::new(frames, None);
        if writer_gone {
            rx.close();
        } else {
            line.close(); // The writer may not have finished shutting down yet.
        }
        let sent = tokio::time::timeout(
            Duration::from_millis(200),
            line.call("away", "terminal.send", json!({"terminal": "t1", "text": "hi"}), Duration::from_secs(30)),
        )
        .await
        .expect("a closed transport must not hold a send");
        assert!(sent.unwrap_err().message.contains("lost the line"));
        assert!(lock(&line.pending).is_empty());
    }
}

#[tokio::test]
async fn automatic_input_survives_a_relays_reconnect() {
    let root =
        crate::test_tmp().join(format!("apc-automatic-relay-{}-{}", std::process::id(), crate::platform::random_hex()));
    let paths = Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, crate::api::CoreInfo { id: "here".into(), name: "here".into() }).unwrap();
    let machine = Machine {
        name: "away".into(),
        target: "away".into(),
        via: false,
        temporary: false,
        paused: false,
        session: None,
        id: "remote".into(),
        host: "away".into(),
        version: "test".into(),
        keeps_running_after_logout: None,
        logout_linger_user: None,
        facts: None,
    };
    let conn = Arc::new(Conn::default());
    conn.with(|out| out.open(7));
    let (old_frames, mut old_rx) = mpsc::unbounded_channel();
    conn.outbox().set_relayed(7);
    core.lock().relayed.insert(
        (conn_key(&conn), 7),
        Relayed {
            active_at: std::time::Instant::now(),
            line: Line::new(old_frames, None),
            there: 9,
            conn: conn.clone(),
            machine: machine.id.clone(),
            terminal: "t1".into(),
            pid: Value::Null,
            params: json!({"terminal": "t1"}),
            gaps: 0,
            asked: None,
        },
    );
    assert!(relay_in(&core, &conn, 7, wire::AUTOMATIC_INPUT, b"\x1b"));
    let frame = old_rx.recv().await.unwrap();
    assert_eq!(frame, wire::encode(9, wire::AUTOMATIC_INPUT, b"\x1b"));
    let (frames, mut rx) = mpsc::unbounded_channel();
    let line = Line::new(frames, None);
    let task = tokio::spawn(reattach(core.clone(), machine.clone(), line.clone()));
    let request = rx.recv().await.unwrap();
    let request: Value = serde_json::from_slice(&request[wire::HEADER..]).unwrap();
    line.take_reply(json!({"id": request["id"], "result": {"channel": 10}}));
    task.await.unwrap();
    assert!(relay_in(&core, &conn, 7, wire::AUTOMATIC_INPUT, b"[48;24;80t"));
    assert_eq!(rx.recv().await.unwrap(), wire::encode(10, wire::AUTOMATIC_INPUT, b"[48;24;80t"));

    // Dropped again before the answer: it waits for the next line.
    let (frames, mut asked) = mpsc::unbounded_channel();
    let dropped = Line::new(frames, None);
    let task = tokio::spawn(reattach(core.clone(), machine.clone(), dropped.clone()));
    asked.recv().await.unwrap();
    dropped.close();
    task.await.unwrap();
    assert_eq!(core.lock().relayed.len(), 1);

    // Counted, and the line comes back twice before the viewer reads of the first time.
    core.lock().relayed.values_mut().for_each(|r| r.params["input_id"] = "a view".into());
    let mut said = Vec::new();
    let mut last = None;
    while conn.outbox().next_frame().is_some() {}
    for there in [11, 12] {
        let (frames, mut rx) = mpsc::unbounded_channel();
        let line = Line::new(frames, None);
        let task = tokio::spawn(reattach(core.clone(), machine.clone(), line.clone()));
        let request = rx.recv().await.unwrap();
        let request: Value = serde_json::from_slice(&request[wire::HEADER..]).unwrap();
        assert_eq!(request["params"]["input_id"], "a view");
        line.take_reply(
            json!({"id": request["id"], "result": {"channel": there, "input_received": 5, "terminal": {"pid": null}}}),
        );
        task.await.unwrap();
        said.push(conn.outbox().next_frame().unwrap()[wire::HEADER..].to_vec());
        last = Some(rx);
    }
    assert_eq!(
        said,
        [
            [&1u32.to_le_bytes()[..], &5u64.to_le_bytes()].concat(),
            [&2u32.to_le_bytes()[..], &5u64.to_le_bytes()].concat()
        ]
    );
    for (said, typed) in said.iter().zip([b"first", b"later"]) {
        assert!(relay_in(&core, &conn, 7, wire::REATTACHED, said));
        assert!(relay_in(&core, &conn, 7, wire::DATA, typed));
    }
    assert_eq!(
        last.unwrap().recv().await.unwrap(),
        wire::encode(12, wire::DATA, b"later"),
        "what answered the first goes nowhere"
    );
    drop(core);
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn detaching_a_relay_drops_output_waiting_for_credit() {
    let root = crate::test_tmp().join(format!("apc-relay-detach-{}", crate::platform::random_hex()));
    let paths = Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, crate::api::CoreInfo { id: "here".into(), name: "here".into() }).unwrap();
    let conn = Arc::new(Conn::default());
    conn.with(|out| {
        out.open(7);
        out.set_relayed(7);
        assert!(out.data(7, &vec![b'x'; wire::WINDOW + 1]));
        while out.next_frame().is_some() {}
        assert_eq!(out.queued(7), 1);
    });
    let (frames, mut rx) = mpsc::unbounded_channel();
    let line = Line::new(frames, None);
    lock(&line.streams).insert(17, Stream { sink: (conn.clone(), 7), remote_cols: None, early: None });
    core.lock().relayed.insert(
        (conn_key(&conn), 7),
        Relayed {
            line: line.clone(),
            there: 17,
            conn: conn.clone(),
            machine: "away".into(),
            terminal: "t1".into(),
            pid: Value::Null,
            params: json!({}),
            active_at: std::time::Instant::now(),
            gaps: 0,
            asked: None,
        },
    );

    assert!(relay_in(&core, &conn, 7, wire::CLOSE, b""));
    assert_eq!(rx.try_recv().unwrap(), wire::encode(17, wire::CLOSE, b""));
    assert_eq!(conn.outbox().next_frame().unwrap(), wire::encode(7, wire::CLOSE, b""));
    assert!(conn.outbox().next_frame().is_none());
    assert!(!lock(&line.streams).contains_key(&17));
    assert!(!core.lock().relayed.contains_key(&(conn_key(&conn), 7)));
    drop(core);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn reattach_applies_missed_sizes_without_replaying_delivered_activity() {
    let root = crate::test_tmp().join(format!("apc-reattach-{}", crate::platform::random_hex()));
    let paths = Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, crate::api::CoreInfo { id: "here".into(), name: "here".into() }).unwrap();
    let machine: Machine = serde_json::from_value(json!({
        "name": "away", "target": "away", "id": "away", "host": "away", "version": "test"
    }))
    .unwrap();
    let conn = Arc::new(Conn::default());
    let (old_frames, _old_rx) = mpsc::unbounded_channel();
    let old = Line::new(old_frames, None);
    let (frames, mut rx) = mpsc::unbounded_channel();
    let line = Line::new(frames, None);
    let now = std::time::Instant::now();
    for (ch, active_at, target, via) in
        [(7, now - Duration::from_secs(1), "t1", &old), (8, now, "t1", &old), (9, now, "t2", &line)]
    {
        conn.with(|out| {
            out.open(ch);
            out.set_relayed(ch);
        });
        core.lock().relayed.insert(
            (conn_key(&conn), ch),
            Relayed {
                active_at,
                line: via.clone(),
                there: ch,
                conn: conn.clone(),
                machine: machine.id.clone(),
                terminal: target.into(),
                pid: Value::Null,
                params: json!({"terminal": target, "cols": 80, "rows": 24}),
                gaps: 0,
                asked: None,
            },
        );
    }
    let task = tokio::spawn(reattach(core.clone(), machine, line.clone()));
    let frame = rx.recv().await.unwrap();
    let first: Value = serde_json::from_slice(&frame[wire::HEADER..]).unwrap();
    let size = [132, 0, 45, 0];
    let facts = |there, cols: u16, rows: u16| {
        let size = json!({"size": {"cols": cols, "rows": rows}}).to_string();
        wire::encode(there, wire::FACTS, size.as_bytes())
    };
    assert!(relay_in(&core, &conn, 8, wire::RESIZE, &size));
    line.take_reply(json!({"id": first["id"], "result": {"channel": 18}}));
    assert_eq!(rx.recv().await.unwrap(), facts(18, 132, 45));
    assert_eq!(rx.recv().await.unwrap(), wire::encode(18, wire::RESIZE, &size));
    let frame = rx.recv().await.unwrap();
    let second: Value = serde_json::from_slice(&frame[wire::HEADER..]).unwrap();
    let missed = [90, 0, 30, 0];
    assert!(relay_in(&core, &conn, 7, wire::RESIZE, &missed));
    assert!(relay_in(&core, &conn, 8, wire::FOCUS, &[1]));
    assert!(relay_in(&core, &conn, 9, wire::RESIZE, &size));
    assert_eq!(rx.try_recv().unwrap(), wire::encode(18, wire::FOCUS, &[1]));
    assert_eq!(rx.try_recv().unwrap(), wire::encode(9, wire::RESIZE, &size));
    line.take_reply(json!({"id": second["id"], "result": {"channel": 17}}));
    task.await.unwrap();
    assert_eq!(rx.try_recv().unwrap(), facts(17, 90, 30), "its size is known there, but claims nothing");
    assert!(rx.try_recv().is_err(), "a newer viewer is already in control and B was never disconnected");
    {
        let st = core.lock();
        assert_eq!(st.relayed[&(conn_key(&conn), 8)].params["cols"], 132);
        assert_eq!(st.relayed[&(conn_key(&conn), 7)].params["cols"], 90);
    }
    assert!(relay_in(&core, &conn, 7, wire::FOCUS, &[1]));
    assert_eq!(rx.try_recv().unwrap(), wire::encode(17, wire::FOCUS, &[1]));
    drop(core);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn failed_reattach_drains_pending_data_before_close() {
    let root =
        crate::test_tmp().join(format!("apc-reattach-drain-{}-{}", std::process::id(), crate::platform::random_hex()));
    let paths = Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, crate::api::CoreInfo { id: "here".into(), name: "here".into() }).unwrap();
    let machine = Machine {
        name: "away".into(),
        target: "away".into(),
        via: false,
        temporary: false,
        paused: false,
        session: None,
        id: "remote".into(),
        host: "away".into(),
        version: "test".into(),
        keeps_running_after_logout: None,
        logout_linger_user: None,
        facts: None,
    };
    let conn = Arc::new(Conn::default());
    conn.with(|out| {
        out.open(7);
        assert!(out.data(7, &vec![b'x'; wire::WINDOW]));
        while out.next_frame().is_some() {}
        assert!(out.data(7, b"last output before the line dropped"));
        assert!(out.next_frame().is_none(), "pending output must wait for credit");
    });
    let (old_frames, old_rx) = mpsc::unbounded_channel();
    let old_line = Line::new(old_frames, None);
    core.lock().relayed.insert(
        (conn_key(&conn), 7),
        Relayed {
            active_at: std::time::Instant::now(),
            line: old_line,
            there: 9,
            conn: conn.clone(),
            machine: machine.id.clone(),
            terminal: "t1".into(),
            pid: Value::Null,
            params: json!({"terminal": "t1"}),
            gaps: 0,
            asked: None,
        },
    );
    drop(old_rx); // The viewer survives its old line.
    let (frames, mut rx) = mpsc::unbounded_channel();
    let line = Line::new(frames, None);
    let task = tokio::spawn(reattach(core.clone(), machine, line.clone()));
    let request = rx.recv().await.unwrap();
    let request: Value = serde_json::from_slice(&request[wire::HEADER..]).unwrap();
    assert_eq!(request["method"], "terminal.attach");
    line.take_reply(crate::rpc::response(
        request["id"].clone(),
        Err(RpcError::new("finished", "terminal finished", "")),
    ));
    task.await.unwrap();
    assert!(core.lock().relayed.is_empty());
    conn.with(|out| {
        out.credit(7, wire::WINDOW);
        let data = out.next_frame().expect("queued output before CLOSE");
        assert_eq!(wire::decode_header(data[..wire::HEADER].try_into().unwrap()).unwrap().1, wire::DATA);
        assert_eq!(&data[wire::HEADER..], b"last output before the line dropped");
        let close = out.next_frame().expect("CLOSE after queued output");
        assert_eq!(wire::decode_header(close[..wire::HEADER].try_into().unwrap()).unwrap().1, wire::CLOSE);
        assert!(out.next_frame().is_none());
    });
    drop(core);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn a_new_attachment_replaces_what_the_old_one_left_queued() {
    let root = crate::test_tmp().join(format!("apc-reattach-again-{}", crate::platform::random_hex()));
    let paths = Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, crate::api::CoreInfo { id: "here".into(), name: "here".into() }).unwrap();
    let machine: Machine = serde_json::from_value(json!({
        "name": "away", "target": "away", "id": "away", "host": "away", "version": "test"
    }))
    .unwrap();
    let conn = Arc::new(Conn::default());
    let new_line = || {
        let (frames, rx) = mpsc::unbounded_channel();
        (Line::new(frames, None), rx)
    };
    let (mut line, _) = new_line();
    conn.with(|out| {
        out.open(7);
        out.set_relayed(7);
    });
    core.lock().relayed.insert(
        (conn_key(&conn), 7),
        Relayed {
            active_at: std::time::Instant::now(),
            line: line.clone(),
            there: 9,
            conn: conn.clone(),
            machine: machine.id.clone(),
            terminal: "t1".into(),
            pid: Value::Null,
            params: json!({"terminal": "t1"}),
            gaps: 0,
            asked: None,
        },
    );
    let credit = |n: usize| relay_in(&core, &conn, 7, wire::CREDIT, &(n as u32).to_le_bytes());
    let frames =
        || std::iter::from_fn(|| conn.outbox().next_frame()).map(|f| (f[4], f.len() - wire::HEADER, f.last().copied()));
    let read = 1000;
    for n in 0..20u8 {
        line.close();
        let (new, mut rx) = new_line();
        line = new;
        let task = tokio::spawn(reattach(core.clone(), machine.clone(), line.clone()));
        let request = rx.recv().await.unwrap();
        let request: Value = serde_json::from_slice(&request[wire::HEADER..]).unwrap();
        line.take_reply(json!({"id": request["id"], "result": {"channel": 100 + u32::from(n)}}));
        // As much of the screen as goes without credit. The viewer stalls after the first.
        conn.with(|out| out.paint(7, wire::SNAPSHOT, &vec![n; wire::WINDOW]));
        if n == 0 {
            assert!(frames().all(|(kind, ..)| kind == wire::SNAPSHOT));
            credit(read);
        }
        task.await.unwrap();
        conn.with(|out| assert!(out.data(7, lost_notice("away", 80).as_bytes())));
        assert!(conn.outbox().queued(7) < wire::WINDOW + 100, "reconnect {n}: {} bytes", conn.outbox().queued(7));
        if n == 0 {
            // What it read before the reattachment had finished is not forgotten.
            assert_eq!(rx.try_recv().unwrap(), wire::encode(100, wire::CREDIT, &(read as u32).to_le_bytes()));
        }
        assert!(rx.try_recv().is_err());
        if n < 19 {
            continue;
        }
        // It reads again: first the rest of the first screen, which this line never sent.
        credit(wire::WINDOW - read);
        assert!(rx.try_recv().is_err(), "the new stream gets no credit for what the old one sent");
        let sent: Vec<_> = frames().collect();
        assert_eq!(sent[0].0, wire::DATA, "the first snapshot is unfinished and must not join the last");
        assert_eq!(sent[0].1, 0);
        assert!(sent[1..].iter().all(|&(kind, _, last)| (kind, last) == (wire::SNAPSHOT, Some(n))), "{sent:?}");
        credit(wire::WINDOW);
        assert_eq!(rx.try_recv().unwrap(), wire::encode(119, wire::CREDIT, &(wire::WINDOW as u32).to_le_bytes()));
    }
    drop(core);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn remote_misses_and_renames_keep_subscribers_on_the_current_machine() {
    let root =
        crate::test_tmp().join(format!("apc-doc-missed-{}-{}", std::process::id(), crate::platform::random_hex()));
    let paths = Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, crate::api::CoreInfo { id: "here".into(), name: "here".into() }).unwrap();
    let machine = Machine {
        name: "rohan".into(),
        target: "rohan".into(),
        via: false,
        temporary: false,
        paused: false,
        session: None,
        id: "remote".into(),
        host: "rohan".into(),
        version: "test".into(),
        keeps_running_after_logout: None,
        logout_linger_user: None,
        facts: None,
    };
    let (tx, mut rx) = mpsc::channel(4);
    let (filtered_tx, mut filtered_rx) = mpsc::channel(4);
    {
        let mut st = core.lock();
        st.events.seq = 7;
        st.machines.push(machine.clone());
        core.subscribe(&mut st, Filter::default(), Sink::Plain { tx, behind: Arc::new(AtomicBool::new(false)) });
        core.subscribe(
            &mut st,
            Filter { terminal: Some("t1".into()), ..Default::default() },
            Sink::Plain { tx: filtered_tx, behind: Arc::new(AtomicBool::new(false)) },
        );
    }
    let (frames, _rx) = mpsc::unbounded_channel();
    let line = Line::new(frames, None);
    mirror_events(&core, &machine, &line, b"{\"method\":\"missed\",\"params\":{\"seq\":9999,\"terminals\":[]}}\n");
    let msg: Value = serde_json::from_str(&rx.try_recv().expect("local missed notification")).unwrap();
    assert_eq!(msg["method"], "missed");
    assert_eq!(msg["params"]["seq"], 7);
    assert!(filtered_rx.try_recv().is_err());
    mirror_replace(&core, &machine, vec![json!({"address":"t1", "state":"live", "status":{"state":"working"}})]);
    rx.try_recv().unwrap();
    let conn = Arc::new(Conn::default());
    conn.with(|out| {
        out.open(1);
        assert!(out.data_lines(1, &vec![b'\n'; wire::MAX_PENDING]));
    });
    {
        let mut st = core.lock();
        core.subscribe(
            &mut st,
            Filter { terminal: Some("renamed/t1".into()), ..Default::default() },
            Sink::Framed { conn: conn.clone(), channel: 1 },
        );
        st.machines[0].name = "renamed".into();
        rename_mirror(&core, &mut st, &machine.id, "rohan", "renamed");
    }
    let mut bytes = Vec::new();
    conn.with(|out| {
        while let Some(frame) = out.next_frame() {
            bytes.extend_from_slice(&frame[wire::HEADER..]);
        }
    });
    let missed = bytes
        .split(|b| *b == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .find(|line| line["method"] == "missed")
        .expect("backpressure snapshot");
    assert_eq!(missed["params"]["terminals"][0]["address"], "renamed/t1");
    let removed: Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
    let created: Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
    assert_eq!(removed["params"]["terminal"], "rohan/t1");
    assert_eq!(removed["params"]["type"], "removed");
    assert_eq!(created["params"]["terminal"], "renamed/t1");
    assert_eq!(created["params"]["data"]["status"]["state"], "working");
    mirror_events(&core, &machine, &line, b"{\"method\":\"event\",\"params\":{\"type\":\"status\",\"terminal\":\"t1\",\"data\":{\"status\":{\"state\":\"blocked\"}}}}\n");
    let status: Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
    assert_eq!(status["params"]["terminal"], "renamed/t1");
    assert_eq!(core.lock().mirrors[&machine.id]["renamed/t1"]["status"]["state"], "blocked");
    // Also while the machine tells everything again: what didn't change has no event of its own.
    let now = [("t1", "blocked"), ("t2", "idle")];
    let now = now.map(|(t, status)| json!({"address": t, "state": "live", "status": {"state": status}}));
    mirror_replace(&core, &machine, now[..1].to_vec());
    let all = Arc::new(Conn::default());
    all.with(|out| {
        out.open(1);
        assert!(out.data_lines(1, &vec![b'\n'; wire::MAX_PENDING]));
    });
    core.subscribe(&mut core.lock(), Filter::default(), Sink::Framed { conn: all.clone(), channel: 1 });
    mirror_replace(&core, &machine, now.to_vec());
    let mut bytes = Vec::new();
    all.with(|out| {
        while let Some(frame) = out.next_frame() {
            bytes.extend_from_slice(&frame[wire::HEADER..]);
        }
    });
    let text = String::from_utf8(bytes).unwrap();
    let missed: Value = serde_json::from_str(text.lines().find(|line| line.contains("missed")).unwrap()).unwrap();
    assert_eq!(missed["params"]["terminals"].as_array().unwrap().len(), 2, "{missed}");
    while rx.try_recv().is_ok() {}
    core.lock().machines.clear();
    mirror_event(&core, &machine, json!({"type": "doc", "data": {"name": "app", "version": 1}}));
    assert!(rx.try_recv().is_err(), "removed machines must not emit doc events");
    drop(core);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn the_line_lost_notice_shows_even_if_the_line_dropped_mid_sequence() {
    let mut peer = ghostty_vt::Terminal::new(48, 3, 1 << 20);
    peer.write(b"top-row\r\nsecond-row\r\nbottom-row");
    let mut viewer = ghostty_vt::Terminal::new(48, 3, 1 << 20);
    viewer.write(&peer.paint(0));
    let before = viewer.plain_text();
    viewer.write(b"\x1b_Gm=1;AAAA");
    viewer.write(lost_notice("rohan", 48).as_bytes());
    assert!(viewer.plain_text().contains("[line to rohan lost; reconnecting...]"));
    viewer.write(&peer.paint(0));
    let after = viewer.plain_text();
    assert_eq!(after, before, "the notice must not add lines to scrollback");
}

#[test]
fn the_line_lost_notice_fits_narrow_grids_without_changing_autowrap() {
    for (cols, text) in [(11, "[line lost]"), (4, "lost"), (1, "!"), (0, "!")] {
        for wrap in [true, false] {
            let mut viewer = ghostty_vt::Terminal::new(cols.max(1), 2, 1 << 20);
            viewer.write(if wrap { b"\x1b[?7h" } else { b"\x1b[?7l" });
            assert_eq!(viewer.dec_mode(7), wrap);
            viewer.write(b"x\r\ny");
            viewer.write(lost_notice("rohan", u64::from(cols)).as_bytes());
            assert_eq!(viewer.dec_mode(7), wrap);
            assert_eq!(viewer.plain_text().trim_end(), format!("x\n{text}"), "width {cols}, autowrap {wrap}");
            assert_eq!(viewer.paint(1), viewer.paint(0), "no scrollback at width {cols}, autowrap {wrap}");
        }
    }
}

#[test]
fn frames_on_a_connection_that_never_relayed_do_not_wait_for_the_state_lock() {
    let root = crate::test_tmp().join(format!("apc-relay-{}", crate::platform::random_hex()));
    let paths = Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, crate::api::CoreInfo { id: "here".into(), name: "here".into() }).unwrap();
    let conn = Arc::new(Conn::default());
    // Stands in for output being parsed.
    let parsing = core.lock();
    let (done, credited) = std::sync::mpsc::channel();
    let c = core.clone();
    let credit =
        std::thread::spawn(move || done.send(relay_in(&c, &conn, 7, wire::CREDIT, &1u32.to_le_bytes())).unwrap());
    let relayed = credited.recv_timeout(std::time::Duration::from_secs(2));
    drop(parsing);
    credit.join().unwrap();
    assert_eq!(relayed, Ok(false));
    drop(core);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn frames_on_a_local_channel_do_not_wait_for_the_state_lock_when_another_channel_is_relayed() {
    let root = crate::test_tmp().join(format!("apc-relay-shared-{}", crate::platform::random_hex()));
    let paths = Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, crate::api::CoreInfo { id: "here".into(), name: "here".into() }).unwrap();
    let conn = Arc::new(Conn::default());
    conn.with(|out| {
        out.open(1);
        out.set_relayed(1);
        out.open(2);
    });
    // Stands in for output being parsed.
    let parsing = core.lock();
    let (done, credited) = std::sync::mpsc::channel();
    let c = core.clone();
    let credit =
        std::thread::spawn(move || done.send(relay_in(&c, &conn, 2, wire::CREDIT, &1u32.to_le_bytes())).unwrap());
    let relayed = credited.recv_timeout(std::time::Duration::from_secs(2));
    drop(parsing);
    credit.join().unwrap();
    assert_eq!(relayed, Ok(false));
    drop(core);
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn outbound_off_callbacks_mirror_caps_key_grants_and_ssh_peer_protection() {
    let root = crate::test_tmp().join(format!("apc-sec-p1-{}", crate::platform::random_hex()));
    let paths = Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, crate::api::CoreInfo { id: "here".into(), name: "here".into() }).unwrap();
    let network_id = [0x42u8; 32];
    let key1 = iroh::SecretKey::generate().public();
    let key2 = iroh::SecretKey::generate().public();
    let sandbox: Machine = serde_json::from_value(json!({
        "name": "sandbox", "target": format!("net:{key1}"), "id": "sb-core", "host": "net", "version": "test"
    }))
    .unwrap();
    let impostor: Machine = serde_json::from_value(json!({
        "name": "sandbox2", "target": format!("net:{key2}"), "id": "sb-core", "host": "net", "version": "test"
    }))
    .unwrap();
    core.lock().machines.push(sandbox.clone());

    let parent_id = core
        .lock()
        .reg
        .create(crate::terminals::NewTerminal { argv: vec!["sh".into()], ..Default::default() }, 0)
        .unwrap();
    let grant1 = grant_key(Some(network_id), &sandbox).unwrap();
    let grant2 = grant_key(Some(network_id), &impostor).unwrap();
    assert!(grant1.starts_with("net:"), "network grant keys must start with net:");
    assert_ne!(grant1, grant2, "network grant keys must bind to member key, not bare core id");
    assert_ne!(grant1, sandbox.id);
    // Insert grant1 (plus a legacy bare core-id grant that must not authorize a network line).
    let (link, _typed) = crate::runtime::Link::fake("fake");
    {
        let mut st = core.lock();
        st.holders.push(link);
        let t = st.reg.terminals.get_mut(&parent_id).unwrap();
        t.holder = Some("fake".into());
        t.afar.insert(grant1.clone());
        t.afar.insert(sandbox.id.clone());
        t.pid = Some(999999);
        st.screens.insert(parent_id, ghostty_vt::Terminal::new(80, 24, 1 << 20));
    }

    let (frames, mut rx) = mpsc::unbounded_channel();
    let line = Line::new(frames, None);
    let call_reply = |rx: &mut mpsc::UnboundedReceiver<Vec<u8>>| -> Value {
        let frame = rx.try_recv().expect("reply frame");
        serde_json::from_slice(&frame[wire::HEADER..]).unwrap()
    };

    // 1. Restricted peer: read, get, wait, and send --force are denied.
    for (id, method, params) in [
        (1, "terminal.read", json!({"terminal": "t1"})),
        (2, "terminal.get", json!({"terminal": "t1"})),
        (3, "terminal.wait", json!({"terminal": "t1", "timeout": 1})),
        (4, "terminal.send", json!({"terminal": "t1", "text": "x", "force": true})),
    ] {
        from_machine(
            core.clone(),
            sandbox.clone(),
            line.clone(),
            json!({"id": id, "method": method, "params": params}),
            grant1.clone(),
            true,
            None,
        )
        .await;
        let reply = call_reply(&mut rx);
        assert_eq!(reply["error"]["data"]["kind"], "denied", "{method}: {reply}");
    }

    from_machine(
        core.clone(),
        impostor.clone(),
        line.clone(),
        json!({"id": 5, "method": "terminal.get", "params": {"terminal": "t1"}}),
        grant2,
        false,
        None,
    )
    .await;
    assert_eq!(call_reply(&mut rx)["error"]["data"]["kind"], "denied");

    // 3. Home callbacks cannot wait on children. SSH callbacks may still force a send.
    from_machine(
        core.clone(),
        sandbox.clone(),
        line.clone(),
        json!({"id": 6, "method": "terminal.wait", "params": {"terminal": "t1", "children": "all", "timeout": 1}}),
        grant1.clone(),
        false,
        None,
    )
    .await;
    assert_eq!(call_reply(&mut rx)["error"]["data"]["kind"], "denied");
    let mut ssh = sandbox.clone();
    ssh.target = "ssh-box".into();
    from_machine(
        core.clone(),
        ssh.clone(),
        line.clone(),
        json!({"id": 7, "method": "terminal.send", "params": {"terminal": "t1", "text": "y", "force": true}}),
        ssh.id,
        false,
        None,
    )
    .await;
    let forced = call_reply(&mut rx);
    assert!(forced.get("result").is_some(), "SSH parent send --force: {forced}");

    // 4. Outbound-off refuses --force and any non-parent terminal id on terminal.send, but allows --wait.
    from_machine(
        core.clone(),
        sandbox.clone(),
        line.clone(),
        json!({"id": 8, "method": "terminal.send", "params": {"terminal": "t1", "text": "hi", "force": true}}),
        grant1.clone(),
        true,
        None,
    )
    .await;
    assert_eq!(call_reply(&mut rx)["error"]["data"]["kind"], "denied");

    from_machine(
        core.clone(),
        sandbox.clone(),
        line.clone(),
        json!({"id": 9, "method": "terminal.send", "params": {"terminal": "t1", "caller": "t1", "text": "hi", "wait": true, "timeout": 0.05}}),
        grant1.clone(),
        true,
        None,
    )
    .await;
    let wait_reply = call_reply(&mut rx);
    assert!(wait_reply.get("result").is_some(), "outbound-off send --wait to parent must be allowed: {wait_reply}");

    let other_id = {
        let mut st = core.lock();
        st.reg.create(crate::terminals::NewTerminal { argv: vec!["sh".into()], ..Default::default() }, 0).unwrap()
    };
    let other_addr = crate::terminals::address(other_id);
    from_machine(
        core.clone(),
        sandbox.clone(),
        line.clone(),
        json!({"id": 10, "method": "terminal.send", "params": {"terminal": other_addr, "text": "hi"}}),
        grant1.clone(),
        true,
        None,
    )
    .await;
    assert_eq!(call_reply(&mut rx)["error"]["data"]["kind"], "denied");

    // 5. Remote notes stay capped per parent at MAX_AFAR_NOTES_PER_PARENT (32)
    // and each note body is capped at MAX_AFAR_NOTE_BYTES on a UTF-8 boundary.
    let huge_utf8 = format!("a{}", "é".repeat(3000)); // 6001 bytes; 4095 is last valid char boundary <= 4096
    from_machine(
        core.clone(),
        sandbox.clone(),
        line.clone(),
        json!({"method": "notes", "params": {"parent": "t1", "text": huge_utf8}}),
        grant1.clone(),
        true,
        None,
    )
    .await;
    for i in 0..40 {
        from_machine(
            core.clone(),
            sandbox.clone(),
            line.clone(),
            json!({"method": "notes", "params": {"parent": "t1", "text": format!("msg-{i}")}}),
            grant1.clone(),
            true,
            None,
        )
        .await;
    }
    {
        let st = core.lock();
        let notes = &st.afar_notes[&parent_id];
        assert_eq!(notes.len(), MAX_AFAR_NOTES_PER_PARENT);
        assert_eq!(notes[0].text.len(), 4095);
        assert!(notes[0].text.starts_with("aé"));
        assert_eq!(notes[1].text, "msg-0");
    }

    // 5b. Restricted terminal.send skips last_send wait bookkeeping; unrestricted records it.
    from_machine(
        core.clone(),
        sandbox.clone(),
        line.clone(),
        json!({"id": 11, "method": "terminal.send", "params": {"terminal": "t1", "caller": "t9", "text": "report"}}),
        grant1.clone(),
        true,
        None,
    )
    .await;
    let reply = call_reply(&mut rx);
    assert!(reply.get("result").is_some(), "restricted send to parent should succeed: {reply}");
    assert!(core.lock().last_send.is_empty(), "restricted callbacks must not leave last_send records");

    from_machine(
        core.clone(),
        sandbox.clone(),
        line.clone(),
        json!({"id": 12, "method": "terminal.send", "params": {"terminal": "t1", "caller": "t9", "text": "hello"}}),
        grant1.clone(),
        false,
        None,
    )
    .await;
    let reply = call_reply(&mut rx);
    assert!(reply.get("result").is_some(), "unrestricted send to parent should succeed: {reply}");
    assert!(core.lock().last_send.contains_key(&(format!("{}/t9", sandbox.id), parent_id)));

    mirror_replace(
        &core,
        &sandbox,
        vec![
            json!("not-an-object"),
            json!({"address": "here/t1", "state": "live"}),
            json!({"address": "other/t2", "state": "live"}),
            json!({"address": "t3", "state": "live"}),
        ],
    );
    {
        let st = core.lock();
        let m = &st.mirrors[&sandbox.id];
        assert_eq!(m.len(), 1);
        assert!(m.contains_key("sandbox/t3"));
    }
    mirror_event(
        &core,
        &sandbox,
        json!({"type": "created", "terminal": "here/t1", "data": {"address": "here/t1", "state": "live"}}),
    );
    // Non-object created/restarted data must be ignored rather than panicking.
    mirror_event(&core, &sandbox, json!({"type": "created", "terminal": "t9", "data": [1, 2, 3]}));
    mirror_event(&core, &sandbox, json!({"type": "restarted", "terminal": "t9", "data": "bad"}));
    assert!(!core.lock().mirrors[&sandbox.id].contains_key("t1"));
    assert!(!core.lock().mirrors[&sandbox.id].contains_key("here/t1"));
    assert!(!core.lock().mirrors[&sandbox.id].contains_key("sandbox/t9"));
    // Retained-byte budget caps total mirrored data per machine.
    let big_title = "x".repeat(600_000);
    for i in 10..20 {
        mirror_event(
            &core,
            &sandbox,
            json!({"type": "created", "terminal": format!("t{i}"), "data": {"address": format!("t{i}"), "title": big_title}}),
        );
    }
    assert!(core.lock().mirror_bytes[&sandbox.id] <= MAX_MIRROR_TOTAL_BYTES);
    assert!(core.lock().mirrors[&sandbox.id].len() < 10, "retained mirror byte budget must reject excess records");
    let huge = vec![b'x'; MAX_MIRROR_LINE_BYTES + 1];
    assert!(!mirror_events(&core, &sandbox, &line, &huge), "oversized newline-free mirror buffer must close line");

    let ssh_conn = Arc::new(Conn::default());
    let net_conn = Arc::new(Conn::for_network());
    let peer_hello = json!({"core": {"id": "ssh-peer-1", "name": "box"}, "calls_you": "here"});
    assert!(peer_joined(&core, &ssh_conn, &peer_hello));
    assert!(!peer_joined(&core, &net_conn, &peer_hello), "network peer must not hijack an SSH peer route");
    // Disconnect the SSH peer with an empty outbox, but keep a live child whose parent is `box/t1`.
    let child_id = {
        let mut st = core.lock();
        st.reg
            .create(
                crate::terminals::NewTerminal {
                    argv: vec!["sh".into()],
                    parent: Some("box/t1".into()),
                    ..Default::default()
                },
                1,
            )
            .unwrap()
    };
    peer_left(&core, &ssh_conn);
    assert!(!peer_joined(&core, &net_conn, &peer_hello), "offline SSH peer with live children stays reserved");
    assert!(!core.lock().peers["ssh-peer-1"].network);
    // Once the child finishes (and has no un-noted news), network migration is allowed.
    {
        let mut st = core.lock();
        st.reg.finish(child_id, Some(0), None, "exited", 2);
    }
    assert!(peer_joined(&core, &net_conn, &peer_hello), "SSH peer with no line, outbox, or live children can migrate");

    drop(core);
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn tell_peer_frames_each_child_note_separately() {
    let root = crate::test_tmp().join(format!("apc-tell-peer-{}", crate::platform::random_hex()));
    let paths = Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, crate::api::CoreInfo { id: "here".into(), name: "here".into() }).unwrap();
    let (ptx, mut prx) = mpsc::unbounded_channel();
    let pline = Line::new(ptx, None);
    {
        let mut st = core.lock();
        st.peers.insert(
            "peer-1".into(),
            Peer { name: "desk".into(), calls_me: "box".into(), outbox: Vec::new(), network: true },
        );
        st.peer_lines.insert("peer-1".into(), (Arc::new(Conn::default()), pline));
        route::tell_peer(&core, &mut st, "desk/t1", &["<apc>note-1</apc>".into(), "<apc>note-2</apc>".into()]);
    }
    let f1 = prx.try_recv().expect("first child note frame");
    let f2 = prx.try_recv().expect("second child note frame");
    let m1: Value = serde_json::from_slice(&f1[wire::HEADER..]).unwrap();
    let m2: Value = serde_json::from_slice(&f2[wire::HEADER..]).unwrap();
    assert_eq!(m1["params"]["text"], "<apc>note-1</apc>");
    assert_eq!(m2["params"]["text"], "<apc>note-2</apc>");
    assert!(prx.try_recv().is_err());

    drop(core);
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn whoever_missed_changes_of_machines_gets_them_all_again() {
    let root = crate::test_tmp().join(format!("apc-machines-missed-{}", crate::platform::random_hex()));
    let paths = Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, crate::api::CoreInfo { id: "here".into(), name: "here".into() }).unwrap();
    let filter = Filter { machines: true, ..Default::default() };
    let (tx, mut rx) = mpsc::channel(4);
    core.subscribe(&mut core.lock(), filter.clone(), Sink::Plain { tx, behind: Arc::default() });
    let away = json!({"name": "away", "target": "away", "id": "a", "host": "away", "version": "0", "session": null});
    core.lock().machines.push(serde_json::from_value(away).unwrap());
    core.lock().lines.insert("a".into(), LineState::NeedsLogin { since_ms: 5 });
    drop(core.lock().machines.iter_mut()); // touched, but the same
    let mut hear = || rx.try_recv().ok().map(|line| serde_json::from_str::<Value>(&line).unwrap()["params"].clone());
    let states: Vec<_> =
        std::iter::from_fn(&mut hear).map(|e| (e["seq"].clone(), e["data"]["state"].clone())).collect();
    assert_eq!(states, [(json!(1), json!("connecting")), (json!(2), json!("needs_login"))]);
    let missed: Value = serde_json::from_str(&core.missed_line(&core.lock(), &filter)).unwrap();
    assert_eq!((&missed["method"], &missed["params"]["seq"]), (&json!("missed"), &json!(2)));
    assert_eq!(missed["params"]["machines"][0]["state"], "needs_login", "{missed}");
    drop(core);
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn only_this_cores_own_clients_manage_its_machines() {
    let root = crate::test_tmp().join(format!("apc-machines-own-{}", crate::platform::random_hex()));
    let paths = Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, crate::api::CoreInfo { id: "here".into(), name: "here".into() }).unwrap();
    for (name, paused) in [("on", false), ("off", true)] {
        let machine = json!({"name": name, "target": name, "id": name, "host": name, "version": "0", "session": null, "paused": paused});
        core.lock().machines.push(serde_json::from_value(machine).unwrap());
    }
    let dialed_in = Arc::new(Conn::default());
    assert!(peer_joined(&core, &dialed_in, &json!({"core": {"id": "afar", "name": "afar"}})));
    // A paired device or a network admin; it may have no core.
    let device = Arc::new(Conn::for_network());
    for conn in [&dialed_in, &device] {
        for (method, params) in [
            ("machine.update", json!({"machine": "on"})),
            ("machine.update", json!({"machine": "nobody"})),
            ("machine.disconnect", json!({"machine": "on"})),
            ("machine.connect", json!({"machine": "off"})),
            ("events.subscribe", json!({"machines": true})),
        ] {
            let call = crate::api::Call { core: &core, conn: Some(conn), peer: None, plain: None, can_wait: true };
            let refused = crate::api::dispatch(&call, method, params).await.unwrap_err();
            assert_eq!(refused.kind, "denied", "{method}: {}", refused.message);
        }
    }
    let st = core.lock();
    assert_eq!(st.machines.iter().map(|m| m.paused).collect::<Vec<_>>(), [false, true]);
    assert!(st.updating.is_empty() && st.lines.is_empty() && st.events.subs.is_empty());
    drop(st);
    peer_left(&core, &dialed_in);
    drop(core);
    let _ = std::fs::remove_dir_all(root);
}
