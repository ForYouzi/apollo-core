#![cfg(unix)]

//! Kitty images: who answers a program about them, and who still sees them later.

mod common;

use apollo_core::wire;
use common::framed::Viewer;
use common::*;
use serde_json::{Value, json};
use std::time::Duration;

const QUERY: &str = "\\033_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\\033\\\\";
const OK: &str = "\x1b_Gi=31;OK\x1b\\";
const DA1: &str = "\x1b[?62;22c";

fn shows_images() -> Value {
    json!({"display": {"graphics": true, "cell": [10, 20]}, "size_control": true})
}

/// Starts `body` with its input going to a file, which the second value reads.
fn program(s: &Session, body: &str) -> (String, impl Fn() -> String + use<>) {
    let file = s.root.join("input");
    let _ = std::fs::remove_file(&file);
    let body = format!("stty raw -echo; ({body}) & cat > {}", file.display());
    let t = run(s, &["sh", "-c", &script(s, &body)]);
    (t, move || String::from_utf8_lossy(&std::fs::read(&file).unwrap_or_default()).into_owned())
}

/// `input` is exactly `expected`, and stays so.
fn gets(input: &impl Fn() -> String, expected: &str) {
    let start = std::time::Instant::now();
    while input().len() < expected.len() && start.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(input(), expected);
}

#[test]
fn core_answers_an_image_query_when_no_viewer_shows_images() {
    let s = Session::new();
    let body = format!("printf '{QUERY}\\033[c'; w again; printf '{QUERY}\\033[c'");
    let (t, input) = program(&s, &body);
    gets(&input, &format!("{OK}{DA1}"));
    // A viewer that didn't say it shows images may answer anyway: once is enough.
    let mut v = Viewer::attach(&s, &t, 80, 24, json!({}));
    touch(&s, "again");
    wait_until("core's answer", || input().len() >= 2 * (OK.len() + DA1.len()));
    v.conn.send(v.channel, wire::AUTOMATIC_INPUT, OK.as_bytes());
    v.conn.send(v.channel, wire::AUTOMATIC_INPUT, b"x");
    gets(&input, &format!("{OK}{DA1}{OK}{DA1}x"));
}

