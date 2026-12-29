//! Kept images as the kitty commands that show them on a viewer that attached
//! later. All say `q=2`, so nothing answers them.

use base64::Engine;
use ghostty_vt::{Placement, Terminal};
use std::io::Write;

/// A command can only place an image on the screen, not in the history above.
/// Those are placed relative to an invisible pixel in the top left cell.
/// The pixel has this id, or the next lower one that no image has.
const ANCHOR: u32 = 1_095_779_122;
/// The most a command may carry.
const CHUNK: usize = 4096;

/// For a paint, after `history` rows scrolled up and before the screen's text:
/// that viewer may have had other images, and half of another. The images of an
/// alternate screen that `CSI ? 47 h` shows again come with the primary one.
pub fn below_text(screen: &Terminal, alternate: bool, history: usize) -> Vec<u8> {
    const CLEAR: &[u8] = b"\x1b_Ga=d,q=2\x1b\\";
    let hidden = if screen.alt_screen() { Vec::new() } else { show(screen, true, i64::MIN) };
    let mut out = Vec::new();
    if !hidden.is_empty() {
        out = [b"\x1b[?47h", CLEAR, &hidden, b"\x1b[?47l"].concat();
    }
    out.extend(CLEAR);
    out.extend(show(screen, alternate, -i64::try_from(history).unwrap_or(i64::MAX)));
    out.extend(b"\x1b[H");
    out
}

/// For a terminal that already is as `screen` is, except for the images.
pub fn over(screen: &Terminal) -> Vec<u8> {
    let alternate = screen.alt_screen();
    let hidden = show(screen, !alternate, i64::MIN);
    let shown = show(screen, alternate, i64::MIN);
    if hidden.is_empty() && shown.is_empty() {
        return Vec::new();
    }
    // In origin mode the cursor can't go everywhere.
    let origin = screen.dec_mode(6);
    let mut out = if origin { b"\x1b[?6l".to_vec() } else { Vec::new() };
    if !hidden.is_empty() {
        let [there, back] = if alternate { [b"\x1b[?47l", b"\x1b[?47h"] } else { [b"\x1b[?47h", b"\x1b[?47l"] };
        out.extend(there);
        out.extend(hidden);
        out.extend(back);
    }
    out.extend(shown);
    if origin {
        out.extend(b"\x1b[?6h");
    }
    out.extend(screen.cursor_state().as_bytes());
    out
}

/// Sends each image once and places it, unless all of it is above row `from`.
fn show(screen: &Terminal, alternate: bool, from: i64) -> Vec<u8> {
    let mut out = Vec::new();
    let mut anchor = None;
    for image in screen.images(alternate) {
        let seen = |p: &&Placement| {
            p.at.is_none_or(|(_, row)| i64::from(row) >= from || i64::from(row) + i64::from(p.rows) > 0)
        };
        for (n, p) in image.placements.iter().filter(seen).enumerate() {
            if n == 0 {
                transmit(&mut out, image.id, image.depth, (image.width, image.height), image.data);
            }
            let mut keys = String::new();
            match p.at {
                None => keys.push_str(",U=1"),
                Some((col, row)) if col >= 0 && row >= 0 => {
                    let _ = write!(out, "\x1b[{};{}H", row + 1, col + 1);
                    keys.push_str(",C=1");
                }
                Some((col, row)) => {
                    let anchor = *anchor.get_or_insert_with(|| {
                        let id = screen.unused_image_id(ANCHOR);
                        out.extend(b"\x1b[H");
                        transmit(&mut out, id, 32, (1, 1), &[0; 4]);
                        place(&mut out, id, ",p=1,C=1");
                        id
                    });
                    keys.push_str(&format!(",P={anchor},Q=1,H={col},V={row}"));
                }
            }
            let [x, y, w, h] = p.crop;
            let ([left, top], [cols, rows]) = (p.offset, p.cells);
            for (key, value) in
                [('p', p.id), ('x', x), ('y', y), ('w', w), ('h', h), ('X', left), ('Y', top), ('c', cols), ('r', rows)]
            {
                if value != 0 {
                    keys.push_str(&format!(",{key}={value}"));
                }
            }
            if p.z != 0 {
                keys.push_str(&format!(",z={}", p.z));
            }
            place(&mut out, image.id, &keys);
        }
    }
    out
}

fn place(out: &mut Vec<u8>, id: u32, keys: &str) {
    let _ = write!(out, "\x1b_Ga=p,q=2,i={id}{keys}\x1b\\");
}

