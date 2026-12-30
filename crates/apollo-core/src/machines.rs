//! Other machines: their profiles, and the pipe to the core on each.

use crate::addr::check_name;
use crate::rpc::RpcError;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

mod install;
pub use install::{Installed, install};

#[derive(Serialize, Deserialize, JsonSchema, Clone)]
pub struct Machine {
    /// What this core calls it: `rohan` in `rohan/t7`.
    pub name: String,
    /// How it is reached: an ssh target, or (`via`) a command.
    pub target: String,
    /// `target` is a command that runs a shell line there, given as its last
    /// argument, like ssh (a provider's own CLI, ssh with its options).
    #[serde(default)]
    pub via: bool,
    /// Short-lived (a sandbox for a task): clients may show it apart from the
    /// machines that stay. apc treats it like any other.
    #[serde(default)]
    pub temporary: bool,
    /// Kept, but not dialed until `machine.connect`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paused: bool,
    /// The apc session there (null: its default).
    pub session: Option<String>,
    /// The other core's permanent id.
    pub id: String,
    /// What that core calls itself (its hostname).
    pub host: String,
    /// Its apc version when last seen.
    pub version: String,
    /// Last observed systemd logout protection; null when unsupported or unknown.
    #[serde(default)]
    pub keeps_running_after_logout: Option<bool>,
    /// Remote account for loginctl enable-linger, when applicable.
    #[serde(default)]
    pub logout_linger_user: Option<String>,
    /// That machine as of the last connection: see `server.status`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub facts: Option<Box<crate::platform::Facts>>,
}

impl Machine {
    pub fn is_network(&self) -> bool {
        !self.via && crate::network::is_target(&self.target)
    }

    pub fn reach(&self) -> Reach<'_> {
        Reach { target: &self.target, via: self.via }
    }
}

pub(crate) fn update_hint(name: &str, network: bool) -> String {
    if network { "run `apc update` on that machine".into() } else { format!("apc machine update {name}") }
}

/// How apc gets there: `ssh <target> <line>`, or `<target> <line>` (`via`).
#[derive(Clone, Copy)]
pub struct Reach<'a> {
    pub target: &'a str,
    pub via: bool,
}

impl Reach<'_> {
    /// Says how to add it again, for hints.
    fn add(&self) -> String {
        match self.via {
            true => crate::platform::via_add_hint(self.target),
            false => format!("apc machine add {}", self.target),
        }
    }

    /// The command that runs `line` there.
    fn command(
        &self,
        paths: &crate::paths::Paths,
        extra: &[&str],
        line: &str,
    ) -> Result<std::process::Command, RpcError> {
        if self.via {
            return crate::platform::via_command(self.target, line).map_err(|e| unreachable(*self, &e.to_string()));
        }
        let mut cmd = ssh(paths, self.target, extra);
        // A pipe from the detached core must not open a console of its own.
        crate::platform::no_window(&mut cmd);
        if std::env::var_os("APC_SSH").is_none() {
            cmd.arg("-T");
        }
        cmd.arg(self.target).arg(line);
        Ok(cmd)
    }
}

/// No machine by that name: the error lists the ones there are.
pub fn unknown(machines: &[Machine], name: &str) -> crate::rpc::RpcError {
    let names: Vec<&str> = machines.iter().map(|m| m.name.as_str()).collect();
    let hint = if names.is_empty() {
        "no machines yet: apc machine add <ssh-target>".into()
    } else {
        format!("machines: {}", names.join(", "))
    };
    crate::rpc::RpcError::new("machine_unknown", format!("unknown machine {name:?}"), hint)
}

pub fn try_save(state: &Path, machines: &[Machine]) -> io::Result<()> {
    let ssh: Vec<_> = machines.iter().filter(|m| !m.is_network()).collect();
    let bytes = serde_json::to_vec_pretty(&ssh).expect("machines serialize");
    crate::paths::write_atomic(&state.join("machines.json"), &bytes)
}

pub fn save(state: &Path, machines: &[Machine]) {
    if let Err(e) = try_save(state, machines) {
        crate::logs::error!("cannot save the machines: {e}");
    }
}

