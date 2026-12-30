//! Framed mode: `[channel u32 LE][kind u8][len u32 LE][payload]`.
//! Channel 0 carries JSON-RPC messages; attach streams get their own channels.

use std::collections::{BTreeMap, VecDeque};
use tokio::io::{AsyncRead, AsyncReadExt};

pub const HEADER: usize = 9;
pub const MAX_PAYLOAD: usize = 16 << 20;
/// A longer length is no message but a broken stream.
const MAX_SKIPPED: usize = 64 << 20;

/// Payload bytes: JSON-RPC on channel 0, terminal bytes on streams.
pub const DATA: u8 = 0;
/// u32 LE: the receiver consumed this many bytes; the sender may send more.
pub const CREDIT: u8 = 1;
/// The channel is over (JSON reason from the core, empty from a client).
pub const CLOSE: u8 = 2;
/// Viewer → core: u16 LE cols, u16 LE rows.
pub const RESIZE: u8 = 3;
/// Viewer → core: 1 = gained focus, 0 = lost it.
pub const FOCUS: u8 = 4;
/// Viewer → core: JSON display facts (colors, cell size).
pub const FACTS: u8 = 5;
/// Viewer → core: terminal-generated replies, not human activity.
pub const AUTOMATIC_INPUT: u8 = 6;
/// Core → viewer: u16 LE cols, u16 LE rows, flags (bit 0: this viewer leads).
pub const SIZE_CONTROL: u8 = 7;
/// Core → viewer: the next piece of a snapshot. All pieces of one, joined, are
/// its length (u32 LE) and then its bytes. Another frame with output or a size
/// before its end cancels it; CREDIT and REATTACHED do not.
pub const SNAPSHOT: u8 = 8;
/// To a viewer with an `input_id`, and back from it. Core → viewer: a dropped line to the terminal's
/// machine is back. u32 LE, which time this is, and u64 LE, how many bytes of its DATA the program got.
/// Core takes no more until the viewer answers with the same frame.
pub const REATTACHED: u8 = 9;

/// Credit a stream starts with before the viewer acknowledges anything.
pub const WINDOW: usize = 256 * 1024;
/// Output kept for a viewer that stopped reading; past it, it gets a repaint instead.
pub const MAX_PENDING: usize = 4 << 20;
/// Replies kept for a client that stopped reading; past it, it is dropped.
pub const MAX_CONTROL: usize = 64 << 20;
const CHUNK: usize = 16 * 1024;

pub fn encode(channel: u32, kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER + payload.len());
    out.extend_from_slice(&channel.to_le_bytes());
    out.push(kind);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

pub fn decode_header(h: &[u8; HEADER]) -> Result<(u32, u8, usize), String> {
    let channel = u32::from_le_bytes(h[0..4].try_into().unwrap());
    let len = u32::from_le_bytes(h[5..9].try_into().unwrap()) as usize;
    if len > MAX_PAYLOAD {
        return Err(format!("frame of {len} bytes exceeds {MAX_PAYLOAD}"));
    }
    Ok((channel, h[4], len))
}

pub type Frame = (u32, u8, Vec<u8>);

/// Reads one frame; `Ok(None)` on a clean end of stream between frames.
pub async fn read_frame(r: &mut (impl AsyncRead + Unpin)) -> std::io::Result<Option<Frame>> {
    let Some(header) = read_header(r).await? else { return Ok(None) };
    read_payload(r, &header).await.map(Some)
}

/// `read_frame`, but a JSON-RPC message too big for a frame is skipped, and its start returned
/// (`Err`): whoever sent it can hear why, and go on.
pub async fn read_frame_or_start(r: &mut (impl AsyncRead + Unpin)) -> std::io::Result<Option<Result<Frame, Vec<u8>>>> {
    let Some(header) = read_header(r).await? else { return Ok(None) };
    let len = u32::from_le_bytes(header[5..].try_into().unwrap()) as usize;
    if header[..5] != [0, 0, 0, 0, DATA] || len <= MAX_PAYLOAD || len > MAX_SKIPPED {
        return read_payload(r, &header).await.map(|frame| Some(Ok(frame)));
    }
    let mut start = vec![0; 1024];
    r.read_exact(&mut start).await?;
    let rest = (len - start.len()) as u64;
    if tokio::io::copy(&mut r.take(rest), &mut tokio::io::sink()).await? < rest {
        return Err(std::io::ErrorKind::UnexpectedEof.into());
    }
    Ok(Some(Err(start)))
}

