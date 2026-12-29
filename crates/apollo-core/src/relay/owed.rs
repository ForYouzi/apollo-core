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
    /// Commands for viewers since the screen's replies were taken, and how many
    /// reply bytes came before each.
    began: Vec<(usize, Arc<Query>, Due)>,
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

/// What a command brings the program.
pub(super) enum Due {
    /// This, if no viewer has another.
    Answer(Vec<u8>),
    Probe,
    Error,
}

struct Place {
    /// The command it answers, or the last one before this reply.
    number: u64,
    what: What,
}

enum What {
    Ready(Vec<u8>),
    Answer {
        query: Arc<Query>,
        ours: Vec<u8>,
    },
    /// `behind`: an ordinary query is before it in the same read. When that one's
    /// answer comes alone, nothing waits for this one.
    Probe {
        query: Arc<Query>,
        behind: bool,
    },
}

impl Owed {
    pub(super) fn began(&mut self, at: usize, query: Arc<Query>, due: Due) {
        self.began.push((at, query, due));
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
        let (mut now, mut from, mut behind) = (Vec::new(), 0, false);
        let owed = &mut self.owed;
        for (at, query, due) in std::mem::take(&mut owed.began) {
            owed.queue(&filter(&replies[from..at]), &mut now);
            from = at;
            let number = query.number;
            owed.reached = number;
            let what = match due {
                Due::Answer(ours) => {
                    behind = true;
                    What::Answer { query, ours }
                }
                Due::Probe => What::Probe { query, behind },
                Due::Error => continue,
            };
            if owed.queue.is_empty() {
                owed.begin_wait(self.query);
            }
            owed.queue.push_back(Place { number, what });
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

    /// Fills the places of commands that no viewer is `expected` to answer any more.
    pub(crate) fn give_up(&mut self, expected: impl Fn(u64) -> bool) -> Vec<u8> {
        for place in &mut self.owed.queue {
            let ours = match &mut place.what {
                What::Answer { query, ours } if !expected(place.number) && query.closed_by_core() => {
                    std::mem::take(ours)
                }
                What::Probe { query, .. } if !expected(place.number) && query.closed_by_core() => Vec::new(),
                _ => continue,
            };
            place.what = What::Ready(ours);
        }
        self.release()
    }

    /// What the program can have now.
    pub(crate) fn release(&mut self) -> Vec<u8> {
        let (mut now, mut moved) = (Vec::new(), false);
        while let Some(front) = self.owed.queue.front() {
            match &front.what {
                What::Ready(bytes) => now.extend(bytes),
                What::Probe { query, behind: true } if moved && self.owed.queue.len() > 1 => _ = query.closed_by_core(),
                _ => break,
            }
            moved = true;
            self.owed.passed = front.number;
            self.owed.queue.pop_front();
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
