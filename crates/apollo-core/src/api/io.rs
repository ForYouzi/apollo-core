//! What goes into a terminal and comes out of it as it is: `terminal.write`, `terminal.clear`, `terminal.read`.

use super::*;
use crate::input::Step;
use crate::stitch::Want;

/// Raw bytes one write may carry.
const MAX_WRITE: usize = 1 << 20;
/// How long a clear waits for a program in the middle of an escape sequence.
const GROUND_WAIT: Duration = Duration::from_secs(1);

pub(super) async fn terminal_write(core: Ctx<'_>, p: WriteParams) -> Result<WriteResult, RpcError> {
    let too_big = || RpcError::invalid_params(format!("at most {} MiB per write", MAX_WRITE >> 20));
    if p.data.len() / 4 * 3 > MAX_WRITE + 3 {
        return Err(too_big());
    }
    let bytes = crate::put::decode(&p.data).ok_or_else(|| RpcError::invalid_params("data is not base64"))?;
    if bytes.len() > MAX_WRITE {
        return Err(too_big());
    }
    let id = resolve(core, &p.terminal)?;
    let written = bytes.len();
    core.type_in(id, Duration::ZERO, false, false, |st, _| {
        if st.link(id).is_none() {
            return Err(RpcError::new(
                "unavailable",
                format!("{} has lost its holder", crate::terminals::address(id)),
                "nothing was written; look at it again in a moment",
            ));
        }
        // An Enter in it submits a person's draft, as with keys.
        let step = if crate::input::ends_draft(&bytes) { Step::EndDraft(bytes) } else { Step::Write(bytes) };
        Ok(((), vec![step]))
    })
    .await?;
    Ok(WriteResult { written })
}

pub(super) async fn terminal_clear(core: Ctx<'_>, p: TerminalParams) -> Result<ClearResult, RpcError> {
    let id = resolve(core, &p.terminal)?;
    let address = crate::terminals::address(id);
    let deadline = tokio::time::Instant::now() + GROUND_WAIT;
    loop {
        {
            let mut st = core.lock();
            if let Some(t) = st.reg.terminals.get(&id) {
                t.check_program()?;
            }
            let Some(screen) = st.screens.get_mut(&id) else {
                let hint = format!("read what it left: apc read {address}");
                return Err(RpcError::new("finished", format!("{address} has finished"), hint));
            };
            // Our own sequences may only go in where none of the program's is cut in two.
            if screen.at_ground() {
                if !screen.clear() {
                    return Ok(ClearResult { cleared: false });
                }
                core.forget_live_screen(&mut st, id);
                core.forget_saved_screen(id);
                let received = st.relays.get(&id).map(|relay| relay.received);
                let t = st.reg.terminals.get_mut(&id).expect("a screen has its record");
                t.cleared_at = received;
                // What was printed until now isn't missing from a later read.
                t.printed = 0;
                core.save(&st);
                // The viewer's own scrollback goes too, after the paint: some push what they erase into it.
                core.repaint(&mut st, id, b"\x1b[3J");
                break;
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(RpcError::new(
                "unavailable",
                format!("{address} is in the middle of an escape sequence"),
                "nothing was cleared; try again",
            ));
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    core.screens_due.notify_one();
    core.flush_saved().await?;
    // From here on, not even a power loss brings the old text back.
    let state = core.paths.state.clone();
    let synced = tokio::task::spawn_blocking(move || {
        [state.join("screens"), state].iter().try_for_each(|folder| crate::platform::sync_folder(folder))
    });
    synced.await.map_err(std::io::Error::other).and_then(|synced| synced).map_err(|e| {
        RpcError::new(
            "unavailable",
            format!("{address} is cleared, but the disk may not know yet: {e}"),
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
        let want = Want { lines, rows: p.rows, idle: p.scroll == ReadScroll::Idle };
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
        let read = core.with_screen(&st, id, |screen| {
            let joined = screen.plain_text();
            let printed = joined.trim_end_matches('\n').lines().count();
            let text = if p.rows { screen.plain_rows() } else { joined };
            let all: Vec<&str> = text.trim_end_matches('\n').lines().collect();
            let start = all.len().saturating_sub(rows + lines);
            let text = if ansi { screen.styled_text(start..all.len(), !p.rows) } else { all[start..].join("\n") };
            (text, all.len(), printed)
        });
        let mut complete = exact && read.is_some();
        let (text, all, lines_kept) = read.unwrap_or_default();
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