async fn read_header(r: &mut (impl AsyncRead + Unpin)) -> std::io::Result<Option<[u8; HEADER]>> {
    let mut header = [0u8; HEADER];
    match r.read_exact(&mut header).await {
        Ok(_) => Ok(Some(header)),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(None),
        Err(e) => Err(e),
    }
}

async fn read_payload(r: &mut (impl AsyncRead + Unpin), header: &[u8; HEADER]) -> std::io::Result<Frame> {
    let (channel, kind, len) = decode_header(header).map_err(std::io::Error::other)?;
    let mut payload = vec![0; len];
    r.read_exact(&mut payload).await?;
    Ok((channel, kind, payload))
}

/// When bytes last came in on the readers it watches.
pub struct Heard {
    since: tokio::time::Instant,
    ms: std::sync::atomic::AtomicU64,
}

impl Default for Heard {
    fn default() -> Heard {
        Heard { since: tokio::time::Instant::now(), ms: Default::default() }
    }
}

impl Heard {
    pub fn watch<'a, R: AsyncRead + Unpin>(&'a self, inner: &'a mut R) -> Watched<'a, R> {
        Watched { inner, heard: self }
    }

    /// Returns once nothing came for `quiet`.
    pub async fn silent_for(&self, quiet: std::time::Duration) {
        loop {
            let ms = self.ms.load(std::sync::atomic::Ordering::Relaxed);
            let until = self.since + std::time::Duration::from_millis(ms) + quiet;
            if tokio::time::Instant::now() >= until {
                return;
            }
            tokio::time::sleep_until(until).await;
        }
    }
}

pub struct Watched<'a, R> {
    inner: &'a mut R,
    heard: &'a Heard,
}

impl<R: AsyncRead + Unpin> AsyncRead for Watched<'_, R> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let polled = std::pin::Pin::new(&mut *self.inner).poll_read(cx, buf);
        if buf.filled().len() > before {
            let ms = self.heard.since.elapsed().as_millis() as u64;
            self.heard.ms.store(ms, std::sync::atomic::Ordering::Relaxed);
        }
        polled
    }
}

/// A framed connection as the rest of the core sees it: queue frames, wake the writer.
#[derive(Default)]
pub struct Conn {
    pub(crate) network: bool,
    pub(crate) peer_id: std::sync::OnceLock<String>,
    outbox: std::sync::Mutex<Outbox>,
    pub wake: tokio::sync::Notify,
    /// It fell too far behind (`MAX_CONTROL`): the connection must end.
    pub overflowed: tokio::sync::Notify,
    next_channel: std::sync::atomic::AtomicU32,
    /// Its reader ended: calls still running for it must not leave state behind.
    pub gone: std::sync::atomic::AtomicBool,
    /// The core leaves: its writer ends once what is queued is out.
    pub last: std::sync::atomic::AtomicBool,
    /// Puts whose begin was read here and hasn't finished: how many such
    /// begins, and whether an abort for it came meanwhile (calls run side by side).
    pub puts_pending: std::sync::Mutex<std::collections::HashMap<String, (usize, bool)>>,
    /// The core ends it: it misbehaved.
    pub end: tokio::sync::Notify,
}

impl Conn {
    pub(crate) fn for_network() -> Self {
        Self { network: true, ..Self::default() }
    }

    pub fn outbox(&self) -> std::sync::MutexGuard<'_, Outbox> {
        self.outbox.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn new_channel(&self) -> u32 {
        self.next_channel.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
    }

    /// Queue frames under the outbox lock, then wake the writer.
    pub fn with(&self, f: impl FnOnce(&mut Outbox)) {
        let mut out = self.outbox();
        f(&mut out);
        if out.overflowed {
            self.overflowed.notify_one();
        }
        drop(out);
        self.wake.notify_one();
    }
}

