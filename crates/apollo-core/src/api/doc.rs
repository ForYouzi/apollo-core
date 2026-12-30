//! What clients share: documents, topics, and the events that carry both.

use super::*;
use crate::documents::DocumentsState;
use crate::runtime::State;

/// A topic or an ephemeral document is only for this core's own clients.
pub(super) fn own_clients_only(what: &str) -> RpcError {
    RpcError::new("denied", format!("{what} only for this core's own clients"), "ask on the machine itself")
}

fn unreadable(why: String) -> RpcError {
    RpcError::new("unavailable", format!("the documents can't be read: {why}"), "nothing was changed")
}

/// Looks again whether the saved documents can be read. While they can't, nobody knows what is
/// saved, and nothing may be written over it.
pub(super) fn readable(core: &Core, st: &mut State) -> Result<(), RpcError> {
    if st.documents.state != DocumentsState::Unreadable {
        return Ok(());
    }
    let (docs, documents) = crate::documents::load(&core.paths.state);
    if documents.state == DocumentsState::Unreadable {
        return Err(unreadable(documents.why.unwrap_or_default()));
    }
    (st.docs, st.documents) = (docs, documents);
    core.documents_missed(st);
    Ok(())
}

pub(super) async fn doc_get(core: Ctx<'_>, p: DocGetParams) -> Result<DocAnswer, RpcError> {
    crate::addr::check_doc_name(&p.name)?;
    let mut st = core.lock();
    let now_ms = now_ms();
    if let Some(doc) = st.ephemeral_docs.get(&p.name) {
        let answer = DocAnswer { doc: doc.clone(), now_ms };
        return if from_afar(core) { Err(own_clients_only("this document is")) } else { Ok(answer) };
    }
    readable(core, &mut st)?;
    Ok(DocAnswer { doc: st.docs.get(&p.name).cloned().unwrap_or_default(), now_ms })
}

pub(super) async fn doc_set(core: Ctx<'_>, p: DocSetParams) -> Result<DocSetResult, RpcError> {
    crate::addr::check_doc_name(&p.name)?;
    if json_len(&p.value)? > 1024 * 1024 {
        return Err(RpcError::invalid_params("document exceeds 1 MiB of JSON"));
    }
    p.emit.iter().try_for_each(check_topic)?;
    let mut guard = core.lock();
    let st = &mut *guard;
    let in_memory = st.ephemeral_docs.contains_key(&p.name);
    if from_afar(core) {
        if p.ephemeral || in_memory {
            return Err(own_clients_only("ephemeral documents are"));
        }
        if !p.emit.is_empty() {
            return Err(own_clients_only("topics are"));
        }
    }
    readable(core, st)?; // also for an ephemeral one: its name may be taken
    let name = p.name;
    if p.ephemeral != in_memory && (in_memory || st.docs.contains_key(&name)) {
        let is = if in_memory { "ephemeral" } else { "saved" };
        return Err(RpcError::new(
            "conflict",
            format!("document {name:?} is {is}, and stays so"),
            "write it as it is, or use another name",
        ));
    }
    let docs = if p.ephemeral { &mut st.ephemeral_docs } else { &mut st.docs };
    let current = docs.get(&name).map_or(0, |d| d.version);
    if p.version != current {
        return Err(RpcError::new(
            "conflict",
            format!("document {name:?} is at version {current}, not {}", p.version),
            "read doc.get and retry with its version",
        ));
    }
    let version = current.checked_add(1).ok_or_else(|| RpcError::internal("document version exhausted"))?;
    if !p.ephemeral {
        crate::documents::readable(&core.paths.state).map_err(unreadable)?;
    }
    let before = (!p.ephemeral && !docs.is_empty()).then(|| crate::documents::serialized(docs));
    let previous = docs.insert(name.clone(), DocGetResult { value: p.value, version });
    if !p.ephemeral
        && let Err(e) = crate::documents::save(&core.paths.state, before.as_deref(), docs)
    {
        match previous {
            Some(doc) => {
                docs.insert(name, doc);
            }
            None => {
                docs.remove(&name);
            }
        }
        return Err(RpcError::internal(format!("cannot save document: {e}")));
    }
    core.doc_event(st, &name, json!({"name": name, "version": version}), None);
    for Emit { topic, data } in &p.emit {
        core.topic_event(st, topic, data);
    }
    Ok(DocSetResult { version, now_ms: now_ms() })
}

pub(super) async fn doc_list(core: Ctx<'_>, p: DocListParams) -> Result<DocListResult, RpcError> {
    let prefix = p.prefix.unwrap_or_default();
    let mut st = core.lock();
    readable(core, &mut st)?;
    Ok(DocListResult { docs: versions(&st, from_afar(core), |name| name.starts_with(&prefix)) })
}

