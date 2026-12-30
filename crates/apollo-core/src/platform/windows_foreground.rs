//! A pseudo console has no foreground process group. What stands in for one:
//! the newest live program a known shell root started itself, past the shells and
//! the helper of core that are only there to start it. Any other program
//! keeps its place when it starts tools or helper processes.

use std::mem::{size_of, zeroed};
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::ptr::null_mut;
use windows_sys::Wdk::System::Threading::{NtQueryInformationProcess, ProcessBasicInformation};
use windows_sys::Win32::Foundation::{FILETIME, HANDLE};
use windows_sys::Win32::System::JobObjects::{JobObjectBasicProcessIdList, QueryInformationJobObject};
use windows_sys::Win32::System::Threading::*;

/// A process in the terminal's job.
struct Proc {
    pid: u32,
    parent: u32,
    started: u64,
    name: String,
}

/// The pid in front of terminal `root`, whose job holds everything it started.
pub(super) fn in_front(job: HANDLE, root: u32) -> u32 {
    let argv = |pid| super::windows_processes::startup(pid).and_then(|s| s.argv()).unwrap_or_default();
    past_starters(root, &job_processes(job), argv, |shell| {
        let outside = outside(shell);
        (outside.len() > 1).then(|| past_starters(shell, &outside, argv, |_| None))
    })
}

/// From `root` down to the first program that is not only there to start the next one.
fn past_starters(
    root: u32,
    procs: &[Proc],
    argv: impl Fn(u32) -> Vec<String>,
    orphan: impl Fn(u32) -> Option<u32>,
) -> u32 {
    let mut at = root;
    // Shells in shells: more than a few are none that a person started.
    for _ in 0..8 {
        let Some(name) = procs.iter().find(|p| p.pid == at).map(|p| stem(&p.name)) else { return at };
        let starts = match name.as_str() {
            "apollo-core" | "apc" => argv(at).get(1).is_some_and(|arg| arg == "__resume"),
            shell if !is_shell(shell) => false,
            shell => at == root || !runs_a_file(shell, &argv(at)),
        };
        let next = newest_child(at, procs).or_else(|| runs_a_line(&name, &argv(at)).then(|| orphan(at)).flatten());
        match next.filter(|_| starts) {
            Some(next) => at = next,
            None => return at,
        }
    }
    at
}

fn stem(name: &str) -> String {
    let name = name.to_ascii_lowercase();
    name.strip_suffix(".exe").unwrap_or(&name).to_string()
}

/// A shell that works through a script is what a person started, and each program in it is not.
fn runs_a_file(shell: &str, argv: &[String]) -> bool {
    let args = argv.get(1..).unwrap_or_default();
    match shell {
        "cmd" => false, // it takes a `.cmd` only behind `/c`, as npm's programs have one
        "pwsh" | "powershell" => {
            args.iter().any(|arg| arg.len() > 1 && "-file".starts_with(&arg.to_ascii_lowercase()))
                || args.first().is_some_and(|arg| !arg.starts_with('-'))
        }
        _ => {
            args.iter().find(|arg| !arg.starts_with('-') || arg.ends_with('c')).is_some_and(|arg| !arg.starts_with('-'))
        }
    }
}

/// Git's sh starts a program that is none of its own from a fork, both outside the job. A shell that
/// has a line waits for that program.
fn runs_a_line(shell: &str, argv: &[String]) -> bool {
    matches!(shell, "sh" | "bash" | "dash" | "zsh" | "ksh")
        && argv.get(1..).unwrap_or_default().iter().take_while(|arg| arg.starts_with('-')).any(|arg| arg.ends_with('c'))
}

fn is_shell(name: &str) -> bool {
    matches!(
        name,
        "zsh"
            | "bash"
            | "fish"
            | "sh"
            | "dash"
            | "nu"
            | "pwsh"
            | "powershell"
            | "cmd"
            | "elvish"
            | "xonsh"
            | "tcsh"
            | "csh"
            | "ksh"
            | "ion"
    )
}

/// What `parent` started last.
fn newest_child(parent: u32, procs: &[Proc]) -> Option<u32> {
    newest(procs, |p| p.parent == parent && p.pid != parent)
}

