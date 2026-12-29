//! Program output → the core's screen and the bytes viewers get.
//! Every byte reaches the screen. Viewers get every byte too, except queries
//! the screen answered itself: a viewer seeing them would answer a second time.
//! Images (APC: kitty graphics) are the other way round while a viewer shows
//! them: the screen takes them (they move the cursor) but the viewer answers.
//! The screen's own answer is kept, and given when no viewer can answer or none
//! does: the program gets one, whatever happens to the viewers. Programs read
//! replies in order (DA1 or DSR's `0n` after kitty's query is how they learn
//! images don't work), so the screen's DA1 and `0n` after an image wait for it.
//! An image given as a file or shared memory is on the program's machine, which
//! may not be the viewer's: it is left out, and the screen says it can't take it.

use ghostty_vt::Terminal as Screen;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

mod graphics;
pub(crate) use graphics::Answers;

/// How long DA1 and `0n` wait behind an image for a viewer's answer.
pub fn image_answer_wait() -> Duration {
    crate::input::env_ms("APC_IMAGE_ANSWER_MS", 100)
}

const ESC: u8 = 0x1b;
const BEL: u8 = 0x07;
/// Queries are short; anything longer is passed through unexamined.
const MAX_CSI: usize = 64;
const MAX_STRING: usize = 512;

#[derive(Default)]
pub struct Relay {
    /// An escape sequence still arriving, kept back until it can be judged.
    held: Vec<u8>,
    /// How much of `held` the screen has already: what a restart cut off.
    known: usize,
    /// Inside an APC: how many reply bytes were waiting when it began.
    apc: Option<usize>,
    /// Inside an APC no viewer gets.
    left_out: bool,
    /// A viewer shows images, sees what is fed now, and so answers for them.
    pub(crate) viewer_answers: bool,
    /// An upload in several commands has begun and not ended.
    pub(crate) uploading: bool,
    /// Rows of history before the command that may end it.
    history: u32,
    /// How to paint the viewers that missed the start of that upload.
    pub(crate) missed: Missed,
    /// Where it ended in the bytes fed now, if some did.
    pub(crate) uploaded: Option<Ground>,
    /// Win32 input mode (DEC 9001) at this point in the output stream.
    pub win32_input: bool,
    /// Mode 2048 was enabled with no viewer to report the grid.
    pub(crate) geometry_owed: bool,
    /// What the program is still to get, in this order. It begins with an answer.
    owed: VecDeque<Owed>,
    /// Images a viewer answers since the screen's replies were taken: how many
    /// reply bytes came before, and the screen's own answer.
    began: Vec<(usize, Arc<graphics::Query>, Vec<u8>)>,
    /// Counts waits, so a deadline only ends the wait it was set for.
    wait: u64,
    wait_started: bool,
    /// The last image that wait is for; later ones get a wait of their own.
    wait_for: u64,
    graphics: graphics::Parser,
    query: u64,
    asked: Vec<Asked>,
}

enum Owed {
    /// Of a viewer, or else `ours`.
    Answer { query: Arc<graphics::Query>, ours: Vec<u8>, given: bool },
    /// The screen's DA1 or `0n` behind it.
    Reply(Vec<u8>),
}

/// An image command that viewers may answer.
pub(crate) struct Asked {
    /// Where it ends in the bytes viewers get.
    pub at: usize,
    key: graphics::Key,
    query: Arc<graphics::Query>,
    optional: bool,
}

#[derive(Default)]
pub(crate) struct Missed {
    pub forms: [bool; crate::viewers::FORMS],
    /// One of them answers for images once it has the paint.
    pub answers: bool,
}

/// Where a sequence too long to replay or an upload ended, for viewers that missed it.
pub(crate) struct Ground {
    /// Where the bytes for viewers go on.
    pub at: usize,
    pub screens: crate::viewers::Screens,
    pub uploading: bool,
}

enum Seq {
    Pending,
    Done { maybe_query: bool },
}

impl Relay {
    /// Before a viewer attaches, leave mode 2048 reports to the viewer.
    pub fn take_responses(screen: &mut Screen) -> Vec<u8> {
        without_resize_reports(&screen.take_responses())
    }

    /// Only DA1 and `0n` after an image wait until a viewer answers or the wait ends.
    /// `attached`: a viewer could tell the program its grid. Returns the wait that
    /// began, which the caller ends with `expire` after `image_answer_wait()`.
    pub fn take_replies(
        &mut self,
        screen: &mut Screen,
        attached: bool,
        report_geometry: bool,
    ) -> (Vec<u8>, Option<u64>) {
        let replies = screen.take_responses();
        if self.geometry_owed
            && (!screen.dec_mode(2048) || (report_geometry && without_resize_reports(&replies).len() != replies.len()))
        {
            self.geometry_owed = false;
        }
        let filter = |bytes: &[u8]| if report_geometry { bytes.to_vec() } else { without_resize_reports(bytes) };
        self.geometry_owed |= !attached && filter(&replies).len() != replies.len() && screen.dec_mode(2048);
        // An APC cut by this read has all replies before it taken.
        self.apc = self.apc.map(|_| 0);
        let (mut now, mut from) = (Vec::new(), 0);
        for (at, query, ours) in std::mem::take(&mut self.began) {
            self.queue(&filter(&replies[from..at]), &mut now);
            from = at;
            let first = self.owed.is_empty();
            self.owed.push_back(Owed::Answer { query, ours, given: false });
            if first {
                self.begin_wait();
            }
        }
        self.queue(&filter(&replies[from..]), &mut now);
        (now, self.take_wait())
    }

