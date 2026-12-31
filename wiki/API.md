# API

[简体中文](API-zh-CN)

`schema/apc.openrpc.json` is the whole request/response API as an
[OpenRPC](https://open-rpc.org) document: every method with its params,
result and errors in JSON Schema. It is generated from the Rust types (a
test fails when it is stale), and `apc schema` or the `rpc.discover` method
returns the same document from a running core.

This file covers what OpenRPC does not describe: the two connection modes,
the attach stream, and event notifications.

Status: preview (protocol generation 2, version 0.x).

Give `generation: 2` in `hello`. A core of another generation refuses it with `unsupported_generation`. A machine
whose core is of another one has the state `needs_update`, and calls to it fail
with that: update it with `machine.update`, a device of your network with `apc update` there.
Within a generation, a call that an older core there has no method for fails with `needs_update` as well.

`hello` and `server.status` answer with core's `version`.

From v0.1.0 on, the API only grows. `schema/released.openrpc.json` is the API as last released;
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
`apc connect --on box` does the same for a machine that core here has, over the sign-in it has: a client of
the core there, with every method and the addresses used there. It ends when the line ends.
Start with `hello`: the machine is reached with that line, and its answer comes first. When the machine can't be
reached, or another core answers there than the one that was added, the command fails and says why on stderr.
Nothing the client said after `hello` went there then.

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

`spawn_failed` also says why, in `data.cause`. Core finds it from the system's
error and a look at the folder. It is there for a terminal, for `machine.exec`
and for `stream.open`, here and on another machine:

| `cause` | when |
|---|---|
| `no_program` | the program isn't there, or the interpreter it names isn't |
| `no_folder` | the folder to start in isn't there, or is a file |
| `denied` | the program can't be run, or the folder can't be entered |
| `unknown` | anything else |

When a holder doesn't answer in time, or ends, core can't tell whether the
program started: `data.started` is `"unknown"`. It is left out when the program
surely did not start. A terminal with `keep` can stay then, and `data.terminal`
is its address as you use it (`box/t7`): look at it with `terminal.get`, or kill
it. Without `keep`, nothing stays: core ends the program if it still starts.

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
| 4 | FOCUS | viewer → core: 1 gained focus, 0 lost it. The program hears of a loss only when no other viewer has focus. Say it again after a new attach |
| 5 | FACTS | viewer → core: JSON display facts (`Display` in the schema) |
| 6 | AUTOMATIC_INPUT | viewer → core: terminal-generated reply bytes, not human activity |
| 7 | SIZE_CONTROL | core → viewer: u16 LE cols, u16 LE rows, u8 flags (bit 0 means this viewer leads) |
| 8 | SNAPSHOT | core → viewer: the next piece of a terminal snapshot; all pieces joined are its u32 LE length and its bytes |
| 9 | REATTACHED | both ways, u32 LE number and u64 LE bytes the program got: see [typing across a restart](#typing-across-a-restart) |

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
| `graphics` | `true`: the viewer shows kitty images; `false`: it can't | who answers graphics commands |

A `palette` replaces the one before it. Indexes it leaves out, and a leader
without a palette, get core's defaults. Without `appearance`, the background
decides. A leader that gives no `fg`, `bg`, `cursor` or `cell` keeps what the
one before gave. When any color or the appearance changes, a program that set
mode 2031 gets `CSI ? 997 ; 1 n` (dark) or `CSI ? 997 ; 2 n` (light).

### Images

Kitty graphics commands pass through to every viewer. The program gets at most
one answer to each, in the order of its commands:

- A viewer that said `graphics: true` answers. Send its answers as
  AUTOMATIC_INPUT. The first one counts, and later ones are dropped. So are
  the answers of other viewers.
- Core's own terminal answers when no such viewer can: none is attached, it
  left, it fell so far behind that it never got the command, or it says nothing
  for 100 ms. So a program that starts with nobody attached learns that images
  work.
- After `graphics: false` from the leading viewer or in `terminal.run`, core
  gives no answer, so programs don't draw images nobody sees. This stays when
  that viewer leaves, until a leading viewer says `true`.
- The answer comes before the reply to the `CSI c` or `CSI 5 n` that programs
  send behind the query, and before the answers to later commands.
- A viewer answers in order. When it answers a later command first, it has
  nothing to say to the ones before. Core answers those at once, unless another
  viewer still can.
- What a viewer answers after core did is dropped. So is what a viewer that comes
  back (`resumed: true`) answers to a question from before. Its first
  AUTOMATIC_INPUT can be the rest of such an answer: up to 4 KB before the first
  ESC are dropped, as every reply begins with one.
- Typing between the parts of an answer goes to the program at once, and never
  into the answer.

Core can't know which features a viewer has. So it leaves a feature probe
(`a=q` with `U=` or `e=`) to the viewers that show images. The reply to a
`CSI c` behind it waits up to 100 ms for their answer. Without one, the program
gets only that reply, and a later answer is dropped. With no such viewer, the
program gets that reply at once.

An answer has no mark of its question, only the ID and the placement ID. It is
for a question with just these, or else for one with the same image. It can't be
for one that core had not sent to that viewer yet when the answer began. When
several are left, the answer is for the oldest one that core didn't answer. Of two answers
that arrive together, the first can be for one that core did answer. Use another
ID for each question to be sure. An answer of more than 4 KB passes as it is.

An image given as a file or as shared memory (`t=f`, `t=t`, `t=s`) is on the
program's machine, not the viewer's. No viewer gets such a command, on any
machine, and core answers `EINVAL: unsupported medium`. Programs that ask first
then send the data itself. `apc attach` asks the terminal it runs in whether it
shows images. It sends what that terminal answers as AUTOMATIC_INPUT, and only
keys and pastes as DATA. Pasted text in brackets passes as it is. An answer that stops for more than a second in the
middle can't be told from keys any more.

Core keeps the images that are on the screen or in its history, and sends them
with each paint to viewers that said `graphics: true`. They are ordinary kitty
commands with `q=2`, so nothing answers them: each image is sent once (`a=t`,
decoded pixels), then placed (`a=p`) with its placement ID, size, crop, offset
and z-index, or as a Unicode placeholder. A viewer that says `graphics: true`
later in FACTS gets a new paint with them. They use credit and don't count as
falling behind. A viewer that attaches in the middle of an upload gets a new
paint at the place where the upload ends, then all output behind it.

- Core keeps 64 MiB of decoded pixels per terminal. Only finished images count.
  Images without a placement go first, then the ones uploaded first.
- An image goes when the program deletes it, or when its row leaves the history.
- A planned restart keeps the images with their IDs and numbers, and what they
  are placed relative to. An upload in several commands that is not finished then
  is lost. The program has to send it again.
- The images of an alternate screen that is hidden now come too, as `CSI ? 47 h`
  shows it again.
- An image without a placement is only sent, not placed, so that the program can
  still place it. A planned restart keeps it too.
- With `paint: "ansi"`, images above the `history` lines aren't sent, unless a
  visible one is placed relative to them. That paint begins by deleting the
  images on the viewer's screen (`a=d`).
- An image in the history is placed relative to an invisible one-pixel image at
  the top left of the screen (`P=`, `Q=`, `H=`, `V=`), as nothing else can place
  it there. When a program deletes all images on the screen, that viewer loses
  those in its history too.
- An image gets its ID, not its number (`I=`), as a kitty command takes only one
  of them. An animation is its current frame.
- An image placed relative to another one follows it on later viewers too. It gets
  the position it has now if nothing can name the other placement: it has no ID,
  and its image has more than one. So does the last of a chain of eight whose
  first image is in the history, as eight is the longest that kitty allows.
- Escape sequences bring the text without its links. A [snapshot](#snapshot-paints)
  has them.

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
3. If DATA, SIZE_CONTROL or CLOSE arrives on the channel before the end (CREDIT and REATTACHED do not count), the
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
passive viewer takes control only if there is no leader and one of these holds:
the terminal has no explicit or previously claimed size, it already matches the
viewer's grid, or the leader closed its stream or ended and no other viewer but
observers is attached. After a crash of core or a lost line the leader may come back.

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
terminal record: exited, killed, server_stop, ...). When its machine is paused,
it is `{"reason":"disconnected"}`; the program runs on.

### Typing across a restart

A viewer that must lose no key gives `terminal.attach` an `input_id`: a random name of 1 to 64 characters, its
own, and the same whenever it comes back. `input_received` in the answer is how many bytes of its DATA the
program got so far. The viewer keeps two things:
the bytes it sent that are not confirmed, and `count`, what the program has of those before them. `count`
starts as `input_received`.

- Core sends CREDIT on the stream for the DATA it passed on to the program. Let go of that many bytes, and add
  them to `count`.
- When the connection ends, attach again with the same `input_id`. R is the new `input_received`.
- For a terminal on another machine, only the line there may be cut. Core then sends REATTACHED once it is
  back: a u32 LE number and R as u64 LE. Answer with the same frame. Core drops what comes before that answer.
- In both cases, if the `pid` of the terminal is the same, let go of the first R - `count` bytes (none if that
  is negative), set `count` to R, and send the rest once. If it is another program, drop all of it and set `count` to R.
- An attach with the same `input_id` closes the older stream, so nothing can still arrive from it.
- AUTOMATIC_INPUT is not counted. Never send it again.

So nothing is lost or comes twice, also when several machines are in between, when lines drop again and
again, and when core is killed. The holder counts what each viewer typed, and has read what a killed core left
before the next one asks. What core holds back while an agent's message goes in is confirmed when it follows.

When another program runs in the terminal once a line is back, core closes the stream in place of REATTACHED.

## Run options

Without `cwd`, a program starts in core's folder. With `on`, it starts in the
home folder of that machine, and a relative `cwd` begins there. The home folder
is `HOME`, on Windows `USERPROFILE`, else the one of the account. If there is
none, the call fails with `unavailable`.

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

Labels are the clients' own: core keeps them and passes them on. It reads those that say where a
terminal is and what a person called it, to work out its [names](#names). Three of them, `apollo.name`,
`apollo.given-pane` and `apollo.given-space`, also [name the terminal in its log](Usage#logs). Set them
with `terminal.run` or `terminal.label`, and again when one changes.

## Names

Every record of a terminal has `names`: what to call the agent in it, its tab and its workspace. [Usage](Usage#names) has the rules.

```json
{"names":{"agent":"Shop · api #2","short":"api #2","given":false,"tab":"api #2","workspace":"Shop","folder":"api","cwd":"/src/api/lib"}}
```

- `agent` is the whole name. `short` is the same without the workspace, for a place that shows the workspace anyway.
- `given` is true when a person gave the name.
- `tab` and `workspace` are there only for a terminal in a pane, which has the label `apollo.order`.
- `folder` is the name of the checkout, `cwd` the folder it is in now. The record's own `cwd` stays the one it started in.
- When one of them changes, a `names` event follows the event that caused it. Core works them out also when no client is open, and those of another machine come from the core there.
- They are for people. A name can change, and two terminals can have the same: calls take the address. A title can be private, so don't log them.
- `terminal.send` answers with `terminal` and `name`. `terminal.wait` has `name` for each terminal, and `from_name` beside `from`.
- An error about a terminal begins with its name and its address: `Fix login (t7) has finished`.

## Exact input, clear, and styled reads

`terminal.write {terminal, data}` gives the program exactly these bytes: base64,
at most 1 MiB. There is no paste, no Enter and no translation. It keeps its place
among `terminal.send`, `terminal.keys` and viewers' typing. It waits for another
delivery to end, but not for a person's draft or for quiet. It is no viewer: size,
colors and leadership stay. It answers `{written, turn}` once core has passed the bytes on.

Give `steps` in place of `data` for input that must go in as one piece, like a paste, a pause and Enter:

```
{"terminal":"t7","steps":[{"data":"aGVsbG8="},{"pause_ms":200},{"data":"DQ=="}],"if_front":4242,"if_not_blocked":true}
```

- A step has `data`, which isn't empty, or `pause_ms`. There are 1 to 16 steps, with at most 1 MiB and 2 seconds of pauses together.
  Core checks all of them before it types the first one.
- No other typing goes in between. Agents wait, and what people type in a viewer is held and goes in after the last step.
  Once begun, the steps go on when the caller leaves.
- As during a `terminal.send`, a change of focus and core's own answers to the program can still come between steps.
- `if_front: <pid>`: only while this process is in front: the `pid` in the terminal's `foreground`, or another process of its group.
  `if_not_blocked: true`: not while the status is `blocked`. Both also work with `data`.
  `terminal.send` takes `if_front` too, and refuses without typing anything.
- A program like `cat` or `read` gets whole lines, which the system collects: at most 1023 bytes each on macOS, 4095 on Linux.
  `terminal.write` and `terminal.send` refuse a longer line for it (`refused`) and type nothing: its end would be lost.
  Shells and agents read every key themselves and have no such limit.
- Core looks at the conditions right before each step, also before a pause. When one fails, or core can't tell
  what is in front, the call fails with `refused` and the rest stays out. So it does, also without conditions,
  when a kept terminal gets a new program meanwhile.
- `data.steps` in the error is the number of steps that went in, pauses too. `finished` and `unavailable`
  have it as well when the program or its holder went away. An `unavailable` without it, from a machine
  whose line broke, means that nobody knows.
- `turn` is the terminal's turn right before the first byte. `terminal.wait {terminal, after_turn: <turn>}`
  ends when a later turn has ended, also if that was before the wait, or when the program exits. No other
  change of the status ends it: a program that is `blocked` before it starts to work keeps it waiting.

`terminal.clear {terminal}` drops the scrollback and the main screen, except the line
with the cursor. That line moves to the top, with all the rows it wraps over. The program isn't told.
Every viewer gets a repaint that also empties its own scrollback (`CSI 3J`). On the
alternate screen, or in origin mode (`CSI ?6h`), nothing changes and the answer is
`{"cleared": false}`. Rows of the line that are in the scrollback already go with it. Core never cuts
a sequence of the program in two: if one stays unfinished for a second, the
call fails with `unavailable`. Cleared text doesn't come back: not
after a planned restart, a power loss, or a crash of core. After a crash the screen is rebuilt from
what the program printed since the clear, so the line with the cursor is missing until the program draws it again.
On Windows, and where the file system can't be told to write folders at once, a power loss right after the clear can still bring the text back.

`terminal.read` with `"format": "ansi"` returns the same lines with styles (SGR) and
links (OSC 8), and no other sequences. Every line ends its own styles and links, so you
can cut out one line. Colored space at the end of a line stays. A full-screen program's history
is read by scrolling, which keeps no styles: then `how` is `stitched_text` and the text is plain.

A line the terminal wrapped is one line, and `lines` counts such lines. With `rows: true`
you get the rows as they are on the screen, and `lines` counts rows. Most full-screen programs
wrap their text themselves. Core can't tell which of their rows belong together, so it never joins them.

`scroll` says when core may turn the mouse wheel in a full-screen program to read its history:

| `scroll` | Core scrolls |
| --- | --- |
| `auto` | unless the program reports `working`, `blocked` or `error` (the default) |
| `never` | never: you get the screen, with `complete: false` |
| `idle` | only while it reports `idle` or `done` |

With `idle`, core stops when the state changes and puts the view back. You get the screen, with
`complete: false` and the new state in `why`. It is `changed` if the program was idle again by then,
and `no_status` if it reports no state.

## Writing files

`file.write {path, data, on?, cwd?}` puts a whole file in place, whatever was there.
Say what you expect when somebody else may write the same file, as with the settings of an agent:

- `create: true` writes only when nothing is there yet.
- `replaces`, the whole old content in base64, writes only when the file still is exactly that.

Else the call fails with `conflict` and nothing is written: read the file again and make your change on what is there now.
Of two callers that ask one core at the same time, only one gets through. A program that writes the file
itself in the very moment between core's look and the swap is not seen.

`file.edit` needs none of this: it looks for each `old` in the file as it is when it writes.

## Folders and paths

`file.list {path, on?, cwd?, limit?}` says what is in a folder, and
`file.stat {path, on?, cwd?}` what one path is. Both only look. A relative path
starts at `cwd`, as in the other `file` calls. In these two, `~` and `~/...` are
the home folder of the machine that is asked. In `~name` nothing is replaced.

```
{"path":"/srv/app","entries":[{"name":"src","kind":"folder","size":4096,"modified_ms":1767000000000},{"name":"now","kind":"link","size":3,"modified_ms":1767000000000,"to":"src","to_kind":"folder"}],"truncated":false}
{"path":"/srv/app/nope","exists":false}
```

- `kind` is `file`, `folder`, `link` or `other`. `size` and `modified_ms` are
  those of the path itself, also for a link. What core can't find out is left out.
- A link has `to`, as it is written there, and `to_kind`: `file`, `folder`,
  `other`, `missing`, or `unknown` when core may not look or links go in a circle.
  `to` is left out when it is no valid text.
- Folders come first, then the names in the order of their Unicode code points.
  A link to a folder counts as a link.
- `limit` is 1 to 10,000, by default 1000. A list also ends at 8 MB of JSON.
  `truncated` says that there is more. You always get the first entries.
- `unreadable: true` marks a name that is no valid text. U+FFFD stands for what
  can't be shown, so don't use the name as a path.
- The system is asked for the path as you gave it: `b.txt/.` isn't there when
  `b.txt` is a file. The answer's `path` has no `.` and no `/` at its end.
- On Windows, `C:work` (a drive without `\`) is `invalid_params`, also for the
  other `file` calls and as `cwd` of a run from another machine.
- A path that isn't there is `exists: false`. For `file.list` it is `not_found`,
  and a file is `invalid_params`. Not being allowed to look is `denied`.
- A call fails with `unavailable` after 10 seconds, as on a network drive that is
  gone. Four of these calls run at once. A stuck one keeps its place until the
  system lets go of it, and others wait for a place within their 10 seconds.
- `on` takes a machine that this core added, not one behind it (`box/vps`).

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
| `lost` | `{reason, exit_code, signal, finished_ms: null, waiting}` | kept terminal remains `live`; set these, clear `pid`, `progress` and `agent`, and drop `foreground` |
| `waiting` | `{waiting, missing_folder?}`: false when `terminal.recover` began, true when it failed or when the terminal waits from now on | set both |
| `restarted` | the whole `Terminal` record | replace it; reattach to the new shell |
| `keep` | `{keep, recovery, waiting, die_with_parent}` | set all four |
| `finished` | `{reason, exit_code, signal, finished_ms, waiting: false}` | set `state: "finished"` and these, clear `progress` and `agent`, and drop `foreground`; status is cleared just before (a `status` event) |
| `removed` | `{}` | drop it |
| `status` | `{status, records, reported, status_ms, status_by}`: the root status (null when cleared), every record by key, whether it ever reported, when the effective state last changed (epoch ms, or null), and who reported the root status (`terminal`, a source, or null) | replace all five |
| `suspended` | `{suspended}`: whether the program whose status this is stands [stopped behind the shell](#status) | set `suspended` |
| `progress` | `{state, percent?, raw}`: how far its program says it is, see [Progress](#progress) | set `progress`; to null when `raw` is empty |
| `turn` | `{turn, state}`: the turn counter after a turn ended, and the word it ended on | set `turn` |
| `title` | `{title}` | set `title` |
| `names` | `{agent, short, given, tab?, workspace?, folder, cwd}`: what it is called now, see [Names](#names) | replace `names` |
| `labels` | `{labels}`: all labels now; plus `record` (the whole `Terminal`) when it newly matches your filter | replace `labels`; with `record`, add it; with a label filter, a terminal that no longer matches leaves your view (you still get this event) |
| `size` | `{cols, rows}` | set both |
| `machine` | only with `machines: true`: the machine's whole record, or `{name, id, removed: true}` | replace or add it by `id`, or drop it |
| `foreground` | `{pid, name, argv, cwd}`, or null: what runs in it now (the foreground process group's leader) and its folder; read about twice a second | set `foreground` |
| `agent` | `{kind, pid, started_ms, group, conversation}`, or null: the agent that has the terminal, one of those in [Agents](Agents). `group` is left out on Windows; `conversation` is null until its hook told it. Null as soon as something else is in front, and then sent before `foreground` | set `agent` |
| `effect` | what the program did to the person's machine, only with `effects: true`, see [Effects](#effects) | nothing: no record changes |

On Linux, if the core can identify the process but is denied access to its
working directory, it uses the terminal's latest OSC 7 directory report if it
names an absolute path on this machine. This is a hint from the terminal;
the OS directory takes precedence whenever it can be read.

Terminals on machines this core added are in the same stream, addressed as
seen from here (`rohan/t7`), in the same order and filters (`terminal`,
`children_of`, labels). When a machine's line comes back, its terminals that
changed meanwhile arrive as `created` again (replace the record) and those
that went as `removed`; forgetting the machine or pausing it removes its terminals.

`run --keep` or `terminal.keep {terminal, keep: true}` keeps a lost terminal live
without a program until it can come back in its last observed folder (then its
start folder, then home): with its resume command (reported by its program
through OSC 7577, or set with `terminal.resume`), or else with this machine's shell. The original command is never
re-run. Loss closes existing attach streams with its reason; wait for
`restarted` and attach again. An exit with a code and explicit kill stay final.
One exception: when the system ends everything, a shell that catches the hangup, as
zsh does, exits with an error before core is told. While core knows of the shutdown,
such a terminal is lost (`host_shutdown`) and comes back at the next start, however
long core itself runs on. On Linux, core asks systemd when a kept terminal ends with an
error or by a signal: is the system shutting down, or the user's manager that core
runs under? This makes the `finished` or `lost` event a little later, by a second at
most. Exit code 0 stays final there. Windows and macOS tell core by themselves.
Where core knows of no shutdown, a clock decides: if core gets SIGTERM within 5
seconds after a kept terminal exited with an error, that terminal is lost too.
Death by signal without an exit code is loss (`signaled`) for kept terminals;
non-kept behavior is unchanged. Windows reports no signals, so `signaled` never
fires there: native termination normally reports an exit code. A replacement
killed by a shutdown signal is lost again instead of closing its record.
Repeated failures back off by 1.5, 3, 6, 12, 30, then 60 seconds forever; a
program that lived at least 10 seconds resets the delay. Recovery
runs on every OS after a grace delay, but not while the core stops/restarts
or the system is known to shut down. During recovery, send/keys/interrupt/attach
return `unavailable`: "lost, waiting for its new shell"; retry after `restarted`.
Server stop parks kept terminals; the next core start brings them back the same way.
A client can decide about all of this instead: see [recovery by hand](#recovery-by-hand).
Waits end on `lost` as on `finished`: they follow the program, not the kept record.

`terminal.resume {terminal, argv, cwd?, how?, pid?, key?}` sets the resume command from
outside, for an agent whose hook or client knows what to start again. It returns
the terminal's record, which does not show the command. Nothing starts now.

- `argv` is the program and its arguments, run as given. `null` forgets the
  command, also one the program reported. With `pid` it does so only while that process still
  runs in the terminal, else `invalid_params`: the next agent there may have set its own by then.
- `how: "shell"` (the default) starts a shell that runs it, so the shell is there
  when it ends. `"direct"` starts the program itself: the terminal finishes with it.
- With `pid`, a process in that terminal, the command is forgotten 2 seconds after
  that process ends, or at once when another program is in front by then. So an agent that was closed is not
  started again, nor the next one with its options.
- With `key`, 1 to 256 bytes in the client's own words like `claude/<conversation>`, it is the only command
  with that key: the terminal that had one with it loses it in the same step. So one conversation comes back once.
- Without `cwd`, it starts where `pid` ran, or else in the terminal's last folder.
  If that folder is gone at recovery, no other program takes its place: the terminal waits with its
  screen and its command, and its record has `waiting: true` and `missing_folder`. Core starts the
  command as soon as the folder is back. `terminal.recover` with `cwd` or `argv` starts it before that.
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

### Effects

A bell, a notification and a clipboard write are in the raw stream, so only a viewer of the
terminal notices them, and two viewers notice them twice. With `effects: true`,
`events.subscribe` also tells them as events, whether or not anybody is attached:

```
{"jsonrpc":"2.0","method":"event","params":{"seq":45,"type":"effect","terminal":"t7","data":{"kind":"bell"}}}
```

| `data` | the program printed |
|---|---|
| `{kind: "bell"}` | BEL |
| `{kind: "notify", title?, body}` | OSC 9 with text, or OSC 777 |
| `{kind: "clipboard", data}` | OSC 52 that writes the clipboard; `data` is base64 of at most 1 MiB |
| `{kind: "clipboard", too_big: true}` | the same with more than that |

- One effect is one event with one `seq`, the same for every subscriber. It is in its place among
  the terminal's other events: it comes after what the program printed before it. Of output that core reads
  at once, `title` and `progress` come after every `status`, and so does an effect printed after one of them.
  With a title before and after a bell, the bell comes after both.
- Clients decide which of them acts. Core shows nothing and has no clipboard of its own.
- Effects are only live. They are never in a snapshot, never sent again after `missed`, and never
  told for output that core reads again after a planned restart or a crash.
- Core tells at most 10 effects a second for each terminal, and drops the rest.
- `effects` adds to what you hear and narrows nothing. The filters for terminals apply to it;
  naming only documents or topics does not turn it off.
- Effects of [other machines](Machines) come too. A machine sends them only while a client here asks,
  for the terminals it named, if it named any. The limit counts for them too,
  and core drops what is no effect of these kinds and sizes.
- What viewers get stays the same: the raw stream still has all of it.
- Not told: progress (OSC 9;4), Kitty notifications (OSC 99), which Ghostty's terminal library
  doesn't report, a question for the clipboard, a write to the X selection, and one that empties
  the clipboard. Neither is a bell that rings while `terminal.read` scrolls a full-screen program.

A clipboard can hold a secret. Every client that subscribes with `effects: true` sees what is copied.

From a shell: `apc events --effects`.


## Recovery by hand

A client that restores terminals by its own rules takes over from core:

- `terminal.run` with `keep: true, recovery: "manual"`, or for a running one
  `terminal.keep {terminal, recovery: "manual"}`. The default is `"auto"`: core
  starts the terminal again by itself, as [above](#events).
- After any loss after which `auto` would start it again, a `manual` terminal
  waits. Its record has `waiting: true`, no `pid`, and still its name, labels,
  screen and resume command. No process belongs to it. It waits on after a restart
  of core. Nothing but `terminal.recover` starts it.
- While it waits, `terminal.read` shows its last screen. `complete` is false when
  that was saved while the program ran, as after a power loss: the end may be missing.
  Send, keys, attach and the like answer `unavailable`: "waits for terminal.recover". A wait ends at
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

- When `cwd` isn't there, or without `cwd` and `argv` the folder of the resume command, it fails with
  `spawn_failed` and `data.cause: "no_folder"`.
  After that and every other `spawn_failed` the terminal waits on, unchanged.
- One at a time: a call for a terminal that has a program, is being started, or
  is started by core is `refused`, and so is one during which another call started it,
  even if that program has ended again. Two calls never start two programs. If a crash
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
`refused` and none is touched. One that had lost its program already is parked too.
The terminals of one call are on one machine. If core
crashes meanwhile, the next one finishes the job. On Windows a program isn't asked:
it is ended at once, as with `server.stop`.

`terminal.keep {terminal, outlive_parent: true}` lets a running terminal go on when
the program of its parent ends, also when that parent is on another machine.
`false` ties it to its parent again. This says nothing about `keep` and `recovery`,
and those say nothing about it: what a call leaves out stays as it was.
`die_with_parent` in the record shows it. A parent that has ended already ends
nothing any more. A terminal that is being ended with its parent already can't be
saved: `refused`.

A `manual` terminal keeps its resume command through a park and a `server.stop`,
also when its program clears it because it is asked to end.

All of this works for `box/t7`.

## Machines

`machine.list` gives a record for each machine: what `machine.add` saved, how its line is
(`state`, `since_ms`, `why`), and for a device of your network its access.

`facts` says what a client must know to use the machine from elsewhere: `os`, `arch`, `user`, `home`,
`shell` (what a terminal without a program starts) and `config_home`. They are as of the last connection.
`hello` and `server.status` give the same for the core you talk to.

`events.subscribe {machines: true}` follows them. The snapshot, and the one in `missed`,
get `machines`, the same records as `machine.list`. Then a `machine` event comes for each
machine that is added, changed in any field, or removed. It has no `terminal`. This adds to
what else you subscribe to and narrows nothing.

`machine.disconnect {machine}` pauses a machine: core closes its line there and does not dial it,
also after a restart. `machine.connect` ends the pause and dials.

- The record stays, with the state `disconnected`. It can be renamed and removed.
- Its terminals leave with `removed` events. Viewers get CLOSE with `{"reason":"disconnected"}`.
  Calls that wait for it, and later ones, fail with `unavailable`. Programs there keep running.
- A network device stays a member with its keys and access. A line it opened to this core is
  its own and stays.
- A pause that can't be saved is an error, and nothing changes.

`machine.update {machine}` copies this core's apc to an SSH machine, restarts core there, and
answers `{machine, version}` once that core has said hello with this version. Programs there keep running.

- Meanwhile the record has `updating`: `checking`, `downloading` (only for another OS or CPU),
  `copying` with `percent`, then `restarting`. It is gone when the call ends, also after an error.
- It goes on when the caller leaves. A second update to the same target fails with `busy`.
- It asks nobody: `needs_login` means a person must log in first.
- A copy over a line that breaks goes on where it stopped. A try ends after 60 seconds without a
  byte. The copy is given up after 5 tries in a row that brought nothing, or after an hour.
  To Windows it goes in one piece.
- The copy is checked there before it is used: by its SHA-256, or by `cksum` where nothing makes one.
- `refused`: another program is called apc there or took its place meanwhile, the version there is newer, the machine is
  paused, or apc here was replaced since core started (run `apc server restart` first).
- `unavailable`: apc was replaced there, but its core did not come back. The message says why.

Only this core's own clients can update, pause or unpause a machine, or follow machines. A core that
dialed in, or a device of your network, gets `denied`.

`network.status` has `login_configured`, with and without a network: whether `cloud_url` is set in this core's
config, so that `network.login.start` works without an address. It doesn't say which address, and nothing is
asked there. False also when the config can't be read.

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
  one program in front: the newest that the shell started, past other shells and `cmd /c` that only start it.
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
  `used` is false when the agent took no connection: core tries it again when it
  chooses the next time.
- The newest agent that is there is used. When its connection ends, the next
  newest is, then the agent core was started with. When none is left, `path`
  is gone.
- Core chooses when an agent is registered, when the one in use ends, and when
  a program starts. No program and no answer waits for the rest: just after that,
  and every 30 seconds, core looks whether the agent hangs up within a second, as
  a forwarded one does when nothing is behind it any more. Then it uses the next
  one that doesn't. If all do, the newest stays in use: it may come back.
- On Windows, and when others can enter the folder of core's socket, it answers
  `unavailable`.

See [machines](Machines#use-your-ssh-keys-there) and [security](Security#forwarded-ssh-agent).

## Documents

`doc.get {name, on?}` reads opaque JSON and its version. An unwritten name
returns `{value: null, version: 0}`. `doc.set {name, value, version, on?}`
writes only if the version matches, returning the new version. A stale write
fails with kind `conflict` and the current version in its message; read again
before retrying. Writing null deletes the value but retains the version, so
an old writer cannot recreate it unnoticed. Both answers, and `hello`, have `now_ms`, the clock of the core that keeps the
document: use it for times in a document, since the clocks of two machines differ.

`doc.list {prefix?, on?}` returns `{docs: [{name, version}]}`: the documents whose
name starts with `prefix`, sorted, without deleted ones.

A name is 1 to 128 of `a-z 0-9 - _ .` and starts with a letter or digit. Each value is limited to 1 MiB of
serialized JSON. Documents persist atomically in `docs.json` in core state,
survive restart and handover, and disappear when that state is wiped. Core
never interprets their contents. These methods are API-only, with no CLI verb.

Each save first writes the documents before the change to `docs.json.bak`. If that fails, the save fails. Before the first save, and after a loss, there is nothing to keep. When core starts, it reads the
documents back, and `documents` in `server.status` says how that went. When it isn't `ok`,
`documents_why` has the reason, for a person.

| `documents` | what happened | what you find |
|---|---|---|
| `ok` | the file was good, or nothing was ever saved | the documents as saved |
| `recovered` | the file was broken or gone, and the backup was good | the documents before the last change |
| `lost` | the file was broken, and so was the backup, or there was none | no documents |
| `unreadable` | a file is there, but reading it failed, for example without access | nothing until it can be read |

- A broken file is never deleted. It is put aside as `docs.json.bad`, a broken backup as
  `docs.json.bak.bad`, and `documents_why` names them. A later broken file takes their place.
- A backup that is used becomes `docs.json` again at once.
- `recovered` and `lost` stay until core starts again after a document was saved.
- They tell of this core's own documents. Those of another machine are in its own `server.status`, there.
- While they are `unreadable`, `doc.get`, `doc.list` and `doc.set`, also of an ephemeral document, fail with
  `unavailable`, and core changes no file. It looks again at each of these calls and at
  `server.status`. Once it can read them, document subscribers get `missed`.
- A save also fails with `unavailable` when `docs.json` can't be read any more while core runs.
- `doc.get` answers version 0 for a name that isn't there, also after documents were lost.
  So read `documents` before you take that for a first start.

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
`done`, `blocked`, `error`, ...), or its hook through `terminal.report`, stored as reported. For an [agent](Agents#which-agent-runs)
that does neither, core reads the screen and adds a weak report of its own; `status_by` is
`apollo.core-screen` then, and `reported` stays false. Other programs that do neither have no status.

When the shell is in front again, its program is over and the status goes. It also goes when the
program is gone and another one follows at once (`agent; make`). But a
program that was only suspended (Ctrl+Z) keeps its status, its records and its
resume command, and the terminal's record has `suspended: true`. That ends:

- when it is in front again (`fg`): the status is as before;
- when it ends or runs on in the background: the status goes;
- when another program in front reports a status: that one replaces it. Core knows
  one program: when the new one ends, there is no status, also if the first is still stopped.

A suspended program's status is a memory: the shell reads what is typed now. So, until the program runs again:

- `terminal.send` and `terminal.interrupt` answer `refused` and type nothing. Core looks again
  right before it types.
- When it is suspended, or ends, between a text and its Enter, Enter is not pressed: `refused` says so.
  The text can stand unsent in its input or at the shell's prompt. A holder lost in between is `unavailable`.
- What a person does in the very instant that core types can't be excluded.
- `force` sends anyway, to the shell: without a tag, with `status: null` and `started: false`, and it counts
  as no message to the agent.
- Notes about its children wait. They come when it runs again, also after a planned restart of core.
- A wait for its turn goes on.
- `terminal.keys`, `terminal.write` and what a person types in a viewer go to the shell.

A send to a terminal with a status is for the program in front when the call comes in. It can wait, for a
person's draft for example. If another program or the shell is in front by then, or before the Enter, the
answer is `refused` and nothing more is typed.

A program whose status nobody knows, not even by a [guess](Agents#which-agent-runs), is no agent: sends
reach its shell as always. Windows has
no suspended programs.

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
- `weak: true` is for a guess, like one read off the screen. Core reports such a guess itself, as
  `apollo.core-screen`, for [agents](Agents#which-agent-runs) that say nothing. A weak report changes nothing
  while the record it would replace came from the program or from a report that was not weak.
- `clear` with a `source` removes only the records that source reported last.

When nothing changed, the answer is `applied: false`. The end of the program, or the
shell back in front, forgets sources and `seq` together with the status.

### Progress

A program can say how far it is with OSC 9;4, as a progress bar in the terminal's tab or
in the taskbar. The terminal's `progress` is what it sent last: `{state, percent?, raw}`.

- `state` is `normal`, `error`, `indeterminate`, `paused`, or `none` when the program took
  its progress away (`OSC 9;4;0`).
- `percent` is there for `normal`, `error` and `paused` when the program sent a number from 0 to 100.
- `raw` is what it sent after `9;`, like `4;1;40` or `4;1;-1`: at most 32 plain characters.
- `progress` is null when the program sent nothing or reset the terminal, when it ended, and when
  the shell or another program is in front, also with the program suspended.
- It is not the status. The rules that read the screen of an [agent](Agents#which-agent-runs) can look at
  it; core draws no other conclusion from it. The `progress` in a status report is separate.
- The record is always current. Events come at most five times a second for each terminal, and
  the last value always comes, unless the program ends first. An event for null has `state: "none"` and an empty `raw`.
- A planned restart of core keeps it. After a crash, it is what the output kept by the
  terminal's holder says, or null.