fn transmit(out: &mut Vec<u8>, id: u32, depth: u8, (width, height): (u32, u32), pixels: &[u8]) {
    let data = base64::engine::general_purpose::STANDARD.encode(pixels);
    let mut chunks = data.as_bytes().chunks(CHUNK).peekable();
    let mut keys = format!("a=t,q=2,i={id},f={depth},s={width},v={height},");
    while let Some(chunk) = chunks.next() {
        let _ = write!(out, "\x1b_G{keys}m={};", u8::from(chunks.peek().is_some()));
        out.extend(chunk);
        out.extend(b"\x1b\\");
        keys = "q=2,".into();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_leave_the_cursor_and_the_other_screen_as_they_were() {
        let image = "\x1b_Ga=T,f=24,s=1,v=1,c=2,r=1,q=2;AAAA\x1b\\";
        for (what, output) in [
            ("a plain cursor", format!("ab{image}cd")),
            ("a wrap that waits", format!("{image}\x1b[H{}", "x".repeat(20))),
            ("a wide wrap that waits", format!("{image}\x1b[H{}\x1b[31m漢", "x".repeat(18))),
            ("origin mode", format!("{image}\x1b[2;4r\x1b[?6h\x1b[2;3H")),
            ("a wrap in origin mode", format!("{image}\x1b[2;4r\x1b[?6h\x1b[3;1H{}", "x".repeat(20))),
            ("both screens", format!("one{image}\x1b[?1049h\x1b[2;2Htwo{image}\x1b[4;5H")),
            ("a hidden alternate screen", format!("\x1b[?47h\x1b[2;2Htwo{image}\x1b[?47l\x1b[3;3Hone{image}")),
        ] {
            let output = format!("\x1b[4;7H\x1b[35m\x1b7\x1b[0m\x1b[H{output}");
            let mut screen = Terminal::new(20, 5, 1 << 20);
            screen.write(output.as_bytes());
            let mut restored = Terminal::restore(&screen.snapshot().unwrap(), 1 << 20).unwrap();
            restored.set_cell_size(screen.cell_size());
            restored.write(&over(&screen));
            assert!(restored.take_responses().is_empty(), "{what}");
            // Where the cursor is and was saved, and what the next characters look like.
            for t in [&mut screen, &mut restored] {
                t.write(b"Z\x1b[6n\x1b8\x1b[6nS");
            }
            assert_eq!(
                String::from_utf8_lossy(&restored.take_responses()),
                String::from_utf8_lossy(&screen.take_responses()),
                "{what}"
            );
            let paint = |t: &Terminal| String::from_utf8_lossy(&t.paint(9)).into_owned();
            assert_eq!(paint(&restored), paint(&screen), "{what}: text, colors, modes and cursor");
            assert_eq!(restored.screen_rows(), screen.screen_rows(), "{what}");
            for alternate in [false, true] {
                let at = |t: &Terminal| t.images(alternate).iter().map(|i| i.placements.clone()).collect::<Vec<_>>();
                assert_eq!(at(&restored), at(&screen), "{what}");
            }
            if screen.alt_screen() {
                for t in [&mut screen, &mut restored] {
                    t.write(b"\x1b[?1049l!");
                }
                assert_eq!(restored.screen_rows(), screen.screen_rows(), "{what}: the primary screen");
            }
        }
    }

    #[test]
    fn a_paint_has_the_images_of_the_hidden_alternate_screen() {
        let image = |id| format!("\x1b_Ga=T,f=24,s=1,v=1,c=2,r=1,i={id},q=2;AAAA\x1b\\");
        let mut screen = Terminal::new(20, 5, 1 << 20);
        let (hidden, shown) = (image(8), image(7));
        screen.write(format!("\x1b[?47h\x1b[2;3H{hidden}\x1b[?47l\x1b[4;5H\x1b[31mone{shown}").as_bytes());
        for reflow in [false, true] {
            let mut viewer = Terminal::new(20, 5, 1 << 20);
            viewer.write(format!("\x1b[?47h{}\x1b[?47l", image(9)).as_bytes());
            viewer.write(&screen.paint_over(0, reflow, [&below_text(&screen, false, 0), &[]]));
            for alternate in [false, true] {
                let at = |t: &Terminal| {
                    t.images(alternate).iter().map(|i| (i.id, i.placements.clone())).collect::<Vec<_>>()
                };
                assert_eq!(at(&viewer), at(&screen), "alternate: {alternate}");
            }
            assert!(!viewer.alt_screen());
            assert_eq!((viewer.cursor_state(), viewer.screen_rows()), (screen.cursor_state(), screen.screen_rows()));
        }
    }

    #[test]
    fn a_link_in_the_last_column_stays_whole_while_a_wrap_waits() {
        let image = "\x1b_Ga=T,f=24,s=1,v=1,c=2,r=1,q=2;AAAA\x1b\\\x1b[2H";
        let (open, close) = ("\x1b]8;id=a;https://example.com/a\x1b\\", "\x1b]8;;\x1b\\");
        let (link, wide) = ("x".repeat(10), "x".repeat(8) + "漢");
        for (what, line) in [
            ("a link that ended", format!("{open}{link}{close}")),
            ("a wide character", format!("{open}{wide}{close}")),
            ("a link that goes on", format!("{open}{link}")),
            ("a link that begins behind it", format!("{link}{open}")),
            ("another link behind it", format!("{open}{link}\x1b]8;;https://example.com/b\x1b\\")),
        ] {
            let mut screen = Terminal::new(20, 5, 1 << 20);
            screen.write(format!("{image}{}{line}", "x".repeat(10)).as_bytes());
            let mut restored = Terminal::restore(&screen.snapshot().unwrap(), 1 << 20).unwrap();
            restored.write(&over(&screen));
            for t in [&mut screen, &mut restored] {
                t.write(b"next");
            }
            assert_eq!(restored.styled_text(0..5, false), screen.styled_text(0..5, false), "{what}");
        }
    }

    #[test]
    fn an_image_with_the_anchors_id_is_shown_like_any_other() {
        let mut screen = Terminal::new(20, 5, 1 << 20);
        screen.write(format!("\x1b_Ga=T,f=24,s=1,v=1,i={ANCHOR},q=2;AAAA\x1b\\{}", "\r\n".repeat(9)).as_bytes());
        let mut viewer = Terminal::restore(&screen.snapshot().unwrap(), 1 << 20).unwrap();
        viewer.write(&over(&screen));
        let images = viewer.images(false);
        let image = images.iter().find(|i| i.id == ANCHOR).expect("the program's image");
        assert_eq!((image.data, image.placements[0].at), (&[0u8; 3][..], Some((0, -5))));
    }
}