    fn begin_wait(&mut self) {
        self.wait += 1;
        self.wait_started = true;
        self.wait_for = self.query;
    }

    /// A wait that began since the last call.
    pub(crate) fn take_wait(&mut self) -> Option<u64> {
        std::mem::take(&mut self.wait_started).then_some(self.wait)
    }

    /// Replies that must not overtake an answer wait behind it; the rest goes `now`.
    fn queue(&mut self, replies: &[u8], now: &mut Vec<u8>) {
        let mut i = 0;
        while i < replies.len() {
            if let Some(n) = waiting_reply_len(&replies[i..]).filter(|_| !self.owed.is_empty()) {
                self.owed.push_back(Owed::Reply(replies[i..i + n].to_vec()));
                i += n;
            } else {
                now.push(replies[i]);
                i += 1;
            }
        }
    }

    /// The image commands fed since the last call.
    pub(crate) fn take_asked(&mut self) -> Vec<Asked> {
        std::mem::take(&mut self.asked)
    }

    /// Only complete, correlated answers count. Returns the replies behind them.
    pub(crate) fn answered(&mut self, queries: &[(usize, u64)]) -> Vec<u8> {
        for owed in &mut self.owed {
            if let Owed::Answer { query, given, .. } = owed {
                *given |= queries.iter().any(|(_, number)| *number == query.number);
            }
        }
        self.release()
    }

    /// Gives the screen's answer to each image that no viewer is `expected` to answer any more.
    pub(crate) fn give_up(&mut self, expected: impl Fn(u64) -> bool) -> Vec<u8> {
        for owed in &mut self.owed {
            if let Owed::Answer { query, ours, given: false } = owed
                && !expected(query.number)
                && !query.replied.swap(true, Ordering::Relaxed)
            // or `answered` is about to be told
            {
                *owed = Owed::Reply(std::mem::take(ours));
            }
        }
        self.release()
    }

    fn release(&mut self) -> Vec<u8> {
        let mut now = Vec::new();
        while let Some(owed) = self.owed.pop_front_if(|owed| !matches!(owed, Owed::Answer { given: false, .. })) {
            if let Owed::Reply(reply) = owed {
                now.extend(reply);
            }
        }
        now
    }

    /// Ends `wait` if it is still going: no viewer answered in time. Images that
    /// came later get another wait.
    pub fn expire(&mut self, wait: u64) -> Vec<u8> {
        if self.wait != wait {
            return Vec::new();
        }
        let last = self.wait_for;
        let now = self.give_up(|number| number > last);
        if !self.owed.is_empty() {
            self.begin_wait();
        }
        now
    }

    pub(crate) fn end_wait(&mut self) -> Vec<u8> {
        self.give_up(|_| false)
    }

    /// Feeds program output; returns what viewers should get. Replies the
    /// screen produced are left in it for the caller to send to the program.
    pub fn feed(&mut self, screen: &mut Screen, input: &[u8]) -> Vec<u8> {
        self.feed_pty(screen, input, crate::platform::CONPTY)
    }

    /// `feed` for the rest of a read of which viewers already get `at` bytes.
    fn feed_after(&mut self, screen: &mut Screen, input: &[u8], at: usize) -> Vec<u8> {
        let (asked, uploaded) = (self.asked.len(), self.uploaded.is_some());
        let out = self.feed(screen, input);
        self.asked[asked..].iter_mut().for_each(|asked| asked.at += at);
        self.uploaded.iter_mut().filter(|_| !uploaded).for_each(|ground| ground.at += at);
        out
    }

