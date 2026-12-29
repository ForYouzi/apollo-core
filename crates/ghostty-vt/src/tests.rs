use super::*;

fn overflow_kitty_upload(t: &mut Terminal, action: char) {
    let chunk = format!("\x1b_Ga={action},m=1;{}\x1b\\", "A".repeat(4096));
    // Each chunk adds 3072 bytes. Cross the limit without a final chunk.
    for _ in 0..images::LIMIT / 3072 {
        t.write(chunk.as_bytes());
    }
    assert!(t.take_responses().is_empty());
    t.write(chunk.as_bytes());
    assert_eq!(t.take_responses(), b"\x1b_Gi=7;ENOMEM: out of memory\x1b\\");
}

#[test]
fn unfinished_kitty_upload_stops_at_the_image_storage_limit() {
    let mut t = Terminal::new(80, 24, 0);
    t.write(b"\x1b_Ga=T,i=7,f=32,s=2500,v=1001,m=1;AAAA\x1b\\");
    overflow_kitty_upload(&mut t, 't');
    t.write(b"\x1b_Ga=T,i=8,f=24,s=1,v=1;AAAA\x1b\\");
    assert_eq!(t.take_responses(), b"\x1b_Gi=8;OK\x1b\\");
}

#[test]
fn overflowing_kitty_frame_preserves_the_original_image() {
    let mut t = Terminal::new(80, 24, 0);
    t.write(b"\x1b_Ga=t,i=7,f=24,s=1,v=1;AAAA\x1b\\");
    assert_eq!(t.take_responses(), b"\x1b_Gi=7;OK\x1b\\");
    t.write(b"\x1b_Ga=f,i=7,f=24,s=1,v=1,m=1;AAAA\x1b\\");
    overflow_kitty_upload(&mut t, 'f');
    t.write(b"\x1b_Ga=p,i=7\x1b\\");
    assert_eq!(t.take_responses(), b"\x1b_Gi=7;OK\x1b\\");
}

#[test]
fn continuation_restores_split_sequences_and_long_strings_resume_at_ground() {
    for prefix in [b"\x1b_Gm=1;AAAA".as_slice(), b"\x1b]2;title", b"\x1bP+q544", b"\x1b[31", b"\xf0\x9f"] {
        let mut screen = Terminal::new(80, 24, 1 << 20);
        screen.write(prefix);
        assert_eq!(screen.continuation().unwrap(), prefix);
    }
    let mut screen = Terminal::new(80, 24, 1 << 20);
    screen.write(b"\x1b_Gm=1;");
    screen.write(&vec![b'A'; CONTINUATION_MAX_BYTES]);
    assert!(screen.continuation().is_none());
    assert_eq!(screen.write_until_ground(b"AAAA"), None);
    assert_eq!(screen.write_until_ground(b"AA\x1b\\\x1b_Gm=1;BBBB"), Some(4));
    assert_eq!(screen.continuation(), Some(Vec::new()));
}

#[test]
fn display_changes_report_to_subscribers_and_queries_use_the_latest_facts() {
    let mut t = Terminal::new(80, 24, 0);
    t.write(b"\x1b[?2031h");
    t.take_responses(); // Enabling reporting may itself report the current scheme.
    t.set_display(Some([1, 2, 3]), Some([255; 3]), Some([4, 5, 6]), &[], None);
    t.set_cell_size((9, 18));
    assert_eq!(t.take_responses(), b"\x1b[?997;2n", "dark to light");
    t.set_display(None, Some([0; 3]), None, &[], None);
    assert_eq!(t.take_responses(), b"\x1b[?997;1n", "light to dark");

    // Mode 2031 also tells subscribers to re-query colors within the same scheme.
    t.set_display(Some([7, 8, 9]), None, None, &[], None);
    assert_eq!(t.take_responses(), b"\x1b[?997;1n", "foreground changed");
    t.set_display(None, None, Some([10, 11, 12]), &[], None);
    assert_eq!(t.take_responses(), b"\x1b[?997;1n", "cursor changed");
    t.set_display(Some([7, 8, 9]), Some([0; 3]), Some([10, 11, 12]), &[], None);
    t.set_cell_size((10, 20));
    t.set_display(None, None, None, &[], None);
    assert!(t.take_responses().is_empty(), "repeated colors and cell size are silent");

    t.write(b"\x1b]10;?\x07\x1b]11;?\x07\x1b]12;?\x07\x1b[?996n\x1b[16t");
    assert_eq!(
        t.take_responses(),
        b"\x1b]10;rgb:0707/0808/0909\x07\x1b]11;rgb:0000/0000/0000\x07\x1b]12;rgb:0a0a/0b0b/0c0c\x07\x1b[?997;1n\x1b[6;20;10t"
    );
}

#[test]
fn display_changes_do_not_report_without_a_subscription() {
    let mut t = Terminal::new(80, 24, 0);
    t.set_display(None, Some([255; 3]), None, &[], None);
    assert!(t.take_responses().is_empty());
    t.write(b"\x1b[?2031h\x1b[?2031l");
    t.take_responses();
    t.set_display(None, Some([0; 3]), None, &[], None);
    assert!(t.take_responses().is_empty(), "disabled subscription stays silent");
}

#[test]
fn a_repaint_into_a_dirty_viewer_turns_off_modes_the_screen_no_longer_has() {
    let mut viewer = Terminal::new(40, 10, 0);
    viewer.write(b"\x1b[?1000h\x1b[?1006h\x1b[?2004h\x1b[?1004h");
    let screen = Terminal::new(40, 10, 0);
    viewer.write(&screen.paint(0));
    for mode in [1000, 1006, 2004, 1004] {
        assert!(!viewer.dec_mode(mode), "mode {mode} left on");
    }
    let mut mouse = Terminal::new(40, 10, 0);
    mouse.write(b"\x1b[?1000h");
    viewer.write(&mouse.paint(0));
    assert!(viewer.dec_mode(1000), "and the screen's own modes come back");
}

