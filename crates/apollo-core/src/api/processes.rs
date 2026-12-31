use super::*;

/// The most processes one answer lists.
const MOST: usize = 512;

pub(super) async fn terminal_processes(core: Ctx<'_>, p: TerminalParams) -> Result<ProcessesResult, RpcError> {
    processes_of(core, resolve(core, &p.terminal)?).await
}

/// The processes of terminal `id`.
pub(crate) async fn processes_of(core: &Core, id: u32) -> Result<ProcessesResult, RpcError> {
    let (root, scope) =
        {
            let st = core.lock();
            let t =
                st.reg.terminals.get(&id).filter(|t| t.is_live()).ok_or_else(|| {
                    RpcError::new("finished", format!("{} has finished", st.called(id)), "see `apc ls`")
                })?;
            t.check_program()?;
            let root = t.pid.ok_or_else(|| {
                RpcError::new("unavailable", format!("{} is still starting", t.called()), "try again in a moment")
            })?;
            (root, t.scope.clone())
        };
    let front = core.in_front(id).await;
    blocking(move || {
        let (pids, read) = crate::platform::terminal_processes(root, front.members, scope);
        Ok(listing(pids, front.pgid, read))
    })
    .await
}

/// What `read` says about `pids`, by pid. `front` is the group in the
/// foreground, or the process where there are no groups; -1 when unknown.
fn listing(mut pids: Vec<u32>, front: i32, read: impl Fn(u32) -> Option<ProcessInfo>) -> ProcessesResult {
    let whole = |p: &ProcessInfo| p.argv.is_some() && p.cwd.is_some() && p.started_ms.is_some();
    pids.sort_unstable();
    pids.dedup();
    let mut complete = front > 0 && pids.len() <= MOST;
    pids.truncate(MOST);
    let mut processes = Vec::with_capacity(pids.len());
    for pid in pids {
        let Some(mut p) = read(pid) else { continue }; // it ended meanwhile
        if !whole(&p) {
            // Refused, or caught as it started a program or ended: look again.
            let Some(again) = read(pid) else { continue };
            p = again;
        }
        complete &= whole(&p);
        p.foreground = i64::from(p.group.unwrap_or(p.pid)) == i64::from(front);
        p.argv0 = p.argv.as_ref().and_then(|argv| argv.first()).filter(|arg| !names(arg, &p.name)).cloned();
        processes.push(p);
    }
    ProcessesResult { processes, complete }
}

/// Whether a first argument only repeats the executable's name, maybe with
/// its folder or, on Windows, without `.exe`.
fn names(argv0: &str, name: &str) -> bool {
    let base = argv0.rsplit(['/', '\\']).next().unwrap_or(argv0);
    let windows = name.to_ascii_lowercase();
    base == name
        || windows.strip_suffix(".exe").is_some_and(|stem| {
            let base = base.to_ascii_lowercase();
            base.strip_suffix(".exe").unwrap_or(&base) == stem
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(pid: u32) -> ProcessInfo {
        ProcessInfo {
            pid,
            parent: 1,
            group: Some(7),
            name: "sh".into(),
            argv: Some(vec!["sh".into()]),
            cwd: Some("/".into()),
            started_ms: Some(1),
            ..Default::default()
        }
    }

    #[test]
    fn a_list_that_misses_something_says_so() {
        let all = listing(vec![9, 7, 9], 7, |pid| Some(process(pid)));
        assert_eq!(all.processes.iter().map(|p| p.pid).collect::<Vec<_>>(), [7, 9]);
        assert!(all.complete && all.processes.iter().all(|p| p.foreground));

        let cut = listing((1..=MOST as u32 + 1).rev().collect(), 7, |pid| Some(process(pid)));
        assert_eq!((cut.processes.len(), cut.processes[MOST - 1].pid, cut.complete), (MOST, MOST as u32, false));

        let refused = listing(vec![7], 7, |pid| Some(ProcessInfo { cwd: None, ..process(pid) }));
        assert_eq!((refused.processes.len(), refused.complete), (1, false));
        assert!(!listing(vec![7], -1, |pid| Some(process(pid))).complete, "who is in front is unknown");
        let ended = listing(vec![7, 8], 7, |pid| (pid == 7).then(|| process(pid)));
        assert_eq!((ended.processes.len(), ended.complete), (1, true), "one that ended is not missing");
    }

    #[test]
    fn without_groups_only_the_program_in_front_is_in_the_foreground() {
        let all = listing(vec![7, 8], 8, |pid| Some(ProcessInfo { group: None, ..process(pid) }));
        assert_eq!(all.processes.iter().map(|p| p.foreground).collect::<Vec<_>>(), [false, true]);
    }

    #[test]
    fn a_first_argument_that_repeats_the_name_is_not_told_twice() {
        for (argv0, name) in [("sh", "sh"), ("/bin/sh", "sh"), ("cmd", "cmd.exe"), (r"C:\Windows\CMD.EXE", "cmd.exe")] {
            assert!(names(argv0, name), "{argv0} {name}");
        }
        for (argv0, name) in [("-zsh", "zsh"), ("sh", "bash"), ("claude", "node"), ("SH", "sh")] {
            assert!(!names(argv0, name), "{argv0} {name}");
        }
    }
}
