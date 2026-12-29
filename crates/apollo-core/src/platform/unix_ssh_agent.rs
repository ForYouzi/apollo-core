//! A forwarded SSH agent ends with the connection that brought it. So programs get a path that
//! stays: a link beside core's socket, which core points at the agent in use.

use crate::rpc::RpcError;
use std::collections::BTreeMap;
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

const VAR: &str = "SSH_AUTH_SOCK";

fn inherited() -> Option<PathBuf> {
    std::env::var_os(VAR).filter(|path| !path.is_empty()).map(PathBuf::from)
}

fn in_ssh_login() -> bool {
    super::SSH_LOGIN.iter().any(|name| std::env::var_os(name).is_some())
}

/// The agent of the SSH login this process runs in. Not when that login came from this very machine:
/// its agent can be the one core gives here, and then each would ask the other forever.
pub(crate) fn forwarded_ssh_agent() -> Option<String> {
    let from_here = std::env::var("SSH_CONNECTION").is_ok_and(|connection| came_from_here(&connection));
    inherited().filter(|_| in_ssh_login() && !from_here)?.into_os_string().into_string().ok()
}

/// `SSH_CONNECTION`: the client's address and port, then the server's.
fn came_from_here(connection: &str) -> bool {
    let mut parts = connection.split_whitespace();
    parts.next().is_some_and(|client| parts.nth(1) == Some(client))
}

pub(crate) struct SshAgents {
    link: PathBuf,
    /// What core was started with, unless that was forwarded too.
    own: Option<PathBuf>,
    /// The connection that registered each one, the newest last.
    registered: Mutex<Vec<(usize, PathBuf)>>,
}

impl SshAgents {
    pub(crate) fn new(link: PathBuf) -> Self {
        let agents = SshAgents { link, own: inherited().filter(|_| !in_ssh_login()), registered: Mutex::default() };
        // Left for programs that run on; the connections of the core before this one are gone.
        if agents.private() && agents.linked() {
            agents.select(&[]);
        }
        agents
    }

    /// Returns whether programs now reach this agent: false when it doesn't answer.
    pub(crate) fn register(&self, conn: usize, path: &str) -> Result<bool, RpcError> {
        let uid = unsafe { libc::geteuid() };
        if !self.private() {
            return Err(RpcError::new(
                "unavailable",
                format!("others can enter the folder of {}", self.link.display()),
                "make it private (chmod 700), or put core's socket in a private folder",
            ));
        }
        let place = |path: &Path| Some((path.parent()?.canonicalize().ok()?, path.file_name()?.to_owned()));
        if place(Path::new(path)) == place(&self.link) {
            return Err(RpcError::invalid_params(format!("{path} is where programs find the agent, not an agent")));
        }
        let agent = accept(Path::new(path), uid).map_err(RpcError::invalid_params)?;
        let mut registered = self.lock();
        registered.retain(|one| *one != (conn, agent.clone()));
        registered.push((conn, agent.clone()));
        Ok(self.select(&registered) == Some(agent))
    }

    /// The connection ended, and its agents with it.
    pub(crate) fn ended(&self, conn: usize) {
        let mut registered = self.lock();
        let used = self.link.read_link().ok();
        let used_ended = registered.iter().any(|(of, agent)| *of == conn && Some(agent) == used.as_ref());
        registered.retain(|(of, _)| *of != conn);
        if used_ended {
            self.select(&registered);
        }
    }

    /// Puts the link into the environment of a program about to start, while there is one.
    pub(crate) fn give(&self, env: &mut BTreeMap<String, String>) {
        let registered = self.lock();
        // Where others can write, a link there may be anyone's.
        if !self.private() || registered.is_empty() && !self.linked() {
            return;
        }
        // Any of them may have ended without a word, and left its socket.
        self.select(&registered);
        if self.linked()
            && let Some(link) = self.link.to_str()
        {
            env.insert(VAR.into(), link.into());
        }
    }

    fn lock(&self) -> MutexGuard<'_, Vec<(usize, PathBuf)>> {
        self.registered.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Whether only this user can put something where the link is.
    fn private(&self) -> bool {
        let folder = self.link.parent().and_then(|folder| folder.metadata().ok());
        folder.is_some_and(|folder| folder.uid() == unsafe { libc::geteuid() } && folder.mode() & 0o077 == 0)
    }

    fn linked(&self) -> bool {
        self.link.symlink_metadata().is_ok()
    }