#[test]
fn parses_reads_and_round_trips_a_snapshot() {
    let mut t = Terminal::new(20, 3, 1 << 20);
    for i in 0..10 {
        t.write(format!("line {i}\r\n").as_bytes());
    }
    let text = t.plain_text();
    assert!(text.contains("line 0") && text.contains("line 9"), "{text:?}");

    // Snapshot taken in the middle of an escape sequence finishes it after restore.
    t.write(b"\x1b[3");
    let snap = t.snapshot().unwrap();
    let mut back = Terminal::restore(&snap, 1 << 20).unwrap();
    back.write(b"1mred\x1b[0m");
    assert_eq!(back.size(), (20, 3));
    let text = back.plain_text();
    assert!(text.contains("line 0") && text.contains("red"), "{text:?}");
    assert!(!text.contains("1mred"), "{text:?}");

    t.write(b"m\x1b[?1049h");
    assert!(t.alt_screen());
    assert!(Terminal::restore(b"garbage", 1 << 20).is_none());
}

#[test]
fn a_painted_terminal_looks_the_same_on_a_fresh_one() {
    let mut t = Terminal::new(30, 4, 1 << 20);
    for i in 0..8 {
        t.write(format!("\x1b[31mline {i}\x1b[0m\r\n").as_bytes());
    }
    t.write(b"\x1b]2;my title\x07\x1b[?2026h\x1b[?1004hprompt> ");
    let mut fresh = Terminal::new(30, 4, 1 << 20);
    fresh.write(&t.paint(3));
    let screen = |t: &Terminal| t.plain_text().lines().rev().take(4).map(String::from).collect::<Vec<_>>();
    assert_eq!(screen(&fresh), screen(&t));
    assert!(fresh.plain_text().contains("line 2"), "{:?}", fresh.plain_text());
    assert!(!fresh.plain_text().contains("line 1\n"), "history beyond 3 lines");
    assert_eq!(fresh.title(), "my title");
    assert!(fresh.dec_mode(1004));
    assert!(!fresh.dec_mode(2026), "synchronized output must not be replayed");

    let mut alt = Terminal::new(30, 4, 1 << 20);
    alt.write(b"main\r\n\x1b[?1049h\x1b[2;3Hfull screen");
    let mut fresh = Terminal::new(30, 4, 1 << 20);
    fresh.write(&alt.paint(10));
    assert!(fresh.alt_screen());
    assert!(fresh.plain_text().contains("full screen"));
}

#[test]
fn attaching_on_alternate_screen_preserves_primary_when_the_program_exits() {
    for mode in [47, 1047, 1049] {
        for history in [0, 3] {
            let mut source = Terminal::new(30, 4, 1 << 20);
            for i in 0..8 {
                source.write(format!("line {i}\r\n").as_bytes());
            }
            source.write(format!("\x1b[31mprompt> \x1b[?{mode}h\x1b[2;3HALT").as_bytes());
            source.write(b"\x1b[");
            let before = source.snapshot().unwrap();
            let mut viewer = Terminal::new(30, 4, 1 << 20);
            viewer.write(b"stale primary\x1b[?1049hSTALE ALT");
            viewer.write(&source.paint(history));
            assert_eq!(source.snapshot().unwrap(), before, "painting must not change the live terminal");
            assert_eq!(viewer.screen_rows(), source.screen_rows());
            viewer.write(&source.continuation().unwrap());
            source.write(b"0m");
            viewer.write(b"0m");
            let exit = format!("\x1b[?{mode}lafter\r\n");
            source.write(exit.as_bytes());
            viewer.write(exit.as_bytes());
            assert_eq!(viewer.screen_rows(), source.screen_rows(), "mode {mode}, history {history}");
            if history > 0 {
                assert!(viewer.plain_text().contains("line 3"), "primary history must also be replayed");
            } else {
                assert!(!viewer.plain_text().contains("line 3"), "history zero must not replay scrollback");
            }
        }
    }
}

#[test]
fn the_primary_screens_pen_margins_and_charset_stay_out_of_the_alternate_replay() {
    let mut source = Terminal::new(30, 6, 1 << 20);
    // Red pen, a 2-4 scroll region and DEC line drawing on the primary screen.
    source.write(b"one\r\ntwo\r\n\x1b[31m\x1b[2;4r\x1b(0\x1b[?1049h\x1b[0m\x1b(B\x1b[r\x1b[Hqwerty\r\na\r\nb\r\nc\r\nd\r\ne\r\nf\r\ng");
    let mut viewer = Terminal::new(30, 6, 1 << 20);
    viewer.write(&source.paint(0));
    assert_eq!(viewer.screen_rows(), source.screen_rows());
    assert_eq!(viewer.format(ffi::FORMAT_VT, None, false), source.format(ffi::FORMAT_VT, None, false));
    for t in [&mut source, &mut viewer] {
        t.write(b"\x1b[?1049lx\r\ny\r\nz");
    }
    assert_eq!(viewer.screen_rows(), source.screen_rows());
    assert_eq!(viewer.format(ffi::FORMAT_VT, None, false), source.format(ffi::FORMAT_VT, None, false));
}

