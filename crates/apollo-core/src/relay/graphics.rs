//! Kitty reply framing and per-viewer correlation, independent of input scheduling.
#[cfg(test)]
mod tests {
    use super::super::Asked;
    use super::*;

    fn asked(command: &[u8], number: u64) -> Asked {
        Asked { at: 0, key: key(command).unwrap(), query: Query::new(number, false), optional: false }
    }

    #[test]
    fn non_kitty_apcs_do_not_affect_answer_correlation() {
        let mut answers = Answers::default();
        answers.expect(&asked(b"\x1b_Gi=31;OK\x1b\\", 1), true, 0);
        assert!(answers.feed(b"\x1b_;OK\x1b\\").is_empty());
        assert!(answers.feed(b"\x1b_;ERROR:bad\x1b\\").is_empty());
        assert_eq!(answers.feed(b"\x1b_Gi=31;OK\x1b\\"), [(12, 1)]);
    }

    #[test]
    fn number_answers_can_include_an_allocated_id_and_silent_viewers_use_bounded_memory() {
        assert!(!is_feature_probe(b"\x1b_Ga=T,i=31,U=1;AAAA\x1b\\"));
        assert!(is_feature_probe(b"\x1b_Ga=q,i=31,U=1\x1b\\"));
        assert!(is_feature_probe(b"\x1b_Gi=31,U=1,a=q\x1b\\"));
        for (command, before, after) in [
            ("a=T,i=1,m=1;AA", false, true),
            ("m=1;AA", true, true),
            ("a=p,i=2", true, true),
            ("m=0;AA", true, false),
            ("a=t,i=1;AA", true, false),
            ("a=d", true, false),
        ] {
            assert_eq!(uploading(format!("\x1b_G{command}\x1b\\").as_bytes(), before), after, "{command}");
        }
        let mut answers = Answers::default();
        answers.expect(&asked(b"\x1b_Gi=1,I=3;OK\x1b\\", 1), true, 0);
        assert_eq!(answers.feed(b"\x1b_Gi=42,I=3;OK\x1b\\"), [(16, 1)]);
        for query in 1..10_000 {
            answers.expect(&asked(b"\x1b_Gi=31;OK\x1b\\", query), true, 0);
        }
        assert_eq!(answers.pending.len(), 4096);
    }
}

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Default)]
pub(super) struct Parser {
    state: u8,
    bytes: Vec<u8>,
    previous: u8,
    paste: bool,
    overflow: bool,
}

impl Parser {
    /// The start of the APC it is in, for whoever saw its end; then as new.
    pub(super) fn cut(&mut self) -> Option<Vec<u8>> {
        let inside = self.state == 2;
        Some(std::mem::take(self).bytes).filter(|_| inside)
    }

    fn partial_kitty_len(&self) -> usize {
        let opener = b"\x1b_G";
        match self.state {
            1 => 1,
            2 if !self.overflow && (opener.starts_with(&self.bytes) || self.bytes.starts_with(opener)) => {
                self.bytes.len()
            }
            _ => 0,
        }
    }

