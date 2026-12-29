//! What runs in a terminal right now: its foreground process and that
//! process's folder. Raw facts, read about twice a second; clients name and
//! draw programs themselves.

use crate::runtime::Core;
use crate::terminals::Terminal;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;

#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug, PartialEq)]
pub struct Foreground {
    /// The foreground process group's leader.
    pub pid: i32,
    /// Its name as the OS has it (`node`, `vim`, `sh`).
    pub name: String,
    pub argv: Vec<String>,
    /// Its working directory (from the OS, or a terminal report if access is denied).
    pub cwd: String,
}

/// The facts about `pid`, if it is still there to read.
#[cfg(target_os = "linux")]
fn about(pid: i32, reported_cwd: impl FnOnce() -> Option<String>) -> Option<Foreground> {
    let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?.trim_end().to_string();
    let argv = arguments(pid)?;
    let cwd = match read_process_cwd(pid) {
        Ok(cwd) => cwd,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => reported_cwd()?,
        Err(_) => return None,
    };
    Some(Foreground { pid, name, argv, cwd })
}

#[cfg(target_os = "linux")]
pub(crate) fn arguments(pid: i32) -> Option<Vec<String>> {
    std::fs::read(format!("/proc/{pid}/cmdline")).ok().map(|line| split_arguments(&line))
}

/// Each argument ends with a NUL, an empty one too.
#[cfg(any(target_os = "linux", test))]
fn split_arguments(line: &[u8]) -> Vec<String> {
    if line.is_empty() {
        return Vec::new();
    }
    let line = line.strip_suffix(b"\0").unwrap_or(line);
    let mut args: Vec<_> = line.split(|b| *b == 0).map(|arg| String::from_utf8_lossy(arg).into_owned()).collect();
    // A program that wrote its title over them (Node does) leaves the rest as zeros: no arguments.
    let zeros = args.iter().rev().take_while(|a| a.is_empty()).count();
    if zeros > 1 {
        args.truncate(args.len() - zeros);
    }
    args
}

/// A pseudo console has no foreground group: this is the program the
/// platform put in front, with the folder and command line Windows keeps in
/// its memory.
#[cfg(windows)]
fn about(pid: i32, _reported_cwd: impl FnOnce() -> Option<String>) -> Option<Foreground> {
    let startup = crate::platform::startup(pid as u32)?;
    let name = startup.image.rsplit('\\').next().unwrap_or(&startup.image).to_string();
    Some(Foreground { pid, name, argv: startup.argv()?, cwd: startup.cwd })
}

#[cfg(target_os = "macos")]
fn about(pid: i32, _reported_cwd: impl FnOnce() -> Option<String>) -> Option<Foreground> {
    let mut name = [0u8; 256];
    let n = unsafe { libc::proc_name(pid, name.as_mut_ptr().cast(), name.len() as u32) };
    let name = String::from_utf8_lossy(&name[..n.max(0) as usize]).into_owned();
    let cwd = process_cwd(pid)?;
    let (argv, _) = procargs(pid)?;
    Some(Foreground { pid, name, argv, cwd })
}

#[cfg(target_os = "linux")]
pub(crate) fn process_cwd(pid: i32) -> Option<String> {
    read_process_cwd(pid).ok()
}

#[cfg(target_os = "linux")]
fn read_process_cwd(pid: i32) -> std::io::Result<String> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).map(|path| path.display().to_string())
}

#[cfg(windows)]
pub(crate) fn process_cwd(pid: i32) -> Option<String> {
    about(pid, || None).map(|p| p.cwd)
}

#[cfg(target_os = "macos")]
pub(crate) fn process_cwd(pid: i32) -> Option<String> {
    let mut vnode: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
    if unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDVNODEPATHINFO, 0, (&raw mut vnode).cast(), size) } != size {
        return None;
    }
    let path = unsafe { std::ffi::CStr::from_ptr(vnode.pvi_cdir.vip_path.as_ptr().cast()) };
    Some(path.to_string_lossy().into_owned())
}