#[test]
fn repaint_uses_the_active_screen_not_stale_alternate_screen_modes() {
    let mut t = Terminal::new(30, 4, 1 << 20);
    t.write(b"main\r\n\x1b[?47h\x1b[?1049hALT\x1b[?1049lDONE");
    assert!(!t.alt_screen());
    let mut fresh = Terminal::new(30, 4, 1 << 20);
    fresh.write(&t.paint(10));
    assert!(!fresh.alt_screen());
    assert_eq!(fresh.screen_rows(), t.screen_rows());

    for enter in [47, 1047, 1049] {
        for exit in [None, Some(47), Some(1047), Some(1049)] {
            let mut t = Terminal::new(30, 4, 1 << 20);
            t.write(format!("main\r\n\x1b[?{enter}h\x1b[2;3HALT").as_bytes());
            if let Some(exit) = exit {
                t.write(format!("\x1b[?{exit}lDONE").as_bytes());
            }
            let paint = t.paint(10);
            for viewer_mode in [None, Some(47), Some(1047), Some(1049)] {
                let mut viewer = Terminal::new(30, 4, 1 << 20);
                if let Some(mode) = viewer_mode {
                    viewer.write(format!("old main\x1b[?{mode}hOLD ALT").as_bytes());
                }
                viewer.write(&paint);
                let case = (enter, exit, viewer_mode);
                assert_eq!(viewer.alt_screen(), t.alt_screen(), "{case:?}");
                assert_eq!(viewer.screen_rows(), t.screen_rows(), "{case:?}");
                assert!(!viewer.dec_mode(47), "{case:?}");
                assert!(!viewer.dec_mode(1047), "{case:?}");
                assert_eq!(viewer.dec_mode(1049), t.alt_screen(), "{case:?}");
            }
        }
    }
}

#[test]
fn program_status_reports_and_title_changes_reach_us() {
    let mut t = Terminal::new(80, 24, 1 << 20);
    t.write(b"\x1b]7501;state=working:app=claude-code:progress=40\x1b\\");
    t.write(b"\x1b]7501;state=blocked:kind=permission:id=a/b:msg=QXBwbHk/\x07");
    t.write(b"\x1b]7501;state=clear\x1b\\\x1b]7501;state=bogus\x1b\\");
    let reports = t.take_status_reports();
    assert_eq!(reports.len(), 3, "{reports:?}");
    assert_eq!((reports[0].state, reports[0].progress, reports[0].app.as_str()), ("working", Some(40), "claude-code"));
    assert_eq!(
        (reports[1].kind, reports[1].id.as_str(), reports[1].message.as_str()),
        (Some("permission"), "a/b", "Apply?")
    );
    assert_eq!(reports[2].state, "clear");
    // A program asking whether we support the protocol gets an answer.
    t.write(b"\x1b]7501;?\x1b\\");
    assert!(String::from_utf8_lossy(&t.take_responses()).starts_with("\x1b]7501;?"));

    assert!(!t.take_title_changed());
    t.write(b"\x1b]2;hi\x07");
    assert!(t.take_title_changed());
}

#[test]
fn progress_reports_reach_us_as_sent_and_the_last_one_counts() {
    let said = |sequences: &[&str]| {
        let mut t = Terminal::new(80, 24, 1 << 20);
        sequences.iter().for_each(|text| t.write(text.as_bytes()));
        let said = t.take_progress().map(|p| (p.state, p.percent, p.raw));
        assert_eq!(t.take_progress(), None, "taken once");
        said
    };
    for (sent, state, percent) in [
        ("4;1;40", "normal", Some(40)),
        ("4;2;40", "error", Some(40)),
        ("4;3;40", "indeterminate", None),
        ("4;4;40", "paused", Some(40)),
        ("4;0;0", "none", None),
        ("4;0", "none", None),
        ("4;1;0", "normal", Some(0)),
        ("4;1;100", "normal", Some(100)),
        ("4;1;101", "normal", None),
        ("4;1;99999999999999999999", "normal", None),
        ("4;1;-1", "normal", None),
        ("4;1;", "normal", None),
        ("4;1", "normal", None),
        ("4;2", "error", None),
    ] {
        assert_eq!(said(&[&format!("\x1b]9;{sent}\x07")]), Some((state, percent, sent.into())), "{sent}");
    }
    for no_progress in ["\x1b]9;4;7;40\x07", "\x1b]9;4\x07", "\x1b]9;a notification\x07", "plain"] {
        assert_eq!(said(&[no_progress]), None, "{}", no_progress.escape_debug());
    }
    assert_eq!(said(&["\x1b]9;4;1;4", "0\x1b\\"]), Some(("normal", Some(40), "4;1;40".into())), "in two pieces");
    assert_eq!(said(&["\x1b]9;4;1;40\x07\x1b]9;4;3\x07"]), Some(("indeterminate", None, "4;3".into())));
    assert_eq!(said(&["\x1bc"]), Some(("none", None, String::new())), "a full reset: nobody sent it");
    let long = format!("\x1b]9;4;1;\u{e9}{}\x07", "x".repeat(100));
    assert_eq!(said(&[&long]), Some(("normal", None, format!("4;1;{}", "x".repeat(28)))), "32 plain characters");
}

#[test]
fn wheel_notches_follow_the_programs_mouse_mode_and_rows_keep_their_width() {
    let mut t = Terminal::new(20, 4, 1 << 20);
    assert!(t.wheel(true).is_empty(), "no mouse reports asked for");
    t.write(b"\x1b[?1049h\x1b[?1000h\x1b[?1006h");
    assert_eq!(String::from_utf8_lossy(&t.wheel(true)), "\x1b[<64;11;3M");
    assert_eq!(String::from_utf8_lossy(&t.wheel(false)), "\x1b[<65;11;3M");
    t.write(b"hello\r\nworld  \x1b[2;19H\xe2\x94\x82");
    let rows = t.screen_rows();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0], format!("{:<20}", "hello"));
    assert!(rows[1].starts_with("world") && rows[1].chars().nth(18) == Some('│'), "{:?}", rows[1]);
    assert!(rows.iter().all(|r| r.chars().count() == 20));
}

