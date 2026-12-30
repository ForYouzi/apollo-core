//! Talking to the core from a short-lived process: connect, autostart, one call.

use crate::paths::Paths;
use crate::platform::{self, Stream};
use crate::rpc::RpcError;
use serde_json::{Value, json};
use std::io::{self, BufRead, BufReader, Write};
use std::process::Command;
use std::time::{Duration, Instant};

static EXE: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// Remembers our binary's path at startup. After an update swaps the file,
/// asking the OS again would name the deleted old binary.
pub fn remember_exe() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = EXE.set(crate::names::own(exe));
    }
    build_id();
}

/// The file this process was started from, as it was called then: `apollo-core` also when by its link.
pub(crate) fn exe() -> io::Result<std::path::PathBuf> {
    EXE.get().cloned().map_or_else(std::env::current_exe, Ok)
}

/// The package manager this apc came from, or "system package manager" as a
/// compatibility marker when its folder isn't writable. None for a replaceable install.
pub fn installed_by() -> Option<&'static str> {
    installed_by_path(&exe().ok()?)
}

pub(crate) fn installed_by_path(exe: &std::path::Path) -> Option<&'static str> {
    let path = exe.canonicalize().unwrap_or_else(|_| exe.to_path_buf());
    manager_of(&path.to_string_lossy()).or_else(|| (!platform::can_replace(&path)).then_some("system package manager"))
}

fn manager_of(path: &str) -> Option<&'static str> {
    [("/Cellar/", "homebrew"), ("/nix/store/", "nix"), ("/mise/installs/", "mise")]
        .into_iter()
        .find(|(mark, _)| path.contains(mark))
        .map(|(_, manager)| manager)
}

#[cfg(test)]
#[test]
fn the_package_manager_is_read_from_the_path() {
    assert_eq!(manager_of("/opt/homebrew/Cellar/apollo-core/0.2.0/bin/apc"), Some("homebrew"));
    assert_eq!(manager_of("/nix/store/abc-apollo-core/bin/apc"), Some("nix"));
    assert_eq!(manager_of("/home/me/.local/share/mise/installs/apollo-core/0.2.0/apc"), Some("mise"));
    assert_eq!(manager_of("/home/me/.local/bin/apc"), None);
}

/// Which build this process runs: the linker's build id, so a copy of the same
/// bytes is the same build (a lazy filesystem swaps in such a copy under a
/// running core). Elsewhere, or without one: same file, same build. Taken at
/// startup, so an update that swaps the file later doesn't change it.
pub fn build_id() -> String {
    static BUILD: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    BUILD
        .get_or_init(|| {
            #[cfg(target_os = "linux")]
            if let Some(id) = file_build_id("/proc/self/exe".as_ref()) {
                return format!("elf:{id}");
            }
            exe().ok().and_then(|exe| file_build(&exe)).unwrap_or_default()
        })
        .clone()
}

fn file_build(exe: &std::path::Path) -> Option<String> {
    #[cfg(target_os = "linux")]
    if let Some(id) = file_build_id(exe) {
        return Some(format!("elf:{id}"));
    }
    std::fs::metadata(exe).ok().map(|m| platform::file_identity(&m))
}

/// Whether our file is still the build this process runs: an update swaps it under a core.
pub(crate) fn exe_unchanged() -> bool {
    exe().ok().and_then(|exe| file_build(&exe)) == Some(build_id())
}

fn unavailable(message: String) -> RpcError {
    RpcError::new("unavailable", message, "check the core log in the state directory")
}

pub fn connect_existing(paths: &Paths) -> Option<Stream> {
    platform::connect(&paths.socket).ok()
}

/// Connects to this session's core, starting it if nobody is listening.
pub fn connect_or_start(paths: &Paths) -> Result<Stream, RpcError> {
    connect_starting(paths, false, false)
}

/// The next core after a restart. Where this process may not start one (over SSH), someone else can:
/// the core that ended, or its holders.
pub fn connect_restarted(paths: &Paths) -> Result<Stream, RpcError> {
    match platform::may_autostart(false) {
        Ok(()) => connect_or_start(paths),
        Err(refused) => wait_for_socket(&paths.socket, "core").map_err(|_| refused),
    }
}