/// `can@rohan:2222`, as people write a port, in the form ssh takes it
/// (`ssh://can@rohan:2222`): ssh reads a plain `rohan:2222` as a host name.
pub fn ssh_target(target: String) -> String {
    let host = target.rsplit_once('@').map_or(target.as_str(), |(_, host)| host);
    match host.split_once(':') {
        Some((h, port))
            if !target.starts_with("ssh://")
                && !h.is_empty()
                && !port.is_empty()
                && port.bytes().all(|b| b.is_ascii_digit()) =>
        {
            format!("ssh://{target}")
        }
        _ => target,
    }
}

/// A free name from the target's host: `can@rohan.lan` -> `rohan`; IPs stay whole.
pub fn default_name(target: &str, taken: impl Fn(&str) -> bool) -> Option<String> {
    let t = target.strip_prefix("ssh://").unwrap_or(target);
    let host = t.rsplit_once('@').map_or(t, |(_, host)| host);
    let host = host.split(':').next()?.to_ascii_lowercase();
    let ip = host.split('.').all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()));
    let mut name = if ip { host } else { host.split('.').next()?.to_string() };
    if name.len() > 32 {
        name = name.chars().take(32).collect::<String>().trim_end_matches('-').into();
    }
    if !crate::terminals::id_shaped(&name) {
        check_name(&name).ok()?;
    }
    let base = name.clone();
    let mut number = 1;
    while crate::terminals::id_shaped(&name) || taken(&name) {
        number += 1;
        let suffix = format!("-{number}");
        name = format!("{}{}", base[..base.len().min(32 - suffix.len())].trim_end_matches('-'), suffix);
    }
    Some(name)
}

/// An ssh target goes to ssh as one argument: never an option, never two
/// words. A command (`via`) is one local command line.
pub fn check_target(to: Reach) -> Result<(), RpcError> {
    let target = to.target;
    if to.via {
        if target.trim().is_empty() || target.chars().any(char::is_control) {
            return Err(RpcError::invalid_params(format!("bad command {target:?}: one line, no control characters")));
        }
        return crate::platform::check_via(target)
            .map_err(|e| RpcError::invalid_params(format!("bad command {target:?}: {e}")));
    }
    if crate::network::is_target(target) {
        return Err(RpcError::invalid_params("network machines are added by invitation"));
    }
    if target.is_empty() || target.starts_with('-') || target.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(RpcError::invalid_params(format!("bad ssh target {target:?}")));
    }
    Ok(())
}

/// One login per target, shared: a person logs in once in a terminal (codes,
/// passwords), and the core's connections ride that login. Short, private path.
#[cfg(unix)]
fn control_path(paths: &crate::paths::Paths, target: &str) -> std::path::PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    target.hash(&mut h);
    paths.socket.parent().expect("socket has a dir").join(format!("ssh-{:012x}", h.finish() & 0xffff_ffff_ffff))
}

/// `ssh` riding the shared login when there is one, with `extra` options; or
/// `$APC_SSH` in its place (tests), which takes only the target and the remote
/// command. Only `login` creates the shared login: one made by the line (or
/// an install) would end with it, and take every connection riding it along
/// (an update restarting apc there ended its own upload that way).
fn ssh(paths: &crate::paths::Paths, target: &str, extra: &[&str]) -> std::process::Command {
    if let Some(fake) = std::env::var_os("APC_SSH") {
        return std::process::Command::new(fake);
    }
    let mut ssh = std::process::Command::new("ssh");
    #[cfg(unix)]
    {
        let master = if extra.iter().any(|o| o.starts_with("ControlPersist")) { "auto" } else { "no" };
        ssh.arg("-S").arg(control_path(paths, target)).args(["-o", &format!("ControlMaster={master}")]);
        // From a terminal here: passed on, the agent could come back from there and ask itself forever.
        if std::env::var_os("SSH_AUTH_SOCK").is_some_and(|agent| agent == paths.ssh_agent().as_os_str()) {
            ssh.args(["-o", "ForwardAgent=no"]);
        }
    }
    #[cfg(windows)]
    let _ = (paths, target); // Windows OpenSSH has no ControlMaster support.
    for option in extra {
        ssh.args(["-o", option]);
    }
    ssh
}

