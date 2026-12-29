//! Unix local IPC: `AF_UNIX` sockets by default, with automatic loopback TCP
//! fallback when the environment blocks `AF_UNIX` (`EPERM`/`EACCES`/`EAFNOSUPPORT`).

use super::tcp;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::path::Path;

/// A connection to a core or a holder (blocking).
pub enum Stream {
    Unix(std::os::unix::net::UnixStream),
    Tcp(std::net::TcpStream),
}

impl Stream {
    pub fn try_clone(&self) -> io::Result<Self> {
        match self {
            Self::Unix(s) => s.try_clone().map(Self::Unix),
            Self::Tcp(s) => s.try_clone().map(Self::Tcp),
        }
    }

    pub fn shutdown(&self, how: std::net::Shutdown) -> io::Result<()> {
        match self {
            Self::Unix(s) => s.shutdown(how),
            Self::Tcp(s) => s.shutdown(how),
        }
    }

    pub fn set_read_timeout(&self, dur: Option<std::time::Duration>) -> io::Result<()> {
        match self {
            Self::Unix(s) => s.set_read_timeout(dur),
            Self::Tcp(s) => s.set_read_timeout(dur),
        }
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn set_write_timeout(&self, dur: Option<std::time::Duration>) -> io::Result<()> {
        match self {
            Self::Unix(s) => s.set_write_timeout(dur),
            Self::Tcp(s) => s.set_write_timeout(dur),
        }
    }

    /// Unix sockets can probe peer read-close after `SHUT_WR`; TCP cannot.
    pub fn supports_half_close(&self) -> bool {
        matches!(self, Self::Unix(_))
    }

    #[cfg(test)]
    pub fn pair() -> io::Result<(Self, Self)> {
        let (a, b) = std::os::unix::net::UnixStream::pair()?;
        Ok((Self::Unix(a), Self::Unix(b)))
    }
}

impl Read for &Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Unix(s) => (&*s).read(buf),
            Stream::Tcp(s) => (&*s).read(buf),
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        (&*self).read(buf)
    }
}

impl Write for &Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Unix(s) => (&*s).write(buf),
            Stream::Tcp(s) => (&*s).write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Stream::Unix(s) => (&*s).flush(),
            Stream::Tcp(s) => (&*s).flush(),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        (&*self).write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        (&*self).flush()
    }
}

enum ListenerInner {
    Unix(std::os::unix::net::UnixListener),
    Tcp(tcp::SyncTcpListener),
}

pub struct Listener(ListenerInner);

impl Listener {
    pub fn incoming(&self) -> impl Iterator<Item = io::Result<Stream>> + '_ {
        std::iter::from_fn(move || {
            Some(match &self.0 {
                ListenerInner::Unix(l) => loop {
                    match l.accept() {
                        Ok((s, _)) if !admitted(&s) => {}
                        accepted => break accepted.map(|(s, _)| Stream::Unix(s)),
                    }
                },
                ListenerInner::Tcp(l) => l.accept().map(Stream::Tcp),
            })
        })
    }
}

pub fn connect(path: &Path) -> io::Result<Stream> {
    if tcp::is_tcp_endpoint(path)? {
        return tcp::connect(path).map(Stream::Tcp);
    }
    let stream = std::os::unix::net::UnixStream::connect(path)?;
    // In a folder others can write to, anyone could have put a socket there first.
    if !admitted(&stream) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is another user's socket", path.display()),
        ));
    }
    Ok(Stream::Unix(stream))
}

/// Binds a socket only this user can open, from the moment it exists: made in a folder of its
/// own, then moved to `path`. (A umask would also change what other threads create meanwhile.)
fn bind_private(path: &Path, replace: bool) -> io::Result<std::os::unix::net::UnixListener> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    // Shorter than a holder's name beside it, so it always fits.
    let dir = path.with_file_name(format!(".apc-{}", &crate::platform::random_hex()[..8]));
    let made = dir.join("s");
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    let bound = std::os::unix::net::UnixListener::bind(&made).and_then(|listener| {
        std::fs::set_permissions(&made, std::fs::Permissions::from_mode(0o600))?;
        match replace {
            true => std::fs::rename(&made, path)?,
            false => super::rename_noreplace(&made, path)?,
        }
        Ok(listener)
    });
    let _ = std::fs::remove_file(&made);
    let _ = std::fs::remove_dir(&dir);
    bound
}

/// Whether the other side of a connection may talk to us: this user, or root.
fn may_connect(peer: libc::uid_t, me: libc::uid_t) -> bool {
    peer == me || peer == 0
}