    fn feed_pty(&mut self, screen: &mut Screen, input: &[u8], conpty: bool) -> Vec<u8> {
        let mut out = Vec::with_capacity(input.len());
        let mut run = 0;
        for (i, &b) in input.iter().enumerate() {
            let image = self.graphics.push(b);
            if self.held.is_empty() {
                if b == ESC || self.left_out && cancels(b) {
                    self.pass(screen, &mut out, &input[run..i]);
                    run = i;
                }
                if b == ESC {
                    self.held.push(b);
                } else if cancels(b) {
                    self.left_out = false;
                }
                continue;
            }
            self.held.push(b);
            if let Seq::Done { maybe_query } = self.judge() {
                let seq = std::mem::take(&mut self.held);
                let new = &seq[std::mem::take(&mut self.known)..];
                if maybe_query {
                    let before = screen.pending_responses();
                    screen.write(new);
                    if conpty && seq == b"\x1b[?9001$p" {
                        // Ghostty doesn't track this mode. Keep the reply in its original position.
                        let reply = if self.win32_input { b"\x1b[?9001;1$y" } else { b"\x1b[?9001;2$y" };
                        screen.replace_response(before, b"\x1b[?9001;0$y", reply);
                    }
                    if screen.pending_responses() == before {
                        out.extend_from_slice(&seq); // not answered here: the viewer may
                    }
                } else {
                    if let Some(on) = win32_input(&seq) {
                        self.win32_input = on;
                    }
                    let begins = seq.starts_with(b"\x1b_");
                    if begins {
                        self.apc = Some(screen.pending_responses());
                        if self.uploading {
                            self.history = screen.history_rows();
                        }
                        self.left_out = graphics::names_a_file(&seq);
                    } else if seq != b"\x1b\\" {
                        self.left_out = false; // any other sequence ends an APC too
                    }
                    // Its header cut short by CAN or by another sequence, which viewers do get.
                    let next = match seq[..] {
                        _ if !begins || seq.ends_with(b"\x1b\\") => 0,
                        [.., last] if cancels(last) => 1,
                        [_, _, _, .., ESC, _] | [_, _, ESC, _] => 2,
                        _ => 0,
                    };
                    screen.write(new);
                    if self.left_out && next > 0 {
                        self.left_out = false;
                        out.extend_from_slice(&seq[seq.len() - next..]);
                    } else if !self.left_out {
                        out.extend_from_slice(&seq);
                    }
                    if seq == b"\x1b\\" || begins && seq.ends_with(b"\x1b\\") {
                        self.image_ended(screen, image.as_deref(), out.len());
                    }
                }
                run = i + 1;
            }
        }
        if self.held.is_empty() {
            self.pass(screen, &mut out, &input[run..]);
        }
        out
    }

    /// An APC ended, `at` this place in the bytes for viewers. An answer of the
    /// screen means that a viewer which shows images answers too.
    fn image_ended(&mut self, screen: &mut Screen, command: Option<&[u8]>, at: usize) {
        let Some(keep) = self.apc.take() else { return };
        if std::mem::take(&mut self.left_out) {
            return;
        }
        let before = self.uploading;
        self.uploading = command.map_or(before, |command| graphics::uploading(command, before));
        self.ask(screen, command, keep, at);
        if before && !self.uploading && self.uploaded.is_none() && self.missed.forms.contains(&true) {
            // The image can scroll rows away that a viewer without it still has on its screen.
            // shortcut: a full history drops old rows for them, so they aren't counted then.
            let scrolled = screen.history_rows().saturating_sub(self.history) as usize;
            let screens = screens(screen, self.missed.forms, scrolled);
            self.uploaded = Some(Ground { at, screens, uploading: false });
            self.viewer_answers |= self.missed.answers;
        }
    }

    fn ask(&mut self, screen: &mut Screen, command: Option<&[u8]>, keep: usize, at: usize) {
        let ours = screen.responses_after(keep).to_vec();
        // The answer names the image; the last command of a long upload doesn't.
        // Without one, a viewer may still have an error to tell.
        let silent = command.filter(|command| ours.is_empty() && graphics::only_errors(command));
        let Some(key) = graphics::key(silent.unwrap_or(&ours)) else { return };
        let optional = silent.is_some() || command.is_some_and(graphics::is_feature_probe);
        self.query += 1;
        let query = graphics::Query::new(self.query, !self.viewer_answers);
        if self.viewer_answers {
            screen.drop_responses_after(keep);
            if !optional {
                self.began.push((keep, query.clone(), ours));
            }
        }
        self.asked.push(Asked { at, key, query, optional });
    }

    fn pass(&self, screen: &mut Screen, out: &mut Vec<u8>, bytes: &[u8]) {
        screen.write(bytes);
        if !self.left_out {
            out.extend_from_slice(bytes);
        }
    }

    /// The start of an unfinished sequence, for a viewer that will get its end only.
    pub(crate) fn continuation(&self, screen: &Screen) -> Vec<u8> {
        if self.left_out || self.known > 0 { Vec::new() } else { screen.continuation().unwrap_or_default() }
    }

