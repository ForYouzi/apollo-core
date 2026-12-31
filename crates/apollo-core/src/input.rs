//! Input from agents: one queue per terminal, so send, keys and interrupt
//! never interleave with each other, and never with a person typing.

use crate::holder_proto as proto;
use crate::rpc::RpcError;
use crate::runtime::{Core, State};
use crate::terminals::Terminal;
use crate::wire::Conn;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

/// Pause between the paste and Enter, so the program sees them apart.
pub const PASTE_GAP: Duration = Duration::from_millis(200);
/// Pause between keys, so ESC then x isn't read as alt+x.
const KEY_GAP: Duration = Duration::from_millis(30);
/// A program whose output stopped this long ago has finished drawing (`ready: quiet`).
pub const OUTPUT_SETTLE: Duration = Duration::from_millis(800);
/// How long after start an agent may still be setting itself up.
const STARTUP_MS: u64 = 10_000;
/// The longest a send waits for a starting agent to settle.
const SETTLE_MAX: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
enum ReplyKind {
    StOnly,
    OscStart,
    OscCode,
    OscBody,
}

struct ReplyStart {
    kind: ReplyKind,
    draft: usize,
    draft_ended: bool,
}

/// A person's typing, as it affects agent input to one terminal.
#[derive(Default)]
pub struct Gate {
    last_human: Option<Instant>,
    /// An agent's input is going in right now: viewer input waits.
    busy: bool,
    held: Vec<u8>,
    /// Whose that is, by how much.
    pub(crate) held_of: Vec<crate::runtime::Receipt>,
    held_human: bool,
    held_reply: bool,
    draft: usize,
    /// How much of the draft was there before the agent's input.
    draft_before: usize,
    pasting: bool,
    sequence: Vec<u8>,
    /// `last_human` and `held_human` before that began: a report of the mouse puts them back.
    before: Option<(Option<Instant>, bool)>,
    draft_ended: bool,
    // A reply can undo provisional typing only within one viewer stream.
    // The reply and its source expire when the core restarts.
    reply: Option<ReplyStart>,
    viewer: Option<(Weak<Conn>, u32)>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct SavedGate {
    last_human_ms: u64,
    #[serde(default)]
    held: Vec<u8>,
    #[serde(default)]
    held_of: Vec<(String, u64)>,
    #[serde(default)]
    held_human: bool,
    draft: usize,
    pasting: bool,
    sequence: Vec<u8>,
    draft_ended: bool,
}

impl Gate {
    pub fn snapshot(&self) -> Option<SavedGate> {
        if self.last_human.is_none() && self.held.is_empty() {
            return None;
        }
        Some(SavedGate {
            last_human_ms: self.last_human.map_or(0, |at| {
                let elapsed = at.elapsed().as_millis().min(u64::MAX as u128) as u64;
                crate::runtime::now_ms().saturating_sub(elapsed)
            }),
            held: self.held.clone(),
            held_of: self.held_of.iter().filter_map(|of| Some((of.input.clone()?, of.bytes))).collect(),
            held_human: self.held_human,
            draft: self.draft,
            pasting: self.pasting,
            sequence: self.sequence.clone(),
            draft_ended: self.draft_ended,
        })
    }

    pub fn restore(saved: SavedGate) -> Self {
        let elapsed = Duration::from_millis(crate::runtime::now_ms().saturating_sub(saved.last_human_ms));
        Self {
            last_human: Instant::now().checked_sub(elapsed),
            held: saved.held,
            held_of: saved
                .held_of
                .into_iter()
                .map(|(input, bytes)| crate::runtime::Receipt::counted(input, bytes))
                .collect(),
            held_human: saved.held_human,
            draft: saved.draft,
            pasting: saved.pasting,
            sequence: saved.sequence,
            draft_ended: saved.draft_ended,
            ..Self::default()
        }
    }

    /// Submitting input also waits for the draft, bounded since the last human key.
    fn wait(&self, quiet: Duration, submits: bool, draft: Duration) -> Duration {
        let Some(at) = self.last_human else { return Duration::ZERO };
        if submits && self.draft_ended {
            return PASTE_GAP.saturating_sub(at.elapsed());
        }
        let hold = if submits && self.draft > 0 { quiet.max(draft) } else { quiet };
        hold.saturating_sub(at.elapsed())
    }

