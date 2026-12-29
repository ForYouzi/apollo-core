//! Machines as clients see them.

use super::*;
use schemars::JsonSchema;
use serde::Serialize;

/// A machine as `machine ls` and `ls` show it: its profile and its line now.
#[derive(Serialize, JsonSchema, Clone)]
pub struct MachineView {
    #[serde(flatten)]
    pub machine: Machine,
    /// This machine is a member of your network.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub network: bool,
    /// connecting, connected, disconnected (paused), needs_login, needs_update, unreachable, blocked or inbound_only.
    pub state: String,
    /// Since when it is not connected (ms since the epoch).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// While it is updated: checking, downloading, copying or restarting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updating: Option<String>,
    /// While copying: how much of it is there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<u8>,
    /// When this local SSH entry hides a network member with the same core id, that member's name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shadows_network: Option<String>,
    /// Member public key (hex), for network devices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Whether this network member is an admin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin: Option<bool>,
    /// Inbound access scope, for network devices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inbound: Option<String>,
    /// Outbound access scope, for network devices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outbound: Option<String>,
    /// Member expiry (Unix seconds), for temporary network devices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
}

pub fn view(st: &State, m: &Machine) -> MachineView {
    let (state, since_ms, why) = match st.lines.get(&m.id) {
        _ if m.paused => ("disconnected", None, None),
        None | Some(LineState::Connecting) => ("connecting", None, None),
        Some(LineState::Connected(_)) => ("connected", None, None),
        Some(LineState::NeedsLogin { since_ms }) => ("needs_login", Some(*since_ms), None),
        Some(LineState::NeedsUpdate { since_ms }) => ("needs_update", Some(*since_ms), None),
        Some(LineState::Unreachable { since_ms, why }) => ("unreachable", Some(*since_ms), Some(why.clone())),
    };
    let update = st.updating.get(&m.id);
    MachineView {
        machine: m.clone(),
        network: m.is_network(),
        state: state.into(),
        since_ms,
        why,
        updating: update.map(|u| u.step.into()),
        percent: update.and_then(|u| u.percent),
        shadows_network: None,
        key: None,
        admin: None,
        inbound: None,
        outbound: None,
        expires_at: None,
    }
}

/// An update that runs, by the machine's id: how far it is.
pub struct Update {
    /// What it installs to: two machines here can be two sessions on one.
    pub target: (String, bool),
    pub step: &'static str,
    pub percent: Option<u8>,
}

/// Every machine: those added here, and what the network knows of its members.
pub fn records(st: &State) -> Vec<MachineView> {
    let mut machines = st.machines.iter().map(|m| view(st, m)).collect();
    if let Some(members) = &*st.members {
        members.merge(&mut machines);
    }
    machines
}
