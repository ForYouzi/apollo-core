//! Reading a full-screen app's history by scrolling it: glue each page onto
//! what was already read. Rows are screen rows, each exactly as wide as the screen;
//! only the text that comes out joins those the terminal wrapped.

use crate::runtime::Core;
use crate::terminals::Terminal;
use ghostty_vt::Row;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Of the rows two screens could share, how many must match to be "the same screen".
const SIMILAR_PERCENT: usize = 70;
/// Of the rows two pages overlap in, how many must match to trust a scroll distance.
const ALIGN_PERCENT: usize = 30;

#[derive(Debug, PartialEq)]
pub enum Merge {
    /// The page scrolled up: this many new rows were added on top.
    Advanced(usize),
    /// Nothing moved (at the top, or the app ignored the scroll).
    Unchanged,
    /// Can't tell how far it moved: don't trust anything more.
    Unaligned,
    /// Only blank rows are left to line up with (a picture, to us): text just
    /// scrolled out above them (`None`), or new text came in above them (`Some`:
    /// how many rows below the stretch are known exactly).
    Gap(Option<usize>),
}

const TRACK: char = '│';
const THUMBS: [char; 2] = ['┃', '█'];

/// What a row says, for comparing: trailing space trimmed, and a scrollbar
/// (3+ rows ending in track and thumb glyphs) left out, since it moves while
/// the text doesn't. Its rows needn't touch: an overlay or a picture's first
/// row may cover it. The rows themselves are never changed.
fn identities(rows: &[Row]) -> Vec<String> {
    let bar = has_scrollbar(rows);
    rows.iter()
        .map(|row| {
            let mut text = row.text.clone();
            if bar && bar_glyph(row).is_some() {
                text.pop();
            }
            text.trim_end().to_string()
        })
        .collect()
}

/// The scrollbar glyph a row ends in, if any.
fn bar_glyph(row: &Row) -> Option<char> {
    row.text.chars().last().filter(|&c| c == TRACK || THUMBS.contains(&c))
}

fn has_scrollbar(rows: &[Row]) -> bool {
    let glyphs: Vec<char> = rows.iter().filter_map(bar_glyph).collect();
    glyphs.len() >= 3 && glyphs.contains(&TRACK) && glyphs.iter().any(|c| THUMBS.contains(c))
}

/// A scrollbar whose thumb is not at the top: there is more above.
/// Track above the thumb, looking up from it: rows without a glyph (an
/// overlay, a picture) are skipped, and a box corner ends the scrollbar.
fn scrolled_down(rows: &[Row]) -> bool {
    let Some(thumb) = rows.iter().position(|r| bar_glyph(r).is_some_and(|c| THUMBS.contains(&c))) else {
        return false;
    };
    has_scrollbar(rows)
        && rows[..thumb]
            .iter()
            .rev()
            .map(|r| r.text.chars().last())
            .take_while(|c| !matches!(c, Some('┐' | '┘' | '┤' | '╮' | '╯')))
            .any(|c| c == Some(TRACK))
}

fn mostly_blank(ids: &[String]) -> bool {
    ids.iter().filter(|id| !id.is_empty()).count() * 2 < ids.len()
}

/// Whether two screens show the same thing, give or take a small changing
/// region (a timer, a spinner).
pub fn similar(a: &[Row], b: &[Row]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    // Inside a picture only the scrollbar shows where the view is.
    let (ids_a, ids_b) = (identities(a), identities(b));
    if mostly_blank(&ids_a)
        && has_scrollbar(a)
        && has_scrollbar(b)
        && !a.iter().map(bar_glyph).eq(b.iter().map(bar_glyph))
    {
        return false;
    }
    let (a, b) = (ids_a, ids_b);
    let pairs: Vec<(&String, &String)> = a.iter().zip(&b).filter(|(x, y)| !x.is_empty() || !y.is_empty()).collect();
    let same = pairs.iter().filter(|(x, y)| x == y).count();
    pairs.is_empty() || same * 100 >= pairs.len() * SIMILAR_PERCENT
}

/// How far `next` scrolled up from `previous`, and a row that proves it: a
/// matching row unique on both pages. Two plausible distances = ambiguous.
fn alignment(previous: &[String], next: &[String]) -> Option<(usize, usize)> {
    let count = |rows: &[String]| {
        let mut n: HashMap<String, usize> = HashMap::new();
        for r in rows {
            *n.entry(r.clone()).or_default() += 1;
        }
        n
    };
    let (in_prev, in_next) = (count(previous), count(next));
    let mut found = None;
    for shift in 1..previous.len() {
        let (mut comparable, mut matches, mut anchor) = (0, 0, None);
        for i in 0..previous.len() - shift {
            let (before, after) = (&previous[i], &next[i + shift]);
            if before.is_empty() || after.is_empty() {
                continue;
            }
            comparable += 1;
            if before == after {
                matches += 1;
                if in_prev[before] == 1 && in_next[after] == 1 {
                    anchor.get_or_insert(i);
                }
            }
        }
        let Some(anchor) = anchor else { continue };
        if matches * 100 < comparable * ALIGN_PERCENT {
            continue;
        }
        if found.is_some() {
            return None;
        }
        found = Some((shift, anchor));
    }
    found
}