    /// Points the link at the newest agent that answers, else at core's own, else removes it.
    fn select(&self, registered: &[(usize, PathBuf)]) -> Option<PathBuf> {
        let uid = unsafe { libc::geteuid() };
        let newest_first = registered.iter().rev().map(|(_, agent)| agent).filter(|agent| accept(agent, uid).is_ok());
        let used = newest_first.chain(&self.own).find(|agent| self.lead_to(agent)).cloned();
        if used.is_none() {
            let _ = std::fs::remove_file(&self.link);
        }
        used
    }

    /// Asks through the next link: an agent's own path may be longer than a socket address.
    fn lead_to(&self, agent: &Path) -> bool {
        let mut next = self.link.clone().into_os_string();
        next.push(".tmp");
        let next = PathBuf::from(next);
        let _ = std::fs::remove_file(&next);
        let led =
            symlink(agent, &next).is_ok() && connect_now(&next).is_ok() && std::fs::rename(&next, &self.link).is_ok();
        if !led {
            let _ = std::fs::remove_file(&next);
        }
        // Core's own can be this very link, when it was started from one of its terminals.
        led && is_socket(&self.link)
    }
}

fn is_socket(path: &Path) -> bool {
    path.metadata().is_ok_and(|file| file.file_type().is_socket())
}

/// Connects or fails, but never waits for a listener that is busy.
pub(super) fn connect_now(path: &Path) -> io::Result<socket2::Socket> {
    let socket = socket2::Socket::new(socket2::Domain::UNIX, socket2::Type::STREAM, None)?;
    socket.set_nonblocking(true)?;
    socket.connect(&socket2::SockAddr::unix(path)?)?;
    Ok(socket)
}

/// The real path of `uid`'s socket at `path`, if no other user's folder is on the way.
fn accept(path: &Path, uid: u32) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err(format!("{} is not an absolute path", path.display()));
    }
    let failed = |e: io::Error| format!("{}: {e}", path.display());
    let real = path.canonicalize().map_err(failed)?;
    for folder in real.ancestors().skip(1) {
        if ![uid, 0].contains(&folder.metadata().map_err(failed)?.uid()) {
            return Err(format!("{} is in another user's folder", path.display()));
        }
    }
    let file = real.metadata().map_err(failed)?;
    if !file.file_type().is_socket() {
        return Err(format!("{} is not a socket", path.display()));
    }
    if file.uid() != uid {
        return Err(format!("{} is another user's socket", path.display()));
    }
    Ok(real)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn another_users_socket_or_folder_is_refused() {
        let uid = unsafe { libc::geteuid() };
        let folder = crate::test_tmp().join(format!("apc-agent-{}", crate::platform::random_hex()));
        std::fs::create_dir(&folder).unwrap();
        let (inside, beside) = (folder.join("agent"), folder.with_extension("agent"));
        let _listeners = [UnixListener::bind(&inside).unwrap(), UnixListener::bind(&beside).unwrap()];
        for path in [&inside, &beside] {
            assert_eq!(accept(path, uid), Ok(path.canonicalize().unwrap()));
        }
        assert!(accept(&beside, uid + 1).unwrap_err().contains("another user's socket"));
        // Root's folders are fine for everybody.
        let refused = if uid == 0 { "another user's socket" } else { "another user's folder" };
        assert!(accept(&inside, uid + 1).unwrap_err().contains(refused));
        std::fs::remove_dir_all(folder).unwrap();
        std::fs::remove_file(beside).unwrap();
    }

    #[test]
    fn a_login_from_this_very_machine_brings_no_agent() {
        assert!(came_from_here("127.0.0.1 50000 127.0.0.1 22") && came_from_here("10.0.0.2 1 10.0.0.2 22"));
        assert!(!came_from_here("10.0.0.1 50000 10.0.0.2 22") && !came_from_here("") && !came_from_here("10.0.0.1"));
    }

    #[test]
    fn a_busy_agent_is_not_waited_for() {
        use std::os::fd::AsRawFd;
        let path = crate::test_tmp().join(format!("apc-agent-{}", crate::platform::random_hex()));
        let listener = UnixListener::bind(&path).unwrap();
        assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 1) }, 0);
        // It accepts nobody, so only a few connections fit.
        let waiting: Vec<_> = (0..100).map_while(|_| connect_now(&path).ok()).collect();
        assert!((1..100).contains(&waiting.len()), "{}", waiting.len());
        std::fs::remove_file(path).unwrap();
    }
}
