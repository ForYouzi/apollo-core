# Layout

[简体中文](Layout-zh-CN)

Apollo TUI and the Apollo app show the same workspaces, tabs and splits when they use the same apollo-core. Close one, open the other, and go on. This page is the contract between the two. The code for it is the crate `crates/apollo-layout` in this repository, which both use. Core itself does not. The files in its folder `examples` show what a change or a repair makes of a layout.

## Where it is

The layout is the document `apollo.layout` in apollo-core. Each machine has one, in its own core, so everybody who looks at a machine sees the same. Core keeps the document with a version, tells every client about a new one, and does not read it.

| Shared, in the document | Private, in each window |
| --- | --- |
| Workspaces: order, name, folder, worktree | Which workspace, tab and pane is in front |
| Tabs: order, name | Zoom, scroll position, selection |
| Splits: the tree, its order and ratios | Sidebar, theme, colors |
| Panes: program, name, number, folder | How small a pane is drawn |
| Agents without a pane | |

The place of each pane is the same everywhere. Its size can differ a little, as a window draws with its own smallest size. A client does not write only because its own rounding differs.

## Format

| Part | Fields |
| --- | --- |
| Layout | `schema`, `next_ws`, `workspaces`, `detached`, `moved`, `pending`, `closing`, `ended`, `writes`, `regrouped` |
| Workspace | `id`, `name`, `cwd`, `worktree`, `group`, `next_tab`, `next_pane`, `tabs`, `asked_for` |
| Tab | `id`, `name`, `automatic`, `root`, `layout`, `panes`, `asked_for` |
| Split | `split` (`right` or `down`), `ratio`, `first`, `second` |
| Pane | `terminal`, `number`, `label`, `cwd`, `argv`, `resume`, `plugin`, `right_click`, `app`, `shown` |
| Agent without a pane | The fields of its pane but `number`, and `pane`, `workspace`, `tab_name`, `since_ms` |

