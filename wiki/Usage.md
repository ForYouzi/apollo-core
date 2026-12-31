# Usage

[简体中文](Usage-zh-CN)

## Run it and come back

```sh
apc run cargo test                  # wait for it, then print the end of its output
apc run --bg --name web bun dev     # start it and return
apc ls                             # see live terminals
apc attach web                     # take over; Ctrl+\ detaches
apc read web --lines 100            # read without attaching
apc read web --ansi                 # the same with colors and links
apc read web --rows                 # wrapped lines as rows, as on the screen
apc clear web                      # empty its screen and history
```

Closing your viewer does not end the program.
`apc read --lines` scrolls a full-screen program to read its history, then puts it back. `--scroll never` leaves it alone. `--scroll idle` scrolls only one that reports it is idle or done.
`apc clear` keeps the line with the cursor, so a half-typed command stays. It leaves full-screen programs alone.
Attach again and you see the screen as it is now: text, colors and images. Apps that take a [snapshot](API#snapshot-paints) get links and the whole history too.
Images are kept per terminal, up to 64 MiB. They show in terminals that can draw them, like kitty and Ghostty. `apc attach` asks yours.
The same screen comes back after the line to another machine was lost.
A waiting run checks in after 180 seconds by default, leaving the program running.
It prints the terminal's address so you can read it or wait again.

For a terminal you want to keep even if its program is lost, use `apc run --keep`.
Recovery uses the resume command the program or its app gave, if there is one, and else starts a fresh shell. It never reruns the task.
A normal exit or an explicit kill still ends it.

To decide yourself when it comes back, add `--recovery manual`, or set it later:

```sh
apc keep web --recovery manual      # after a loss it waits, without a program
apc recover web                     # its resume command, else a shell
apc recover web --cwd /srv/app bun dev
```

`apc ls` shows it as `waiting`. It waits on after a restart. [The API docs](API#recovery-by-hand) have the details.

To show a lost kept program's last saved screen above the new shell, set
`restore_screen = true` in the config.toml described below. It defaults
to false. Changes apply at the next recovery. A divider marks where the old
program ended; on Windows its screen is in history. `apc read` includes that
old output, so scripts reading it can match text from the lost program. Each saved screen
is consumed or discarded once, even with the setting off.

With the setting on, core also saves the screen and history of each live kept
terminal that printed something, about once a minute. So a power cut costs you
about the last minute. Images are left out, and a terminal that takes over 110 MB
of memory isn't saved while it runs. A second power cut before the next save shows the same screen again. A saved screen never counts again after
`apc clear`, after `apc keep --off`, when the program ends, and once core sees the setting off.

## See what runs in a terminal

```sh
apc ps web
```

It prints the terminal's processes as a tree: the shell, what it started, a
suspended program, each part of a pipeline. A filled dot marks what is in
front. When piped, it prints JSON with folders and start times. It works for
`box/t3` too. [The API docs](API#processes) explain each field.

## Choose what a program starts with

```sh
apc run --bg --unset TMUX --unset STY zsh   # without these variables of core
apc run --literal reviewer --help           # the program, not the template of that name
```

`--unset` leaves a variable of core out. `APC_*`, `TERM` and `PWD` always stay.
A kept terminal comes back without it too.

Every terminal keeps 5 MB of scrollback. Set `history_mb` in config.toml for all new ones.
An app can choose it for one terminal, see [run options](API#run-options).

## Default shell

With no program, `apc run --bg` starts the machine's shell: `$SHELL` (or
`/bin/sh`) on Unix, PowerShell 7 on Windows if available, else Windows PowerShell.
Override it in `~/.config/apollo-core/config.toml` (Windows:
`%APPDATA%\apollo-core\config.toml`). On both, `XDG_CONFIG_HOME` replaces the first folder when it is set:

```toml
shell = ["nu"]
# Windows Git Bash (literal strings keep backslashes):
# shell = ['C:\Program Files\Git\bin\bash.exe', '--login', '-i']
```

The list is an executable followed by separate arguments, without extra path
quoting. It must contain a nonempty executable. Changes apply to the next new
shell or `keep` recovery, including recovery after a restart; no restart is
needed. Running terminals, explicit programs, and quoted command lines keep
their behavior. A bad setting reports a config error; a shell that cannot start
reports `spawn_failed`. Recovery stays pending and retries, with the error once in
`core.log`; it never silently falls back to another shell.

## Draft wait

Sends and parent notes wait for you to send or clear an unfinished draft,
up to 60 seconds after your last key. Moving the mouse and changing the window hold nothing.
In the same config.toml:

```toml
notes_quiet = 3 # seconds of quiet before a parent note
draft_wait = 60 # seconds a draft holds sends and notes; 0 keeps only the quiet pause
```

Both settings apply to the next delivery without restarting the core. Values must
be finite seconds that fit in a duration (a negative value means 0). If the config is invalid,
delivery uses defaults and logs the config error once in `core.log`.
Reverse sends allow at least the default 60-second draft hold.
A parent configured above 60 seconds can still outwait a child configured below
that parent's limit and cause its reverse send to time out.

## Other settings

In the same config.toml, with their defaults:

```toml
detach_key = 'ctrl+\' # detaches apc attach: ctrl and one key
headless = "200x120" # columns x rows of a terminal started without a size
machine_timeout = 30 # seconds another machine gets to answer before its line is dialed again
```

## Logs

Core writes `core.log` and its holders write `holder.log`, both in [the state folder](Security#state-and-endpoints). Each entry is one line: the time in UTC, the level, who wrote it with its process ID, and what happened. A line of `apc` in `core.log` is from the command that was starting core.

```text
2026-12-29T17:30:12.123Z info  core[4242]: started, apollo-core 0.1.0, session default
2026-12-29T17:31:40.007Z error core[4242]: cannot save terminals: No space left on device
2026-12-29T17:31:41.950Z debug holder[4250]: core connected
2026-12-29T17:32:08.310Z error core[4242]: holder 4250 lost with 2 live terminals: t7 (web, agent "Fix login", pane "server", space "storefront"), t9
```

`core.log` names a terminal by its address and, in parentheses, by what you call it: its own name (`--name`), then the names that a person gave the agent, the pane and the space, as far as there are [any](#names). Names are as they were when the line was written. One longer than 60 characters is cut and ends with `…`. A line about more than ten terminals names ten and counts the rest.
`holder.log` knows only addresses.

Core finds the agents in your terminals, and reads the screen of one that says nothing about its state ([Agents](Agents#which-agent-runs)). `agents = false` in the same config.toml turns that off; core notices it within seconds.

Choose how much is logged there as well:

```toml
log = "info" # error, info or debug
```

| Level | What it adds |
| --- | --- |
| `error` | Something did not work, and you lost something or may have to act |
| `info` | The life of core: starts, stops, restarts, holders, kept terminals that came back, machines, the network. This is the default |
| `debug` | What helps to find a fault, such as each new try to reach a machine, and when each terminal starts, ends or is lost |

A change counts within a few seconds, without a restart. Any other word is one `error` line and counts as `info`.
`APC_LOG=debug apc server start` sets the level of the one core it starts, whatever the config says. Its holders and the next core follow the config again.

What fails again and again is one line when it begins. Each further try is `debug`. When a machine or the network is back, or terminals can be saved again, one more line says so.
A core that can't start says why once, not at each try.
Line breaks and control characters in an entry are escaped.

The logs never hold what a program prints or what you type, the arguments and variables of programs, documents, clipboard text, notes, keys, or invite and login codes. Of the labels they hold only the three with names that a person gave. The title of a session is never in them.
What ssh, a server or a broken file says can quote such things. So the logs hold only what kind of error it was, an exit code or HTTP status, or the line and column. `apc machine ls` shows all of what ssh said.
They do hold terminal addresses and names, machine names, paths, and the names of programs.

## Agents run agents

Give an agent `apc --skill`. It prints the agent docs in one read, including how to delegate, wait, report back, and clean up.

[Templates](Templates) give an agent a command and a role.
After saving the reviewer example from that page:

```sh
apc templates
apc run --bg --name review reviewer "Review src/x.rs. Read-only."
apc send review "Focus on the error path."
apc read review --lines 100
```

Agents started inside an apc terminal become its children.
They can report back with `apc send` and wait for their children with `apc wait --children all`.
The parent gets notes when a child needs attention or ends.
Children end with their parent unless started with `--outlive-parent`.
On Unix, ending a terminal hangs up its program and foreground job, rather than
hunting down detached programs. Programs deliberately detached with `nohup` or
`setsid` can keep running, including background servers (their ports stay busy).
An unexpected holder loss still uses inherited cleanup tokens to end abandoned
programs, including detached ones. Windows keeps its job-object cleanup.
Terminals kept alive through an update retain their old holder's behavior until
recreated.

## Names

`--name` gives a terminal an address: `apc run --bg --name review ...`, then `apc send review ...`. It is 1 to 32 of `a-z 0-9 - _ .`, starts with a letter or digit, does not look like an address (`t7`), is unique among live terminals, and never changes.

What an agent, its tab and its workspace are called is something else. Core works it out for each terminal, so `apc ls`, messages and every client say the same.

| In the workspace "Shop" | The agent is called |
| --- | --- |
| A new agent in `~/code/api`, in pane 2 | `Shop · api #2` |
| Its session has the title "Fix the login" | `Shop · Fix the login` |
| A person calls it "Backend" | `Backend` |

- **Agent:** the name a person gave it, its pane, or its tab when no other agent is in that tab. Else its `--name`. Else the workspace with the title of its session. Else the workspace with its folder and the number of its pane.
- **Without a pane**, an agent has no workspace. Until its session has a title it is called by its template, else by its program.
- **Tab:** the name a person gave it, else that of its first agent, without the workspace. With no agent in it, that of its first terminal, such as `api #2`.
- **Workspace:** the name a person gave it, else the folder of its first terminal.
- **Folder:** the checkout it is in now, also from a folder inside it. Outside git the folder itself, and `~` for the home folder.
- A title counts only when the program reports a status, and when it says more than a path or the name of the program. The spinner in front of it is left out.
- A name for an agent belongs to the program it was given to. A shell or another program in that terminal does not get it. When the same program is back and has reported, it has the name again.
- An agent that ended keeps the last names it had.

`apc ls` prints them as AGENT, TAB, WORKSPACE and FOLDER, and as `agent_name`, `tab_name`, `workspace_name` and `folder`. Its `cwd` is the folder the program is in now. In the record of a terminal they are [`names`](API#names).

The names that a person gave, and the place of a terminal, are labels that a client writes:

| Label | Meaning |
| --- | --- |
| `apollo.name` | The name of the agent, exactly as typed, in any language |
| `apollo.name-kind` | The kind of agent it was given to, such as `claude`. Only clients read it |
| `apollo.given-pane`, `apollo.given-tab`, `apollo.given-space` | The names a person gave the pane, the tab and the workspace |
| `apollo.pane`, `apollo.tab-id`, `apollo.pane-number`, `apollo.order` | Where it is, see [Layout](Layout#labels) |

Core keeps labels with the terminal. They are still there after a restart, an update, a reboot, or the recovery of a kept terminal, and every client can read them:

```sh
apc label t7 "apollo.name=Fix Login" apollo.name-kind=claude
apc get t7
```

Write `apollo.name` and `apollo.name-kind` in one call, and both empty to remove the name. When a person gives a pane, a tab or a workspace another name, write its label again.

A message from one agent to another says who sent it:

```text
<apc from="Fix login" id="t7">tests pass</apc>
```

- `id` is the address (`box/t7` on another machine). Core never uses one twice, and it stays the same over a restart, an update and a recovery. Only the `box/` in front is your name for that machine: it follows when you rename the machine. Answer to the id: `apc send t7 ...`.
- `from` is what it is called. It can change, and two agents can have the same. `<`, `>`, `"` and invisible characters are left out, and of each part everything after 60 characters.
- What core tells an agent about others begins the same way: `Fix login (t7) is blocked`. So do errors and the results of `apc send`, `apc wait` and `apc run`.

## The terminal type programs see

A program reads `TERM`, `COLORTERM`, `TERM_PROGRAM` and `TERM_PROGRAM_VERSION` to learn what its terminal can do, and may ask the terminal itself (XTVERSION). Core's answer is always the same as the variables.

- An app that starts a program can choose them. They stay after a recovery.
- What that program starts with `apc run` gets the same ones, also with `--on`. So a helper behaves like the agent that started it.
- A value the new program is given wins. A program name and its version go together: if one is given, the other is not taken from the starter.
- Otherwise programs see `xterm-256color`, `truecolor` and `ghostty`, with the version of Ghostty that core is built with. The variables of the shell that calls `apc` are not passed on.

## Sessions

`APC_SESSION=scratch` gives a command a core and terminals of its own.
`apc server ls` lists the sessions you have and which of them run. See [sessions](Security#sessions).

## Send a file to a program

`apc put web ./shot.png` puts a copy beside the terminal, on its machine, and prints the path.
Paste that path to the program. A file can have 16 MB. The copy goes when the terminal is removed.

## On another machine

```sh
apc machine add my-ssh-host --name box
apc run --on box --cwd /srv/app cargo test
apc attach box/t3
```

Use the address returned by your run, not the example's `box/t3`.
Programs and files stay on that machine. Your local core brings its terminals into the same list.
[Machines](Machines) covers SSH, custom connections, remote files, and reconnecting.

## Status comes from the program

An agent can say it is working, done, blocked, or in error through OSC 7501, the Program Status Protocol.
Core stores what it reports. For an agent that reports nothing, core reads the screen ([Agents](Agents#which-agent-runs)); what the agent says itself always wins.
Any other program that does not report status has none.
An agent you suspend with Ctrl+Z keeps its status, marked `suspended`, until it ends or runs in the background.
Messages and notes don't reach it before you bring it back with `fg`: `apc send` is refused, notes wait.
A progress bar that a program reports with OSC 9;4 is in `apc get` as `progress`. It is not a status.

The hook of an agent often runs without a terminal. It reports with a command, about the terminal the agent runs in:

```sh
apc report working --app claude
apc report blocked --kind permission --message "Run the tests?"
apc report done
```

`--terminal t7` names another terminal. `apc report clear` removes the status.
A hook or app can also say what to start after a loss: [`terminal.resume`](API#events).

Use `apc get review` for a snapshot or `apc events` to follow changes.

## Build your own client

`apc schema` prints the request/response API as OpenRPC with JSON Schema.
[The API docs](API) cover connecting, terminal streams, events, and status.
Use `apc connect` to carry the protocol over stdin and stdout, including through SSH.

Clients of one core can share things without a server of their own:

- [Documents](API#documents) hold what they keep, such as a layout. A document can also stay in memory only.
- [Topics](API#topics) tell the others what happens now. A script can take part:

```sh
apc events --topic 'build.*'
apc emit build.done '{"ok": true}'
```
