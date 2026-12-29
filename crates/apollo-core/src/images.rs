//! Kept images as the kitty commands that show them again: on a viewer that
//! attached later, and on our own screen after a restart. All say `q=2`, so
//! nothing answers them.
//!
//! shortcut: an upload in pieces whose start a viewer missed is not among them,
//! so it lacks that image until the next paint; repaint it once the upload ends
//! if programs are seen to send large images while viewers attach.

use base64::Engine;
use ghostty_vt::{Image, Placement, Terminal};
use std::io::Write;

/// A command can only place an image on the screen, not in the history above.
/// Those are placed relative to an invisible pixel in the top left cell.
const ANCHOR: u32 = 1_095_779_122;
/// The most a command may carry.
const CHUNK: usize = 4096;

/// For a paint, after `history` rows scrolled up and before the screen's text:
/// that viewer may have had other images, and half of another.
pub fn below_text(screen: &Terminal, alternate: bool, history: usize) -> Vec<u8> {
    let mut out = b"\x1b_Ga=d,q=2\x1b\\".to_vec();
    out.extend(show(&screen.images(alternate), -i64::try_from(history).unwrap_or(i64::MAX)));
    out.extend(b"\x1b[H");
    out
}

/// For a terminal that already is as `screen` is, except for the images.
pub fn over(screen: &Terminal) -> Vec<u8> {
    let alternate = screen.alt_screen();
    let hidden = if alternate { show(&screen.images(false), i64::MIN) } else { Vec::new() };
    let shown = show(&screen.images(alternate), i64::MIN);
    if hidden.is_empty() && shown.is_empty() {
        return Vec::new();
    }
    let (col, row, wraps) = screen.cursor();
    // Moving back would lose a wrap that waits for the next character, and
    // counts from the margins in origin mode. shortcut: this overwrites the
    // cursor the program saved; keep it when a program is seen to miss it.
    let save = wraps || screen.dec_mode(6);
    let mut out = if save { b"\x1b7\x1b[?6l".to_vec() } else { Vec::new() };
    if !hidden.is_empty() {
        out.extend(b"\x1b[?47l");
        out.extend(hidden);
        out.extend(b"\x1b[?47h");
    }
    out.extend(shown);
    if save {
        out.extend(b"\x1b8");
    } else {
        let _ = write!(out, "\x1b[{};{}H", row + 1, col + 1);
    }
    out
}

/// Sends each image once and places it, unless all of it is above row `from`.
fn show(images: &[Image], from: i64) -> Vec<u8> {
    let mut out = Vec::new();
    let mut anchored = false;
    for image in images.iter().filter(|i| i.id != ANCHOR) {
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
                    if !std::mem::replace(&mut anchored, true) {
                        out.extend(b"\x1b[H");
                        transmit(&mut out, ANCHOR, 32, (1, 1), &[0; 4]);
                        place(&mut out, ANCHOR, ",p=1,C=1");
                    }
                    keys.push_str(&format!(",P={ANCHOR},Q=1,H={col},V={row}"));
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
            ("origin mode", format!("{image}\x1b[2;4r\x1b[?6h\x1b[2;3H")),
            ("both screens", format!("one{image}\x1b[?1049h\x1b[2;2Htwo{image}\x1b[4;5H")),
        ] {
            let mut screen = Terminal::new(20, 5, 1 << 20);
            screen.write(output.as_bytes());
            let mut restored = Terminal::restore(&screen.snapshot().unwrap(), 1 << 20).unwrap();
            restored.set_cell_size(screen.cell_size());
            restored.write(&over(&screen));
            assert!(restored.take_responses().is_empty(), "{what}");
            for t in [&mut screen, &mut restored] {
                t.write(b"Z\x1b[6n");
            }
            assert_eq!(restored.take_responses(), screen.take_responses(), "{what}");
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
}