/// KERN_PROCARGS2: argc, the executable path, the arguments, then the
/// environment, each NUL-terminated. Returns (arguments, environment).
#[cfg(target_os = "macos")]
pub fn procargs(pid: i32) -> Option<(Vec<String>, Vec<u8>)> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size: libc::size_t = 0;
    let call = |buf: *mut libc::c_void, size: &mut libc::size_t, mib: &mut [i32; 3]| unsafe {
        libc::sysctl(mib.as_mut_ptr(), 3, buf, size, std::ptr::null_mut(), 0)
    };
    if call(std::ptr::null_mut(), &mut size, &mut mib) != 0 || size < 4 {
        return None;
    }
    let mut buf = vec![0u8; size];
    if call(buf.as_mut_ptr().cast(), &mut size, &mut mib) != 0 {
        return None;
    }
    buf.truncate(size);
    let argc = i32::from_ne_bytes(buf.get(..4)?.try_into().ok()?) as usize;
    let mut rest = &buf[4..];
    let one = |r: &[u8]| -> Option<usize> { r.iter().position(|b| *b == 0) };
    rest = &rest[one(rest)? + 1..]; // the executable path
    while rest.first() == Some(&0) {
        rest = &rest[1..]; // its padding
    }
    let mut argv = Vec::with_capacity(argc);
    for _ in 0..argc {
        let end = one(rest)?;
        argv.push(String::from_utf8_lossy(&rest[..end]).into_owned());
        rest = &rest[end + 1..];
    }
    Some((argv, rest.to_vec()))
}

fn shell_root(root: &Foreground) -> bool {
    // Command and script wrappers can share their foreground group with a live agent.
    if root.argv.iter().skip(1).any(|arg| {
        (!arg.starts_with('-') && !arg.starts_with('+'))
            || matches!(arg.split('=').next(), Some("--command" | "--commands"))
            || (arg.starts_with('-') && !arg.starts_with("--") && arg[1..].contains('c'))
    }) {
        return false;
    }
    let program =
        if root.name.is_empty() { root.argv.first().map(String::as_str).unwrap_or_default() } else { &root.name };
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let lower = name.to_ascii_lowercase();
    let base = lower.strip_suffix(".exe").unwrap_or(&lower);
    matches!(base, "sh" | "bash" | "zsh" | "fish" | "nu" | "dash" | "ksh" | "tcsh" | "pwsh" | "powershell" | "cmd")
}

fn reported_directory(report: &str, hostname: &str) -> Option<String> {
    let (uri, escaped) = match report.split_once(':')? {
        ("file", uri) => (uri, true),
        ("kitty-shell-cwd", uri) => (uri, false),
        _ => return None,
    };
    let path = if let Some(uri) = uri.strip_prefix("//") {
        let (host, path) = uri.split_at(uri.find('/')?);
        if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") && !host.eq_ignore_ascii_case(hostname) {
            return None;
        }
        path
    } else {
        uri
    };
    if !path.starts_with('/') {
        return None;
    }

    let path = if escaped {
        let mut bytes = path.bytes();
        let mut decoded = Vec::with_capacity(path.len());
        while let Some(b) = bytes.next() {
            decoded.push(match b {
                b'%' => {
                    let hi = char::from(bytes.next()?).to_digit(16)?;
                    let lo = char::from(bytes.next()?).to_digit(16)?;
                    ((hi << 4) | lo) as u8
                }
                b'?' | b'#' => return None,
                _ => b,
            });
        }
        String::from_utf8(decoded).ok()?
    } else {
        path.to_owned()
    };
    (!path.starts_with("//") && !path.chars().any(char::is_control)).then_some(path)
}

/// The job in front of a shell, or the one it holds suspended.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub(crate) struct Job {
    /// Its process group.
    group: i32,
    /// What was stopped of it when it was suspended, by pid and start: its leader may be gone
    /// since, and another process may get an old number.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    stopped: Vec<(u32, Option<u64>)>,
}

impl Job {
    /// What of it is stopped now behind the shell `root`. Nothing: it ended, or runs.
    fn stopped(&self, root: u32) -> Vec<(u32, Option<u64>)> {
        self.known(crate::platform::stopped_in_job(root, self.group))
    }

    fn known(&self, mut stopped: Vec<(u32, Option<u64>)>) -> Vec<(u32, Option<u64>)> {
        stopped.retain(|p| self.stopped.is_empty() || self.stopped.contains(p));
        stopped
    }
}

