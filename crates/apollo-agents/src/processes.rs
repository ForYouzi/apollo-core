//! Which agent runs in a terminal, from core's list of its processes.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agent::{Agent, basename, lookup_name};
use crate::jobs::{ForegroundJob, ForegroundProcess, System, agent_in_job};

/// The process that is the agent. A later one can get the same number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owner {
    pub pid: u32,
    #[serde(default)]
    pub started_ms: u64,
    /// Its process group. Windows has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<u32>,
}

#[derive(Debug, Clone)]
struct Process {
    group: Option<u32>,
    started_ms: u64,
    in_front: bool,
    /// On Windows: it only started the one that is in front.
    starts: bool,
    /// On Windows: it is in front, and started nothing that is there.
    is_alone: bool,
    info: ForegroundProcess,
}

/// What `terminal.processes` answered.
#[derive(Debug, Clone, Default)]
pub struct Processes {
    list: Vec<Process>,
    /// Nothing is missing.
    complete: bool,
}

/// Where the agent of a terminal is now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sight {
    /// It has the terminal.
    InFront(Agent, Owner),
    /// It lives, but another program has the terminal, such as the shell after Ctrl+Z.
    Behind,
    /// It is part of what is in front, which doesn't look like an agent this time. Or what is in front
    /// only starts a program, which is not there yet. Write nothing then, and look again soon.
    Unclear,
    Gone,
}

/// Whether a program is a shell that a person types in.
pub fn is_shell(name: &str) -> bool {
    let name = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(name)
        .trim_start_matches('-')
        .trim_end_matches(".exe")
        .to_ascii_lowercase();
    matches!(
        name.as_str(),
        "sh" | "bash"
            | "dash"
            | "zsh"
            | "fish"
            | "ksh"
            | "mksh"
            | "csh"
            | "tcsh"
            | "elvish"
            | "xonsh"
            | "nu"
            | "pwsh"
            | "powershell"
            | "cmd"
    )
}

fn number(value: &Value) -> Option<u32> {
    value.as_u64()?.try_into().ok()
}

/// Whether this program can be there to start another one: a shell, or one that [`only_starts`].
fn starts_another(process: &ForegroundProcess) -> bool {
    let argv = process.argv.as_deref().unwrap_or_default();
    is_shell(argv.first().map_or(process.name.as_str(), String::as_str)) || only_starts(process)
}

/// Whether this program is there for nothing but to start another one, and ends with it: a shell with
/// a command, `env`, `npx`, or the helper with which core starts an agent again.
fn only_starts(process: &ForegroundProcess) -> bool {
    let Some((program, args)) = process.argv.as_deref().and_then(<[String]>::split_first) else {
        return false;
    };
    let words = args.iter().map(|arg| arg.trim_matches('"').to_lowercase());
    match lookup_name(basename(program)).as_str() {
        "apc" | "apollo-core" => args.first().is_some_and(|arg| arg == "__resume"),
        "env" => !args.is_empty(),
        "node" => match args.first().map(|script| lookup_name(basename(script))).as_deref() {
            Some("npx-cli") => true,
            Some("npm-cli") => args.get(1).is_some_and(|arg| matches!(arg.as_str(), "exec" | "x")),
            _ => false,
        },
        // `/k` keeps it, whatever stands behind.
        "cmd" => words.into_iter().find(|word| matches!(word.as_str(), "/c" | "/k")).is_some_and(|word| word == "/c"),
        "pwsh" | "powershell" => {
            let is = |word: &str, name: &str, least: usize| word.len() >= least && name.starts_with(word);
            for word in words {
                if is(&word, "-noexit", 4) {
                    return false;
                }
                if is(&word, "-command", 2) || is(&word, "-file", 2) || is(&word, "-encodedcommand", 2) || word == "-ec"
                {
                    return true;
                }
            }
            false
        }
        _ if is_shell(program) => words
            .into_iter()
            .take_while(|word| word.starts_with('-'))
            .any(|word| !word.starts_with("--") && word.ends_with('c')),
        _ => false,
    }
}