    pub(super) fn push(&mut self, byte: u8) -> Option<Vec<u8>> {
        match self.state {
            0 => {
                if byte == 0x1b {
                    self.bytes.clear();
                    self.bytes.push(byte);
                    self.state = 1;
                }
            }
            1 => {
                self.bytes.push(byte);
                self.state = match byte {
                    b'_' if self.paste => 0,
                    b'_' => 2,
                    b'[' => 3,
                    0x1b => {
                        self.bytes.pop();
                        1
                    }
                    _ => 0,
                };
                self.overflow = false;
            }
            2 => {
                if self.bytes.len() < 512 {
                    self.bytes.push(byte);
                } else {
                    self.overflow = true;
                }
                if self.previous == 0x1b && byte == b'\\' {
                    self.state = 0;
                    self.previous = 0;
                    if !self.paste {
                        return Some(std::mem::take(&mut self.bytes));
                    }
                }
            }
            _ => {
                self.bytes.push(byte);
                if (0x40..=0x7e).contains(&byte) || self.bytes.len() > 64 {
                    if self.bytes == b"\x1b[200~" {
                        self.paste = true;
                    } else if self.bytes == b"\x1b[201~" {
                        self.paste = false;
                    }
                    self.state = 0;
                }
            }
        }
        self.previous = byte;
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Key(Vec<(u8, u32)>);

fn header(sequence: &[u8]) -> Option<&[u8]> {
    // Long uploads retain only their prefix; complete commands include ST.
    let sequence = sequence.strip_suffix(b"\x1b\\").unwrap_or(sequence);
    sequence.strip_prefix(b"\x1b_G")?.split(|b| *b == b';').next()
}

pub(super) fn key(sequence: &[u8]) -> Option<Key> {
    let header = header(sequence)?;
    let mut ids = Vec::new();
    for field in header.split(|b| *b == b',') {
        if matches!(field.first(), Some(b'i' | b'I' | b'p')) {
            if field.get(1) != Some(&b'=') {
                return None;
            }
            let number = std::str::from_utf8(&field[2..]).ok()?.parse::<u32>().ok()?;
            ids.push((field[0], number));
        }
    }
    // Each viewer picks an id of its own for a number.
    if ids.iter().any(|(name, _)| *name == b'I') {
        ids.retain(|(name, _)| *name != b'i');
    }
    ids.sort_unstable();
    (!ids.is_empty()).then_some(Key(ids))
}

fn fields(sequence: &[u8]) -> Vec<&[u8]> {
    header(sequence).map_or(Vec::new(), |header| header.split(|b| *b == b',').collect())
}

/// Extended feature queries may deliberately receive no answer. U=1 on an
/// upload, however, is an ordinary Unicode-placeholder image.
pub(super) fn is_feature_probe(sequence: &[u8]) -> bool {
    let fields = fields(sequence);
    fields.contains(&b"a=q".as_slice()) && fields.iter().any(|f| f.starts_with(b"e=") || f.starts_with(b"U="))
}

/// `q=1`: only an error is answered.
pub(super) fn only_errors(sequence: &[u8]) -> bool {
    fields(sequence).contains(&b"q=1".as_slice())
}

/// Whether an upload is unfinished after this command, given whether one was before.
pub(super) fn uploading(sequence: &[u8], before: bool) -> bool {
    let fields = fields(sequence);
    match fields.iter().rev().find_map(|f| f.strip_prefix(b"a=")) {
        _ if fields.is_empty() => before,
        None | Some(b"t" | b"T" | b"f") => fields.contains(&b"m=1".as_slice()),
        Some(b"d" | b"D") => false,
        Some(_) => before,
    }
}

/// Whether an upload's data is a path or a shared memory object. Yes too when
/// its header is too long to tell.
pub(super) fn names_a_file(sequence: &[u8]) -> bool {
    header(sequence).is_some_and(|header| {
        header.len() + 3 > super::MAX_STRING
            || header.split(|b| *b == b',').any(|f| f.starts_with(b"t=") && f != b"t=d")
    })
}

/// An image command the program gets at most one answer to.
pub(crate) struct Query {
    pub(super) number: u64,
    /// It has it, or its turn is over.
    replied: AtomicBool,
    by_core: AtomicBool,
}

/// An answer that is to come from one viewer.
struct Expected {
    key: Key,
    query: Arc<Query>,
    /// False: this viewer doesn't show images, so its answer is dropped.
    counts: bool,
    /// It may never come.
    optional: bool,
    /// The viewer has answered a later command, so this one it won't.
    skipped: bool,
    /// Where the command ends in the viewer's stream.
    end: u64,
}

impl Query {
    pub(super) fn new(number: u64, by_core: bool) -> Arc<Self> {
        Arc::new(Self { number, replied: by_core.into(), by_core: by_core.into() })
    }

    /// No viewer's answer counts any more. False: one did already.
    pub(super) fn closed_by_core(&self) -> bool {
        let open = !self.replied.swap(true, Ordering::Relaxed);
        self.by_core.fetch_or(open, Ordering::Relaxed);
        open
    }
}

impl Expected {
    fn is_for(&self, answer: &Key) -> bool {
        self.key.0.iter().all(|id| answer.0.contains(id))
    }

    /// An answer that names no command of its own is rather for another one.
    fn is_open(&self) -> bool {
        !self.optional && !self.skipped && !self.query.by_core.load(Ordering::Relaxed)
    }
}

/// What one viewer is still to answer. Its automatic replies and its typing are two
/// streams: each can be cut anywhere, and goes on after a part of the other.
#[derive(Default)]
pub(crate) struct Answers {
    automatic: Parser,
    typing: Parser,
    pending: VecDeque<Expected>,
    /// The start of an answer in the automatic replies.
    held: Vec<u8>,
    /// It may answer commands that aren't in `pending`: an answer to nothing there is dropped.
    forgot: bool,
}

/// An answer found in the input: where it ends, its length and what it names.
type Found = (usize, usize, Key);

impl Answers {
    /// For a viewer that was here before, and can still answer what it was asked then.
    pub(crate) fn of_returning_viewer(returns: bool) -> Self {
        Self { forgot: returns, ..Self::default() }
    }

    pub(crate) fn expect(&mut self, asked: &super::Asked, counts: bool, end: u64) {
        // A silent viewer must not retain unbounded history.
        if self.pending.len() == 4096 {
            self.pending.pop_front();
            self.forgot = true;
        }
        let (key, query, optional) = (asked.key.clone(), asked.query.clone(), asked.optional);
        self.pending.push_back(Expected { key, query, counts, optional, skipped: false, end });
    }

    /// The rest of its stream was dropped, with the commands in it.
    pub(crate) fn forget_after(&mut self, sent: u64) {
        self.pending.retain(|p| p.end <= sent);
    }

    pub(crate) fn expects(&self, number: u64) -> bool {
        self.pending.iter().any(|p| p.counts && !p.skipped && p.query.number == number)
    }

    /// Returns the bytes for the program, without the answers that don't count, and
    /// where in them each that does ends, with the number of its command.
    pub(crate) fn input(&mut self, bytes: &[u8], automatic: bool) -> (Vec<u8>, Vec<(usize, u64)>) {
        let mut input = if automatic { std::mem::take(&mut self.held) } else { Vec::new() };
        let before = input.len();
        input.extend_from_slice(bytes);
        let parser = if automatic { &mut self.automatic } else { &mut self.typing };
        let found = answers(parser, bytes);
        let unfinished = if automatic { parser.partial_kitty_len() } else { 0 };
        let mut output = Vec::with_capacity(input.len());
        let mut answered = Vec::new();
        let mut from = 0;
        for (n, (end, len, key)) in found.iter().enumerate() {
            let end = before + end;
            let same = found[n..].iter().filter(|(.., other)| other == key).count();
            match self.take(key, same) {
                Some(expected) if expected.counts && !expected.query.replied.swap(true, Ordering::Relaxed) => {
                    output.extend_from_slice(&input[from..end]);
                    answered.push((output.len(), expected.query.number));
                }
                None if !self.forgot => continue,
                // Typing isn't held, so the start of this one can be with the program already.
                _ => output.extend_from_slice(&input[from..end.checked_sub(*len).unwrap_or(end)]),
            }
            from = end;
        }
        if automatic {
            let end = input.len() - unfinished;
            self.held = input.split_off(end.max(from));
        }
        output.extend_from_slice(&input[from..]);
        (output, answered)
    }

    #[cfg(test)]
    pub(super) fn feed(&mut self, input: &[u8]) -> Vec<(usize, u64)> {
        self.input(input, false).1
    }

    /// What this answer is for. An answer has no mark of its command, only the ids, which
    /// programs use again. So it is for the oldest open one, unless `answers`, this one and
    /// those with the same ids that came with it, are more than are open: then the
    /// first of them are for others.
    fn take(&mut self, key: &Key, answers: usize) -> Option<Expected> {
        let fits: Vec<usize> = (0..self.pending.len()).filter(|&at| self.pending[at].is_for(key)).collect();
        let open = || fits.iter().copied().filter(|&at| self.pending[at].is_open());
        let at = if open().count() >= answers {
            open().next()
        } else {
            fits.get(fits.len().saturating_sub(answers)).copied()
        }?;
        // Viewers answer in order.
        self.pending.iter_mut().take(at).for_each(|earlier| earlier.skipped = true);
        self.pending.remove(at)
    }
}

/// The answers to image commands that end in `input`, which `parser` reads.
fn answers(parser: &mut Parser, input: &[u8]) -> Vec<Found> {
    let mut found = Vec::new();
    for (at, &byte) in input.iter().enumerate() {
        let Some(sequence) = parser.push(byte) else { continue };
        if !parser.overflow
            && let Some(key) = answer(&sequence)
        {
            found.push((at + 1, sequence.len(), key));
        }
    }
    found
}

/// What an answer names. None: it isn't one.
fn answer(sequence: &[u8]) -> Option<Key> {
    let body = sequence.strip_suffix(b"\x1b\\")?;
    let body = &body[body.iter().position(|b| *b == b';')? + 1..];
    let error = body
        .iter()
        .position(|b| *b == b':')
        .is_some_and(|at| at > 1 && body[..at].iter().all(u8::is_ascii_uppercase) && body[0] == b'E');
    let names = |f: &[u8]| {
        matches!(f.first(), Some(b'i' | b'I' | b'p'))
            || f.strip_prefix(b"r=").is_some_and(|n| !n.is_empty() && n.iter().all(u8::is_ascii_digit))
    };
    ((body == b"OK" || error) && fields(sequence).into_iter().all(names)).then(|| key(sequence))?
}