#[test]
fn answers_queries_like_ghostty_with_viewer_facts() {
    let mut t = Terminal::new(80, 24, 1 << 20);
    t.set_xtversion("WezTerm 20240203");
    t.set_display(Some([1, 2, 3]), Some([0xff, 0xff, 0xff]), None, &[], None);
    t.set_cell_size((9, 18));
    let ask = |t: &mut Terminal, q: &[u8]| {
        t.write(q);
        String::from_utf8_lossy(&t.take_responses()).into_owned()
    };
    assert_eq!(ask(&mut t, b"\x1b[c"), "\x1b[?62;22c");
    assert_eq!(ask(&mut t, b"\x1b[>c"), "\x1b[>1;10;0c");
    assert!(ask(&mut t, b"\x1b[>q").contains("WezTerm 20240203"));
    assert_eq!(ask(&mut t, b"\x1b[3;5H\x1b[6n"), "\x1b[3;5R");
    assert!(ask(&mut t, b"\x1b]11;?\x07").contains("rgb:ffff/ffff/ffff"));
    assert!(ask(&mut t, b"\x1b]10;?\x07").contains("rgb:0101/0202/0303"));
    assert_eq!(ask(&mut t, b"\x1b[?996n"), "\x1b[?997;2n", "light background");
    assert_eq!(ask(&mut t, b"\x1b[16t"), "\x1b[6;18;9t");
    assert_eq!(ask(&mut t, b"\x1b[18t"), "\x1b[8;24;80t");
    assert_eq!(ask(&mut t, b"\x1b[?2004$p"), "\x1b[?2004;2$y");
    assert_eq!(ask(&mut t, b"\x1b[?u"), "\x1b[?0u");
}

#[test]
fn grapheme_clustering_is_on_like_ghostty() {
    let mut t = Terminal::new(10, 2, 0);
    t.write(b"\x1b[?2027$p");
    assert_eq!(String::from_utf8_lossy(&t.take_responses()), "\x1b[?2027;1$y");
    t.write("\u{270d}\u{fe0f}!".as_bytes());
    assert_eq!(t.plain_text().trim_end(), "\u{270d}\u{fe0f}!");
    t.write(b"\x1bc");
    assert!(t.dec_mode(2027), "a reset keeps it on");
}

#[test]
fn a_replay_carries_the_text_and_colors_but_not_the_programs_modes_or_title() {
    let mut old = Terminal::new(80, 24, 1 << 20);
    old.write(b"\x1b[?1000h\x1b[?2004h\x1b]2;old title\x1b\\");
    for i in 0..30 {
        old.write(format!("line-{i}\r\n").as_bytes());
    }
    old.write(b"\x1b[38;2;255;0;0mred\x1b[0m\r\n\r\n");
    let replay = old.replay();
    assert!(String::from_utf8_lossy(&replay).contains("255;0;0"), "{:?}", String::from_utf8_lossy(&replay));
    let mut new = Terminal::new(80, 24, 1 << 20);
    new.write(&replay);
    let text = new.plain_text();
    assert!(text.contains("line-0") && text.contains("line-29") && text.trim_end().ends_with("red"), "{text:?}");
    assert!(!new.dec_mode(1000) && !new.dec_mode(2004) && new.title().is_empty());
}

#[test]
fn a_replay_of_a_full_screen_program_keeps_what_it_hid_then_its_last_frame() {
    let mut old = Terminal::new(80, 24, 1 << 20);
    old.write(b"$ agent\r\n\x1b[?1049h\x1b[Hlast-frame");
    let mut new = Terminal::new(80, 24, 1 << 20);
    new.write(&old.replay());
    let text = new.plain_text();
    assert!(
        !new.alt_screen() && text.find("$ agent") < text.find("last-frame") && text.contains("$ agent"),
        "{text:?}"
    );
}

#[test]
fn paint_preserves_soft_wrap_for_the_next_resize() {
    for (rows, history, bytes) in [
        (5, 2000, "ABCDEFGH"),
        (5, 2000, "ABCDEFGH\x1b[?7l"),
        (3, 2000, "ABCDEFGHIJKLMNOPQ"),
        (3, 0, "ABCDEFGHIJKLMNOPQ"),
        (3, 0, "ABCD界EFGHIJKLMNO"),
        // At five columns this has nine history rows, exactly the walk-back cap.
        (3, 0, "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456"),
    ] {
        let mut source = Terminal::new(5, rows, 1 << 20);
        source.write(bytes.as_bytes());
        let mut viewer = Terminal::new(5, rows, 1 << 20);
        viewer.write(&source.paint_with_reflow(history, true));
        source.resize(10, rows);
        viewer.resize(10, rows);
        for screen in [&mut source, &mut viewer] {
            screen.write(b"Z");
        }
        assert_eq!(viewer.plain_text(), source.plain_text(), "{bytes:?} with {history} history");
        assert_eq!(viewer.dec_mode(7), source.dec_mode(7));
    }
}

#[test]
fn the_reflow_paint_bounds_history_for_a_long_wrap() {
    let mut source = Terminal::new(5, 3, 1 << 20);
    source.write(&[b'x'; 200]);
    let mut viewer = Terminal::new(5, 3, 1 << 20);
    viewer.write(&source.paint_with_reflow(0, true));
    assert_eq!(viewer.plain_text(), "xxxxxxxxxxxxxxx");
}

#[test]
fn legacy_paint_keeps_wrapped_rows_on_a_wider_viewer() {
    let mut source = Terminal::new(5, 3, 1 << 20);
    source.write(b"ABCDEFGH");
    let mut viewer = Terminal::new(10, 3, 1 << 20);
    viewer.write(&source.paint(0));
    assert_eq!(viewer.plain_text(), "ABCDE\nFGH");
}

