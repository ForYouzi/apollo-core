//! Windows' SSH agent is a named pipe and isn't forwarded by path: programs keep what they have.

use crate::rpc::RpcError;
use std::collections::BTreeMap;
use std::path::PathBuf;

pub(crate) fn forwarded_ssh_agent() -> Option<String> {
    None
}

pub(crate) fn give_agent_itself(_cmd: &mut std::process::Command, _link: &std::path::Path) {}

pub(crate) struct SshAgents;

impl SshAgents {
    pub(crate) fn new(_link: PathBuf) -> Self {
        SshAgents
    }

    pub(crate) fn register(&self, _conn: usize, _path: &str) -> Result<bool, RpcError> {
        Err(RpcError::new("unavailable", "a forwarded SSH agent can't be used on Windows", ""))
    }

    pub(crate) fn ended(&self, _conn: usize) {}

    pub(crate) fn give(&self, _env: &mut BTreeMap<String, String>) {}
}
