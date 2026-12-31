#![cfg(unix)]
mod common;

use apollo_core::wire;
use common::framed::Viewer;
use common::*;
use serde_json::{Value, json};
use std::time::Duration;

fn shows_images() -> Value {
    json!({"display": {"graphics": true}})
}

#[test]
fn automatic_replies_do_not_take_the_size() {
    let s = Session::new();
    let log = s.root.join("input");
    let program = format!(
        "stty raw -echo; dd bs=1 of={} </dev/tty 2>/dev/null & printf ready; \
         for n in 0 1 2; do while [ ! -e {}/query$n ]; do sleep 0.02; done; \
         printf '\\033[?2048l\\033[?2048h\\033_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\\033\\\\'; done; wait",
        log.display(),
        s.root.display()
    );
    let t = run(&s, &["sh", "-c", &program]);
    let mut idle = Viewer::attach(&s, &t, 80, 24, shows_images());
    idle.shows("ready");
    let mut leader = Viewer::attach(&s, &t, 100, 30, shows_images());
    leader.shows("ready");
    for round in 0..3 {
        idle.raw.clear();
        leader.raw.clear();
        touch(&s, &format!("query{round}"));
        idle.until("kitty query", |v| v.raw.windows(6).any(|w| w == b"AAAA\x1b\\"));
        leader.until("kitty query", |v| v.raw.windows(6).any(|w| w == b"AAAA\x1b\\"));
        for viewer in [&mut idle, &mut leader] {
            let replies = viewer.screen.take_responses();
            assert!(!replies.is_empty());
            viewer.conn.send(viewer.channel, wire::AUTOMATIC_INPUT, &replies);
            viewer.conn.call("terminal.get", json!({"terminal": t}));
            assert_eq!(get(&s, &t)["cols"], 100);
        }
    }
    leader.conn.send(leader.channel, wire::AUTOMATIC_INPUT, b"done");
    wait_until("program received replies", || input(&log).ends_with("done"));
    assert_eq!(input(&log).matches(";OK").count(), 3);
    // Every possible frame boundary is safe, including a delayed lone ESC.
    for byte in b"\x1bP1+r544e=787465726d\x1b\\\x1b[48;24;80;384;640t" {
        idle.conn.send(idle.channel, wire::AUTOMATIC_INPUT, &[*byte]);
    }
    idle.conn.send(idle.channel, wire::AUTOMATIC_INPUT, b"\x1b");
    idle.conn.call("terminal.get", json!({"terminal": t}));
    std::thread::sleep(Duration::from_millis(100));
    idle.conn.send(idle.channel, wire::AUTOMATIC_INPUT, b"[48;24;80;384;640t");
    idle.conn.call("terminal.get", json!({"terminal": t}));
    assert_eq!(get(&s, &t)["cols"], 100);
    idle.conn.send(idle.channel, wire::AUTOMATIC_INPUT, b"split");
    wait_until("replies in pieces", || input(&log).ends_with("split"));
    assert!(!input(&log).contains("48;24;80"), "a follower's grid reached the program: {:?}", input(&log));
    idle.typed(b"x");
    wait_until("typing takes size", || get(&s, &t)["cols"] == 80);
    leader.conn.send(leader.channel, wire::FOCUS, &[1]);
    wait_until("focus takes size", || get(&s, &t)["cols"] == 100);
    idle.conn.send(idle.channel, wire::RESIZE, &[90, 0, 25, 0]);
    wait_until("real resize takes size", || get(&s, &t)["cols"] == 90);
    leader.typed(b"\x1b");
    wait_until("Escape key takes size", || get(&s, &t)["cols"] == 100);
    idle.typed(b"\x1b[A");
    wait_until("arrow key takes size", || get(&s, &t)["cols"] == 90);
}

/// Of two windows on one terminal, the one that a person leaves tells it last.
#[test]
fn a_program_hears_of_lost_focus_only_when_no_viewer_has_it() {
    let s = Session::new();
    let log = s.root.join("input");
    let program = format!("stty raw -echo; printf '\\033[?1004hready'; exec dd bs=1 of={} 2>/dev/null", log.display());
    let t = run(&s, &["sh", "-c", &program]);
    let mut windows = [80, 100].map(|cols| Viewer::attach(&s, &t, cols, 24, json!({})));
    for window in &mut windows {
        window.shows("ready");
    }
    let mut focus = |window: usize, has: u8| {
        let window = &mut windows[window];
        window.conn.send(window.channel, wire::FOCUS, &[has]);
        window.conn.call("terminal.get", json!({"terminal": t}));
    };
    focus(0, 1);
    focus(1, 1);
    focus(0, 0);
    wait_until("both gains", || input(&log) == "\x1b[I\x1b[I");
    focus(1, 0);
    wait_until("the last one lost it", || input(&log) == "\x1b[I\x1b[I\x1b[O");
    // One that went away has none.
    focus(0, 1);
    focus(1, 1);
    let [mut first, mut second] = windows;
    first.conn.send(first.channel, wire::CLOSE, &[]);
    first.conn.call("terminal.get", json!({"terminal": t}));
    second.conn.send(second.channel, wire::FOCUS, &[0]);
    wait_until("lost", || input(&log).matches("\x1b[O").count() == 2);
}

