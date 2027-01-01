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
    let folder = std::fs::read_link(format!("/proc/{pid}/cwd"))?;
    let name = folder.display().to_string();
    // The kernel's word about one that is gone, not a part of its name.
    Ok(name.strip_suffix(" (deleted)").filter(|_| !folder.exists()).map_or(name.clone(), str::to_owned))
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

/// The job a shell holds suspended.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub(crate) struct Job {
    /// Its process group.
    pub group: i32,
    /// What was stopped of it then, by pid and start: its leader may be gone since, and another
    /// process or group may get an old number.
    pub stopped: Vec<(u32, Option<u64>)>,
}

impl Job {
    /// Those of it that are left behind the shell `root`: whether each is stopped now.
    fn left(&self, root: u32) -> Vec<bool> {
        let mut members = crate::platform::job_members(root, self.group);
        members.retain(|m| self.stopped.contains(&(m.pid, m.started)));
        members.iter().map(|m| m.stopped).collect()
    }
}

/// The group `group` of the shell `root`, if something of it is stopped.
fn suspended_job(root: u32, group: i32) -> Option<Job> {
    let members = crate::platform::job_members(root, group);
    let stopped: Vec<_> = members.iter().filter(|m| m.stopped).map(|m| (m.pid, m.started)).collect();
    (!stopped.is_empty()).then_some(Job { group, stopped })
}

/// Whether its suspended job still is.
pub(crate) fn still_suspended(t: &Terminal) -> bool {
    t.pid.zip(t.job.as_ref()).is_some_and(|(root, job)| job.left(root).contains(&true))
}

/// Whether nothing of a process group is left. Where there are none, it is the one program in front.
fn is_over(group: i32) -> bool {
    if crate::platform::foreground_tracks_jobs() {
        !crate::platform::group_lives(group)
    } else {
        alive(group).is_none()
    }
}

/// When the leader of a process group started, if that can be told.
fn start_of(group: i32) -> Option<u64> {
    alive(group).map(|leader| leader.identity.start)
}

fn alive(pid: i32) -> Option<crate::platform::ResumeProcess> {
    match crate::platform::resume_process(pid as u32) {
        crate::platform::ProcessState::Alive(process) => Some(process),
        _ => None,
    }
}

/// Whether the program `of` that a status is for is gone, and the shell `root` started `group` after
/// it. What else can be in front is a tool of the agent, or the agent again after one.
fn followed(root: u32, of: (i32, Option<u64>), group: i32) -> bool {
    let after = |now: &crate::platform::ResumeProcess| {
        now.parent == root && of.1.is_some_and(|before| now.identity.start >= before)
    };
    of.0 != group
        && !crate::platform::group_lives(of.0)
        && alive(group).as_ref().is_some_and(after)
        && about(root as i32, || None).as_ref().is_some_and(shell_root)
}

/// A report can be of another program than the one before, whose status is gone with it.
pub(crate) fn whose_is_open(t: &mut Terminal) {
    t.status_of.take_if(|(group, _)| !crate::platform::group_lives(*group));
}

/// Whether what was seen in front last doesn't tell whose a new report is.
pub(crate) fn unsure(t: &Terminal) -> bool {
    t.suspended || t.front.is_none()
}

/// Whether a report comes from another program than the suspended one whose status stands: from
/// what was seen in front, or printed while that one is stopped.
pub(crate) fn from_another(t: &Terminal, source: Option<&crate::status::Source>) -> bool {
    let printed = source.is_none() || !crate::status::stands(t);
    t.suspended && (t.front.is_some() || (printed && still_suspended(t)))
}