    /// A viewer missed a sequence too large to replay. Consume just its tail,
    /// capturing a repaint at ground even if this read also starts another image.
    /// `shows_images`: such a viewer does, and answers from there on.
    pub(crate) fn feed_to_ground(
        &mut self,
        screen: &mut Screen,
        input: &[u8],
        forms: [bool; crate::viewers::FORMS],
        shows_images: bool,
    ) -> (Vec<u8>, Option<Ground>) {
        debug_assert_eq!(self.known, 0, "a sequence kept from before a restart is short enough to replay");
        let mut bytes = std::mem::take(&mut self.held);
        bytes.extend_from_slice(input);
        let Some(n) = screen.write_until_ground(&bytes) else {
            return (if self.left_out { Vec::new() } else { bytes }, None);
        };
        let mut out = if self.left_out { Vec::new() } else { bytes[..n].to_vec() };
        let at = out.len();
        let command = self.graphics.cut();
        self.image_ended(screen, command.as_deref(), at);
        let uploading = self.uploading;
        self.viewer_answers |= shows_images && !uploading;
        if uploading {
            let shows = |(form, missed): (usize, &mut bool)| *missed |= forms[form] && form >= crate::viewers::IMAGES;
            self.missed.forms.iter_mut().enumerate().for_each(shows);
            self.missed.answers |= shows_images;
        }
        let screens = screens(screen, forms, 0);
        out.extend(self.feed_after(screen, &bytes[n..], at));
        (out, Some(Ground { at, screens, uploading }))
    }

    /// Writes a half-received sequence to the screen (before a snapshot).
    pub fn flush(&mut self, screen: &mut Screen) {
        screen.write(&std::mem::take(&mut self.held)[std::mem::take(&mut self.known)..]);
    }

    /// Takes over a screen another relay fed: what viewers don't get of an
    /// unfinished image, they still don't get, and what it replayed is no viewer's to answer.
    pub(crate) fn resume(&mut self, screen: &Screen) {
        self.asked.clear();
        let unfinished = screen.continuation().unwrap_or_default();
        self.graphics = Default::default();
        unfinished.iter().for_each(|b| drop(self.graphics.push(*b)));
        if unfinished.first() != Some(&ESC) {
            return;
        }
        self.held = unfinished;
        if matches!(self.judge(), Seq::Pending) {
            self.known = self.held.len();
            return;
        }
        let unfinished = std::mem::take(&mut self.held);
        if unfinished.starts_with(b"\x1b_") {
            self.apc = Some(screen.pending_responses());
            self.left_out |= graphics::names_a_file(&unfinished);
        }
    }

    fn judge(&self) -> Seq {
        let h = &self.held;
        let last = *h.last().expect("held starts with ESC");
        match h.get(1) {
            None => Seq::Pending,
            Some(b'[') if h.len() > 2 && (0x40..=0x7e).contains(&last) => {
                Seq::Done { maybe_query: b"cnpqtu".contains(&last) }
            }
            Some(b'[') if h.len() > MAX_CSI => Seq::Done { maybe_query: false },
            Some(b'[') => Seq::Pending,
            Some(b']') | Some(b'P') => {
                let ended = last == BEL && h[1] == b']' || h.ends_with(b"\x1b\\") && h.len() > 3;
                if ended {
                    let body = &h[2..];
                    let query = match h[1] {
                        b']' => body.contains(&b'?'),
                        _ => body.starts_with(b"$q") || body.starts_with(b"+q"),
                    };
                    Seq::Done { maybe_query: query }
                } else if h.len() > MAX_STRING {
                    Seq::Done { maybe_query: false }
                } else {
                    Seq::Pending
                }
            }
            // An image: where its data is decides who gets it.
            Some(b'_') if h.get(2).is_none_or(|b| matches!(*b, b'G' | ESC)) => {
                let cut = h.len() > 3 && h[h.len() - 2] == ESC || cancels(last);
                if last != ESC && h.len() > 2 && (last == b';' || cut || h.len() > MAX_STRING) {
                    Seq::Done { maybe_query: false }
                } else {
                    Seq::Pending
                }
            }
            Some(_) => Seq::Done { maybe_query: false },
        }
    }
}

fn screens(screen: &Screen, forms: [bool; crate::viewers::FORMS], history: usize) -> crate::viewers::Screens {
    std::array::from_fn(|form| forms[form].then(|| crate::viewers::bare_screen(screen, form, history)).flatten())
}

/// CAN and SUB end any sequence.
fn cancels(byte: u8) -> bool {
    matches!(byte, 0x18 | 0x1a)
}

/// Replies that must not overtake a viewer's answer to an earlier image.
pub(crate) fn waiting_reply_len(bytes: &[u8]) -> Option<usize> {
    let image = || bytes.strip_prefix(b"\x1b_G")?.windows(2).position(|w| w == b"\x1b\\").map(|at| at + 5);
    end_marker_len(bytes).or_else(image)
}

/// The replies programs read up to after a query: DA1, or DSR's `0n`.
fn end_marker_len(bytes: &[u8]) -> Option<usize> {
    if bytes.starts_with(b"\x1b[0n") { Some(4) } else { da1_len(bytes) }
}