/// Documents by name, without deleted ones; `afar` sees no ephemeral ones.
pub(crate) fn versions(st: &State, afar: bool, want: impl Fn(&str) -> bool) -> Vec<DocVersion> {
    let saved = st.docs.iter().map(|doc| (doc, false));
    let in_memory = st.ephemeral_docs.iter().filter(|_| !afar).map(|doc| (doc, true));
    let mut docs: Vec<DocVersion> = saved
        .chain(in_memory)
        .filter(|((name, doc), _)| !doc.value.is_null() && want(name))
        .map(|((name, doc), ephemeral)| DocVersion { name: name.clone(), version: doc.version, ephemeral })
        .collect();
    docs.sort_by(|a, b| a.name.cmp(&b.name));
    docs
}

fn json_len(value: &serde_json::Value) -> Result<usize, RpcError> {
    Ok(serde_json::to_vec(value).map_err(|e| RpcError::invalid_params(e.to_string()))?.len())
}

fn check_topic(p: &Emit) -> Result<(), RpcError> {
    crate::addr::check_doc_name(&p.topic)?;
    match json_len(&p.data)? > 64 * 1024 {
        true => Err(RpcError::invalid_params("a topic's data exceeds 64 KiB of JSON")),
        false => Ok(()),
    }
}

pub(super) async fn events_emit(core: Ctx<'_>, p: Emit) -> Result<EmitResult, RpcError> {
    if from_afar(core) {
        return Err(own_clients_only("topics are"));
    }
    check_topic(&p)?;
    Ok(EmitResult { seq: core.topic_event(&mut core.lock(), &p.topic, &p.data) })
}

pub(super) async fn events_subscribe(core: Ctx<'_>, p: SubscribeParams) -> Result<SubscribeResult, RpcError> {
    use crate::events::{Filter, Sink};
    let here_only = from_afar(core);
    if here_only && !p.topics.is_empty() {
        return Err(own_clients_only("topics are"));
    }
    if here_only && p.machines {
        return Err(own_clients_only("changes of machines are"));
    }
    // A terminal on a machine is named as it is here; one here, by its id.
    let address = |t: &str| match t.split_once('/').filter(|(m, _)| core.lock().machines.iter().any(|x| x.name == *m)) {
        Some(_) => Ok(t.to_string()),
        None => resolve(core, t).map(crate::terminals::address),
    };
    let terminal = p.terminal.as_deref().map(address).transpose()?;
    let children_of = p.children_of.as_deref().map(address).transpose()?;
    let filter = Filter {
        terminal,
        children_of,
        labels: labels(&p.labels),
        docs: p.docs,
        topics: p.topics,
        machines: p.machines,
        effects: p.effects,
        effects_of: None,
        here_only,
    };
    if filter.machines {
        crate::network::refresh_members(core);
    }
    let (sink, channel) = match (core.conn, core.plain) {
        (Some(conn), _) => {
            let channel = conn.new_channel();
            conn.with(|out| out.open(channel));
            (Sink::Framed { conn: conn.clone(), channel }, Some(channel))
        }
        (None, Some(slot)) => {
            let (tx, rx) = tokio::sync::mpsc::channel(crate::events::PLAIN_QUEUE);
            let behind = Arc::new(std::sync::atomic::AtomicBool::new(false));
            *slot.lock().unwrap_or_else(|p| p.into_inner()) =
                Some(PlainSub { rx, behind: behind.clone(), filter: filter.clone() });
            (Sink::Plain { tx, behind }, None)
        }
        (None, None) => return Err(RpcError::internal("no connection to deliver events on")),
    };
    let (seq, terminals, docs, machines) = {
        let mut st = core.lock();
        // It ended before this call ran: nothing would ever take the subscription away.
        if core.conn.is_some_and(|conn| conn.gone.load(std::sync::atomic::Ordering::SeqCst)) {
            return Err(RpcError::new("unavailable", "the connection has ended", ""));
        }
        let (terminals, docs) = (core.matching(&st, &filter), core.named_docs(&st, &filter));
        let machines = filter.machines.then(|| crate::remote::records(&st));
        core.subscribe(&mut st, filter, sink);
        (st.events.seq, terminals, docs, machines)
    };
    if let (Some(channel), Some(conn)) = (channel, core.conn)
        && !conn.network
    {
        crate::server::heartbeat(core.core.clone(), conn.clone(), channel);
    }
    Ok(SubscribeResult { seq, terminals, docs, machines, channel })
}
