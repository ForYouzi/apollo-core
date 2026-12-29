//! What clients put into a terminal and take out of it: exact bytes, a cleared screen, text with its colors.

#![cfg(unix)] // The PTY programs here are Unix ones.

mod common;

use common::framed::Viewer;
use common::*;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// A local core with `rohan` added.
fn with_rohan() -> (Session, Session) {
    let rohan = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.json(&["machine", "add", "rohan"]);
    (rohan, s)
}

fn call(s: &Session, method: &str, params: Value) -> Value {
    s.connect().call(1, method, params)
}

fn write(s: &Session, t: &str, bytes: &[u8]) -> Value {
    call(s, "terminal.write", json!({"terminal": t, "data": apollo_core::put::encode(bytes)}))
}

fn read(s: &Session, t: &str, extra: &[&str]) -> Value {
    s.json(&[&["read", t], extra].concat())
}

fn shows(s: &Session, t: &str, needle: &str) {
    wait_until(needle, || read(s, t, &["--lines", "1000"])["text"].as_str().unwrap().contains(needle));
}

#[test]
fn written_bytes_reach_the_program_unchanged_and_in_order_with_keys() {
    let (_rohan, s) = with_rohan();
    let program = format!("stty raw -echo; printf ready; {BYTES}");
    for on in [&[][..], &["--on", "rohan"]] {
        let t = run(&s, &[on, &["sh", "-c", &program]].concat());
        shows(&s, &t, "ready");
        // A lone ESC, a NUL, a carriage return, bytes that are not UTF-8.
        let reply = write(&s, &t, b"\x1b\x00\r\xff\xfe");
        assert_eq!(reply["result"], json!({"written": 5, "turn": 0}), "{reply}");
        write(&s, &t, b"a");
        write(&s, &t, b"b");
        s.json(&["keys", &t, "c"]);
        shows(&s, &t, "63");
        let text = read(&s, &t, &["--lines", "100"])["text"].as_str().unwrap().to_string();
        let got: Vec<&str> = text.split_whitespace().skip(1).collect();
        assert_eq!(got, ["1b", "00", "0d", "ff", "fe", "61", "62", "63"], "{text}");
    }
}

#[test]
fn a_write_is_no_viewer_waits_for_no_draft_and_says_what_it_refuses() {
    let s = Session::new();
    let t = run(&s, &["sh", "-c", "stty raw -echo; printf ready; head -c 1048578 | wc -c; exec sleep 100"]);
    let mut v = Viewer::attach(&s, &t, 90, 30, json!({"size_control": true}));
    v.shows("ready");
    v.typed(b"x"); // a draft, and a key just now
    let started = Instant::now();
    assert_eq!(write(&s, &t, b"y")["result"]["written"], 1);
    assert!(slow_runner() || started.elapsed() < Duration::from_secs(2), "took {:?}", started.elapsed());
    v.drain(Duration::from_millis(200));
    let r = get(&s, &t);
    assert_eq!((r["cols"].as_u64(), r["rows"].as_u64(), v.leads), (Some(90), Some(30), Some(true)));

    let kind = |r: Value| r["error"]["data"]["kind"].as_str().unwrap_or_default().to_string();
    assert_eq!(kind(write(&s, &t, &vec![b'z'; (1 << 20) + 1])), "invalid_params");
    assert_eq!(kind(call(&s, "terminal.write", json!({"terminal": t, "data": "not base64!"}))), "invalid_params");
    assert_eq!(write(&s, &t, &vec![b'z'; 1 << 20])["result"]["written"], 1 << 20);
    shows(&s, &t, "1048578");
    s.json(&["kill", &t]);
    assert_eq!(kind(write(&s, &t, b"late")), "finished");
}

/// 500 lines, then a prompt that echoes what is typed and runs it on Enter.
const PROMPT: &str = "seq 500; printf 'prompt> '; IFS= read -r line; echo \"ran:$line\"; exec cat";

