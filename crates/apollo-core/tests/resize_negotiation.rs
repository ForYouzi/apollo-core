#![cfg(unix)]

mod common;

use apollo_core::wire;
use common::framed::{Framed, Viewer};
use common::*;
use serde_json::json;
use std::time::Duration;

#[test]
fn every_typing_viewer_and_the_observers_that_ask_get_the_grid_first() {
    let owner = Session::new();
    let t = run(&owner, &["sleep", "100"]);
    let _leader = Viewer::attach(&owner, &t, 80, 24, json!({}));
    let mut relay = Session::new();
    relay.env.push(fake_ssh(&relay, &[("owner", &owner)]));
    relay.json(&["machine", "add", "owner"]);
    let mut client = Session::new();
    client.env.push(fake_ssh(&client, &[("relay", &relay)]));
    client.json(&["machine", "add", "relay"]);
    for (session, terminal) in [(&owner, t.clone()), (&client, format!("relay/owner/{t}"))] {
        for (observe, requested) in [(true, true), (true, false), (false, false), (false, true)] {
            let mut conn = Framed::open(session);
            let reply = conn.call(
                "terminal.attach",
                json!({
                    "terminal": terminal, "cols": 80, "rows": 24,
                    "observe": observe, "resumed": true, "size_control": requested
                }),
            );
            let enabled = !observe || requested;
            assert_eq!(reply["result"]["size_control"], enabled, "{reply}");
            if enabled {
                let channel = reply["result"]["channel"].as_u64().unwrap() as u32;
                assert!(conn.stash.is_empty(), "reply must precede stream frames");
                let grid = vec![80, 0, 24, 0, 0];
                assert_eq!(conn.read(Duration::from_secs(5)), Some((channel, wire::SIZE_CONTROL, grid)));
            }
        }
    }
}

#[test]
fn a_program_sees_the_pixels_of_its_terminal_and_new_ones_when_only_the_cell_changes() {
    let s = Session::new();
    s.json(&["server", "start"]);
    let program = "import fcntl, signal, struct, termios\n\
        def show(*_):\n    \
            rows, cols, x, y = struct.unpack('HHHH', fcntl.ioctl(0, termios.TIOCGWINSZ, bytes(8)))\n    \
            print(f'<{cols}x{rows} {x}x{y}>', flush=True)\n\
        signal.signal(signal.SIGWINCH, show)\nshow()\nwhile True: signal.pause()\n";
    let argv = ["python3", "-c", program];
    let display = json!({"cell": [7, 14]});
    let started = s.connect().call(
        1,
        "terminal.run",
        json!({"argv": argv, "size": {"cols": 80, "rows": 24}, "display": display}),
    );
    let t = started["result"]["address"].as_str().unwrap_or_else(|| panic!("{started}")).to_string();
    let last = || text(&s, &t).trim_end().rsplit('\n').next().unwrap_or_default().to_string();
    wait_until("the pixels it started with", || last() == "<80x24 560x336>");

    let mut v = Viewer::attach(&s, &t, 80, 24, json!({"display": {"cell": [9, 18]}}));
    wait_until("the viewer's cells, same grid", || last() == "<80x24 720x432>");
    v.conn.send(v.channel, wire::FACTS, br#"{"cell":[10,20]}"#);
    wait_until("another cell size alone", || last() == "<80x24 800x480>");
    v.conn.send(v.channel, wire::RESIZE, &[100, 0, 30, 0]);
    wait_until("another grid", || last() == "<100x30 1000x600>");

    // What a viewer told outlives the core, also when it crashed and makes the program redraw.
    drop(v);
    s.json(&["server", "restart"]);
    let _next = Viewer::attach(&s, &t, 90, 30, json!({}));
    wait_until("a viewer that doesn't say", || last() == "<90x30 900x600>");
    std::thread::sleep(Duration::from_millis(2200)); // the record is saved within 2 s
    let core = s.json(&["server", "status"])["pid"].as_i64().unwrap();
    unsafe { libc::kill(core as i32, libc::SIGKILL) };
    wait_until("core gone", || !s.connect_ok());
    wait_until("redrawn with its pixels", || {
        let text = text(&s, &t);
        text.contains("<90x29 900x580>")
            || text.trim_end().ends_with("<90x30 900x600>") && text.matches("<90x30").count() > 1
    });
    assert!(!text(&s, &t).contains(" 0x0>"), "{}", text(&s, &t));
}
