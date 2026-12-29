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

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The most that is kept of a command or an answer. An error can have a long text.
const MAX: usize = 4096;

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
                if self.bytes.len() < MAX {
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

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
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

#[derive(Default)]
struct Stream {
    parser: Parser,
    /// How much had gone out to the viewer when the sequence it is in began.
    sent: u64,
}

/// What one viewer is still to answer. Its automatic replies and its typing are two
/// streams: each can be cut anywhere, and goes on after a part of the other.
#[derive(Default)]
pub(crate) struct Answers {
    automatic: Stream,
    typing: Stream,
    /// In the order of the commands, so of their numbers and ends.
    pending: VecDeque<Expected>,
    /// The start of an answer in the automatic replies.
    held: Vec<u8>,
    /// What may be the start of a resize report there, and how much had gone out when it came.
    report: (Vec<u8>, u64),
    /// It is back and may first send the rest of an answer: how much of that came, and
    /// whether an ESC did behind it.
    rest: Option<(usize, bool)>,
    /// It may answer commands that aren't in `pending`: an answer to nothing there is dropped.
    forgot: bool,
}

/// An answer found in the input.
struct Found {
    end: usize,
    len: usize,
    key: Key,
    /// How much had gone out when it began: it is for a command in that.
    sent: u64,
}

impl Answers {
    /// For a viewer that was here before, and can still answer what it was asked then.
    pub(crate) fn of_returning_viewer(returns: bool) -> Self {
        Self { forgot: returns, rest: returns.then_some((0, false)), ..Self::default() }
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
        let at = self.pending.binary_search_by_key(&number, |p| p.query.number);
        at.is_ok_and(|at| self.pending[at].counts && !self.pending[at].skipped)
    }

    /// Returns the bytes for the program, without the answers that don't count, and
    /// where in them each that does ends, with the number of its command. `sent`: how much
    /// of its stream has gone out.
    pub(crate) fn input(&mut self, bytes: &[u8], automatic: bool, sent: u64) -> (Vec<u8>, Vec<(usize, u64)>) {
        if !automatic {
            let found = self.typing.answers(bytes, |_| sent);
            return self.sort(bytes.to_vec(), 0, found, 0);
        }
        let bytes = &self.without_rest(bytes);
        // The core reports the grid: a follower's local one can differ from it.
        let (began, since) = (self.report.0.len(), self.report.1);
        let bytes = super::without_split_resize_reports(&mut self.report.0, bytes);
        if began == 0 || !bytes.is_empty() {
            self.report.1 = sent;
        }
        let found = self.automatic.answers(&bytes, |at| if at < began { since } else { sent });
        let mut input = std::mem::take(&mut self.held);
        let before = input.len();
        input.extend(bytes);
        let unfinished = self.automatic.parser.partial_kitty_len();
        self.sort(input, before, found, unfinished)
    }

    /// Without the end of an answer that began before this viewer was back, in however many
    /// pieces it comes. A reply begins with ESC, so what comes before one is such an end.
    fn without_rest(&mut self, bytes: &[u8]) -> Vec<u8> {
        let Some((mut len, mut escape)) = self.rest.take() else { return bytes.to_vec() };
        for (at, &byte) in bytes.iter().enumerate() {
            match (escape, byte) {
                (true, b'\\') => return bytes[at + 1..].to_vec(),
                (true, _) => return [b"\x1b", &bytes[at..]].concat(),
                (false, 0x1b) => escape = true,
                (false, _) if len == MAX => return bytes[at..].to_vec(),
                (false, _) => len += 1,
            }
        }
        self.rest = Some((len, escape));
        Vec::new()
    }

    /// The answers `found` behind the first `before` bytes of `input`. Keeps its `unfinished` end.
    fn sort(
        &mut self,
        mut input: Vec<u8>,
        before: usize,
        found: Vec<Found>,
        unfinished: usize,
    ) -> (Vec<u8>, Vec<(usize, u64)>) {
        let mut same = HashMap::new();
        found.iter().for_each(|answer| *same.entry(answer.key.clone()).or_insert(0) += 1);
        let mut output = Vec::with_capacity(input.len());
        let mut answered = Vec::new();
        let mut from = 0;
        for Found { end, len, key, sent } in found {
            let end = before + end;
            let left = same.get_mut(&key).expect("counted");
            let expected = self.take(&key, *left, sent);
            *left -= 1;
            match expected {
                Some(expected) if expected.counts && !expected.query.replied.swap(true, Ordering::Relaxed) => {
                    output.extend_from_slice(&input[from..end]);
                    answered.push((output.len(), expected.query.number));
                }
                None if !self.forgot => continue,
                // Typing isn't held, so the start of this one can be with the program already.
                _ => output.extend_from_slice(&input[from..end.checked_sub(len).unwrap_or(end)]),
            }
            from = end;
        }
        if unfinished > 0 {
            let end = input.len() - unfinished;
            self.held = input.split_off(end.max(from));
        }
        output.extend_from_slice(&input[from..]);
        (output, answered)
    }

    #[cfg(test)]
    pub(super) fn feed(&mut self, input: &[u8]) -> Vec<(usize, u64)> {
        self.input(input, false, 0).1
    }

    /// What this answer is for: one of the commands `sent` before it. An answer has no mark of
    /// its command, only the ids, which programs use again. So it is for the oldest open one
    /// with just these ids, or else with some of them. Only when `answers`, this one and those
    /// with the same ids that came with it, are more than are open, the first are for others.
    fn take(&mut self, key: &Key, answers: usize, sent: u64) -> Option<Expected> {
        let until = self.pending.partition_point(|p| p.end <= sent);
        let exact = self.pending.range(..until).any(|p| p.key == *key);
        let fits = || {
            let all = self.pending.range(..until).enumerate();
            all.filter(|(_, p)| if exact { p.key == *key } else { p.is_for(key) })
        };
        let mut open = fits().filter(|(_, p)| p.is_open());
        let (first, enough) = (open.next(), answers == 1 || open.nth(answers - 2).is_some());
        let (at, _) = match first.filter(|_| enough) {
            Some(first) => first,
            None => fits().nth(fits().count().saturating_sub(answers))?,
        };
        // Viewers answer in order.
        self.pending.iter_mut().take(at).for_each(|earlier| earlier.skipped = true);
        self.pending.remove(at)
    }
}

impl Stream {
    /// The answers to image commands that end in `input`. `sent`: how much had gone out
    /// when the byte at this place came.
    fn answers(&mut self, input: &[u8], sent: impl Fn(usize) -> u64) -> Vec<Found> {
        let mut found = Vec::new();
        for (at, &byte) in input.iter().enumerate() {
            if byte == 0x1b && self.parser.state < 2 {
                self.sent = sent(at);
            }
            let Some(sequence) = self.parser.push(byte) else { continue };
            if !self.parser.overflow
                && let Some(key) = answer(&sequence)
            {
                found.push(Found { end: at + 1, len: sequence.len(), key, sent: self.sent });
            }
        }
        found
    }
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