/// Logs in from this terminal, so ssh can ask for a password or a code. The
/// login stays up for the core's connections (10 minutes once unused). A
/// command (`via`) logs in its own way: nothing to do. With `askpass`, ssh asks that program
/// instead (the question is its argument, what it prints the answer), so no terminal is needed.
pub fn login(paths: &crate::paths::Paths, to: Reach, askpass: Option<&std::path::Path>) -> Result<(), RpcError> {
    check_target(to)?;
    let target = to.target;
    if to.via || cfg!(windows) {
        return Ok(());
    }
    paths.create_dirs().map_err(|e| RpcError::internal(e.to_string()))?;
    let mut cmd = ssh(paths, target, &["BatchMode=no", "ControlPersist=600"]);
    match askpass {
        Some(program) => cmd
            .env("SSH_ASKPASS", program)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null()),
        None => cmd.env_remove("SSH_ASKPASS").env("SSH_ASKPASS_REQUIRE", "never"),
    };
    cmd.arg(target).arg("exit 0");
    match cmd.status() {
        Ok(s) if s.success() => Ok(()),
        Ok(_) => Err(RpcError::new("needs_login", format!("logging in to {target} failed"), "ssh said why, above")),
        Err(e) => Err(unreachable(to, &format!("cannot run ssh: {e}"))),
    }
}

/// Ends the shared login to `target`, if one is up (a forgotten machine).
pub fn logout(paths: &crate::paths::Paths, to: Reach) {
    let target = to.target;
    if cfg!(unix) && std::env::var_os("APC_SSH").is_none() && !to.via {
        let mut cmd = ssh(paths, target, &[]);
        cmd.args(["-O", "exit", target])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let _ = cmd.status();
    }
}

/// Targets found to be Windows, so redials go straight.
static WINDOWS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

fn is_windows(target: &str) -> bool {
    WINDOWS.lock().unwrap_or_else(|p| p.into_inner()).iter().any(|t| t == target)
}

pub(crate) fn note_windows(target: &str) {
    if !is_windows(target) {
        WINDOWS.lock().unwrap_or_else(|p| p.into_inner()).push(target.to_string());
    }
}

/// What a cmd says first that was not given its line: Git's sh makes folders of `/d /c`.
const WAITING_CMD: &str = "Microsoft Windows [";

/// Where install.ps1 puts core, from the home folder an ssh session starts in.
/// Not PATH: sessions riding a shared login keep the PATH from before an
/// install. `.\` reads the same in cmd and PowerShell.
const WINDOWS_EXE: &str = r".\AppData\Local\Programs\apollo-core\apollo-core.exe";
/// The same by its short name.
const WINDOWS_APC: &str = r".\AppData\Local\Programs\apollo-core\apc.exe";

// A reserved scope, not a flag or variable of its own: a core strips APC_SCOPE
// before starting services, and real cleanup tokens are random.
pub(crate) const REMOTE_SCOPE: &str = "remote-connect";

/// The pipe to the core there: `apollo-core connect`, found on PATH, else in
/// ~/.local/bin, or where Windows has it (its sshd can use Git's sh); else the same for `apc`, when it is
/// no other program of that name. On Windows, whose shell may be cmd or PowerShell, one line
/// both read alike; the installer put apc on PATH. Never prompts: a login a
/// person must type fails fast.
fn pipe(
    paths: &crate::paths::Paths,
    to: Reach,
    session: Option<&str>,
    windows: bool,
) -> Result<tokio::process::Command, RpcError> {
    let mut cmd = tokio::process::Command::from(to.command(paths, &OPTIONS, &connect_line(session, windows))?);
    cmd.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    cmd.kill_on_drop(true);
    Ok(cmd)
}

/// What runs there for `pipe`.
pub fn connect_line(session: Option<&str>, windows: bool) -> String {
    let scope = crate::sweep::VAR;
    if windows {
        let session = session.map(|s| format!(" --session {s}")).unwrap_or_default();
        format!(
            "cmd /d /c \"if exist {WINDOWS_EXE} (set {scope}={REMOTE_SCOPE}& {WINDOWS_EXE} connect{session}) else if exist {WINDOWS_APC} (set {scope}={REMOTE_SCOPE}& {WINDOWS_APC} connect{session}) else (echo {NOT_HERE} 1>&2 & exit /b 127)\""
        )
    } else {
        let session = session.map(|s| format!("APC_SESSION={s} ")).unwrap_or_default();
        format!(
            "sh -c 'd=\"$HOME/.local/bin\"; for p in \"$(command -v apollo-core)\" \"$d/apollo-core\" \
             \"$HOME/AppData/Local/Programs/apollo-core/apollo-core.exe\" \"$(command -v apc)\" \"$d/apc\"; do \
             [ -x \"$p\" ] || continue; \
             case \"$p\" in */apc) case \"$(\"$p\" --version 2> /dev/null < /dev/null)\" in \"apollo-core \"*) ;; *) continue;; esac;; esac; \
             {session}{scope}={REMOTE_SCOPE} exec \"$p\" connect; done; echo \"{NOT_HERE}\" >&2; exit 127'"
        )
    }
}

