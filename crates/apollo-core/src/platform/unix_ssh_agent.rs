//! A forwarded SSH agent ends with the connection that brought it. So programs get a path that
//! stays: a link beside core's socket, which core points at the agent in use.

use crate::rpc::RpcError;
use std::collections::BTreeMap;
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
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

struct Agent {
    /// The connection that registered it. None: what core was started with, unless that was forwarded too.
    conn: Option<usize>,
    path: PathBuf,
    /// What the last look at it found: it takes connections, but nothing is behind it.
    hung_up: AtomicBool,
}

impl Agent {
    fn new(conn: Option<usize>, path: PathBuf) -> Arc<Agent> {
        Arc::new(Agent { conn, path, hung_up: AtomicBool::new(false) })
    }
}

pub(crate) struct SshAgents {
    link: PathBuf,
    /// The newest last, and core's own first.
    agents: Mutex<Vec<Arc<Agent>>>,
    chosen: tokio::sync::Notify,
}

impl SshAgents {
    pub(crate) fn new(link: PathBuf) -> Self {
        SshAgents::with(link, inherited().filter(|_| !in_ssh_login()))
    }

    fn with(link: PathBuf, own: Option<PathBuf>) -> Self {
        let own = own.map(|path| Agent::new(None, path)).into_iter().collect();
        let agents = SshAgents { link, agents: Mutex::new(own), chosen: tokio::sync::Notify::new() };
        // Left for programs that run on; the connections of the core before this one are gone.
        if agents.private() && agents.linked() {
            agents.select(&agents.lock());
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
        let mut agents = self.lock();
        agents.retain(|one| one.conn != Some(conn) || one.path != agent);
        agents.push(Agent::new(Some(conn), agent.clone()));
        self.chosen.notify_one();
        Ok(self.select(&agents) == Some(agent))
    }

    /// Runs as long as core. After each choice, and now and then, it looks whether the agent in use is
    /// really there, and chooses again. Apart from the choice, so that no program waits for it.
    pub(crate) async fn keep_looking(&self) {
        loop {
            let _ = tokio::time::timeout(LOOK_AGAIN, self.chosen.notified()).await;
            let newest_first: Vec<_> = self.lock().iter().rev().cloned().collect();
            for agent in newest_first {
                let connected = {
                    let agents = self.lock();
                    if !self.in_use(&agents) {
                        break;
                    }
                    self.connect(&agent.path).map(|(next, socket)| {
                        let _ = std::fs::remove_file(next);
                        socket
                    })
                };
                let Some(socket) = connected else { continue }; // `prefer` sees that by itself
                let hung_up = hangs_up(socket).await;
                agent.hung_up.store(hung_up, Relaxed);
                if !hung_up {
                    break;
                }
            }
            let agents = self.lock();
            if self.in_use(&agents) {
                self.prefer(&agents);
            }
        }
    }

    /// The connection ended, and its agents with it.
    pub(crate) fn ended(&self, conn: usize) {
        let mut agents = self.lock();
        let used = self.link.read_link().ok();
        let used_ended = agents.iter().any(|one| one.conn == Some(conn) && Some(&one.path) == used.as_ref());
        agents.retain(|one| one.conn != Some(conn));
        if used_ended && self.private() {
            self.chosen.notify_one();
            self.select(&agents);
        }
    }

    /// Puts the link into the environment of a program about to start, while there is one.
    pub(crate) fn give(&self, env: &mut BTreeMap<String, String>) {
        let agents = self.lock();
        if !self.in_use(&agents) {
            return;
        }
        // Any of them may have ended without a word, and left its socket.
        self.select(&agents);
        self.chosen.notify_one();
        if self.linked()
            && let Some(link) = self.link.to_str()
        {
            env.insert(VAR.into(), link.into());
        }
    }

    /// Whether programs have the link, or get it. Where others can write, a link there may be anyone's.
    fn in_use(&self, agents: &[Arc<Agent>]) -> bool {
        self.private() && (agents.iter().any(|one| one.conn.is_some()) || self.linked())
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Arc<Agent>>> {
        self.agents.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Whether only this user can put something where the link is.
    fn private(&self) -> bool {
        self.link.parent().is_some_and(|folder| only_mine(folder, unsafe { libc::geteuid() }))
    }

    fn linked(&self) -> bool {
        self.link.symlink_metadata().is_ok()
    }

    /// Like `prefer`, but removes the link when no agent answers.
    fn select(&self, agents: &[Arc<Agent>]) -> Option<PathBuf> {
        let used = self.prefer(agents);
        if used.is_none() {
            let _ = std::fs::remove_file(&self.link);
        }
        used
    }

    /// Points the link at the newest agent that answers, else at core's own. One that hung up is used
    /// only when all others are gone or did too: it may come back.
    fn prefer(&self, agents: &[Arc<Agent>]) -> Option<PathBuf> {
        let uid = unsafe { libc::geteuid() };
        let mut newest_first: Vec<_> =
            agents.iter().rev().filter(|one| one.conn.is_none() || accept(&one.path, uid).is_ok()).collect();
        newest_first.sort_by_key(|one| one.hung_up.load(Relaxed)); // a stable sort
        newest_first.into_iter().find(|one| self.lead_to(&one.path)).map(|one| one.path.clone())
    }

    fn lead_to(&self, agent: &Path) -> bool {
        let Some((next, _)) = self.connect(agent) else { return false };
        let led = std::fs::rename(&next, &self.link).is_ok();
        if !led {
            let _ = std::fs::remove_file(&next);
        }
        // Core's own can be this very link, when it was started from one of its terminals.
        led && is_socket(&self.link)
    }

    /// Connects through the next link, which it leaves: an agent's own path may be longer than a socket
    /// address. Only while `agents` is locked.
    fn connect(&self, agent: &Path) -> Option<(PathBuf, socket2::Socket)> {
        let mut next = self.link.clone().into_os_string();
        next.push(".tmp");
        let next = PathBuf::from(next);
        let _ = std::fs::remove_file(&next);
        symlink(agent, &next).ok()?;
        match connect_now(&next) {
            Ok(socket) => Some((next, socket)),
            Err(_) => {
                let _ = std::fs::remove_file(&next);
                None
            }
        }
    }
}

/// Removes the link of a core that is gone, if it leads where core lets one lead: by its whole path
/// to a socket, or to what is no more. Ok: none is there.
pub(crate) fn remove_agent_link(link: &Path) -> io::Result<()> {
    let to = match link.read_link() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) if e.kind() == io::ErrorKind::InvalidInput => return Err(io::Error::other("it is no link of core")),
        to => to?,
    };
    let gone = |e: &io::Error| e.kind() == io::ErrorKind::NotFound;
    if to.is_absolute() && (is_socket(link) || link.metadata().is_err_and(|e| gone(&e))) {
        return std::fs::remove_file(link);
    }
    Err(io::Error::other(format!("core has no agent at {}", to.display())))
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
async fn hangs_up(socket: socket2::Socket) -> bool {
    use tokio::io::AsyncReadExt;
    let Ok(mut stream) = tokio::net::UnixStream::from_std(socket.into()) else { return false };
    let end = tokio::time::timeout(Duration::from_secs(1), stream.read_u8()).await;
    matches!(end, Ok(Err(_)))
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
    fn only_a_link_core_could_have_made_is_removed() {
        let folder = crate::test_tmp().join(format!("apc-agent-{}", crate::platform::random_hex()));
        std::fs::create_dir(&folder).unwrap();
        let [agent, gone, file, dir, link] = ["agent", "gone", "file", "dir", "link"].map(|name| folder.join(name));
        let _listener = UnixListener::bind(&agent).unwrap();
        std::fs::write(&file, "").unwrap();
        std::fs::create_dir(&dir).unwrap();
        for (to, removes) in [(&agent, true), (&gone, true), (&file, false), (&dir, false), (&"agent".into(), false)] {
            symlink(to, &link).unwrap();
            assert_eq!(remove_agent_link(&link).is_ok(), removes, "{to:?}");
            assert_eq!(link.symlink_metadata().is_err(), removes, "{to:?}");
            let _ = std::fs::remove_file(&link);
        }
        assert!(remove_agent_link(&link).is_ok() && remove_agent_link(&file).is_err());
        assert!(agent.exists() && file.exists() && dir.exists());
        std::fs::remove_dir_all(folder).unwrap();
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

    /// An agent as sshd stands for it: while it is `gone`, it hangs up on whoever connects.
    #[derive(Default)]
    struct Fake {
        path: PathBuf,
        gone: std::sync::atomic::AtomicBool,
        open: Mutex<Vec<tokio::net::UnixStream>>,
    }

    impl Fake {
        fn new(root: &Path, name: &str) -> std::sync::Arc<Fake> {
            let listener = tokio::net::UnixListener::bind(root.join("new")).unwrap();
            std::fs::rename(root.join("new"), root.join(name)).unwrap();
            let path = root.join(name).canonicalize().unwrap();
            let fake = std::sync::Arc::new(Fake { path, ..Default::default() });
            let serving = fake.clone();
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    if !serving.gone.load(std::sync::atomic::Ordering::SeqCst) {
                        serving.open.lock().unwrap().push(stream);
                    }
                }
            });
            fake
        }

        fn is_gone(&self, gone: bool) {
            self.gone.store(gone, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Agents that no program of this machine is started with, in a private folder; core looks at them.
    fn looked_at() -> (PathBuf, std::sync::Arc<SshAgents>) {
        use std::os::unix::fs::PermissionsExt;
        let root = crate::test_tmp().join(format!("apc-agent-{}", crate::platform::random_hex()));
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let agents = std::sync::Arc::new(SshAgents::with(root.join("link"), None));
        let looking = agents.clone();
        tokio::spawn(async move { looking.keep_looking().await });
        (root, agents)
    }

    #[tokio::test(start_paused = true)]
    async fn an_agent_that_dies_is_replaced_only_by_one_that_works() {
        let (root, agents) = looked_at();
        // Longer than a socket address may be.
        let two = "two".repeat(40);
        let (one, two) = (Fake::new(&root, "one"), Fake::new(&root, &two));
        for (conn, fake) in [&one, &two].into_iter().enumerate() {
            assert!(agents.register(conn, fake.path.to_str().unwrap()).unwrap());
        }
        for (one_gone, two_gone, used) in [
            (false, false, &two),
            (false, true, &one),
            (true, true, &two), // the one it would be without looking
            (false, true, &one),
            (true, false, &two),
        ] {
            one.is_gone(one_gone);
            two.is_gone(two_gone);
            tokio::time::sleep(LOOK_AGAIN * 2).await; // no program starts
            assert_eq!(agents.link.read_link().unwrap(), used.path, "gone: {one_gone} {two_gone}");
        }
        // An agent that starts again removes its socket first. Programs that run have only the link.
        for fake in [&one, &two] {
            std::fs::remove_file(&fake.path).unwrap();
        }
        tokio::time::sleep(LOOK_AGAIN * 2).await;
        assert_eq!(agents.link.read_link().unwrap(), two.path);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_look_counts_only_for_the_registrations_it_looked_at() {
        let (root, agents) = looked_at();
        let [one, two, three] = ["one", "two", "three"].map(|name| Fake::new(&root, name));
        let register = |conn, fake: &Fake| agents.register(conn, fake.path.to_str().unwrap()).unwrap();
        let wait = |ms| tokio::time::sleep(Duration::from_millis(ms));
        register(1, &one);
        register(2, &two);
        wait(500).await; // it is being looked at
        register(2, &two);
        two.open.lock().unwrap().clear(); // hangs up on the look before
        wait(1_200).await; // it went on to `one`, and is at the new `two` now
        assert_eq!(agents.link.read_link().unwrap(), two.path, "registered again since");

        two.is_gone(true);
        wait(60_000).await;
        assert_eq!(agents.link.read_link().unwrap(), one.path);
        register(3, &three);
        wait(60_000).await; // looks at the newest only
        agents.ended(3);
        assert_eq!(agents.link.read_link().unwrap(), one.path, "`two` is still known to hang up");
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
