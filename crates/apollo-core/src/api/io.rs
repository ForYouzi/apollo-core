//! What goes into a terminal and comes out of it as it is: `terminal.write`, `terminal.clear`, `terminal.read`.

use super::*;
use crate::runtime::State;
use crate::stitch::Want;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Raw bytes one write may carry.
const MAX_WRITE: usize = 1 << 20;
/// The most steps in one write, and how long they may pause together.
const MAX_STEPS: usize = 16;
pub(crate) const MAX_PAUSE: Duration = Duration::from_secs(2);
/// How long a clear waits for a program in the middle of an escape sequence.
const GROUND_WAIT: Duration = Duration::from_secs(1);

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct WriteParams {
    /// The terminal: `t7`, a name, or `machine/t7`.
    pub terminal: String,
    /// The bytes, base64; at most 1 MiB raw. Give this or `steps`.
    pub data: Option<String>,
    /// Instead of `data`: up to 16 steps, with nothing else in between. At most 1 MiB raw and 2 s of pauses together.
    pub steps: Option<Vec<WriteStep>>,
    /// Only while this process is in front: the `pid` in the terminal's `foreground`, or another of its process group.
    pub if_front: Option<u32>,
    /// Not while its status is `blocked`.
    #[serde(default)]
    pub if_not_blocked: bool,
}

/// Either bytes or a pause.
#[derive(Serialize, Deserialize, JsonSchema)]
pub struct WriteStep {
    /// Bytes, base64.
    pub data: Option<String>,
    /// Milliseconds to wait before the next step.
    pub pause_ms: Option<u64>,
}

#[derive(Serialize, JsonSchema)]
pub struct WriteResult {
    /// Bytes handed on.
    pub written: usize,
    /// Turns that had ended before the first byte: `terminal.wait` with this as `after_turn` waits for the next one.
    pub turn: Option<u64>,
}

enum Piece {
    Bytes(Vec<u8>),
    Pause(Duration),
}

/// What to type, all of it checked before the first byte goes in.
fn pieces(data: Option<&str>, steps: Option<&[WriteStep]>) -> Result<Vec<Piece>, RpcError> {
    let too_big = || RpcError::invalid_params(format!("at most {} MiB per write", MAX_WRITE >> 20));
    let mut room = MAX_WRITE;
    let mut bytes = |data: &str| {
        if data.len() / 4 * 3 > room + 3 {
            return Err(too_big());
        }
        let bytes = crate::put::decode(data).ok_or_else(|| RpcError::invalid_params("data is not base64"))?;
        room = room.checked_sub(bytes.len()).ok_or_else(too_big)?;
        Ok(Piece::Bytes(bytes))
    };
    let steps = match (data, steps) {
        (Some(data), None) => return Ok(vec![bytes(data)?]),
        (None, Some(steps)) if (1..=MAX_STEPS).contains(&steps.len()) => steps,
        (None, Some(_)) => return Err(RpcError::invalid_params(format!("give 1 to {MAX_STEPS} steps"))),
        _ => return Err(RpcError::invalid_params("give either data or steps")),
    };
    let mut pause = MAX_PAUSE;
    let piece = |step: &WriteStep| match (&step.data, step.pause_ms) {
        (Some(data), None) if data.is_empty() => Err(RpcError::invalid_params("a step has no data")),
        (Some(data), None) => bytes(data),
        (None, Some(ms)) => {
            let wait = Duration::from_millis(ms);
            let left = pause.checked_sub(wait);
            pause = left.ok_or_else(|| RpcError::invalid_params("the pauses take more than 2 s together"))?;
            Ok(Piece::Pause(wait))
        }
        _ => Err(RpcError::invalid_params("a step has either data or pause_ms")),
    };
    steps.iter().map(piece).collect()
}