/// Never asks a person, and notices a connection that died.
const OPTIONS: [&str; 4] = ["BatchMode=yes", "ConnectTimeout=10", "ServerAliveInterval=15", "ServerAliveCountMax=4"];

pub(crate) const OTHER_GENERATION: &str = "speaks another protocol generation";

/// What the pipe's line says when there is no apc there.
const NOT_HERE: &str = "apollo-core is not installed here";

/// Why a machine wasn't reached: whole, for whoever asks, and in words of ours alone, for the log.
/// ssh, a wrapper and the shell there can say anything.
pub struct Unreached {
    pub error: Box<RpcError>,
    pub known: String,
}

impl From<RpcError> for Unreached {
    fn from(error: RpcError) -> Unreached {
        let known = match error.kind.as_str() {
            "needs_login" => "it needs a login typed by a person",
            "incompatible" => "its apc is of another protocol generation",
            "apc_missing" => "apc is not installed there",
            _ => "apc machine ls shows why",
        };
        Unreached { known: known.into(), error: error.into() }
    }
}

/// What ssh is known to say.
fn known_failure(said: &str) -> Option<&'static str> {
    const FAILURES: [(&str, &str); 10] = [
        ("Connection refused", "it refuses the connection"),
        ("No route to host", "there is no route to it"),
        ("Network is unreachable", "there is no route to it"),
        ("timed out", "it doesn't answer in time"),
        ("Could not resolve hostname", "its name is unknown"),
        ("REMOTE HOST IDENTIFICATION HAS CHANGED", "its host key changed"),
        ("Host key verification failed", "its host key isn't known"),
        ("Permission denied", "it refuses the login"),
        ("Connection closed by", "it closed the connection"),
        ("Connection reset by", "it closed the connection"),
    ];
    FAILURES.iter().find(|(pattern, _)| said.contains(pattern)).map(|(_, known)| *known)
}

fn unreachable(to: Reach, why: &str) -> RpcError {
    let target = to.target;
    let hint = match to.via {
        true => format!("check that `{target} 'echo ok'` prints ok without asking anything"),
        false => format!("check that `ssh {target}` logs in without a password prompt (keys or an agent)"),
    };
    RpcError::new("unreachable", format!("cannot reach {target}: {why}"), hint)
}

/// ssh refused us a login only a person can give (code, password, key).
fn wants_login(err: &str) -> bool {
    // Too many keys offered (sshd's MaxAuthTries) fails auth the same way; retrying fast gets banned.
    err.contains("Too many authentication failures")
        || err.contains("Permission denied")
            && ["publickey", "keyboard-interactive", "password"].iter().any(|k| err.contains(k))
}

fn needs_login(to: Reach) -> RpcError {
    let target = to.target;
    if cfg!(windows) && !to.via {
        return RpcError::new(
            "needs_login",
            format!("SSH authentication to {target} failed"),
            format!("check that `ssh {target}` logs in without a password prompt (keys or an agent)"),
        );
    }
    RpcError::new(
        "needs_login",
        format!("{target} wants a login typed by a person (a password or a code)"),
        format!("run `{}` in a terminal", to.add()),
    )
}

/// What the core on `target` said to our hello instead of its own.
pub(crate) fn refused_hello(e: &Value, target: &str, hint: String) -> RpcError {
    match e["data"]["kind"] == "unsupported_generation" {
        true => RpcError::new("incompatible", format!("apc on {target} {OTHER_GENERATION}"), hint),
        false => RpcError::from_json(e),
    }
}

