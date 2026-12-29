//! The machines this core added: their list, pausing one, updating one.

use super::doc::own_clients_only;
use super::*;
use crate::machines::Machine;
use crate::remote::{Line, LineState, MachineView, Update};
use std::sync::Mutex;

#[derive(serde::Serialize, schemars::JsonSchema)]
pub struct MachineUpdateResult {
    pub machine: String,
    /// What the apc there says it is now: `apollo-core 0.0.2`.
    pub version: String,
}

pub(super) async fn machine_list(core: Ctx<'_>, _: Empty) -> Result<MachineListResult, RpcError> {
    crate::network::refresh_members(core);
    Ok(MachineListResult { machines: crate::remote::records(&core.lock()) })
}

fn named(core: &Core, name: &str) -> Result<Machine, RpcError> {
    let st = core.lock();
    let found = st.machines.iter().find(|m| m.name == name).cloned();
    found.ok_or_else(|| crate::machines::unknown(&st.machines, name))
}

/// The machine's record now: by id, it may have another name since.
fn record_of(core: &Core, m: &Machine) -> Result<MachineView, RpcError> {
    let st = core.lock();
    let found = crate::remote::records(&st).into_iter().find(|r| r.machine.id == m.id);
    found.ok_or_else(|| crate::machines::unknown(&st.machines, &m.name))
}

/// Saved first: a pause that would be gone after a restart is none.
fn set_paused(core: &Core, m: &Machine, paused: bool) -> Result<(), RpcError> {
    let not_saved = |e: std::io::Error| RpcError::internal(format!("cannot save it, nothing changed: {e}"));
    let net = core.network().filter(|_| m.is_network());
    if let Some(net) = &net {
        net.set_paused(core, &m.target, paused).map_err(not_saved)?;
    }
    let mut st = core.lock();
    let mut machines = st.machines.clone();
    if let Some(saved) = machines.iter_mut().find(|saved| saved.id == m.id) {
        saved.paused = paused;
    }
    if net.is_none() {
        crate::machines::try_save(&core.paths.state, &machines).map_err(not_saved)?;
    }
    *st.machines = machines;
    if paused {
        crate::remote::forget(core, &mut st, &m.id, br#"{"reason":"disconnected"}"#);
    }
    Ok(())
}

pub(super) async fn machine_connect(core: Ctx<'_>, p: MachineParams) -> Result<MachineView, RpcError> {
    let m = named(core, &p.machine)?;
    if m.paused {
        if from_afar(core) {
            return Err(own_clients_only("ending a pause is"));
        }
        set_paused(core, &m, false)?;
    }
    let connected = matches!(core.lock().lines.get(&m.id), Some(LineState::Connected(_)));
    if !connected {
        crate::remote::keep_up(core.core, m.id.clone());
        crate::remote::dialed(core, &m.id).await;
    }
    record_of(core, &m)
}

pub(super) async fn machine_disconnect(core: Ctx<'_>, p: MachineParams) -> Result<MachineView, RpcError> {
    if from_afar(core) {
        return Err(own_clients_only("pausing a machine is"));
    }
    let m = named(core, &p.machine)?;
    set_paused(core, &m, true)?;
    record_of(core, &m)
}

/// An update that runs: its machine's record says so until it is dropped, however it ends.
struct Updating {
    core: Arc<Core>,
    id: String,
    /// The line to the core that is being replaced.
    old: Mutex<Option<Arc<Line>>>,
}

impl Updating {
    fn start(core: &Arc<Core>, m: &Machine) -> Result<Arc<Updating>, RpcError> {
        let mut st = core.lock();
        let target = (m.target.clone(), m.via);
        if st.updating.values().any(|update| update.target == target) {
            return Err(RpcError::new("busy", format!("{} is being updated", m.target), "wait for it to end"));
        }
        st.updating.insert(m.id.clone(), Update { target, step: "checking", percent: None });
        Ok(Arc::new(Updating { core: core.clone(), id: m.id.clone(), old: Mutex::default() }))
    }

    fn step(&self, step: &'static str, percent: Option<u8>) {
        let mut st = self.core.lock();
        if step == "restarting"
            && let Some(LineState::Connected(line)) = st.lines.get(&self.id)
        {
            *self.old.lock().unwrap() = Some(line.clone());
        }
        if let Some(update) = st.updating.get_mut(&self.id) {
            (update.step, update.percent) = (step, percent);
        }
    }
}

impl Drop for Updating {
    fn drop(&mut self) {
        self.core.lock().updating.remove(&self.id);
    }
}

pub(super) async fn machine_update(core: Ctx<'_>, p: MachineParams) -> Result<MachineUpdateResult, RpcError> {
    if from_afar(core) {
        return Err(own_clients_only("updating a machine is"));
    }
    let m = named(core, &p.machine)?;
    if m.is_network() {
        return Err(RpcError::new("denied", "update this machine from a terminal there", "apc update"));
    }
    // The one that answered last can be another than the one in ~/.local/bin.
    let ours = env!("CARGO_PKG_VERSION");
    if crate::releases::older(ours, &m.version) {
        let message = format!("{} has {}, newer than {ours} here", m.name, m.version);
        return Err(RpcError::new("refused", message, "run apc update here first"));
    }
    if m.paused {
        let hint = format!("apc machine connect {}", m.name);
        return Err(RpcError::new("refused", format!("{} is disconnected", m.name), hint));
    }
    let updating = Updating::start(core, &m)?;
    // A task of its own goes on when the caller leaves.
    tokio::spawn(update(updating, m)).await.map_err(|e| RpcError::internal(e.to_string()))?
}

async fn update(updating: Arc<Updating>, m: Machine) -> Result<MachineUpdateResult, RpcError> {
    let (done, installed) = tokio::sync::oneshot::channel();
    let (working, machine) = (updating.clone(), m.clone());
    // A thread, not `spawn_blocking`: a core that stops doesn't wait for it.
    std::thread::spawn(move || {
        let (paths, session) = (&working.core.paths, machine.session.as_deref());
        let result =
            crate::machines::install(paths, machine.reach(), session, &|step, percent| working.step(step, percent));
        drop(working); // the answer comes after its end
        let _ = done.send(result);
    });
    let version =
        installed.await.map_err(|e| RpcError::internal(e.to_string()))?.map_err(|e| match e.kind.as_str() {
            "needs_login" if !cfg!(windows) => e.with_hint(format!("in a terminal: apc machine login {}", m.name)),
            _ => e,
        })?;
    let old = updating.old.lock().unwrap().take();
    let back = crate::remote::redialed(&updating.core, &m.id, old.as_ref()).await;
    // What its core said in the hello of the new line.
    let answers = updating.core.lock().machines.iter().find(|now| now.id == m.id).map(|now| now.version.clone());
    let not_back = match (back, answers) {
        (Ok(()), Some(answers)) if answers == env!("CARGO_PKG_VERSION") => None,
        (Ok(()), answers) => Some(format!("the one that answers is {}", answers.unwrap_or_default())),
        (Err(why), _) => Some(why),
    };
    if let Some(why) = not_back {
        let message = format!("{} has {version} now, but its core didn't come back: {why}", m.name);
        return Err(RpcError::new("unavailable", message, "apc machine ls shows its line"));
    }
    Ok(MachineUpdateResult { machine: m.name, version })
}
