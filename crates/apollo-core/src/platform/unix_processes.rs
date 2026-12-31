//! The processes of a terminal and what they are, read when asked.

use super::JobMember;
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

/// The processes in the group `group` of the session that `root` leads.
pub(crate) fn job_members(root: u32, group: i32) -> Vec<JobMember> {
    let mut pids = crate::sweep::pids();
    pids.retain(|&pid| unsafe { libc::getpgid(pid) == group && libc::getsid(pid) == root as i32 });
    let member = |pid: i32| {
        let Known { stopped, started, .. } = known(pid as u32)?;
        Some(JobMember { pid: pid as u32, started, stopped })
    };
    pids.into_iter().filter_map(member).collect()
}

/// What the OS tells about any process that has not ended.
struct Known {
    stopped: bool,
    parent: u32,
    group: u32,
    name: String,
    /// Linux: in clock ticks since boot. macOS: in ms since the epoch.
    started: Option<u64>,
    /// The number of its terminal's device.
    terminal: Option<u32>,
}

/// The process group of `pid`, what a terminal has in front. The program that a person means need not
/// lead it: some systems have an `env` that stays before what it starts.
pub fn group_of(pid: u32) -> i32 {
    match unsafe { libc::getpgid(pid as i32) } {
        group if group > 0 => group,
        _ => pid as i32,
    }
}

/// Whether anything of a process group is still there.
pub fn group_lives(group: i32) -> bool {
    let sent = unsafe { libc::killpg(group, 0) } == 0;
    sent || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// The longest line that a program on the terminal of `pid` can read, while the system collects
/// lines for it. What is longer loses its end without a word, on macOS also its Enter.
pub fn line_limit(pid: u32) -> Option<usize> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    let path = terminal_path(known(pid)?.terminal?)?;
    let flags = libc::O_NOCTTY | libc::O_NONBLOCK;
    let terminal = std::fs::File::options().read(true).custom_flags(flags).open(path).ok()?;
    let mut mode = std::mem::MaybeUninit::<libc::termios>::uninit();
    // SAFETY: filled when it says so.
    let mode = unsafe { (libc::tcgetattr(terminal.as_raw_fd(), mode.as_mut_ptr()) == 0).then(|| mode.assume_init()) }?;
    let limit = if cfg!(target_os = "macos") { 1023 } else { 4095 };
    (mode.c_lflag & libc::ICANON != 0).then_some(limit)
}

#[cfg(target_os = "linux")]
fn terminal_path(device: u32) -> Option<String> {
    let (major, minor) = ((device >> 8) & 0xfff, (device & 0xff) | ((device >> 12) & 0xfff00));
    (major == 136).then(|| format!("/dev/pts/{minor}"))
}

#[cfg(target_os = "macos")]
fn terminal_path(device: u32) -> Option<String> {
    unsafe extern "C" {
        fn devname_r(
            device: libc::dev_t,
            kind: libc::mode_t,
            name: *mut libc::c_char,
            size: libc::c_int,
        ) -> *mut libc::c_char;
    }
    let mut name = [0 as libc::c_char; 64];
    // SAFETY: it writes at most the size it is told, with a zero at the end.
    let found =
        unsafe { devname_r(device as libc::dev_t, libc::S_IFCHR, name.as_mut_ptr(), name.len() as libc::c_int) };
    let name = (!found.is_null()).then(|| unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) })?;
    Some(format!("/dev/{}", name.to_str().ok()?))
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
        terminal: fields.get(4).and_then(|t| t.parse::<i32>().ok()).filter(|t| *t != 0).map(|t| t as u32),
    })
}

#[cfg(target_os = "linux")]
fn booted(stat: &str) -> Option<u64> {
    stat.lines().find_map(|line| line.strip_prefix("btime ")?.trim().parse().ok())
}

/// How much earlier than it was `started_ms` says that a process began: the kernel tells its own start
/// in whole seconds.
#[cfg(target_os = "linux")]
pub(crate) fn starts_early_ms() -> u64 {
    let read = |path| std::fs::read_to_string(path).unwrap_or_default();
    let up = read("/proc/uptime").split(' ').next().and_then(|up| up.parse::<f64>().ok());
    let Some((booted, up)) = booted(&read("/proc/stat")).zip(up) else { return 0 };
    crate::runtime::now_ms().saturating_sub((up * 1000.0) as u64).saturating_sub(booted * 1000).min(999)
}

#[cfg(target_os = "macos")]
pub(crate) fn starts_early_ms() -> u64 {
    0
}

#[cfg(target_os = "linux")]
fn reader() -> impl Fn(u32) -> Option<ProcessInfo> {
    let stat = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    let booted = booted(&stat);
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
        (i.pbi_status, i.pbi_ppid, i.pbi_pgid, name, Some(started), Some(i.e_tdev))
    });
    // Another account's process tells only this much.
    let (status, parent, group, name, started, terminal) = whole.or_else(|| {
        info::<libc::proc_bsdshortinfo>(pid, libc::PROC_PIDT_SHORTBSDINFO)
            .map(|i| (i.pbsi_status, i.pbsi_ppid, i.pbsi_pgid, text(&i.pbsi_comm), None, None))
    })?;
    (status != ZOMBIE).then_some(Known { stopped: status == STOPPED, parent, group, name, started, terminal })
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