/// A whole screen among a stream's queued bytes.
struct Paint {
    /// Where the rest of it starts in `pending`, and how long that is.
    at: usize,
    left: usize,
    /// The kind of frame it goes out in.
    kind: u8,
    /// Part of it is out.
    started: bool,
}

#[derive(Default)]
struct Stream {
    pending: VecDeque<u8>,
    /// SIZE_CONTROL payloads, each with how many pending bytes go before it.
    markers: VecDeque<(usize, Vec<u8>)>,
    paints: VecDeque<Paint>,
    paused: bool,
    credit: usize,
    /// How many bytes went out so far, and how many of those the viewer consumed.
    sent: u64,
    consumed: u64,
    /// The last frame was part of a snapshot, which may go on.
    in_snapshot: bool,
    /// Relayed: how much of what the viewer consumes next came from an earlier
    /// attachment, and how much it consumed since that this one hasn't heard of.
    earlier: u64,
    unreported: u64,
    /// The program ended: CLOSE (with this reason) once `pending` is out.
    ending: Option<Vec<u8>>,
    /// This channel is relayed to another core.
    relayed: bool,
    /// The viewer hears how much of its input was passed on (CREDIT).
    confirm: bool,
}

impl Stream {
    /// Queued output of the program: a paint is no backlog, however large.
    fn live(&self) -> usize {
        self.pending.len() - self.paints.iter().map(|p| p.left).sum::<usize>()
    }

    /// Drops what is queued, for a new paint: `size` or else the latest size
    /// stays. So does a paint partly out, or a slow viewer would never get one whole.
    fn drop_backlog(&mut self, size: Option<Vec<u8>>) {
        self.paints.truncate(self.paints.front().is_some_and(|p| p.started).into());
        let kept = self.paints.front().map_or(0, |p| p.left);
        self.pending.truncate(kept);
        let latest = self.markers.pop_back().map(|(_, size)| size);
        self.markers.clear();
        self.markers.extend(size.or(latest).map(|size| (kept, size)));
    }
}

/// What one connection still has to send. Control frames always go first;
/// streams share what's left in turn, each limited by its own credit, so a
/// viewer that stops reading never holds up typing, replies or other viewers.
#[derive(Default)]
pub struct Outbox {
    control: VecDeque<Vec<u8>>,
    control_bytes: usize,
    /// Past `MAX_CONTROL`: everything dropped, nothing more taken or sent.
    overflowed: bool,
    streams: BTreeMap<u32, Stream>,
    turn: u32,
}

impl Outbox {
    pub fn control(&mut self, frame: Vec<u8>) {
        if self.overflowed {
            return;
        }
        self.control_bytes += frame.len();
        if self.control_bytes > MAX_CONTROL {
            *self = Outbox { overflowed: true, ..Outbox::default() };
            return;
        }
        self.control.push_back(frame);
    }

    pub fn open(&mut self, channel: u32) {
        self.streams.insert(channel, Stream { credit: WINDOW, ..Stream::default() });
    }

    pub fn set_relayed(&mut self, channel: u32) {
        if let Some(s) = self.streams.get_mut(&channel) {
            s.relayed = true;
        }
    }

    pub fn confirm_input(&mut self, channel: u32) {
        if let Some(s) = self.streams.get_mut(&channel) {
            s.confirm = true;
        }
    }

    /// The viewer's input was passed on, or needn't be.
    pub fn took(&mut self, channel: u32, bytes: usize) {
        if bytes > 0 && self.streams.get(&channel).is_some_and(|s| s.confirm) {
            self.control(encode(channel, CREDIT, &(bytes as u32).to_le_bytes()));
        }
    }

    pub fn is_relayed(&self, channel: u32) -> bool {
        self.streams.get(&channel).is_some_and(|s| s.relayed)
    }

    /// A relayed channel gets a new attachment there, which paints anew: what the
    /// earlier one left goes, and so does its half-sent snapshot.
    pub fn reattached(&mut self, channel: u32) {
        let Some(s) = self.streams.get_mut(&channel).filter(|s| s.relayed) else { return };
        s.pending.clear();
        s.markers.clear();
        s.paints.clear();
        s.earlier = s.sent.saturating_sub(s.consumed);
        s.unreported = 0;
        if s.in_snapshot {
            self.paint(channel, DATA, b"");
        }
    }

