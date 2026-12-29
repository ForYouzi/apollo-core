//! Where a core lives (socket, holder socket, state, config) and how its
//! state files are read and written.

use crate::rpc::RpcError;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Where one core keeps its socket and state. `APC_SESSION` names an isolated core.
pub struct Paths {
    pub socket: PathBuf,
    pub holder_socket: PathBuf,
    pub state: PathBuf,
    pub config: PathBuf,
}

fn xdg(var: &str, fallback: PathBuf) -> PathBuf {
    std::env::var_os(var).filter(|v| !v.is_empty()).map_or(fallback, PathBuf::from)
}

pub(crate) fn config_path(config_home: PathBuf) -> PathBuf {
    xdg("XDG_CONFIG_HOME", config_home).join("apollo-core").join("config.toml")
}

/// The folder with a state folder for each session.
fn sessions_dir() -> PathBuf {
    xdg("XDG_STATE_HOME", crate::platform::data_dirs().0).join("apollo-core")
}

/// `APC_SOCKET`, else `socket` in config: one socket, whatever the session.
fn chosen_socket(config: &Path) -> Option<PathBuf> {
    std::env::var_os("APC_SOCKET")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| crate::config::load(config).ok()?.socket.map(PathBuf::from))
}

/// A session as its files tell it, whether or not its core runs.
pub(crate) struct Session {
    pub name: String,
    pub socket: PathBuf,
    /// The id of its core, unless only its socket is known.
    pub core: Option<String>,
}

/// Every session a core ever ran for, by name, and the one of a socket chosen by hand. Makes nothing.
pub(crate) fn sessions() -> Result<Vec<Session>, RpcError> {
    // Not needed to find the others, and too long a path here says nothing about theirs.
    let own = Paths::from_env();
    let mut found = Vec::new();
    for entry in std::fs::read_dir(sessions_dir()).into_iter().flatten().flatten() {
        let Some(name) = entry.file_name().to_str().map(String::from) else { continue };
        let lock = entry.path().join("core.lock");
        if !lock.is_file() {
            continue;
        }
        // Where its core listens or last did. Empty if it never came that far.
        let listens = std::fs::read_to_string(lock).unwrap_or_default();
        let socket = match listens.is_empty() {
            true => match Paths::of(&name, None) {
                Ok(paths) => paths.socket,
                Err(_) => continue,
            },
            false => listens.into(),
        };
        let core = read_state::<serde_json::Value>(&entry.path().join("core.json"));
        let core = core.ok().and_then(|core| core["id"].as_str().map(String::from));
        found.push(Session { name, socket, core });
    }
    if let Ok(own) = own
        && chosen_socket(&own.config).is_some()
        && !found.iter().any(|s| s.socket == own.socket)
    {
        found.push(Session { name: session_name()?, socket: own.socket, core: None });
    }
    found.sort_by(|a, b| (&a.name, &a.socket).cmp(&(&b.name, &b.socket)));
    Ok(found)
}

fn beside(socket: &Path, suffix: &str) -> PathBuf {
    let mut path = socket.to_owned().into_os_string();
    path.push(suffix);
    path.into()
}

impl Paths {
    pub fn from_env() -> Result<Paths, RpcError> {
        let config = config_path(crate::platform::data_dirs().1);
        Paths::of(&session_name()?, chosen_socket(&config))
    }

    /// The paths of one session. Its socket is `chosen`, else in the runtime folder.
    fn of(session: &str, chosen: Option<PathBuf>) -> Result<Paths, RpcError> {
        let state = sessions_dir().join(session);
        let config = config_path(crate::platform::data_dirs().1);
        // Where sockets go (Windows: the named pipe namespace), and their name prefix.
        let (run, prefix) = crate::platform::endpoints(&state);
        let socket = chosen.unwrap_or_else(|| run.join(format!("{prefix}{session}.sock")));
        if looks_like_a_holder(&socket) {
            return Err(RpcError::new(
                "usage",
                format!("{} is how the socket of another session's programs would be named", socket.display()),
                "use another APC_SESSION or socket: without .h. and eight digits at its end",
            ));
        }
        // Appended: a holder must never be taken for that of another socket. Short: paths are limited.
        let holder_socket = beside(&socket, ".h.sock");
        // Holders listen on `<holder_socket minus .sock>.<id>.sock`: the longest path.
        let longest = holder_socket.as_os_str().len() + 1 + HOLDER_ID;
        let max = crate::platform::MAX_SOCKET_PATH;
        if socket.as_os_str().len().max(longest) > max {
            return Err(RpcError::new(
                "usage",
                format!(
                    "the socket path for session {session:?} is too long here ({longest} bytes; this system allows {max})"
                ),
                "use a shorter APC_SESSION (or socket in the config)",
            ));
        }
        crate::platform::check_socket(&socket)?;
        Ok(Paths { socket, holder_socket, config, state })
    }