/// A person closes one window and goes on in another, which joins passively.
#[test]
fn who_comes_after_the_last_window_takes_the_size() {
    let s = Session::new();
    let t = run(&s, &["sh", "-c", "printf ready; exec sleep 300"]);
    let cols = || get(&s, &t)["cols"].as_u64().unwrap();
    let passive = json!({"resumed": true});
    let mut first = Viewer::attach(&s, &t, 100, 30, json!({}));
    first.shows("ready");
    let mut beside = Viewer::attach(&s, &t, 80, 24, passive.clone());
    beside.shows("ready");
    drop(first);
    let _third = Viewer::attach(&s, &t, 70, 24, passive.clone());
    assert_eq!(cols(), 100, "another one is still there, so nobody just takes it");
    beside.typed(b"x");
    wait_until("the second leads", || cols() == 80);
    drop((beside, _third));
    wait_until("nobody is there", || {
        let next = Viewer::attach(&s, &t, 90, 24, passive.clone());
        drop(next);
        cols() == 90
    });

    // After a restart it can be anybody that comes back first.
    for planned in [true, false] {
        let leader = Viewer::attach(&s, &t, 120, 24, json!({}));
        wait_until("it leads", || cols() == 120);
        let core = s.json(&["server", "status"])["pid"].as_i64().unwrap();
        if planned {
            s.json(&["server", "restart"]);
        } else {
            unsafe { libc::kill(core as i32, libc::SIGKILL) };
        }
        wait_until("the next core", || s.json(&["server", "status"])["pid"] != core);
        drop(leader);
        let _other = Viewer::attach(&s, &t, 60, 24, passive.clone());
        assert_eq!(cols(), 120, "planned: {planned}");
    }
}

/// Kitty's query, then DA1: how programs learn whether images work (an answer
/// before DA1 says yes). The core answers DA1, the viewer the query.
fn image_probe(s: &Session, log: &std::path::Path, rounds: usize) -> String {
    let rounds = (0..rounds).map(|n| n.to_string()).collect::<Vec<_>>().join(" ");
    let body = format!(
        "stty raw -echo; dd bs=1 of={} </dev/tty 2>/dev/null & printf ready; \
         for n in {rounds}; do w probe$n; printf '\\033_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\\033\\\\\\033[c'; done; wait",
        log.display()
    );
    run(s, &["sh", "-c", &script(s, &body)])
}

const DA1: &str = "\x1b[?62;22c";

fn input(log: &std::path::Path) -> String {
    String::from_utf8_lossy(&std::fs::read(log).unwrap_or_default()).into_owned()
}

#[test]
fn image_answers_arrive_before_the_replies_after_them() {
    let mut s = Session::new();
    // Only the viewer's answer can let DA1 go in time.
    s.env.push(("APC_IMAGE_ANSWER_MS".into(), "60000".into()));
    let log = s.root.join("input");
    let t = image_probe(&s, &log, 2);
    let mut viewer = Viewer::attach(&s, &t, 80, 24, shows_images());
    viewer.shows("ready");
    // As automatic input, and as typing from a viewer that can't tell.
    for (round, kind) in [wire::AUTOMATIC_INPUT, wire::DATA].into_iter().enumerate() {
        touch(&s, &format!("probe{round}"));
        viewer.until("query", |v| v.raw.windows(6).filter(|w| *w == b"AAAA\x1b\\").count() == round + 1);
        let replies = viewer.screen.take_responses();
        assert!(String::from_utf8_lossy(&replies).contains(";OK"), "the viewer answers: {replies:?}");
        viewer.conn.send(viewer.channel, kind, &replies);
        wait_until("DA1", || input(&log).matches(DA1).count() == round + 1);
        let input = input(&log);
        let start = if round == 0 { 0 } else { input.find(DA1).unwrap() + DA1.len() };
        let this = &input[start..];
        assert!(this.find(";OK").is_some_and(|ok| ok < this.find(DA1).unwrap()), "round {round}: {this:?}");
    }
}