    /// What the viewer consumed of the present attachment's bytes since the last call.
    pub fn take_unreported(&mut self, channel: u32) -> u64 {
        self.streams.get_mut(&channel).map_or(0, |s| std::mem::take(&mut s.unreported))
    }

    /// Attach output must wait until the reply installs the receiver's channel mapping.
    pub fn open_paused(&mut self, channel: u32) {
        self.open(channel);
        self.streams.get_mut(&channel).unwrap().paused = true;
    }

    pub fn resume(&mut self, channel: u32) {
        if let Some(s) = self.streams.get_mut(&channel) {
            s.paused = false;
        }
    }

    /// Makes room for a paint, whose grid is `size`.
    pub fn drop_backlog(&mut self, channel: u32, size: Option<Vec<u8>>) {
        if let Some(s) = self.streams.get_mut(&channel) {
            s.drop_backlog(size);
        }
    }

    /// Queues a paint, or a piece of one, whatever its size. Empty DATA cancels a
    /// snapshot, before the next bytes.
    pub fn paint(&mut self, channel: u32, kind: u8, bytes: &[u8]) {
        if let Some(s) = self.streams.get_mut(&channel).filter(|_| kind == DATA || !bytes.is_empty()) {
            s.paints.push_back(Paint { at: s.pending.len(), left: bytes.len(), kind, started: false });
            s.pending.extend(bytes);
        }
    }

    /// Keep the marker at its DATA boundary, including on relayed streams
    /// whose bytes are already charged against upstream credit.
    pub fn size_marker(&mut self, channel: u32, size: &[u8]) {
        if let Some(s) = self.streams.get_mut(&channel) {
            s.markers.push_back((s.pending.len(), size.to_vec()));
        }
    }

    /// Ends a stream now (the viewer detached): whatever is queued is dropped.
    pub fn close(&mut self, channel: u32, reason: &[u8]) {
        self.streams.remove(&channel);
        self.control(encode(channel, CLOSE, reason));
    }

    /// Ends a stream once its queued output is delivered (the program ended:
    /// its last screen is what the viewer most wants to see).
    pub fn finish(&mut self, channel: u32, reason: &[u8]) {
        match self.streams.get_mut(&channel) {
            Some(s) => {
                s.relayed = false;
                s.ending = Some(reason.to_vec());
            }
            None => self.control(encode(channel, CLOSE, reason)),
        }
    }

    /// Queues stream output. Returns false (and drops the backlog) when the
    /// viewer is too far behind: the caller replaces it with a repaint.
    pub fn data(&mut self, channel: u32, bytes: &[u8]) -> bool {
        let Some(s) = self.streams.get_mut(&channel) else { return true };
        if s.live() + bytes.len() > MAX_PENDING {
            s.drop_backlog(None);
            return false;
        }
        s.pending.extend(bytes);
        true
    }

    /// `data` for a stream of whole lines (events): too far behind, it keeps
    /// the rest of a line whose start may be out already, so what replaces
    /// the backlog starts on a line of its own.
    pub fn data_lines(&mut self, channel: u32, bytes: &[u8]) -> bool {
        let Some(s) = self.streams.get_mut(&channel) else { return true };
        if s.pending.len() + bytes.len() > MAX_PENDING {
            let rest = s.pending.iter().position(|b| *b == b'\n').map_or(s.pending.len(), |at| at + 1);
            s.pending.truncate(rest);
            return false;
        }
        s.pending.extend(bytes);
        true
    }

    pub fn queued(&self, channel: u32) -> usize {
        self.streams.get(&channel).map_or(0, |s| s.pending.len())
    }

    /// How many bytes of a stream are out, and how many with those queued.
    pub fn position(&self, channel: u32) -> (u64, u64) {
        self.streams.get(&channel).map_or((0, 0), |s| (s.sent, s.sent + s.pending.len() as u64))
    }

    pub fn credit(&mut self, channel: u32, bytes: usize) {
        if let Some(s) = self.streams.get_mut(&channel) {
            s.credit = s.credit.saturating_add(bytes);
            let bytes = bytes as u64;
            s.consumed = s.consumed.saturating_add(bytes);
            let earlier = s.earlier.min(bytes);
            s.earlier -= earlier;
            s.unreported = s.unreported.saturating_add(bytes - earlier);
        }
    }

