# apollo-core

`apollo-core` is a terminal runtime for coding agents: it runs programs in terminals, keeps them alive, relays raw bytes to any viewer, keeps the status programs report, and lets agents start, talk to, read, wait on and get notified by other agents. It draws nothing. It is the server for the Apollo app and Apollo TUI.

`apollo-dev-tools/apollo-core`, a fork of [herdr-core](https://github.com/herdrdev/herdr-core): README.md thanks it, NOTICE and LICENSE stay. This file holds the rules and the traps; the code is authoritative. [CLAUDE.md](CLAUDE.md) imports it. If AGENTS.local.md exists, read it too.

## Who decides

Claude maintains this project for its owner and makes routine decisions: issues, design, merges on green checks, releases, cleanup, and this file. Report the calls made. Ask first about:

- replacing or restarting the owner's running core or app, and their dotfiles;
- secrets, spending money, and repository visibility or ownership;
- anything that can't be undone.

Change only this project. Work for the Apollo app or Apollo TUI is an issue here with a plan.

## What must stay true

- **The Apollo app and Apollo TUI can do everything they do today on core.** When one of them needs something every client would need, core gets it; what is about layout, looks or one agent stays in the client.
- **One name, and one short for it.** The project, the program and its process are `apollo-core`. `apc` is a link to it, does the same, and is what examples use. Variables are `APC_*`, labels `apollo.*`. What finds the program looks for `apollo-core`, then `apc`. Another program called `apc` is never replaced. No third name; no `herdr`, no `hc`, no alias, no fallback for either. The exceptions are thanks, the license, and the protocol of herdr's relay and cloud servers, marked in `network/client.rs` and `network/chain.rs`.
- **No legacy code.** From v0.1.0 on, a planned restart must keep terminals across our own releases, and that is all the compatibility there is.
- **Core is a runtime, not a multiplexer.** The program knows no layout and no workspace: clients keep theirs with `doc.*`. What both clients share beyond that lives beside it, as `crates/apollo-layout`, `crates/apollo-agents` and `crates/apollo-hooks`. They use nothing of the program, and it uses only `apollo-agents`. They are on crates.io with versions of their own, from 0.0.1 on: a change in one comes alone in a small pull request that raises its version. `crates.yml` checks it in a few minutes, and publishes it after the merge. A published version can not be taken back.
- **Status is what a program or its hook reports**, by OSC 7501 or `terminal.report`. An agent that says nothing gets a guess from its screen, which never wins over a report. `agents.rs` decides when to look; which agents there are, how to find them and how to read their screens is in `crates/apollo-agents`, with no code for one vendor in the program. Clients find no agents and read no screens.
- **Labels are what apps say to each other.** Core keeps and passes them on; what they mean is not its business. It reads only its own `apc.run` and those it needs for names.
- **Core says what things are called.** What an agent, its tab and its workspace are called is worked out in `called.rs` alone and is in each record as `names`. `ls`, messages, notes, errors and both clients show that and have no rules of their own. For it core reads the place of a terminal (`apollo.pane`, `apollo.tab-id`, `apollo.pane-number`, `apollo.order`) and the names a person gave (`apollo.name`, `apollo.given-pane`, `apollo.given-tab`, `apollo.given-space`). Clients write only facts there, never a name they made up. One exception: a workspace without a given name keeps the one that is shown as given when a second machine joins it, as all parts must have the same. What core prints about an agent has its name first, then its address.
- **Every action reports what was observed**, never what was assumed.

## How the code is written

- One API; the CLI is one call per command. The schema comes from one method table, so params and results in `api/types.rs` are also CLI args and the published schema. Regenerate it with `APC_UPDATE_SCHEMA=1 cargo test -p apollo-core --test m0`.
- Lean: fewer lines, files and dependencies. No abstraction before a second caller, no setting nobody asked for.
- Deciding code stays apart from IO, so it tests without processes.
- Code for one OS goes in `platform/` behind one interface; shared code has no `#[cfg]`. A quirk gets a test on its platform.
- A failing test first for every documented behavior. One good test each, and a few end to end with real PTYs. The suite runs in seconds; keep it so.
- Source files under about 32 KB, never over 48 KB.
- Logs go through the macros of `logs.rs`, in three levels: `error` (a person lost something or may have to act), `info` (the life of core, rare), `debug` (what helps to find a fault). What nobody needs isn't logged, and a retry is one line, not one each. Core's lines name a terminal with `logs::terminals`, never by its address alone. Never at any level: what a program prints or a person types, arguments and variables of programs, documents, labels but the three with names a person gave, `names` and titles, clipboard text, notes, keys, tokens, invite and login codes, or text from outside, which can quote them: of an error of ssh, a server or a parser only its kind, status or place (`logs::known`).
- `rustfmt.toml` width 120. The Rust version stands only in `rust-toolchain.toml`: rustup, CI and releases read it.
- When agent-facing behavior changes, change the manual in `crates/apollo-core/src/SKILL.md`. `skills/apollo-core/SKILL.md` only says when to use core.

## Traps

- Tests and smokes run in their own `APC_SESSION`, with scratch XDG paths under `/var/tmp`. Never touch the machine's real core or its agents. Clean up.
- `just install` replaces the installed core and restarts it. Never run a bare `apc server start`, or a command that starts a core, from an agent's shell when none runs: that core takes your environment.
- Tests with real agents cost money. Ask first.
- A dependency change needs `just notices`. Rust and every library are always the newest stable release, the same in the Apollo app and Apollo TUI, and one Rust version is enough. `scripts/same-versions.py` compares the three.
- CI and releases run on the latest images of GitHub (`ubuntu-latest`, `macos-latest`, `windows-latest`; ARM Linux has no such name, so its newest). There are no builds or tests for Intel Macs.
- The repositories were at `ForYouzi` until v0.1.0. Two things stay from then: the identifier `io.github.foryouzi.apollo-core`, as the updater of v0.1.0 takes no other, and the redirects of GitHub, which end when somebody uses the old names.
- `ac` is not our name: macOS has `/usr/sbin/ac`, and PowerShell's `ac` writes files.

## Delivering work

Always milestone → issue → pull request:

1. Every change has an issue, and every issue a milestone. A milestone is called `vX.Y.Z` and nothing else. Search first; open what is missing before the work.
2. Work on a branch from `origin/master`, in a worktree when something else is running. Every pull request links its issues, each with `Fixes #n`; one can resolve several. One without an issue is not opened and not merged. Look at the links again before the merge, and after it that the issues are closed.
3. Run `just check` and `just docs-check`. Have a model of another family review anything that isn't trivial.
4. Merge when every check passes on the exact commit. Squash. Never go around a failing check. GitHub has too few Macs, so its workflow `mac` runs apart and nothing waits for it: for macOS the whole suite passes on the owner's Mac on that same commit, and the pull request says so.
5. After the merge, check that CI and the wiki were fine on that commit, then remove the branch and worktree.

Commits: lowercase conventional, one line, no AI co-author lines. Names of milestones, tags and releases are only `vX.Y.Z`.

[Development](wiki/Development.md) has setup, releases and signing.

## Documentation

`wiki/` is the only documentation, in English and Simplified Chinese, changed together. No `docs/`, no changelog, no plans in the repository. Describe what the code does now, checked against the code. Read the English pages; open the Chinese ones to edit them.