/// `shell` and what it started, wherever that is. When a fork is gone, what it left counts as started by
/// the shell: it has the mark of the same terminal.
fn outside(shell: u32) -> Vec<Proc> {
    let scope = |pid| {
        let env = super::windows_processes::environ(pid as i32)?;
        let value =
            |entry: &[u8]| entry.strip_prefix(crate::sweep::VAR.as_bytes())?.strip_prefix(b"=").map(<[u8]>::to_vec);
        env.split(|byte| *byte == 0).find_map(value)
    };
    let mut found: Vec<Proc> = unsafe { about(shell) }.into_iter().collect();
    let (Some(since), Some(its)) = (found.first().map(|p| p.started), scope(shell)) else { return found };
    let all = super::windows_processes::snapshot();
    let live: std::collections::HashSet<u32> = all.iter().map(|p| p.th32ProcessID).collect();
    let mut at = 0;
    while at < found.len() && found.len() < 64 {
        let parent = found[at].pid;
        let children = all.iter().filter(|p| p.th32ParentProcessID == parent && p.th32ProcessID != parent);
        found.extend(children.filter_map(|p| unsafe { about(p.th32ProcessID) }).filter(|p| p.started >= since));
        at += 1;
    }
    // Only few of a whole system have lost their parent.
    let orphans = all.iter().filter(|p| !live.contains(&p.th32ParentProcessID));
    let orphans = orphans.filter_map(|p| unsafe { about(p.th32ProcessID) });
    let ours = orphans.filter(|p| p.started > since && scope(p.pid).as_ref() == Some(&its));
    found.extend(ours.map(|p| Proc { parent: shell, ..p }));
    found
}

/// Console hosts aside: Windows starts them for console programs, and they are never what a person is using.
fn newest(procs: &[Proc], which: impl Fn(&Proc) -> bool) -> Option<u32> {
    let host = |name: &str| ["conhost.exe", "OpenConsole.exe"].iter().any(|h| name.eq_ignore_ascii_case(h));
    procs.iter().filter(|p| which(p) && !host(&p.name)).max_by_key(|p| p.started).map(|p| p.pid)
}

/// The job's first live processes: a few per terminal, so read one by one (a
/// whole-system snapshot would cost more, twice a second per terminal).
fn job_processes(job: HANDLE) -> Vec<Proc> {
    job_pids(job).into_iter().take(64).filter_map(|pid| unsafe { about(pid) }).collect()
}

/// The job's live processes, at most 513: enough to tell that 512 are not all.
pub(super) fn job_pids(job: HANDLE) -> Vec<u32> {
    #[repr(C)]
    struct Ids {
        assigned: u32,
        listed: u32,
        ids: [usize; 513],
    }
    unsafe {
        let mut list: Ids = zeroed();
        // More than fit fails with the list filled as far as it goes: enough.
        QueryInformationJobObject(
            job,
            JobObjectBasicProcessIdList,
            (&raw mut list).cast(),
            size_of::<Ids>() as u32,
            null_mut(),
        );
        let n = (list.listed as usize).min(list.ids.len());
        list.ids[..n].iter().map(|&pid| pid as u32).collect()
    }
}