/// Whether the next step may go in. `began`: the program there as the write began. `front`: the
/// process in front just now.
fn may_write(
    st: &State,
    id: u32,
    p: &WriteParams,
    began: Option<u32>,
    front: i32,
) -> Result<(), (&'static str, String)> {
    let called = st.called(id);
    let Some(t) = st.reg.terminals.get(&id).filter(|t| t.is_live() && !t.program_lost()) else {
        return Err(("finished", format!("{called} has finished")));
    };
    if st.link(id).is_none() {
        return Err(("unavailable", format!("{called} has lost its holder")));
    }
    if began.is_some() && t.pid != began {
        return Err(("refused", format!("{called} runs another program since")));
    }
    if let Some(pid) = p.if_front {
        if front <= 0 {
            return Err(("refused", format!("cannot tell what is in front in {called}")));
        }
        if front != crate::platform::group_of(pid) {
            return Err(("refused", format!("process {front} is in front in {called}, not {pid}")));
        }
    }
    if p.if_not_blocked && crate::status::state(t) == Some("blocked") {
        return Err(("refused", format!("{called} is blocked")));
    }
    Ok(())
}

pub(super) async fn terminal_write(core: Ctx<'_>, p: WriteParams) -> Result<WriteResult, RpcError> {
    let pieces = pieces(p.data.as_deref(), p.steps.as_deref())?;
    let id = resolve(core, &p.terminal)?;
    let ((), _, alone) = core
        .alone(id, Duration::ZERO, false, crate::input::To::Anyone, |_, t| {
            let bytes = pieces.iter().filter_map(|p| if let Piece::Bytes(bytes) = p { Some(&bytes[..]) } else { None });
            crate::input::check_lines(t, &bytes.collect::<Vec<_>>().concat())?;
            Ok(((), Vec::new()))
        })
        .await
        .map_err(|e| e.with("steps", 0))?;
    // Steps that began are finished whoever leaves, but a network member that left begins none.
    if core.peer.is_some_and(|peer| !peer.trusted()) {
        return Err(RpcError::new("unavailable", "the connection has ended", "nothing was typed").with("steps", 0));
    }
    let mut turn = None;
    let (all, mut written) = (pieces.len(), 0);
    for (done, piece) in pieces.into_iter().enumerate() {
        let front = if p.if_front.is_some() { core.foreground(id).await } else { 0 };
        let pause = {
            let mut st = core.lock();
            may_write(&st, id, &p, alone.pid, front).map_err(|(kind, why)| {
                let hint = if done == 0 { "nothing was typed" } else { "look at its screen before you type more" };
                RpcError::new(kind, format!("{why}: {done} of {all} steps went in"), hint).with("steps", done)
            })?;
            let ended = st.reg.terminals.get(&id).map(|t| t.turn);
            match piece {
                Piece::Bytes(bytes) => {
                    turn = turn.or(ended);
                    // An Enter in it submits a person's draft, as with keys.
                    if crate::input::ends_draft(&bytes) {
                        st.gates.entry(id).or_default().submitted();
                    }
                    st.link(id).expect("just looked at").input(id, &bytes);
                    written += bytes.len();
                    continue;
                }
                Piece::Pause(pause) => pause,
            }
        };
        tokio::time::sleep(pause).await;
    }
    let turn = turn.or_else(|| Some(core.lock().reg.terminals.get(&id)?.turn));
    Ok(WriteResult { written, turn })
}

