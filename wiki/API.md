# API

[简体中文](API-zh-CN)

`schema/apc.openrpc.json` is the whole request/response API as an
[OpenRPC](https://open-rpc.org) document: every method with its params,
result and errors in JSON Schema. It is generated from the Rust types (a
test fails when it is stale), and `apc schema` or the `rpc.discover` method
returns the same document from a running core.

This file covers what OpenRPC does not describe: the two connection modes,
the attach stream, and event notifications.

Status: preview (protocol generation 1, version 0.x).

`hello` and `server.status` answer with core's `version`.

The API only grows. `schema/released.openrpc.json` is the API as last released;
a test fails on any change that would break a client of it: a removed
method, param or result field, a new required input, an input that accepts
less, or an answer that can carry a new kind of value or loses its type.
At each release, copy `apc.openrpc.json` over it. A real break needs a new
protocol generation, decided on purpose.

## Connecting

On Unix, core listens on a Unix socket; on Windows, it uses a named pipe.
See [endpoint rules](Security#state-and-endpoints) for default paths,
fallbacks, and overrides. `apc connect` speaks the same protocol over
stdin/stdout, so `ssh box apc connect` is a remote core.

A connection starts in **plain mode**: JSON-RPC 2.0, one message per line.
Any language or `socat` works.

```
→ {"jsonrpc":"2.0","id":1,"method":"terminal.list","params":{}}
← {"jsonrpc":"2.0","id":1,"result":{"terminals":[...],"hidden_finished":0,"machines":[]}}
```

Errors are JSON-RPC errors with a stable kind and a hint:

```
{"code":-32000,"message":"no terminal t9","data":{"kind":"not_found","hint":"..."}}
```

`hello` with `{"framed": true}` switches the connection to **framed mode**
after its reply. Use framed mode for `terminal.attach` and the four upload
methods `terminal.put_begin`, `terminal.put_chunk`, `terminal.put_finish` and
`terminal.put_abort`. `stream.check` and `stream.open` need a plain local
connection that has only sent `hello`. Other methods work in both modes.

## Framed mode

Every frame: `[channel u32 LE][kind u8][len u32 LE][payload]`, payload at
most 16 MiB.

| kind | name | payload |
|---|---|---|
| 0 | DATA | channel 0: one JSON-RPC message; other channels: stream bytes |
| 1 | CREDIT | u32 LE: bytes the receiver consumed |
| 2 | CLOSE | the channel is over; from the core, a JSON reason |
| 3 | RESIZE | viewer → core: u16 LE cols, u16 LE rows |
| 4 | FOCUS | viewer → core: 1 gained focus, 0 lost it |
| 5 | FACTS | viewer → core: JSON display facts (`Display` in the schema) |
| 6 | AUTOMATIC_INPUT | viewer → core: terminal-generated reply bytes, not human activity |
| 7 | SIZE_CONTROL | core → viewer: u16 LE cols, u16 LE rows, u8 flags (bit 0 means this viewer leads) |
| 8 | SNAPSHOT | core → viewer: the next piece of a terminal snapshot; all pieces joined are its u32 LE length and its bytes |

Channel 0 carries JSON-RPC both ways. Calls on it run side by side.

### Attach streams

`terminal.attach` returns a `channel`. On it the core sends the first paint
(the current screen, optional history, the latest status report and title,
and `CSI ?9001h` or `l`: whether the program asked for win32-input-mode,
as Windows' ConPTY does when it starts), then the program's raw output,
minus terminal queries the core already answered. The core never encodes
keys: a viewer that honors 9001 sends key events in that format itself.
The viewer sends keys as DATA on the same channel, and RESIZE,
FOCUS and FACTS as it changes. An active attach, typing, a resize or gaining
focus claims control of the grid and display facts. Detaching leaves the
applied grid and display facts in place. `display.cell` also gives the terminal
its size in pixels: programs read cell size × grid from `TIOCGWINSZ`, and get
`SIGWINCH` when only the cell size changes. It is 0 until a viewer or
`terminal.run` gives a cell size. Windows has no such size. If the leader leaves, control stays
vacant until another viewer claims it. Observers never type or resize.
Automatic query answers (including mode 2048 reports, kitty graphics and XTGETTCAP
replies) use AUTOMATIC_INPUT, not DATA. These replies do not take size/display ownership
or reset the human quiet period. They follow the same input serialization as DATA.
Tag replies at their source, never by inspecting their bytes; arbitrary splits are valid.
Relays preserve the tag.

### Display facts

`display` in attach, and FACTS later, say what the viewer's own terminal looks
like. Core answers the program's queries with the facts of the leading viewer.
Send only what changed: a field left out keeps its value.

| field | value | answers |
|---|---|---|
| `fg`, `bg`, `cursor` | `#rrggbb` | OSC 10, 11 and 12 |
| `palette` | an object of index `"0"` to `"255"` → `#rrggbb` | OSC 4 |
| `appearance` | `"light"` or `"dark"` | `CSI ? 996 n` |
| `cell` | `[width, height]` in pixels | `CSI 14 t`, `CSI 16 t`, `TIOCGWINSZ` |
| `graphics` | `true`: the viewer shows kitty images | who answers graphics commands |

A `palette` replaces the one before it. Indexes it leaves out, and a leader
without a palette, get core's defaults. Without `appearance`, the background
decides. A leader that gives no `fg`, `bg`, `cursor` or `cell` keeps what the
one before gave. When any color or the appearance changes, a program that set
mode 2031 gets `CSI ? 997 ; 1 n` (dark) or `CSI ? 997 ; 2 n` (light).

### Images

Kitty graphics commands pass through to every viewer. The program gets one
answer to each:

- A viewer that said `graphics: true` answers. Send its answers as
  AUTOMATIC_INPUT. The first one counts, and later ones are dropped. So are
  the answers of other viewers.
- Core's own terminal answers when no such viewer can: none is attached, it
  left, it fell so far behind that it never got the command, or it says nothing
  for 100 ms. So a program that starts with nobody attached learns that images
  work.
- The answer comes before the reply to the `CSI c` or `CSI 5 n` that programs
  send behind the query.

An image given as a file or as shared memory (`t=f`, `t=t`, `t=s`) is on the
program's machine, not the viewer's. No viewer gets such a command, on any
machine, and core answers `EINVAL: unsupported medium`. Programs that ask first
then send the data itself. `apc attach` asks the terminal it runs in whether it
shows images.

Core keeps the images that are on the screen or in its history, and sends them
with each paint to viewers that said `graphics: true`. They are ordinary kitty
commands with `q=2`, so nothing answers them: each image is sent once (`a=t`,
decoded pixels), then placed (`a=p`) with its placement ID, size, crop, offset
and z-index, or as a Unicode placeholder. A viewer that says `graphics: true`
later in FACTS gets a new paint with them. They use credit and don't count as
falling behind. A viewer that attaches in the middle of an upload gets a new
paint when the upload ends.

- Core keeps 64 MiB of decoded pixels per terminal. Only finished images count.
  Images without a placement go first, then the ones uploaded first.
- An image goes when the program deletes it, or when its row leaves the history.
- A planned restart keeps the images with their IDs and numbers. An upload that
  is not finished then is lost. The program has to send it again.
- With `paint: "ansi"`, images above the `history` lines aren't sent. That paint
  begins by deleting the images on the viewer's screen (`a=d`).
- An image in the history is placed relative to an invisible one-pixel image at
  the top left of the screen (`P=`, `Q=`, `H=`, `V=`), as nothing else can place
  it there. When a program deletes all images on the screen, that viewer loses
  those in its history too.
- An image gets its ID, not its number (`I=`). An animation is its current frame.
  An image placed relative to another one gets the position it has now, and keeps it
  after a planned restart too.

### Snapshot paints

A client with its own `libghostty-vt` can get the whole terminal instead of
escape sequences: text with all its history, link targets, modes, both screens
and the keyboard stack. Attach with `paint: "snapshot"` and `codec`, the
snapshots the client can decode.

`codec` is Ghostty's snapshot version, `-`, and the full Ghostty commit the
client was built from. `hello` publishes core's as `codec`. The two must be
equal, because the version alone promises nothing between commits. For
`box/t7`, the core on `box` compares. The attach reply says what the viewer
gets: `paint: "snapshot"`, or `paint: "ansi"` for escape sequences. A different
or missing `codec` never makes attach fail.

The snapshot comes in SNAPSHOT frames, at most 16 KiB each:

1. Join their payloads. The first four bytes are the length (u32 LE) of the
   snapshot that follows them. They can be split between frames.
2. When that many bytes are there, decode them into a new terminal that
   replaces the old one. One frame never holds parts of two snapshots.
3. If another kind of frame arrives on the channel before the end, the
   snapshot was cut short. Drop what came of it. This happens when the line to
   another machine is lost. That frame can be DATA without any bytes.

DATA follows: win32-input-mode, the status reports, the start of a sequence the
program has not finished, then the live bytes from exactly that point. The
snapshot itself never ends inside a sequence. With `size_control`, the size
notice comes before the snapshot.

SNAPSHOT bytes use credit like DATA: send CREDIT for the whole payload. A
snapshot does not count as falling behind, whatever its size. `history` is
ignored. The colors in it are the ones core answers queries with, so set your
own defaults after decoding. Images follow as DATA (see [Images](#images)).

A viewer that fell behind or was reconnected gets a new snapshot. If the
terminal is inside a sequence too long to replay (over 64 KiB, like an image),
the snapshot waits for the end of that sequence. After a reconnect to a machine
whose core changed, the paint can be escape sequences instead; those come as
DATA. The new paint replaces what was still queued from before the reconnect.

A planned restart keeps the terminal, also in the middle of a sequence. If that
sequence is over 64 KiB, core builds the terminal again from the last 1 MiB of
output. Older text and images are lost then.

### Ordered size control

A viewer that can type always gets SIZE_CONTROL. An observer gets it with
`size_control: true` on `terminal.attach`; without it, an observer shows the
bytes in a window of its own size, as `apc attach --observe` does. The reply's
`size_control` says which it is.

Apply SIZE_CONTROL at its position in the byte stream, before the following
DATA. The first notice gives the actual grid and control state before the
attach paint. Each applied resize sends a notice even when the program has no
output. A same-size handoff sends a notice to the previous and new leaders.
Ordinary resizes have no replacement paint. On reconnect or lost output, the
core sends the latest notice followed by a recovery paint. These paints
preserve soft wraps so the viewer and core can reflow the same grid. Notices
use no DATA credit.

A viewer can include `"size":{"cols":80,"rows":24}` alongside the display fields
of FACTS. This updates its preferred grid without claiming control. The core
applies the preference while that viewer leads. RESIZE, entering focus, and
human DATA claim control. Attach with `resumed: true` to join passively. A
passive viewer takes control only if there is no leader and the terminal
either has no explicit or previously claimed size or already matches the
viewer's grid.

With a leader, the core sends mode 2048 geometry on subscription
and when the grid or cell pixels change. With vacant control and at least
one non-observer follower, the core answers a new subscription with the
current geometry. If nobody can answer when the program subscribes, the
core defers its report until a viewer takes control, even at
the same geometry. Viewers suppress their locally generated mode 2048 replies.

### Flow control and closing

A stream starts with 256 KiB of credit. The viewer sends
CREDIT for the bytes it has written out. A viewer that falls more than
4 MiB behind gets a fresh repaint instead of the backlog. Only live bytes count:
a paint arrives whole whatever its size, and one partly sent is finished before
the repaint. The scrollback setting bounds its size. A stalled stream
never blocks channel 0 or other streams.

A viewer detaches by sending CLOSE. The core discards queued output and
answers with an empty CLOSE, including on relayed streams.
When the program ends, the core sends CLOSE with
`{"reason":"exited","exit_code":0,"signal":null}` (`reason` as in the
terminal record: exited, killed, server_stop, ...).

## Run options

`terminal.run` takes these besides the program. They also work with `on`.

| param | effect |
|---|---|
| `literal: true` | `argv[0]` is a program, even when a template has that name |
| `unset_env: ["TMUX", "STY"]` | leaves these variables of core out, before `env` is applied: a name in both is set |
| `history_mb: 10` | this terminal's scrollback in MB, 0 to 1024, instead of `history_mb` in the config |

`APC_*`, `TERM`, `PWD` and `OSC7577_TOKEN` can't be unset: `invalid_params`. An unset `COLORTERM` or
`TERM_PROGRAM` stays unset: it comes neither from core's defaults nor from the starter.
Core saves `unset_env` and `history_mb` with the terminal. A recovered program,
a restarted core and a saved screen use the same values.

## Exact input, clear, and styled reads

`terminal.write {terminal, data}` gives the program exactly these bytes: base64,
at most 1 MiB. There is no paste, no Enter and no translation. It keeps its place
among `terminal.send`, `terminal.keys` and viewers' typing. It waits for another
delivery to end, but not for a person's draft or for quiet. It is no viewer: size,
colors and leadership stay. It answers `{written}` once core has passed the bytes on.

`terminal.clear {terminal}` drops the scrollback and the main screen, except the line
with the cursor. That line moves to the top, with all the rows it wraps over. The program isn't told.
Every viewer gets a repaint that also empties its own scrollback (`CSI 3J`). On the
alternate screen, or in origin mode (`CSI ?6h`), nothing changes and the answer is
`{"cleared": false}`. Rows of the line that are in the scrollback already go with it. Core never cuts
a sequence of the program in two: if one stays unfinished for a second, the
call fails with `unavailable`. After a crash of core, the screen is rebuilt from the
program's last output, so cleared text can come back. A planned restart keeps it cleared.

`terminal.read` with `"format": "ansi"` returns the same lines with styles (SGR) and
links (OSC 8), and no other sequences. Every line ends its own styles and links, so you
can cut out one line. Colored space at the end of a line stays. A full-screen program's history
is read by scrolling, which keeps no styles: then `how` is `stitched_text` and the text is plain.

## Files in pieces

`terminal.put` takes a file of at most 16 MiB as base64. In framed mode one message holds
16 MiB, so a file of about 12. A longer message is answered with `invalid_params`
(to its id, if that comes before the params) and the connection goes on. Send such a file in pieces, in framed mode:

1. `terminal.put_begin {terminal, name, bytes, transfer}`: the whole size, and a handle you pick, 16 to 64 hex digits.
2. `terminal.put_chunk {transfer, offset, data}`: at most 1 MiB each, starting where the last one ended. Wait for each answer.
3. `terminal.put_finish {transfer}`: the file appears now, whole, and the answer has its path.

`terminal.put_abort {transfer}` gives up. So does closing the connection: nothing is left, here or on another machine.
For `box/t7` the local core gathers the pieces and sends the file to `box` at the
finish. An error of that terminal arrives then. A core takes 16 puts in pieces at once.
A machine behind another one (`box/vps/t7`) takes at most 11 MiB.

## Events

`events.subscribe` replies with a snapshot (`seq`, matching terminals, and `docs`:
the versions of the [documents](#documents) it named) and,
in framed mode, a channel; in plain mode the connection then carries only
notifications. Notifications are JSON-RPC messages without an id:

```
{"jsonrpc":"2.0","method":"event","params":{"seq":42,"type":"status","terminal":"t7","data":{...}}}
{"jsonrpc":"2.0","method":"heartbeat","params":{"seq":42}}
{"jsonrpc":"2.0","method":"missed","params":{"seq":57,"terminals":[...],"docs":[{"name":"app","version":4}]}}
```

Each event's `data`, and how to apply it to a snapshot:

| type | data | apply |
|---|---|---|
| `created` | the whole `Terminal` record | add it |
| `lost` | `{reason, exit_code, signal, finished_ms: null, waiting}` | kept terminal remains `live`; set these, clear `pid` and drop `foreground` |
| `waiting` | `{waiting}`: false when `terminal.recover` began, true when it failed or when the terminal waits from now on | set `waiting` |
| `restarted` | the whole `Terminal` record | replace it; reattach to the new shell |
| `keep` | `{keep, recovery, waiting, die_with_parent}` | set all four |
| `finished` | `{reason, exit_code, signal, finished_ms, waiting: false}` | set `state: "finished"` and these, and drop `foreground`; status is cleared just before (a `status` event) |
| `removed` | `{}` | drop it |
| `status` | `{status, records, reported, status_ms, status_by}`: the root status (null when cleared), every record by key, whether it ever reported, when the effective state last changed (epoch ms, or null), and who reported the root status (`terminal`, a source, or null) | replace all five |
| `turn` | `{turn, state}`: the turn counter after a turn ended, and the word it ended on | set `turn` |
| `title` | `{title}` | set `title` |
| `labels` | `{labels}`: all labels now; plus `record` (the whole `Terminal`) when it newly matches your filter | replace `labels`; with `record`, add it; with a label filter, a terminal that no longer matches leaves your view (you still get this event) |
| `size` | `{cols, rows}` | set both |
| `foreground` | `{pid, name, argv, cwd}`, or null: what runs in it now (the foreground process group's leader) and its folder; read about twice a second | set `foreground` |

On Linux, if the core can identify the process but is denied access to its
working directory, it uses the terminal's latest OSC 7 directory report if it
names an absolute path on this machine. This is a hint from the terminal;
the OS directory takes precedence whenever it can be read.

Terminals on machines this core added are in the same stream, addressed as
seen from here (`rohan/t7`), in the same order and filters (`terminal`,
`children_of`, labels). When a machine's line comes back, its terminals that
changed meanwhile arrive as `created` again (replace the record) and those
that went as `removed`; forgetting the machine removes its terminals.

`run --keep` or `terminal.keep {terminal, keep: true}` keeps a lost terminal live
without a program until it can come back in its last observed folder (then its
start folder, then home): with its resume command (reported by its program
through OSC 7577, or set with `terminal.resume`), or else with this machine's shell. The original command is never
re-run. Loss closes existing attach streams with its reason; wait for
`restarted` and attach again. An exit with a code and explicit kill stay final.
Death by signal without an exit code is loss (`signaled`) for kept terminals;
non-kept behavior is unchanged. Windows reports no signals, so `signaled` never
fires there: native termination normally reports an exit code. A replacement
killed by a shutdown signal is lost again instead of closing its record.
Repeated failures back off by 1.5, 3, 6, 12, 30, then 60 seconds forever; a
program that lived at least 10 seconds resets the delay. Recovery
runs on every OS after a grace delay, but not while the core stops/restarts
or Windows reports session shutdown. During recovery, send/keys/interrupt/attach
return `unavailable`: "lost, waiting for its new shell"; retry after `restarted`.
Server stop parks kept terminals; the next core start brings them back the same way.
A client can decide about all of this instead: see [recovery by hand](#recovery-by-hand).
Waits end on `lost` as on `finished`: they follow the program, not the kept record.

`terminal.resume {terminal, argv, cwd?, how?, pid?}` sets the resume command from
outside, for an agent whose hook or client knows what to start again. It returns
the terminal's record, which does not show the command. Nothing starts now.

- `argv` is the program and its arguments, run as given. `null` forgets the
  command, also one the program reported.
- `how: "shell"` (the default) starts a shell that runs it, so the shell is there
  when it ends. `"direct"` starts the program itself: the terminal finishes with it.
- With `pid`, a process in that terminal, the command is forgotten 2 seconds after
  that process ends. So an agent that was closed is not started again.
- Without `cwd`, it starts where `pid` ran, or else in the terminal's last folder.
  If `cwd` is gone at recovery, a plain shell starts.
- The last word wins: a later OSC 7577 report replaces it, and it replaces an
  earlier one. A report that clears does not remove a command set for another `pid`.
- `argv` and `cwd` follow the rules of OSC 7577: 1 to 64 arguments of at most
  8192 bytes together, a program by name or absolute path, an absolute folder, no
  control characters. Anything else is `invalid_params`.
- It is used only when a kept terminal is recovered. A program that survived a
  core restart is not started again. A command that is lost within 10 seconds of
  its recovery is forgotten, unless the terminal then waits for `terminal.recover`.
  Kill and exit forget it too.
- A core that runs as root, or whose state folder others can open, keeps no
  command and answers `unavailable`. `resume_commands` in `hello` and
  `server.status` says so before: false there, and for an elevated core on Windows.

An initial spawn that times out remains claimed with `reason: "spawn_pending"`;
input/attach are unavailable until the holder answers. It may already be running,
so core does not clear the claim or start another program on a guess. Explicit
kill cancels it; a core restart reconciles the holder. A late spawn failure clears
the claim and retries if kept, or finishes if keep was disabled.

`reason` on a finished terminal: `exited`, `killed`, `server_stop`,
`host_shutdown`, `holder_lost`, `stopped_by_restart`. Kept live records may
also have `reason: "signaled"` while waiting for a new shell, or `"parked"`. `seq` rises by one per event, in order. A `heartbeat`
arrives every 15 s with the current `seq` (when no events are queued for you). A subscriber that falls behind
gets `missed` with a fresh snapshot: drop events whose `seq` is not above
it. `seq` restarts with each core process; take a fresh snapshot after
reconnecting.

## Recovery by hand

A client that restores terminals by its own rules takes over from core:

- `terminal.run` with `keep: true, recovery: "manual"`, or for a running one
  `terminal.keep {terminal, recovery: "manual"}`. The default is `"auto"`: core
  starts the terminal again by itself, as [above](#events). A record without
  `recovery` is of an older core: `auto`.
- After any loss after which `auto` would start it again, a `manual` terminal
  waits. Its record has `waiting: true`, no `pid`, and still its name, labels,
  screen and resume command. No process belongs to it. It waits on after a restart
  of core. Nothing but `terminal.recover` starts it.
- While it waits, `terminal.read` shows its last screen. Send, keys, attach and
  the like answer `unavailable`: "waits for terminal.recover". A wait ends at
  once. Kill and `terminal.rm` end the waiting.
- `recovery: "auto"` for one that waits lets core start it now, except after
  `terminal.park`.

`terminal.recover {terminal, argv?, line?, cwd?, env?, screen?}` starts a waiting
terminal and returns its record once the program runs.

| param | left out |
|---|---|
| `argv`, or `line` for that machine's shell | the resume command, else a shell |
| `cwd`: absolute, used as given | the last folder, then the start folder, then home |
| `env`: added to what its run set, also for later recoveries | what its run set |
| `screen`: true puts the old screen above, false leaves it out | `restore_screen` in the config |

- When `cwd` isn't there, it fails with `spawn_failed` and `data.cause: "no_folder"`.
  After that and every other `spawn_failed` the terminal waits on, unchanged.
- One at a time: a call for a terminal that has a program, is being started, or
  is started by core is `refused`. Two calls never start two programs. If a crash
  comes between, the terminal has that program or waits again.
- When the holder doesn't answer in time, the error has `data.started: "unknown"`.
  The terminal is then not waiting until the holder says what happened.
- With `argv` or `line`, a command set by `terminal.resume` stays for the next time.
  One the program had reported does not.

`terminal.park {terminals: [...]}` ends the programs of these kept terminals as
`server.stop` does for all: asked first, forced after a second. It returns their
records. They wait, with `reason: "parked"`, whatever the program's exit code. A
`manual` one waits for `terminal.recover`; an `auto` one also comes back when core
starts the next time. When one isn't kept or is being started, the call is
`refused` and none is touched. The terminals of one call are on one machine. If core
crashes meanwhile, the next one finishes the job.

`terminal.keep {terminal, outlive_parent: true}` lets a running terminal go on when
the program of its parent ends, also when that parent is on another machine.
`false` ties it to its parent again. This says nothing about `keep` and `recovery`,
and those say nothing about it: what a call leaves out stays as it was.
`die_with_parent` in the record shows it. A parent that has ended already ends
nothing any more.

All of this works for `box/t7`. If core on `box` is too old for it, the answer is
`needs_update` and nothing happens there.

## Processes

`terminal.processes {terminal}` lists every process of a live terminal. It is
read when asked: there is no event for it. `foreground` in the terminal's
record is only the leader of what is in front.

```
{"processes":[{"pid":812,"parent":640,"group":812,"foreground":false,"name":"zsh","argv0":"-zsh","argv":["-zsh"],"cwd":"/srv/app","started_ms":1767000000000}],"complete":true}
```

- On Unix these are the processes of the terminal's session, and those that
  left it but still carry its marker in their environment, with what they
  started. On Windows they are the processes of its job, and marked ones that
  left it. A process of another terminal is never listed.
- macOS hides the environment of its own programs (`/bin/sh`, `/bin/sleep`).
  One of those that left the session is listed only if a marked process
  started it and still runs.
- `foreground` is true for each process of the group that has the terminal.
  Windows has no groups: `group` is left out, and `foreground` is true for the
  one program in front.
- `argv` has every argument, the first and empty ones too. Bytes that are not
  UTF-8 become U+FFFD. `argv0` is there only when the first argument is not
  just the executable's name.
- `command_line` is the original text on Windows. Unix has none.
- `started_ms` with `pid` tells a process from a later one with the same number.
- What the OS refuses is left out, such as the folder of another account's
  program.
- The list is sorted by `pid` and has at most 512 processes. `complete` is
  false when there were more, or when something about a listed process or about
  what is in front could not be read.

A finished terminal answers `finished`. For a terminal on another machine, that
machine answers. Core does not say which process is an agent.

## SSH agent

`ssh_agent.register {path}` lends the SSH agent at `path` to this session's
programs until the connection that sent it ends. `apc connect` sends it by
itself when it runs in an SSH login with `SSH_AUTH_SOCK`, so a client that uses
`ssh box apc connect` has nothing to do.

- `path` is an absolute path to a socket of core's user, with no other user's
  folder on the way. Else the answer is `invalid_params`.
- Only a local client can call it. A core that dialed in and a network device
  get `denied`.
- It answers `{path, used}`. `path` is what programs get as `SSH_AUTH_SOCK`.
  `used` is false when the agent didn't answer: core tries it again when it
  chooses the next time.
- The newest agent that answers is used. When its connection ends, the next
  newest is, then the agent core was started with. When none is left, `path`
  is gone.
- Core chooses when an agent is registered, when the one in use ends, and when
  a program starts and the socket in use is gone. It doesn't check in between:
  each check opens a channel to the person's machine.
- On Windows, and when others can enter the folder of core's socket, it answers
  `unavailable`.

See [machines](Machines#use-your-ssh-keys-there) and [security](Security#forwarded-ssh-agent).

## Documents

`doc.get {name, on?}` reads opaque JSON and its version. An unwritten name
returns `{value: null, version: 0}`. `doc.set {name, value, version, on?}`
writes only if the version matches, returning the new version. A stale write
fails with kind `conflict` and the current version in its message; read again
before retrying. Writing null deletes the value but retains the version, so
an old writer cannot recreate it unnoticed.

`doc.list {prefix?, on?}` returns `{docs: [{name, version}]}`: the documents whose
name starts with `prefix`, sorted, without deleted ones.

A name is 1 to 128 of `a-z 0-9 - _ .` and starts with a letter or digit. Each value is limited to 1 MiB of
serialized JSON. Documents persist atomically in `docs.json` in core state,
survive restart and handover, and disappear when that state is wiped. Core
never interprets their contents. A broken document file is warned about and
renamed to `docs.json.bad`; the core starts with empty documents rather than
making terminals unavailable. These methods are API-only, with no CLI verb.

`doc.set` with `ephemeral: true` keeps a document only in core's memory, for what
must not reach the disk, such as an access token.

- It is never in `docs.json`. It is gone when core stops or restarts, and its
  version starts at 0 again.
- Only this core's own clients can use it. Another machine gets `denied` when it reads
  or writes one, does not see it in `doc.list`, and gets no event about it.
- `doc.list` and the `docs` of a snapshot mark it `ephemeral: true`.
- A name is either saved or ephemeral, also after its value was deleted. Writing it
  the other way is a `conflict`.

Unfiltered event subscribers receive changes as:

```
{"jsonrpc":"2.0","method":"event","params":{"seq":43,"type":"doc","data":{"name":"apollo-app","version":2}}}
```

There is no `terminal` on a doc event. Changes on an added machine arrive in
the same stream with `machine: "rohan"` (this core's name for it). Terminal,
parent and label filters exclude doc events. A subscription may also name the
documents it wants — `docs: ["name", "prefix*"]`, where a name ending in `*`
is a prefix — and hears theirs; naming narrows, as it does in every other
dimension. Naming documents alone gives an empty terminal list in the initial
snapshot and every `missed` snapshot. Naming documents and terminal filters
receives both kinds of events. The event carries no value;
call `doc.get` to read it, using `on` for another machine.

Subscribe before reading. Read documents after subscribing or reconnecting,
a `missed` notification, or a remote machine reconnect: changes while disconnected
are not replayed. The answer to `events.subscribe` and each `missed` carry
`docs: [{name, version}]` for the documents here that the subscriber named, so it can
read only those that changed. A named document that is not in the list was deleted or
never written. Documents on other machines are not in it.
A remote stream's `missed`, and each successful establishment of its event
subscription (including the first connection), are reported locally as `missed`
to unfiltered and document subscribers, using the local sequence. Refetch documents on all
watched machines after it.

## Topics

A topic is something one client tells the others now, such as "this pane got focus".
`events.emit {topic, data?}` sends it and returns `{seq}`, its place among all events:

```
{"jsonrpc":"2.0","method":"event","params":{"seq":44,"type":"topic","data":{"topic":"tui.focus","data":{"pane":3}}}}
```

- Only subscribers that named it hear it: `topics: ["tui.focus", "tui.*"]` on
  `events.subscribe`, with the same `*` rule as `docs`. A subscriber that hears
  everything else gets no topics.
- Naming topics narrows, like naming documents: topics alone bring no terminals and
  no documents.
- A topic's name follows the rules of a document's name. `data` is any JSON, at most 64 KiB.
- Nothing is kept. A subscriber that fell behind gets `missed`, and the lost topics
  are gone. What must not be lost belongs in a document.
- Topics stay with this core's own clients. They are not passed to other machines, and
  another machine that sends or subscribes to one gets `denied`.

`doc.set` takes `emit: [{topic, data}]`. These topics follow the document's own event
directly, and only if the write succeeded. So nobody sees "tab moved" before the new layout.

From a shell: `apc emit tui.focus '{"pane":3}'` and `apc events --topic 'tui.*'`.

## Status

A terminal's status is whatever its program reported through OSC 7501, the
Program Status Protocol (`idle`, `working`,
`done`, `blocked`, `error`, ...), or its hook through `terminal.report`, stored as reported. apc never infers status
from the screen. Programs that do neither have no status.

`terminal.report {terminal, state, id?, app?, title?, message?, kind?, progress?, source?, seq?, weak?}`
is the same as printing that report in the terminal: turns, waits, notes to the
parent and events follow from it. It returns `{applied, terminal}`: whether it
changed anything, and the terminal's record.

- `state` is `working`, `idle`, `done`, `blocked`, `error` or `clear`.
- Without `id` it is about the program itself. With `id` (`build/test`) it is about
  one of several things. `clear` removes that record and those below it; without
  `id`, all of them.
- `kind` (`permission`, `question`, `auth`) counts only when blocked. `progress`
  (0 to 100) counts only when working or blocked.
- The limits are those of OSC 7501: `app` 32 bytes, `title` 192, `message` 2048, on
  one line. A report that breaks one is refused with `invalid_params`.
- A report replaces the whole record, so a field left out is gone.
- Attached viewers don't get it as bytes. They see it in events and in the next paint.

Several reporters can share a terminal. These fields are optional. Without them, a
report acts exactly like one the program printed.

- `source` says who reports: 1 to 64 of `a-z 0-9 - _ .`, but not `terminal`. The terminal's `status_by`
  is the source of its root status, or `terminal` for the program itself and for a
  report without a source. It is null without a status.
- `seq` orders the reports of one source. A report whose `seq` is not above the last
  one of that source changes nothing. A refused weak report counts for this too.
- `weak: true` is for a guess, like one read off the screen. It changes nothing
  while the record it would replace came from the program or from a report that was not weak.
- `clear` with a `source` removes only the records that source reported last.

When nothing changed, the answer is `applied: false`. The end of the program, or the
shell back in front, forgets sources and `seq` together with the status.