/// Glues `next` (one scroll up from `previous`) onto `history`, which starts
/// with `previous`. Overlapping rows are refreshed too: a pinned header may
/// have hidden transcript rows on the previous page.
pub fn merge_up(history: &mut Vec<Row>, previous: &[Row], next: &[Row]) -> Merge {
    if previous.len() != next.len() {
        return Merge::Unaligned;
    }
    let (prev_ids, next_ids) = (identities(previous), identities(next));
    if prev_ids == next_ids {
        return Merge::Unchanged;
    }
    let Some((shift, anchor)) = alignment(&prev_ids, &next_ids) else {
        if let Some(gap) = bridge(history, &prev_ids, &next_ids, next) {
            return gap;
        }
        // Not scrolled, but a small region (a timer, a status row) redrew.
        return if similar(previous, next) { Merge::Unchanged } else { Merge::Unaligned };
    };
    let history_ids = identities(&history[..history.len().min(previous.len())]);
    let raw = previous[anchor].text.trim_end();
    let Some(at) = history_ids.iter().position(|id| *id == prev_ids[anchor] || id == raw) else {
        return Merge::Unaligned;
    };
    let boundary = anchor + shift;
    history.splice(0..at, next[..boundary].iter().cloned());
    // The first row of a picture can't show that it goes on with one above: `next` has that one too.
    history[boundary].wrapped |= next[boundary].wrapped;
    Merge::Advanced(boundary - at)
}

/// A blank stretch too tall to line up across sits between `previous` and
/// `next`. Text left below it (nothing to add), came in above it, or both in
/// one step: new text goes in with one blank row standing for the stretch,
/// whose height is unknown. A few other rows (a timer, a status) may redraw
/// meanwhile, and a page that lost its text must be mostly blank: a pinned row
/// vanishing at the top is not a picture. `None`: not that.
fn bridge(history: &mut Vec<Row>, prev_ids: &[String], next_ids: &[String], next: &[Row]) -> Option<Merge> {
    let (mut left, mut came, mut redrawn) = (Vec::new(), Vec::new(), Vec::new());
    for (i, (p, n)) in prev_ids.iter().zip(next_ids).enumerate() {
        match (p.is_empty(), n.is_empty()) {
            (false, true) => left.push(i),
            (true, false) => came.push(i),
            (false, false) if p != n => redrawn.push(i),
            _ => {}
        }
    }
    // A pinned header giving way to the text above the stretch is part of that text.
    let header = came.first().and_then(|&c| redrawn.first().copied().filter(|&r| r < c));
    let others = redrawn.iter().filter(|&&r| came.first().is_none_or(|&c| r > c)).count();
    let fits = others <= left.len() + came.len()
        && (left.is_empty() || mostly_blank(next_ids))
        && (came.is_empty() || mostly_blank(prev_ids))
        && came.last().zip(left.first()).is_none_or(|(c, l)| c < l);
    match (came.first(), came.last()) {
        _ if !fits => None,
        (Some(&first), Some(&last)) => {
            let (from, to) = (header.unwrap_or(first), last + 1);
            let below = history.len() - first;
            let stretch = Row::from(" ".repeat(next[from].text.chars().count()));
            // Nobody knows what was in between: no line goes on across it.
            history[first].wrapped = false;
            history.splice(from..first, next[from..to].iter().cloned().chain([stretch]));
            Some(Merge::Gap(Some(below)))
        }
        _ if !left.is_empty() => Some(Merge::Gap(None)),
        _ => None,
    }
}

/// Wheel notches per scroll step.
const NOTCHES: usize = 3;
/// Output silent this long (and no synchronized frame open) = the redraw is done.
const SETTLE: Duration = Duration::from_millis(10);
/// How long one scroll step may take to show.
const STEP: Duration = Duration::from_millis(120);
const RESTORE_MAX: Duration = Duration::from_secs(10);
/// The longest a step may stretch to for a slow app.
const MAX_PACE: Duration = Duration::from_secs(1);