/// An open pipe to the core there, past its hello.
pub struct Dialed {
    pub child: Option<tokio::process::Child>,
    pub stdin: Box<dyn tokio::io::AsyncWrite + Send + Unpin>,
    /// Framed from here on (when dialed framed); may hold bytes already read.
    pub stdout: BufReader<Reader>,
    pub stderr: Option<tokio::process::ChildStderr>,
    pub hello: Value,
    pub(crate) network: Option<crate::network::Peer>,
}

pub(crate) type Reader = Box<dyn tokio::io::AsyncRead + Send + Unpin>;

/// Dials, says hello and hangs up: the other core's hello, or why not.
pub async fn hello(paths: &crate::paths::Paths, to: Reach<'_>, session: Option<&str>) -> Result<Value, RpcError> {
    Ok(dial(paths, to, session, json!({})).await.map_err(|e| *e.error)?.hello)
}

/// Dials and says hello, with `hello` added to its params (`framed`, who we are).
pub async fn dial(
    paths: &crate::paths::Paths,
    to: Reach<'_>,
    session: Option<&str>,
    hello: Value,
) -> Result<Dialed, Unreached> {
    let mut params = json!({"generation": crate::api::GENERATION});
    params.as_object_mut().unwrap().extend(hello.as_object().cloned().unwrap_or_default());
    dial_saying(paths, to, session, &json!({"jsonrpc": "2.0", "id": 1, "method": "hello", "params": params})).await
}

/// Dials with a hello of somebody's own.
pub async fn dial_saying(
    paths: &crate::paths::Paths,
    to: Reach<'_>,
    session: Option<&str>,
    hello: &Value,
) -> Result<Dialed, Unreached> {
    let (windows, mut other_shell) = (is_windows(to.target), false);
    match dial_once(paths, to, session, hello, windows, &mut other_shell).await {
        Err(e) if other_shell => {
            if windows {
                WINDOWS.lock().unwrap_or_else(|p| p.into_inner()).retain(|t| t != to.target);
            }
            match dial_once(paths, to, session, hello, !windows, &mut other_shell).await {
                Err(_) if !windows && !is_windows(to.target) => Err(e),
                result => result,
            }
        }
        other => other,
    }
}

