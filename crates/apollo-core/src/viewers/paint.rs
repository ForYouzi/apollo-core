//! What a viewer is painted with: the screen as escape sequences or as a
//! snapshot, its images, and the state around them.

use super::Viewer;
use crate::runtime::State;
use crate::wire;

/// How a screen is painted on a viewer: as escape sequences, those with soft
/// wraps kept (for a viewer at the terminal's own grid), or Ghostty's snapshot.
pub(super) const ANSI: usize = 0;
pub(super) const REFLOW: usize = 1;
pub(super) const SNAPSHOT: usize = 2;
/// Added to a form: with the images too.
pub(super) const IMAGES: usize = 3;
pub(crate) const FORMS: usize = 6;
/// The bare screen in each of these forms, where someone needs it.
pub(crate) type Screens = [Option<Bare>; FORMS];
pub(crate) type Paints = [Option<Paint>; FORMS];

pub(crate) struct Bare {
    pub(crate) screen: Vec<u8>,
    /// Those a snapshot leaves out; escape sequences have them in `screen`.
    images: Vec<u8>,
}

/// What puts the whole screen on a viewer: a snapshot if it takes those, then bytes.
pub(crate) struct Paint {
    snapshot: Vec<u8>,
    pub(super) bytes: Vec<u8>,
}

impl Paint {
    /// Whatever its size, which the terminal's scrollback setting bounds: it still flows by credit.
    pub(super) fn queue(&self, out: &mut wire::Outbox, channel: u32) {
        out.paint(channel, wire::SNAPSHOT, &self.snapshot);
        out.paint(channel, wire::DATA, &self.bytes);
    }
}

/// None: no snapshot can be taken inside a sequence too long to replay.
pub(crate) fn bare_screen(screen: &ghostty_vt::Terminal, form: usize, history: usize) -> Option<Bare> {
    let (form, images) = (form % IMAGES, form >= IMAGES);
    if form == SNAPSHOT {
        let images = if images { crate::images::over(screen) } else { Vec::new() };
        return Some(Bare { screen: screen.snapshot_at_ground()?, images });
    }
    let below = |alternate, history| {
        if images { crate::images::below_text(screen, alternate, history) } else { Vec::new() }
    };
    let below = [below(false, history), if screen.alt_screen() { below(true, 0) } else { Vec::new() }];
    let screen = screen.paint_over(history, form == REFLOW, [&below[0], &below[1]]);
    Some(Bare { screen, images: Vec::new() })
}

/// What viewers are painted with.
pub(super) struct Now {
    pub(super) paints: Paints,
    pub(super) grid: (u16, u16),
    /// They must skip the rest of a sequence too long to replay.
    pub(super) recovering: bool,
    pub(super) uploading: bool,
}

/// The paints these viewers need, without history except in a snapshot.
pub(super) fn paints<'a>(st: &State, id: u32, viewers: impl Iterator<Item = &'a Viewer>) -> Now {
    let mut paints = Paints::default();
    for form in viewers.map(Viewer::form) {
        if paints[form].is_none() {
            paints[form] = paint(st, id, 0, form);
        }
    }
    Now {
        paints,
        grid: st.reg.terminals.get(&id).map_or((0, 0), |t| (t.cols, t.rows)),
        recovering: st.screens.get(&id).is_some_and(|s| s.continuation().is_none()),
        uploading: st.relays.get(&id).is_some_and(|r| r.uploading),
    }
}

/// The screen with its state, then the start of a sequence that live bytes finish.
pub(super) fn paint(st: &State, id: u32, history: usize, form: usize) -> Option<Paint> {
    #[cfg(test)]
    super::tests::PAINTS.with(|n| n.set(n.get() + 1));
    let screen = &st.screens[&id];
    let mut paint = with_state(st, id, form, bare_screen(screen, form, history)?);
    paint.bytes.extend(match st.relays.get(&id) {
        Some(relay) => relay.continuation(screen),
        None => screen.continuation().unwrap_or_default(),
    });
    Some(paint)
}

pub(super) fn with_state(st: &State, id: u32, form: usize, Bare { screen, images }: Bare) -> Paint {
    if form % IMAGES != SNAPSHOT {
        return Paint { snapshot: Vec::new(), bytes: paint_state(st, id, screen) };
    }
    let mut snapshot = (screen.len() as u32).to_le_bytes().to_vec();
    snapshot.extend(screen);
    let mut bytes = paint_state(st, id, Vec::new());
    bytes.extend(images);
    Paint { snapshot, bytes }
}

/// The screen, then the latest 7501 report of every record and whether the
/// program wants win32 key events (both pass through to viewers, so a new one
/// must see them too; a viewer repainted after falling behind gets the mode
/// either way).
fn paint_state(st: &State, id: u32, screen: Vec<u8>) -> Vec<u8> {
    // A backlog may have ended in any parser state, not at an escape boundary.
    let mut paint = vec![0x18];
    paint.extend(screen);
    let t = &st.reg.terminals[&id];
    paint.extend(if t.win32_input { b"\x1b[?9001h" } else { b"\x1b[?9001l" });
    let root = t.status.iter().map(|s| ("", s));
    for (rid, status) in root.chain(t.records.iter().map(|(k, s)| (k.as_str(), s))) {
        paint.extend(status.encode(rid).as_bytes());
    }
    paint
}