    fn key(&mut self, code: u32, modifiers: u32) {
        self.draft_ended = false;
        let modifiers = modifiers.saturating_sub(1) & !0xc0;
        match (code, modifiers + 1) {
            (13 | 3 | 21, 1) | (99 | 117, 5) => {
                self.draft = 0;
                self.draft_before = 0;
                self.draft_ended = true;
            }
            (8 | 127, 1) => self.draft = self.draft.saturating_sub(1),
            (32..=0x10ffff, 1 | 2)
                if char::from_u32(code).is_some_and(|c| !c.is_control()) && !(57344..=63743).contains(&code) =>
            {
                self.draft = self.draft.saturating_add(1);
            }
            _ => {}
        }
    }

    /// Common CSI-u and Win32 press forms; other terminal sequences type no text.
    fn escape(&mut self) {
        let seq = &self.sequence;
        if reports(seq) {
            if let Some((human, held)) = self.before.take() {
                self.last_human = human;
                self.held_human &= held;
            }
            return;
        } else if seq == b"\x1b[200~" {
            self.pasting = true;
        } else if seq.starts_with(b"\x1b[") && seq.ends_with(b"_") {
            let Ok(body) = std::str::from_utf8(&seq[2..seq.len() - 1]) else { return };
            // Omitted fields default to zero, the repeat count to one.
            let mut params = [0, 0, 0, 0, 0, 1];
            let mut fields = body.split(';');
            for (param, field) in params.iter_mut().zip(&mut fields) {
                if !field.is_empty() {
                    let Ok(value) = field.parse::<u32>() else { return };
                    *param = value;
                }
            }
            if fields.next().is_some() {
                return;
            }
            let [_, _, code, down, control, repeat] = &params;
            if *down == 0 || *repeat == 0 || (0xdc00..=0xdfff).contains(code) {
                return;
            }
            // UnicodeChar can be a UTF-16 pair: count its leading event once.
            let code = if (0xd800..=0xdbff).contains(code) { 0xfffd } else { *code };
            // AltGr arrives as Ctrl+Alt with the character it typed.
            let altgr = control & 3 != 0 && control & 12 != 0 && code >= 32;
            let modifiers = if altgr {
                1
            } else {
                1 + u32::from(control & 16 != 0)
                    + 2 * u32::from(control & 3 != 0)
                    + 4 * u32::from(control & 12 != 0 && !matches!(code, 3 | 21))
            };
            let before = self.draft;
            self.key(code, modifiers);
            let repeats = (*repeat - 1) as usize;
            if self.draft > before {
                self.draft = self.draft.saturating_add(repeats);
            } else if self.draft < before && !self.draft_ended {
                self.draft = self.draft.saturating_sub(repeats);
            }
            return;
        } else if seq.starts_with(b"\x1b[") && seq.ends_with(b"u") {
            let Ok(body) = std::str::from_utf8(&seq[2..seq.len() - 1]) else { return };
            let mut params = body.split(';');
            let code = params.next().and_then(|p| p.split(':').next()?.parse::<u32>().ok());
            let mut mods = params.next().unwrap_or("").split(':');
            let modifiers = mods.next().filter(|s| !s.is_empty()).unwrap_or("1").parse::<u32>().ok();
            let event = mods.next().unwrap_or("1");
            // Releases do not type another character.
            if event == "3" {
                return;
            }
            if let (Some(code), Some(modifiers)) = (code, modifiers) {
                self.key(code, modifiers);
            }
            return;
        }
        self.draft_ended = false;
    }