#[test]
fn clear_keeps_the_cursors_whole_line_and_everything_that_is_not_text() {
    // At 10 columns: a prompt over three rows, the cursor on its second, a full region and row below.
    let screen = |place: &str| {
        let mut t = Terminal::new(10, 8, 1 << 20);
        for n in 0..20 {
            t.write(format!("old {n}\r\n").as_bytes());
        }
        t.write(b"\x1b[2J\x1b[H\x1b[?2004h\x1b[2;7r\x1b[2;1Habove\x1b[4;1H$ abcdefghijklmnopqrstuvw\r\nbelow\x1b[8;1Hpinned\x1b[42m");
        t.write(place.as_bytes());
        t
    };
    let mut t = screen("\x1b[5;4H");
    assert!(t.clear());
    assert_eq!(t.plain_text(), "$ abcdefghijklmnopqrstuvw");
    assert_eq!(t.screen_rows()[1], "ijklmnopqr");
    assert!(t.dec_mode(2004));
    t.write(b"\x1b[6nX");
    assert_eq!(t.take_responses(), b"\x1b[2;4R");
    assert!(String::from_utf8_lossy(&t.format(ffi::FORMAT_VT, None, false)).contains("\x1b[48;5;2mX"), "its color");
    // The region is still set: a line feed on its last row scrolls inside it.
    t.write(b"\x1b[7;1H\n\n\x1b[8;1Hlast");
    assert!(t.screen_rows()[0].starts_with("$ abcdefgh") && t.screen_rows()[7].starts_with("last"));

    // The cursor waits behind the last column: the next character still wraps, wide or not.
    for (typed, next) in [("12345678", "$ 12345678X"), ("123456界", "$ 123456界X")] {
        let mut t = Terminal::new(10, 4, 1 << 20);
        t.write(format!("old\r\nold\r\nold\r\nold\r\n$ {typed}").as_bytes());
        assert!(t.clear());
        t.write(b"X");
        assert_eq!(t.plain_text(), next);
        assert!(t.screen_rows()[1].starts_with('X'));
    }

    let mut t = screen("\x1b[?1049hfull");
    let before = t.snapshot();
    assert!(!t.clear());
    assert_eq!(t.snapshot(), before);
    t.write(b"\x1b[");
    assert!(!t.at_ground());

    // Images on the rows that go, go too.
    let mut t = Terminal::new(10, 5, 1 << 20);
    t.write(
        format!("\x1b_Ga=T,f=100,i=7,q=2;{PNG}\x1b\\\x1b[4;1H\x1b_Ga=T,f=100,i=8,q=2;{PNG}\x1b\\\x1b[2;1Hfoo")
            .as_bytes(),
    );
    assert_eq!(kept(&t, false).len(), 2);
    assert!(t.clear());
    assert_eq!((t.plain_text().as_str(), kept(&t, false)), ("foo", vec![]));

    let mut t = screen("\x1b[?6h\x1b[2;4H");
    let before = t.snapshot();
    assert!(!t.clear(), "in origin mode the line can't leave the margins");
    assert_eq!(t.snapshot(), before);
}

#[test]
fn styled_lines_are_the_plain_ones_with_links_in_place() {
    let link = |uri: &str, text: &str| format!("\x1b]8;;{uri}\x1b\\{text}\x1b]8;;\x1b\\");
    let mut t = Terminal::new(10, 4, 1 << 20);
    // Wide and combined characters before a link that wraps, a gap, a link across a style.
    t.write(format!("界e\u{301} {} z\r\n\r\n", link("a:1", "0123456789")).as_bytes());
    t.write(format!("\x1b[3Cx\x1b[7m{}\x1b[0m  \r\n", link("a:2", "y\x1b[1mz")).as_bytes());
    t.write(format!("{}{}\r\n\r\nend\r\n\r\n", link("a:3", "p"), link("a:4", "q")).as_bytes());
    let strip = |text: &str| {
        let mut plain = Terminal::new(80, 24, 0);
        plain.write(text.replace('\n', "\r\n").as_bytes());
        plain.plain_text()
    };
    let plain = t.plain_text();
    let count = plain.trim_end_matches('\n').lines().count();
    let all = t.styled_text(0..count, true);
    assert_eq!(strip(&all), plain.trim_end_matches('\n'), "{all:?}");
    let lines: Vec<&str> = all.split('\n').collect();
    assert_eq!(lines[0], format!("界e\u{301} {} z", link("a:1", "0123456789")));
    assert_eq!(lines[3], format!("{}{}", link("a:3", "p"), link("a:4", "q")));
    assert!(
        lines[2].starts_with("   x\x1b[0m\x1b[7m\x1b]8;;a:2\x1b\\y") && lines[2].ends_with("\x1b]8;;\x1b\\"),
        "{all:?}"
    );
    assert_eq!(t.styled_text(2..4, true), lines[2..4].join("\n"));
    // As screen rows, the wrapped line is two.
    let rows = t.styled_text(0..2, false);
    assert_eq!(rows, format!("界e\u{301} {}\n{} z", link("a:1", "012345"), link("a:1", "6789")));
}

/// Red and green over blue and white, as a PNG.
const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEklEQVR4nGP4z8DAAMIM/4EAAB/uBfsL2WiLAAAAAElFTkSuQmCC";

type Places = Vec<Option<(i32, i32)>>;

/// `(image, where its placements are)` on one of the screens.
fn kept(t: &Terminal, alternate: bool) -> Vec<(u32, Places)> {
    t.images(alternate).iter().map(|i| (i.id, i.placements.iter().map(|p| p.at).collect())).collect()
}