/// Whether a report comes from another program than the suspended one whose status stands: from
/// what was seen in front, or printed while that one is stopped.
pub(crate) fn from_another(t: &Terminal, source: Option<&crate::status::Source>) -> bool {
    let another_in_front = t.foreground.as_ref().is_some_and(|f| Some(f.pid as u32) != t.pid);
    let printed = source.is_none() || !crate::status::stands(t);
    let stopped = || t.pid.zip(t.job.as_ref()).is_some_and(|(root, job)| !job.stopped(root).is_empty());
    t.suspended && (another_in_front || (printed && stopped()))
}

impl Core {
    /// Keeps every live terminal's `foreground` current.
    pub async fn watch_foreground(self: Arc<Self>) {
        let ms = std::env::var("APC_FOREGROUND_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(500);
        loop {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            let live: Vec<u32> = self.lock().reg.terminals.values().filter(|t| t.is_live()).map(|t| t.id()).collect();
            for id in live {
                self.reconcile_resume(id);
                self.look_in_front(id).await;
            }
        }
    }

    /// What is in front in terminal `id` now, with an event on each change. A program that is over
    /// loses its status: the shell is back and doesn't hold it suspended.
    pub(crate) async fn look_in_front(&self, id: u32) {
        let pgid = self.foreground(id).await;
        let now = (pgid > 0).then_some(pgid).and_then(|pid| {
            about(pid, || {
                let st = self.lock();
                reported_directory(st.screens.get(&id)?.reported_pwd()?, &crate::platform::hostname())
            })
        });
        let (root, job, suspended, holds) = {
            let st = self.lock();
            let Some(t) = st.reg.terminals.get(&id).filter(|t| t.is_live()) else { return };
            let holds = t.job.is_some() || t.progress.is_some() || crate::status::stands(t);
            (t.pid, t.job.clone(), t.suspended, holds)
        };
        // A pipeline's leader can be gone, but the program of the terminal can't: that is a failed look.
        let seen = now.is_some() || (pgid > 0 && Some(pgid as u32) != root);
        let at_shell = crate::platform::foreground_tracks_jobs()
            && now.as_ref().is_some_and(|n| Some(n.pid as u32) == root && shell_root(n));
        let behind = job.as_ref().filter(|job| seen && job.group != pgid && (at_shell || suspended));
        let stopped = root.zip(behind).map_or(Vec::new(), |(root, job)| job.stopped(root));
        // Ended, or running on behind what is in front.
        let over = stopped.is_empty() && (at_shell || behind.is_some());
        if over && holds && self.foreground(id).await != pgid {
            return; // back in front since we asked
        }
        let mut st = self.lock();
        let same = |t: &&mut Terminal| t.is_live() && t.job == job && t.suspended == suspended;
        let Some(t) = st.reg.terminals.get_mut(&id).filter(same) else { return };
        if at_shell && over {
            t.report_seqs.clear(); // the next program's hook counts from its own start
        }
        let mut change = None;
        if over && (suspended || crate::status::stands(t)) {
            t.first_task_turn = None;
            change = Some(crate::status::reset(t));
        } else if over {
            t.job = None;
        } else if seen {
            t.suspended = !stopped.is_empty();
            if !t.suspended {
                t.job = Some(Job { group: pgid, stopped });
            } else if let Some(job) = t.job.as_mut().filter(|_| !suspended) {
                job.stopped = stopped;
            }
            change =
                (t.suspended != suspended).then(|| crate::status::Change { suspended: true, ..Default::default() });
        }
        let foreground_changed = t.foreground != now;
        if let Some(f) = &now {
            t.last_cwd = Some(f.cwd.clone());
        }
        t.foreground = now.clone();
        if change.is_some() || foreground_changed {
            self.save_soon();
        }
        if let Some(change) = change {
            self.status_changed(&mut st, id, change);
        }
        if at_shell {
            self.set_progress(&mut st, id, None);
        }
        if foreground_changed {
            self.emit(&mut st, "foreground", id, serde_json::to_value(&now).unwrap_or_default());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_beside_a_suspended_program_is_from_what_is_in_front() {
        let mut reg = crate::terminals::Registry::default();
        let new = crate::terminals::NewTerminal { argv: vec!["sh".into()], ..Default::default() };
        let id = reg.create(new, 0).unwrap();
        let t = reg.terminals.get_mut(&id).unwrap();
        let front = |pid| Some(Foreground { pid, name: "x".into(), argv: vec![], cwd: "/".into() });
        // The suspended group is gone: it ended just now.
        let job = Some(Job { group: i32::MAX, stopped: vec![(1, Some(1))] });
        (t.pid, t.job, t.suspended) = (Some(std::process::id()), job, true);
        t.records.insert("sub".into(), serde_json::from_value(serde_json::json!({"state": "working"})).unwrap());
        let hook = crate::status::Source::default();
        t.foreground = front(7);
        assert!(from_another(t, None) && from_another(t, Some(&hook)));
        t.foreground = front(std::process::id() as i32);
        assert!(!from_another(t, Some(&hook)), "a late hook of the suspended one, for all we know");
        t.suspended = false;
        t.foreground = front(7);
        assert!(!from_another(t, None) && !from_another(t, Some(&hook)));
    }

    #[test]
    fn a_suspended_job_is_known_by_its_processes_not_by_their_numbers() {
        let stopped = |p: &[(u32, u64)]| p.iter().map(|&(pid, start)| (pid, Some(start))).collect::<Vec<_>>();
        let job = Job { group: 7, stopped: stopped(&[(7, 100), (8, 101)]) };
        assert_eq!(job.known(stopped(&[(8, 101)])), stopped(&[(8, 101)]), "its leader is gone");
        assert_eq!(job.known(stopped(&[(7, 900)])), [], "a new process with an old number");
        let in_front = Job { group: 7, stopped: vec![] };
        assert_eq!(in_front.known(stopped(&[(7, 100)])), stopped(&[(7, 100)]), "seen stopped for the first time");
    }

    #[test]
    fn an_empty_argument_stays() {
        assert_eq!(split_arguments(b"sh\0\0two words\0bad\xff\0\0"), ["sh", "", "two words", "bad\u{fffd}", ""]);
        assert!(split_arguments(b"").is_empty());
        assert_eq!(split_arguments(b"node: my title\0\0\0\0\0"), ["node: my title"], "zeros after a rewritten title");
    }

    #[test]
    fn directory_reports_accept_local_absolute_paths_only() {
        for (report, path) in [
            ("file:/tmp", "/tmp"),
            ("file:///", "/"),
            ("file://LOCALHOST/tmp/a%20b%23c", "/tmp/a b#c"),
            ("file://host/tmp/%C3%A9", "/tmp/\u{e9}"),
            ("kitty-shell-cwd://host/tmp/a%20b#c", "/tmp/a%20b#c"),
        ] {
            assert_eq!(reported_directory(report, "host").as_deref(), Some(path), "{report}");
        }
        for report in [
            "",
            "https://host/tmp",
            "file://elsewhere/tmp",
            "file://host",
            "file:relative/path",
            "file:///tmp?query",
            "file:///tmp#fragment",
            "file:///%2Felsewhere/tmp",
            "file:///tmp/%00",
            "file:///tmp/%A",
            "file:///tmp/%FF",
        ] {
            assert_eq!(reported_directory(report, "host"), None, "{report}");
        }
    }

    #[test]
    fn command_flags_keep_shell_roots_from_clearing_live_status() {
        for shell in ["sh", "bash", "zsh", "fish", "nu", "dash", "ksh", "tcsh"] {
            let mut root = Foreground { pid: 1, name: shell.into(), argv: vec![shell.into()], cwd: "/".into() };
            assert!(shell_root(&root), "{shell}");
            for arg in ["-i", "-li", "--login", "--no-config"] {
                root.argv = vec![shell.into(), arg.into()];
                assert!(shell_root(&root), "{shell} {arg}");
            }
            for arg in ["-c", "-cecho", "-ic echo", "--command", "--command=echo", "--commands", "--commands=echo"] {
                root.argv = vec![shell.into(), arg.into()];
                assert!(!shell_root(&root), "{shell} {arg}");
            }
        }
    }
}