    fn track(&mut self, bytes: &[u8], viewer: Option<(&Arc<Conn>, u32)>) {
        let same_viewer = match (&self.viewer, viewer) {
            (None, None) => true,
            (Some((last, old)), Some((conn, channel))) => *old == channel && last.as_ptr() == Arc::as_ptr(conn),
            _ => false,
        };
        if !same_viewer {
            self.reply = None;
            self.before = None;
            self.viewer = viewer.map(|(conn, channel)| (Arc::downgrade(conn), channel));
        }

        let now = Some(Instant::now());
        for (index, &b) in bytes.iter().enumerate() {
            if b == 0x1b && !self.pasting && matches!(self.sequence.as_slice(), [] | [0x1b]) {
                self.before = Some((self.last_human, self.held_human));
            }
            self.last_human = now;
            self.held_human |= self.busy;
            if let Some(reply) = &mut self.reply {
                let after_esc = self.sequence == b"\x1b";
                match (reply.kind, after_esc, b) {
                    (ReplyKind::OscStart | ReplyKind::OscCode, _, b'0'..=b'9') => reply.kind = ReplyKind::OscCode,
                    (ReplyKind::OscCode, _, b';') => reply.kind = ReplyKind::OscBody,
                    (ReplyKind::OscStart | ReplyKind::OscCode, _, _) => self.reply = None,
                    (_, true, b'\\') | (ReplyKind::OscBody, false, 0x07) => {
                        self.draft = reply.draft;
                        self.draft_ended = reply.draft_ended;
                        self.sequence.clear();
                        self.reply = None;
                        continue;
                    }
                    (_, true, _) => self.reply = None,
                    (_, false, 0x1b) => {}
                    (_, false, b) if b.is_ascii_control() => self.reply = None,
                    _ => {}
                }
            }
            if self.pasting {
                if b == 0x1b || !self.sequence.is_empty() {
                    self.sequence.push(b);
                    if self.sequence == b"\x1b[201~" {
                        self.pasting = false;
                        self.sequence.clear();
                    } else if !b"\x1b[201~".starts_with(&self.sequence) {
                        let restart = b == 0x1b;
                        self.draft = self.draft.saturating_add(
                            self.sequence.iter().filter(|b| **b & 0xc0 != 0x80).count() - usize::from(restart),
                        );
                        self.sequence.clear();
                        if restart {
                            self.sequence.push(b);
                        }
                    }
                } else if b & 0xc0 != 0x80 {
                    self.draft = self.draft.saturating_add(1);
                }
                self.draft_ended = false;
            } else if self.sequence == b"\x1b" && (b == 0x1b || (index == 0 && (b < 0x20 || b == 0x7f))) {
                self.sequence.clear();
                if b == 0x1b {
                    self.sequence.push(b);
                    self.draft_ended = false;
                } else {
                    self.key(b.into(), 1);
                }
            } else if b == 0x1b || !self.sequence.is_empty() {
                self.sequence.push(b);
                let seq = &self.sequence;
                let complete = match seq.as_slice() {
                    [0x1b] | [0x1b, b'[' | b'O'] => false,
                    [0x1b, opener @ (b'P' | b'X' | b']' | b'^' | b'_')] if index != 0 || same_viewer => {
                        // A legacy Alt key sends the same two bytes. Count
                        // subsequent keys normally until a terminator
                        // completes the sequence.
                        self.reply = Some(ReplyStart {
                            kind: if *opener == b']' { ReplyKind::OscStart } else { ReplyKind::StOnly },
                            draft: self.draft,
                            draft_ended: self.draft_ended,
                        });
                        true
                    }
                    [0x1b, b'[', b'M', ..] => seq.len() >= 6, // X10 mouse coordinates
                    [0x1b, b'[', ..] => (0x40..=0x7e).contains(&b),
                    _ => true,
                };
                if complete || self.sequence.len() >= 128 {
                    self.escape();
                    self.sequence.clear();
                }
            } else if b < 0x80 {
                self.key(b.into(), 1);
            } else if b & 0xc0 != 0x80 {
                self.draft_ended = false;
                self.draft = self.draft.saturating_add(1);
            }
        }
    }
    /// A person pressed keys while an agent's input was going in.
    /// Whether viewer input waits now; then `of` tells whose it is.
    pub(crate) fn holds(&mut self, of: &mut Vec<crate::runtime::Receipt>) -> bool {
        if self.busy {
            self.held_of.append(of);
        }
        self.busy
    }

    /// How much of what waits here a viewer typed.
    pub(crate) fn held_for(&self, input: &str) -> u64 {
        self.held_of.iter().filter(|of| of.input.as_deref() == Some(input)).map(|of| of.bytes).sum()
    }

    pub fn has_held(&self) -> bool {
        self.held_human
    }

    /// Starts or ends an agent's input; ending returns the viewer bytes held meanwhile.
    pub fn set_busy(&mut self, busy: bool) -> Vec<u8> {
        self.busy = busy;
        if busy {
            self.draft_before = self.draft;
            Vec::new()
        } else {
            self.held_human = false;
            self.held_reply = false;
            std::mem::take(&mut self.held)
        }
    }

    /// An Enter of the agent went in and took the draft along, but not what is held for after it.
    pub(crate) fn submitted(&mut self) {
        self.draft = self.draft.saturating_sub(std::mem::take(&mut self.draft_before));
        self.draft_ended |= !self.held_human;
        self.reply = self.reply.take().filter(|_| self.held_human);
    }

    /// Viewer bytes: straight through, or held while an agent types.
    /// Only human input resets the quiet period.
    pub fn viewer(&mut self, bytes: &[u8], human: bool) -> Vec<u8> {
        self.viewer_from(bytes, human, None)
    }