#[test]
fn images_are_kept_where_they_were_placed_until_they_or_their_rows_go() {
    let mut t = Terminal::new(20, 5, 1 << 20);
    t.write(format!("ab\x1b_Ga=T,f=100,i=7,p=3,z=-2,x=1,w=1,X=4,Y=5,c=4,r=2,q=2;{PNG}\x1b\\").as_bytes());
    {
        let images = t.images(false);
        let [image] = &images[..] else { panic!("{} images", images.len()) };
        assert_eq!((image.id, image.width, image.height, image.depth), (7, 2, 2, 32));
        assert_eq!(image.data, [255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255]);
        let [p] = &image.placements[..] else { panic!("{} placements", image.placements.len()) };
        assert_eq!((p.id, p.at, p.rows, p.z), (3, Some((2, 0)), 2, -2));
        assert_eq!((p.offset, p.crop, p.cells), ([4, 5], [1, 0, 1, 0], [4, 2]));
    }
    // Into the history, with a second placement the program gave no id, and one for placeholder text.
    t.write(b"\r\n\n\n\n\n\n\x1b[3;1H\x1b_Ga=p,i=7,q=2\x1b\\\x1b_Ga=p,U=1,i=7,p=9,c=2,r=1,q=2\x1b\\");
    assert_eq!(kept(&t, false), [(7, vec![None, Some((2, -3)), Some((0, 2))])]);
    assert_eq!(t.images(false)[0].placements.iter().map(|p| p.id).collect::<Vec<_>>(), [9, 3, 0]);
    // The other screen has its own, and hides these without losing them.
    t.write(format!("\x1b[?1049h\x1b[2;3H\x1b_Ga=T,f=100,i=8,q=2;{PNG}\x1b\\").as_bytes());
    assert_eq!((kept(&t, false).len(), kept(&t, true)), (1, vec![(8, vec![Some((2, 1))])]));
    t.write(b"\x1b[?1049l\x1b_Ga=d,d=I,i=7,p=3,q=2\x1b\\");
    assert_eq!(kept(&t, false), [(7, vec![None, Some((0, 2))])]);
    t.write(b"\x1b_Ga=d,d=I,i=7,q=2\x1b\\");
    assert!(kept(&t, false).is_empty());

    // Rows that leave the history take their images along.
    let mut short = Terminal::new(20, 5, 1 << 20);
    short.write(format!("\x1b_Ga=T,f=100,i=7,q=2;{PNG}\x1b\\").as_bytes());
    assert_eq!(kept(&short, false).len(), 1);
    short.write(&b"\r\n".repeat(100));
    assert_eq!(kept(&short, false), [(7, vec![Some((0, -96))])]);
    short.write(&b"\r\n".repeat(50_000));
    assert_eq!(kept(&short, false), []);
    // For good: only one that was never placed, or taken off by the program, waits for a place.
    short.write(format!("\x1b_Ga=T,f=100,i=8,p=1,q=2;{PNG}\x1b\\\x1b_Ga=t,f=100,i=9,q=2;{PNG}\x1b\\").as_bytes());
    let all = |t: &Terminal| t.kept_images(false).iter().map(|(i, kept)| (i.id, kept.len())).collect::<Vec<_>>();
    assert_eq!(all(&short), [(8, 1), (9, 0)]);
    short.write(b"\x1b_Ga=d,d=i,i=8,q=2\x1b\\");
    assert_eq!(all(&short), [(8, 0), (9, 0)]);
}

#[test]
fn an_image_moves_the_cursor_by_its_size_in_cells() {
    let mut t = Terminal::new(20, 5, 0);
    t.set_cell_size((1, 1));
    t.write(format!("\x1b_Ga=T,f=100,q=2;{PNG}\x1b\\\x1b[6n").as_bytes());
    assert_eq!(t.take_responses(), b"\x1b[2;3R");
}

#[test]
fn both_screens_together_keep_the_newest_images_up_to_the_limit() {
    let mut t = Terminal::new(20, 5, 0);
    // 12 MiB each: five fit in 64.
    let upload = |t: &mut Terminal, id: u32| {
        t.write(format!("\x1b_Ga=T,f=24,i={id},s=2048,v=2048,q=2;{}\x1b\\", "A".repeat(16 << 20)).as_bytes());
    };
    let ids = |t: &Terminal, alternate| kept(t, alternate).iter().map(|(id, _)| *id).collect::<Vec<_>>();
    for id in 1..=7 {
        upload(&mut t, id);
    }
    assert_eq!(ids(&t, false), [3, 4, 5, 6, 7]);
    t.write(b"\x1b[?1049h");
    upload(&mut t, 8);
    assert_eq!((ids(&t, false), ids(&t, true)), (vec![4, 5, 6, 7], vec![8]));
}

#[test]
fn an_image_goes_with_its_history() {
    let erase: [fn(&mut Terminal); 2] = [|t| t.write(b"\x1b[3J"), |t| assert!(t.clear())];
    for erase in erase {
        let mut t = Terminal::new(20, 5, 1 << 20);
        t.write(format!("\x1b_Ga=T,f=100,i=7,q=2;{PNG}\x1b\\{}", "\r\n".repeat(20)).as_bytes());
        t.write(format!("\x1b_Ga=T,f=100,i=8,C=1,q=2;{PNG}\x1b\\here").as_bytes());
        assert_eq!(kept(&t, false).len(), 2);
        erase(&mut t);
        let ids: Vec<_> = kept(&t, false).iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, [8], "{:?}", kept(&t, false));
    }
}

#[test]
fn saved_images_come_back_where_they_were_without_a_trace_in_the_stream() {
    let mut t = Terminal::new(20, 5, 1 << 20);
    t.set_cell_size((20, 40));
    // A number instead of an id, offsets beyond a default cell, and one in the history.
    t.write(format!("\x1b_Ga=T,f=100,I=5,p=3,X=14,Y=30,x=1,w=1,c=4,r=2,z=-2,q=2;{PNG}\x1b\\").as_bytes());
    t.write(&b"\r\n".repeat(12));
    t.write(format!("\x1b_Ga=T,U=1,f=100,i=9,p=2,c=2,r=1,q=2;{PNG}\x1b\\").as_bytes());
    // The alternate screen keeps its image while the primary one is shown again.
    t.write(format!("\x1b[?47h\x1b[2;3H\x1b_Ga=T,f=100,i=8,q=2;{PNG}\x1b\\\x1b[?47l").as_bytes());
    t.write(b"\x1b[2;4H\x1b7\x1b[5;20Hx\x1b]2;half");
    let all = |t: &Terminal| {
        [false, true].map(|alternate| {
            let image = |i: &Image| (i.id, i.number, i.width, i.height, i.depth, i.data.to_vec(), i.placements.clone());
            t.images(alternate).iter().map(image).collect::<Vec<_>>()
        })
    };
    let before = all(&t);
    assert_eq!((before[0].len(), before[1].len(), before[0][0].6[0].offset), (2, 1, [14, 30]));
    let mut back = Terminal::restore(&t.snapshot().unwrap(), 1 << 20).unwrap();
    assert_eq!(back.continuation(), t.continuation(), "the unfinished title");
    assert!(back.restore_images(&t.saved_images()));
    assert_eq!(all(&back), before);
    back.set_cell_size((20, 40));
    for t in [&mut t, &mut back] {
        assert!(t.take_responses().is_empty());
        t.write(b" title\x07Z\x1b[6n\x1b8\x1b[6n\x1b_Ga=p,I=5,p=4\x1b\\");
    }
    assert_eq!(back.title(), "half title");
    let replies = back.take_responses();
    assert!(String::from_utf8_lossy(&replies).ends_with("_Gi=1,I=5,p=4;OK\x1b\\"), "{replies:?}");
    assert_eq!(replies, t.take_responses(), "cursor, waiting wrap, saved cursor and image number");
    assert_eq!(back.screen_rows(), t.screen_rows());
    // Cut short, it brings back what is whole.
    let saved = t.saved_images();
    for length in [0, 3, 40, saved.len() - 1] {
        let mut cut = Terminal::new(20, 5, 1 << 20);
        assert_eq!(cut.restore_images(&saved[..length]), length == 0);
    }
}