#[test]
fn clear_leaves_only_the_line_with_the_cursor() {
    let (_rohan, s) = with_rohan();
    let long = "w".repeat(100); // over three rows at 40 columns
    for (on, typed) in [(&[][..], "half"), (&[], &long), (&["--on", "rohan"], "half")] {
        let t = run(&s, &[on, &["sh", "-c", PROMPT]].concat());
        let mut v = Viewer::attach(&s, &t, 40, 10, json!({"history": 1000}));
        v.shows("prompt>");
        v.typed(typed.as_bytes());
        shows(&s, &t, typed);
        v.until("the typed text", |v| v.text().replace('\n', "").contains(typed));
        assert!(v.text().contains("\n495\n"), "history: {}", v.text());

        let reply = call(&s, "terminal.clear", json!({"terminal": t}));
        assert_eq!(reply["result"], json!({"cleared": true}), "{reply}");
        let left = read(&s, &t, &["--lines", "1000"]);
        assert_eq!(left["text"], format!("prompt> {typed}"));
        assert_eq!(left["complete"], true, "what was cleared is not missing: {left}");
        v.until("the cleared screen", |v| !v.text().contains("495"));
        assert_eq!(v.text().replace('\n', ""), format!("prompt> {typed}"), "and nothing in its scrollback");

        v.typed(b"\r");
        shows(&s, &t, &format!("ran:{typed}"));
        v.until("what it ran", |v| v.text().replace('\n', "").contains("ran:"));
        assert!(!v.text().contains("495"));
    }
}