/// Windows has no process groups: core lists one program in front, which can be the one that started
/// the agent, such as `cmd` with npm's `claude.cmd`. Then what it started is in front too.
fn go_past_starters(list: &mut [Process], answer: &Value) {
    let Some(mut at) = list.iter().position(|process| process.in_front && process.group.is_none()) else {
        return;
    };
    let parent = |pid: u32| {
        let mut all = answer["processes"].as_array().into_iter().flatten();
        all.find(|process| number(&process["pid"]) == Some(pid)).and_then(|process| number(&process["parent"]))
    };
    // Windows starts these for programs. Nobody uses them.
    let is_console = |name: &str| matches!(lookup_name(basename(name)).as_str(), "conhost" | "openconsole");
    // Core's helper, `env`, and `npx`, which starts another shell, each with the shell of a `.cmd`.
    for _ in 0..8 {
        if !starts_another(&list[at].info) {
            return;
        }
        let pid = list[at].info.pid;
        let mut children = (0..list.len()).filter(|child| {
            let info = &list[*child].info;
            *child != at && parent(info.pid) == Some(pid) && !is_console(&info.name)
        });
        let (first, second) = (children.next(), children.next());
        drop(children);
        let (Some(child), None) = (first, second) else {
            list[at].is_alone = first.is_none();
            return;
        };
        if list[child].in_front {
            return;
        }
        (list[at].starts, list[child].in_front) = (true, true);
        at = child;
    }
}