    pub fn next_frame(&mut self) -> Option<Vec<u8>> {
        if let Some(frame) = self.control.pop_front() {
            self.control_bytes -= frame.len();
            return Some(frame);
        }
        if let Some((&channel, _)) = self
            .streams
            .iter()
            .find(|(_, s)| !s.paused && s.ending.is_some() && s.pending.is_empty() && s.markers.is_empty())
        {
            let reason = self.streams.remove(&channel).and_then(|s| s.ending).unwrap_or_default();
            return Some(encode(channel, CLOSE, &reason));
        }
        let ready: Vec<u32> = self
            .streams
            .iter()
            .filter(|(_, s)| {
                !s.paused
                    && ((s.credit > 0 && !s.pending.is_empty()) || s.markers.front().is_some_and(|(at, _)| *at == 0))
            })
            .map(|(ch, _)| *ch)
            .collect();
        let channel = *ready.iter().find(|ch| **ch > self.turn).or(ready.first())?;
        self.turn = channel;
        let s = self.streams.get_mut(&channel).expect("ready stream");
        if s.markers.front().is_some_and(|(at, _)| *at == 0) {
            let (_, size) = s.markers.pop_front().unwrap();
            s.in_snapshot = false;
            return Some(encode(channel, SIZE_CONTROL, &size));
        }
        let boundary = s.markers.front().map_or(usize::MAX, |(at, _)| *at);
        let mut n = s.pending.len().min(s.credit).min(CHUNK).min(boundary);
        let mut kind = DATA;
        if let Some(paint) = s.paints.front_mut() {
            if paint.at == 0 {
                n = n.min(paint.left);
                kind = paint.kind;
                paint.left -= n;
                paint.started = true;
            } else {
                n = n.min(paint.at);
            }
        }
        s.paints.pop_front_if(|p| p.left == 0);
        for at in s.markers.iter_mut().map(|(at, _)| at).chain(s.paints.iter_mut().map(|p| &mut p.at)) {
            *at = at.saturating_sub(n);
        }
        s.credit -= n;
        s.sent += n as u64;
        s.in_snapshot = kind == SNAPSHOT;
        let chunk: Vec<u8> = s.pending.drain(..n).collect();
        Some(encode(channel, kind, &chunk))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repaint_replaces_stalled_output_and_an_overflow_keeps_the_latest_grid() {
        let mut out = Outbox::default();
        out.open(1);
        out.data(1, &vec![b'a'; WINDOW + 10]);
        while out.next_frame().is_some() {}
        out.drop_backlog(1, Some(vec![90, 0, 30, 0, 1]));
        out.data(1, b"\x18paint");
        let size = out.next_frame().unwrap();
        assert_eq!((size[4], &size[HEADER..]), (SIZE_CONTROL, &[90, 0, 30, 0, 1][..]), "a grid needs no credit");
        assert!(out.next_frame().is_none(), "its paint does");
        out.size_marker(1, &[100, 0, 40, 0, 1]);
        assert!(!out.data(1, &vec![0; MAX_PENDING + 1]));
        out.data(1, b"\x18latest");
        assert_eq!(&out.next_frame().unwrap()[HEADER..], &[100, 0, 40, 0, 1]);
        assert!(out.next_frame().is_none());
        out.credit(1, 100);
        assert_eq!(&out.next_frame().unwrap()[HEADER..], b"\x18latest");
        assert!(out.next_frame().is_none());
    }

    #[test]
    fn a_snapshot_is_no_backlog_and_one_partly_sent_is_finished_before_the_next() {
        let mut out = Outbox::default();
        out.open(1);
        let queue = |out: &mut Outbox, size: u8, byte: u8| {
            out.drop_backlog(1, Some(vec![size]));
            out.paint(1, SNAPSHOT, &vec![byte; MAX_PENDING + 1]);
            out.paint(1, DATA, b"state");
        };
        let sent = |out: &mut Outbox| {
            let mut runs: Vec<(u8, u8, usize)> = Vec::new();
            while let Some(frame) = out.next_frame() {
                let (kind, byte, len) = (frame[4], frame[HEADER], frame.len() - HEADER);
                match runs.last_mut().filter(|(k, b, _)| (*k, *b) == (kind, byte)) {
                    Some(run) => run.2 += len,
                    None => runs.push((kind, byte, len)),
                }
            }
            runs
        };
        queue(&mut out, 80, b'a');
        assert!(out.data(1, &vec![b'x'; MAX_PENDING]), "a paint does not count");
        assert_eq!(sent(&mut out), [(SIZE_CONTROL, 80, 1), (SNAPSHOT, b'a', WINDOW)]);
        // Behind twice while the first is on its way: it is finished, the second is replaced.
        assert!(!out.data(1, b"x"));
        queue(&mut out, 90, b'b');
        assert!(out.data(1, &vec![b'y'; MAX_PENDING]) && !out.data(1, b"y"));
        queue(&mut out, 100, b'c');
        assert!(out.data(1, b"zz"));
        out.credit(1, MAX_PENDING * 4);
        assert_eq!(
            sent(&mut out),
            [
                (SNAPSHOT, b'a', MAX_PENDING + 1 - WINDOW),
                (SIZE_CONTROL, 100, 1),
                (SNAPSHOT, b'c', MAX_PENDING + 1),
                (DATA, b's', 5),
                (DATA, b'z', 2),
            ]
        );
    }

    #[test]
    fn a_relayed_snapshot_can_be_cancelled_between_two() {
        let mut out = Outbox::default();
        out.open(1);
        out.set_relayed(1);
        out.paint(1, SNAPSHOT, b"half");
        out.paint(1, DATA, b""); // as it came
        out.paint(1, SNAPSHOT, b"whole");
        let mut sent =
            || std::iter::from_fn(|| out.next_frame()).map(|f| (f[4], f[HEADER..].to_vec())).collect::<Vec<_>>();
        assert_eq!(sent(), [(SNAPSHOT, b"half".to_vec()), (DATA, vec![]), (SNAPSHOT, b"whole".to_vec())]);
    }

    #[test]
    fn size_control_keeps_transitions_between_data_and_sends_on_silence() {
        let mut out = Outbox::default();
        out.open(1);
        out.data(1, b"old");
        out.size_marker(1, &[80, 0, 24, 0, 1]);
        out.data(1, b"new");
        out.size_marker(1, &[80, 0, 24, 0, 0]);
        out.finish(1, b"");
        for (kind, payload) in [
            (DATA, &b"old"[..]),
            (SIZE_CONTROL, &[80, 0, 24, 0, 1][..]),
            (DATA, &b"new"[..]),
            (SIZE_CONTROL, &[80, 0, 24, 0, 0][..]),
            (CLOSE, &[][..]),
        ] {
            let frame = out.next_frame().unwrap();
            assert_eq!((frame[4], &frame[HEADER..]), (kind, payload));
        }
    }

    #[test]
    fn a_relay_keeps_charged_bytes_before_their_resize_boundary() {
        let mut out = Outbox::default();
        out.open(1);
        out.data(1, &vec![b'a'; WINDOW + 10]);
        while out.next_frame().is_some() {}
        out.size_marker(1, &[90, 0, 30, 0, 0]);
        out.data(1, b"paint");
        assert_eq!(out.queued(1), 15, "upstream bytes must not lose their eventual CREDIT");
        assert!(out.next_frame().is_none());
        out.credit(1, 15);
        assert_eq!(&out.next_frame().unwrap()[HEADER..], &[b'a'; 10]);
        assert_eq!(out.next_frame().unwrap()[4], SIZE_CONTROL);
        assert_eq!(&out.next_frame().unwrap()[HEADER..], b"paint");
        assert!(out.next_frame().is_none());
    }

    #[test]
    fn attach_stream_waits_for_its_reply_before_announcing_the_grid() {
        let mut out = Outbox::default();
        out.open_paused(1);
        out.size_marker(1, &[80, 0, 24, 0, 1]);
        out.data(1, b"paint");
        assert!(out.next_frame().is_none());
        out.control(encode(0, DATA, b"attach reply"));
        out.resume(1);
        assert_eq!(&out.next_frame().unwrap()[HEADER..], b"attach reply");
        assert_eq!(out.next_frame().unwrap()[4], SIZE_CONTROL);
        assert_eq!(out.next_frame().unwrap()[4], DATA);
    }

    #[test]
    fn round_trips_and_rejects_oversized_frames() {
        let frame = encode(7, DATA, b"hi");
        let (channel, kind, len) = decode_header(frame[..HEADER].try_into().unwrap()).unwrap();
        assert_eq!((channel, kind, len, &frame[HEADER..]), (7, DATA, 2, &b"hi"[..]));

        let mut huge = [0u8; HEADER];
        huge[5..9].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode_header(&huge).is_err());
    }

