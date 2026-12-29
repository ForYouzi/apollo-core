//! A forwarded SSH agent ends with the connection that brought it. So programs get a path that
//! stays: a link beside core's socket, which core points at the agent in use.

use crate::rpc::RpcError;
use std::collections::BTreeMap;
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

const VAR: &str = "SSH_AUTH_SOCK";
/// An agent can die while the line that brought it stays up, and nobody tells core.
const LOOK_AGAIN: Duration = Duration::from_secs(30);

fn inherited() -> Option<PathBuf> {
    std::env::var_os(VAR).filter(|path| !path.is_empty()).map(PathBuf::from)
}

fn in_ssh_login() -> bool {
    super::SSH_LOGIN.iter().any(|name| std::env::var_os(name).is_some())
}

/// The agent of the SSH login this process runs in. Not when that login came from this very machine:
/// its agent can be the one core gives here, and then each would ask the other forever. A core that
/// this process starts doesn't get that one either.
pub(crate) fn forwarded_ssh_agent() -> Option<String> {
    if std::env::var("SSH_CONNECTION").is_ok_and(|connection| came_from_here(&connection)) {
        // SAFETY: `apc connect` asks before it starts any thread.
        unsafe { std::env::remove_var(VAR) };
    }
    inherited().filter(|_| in_ssh_login())?.into_os_string().into_string().ok()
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
    /// Those that `keep_looking` found with nothing behind them. Locked after `registered`.
    hung_up: Mutex<Vec<PathBuf>>,
    chosen: tokio::sync::Notify,
}

impl SshAgents {
    pub(crate) fn new(link: PathBuf) -> Self {
        let own = inherited().filter(|_| !in_ssh_login());
        let agents = SshAgents {
            link,
            own,
            registered: Mutex::default(),
            hung_up: Mutex::default(),
            chosen: tokio::sync::Notify::new(),
        };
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
        self.hung_up().retain(|one| *one != agent);
        self.chosen.notify_one();
        Ok(self.select(&registered) == Some(agent))
    }

    /// Runs as long as core. After each choice, and now and then, it looks whether the agent in use is
    /// really there, and chooses again. Apart from the choice, so that no program waits for it.
    pub(crate) async fn keep_looking(&self) {
        loop {
            let _ = tokio::time::timeout(LOOK_AGAIN, self.chosen.notified()).await;
            if !self.linked() {
                continue;
            }
            let newest_first: Vec<_> =
                self.lock().iter().rev().map(|(_, agent)| agent).chain(&self.own).cloned().collect();
            let mut hung_up = Vec::new();
            for agent in newest_first {
                match hangs_up(&agent).await {
                    Ok(true) => hung_up.push(agent),
                    Ok(false) => break,
                    Err(_) => {} // `select` sees that by itself
                }
            }
            let registered = self.lock();
            *self.hung_up() = hung_up;
            if self.private() {
                self.select(&registered);
            }
        }
    }

