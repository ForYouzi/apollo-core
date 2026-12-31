# Commands

[简体中文](Commands-zh-CN)

Generated from the program's own help by `just docs`. Do not edit it by hand.
[Usage](Usage) is a short tour.

## apc

```text
apollo-core - run programs and coding agents in terminals that stay alive
The command is apollo-core; apc is short for it.

Usage: apc <command> [options]
       apc               pick a terminal and attach (new… on top)

Terminals
  run <cmd|template> [task]   run it and wait like a shell (--bg: don't wait)
                              (--unset X: without that variable, --literal: no template)
                              failed? "cause" in the JSON error says why; if it has
                              started: unknown, it may have run: look before a retry
  ls                          list live terminals (--all: finished too)
                              --table prints a table even when piped
  get <t>                     show one terminal (suspended: stopped with ctrl+z;
                              progress: how far its program says it is)
  ps <t>                      its processes as a tree; a filled dot is in front
  attach [t]                  put this terminal on it (ctrl+\ detaches)
  read <t>                    print its screen and history (--ansi: with colors and links,
                              --rows: wrapped lines as rows)
                              --scroll never: turn no wheel for a full-screen program's history
                              --scroll idle: only while it reports idle or done
  clear <t>                   empty both, except the line with the cursor
  kill <t>                    end its program
  rm <t>                      remove a finished terminal
  label <t> k=v...            set labels
  keep <t> [--off]            recover lost terminals in place (also run --keep)
                              signal death recovers too; streams end on loss, reattach
                              --recovery manual: it waits for recover instead
  recover <t> [cmd]           start a waiting terminal: cmd, else its resume command,
                              else a shell (--cwd, --env K=V, --screen true|false)

Talk to programs
  send <t> <text>             paste text and press enter (refused while the agent there is
                              blocked or suspended; --force types anyway)
  keys <t> <keys...>          press keys: enter, esc, up, ctrl+c
  interrupt <t>               press the stop key, report what happened
  wait <t>                    wait until it stops working (--output X: until it prints X,
                              --children: your helpers). Use it instead of sleep.
  report <state>              a hook says what the agent in its terminal does:
                              working, idle, done, blocked, error (clear: forget)
  put <t> <file>              send a file beside it (16 MB at most), print where it landed

Machines
  machine add|ls|login|update|rename|rm   machines over SSH or a command
                              (--via 'fly ssh console -a x --pty=false -C')
  machine disconnect|connect  leave one alone, then dial it again

No terminal
  stream --on m <cmd>         pipe bytes through an Apollo Network command
  forward m <port|here:there> forward a loopback port over Apollo Network
  exec [--on m] <cmd>         run it, print exactly what it wrote, exit with its code
                              (-i: feed it what is piped in)
  file read|write|edit [--on m] <path>
                              a file here or there: print it, write what is piped
                              in, or replace exact text (--old X --new Y)
  file ls|stat [--on m] [path]
                              what a folder has, what a path is ('~': home there)

More
  templates                   list templates
  events                      follow changes live: status, suspended, progress and more
                              (--topic 'tui.*': what clients send, --machines: machines too,
                              --effects: bells, notifications and clipboard writes)
  emit <topic> [json]         send a topic to clients of this core that follow it
  server start|stop|status|restart|ls|rm
                              stop parks kept terminals; next start resumes them or opens shells
                              ls: every session and whether its core runs
                              rm <session>: delete a stopped one and all it saved
                              start --allow-unelevated-clients: Windows, gives every
                              program of this account the rights of an elevated core
  update [--version X|--from <file>]   latest release, at least X, or a build
  connect                     the API over stdin/stdout (ssh box apc connect)
  schema                      the API as JSON Schema, for app builders

<t> is an address like t7 or t1b, or a name. In a terminal, attach, read,
clear, get, ps, kill, rm, wait and interrupt pick one when it's left out.
Options: --json (default when piped; run and read print text), -V --version,
--licenses (what apc includes, and their licenses).
Per command: apc <command> --help
Settings: ~/.config/apollo-core/config.toml. notes = false: apc types nothing
on its own (no notes to parent agents, no <apc> tags on messages).
shell = ["nu"] overrides the shell for new terminals and keep recovery.
draft_wait = 60: seconds a draft holds sends and notes after your last key;
0 keeps only the quiet pause. Changes apply to the next delivery.
agents = false: core finds no agents, and reads no screens of those that say
nothing about their state.
log = "info": what core.log and holder.log hold: error, info or debug.

Examples
  apc run --on vps "cd app && npm test"     like ssh, in a terminal that stays
  apc run --bg claude                       Claude Code in a new terminal
  apc attach t3                             take it over
  apc run reviewer "review src/x.rs"        a template with a task

Agent? Run: apc --skill
```