async fn dial_once(
    paths: &crate::paths::Paths,
    to: Reach<'_>,
    session: Option<&str>,
    hello: &Value,
    windows: bool,
    other_shell: &mut bool,
) -> Result<Dialed, Unreached> {
    let target = to.target;
    *other_shell = false;
    let not_reached = |why: &str, known: String| Unreached { error: unreachable(to, why).into(), known };
    let ssh = if to.via { "its command" } else { "ssh" };
    let mut child = pipe(paths, to, session, windows)?
        .spawn()
        .map_err(|e| not_reached(&format!("cannot run it: {e}"), format!("{ssh} can't be started: {e}")))?;
    let (mut stdin, stdout, mut stderr) =
        (child.stdin.take().unwrap(), child.stdout.take().unwrap(), child.stderr.take().unwrap());
    let _ = stdin.write_all(format!("{hello}\n").as_bytes()).await;
    // A login may print a banner first: the reply is the first line that is one.
    let mut lines = BufReader::new(Box::new(stdout) as Reader);
    let reply = async {
        let mut line = String::new();
        loop {
            line.clear();
            match lines.read_line(&mut line).await {
                Ok(1..) => match serde_json::from_str::<Value>(&line) {
                    Ok(reply) if reply["id"] == hello["id"] => return Some(reply),
                    _ if windows && line.starts_with(WAITING_CMD) => {
                        *other_shell = true;
                        return None;
                    }
                    _ => continue,
                },
                _ => return None,
            }
        }
    };
    let reply = tokio::time::timeout(Duration::from_secs(20), reply).await;
    let reply = match reply {
        Err(_) => return Err(not_reached("no answer within 20 s", "no answer within 20 s".into())),
        Ok(Some(reply)) => reply,
        Ok(None) if *other_shell => return Err(not_reached("its shell is not one of Windows", String::new())),
        Ok(None) => {
            // Bounded: something it started may hold stderr open, and a dial
            // that never ends leaves the machine "connecting" for good.
            let mut err = String::new();
            let status = tokio::time::timeout(Duration::from_secs(5), async {
                let _ = stderr.read_to_string(&mut err).await;
                child.wait().await.ok().and_then(|s| s.code())
            })
            .await
            .ok()
            .flatten();
            if !windows {
                // Windows may find Git's sh but fail in its shim or mangle
                // the script's quoting. Only our marker proves the script ran.
                *other_shell = status != Some(255) && !err.contains(NOT_HERE) && !wants_login(&err);
            }
            let missing_windows = windows && err.contains(NOT_HERE);
            if missing_windows {
                note_windows(target);
            }
            // Some connection wrappers collapse all remote failures to exit code 1.
            if status == Some(127) || err.contains(NOT_HERE) {
                let hint = format!("in a terminal, `{}` offers to copy this apc there", to.add());
                return Err(RpcError::new("apc_missing", format!("apc is not installed on {target}"), hint).into());
            }
            if wants_login(&err) {
                return Err(needs_login(to).into());
            }
            let why = err.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("the connection closed");
            let known = known_failure(&err).filter(|_| !to.via).map_or_else(
                || {
                    let how = status.map_or("was ended".into(), |code| format!("ended with {code}"));
                    format!("{ssh} {how}; apc machine ls shows what it said")
                },
                String::from,
            );
            return Err(not_reached(why.trim(), known));
        }
    };
    if windows {
        note_windows(target);
    }
    match reply.get("error") {
        Some(e) => Err(refused_hello(e, target, format!("in a terminal, `{}` offers to update it", to.add())).into()),
        None => Ok(Dialed {
            child: Some(child),
            stdin: Box::new(stdin),
            stdout: lines,
            stderr: Some(stderr),
            hello: reply["result"].clone(),
            network: None,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_comes_from_the_target_host() {
        let default_name = |target| super::default_name(target, |_| false);
        assert_eq!(default_name("rohan").as_deref(), Some("rohan"));
        assert_eq!(default_name("can@Rohan.lan").as_deref(), Some("rohan"));
        assert_eq!(default_name("ssh://can@rohan:2222").as_deref(), Some("rohan"));
        assert_eq!(ssh_target("can@10.0.0.7:4396".into()), "ssh://can@10.0.0.7:4396");
        assert_eq!(ssh_target("rohan:2222".into()), "ssh://rohan:2222");
        for unchanged in ["rohan", "can@rohan", "ssh://can@rohan:2222", "can@fe80::1", "[::1]:22x", "can@rohan:"] {
            assert_eq!(ssh_target(unchanged.into()), unchanged);
        }
        assert_eq!(default_name("root@10.0.0.7").as_deref(), Some("10.0.0.7"));
        assert_eq!(default_name("[::1]"), None);
        assert_eq!(default_name(&format!("{}-extra.example.com", "a".repeat(31))), Some("a".repeat(31)));
        assert_eq!(super::default_name("rohan", |name| name == "rohan"), Some("rohan-2".into()));
        let ssh = |target| Reach { target, via: false };
        assert!(check_target(ssh("-oProxyCommand=x")).is_err() && check_target(ssh("a b")).is_err());
        assert!(check_target(Reach { target: "fly ssh console -C", via: true }).is_ok());
    }

    #[test]
    fn id_shaped_hosts_get_a_free_name() {
        for host in ["t440s", "t14", &format!("t1{}", "b".repeat(30))] {
            let expected = format!("{}-2", &host[..host.len().min(30)]);
            assert_eq!(default_name(host, |_| false), Some(expected));
            assert_eq!(
                default_name(host, |name| name.ends_with("-2")),
                Some(format!("{}-3", &host[..host.len().min(30)]))
            );
        }
        assert_eq!(default_name("t14!", |_| false), None);
    }

    #[test]
    fn a_windows_box_gets_one_line_cmd_and_powershell_read_alike() {
        let paths = crate::paths::Paths::from_env().unwrap();
        let cmd = pipe(&paths, Reach { target: "winbox", via: false }, Some("s1"), true).unwrap();
        let line = cmd.as_std().get_args().last().unwrap().to_string_lossy().into_owned();
        assert_eq!(
            line,
            format!(
                "cmd /d /c \"if exist {WINDOWS_EXE} (set APC_SCOPE=remote-connect& {WINDOWS_EXE} connect --session s1) else if exist {WINDOWS_APC} (set APC_SCOPE=remote-connect& {WINDOWS_APC} connect --session s1) else (echo {NOT_HERE} 1>&2 & exit /b 127)\""
            )
        );
    }
}