    #[test]
    fn replies_past_the_cap_drop_everything_and_take_nothing_more() {
        let mut out = Outbox::default();
        out.control(vec![0; MAX_CONTROL / 2]);
        assert!(out.next_frame().is_some(), "what is sent stops counting");
        out.control(vec![0; MAX_CONTROL / 2]);
        out.control(vec![0; MAX_CONTROL / 2]);
        assert!(!out.overflowed);
        out.control(vec![0; 1]);
        out.control(vec![0; 1]);
        assert!(out.overflowed && out.next_frame().is_none());
    }

    #[test]
    fn a_program_that_ends_still_delivers_its_last_output_first() {
        let mut out = Outbox::default();
        out.open(1);
        assert!(out.data(1, &vec![b'a'; WINDOW]));
        assert!(out.data(1, b"FINAL"));
        out.finish(1, b"{}");
        let kinds = |out: &mut Outbox| {
            std::iter::from_fn(|| out.next_frame()).map(|f| (f[4], f.len() - HEADER)).collect::<Vec<_>>()
        };
        let first = kinds(&mut out);
        assert!(first.iter().all(|(kind, _)| *kind == DATA), "no CLOSE while output waits for credit");
        out.credit(1, 5);
        let rest = kinds(&mut out);
        assert_eq!(rest, [(DATA, 5), (CLOSE, 2)], "the last output, then the end");
    }