unsafe fn about(pid: u32) -> Option<Proc> {
    unsafe {
        let raw = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if raw.is_null() {
            return None;
        }
        let _process = OwnedHandle::from_raw_handle(raw);
        let h = raw as HANDLE;
        let mut basic: PROCESS_BASIC_INFORMATION = zeroed();
        let size = size_of::<PROCESS_BASIC_INFORMATION>() as u32;
        if NtQueryInformationProcess(h, ProcessBasicInformation, (&raw mut basic).cast(), size, null_mut()) != 0 {
            return None;
        }
        let [mut started, mut exited, mut kernel, mut user]: [FILETIME; 4] = zeroed();
        if GetProcessTimes(h, &mut started, &mut exited, &mut kernel, &mut user) == 0 {
            return None;
        }
        let mut path = [0u16; 1024];
        let mut len = path.len() as u32;
        if QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, path.as_mut_ptr(), &mut len) == 0 {
            return None;
        }
        let path = String::from_utf16_lossy(&path[..len as usize]);
        Some(Proc {
            pid,
            parent: basic.InheritedFromUniqueProcessId as u32,
            started: (started.dwHighDateTime as u64) << 32 | started.dwLowDateTime as u64,
            name: path.rsplit('\\').next().unwrap_or_default().to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The one in front of a shell with the pid 10, of `(pid, parent, name, arguments)`. A later pid is newer.
    fn front(procs: &[(u32, u32, &str, &str)]) -> u32 {
        let list: Vec<Proc> = procs
            .iter()
            .map(|&(pid, parent, name, _)| Proc { pid, parent, started: pid as u64, name: name.into() })
            .collect();
        let argv = |pid| {
            let of = procs.iter().find(|p| p.0 == pid).unwrap();
            [of.2].into_iter().chain(of.3.split_whitespace()).map(String::from).collect()
        };
        // Those outside the job, which the shell with the pid 12 started.
        past_starters(10, &list, argv, |shell| (shell == 12).then_some(20))
    }

    #[test]
    fn the_newest_program_the_shell_started_is_in_front() {
        let shell = (10, 1, "powershell.exe", "-NoLogo");
        assert_eq!(front(&[shell]), 10, "only the shell: it is in front");
        let helper = (14, 12, "node.exe", "");
        let agent = [shell, (11, 10, "node.exe", ""), (12, 10, "claude.exe", ""), (13, 10, "conhost.exe", ""), helper];
        assert_eq!(front(&agent), 12, "and not what it started itself");
        assert_eq!(front(&[]), 10);
    }

    #[test]
    fn a_direct_program_keeps_its_place_when_it_starts_a_helper() {
        assert_eq!(front(&[(10, 1, "node.exe", ""), (11, 10, "ping.exe", "")]), 10);
        for shell in ["cmd.exe", "PwSh.EXE", "powershell.exe", "nu.exe", "bash", "sh.exe"] {
            assert_eq!(front(&[(10, 1, shell, ""), (11, 10, "node.exe", "")]), 11, "{shell}");
        }
    }

    #[test]
    fn what_only_starts_a_program_is_not_in_front_of_it() {
        let node = |parent| (20, parent, "node.exe", "cli.js");
        for (name, args) in [
            ("cmd.exe", "/c claude.cmd"),
            ("cmd.exe", ""),
            ("bash.exe", ""),
            ("bash.exe", "--login -i"),
            ("sh.exe", "-lic codex"),
            ("pwsh.exe", "-NoLogo"),
            ("powershell.exe", "-NoProfile -Command claude"),
            ("apollo-core.exe", "__resume resume-1.json"),
            ("apc.exe", "__resume resume-1.json"),
        ] {
            assert_eq!(front(&[(10, 1, "pwsh.exe", ""), (11, 10, name, args), node(11)]), 20, "{name} {args}");
        }
        for (name, args) in [
            ("bash.exe", "build.sh -c"),
            ("sh.exe", "-e build.sh"),
            ("powershell.exe", "-NoProfile -File build.ps1"),
            ("pwsh.exe", "build.ps1"),
            ("apollo-core.exe", "attach t1"),
        ] {
            assert_eq!(front(&[(10, 1, "pwsh.exe", ""), (11, 10, name, args), node(11)]), 11, "{name} {args}");
        }
        let resumed =
            [(10, 1, "pwsh.exe", ""), (11, 10, "apollo-core.exe", "__resume x"), (12, 11, "cmd.exe", "/c x"), node(12)];
        assert_eq!(front(&resumed), 20);
    }

    #[test]
    fn what_gits_sh_runs_has_lost_its_parent() {
        let shells = |line| [(10, 1, "sh.exe", "-c x"), (11, 10, "bash.exe", "-c x"), (12, 11, "bash.exe", line)];
        assert_eq!(front(&shells("-lic x")), 20);
        // One at its prompt waits for nobody: what lost its parent there runs in the background.
        assert_eq!(front(&shells("-li")), 12);
        let child = (13, 12, "ping.exe", "");
        assert_eq!(front(&[&shells("-lic x")[..], &[child]].concat()), 13);
    }
}