pub(super) async fn terminal_clear(core: Ctx<'_>, p: TerminalParams) -> Result<ClearResult, RpcError> {
    let id = resolve(core, &p.terminal)?;
    let address = crate::terminals::address(id);
    let deadline = tokio::time::Instant::now() + GROUND_WAIT;
    let deleted = loop {
        {
            let mut st = core.lock();
            if let Some(t) = st.reg.terminals.get(&id) {
                t.check_program()?;
            }
            let Some(screen) = st.screens.get_mut(&id) else {
                let hint = format!("read what it left: apc read {address}");
                return Err(RpcError::new("finished", format!("{} has finished", st.called(id)), hint));
            };
            // Our own sequences may only go in where none of the program's is cut in two.
            if screen.at_ground() {
                if !screen.clear() {
                    return Ok(ClearResult { cleared: false });
                }
                core.forget_live_screen(&mut st, id);
                let deleted = core.forget_saved_screen(id);
                let received = st.relays.get(&id).map(|relay| relay.received);
                let t = st.reg.terminals.get_mut(&id).expect("a screen has its record");
                t.cleared_at = received;
                // What was printed until now isn't missing from a later read.
                t.printed = 0;
                core.save(&st);
                // The viewer's own scrollback goes too, after the paint: some push what they erase into it.
                core.repaint(&mut st, id, b"\x1b[3J");
                break deleted;
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(RpcError::new(
                "unavailable",
                format!("{} is in the middle of an escape sequence", core.lock().called(id)),
                "nothing was cleared; try again",
            ));
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    core.screens_due.notify_one();
    core.flush_saved().await?;
    // From here on, not even a power loss brings the old text back.
    let state = core.paths.state.clone();
    let synced = tokio::task::spawn_blocking(move || {
        [state.join("screens"), state].iter().try_for_each(|folder| crate::platform::sync_folder(folder))
    });
    synced.await.map_err(std::io::Error::other).and_then(|synced| deleted.and(synced)).map_err(|e| {
        RpcError::new(
            "unavailable",
            format!("{} is cleared, but not yet what was saved of it: {e}", core.lock().called(id)),
            "clear it again: until then a power loss can bring the old text back",
        )
    })?;
    Ok(ClearResult { cleared: true })
}

pub(super) async fn terminal_read(core: Ctx<'_>, p: ReadParams) -> Result<ReadResult, RpcError> {
    let id = resolve(core, &p.terminal)?;
    core.saw(p.caller.as_deref(), id);
    let ansi = p.format == ReadFormat::Ansi;
    // A full-screen app keeps its history to itself: scroll it to read it.
    let full_screen = core.lock().screens.get(&id).is_some_and(|s| s.alt_screen());
    if full_screen && p.lines > 0 {
        let lines = p.lines.min(FINISHED_LINES);
        let want = Want { lines, rows: p.rows, idle: p.scroll == ReadScroll::Idle, capped: p.lines > lines };
        let stitched = if p.scroll == ReadScroll::Never { Err(None) } else { core.stitch(id, want).await };
        let result = match stitched {
            Ok((text, complete, why)) => {
                let how = if ansi { "stitched_text" } else { "stitched" };
                ReadResult { text, complete, how: how.into(), why: why.map(Into::into) }
            }
            Err(why) => {
                let st = core.lock();
                let look = |s: &ghostty_vt::Terminal| {
                    let text = crate::stitch::text(&s.rows(), p.rows);
                    if ansi { s.styled_text(0..text.split('\n').count(), !p.rows) } else { text }
                };
                let text = st.screens.get(&id).map(look).unwrap_or_default();
                let busy = || {
                    let state = st.reg.terminals.get(&id).and_then(crate::status::state);
                    state.filter(|w| matches!(*w, "working" | "blocked" | "error")).map(String::from)
                };
                let why = why.or_else(busy);
                ReadResult { text, complete: false, how: "screen".into(), why }
            }
        };
        core.flush_observed().await?;
        return Ok(result);
    }
    let result = {
        let st = core.lock();
        let t = st.reg.terminals.get(&id).expect("resolved");
        let lines = if t.is_live() { p.lines } else { p.lines.min(FINISHED_LINES) };
        let rows = t.rows as usize;
        let exact = t.screen == "exact";
        let read = core.with_screen(&st, id, |screen, last| {
            let joined = screen.plain_text();
            let printed = joined.trim_end_matches('\n').lines().count();
            let text = if p.rows { screen.plain_rows() } else { joined };
            let all: Vec<&str> = text.trim_end_matches('\n').lines().collect();
            let start = all.len().saturating_sub(rows + lines);
            let text = if ansi { screen.styled_text(start..all.len(), !p.rows) } else { all[start..].join("\n") };
            (text, all.len(), printed, last)
        });
        let (text, all, lines_kept, last) = read.unwrap_or_default();
        let mut complete = exact && last;
        // Asked for more than this gives, and there was more: it is over the limit, or gone.
        let kept = all.saturating_sub(rows).min(lines);
        if p.lines > kept && (all > kept + rows || t.printed > lines_kept.max(rows) as u64) {
            complete = false;
        }
        if p.lines > 0 && !t.is_live() && t.full_screen {
            complete = false;
        }
        ReadResult { text, complete, how: if p.lines == 0 { "screen" } else { "history" }.into(), why: None }
    };
    core.flush_observed().await?;
    Ok(result)
}
