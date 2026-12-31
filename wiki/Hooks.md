# Hooks

[简体中文](Hooks-zh-CN)

Plugins of Apollo TUI and mods of the Apollo app can run a command when something happens, such as a new tab. Both do it in the same way. This page is the contract between the two and apollo-core. The code for it is the crate `crates/apollo-hooks` in this repository, which both use. Core itself does not. The hooks that coding agents run are another thing: see [Agents](Agents).

## Who runs them

A script runs the hooks, on the computer that the plugins are on. That computer needs only `apollo-core`. The script runs in a terminal of core that is called `apollo-hooks`. No client shows that terminal. So hooks run with a window and without one, on this computer and on another machine.

A hook hears of its own computer only: of the core on which its plugin is. The document `apollo.hooks` and the layout are those of that core.

There is one such terminal for each session. It runs the hooks of all clients. It is there while some client has a hook, and it goes with the last one. Core starts it again after a loss. When the script died twice in ten seconds, core starts a shell in its place. The next client that connects sees that and starts the script again.

While the folder of a plugin is away, for example because its disk is, its hooks hear nothing. They go on when it is there again. What happened meanwhile is not told later.

A hook runs once for an event, however many clients there are. When the script dies in between, the hook runs after it is back. When the hook had begun already, it goes on without the script and does not run again.

## In the manifest

A client reads hooks from `apollo-plugin.toml` in the folder of the plugin. Other parts of the file belong to the client.

```toml
id = "example.notes"
platforms = ["macos", "linux"]

[[startup]]
command = ["./begin.sh"]

[[events]]
on = "tab.created"
platforms = ["macos"]
command = ["sh", "-c", "echo $APOLLO_TAB_ID"]
```

| Field | Meaning |
| --- | --- |
| `id` | Letters, digits, `:`, `.`, `_` and `-`, at most 120. Without it, the name of the folder is the id |
| `platforms` | `macos`, `linux` and `windows`. Without it, everywhere. A hook can have its own |
| `startup` | Runs once when a session begins |
| `events` | Runs when `on` happens |
| `command` | A program and its arguments. It starts in the folder of the plugin. No shell reads it. On Windows a name without a folder is looked for in the folder of the plugin first, then in `PATH` |

A session begins when core starts and no program from before runs in its terminals: after the computer started, or after `apc server stop`, which ends all programs before the next core can start. A restart of core that keeps the programs is no beginning. Opening a window is none either. The start hooks of a client run when it comes to the session for the first time. Hooks that still wait when all programs end with core are lost. When core dies and its programs live on, they run after it is back.

When core dies while it stops, its last programs can still be ending when the next core is there. If the last of them ends within ten seconds after that core started, the session begins then. Other hooks do not wait for that.

An error names the file and the field, for example `events[0].command: it is missing`. A hook for an event that nobody knows is left out, and that is no error, as a newer version can have it.

## What a hook gets

| Variable | Value |
| --- | --- |
| `APOLLO_PLUGIN_ID` | The id of the plugin |
| `APOLLO_PLUGIN_ROOT` | Its folder |
| `APOLLO_PLUGIN_CONFIG_DIR`, `APOLLO_PLUGIN_STATE_DIR` | The folders for its settings and its state. They are there when the hook runs |
| `APOLLO_PLUGIN_EVENT` | The event, or `startup` |
| `APOLLO_PLUGIN_EVENT_JSON` | The event with its data. Not for `startup` |
| `APOLLO_PLUGIN_CONTEXT_JSON` | The workspace, tab and pane that it is about, with names and folders |
| `APOLLO_WORKSPACE_ID`, `APOLLO_TAB_ID`, `APOLLO_PANE_ID` | The same ids, each when there is one |
| `APC_TERMINAL_ID` | The terminal of that pane |
| `APOLLO_BIN_PATH` | The program of Apollo TUI. On a computer without it, a stand-in that says so and ends with 127 |
| `APOLLO_ENV` | `1` |

It also has the variables that core gives a program, with the `PATH` of a login shell.

At most 32 commands of plugins run at once in a session. One more is only noted. Each output is kept up to 64 KB, the beginning of it. The last 200 runs of each plugin stay in the list, for 30 days. Older ones go after every sixteenth command.

When a hook gets more than its system allows, it does not run. The list says so and why, and does not count it as a fault of the hook. All other hooks run. On Linux each variable has at most 131,071 bytes, with its name. On macOS all variables and arguments have at most 1 MB together. On Windows each variable has at most 32,766 characters.

## Events

`examples/events.json` in the crate has one of each, with its data.

| Told by | Events |
| --- | --- |
| The client that did it | `workspace.created`, `workspace.updated`, `workspace.closed`, `workspace.renamed`, `workspace.moved`, `workspace.reordered`, `workspace.focused`, `worktree.created`, `worktree.opened`, `worktree.removed`, `tab.created`, `tab.closed`, `tab.renamed`, `tab.moved`, `tab.focused`, `pane.created`, `pane.closed`, `pane.focused`, `pane.moved` |
| The script, which hears it from core | `pane.exited`, `pane.agent_detected`, `pane.agent_status_changed` |

A pane that a person closed did not exit: that is `pane.closed`. The script takes the ids and the state of an agent from the labels that [Layout](Layout) and [Agents](Agents) describe.

In the data, only `type` and the ids are sure. A client adds what it knows, such as the whole record of a new tab.

## The two documents

Both are only in the memory of core. Clients write `apollo.hooks`:

| Part | Content |
| --- | --- |
| `wants` | The events that some hook is for. A client notes nothing else. Without it, a client notes all |
| `began` | The clients that were there without a hook. For them the session began, so start hooks that they get later wait for the next one |
| `waiting` | What happened, by an id that is in the order of time. Each has `event`, and can have `context` and `layout` |
| `shown` | How clients show the agent of a terminal, such as its `title`. It goes into the data of `pane.agent_status_changed` |

`layout` is the version that `apollo.layout` gets with the change. A client notes the event before it writes the layout. It removes `layout` when the change is written, and the whole event when it is not. The hooks run when `layout` is gone. When a client dies in between, they run after ten seconds or a little later if the layout has that version.

Only the script writes `apollo.hooks.told`:

| Part | Content |
| --- | --- |
| `started`, `session`, `begun` | The session began, its id, and the clients whose start hooks are in `waiting` or ran. While the last programs from before can still end, `started` is false, and so is `begun` of each client that waits for it |
| `agents` | What hooks heard about the agent of each terminal |
| `panes` | The pane of each terminal whose program runs. It is empty when hooks just heard of the end |
| `waiting` | What the script found out and has not told yet. After a crash of core also what clients had noted before it |
| `over` | The ids of `apollo.hooks` whose hooks were started. The next client that writes there removes them |

## The hooks of a client

Each client has a file with its hooks, `sessions/<session>/tables/<client>` in the folder `apollo.hooks`. That folder is in `XDG_STATE_HOME` when that is a whole path. Else it is in `~/.local/state`, and on Windows in `%LOCALAPPDATA%`. A client changes only its own file, and only when it is as it was read.

Two clients can have the same plugin. Then the file that was written last counts for it, and the list of hooks says so.

The terminal has the label `apollo.hooks` with the version of the script, and `apollo.hooks.<client>` with a sum of the file of each client. So a client sees in the record of the terminal that all is as it should be. When core just started the terminal again, it does not say for a moment what runs there, which can be a shell. A client waits until it does. A newer script stays when an older client comes.

The hooks of a client stay when a person removes the client. To end them by hand, delete its file in `tables`, in each session. When it was the only one, the script waits without hooks. `apc kill apollo-hooks` ends it.
