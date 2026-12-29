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

/// An image command the program gets one answer to.
pub(crate) struct Query {
    pub(super) number: u64,
    /// It has it. A slow viewer keeps this decision until it consumes its own expectation.
    pub(super) replied: AtomicBool,
}

/// An answer that is to come from one viewer.
struct Expected {
    key: Key,
    query: Arc<Query>,
    /// False: this viewer doesn't show images, so its answer is dropped.
    counts: bool,
    /// It may never come, and then must not be taken for a later one.
    optional: bool,
    /// Where the command ends in the viewer's stream.
    end: u64,
}

impl Query {
    pub(super) fn new(number: u64, replied: bool) -> Arc<Self> {
        Arc::new(Self { number, replied: replied.into() })
    }
}

#[derive(Default)]
pub(crate) struct Answers {
    parser: Parser,
    pending: VecDeque<Expected>,
    held: Vec<u8>,
}

impl Answers {
    pub(crate) fn expect(&mut self, asked: &super::Asked, counts: bool, end: u64) {
        self.pending.retain(|p| !(p.optional && p.key.0.iter().all(|id| asked.key.0.contains(id))));
        // A silent viewer must not retain unbounded history.
        if self.pending.len() == 4096 {
            self.pending.pop_front();
        }
        let (key, query, optional) = (asked.key.clone(), asked.query.clone(), asked.optional);
        self.pending.push_back(Expected { key, query, counts, optional, end });
    }

    /// The rest of its stream was dropped, with the commands in it.
    pub(crate) fn forget_after(&mut self, sent: u64) {
        self.pending.retain(|p| p.end <= sent);
    }

    pub(crate) fn expects(&self, number: u64) -> bool {
        self.pending.iter().any(|p| p.counts && p.query.number == number)
    }

    pub(crate) fn input(&mut self, bytes: &[u8], automatic: bool) -> (Vec<u8>, Vec<(usize, u64)>) {
        let mut held = std::mem::take(&mut self.held);
        let prefix = held.len();
        let input = if prefix == 0 {
            bytes
        } else {
            held.extend_from_slice(bytes);
            &held
        };
        let mut output = Vec::with_capacity(input.len());
        let mut answered = Vec::new();
        let mut from = 0;
        for (end, len, expected) in self.matches(bytes) {
            let end = prefix + end;
            if expected.counts && !expected.query.replied.swap(true, Ordering::Relaxed) {
                output.extend_from_slice(&input[from..end]);
                answered.push((output.len(), expected.query.number));
            } else {
                // Legacy DATA can be typing. Its incomplete escapes have already gone through.
                let start = end.checked_sub(len).unwrap_or(end);
                output.extend_from_slice(&input[from..start]);
            }
            from = end;
        }
        let mut end = input.len();
        // Hold only a possible duplicate. A partial reply must be discarded in full.
        if automatic
            && !self.pending.is_empty()
            && let Some(start) = end.checked_sub(self.parser.partial_kitty_len()).filter(|&at| at >= from)
        {
            self.held.extend_from_slice(&input[start..]);
            end = start;
        }
        output.extend_from_slice(&input[from..end]);
        (output, answered)
    }

    #[cfg(test)]
    pub(super) fn feed(&mut self, input: &[u8]) -> Vec<(usize, u64)> {
        self.input(input, false).1
    }

    fn matches(&mut self, input: &[u8]) -> Vec<(usize, usize, Expected)> {
        let mut answered = Vec::new();
        for (at, &byte) in input.iter().enumerate() {
            let Some(sequence) = self.parser.push(byte) else { continue };
            if self.parser.overflow {
                continue;
            }
            let Some(body) =
                sequence.strip_suffix(b"\x1b\\").and_then(|s| s.iter().position(|b| *b == b';').map(|at| &s[at + 1..]))
            else {
                continue;
            };
            let error = body
                .iter()
                .position(|b| *b == b':')
                .is_some_and(|at| at > 1 && body[..at].iter().all(u8::is_ascii_uppercase) && body[0] == b'E');
            if body != b"OK" && !error {
                continue;
            }
            let Some(header) = header(&sequence) else { continue };
            if header.split(|b| *b == b',').any(|f| {
                !matches!(f.first(), Some(b'i' | b'I' | b'p'))
                    && !f.strip_prefix(b"r=").is_some_and(|n| !n.is_empty() && n.iter().all(u8::is_ascii_digit))
            }) {
                continue;
            }
            let Some(key) = key(&sequence) else { continue };
            if let Some(pending) =
                self.pending.iter().position(|expected| expected.key.0.iter().all(|id| key.0.contains(id)))
            {
                answered.push((at + 1, sequence.len(), self.pending.remove(pending).unwrap()));
            }
        }
        answered
    }
}
