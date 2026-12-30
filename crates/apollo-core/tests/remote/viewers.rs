//! Viewers here on terminals there.

use super::*;

#[test]
fn attaching_to_a_terminal_on_another_machine() {
    let (rohan, s) = with_rohan();
    let t = run(&s, &["--on", "rohan", "sh", "-c", "echo ready; read l; echo got-$l; read l"]);
    let size = |s: &Session, t: &str| (get(s, t)["cols"].as_u64(), get(s, t)["rows"].as_u64());

    let mut v = Viewer::attach(&s, &t, 100, 30, json!({}));
    v.shows("ready");
    assert_eq!(size(&rohan, "t1"), (Some(100), Some(30)), "the viewer's size reaches the program there");
    v.typed(b"hi\r");
    v.shows("got-hi");
    v.conn.send(v.channel, wire::CLOSE, b"");
    v.until("the relay closed", |v| v.closed.is_some());
    let mut v = Viewer::attach(&s, &t, 80, 24, json!({"size_control": true, "resumed": true}));
    v.shows("got-hi");
    assert_eq!((v.leads, v.screen.size()), (Some(true), (80, 24)), "the one before closed its view");
    v.typed(b"bye\r");
    v.until("the end", |v| v.closed.is_some());
}

#[test]
fn remote_observer_receives_grid_and_paint_including_after_reconnect() {
    let (rohan, s) = with_rohan();
    let t = run(&s, &["--on", "rohan", "sh", "-c", "echo retained; exec sleep 100"]);
    wait_until("retained", || text(&rohan, "t1").contains("retained"));
    let mut leader = Viewer::attach(&rohan, "t1", 12, 24, json!({}));
    let mut observer = Viewer::attach(&s, &t, 11, 10, json!({"observe": true, "size_control": true}));
    observer.shows("retained");
    assert_eq!(observer.screen.size(), (12, 24));
    leader.conn.send(leader.channel, wire::RESIZE, &[80, 0, 24, 0]);
    observer.until("the new grid", |v| v.screen.size() == (80, 24));
    std::fs::write(s.root.join("down"), "").unwrap();
    rohan.json(&["server", "restart"]);
    wait_until("remote disconnected", || s.json(&["machine", "ls"])["machines"][0]["state"] == "unreachable");
    observer.shows("[line to rohan lost; reconnecting...]");
    let mut leader = Viewer::attach(&rohan, "t1", 90, 30, json!({}));
    std::fs::remove_file(s.root.join("down")).unwrap();
    observer.until("the grid and paint after the reconnect", |v| {
        v.screen.size() == (90, 30) && v.text().contains("retained") && !v.text().contains("reconnecting")
    });
    leader.conn.send(leader.channel, wire::RESIZE, &[100, 0, 40, 0]);
    observer.until("the next grid", |v| v.screen.size() == (100, 40));
}

#[test]
fn a_viewer_there_keeps_up_past_one_window_of_output() {
    let (_rohan, s) = with_rohan();
    let t = run(&s, &["--on", "rohan", "sh", "-c", "read l; seq 1 100000; echo all-done; sleep 100"]);
    let mut v = Viewer::attach(&s, &t, 100, 30, json!({}));
    v.typed(b"go\r");
    v.shows("all-done");
    assert!(v.received > apollo_core::wire::WINDOW, "more than a stream starts with");
}

#[test]
fn reconnect_preserves_a_viewers_scrollback() {
    let (rohan, s) = with_rohan();
    let script = r"echo ready; read l; printf '\033[2J\033[Htop-row\nsecond-row\nthird-row\nfourth-row\nbottom-row'; exec sleep 100";
    let t = run(&s, &["--on", "rohan", "sh", "-c", script]);
    let mut viewer = Viewer::attach(&s, &t, 12, 5, json!({}));
    viewer.shows("ready");
    viewer.typed(b"start\r");
    viewer.shows("bottom-row");
    let before = viewer.text();
    assert_eq!(before.matches("top-row").count(), 1, "{before:?}");

    let down = s.root.join("down");
    std::fs::write(&down, "").unwrap();
    rohan.apc(&["server", "restart"]);
    wait_until("rohan unreachable", || s.json(&["machine", "ls"])["machines"][0]["state"] == "unreachable");
    viewer.shows("[line lost]");
    assert_eq!(viewer.text(), before.replace("bottom-row", "[line lost]"));
    let notice_end = viewer.raw.len();

    std::fs::remove_file(down).unwrap();
    viewer.until("the screen replays", |v| String::from_utf8_lossy(&v.raw[notice_end..]).contains("bottom-row"));
    let after = viewer.text();
    eprintln!("Before reconnect: {before:?}\nAfter reconnect: {after:?}");
    assert_eq!(after, before, "the reconnect must not add the old screen or notice to history");
}

