//! Clearing a terminal around the line someone is typing on.

use super::*;

impl Terminal {
    /// Whether the parser is between sequences: the only place where other bytes may go in.
    pub fn at_ground(&self) -> bool {
        let mut ground = false;
        unsafe { ffi::ghostty_terminal_get(self.raw, ffi::DATA_VT_GROUND, (&raw mut ground).cast()) };
        ground
    }

    /// Drops the scrollback and the main screen, except the line with the cursor (all rows it
    /// wraps over), which moves to the top. The cursor stays where it is on that line; modes,
    /// margins and colors stay too. What of the line is in the scrollback already goes with it.
    /// False, and nothing changed, on the alternate screen, or in origin mode: there the cursor
    /// can't leave the margins, so the line has no way to the top. Only at ground.
    pub fn clear(&mut self) -> bool {
        debug_assert!(self.at_ground());
        if self.alt_screen() || self.dec_mode(6) {
            return false;
        }
        let mut cursor = 0u16;
        unsafe { ffi::ghostty_terminal_get(self.raw, ffi::DATA_CURSOR_Y, (&raw mut cursor).cast()) };
        let rows = self.size().1;
        let (mut first, mut last) = (cursor, cursor);
        while first > 0 && self.continues_wrap(ffi::POINT_ACTIVE, first.into()) {
            first -= 1;
        }
        while last + 1 < rows && self.continues_wrap(ffi::POINT_ACTIVE, u32::from(last) + 1) {
            last += 1;
        }
        let margins = self.state(ffi::TerminalExtra { scrolling_region: true, ..Default::default() });
        let place = self.cursor_state();
        // The new blank rows get the default background; margins would hold rows back.
        let mut out = String::from("\x1b[0m\x1b[r");
        if self.dec_mode(69) {
            out.push_str("\x1b[s");
        }
        // Erasing text leaves images: those on the rows below go one row at a time.
        for row in last + 2..=rows {
            out.push_str(&format!("\x1b_Ga=d,d=Y,y={row},q=2\x1b\\"));
        }
        if last + 1 < rows {
            out.push_str(&format!("\x1b[{};1H\x1b[J", last + 2));
        }
        if first > 0 {
            out.push_str(&format!("\x1b[{first}S"));
        }
        out.push_str("\x1b[3J");
        out.push_str(&margins);
        // `CSI row;col H`, then what a pending wrap and the colors need: the row has moved.
        let (row, rest) = place.strip_prefix("\x1b[").and_then(|p| p.split_once(';')).unwrap_or(("1", "1H"));
        let row = row.parse::<u16>().unwrap_or(1).saturating_sub(first).max(1);
        out.push_str(&format!("\x1b[{row};{rest}"));
        self.write(out.as_bytes());
        true
    }

    /// No text, history or image of the main screen stays, whatever the program was in the middle
    /// of; its modes and title do. The cursor goes to the top left.
    pub fn wipe(&mut self) {
        // Scrolled out rather than erased: programs can protect text from being erased.
        let out = format!("\x18\x1b[?1049l\x1b[?6l\x1b[?69l\x1b[0m\x1b[r\x1b[{}S\x1b[3J\x1b[H", self.size().1);
        self.write(out.as_bytes());
    }

    /// The bytes that bring the cursor back to where it is, with its colors and a wrap
    /// that waits for the next character. For the margins and the origin mode set now.
    pub fn cursor_state(&self) -> String {
        let around = |screen| ffi::TerminalExtra { modes: true, scrolling_region: true, screen, ..Default::default() };
        // Rows count from the margins in origin mode, which the formatter only heeds with both.
        let before = self.state(around(Default::default())).len();
        let mut all = self.state(around(ffi::ScreenExtra { cursor: true, style: true, ..Default::default() }));
        let state = all.split_off(before);
        // A wrap that waits comes back by writing the last cell again, which the formatter does
        // without the cell's link: under the one for what comes next.
        let (x, y, waits) = self.cursor();
        let Some((place, rest)) = state.split_once('H').filter(|_| waits) else { return state };
        let link = self.grid_ref(ffi::POINT_ACTIVE, x, y.into()).and_then(|cell| styled::link(&cell));
        let link = link.unwrap_or_default();
        let next = self.state(ffi::TerminalExtra {
            screen: ffi::ScreenExtra { hyperlink: true, ..Default::default() },
            ..Default::default()
        });
        if next.is_empty() && link.is_empty() || next.ends_with(&format!(";{link}\x1b\\")) {
            return state;
        }
        format!("{place}H\x1b]8;;{link}\x1b\\{rest}\x1b]8;;\x1b\\{next}")
    }

    /// The bytes that restore this state, without any screen content.
    fn state(&self, mut extra: ffi::TerminalExtra) -> String {
        extra.size = size_of::<ffi::TerminalExtra>();
        extra.screen.size = size_of::<ffi::ScreenExtra>();
        // The formatter always writes content first: one cell, cut off again.
        let Some(cell) = self.select(ffi::POINT_ACTIVE, (0, 0), (0, 0)) else { return String::new() };
        let content = self.format_with(ffi::FORMAT_VT, Some(&cell), false, false).len();
        let all = self.format_extra(ffi::FORMAT_VT, Some(&cell), extra, false);
        String::from_utf8_lossy(&all[content..]).into_owned()
    }
}