fn limit() -> Duration {
    Duration::from_millis(std::env::var("APC_STITCH_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(15_000))
}

/// A stitched read's text, whether it is complete, and if not, why.
pub type Answer = (String, bool, Option<&'static str>);

/// What a read asks for.
#[derive(Clone, Copy)]
pub struct Want {
    /// Lines of history above the screen, or rows if `rows`.
    pub lines: usize,
    /// Rows as they are on the screen; else those the terminal wrapped are one line.
    pub rows: bool,
    /// Scroll only while the program says it is idle or done.
    pub idle: bool,
    /// More was asked for than one read may have: it is only complete with all there is.
    pub capped: bool,
}

/// Where what `want` asks for begins, if all of it is there. The screen's first
/// line can begin above the screen, and the first row known go on from one above it.
fn start(rows: &[Row], screen: usize, want: Want) -> Option<usize> {
    let first = rows.len().checked_sub(screen)?;
    if want.rows {
        return first.checked_sub(want.lines);
    }
    (1..=first).rev().filter(|&at| !rows[at].wrapped).nth(want.lines)
}

/// What a stitched read captured: the rows (history, then the screen), how
/// many of them are the screen, whether it reached the top, how many rows at
/// the bottom are exact (all, unless it crossed a blank stretch), and why it
/// stopped short.
pub struct Capture {
    /// The size it was drawn for: at another one it is of no use.
    grid: (u16, u16),
    rows: Vec<Row>,
    screen: usize,
    top: bool,
    exact: usize,
    stopped: Option<&'static str>,
}

impl Capture {
    /// It reached the top, or holds as much history as asked for.
    fn covers(&self, want: Want) -> bool {
        self.top || start(&self.rows, self.screen, want).is_some()
    }

    /// The screen and the history asked for.
    fn answer(&self, want: Want) -> Answer {
        let from = start(&self.rows, self.screen, want).unwrap_or(0);
        let text = text(&self.rows[from..], want.rows);
        if !self.covers(want) {
            (text, false, self.stopped)
        } else if self.rows.len() - from > self.exact {
            (text, false, Some("gap"))
        } else {
            (text, !want.capped || self.top && from == 0, None)
        }
    }
}

/// What ends the scrolling early.
#[derive(Default)]
struct Stop {
    /// The caller went away.
    cancelled: AtomicBool,
    /// Only an idle program may be scrolled.
    idle: bool,
    /// What it had reported when this began.
    reported: Reported,
    /// Why it was no longer idle.
    why: Mutex<Option<String>>,
}

/// Tells reports apart, however short one stood: the turn, and since when the state is what it is.
type Reported = (u64, Option<u64>);

fn reported(st: &crate::runtime::State, id: u32) -> Reported {
    st.reg.terminals.get(&id).map(|t| (t.turn, t.status_ms)).unwrap_or_default()
}

impl Stop {
    /// Whether it lost what it may be scrolled for, and why.
    fn busy(&self, st: &crate::runtime::State, id: u32) -> bool {
        let Some(t) = st.reg.terminals.get(&id).filter(|_| self.idle) else { return false };
        let changed = || (reported(st, id) != self.reported).then(|| "changed".into());
        let Some(why) = not_idle(t).or_else(changed) else { return false };
        self.why.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert(why);
        true
    }

    /// A person pressed a key, the caller cancelled, or the program got to work: stop
    /// scrolling (any held key goes in after we put the view back).
    fn now(&self, st: &crate::runtime::State, id: u32) -> bool {
        self.busy(st, id)
            || self.cancelled.load(Ordering::Relaxed)
            || st.gates.get(&id).is_some_and(|gate| gate.has_held())
    }
}

/// Why a program that must be idle isn't.
fn not_idle(t: &Terminal) -> Option<String> {
    match crate::status::state(t) {
        Some("idle" | "done") => None,
        state => Some(state.unwrap_or("no_status").into()),
    }
}

/// Guarantees `st.stitching`, `gate.busy`, held viewer bytes, and viewer repaint
/// are cleaned up even if the local stitch task panics.
struct StitchGuard {
    core: Arc<Core>,
    id: u32,
    disarmed: bool,
}

impl StitchGuard {
    fn finish(mut self) -> (Vec<u8>, u64) {
        self.disarmed = true;
        self.cleanup()
    }

    fn cleanup(&self) -> (Vec<u8>, u64) {
        let mut st = self.core.lock();
        st.stitching.remove(&self.id);
        let held = st.gates.entry(self.id).or_default().set_busy(false);
        if let Some(link) = st.link(self.id) {
            link.input(self.id, &held);
        }
        if st.screens.contains_key(&self.id) {
            self.core.repaint(&mut st, self.id, b"");
        }
        let seq = st.output_seq.get(&self.id).copied().unwrap_or(0);
        (held, seq)
    }
}

impl Drop for StitchGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            let _ = self.cleanup();
        }
    }
}

struct CancelOnDrop(Arc<Stop>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancelled.store(true, Ordering::Relaxed);
    }
}

fn cache_capture(st: &mut crate::runtime::State, id: u32, seq: u64, capture: Capture) {
    if st.output_seq.get(&id).copied().unwrap_or(0) == seq {
        st.stitched.insert(id, (seq, capture));
    }
}

impl Core {
    /// Reads a full-screen app's history by scrolling it with the mouse wheel,
    /// then scrolls it back. Only for an app on the alternate screen that takes
    /// the wheel and isn't working, blocked or in error. `Err`: read the plain
    /// screen instead, marked incomplete (any doubt ends up here), and why if
    /// it isn't idle but had to be.
    pub async fn stitch(self: &Arc<Self>, id: u32, want: Want) -> Result<Answer, Option<String>> {
        // Nothing printed since a read that covers this one: answer from memory.
        let ready = |st: &crate::runtime::State| -> Result<Option<Answer>, Option<String>> {
            let t = st.reg.terminals.get(&id).filter(|t| t.is_live()).ok_or(None)?;
            if let Some(why) = not_idle(t).filter(|_| want.idle) {
                return Err(Some(why));
            }
            let screen = st.screens.get(&id).ok_or(None)?;
            let busy = crate::status::state(t).is_some_and(|w| matches!(w, "working" | "blocked" | "error"));
            if !screen.alt_screen() || busy || screen.wheel(true).is_empty() {
                return Err(None);
            }
            Ok(st
                .stitched
                .get(&id)
                .filter(|(seq, capture)| {
                    st.output_seq.get(&id) == Some(seq) && capture.grid == screen.size() && capture.covers(want)
                })
                .map(|(_, capture)| capture.answer(want)))
        };
        if let Some(answer) = ready(&self.lock())? {
            return Ok(answer);
        }
        // The input queue: no send, keys or note in between. A person's keys wait.
        let queue = self.lock().queues.entry(id).or_default().clone();
        let turn = queue.lock_owned().await;
        let (guard, reported) = {
            // Whatever went in while we queued (a send) may have changed that.
            let mut st = self.lock();
            if let Some(answer) = ready(&st)? {
                return Ok(answer);
            }
            st.gates.entry(id).or_default().set_busy(true);
            st.stitching.insert(id);
            (StitchGuard { core: Arc::clone(self), id, disarmed: false }, reported(&st, id))
        };
        // Once scrolling starts, run it under local ownership so cancelling the caller
        // still restores the viewport before releasing queued typing and repainting.
        let stop = Arc::new(Stop { idle: want.idle, reported, ..Default::default() });
        let cancel_guard = CancelOnDrop(Arc::clone(&stop));
        let stopped = Arc::clone(&stop);
        let core = Arc::clone(self);
        let handle = tokio::spawn(async move {
            let _turn = turn;
            let result = core.scroll_and_read(id, want, &stop).await;
            let (held, seq) = guard.finish();
            let capture = result?;
            let answer = capture.answer(want);
            if held.is_empty() {
                cache_capture(&mut core.lock(), id, seq, capture);
            }
            Some(answer)
        });
        let answer = handle.await.ok().flatten();
        drop(cancel_guard);
        answer.ok_or_else(|| stopped.why.lock().unwrap_or_else(|p| p.into_inner()).take())
    }