/// Checked before a byte is read. An unknown user is nobody we know.
fn admitted(stream: &impl AsRawFd) -> bool {
    peer_uid(stream.as_raw_fd()).is_ok_and(|peer| may_connect(peer, unsafe { libc::geteuid() }))
}

#[cfg(target_os = "macos")]
fn peer_uid(fd: i32) -> io::Result<libc::uid_t> {
    let (mut uid, mut gid) = (libc::uid_t::MAX, 0); // nobody, until the system says who
    match unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } {
        0 => Ok(uid),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(not(target_os = "macos"))]
fn peer_uid(fd: i32) -> io::Result<libc::uid_t> {
    let mut peer: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut peer).cast(), &mut len) };
    if rc == 0 { Ok(peer.uid) } else { Err(io::Error::last_os_error()) }
}

fn fallback_error(unix_err: io::Error, tcp_err: io::Error) -> io::Error {
    io::Error::new(unix_err.kind(), format!("{unix_err}; loopback TCP fallback failed: {tcp_err}"))
}

pub fn listen(path: &Path) -> io::Result<Listener> {
    if tcp::force_tcp() {
        return tcp::SyncTcpListener::bind(path).map(|l| Listener(ListenerInner::Tcp(l)));
    }
    match bind_private(path, false) {
        Ok(l) => Ok(Listener(ListenerInner::Unix(l))),
        Err(err) if tcp::should_fallback(&err) => tcp::SyncTcpListener::bind(path)
            .map(|l| Listener(ListenerInner::Tcp(l)))
            .map_err(|tcp_err| fallback_error(err, tcp_err)),
        Err(err) => Err(err),
    }
}

pub enum AsyncRead {
    Unix(tokio::net::unix::OwnedReadHalf),
    Tcp(tokio::net::tcp::OwnedReadHalf),
}

impl tokio::io::AsyncRead for AsyncRead {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Unix(s) => std::pin::Pin::new(s).poll_read(cx, buf),
            Self::Tcp(s) => std::pin::Pin::new(s).poll_read(cx, buf),
        }
    }
}

pub enum AsyncWrite {
    Unix(tokio::net::unix::OwnedWriteHalf),
    Tcp(tokio::net::tcp::OwnedWriteHalf),
}

impl tokio::io::AsyncWrite for AsyncWrite {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Unix(s) => std::pin::Pin::new(s).poll_write(cx, buf),
            Self::Tcp(s) => std::pin::Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Unix(s) => std::pin::Pin::new(s).poll_flush(cx),
            Self::Tcp(s) => std::pin::Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Unix(s) => std::pin::Pin::new(s).poll_shutdown(cx),
            Self::Tcp(s) => std::pin::Pin::new(s).poll_shutdown(cx),
        }
    }
}