#[test]
fn clear_also_drops_the_rows_below_the_cursor_and_keeps_its_place_and_colors() {
    let s = Session::new();
    // A menu under the prompt, a scroll region, the cursor back on the prompt in red.
    let body = "seq 30; printf '\\033[2;9r\\033[5;1Hprompt> \\033[6;1Hmenu one\\r\\nmenu two\\033[31m\\033[5;9H'; \
                IFS= read -r line; printf 'after\\033[0m'; exec cat";
    s.json(&["server", "start"]);
    let params = json!({"argv": ["sh", "-c", body], "size": {"cols": 40, "rows": 10}});
    let t = call(&s, "terminal.run", params)["result"]["address"].as_str().unwrap().to_string();
    let mut v = Viewer::attach(&s, &t, 40, 10, json!({}));
    v.shows("menu two");
    let out = s.apc(&["clear", &t]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    v.until("the cleared screen", |v| !v.text().contains("menu"));
    v.typed(b"go\r");
    shows(&s, &t, "after");
    assert_eq!(read(&s, &t, &["--lines", "100"])["text"], "prompt> go\nafter");
    let styled = read(&s, &t, &["--ansi"]);
    assert!(styled["text"].as_str().unwrap().contains("\x1b[38;5;1mafter"), "still red: {styled}");
}

#[test]
fn clear_loses_nothing_a_program_prints_meanwhile_and_cuts_no_sequence_in_two() {
    let s = Session::new();
    let body =
        script(&s, "seq 1 1000; w go; seq 1001 100000; printf 'end \\033[3'; read -r _; printf '1mred'; exec cat");
    let t = run(&s, &["sh", "-c", &body]);
    let mut v = Viewer::attach(&s, &t, 40, 10, json!({}));
    // One for sure, and as many as fit while the rest is printed.
    shows(&s, &t, "1000");
    let mut cleared = u32::from(call(&s, "terminal.clear", json!({"terminal": t}))["result"]["cleared"] == true);
    touch(&s, "go");
    while !read(&s, &t, &[])["text"].as_str().unwrap().contains("end") {
        cleared += u32::from(call(&s, "terminal.clear", json!({"terminal": t}))["result"]["cleared"] == true);
    }
    let text = read(&s, &t, &["--lines", "100000"])["text"].as_str().unwrap().to_string();
    let numbers: Vec<u32> = text.lines().filter_map(|l| l.parse().ok()).collect();
    let first = 100_001 - numbers.len() as u32;
    assert!(cleared > 0 && first > 1, "cleared {cleared} times, left from {first}");
    assert_eq!(numbers, (first..=100_000).collect::<Vec<_>>());
    // The last clear can come after everything: then only its line is left.
    let last = if numbers.is_empty() { "end" } else { "100000\nend" };
    v.until("the end", |v| v.text().trim_end().ends_with(last));

    // Now it stopped inside a color: the rest still counts.
    assert_eq!(call(&s, "terminal.clear", json!({"terminal": t}))["result"]["cleared"], true);
    write(&s, &t, b"\r");
    shows(&s, &t, "red");
    assert!(read(&s, &t, &["--ansi"])["text"].as_str().unwrap().contains("\x1b[38;5;1mred"));

    // An image that never ends leaves no room for a clear.
    let t = run(&s, &["sh", "-c", "seq 3; printf 'image\\033_Gm=1;AAAA'; exec cat"]);
    shows(&s, &t, "image");
    let refused = call(&s, "terminal.clear", json!({"terminal": t}));
    assert_eq!(refused["error"]["data"]["kind"], "unavailable", "{refused}");
    assert_eq!(read(&s, &t, &[])["text"], "1\n2\n3\nimage");
}

#[test]
fn a_full_screen_program_is_not_cleared() {
    let (rohan, s) = with_rohan();
    let numbers: String = (1..=300).map(|n| format!("line {n}\n")).collect();
    for (on, home) in [(&[][..], &s), (&["--on", "rohan"], &rohan)] {
        let file = home.root.join("numbers");
        std::fs::write(&file, &numbers).unwrap();
        let t = run(&s, &[on, &["less", file.to_str().unwrap()]].concat());
        shows(&s, &t, "line 100");
        let before = read(&s, &t, &[]);
        let reply = call(&s, "terminal.clear", json!({"terminal": t}));
        assert_eq!(reply["result"], json!({"cleared": false}), "{reply}");
        assert_eq!(read(&s, &t, &[]), before);
    }
}

#[test]
fn a_read_can_carry_styles_and_links() {
    let (_rohan, s) = with_rohan();
    let body = "printf 'plain \\033[1;31mbold red\\033[0m end\\r\\n\\033[44mblue\\r\\nstill blue\\033[0m\\r\\n'; \
                printf 'see \\033]8;;https://example.com/a\\033\\\\the \\033[4mpage\\033[0m\\033]8;;\\033\\\\ now\\r\\n'; exec cat";
    for on in [&[][..], &["--on", "rohan"]] {
        let t = run(&s, &[on, &["sh", "-c", body]].concat());
        shows(&s, &t, "see the page now");
        let plain = "plain bold red end\nblue\nstill blue\nsee the page now";
        assert_eq!(read(&s, &t, &[])["text"], plain);
        for lines in ["0", "100"] {
            let styled = read(&s, &t, &["--ansi", "--lines", lines]);
            let text = styled["text"].as_str().unwrap();
            let rows: Vec<&str> = text.split('\n').collect();
            assert_eq!(rows[0], "plain \x1b[0m\x1b[1m\x1b[38;5;1mbold red\x1b[0m end");
            assert_eq!(rows[1..3], ["\x1b[0m\x1b[48;5;4mblue\x1b[0m", "\x1b[0m\x1b[48;5;4mstill blue\x1b[0m"]);
            let link = "\x1b]8;;https://example.com/a\x1b\\the \x1b[0m\x1b[4mpage\x1b[0m\x1b]8;;\x1b\\";
            assert_eq!(rows[3], format!("see {link} now"));
            let how = if lines == "0" { "screen" } else { "history" };
            assert_eq!((styled["how"].as_str(), styled["complete"].as_bool()), (Some(how), Some(true)), "{styled}");
        }
        // The person's command prints it as it is.
        let out = String::from_utf8(s.apc(&["read", &t, "--ansi"]).stdout).unwrap();
        assert!(out.contains("\x1b[38;5;1mbold red"), "{out:?}");
    }
    let reply = call(&s, "terminal.read", json!({"terminal": "t1", "format": "html"}));
    assert_eq!(reply["error"]["data"]["kind"], "invalid_params", "{reply}");
}

#[test]
fn a_styled_read_finds_links_in_long_history_and_after_the_program_ended() {
    let s = Session::new();
    let link = |n: &str| format!("\\033]8;;https://example.com/{n}\\033\\\\page-{n}\\033]8;;\\033\\\\");
    let body = format!("printf '{}\\r\\n'; seq 400; printf '{}\\r\\n'", link("first"), link("last"));
    let t = run(&s, &["sh", "-c", &body]);
    wait_until("it finished", || get(&s, &t)["state"] == "finished");
    let styled = read(&s, &t, &["--ansi", "--lines", "1000"]);
    let text = styled["text"].as_str().unwrap();
    for (row, n) in [(0, "first"), (401, "last")] {
        let expected = format!("\x1b]8;;https://example.com/{n}\x1b\\page-{n}\x1b]8;;\x1b\\");
        assert_eq!(text.split('\n').nth(row), Some(expected.as_str()));
    }
}

#[test]
fn a_read_gives_lines_or_the_rows_they_take_on_the_screen() {
    let (_rohan, s) = with_rohan();
    let long = format!("{} {}", "a".repeat(199), "b".repeat(250));
    let program =
        format!("i=1; while [ $i -le 200 ]; do echo line $i; i=$((i+1)); done; echo '{long}'; exec sleep 100");
    for on in [&[][..], &["--on", "rohan"]] {
        let t = run(&s, &[on, &["sh", "-c", &program]].concat());
        shows(&s, &t, "bbb");
        let lines = |extra: &[&str]| -> Vec<String> {
            let text = read(&s, &t, extra)["text"].as_str().unwrap().to_string();
            text.lines().map(String::from).collect()
        };
        let joined = lines(&["--lines", "50"]);
        assert_eq!((joined.last(), joined.len()), (Some(&long), 170), "{joined:?}");
        // 200 columns: three rows.
        let rows = lines(&["--lines", "50", "--rows"]);
        assert_eq!(rows[167..], ["a".repeat(199), "b".repeat(200), "b".repeat(50)]);
        assert_eq!((rows[0].as_str(), rows.len()), ("line 34", 170));
        assert_eq!(lines(&["--lines", "50", "--rows", "--ansi"]), rows);
        assert_eq!(lines(&["--rows"]).len(), 120, "the screen alone");
    }
}

#[test]
fn a_finished_program_that_left_more_than_a_read_may_have_is_not_called_complete() {
    let s = Session::new();
    let t = run(&s, &["sh", "-c", "i=1; while [ $i -le 1500 ]; do echo line $i; i=$((i+1)); done"]);
    wait_until("finished", || get(&s, &t)["state"] == "finished");
    for extra in [&[][..], &["--rows"]] {
        for (lines, complete) in [("900", true), ("1000", true), ("1001", false), ("5000", false)] {
            let r = read(&s, &t, &[&["--lines", lines], extra].concat());
            assert_eq!(r["complete"], complete, "{lines} {extra:?}");
        }
    }
}

#[test]
fn a_core_that_does_not_know_a_way_to_read_is_not_asked_for_it() {
    use std::io::{BufRead, BufReader, Write};
    // One of v0.0.1 would ignore it, and scroll all the same.
    let s = Session::new();
    std::fs::create_dir_all(s.socket().parent().unwrap()).unwrap();
    let listener = std::os::unix::net::UnixListener::bind(s.socket()).unwrap();
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let heard = asked.clone();
    let knows = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let known = knows.clone();
    std::thread::spawn(move || {
        for (connection, stream) in listener.incoming().flatten().enumerate() {
            for line in BufReader::new(&stream).lines().map_while(Result::ok) {
                let request: Value = serde_json::from_str(&line).unwrap();
                let method = request["method"].as_str().unwrap().to_string();
                let result = match method.as_str() {
                    "hello" if known.load(std::sync::atomic::Ordering::SeqCst) => json!({"features": ["read_modes"]}),
                    "hello" => json!({"features": ["framed"]}),
                    _ => json!({"text": "read", "complete": true, "how": "history", "stopped": true}),
                };
                heard.lock().unwrap().push((connection, method));
                writeln!(&stream, "{}", json!({"jsonrpc": "2.0", "id": request["id"], "result": result})).unwrap();
            }
        }
    });
    for extra in [&["--rows"][..], &["--scroll", "never"], &["--scroll", "idle"]] {
        let (_, error) = s.err(&[&["--json", "read", "t1"], extra].concat());
        assert_eq!(error["error"]["kind"], "needs_update", "{error}");
    }
    assert!(!asked.lock().unwrap().iter().any(|(_, method)| method == "terminal.read"));
    assert_eq!(read(&s, "t1", &["--lines", "10"])["text"], "read");
    // The core that says it knows is the one that reads, even if another takes over in between.
    knows.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(read(&s, "t1", &["--rows"])["text"], "read");
    let asked = asked.lock().unwrap();
    let [.., (first, hello), (second, method)] = &asked[..] else { panic!("{asked:?}") };
    assert_eq!((first, hello.as_str(), method.as_str()), (second, "hello", "terminal.read"));
    std::fs::remove_file(s.socket()).unwrap();
}