impl Core {
    /// Keeps every live terminal's `foreground` current.
    pub async fn watch_foreground(self: Arc<Self>) {
        let ms = std::env::var("APC_FOREGROUND_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(500);
        loop {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            let live: Vec<u32> = self.lock().reg.terminals.values().filter(|t| t.is_live()).map(|t| t.id()).collect();
            for id in live {
                self.look_in_front(id).await;
                self.reconcile_resume(id); // by what is in front now, before anybody can act on it
            }
        }
    }

    /// What is in front in terminal `id` now, with an event on each change. A program that is over
    /// loses its status: the shell is back and doesn't hold it suspended.
    pub(crate) async fn look_in_front(&self, id: u32) {
        let pgid = self.foreground(id).await;
        let sent = self.lock().progress_sent.get(&id).map_or(0, |(sent, _)| *sent);
        let now = (pgid > 0).then_some(pgid).and_then(|pid| {
            about(pid, || {
                let st = self.lock();
                reported_directory(st.screens.get(&id)?.reported_pwd()?, &crate::platform::hostname())
            })
        });
        // Looked up here, as it reads the disk.
        let checkout = now.as_ref().and_then(|now| {
            let known = self.lock().reg.terminals.get(&id).and_then(|t| t.checkout.clone());
            known.is_none_or(|known| !known.is_of(&now.cwd)).then(|| crate::called::Checkout::of(&now.cwd))
        });
        let started = now.as_ref().and_then(|now| start_of(now.pid));
        let named = self.lock().reg.terminals.get(&id).and_then(Terminal::named_group);
        let named_over = named.is_some_and(|group| group != pgid && is_over(group));
        let known = |t: &Terminal| (t.pid, t.front, t.job.clone());
        let (root, before, was, holds, status_of, heard, worked) = {
            let st = self.lock();
            let Some(t) = st.reg.terminals.get(&id).filter(|t| t.is_live()) else { return };
            let (root, before, was) = known(t);
            let holds = before.is_some() || t.progress.is_some() || crate::status::stands(t);
            (root, before, was, holds, t.status_of, t.heard.len(), crate::status::working(t))
        };
        // A pipeline's leader can be gone, but the program of the terminal can't: that is a failed look.
        let seen = now.is_some() || (pgid > 0 && Some(pgid as u32) != root);
        let shell = now.as_ref().is_some_and(|n| Some(n.pid as u32) == root && shell_root(n));
        let at_shell = shell && crate::platform::foreground_tracks_jobs();
        // The suspended job, unless it is in front again; and whether a program that had a status is over.
        let (job, over) = match (root, &was) {
            (Some(root), Some(job)) if seen => {
                let left = job.left(root);
                let again = pgid == job.group && !left.is_empty();
                let job = was.clone().filter(|job| pgid != job.group && left.contains(&true));
                (job.clone(), job.is_none() && !again)
            }
            (Some(root), None) if at_shell => {
                let job = before.filter(|group| *group != pgid).and_then(|group| suspended_job(root, group));
                (job.clone(), job.is_none())
            }
            (Some(root), None) if seen && status_of.is_some_and(|of| followed(root, of, pgid)) => (None, true),
            _ => (was.clone(), false),
        };
        if over && (holds || was.is_some()) && self.foreground(id).await != pgid {
            return; // back in front since we asked
        }
        let mut st = self.lock();
        let same = |t: &&mut Terminal| t.is_live() && known(t) == (root, before, was.clone()) && t.heard.len() >= heard;
        let Some(t) = st.reg.terminals.get_mut(&id).filter(same) else { return };
        // What came in since then is of the program that came next, not of the one that is over. A clear
        // before it is about the old one.
        let mut since = std::mem::take(&mut t.heard).split_off(heard);
        let old = since.iter().take_while(|(r, _)| r.state == "clear").count();
        since.drain(..if over && !at_shell { old } else { since.len() });
        if at_shell && over {
            t.report_seqs.clear(); // the next program's hook counts from its own start
        }
        let mut change = None;
        if over && (t.suspended || crate::status::stands(t)) {
            t.first_task_turn = None;
            let mut reset = crate::status::reset(t);
            if !since.is_empty() && !worked && std::mem::take(&mut reset.turn_ended) {
                t.turn -= 1; // it is the next one that works
            }
            change = Some(reset);
        } else if job != was {
            t.suspended = job.is_some();
            t.job = job;
            change = Some(crate::status::Change { suspended: true, ..Default::default() });
        }
        if seen {
            t.front = (!shell).then_some(pgid);
        }
        whose_is_open(t);
        if !crate::status::stands(t) {
            t.status_of = None;
        } else if t.status_of.is_none() && crate::platform::foreground_tracks_jobs() {
            t.status_of = t.front.map(|group| (group, alive(group).map(|leader| leader.identity.start)));
        }
        // No program is in front, or another one than at the last look, and it sent nothing since.
        let another = seen && before.is_some() && before != t.front;
        let (count, looked) = st.progress_sent.get(&id).copied().unwrap_or_default();
        let progress_over = at_shell || (another && count == looked);
        if seen && let Some((_, looked)) = st.progress_sent.get_mut(&id) {
            *looked = sent;
        }
        let t = st.reg.terminals.get_mut(&id).expect("live terminal");
        let foreground_changed = t.foreground != now;
        // Its leader can be gone with the agent still there, as in a pipeline: the next look finds it again.
        let in_front = |agent: &crate::agents::Found| now.as_ref().is_some_and(|now| agent.is_in_front(now.pid));
        let agent_over = foreground_changed && t.agent.as_ref().is_some_and(|agent| !in_front(agent));
        if let Some(f) = &now {
            t.last_cwd = Some(f.cwd.clone());
        }
        t.foreground = now.clone();
        let moved = checkout.is_some(); // also when core only learns now what the folder is called
        t.checkout = checkout.or(t.checkout.take());
        let named = t.named.clone();
        if seen {
            t.name_looked(over || named_over, started);
        }
        let renamed = moved || t.named != named;
        if change.as_ref().is_some_and(|change| change.suspended) {
            self.save(&st); // after a crash, it tells whose the reports in the holder's tail are
        } else if change.is_some() || foreground_changed {
            self.save_soon();
        }
        if let Some(change) = change {
            self.status_changed(&mut st, id, change);
        }
        if !since.is_empty() {
            let t = st.reg.terminals.get_mut(&id).expect("live terminal");
            let turn = t.turn;
            for (report, source) in &since {
                match source {
                    Some(source) => drop(crate::status::apply_from(t, report, source)),
                    None => drop(crate::status::apply(t, report)),
                }
            }
            t.turn = turn; // counted as they came
            t.status_of = t.front.filter(|_| crate::status::stands(t)).map(|group| (group, start_of(group)));
            self.status_changed(&mut st, id, crate::status::Change { status: true, ..Default::default() });
        }
        if progress_over {
            self.set_progress(&mut st, id, None);
        }
        if agent_over {
            self.agent_is(&mut st, id, None);
        }
        if foreground_changed {
            self.emit(&mut st, "foreground", id, serde_json::to_value(&now).unwrap_or_default());
        } else if renamed {
            st.reg.name_all();
            self.tell_names(&mut st);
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
        // The suspended group is gone: it ended just now.
        let job = Some(Job { group: i32::MAX, stopped: vec![(1, Some(1))] });
        (t.pid, t.job, t.suspended) = (Some(std::process::id()), job, true);
        t.records.insert("sub".into(), serde_json::from_value(serde_json::json!({"state": "working"})).unwrap());
        let hook = crate::status::Source::default();
        t.front = Some(7);
        assert!(from_another(t, None) && from_another(t, Some(&hook)));
        t.front = None;
        assert!(!from_another(t, Some(&hook)), "the shell is in front: a late hook of the suspended one");
        t.suspended = false;
        t.front = Some(7);
        assert!(!from_another(t, None) && !from_another(t, Some(&hook)));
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
