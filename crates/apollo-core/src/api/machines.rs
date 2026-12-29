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

/// Whether `now` is the machine `m` was: a device may get its id only with its first hello.
fn same(now: &Machine, m: &Machine) -> bool {
    if m.is_network() { now.target == m.target } else { now.id == m.id }
}

/// The machine's record now: it may have another name or id since.
fn record_of(core: &Core, m: &Machine) -> Result<MachineView, RpcError> {
    let st = core.lock();
    let found = crate::remote::records(&st).into_iter().find(|r| same(&r.machine, m));
    found.ok_or_else(|| crate::machines::unknown(&st.machines, &m.name))
}

/// Saved first: a pause that would be gone after a restart is none.
async fn set_paused(core: &Arc<Core>, m: &Machine, paused: bool) -> Result<(), RpcError> {
    let not_saved = |e: std::io::Error| RpcError::internal(format!("cannot save it, nothing changed: {e}"));
    let net = core.network().filter(|_| m.is_network());
    if let Some(net) = &net {
        net.set_paused(core, &m.target, paused).await.map_err(not_saved)?;
    }
    let mut st = core.lock();
    let mut machines = st.machines.clone();
    let saved = machines.iter_mut().find(|saved| same(saved, m));
    let Some(saved) = saved else { return Err(crate::machines::unknown(&st.machines, &m.name)) };
    saved.paused = paused;
    let id = saved.id.clone();
    if net.is_none() {
        crate::machines::try_save(&core.paths.state, &machines).map_err(not_saved)?;
    }
    *st.machines = machines;
    if paused {
        crate::remote::forget(core, &mut st, &id, br#"{"reason":"disconnected"}"#);
        crate::logs::info!("machine {} paused", m.name);
    }
    Ok(())
}

pub(super) async fn machine_connect(core: Ctx<'_>, p: MachineParams) -> Result<MachineView, RpcError> {
    let m = named(core, &p.machine)?;
    if m.paused {
        if from_afar(core) {
            return Err(own_clients_only("ending a pause is"));
        }
        set_paused(core, &m, false).await?;
    }
    let mut now = record_of(core, &m)?;
    if now.state != "connected" {
        crate::remote::keep_up(core.core, now.machine.id.clone());
        loop {
            crate::remote::dialed(core, &now.machine.id).await;
            let dialed = std::mem::replace(&mut now, record_of(core, &m)?);
            if now.machine.id == dialed.machine.id {
                break;
            }
        }
    }
    Ok(now)
}

pub(super) async fn machine_disconnect(core: Ctx<'_>, p: MachineParams) -> Result<MachineView, RpcError> {
    if from_afar(core) {
        return Err(own_clients_only("pausing a machine is"));
    }
    let m = named(core, &p.machine)?;
    set_paused(core, &m, true).await?;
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
    let crate::machines::Installed { version, .. } =
        installed.await.map_err(|e| RpcError::internal(e.to_string()))?.map_err(|e| match e.kind.as_str() {
            "needs_login" if !cfg!(windows) => e.with_hint(format!("in a terminal: apc machine login {}", m.name)),
            _ => e,
        })?;
    let old = updating.old.lock().unwrap().take();
    let ours = env!("CARGO_PKG_VERSION");
    let not_back = match crate::remote::redialed(&updating.core, &m.id, old.as_ref()).await {
        Ok(Some(answers)) if answers == ours => None,
        Ok(Some(answers)) => Some(format!("the one that answers is {answers}")),
        Ok(None) => Some("the one that answers doesn't say its version".into()),
        Err(why) => Some(why),
    };
    if let Some(why) = not_back {
        let message = format!("{} has {version} now, but its core didn't come back: {why}", m.name);
        return Err(RpcError::new("unavailable", message, "apc machine ls shows its line"));
    }
    crate::logs::info!("machine {} updated, its core is {ours} now", m.name);
    Ok(MachineUpdateResult { machine: m.name, version })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn connecting_answers_with_the_id_the_first_hello_gave() {
        let root = crate::test_tmp().join(format!("apc-connect-id-{}", crate::platform::random_hex()));
        let paths = crate::paths::Paths {
            socket: root.join("core.sock"),
            holder_socket: root.join("holder.sock"),
            state: root.clone(),
            config: root.join("config.toml"),
        };
        paths.create_dirs().unwrap();
        let core = Core::start(paths, CoreInfo { id: "here".into(), name: "here".into() }).unwrap();
        let target = format!("{}{}", crate::network::TARGET, iroh::SecretKey::generate().public());
        let device = json!({"name": "box", "target": target, "id": target, "host": "", "version": "", "session": null});
        core.lock().machines.push(serde_json::from_value(device).unwrap());
        // Between the dial and its answer, as `bind_peer_core` does it.
        let hello = tokio::spawn({
            let core = core.clone();
            async move {
                let mut st = core.lock();
                st.machines[0].id = "its-own".into();
                st.lines.clear();
                st.lines.insert("its-own".into(), LineState::NeedsUpdate { since_ms: 1 });
                core.changed.notify_waiters();
            }
        });
        let call = Call { core: &core, conn: None, peer: None, plain: None, can_wait: true };
        let answer = machine_connect(&call, MachineParams { machine: "box".into() }).await;
        hello.await.unwrap();
        let answer = answer.unwrap_or_else(|e| panic!("{}", e.message));
        assert_eq!((answer.machine.id.as_str(), answer.state.as_str()), ("its-own", "needs_update"));
        drop(core);
        let _ = std::fs::remove_dir_all(root);
    }
}