    #[test]
    fn a_line_stream_that_falls_behind_still_delivers_whole_lines() {
        let mut out = Outbox::default();
        out.open(1);
        let line = [vec![b'x'; 99], b"\n".to_vec()].concat();
        let mut overflowed = false;
        let mut sent = Vec::new();
        for _ in 0..MAX_PENDING / line.len() + 10_000 {
            if !out.data_lines(1, &line) {
                overflowed = out.data(1, b"MISSED\n");
                break;
            }
            while let Some(f) = out.next_frame() {
                sent.extend(&f[HEADER..]); // the window, ending mid-line
            }
        }
        assert!(overflowed);
        out.credit(1, usize::MAX / 2);
        while let Some(f) = out.next_frame() {
            sent.extend(&f[HEADER..]);
        }
        let text = String::from_utf8(sent).unwrap();
        assert!(text.ends_with("MISSED\n"));
        assert!(text.lines().all(|l| l == "MISSED" || l.len() == 99), "a line was cut");
    }

    #[test]
    fn a_stalled_stream_never_blocks_control_or_other_streams() {
        let mut out = Outbox::default();
        out.open(1);
        out.open(2);
        assert!(out.data(1, &vec![b'a'; WINDOW * 2]));
        // Drain stream 1's whole window: it's now stalled waiting for credit.
        let mut sent = 0;
        while let Some(f) = out.next_frame() {
            sent += f.len() - HEADER;
        }
        assert_eq!(sent, WINDOW);

        out.control(encode(0, DATA, b"reply"));
        assert!(out.data(2, b"other viewer"));
        assert_eq!(&out.next_frame().unwrap()[HEADER..], b"reply");
        assert_eq!(&out.next_frame().unwrap()[HEADER..], b"other viewer");
        assert!(out.next_frame().is_none());

        // Streams take turns rather than one starving the other.
        out.credit(1, 100);
        assert!(out.data(2, b"more"));
        let first = out.next_frame().unwrap();
        let second = out.next_frame().unwrap();
        assert_ne!(first[..4], second[..4]);

        // Too far behind: the backlog is dropped so the caller can repaint.
        assert!(!out.data(1, &vec![b'b'; MAX_PENDING]));
    }
}
