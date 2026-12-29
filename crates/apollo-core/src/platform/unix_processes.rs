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

#[cfg(target_os = "linux")]
fn reader() -> impl Fn(u32) -> Option<ProcessInfo> {
    let stat = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    let booted: Option<u64> = stat.lines().find_map(|l| l.strip_prefix("btime ")?.trim().parse().ok());
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64;
    move |pid| {
        let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
        // `pid (name) state parent group session ...`: the name may hold anything.
        let (open, close) = (stat.iter().position(|b| *b == b'(')?, stat.iter().rposition(|b| *b == b')')?);
        let fields: Vec<&str> = std::str::from_utf8(&stat[close + 1..]).ok()?.split_ascii_whitespace().collect();
        if matches!(*fields.first()?, "Z" | "X") {
            return None;
        }
        let started: Option<u64> = fields.get(19).and_then(|t| t.parse().ok());
        Some(ProcessInfo {
            pid,
            parent: fields.get(1)?.parse().ok()?,
            group: Some(fields.get(2)?.parse().ok()?),
            name: String::from_utf8_lossy(&stat[open + 1..close]).into_owned(),
            argv: crate::foreground::arguments(pid as i32).filter(|argv| !argv.is_empty()),
            cwd: crate::foreground::process_cwd(pid as i32),
            started_ms: booted.zip(started).map(|(booted, t)| booted * 1000 + t * 1000 / ticks),
            ..Default::default()
        })
    }
}

#[cfg(target_os = "macos")]
fn reader() -> impl Fn(u32) -> Option<ProcessInfo> {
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
    move |pid| {
        let known = info::<libc::proc_bsdinfo>(pid, libc::PROC_PIDTBSDINFO).map(|i| {
            let name = if i.pbi_name[0] == 0 { text(&i.pbi_comm) } else { text(&i.pbi_name) };
            let started = i.pbi_start_tvsec * 1000 + i.pbi_start_tvusec / 1000;
            (i.pbi_status, i.pbi_ppid, i.pbi_pgid, name, Some(started))
        });
        // Another account's process tells only this much.
        let (status, parent, group, name, started_ms) = known.or_else(|| {
            info::<libc::proc_bsdshortinfo>(pid, libc::PROC_PIDT_SHORTBSDINFO)
                .map(|i| (i.pbsi_status, i.pbsi_ppid, i.pbsi_pgid, text(&i.pbsi_comm), None))
        })?;
        (status != ZOMBIE).then(|| ProcessInfo {
            pid,
            parent,
            group: Some(group),
            name,
            argv: crate::foreground::procargs(pid as i32).map(|(argv, _)| argv),
            cwd: crate::foreground::process_cwd(pid as i32),
            started_ms,
            ..Default::default()
        })
    }
}