    /// The connection ended, and its agents with it.
    pub(crate) fn ended(&self, conn: usize) {
        let mut registered = self.lock();
        let used = self.link.read_link().ok();
        let used_ended = registered.iter().any(|(of, agent)| *of == conn && Some(agent) == used.as_ref());
        registered.retain(|(of, _)| *of != conn);
        if used_ended && self.private() {
            self.chosen.notify_one();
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
        self.chosen.notify_one();
        if self.linked()
            && let Some(link) = self.link.to_str()
        {
            env.insert(VAR.into(), link.into());
        }
    }

    fn lock(&self) -> MutexGuard<'_, Vec<(usize, PathBuf)>> {
        self.registered.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn hung_up(&self) -> MutexGuard<'_, Vec<PathBuf>> {
        self.hung_up.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Whether only this user can put something where the link is.
    fn private(&self) -> bool {
        self.link.parent().is_some_and(|folder| only_mine(folder, unsafe { libc::geteuid() }))
    }

    fn linked(&self) -> bool {
        self.link.symlink_metadata().is_ok()
    }

    /// Points the link at the newest agent that answers, else at core's own, else removes it.
    fn select(&self, registered: &[(usize, PathBuf)]) -> Option<PathBuf> {
        let uid = unsafe { libc::geteuid() };
        let newest_first = registered.iter().rev().map(|(_, agent)| agent).filter(|agent| accept(agent, uid).is_ok());
        let hung_up = self.hung_up();
        let used = newest_first.chain(&self.own).find(|agent| !hung_up.contains(agent) && self.lead_to(agent)).cloned();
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

/// Whether `folder` is `uid`'s alone, and nobody else can put another in its place.
fn only_mine(folder: &Path, uid: u32) -> bool {
    let kept = |path: &Path| {
        let trusted = |file: std::fs::Metadata| [uid, 0].contains(&file.uid());
        // A link is as good as its owner; in a sticky folder others can't rename what isn't theirs.
        path.symlink_metadata().is_ok_and(trusted)
            && path.metadata().is_ok_and(|to| {
                // Whom a person's own folder lets in by its group is that person's choice.
                let others = if to.uid() == uid { 0o002 } else { 0o022 };
                let mode = to.mode();
                trusted(to) && (mode & others == 0 || mode & 0o1000 != 0)
            })
    };
    let (Ok(folder), Ok(real)) = (std::path::absolute(folder), folder.canonicalize()) else { return false };
    folder.symlink_metadata().is_ok_and(|f| f.is_dir() && f.uid() == uid && f.mode() & 0o077 == 0)
        && folder.ancestors().skip(1).chain(real.ancestors().skip(1)).all(kept)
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

/// Whether the other end closes a connection on which nothing was said, as sshd does when the agent
/// it stands for is gone: it hears so after a round trip. An agent waits to be asked.
async fn hangs_up(agent: &Path) -> io::Result<bool> {
    use tokio::io::AsyncReadExt;
    let mut stream = tokio::net::UnixStream::from_std(connect_now(agent)?.into())?;
    let end = tokio::time::timeout(Duration::from_secs(1), stream.read_u8()).await;
    Ok(matches!(end, Ok(Err(_))))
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
    fn a_folder_is_private_only_when_nobody_can_swap_it() {
        use std::os::unix::fs::PermissionsExt;
        let uid = unsafe { libc::geteuid() };
        let root = crate::test_tmp().join(format!("apc-agent-{}", crate::platform::random_hex()));
        let (shared, own) = (root.join("shared"), root.join("shared/own"));
        std::fs::create_dir_all(&own).unwrap();
        let mode = |path: &Path, mode| std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        mode(&own, 0o700);
        for (of_shared, private) in [(0o755, true), (0o1777, true), (0o777, false)] {
            mode(&shared, of_shared);
            assert_eq!(only_mine(&own, uid), private, "{of_shared:o}");
        }
        mode(&shared, 0o1777);
        symlink(&own, shared.join("link")).unwrap();
        assert!(!only_mine(&shared.join("link"), uid), "a link can come to lead elsewhere");
        // A safe link that leads through a folder where others can swap things.
        mode(&shared, 0o777);
        std::fs::create_dir(own.join("in")).unwrap();
        mode(&own.join("in"), 0o700);
        symlink(&own, root.join("around")).unwrap();
        assert!(!only_mine(&root.join("around/in"), uid));
        mode(&shared, 0o1777);
        assert!(only_mine(&root.join("around/in"), uid));
        mode(&own, 0o750);
        assert!(!only_mine(&own, uid));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_login_from_this_very_machine_brings_no_agent() {
        assert!(came_from_here("127.0.0.1 50000 127.0.0.1 22") && came_from_here("10.0.0.2 1 10.0.0.2 22"));
        assert!(!came_from_here("10.0.0.1 50000 10.0.0.2 22") && !came_from_here("") && !came_from_here("10.0.0.1"));
    }

    #[tokio::test(start_paused = true)]
    async fn an_agent_that_dies_is_replaced_though_no_program_starts() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::{Arc, atomic::AtomicBool, atomic::Ordering::SeqCst};
        let root = crate::test_tmp().join(format!("apc-agent-{}", crate::platform::random_hex()));
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let gone = Arc::new(AtomicBool::new(false));
        let [one, two] = [("one", Arc::default()), ("two", gone.clone())].map(|(name, gone)| {
            let path = root.join(name);
            let listener = tokio::net::UnixListener::bind(&path).unwrap();
            tokio::spawn(async move {
                let mut open = Vec::new();
                while let Ok((stream, _)) = listener.accept().await {
                    if !gone.load(SeqCst) {
                        open.push(stream);
                    }
                }
            });
            path.canonicalize().unwrap()
        });
        let agents = Arc::new(SshAgents {
            link: root.join("link"),
            own: None,
            registered: Mutex::default(),
            hung_up: Mutex::default(),
            chosen: tokio::sync::Notify::new(),
        });
        for (conn, agent) in [&one, &two].into_iter().enumerate() {
            assert!(agents.register(conn, agent.to_str().unwrap()).unwrap());
        }
        let looking = agents.clone();
        tokio::spawn(async move { looking.keep_looking().await });
        tokio::time::sleep(LOOK_AGAIN * 2).await;
        assert_eq!(agents.link.read_link().unwrap(), two);
        gone.store(true, SeqCst);
        tokio::time::sleep(LOOK_AGAIN * 2).await;
        assert_eq!(agents.link.read_link().unwrap(), one);
        std::fs::remove_dir_all(root).unwrap();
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
