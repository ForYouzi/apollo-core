#![cfg(unix)] // Windows' sshd is a service, and only an administrator can start it.
//! Machines, installs and forwarded agents over OpenSSH's own ssh, sshd and ssh-agent; elsewhere
//! a script takes the place of ssh. `sshd` runs as the user who runs the tests, but nothing here
//! uses that person's keys, agent, SSH config or home: `reaches` checks it.
//!
//! Another OpenSSH than the system's: put its folders first in PATH.

mod common;

use common::*;
use serde_json::json;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn find(program: &str) -> Result<PathBuf, String> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .chain(["/usr/sbin".into(), "/usr/local/sbin".into()])
        .map(|folder| folder.join(program))
        .find(|file| file.is_file())
        .ok_or_else(|| format!("no {program} on this machine"))
}

/// Children of `parent`.
fn children(parent: i64) -> Vec<i64> {
    let out = output(Command::new("ps").args(["-A", "-o", "pid=", "-o", "ppid="])).unwrap();
    let out = String::from_utf8_lossy(&out.stdout).into_owned();
    let pair = |line: &str| {
        let mut ids = line.split_whitespace().map(|id| id.parse::<i64>().unwrap_or(-1));
        Some((ids.next()?, ids.next()?))
    };
    out.lines().filter_map(pair).filter(|(_, of)| *of == parent).map(|(pid, _)| pid).collect()
}

/// No Drop runs when the test binary is aborted: this then ends `pid` and its children.
#[allow(clippy::zombie_processes)] // It ends within a second of `pid`, and then with this binary.
fn end_with_this_binary(pid: u32) {
    let watch = "while kill -0 $1 && kill -0 $2; do sleep 1; done; kill -0 $1 || { pkill -P $2; kill $2; }";
    let mut sh = Command::new("sh");
    sh.args(["-c", watch, "sh", &std::process::id().to_string(), &pid.to_string()]);
    sh.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
}

/// OpenSSH's own server on a free port of 127.0.0.1. Ends with its connections when dropped.
struct Sshd {
    root: PathBuf,
    port: u16,
    child: Child,
}

impl Sshd {
    /// `root/authorized_keys` may log in, and lands in the folders of the session at `root`.
    fn new(root: &Path) -> Result<Sshd, String> {
        for _ in 0..20 {
            let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
            let r = root.display();
            // The environment sshd gives, before the account's own shell reads its files. No `~`: that is the
            // account's home. PATH: without apc, so it is found where an install puts it.
            let config = format!(
                "ListenAddress 127.0.0.1\nPort {port}\nPidFile none\nHostKey {r}/host_key\n\
                 AuthorizedKeysFile {r}/authorized_keys\nStrictModes no\nPermitUserRC no\nPermitRootLogin yes\n\
                 UsePAM no\nPasswordAuthentication no\nKbdInteractiveAuthentication no\n\
                 SetEnv HOME={r} SHELL=/bin/sh PATH=/usr/bin:/bin APC_SESSION=test APC_TEST_ISOLATED=1 APC_SETTLE_MS=0 \
                 XDG_RUNTIME_DIR={r}/run XDG_STATE_HOME={r}/state XDG_CONFIG_HOME={r}/config\n\
                 ForceCommand exec /bin/sh {r}/login\n"
            );
            std::fs::write(root.join("sshd_config"), config).unwrap();
            match Sshd::spawn(root) {
                Ok(child) => return Ok(Sshd { root: root.into(), port, child }),
                Err(why) if why.contains("Address already in use") => {}
                Err(why) => return Err(why),
            }
        }
        Err("others took 20 free ports before sshd could".into())
    }