/// Read EOF can be a caller's SHUT_WR on Unix sockets: probe the reply side without sending bytes.
/// On loopback TCP, a 0-byte send cannot detect peer close, so read EOF means disconnect.
pub async fn reply_closed(read: &AsyncRead) {
    let AsyncRead::Unix(read) = read else {
        return;
    };
    loop {
        let result = unsafe {
            libc::send(read.as_ref().as_raw_fd(), std::ptr::null(), 0, libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL)
        };
        if result < 0
            && matches!(
                io::Error::last_os_error().raw_os_error(),
                Some(libc::EPIPE | libc::ECONNRESET | libc::ENOTCONN)
            )
        {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

enum BoundListenerInner {
    Unix(std::os::unix::net::UnixListener),
    Tcp(tcp::BoundTcp),
}

pub struct BoundListener(BoundListenerInner);

enum AsyncListenerInner {
    Unix(tokio::net::UnixListener),
    Tcp(tcp::AsyncTcpListener),
}

/// The core's socket for clients.
pub struct AsyncListener(AsyncListenerInner);

impl AsyncListener {
    /// Bind before the runtime runs (the core binds, then adopts, then serves).
    pub fn bind(path: &Path) -> io::Result<BoundListener> {
        if tcp::force_tcp() {
            return tcp::bind(path, true).map(|l| BoundListener(BoundListenerInner::Tcp(l)));
        }
        match bind_private(path, true) {
            Ok(listener) => {
                listener.set_nonblocking(true)?;
                Ok(BoundListener(BoundListenerInner::Unix(listener)))
            }
            Err(err) if tcp::should_fallback(&err) => tcp::bind(path, true)
                .map(|l| BoundListener(BoundListenerInner::Tcp(l)))
                .map_err(|tcp_err| fallback_error(err, tcp_err)),
            Err(err) => Err(err),
        }
    }

    pub fn serve(bound: BoundListener) -> io::Result<AsyncListener> {
        match bound.0 {
            BoundListenerInner::Unix(l) => {
                Ok(AsyncListener(AsyncListenerInner::Unix(tokio::net::UnixListener::from_std(l)?)))
            }
            BoundListenerInner::Tcp(l) => Ok(AsyncListener(AsyncListenerInner::Tcp(tcp::AsyncTcpListener::serve(l)?))),
        }
    }

    pub async fn accept(&mut self) -> io::Result<(AsyncRead, AsyncWrite)> {
        match &mut self.0 {
            AsyncListenerInner::Unix(l) => loop {
                let (stream, _) = l.accept().await?;
                if admitted(&stream) {
                    let (r, w) = stream.into_split();
                    return Ok((AsyncRead::Unix(r), AsyncWrite::Unix(w)));
                }
            },
            AsyncListenerInner::Tcp(l) => {
                let (r, w) = l.accept().await?;
                Ok((AsyncRead::Tcp(r), AsyncWrite::Tcp(w)))
            }
        }
    }
}

pub fn remove_endpoint(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// Removes the socket (or TCP record) of a listener that is gone, and nothing else. Ok: none is there.
pub fn remove_dead_endpoint(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::FileTypeExt;
    let dead = |path: &Path| {
        if !path.symlink_metadata()?.file_type().is_socket() && !tcp::is_record(path) {
            return Err(io::Error::other("it is no socket of core"));
        }
        match connect(path) {
            Ok(_) => Err(io::Error::other("somebody listens there")),
            Err(e) if matches!(e.kind(), io::ErrorKind::ConnectionRefused | io::ErrorKind::InvalidData) => Ok(()),
            Err(e) => Err(e),
        }
    };
    match dead(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        looked => looked?,
    }
    // Another core can bind the same path just now: only what was moved away is looked at and removed.
    let aside = path.with_file_name(format!(".apc-{}", &crate::platform::random_hex()[..8]));
    std::fs::rename(path, &aside)?;
    match dead(&aside) {
        Ok(()) => std::fs::remove_file(&aside),
        Err(e) => super::rename_noreplace(&aside, path).and(Err(e)),
    }
}

/// Removes core's own link to an SSH agent. Ok: none is there.
pub fn remove_agent_link(link: &Path) -> io::Result<()> {
    match link.symlink_metadata() {
        Ok(found) if found.file_type().is_symlink() => std::fs::remove_file(link),
        Ok(_) => Err(io::Error::other("it is no link of core")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_user_and_root_may_connect() {
        assert!(may_connect(501, 501) && may_connect(0, 501) && may_connect(0, 0));
        assert!(!may_connect(502, 501) && !may_connect(501, 0) && !may_connect(u32::MAX, 501));
        let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
        assert_eq!(peer_uid(a.as_raw_fd()).unwrap(), unsafe { libc::geteuid() });
        assert!(admitted(&b));
        assert!(!admitted(&std::fs::File::open("/dev/null").unwrap()), "no known user");
    }

    #[test]
    fn a_private_socket_never_takes_anothers_place_unless_told_to() {
        let dir = crate::test_tmp().join(format!("apc-ipc-{}", &crate::platform::random_hex()[..8]));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("h.sock");
        let _first = bind_private(&path, false).unwrap();
        assert_eq!(bind_private(&path, false).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        let second = bind_private(&path, true).unwrap();
        let _client = connect(&path).unwrap();
        assert!(admitted(&second.accept().unwrap().0));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "nothing else is left");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_a_socket_nobody_listens_on_is_removed() {
        let dir = crate::test_tmp().join(format!("apc-ipc-{}", &crate::platform::random_hex()[..8]));
        std::fs::create_dir(&dir).unwrap();
        let [live, dead, file, missing] = ["live", "dead", "file", "missing"].map(|name| dir.join(name));
        let _listener = bind_private(&live, false).unwrap();
        drop(bind_private(&dead, false).unwrap());
        // On macOS a program another test starts just now can hold it for a moment.
        while connect(&dead).is_ok() {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        std::fs::write(&file, "notes").unwrap();
        let removed = [&live, &dead, &file, &missing].map(|path| remove_dead_endpoint(path).is_ok());
        assert_eq!(removed, [false, true, false, true]);
        assert!(connect(&live).is_ok() && file.exists());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "nothing else is left");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