- An id is `w1` for a workspace, `w1:t2` for a tab and `w1:p3` for a pane. The document counts them, and none is used twice. A pane that moves to another workspace gets a new id. `moved` finds it by the old one.
- `ratio` is the part of the first side, from 0.001 to 0.999, with up to six digits. More than two panes in a row are splits inside splits.
- `number` is the smallest free one in the workspace. A pane keeps it until it closes or leaves the workspace. The number is in its default name, `<folder> #<number>`.
- An empty name, `null` and no name mean the same: a client shows the [name that core works out](Usage#names). Where no terminal is, it shows one of its own. `automatic` says that a client named the tab after what it started. A name given by a person ends that.
- A pane without a `terminal` has `app`: something that only one client can show. The other one keeps it, does not show it, and gives its place to the neighbour. A tab with only such panes is not listed there. One with `app.shows` is for both: see [Programs of several machines in one tab](#programs-of-several-machines-in-one-tab).
- Every part keeps fields that a client does not know. `app` on a split or on a pane in the tree is for how one client draws that part. A pane that moves or trades places takes along what is on it in the tree.
- `writes` has a mark for each of the last 32 writes, newest last: a random text of 16 hex digits. Whoever writes adds one, also a repair. When the answer to a write is lost, the client reads the layout. If its mark is there, the change is done, whoever wrote after it. If not, the client applies the change again, except for a close: that one it never sends again. A client leaves entries of another form as they are. Not every client adds marks.
- Times are those of the core that has the document.
- A client that reads a higher `schema` than it knows never writes.

## Changes

A change is an intent, such as "close this pane" or "move this tab to place 2". The client reads the document, applies the intent, and writes with the version that it read. When somebody else wrote meanwhile, it reads again and applies the same intent again. The names for the other parts of a workspace, and what a client tidies, are the exceptions: it works them out again from what it reads. The last action wins. No action needs a lock.

A change in one client is in the other within a second, plus the time of the line to the machine. A client reads as soon as core tells it. It does not ask again and again, and it does not wait before it writes. While a border is dragged it writes at most every 100 ms, and once at the end.

## Moving panes and tabs

A pane goes to another tab or workspace, or one step to a side. A whole tab goes into another tab. Programs run on.

**One step** to the left, right, up or down can change the splits. Splits of one direction inside each other are one row or one column, as a person sees it. The pane goes:

1. past the pane beside it. Both keep their size.
2. into the column or row beside it, as the first one there.
3. out of its column or row, and stands beside it on that side.
4. In a row or column of three or more that fills the tab, first together with the one before it. The first one goes with the next. The next step takes it out.

| Before | Step | After |
| --- | --- | --- |
| `A`, `B` side by side | `B` left | `B`, `A` side by side |
| `A`, `B` side by side | `B` down | `A` above `B` |
| `A`, then `B` above `C` | `B` left | `A`, `B`, `C` side by side |
| `A`, then `B` above `C` | `C` down | `A`, `B` side by side, `C` below both |
| `A`, `B`, `C` side by side | `C` down | `A`, then `B` above `C` |
| `A`, `B` side by side | `B` right | The same: it is at the edge |

Except for the first case, the pane gets an even share there, and the others keep their proportions. A row or column that is still there keeps what a client wrote on its outermost split. Several steps reach every arrangement. The step to the other side is not always the way back. Panes that a client does not show count as if they were not there.

**A whole tab** becomes one side of a new split, beside one pane or beside all of the other tab. Its own splits stay. Its name goes, but a tab with one pane gives that one the name that a person gave the tab, unless the pane has a name. In another workspace its panes get new ids. A workspace goes with its last tab.

## One workspace on several machines

A workspace can have parts on several machines. Each part is a workspace in the document of its machine, with its own folder, worktree, tabs and programs. So a program is started, ended and repaired only there. A person sees one workspace.

Parts have the same mark, `group`:

```json
{"id": "g-4be1c09a7d2f6635", "name": "Shop", "named_ms": 1798792527509}
```

`id` is `g-` and 16 random hex digits. Only the same id makes parts one, never a name, a folder or a repository. `name` is the last name that all parts agreed on, and `named_ms` says when it was given. A mark of another form stays in the document and counts as none.

| What a person does | What is written |
| --- | --- |
| Starts something on a machine without a part | The workspace gets a mark if it has none. Then a new workspace with the same mark and name starts there |
| Joins two workspaces | All parts that can be reached get the mark and the name of the first one. Refused when both have a part on the same machine |
| Takes a part out | The mark of that part goes, and its name stays |
| Renames it | Each part that can be reached gets the name and the time in one write |
| Closes it | One close for each part that can be reached. The others stay, and are there again when their machine is |
| Closes the last tab of a part | That part and its mark go. The others stay |

- The order of parts, and so of tabs, is this computer first, then the machines as `machine.list` has them. Within a part it is the order of the document. A workspace stands where its first part stands.
- A mark gets the name that a person gave, also when that happened a moment before. Without one, the name that is shown becomes the given name when a second machine joins.
- `regrouped` has the mark that a workspace got last, by the id of the workspace, or `null` when a person took it out. It counts when a start from before, a program that core gives back, or an older client makes the workspace again with an older mark, and it counts over labels.
- A part that was away gets the newest name later. A new time is later than all that are known, so a wrong clock does no harm. A time that no clock has, from 2^53 on, counts as 0. Of two names with the same time all clients take the same one.
- A part whose `name` is not the one in its mark was renamed by a client that does not know marks. That name counts when it was just read and no newer one was given since. A client remembers the last layout of a machine that is away, but never takes such a name from it.
- A close can have `named`: the programs (`programs`) and the starts (`starts`, by their key in `pending`) that the question to the person named. When something else is there by then, nothing ends, and the client asks again. A close is not sent once more after the line was lost: the client reads, and looks for its mark in `writes`.
- Clients that do not know marks keep them, and show one workspace for each part.

## Programs of several machines in one tab

A tab is in the document of one machine. A program of another machine can be seen in it. It keeps its real pane in the document of its own machine, and with it its name, its labels and its workspace. Two things are written:

- On the real pane: `shown`, with the id of the core that has the tab, the `view`, the workspace of the real pane, and since when. Only this counts.
- In the tab: a pane without a program, with `app.shows`: the id of the core that runs the program, the same `view`, and since when. Nobody sees it before a `shown` names its `view`.

A `view` is a random id for one such pane. The pane keeps it when it moves. A pane with a `view` that is there already is not made again.

```json
{"terminal": "t4", "shown": {"core": "c-91f0", "view": "4be1c09a7d2f6635", "space": "w3", "since_ms": 1798792527509}}
{"app": {"shows": {"core": "c-2ab7", "view": "4be1c09a7d2f6635", "since_ms": 1798792527498}}}
```

| What a person does | What is written, in this order |
| --- | --- |
| Shows a program in a tab of another machine | The pane there, then `shown` |
| Moves it on to another tab | The new pane, then `shown`, then the old pane goes |
| Moves a whole tab | Panes for all its programs with its splits, then `shown` for all of one machine in one write |
| Starts a program there | The pane, then the start, with `shown` in its pane. Without a workspace in it, it gets the one where the program starts |
| Gives it its own place again | `shown` goes, then the pane |
| Closes it | The real pane is closed, then the other one goes |

- So a client can die between any two of them, and each program is seen in one place.
- `shown` is void when no pane there has that `view` for this machine, when the real pane is in another workspace by now, or when another real pane before it names the same `view`. Then the program is seen in its real pane. So a client that does not know this can move, close and repair.
- A real pane that is seen elsewhere is not drawn in its own tab. A tab with nothing else is not listed.
- A client tidies: it takes away a void `shown`, and a pane whose `view` nothing names. It does so only when it finds the same thing in two looks at all documents, the second one after the first was complete, when that entry is older than a minute, and not while the program can still come back. Each of these changes names the `view`, so it does nothing when something else is there by then.
- When the machine of a program is away, its pane stays and says so. When the machine of the tab is away, a client draws the tab as it saw it last, and changes none of its splits. A client that never saw that machine shows the program in its real pane.

## Programs

A program is never ended or lost because a client died in between. This is why some steps are written first.

| Step | Written before | Then |
| --- | --- | --- |
| Start | `pending`: the pane, its place, and who starts it | The program starts with the labels `apollo.pane` and `apollo.op`, then the pane is written |
| Close | The pane is gone, `closing` has its program | The program ends, then its entry goes |
| A program ended by itself | The pane is gone. `ended` has its place if there was an error | Core keeps the terminal for a minute. If it was a shutdown, core gives the program back, and the pane is where it was |

- When a process dies between two steps, the next client that repairs finishes them. It does so at once when it can tell that the process is gone, else after a minute.
- A client repairs when it starts, when its connection comes back, and when it missed something. Two that repair at the same moment do no harm: the second write is refused, and that client then finds nothing left to do. Labels that a program lacks are given again.
- A child agent can lose its pane and run on. Before that write, the client takes the pane labels from it and sets `apollo.sent-back` with the time; after it, that label goes. A repair gives no pane to a program with this label that the layout does not have, and takes all these labels away. If the layout still has it after a minute, only this label goes.
- A pane goes when its program exited or was killed, never because core lost it.
- Closing a pane ends its program. What a person put in the background there goes on.
- A program that somebody started with the label `apollo.space` gets a pane in that workspace, and with `apollo.tab` in that tab. A name that is no id makes a new one, and the next program with this name finds it. With the id of a mark it gets to the part on that machine, or a new one. The client that gives it the pane also keeps it, with `outlive_parent: true`: it no longer ends with the agent that started it.

## Labels

| Label | Meaning |
| --- | --- |
| `apollo.pane` | The pane of the program. Without it, and without a place in the layout, a program belongs to somebody else |
| `apollo.op` | The start that it belongs to |
| `apollo.group` | The mark of its workspace. A helper without a pane has the one of its starter. An agent that loses its pane keeps it |
| `apollo.detached` | An agent that runs without a pane |
| `apollo.by` | Who started it: `app` or `tui` |
| `apollo.tab-id` | The tab of its pane |
| `apollo.pane-number` | The number of its pane |
| `apollo.order` | Its place in the workspace, as `2.1`: the tab, then the pane, in the order of the screen |
| `apollo.given-pane`, `apollo.given-tab`, `apollo.given-space` | The names that a person gave. Without one there is no label. A tab that a client named has none |

The crate gives the labels to change after each write. A program that leaves the layout and goes on loses all of them. A repair gives a workspace that has no `group` its mark back when all its programs have `apollo.group`. It does not do so when one of them was moved there from another workspace, or when a person took the workspace out.
