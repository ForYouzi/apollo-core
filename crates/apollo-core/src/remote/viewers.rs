//! Viewer streams relayed to other cores, including reattachment.

use super::*;
use std::time::Instant;

/// A viewer here on a terminal there. It outlives a dropped line: when the
/// line is back, it is attached again on the same channel here.
#[derive(Clone)]
pub struct Relayed {
    pub line: Arc<Line>,
    pub there: u32,
    pub conn: Arc<Conn>,
    pub machine: String,
    pub terminal: String,
    /// The process its input is counted for.
    pub pid: Value,
    pub params: Value,
    pub active_at: Instant,
    /// How often it was told REATTACHED.
    pub gaps: u32,
    /// The REATTACHED it has not answered yet: until then, what it sends was meant for the lost line.
    pub asked: Option<Asked>,
}

/// What a REATTACHED said, and what the core there waits for if it came from there.
#[derive(Clone)]
pub struct Asked {
    said: Vec<u8>,
    there: Option<Vec<u8>>,
}

impl Relayed {
    fn tell_reattached(&mut self, here: u32, received: u64, there: Option<Vec<u8>>) {
        self.gaps += 1;
        let said = [&self.gaps.to_le_bytes()[..], &received.to_le_bytes()].concat();
        self.conn.with(|out| out.control(wire::encode(here, wire::REATTACHED, &said)));
        self.asked = Some(Asked { said, there });
    }

    /// The core there says that a further line of its own is back.
    fn tell_further(&mut self, here: u32, said: Vec<u8>) {
        if let Some(received) = said.get(4..12).map(|n| u64::from_le_bytes(n.try_into().expect("8 bytes"))) {
            self.tell_reattached(here, received, Some(said));
        }
    }
}

/// Viewers left waiting by a dropped line to `m` get their terminal back.
pub(super) async fn reattach(core: Arc<Core>, m: Machine, line: Arc<Line>) {
    let mut waiting: Vec<_> = core
        .lock()
        .relayed
        .iter()
        .filter(|(_, r)| r.machine == m.id && !Arc::ptr_eq(&r.line, &line))
        .map(|(k, r)| (*k, r.active_at))
        .collect();
    // The most recently active viewer first, so it can reclaim a matching vacant grid.
    waiting.sort_by_key(|&(_, active_at)| std::cmp::Reverse(active_at));
    for (key @ (_, here), was_active_at) in waiting {
        let Some(r) = core.lock().relayed.get(&key).cloned() else { continue };
        // The screen is painted again; the viewer already has its history.
        let mut params = r.params.clone();
        params["history"] = 0.into();
        params["resumed"] = true.into();
        let deadline = deadline_for(&core, "terminal.attach", &params);
        let sink = (r.conn.clone(), here);
        let reply = line.call_into(&m.name, "terminal.attach", params, Some(sink), deadline).await;
        let mut st = core.lock();
        // Gone meanwhile (the viewer detached): nothing to resume.
        let Some(current) = st.relayed.get(&key).filter(|v| Arc::ptr_eq(&v.line, &r.line)) else {
            if let Ok(reply) = reply {
                close_remote_viewer(&line, &reply);
            }
            continue;
        };
        if reply.is_err() && line.closed.load(Ordering::Relaxed) {
            continue; // dropped again: the next line has it
        }
        let counted = r.params["input_id"].is_string();
        let mut reply = reply.ok();
        // Another program runs there, or an older core: neither may get what was typed for this one.
        let other = |reply: &Value| !reply["input_received"].is_u64() || reply["terminal"]["pid"] != r.pid;
        if let Some(reply) = reply.take_if(|reply| counted && other(reply)) {
            close_remote_viewer(&line, &reply);
        }
        match reply.as_ref().and_then(|reply| reply["channel"].as_u64()) {
            Some(there) => {
                let there = there as u32;
                let terminal =
                    reply.as_ref().and_then(|r| r["terminal"]["address"].as_str()).unwrap_or(&current.terminal);
                let missed = current.active_at != was_active_at;
                let newer = missed
                    && st.relayed.values().any(|v| {
                        Arc::ptr_eq(&v.line, &line)
                            && v.terminal == terminal
                            && v.params["observe"] != true
                            && v.active_at > current.active_at
                    });
                let terminal = terminal.to_owned();
                let current = st.relayed.get_mut(&key).expect("still attached");
                current.line = line.clone();
                current.there = there;
                current.terminal = terminal;
                current.asked = None;
                if let Some(received) = reply.as_ref().and_then(|r| r["input_received"].as_u64()) {
                    current.tell_reattached(here, received, None);
                }
                if let Some(said) = lock(&line.streams).get_mut(&there).and_then(|stream| stream.early.take()) {
                    current.tell_further(here, said);
                }
                report_consumed(current, here);
                let changed_size =
                    current.params["cols"] != r.params["cols"] || current.params["rows"] != r.params["rows"];
                if current.params["display"] != r.params["display"] || changed_size {
                    let mut facts = current.params["display"].clone();
                    if changed_size {
                        facts["size"] = json!({"cols": current.params["cols"], "rows": current.params["rows"]});
                    }
                    let _ = line.frames.send(wire::encode(there, wire::FACTS, facts.to_string().as_bytes()));
                }
                // Only missed human activity claims the grid.
                if !newer && missed {
                    resend_size(current);
                }
            }
            None => {
                st.relayed.remove(&key);
                r.conn.with(|out| out.finish(here, b"")); // after what arrived
            }
        }
    }
}

