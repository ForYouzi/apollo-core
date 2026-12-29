//! What the program is still to get, in the order it asked.
//!
//! Programs read replies in order: DA1 or DSR's `0n` behind kitty's query is how
//! they learn that images don't work. So each image command that a viewer answers
//! has a place in one queue, and the screen's DA1, `0n` and own answers behind it
//! have theirs. A place is filled by the first of:
//! - the answer of a viewer;
//! - the screen's own, once no viewer will answer: none can, all have gone past
//!   the command (they answer in order), or the wait is over;
//! - nothing, for a probe of a feature: silence says that a viewer doesn't know it.
//!
//! The front goes to the program as soon as it is filled. An answer without a
//! place is dropped, except the error of an upload with `q=1`: nothing says that
//! one will come, so nothing waits for it, and it goes in while its turn isn't over.

use super::graphics::Query;
use super::*;
use std::collections::VecDeque;
use std::sync::Arc;

#[derive(Default)]
pub(super) struct Owed {
    queue: VecDeque<Place>,
    /// Commands for viewers since the screen's replies were taken: how many reply bytes
    /// came before each, and what the program gets if no viewer answers. None: it
    /// waits for nothing, but an error may come.
    began: Vec<(usize, Arc<Query>, Option<Vec<u8>>)>,
    /// The last command before what is queued next.
    reached: u64,
    /// The last command whose turn is over: something behind it has gone.
    passed: u64,
    /// Counts waits, so a deadline only ends the wait it was set for.
    pub(super) wait: u64,
    wait_started: bool,
    /// The last command that wait is for; later ones get a wait of their own.
    wait_for: u64,
}

struct Place {
    /// The command it answers, or the last one before this reply.
    number: u64,
    what: What,
}

enum What {
    Ready(Vec<u8>),
    /// For a viewer's answer, or else these bytes.
    Waits(Arc<Query>, Vec<u8>),
}

impl Owed {
    pub(super) fn began(&mut self, at: usize, query: Arc<Query>, ours: Option<Vec<u8>>) {
        self.began.push((at, query, ours));
    }

    /// Replies that must not overtake an answer wait behind it; the rest goes `now`.
    fn queue(&mut self, replies: &[u8], now: &mut Vec<u8>) {
        let mut i = 0;
        while i < replies.len() {
            let waits = waiting_reply_len(&replies[i..]);
            if let Some(n) = waits.filter(|_| !self.queue.is_empty()) {
                self.queue.push_back(Place { number: self.reached, what: What::Ready(replies[i..i + n].to_vec()) });
                i += n;
                continue;
            }
            let n = waits.unwrap_or(1);
            if waits.is_some() {
                self.passed = self.reached;
            }
            now.extend(&replies[i..i + n]);
            i += n;
        }
    }

    fn begin_wait(&mut self, last: u64) {
        self.wait += 1;
        self.wait_started = true;
        self.wait_for = last;
    }
}

impl Relay {
    /// Only DA1, `0n` and answers after an image wait until a viewer answers or the wait ends.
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
        let owed = &mut self.owed;
        for (at, query, ours) in std::mem::take(&mut owed.began) {
            owed.queue(&filter(&replies[from..at]), &mut now);
            from = at;
            let number = query.number;
            owed.reached = number;
            let Some(ours) = ours else { continue };
            if owed.queue.is_empty() {
                owed.begin_wait(self.query);
            }
            owed.queue.push_back(Place { number, what: What::Waits(query, ours) });
        }
        owed.queue(&filter(&replies[from..]), &mut now);
        (now, self.take_wait())
    }

    /// A wait that began since the last call.
    pub(crate) fn take_wait(&mut self) -> Option<u64> {
        std::mem::take(&mut self.owed.wait_started).then_some(self.owed.wait)
    }

    /// Puts a viewer's answer to this command in its place, for `release`.
    pub(crate) fn answer(&mut self, number: u64, answer: Vec<u8>) {
        let owed = &mut self.owed;
        if number <= owed.passed {
            return;
        }
        let at = owed.queue.partition_point(|place| place.number < number);
        let what = What::Ready(answer);
        match owed.queue.get_mut(at).filter(|place| place.number == number && !matches!(place.what, What::Ready(_))) {
            Some(place) => place.what = what,
            None => owed.queue.insert(at, Place { number, what }),
        }
    }

    /// Fills the places of commands that no viewer is `expected` to answer any more. Only the
    /// first place counts: nothing goes to the program before it. Returns what `release` does.
    pub(crate) fn give_up(&mut self, expected: impl Fn(u64) -> bool) -> Vec<u8> {
        let mut now = self.release();
        while let Some(place) = self.owed.queue.front_mut().filter(|place| !expected(place.number))
            && let What::Waits(query, ours) = &mut place.what
            && query.closed_by_core()
        {
            place.what = What::Ready(std::mem::take(ours));
            now.extend(self.release());
        }
        now
    }

    /// What the program can have now.
    pub(crate) fn release(&mut self) -> Vec<u8> {
        let mut now = Vec::new();
        while let Some(Place { number, what: What::Ready(bytes) }) =
            self.owed.queue.pop_front_if(|place| matches!(place.what, What::Ready(_)))
        {
            self.owed.passed = number;
            now.extend(bytes);
        }
        now
    }

    /// Ends `wait` if it is still going: no viewer answered in time. Images that
    /// came later get another wait.
    pub fn expire(&mut self, wait: u64) -> Vec<u8> {
        if self.owed.wait != wait {
            return Vec::new();
        }
        let last = self.owed.wait_for;
        let now = self.give_up(|number| number > last);
        if !self.owed.queue.is_empty() {
            self.owed.begin_wait(self.query);
        }
        now
    }

    pub(crate) fn end_wait(&mut self) -> Vec<u8> {
        self.give_up(|_| false)
    }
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
