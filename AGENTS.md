# apollo-core

`apc` (also `hc`) is a terminal runtime for coding agents: it runs programs in terminals, keeps them alive, relays raw bytes to any viewer, reads status from OSC 7501, and lets agents start, talk to, read, wait on and get notified by other agents. It draws nothing.

A fork of [herdr-core](https://github.com/herdrdev/herdr-core) at `ForYouzi/apollo-core`. This file holds the rules and the traps; the code is authoritative. [CLAUDE.md](CLAUDE.md) imports it. If AGENTS.local.md exists, read it too.

## Who decides

Claude maintains this project for its owner and makes routine decisions: issues, design, merges on green checks, releases, cleanup, and this file. Report the calls made. Ask first about:

- replacing or restarting the owner's running core or app, and their dotfiles;
- secrets, spending money, and repository visibility or ownership;
- anything that can't be undone, and any break of the compatibility below.

Change only this project. Work for Apollo or apollo-tui is an issue here with a plan.

## What must stay true

- **Core does everything herdr-core does.** Apps made for herdr-core keep working: the API only grows, `hc` stays, and so do the binary's name, `HC_*`, `HERDR_*`, the state folders and `dev.herdr.core`.
- **Two versions.** `distribution/version` is ours: tags, releases, updates. `crates/herdr-core/Cargo.toml` is the herdr-core we match, which apps check. Never lower it.
- **Core is a runtime, not a multiplexer.** What needs a layout or a workspace doesn't belong here.
- **Status comes only from OSC 7501.** No screen detection, no list of agents, no code for one vendor.
- **Labels are what apps say to each other.** Core keeps and passes them on; `herdr.name` and `herdr.name-kind` mean nothing to it. The exceptions are its own `hc.run`, and `where` in what `ls` prints.
- **Every action reports what was observed**, never what was assumed.

## How the code is written

- One API; the CLI is one call per command. The schema comes from one method table, so params and results in `api/types.rs` are also CLI args and the published schema. Regenerate it with `HC_UPDATE_SCHEMA=1 cargo test -p herdr-core --test m0`.
- Lean: fewer lines, files and dependencies. No abstraction before a second caller, no setting nobody asked for. Keep the difference from herdr-core small, or every sync gets harder.
- Deciding code stays apart from IO, so it tests without processes.
- Code for one OS goes in `platform/` behind one interface; shared code has no `#[cfg]`. A quirk gets a test on its platform.
- A failing test first for every documented behavior. One good test each, and a few end to end with real PTYs. The suite runs in seconds; keep it so.
- Source files under about 32 KB, never over 48 KB.
- `rustfmt.toml` width 120. CI uses Rust 1.95.0; a newer clippy complains about code that is fine.
- When agent-facing behavior changes, change the manual in `crates/herdr-core/src/SKILL.md`. `skills/herdr-core/SKILL.md` only says when to use core.

## Traps

- Tests and smokes run in their own `HC_SESSION`, with scratch XDG paths under `/var/tmp`. Never touch the machine's real core or its agents. Clean up.
- `just install` replaces the installed core and restarts it. Never run a bare `hc server start`, or a command that starts a core, from an agent's shell when none runs: that core takes your environment.
- Tests with real agents cost money. Ask first.
- A dependency change needs `just notices`.
- `ac` is not our name: macOS has `/usr/sbin/ac`, and PowerShell's `ac` writes files.

## Delivering work

1. Every change has an issue in a `vX.Y.Z` milestone. Search first.
2. Work on a branch from `origin/master`, in a worktree when something else is running. One pull request can resolve several issues; link each with `Fixes #n`.
3. Run `just check` and `just docs-check`. Have a model of another family review anything that isn't trivial.
4. Merge when every check passes on the exact commit. Squash, except a sync from herdr-core, which is a merge commit. Never go around a failing check.
5. After the merge, check that CI and the wiki were fine on that commit, then remove the branch and worktree.

Commits: lowercase conventional, one line, no AI co-author lines. Names of milestones, tags and releases are only `vX.Y.Z`.

[Development](wiki/Development.md) has setup, releases, signing, and how to take changes from herdr-core.

## Documentation

`wiki/` is the only documentation, in English and Simplified Chinese, changed together. No `docs/`, no changelog, no plans in the repository. Describe what the code does now, checked against the code. Read the English pages; open the Chinese ones to edit them.