pub fn connect_or_start_explicit(paths: &Paths, unelevated_clients: bool) -> Result<Stream, RpcError> {
    connect_starting(paths, true, unelevated_clients)
}

fn connect_starting(paths: &Paths, explicit: bool, unelevated_clients: bool) -> Result<Stream, RpcError> {
    match platform::connect(&paths.socket) {
        Ok(stream) => return Ok(stream),
        Err(e) => {
            if let Some(error) = platform::connect_error(&e, false) {
                return Err(error);
            }
        }
    }
    if let Some(err) = listening_elsewhere(paths) {
        return Err(err);
    }
    platform::may_autostart(explicit)?;
    spawn_core(paths, explicit, unelevated_clients, None)
}

/// Whoever has it locked is the only one to start a core.
fn start_lock(paths: &Paths) -> io::Result<std::fs::File> {
    std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(paths.state.join("start.lock"))
}

/// For a core about to start the next one itself: from now on everyone else waits for that one.
/// None if another start doesn't end.
pub(crate) async fn hold_starts(paths: &Paths) -> Option<std::fs::File> {
    let lock = start_lock(paths).ok()?;
    let start = Instant::now();
    while !platform::try_lock(&lock) {
        if start.elapsed() > START_WAIT {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Some(lock)
}

/// Serialize client and holder starts so login hooks run once per core.
/// `held`: the start lock, by a caller that has it already.
pub(crate) fn spawn_core(
    paths: &Paths,
    explicit: bool,
    unelevated_clients: bool,
    held: Option<std::fs::File>,
) -> Result<Stream, RpcError> {
    paths.create_dirs().map_err(|e| unavailable(format!("cannot start core: {e}")))?;
    let mut starting = held.is_some();
    let start_lock = held
        .map_or_else(|| start_lock(paths), Ok)
        .map_err(|e| unavailable(format!("cannot open core start lock: {e}")))?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(paths.state.join("core.lock"))
        .map_err(|e| unavailable(format!("cannot open core lock: {e}")))?;
    let start = Instant::now();
    loop {
        match platform::connect(&paths.socket) {
            Ok(stream) => return Ok(stream),
            // Someone started one that doesn't let us in.
            Err(e) => platform::connect_error(&e, false).map_or(Ok(()), Err)?,
        }
        if !starting {
            starting = platform::try_lock(&start_lock);
            if !starting && platform::capturing_login() {
                return Err(unavailable("cannot start core from its login environment capture".into()));
            }
        }
        // A closing connection does not mean serve has released its lock yet.
        // Starting its replacement early would make that process exit immediately.
        if starting && platform::try_lock(&lock) {
            break;
        }
        if start.elapsed() > START_WAIT {
            return Err(unavailable(format!("core did not stop or start within {} s", START_WAIT.as_secs())));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(lock);
    // Only ever an argument, from one elevated process to the next: normal programs can write to
    // the state directory, so a file there must not turn it on.
    let args: &[&str] = if unelevated_clients { &["serve", "--allow-unelevated-clients"] } else { &["serve"] };
    spawn_with_environment(paths, args, crate::logs::CORE, explicit)
        .map_err(|e| unavailable(format!("cannot start core: {e}")))?;
    wait_for_socket(&paths.socket, "core").map_err(unavailable)
}

pub fn require_existing(paths: &Paths) -> Result<Stream, RpcError> {
    platform::connect(&paths.socket).map_err(existing_connect_error)
}

pub(crate) fn connect_if_listening(paths: &Paths) -> Result<Option<Stream>, RpcError> {
    match platform::connect(&paths.socket) {
        Ok(stream) => Ok(Some(stream)),
        Err(err) if matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused) => {
            listening_elsewhere(paths).map_or(Ok(None), Err)
        }
        Err(err) => Err(existing_connect_error(err)),
    }
}

fn existing_connect_error(err: io::Error) -> RpcError {
    platform::connect_error(&err, true).unwrap_or_else(|| unavailable(err.to_string()))
}

/// This session's core runs, but on a socket this env doesn't point at.
fn listening_elsewhere(paths: &Paths) -> Option<RpcError> {
    let actual = std::path::PathBuf::from(std::fs::read_to_string(paths.state.join("core.lock")).ok()?);
    if actual == paths.socket || platform::connect(&actual).is_err() {
        return None;
    }
    Some(RpcError::new(
        "unavailable",
        format!("the core listens at {}, but this shell looks at {}", actual.display(), paths.socket.display()),
        "XDG_RUNTIME_DIR or APC_SOCKET differs from where the core started; set APC_SOCKET to the first path",
    ))
}

#[cfg(target_os = "linux")]
fn file_build_id(exe: &std::path::Path) -> Option<String> {
    use std::io::Read;
    let mut head = Vec::new();
    std::fs::File::open(exe).ok()?.take(64 << 10).read_to_end(&mut head).ok()?;
    elf_build_id(&head)
}

/// The GNU build-id note of a 64-bit little-endian ELF, from its first bytes.
#[cfg(target_os = "linux")]
fn elf_build_id(elf: &[u8]) -> Option<String> {
    let int = |at: usize, len: usize| {
        let bytes = elf.get(at..at.checked_add(len)?)?;
        Some(bytes.iter().rev().fold(0usize, |n, &b| n << 8 | b as usize))
    };
    if elf.get(..6)? != b"\x7fELF\x02\x01" {
        return None;
    }
    let (table, size) = (int(0x20, 8)?, int(0x36, 2)?);
    (0..int(0x38, 2)?).find_map(|i| {
        let header = table.checked_add(i.checked_mul(size)?)?;
        if int(header, 4)? != 4 {
            return None; // not PT_NOTE
        }
        let mut at = int(header + 8, 8)?;
        let end = at.checked_add(int(header + 0x20, 8)?)?;
        while at.checked_add(12)? <= end {
            let (name, desc, kind) = (int(at, 4)?, int(at + 4, 4)?, int(at + 8, 4)?);
            let desc_at = (at + 12).checked_add(name.next_multiple_of(4))?;
            if kind == 3 && elf.get(at + 12..at + 12 + name)? == b"GNU\0" {
                let id = elf.get(desc_at..desc_at.checked_add(desc)?)?;
                return Some(id.iter().map(|b| format!("{b:02x}")).collect());
            }
            at = desc_at.checked_add(desc.next_multiple_of(4))?;
        }
        None
    })
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn the_build_is_named_by_the_linkers_build_id() {
    let elf = std::fs::read("/proc/self/exe").unwrap();
    let id = elf_build_id(&elf).expect("the linker stamps a build id");
    assert_eq!(build_id(), format!("elf:{id}"));
    let note = elf.windows(16).position(|w| w[12..] == *b"GNU\0" && w[8..12] == [3, 0, 0, 0]).unwrap() + 16;
    assert_eq!(id.len() / 2, elf[note - 12] as usize);
    assert_eq!(&id[..2], format!("{:02x}", elf[note]));
    assert_eq!(elf_build_id(b"#!/bin/sh\n"), None);
}

/// Starts a holder with the core's environment.
pub fn spawn_detached(paths: &Paths, args: &[&str], log: &str) -> std::io::Result<()> {
    spawn_with_environment(paths, args, log, false)
}

fn spawn_with_environment(paths: &Paths, args: &[&str], log: &str, explicit: bool) -> std::io::Result<()> {
    paths.create_dirs()?;
    let log = paths.state.join(log);
    let exe = exe()?;
    let core = args.first() == Some(&"serve");
    let exe = if core { platform::core_executable(&exe) } else { exe };
    let mut cmd = Command::new(exe);
    // Serve validates the handoff again under core.lock. Applying it before spawn keeps
    // the replacement process's initial environment free of caller/agent variables.
    let clean = core
        && (crate::restart::apply_handoff(paths, &mut cmd)
            || platform::core_environment(&mut cmd, &paths.state, !explicit));
    if core && crate::logs::core_failed_before() {
        cmd.env(crate::logs::AGAIN, "1");
    }
    cmd.args(args);
    spawn_service(cmd, &log, clean)
}

pub(crate) fn spawn_service(mut cmd: Command, log: &std::path::Path, clean: bool) -> std::io::Result<()> {
    // Services started from a terminal must outlive that terminal.
    cmd.env_remove(crate::sweep::VAR)
        .env_remove(crate::resume::TOKEN)
        .env_remove(platform::LOGIN_CAPTURE)
        .env(crate::sweep::RUNTIME, "1");
    #[cfg(target_os = "linux")]
    if let Some(started) = platform::systemd::spawn(&cmd, log, clean) {
        return started;
    }
    if platform::spawn_core_job(&mut cmd, log, clean) {
        return Ok(());
    }
    let log = std::fs::OpenOptions::new().create(true).append(true).open(log)?;
    platform::spawn_detached(cmd, log, clean)
}

/// How long a starting core or holder may take to answer. A busy machine (or
/// one right after an update) can need well over 5 s; giving up early reports
/// a failure while the program is still coming up.
const START_WAIT: Duration = Duration::from_secs(15);

pub fn wait_for_socket(path: &std::path::Path, what: &str) -> Result<Stream, String> {
    wait_for_startup(path, what, || None)
}

pub(crate) fn wait_for_startup(
    path: &std::path::Path,
    what: &str,
    failure: impl Fn() -> Option<String>,
) -> Result<Stream, String> {
    let start = Instant::now();
    loop {
        if let Ok(stream) = platform::connect(path) {
            return Ok(stream);
        }
        if let Some(reason) = failure() {
            return Err(reason);
        }
        if start.elapsed() > START_WAIT {
            return Err(format!("{what} did not start within {} s", START_WAIT.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

const CLOSED: &str = "the core closed the connection";

/// A call the core cut off: if a core answers again soon it was a restart
/// (an update, usually) and the command can simply run again.
pub fn explain_closed(paths: &Paths, err: RpcError) -> RpcError {
    if err.message != CLOSED {
        return err;
    }
    // A loaded machine can take seconds to bring the new core up (seen on CI
    // at over 3 s); only a core that really stopped waits this out.
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        if connect_existing(paths).is_some() {
            return RpcError::new(
                "unavailable",
                "the core restarted while this ran (an update?)",
                "run the command again; terminals kept running",
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    RpcError::new(
        "unavailable",
        "the core stopped while this ran",
        "run the command again to start it; see core.log in the state directory if it keeps stopping",
    )
}

/// One plain-mode call. Returns the result, the core's error, or `unavailable`.
pub fn call(stream: &Stream, method: &str, params: Value) -> Result<Value, RpcError> {
    call_on(&mut BufReader::new(stream), method, params)
}

/// `call` for whoever reads on after the reply: more can come with it.
pub fn call_on(stream: &mut BufReader<&Stream>, method: &str, params: Value) -> Result<Value, RpcError> {
    let lost = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset => unavailable(CLOSED.into()),
        _ => unavailable(format!("lost the core: {e}")),
    };
    let req = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    let mut to: &Stream = stream.get_ref();
    to.write_all(format!("{req}\n").as_bytes()).map_err(lost)?;
    let mut line = String::new();
    stream.read_line(&mut line).map_err(lost)?;
    if line.is_empty() {
        return Err(unavailable(CLOSED.into()));
    }
    let reply: Value = serde_json::from_str(&line).map_err(|e| unavailable(e.to_string()))?;
    match reply.get("error") {
        Some(err) => Err(RpcError::from_json(err)),
        None => Ok(reply["result"].clone()),
    }
}

/// The apc terminal we run in, if it belongs to the core we talk to: its id
/// means nothing to another session's core.
pub fn terminal_id() -> Option<String> {
    let own_core = std::env::var_os("APC_TERMINAL_SOCKET")
        .is_none_or(|s| Paths::from_env().is_ok_and(|p| p.socket.as_os_str() == s));
    std::env::var("APC_TERMINAL_ID").ok().filter(|_| own_core)
}
