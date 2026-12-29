#![cfg(unix)]

//! What a viewer that attaches, falls behind or comes back is sent first.

mod common;

use apollo_core::wire;
use common::framed::{Framed, Viewer};
use common::*;
use serde_json::{Value, json};
use std::time::Duration;

const DOTS: &str = "of the history ..............................................";

/// `GHOSTTY_KEY_ESCAPE`.
const ESCAPE: i32 = 120;

/// The codec this build of Ghostty decodes, as core publishes it.
fn codec(s: &Session) -> String {
    s.json(&["server", "start"]);
    let hello = s.connect().call(1, "hello", json!({}));
    hello["result"]["codec"].as_str().unwrap_or_else(|| panic!("hello names no codec: {hello}")).into()
}

fn snapshot(s: &Session) -> Value {
    json!({"paint": "snapshot", "codec": codec(s), "size_control": true})
}

fn keeps_history(s: &Session, mb: u32) {
    let config = s.root.join("config/apollo-core/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(config, format!("history_mb = {mb}\n")).unwrap();
}

/// Core's own screen with all its history.
fn whole(s: &Session, t: &str) -> String {
    s.json(&["read", t, "--lines", "1000000"])["text"].as_str().unwrap().trim_end().to_string()
}

/// Fails with where two long texts part, not with both.
fn same(theirs: &str, ours: &str) {
    let (mut a, mut b) = (theirs.trim_end().lines(), ours.trim_end().lines());
    for n in 1.. {
        match (a.next(), b.next()) {
            (None, None) => return,
            (theirs, ours) => assert_eq!(theirs, ours, "line {n}"),
        }
    }
}

/// Numbered lines from `from` to `to`.
fn lines(from: usize, to: usize) -> String {
    format!("awk 'BEGIN {{ for (i = {from}; i <= {to}; i++) print \"line \" i \" {DOTS}\" }}'")
}

#[test]
fn a_snapshot_viewer_gets_the_history_links_keyboard_and_an_unfinished_sequence() {
    let s = Session::new();
    keeps_history(&s, 20);
    // Each pair: how the output stops, and how it goes on.
    for (n, (cut, rest, title)) in [
        ("printf '\\033]2;'; head -c 600 /dev/zero | tr '\\0' T", "printf 'END\\007after'", true),
        ("printf 'price \\342\\202'", "printf '\\254 after'", false),
    ]
    .into_iter()
    .enumerate()
    {
        let program = script(
            &s,
            &format!(
                "{}; printf '\\033]8;;https://example.com/target\\033\\\\link\\033]8;;\\033\\\\\\n'; \
                 r state=working:app=paint; printf '\\033[>1u\\033[>1u'; {cut}; touch {}/ready{n}; w go{n}; {rest}; sleep 100",
                lines(1, 5000),
                s.root.display(),
            ),
        );
        let t = run(&s, &["sh", "-c", &program]);
        wait_until("the cut", || s.root.join(format!("ready{n}")).exists());
        std::thread::sleep(Duration::from_millis(200));
        let mut v = Viewer::attach(&s, &t, 80, 24, snapshot(&s));
        assert_eq!(v.attached["paint"], "snapshot", "{}", v.attached);
        v.until("the snapshot", |v| v.snapshots == 1);
        v.drain(Duration::from_millis(200));
        assert_eq!(v.leads, Some(true), "the size notice came");
        same(&v.text(), &whole(&s, &t));
        let first = v.text().lines().next().map(String::from);
        assert_eq!(first.as_deref(), Some(format!("line 1 {DOTS}").as_str()));
        let again = v.screen.snapshot().unwrap();
        assert!(again.windows(26).any(|w| w == b"https://example.com/target"), "the link lost its target");
        let reports = v.screen.take_status_reports();
        assert!(reports.iter().any(|r| r.state == "working" && r.app == "paint"), "{reports:?}");

        touch(&s, &format!("go{n}"));
        v.shows("after");
        same(&v.text(), &whole(&s, &t));
        assert!(!v.text().contains('\u{fffd}'), "{}", v.text());
        assert_eq!(v.screen.title().ends_with("TTEND"), title, "{:?}", v.screen.title());
        assert_eq!(v.screen.encode_key(ESCAPE, 0, "", 0), b"\x1b[27u");
        v.screen.write(b"\x1b[<u");
        assert_eq!(v.screen.encode_key(ESCAPE, 0, "", 0), b"\x1b[27u", "the keyboard stack lost a level");
        v.screen.write(b"\x1b[<u");
        assert_eq!(v.screen.encode_key(ESCAPE, 0, "", 0), b"\x1b");
    }
}

#[test]
fn a_snapshot_viewer_that_fell_behind_gets_its_history_back() {
    let s = Session::new();
    let program = script(&s, &format!("echo ready; w go; {}; echo DONE; sleep 100", lines(1, 400_000)));
    let t = run(&s, &["sh", "-c", &program]);
    let mut v = Viewer::attach(&s, &t, 80, 24, snapshot(&s));
    v.shows("ready");
    v.credit = false;
    touch(&s, "go");
    wait_until("the flood", || text(&s, &t).contains("DONE"));
    v.drain(Duration::from_millis(100));
    v.credit = true;
    v.conn.send(v.channel, wire::CREDIT, &(wire::WINDOW as u32).to_le_bytes());
    v.shows("DONE");
    v.drain(Duration::from_millis(200));
    assert_eq!(v.snapshots, 2, "one to attach, one after it fell behind");
    // The live bytes after the snapshot took more lines out of core's history than out of the viewer's.
    let (theirs, ours) = (v.text(), whole(&s, &t));
    assert!(ours.lines().count() > 2000, "{}", ours.lines().count());
    same(&theirs[theirs.trim_end().len() - ours.len()..], &ours);
}

#[test]
fn a_snapshot_viewer_is_cleared_with_the_terminal() {
    let s = Session::new();
    let program = script(&s, &format!("{}; printf 'prompt> '; w go; echo after; sleep 100", lines(1, 2000)));
    let t = run(&s, &["sh", "-c", &program]);
    let mut v = Viewer::attach(&s, &t, 80, 24, snapshot(&s));
    v.shows("prompt>");
    v.conn.call("terminal.clear", json!({"terminal": t}));
    v.until("the cleared screen", |v| v.text().trim_end() == "prompt>");
    touch(&s, "go");
    v.shows("after");
    assert_eq!(v.text().trim_end(), "prompt> after", "nothing of the history is left");
    same(&v.text(), &whole(&s, &t));
    assert_eq!(v.screen.cursor(), (0, 1, false));
}

#[test]
fn a_viewer_with_another_codec_gets_the_ansi_paint() {
    let s = Session::new();
    let t = run(&s, &["sh", "-c", "echo hello; sleep 100"]);
    wait_until("hello", || text(&s, &t).contains("hello"));
    let ours = codec(&s);
    let (version, commit) = ours.split_once('-').unwrap();
    assert!(version.parse::<u16>().is_ok() && commit.len() == 40, "{ours}");
    for extra in [
        json!({"paint": "snapshot", "codec": format!("{version}-{}", "0".repeat(40))}),
        json!({"paint": "snapshot"}),
        json!({"codec": ours}),
    ] {
        let mut v = Viewer::attach(&s, &t, 80, 24, extra.clone());
        assert_eq!(v.attached["paint"], "ansi", "{extra}");
        v.shows("hello");
        assert_eq!((v.snapshots, v.raw[0]), (0, 0x18), "{extra}");
    }
}

#[test]
fn a_snapshot_waits_for_the_end_of_a_sequence_too_long_to_replay() {
    let s = Session::new();
    let program = script(
        &s,
        &format!(
            "echo before; printf '\\033_Gm=1;'; head -c 100000 /dev/zero | tr '\\0' A; touch {}/ready; \
             w go; printf 'AAAA\\033\\\\\\r\\nafter'; w end; printf '\\033_Gm=1;'; head -c 100000 /dev/zero | tr '\\0' A; \
             touch {}/ready2; w exit",
            s.root.display(),
            s.root.display()
        ),
    );
    let t = run(&s, &["sh", "-c", &program]);
    wait_until("the image", || s.root.join("ready").exists());
    std::thread::sleep(Duration::from_millis(200));
    let mut v = Viewer::attach(&s, &t, 80, 24, snapshot(&s));
    v.drain(Duration::from_millis(200));
    assert_eq!((v.attached["paint"].as_str(), v.snapshots, v.received), (Some("snapshot"), 0, 0));
    touch(&s, "go");
    v.shows("after");
    assert_eq!((v.snapshots, v.text().trim_end()), (1, whole(&s, &t).as_str()));

    // The program ends inside the next one: its last screen still arrives.
    touch(&s, "end");
    wait_until("the second image", || s.root.join("ready2").exists());
    std::thread::sleep(Duration::from_millis(200));
    let mut late = Viewer::attach(&s, &t, 80, 24, snapshot(&s));
    touch(&s, "exit");
    late.until("the end", |v| v.closed.is_some());
    assert_eq!(late.text().trim_end(), "before\n\nafter");
}

#[test]
fn a_snapshot_reaches_a_viewer_on_another_machine_and_again_after_a_dropped_line() {
    let rohan = Session::new();
    keeps_history(&rohan, 20);
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.env.push(("APC_RECONNECT_MS".into(), "200".into()));
    s.json(&["machine", "add", "rohan"]);
    let program = format!("{}; echo ready; read l; echo got-$l; sleep 100", lines(1, 5000));
    let t = run(&s, &["--on", "rohan", "sh", "-c", &program]);
    wait_until("ready", || text(&rohan, "t1").contains("ready"));
    let mut v = Viewer::attach(&s, &t, 80, 24, snapshot(&s));
    assert_eq!(v.attached["paint"], "snapshot", "{}", v.attached);
    v.shows("ready");
    same(&v.text(), &whole(&rohan, "t1"));
    assert!(v.received > wire::WINDOW, "more than a stream starts with");

    std::fs::write(s.root.join("down"), "").unwrap();
    rohan.json(&["server", "restart"]);
    v.shows("[line to rohan lost; reconnecting...]");
    std::fs::remove_file(s.root.join("down")).unwrap();
    v.until("the second snapshot", |v| v.snapshots == 2);
    v.typed(b"hi\r");
    v.shows("got-hi");
    same(&v.text(), &whole(&rohan, "t1"));

    let mut other = Framed::open(&s);
    let params = json!({"terminal": t, "cols": 80, "rows": 24, "paint": "snapshot", "codec": "1-other"});
    assert_eq!(other.call("terminal.attach", params)["result"]["paint"], "ansi");
}

#[test]
fn a_paint_larger_than_the_backlog_limit_arrives_whole_and_slows_nobody() {
    let s = Session::new();
    keeps_history(&s, 300);
    let program = script(&s, &format!("{}; echo ready; w go; echo live; sleep 100", lines(1, 175_000)));
    let t = run(&s, &["sh", "-c", &program]);
    wait_until("the text", || text(&s, &t).contains("ready"));
    let all = whole(&s, &t);
    assert!(
        all.len() > 12 << 20 && all.lines().count() == 175_001,
        "{} bytes, {} lines",
        all.len(),
        all.lines().count()
    );
    let ansi = json!({"history": 1_000_000, "size_control": true});
    let mut slow: Vec<_> =
        [ansi, snapshot(&s)].into_iter().map(|extra| Viewer::attach(&s, &t, 80, 24, extra)).collect();
    let mut other = Viewer::attach(&s, &t, 80, 24, json!({"observe": true}));
    touch(&s, "go");
    let start = std::time::Instant::now();
    other.shows("live");
    assert!(start.elapsed() < Duration::from_secs(1), "held up for {:?}", start.elapsed());
    for v in &mut slow {
        assert!(v.received <= wire::WINDOW, "sent past credit");
        v.screen = ghostty_vt::Terminal::new(80, 24, 300 << 20);
        v.until("more than the limit", |v| v.received > wire::MAX_PENDING);
        v.drain(Duration::from_millis(500));
        same(&v.text(), &format!("{all}\nlive"));
    }
}