## apc attach

```text
Put this terminal on a core terminal (detach: ctrl+\)

Usage: apc attach [OPTIONS] [TERMINAL]

Arguments:
  [TERMINAL]  The terminal: `t7`, a name, or `machine/t7`

Options:
      --json               JSON output even in a terminal
      --observe            Watch only: never type or resize
      --history <HISTORY>  Scrollback lines to show first (main screen only). A snapshot has them all [default: 0]
  -h, --help               Print help
```

## apc clear

```text
Empty a terminal's screen and history, except the line with the cursor

Usage: apc clear [OPTIONS] [TERMINAL]

Arguments:
  [TERMINAL]  The terminal: `t7`, a name, or `machine/t7`

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## apc connect

```text
Speak the protocol over stdin/stdout (`ssh box apc connect`)

Usage: apc connect [OPTIONS]

Options:
      --json               JSON output even in a terminal
      --session <SESSION>  The apc session to reach, like APC_SESSION (one command that reads the same in sh, cmd and PowerShell)
      --on <MACHINE>       Reach the core of this machine (its name or id) instead, as a client there does: every method works, with addresses as they are there. It ends when the line there does
  -h, --help               Print help
```

## apc emit

```text
Tell the other clients of this core something: a topic they follow, and JSON

Usage: apc emit [OPTIONS] <TOPIC> [JSON]

Arguments:
  <TOPIC>  What it is about, like `tui.focus`: 1-128 of a-z 0-9 - _ . starting with a letter or digit
  [JSON]   Any JSON, at most 64 KiB (default: null)

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## apc events

```text
Follow fact changes as they happen (one JSON line each when piped)

Usage: apc events [OPTIONS]

Options:
      --json                       JSON output even in a terminal
      --terminal <TERMINAL>        Only this terminal
      --children-of <CHILDREN_OF>  Only children of this terminal
      --label <K=V>                Only terminals carrying all of these labels (repeatable)
      --doc <NAME>                 Documents by name (repeatable); a name ending in `*` is a prefix. Naming narrows, so documents alone hear only them — name a terminal for both
      --topic <NAME>               Topics other clients send with `events.emit`, named like documents (repeatable). Only named ones are heard
      --machines                   Changes of machines too: added, renamed, their line, removed
      --effects                    Bells, notifications and clipboard writes of these terminals too, while they happen
  -h, --help                       Print help
```

## apc exec

```text
Run one program without a terminal, here or on a machine: exactly what it wrote, and its exit code

Usage: apc exec [OPTIONS] <ARGV>...

Arguments:
  <ARGV>...  Program and arguments, run as given (no shell)

Options:
      --json               JSON output even in a terminal
      --on <MACHINE>       Run it on another machine (see `apc machine ls`)
      --cwd <CWD>          Working directory (default: where apc runs; through the API, the core's; with --on, that machine's home)
      --env <K=V>          Set on top of the core's environment, key=value (repeatable)
      --timeout <TIMEOUT>  Seconds before it and everything it started are ended (default 60, at most 3600)
      --keep-background    What it started in the background goes on when it ends by itself. The answer has what was written until then. A timeout still ends everything
  -i, --stdin              Feed what is piped into apc to its stdin
  -h, --help               Print help
```

## apc file

```text
Read, write or edit a file here or on a machine: an agent's hands there

Usage: apc file [OPTIONS] <COMMAND>

Commands:
  read   Print a text file, or lines of it (--offset, --limit)
  write  Write what is piped in as the file, making missing folders
  edit   Replace exact text found once (--old X --new Y, repeatable); all or none
  ls     List a folder, folders first (JSON: with kinds, sizes and times)
  stat   Say what a path is, or that it isn't there
  help   Print this message or the help of the given subcommand(s)

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## apc file edit

```text
Replace exact text found once (--old X --new Y, repeatable); all or none

