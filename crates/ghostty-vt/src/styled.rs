//! Text with its styles (SGR) and links (OSC 8), and nothing else.

use super::*;
use std::collections::HashMap;
use std::ops::Range;

/// A link on a line: from and to which character, and where it goes.
type Link = (usize, usize, String);

/// What a screen row adds to its line.
struct Row {
    has_text: bool,
    /// Characters the formatter writes for it.
    width: usize,
    links: Vec<Link>,
}

impl Terminal {
    /// Some lines of `plain_text` (`joined`) or of `screen_rows`, with styles and links.
    /// Each line stands alone: no style or link runs on into the next.
    pub fn styled_text(&self, lines: Range<usize>, joined: bool) -> String {
        let text = self.format_with(ffi::FORMAT_VT, None, false, joined);
        let text = String::from_utf8_lossy(&text);
        // The formatter ends a line's style at the line's end.
        let all: Vec<&str> = text.split("\r\n").collect();
        let mut links = self.links(lines.start, all.len(), joined);
        let wanted = all.iter().enumerate().skip(lines.start).take(lines.len());
        let styled = wanted.map(|(n, line)| {
            let line = line.trim_end_matches(' ');
            links.remove(&n).map_or_else(|| line.to_string(), |links| with_links(line, &links))
        });
        styled.collect::<Vec<_>>().join("\n")
    }

    /// Links by line, for the lines from `from` up to the last of `count`. The formatter leaves
    /// them out, so this follows how it turns rows into lines, upwards from the last row with text.
    fn links(&self, from: usize, count: usize, joined: bool) -> HashMap<usize, Vec<Link>> {
        let mut lines: HashMap<usize, Vec<Row>> = HashMap::new();
        let mut line = None;
        for y in (0..self.history_rows() + u32::from(self.size().1)).rev() {
            let Some(grid) = self.grid_ref(ffi::POINT_SCREEN, 0, y) else { break };
            let wraps = joined && row_flag(&grid, ffi::ROW_WRAP);
            let linked = row_flag(&grid, ffi::ROW_HYPERLINK);
            let row = (line.is_none() || wraps || linked).then(|| self.row(grid, linked));
            let has_text = row.as_ref().is_none_or(|row| row.has_text);
            let at = match line {
                None if !has_text => continue,
                None => count - 1,
                // A row that wraps goes on in the row below it.
                Some(below) if wraps && has_text => below,
                Some(0) => break,
                Some(below) => below - 1,
            };
            if at < from {
                break;
            }
            line = Some(at);
            if let Some(row) = row {
                lines.entry(at).or_default().push(row);
            }
        }
        let joined = lines.into_iter().map(|(line, rows)| {
            let (mut links, mut start) = (Vec::new(), 0);
            for row in rows.into_iter().rev() {
                for (from, to, uri) in row.links {
                    add(&mut links, (start + from, start + to, uri));
                }
                start += row.width;
            }
            (line, links)
        });
        joined.filter(|(_, links)| !links.is_empty()).collect()
    }

    fn row(&self, mut grid: ffi::GridRef, linked: bool) -> Row {
        let mut row = Row { has_text: false, width: 0, links: Vec::new() };
        for x in 0..self.size().0 {
            grid.x = x;
            let (mut cell, mut wide, mut has_text, mut chars) = (0u64, 0i32, false, 0usize);
            unsafe {
                ffi::ghostty_grid_ref_cell(&grid, &mut cell);
                ffi::ghostty_cell_get(cell, ffi::CELL_WIDE, (&raw mut wide).cast());
                ffi::ghostty_cell_get(cell, ffi::CELL_HAS_TEXT, (&raw mut has_text).cast());
                ffi::ghostty_grid_ref_graphemes(&grid, ptr::null_mut(), 0, &mut chars);
            }
            // The second half of a wide character, or the gap before one that didn't fit.
            if wide >= 2 {
                continue;
            }
            let start = row.width;
            row.has_text |= has_text;
            row.width += chars.max(1);
            if let Some(uri) = linked.then(|| link(&grid)).flatten() {
                add(&mut row.links, (start, row.width, uri));
            }
        }
        row
    }
}

/// Adds a link after the others, or makes the last one longer when it goes on.
fn add(links: &mut Vec<Link>, link: Link) {
    match links.last_mut().filter(|last| last.1 == link.0 && last.2 == link.2) {
        Some(last) => last.1 = link.1,
        None => links.push(link),
    }
}

/// Where the cell's link goes. One with control characters is left out: it could carry a sequence.
pub(super) fn link(grid: &ffi::GridRef) -> Option<String> {
    let mut len = 0;
    if unsafe { ffi::ghostty_grid_ref_hyperlink_uri(grid, ptr::null_mut(), 0, &mut len) } != ffi::OUT_OF_SPACE {
        return None;
    }
    let mut uri = vec![0; len];
    let rc = unsafe { ffi::ghostty_grid_ref_hyperlink_uri(grid, uri.as_mut_ptr(), uri.len(), &mut len) };
    let uri = String::from_utf8(uri).ok().filter(|_| rc == ffi::SUCCESS)?;
    (!uri.chars().any(char::is_control)).then_some(uri)
}

/// `line` (text and SGR) with its links around their characters.
fn with_links(line: &str, links: &[Link]) -> String {
    const CLOSE: &str = "\x1b]8;;\x1b\\";
    let mut out = String::with_capacity(line.len() + links.len() * 64);
    let mut links = links.iter().peekable();
    let (mut at, mut open) = (0, None);
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            out.push(c);
            for c in chars.by_ref() {
                out.push(c);
                if c == 'm' {
                    break;
                }
            }
            continue;
        }
        if open == Some(at) {
            out.push_str(CLOSE);
            open = None;
        }
        if let Some((_, to, uri)) = links.next_if(|(from, _, _)| *from == at) {
            out.push_str(&format!("\x1b]8;;{uri}\x1b\\"));
            open = Some(*to);
        }
        out.push(c);
        at += 1;
    }
    if open.is_some() {
        out.push_str(CLOSE);
    }
    out
}