#[test]
fn a_viewer_rides_out_a_dropped_line_without_reattaching() {
    let (rohan, s) = with_rohan();
    let t = run(&s, &["--on", "rohan", "sh", "-c", "echo ready; while read l; do echo got-$l; done"]);
    let mut v = Viewer::attach(&s, &t, 100, 30, json!({}));
    v.shows("ready");
    std::fs::write(s.root.join("down"), "").unwrap();
    rohan.apc(&["server", "restart"]); // the line drops; the program keeps running there
    wait_until("rohan unreachable", || s.json(&["machine", "ls"])["machines"][0]["state"] == "unreachable");
    v.shows("lost"); // the viewer hears it, and stays open
    assert!(v.closed.is_none(), "the stream stays open while the line is down");
    std::fs::remove_file(s.root.join("down")).unwrap();
    // A live machine line does not mean this viewer has been reattached yet.
    // Probe until input reaches the program through this viewer's stream.
    wait_until("the viewer's input back", || {
        v.typed(b"probe\r");
        text(&rohan, "t1").contains("got-probe")
    });
    v.typed(b"after\r");
    v.shows("got-after"); // same viewer, typing and output both ways again
}

#[test]
fn returning_viewers_keep_the_last_active_viewers_size() {
    let (rohan, s) = with_rohan();
    let mark = rohan.root.join("mark");
    let body = format!("while :; do cat {} 2>/dev/null; sleep 0.05; done", mark.display());
    let t = run(&s, &["--on", "rohan", "sh", "-c", &body]);
    let mut viewers: Vec<_> = (0..8).map(|_| Viewer::attach(&s, &t, 200, 120, json!({}))).collect();
    let size = || (get(&rohan, "t1")["cols"].as_u64().unwrap(), get(&rohan, "t1")["rows"].as_u64().unwrap());
    let active = &mut viewers[0];
    active.conn.send(active.channel, apollo_core::wire::RESIZE, &[109, 0, 33, 0]);
    wait_until("the visible viewer leads", || size() == (109, 33));

    std::fs::write(s.root.join("down"), "").unwrap();
    rohan.apc(&["server", "restart"]);
    wait_until("rohan unreachable", || s.json(&["machine", "ls"])["machines"][0]["state"] == "unreachable");
    std::fs::remove_file(s.root.join("down")).unwrap();
    wait_until("rohan back", || s.json(&["machine", "ls"])["machines"][0]["state"] == "connected");
    std::fs::write(&mark, "MARK-restored\n").unwrap();
    for viewer in &mut viewers {
        viewer.shows("MARK-restored");
    }
    assert_eq!(size(), (109, 33), "a hidden viewer must not take the size on recovery");
}

#[test]
fn a_viewer_back_after_a_dropped_line_does_not_take_the_size() {
    let (rohan, s) = with_rohan();
    let mark = rohan.root.join("mark");
    let shows_mark = format!("while :; do cat {} 2>/dev/null; sleep 0.05; done", mark.display());
    let t = run(&s, &["--on", "rohan", "sh", "-c", &shows_mark]);
    let size = |t: &str| (get(&rohan, t)["cols"].as_u64().unwrap(), get(&rohan, t)["rows"].as_u64().unwrap());
    let mut away = Viewer::attach(&s, &t, 100, 30, json!({}));
    away.conn.send(away.channel, apollo_core::wire::RESIZE, &[120, 0, 40, 0]);
    wait_until("its latest size there", || size("t1") == (120, 40));

    std::fs::write(s.root.join("down"), "").unwrap();
    rohan.apc(&["server", "restart"]);
    wait_until("rohan unreachable", || s.json(&["machine", "ls"])["machines"][0]["state"] == "unreachable");
    let mut here = Viewer::attach(&rohan, "t1", 80, 24, json!({}));
    assert_eq!(size("t1"), (80, 24));
    std::fs::remove_file(s.root.join("down")).unwrap();
    wait_until("rohan back", || s.json(&["machine", "ls"])["machines"][0]["state"] == "connected");
    std::fs::write(&mark, "MARK-back\n").unwrap();
    away.shows("MARK-back"); // reattached there
    assert_eq!(size("t1"), (80, 24), "coming back is not activity");

    here.conn.send(here.channel, wire::CLOSE, b"");
    here.until("the far-end viewer detached", |v| v.closed.is_some());
    assert_eq!(size("t1"), (80, 24), "leaving keeps the last grid");
    away.conn.send(away.channel, wire::FOCUS, &[1]);
    wait_until("focus claims the preferred grid", || size("t1") == (120, 40));
}
