//! Text for a program, and the key that stops it: `terminal.send`, `terminal.interrupt`.

use super::*;

pub(super) async fn terminal_send(core: Ctx<'_>, p: SendParams) -> Result<SendResult, RpcError> {
    let timeout = wait_timeout(core, p.timeout)?; // checked before anything is typed
    let id = resolve(core, &p.terminal)?;
    // Before it: one that ends at once with `--rm` is gone after it.
    let address = crate::terminals::address(id);
    let name = core.lock().name_of(&address).unwrap_or_default();
    if p.force {
        core.look_in_front(id).await; // a tag is for an agent, not for the shell of a suspended one
    }
    let text = core.tagged(p.caller.as_deref(), p.caller_name.as_deref(), id, &p.text, false);
    let only_if = p.only_if.map(|w| word(&w));
    let sent = core.send(id, &text, p.force, only_if.as_deref(), p.if_front).await?;
    if let Some(child) = p.caller.as_deref().and_then(crate::terminals::parse_id).filter(|_| !sent.to_shell) {
        let mut st = core.lock();
        if let Some(c) = st
            .reg
            .terminals
            .get_mut(&child)
            .filter(|c| c.parent.as_deref() == Some(crate::terminals::address(id).as_str()))
        {
            c.told_parent = true;
        }
    }
    if sent.status.as_deref() == Some("working") {
        let mut st = core.lock();
        let from = p
            .caller
            .as_deref()
            .and_then(crate::terminals::parse_id)
            .and_then(|c| st.reg.terminals.get(&c))
            .map(|t| t.address.clone())
            .or_else(|| p.caller.clone().filter(|c| c.contains('/')));
        st.messages.insert(id, crate::wait::From { address: from, name: p.caller_name.clone() });
        drop(st);
        core.changed.notify_waiters();
    }
    core.saw(p.caller.as_deref(), id);
    if core.can_wait
        && !sent.to_shell
        && let Some(caller) = &p.caller
    {
        core.lock().last_send.insert((caller.clone(), id), sent.turn);
    }
    let wait = if p.wait && sent.started == Some(false) {
        Ok(Some(core.wait_result(id, false, "not_started", None)))
    } else if p.wait {
        let spec = WaitSpec::after(timeout, Some(sent.turn));
        tokio::select! {
            biased;
            () = crate::server::request_cancelled() => Err(crate::server::cancelled()),
            result = watched(core, p.caller.clone(), id, spec) => Ok(Some(result)),
        }
    } else {
        Ok(None)
    };
    core.flush_observed().await?;
    let wait = wait?.map(|wait| WaitResult { name: wait.name.clone().or_else(|| Some(name.clone())), ..wait });
    Ok(SendResult { terminal: address, name, status: sent.status, turn: sent.turn, started: sent.started, wait })
}

pub(super) async fn terminal_interrupt(core: Ctx<'_>, p: InterruptParams) -> Result<InterruptResult, RpcError> {
    use crate::input::Interrupted;
    let timeout = seconds(p.timeout)?.unwrap_or(Duration::from_secs(10));
    let id = resolve(core, &p.terminal)?;
    let (outcome, key) = core.interrupt(id, p.key, timeout).await?;
    let outcome = match outcome {
        Interrupted::Stopped => "stopped",
        Interrupted::Exited => "exited",
        Interrupted::StillWorking => "still_working",
        Interrupted::Unknown => "unknown",
    };
    core.flush_observed().await?;
    Ok(InterruptResult { outcome: outcome.into(), key })
}