#[test]
fn two_viewers_reply_once_per_image_query_even_when_one_is_late_or_detaches() {
    let mut s = Session::new();
    s.env.push(("APC_IMAGE_ANSWER_MS".into(), "60000".into()));
    let log = s.root.join("input");
    let t = image_probe(&s, &log, 3);
    let mut first = Viewer::attach(&s, &t, 80, 24, shows_images());
    let mut second = Viewer::attach(&s, &t, 80, 24, shows_images());
    first.shows("ready");
    second.shows("ready");
    let send = |v: &mut Viewer, bytes: &[u8]| v.conn.send(v.channel, wire::AUTOMATIC_INPUT, bytes);
    let read_probe = |v: &mut Viewer, round: usize| {
        v.until("query", |v| v.raw.windows(6).filter(|w| *w == b"AAAA\x1b\\").count() == round + 1);
        v.screen.take_responses()
    };

    touch(&s, "probe0");
    let first_reply = read_probe(&mut first, 0);
    let late_reply = read_probe(&mut second, 0);
    let reply = std::str::from_utf8(&first_reply).unwrap();
    assert_eq!(reply, "\x1b_Gi=31;OK\x1b\\");
    send(&mut first, &first_reply);
    let mut expected = format!("{reply}{DA1}");
    wait_until("first reply and DA1", || input(&log).contains(DA1));
    assert_eq!(input(&log), expected);

    touch(&s, "probe1");
    let first_reply = read_probe(&mut first, 1);
    let second_reply = read_probe(&mut second, 1);
    for byte in late_reply {
        send(&mut second, &[byte]);
    }
    send(&mut second, b"late");
    expected.push_str("late");
    wait_until("late reply processed", || input(&log).ends_with("late"));
    assert_eq!(input(&log), expected, "the old reply must neither reach the PTY nor release DA1");
    send(&mut second, &second_reply);
    second.conn.call("terminal.get", json!({"terminal": t}));
    first.typed(&first_reply);
    send(&mut first, b"both");
    expected.push_str(&format!("{reply}{DA1}both"));
    wait_until("both viewers answered", || input(&log).ends_with("both"));
    assert_eq!(input(&log), expected);

    touch(&s, "probe2");
    let first_reply = read_probe(&mut first, 2);
    let second_reply = read_probe(&mut second, 2);
    send(&mut second, &second_reply[..4]);
    second.conn.send(second.channel, wire::CLOSE, b"");
    second.conn.call("terminal.get", json!({"terminal": t}));
    send(&mut first, &first_reply);
    expected.push_str(&format!("{reply}{DA1}"));
    wait_until("remaining viewer answered", || input(&log).matches(DA1).count() == 3);
    assert_eq!(input(&log), expected);
}

#[test]
fn core_answers_an_image_when_the_last_viewer_that_could_detaches() {
    let mut s = Session::new();
    s.env.push(("APC_IMAGE_ANSWER_MS".into(), "60000".into()));
    let log = s.root.join("input");
    let t = image_probe(&s, &log, 2);
    let mut observer = Viewer::attach(&s, &t, 40, 15, json!({"observe": true}));
    for (round, close) in [true, false].into_iter().enumerate() {
        let mut viewer = Viewer::attach(&s, &t, 80, 24, shows_images());
        viewer.shows("ready");
        touch(&s, &format!("probe{round}"));
        viewer.until("query", |v| v.raw.windows(6).any(|w| w == b"AAAA\x1b\\"));
        let answered = format!("\x1b_Gi=31;OK\x1b\\{DA1}");
        assert_eq!(input(&log), answered.repeat(round));
        if close {
            viewer.conn.send(viewer.channel, wire::CLOSE, b"");
            viewer.until("closed", |v| v.closed.is_some());
        }
        drop(viewer);
        wait_until("core's answer on detach", || input(&log) == answered.repeat(round + 1));
        assert_eq!(get(&s, &t)["cols"], 80);
    }
    observer.shows("ready");
}

#[test]
fn core_answers_an_image_soon_when_the_viewer_does_not() {
    let s = Session::new();
    let log = s.root.join("input");
    let t = image_probe(&s, &log, 1);
    let mut viewer = Viewer::attach(&s, &t, 80, 24, shows_images());
    viewer.shows("ready");
    touch(&s, "probe0");
    viewer.until("query", |v| v.raw.windows(6).any(|w| w == b"AAAA\x1b\\"));
    wait_until_for("an answer", Duration::from_secs(2), || input(&log).contains(DA1));
    assert_eq!(input(&log), format!("\x1b_Gi=31;OK\x1b\\{DA1}"));
}

#[test]
fn a_moving_mouse_holds_no_message() {
    let s = Session::new();
    let t = run(
        &s,
        &[
            "sh",
            "-c",
            "stty -echo; printf '\\033[?1003h\\033[?1006hready'; read -r line; echo \"got $line\"; sleep 100",
        ],
    );
    let mut viewer = Viewer::attach(&s, &t, 80, 24, json!({}));
    viewer.shows("ready");
    let (stop, sending) = (std::sync::atomic::AtomicBool::new(false), std::time::Instant::now());
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut at = 1;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                at = at % 60 + 1;
                viewer.conn.send(viewer.channel, wire::DATA, format!("\x1b[<35;{at};5M").as_bytes());
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        std::thread::sleep(Duration::from_millis(300));
        let sent = s.apc(&["send", &t, "hello"]);
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(sent.status.success(), "{}", String::from_utf8_lossy(&sent.stderr));
    });
    assert!(sending.elapsed() < Duration::from_secs(3), "{:?}", sending.elapsed());
    wait_until("the message", || text(&s, &t).contains("hello"));
}
