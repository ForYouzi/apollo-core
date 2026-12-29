//! `ssh_agent.register`: the SSH agent a connection brought, for this session's programs.

use super::*;
use std::sync::Mutex;

type Plain = Mutex<Option<PlainSub>>;

/// Tells a plain connection from every other one while it lasts.
fn plain_key(plain: &Plain) -> usize {
    std::ptr::from_ref(plain) as usize
}

/// A plain connection ended (also one that became framed later).
pub(crate) fn plain_ended(core: &Core, plain: &Plain) {
    core.ssh_agents.ended(plain_key(plain));
}

pub(super) async fn ssh_agent_register(core: Ctx<'_>, p: SshAgentParams) -> Result<SshAgentResult, RpcError> {
    if from_afar(core) {
        return Err(RpcError::new("denied", "register an SSH agent from a client of this core", ""));
    }
    let conn = match (core.conn, core.plain) {
        (Some(conn), _) => crate::remote::conn_key(conn),
        (None, Some(plain)) => plain_key(plain),
        (None, None) => return Err(RpcError::internal("no connection to keep the agent for")),
    };
    let used = core.ssh_agents.register(conn, &p.path).inspect_err(|e| {
        // `apc connect` doesn't ask for an answer.
        let _ = writeln!(std::io::stderr(), "core: SSH agent refused: {}", e.message);
    })?;
    if core.conn.is_some_and(|conn| conn.gone.load(std::sync::atomic::Ordering::SeqCst)) {
        core.ssh_agents.ended(conn); // it ended while this ran
    }
    Ok(SshAgentResult { path: core.paths.ssh_agent().display().to_string(), used })
}