/// The viewer read these bytes: the stream there may send as many more.
fn report_consumed(viewer: &Relayed, here: u32) {
    // Down: the next line has to hear of it.
    if viewer.line.closed.load(Ordering::Relaxed) {
        return;
    }
    let bytes = viewer.conn.outbox().take_unreported(here);
    if let Ok(bytes @ 1..) = u32::try_from(bytes) {
        let _ = viewer.line.frames.send(wire::encode(viewer.there, wire::CREDIT, &bytes.to_le_bytes()));
    }
}

fn resend_size(viewer: &Relayed) {
    let cols = viewer.params["cols"].as_u64().unwrap_or_default() as u16;
    let rows = viewer.params["rows"].as_u64().unwrap_or_default() as u16;
    let size = [cols.to_le_bytes(), rows.to_le_bytes()].concat();
    let _ = viewer.line.frames.send(wire::encode(viewer.there, wire::RESIZE, &size));
}

fn close_remote_viewer(line: &Line, reply: &Value) {
    if let Some(there) = reply["channel"].as_u64() {
        lock(&line.streams).remove(&(there as u32));
        let _ = line.frames.send(wire::encode(there as u32, wire::CLOSE, b""));
    }
}

/// Opens a viewer here on a terminal there: the stream channel there is
/// relayed to a new channel on this connection, both ways.
pub async fn attach(core: &Core, conn: &Arc<Conn>, m: &Machine, mut params: Value) -> Result<Value, RpcError> {
    let line = line(core, m).await?;
    let gone = || RpcError::new("unavailable", "the connection has ended", "");
    if conn.gone.load(Ordering::SeqCst) {
        return Err(gone()); // while the machine was dialed: a newer stream may have its place
    }
    if !line.input_id.load(Ordering::Relaxed) {
        params["input_id"] = Value::Null; // it would hand on what it can't do itself
    }
    let here = conn.new_channel();
    conn.with(|out| out.open_paused(here));
    let deadline = deadline_for(core, "terminal.attach", &params);
    match line.call_into(&m.name, "terminal.attach", params.clone(), Some((conn.clone(), here)), deadline).await {
        Ok(mut r) => {
            let there = r["channel"].as_u64().unwrap_or_default() as u32;
            params["size_control"] = r["size_control"].clone();
            if !r["input_received"].is_u64() {
                params["input_id"] = Value::Null;
            }
            // By its address from now on: a name can become another terminal's.
            if r["terminal"]["address"].is_string() {
                params["terminal"] = r["terminal"]["address"].clone();
            }
            let viewer = Relayed {
                line,
                there,
                pid: r["terminal"]["pid"].clone(),
                conn: conn.clone(),
                machine: m.id.clone(),
                terminal: r["terminal"]["address"]
                    .as_str()
                    .or_else(|| params["terminal"].as_str())
                    .unwrap_or_default()
                    .into(),
                params,
                active_at: Instant::now(),
                gaps: 0,
                asked: None,
            };
            let mut st = core.lock();
            if viewer.line.over.load(Ordering::Relaxed) || route::paused(&st, &m.id) {
                conn.with(|out| out.close(here, b""));
                return Err(disconnected(&m.name));
            }
            // It ended meanwhile: nothing would ever take the viewer away.
            if conn.gone.load(Ordering::SeqCst) {
                close_remote_viewer(&viewer.line, &r);
                return Err(gone());
            }
            // It has typed nothing yet.
            if let Some(said) = lock(&viewer.line.streams).get_mut(&there).and_then(|stream| stream.early.take()) {
                let _ = viewer.line.frames.send(wire::encode(there, wire::REATTACHED, &said));
            }
            conn.outbox().set_relayed(here);
            if viewer.params["input_id"].is_string() {
                conn.outbox().confirm_input(here);
            }
            st.relayed.insert((conn_key(conn), here), viewer);
            drop(st);
            r["channel"] = here.into();
            Ok(localize(core, &m.name, &[], r))
        }
        Err(e) => {
            conn.with(|out| out.close(here, b""));
            Err(e)
        }
    }
}