    pub(crate) fn has_queued_reply(&self) -> bool {
        self.held_reply
    }

    /// The program is gone: nothing held for it may reach the next one, which has no draft of a person either.
    pub(crate) fn forget_held(&mut self) {
        *self = Gate { busy: self.busy, ..Gate::default() };
    }

    /// An answer about an image, DA1 or `0n`: what programs read in order.
    pub(crate) fn reply(&mut self, bytes: &[u8]) -> Vec<u8> {
        if bytes.is_empty() {
            return Vec::new();
        }
        self.held_reply |= self.busy;
        self.viewer(bytes, false)
    }

    pub(crate) fn viewer_from(&mut self, bytes: &[u8], human: bool, viewer: Option<(&Arc<Conn>, u32)>) -> Vec<u8> {
        if human {
            self.track(bytes, viewer);
        }
        if self.busy {
            self.held.extend_from_slice(bytes);
            Vec::new()
        } else {
            bytes.to_vec()
        }
    }
}

/// Whether this is a report of the mouse (SGR, X10, urxvt) or of the focus, which programs ask for. Nobody
/// types with it: a pointer that moves over an agent would hold every message to it.
fn reports(sequence: &[u8]) -> bool {
    let (sgr, body) = match sequence {
        b"\x1b[I" | b"\x1b[O" | [0x1b, b'[', b'M', _, _, _] => return true,
        [0x1b, b'[', b'<', body @ .., b'M' | b'm'] => (true, body),
        [0x1b, b'[', body @ .., b'M'] => (false, body),
        _ => return false,
    };
    let numbers: Option<Vec<u32>> =
        std::str::from_utf8(body).ok().and_then(|body| body.split(';').map(|n| n.parse().ok()).collect());
    // Keys have two numbers at most, and urxvt adds 32 to its button.
    numbers.is_some_and(|n| n.len() == 3 && (sgr || n[0] >= 32))
}

pub enum Step {
    FirstTask(Vec<u8>),
    Write(Vec<u8>),
    /// The Enter after a text: only where that went.
    Submit(Vec<u8>),
    Pause(Duration),
    EndDraft(Vec<u8>),
}

pub(crate) fn env_ms(var: &str, default: u64) -> Duration {
    Duration::from_millis(std::env::var(var).ok().and_then(|v| v.parse().ok()).unwrap_or(default))
}

/// How long a person must have stopped typing before an agent's send goes in.
pub fn quiet() -> Duration {
    env_ms("APC_QUIET_MS", 3000)
}

pub(crate) fn default_draft_timeout() -> Duration {
    env_ms("APC_DRAFT_MS", 60_000)
}

pub(crate) fn draft_timeout(config: &std::path::Path) -> Duration {
    crate::config::delivery(config).draft_wait.unwrap_or_else(default_draft_timeout)
}

/// How long `send` watches for the program to start working.
fn started_window() -> Duration {
    env_ms("APC_STARTED_MS", 5000)
}

fn working(t: &Terminal) -> bool {
    t.status.as_ref().is_some_and(|s| s.state == "working")
}

fn state_word(t: &Terminal) -> Option<String> {
    crate::status::state(t).map(String::from)
}

/// A suspended agent's status is a memory: what is typed for it now, its shell gets.
fn check_running(t: &Terminal) -> Result<(), RpcError> {
    if t.suspended && crate::status::stands(t) {
        let message = format!("{} is suspended: its shell would get this", t.called());
        return Err(RpcError::new("refused", message, "nothing was typed; a person can bring it back with fg"));
    }
    Ok(())
}

/// Whether the program a text is meant for (its process group) still has the terminal. The program
/// of the terminal itself is no shell when it is in front: then it is the one that ran the other.
fn has_terminal(t: &Terminal, group: i32) -> bool {
    !t.suspended && (t.front == Some(group) || (t.front.is_some() && t.front == t.pid.map(|pid| pid as i32)))
}

/// No line may be longer than the program can read: it would lose its end, or never get one.
pub(crate) fn check_lines(t: &Terminal, text: &[u8]) -> Result<(), RpcError> {
    let longest = text.split(|b| matches!(b, b'\n' | b'\r')).map(<[u8]>::len).max().unwrap_or(0);
    // Below the smallest limit of any system there is no need to look.
    let looks = longest > 1023 && t.is_live();
    let Some(limit) = t.pid.filter(|_| looks).and_then(crate::platform::line_limit).filter(|limit| longest > *limit)
    else {
        return Ok(());
    };
    let message = format!("the program in {} reads lines of at most {limit} bytes, one has {longest}", t.called());
    Err(RpcError::new("refused", message, "nothing was typed; send shorter lines, or put it into a file"))
}

/// Whether the Enter may follow a text that went to the program `pid`, meant for `group` in it.
/// One that ended since is no error: it had the text.
fn check_submit(st: &State, id: u32, pid: Option<u32>, group: Option<i32>) -> Result<(), RpcError> {
    let Some(t) = st.reg.terminals.get(&id) else { return Ok(()) };
    let lost = match t.is_live() {
        true => st.link(id).is_none() || (pid.is_some() && t.pid != pid),
        false => t.reason.as_deref() == Some("holder_lost"),
    };
    let (kind, what) = if lost {
        ("unavailable", "lost its holder")
    } else if group.is_none_or(|group| !t.is_live() || has_terminal(t, group)) {
        return Ok(());
    } else if t.suspended {
        ("refused", "was suspended")
    } else {
        ("refused", "ended or lost the terminal to another program")
    };
    let message = format!("{} {what} as the text went in: Enter was not pressed", t.called());
    let hint = format!("the text can stand unsent in its input or at its shell's prompt: apc read {}", t.address);
    Err(RpcError::new(kind, message, hint))
}

/// Whose a text is.
#[derive(Clone, Copy)]
pub enum To {
    /// Whatever is in front.
    Anyone,
    /// An agent, never the shell that holds it suspended; its process group when the call came in,
    /// if it had a status then.
    Agent(Option<i32>),
}

impl To {
    fn meant(self) -> Option<i32> {
        if let To::Agent(group) = self { group } else { None }
    }
}

/// Whether these keys leave the input line empty (Enter, ctrl+c).
pub(crate) fn ends_draft(bytes: &[u8]) -> bool {
    let mut keys = Gate::default();
    keys.track(bytes, None);
    keys.draft_ended
}

/// A paste the way a terminal sends one: bracketed when the program asked.
pub fn paste(bracketed: bool, text: &str) -> Vec<u8> {
    let text = text.replace("\x1b[201~", "");
    if bracketed { format!("\x1b[200~{text}\x1b[201~").into_bytes() } else { text.into_bytes() }
}

pub struct Sent {
    pub status: Option<String>,
    pub turn: u64,
    /// Whether it went `working` soon after; None when it never reports status.
    pub started: Option<bool>,
    /// The agent there is suspended: its shell got the text.
    pub to_shell: bool,
}

pub enum Interrupted {
    Stopped,
    Exited,
    StillWorking,
    Unknown,
}

/// Ensures `gate.busy` is always cleared and held viewer bytes are flushed even if
/// `type_in` is cancelled mid-`Step::Pause`.
struct BusyGuard<'a> {
    core: &'a Core,
    id: u32,
}

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        let mut st = self.core.lock();
        st.release(self.id);
    }
}