pub(crate) fn da1_len(bytes: &[u8]) -> Option<usize> {
    let rest = bytes.strip_prefix(b"\x1b[?")?;
    let n = rest.iter().take_while(|b| b.is_ascii_digit() || **b == b';').count();
    (rest.get(n) == Some(&b'c')).then_some(3 + n + 1)
}

/// `without_resize_reports` for replies in pieces: `held` keeps what may be the start of one.
pub(crate) fn without_split_resize_reports(held: &mut Vec<u8>, replies: &[u8]) -> Vec<u8> {
    held.extend(replies);
    let start = b"\x1b[48;";
    let unfinished = held.iter().rposition(|b| *b == 0x1b).filter(|at| {
        let rest = &held[*at..];
        start.starts_with(rest)
            || (rest.len() < 64
                && rest.strip_prefix(start).is_some_and(|r| r.iter().all(|b| b.is_ascii_digit() || *b == b';')))
    });
    let next = held.split_off(unfinished.unwrap_or(held.len()));
    without_resize_reports(&std::mem::replace(held, next))
}

pub(crate) fn without_resize_reports(replies: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(replies.len());
    let mut i = 0;
    while i < replies.len() {
        if let Some(rest) = replies[i..].strip_prefix(b"\x1b[48;") {
            let n = rest.iter().take_while(|b| b.is_ascii_digit() || **b == b';').count();
            if rest.get(n) == Some(&b't') {
                i += 5 + n + 1;
                continue;
            }
        }
        out.push(replies[i]);
        i += 1;
    }
    out
}