    fn spawn(root: &Path) -> Result<Child, String> {
        let path = root.join("sshd.log");
        let log = std::fs::File::create(&path).unwrap();
        let mut cmd = Command::new(find("sshd")?);
        cmd.args(["-D", "-e", "-f"]).arg(root.join("sshd_config")).env_clear().stdin(Stdio::null());
        let mut child =
            cmd.stdout(Stdio::null()).stderr(log).spawn().map_err(|e| format!("sshd does not start: {e}"))?;
        end_with_this_binary(child.id());
        let start = Instant::now();
        loop {
            let ended = child.try_wait().unwrap();
            let said = std::fs::read_to_string(&path).unwrap_or_default();
            if ended.is_none() && said.contains("Server listening on") {
                return Ok(child);
            }
            if ended.is_some() || start.elapsed() > Duration::from_secs(20) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("sshd does not start: {said}"));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// One process each.
    fn connections(&self) -> Vec<i64> {
        children(self.child.id().into())
    }

    /// Logins since it last started.
    fn logins(&self) -> usize {
        std::fs::read_to_string(self.root.join("sshd.log")).unwrap().matches("Accepted publickey").count()
    }

    /// Ends the server and cuts every connection to it.
    fn stop(&mut self) {
        // Stopped first: it can't take another connection while they are counted.
        unsafe { libc::kill(self.child.id() as i32, libc::SIGSTOP) };
        let connections = self.connections();
        let _ = self.child.kill();
        let _ = self.child.wait();
        for signal in [libc::SIGTERM, libc::SIGKILL] {
            for pid in &connections {
                unsafe { libc::kill(*pid as i32, signal) };
            }
            let start = Instant::now();
            while connections.iter().any(|pid| pid_alive(*pid)) && start.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    /// Listens again, on the port it had.
    fn start(&mut self) {
        let start = Instant::now();
        self.child = loop {
            match Sshd::spawn(&self.root) {
                Ok(child) => break child,
                Err(why) => {
                    let taken = why.contains("Address already in use") && start.elapsed() < Duration::from_secs(10);
                    assert!(taken, "sshd can't have port {} again: {why}", self.port);
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        };
    }
}

impl Drop for Sshd {
    fn drop(&mut self) {
        self.stop();
        // An sshd that is cut off leaves the sockets it made for forwarded agents: `login` notes only those.
        for agent in std::fs::read_to_string(self.root.join("forwarded")).unwrap_or_default().lines() {
            let _ = std::fs::remove_file(agent);
            let _ = Path::new(agent).parent().map(std::fs::remove_dir); // made for this one socket
        }
    }
}

/// As good as a machine of its own: a core in folders of its own, and the sshd that leads there.
struct Host {
    sshd: Sshd, // ends first, so no line starts that core again
    s: Session,
}

impl Host {
    fn new() -> Result<Host, String> {
        let mut s = Session::new();
        let r = s.root.display().to_string();
        for key in ["host_key", "key"] {
            let mut keygen = s.program(find("ssh-keygen")?);
            let made = output(keygen.args(["-q", "-t", "ed25519", "-N", "", "-C", key, "-f"]).arg(s.root.join(key)));
            assert!(made.as_ref().is_ok_and(|out| out.status.success()), "{made:?}");
        }
        // sshd starts it in the account's home, whatever HOME is.
        // The sshd that serves this login makes its agent's folder, and names the socket after itself.
        // (From 10.1 on it is in the account's home, which is then a throwaway one: left there.)
        let login = "case $SSH_AUTH_SOCK in /tmp/ssh-??????????/agent.$PPID)\n\
                     echo \"$SSH_AUTH_SOCK\" >> \"$HOME/forwarded\";; esac\n\
                     cd \"$HOME\" || exit\nline=$SSH_ORIGINAL_COMMAND\nunset SSH_ORIGINAL_COMMAND OLDPWD\nexec sh -c \"$line\"\n";
        std::fs::write(s.root.join("login"), login).unwrap();
        std::fs::write(s.root.join("authorized_keys"), "").unwrap();
        std::fs::create_dir_all(s.root.join("bin")).unwrap();
        std::fs::create_dir_all(s.root.join(".local/bin")).unwrap();
        let ssh = s.root.join("bin/ssh");
        std::fs::write(&ssh, format!("#!/bin/sh\nexec {} -F {r}/ssh_config \"$@\"\n", find("ssh")?.display())).unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
        s.bin = s.root.join(".local/bin/apc");
        std::os::unix::fs::symlink(BIN, &s.bin).unwrap();
        s.env.push(("PATH".into(), format!("{r}/bin:/usr/bin:/bin")));
        // A core that a command starts takes the PATH of a login shell.
        std::fs::write(s.root.join(".profile"), format!("PATH={r}/bin:$PATH\n")).unwrap();
        s.env.push(("APC_RECONNECT_MS".into(), "100".into()));
        Ok(Host { sshd: Sshd::new(&s.root)?, s })
    }

    /// The `ssh` with a config of its own, which the core running here now finds too.
    fn own_ssh(&self) -> String {
        let ssh = self.s.root.join("bin/ssh").display().to_string();
        let used = self.s.apc(&["exec", "command -v ssh"]);
        assert_eq!(String::from_utf8_lossy(&used.stdout).trim(), ssh, "the core would use the person's SSH config");
        ssh
    }

    /// Makes `ssh <name>` here lead to `there`, with more `options`.
    fn reaches(&self, there: &Host, name: &str, options: &str) {
        let (r, port) = (self.s.root.display(), there.sshd.port);
        let append = |file: PathBuf, text: String| {
            let mut file = std::fs::File::options().create(true).append(true).open(file).unwrap();
            file.write_all(text.as_bytes()).unwrap();
        };
        let public = |host: &Host, key: &str| std::fs::read_to_string(host.s.root.join(key)).unwrap();
        append(there.s.root.join("authorized_keys"), public(self, "key.pub"));
        append(self.s.root.join("known_hosts"), format!("[127.0.0.1]:{port} {}", public(there, "host_key.pub")));
        append(
            self.s.root.join("ssh_config"),
            format!(
                "Host {name}\nHostName 127.0.0.1\nPort {port}\nIdentityFile {r}/key\nIdentitiesOnly yes\n\
                 UserKnownHostsFile {r}/known_hosts\nGlobalKnownHostsFile none\nStrictHostKeyChecking yes\n{options}\n"
            ),
        );
        let ssh = self.own_ssh();
        // Nor may anything else be the person's, on either side.
        let ask = "pwd; echo apc=$(command -v apc); env";
        let seen = output(self.s.program(&ssh).args([name, ask])).unwrap();
        let log = std::fs::read_to_string(there.s.root.join("sshd.log")).unwrap_or_default();
        assert!(seen.status.success(), "{seen:?}\n{log}");
        let seen = String::from_utf8_lossy(&seen.stdout).into_owned();
        let home = there.s.root.display().to_string();
        for own in [
            format!("{home}\napc=\n"), // none on PATH, so the one in ~/.local/bin is used
            format!("\nHOME={home}\n"),
            format!("\nXDG_RUNTIME_DIR={home}/run\n"),
            format!("\nXDG_STATE_HOME={home}/state\n"),
            format!("\nXDG_CONFIG_HOME={home}/config\n"),
            "\nAPC_SESSION=test\n".into(),
        ] {
            assert!(seen.contains(&own), "{own:?} is not in this login: {seen}");
        }
        // The one thing that may be in the account's own home, and only in this folder.
        let agents = format!("\nSSH_AUTH_SOCK={}/.ssh/agent/s.", std::env::var("HOME").unwrap());
        let seen = if throwaway_account() { seen.replace(&agents, "\nSSH_AUTH_SOCK=") } else { seen };
        // Without PWD: it starts where the tests were started.
        let here = String::from_utf8_lossy(&self.s.apc(&["exec", "unset PWD; env"]).stdout).into_owned();
        for var in ["HOME", "SSH_AUTH_SOCK", "XDG_RUNTIME_DIR"] {
            let real = std::env::var(var).unwrap_or_default();
            assert!(
                real.is_empty() || !seen.contains(&real) && !here.contains(&real),
                "{var} of the person: {seen}{here}"
            );
        }
        assert!(self.s.connect_ok(), "its socket is in its own folder");
    }
}

/// Machines of their own, or None (and why, on the terminal) where there can't be any.
fn hosts<const N: usize>(forward: bool) -> Option<[Host; N]> {
    let made = || {
        if forward {
            can_forward()?;
        }
        (0..N).map(|_| Host::new()).collect::<Result<Vec<_>, String>>()
    };
    match made() {
        Ok(hosts) => hosts.try_into().ok(),
        Err(why) => {
            skip(&why);
            None
        }
    }
}

/// Set to 1 where all of this must run: in CI on Linux.
fn needed() -> bool {
    std::env::var("APC_TEST_NEEDS_SSHD").is_ok_and(|v| v == "1")
}

/// Set to 1 where the account that runs this is thrown away afterwards, so sshd may put sockets into
/// its real home: in CI on Linux.
fn throwaway_account() -> bool {
    std::env::var("APC_TEST_THROWAWAY_ACCOUNT").is_ok_and(|v| v == "1")
}

fn skip(why: &str) {
    assert!(!needed(), "this must run here: {why}");
    // Not eprintln!, which a passing test keeps to itself.
    let _ = writeln!(std::io::stderr(), "skipped: {why}");
}

/// From 10.1 on, sshd puts a forwarded agent's socket into `.ssh/agent` of the account's home,
/// whatever HOME a login gets. A person's is not ours to touch.
fn can_forward() -> Result<(), String> {
    let out = output(Command::new(find("sshd")?).arg("-V")).map_err(|e| e.to_string())?;
    let said = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned();
    let version = said.split_once("OpenSSH_").and_then(|(_, rest)| {
        let mut numbers = rest.split(|c: char| !c.is_ascii_digit()).map(str::parse::<u32>);
        Some((numbers.next()?.ok()?, numbers.next()?.ok()?))
    });
    match version {
        Some(version) if version < (10, 1) || throwaway_account() => Ok(()),
        Some((major, minor)) => {
            Err(format!("sshd {major}.{minor} would put a forwarded agent into your own ~/.ssh/agent"))
        }
        None => Err(format!("which version is this sshd? {said}")),
    }
}

/// The SSH option for an address other than the server's, as another machine has: core takes no
/// agent from a login whose two addresses are the same.
fn from_another_machine() -> Option<String> {
    // Linux has all of 127/8. Elsewhere the address of a network, if there is one: this sends nothing.
    let of_a_network = std::net::UdpSocket::bind("0.0.0.0:0")
        .and_then(|socket| socket.connect("192.0.2.1:9").and_then(|()| socket.local_addr()))
        .map(|address| address.ip().to_string());
    let usable = |ip: &String| ip != "127.0.0.1" && std::net::TcpListener::bind((ip.as_str(), 0)).is_ok();
    match ["127.0.0.2".to_string()].into_iter().chain(of_a_network).find(usable) {
        Some(ip) => Some(format!("BindAddress {ip}\n")),
        None => {
            skip("this machine has only one address, and an agent must come from another");
            None
        }
    }
}

/// OpenSSH's own agent, with one key that nothing else knows.
struct Agent {
    child: Child,
    socket: PathBuf,
    /// The public key, as `ssh-add -L` shows it.
    key: String,
}

impl Agent {
    fn new(s: &Session) -> Agent {
        let (socket, key) = (s.root.join("agent"), s.root.join("throwaway"));
        let made = output(
            s.program(find("ssh-keygen").unwrap())
                .args(["-q", "-t", "ed25519", "-N", "", "-C", "throwaway", "-f"])
                .arg(&key),
        );
        assert!(made.as_ref().is_ok_and(|out| out.status.success()), "{made:?}");
        let mut cmd = s.program(find("ssh-agent").unwrap());
        cmd.arg("-D").arg("-a").arg(&socket).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        let public = std::fs::read_to_string(key.with_extension("pub")).unwrap().trim().to_string();
        let agent = Agent { child: cmd.spawn().unwrap(), socket, key: public };
        end_with_this_binary(agent.child.id());
        agent.takes(s, &key);
        agent
    }

    fn takes(&self, s: &Session, key: &Path) {
        let add = || output(s.program(find("ssh-add").unwrap()).arg(key).env("SSH_AUTH_SOCK", &self.socket));
        wait_until("the agent to take a key", || add().is_ok_and(|out| out.status.success()));
    }

    fn give(&self, s: &mut Session) {
        s.env.push(("SSH_AUTH_SOCK".into(), self.socket.display().to_string()));
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Starts a program (`on` says where, of `s`) that keeps writing to `to` which process it is, where
/// it finds its agent, and the keys that has.
fn lists_keys(s: &Session, on: &[&str], to: &Path) {
    let list = "while :; do { echo \"$$ $SSH_AUTH_SOCK\"; ssh-add -L; } > \"$1.new\" 2>&1; mv \"$1.new\" \"$1\"; sleep 0.05; done";
    run(s, &[on, &["sh", "-c", list, "sh", to.to_str().unwrap()]].concat());
}

fn keys(at: &Path) -> String {
    std::fs::read_to_string(at).unwrap_or_default()
}

/// As a person does it. That login is then shared by everything after it.
fn add_from_a_terminal(s: &Session, what: &str) {
    let add = format!("{} machine add {what}; echo added-$?; sleep 100", s.bin.display());
    let t = run(s, &["sh", "-c", &add]);
    wait_until_for("machine add", Duration::from_secs(60), || text(s, &t).contains("added-"));
    assert!(text(s, &t).contains("added-0"), "{}", text(s, &t));
}

fn connected(s: &Session) {
    // What it says on the way tells why, when it never gets there.
    let mut last = json!(null);
    let start = Instant::now();
    while last["state"] != "connected" {
        assert!(start.elapsed() < Duration::from_secs(20), "never connected: {last}");
        std::thread::sleep(Duration::from_millis(20));
        last = s.json(&["machine", "ls"])["machines"][0].clone();
    }
}

#[test]
fn a_machine_gets_apc_over_ssh_and_an_update_keeps_its_programs() {
    let Some([here, there]) = hosts(false) else { return };
    std::fs::remove_file(&there.s.bin).unwrap();
    here.reaches(&there, "box", "ForwardAgent no");
    assert_eq!(here.s.err(&["--json", "machine", "add", "box"]).1["error"]["kind"], "apc_missing");

    let before = there.sshd.logins();
    add_from_a_terminal(&here.s, "box --install");
    let installed = there.s.bin.symlink_metadata().unwrap();
    assert!(installed.is_file() && installed.len() == Path::new(BIN).metadata().unwrap().len());
    // To do here once copies resume (#23): an install over a line that is cut after some of its bytes.
    connected(&here.s);
    let out = here.s.apc(&["exec", "--on", "box", "pwd"]);
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), there.s.root.display().to_string());

    let p = run(&here.s, &["--on", "box", "sh", "-c", "echo pid=$$.; read x; echo $$ heard $x.; sleep 100"]);
    wait_until("the program", || text(&here.s, &p).contains("pid="));
    let pid = text(&here.s, &p).split(['=', '.']).nth(1).unwrap().to_string();
    let core = there.s.json(&["server", "status"])["pid"].clone();
    here.s.json(&["machine", "update", "box"]);
    assert_ne!(there.s.json(&["server", "status"])["pid"], core, "its core was restarted");
    connected(&here.s);
    here.s.json(&["send", &p, "you"]);
    wait_until("an answer", || text(&here.s, &p).contains(&format!("{pid} heard you.")));

    assert_eq!(there.sshd.logins() - before, 1, "all of it went over one login");
    here.s.json(&["machine", "rm", "box"]);
    wait_until("the shared login's end", || there.sshd.connections().is_empty());
}

#[test]
fn a_program_there_uses_the_agent_here_again_after_the_line_was_cut() {
    let Some(from) = from_another_machine() else { return };
    let Some([mut here, mut there]) = hosts(true) else { return };
    let agent = Agent::new(&here.s);
    agent.give(&mut here.s);
    here.reaches(&there, "box", &(from + "ForwardAgent yes"));
    add_from_a_terminal(&here.s, "box");
    connected(&here.s);
    let listed = there.s.root.join("listed");
    lists_keys(&here.s, &["--on", "box"], &listed);
    wait_until("the key of the agent here", || keys(&listed).contains(&agent.key));
    let who = |listed: &str| listed.lines().next().unwrap_or_default().to_string();
    let before = who(&keys(&listed));
    let stable = there.s.root.join("run/apollo-core/test.sock.ssh-agent");
    assert!(before.ends_with(&format!(" {}", stable.display())), "{before}");

    there.sshd.stop();
    wait_until("no key while the line is down", || {
        let listed = keys(&listed);
        listed.lines().count() > 1 && !listed.contains(&agent.key)
    });
    there.sshd.start();
    wait_until("the key again", || keys(&listed).contains(&agent.key));
    assert_eq!(who(&keys(&listed)), before, "the same program, with the same path");
}

#[test]
fn a_program_there_has_no_agent_unless_another_machine_forwards_one() {
    // Without BindAddress both ends are 127.0.0.1: a login from the very same machine.
    for forward in [false, true] {
        let Some([mut here, there]) = hosts(forward) else { continue };
        let agent = Agent::new(&here.s);
        agent.give(&mut here.s);
        here.reaches(&there, "box", if forward { "ForwardAgent yes" } else { "ForwardAgent no" });
        // The core there is started by a login that stays, so an agent it brought would work.
        add_from_a_terminal(&here.s, "box");
        connected(&here.s);
        let out = here.s.apc(&["exec", "--on", "box", "ssh-add -L; echo \"agent: $SSH_AUTH_SOCK\""]);
        let out = String::from_utf8_lossy(&out.stdout).into_owned();
        assert_eq!(out, "agent: \n", "forwarded: {forward}");
    }
}

#[test]
fn two_machines_that_forward_to_each_other_both_reach_the_persons_agent() {
    let Some(from) = from_another_machine() else { return };
    for via in [false, true] {
        let Some([mut one, mut two]) = hosts(true) else { return };
        let agent = Agent::new(&one.s);
        // Both cores were started from a terminal of their own, so the agent they have is their link.
        for host in [&mut one, &mut two] {
            let link = host.s.root.join("run/apollo-core/test.sock.ssh-agent");
            host.s.env.push(("SSH_AUTH_SOCK".into(), link.display().to_string()));
            host.s.json(&["server", "start"]);
        }
        // A person is connected to both.
        let register = |conn: &mut Conn| {
            let reply = conn.call(1, "ssh_agent.register", json!({"path": agent.socket}));
            assert_eq!(reply["result"]["used"], true, "{reply}");
        };
        let (mut at_one, mut at_two) = (one.s.connect(), two.s.connect());
        register(&mut at_one);
        let forward = format!("{from}ForwardAgent yes");
        one.reaches(&two, "two", &forward);
        two.reaches(&one, "one", &forward);
        for (host, to) in [(&one, "two"), (&two, "one")] {
            // Whatever `one` forwarded: both links lead to an agent that lasts when their core connects.
            register(&mut at_two);
            let command = format!("{} {to}", host.own_ssh());
            let how = if via { vec!["--via", &command, "--name", to] } else { vec![to] };
            host.s.json(&[&["machine", "add"], &how[..]].concat());
            connected(&host.s);
        }
        for (host, to) in [(&one, "two"), (&two, "one")] {
            for on in [&[][..], &["--on", to]] {
                let listed = host.s.root.join(format!("listed-{}", on.len()));
                lists_keys(&host.s, on, &listed);
                wait_until("the person's key", || keys(&listed).contains(&agent.key));
            }
        }

        // Without the person, `two` has only what `one` forwards. A link that came back would now ask itself.
        drop(at_two);
        let (link, was) =
            (two.s.root.join("run/apollo-core/test.sock.ssh-agent"), agent.socket.canonicalize().unwrap());
        wait_until("two's link to leave that agent", || link.read_link().ok() != Some(was.clone()));
        let listed = one.s.root.join("listed-last");
        lists_keys(&one.s, &[], &listed);
        wait_until("the person's key", || keys(&listed).contains(&agent.key));
    }
}

/// `one` starts the core on `two` by a login that brings its agent, and `two` connects back. What
/// `two` forwards is `one`'s to use even after that login.
#[test]
fn a_core_forwards_what_lasts_but_not_the_agent_of_the_login_that_started_it() {
    let Some(from) = from_another_machine() else { return };
    for case in ["only the login's agent", "an agent named in the SSH config", "an agent set by the profile"] {
        let Some([mut one, mut two]) = hosts(true) else { return };
        let (ones, twos) = (Agent::new(&one.s), Agent::new(&two.s));
        ones.give(&mut one.s);
        let named = format!("ForwardAgent {}", twos.socket.display());
        one.reaches(&two, "two", &format!("{from}ForwardAgent yes"));
        two.reaches(
            &one,
            "one",
            &format!("{from}{}", if case.contains("config") { &named } else { "ForwardAgent yes" }),
        );
        let expected = if case.contains("only") {
            // Signing in still takes that agent: nothing else has the key now.
            ones.takes(&two.s, &two.s.root.join("key"));
            std::fs::remove_file(two.s.root.join("key")).unwrap();
            &ones.key
        } else {
            &twos.key
        };
        if case.contains("profile") {
            let mut profile = std::fs::File::options().append(true).open(two.s.root.join(".profile")).unwrap();
            writeln!(profile, "export SSH_AUTH_SOCK={}", twos.socket.display()).unwrap();
        }
        two.s.json(&["server", "stop"]);
        add_from_a_terminal(&one.s, "two"); // starts the core there
        connected(&one.s);
        two.own_ssh(); // that is another core than the one asked before
        two.s.json(&["machine", "add", "one"]);
        connected(&two.s);

        // That login ends, but not the one back: an agent it brought would still seem to answer.
        two.sshd.stop();
        let out = one.s.apc(&["exec", "ssh-add -L 2>&1"]);
        let out = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(out.contains(expected), "{case}: {out}");
    }
}