/// A viewer's frame for a relayed stream goes there. False: not relayed.
pub fn relay_in(core: &Core, conn: &Arc<Conn>, here: u32, kind: u8, payload: &[u8]) -> bool {
    // Local channels never relay: their credit must not wait while output is parsed.
    if !conn.outbox().is_relayed(here) {
        return false;
    }
    let mut st = core.lock();
    let key = (conn_key(conn), here);
    if kind == wire::CLOSE {
        let Some(r) = st.relayed.remove(&key) else { return false };
        lock(&r.line.streams).remove(&r.there);
        let _ = r.line.frames.send(wire::encode(r.there, wire::CLOSE, b""));
        conn.with(|out| out.close(here, b""));
        return true;
    }
    let Some(r) = st.relayed.get_mut(&key) else { return false };
    let resize = match (kind, payload) {
        (wire::RESIZE, &[c0, c1, r0, r1]) => Some((u16::from_le_bytes([c0, c1]), u16::from_le_bytes([r0, r1]))),
        _ => None,
    }
    .filter(|&(cols, rows)| cols > 0 && rows > 0);
    if r.params["observe"] != true
        && (kind == wire::DATA && !payload.is_empty()
            || resize.is_some()
            || (kind == wire::FOCUS && payload.first() == Some(&1)))
    {
        r.active_at = Instant::now();
    }
    // What a reattach after a dropped line brings back.
    if let Some((cols, rows)) = resize {
        r.params["cols"] = cols.into();
        r.params["rows"] = rows.into();
    } else if kind == wire::FACTS
        && let Ok(mut facts) = serde_json::from_slice::<serde_json::Map<String, Value>>(payload)
    {
        if let Some(size) =
            facts.remove("size").and_then(|size| serde_json::from_value::<crate::holder_proto::Size>(size).ok())
            && size.cols > 0
            && size.rows > 0
        {
            r.params["cols"] = size.cols.into();
            r.params["rows"] = size.rows.into();
        }
        for (name, value) in facts.into_iter().filter(|(name, value)| name != "size" && !value.is_null()) {
            r.params["display"][name] = value;
        }
    }
    // Read here: our stream to the viewer may send more, and so may the one there to us.
    if kind == wire::CREDIT {
        if let Ok(bytes) = payload.try_into() {
            conn.with(|out| out.credit(here, u32::from_le_bytes(bytes) as usize));
            report_consumed(r, here);
        }
        return true;
    }
    if kind == wire::REATTACHED {
        // An answer to an earlier one: the viewer has yet to read the latest.
        if let Some(asked) = r.asked.take_if(|asked| asked.said == payload)
            && let Some(there) = asked.there
        {
            let _ = r.line.frames.send(wire::encode(r.there, kind, &there));
        }
        return true;
    }
    if matches!(kind, wire::DATA | wire::AUTOMATIC_INPUT) && r.asked.is_some() {
        return true; // not confirmed: the viewer sends it again
    }
    // While the line is down this goes nowhere: typing into a gap is lost, not queued, unless the
    // viewer keeps what is not confirmed.
    let _ = r.line.frames.send(wire::encode(r.there, kind, payload));
    true
}

/// A viewer's connection closed: its relayed streams there end.
pub fn conn_gone(core: &Core, conn: &Arc<Conn>) {
    let key = conn_key(conn);
    let mut st = core.lock();
    let gone: Vec<(u32, Arc<Line>, u32)> = st
        .relayed
        .iter()
        .filter(|((k, _), _)| *k == key)
        .map(|((_, here), r)| (*here, r.line.clone(), r.there))
        .collect();
    for (here, line, there) in gone {
        st.relayed.remove(&(key, here));
        lock(&line.streams).remove(&there);
        let _ = line.frames.send(wire::encode(there, wire::CLOSE, b""));
    }
}

/// The viewer here of a stream there, with its channel.
fn viewer_of<'a>(st: &'a mut State, line: &Arc<Line>, there: u32) -> Option<(u32, &'a mut Relayed)> {
    let mut all = st.relayed.iter_mut();
    all.find(|(_, r)| r.there == there && Arc::ptr_eq(&r.line, line)).map(|((_, here), r)| (*here, r))
}

/// The core there passed on input of a viewer here.
pub(super) fn confirmed(core: &Core, line: &Arc<Line>, there: u32, bytes: usize) {
    if let Some((here, r)) = viewer_of(&mut core.lock(), line, there) {
        r.conn.with(|out| out.took(here, bytes));
    }
}

/// The core there has a further line of its own to the terminal, which came back.
pub(super) fn reattached_there(core: &Core, line: &Arc<Line>, there: u32, said: Vec<u8>) {
    if let Some((here, r)) = viewer_of(&mut core.lock(), line, there) {
        r.tell_further(here, said);
    } else if let Some(stream) = lock(&line.streams).get_mut(&there) {
        stream.early = Some(said);
    }
}