impl Processes {
    pub fn read(answer: &Value) -> Self {
        let text = |value: &Value| value.as_str().map(str::to_owned);
        let mut list: Vec<Process> = answer["processes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|process| {
                let argv: Option<Vec<String>> = serde_json::from_value(process["argv"].clone()).ok().flatten();
                Some(Process {
                    group: number(&process["group"]),
                    started_ms: process["started_ms"].as_u64().unwrap_or(0),
                    in_front: process["foreground"] == true,
                    starts: false,
                    is_alone: false,
                    info: ForegroundProcess {
                        pid: number(&process["pid"])?,
                        name: text(&process["name"]).unwrap_or_default(),
                        argv0: text(&process["argv0"]),
                        cmdline: text(&process["command_line"]).or_else(|| argv.as_ref().map(|argv| argv.join(" "))),
                        argv,
                    },
                })
            })
            .collect();
        go_past_starters(&mut list, answer);
        Self { list, complete: answer["complete"] == true }
    }

    /// What has the terminal: a whole process group or, on Windows, one program.
    fn job(&self) -> Option<ForegroundJob> {
        let processes: Vec<_> = self.list.iter().filter(|process| process.in_front).collect();
        let first = processes.iter().find(|process| !process.starts)?;
        Some(ForegroundJob {
            process_group_id: first.group.unwrap_or(first.info.pid),
            processes: processes.iter().map(|process| process.info.clone()).collect(),
        })
    }

    fn agent_in_front(&self, system: &dyn System) -> Option<(Agent, Owner)> {
        let (agent, pid) = agent_in_job(&self.job()?, system)?;
        let process = self.list.iter().find(|process| process.info.pid == pid)?;
        Some((agent, Owner { pid, started_ms: process.started_ms, group: process.group }))
    }

    /// Whether a process of the terminal has this number.
    pub fn lives(&self, pid: u32) -> bool {
        self.list.iter().any(|process| process.info.pid == pid)
    }

    /// What is in front only starts a program, and that is not there. Then its command line can name an
    /// agent, but it isn't the agent.
    fn starter_alone(&self) -> Option<&Process> {
        self.list.iter().find(|process| process.is_alone && only_starts(&process.info))
    }

    fn alive(&self, owner: &Owner) -> Option<&Process> {
        self.list.iter().find(|process| process.info.pid == owner.pid && process.started_ms == owner.started_ms)
    }

    /// Looks for the agent that is known to run here, or for a new one.
    pub fn look_for(&self, known: Option<(Agent, Owner)>, system: &dyn System) -> Sight {
        let starter = self.starter_alone();
        let seen = self.agent_in_front(system).filter(|_| starter.is_none());
        let Some((agent, owner)) = known else {
            if starter.is_some() {
                return Sight::Unclear;
            }
            return seen.map_or(Sight::Gone, |(agent, owner)| Sight::InFront(agent, owner));
        };
        let old = self.alive(&owner);
        if let Some((new, process)) = seen {
            // A launcher and its child are the same agent. The first one that was seen counts
            // while it lives.
            let same = new == agent && old.is_some_and(|old| old.in_front && !old.starts);
            return Sight::InFront(new, if same { owner } else { process });
        }
        match old {
            Some(old) if old.in_front => Sight::Unclear,
            Some(_) => Sight::Behind,
            None if !self.complete => Sight::Unclear,
            // One from before this start is no news. One that came after it has ended.
            None if starter.is_some_and(|starter| starter.started_ms > owner.started_ms) => Sight::Unclear,
            None => Sight::Gone,
        }
    }

    /// Whether an agent runs anywhere in the terminal, in front or behind. None when the list is
    /// not whole and shows none.
    pub fn has_agent(&self, system: &dyn System) -> Option<bool> {
        let group = |process: &Process| process.group.unwrap_or(process.info.pid);
        let mut jobs: BTreeMap<u32, Vec<ForegroundProcess>> = BTreeMap::new();
        for process in &self.list {
            jobs.entry(group(process)).or_default().push(process.info.clone());
        }
        let found = jobs.into_iter().any(|(process_group_id, processes)| {
            let job = ForegroundJob { process_group_id, processes };
            agent_in_job(&job, system).is_some()
        });
        (found || self.complete).then_some(found)
    }

    /// The name of the terminal's shell, when it waits for a command and nothing else runs in
    /// front.
    pub fn idle_shell(&self, shell: u32) -> Option<String> {
        let job = self.job()?;
        let [process] = job.processes.as_slice() else {
            return None;
        };
        (process.pid == shell && is_shell(&process.name)).then(|| process.name.clone())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::jobs::Elsewhere;

    const SHELL: u32 = 10;

    fn process(pid: u32, group: u32, in_front: bool, argv: &[&str]) -> Value {
        json!({"pid": pid, "parent": 1, "group": group, "foreground": in_front,
               "name": argv[0].rsplit('/').next(), "argv": argv, "started_ms": u64::from(pid) * 10})
    }

    fn processes(list: &[Value]) -> Processes {
        Processes::read(&json!({"processes": list, "complete": true}))
    }

    fn owner(pid: u32, group: u32) -> Owner {
        Owner { pid, started_ms: u64::from(pid) * 10, group: Some(group) }
    }

    #[test]
    fn an_agent_is_found_behind_its_launcher() {
        let seen = processes(&[
            process(SHELL, 10, false, &["zsh"]),
            process(20, 20, true, &["npm", "exec", "@anthropic-ai/claude-code"]),
            process(21, 20, true, &["node", "/usr/local/bin/claude"]),
        ]);
        assert_eq!(seen.look_for(None, &Elsewhere), Sight::InFront(Agent::Claude, owner(21, 20)));
        assert_eq!(seen.idle_shell(SHELL), None);
    }

    /// Windows has no groups: core lists one program in front, which can have started the agent.
    fn on_windows(list: &[(u32, u32, &[&str])], in_front: u32) -> Processes {
        let list: Vec<Value> = list
            .iter()
            .map(|(pid, parent, argv)| {
                json!({"pid": pid, "parent": parent, "foreground": *pid == in_front, "argv": argv,
                       "name": argv[0].rsplit('\\').next(), "started_ms": u64::from(*pid) * 10})
            })
            .collect();
        processes(&list)
    }

    #[test]
    fn an_agent_is_found_behind_what_started_it_on_windows() {
        let own = |pid| Owner { pid, started_ms: u64::from(pid) * 10, group: None };
        let claude = |pid| Sight::InFront(Agent::Claude, own(pid));
        let shell: (u32, u32, &[&str]) = (SHELL, 1, &["pwsh.exe"]);
        let helper: (u32, u32, &[&str]) = (40, 10, &[r"C:\core\apollo-core.exe", "__resume", "x.json"]);
        let cmd: (u32, u32, &[&str]) = (41, 40, &["cmd.exe", "/c", "claude.cmd"]);
        for (list, in_front, expected) in [
            (vec![shell, helper, (42, 40, &["claude.exe"])], 40, claude(42)),
            (vec![shell, helper, cmd, (42, 41, &["claude.exe"])], 40, claude(42)),
            (vec![shell, helper, cmd, (42, 41, &["claude.exe"]), (43, 41, &["conhost.exe"])], 40, claude(42)),
            // Nobody can tell which of two it is, or what another program started.
            (vec![shell, helper, (42, 40, &["claude.exe"]), (43, 40, &["claude.exe"])], 40, Sight::Gone),
            // The one that runs beside it is not what it starts.
            (vec![shell, helper, (42, 10, &["claude.exe"])], 40, Sight::Unclear),
            (vec![shell, (20, 10, &["vim.exe"]), (21, 20, &["claude.exe"])], 20, Sight::Gone),
            // Another core command is what the person looks at.
            (vec![shell, (40, 10, &["apc.exe", "attach"]), (42, 40, &["claude.exe"])], 40, Sight::Gone),
            // A shell inside of the shell, and the one that stays when its agent has ended.
            (
                vec![shell, (20, 10, &["pwsh", "-NoExit", "-Command", "& 'claude'"]), (21, 20, &["claude.exe"])],
                20,
                claude(21),
            ),
            (vec![shell, (20, 10, &["pwsh", "-NoExit", "-Command", "& 'claude'"])], 20, Sight::Gone),
            // `npx` starts it through one more shell.
            (
                vec![
                    shell,
                    (40, 10, &["cmd.exe", "/c", "npx.cmd claude"]),
                    (41, 40, &["node.exe", r"C:\node/node_modules/npm/bin/npx-cli.js", "claude"]),
                    (42, 41, &["cmd.exe", "/d", "/s", "/c", "claude"]),
                    (43, 42, &["node.exe", r"C:\x/node_modules/@anthropic-ai/claude-code/cli.js"]),
                ],
                40,
                claude(43),
            ),
            (vec![(SHELL, 1, &["pwsh", "-NoExit", "-Command", "& 'claude'"])], SHELL, Sight::Gone),
            // The program itself has no name that is known, but the one before it goes when it ends.
            (vec![shell, (41, 10, &["cmd.exe", "/c", "claude.cmd"]), (42, 41, &["other.exe"])], 41, claude(41)),
        ] {
            let seen = on_windows(&list, in_front);
            assert_eq!(seen.look_for(None, &Elsewhere), expected, "{list:?}");
        }
        // Seen while only the launcher was there: from then on it is the program that counts.
        let both = on_windows(&[shell, (41, 10, &["cmd.exe", "/c", "claude.cmd"]), (42, 41, &["claude.exe"])], 41);
        assert_eq!(both.look_for(Some((Agent::Claude, own(41))), &Elsewhere), claude(42));
        assert_eq!(both.look_for(Some((Agent::Claude, own(42))), &Elsewhere), claude(42));
        let ended = on_windows(&[(SHELL, 1, &["pwsh", "-NoExit", "-Command", "& 'claude'"])], SHELL);
        assert_eq!(ended.has_agent(&Elsewhere), Some(false));
        assert_eq!(ended.idle_shell(SHELL).as_deref(), Some("pwsh"));
    }

    /// Core starts an agent again with its helper and `cmd /c`, and the agent itself comes some
    /// milliseconds later.
    #[test]
    fn what_only_starts_an_agent_is_not_the_agent() {
        let own = |pid| Owner { pid, started_ms: u64::from(pid) * 10, group: None };
        let shell: (u32, u32, &[&str]) = (SHELL, 1, &["pwsh.exe"]);
        let helper: (u32, u32, &[&str]) = (40, 10, &[r"C:\core\apollo-core.exe", "__resume", "x.json"]);
        let cmd: (u32, u32, &[&str]) = (41, 40, &["cmd", "/d", "/c", "claude.CMD", "--resume", "x"]);
        let node: (u32, u32, &[&str]) = (42, 41, &["node.exe", r"C:\x/node_modules/@anthropic-ai/claude-code/cli.js"]);
        let before = Some((Agent::Claude, own(30)));
        let itself = Some((Agent::Claude, own(42)));
        // The helper alone, then `cmd`, then the agent.
        for list in
            [vec![shell, helper], vec![shell, helper, cmd], vec![shell, helper, cmd, (43, 41, &["conhost.exe"])]]
        {
            let seen = on_windows(&list, 40);
            assert_eq!(seen.look_for(None, &Elsewhere), Sight::Unclear, "{list:?}");
            assert_eq!(seen.look_for(before, &Elsewhere), Sight::Unclear, "one from before the computer went down");
        }
        let seen = on_windows(&[shell, helper, cmd, node], 40);
        for known in [None, before, itself, Some((Agent::Claude, own(41)))] {
            assert_eq!(seen.look_for(known, &Elsewhere), Sight::InFront(Agent::Claude, own(42)), "{known:?}");
        }
        // It has ended, and what started it goes too.
        for list in [vec![shell, helper, cmd], vec![shell, helper]] {
            assert_eq!(on_windows(&list, 40).look_for(itself, &Elsewhere), Sight::Gone, "{list:?}");
        }
        assert_eq!(on_windows(&[shell], SHELL).look_for(itself, &Elsewhere), Sight::Gone);

        for (argv, waits) in [
            (&["cmd.exe", "/c", "claude.cmd"][..], true),
            (&["powershell.exe", "-NoProfile", "-Command", "& 'claude'"], true),
            (&["pwsh.exe", "-nop", "-File", r"C:\npm\claude.ps1"], true),
            (&["bash.exe", "-lc", "claude"], true),
            (&["env.exe", "A=b", "claude"], true),
            (&["node.exe", r"C:\node/node_modules/npm/bin/npm-cli.js", "exec", "claude"], true),
            // These wait for a person, or stay with what they do.
            (&["cmd.exe"], false),
            (&["cmd.exe", "/d", "/k", "claude /c"], false),
            (&["pwsh.exe", "-NoLogo"], false),
            (&["pwsh.exe", "-NoExit", "-Command", "& 'claude'"], false),
            (&["bash.exe", "--login", "-i"], false),
            (&["node.exe", r"C:\node/node_modules/npm/bin/npm-cli.js", "install"], false),
            (&["vim.exe"], false),
        ] {
            let seen = on_windows(&[shell, (20, 10, argv)], 20).look_for(None, &Elsewhere);
            assert_eq!(seen, if waits { Sight::Unclear } else { Sight::Gone }, "{argv:?}");
        }
    }

    #[test]
    fn a_suspended_agent_is_behind_and_an_ended_one_gone() {
        let known = Some((Agent::Claude, owner(20, 20)));
        let shell = process(SHELL, 10, true, &["zsh"]);
        let suspended = processes(&[shell.clone(), process(20, 20, false, &["claude"])]);
        assert_eq!(suspended.look_for(known, &Elsewhere), Sight::Behind);
        let ended = processes(std::slice::from_ref(&shell));
        assert_eq!(ended.look_for(known, &Elsewhere), Sight::Gone);
        assert_eq!(ended.idle_shell(SHELL), Some("zsh".into()));
        // Nothing can be said when a part of the list is missing.
        let partly = Processes::read(&json!({"processes": [shell], "complete": false}));
        assert_eq!(partly.look_for(known, &Elsewhere), Sight::Unclear);
    }

    #[test]
    fn an_agent_behind_the_shell_is_there_and_a_part_of_a_list_says_nothing() {
        let shell = process(SHELL, 10, true, &["zsh"]);
        let behind = processes(&[shell.clone(), process(20, 20, false, &["claude"])]);
        assert_eq!(behind.has_agent(&Elsewhere), Some(true));
        assert_eq!(processes(std::slice::from_ref(&shell)).has_agent(&Elsewhere), Some(false));
        let partly = Processes::read(&json!({"processes": [shell], "complete": false}));
        assert_eq!(partly.has_agent(&Elsewhere), None);
        assert_eq!(Processes::read(&json!({})).has_agent(&Elsewhere), None);
    }

    #[test]
    fn a_later_process_with_the_same_number_is_another_agent() {
        let mut list = [process(20, 20, true, &["claude"])];
        let known = Some((Agent::Claude, owner(20, 20)));
        assert_eq!(processes(&list).look_for(known, &Elsewhere), Sight::InFront(Agent::Claude, owner(20, 20)));
        list[0]["started_ms"] = json!(9_000);
        let later = Owner { started_ms: 9_000, ..owner(20, 20) };
        assert_eq!(processes(&list).look_for(known, &Elsewhere), Sight::InFront(Agent::Claude, later));
    }

    #[test]
    fn the_child_of_a_launcher_is_no_second_agent() {
        let known = Some((Agent::Claude, owner(20, 20)));
        let seen = processes(&[process(20, 20, true, &["sh", "/usr/bin/claude"]), process(21, 20, true, &["claude"])]);
        assert_eq!(seen.look_for(known, &Elsewhere), Sight::InFront(Agent::Claude, owner(20, 20)));
    }
}