    /// Where programs find a forwarded SSH agent. Appended, so it is never another session's socket.
    pub(crate) fn ssh_agent(&self) -> PathBuf {
        beside(&self.socket, ".ssh-agent")
    }

    pub fn create_dirs(&self) -> std::io::Result<()> {
        use crate::platform::private_dir;
        private_dir(&self.state)?;
        private_dir(self.socket.parent().expect("socket has a parent"))?;
        private_dir(self.holder_socket.parent().expect("socket has a parent"))
    }
}

/// A state file, or the empty default only when it doesn't exist yet: an
/// unreadable or broken one is an error, never silently replaced.
pub fn read_state<T: serde::de::DeserializeOwned + Default>(path: &Path) -> io::Result<T> {
    let at = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| io::Error::other(at(&e))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(io::Error::new(e.kind(), at(&e))),
    }
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_with(path, bytes, crate::platform::open_state_temp, true)
}

pub(crate) fn write_secret(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_with(path, bytes, crate::platform::open_secret_temp, true)
}

pub(crate) fn write_secret_nosync(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_with(path, bytes, crate::platform::open_secret_temp, false)
}

fn write_with(
    path: &Path,
    bytes: &[u8],
    open: impl FnOnce(&Path) -> io::Result<std::fs::File>,
    sync: bool,
) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    let mut file = open(&tmp)?;
    file.write_all(bytes)?;
    if sync {
        file.sync_all()?;
    }
    drop(file);
    std::fs::rename(tmp, path)
}

/// Hex digits in a holder's socket name.
pub const HOLDER_ID: usize = 8;

/// Whether a socket ends like that of a holder: `….h.<id>.sock`.
fn looks_like_a_holder(socket: &Path) -> bool {
    let name = socket.to_string_lossy();
    name.strip_suffix(".sock")
        .and_then(|name| name.rsplit_once(".h."))
        .is_some_and(|(_, id)| id.len() == HOLDER_ID && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// Whether `path` is a holder's socket of the session with this prefix.
pub(crate) fn is_holder_socket(path: &Path, prefix: &str) -> bool {
    let path = path.to_string_lossy();
    let id = path.strip_prefix(prefix).and_then(|rest| rest.strip_suffix(".sock"));
    id.is_some_and(|id| id.len() == HOLDER_ID && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

pub(crate) fn session_name() -> Result<String, RpcError> {
    session(std::env::var("APC_SESSION").ok())
}

/// The session name goes into folder and pipe names. Spaces around it are
/// dropped (cmd's `set X=a & ...` keeps the one before `&`); characters a
/// path can't hold are refused.
fn session(raw: Option<String>) -> Result<String, RpcError> {
    let name = raw.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("default");
    if name == "." || name == ".." || name.chars().any(|c| c.is_control() || r#"/\:*?"<>|"#.contains(c)) {
        return Err(RpcError::new(
            "usage",
            format!("APC_SESSION {name:?} can't be a folder name"),
            "use letters, digits, - _ .",
        ));
    }
    Ok(name.into())
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_a_missing_state_file_starts_fresh() {
        let dir = std::env::temp_dir().join(format!("apc-state-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("unreadable.json")).unwrap();
        assert_eq!(super::read_state::<Vec<u32>>(&dir.join("missing.json")).unwrap(), Vec::<u32>::new());
        let err = super::read_state::<Vec<u32>>(&dir.join("unreadable.json")).unwrap_err();
        assert!(err.to_string().contains("unreadable.json"), "{err}");
        super::write_atomic(&dir.join("broken.json"), b"[1,").unwrap();
        assert!(super::read_state::<Vec<u32>>(&dir.join("broken.json")).is_err());
        super::write_atomic(&dir.join("ok.json"), b"[1,2]").unwrap();
        assert_eq!(super::read_state::<Vec<u32>>(&dir.join("ok.json")).unwrap(), [1, 2]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_session_name_is_trimmed_and_must_fit_in_a_path() {
        let s = |raw: Option<&str>| super::session(raw.map(Into::into)).ok();
        assert_eq!(s(Some("smoke ")).as_deref(), Some("smoke"), "cmd's set keeps the space");
        assert_eq!(s(None).as_deref(), Some("default"));
        assert_eq!(s(Some("  ")).as_deref(), Some("default"));
        assert_eq!(s(Some("MyTest")).as_deref(), Some("MyTest"), "names that worked keep working");
        for bad in ["a/b", r"a\b", "a:b", "..", "a\tb"] {
            assert_eq!(s(Some(bad)), None, "{bad:?}");
        }
    }
}
