//! The processes of a terminal and what they are, read when asked.

use crate::api::ProcessInfo;

/// The terminal's processes: the session its program `root` leads, and what
/// left it but carries `scope`. And how to read one: None once it is gone.
pub fn terminal_processes(
    root: u32,
    _job: Vec<u32>,
    scope: Option<String>,
) -> (Vec<u32>, impl Fn(u32) -> Option<ProcessInfo>) {
    let mut pids = crate::sweep::members(scope.as_slice());
    pids.extend(crate::sweep::pids().into_iter().filter(|&pid| unsafe { libc::getsid(pid) } == root as i32));
    (pids.into_iter().map(|pid| pid as u32).collect(), reader())
}

/// What is stopped (Ctrl+Z) of the job with process group `group` of the shell `root`, by pid and
/// start: as the shell sees it, of the processes it started itself. A helper of theirs may run on.
pub fn stopped_in_job(root: u32, group: i32) -> Vec<(u32, Option<u64>)> {
    let in_group = crate::sweep::pids().into_iter().filter(|&pid| unsafe { libc::getpgid(pid) } == group);
    let known = in_group.filter_map(|pid| Some((pid as u32, known(pid as u32)?)));
    known.filter(|(_, p)| p.parent == root && p.stopped).map(|(pid, p)| (pid, p.started)).collect()
}

/// What the OS tells about any process that has not ended.
struct Known {
    stopped: bool,
    parent: u32,
    group: u32,
    name: String,
    /// Linux: in clock ticks since boot. macOS: in ms since the epoch.
    started: Option<u64>,
}

#[cfg(target_os = "linux")]
fn known(pid: u32) -> Option<Known> {
    let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
    // `pid (name) state parent group session ...`: the name may hold anything.
    let (open, close) = (stat.iter().position(|b| *b == b'(')?, stat.iter().rposition(|b| *b == b')')?);
    let fields: Vec<&str> = std::str::from_utf8(&stat[close + 1..]).ok()?.split_ascii_whitespace().collect();
    let state = *fields.first()?;
    (!matches!(state, "Z" | "X")).then_some(Known {
        stopped: state == "T",
        parent: fields.get(1)?.parse().ok()?,
        group: fields.get(2)?.parse().ok()?,
        name: String::from_utf8_lossy(&stat[open + 1..close]).into_owned(),
        started: fields.get(19).and_then(|t| t.parse().ok()),
    })
}

#[cfg(target_os = "linux")]
fn reader() -> impl Fn(u32) -> Option<ProcessInfo> {
    let stat = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    let booted: Option<u64> = stat.lines().find_map(|l| l.strip_prefix("btime ")?.trim().parse().ok());
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64;
    move |pid| {
        let Known { parent, group, name, started, .. } = known(pid)?;
        Some(ProcessInfo {
            pid,
            parent,
            group: Some(group),
            name,
            argv: crate::foreground::arguments(pid as i32).filter(|argv| !argv.is_empty()),
            cwd: crate::foreground::process_cwd(pid as i32),
            started_ms: booted.zip(started).map(|(booted, t)| booted * 1000 + t * 1000 / ticks),
            ..Default::default()
        })
    }
}

#[cfg(target_os = "macos")]
fn known(pid: u32) -> Option<Known> {
    const STOPPED: u32 = 4;
    const ZOMBIE: u32 = 5;
    fn info<T>(pid: u32, flavor: libc::c_int) -> Option<T> {
        let mut info = std::mem::MaybeUninit::<T>::zeroed();
        let size = std::mem::size_of::<T>() as libc::c_int;
        let got = unsafe { libc::proc_pidinfo(pid as i32, flavor, 0, info.as_mut_ptr().cast(), size) };
        // SAFETY: both structs asked for are plain numbers, filled whole.
        (got == size).then(|| unsafe { info.assume_init() })
    }
    let text = |chars: &[libc::c_char]| {
        let bytes: Vec<u8> = chars.iter().take_while(|c| **c != 0).map(|c| *c as u8).collect();
        String::from_utf8_lossy(&bytes).into_owned()
    };
    let whole = info::<libc::proc_bsdinfo>(pid, libc::PROC_PIDTBSDINFO).map(|i| {
        let name = if i.pbi_name[0] == 0 { text(&i.pbi_comm) } else { text(&i.pbi_name) };
        let started = i.pbi_start_tvsec * 1000 + i.pbi_start_tvusec / 1000;
        (i.pbi_status, i.pbi_ppid, i.pbi_pgid, name, Some(started))
    });
    // Another account's process tells only this much.
    let (status, parent, group, name, started) = whole.or_else(|| {
        info::<libc::proc_bsdshortinfo>(pid, libc::PROC_PIDT_SHORTBSDINFO)
            .map(|i| (i.pbsi_status, i.pbsi_ppid, i.pbsi_pgid, text(&i.pbsi_comm), None))
    })?;
    (status != ZOMBIE).then_some(Known { stopped: status == STOPPED, parent, group, name, started })
}

#[cfg(target_os = "macos")]
fn reader() -> impl Fn(u32) -> Option<ProcessInfo> {
    |pid| {
        let Known { parent, group, name, started, .. } = known(pid)?;
        Some(ProcessInfo {
            pid,
            parent,
            group: Some(group),
            name,
            argv: crate::foreground::procargs(pid as i32).map(|(argv, _)| argv),
            cwd: crate::foreground::process_cwd(pid as i32),
            started_ms: started,
            ..Default::default()
        })
    }
}