#[test]
fn an_image_placed_relative_to_another_one_still_is_when_it_comes_back() {
    for alternate in [false, true] {
        let mut t = Terminal::new(20, 9, 1 << 20);
        if alternate {
            t.write(b"\x1b[?47h");
        }
        // One hangs on the first, one on that one; neither has an id. One hangs on placeholder text.
        for command in [
            "a=T,i=1,p=3",
            "a=t,i=2",
            "a=p,i=2,P=1,Q=3,H=2,V=1",
            "a=T,i=4,P=2,H=1,V=1",
            "a=T,U=1,i=5,p=2,c=2,r=1",
            "a=T,i=6,p=1,P=5,Q=2",
            "a=T,i=7,p=1",
        ] {
            t.write(format!("\x1b[2;2H\x1b_G{command},f=100,q=2;{PNG}\x1b\\").as_bytes());
        }
        let mut back = Terminal::restore(&t.snapshot().unwrap(), 1 << 20).unwrap();
        assert!(back.restore_images(&t.saved_images()));
        // Again, as what came back must be kept by the next restart too.
        let mut again = Terminal::restore(&back.snapshot().unwrap(), 1 << 20).unwrap();
        assert!(again.restore_images(&back.saved_images()));
        let steps = [
            ("nothing", String::new(), 5),
            ("the first one moves", "\x1b[5;6H\x1b_Ga=p,i=1,p=3,q=2\x1b\\".into(), 5),
            ("something on the one at the placeholder", "\x1b_Ga=p,i=7,p=2,P=6,Q=1\x1b\\".into(), 5),
            ("the first one goes", "\x1b_Ga=d,d=i,i=1,q=2\x1b\\".into(), 2),
        ];
        for (what, step, count) in steps {
            t.write(step.as_bytes());
            let (images, replies) = (kept(&t, alternate), t.take_responses());
            assert_eq!(images.len(), count, "{what}: {images:?}");
            for t in [&mut back, &mut again] {
                t.write(step.as_bytes());
                assert_eq!(kept(t, alternate), images, "{what}");
                assert_eq!(String::from_utf8_lossy(&t.take_responses()), String::from_utf8_lossy(&replies), "{what}");
            }
        }
    }
}

#[test]
fn an_image_without_a_place_on_the_screen_comes_back_too() {
    let mut t = Terminal::new(20, 9, 1 << 20);
    // One that was only sent, and one that hangs above the first row there is.
    for command in ["a=t,i=1", "a=T,i=2,p=1", "a=T,i=3,P=2,Q=1,V=-1,c=2,r=3"] {
        t.write(format!("\x1b[1;1H\x1b_G{command},f=100,q=2;{PNG}\x1b\\").as_bytes());
    }
    let mut back = Terminal::restore(&t.snapshot().unwrap(), 1 << 20).unwrap();
    assert!(back.restore_images(&t.saved_images()));
    for step in ["", "\x1b[4;5H\x1b_Ga=p,i=2,p=1\x1b\\", "\x1b_Ga=p,i=1,p=9\x1b\\"] {
        let [ours, theirs] = [&mut t, &mut back].map(|t| {
            t.write(step.as_bytes());
            (kept(t, false), String::from_utf8(t.take_responses()).unwrap())
        });
        assert_eq!(ours, theirs, "{step:?}");
        assert!(step.is_empty() || ours.1.ends_with("OK\x1b\\"), "{ours:?}");
    }
}

#[test]
fn a_restored_terminal_keeps_its_colors_and_tells_nobody() {
    let mut t = Terminal::new(20, 5, 0);
    t.set_display(Some([1, 2, 3]), Some([9; 3]), Some([4, 5, 6]), &[(1, [7, 8, 9])], Some(false));
    t.write(b"\x1b[?2031h");
    t.take_responses();
    let mut back = Terminal::restore(&t.snapshot().unwrap(), 0).unwrap();
    assert!(back.take_responses().is_empty(), "nobody asked");
    back.set_dark(t.dark());
    let ask = b"\x1b]10;?\x07\x1b]11;?\x07\x1b]12;?\x07\x1b]4;1;?\x07\x1b[?996n";
    t.write(ask);
    back.write(ask);
    let replies = back.take_responses();
    assert_eq!(String::from_utf8_lossy(&replies), String::from_utf8_lossy(&t.take_responses()));
    // The same viewer again changes nothing, so it says nothing.
    back.set_display(Some([1, 2, 3]), Some([9; 3]), Some([4, 5, 6]), &[(1, [7, 8, 9])], Some(false));
    assert!(back.take_responses().is_empty());
}

#[test]
fn an_unused_image_id_is_used_by_no_image_shown_or_not() {
    let mut t = Terminal::new(20, 5, 0);
    t.write(format!("\x1b_Ga=t,f=100,i=50,q=2;{PNG}\x1b\\\x1b[?47h\x1b_Ga=t,f=100,i=49,q=2;{PNG}\x1b\\").as_bytes());
    assert_eq!(t.unused_image_id(50), 48);
}