#[test]
fn a_viewer_without_images_leaves_an_image_query_without_an_answer() {
    let s = Session::new();
    let input = s.root.join("input");
    let rounds: String = (0..5).map(|n| format!("w go{n}; printf '{QUERY}\\033[c'; ")).collect();
    let body = format!("stty raw -echo; ({rounds}) & cat > {}", input.display());
    s.json(&["server", "start"]);
    let params = json!({"argv": ["sh", "-c", script(&s, &body)], "display": {"graphics": false}});
    let t = s.connect().call(1, "terminal.run", params)["result"]["address"].as_str().unwrap().to_string();
    let read = || std::fs::read_to_string(&input).unwrap_or_default();
    // Said at the start, with nobody attached; and still known after a restart.
    touch(&s, "go0");
    gets(&read, DA1);
    s.json(&["server", "restart"]);
    touch(&s, "go1");
    gets(&read, &DA1.repeat(2));
    // One beside it that shows images answers.
    let mut leader = Viewer::attach(&s, &t, 80, 24, json!({"display": {"graphics": false}}));
    let mut shows =
        Viewer::attach(&s, &t, 80, 24, json!({"display": {"graphics": true}, "observe": false, "resumed": true}));
    touch(&s, "go2");
    shows.until("the query", |v| v.raw.windows(6).any(|w| w == b"AAAA\x1b\\"));
    shows.conn.send(shows.channel, wire::AUTOMATIC_INPUT, OK.as_bytes());
    let so_far = format!("{DA1}{DA1}{OK}{DA1}");
    gets(&read, &so_far);
    shows.conn.send(shows.channel, wire::CLOSE, &[]);
    touch(&s, "go3");
    gets(&read, &format!("{so_far}{DA1}"));
    // The one that leads can say otherwise later.
    leader.conn.send(leader.channel, wire::FACTS, br#"{"graphics":true}"#);
    leader.raw.clear();
    touch(&s, "go4");
    leader.until("the query", |v| v.raw.windows(6).any(|w| w == b"AAAA\x1b\\"));
    leader.conn.send(leader.channel, wire::AUTOMATIC_INPUT, OK.as_bytes());
    gets(&read, &format!("{so_far}{DA1}{OK}{DA1}"));
}

#[test]
fn a_query_is_answered_once_when_a_viewer_arrives_in_between() {
    let s = Session::new();
    let body = format!(
        "printf '{QUERY}'; w cut; printf '\\033_Gi=31,s=1,v=1,a=q,t=d,f=24;AA'; touch {}/half; w rest; \
         printf 'AA\\033\\\\\\033[c'",
        s.root.display()
    );
    let (t, input) = program(&s, &body);
    gets(&input, OK);
    touch(&s, "cut");
    wait_until("half a query", || s.root.join("half").exists());
    std::thread::sleep(Duration::from_millis(200));
    // It gets the rest of the second query, and nothing of the first.
    let mut v = Viewer::attach(&s, &t, 80, 24, shows_images());
    touch(&s, "rest");
    v.until("the query", |v| v.raw.ends_with(b"AAAA\x1b\\"));
    assert_eq!(String::from_utf8_lossy(&v.raw).matches("a=q").count(), 1);
    v.conn.send(v.channel, wire::AUTOMATIC_INPUT, OK.as_bytes());
    gets(&input, &format!("{OK}{OK}{DA1}"));
}

#[test]
fn a_viewer_whose_line_was_lost_answers_only_what_it_is_asked_from_then_on() {
    let mut rohan = Session::new();
    rohan.env.push(("APC_IMAGE_ANSWER_MS".into(), "60000".into()));
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.env.push(("APC_RECONNECT_MS".into(), "200".into()));
    s.json(&["machine", "add", "rohan"]);
    let (there, input) = program(&rohan, &format!("w go; printf '{QUERY}\\033[c'; w again; printf '{QUERY}\\033[c'"));
    let mut v = Viewer::attach(&s, &format!("rohan/{there}"), 80, 24, shows_images());
    v.drain(Duration::from_millis(200));
    touch(&rohan, "go");
    let asked = |v: &Viewer, times| v.raw.windows(6).filter(|w| *w == b"AAAA\x1b\\").count() == times;
    v.until("the query", |v| asked(v, 1));
    std::fs::write(s.root.join("down"), "").unwrap();
    rohan.json(&["server", "restart"]);
    v.shows("[line to rohan lost; reconnecting...]");
    let core = format!("{OK}{DA1}");
    gets(&input, &core);
    v.raw.clear();
    std::fs::remove_file(s.root.join("down")).unwrap();
    v.until("the new paint", |v| v.raw.windows(4).any(|w| w == b"\x1b[!p"));
    v.conn.send(v.channel, wire::AUTOMATIC_INPUT, OK.as_bytes());
    gets(&input, &core);
    touch(&rohan, "again");
    v.until("the next query", |v| asked(v, 1));
    let mine = "\x1b_Gi=31;EPERM:mine\x1b\\";
    v.conn.send(v.channel, wire::AUTOMATIC_INPUT, mine.as_bytes());
    gets(&input, &format!("{core}{mine}{DA1}"));
}

#[test]
fn a_file_on_the_programs_machine_is_never_named_to_a_viewer() {
    let rohan = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.json(&["machine", "add", "rohan"]);
    let padding = "a=q,".repeat(200);
    // Whole, in pieces, by shared memory, with too long a header, and aborted.
    let body = format!(
        "w go; printf 'one\\033_Gi=31,a=q,t=f,f=100;L3NlY3JldA==\\033\\\\two'; \
         printf '\\033_Gi=31,t='; sleep 0.1; printf 't,a=q;L3Nl'; touch {}/half; w rest; printf 'Y3JldA==\\033'; sleep 0.1; \
         printf '\\\\three\\033_Ga=q,t=s,i=31;L3NlY3JldA==\\033\\\\four\\033_G{padding}i=31,t=f;L3NlY3JldA==\\033\\\\five\
         \\033_Gt=f;L3NlY3JldA==\\030six\\033_Gt=f;L3NlY3JldA==\\033[1mseven\\033_Ga=T,U=1,i=3;QUJD\\033\\\\end\\033[c'",
        rohan.root.display()
    );
    let (there, input) = program(&rohan, &body);
    let far = format!("rohan/{there}");
    let mut viewers =
        vec![Viewer::attach(&s, &far, 80, 24, shows_images()), Viewer::attach(&rohan, &there, 80, 24, shows_images())];
    touch(&rohan, "go");
    wait_until("half of the second", || rohan.root.join("half").exists());
    std::thread::sleep(Duration::from_millis(200));
    viewers.push(Viewer::attach(&s, &far, 80, 24, shows_images()));
    touch(&rohan, "rest");
    for v in &mut viewers {
        v.until("the end", |v| v.raw.ends_with(b"end"));
        let raw = String::from_utf8_lossy(&v.raw).into_owned();
        assert!(!raw.contains("L3Nl") && !raw.contains("Y3Jl") && !raw.contains("t=f"), "{raw:?}");
        assert!(raw.contains("\x1b_Ga=T,U=1,i=3;QUJD\x1b\\"), "other images still pass: {raw:?}");
        assert!(v.text().starts_with("onetwothreefourfivesixsevenend"), "{:?}", v.text());
    }
    // Core says so itself, so a program that asks can send the data instead.
    wait_until("the answers", || input().contains(DA1));
    assert_eq!(input().matches("i=31;EINVAL").count(), 4, "{:?}", input());
}

/// `apc attach` to a terminal of this session, for a shell that isn't in it.
fn attach_from_outside(s: &Session, t: &str) -> String {
    let env: Vec<String> = ["run", "state", "config"]
        .iter()
        .zip(["XDG_RUNTIME_DIR", "XDG_STATE_HOME", "XDG_CONFIG_HOME"])
        .map(|(dir, name)| format!("{name}={}", s.root.join(dir).display()))
        .collect();
    format!("exec env -u APC_TERMINAL_ID {} APC_SESSION=test {BIN} attach {t}", env.join(" "))
}

#[test]
fn apc_attach_says_whether_the_terminal_it_runs_in_shows_images() {
    let s = Session::new();
    let (t, input) = program(&s, &format!("w go; printf '{QUERY}\\033[c'; w again; printf '{QUERY}\\033[c'"));
    let outside = Session::new();
    let attach = attach_from_outside(&s, &t);
    let mine = "\x1b_Gi=31;EPERM:mine\x1b\\";
    for (shows, go, expected) in [(true, "go", format!("{mine}{DA1}")), (false, "again", format!("{mine}{DA1}{DA1}"))] {
        let console = run(&outside, &["sh", "-c", &script(&outside, &format!("w {go}; {attach}"))]);
        let mut v = Viewer::attach(&outside, &console, 80, 24, shows_images());
        touch(&outside, go);
        // This terminal answers the questions of `apc attach`, then the program's.
        v.until("the questions", |v| v.raw.windows(6).any(|w| w == b"AAAA\x1b\\"));
        let asked = String::from_utf8_lossy(&v.raw).into_owned();
        let id = asked.split("_Gi=").nth(1).unwrap().split(',').next().unwrap();
        let answer = format!("\x1b_Gi={id};{}\x1b\\", if shows { "OK" } else { "ENOTSUP:no" });
        v.raw.clear(); // its own first paint starts like the one of `apc attach`
        v.conn.send(v.channel, wire::AUTOMATIC_INPUT, answer.as_bytes());
        v.until("the attached screen", |v| v.raw.windows(4).any(|w| w == b"\x1b[!p"));
        v.raw.clear();
        touch(&s, go);
        if shows {
            v.until("the query", |v| v.raw.windows(6).any(|w| w == b"AAAA\x1b\\"));
            v.conn.send(v.channel, wire::AUTOMATIC_INPUT, mine.as_bytes());
        }
        gets(&input, &expected);
        outside.json(&["kill", &console]);
    }
}

#[test]
fn what_the_terminal_around_apc_attach_answers_is_not_typing() {
    let mut s = Session::new();
    s.env.push(("APC_IMAGE_ANSWER_MS".into(), "60000".into()));
    // A question that only a terminal can answer, and one about images.
    let (t, input) = program(
        &s,
        &format!(
            "w go; printf '\\033P+q544e\\033\\\\{QUERY}\\033[c'; \
        w both; printf '\\033_Ga=q,i=31,e=T,U=1\\033\\\\{QUERY}\\033[c'"
        ),
    );
    let outside = Session::new();
    let attach = attach_from_outside(&s, &t);
    let console = run(&outside, &["sh", "-c", &script(&outside, &format!("w go; {attach}"))]);
    let mut v = Viewer::attach(&outside, &console, 80, 24, shows_images());
    touch(&outside, "go");
    v.until("its own questions", |v| v.raw.windows(6).any(|w| w == b"AAAA\x1b\\"));
    let asked = String::from_utf8_lossy(&v.raw).into_owned();
    let id = asked.split("_Gi=").nth(1).unwrap().split(',').next().unwrap();
    v.conn.send(v.channel, wire::AUTOMATIC_INPUT, format!("\x1b_Gi={id};OK\x1b\\").as_bytes());
    v.until("the attached screen", |v| v.raw.windows(4).any(|w| w == b"\x1b[!p"));
    let mut leader = Viewer::attach(&s, &t, 100, 30, json!({}));
    wait_until("the other viewer leads", || get(&s, &t)["cols"] == 100);
    v.raw.clear();
    touch(&s, "go");
    v.until("the query", |v| v.raw.windows(6).any(|w| w == b"AAAA\x1b\\"));
    // One too long to be kept whole on the way, one in the middle of typed keys.
    let long = format!("\x1bP1+r544e={}\x1b\\", "78".repeat(400));
    v.conn.send(v.channel, wire::DATA, format!("{long}{OK}").as_bytes());
    gets(&input, &format!("{long}{OK}{DA1}"));
    assert_eq!(get(&s, &t)["cols"], 100, "answers don't take the size");
    // A slow line can hold up the rest of an answer.
    let late = "\x1b]52;c;aGk=\x1b\\";
    for part in [&long[..9], &long[9..700], &long[700..], &late[..7], &late[7..]] {
        v.conn.send(v.channel, wire::DATA, part.as_bytes());
        std::thread::sleep(Duration::from_millis(150));
    }
    gets(&input, &format!("{long}{OK}{DA1}{long}{late}"));
    assert_eq!(get(&s, &t)["cols"], 100, "nor do the parts of one");
    v.typed(b"key");
    let so_far = format!("{long}{OK}{DA1}{long}{late}key");
    gets(&input, &so_far);
    assert_eq!(get(&s, &t)["cols"], 80, "keys do");
    // Pasted text stays what it is, whatever it looks like and however it is cut.
    let looks =
        [OK, "\x1b]11;rgb:1/2/3\x07", "\x1b[48;24;80;384;640t", "\x1b[6;18;9t", "\x1b[I", "\x1b[?62;22c"].concat();
    let pastes = [
        format!("a\x1b[200~x{looks}y\x1b[201~b"),
        format!("\x1b[200~\x1b]0;{}\x1b[201~c", "z".repeat(600)),
        "\x1b[200~\x1b_G\x1b[201~d".into(),
    ];
    let pasted = pastes.concat();
    v.typed(pasted.as_bytes());
    gets(&input, &format!("{so_far}{pasted}"));
    for part in
        [&pastes[0][..9], &pastes[0][9..18], &pastes[0][18..pastes[0].len() - 3], &pastes[0][pastes[0].len() - 3..]]
    {
        v.typed(part.as_bytes());
        std::thread::sleep(Duration::from_millis(150));
    }
    // Behind it, answers are told from keys again. Two that come together stay together: the
    // first is for the question about a feature, the second for the other with the same ID.
    leader.conn.send(leader.channel, wire::FOCUS, &[1]);
    wait_until("the other viewer leads again", || get(&s, &t)["cols"] == 100);
    v.raw.clear();
    touch(&s, "both");
    v.until("both questions", |v| v.raw.windows(6).any(|w| w == b"AAAA\x1b\\"));
    let no = "\x1b_Gi=31;EINVAL:no\x1b\\";
    v.typed(format!("{no}{OK}").as_bytes());
    gets(&input, &format!("{so_far}{pasted}{}{no}{OK}{DA1}", pastes[0]));
    assert_eq!(get(&s, &t)["cols"], 100);
    leader.drain(Duration::from_millis(50));
}

/// Red and green over blue and white, as a PNG.
const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEklEQVR4nGP4z8DAAMIM/4EAAB/uBfsL2WiLAAAAAElFTkSuQmCC";
const PIXELS: [u8; 16] = [255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255];

fn with_snapshot(s: &Session) -> Value {
    let codec = s.connect().call(1, "hello", json!({}))["result"]["codec"].clone();
    let mut params = shows_images();
    params["paint"] = "snapshot".into();
    params["codec"] = codec;
    params
}

/// Viewers with each kind of paint, from a new attach.
fn late_viewers(s: &Session, t: &str) -> Vec<Viewer> {
    let mut ansi = shows_images();
    ansi["history"] = 1000.into();
    let attach = |extra| {
        let mut v = Viewer::attach(s, t, 80, 24, extra);
        v.drain(Duration::from_millis(300));
        v
    };
    vec![attach(ansi), attach(with_snapshot(s))]
}

/// How often image `id` was sent and placed.
fn sent(v: &Viewer, id: u32) -> (usize, usize) {
    let raw = String::from_utf8_lossy(&v.raw).into_owned();
    let commands: Vec<_> = raw.split("\x1b_G").skip(1).collect();
    let count = |what: &str| commands.iter().filter(|c| c.starts_with(what) && c.contains(&format!("i={id},"))).count();
    assert!(
        commands.iter().all(|c| c.contains("q=2") || c.starts_with("m=")),
        "a reply could reach the program: {raw:?}"
    );
    (count("a=t"), count("a=p"))
}

fn cursor(v: &mut Viewer) -> Vec<u8> {
    v.screen.take_responses();
    v.screen.write(b"\x1b[6n");
    v.screen.take_responses()
}

#[test]
fn a_viewer_that_attaches_later_gets_the_images_at_their_cells() {
    let s = Session::new();
    let place = format!("a=T,f=100,i=7,p=3,c=4,r=2,z=-2,x=1,w=1,X=4,Y=5,q=2;{PNG}");
    let body = format!(
        "printf 'one\\r\\ntwo\\033_G{place}\\033\\\\rest'; w scroll; \
         i=0; while [ $i -lt 40 ]; do printf '\\r\\nline'; i=$((i+1)); done; w other; \
         printf '\\033[?1049h\\033[2;3Hfull\\033_Ga=T,f=100,i=8,q=2;{PNG}\\033\\\\'; w back; printf '\\033[?1049l'; w delete; \
         printf '\\033_Ga=d,d=I,i=7,q=2\\033\\\\gone'"
    );
    let (t, input) = program(&s, &body);
    let mut first = Viewer::attach(&s, &t, 80, 24, shows_images());
    first.shows("rest");
    let step = |first: &mut Viewer, go: &str, what: &str| {
        touch(&s, go);
        first.shows(what);
        first.drain(Duration::from_millis(200));
        late_viewers(&s, &t)
    };
    let check = |first: &mut Viewer, viewers: Vec<Viewer>, id: u32, alternate: bool, at: (i32, i32)| {
        for (n, mut v) in viewers.into_iter().enumerate() {
            assert_eq!(sent(&v, id), (1, 1), "viewer {n}");
            {
                let (ours, theirs) = (first.screen.images(alternate), v.screen.images(alternate));
                let find = |images: &[ghostty_vt::Image], id| {
                    let image =
                        images.iter().find(|i| i.id == id).unwrap_or_else(|| panic!("viewer {n} has no image {id}"));
                    (image.width, image.height, image.data.to_vec(), image.placements.clone())
                };
                let (ours, theirs) = (find(&ours, id), find(&theirs, id));
                assert_eq!((theirs.0, theirs.1, &theirs.2[..]), (2, 2, &PIXELS[..]));
                assert_eq!(theirs.3[0].at, Some(at), "viewer {n}");
                assert_eq!(ours, theirs, "viewer {n}: as the viewer that was there");
            }
            assert_eq!(cursor(&mut v), cursor(first), "viewer {n}");
            assert_eq!(v.text(), first.text(), "viewer {n}: history and all");
        }
    };
    let viewers = late_viewers(&s, &t);
    check(&mut first, viewers, 7, false, (3, 1));
    let viewers = step(&mut first, "scroll", "line\nline\nline");
    check(&mut first, viewers, 7, false, (3, 1 - 19));
    // Both the screen shown and the one behind it.
    let viewers = step(&mut first, "other", "full");
    check(&mut first, viewers, 8, true, (6, 1));
    let mut viewers = late_viewers(&s, &t);
    touch(&s, "back");
    std::thread::sleep(Duration::from_millis(200));
    first.drain(Duration::from_millis(200));
    viewers.iter_mut().for_each(|v| v.drain(Duration::from_millis(200)));
    check(&mut first, viewers, 7, false, (3, 1 - 19));

    for v in step(&mut first, "delete", "gone") {
        assert_eq!((sent(&v, 7), v.screen.images(false).len()), ((0, 0), 0));
    }
    assert_eq!(input(), "", "nothing reached the program");
}

#[test]
fn a_viewer_that_says_later_that_it_shows_images_gets_them_then() {
    let s = Session::new();
    let (t, input) = program(
        &s,
        &format!(
            "printf 'one\\033_Ga=T,f=100,i=7,q=2;{PNG}\\033\\\\\\033_Ga=T,U=1,f=100,i=9,p=2,c=2,r=1,q=2;{PNG}\\033\\\\two'"
        ),
    );
    wait_until("the image", || text(&s, &t).contains("two"));
    for extra in [json!({}), with_snapshot(&s)] {
        let mut extra = extra;
        extra["display"] = json!({});
        let mut v = Viewer::attach(&s, &t, 80, 24, extra);
        v.shows("two");
        v.drain(Duration::from_millis(200));
        assert_eq!(sent(&v, 7), (0, 0));
        v.conn.send(v.channel, wire::FACTS, br#"{"graphics":true}"#);
        v.until("the images", |v| v.screen.images(false).len() == 2);
        assert_eq!((sent(&v, 7), sent(&v, 9)), ((1, 1), (1, 1)));
        let images = v.screen.images(false);
        let placeholder = &images.iter().find(|i| i.id == 9).unwrap().placements[0];
        assert_eq!((placeholder.id, placeholder.at, placeholder.cells), (2, None, [2, 1]), "shown by its text");
        drop(images);
        assert!(v.text().starts_with("one") && v.text().trim_end().ends_with("two"), "{:?}", v.text());
    }
    assert_eq!(input(), "");
}

#[test]
fn the_newest_images_are_kept_up_to_the_limit_and_come_by_credit() {
    let s = Session::new();
    let program = s.root.join("many.py");
    std::fs::write(
        &program,
        "import base64, sys, time, zlib\n\
         data = base64.b64encode(zlib.compress(bytes(2048 * 2048 * 3), 9)).decode()\n\
         for i in range(1, 10): sys.stdout.write(f'\\x1b_Ga=T,f=24,o=z,i={i},s=2048,v=2048,c=2,r=1,q=2;{data}\\x1b\\\\')\n\
         print('done', flush=True)\ntime.sleep(100)\n",
    )
    .unwrap();
    let t = run(&s, &["python3", program.to_str().unwrap()]);
    wait_until("108 MiB of images", || text(&s, &t).contains("done"));
    let mut other = Viewer::attach(&s, &t, 80, 24, json!({"observe": true}));
    let mut v = Viewer::attach(&s, &t, 80, 24, with_snapshot(&s));
    v.credit = false;
    v.drain(Duration::from_millis(300));
    assert!(v.received <= wire::WINDOW, "sent past credit: {}", v.received);
    other.shows("done");
    v.credit = true;
    v.conn.send(v.channel, wire::CREDIT, &(wire::WINDOW as u32).to_le_bytes());
    v.until("five of 12 MiB", |v| v.screen.images(false).len() == 5);
    v.drain(Duration::from_millis(300));
    assert_eq!(v.screen.images(false).iter().map(|i| i.id).collect::<Vec<_>>(), [5, 6, 7, 8, 9]);
}

#[test]
fn a_theme_given_at_the_start_is_still_there_after_a_restart() {
    let s = Session::new();
    let input = s.root.join("input");
    let ask =
        format!("stty raw -echo; (printf '\\033[?996n'; w again; printf '\\033[?996n') & cat > {}", input.display());
    let params = json!({"argv": ["sh", "-c", script(&s, &ask)], "display": {"bg": "#000000", "appearance": "light"}});
    s.json(&["server", "start"]);
    s.connect().call(1, "terminal.run", params);
    let read = || std::fs::read_to_string(&input).unwrap_or_default();
    gets(&read, "\x1b[?997;2n");
    s.json(&["server", "restart"]);
    touch(&s, "again");
    gets(&read, "\x1b[?997;2n\x1b[?997;2n");
}

#[test]
fn a_planned_restart_keeps_the_images() {
    let s = Session::new();
    let body = format!(
        "w start; i=0; while [ $i -lt 30 ]; do printf 'line\\r\\n'; i=$((i+1)); [ $i = 5 ] && printf '\\033_Ga=T,f=100,i=7,p=3,c=4,r=2,z=-2,q=2;{PNG}\\033\\\\'; done; \
         printf '\\033[?1049h\\033[2;3Hfull\\033_Ga=T,f=100,i=8,q=2;{PNG}\\033\\\\'; printf '\\033]2;'; \
         head -c 600 /dev/zero | tr '\\0' T; touch {}/ready; w back; printf 'END\\007\\033[?1049lback'; \
         w file; printf '\\033_Gi=31,a=q,t=f;L3Nl'; touch {}/half; w rest; printf 'Y3JldA==\\033\\\\over'; \
         w header; printf '\\033_Ga=T,f=1'; touch {}/cut; w image; printf '00,i=9,q=2;{PNG}\\033\\\\end'",
        s.root.display(),
        s.root.display(),
        s.root.display()
    );
    let (t, input) = program(&s, &body);
    let mut first = Viewer::attach(&s, &t, 80, 24, shows_images());
    touch(&s, "start");
    wait_until("the output", || s.root.join("ready").exists());
    first.drain(Duration::from_millis(300));
    // Inside a sequence, with images on both screens; twice, as what was restored must be kept again.
    for _ in 0..2 {
        s.json(&["server", "restart"]);
        for (n, v) in late_viewers(&s, &t).into_iter().enumerate() {
            for (alternate, id) in [(false, 7), (true, 8)] {
                assert_eq!(sent(&v, id), (1, 1), "viewer {n}");
                let placed = |v: &Viewer| {
                    let images = v.screen.images(alternate);
                    let image =
                        images.iter().find(|i| i.id == id).unwrap_or_else(|| panic!("viewer {n}: no image {id}"));
                    assert_eq!(image.data, PIXELS);
                    image.placements.clone()
                };
                assert_eq!(placed(&v), placed(&first), "viewer {n}");
            }
        }
    }
    let saved = || std::fs::read_dir(s.root.join("state/apollo-core/test/screens")).unwrap().count();
    assert_eq!(saved(), 0, "what is restored is not kept on disk");
    touch(&s, "back");
    wait_until("the end of the title", || get(&s, &t)["title"].as_str().is_some_and(|title| title.ends_with("TEND")));
    wait_until("the primary screen", || text(&s, &t).contains("back"));
    // The screen that is hidden now keeps its image: `CSI ? 47 h` would show it again.
    for v in late_viewers(&s, &t) {
        assert_eq!((sent(&v, 7), sent(&v, 8)), ((1, 1), (1, 1)));
        assert!(v.text().trim_end().ends_with("back"), "{:?}", v.text());
    }

    // A file's name stays here even when a restart cuts it in two.
    touch(&s, "file");
    wait_until("half a name", || s.root.join("half").exists());
    std::thread::sleep(Duration::from_millis(200));
    s.json(&["server", "restart"]);
    let mut viewers = late_viewers(&s, &t);
    touch(&s, "rest");
    for v in &mut viewers {
        v.shows("over");
        let raw = String::from_utf8_lossy(&v.raw).into_owned();
        assert!(!raw.contains("L3Nl") && !raw.contains("Y3Jl"), "{raw:?}");
    }
    wait_until("core's answer to it", || input().contains("EINVAL"));
    assert_eq!(input().matches("\x1b_G").count(), 1, "{:?}", input());

    // Any other image arrives, even when a restart cuts the part that says what it is.
    touch(&s, "header");
    wait_until("half a header", || s.root.join("cut").exists());
    std::thread::sleep(Duration::from_millis(200));
    s.json(&["server", "restart"]);
    let mut viewers = late_viewers(&s, &t);
    touch(&s, "image");
    for v in &mut viewers {
        v.shows("end");
        let images = v.screen.images(false);
        let image =
            images.iter().find(|i| i.id == 9).unwrap_or_else(|| panic!("{:?}", String::from_utf8_lossy(&v.raw)));
        // Behind "backover" in the last row.
        assert_eq!((image.data, image.placements[0].at), (&PIXELS[..], Some((8, 23))));
    }
}

#[test]
fn a_planned_restart_keeps_numbers_offsets_the_saved_cursor_and_the_colors() {
    let s = Session::new();
    let body = format!(
        "printf '\\033[?2031h\\033_Ga=T,f=100,I=5,X=14,Y=30,q=2;{PNG}\\033\\\\'; \
         printf '\\033[?47h\\033[2;3H\\033_Ga=T,f=100,i=8,q=2;{PNG}\\033\\\\\\033[?47l'; \
         printf '\\033[4;7H\\0337\\033[9;1H%080d' 0; echo ready > {}/ready; \
         w go; printf 'Z\\033[6n\\0338\\033[6n\\033_Ga=p,I=5,p=4\\033\\\\\\033]4;1;?\\007'; w other; printf '\\033[?47h\\033[c'",
        s.root.display()
    );
    let (t, input) = program(&s, &format!("w start; {body}"));
    let mut params = shows_images();
    params["display"] = json!({"graphics": true, "cell": [20, 40], "bg": "#000000", "appearance": "light", "palette": {"1": "#010203"}});
    let first = Viewer::attach(&s, &t, 80, 24, params.clone());
    touch(&s, "start");
    wait_until("the output", || s.root.join("ready").exists());
    std::thread::sleep(Duration::from_millis(200));
    s.json(&["server", "restart"]);
    drop(first);
    assert_eq!(input(), "", "a restart is nothing to tell the program");
    // The same person's viewer is back: still nothing new.
    let mut v = Viewer::attach(&s, &t, 80, 24, params);
    v.drain(Duration::from_millis(300));
    assert_eq!(input(), "");
    let raw = String::from_utf8_lossy(&v.raw).into_owned();
    assert!(raw.contains(",X=14,Y=30"), "{raw:?}");
    v.conn.send(v.channel, wire::CLOSE, b"");
    v.until("closed", |v| v.closed.is_some());
    touch(&s, "go");
    let expected = "\x1b[10;2R\x1b[4;7R\x1b_Gi=1,I=5,p=4;OK\x1b\\\x1b]4;1;rgb:0101/0202/0303\x07";
    gets(&input, expected);
    touch(&s, "other");
    gets(&input, &format!("{expected}{DA1}"));
    for v in late_viewers(&s, &t) {
        assert_eq!(sent(&v, 8), (1, 1), "the image of the screen that was hidden");
    }
}