    async fn scroll_and_read(&self, id: u32, want: Want, stop: &Stop) -> Option<Capture> {
        let deadline = Instant::now() + limit();
        let mut pace = STEP;
        let initial = self.settled(id, deadline, stop).await?;
        let grid = self.lock().screens.get(&id)?.size();
        // Already scrolled up by someone? Then we can't know where "back" is.
        // One notch: a view that close to the bottom still moves all of it,
        // so one notch up puts it back exactly. Judge the last frame of the
        // step: a notch may redraw via in-between frames ("loading...").
        if !self.wheel_unless(id, false, 1, stop) {
            return None;
        }
        let started = Instant::now();
        let mut stoppable = Some(stop);
        let mut probe_deadline = deadline;
        let probe = loop {
            match self.next_page(id, started, &mut pace, probe_deadline, stoppable).await {
                Some((page, true)) => break page,
                Some(_) => {}
                None if stoppable.is_some() => {
                    // A key or timeout can beat the redraw. Finish this same step so we
                    // can undo a moving probe without waiting a full quiet second.
                    stoppable = None;
                    probe_deadline = Instant::now() + MAX_PACE * 2;
                }
                None => return None,
            }
        };
        if !similar(&probe, &initial) {
            // What it reports changed: it may have drawn something new, and not moved.
            let same = reported(&self.lock(), id) == stop.reported;
            if same || alignment(&identities(&probe), &identities(&initial)).is_some() {
                self.undo_probe(id, &initial, same).await;
            }
            return None;
        }
        stoppable?; // An interrupted probe only restores the view.
        let (mut history, mut previous) = (initial.clone(), initial.clone());
        let (mut ups, mut top, mut valid, mut still) = (0, false, true, false);
        let (mut exact, mut stopped) = (usize::MAX, None);
        // Steps taken inside a blank stretch, where pages look alike: only the
        // app redrawing after each scroll shows it still moves.
        let mut blank: Option<usize> = None;
        'scroll: while start(&history, initial.len(), want).is_none() {
            let before = self.lock().output_seq.get(&id).copied();
            if !self.wheel_unless(id, true, NOTCHES, stop) {
                valid = false;
                break;
            }
            ups += NOTCHES;
            let started = Instant::now();
            loop {
                let Some((next, step_over)) = self.next_page(id, started, &mut pace, deadline, Some(stop)).await else {
                    valid = false;
                    break 'scroll;
                };
                // On a copy: a half-drawn frame ("loading...") must not leave a gap.
                let mut merged = history.clone();
                let merge = merge_up(&mut merged, &previous, &next);
                // Already in a blank stretch, or starting in one: a thumb below
                // the top of its scrollbar says there is more above.
                let in_blank = || blank.is_some() || (scrolled_down(&next) && mostly_blank(&identities(&next)));
                match merge {
                    Merge::Advanced(_) => {
                        history = merged;
                        (previous, still, blank) = (next, false, None);
                        continue 'scroll;
                    }
                    Merge::Gap(below) if step_over => {
                        history = merged;
                        exact = exact.min(below.unwrap_or(usize::MAX));
                        blank = below.is_none().then_some(0);
                        (previous, still) = (next, false);
                        continue 'scroll;
                    }
                    // Text coming back would be a gap: anything else here is only a
                    // timer or status redrawing beside the blank stretch.
                    Merge::Unchanged | Merge::Unaligned if step_over && in_blank() => {
                        let steps = blank.unwrap_or(0) + 1;
                        let redrew = self.lock().output_seq.get(&id).copied() != before;
                        if !redrew || steps > initial.len() {
                            stopped = Some("gap");
                            break 'scroll;
                        }
                        blank = Some(steps);
                        continue 'scroll;
                    }
                    // A slow redraw looks like the top: believe it after two quiet
                    // steps and then a quiet second (wheel events may still be queued).
                    Merge::Unchanged if step_over && still => {
                        let Some(last) = self.quiet_page(id, deadline).await else {
                            valid = false;
                            break 'scroll;
                        };
                        match merge_up(&mut history, &previous, &last) {
                            Merge::Unchanged if !scrolled_down(&last) => {
                                top = true;
                                break 'scroll;
                            }
                            Merge::Unchanged | Merge::Unaligned => {
                                stopped = Some("unaligned");
                                break 'scroll;
                            }
                            Merge::Gap(below) => {
                                exact = exact.min(below.unwrap_or(usize::MAX));
                                blank = below.is_none().then_some(0);
                            }
                            Merge::Advanced(_) => {}
                        }
                        (previous, still) = (last, false);
                        continue 'scroll;
                    }
                    Merge::Unchanged if step_over => {
                        still = true;
                        continue 'scroll;
                    }
                    Merge::Unaligned if step_over => {
                        stopped = Some("unaligned");
                        break 'scroll;
                    }
                    _ => {} // half a redraw so far: wait for the rest
                }
            }
        }
        self.wheel(id, false, ups);
        let restored = self.put_back(id, &initial, &mut pace, ups).await;
        let valid = valid && restored && !stop.busy(&self.lock(), id);
        valid.then_some(Capture { grid, rows: history, screen: initial.len(), top, exact, stopped })
    }

    /// The probe moved a view someone scrolled up: one notch back, then let it draw. Unless we
    /// are `sure`, new text only looked like that: then this doesn't bring `initial` back, and is undone.
    async fn undo_probe(&self, id: u32, initial: &[Row], sure: bool) {
        self.wheel(id, true, 1);
        let page = self.quiet_page(id, Instant::now() + MAX_PACE * 2).await.or_else(|| self.rows(id));
        if !sure && !page.is_some_and(|page| similar(&page, initial)) {
            self.wheel(id, false, 1);
        }
    }

    fn wheel(&self, id: u32, up: bool, notches: usize) {
        self.turn_wheel(&self.lock(), id, up, notches);
    }

    /// False, and nothing sent, if the reading must stop.
    fn wheel_unless(&self, id: u32, up: bool, notches: usize, stop: &Stop) -> bool {
        let st = self.lock();
        let go = !stop.now(&st, id);
        if go {
            self.turn_wheel(&st, id, up, notches);
        }
        go
    }

    fn turn_wheel(&self, st: &crate::runtime::State, id: u32, up: bool, notches: usize) {
        if let (Some(screen), Some(link)) = (st.screens.get(&id), st.link(id)) {
            link.input(id, &screen.wheel(up).repeat(notches));
        }
    }

    fn rows(&self, id: u32) -> Option<Vec<Row>> {
        self.lock().screens.get(&id).map(|s| s.rows())
    }

    /// The screen once output has gone quiet.
    async fn settled(&self, id: u32, deadline: Instant, stop: &Stop) -> Option<Vec<Row>> {
        loop {
            let quiet = {
                let st = self.lock();
                let sync = st.screens.get(&id).is_some_and(|s| s.dec_mode(2026));
                st.last_output.get(&id).is_none_or(|t| t.elapsed() >= SETTLE) && !sync
            };
            if quiet {
                return self.rows(id);
            }
            if Instant::now() >= deadline || stop.now(&self.lock(), id) {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// The screen after the next redraw (new output, then quiet), or as it is
    /// once the step (from `started`, `pace` long) is over with nothing printed.
    /// Says whether the step is over. The pace stretches to 3x the slowest
    /// redraw seen, so a slow app isn't mistaken for one that didn't move.
    async fn next_page(
        &self,
        id: u32,
        started: Instant,
        pace: &mut Duration,
        deadline: Instant,
        stoppable: Option<&Stop>,
    ) -> Option<(Vec<Row>, bool)> {
        let seen = self.lock().output_seq.get(&id).copied();
        let mut measured = false;
        loop {
            tokio::time::sleep(Duration::from_millis(5)).await;
            if Instant::now() >= deadline || stoppable.is_some_and(|c| c.now(&self.lock(), id)) {
                return None;
            }
            let (printed, quiet) = {
                let st = self.lock();
                let sync = st.screens.get(&id).is_some_and(|s| s.dec_mode(2026));
                let quiet = st.last_output.get(&id).is_none_or(|t| t.elapsed() >= SETTLE) && !sync;
                (st.output_seq.get(&id).copied() != seen, quiet)
            };
            if printed && !measured {
                measured = true;
                *pace = (*pace).max(started.elapsed() * 3).min(MAX_PACE);
            }
            let over = started.elapsed() >= *pace;
            if (printed && quiet) || (!printed && over) {
                return Some((self.rows(id)?, over));
            }
        }
    }

    /// The screen once a whole `MAX_PACE` passed with nothing printed: every
    /// queued wheel step has been drawn.
    async fn quiet_page(&self, id: u32, deadline: Instant) -> Option<Vec<Row>> {
        loop {
            let mut quiet = MAX_PACE;
            if let (rows, true) = self.next_page(id, Instant::now(), &mut quiet, deadline, None).await? {
                return Some(rows);
            }
        }
    }

    /// Scrolls down until the screen matches where it started. A slow app gets
    /// as long as its `steps` queued wheel steps take at its pace.
    async fn put_back(&self, id: u32, initial: &[Row], pace: &mut Duration, steps: usize) -> bool {
        let deadline = Instant::now() + RESTORE_MAX.max(*pace * steps as u32 + MAX_PACE);
        loop {
            let Some((rows, over)) = self.next_page(id, Instant::now(), pace, deadline, None).await else {
                return false;
            };
            if similar(&rows, initial) {
                // A slow app may still have wheel events queued: believe it once
                // a whole second passed with nothing printed.
                match self.quiet_page(id, deadline).await {
                    Some(rows) if similar(&rows, initial) => return true,
                    Some(_) => continue,
                    None => return false,
                }
            }
            if over {
                self.wheel(id, false, (initial.len() / 2).max(1));
            }
        }
    }
}

/// Rows as text, those the terminal wrapped joined unless `rows`: trailing
/// space trimmed, trailing blank lines dropped.
pub fn text(all: &[Row], rows: bool) -> String {
    let mut lines: Vec<String> = Vec::new();
    for row in all {
        let cells = &row.text[..row.len];
        match lines.last_mut() {
            Some(line) if row.wrapped && !rows => line.push_str(cells),
            _ => lines.push(cells.into()),
        }
    }
    lines.iter_mut().for_each(|line| line.truncate(line.trim_end().len()));
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    //! Full-screen history reconstruction regression tests.
    use super::*;

    const W: usize = 20;

    fn page(lines: &[&str]) -> Vec<Row> {
        lines.iter().map(|l| format!("{l:<W$}").into()).collect()
    }

    fn ids(rows: &[Row]) -> Vec<String> {
        identities(rows)
    }

    #[test]
    fn similar_screens_tolerate_a_small_changing_region() {
        let initial = page(&["line 1", "line 2", "worked for 2s", "prompt"]);
        assert!(similar(&initial, &page(&["line 1", "line 2", "worked for 3s", "prompt"])));
        assert!(!similar(&initial, &page(&["older", "line 1", "line 2", "prompt"])));
    }

    #[test]
    fn a_scroll_up_adds_only_the_new_rows() {
        let previous = page(&["line 3", "line 4", "line 5", "status"]);
        let next = page(&["line 1", "line 2", "line 3", "line 4"]);
        let mut history = previous.clone();
        assert_eq!(merge_up(&mut history, &previous, &next), Merge::Advanced(2));
        assert_eq!(ids(&history), ["line 1", "line 2", "line 3", "line 4", "line 5", "status"]);
    }

    #[test]
    fn a_sticky_header_is_not_repeated() {
        let previous = page(&["sticky", "line 4", "line 5", "line 6", "line 7"]);
        let next = page(&["sticky", "line 2", "line 3", "line 4", "line 5"]);
        let mut history = previous.clone();
        assert_eq!(merge_up(&mut history, &previous, &next), Merge::Advanced(2));
        assert_eq!(ids(&history), ["sticky", "line 2", "line 3", "line 4", "line 5", "line 6", "line 7"]);
    }

    #[test]
    fn text_a_pinned_header_hid_comes_back_on_the_next_page() {
        let pages = [
            page(&["line 4", "line 5", "line 6", "line 7", "line 8"]),
            page(&["pinned", "line 3", "line 4", "line 5", "line 6"]),
            page(&["pinned", "line 1", "line 2", "line 3", "line 4"]),
            page(&["title", "line 0", "line 1", "line 2", "line 3"]),
        ];
        let mut history = pages[0].clone();
        for pair in pages.windows(2) {
            assert!(matches!(merge_up(&mut history, &pair[0], &pair[1]), Merge::Advanced(_)));
        }
        let want = ["title", "line 0", "line 1", "line 2", "line 3", "line 4", "line 5", "line 6", "line 7", "line 8"];
        assert_eq!(ids(&history), want);
    }

    #[test]
    fn repeated_continuation_rows_survive_scrolling() {
        let rows: Vec<Row> = (1..=18)
            .flat_map(|n| [format!("line {n:03} begins"), "same continuation".into(), "same ending".into()])
            .map(|l| format!("{l:<W$}").into())
            .collect();
        for shift in [3, 15] {
            for offset in 0..3 {
                let previous = rows[offset + shift..offset + shift + 36].to_vec();
                let next = rows[offset..offset + 36].to_vec();
                let mut history = previous.clone();
                assert_eq!(
                    merge_up(&mut history, &previous, &next),
                    Merge::Advanced(shift),
                    "shift {shift} offset {offset}"
                );
                assert_eq!(&history[..shift], &next[..shift]);
                assert_eq!(&history[shift..], &previous[..]);
            }
        }
    }

    /// Ten transcript rows with an optional scrollbar in the last column (thumb
    /// on rows 3..6), then a prompt and a status row.
    fn transcript(first: usize, scrollbar: bool) -> Vec<Row> {
        let mut rows: Vec<Row> = (0..10)
            .map(|i| {
                let edge = match (scrollbar, (3..6).contains(&i)) {
                    (false, _) => ' ',
                    (true, true) => '┃',
                    (true, false) => TRACK,
                };
                format!("{:<19}{edge}", format!("line {}", first + i)).into()
            })
            .collect();
        rows.extend(page(&["prompt", "status"]));
        rows
    }

    fn set_edge(row: &mut Row, at: usize, c: char) {
        row.text = row.text.chars().enumerate().map(|(i, x)| if i == at { c } else { x }).collect();
    }

    #[test]
    fn an_appearing_scrollbar_is_ignored_and_rows_are_kept_as_they_were() {
        let initial = transcript(10, false);
        let scrolled = transcript(7, true);
        let mut history = initial.clone();
        assert_eq!(merge_up(&mut history, &initial, &scrolled), Merge::Advanced(3));
        assert_eq!(&history[..3], &scrolled[..3]);
        assert_eq!(&history[3..], &initial[..]);
        assert!(similar(&initial, &transcript(10, true)));
        assert!(!similar(&initial, &scrolled));

        // The thumb moves on the next page: still aligned.
        let mut older = transcript(4, true);
        for row in &mut older[..10] {
            let swapped = if row.text.ends_with(TRACK) { '█' } else { TRACK };
            set_edge(row, 19, swapped);
        }
        assert_eq!(merge_up(&mut history, &scrolled, &older), Merge::Advanced(3));
        assert_eq!(&history[..3], &older[..3]);
    }

    #[test]
    fn a_scrollbar_broken_by_an_overlay_row_is_still_ignored() {
        let mut initial = transcript(10, true);
        set_edge(&mut initial[6], 19, ' ');
        assert_eq!(ids(&initial)[8], "line 18");
    }

    /// Blank rows with a scrollbar whose 3-row thumb starts at `thumb`, then a status row.
    fn blank_with_thumb(thumb: usize) -> Vec<Row> {
        let mut rows: Vec<Row> = (0..8)
            .map(|i| format!("{:<19}{}", "", if (thumb..thumb + 3).contains(&i) { '┃' } else { TRACK }).into())
            .collect();
        rows.extend(page(&["status"]));
        rows
    }

    #[test]
    fn a_boxed_header_is_not_scrollbar_track_but_track_above_the_thumb_is() {
        let boxed: Vec<Row> = [("┌──", '┐'), ("│ Header", '│'), ("└──", '┘')]
            .into_iter()
            .map(|(text, edge)| format!("{text:<19}{edge}").into())
            .chain(blank_with_thumb(0))
            .collect();
        assert!(!scrolled_down(&boxed));
        assert!(scrolled_down(&blank_with_thumb(4)));
    }

    #[test]
    fn inside_a_picture_only_the_thumb_tells_two_views_apart() {
        assert!(similar(&blank_with_thumb(4), &blank_with_thumb(4)));
        assert!(!similar(&blank_with_thumb(4), &blank_with_thumb(2)));
    }

    #[test]
    fn a_retained_anchor_still_matches_after_the_thumb_moves() {
        let initial = transcript(10, true);
        let mut scrolled = transcript(7, true);
        let mut older = transcript(4, true);
        for row in &mut scrolled[..3] {
            *row = format!("{:<19}{TRACK}", "repeated").into();
        }
        for row in &mut older[3..6] {
            *row = format!("{:<19}┃", "repeated").into();
        }
        let mut history = initial.clone();
        assert_eq!(merge_up(&mut history, &initial, &scrolled), Merge::Advanced(3));
        assert_eq!(merge_up(&mut history, &scrolled, &older), Merge::Advanced(3));
        assert_eq!(&history[..6], &older[..6]);
        assert_eq!(&history[6..], &initial[..]);
    }

    #[test]
    fn scrollbar_handling_never_hides_real_text_or_aligns_unrelated_pages() {
        let initial = transcript(10, false);
        let mut changed = transcript(10, true);
        for row in &mut changed[..10] {
            set_edge(row, 18, 'x');
        }
        assert!(!similar(&initial, &changed));
        let mut history = initial.clone();
        assert_eq!(merge_up(&mut history, &initial, &changed), Merge::Unaligned);
        assert_eq!(history, initial);

        let mut real_edge = initial.clone();
        for row in &mut real_edge[..10] {
            set_edge(row, 19, 'x');
        }
        assert!(!similar(&real_edge, &transcript(10, true)));

        // A box border is not a scrollbar: no thumb.
        let boxed = ["one   │", "two   │", "three │", "four  │"].map(|row| Row::from(row.to_string()));
        assert_eq!(ids(&boxed), ["one   │", "two   │", "three │", "four  │"]);
    }

    #[test]
    fn unchanged_and_unaligned_pages_leave_history_alone() {
        let previous = page(&["line 1", "line 2", "line 3"]);
        let mut history = previous.clone();
        assert_eq!(merge_up(&mut history, &previous, &previous), Merge::Unchanged);
        assert_eq!(merge_up(&mut history, &previous, &page(&["other a", "other b", "other c"])), Merge::Unaligned);
        assert_eq!(history, previous);
    }

    #[test]
    fn at_the_top_a_changing_status_row_still_counts_as_unchanged() {
        let previous = page(&["line 1", "line 2", "line 3", "line 4", "wheels=3"]);
        let next = page(&["line 1", "line 2", "line 3", "line 4", "wheels=6"]);
        let mut history = previous.clone();
        assert_eq!(merge_up(&mut history, &previous, &next), Merge::Unchanged);
        assert_eq!(history, previous);
    }

    #[test]
    fn competing_unique_anchors_do_not_prove_a_distance() {
        let previous = page(&["U1", "U2", "U3", "c", "d"]);
        let mut history = previous.clone();
        assert_eq!(merge_up(&mut history, &previous, &page(&["a", "b", "U2", "U3", "U1"])), Merge::Unaligned);
        assert_eq!(history, previous);
    }

    #[test]
    fn a_picture_taller_than_the_screen_is_scrolled_past() {
        // An inline image shows as blank rows. Ten of them, on an 8-row transcript.
        let mut all: Vec<String> = (1..=6).map(|n| format!("line {n}")).collect();
        all.extend((0..10).map(|_| String::new()));
        all.extend((7..=12).map(|n| format!("line {n}")));
        let view = |top: usize| {
            let mut rows: Vec<Row> = all[top..top + 8].iter().map(|l| format!("{l:<W$}").into()).collect();
            rows.extend(page(&["prompt", "status"]));
            rows
        };
        let bottom = all.len() - 8;
        // Apps scroll a few rows per step, or more when the wheel speeds up.
        for step in 1..8 {
            let mut history = view(bottom);
            let mut previous = history.clone();
            for top in (0..bottom).rev().step_by(step).chain([0]) {
                let next = view(top);
                let merge = merge_up(&mut history, &previous, &next);
                assert!(
                    matches!(merge, Merge::Advanced(_) | Merge::Gap(_) | Merge::Unchanged),
                    "step {step}, at row {top}: {merge:?}"
                );
                previous = next;
            }
            let text: Vec<String> = ids(&history).into_iter().filter(|l| l.starts_with("line")).collect();
            assert_eq!(text, (1..=12).map(|n| format!("line {n}")).collect::<Vec<_>>(), "step {step}");
        }
    }

    #[test]
    fn a_pinned_header_giving_way_to_text_above_a_picture_keeps_that_text() {
        let previous = page(&["pinned", "", "", "", "", "status"]);
        let next = page(&["line 1", "line 2", "", "", "", "status"]);
        let mut history = previous.clone();
        history.extend(page(&["line 9"]));
        assert!(matches!(merge_up(&mut history, &previous, &next), Merge::Gap(Some(_))));
        let text: Vec<String> = ids(&history).into_iter().filter(|l| !l.is_empty()).collect();
        assert_eq!(text, ["line 1", "line 2", "status", "line 9"]);
    }

    /// `page`, where the rows with a `>` go on with the one above.
    fn wrapping(lines: &[&str]) -> Vec<Row> {
        let row = |l: &&str| {
            let cells = l.trim_start_matches('>');
            Row { text: format!("{cells:<W$}"), len: cells.len(), wrapped: l.starts_with('>') }
        };
        lines.iter().map(row).collect()
    }

    #[test]
    fn a_row_that_starts_a_picture_goes_on_with_the_row_the_next_one_shows_above_it() {
        // Drawn from its first row on, a picture can't say that it begins inside a line.
        let previous = wrapping(&["end of long", "line 4", "status"]);
        let next = wrapping(&["line 3", "a real space ", ">end of long", "line 4"]);
        let previous = [previous, page(&["more"])].concat();
        let mut history = previous.clone();
        assert_eq!(merge_up(&mut history, &previous, &next), Merge::Advanced(2));
        assert_eq!(text(&history, false), "line 3\na real space end of long\nline 4\nstatus\nmore");
        assert_eq!(text(&history, true), "line 3\na real space\nend of long\nline 4\nstatus\nmore");
    }

    #[test]
    fn no_line_goes_on_across_a_gap() {
        let previous = wrapping(&["", ">", ">", ">", "", "status"]);
        let next = wrapping(&["line 1", "line 2", "", "", "", "status"]);
        let mut history = [previous.clone(), page(&["line 9"])].concat();
        history[2] = wrapping(&[">below"]).remove(0);
        assert!(matches!(merge_up(&mut history, &previous, &next), Merge::Gap(Some(_))));
        let rows: Vec<bool> = history.iter().map(|row| row.wrapped).collect();
        assert_eq!(text(&history, false).lines().nth(1), Some("line 2"));
        assert!(!rows[..4].contains(&true), "{history:?}");
    }

    #[test]
    fn a_line_counts_only_when_all_of_it_is_known() {
        let rows = wrapping(&["maybe a rest", "line 1", ">more", "line 2", "screen"]);
        let from = |lines, rows_only| start(&rows, 1, Want { lines, rows: rows_only, idle: false, capped: false });
        assert_eq!([from(1, false), from(2, false), from(3, false)], [Some(3), Some(1), None]);
        assert_eq!([from(1, true), from(4, true), from(5, true)], [Some(3), Some(0), None]);
    }

    #[test]
    fn a_read_over_the_limit_is_complete_only_when_nothing_is_above_it() {
        let rows = page(&["line 1", "line 2", "line 3", "screen"]);
        let read = |lines, capped, top| {
            let rows = rows.clone();
            let capture = Capture { grid: (1, 1), rows, screen: 1, top, exact: usize::MAX, stopped: None };
            [false, true].map(|rows| capture.answer(Want { lines, rows, idle: false, capped }).1)
        };
        assert_eq!(read(2, false, true), [true; 2]);
        assert_eq!(read(2, true, true), [false; 2], "line 1 is left out");
        assert_eq!(read(3, true, true), [true; 2], "that is all there is");
        assert_eq!(read(2, true, false), [false; 2]);
    }

    #[test]
    fn a_pinned_row_vanishing_at_the_top_is_the_top_not_a_picture() {
        let previous = page(&["pinned prompt", "title", "line 1", "line 2", "line 3", "status"]);
        let next = page(&["", "title", "line 1", "line 2", "line 3", "status"]);
        let mut history = previous.clone();
        assert_eq!(merge_up(&mut history, &previous, &next), Merge::Unchanged);
    }

    #[test]
    fn repeated_rows_alone_do_not_prove_a_distance() {
        let previous = page(&["a", "b", "a", "b", "a", "b"]);
        let mut history = previous.clone();
        assert_eq!(merge_up(&mut history, &previous, &page(&["b", "a", "b", "a", "b", "a"])), Merge::Unaligned);
        assert_eq!(history, previous);
    }

    #[test]
    fn stitch_guard_clears_stitching_and_busy_gate_on_drop() {
        let dir = crate::test_tmp().join(format!("apc-stitch-guard-{}", crate::platform::random_hex()));
        let paths = crate::paths::Paths {
            socket: dir.join("core.sock"),
            holder_socket: dir.join("holder.sock"),
            state: dir.join("state"),
            config: dir.join("config.toml"),
        };
        paths.create_dirs().unwrap();
        let core = Core::start(paths, crate::api::CoreInfo { id: "0".repeat(32), name: "test".into() }).unwrap();
        {
            let mut st = core.lock();
            st.gates.entry(1).or_default().set_busy(true);
            st.stitching.insert(1);
            assert!(st.gates.get_mut(&1).unwrap().viewer(b"held", true).is_empty());
        }
        {
            let _guard = StitchGuard { core: Arc::clone(&core), id: 1, disarmed: false };
        }
        let mut st = core.lock();
        assert!(!st.stitching.contains(&1), "cancelled stitch must clear st.stitching");
        assert_eq!(st.gates.entry(1).or_default().viewer(b"ok", true), b"ok");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_capture_skips_stale_sequence() {
        let dir = crate::test_tmp().join(format!("apc-stitch-cache-{}", crate::platform::random_hex()));
        let paths = crate::paths::Paths {
            socket: dir.join("core.sock"),
            holder_socket: dir.join("holder.sock"),
            state: dir.join("state"),
            config: dir.join("config.toml"),
        };
        paths.create_dirs().unwrap();
        let core = Core::start(paths, crate::api::CoreInfo { id: "0".repeat(32), name: "test".into() }).unwrap();
        let mut st = core.lock();
        st.output_seq.insert(1, 5);
        // Output advanced to 5 after capture took seq 4: must not cache stale text.
        cache_capture(
            &mut st,
            1,
            4,
            Capture { grid: (1, 1), rows: page(&["old"]), screen: 1, top: true, exact: 1, stopped: None },
        );
        assert!(!st.stitched.contains_key(&1));
        // Matching seq 5 caches cleanly.
        cache_capture(
            &mut st,
            1,
            5,
            Capture { grid: (1, 1), rows: page(&["cur"]), screen: 1, top: true, exact: 1, stopped: None },
        );
        assert_eq!(st.stitched.get(&1).map(|(seq, _)| *seq), Some(5));
        drop(st);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