/// `CSI ? … 9001 … h` or `l`: whether it turns win32-input-mode on.
fn win32_input(seq: &[u8]) -> Option<bool> {
    let (last, params) = seq.strip_prefix(b"\x1b[?")?.split_last()?;
    let on = match last {
        b'h' => true,
        b'l' => false,
        _ => return None,
    };
    params.split(|b| *b == b';').any(|p| p == b"9001").then_some(on)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a core does after `feed`: these viewers were sent what it returned.
    fn ask<'a>(relay: &mut Relay, viewers: impl IntoIterator<Item = &'a mut Answers>) {
        let asked = relay.take_asked();
        viewers.into_iter().for_each(|v| asked.iter().for_each(|asked| v.expect(asked, true, 0)));
    }

    fn feed_bytewise(relay: &mut Relay, screen: &mut Screen, input: &[u8]) -> Vec<u8> {
        input.iter().flat_map(|b| relay.feed(screen, std::slice::from_ref(b))).collect()
    }

    #[test]
    fn win32_input_queries_follow_mode_changes_in_order() {
        let input = b"\x1b[?9001$p\x1b[?9001;2004h\x1b[?2004$p\x1b[?9001$p\x1b[?2004;9001l\x1b[?9001$p\x1b[?2004$p";
        for chunk in [1, input.len()] {
            let mut screen = Screen::new(80, 24, 1 << 20);
            let mut relay = Relay::default();
            let mut out = Vec::new();
            let mut replies = Vec::new();
            for bytes in input.chunks(chunk) {
                out.extend(relay.feed_pty(&mut screen, bytes, true));
                replies.extend(relay.take_replies(&mut screen, false, false).0);
            }
            assert_eq!(out, b"\x1b[?9001;2004h\x1b[?2004;9001l");
            assert_eq!(
                String::from_utf8_lossy(&replies),
                "\x1b[?9001;2$y\x1b[?2004;1$y\x1b[?9001;1$y\x1b[?9001;2$y\x1b[?2004;2$y"
            );
        }
    }

    #[test]
    fn win32_input_is_unknown_without_conpty() {
        let mut screen = Screen::new(80, 24, 1 << 20);
        Relay::default().feed_pty(&mut screen, b"\x1b[?9001h\x1b[?9001$p", false);
        assert_eq!(screen.take_responses(), b"\x1b[?9001;0$y");
    }

    #[test]
    fn strips_only_the_queries_the_screen_answered() {
        for split in [false, true] {
            let mut screen = Screen::new(80, 24, 1 << 20);
            let mut relay = Relay::default();
            let input = b"hi \x1b[31mred\x1b[0m \x1b[c\x1b]11;?\x07\x1b[6n\x1bP+q544e\x1b\\\x1b]2;title\x07 end";
            let out =
                if split { feed_bytewise(&mut relay, &mut screen, input) } else { relay.feed(&mut screen, input) };
            // Answered here: DA1, background color, cursor position. Not answered: XTGETTCAP.
            assert_eq!(
                String::from_utf8_lossy(&out),
                "hi \x1b[31mred\x1b[0m \x1bP+q544e\x1b\\\x1b]2;title\x07 end",
                "split={split}"
            );
            let replies = String::from_utf8_lossy(&screen.take_responses()).into_owned();
            assert!(replies.starts_with("\x1b[?62;22c\x1b]11;rgb:") && replies.ends_with("R"), "{replies:?}");
            assert_eq!(screen.title(), "title");
        }
    }

    #[test]
    fn resize_reports_are_dropped_but_query_answers_are_kept() {
        let mut screen = Screen::new(80, 24, 1 << 20);
        let mut relay = Relay::default();
        let out = relay.feed(&mut screen, b"\x1b[c\x1b[?2048h\x1b[6n");
        assert_eq!(out, b"\x1b[?2048h");
        screen.resize(100, 30);
        let replies = Relay::take_responses(&mut screen);
        assert_eq!(replies, b"\x1b[?62;22c\x1b[1;1R");
    }

    #[test]
    fn images_are_answered_by_viewers_only() {
        // Kitty graphics: the screen can't show images; a viewer that can
        // answers. Two answers (the screen's EINVAL and the viewer's OK)
        // confused programs.
        for split in [false, true] {
            let mut screen = Screen::new(80, 24, 1 << 20);
            let mut relay = Relay { viewer_answers: true, ..Default::default() };
            let input = b"a\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\b\x1b_Gi=7,a=T,f=100;iVBORw0KGgo=\x1b\\c\x1b[6n";
            let out =
                if split { feed_bytewise(&mut relay, &mut screen, input) } else { relay.feed(&mut screen, input) };
            assert_eq!(
                String::from_utf8_lossy(&out),
                String::from_utf8_lossy(&input[..input.len() - 4]),
                "split={split}"
            );
            let replies = String::from_utf8_lossy(&screen.take_responses()).into_owned();
            assert!(replies.ends_with('R') && !replies.contains("_G"), "only the cursor report: {replies:?}");
        }
    }

    #[test]
    fn replies_after_an_image_wait_for_a_viewer_to_answer() {
        // Kitty's query, then a feature query viewers may leave unanswered, then DA1.
        let probe = b"\x1b[6n\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b_Ga=q,i=32,e=T,U=1\x1b\\\x1b[c";
        let mut screen = Screen::new(80, 24, 1 << 20);
        let mut relay = Relay::default();
        relay.feed(&mut screen, probe);
        assert_eq!(
            relay.take_replies(&mut screen, false, false),
            (b"\x1b[1;1R\x1b_Gi=31;OK\x1b\\\x1b_Gi=32;EINVAL: dimensions required\x1b\\\x1b[?62;22c".to_vec(), None),
            "no viewer"
        );
        ask(&mut relay, []);
        relay.viewer_answers = true;
        // A viewer: the reply before the image goes, DA1 waits for its answer.
        relay.feed(&mut screen, probe);
        let (now, wait) = relay.take_replies(&mut screen, true, false);
        assert_eq!(now, b"\x1b[1;1R");
        let mut answers = Answers::default();
        ask(&mut relay, [&mut answers]);
        assert_eq!(relay.answered(&answers.feed(b"\x1b_Gi=31;OK\x1b\\")), b"\x1b[?62;22c");
        assert!(relay.expire(wait.expect("a wait began")).is_empty(), "nothing left once answered");
        // No answer in time: DA1 goes when the wait ends.
        relay.feed(&mut screen, probe);
        let (now, wait) = relay.take_replies(&mut screen, true, false);
        assert_eq!(now, b"\x1b[1;1R");
        assert_eq!(relay.expire(wait.expect("a wait began")), b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22c");
        // One that came during the wait gets as long as the first.
        relay.feed(&mut screen, probe);
        let (_, first) = relay.take_replies(&mut screen, true, false);
        relay.feed(&mut screen, b"\x1b_Gi=9,s=1,v=1,a=q,f=24;AAAA\x1b\\");
        assert_eq!(relay.take_replies(&mut screen, true, false), (Vec::new(), None));
        assert_eq!(relay.expire(first.unwrap()), b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22c");
        assert_eq!(relay.expire(relay.wait), b"\x1b_Gi=9;OK\x1b\\");
    }

    #[test]
    fn recovery_finds_ground_between_images_even_when_every_read_ends_mid_image() {
        for opener in [b"\x1b_Gm=1;".as_slice(), b"\x1b]2;", b"\x1bPtmux;", b"\x1b^"] {
            for split_st in [false, true] {
                let mut screen = Screen::new(80, 24, 1 << 20);
                let mut relay = Relay::default();
                let mut prefix = b"before\r\n".to_vec();
                prefix.extend_from_slice(opener);
                prefix.extend(vec![b'A'; 70_000]);
                if split_st {
                    prefix.push(ESC);
                }
                let passed = relay.feed(&mut screen, &prefix);
                assert!(screen.continuation().is_none());
                let tail = if split_st { b"\\\x1b_Gm=1;AAAA".as_slice() } else { b"AA\x1b\\\x1b_Gm=1;AAAA" };
                let (out, recovered) =
                    relay.feed_to_ground(&mut screen, tail, [true, false, false, false, false, false], false);
                let Ground { at, screens, .. } = recovered.expect("ground inside the read, not at its end");
                assert_eq!([passed, out.clone()].concat(), [prefix, tail.to_vec()].concat());
                let mut viewer = Screen::new(80, 24, 1 << 20);
                viewer.write(b"\x1b_Gm=1;partial");
                viewer.write(b"\x18");
                viewer.write(&screens[0].as_ref().unwrap().screen);
                viewer.write(&out[at..]);
                viewer.write(&relay.feed(&mut screen, b"AAAA\x1b\\\r\nafter"));
                let text = viewer.plain_text();
                assert!(text.contains("before") && text.contains("after"), "{text:?}");
                assert!(!text.contains("AAAA"), "image data leaked: {text:?}");
                assert!(screen.take_responses().is_empty(), "no core kitty acknowledgements");
            }
        }
    }

    #[test]
    fn only_end_markers_wait_and_answers_must_be_complete_and_correlated() {
        let mut screen = Screen::new(80, 24, 1 << 20);
        let mut relay = Relay::default();
        let mut viewer = Answers::default();
        let mut second = Answers::default();
        relay.viewer_answers = true;
        let probe = b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c\x1b[6n\x1b[5n";
        relay.feed(&mut screen, probe);
        ask(&mut relay, [&mut viewer, &mut second]);
        let (now, wait) = relay.take_replies(&mut screen, true, false);
        // ratatui-image reads up to DSR's `0n`, as others read up to DA1.
        assert_eq!(now, b"\x1b[1;1R", "prompt queries must not wait");
        for part in [
            b"\x1b[200~\x1b_Gi=31;OK\x1b\\\x1b[201~".as_slice(),
            b"\x1b[200~\x1b_Garbitrary pasted text\x1b[201~",
            b"\x1b_Garbitrary\x1b\\",
            b"\x1b_Gi=31,a=q;OK\x1b\\",
            b"\x1b",
            b"_",
            b"Gi=31;OK",
            b"\x1b",
        ] {
            assert!(relay.answered(&viewer.feed(part)).is_empty());
        }
        assert_eq!(relay.answered(&viewer.feed(b"\\")), b"\x1b[?62;22c\x1b[0n");
        assert!(relay.expire(wait.unwrap()).is_empty());

        // The second viewer's duplicate belongs to the first query, even
        // when the program reuses its image ID for the next query.
        relay.feed(&mut screen, probe);
        ask(&mut relay, [&mut viewer, &mut second]);
        let (_, wait) = relay.take_replies(&mut screen, true, false);
        assert!(relay.answered(&second.feed(b"\x1b_Gi=31;OK\x1b\\")).is_empty());
        assert_eq!(relay.answered(&viewer.feed(b"\x1b_Gi=31;OK\x1b\\")), b"\x1b[?62;22c\x1b[0n");
        assert!(relay.expire(wait.unwrap()).is_empty());

        // An expired query's late answer cannot release a newer ID's DA1.
        relay.feed(&mut screen, probe);
        ask(&mut relay, [&mut viewer]);
        let (_, wait) = relay.take_replies(&mut screen, true, false);
        assert_eq!(relay.expire(wait.unwrap()), b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22c\x1b[0n");
        relay.feed(&mut screen, b"\x1b_Gi=32,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c");
        ask(&mut relay, [&mut viewer]);
        let (_, wait) = relay.take_replies(&mut screen, true, false);
        assert!(relay.answered(&viewer.feed(b"\x1b_Gi=31;OK\x1b\\")).is_empty());
        assert_eq!(relay.answered(&viewer.feed(b"\x1b_Gi=32;OK\x1b\\")), b"\x1b[?62;22c");
        assert!(relay.expire(wait.unwrap()).is_empty());
    }

    #[test]
    fn a_query_replayed_after_a_restart_is_no_viewers() {
        let mut screen = Screen::new(80, 24, 1 << 20);
        let mut relay = Relay::default();
        relay.feed(&mut screen, b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\");
        relay.resume(&screen);
        relay.feed(&mut screen, b"x");
        assert!(relay.take_asked().is_empty());
    }

    #[test]
    fn a_sequence_cut_by_a_restart_is_judged_when_the_rest_of_it_comes() {
        let image = "\x1b_Ga=T,i=7,f=24,s=1,v=1,c=2,r=1,q=2;AAAA\x1b\\";
        let file = "\x1b_Ga=T,i=7,t=f,f=100,q=2;L3NlY3JldA==\x1b\\";
        for (sequence, shown, replies) in [
            (image, image, ""),
            (file, "", ""),
            ("\x1b]2;title\x07", "\x1b]2;title\x07", ""),
            ("\x1b[c", "", "\x1b[?62;22c"),
        ] {
            for cut in 1..sequence.find(';').unwrap_or(sequence.len()).min(sequence.len()) {
                let mut screen = Screen::new(80, 24, 1 << 20);
                let mut relay = Relay::default();
                // What the core before had read, and what the program printed meanwhile.
                screen.write(&sequence.as_bytes()[..1]);
                relay.feed(&mut screen, &sequence.as_bytes()[1..cut]);
                relay.flush(&mut screen);
                relay.resume(&screen);
                let early = relay.continuation(&screen);
                let rest = relay.feed(&mut screen, format!("{}after", &sequence[cut..]).as_bytes());
                let got = String::from_utf8([early, rest].concat()).unwrap();
                assert_eq!(got, format!("{shown}after"), "{sequence:?} cut at {cut}");
                assert_eq!(String::from_utf8(screen.take_responses()).unwrap(), replies, "{sequence:?} cut at {cut}");
                assert_eq!(screen.images(false).len(), usize::from(sequence == image), "{sequence:?} cut at {cut}");
                assert_eq!(screen.title(), if sequence.contains("title") { "title" } else { "" });
                assert_eq!(screen.plain_text().trim(), "after");
            }
        }
    }

    #[test]
    fn no_viewer_preserves_reply_order_even_when_prompt_queries_follow_da1() {
        let mut screen = Screen::new(80, 24, 1 << 20);
        let mut relay = Relay::default();
        relay.feed(&mut screen, b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c\x1b[6n\x1b[5n");
        assert_eq!(
            relay.take_replies(&mut screen, false, false),
            (b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22c\x1b[1;1R\x1b[0n".to_vec(), None)
        );
    }

    #[test]
    fn coalesced_queries_need_each_answer_but_skipped_feature_probes_do_not() {
        let mut screen = Screen::new(80, 24, 1 << 20);
        let mut relay = Relay::default();
        let mut viewer = Answers::default();
        relay.viewer_answers = true;
        relay.feed(&mut screen, b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b_Gi=32,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b_Ga=q,i=33,e=T,U=1\x1b\\\x1b[c");
        ask(&mut relay, [&mut viewer]);
        let (_, wait) = relay.take_replies(&mut screen, true, false);
        assert!(relay.answered(&viewer.feed(b"\x1b_Gi=31;OK\x1b\\")).is_empty());
        assert_eq!(relay.answered(&viewer.feed(b"\x1b_Gi=32;ENOENT:no image\x1b\\")), b"\x1b[?62;22c");
        assert!(relay.expire(wait.unwrap()).is_empty());
    }

    #[test]
    fn animation_frame_replies_with_an_assigned_number_are_forwarded_once() {
        let mut screen = Screen::new(80, 24, 1 << 20);
        let mut relay = Relay::default();
        let mut first = Answers::default();
        let mut second = Answers::default();
        relay.feed(&mut screen, b"\x1b_Ga=t,t=d,f=24,i=31,s=1,v=1;AAAA\x1b\\");
        relay.take_replies(&mut screen, false, false);
        ask(&mut relay, []);
        relay.viewer_answers = true;
        relay.feed(&mut screen, b"\x1b_Ga=f,i=31,t=d,f=24,s=1,v=1,z=200;/wAA\x1b\\\x1b[c");
        ask(&mut relay, [&mut first, &mut second]);
        let (now, wait) = relay.take_replies(&mut screen, true, false);
        assert!(now.is_empty() && wait.is_some());
        let reply = b"\x1b_Gi=31,r=2;OK\x1b\\";
        let (forwarded, answered) = first.input(reply, true);
        assert_eq!(forwarded, reply);
        assert_eq!(relay.answered(&answered), b"\x1b[?62;22c");
        assert_eq!(second.input(reply, true), (Vec::new(), Vec::new()));
    }

    #[test]
    fn payload_free_commands_wait_regardless_of_parameter_order() {
        for command in [b"\x1b_Ga=p,i=31\x1b\\".as_slice(), b"\x1b_Gi=31,a=p\x1b\\"] {
            let mut screen = Screen::new(80, 24, 1 << 20);
            let mut relay = Relay::default();
            let mut viewer = Answers::default();
            relay.viewer_answers = true;
            relay.feed(&mut screen, command);
            relay.feed(&mut screen, b"\x1b[c");
            ask(&mut relay, [&mut viewer]);
            let (now, wait) = relay.take_replies(&mut screen, true, false);
            assert!(now.is_empty(), "{command:?}: DA1 must wait");
            assert!(wait.is_some(), "{command:?}: placement starts a wait");
            assert_eq!(relay.answered(&viewer.feed(b"\x1b_Gi=31;ENOENT: image not found\x1b\\")), b"\x1b[?62;22c");
        }
    }

    #[test]
    fn long_strings_pass_through_untouched() {
        let mut screen = Screen::new(80, 24, 1 << 20);
        let mut relay = Relay::default();
        let long = format!("\x1b]52;c;{}?\x07after", "A".repeat(2000));
        let out = feed_bytewise(&mut relay, &mut screen, long.as_bytes());
        assert_eq!(out, long.as_bytes());
    }
}