Usage: apc file edit [OPTIONS] --old <OLD> --new <NEW> <PATH>

Arguments:
  <PATH>  The file: absolute, or from `cwd`

Options:
      --json          JSON output even in a terminal
      --on <MACHINE>  On another machine (see `apc machine ls`)
      --cwd <CWD>     Where a relative path starts (default: where apc runs; through the API, the core's; with --on, that machine's home)
      --old <OLD>     Exact text found once in the file (repeatable, paired with --new in order)
      --new <NEW>     What replaces it
  -h, --help          Print help
```

## apc file ls

```text
List a folder, folders first (JSON: with kinds, sizes and times)

Usage: apc file ls [OPTIONS] [PATH]

Arguments:
  [PATH]  The folder (default: where apc runs; with --on, that machine's home; '~' in quotes: its home) [default: .]

Options:
      --json           JSON output even in a terminal
      --on <MACHINE>   On another machine (see `apc machine ls`)
      --cwd <CWD>      Where a relative path starts (default: where apc runs; through the API, the core's; with --on, that machine's home)
      --limit <LIMIT>  At most this many entries, the first in order (default 1000; 1 to 10,000)
  -h, --help           Print help
```

## apc file read

```text
Print a text file, or lines of it (--offset, --limit)

Usage: apc file read [OPTIONS] <PATH>

Arguments:
  <PATH>  The file: absolute, or from `cwd`

Options:
      --json             JSON output even in a terminal
      --on <MACHINE>     On another machine (see `apc machine ls`)
      --cwd <CWD>        Where a relative path starts (default: where apc runs; through the API, the core's; with --on, that machine's home)
      --offset <OFFSET>  The first line to give, from 1
      --limit <LIMIT>    At most this many lines (default: all, up to 8 MB)
  -h, --help             Print help
```

## apc file stat

```text
Say what a path is, or that it isn't there

Usage: apc file stat [OPTIONS] <PATH>

Arguments:
  <PATH>  The file: absolute, or from `cwd`

Options:
      --json          JSON output even in a terminal
      --on <MACHINE>  On another machine (see `apc machine ls`)
      --cwd <CWD>     Where a relative path starts (default: where apc runs; through the API, the core's; with --on, that machine's home)
  -h, --help          Print help
```

## apc file write

```text
Write what is piped in as the file, making missing folders

Usage: apc file write [OPTIONS] <PATH>

Arguments:
  <PATH>  The file: absolute, or from `cwd`

Options:
      --json          JSON output even in a terminal
      --on <MACHINE>  On another machine (see `apc machine ls`)
      --cwd <CWD>     Where a relative path starts (default: where apc runs; through the API, the core's; with --on, that machine's home)
      --create        Only when nothing is there yet, else `conflict`
  -h, --help          Print help
```

## apc forward

```text
Forward a local loopback port to an Apollo Network machine

Usage: apc forward [OPTIONS] <MACHINE> <PORT|LOCAL:REMOTE>

Arguments:
  <MACHINE>            Apollo Network machine serving the remote port
  <PORT|LOCAL:REMOTE>  One port for both ends, or separate local and remote ports

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## apc get

```text
Show one terminal

Usage: apc get [OPTIONS] [TERMINAL]

Arguments:
  [TERMINAL]  The terminal: `t7`, a name, or `machine/t7`

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## apc interrupt

```text
Press the stop key and report what happened

Usage: apc interrupt [OPTIONS] [TERMINAL]

Arguments:
  [TERMINAL]  The terminal: `t7`, a name, or `machine/t7`

Options:
      --json               JSON output even in a terminal
      --key <KEY>          The key, if you know the program (default: its template's, else esc if it has a status, else ctrl+c)
      --timeout <TIMEOUT>  Seconds to watch for an effect (default 10)
  -h, --help               Print help
```

## apc keep

```text
Keep a live terminal after loss (--off disables)

Usage: apc keep [OPTIONS] <TERMINAL>

Arguments:
  <TERMINAL>
          The terminal: `t7`, a name, or `machine/t7`

Options:
      --json
          JSON output even in a terminal

      --off
          Don't keep it any more

      --recovery <RECOVERY>
          After a loss, core starts it again (auto), or it waits for terminal.recover (manual). Left out: as it was

          Possible values:
          - auto:   Core, by itself
          - manual: A client, with `terminal.recover`; until then it waits

  -h, --help
          Print help (see a summary with '-h')
```

## apc keys

```text
Press named keys (enter, esc, up, ctrl+c, alt+x, f5, a...)

Usage: apc keys [OPTIONS] <TERMINAL> <KEYS>...

Arguments:
  <TERMINAL>  The terminal: `t7`, a name, or `machine/t7`
  <KEYS>...   Key names: enter, esc, tab, up, ctrl+c, alt+x, f5, a, ...

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## apc kill

```text
End a terminal's program (hangup, then escalate)

Usage: apc kill [OPTIONS] [TERMINAL]

Arguments:
  [TERMINAL]  The terminal: `t7`, a name, or `machine/t7`

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## apc label

```text
Set labels (key=value; key= removes)

Usage: apc label [OPTIONS] <TERMINAL> <K=V>...

Arguments:
  <TERMINAL>  The terminal: `t7`, a name, or `machine/t7`
  <K=V>...    Labels to set, key=value; `key=` removes one

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## apc ls

```text
List live terminals

Usage: apc ls [OPTIONS]

Options:
      --all           Include finished terminals
      --json          JSON output even in a terminal
      --on <MACHINE>  List terminals on another machine (see `apc machine ls`)
      --label <K=V>   Only terminals carrying all of these labels (repeatable)
      --table         Print a table even when output is piped
  -h, --help          Print help
```

## apc machine

```text
Other machines

Usage: apc machine [OPTIONS] <COMMAND>

Commands:
  add         Add a machine you reach with ssh: apc machine add vps
  ls          List machines
  login       Log in again (a password or code) after the machine says it needs one. On Windows: reconnect once its SSH keys work
  connect     Connect to a machine now, and end its pause
  disconnect  Pause a machine: close the line and don't dial it until `apc machine connect`. Its terminals keep running there
  update      Copy this apc there and restart apc there (its terminals keep running)
  rename      Give a machine a new name here
  rm          Forget a machine
  help        Print this message or the help of the given subcommand(s)

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## apc machine add

```text
Add a machine you reach with ssh: apc machine add vps

Usage: apc machine add [OPTIONS] [TARGET]

Arguments:
  [TARGET]  How ssh reaches it: `vps`, `can@10.0.0.7`, `can@10.0.0.7:2222`, a Host from ~/.ssh/config

Options:
      --json               JSON output even in a terminal
      --via <COMMAND>      Reach it with this command instead of ssh: it is given a shell line to run there as its last argument, like ssh (`ssh -p 2222 -i key user@ip`, `fly ssh console -a app --pty=false -C`). It must pass bytes both ways untouched and ask nothing. Needs --name. On Windows, a program and its arguments (CommandLineToArgvW split, no shell), with the remote line appended as one argument, no console window; Unix stays an sh line. WSL: --via 'wsl.exe -d Ubuntu -e sh -c' --name wsl
      --hidden             Hide from interactive pickers and client sidebars (e.g. short-lived sandboxes). apc treats it like any other machine; remove it with `apc machine rm`
      --install            Copy this apc there when it has none or one too old, without asking (for scripts; in a terminal you are asked)
      --name <NAME>        What to call it here (default: the target's host, or the name of the one it replaces)
      --replace <NAME>     Take the place of this machine, in one step once the new address answers: for one that is reached another way now. An error leaves it as it was
      --session <SESSION>  The apc session on that machine (default: its default)
      --askpass <PROGRAM>  Let ssh ask this program for a password, a code or a new host key, instead of this terminal: it gets the question as its argument and prints the answer (SSH_ASKPASS). Not on Windows
  -h, --help               Print help
```

## apc machine connect

```text
Connect to a machine now, and end its pause

Usage: apc machine connect [OPTIONS] <MACHINE>

Arguments:
  <MACHINE>  The machine's name

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## apc machine disconnect

```text
Pause a machine: close the line and don't dial it until `apc machine connect`. Its terminals keep running there

Usage: apc machine disconnect [OPTIONS] <MACHINE>

Arguments:
  <MACHINE>  The machine's name

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## apc machine login

```text
Log in again (a password or code) after the machine says it needs one. On Windows: reconnect once its SSH keys work

Usage: apc machine login [OPTIONS] <MACHINE>

Arguments:
  <MACHINE>  The machine's name

Options:
      --askpass <PROGRAM>  Let ssh ask this program for a password, a code or a new host key, instead of this terminal: it gets the question as its argument and prints the answer (SSH_ASKPASS). Not on Windows
      --json               JSON output even in a terminal
  -h, --help               Print help
```

## apc machine ls

```text
List machines

Usage: apc machine ls [OPTIONS]

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## apc machine rename

```text
Give a machine a new name here

Usage: apc machine rename [OPTIONS] <MACHINE> <NEW_NAME>

Arguments:
  <MACHINE>   The machine's name now
  <NEW_NAME>  Its new name. Addresses with the old one stop working

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## apc machine rm

```text
Forget a machine

Usage: apc machine rm [OPTIONS] <MACHINE>

Arguments:
  <MACHINE>  The machine's name

Options:
      --json  JSON output even in a terminal
      --ssh   Remove only the SSH entry, even when a network device has the same name
  -h, --help  Print help
```

## apc machine update

```text
Copy this apc there and restart apc there (its terminals keep running)

Usage: apc machine update [OPTIONS] <MACHINE>

Arguments:
  <MACHINE>  The machine's name

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## apc ps

```text
List a terminal's processes as a tree (the filled dots are in front)

Usage: apc ps [OPTIONS] [TERMINAL]

Arguments:
  [TERMINAL]  The terminal: `t7`, a name, or `machine/t7`

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## apc put

```text
Send a local file beside a terminal (on its machine); prints where it landed

Usage: apc put [OPTIONS] <TERMINAL> <FILE>

Arguments:
  <TERMINAL>  The terminal: `t7`, a name, or `machine/t7`
  <FILE>      The file's name, kept so `.png` stays `.png` (CLI: the local file to send)

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## apc read

```text
Print a terminal's screen and history

Usage: apc read [OPTIONS] [TERMINAL]

Arguments:
  [TERMINAL]
          The terminal: `t7`, a name, or `machine/t7`

Options:
      --json
          JSON output even in a terminal

      --lines <LINES>
          Lines of history above the screen
          
          [default: 0]

      --rows
          The rows as they are on the screen, and `lines` counts them. Else a line the terminal wrapped is one line

      --scroll <SCROLL>
          When a full-screen program is scrolled for its history with the mouse wheel

          Possible values:
          - auto:  Unless it reports working, blocked or error
          - never: Never: only what is on the screen and in core's history
          - idle:  Only while it reports idle or done
          
          [default: auto]

      --ansi
          With colors, styles and links

  -h, --help
          Print help (see a summary with '-h')
```

## apc recover

```text
Start a terminal that waits for it: lost with --recovery manual, or parked by an app

Usage: apc recover [OPTIONS] <TERMINAL> [ARGV]...

Arguments:
  <TERMINAL>  The terminal: `t7`, a name, or `machine/t7`
  [ARGV]...   Program and arguments (default: its resume command if it has one, else that machine's shell)

Options:
      --cwd <CWD>            Folder to start in, absolute on that machine; never another one (default: its last folder, or where that is gone the one it started in, else home)
      --json                 JSON output even in a terminal
      --env <K=V>            Set on top of the environment it was run with, key=value (repeatable). Later recoveries have it too
      --screen <true|false>  Show its old screen above (default: `restore_screen` in that machine's config) [possible values: true, false]
  -h, --help                 Print help
```

## apc report

```text
Say what an agent does, from its hook: like the OSC 7501 report a program prints

Usage: apc report [OPTIONS] <STATE>

Arguments:
  <STATE>
          What the program does now; clear removes the record and those below it

          Possible values:
          - working
          - idle
          - done
          - blocked
          - error
          - clear:   Removes the record and those below it

Options:
      --json
          JSON output even in a terminal

      --terminal <TERMINAL>
          The terminal: `t7`, a name, or `machine/t7` (CLI: the one it runs in)

      --id <ID>
          The record it is about (`build/test`), when a program reports on several things

      --app <APP>
          The program's name for machines, like `claude`: 1-32 of A-Z a-z 0-9 _ . + -

      --title <TITLE>
          A short label for people, at most 192 bytes on one line

      --message <MESSAGE>
          One line for people, at most 2048 bytes

      --kind <KIND>
          What a blocked program needs. Ignored in other states
          
          [possible values: permission, question, auth]

      --progress <PERCENT>
          0 to 100, while working or blocked. Ignored in other states

      --source <SOURCE>
          Who reports, when several do: 1-64 of a-z 0-9 - _ . With it, clear removes only what this source reported

      --seq <SEQ>
          Order among this source's reports: one not above the last changes nothing

      --weak
          A guess, like one read off the screen: changes nothing while the program, or a report that isn't weak, has said something

  -h, --help
          Print help (see a summary with '-h')
```

## apc rm

```text
Remove a finished terminal

Usage: apc rm [OPTIONS] [TERMINAL]

Arguments:
  [TERMINAL]  The terminal: `t7`, a name, or `machine/t7`

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## apc run

```text
Start a program, or a template by name with its task: apc run reviewer "review src/x.rs"

Usage: apc run [OPTIONS] [ARGV]...

Arguments:
  [ARGV]...
          Program and arguments, or a template name and its task. With neither argv nor line: that machine's own shell

Options:
      --json
          JSON output even in a terminal

      --name <NAME>
          Name, unique among live terminals: 1-32 of a-z 0-9 - _ 

      --cwd <CWD>
          Working directory (default: where apc runs; through the API, the core's; with --on, that machine's home)

      --on <MACHINE>
          Run it on another machine (see `apc machine ls`); its address is `machine/t7`

      --unset <NAME>
          Leave this variable of the core out (repeatable). One that `env` sets is set. Not APC_*, TERM or PWD: those are the program's own

      --literal
          The first word is a program, even when a template has that name

      --label <K=V>
          Labels, key=value (repeatable)

      --parent <PARENT>
          Parent terminal, on the machine it runs on (default: the terminal it is started from)

      --no-parent
          No parent, even when started from a terminal

      --no-notify
          Don't type notes about it into its parent

      --outlive-parent
          Keep it running when its parent's program ends (by default it ends too)

      --rm
          Remove it right after it exits (once a waiting parent has the exit code)

      --keep
          Recover a lost terminal in place using its resume command, if it has one, or a shell

      --recovery <RECOVERY>
          Who starts it again after a loss: core (auto, the default), or a client with terminal.recover (manual), and until then it waits. Counts while it is kept

          Possible values:
          - auto:   Core, by itself
          - manual: A client, with `terminal.recover`; until then it waits

      --bg
          Start it and come back at once (a server, several workers)

      --timeout <TIMEOUT>
          Seconds before a wait checks in, leaving it running (default: config `wait_timeout`, else 180)

  -h, --help
          Print help (see a summary with '-h')
```

## apc schema

```text
Every API method with its JSON Schema, for app builders

Usage: apc schema [OPTIONS]

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## apc send

```text
Paste text into a terminal and press Enter (waits for a person's unfinished draft)

Usage: apc send [OPTIONS] <TERMINAL> <TEXT>

Arguments:
  <TERMINAL>  The terminal: `t7`, a name, or `machine/t7`
  <TEXT>      Pasted, then submitted with Enter

Options:
      --force              Type even if the program is blocked (it may answer its dialog) or suspended (its shell gets it)
      --json               JSON output even in a terminal
      --if <STATUS>        Only type if the status is exactly this [possible values: idle, working]
      --wait               Then wait for the turn this send started
      --timeout <TIMEOUT>  With wait: seconds before it checks in (default: config, else 180)
  -h, --help               Print help
```

## apc server

```text
Start, stop or inspect the core

Usage: apc server [OPTIONS] <COMMAND>

Commands:
  start    Start a stopped core using this shell's environment
  stop     
  status   
  ls       List every session of this user and whether its core runs. Starts none
  rm       Delete a stopped session: its documents, saved screens, machines and network credentials
  restart  Restart the core with its existing environment. Running programs stay alive
  help     Print this message or the help of the given subcommand(s)

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## apc server ls

```text
List every session of this user and whether its core runs. Starts none

Usage: apc server ls [OPTIONS]

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## apc server restart

```text
Restart the core with its existing environment. Running programs stay alive.

If the core is stopped, it starts with the platform's default environment. Use --fresh to take this shell's environment.

Usage: apc server restart [OPTIONS]

Options:
      --fresh
          Take this shell's environment for new terminals; run from a terminal outside Apollo

      --json
          JSON output even in a terminal

  -h, --help
          Print help (see a summary with '-h')
```

## apc server rm

```text
Delete a stopped session: its documents, saved screens, machines and network credentials.

Refused while its core or its programs run, while a core starts, and when that can't be told.

Usage: apc server rm [OPTIONS] <SESSION>

Arguments:
  <SESSION>
          

Options:
      --force
          Also the default session, and one whose kept terminals wait to come back

      --json
          JSON output even in a terminal

  -h, --help
          Print help (see a summary with '-h')
```

## apc server start

```text
Start a stopped core using this shell's environment

Usage: apc server start [OPTIONS]

Options:
      --allow-unelevated-clients
          Windows, elevated: gives every program of this account the rights of the elevated core.
          
          Without it, an elevated core refuses programs that aren't elevated. It lasts through restarts and updates, until the core stops or restarts with --fresh. Refused on a core that isn't elevated.

      --json
          JSON output even in a terminal

  -h, --help
          Print help (see a summary with '-h')
```

## apc server status

```text
Usage: apc server status [OPTIONS]

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## apc server stop

```text
Usage: apc server stop [OPTIONS]

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## apc stream

```text
Stream binary stdin, stdout and stderr through Apollo Network

Usage: apc stream [OPTIONS] --on <MACHINE> <ARGV>...

Arguments:
  <ARGV>...  Program and arguments, or one quoted shell line

Options:
      --json          JSON output even in a terminal
      --on <MACHINE>  Apollo Network machine to run on
      --cwd <CWD>     Directory on that machine (defaults to its home)
  -h, --help          Print help
```

## apc templates

```text
Templates you can run by name (~/.config/apollo-core/templates)

Usage: apc templates [OPTIONS]

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## apc update

```text
Swap this apc for another build and restart (terminals keep running)

Usage: apc update [OPTIONS]

Options:
      --from <FILE>      An apc binary to use (default: download the latest release)
      --json             JSON output even in a terminal
      --version <X.Y.Z>  At least this release (`0.1.4`): nothing changes when this apc is already that or newer
      --force            Allow an older version (saved state only moves forward), or a release of another protocol generation
  -h, --help             Print help
```

## apc wait

```text
Wait for your children (--children any) or one terminal; a message to you also ends it

Usage: apc wait [OPTIONS] [TERMINAL]

Arguments:
  [TERMINAL]
          The terminal; with `children`, whose children (default: the caller)

Options:
      --children <CHILDREN>
          Wait on children. Use all until none is working, or any for news or a message to you.
          
          `all`: until none of the children is working (one that hasn't reported yet counts as working). `any`: the parent's unseen news (a turn ended, it blocked, it hit an error, it exited), else the next child to stop working. For the parent itself, a message typed into it while it worked also ends the wait (reason `message`). With no news, message, or working child, `any` returns immediately. A child with a sent launch task counts as working until its turn advances past delivery, or it reports done, blocked, error, or exits. Startup idle does not complete that task in either mode. Without a launch task, idle still counts as stopped.
          
          [possible values: any, all]

      --json
          JSON output even in a terminal

      --output <OUTPUT>
          For programs, not agents: end when output printed after the wait started contains this text (plain text, escape sequences stripped). Blocked, error or exit end it too

      --timeout <TIMEOUT>
          Seconds before it checks in (default: config `wait_timeout`, else 180)

  -h, --help
          Print help (see a summary with '-h')
```