/// Alone in typing into a terminal, until it is dropped: agents wait, and what viewers type is held.
pub(crate) struct Alone<'a> {
    /// The program of the terminal as it began.
    pub(crate) pid: Option<u32>,
    _busy: BusyGuard<'a>, // goes first: the next agent comes after what was held
    _queue: tokio::sync::OwnedMutexGuard<()>,
    _sends: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl Core {
    /// Types `steps` (built by `prepare` from the live state) into terminal `id`.
    /// `quiet`: how long a person must have stopped typing first.
    /// `submits`: also wait for their unfinished draft, releasing immediately on send/clear.
    /// `to`: what an agent is to get must not go to another program or the shell that is in front since,
    /// so look right before.
    pub async fn type_in<T>(
        &self,
        id: u32,
        quiet: Duration,
        submits: bool,
        to: To,
        prepare: impl FnOnce(&State, &Terminal) -> Result<(T, Vec<Step>), RpcError>,
    ) -> Result<T, RpcError> {
        let (out, steps, alone) = self.alone(id, quiet, submits, to, prepare).await?;
        let mut first_task = false;
        for step in steps {
            match step {
                Step::FirstTask(bytes) => {
                    first_task = true;
                    let mut st = self.lock();
                    if st.link(id).is_some() {
                        if let Some(t) = st.reg.terminals.get_mut(&id) {
                            t.first_task_turn = Some(t.turn);
                        }
                        st.link(id).expect("delivery link").input(id, &bytes);
                        self.save(&st);
                        self.changed.notify_waiters();
                    }
                }
                Step::Write(bytes) | Step::EndDraft(bytes) => {
                    if let Some(link) = self.lock().link(id) {
                        link.input(id, &bytes);
                    }
                }
                Step::Submit(bytes) => {
                    if to.meant().is_some() {
                        self.look_in_front(id).await;
                    }
                    let mut st = self.lock();
                    if let Err(e) = check_submit(&st, id, alone.pid, to.meant()) {
                        if first_task && let Some(t) = st.reg.terminals.get_mut(&id) {
                            t.first_task_turn = None;
                        }
                        return Err(e);
                    }
                    if let Some(link) = st.link(id) {
                        link.input(id, &bytes);
                    }
                }
                Step::Pause(d) => tokio::time::sleep(d).await,
            }
        }
        Ok(out)
    }

    /// Waits as `type_in` says, and leaves the typing to the caller.
    pub(crate) async fn alone<T>(
        &self,
        id: u32,
        quiet: Duration,
        submits: bool,
        to: To,
        prepare: impl FnOnce(&State, &Terminal) -> Result<(T, Vec<Step>), RpcError>,
    ) -> Result<(T, Vec<Step>, Alone<'_>), RpcError> {
        let draft = draft_timeout(&self.paths.config);
        let queue = self.lock().queues.entry(id).or_default().clone();
        let sends = self.lock().sends.entry(id).or_default().clone();
        let send_turn = if submits { Some(sends.lock_owned().await) } else { None };
        let mut prepare = Some(prepare);
        'waiting: loop {
            if submits {
                loop {
                    crate::server::check_cancelled()?;
                    let left = self.lock().gates.get(&id).map_or(Duration::ZERO, |g| g.wait(quiet, true, draft));
                    if left.is_zero() || !self.lock().reg.terminals.get(&id).is_some_and(|t| t.is_live()) {
                        break;
                    }
                    tokio::time::sleep(left.min(Duration::from_millis(25))).await;
                }
            }
            let turn = queue.clone().lock_owned().await;
            loop {
                let stands = || self.lock().reg.terminals.get(&id).is_some_and(crate::status::stands);
                if to.meant().is_some() || (matches!(to, To::Agent(_)) && stands()) {
                    self.look_in_front(id).await;
                }
                if submits {
                    crate::server::check_cancelled()?;
                }
                let ready = {
                    let mut st = self.lock();
                    let t = st.reg.terminals.get(&id).filter(|t| t.is_live()).ok_or_else(|| {
                        RpcError::new(
                            "finished",
                            format!("{} has finished", st.called(id)),
                            format!("apc read {}", crate::terminals::address(id)),
                        )
                    })?;
                    t.check_program()?;
                    let left = st.gates.get(&id).map_or(Duration::ZERO, |g| g.wait(quiet, submits, draft));
                    if left.is_zero() {
                        if let Some(group) = to.meant()
                            && !has_terminal(t, group)
                        {
                            check_running(t)?;
                            let message = format!("what this is for is not in front in {} any more", t.called());
                            let hint = format!("nothing was typed; see what is there: apc get {}", t.address);
                            return Err(RpcError::new("refused", message, hint));
                        }
                        let pid = t.pid;
                        let (out, steps) = prepare.take().expect("prepare runs once")(&st, t)?;
                        let gate = st.gates.entry(id).or_default();
                        gate.set_busy(true);
                        let ends_draft = steps.iter().any(|step| matches!(step, Step::EndDraft(_)));
                        if submits || ends_draft {
                            gate.draft = 0;
                            gate.reply = None;
                        }
                        if ends_draft {
                            gate.draft_ended = true;
                        }
                        Ok((out, steps, pid, BusyGuard { core: self, id }))
                    } else {
                        Err(left)
                    }
                };
                match ready {
                    Ok((out, steps, pid, busy)) => {
                        return Ok((out, steps, Alone { pid, _busy: busy, _queue: turn, _sends: send_turn }));
                    }
                    Err(left) => {
                        if submits {
                            drop(turn);
                            continue 'waiting;
                        }
                        tokio::time::sleep(left.min(Duration::from_millis(25))).await;
                    }
                }
            }
        }
    }

    /// The process group of the agent in terminal `id`, if one with a status is there.
    pub(crate) async fn meant(&self, id: u32) -> To {
        let agent = |st: &State| {
            let t = st.reg.terminals.get(&id).filter(|t| crate::status::stands(t))?;
            Some(t.job.as_ref().map(|job| job.group).or(t.front))
        };
        if agent(&self.lock()).is_none() {
            return To::Agent(None);
        }
        self.look_in_front(id).await;
        To::Agent(agent(&self.lock()).flatten())
    }

    /// Paste + Enter, after a person has paused typing. Refuses a suspended
    /// program and a blocked one (typing would answer its dialog) unless `force`.
    /// `front`: only for this process.
    pub async fn send(
        &self,
        id: u32,
        text: &str,
        force: bool,
        only_if: Option<&str>,
        front: Option<u32>,
    ) -> Result<Sent, RpcError> {
        self.send_message(id, text, force, only_if, front, false).await
    }

    pub(crate) async fn send_first_task(&self, id: u32, text: &str) -> Result<Sent, RpcError> {
        self.send_message(id, text, false, None, None, true).await
    }

    async fn send_message(
        &self,
        id: u32,
        text: &str,
        force: bool,
        only_if: Option<&str>,
        front: Option<u32>,
        first_task: bool,
    ) -> Result<Sent, RpcError> {
        if let Some(t) = self.lock().reg.terminals.get(&id) {
            t.check_program()?;
        }
        let front = front.map(crate::platform::group_of);
        let to = match front {
            Some(group) => To::Agent(Some(group)),
            // What is forced is for whatever is there.
            None if force => To::Agent(None),
            None => self.meant(id).await,
        };
        self.settle(id).await?;
        let (status, turn, reported, to_shell) = self
            .type_in(id, quiet(), true, to, |st, t| {
                // Whom an agent may have handed the terminal to is not who was asked for.
                if front.is_some_and(|group| t.front != Some(group)) {
                    let message = format!("another process is in front in {}", t.called());
                    return Err(RpcError::new("refused", message, "nothing was typed"));
                }
                let to_shell = check_running(t);
                if !force {
                    to_shell.clone()?;
                }
                let word = state_word(t);
                if word.as_deref() == Some("blocked") && !force {
                    return Err(RpcError::new(
                        "blocked",
                        format!(
                            "{} is blocked ({})",
                            st.called(id),
                            crate::status::active(t).and_then(|s| s.kind.as_deref()).unwrap_or("waiting")
                        ),
                        format!(
                            "typing would answer its dialog; read its screen first (apc read {}), or --force",
                            crate::terminals::address(id)
                        ),
                    ));
                }
                if let Some(want) = only_if
                    && (t.suspended || word.as_deref() != Some(want))
                {
                    let is = if t.suspended { "suspended" } else { word.as_deref().unwrap_or("silent") };
                    return Err(RpcError::new(
                        "status_mismatch",
                        format!("{} is {is}, not {want}", st.called(id)),
                        "nothing was typed",
                    ));
                }
                let screen = st.screens.get(&id).expect("live terminal has a screen");
                // A template may say how its agent submits (default: Enter after 200 ms).
                let submit = match &t.submit {
                    Some(key) => crate::keys::encode(screen, key)?,
                    None => b"\r".to_vec(),
                };
                let gap = t.paste_gap_ms.map_or(PASTE_GAP, Duration::from_millis);
                check_lines(t, text.as_bytes())?;
                let bytes = paste(screen.dec_mode(2004), text);
                let paste = if first_task { Step::FirstTask(bytes) } else { Step::Write(bytes) };
                let steps = vec![paste, Step::Pause(gap), Step::Submit(submit)];
                Ok(((word, t.turn, crate::status::is_known(t), to_shell.is_err()), steps))
            })
            .await?;
        if to_shell {
            return Ok(Sent { status: None, turn, started: Some(false), to_shell });
        }
        let started = if reported {
            let went =
                |st: &State| st.reg.terminals.get(&id).is_none_or(|t| t.turn > turn || working(t) || !t.is_live());
            self.wait_for(started_window(), went).await;
            let st = self.lock();
            Some(st.reg.terminals.get(&id).is_some_and(|t| t.turn > turn || working(t)))
        } else {
            None
        };
        Ok(Sent { status, turn, started, to_shell })
    }

    /// A starting agent can report before it is ready for a paste (Pi swaps its
    /// input box right after its first report and drops a paste in flight):
    /// in its first seconds, wait until its screen has been still a moment.
    async fn settle(&self, id: u32) -> Result<(), RpcError> {
        let deadline = Instant::now() + SETTLE_MAX;
        loop {
            let ready = {
                let st = self.lock();
                let age = st
                    .reg
                    .terminals
                    .get(&id)
                    .map(|t| Duration::from_millis(crate::runtime::now_ms().saturating_sub(t.created_ms)));
                age.is_none_or(|age| {
                    age >= Duration::from_millis(STARTUP_MS)
                        || st.last_output.get(&id).map_or(age, Instant::elapsed) >= env_ms("APC_SETTLE_MS", 800)
                })
            };
            if ready {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(RpcError::new(
                    "unavailable",
                    format!("{} is still starting: its output has not settled", self.lock().called(id)),
                    format!("nothing was typed; check apc read {}, then retry", crate::terminals::address(id)),
                ));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Named keys, after a person has paused typing.
    pub async fn keys(&self, id: u32, names: &[String]) -> Result<(Option<String>, u64), RpcError> {
        self.type_in(id, quiet(), false, To::Anyone, |st, t| {
            let screen = st.screens.get(&id).expect("live terminal has a screen");
            let mut steps = Vec::new();
            for name in names {
                let bytes = crate::keys::encode(screen, name)?;
                steps.push(if ends_draft(&bytes) { Step::EndDraft(bytes) } else { Step::Write(bytes) });
                steps.push(Step::Pause(KEY_GAP));
            }
            Ok(((state_word(t), t.turn), steps))
        })
        .await
    }

    /// Presses `key`, or esc for a program with a status, else ctrl+c; then watches what happens.
    pub async fn interrupt(
        &self,
        id: u32,
        key: Option<String>,
        timeout: Duration,
    ) -> Result<(Interrupted, String), RpcError> {
        let (watches_front, pid) = {
            let st = self.lock();
            let t = st.reg.terminals.get(&id).ok_or_else(|| RpcError::new("not_found", "terminal removed", ""))?;
            t.check_program()?;
            (!crate::status::stands(t), t.pid.unwrap_or(0) as i32)
        };
        let had_job = watches_front && self.foreground(id).await != pid;
        let (key, has_status, was_working) = self
            .type_in(id, Duration::ZERO, false, To::Agent(None), |st, t| {
                check_running(t)?;
                let has_status = crate::status::stands(t);
                let default = if has_status { "esc" } else { "ctrl+c" };
                let key = key.or_else(|| t.stop.clone()).unwrap_or_else(|| default.into());
                let screen = st.screens.get(&id).expect("live terminal has a screen");
                let bytes = crate::keys::encode(screen, &key)?;
                Ok(((key, has_status, working(t)), vec![Step::Write(bytes)]))
            })
            .await?;
        let live = |st: &State| st.reg.terminals.get(&id).is_some_and(|t| t.is_live());
        if has_status {
            let settled = |st: &State| st.reg.terminals.get(&id).is_none_or(|t| !t.is_live() || !working(t));
            self.wait_for(timeout, settled).await;
            let st = self.lock();
            let outcome = match st.reg.terminals.get(&id) {
                Some(t) if !t.is_live() => Interrupted::Exited,
                Some(t) if working(t) => Interrupted::StillWorking,
                _ if was_working => Interrupted::Stopped,
                _ => Interrupted::Unknown,
            };
            return Ok((outcome, key));
        }
        // No status: a shell that gets the terminal back has stopped its job.
        let deadline = Instant::now() + timeout;
        loop {
            if !live(&self.lock()) {
                return Ok((Interrupted::Exited, key));
            }
            if had_job && self.foreground(id).await == pid {
                return Ok((Interrupted::Stopped, key));
            }
            if Instant::now() >= deadline {
                return Ok((Interrupted::Unknown, key));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The process group in the foreground of terminal `id`, or -1.
    pub(crate) async fn foreground(&self, id: u32) -> i32 {
        self.in_front(id).await.pgid
    }

    /// What the holder says is in front in terminal `id`.
    pub(crate) async fn in_front(&self, id: u32) -> proto::Foreground {
        let (tx, rx) = tokio::sync::oneshot::channel();
        {
            let mut st = self.lock();
            // Before its program runs, an answer could still be about the one before.
            let running = st.reg.terminals.get(&id).is_some_and(|t| t.pid.is_some());
            let Some(link) = st.link(id).filter(|_| running) else { return proto::Foreground::UNKNOWN };
            link.send(&proto::frame(proto::FOREGROUND, id, &[]));
            // One that gives up stays: its answer comes too, before the next one's.
            st.foreground.entry(id).or_default().push_back(tx);
        }
        let front = tokio::time::timeout(Duration::from_secs(1), rx).await;
        front.ok().and_then(Result::ok).unwrap_or(proto::Foreground::UNKNOWN)
    }
}

#[cfg(test)]
mod tests;
