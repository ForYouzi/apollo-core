//! A put to another machine, in acknowledged pieces: a line carries one
//! piece at a time, so typing, credit and other calls cross between them.
//! Concurrent puts take turns.

use super::*;
use crate::put;
use std::time::Instant;

/// A line's lane for pieces: one piece on it at a time, holding the quickest
/// answer to a piece so far (the line's round trip).
pub(super) struct Lane {
    turn: Arc<tokio::sync::Mutex<Duration>>,
    /// The piece on it now is past its deadline: its bytes may still be on the
    /// way, so it keeps the lane, and puts waiting for it stop waiting.
    stuck: AtomicBool,
}

impl Default for Lane {
    fn default() -> Self {
        Lane { turn: Arc::new(tokio::sync::Mutex::new(Duration::MAX)), stuck: AtomicBool::new(false) }
    }
}

fn late(machine: &str, what: &str, deadline: Duration) -> RpcError {
    RpcError::new(
        "unavailable",
        format!("{machine} didn't answer {what} within {} s", deadline.as_secs()),
        "it may be busy or stuck; apc machine ls shows its line",
    )
}

/// A put in one message, which must fit in one: a longer one would end the line.
async fn whole(core: &Core, m: &Machine, params: Value) -> Result<Value, RpcError> {
    if params["data"].as_str().is_some_and(|data| data.len() > put::MAX_WHOLE / 3 * 4) {
        let most = put::MAX_WHOLE >> 20;
        return Err(RpcError::invalid_params(format!("at most {most} MB per put on this way through {}", m.name))
            .with_hint("add the terminal's own machine here, or send less"));
    }
    forward_once(core, m, "terminal.put", params).await
}

pub(super) async fn forward(core: &Core, m: &Machine, params: Value) -> Result<Value, RpcError> {
    // The next core sends it on, in pieces of its own.
    if params["terminal"].as_str().is_some_and(|t| t.contains('/')) {
        return whole(core, m, params).await;
    }
    let line = line(core, m).await?;
    let mut p: crate::api::PutParams = crate::rpc::parse_params(params)?;
    let too_big = || RpcError::invalid_params(format!("at most {} MB per put", put::MAX_BYTES >> 20));
    if p.data.len() / 4 * 3 > put::MAX_BYTES + 3 {
        return Err(too_big());
    }
    let bytes =
        put::decode(&std::mem::take(&mut p.data)).ok_or_else(|| RpcError::invalid_params("data is not base64"))?;
    if bytes.len() > put::MAX_BYTES {
        return Err(too_big());
    }
    // Each step has the ordinary deadline; the whole put takes what the link needs.
    let deadline = crate::config::load(&core.paths.config).unwrap_or_default().machine_timeout();
    // Named here, so a begin whose answer never comes can still be aborted.
    let transfer = crate::platform::random_hex();
    let mut abort = Abort { line: &line, transfer: &transfer, armed: false };
    let begin = json!({"terminal": p.terminal, "name": p.name, "bytes": bytes.len(), "transfer": transfer});
    let stuck = || late(&m.name, "an earlier piece", deadline);
    loop {
        if line.bulk.stuck.load(Ordering::SeqCst) {
            return Err(stuck());
        }
        abort.armed = true;
        match line.call(&m.name, "terminal.put_begin", begin.clone(), deadline).await {
            Ok(_) => break,
            Err(e) if e.kind == "unavailable" && e.message == put::BUSY => {
                // Wait for a slot without holding the lane other puts need to finish.
                abort.armed = false;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(e) => {
                // A definite refusal began nothing there, so there is nothing to abort.
                abort.armed = line_lost(&e) || e.message.contains("didn't answer");
                return Err(e);
            }
        }
    }
    let address = format!("{}/{}", m.name, p.terminal);
    let named = {
        let st = core.lock();
        let named = |t: &&Value| t["state"] == "live" && t["name"] == p.terminal.as_str();
        let record = st.mirrors.get(&m.id).and_then(|all| all.get(&address).or_else(|| all.values().find(named)));
        record.map_or(address, crate::logs::terminal_record)
    };
    // Each put starts small: the link may be slower than when the last one ran.
    let (mut offset, mut size) = (0, put::FIRST_PIECE);
    while offset < bytes.len() {
        let end = (offset + size).min(bytes.len());
        let piece = json!({"transfer": transfer, "offset": offset, "data": put::encode(&bytes[offset..end])});
        // Fair: tokio's mutex is first come, first served. The piece holds the
        // lane until it is answered or the line goes, even past its deadline or
        // its caller: no other piece may queue behind its bytes meanwhile.
        if line.bulk.stuck.load(Ordering::SeqCst) {
            return Err(stuck());
        }
        // One wait, polled again and again, keeps its place in the queue.
        let wait = line.bulk.turn.clone().lock_owned();
        tokio::pin!(wait);
        let mut turn = loop {
            match tokio::time::timeout(deadline, &mut wait).await {
                Ok(turn) => break turn,
                Err(_) if line.bulk.stuck.load(Ordering::SeqCst) => return Err(stuck()),
                Err(_) => {} // other puts' pieces, still coming back
            }
        };
        let (tx, rx) = oneshot::channel();
        let (to, name, named) = (line.clone(), m.name.clone(), named.clone());
        tokio::spawn(async move {
            let sent = Instant::now();
            let call = to.call(&name, "terminal.put_chunk", piece, Duration::MAX);
            tokio::pin!(call);
            let (r, tx) = match tokio::time::timeout(deadline, &mut call).await {
                Ok(r) => (r, Some(tx)),
                Err(_) => {
                    // Its caller hears now; the lane waits for the answer.
                    to.bulk.stuck.store(true, Ordering::SeqCst);
                    let _ = tx.send(Err(late(&name, "a piece", deadline)));
                    // Still none long after: whatever holds it there, this
                    // line can't carry puts again. A fresh one can.
                    let r = match tokio::time::timeout(2 * deadline, &mut call).await {
                        Ok(r) => r,
                        Err(_) => {
                            crate::logs::debug!(
                                "machine {name} never answered a piece of a file for {named}: its line is given up"
                            );
                            to.retired.notify_one();
                            call.await
                        }
                    };
                    (r, None)
                }
            };
            to.bulk.stuck.store(false, Ordering::SeqCst);
            let took = sent.elapsed();
            if r.is_ok() {
                *turn = (*turn).min(took);
            }
            if let Some(tx) = tx {
                let _ = tx.send(r.map(|_| (took, *turn)));
            }
        });
        let (took, base) = rx.await.map_err(|_| RpcError::internal("a piece's sender ended"))??;
        size = put::next_piece(size, took, base);
        offset = end;
    }
    let done = line.call(&m.name, "terminal.put_finish", json!({"transfer": transfer}), deadline).await;
    let done = done.map_err(|mut e| {
        if e.kind == "unavailable" {
            e.hint = "it may have landed there; check before sending it again".into();
        }
        e
    })?;
    abort.armed = false;
    Ok(done)
}

/// A put given up on (an error, or its caller went) is removed there. A
/// finish that got no answer is not retried: the file may have landed.
struct Abort<'a> {
    line: &'a Line,
    transfer: &'a str,
    armed: bool,
}

impl Drop for Abort<'_> {
    fn drop(&mut self) {
        if self.armed {
            let params = json!({"transfer": self.transfer});
            self.line.message(&json!({"jsonrpc": "2.0", "method": "terminal.put_abort", "params": params}));
        }
    }
}