#[test]
fn memory_grows_with_the_history_of_the_primary_screen_even_under_a_full_screen_program() {
    let mut t = Terminal::new(80, 24, 64 << 20);
    let empty = t.memory();
    t.write("line\r\n".repeat(100_000).as_bytes());
    let full = t.memory();
    assert!(empty > 0 && full > empty + (30 << 20) && full < 80 << 20, "{empty} {full}");
    t.write(b"\x1b[?1049h");
    assert!(t.memory() >= full);
}

#[test]
fn a_row_says_whether_the_terminal_wrapped_it_and_where_its_padding_begins() {
    let mut t = Terminal::new(6, 5, 0);
    // A real space at the edge; a wide character that doesn't fit; a line of its own.
    t.write("ab cd ef\r\nxxxxx修y\r\nend".as_bytes());
    let rows: Vec<_> = t.rows().into_iter().map(|r| (r.text[..r.len].to_string(), r.wrapped)).collect();
    let want = [("ab cd ", false), ("ef", true), ("xxxxx", false), ("修y", true), ("end", false)];
    assert_eq!(rows, want.map(|(text, wrapped)| (text.to_string(), wrapped)));
    assert!(t.rows().iter().all(|row| row.text.chars().count() == 6));
    assert_eq!(t.plain_rows(), "ab cd\nef\nxxxxx\n修y\nend");
}

#[test]
fn bells_notifications_and_clipboard_writes_reach_us_in_order_with_status_and_title() {
    let mut t = Terminal::new(80, 24, 1 << 20);
    let mut said = |text: &str| {
        text.as_bytes().chunks(3).for_each(|part| t.write(part));
        let effects = t.take_effects();
        t.take_status_reports();
        t.take_title_changed();
        t.take_progress();
        (effects, String::from_utf8(t.take_responses()).unwrap())
    };
    let at_start = |what| PlacedEffect { what, after_reports: 0, last: false };
    let notify = |title: &str, body: &str| at_start(Effect::Notify { title: title.into(), body: body.into() });
    let place = |list: Vec<PlacedEffect>| (list, String::new());
    assert_eq!(said("a\x07b"), place(vec![at_start(Effect::Bell)]));
    assert_eq!(said("\x1b]9;tests: pass\x07"), place(vec![notify("", "tests: pass")]), "its end is no bell");
    assert_eq!(said("\x1b]777;notify;Build;done; ok\x1b\\"), place(vec![notify("Build", "done; ok")]));
    let clipboard = |data: Option<&[u8]>| at_start(Effect::Clipboard(data.map(<[u8]>::to_vec)));
    assert_eq!(said("\x1b]52;c;aGkAIQ==\x07"), place(vec![clipboard(Some(b"hi\0!"))]));
    assert_eq!(said("\x1b]52;;aGk\x07"), place(vec![clipboard(Some(b"hi"))]));
    let long = |raw: usize| format!("\x1b]52;c;{}\x07", "AAAA".repeat(raw.div_ceil(3)));
    assert_eq!(said(&long(CLIPBOARD_MAX_BYTES - 1)).0, [clipboard(Some(&vec![0; CLIPBOARD_MAX_BYTES / 3 * 3]))]);
    assert_eq!(said(&long(CLIPBOARD_MAX_BYTES + 1)), place(vec![clipboard(None)]));
    // Progress, a question, the X selection, clearing it, and what isn't base64.
    for nothing in ["9;4;1;40", "52;c;?", "52;p;aGk=", "52;c;", "52;c;a", "99;;hello", "2;title"] {
        assert_eq!(said(&format!("\x1b]{nothing}\x07")), place(vec![]), "{nothing}");
    }
    // Kitty's clipboard is refused at once, as before.
    let (none, reply) = said("\x1b]5522;type=write:id=7\x1b\\");
    assert!(none.is_empty() && reply.contains("ENOSYS"), "{reply:?}");

    let (placed, _) = said("\x07\x1b]7501;state=working\x07\x1b]7501;state=done\x07\x07\x1b]2;done\x07\x07");
    let places: Vec<_> = placed.iter().map(|e| (e.after_reports, e.last)).collect();
    assert_eq!(places, [(0, false), (2, false), (2, true)]);
    assert_eq!(said("\x1b]9;4;1;40\x07\x07").0.len(), 1);
    let (placed, _) = said("\x07\x1b]9;4;1;40\x07\x07");
    assert_eq!(placed.iter().map(|e| e.last).collect::<Vec<_>>(), [false, true], "after the progress");
    let long = said(&format!("\x1b]9;{}\x07", "x".repeat(10_000))).0;
    assert!(!format!("{long:?}").contains(&"x".repeat(4096)), "no notification is long");
    assert_eq!(said(&"\x07".repeat(1000)).0.len(), MAX_EFFECTS, "no more than anyone is told");
}

#[test]
fn a_wiped_terminal_keeps_modes_and_no_text() {
    for before in [
        "",
        "\x1b[?1049hfull screen",
        "\x1b[2;3r\x1b[?6h",
        "\x1b[1\"qprotected\x1b[0\"q",
        "\x1b]133;A\x07$ \x1b]133;B\x07",
    ] {
        let mut t = Terminal::new(20, 4, 1 << 20);
        t.write(b"\x1b[?2004h\x1b]2;title\x07");
        t.write("a secret line\r\n".repeat(30).as_bytes());
        t.write(before.as_bytes());
        t.write(b"secret\x1b[3");
        t.wipe();
        assert_eq!((t.plain_text().trim(), t.history_rows(), t.cursor()), ("", 0, (0, 0, false)), "{before:?}");
        assert!(t.dec_mode(2004) && t.title() == "title");
        t.write(b"new");
        assert_eq!(t.plain_text(), "new");
    }
}
