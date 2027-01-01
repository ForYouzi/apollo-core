# Agents

[简体中文](Agents-zh-CN)

Apollo TUI and the Apollo app know the same coding agents, and say the same about them. This page is the contract between the two, the hooks and apollo-core. The code for it is the crate `crates/apollo-agents` in this repository, which core and both clients use. It reads no file and calls nobody: who uses it gives it what it needs and does what comes out. The files in its folder `examples` show what comes out. Each client can read them in its own tests.

## Agents

An agent has one word, its label. Labels, reports, documents and commands use only this word. Other spellings are read, never written.

| Agent | Label | Hook tells the state | Comes back in its conversation |
| --- | --- | --- | --- |
| Pi | `pi` | yes | yes |
| Claude Code | `claude` | no | yes |
| Codex | `codex` | no | yes |
| Gemini | `gemini` | no hook | no |
| Cursor | `cursor` | no | yes |
| Devin | `devin` | no | yes |
| Antigravity | `agy` | no | yes |
| Cline | `cline` | no hook | no |
| oh-my-pi | `omp` | yes | yes |
| Mastra Code | `mastracode` | yes | yes |
| OpenCode | `opencode` | yes | yes |
| Copilot | `copilot` | no | yes |
| Kimi | `kimi` | yes | yes |
| Kiro | `kiro` | no hook | no |
| Droid | `droid` | no | yes |
| Amp | `amp` | no hook | no |
| Grok | `grok` | no | yes |
| Hermes | `hermes` | no | yes |
| Kilo Code | `kilo` | yes | yes |
| Qoder | `qodercli` | no | yes |
| Qwen Code | `qwen` | no | yes |
| Letta | `letta` | no | yes |
| Maki | `maki` | no hook | no |
| Muse | `muse` | no hook | no |

`examples/agents.json` has the name, the icon, the color and the command of each. An agent that is not in this list keeps its own word.

An agent is installed when one of its `programs` is in `PATH`. Codex, and Hermes on Windows, can also have theirs in the folder of their settings. For Cursor, `agent` counts too. Another program can have this name, so it is only a hint.

## Which agent runs

Core finds the agent of each terminal and says it in the record as `agent`, with an event for each change ([API](API#events)). A client that needs more looks at the processes itself.

The processes of a terminal say which agent it has. Core gives them with `terminal.processes`. The agent is in front, behind a shell or gone. When the list is not whole, nothing is known, and nothing changes. An agent is its process with its start time: a later process with the same number is another agent.

Windows has no process groups, and core names one program in front. A shell or the helper of core can be there only to start the agent. Then the only program that it started counts. A shell that stays when its agent has ended, as with `-NoExit` or `/k`, is no agent.

Before the agent is there, only its starter is in front: the helper of core, a shell with a command such as `cmd /c`, `env` or `npx`. Then nothing is known yet, and core looks again soon.

Cursor is also called `agent`, like many other programs. It counts only when it runs the script of Cursor, from the folder `cursor-agent/versions`.

An agent from npm can run as `node <script>`, with a script that is only called `cli.js` or `index.js`. Then the package after the last `node_modules` in the path says which agent it is. Other scripts of the package, such as `install.cjs`, are no agent. The same list of packages says where the options of the agent begin when it comes back.

Core reads the screen of an agent that says nothing about its state, and reports a guess: weak, from the source `apollo.core-screen`. It starts three seconds after the agent appears. It stops as soon as the agent or its hook says something, when the agent is suspended, and when it ends. A suspended one keeps the state that was read last.

What a screen says is read with rules, one file for each agent. They come with core. A person can replace those of one agent with a file `agents/<label>.toml` beside core's `config.toml`; core reads it again when it changes, and uses its own rules while the file is not valid. Oh-my-pi and Mastra Code have none, because their hooks tell the state.

## Labels

These labels are on the terminal of the agent.

| Label | Value | Written by |
| --- | --- | --- |
| `apollo.conversation` | `<agent>/<id>`, for example `claude/98eb3f24-ff28-46d9-b8ef-923a94959ad1`. Pi and oh-my-pi have the path of a file as id | The hook |
| `apollo.conversation-pid` | The process that has it open | The hook, in the same call |
| `apollo.conversation-folder` | What `CLAUDE_CONFIG_DIR` or `CODEX_HOME` says for this process | The hook, in the same call |
| `apollo.conversation-new` | The process of `apollo.conversation-pid` again, as long as its conversation in Claude Code has no message of the person. Another process there says nothing | The hook, in the same call |
| `apollo.resume` | How this process starts again | The first client that sees the agent |
| `apollo.name` | The name that a person gave the agent | A client, from `apollo.names` |
| `apollo.name-kind` | The agent that the name belongs to | A client, from `apollo.names` |

- `apollo.conversation` and its folder count only while the process of `apollo.conversation-pid` is in the terminal. So an old label never counts for a new agent.
- Core drops an empty label. The label of this process without a folder means the default folder. Without the label of this process, the folder is not known. Then a client that can't read the environment of the process does not write `apollo.resume`.

## Reports

A hook tells the state with `apollo-core report <state> --app <agent> --source apollo.<agent>`. The state is `working`, `idle` or `blocked`. A text for the person comes with `--message=`. Only the agents with "yes" in the list above do this. What the others do is known from their screen, which core reads, and from what the program itself reports.

## Hooks

A hook is a small script or plugin in the folder of the agent. The settings of the agent start it.

- A hook needs only core and no program of a client. It takes `apollo-core` from `PATH`, then `~/.local/bin/apollo-core` (Windows: `%LOCALAPPDATA%\Programs\apollo-core\apollo-core.exe`), and `apc` from `PATH` only when neither is there. Another program can have that short name.
- It does nothing outside of a terminal of core, that is without `APC_TERMINAL_ID`.
- On Windows the settings start PowerShell by its full path, and give it its line as base64. So every shell reads the same, whatever a folder is called.
- It never fails, and never keeps the agent waiting for more than a second. On Windows it can be three seconds for each of its two questions to a core that hangs.
- At the start of a conversation, and after Claude Code or Codex made it shorter, it tells Claude Code, Codex and GitHub Copilot CLI that they run in Apollo, with which id and name, and that everything goes with `apc` first: other agents, messages, helpers and programs that keep running. The id is for agents, as it never changes; the name is for people. The hooks of the others print nothing that the agent reads.
- Claude Code also gets the name that a person gave the agent as the title of its session, as with its own `/rename`. A new name comes with the next message, also to a session that runs already. Without a name of a person, Claude Code keeps its own title, as core makes the name from it. The other programs take no title from a hook.
- When core does not answer, it tries once more after a second. The agent does not wait for that. On Windows there is no second try.
- An agent inside of another agent tells no conversation, and gets no name: the terminal belongs to the outer one.

Install, check and remove only make a plan: which files to write, to change and to remove, in this order. The client reads and writes the files, on this computer or through the core of another one. A hook with another version, or one that is only partly there, is out of date. So is one that no setting starts. Installing it again replaces it.

What belongs to a person stays:

- A file of a person is changed only when it still is what the plan was made from. `file.write` does that with `replaces`, or with `create` when there was none. On `conflict` the client makes a new plan. After three tries it tells the person. The same goes for a file of ours that is written.
- A file is removed only when it still is what the plan was made from. The client reads it again right before. When it is another one, it makes a new plan.
- The order, the form, the line ends and the comments of the file stay.
- Settings that can't be read are not changed. The error says which file it is.
- The two marks around our block for Kimi count only as comments of their own, not inside of a text. When only one is there, or something of a person is between them, the file is not changed.
- The settings of Hermes are read again before they are written. When the edit would change anything else, or `plugins` has a form that the edit does not know, the file is not changed.
- A file with the name of a hook that is not ours is not replaced and not removed. Installing says so. What a person added to our file for Grok or to our block for Antigravity stays.

Removing also takes away what is empty then: the list of events, and the folder of the hook. The line `hooks = true` in `config.toml` of Codex stays. Nobody can tell whether the person wrote it, and hooks of the person need it too.

`examples/hooks` has the settings of a person for each agent, and what is in them after installing and removing.

## Conversation and way back

Core starts an agent again when its terminal was lost, with the command from `terminal.resume`. Its key is the text of `apollo.conversation`. It has at most 256 bytes; of a longer path it is the end. One key has one command, so a conversation comes back once. When two terminals have the same conversation, the newer one keeps it.

`apollo.resume` is JSON, with the fields in this order:

```json
{"agent":"claude","pid":812,"started_ms":1798610951200,"argv":["claude","--model","opus","--resume","{conversation}"]}
```

1. The first client that sees the agent looks at its options, and writes the command without the conversation. `{conversation}` is its place.
2. The hook puts its conversation there and calls `terminal.resume`. It does so only when `agent`, `pid` and `started_ms` are those of its own process. So this works when no client is open, and also when a person opens another conversation.
3. Claude Code can't open a conversation that has no message. Until the first one, the hook gives the same command without the conversation, and writes `apollo.conversation-new`. With the first message it gives the whole command and takes that label away. When core could not be reached then, the next message, tool or end of an answer does the same. On Windows a tool does not, because Claude Code would wait for PowerShell each time.
4. When the label is about another process, or has an empty `argv`, the hook makes core forget its command. So a new agent never starts with the options of the one before it. The hook gives its own process with that call, so a command that another process has set by then stays. Core answers `invalid_params` then, which is no error here.
5. A client that is open calls `terminal.resume` itself when it wrote `apollo.resume` or when `apollo.conversation` or `apollo.conversation-new` changes. It is the same command, so it does no harm twice. An agent without a hook comes back only this way.
6. When core started an agent again, the command line of the new process has the conversation. The client that writes `apollo.resume` for it also writes `apollo.conversation-pid` and the folder for this process. So the conversation also comes back when the terminal is lost again before the hook told it. A client that writes a conversation itself, here or for a report, takes `apollo.conversation-new` away in the same call.

The rules about options are only in the crate:

- An agent comes back with its options, above all those about permissions, and without its first message.
- It never gets more rights than it had. With an option that is not known, `argv` is empty, and the person gets a shell.
- The options of Claude Code and Codex are known. The other agents come back when they were started without options, or only with those that pick a conversation.
- An agent whose folder was moved by a variable comes back with it. On Windows it gets a shell.

`examples/resume` has options, labels and commands. The hooks are tested with the same files.

## Names

The names that people give to agents are the document `apollo.names` in core.

| Part | What it has |
| --- | --- |
| `live` | By name: `terminal`, `kind`, and if known `session`. `starting_until_ms` while the agent is being started |
| `dormant` | By terminal: the `name` of an agent that does not run now, with its `kind` and `session` |
| `cleared` | By terminal: the label of a name that a person took away |

- A name belongs to one running agent. The terminal that had it first keeps it. The next one gets the name with a number, such as `api 2`.
- When the agent ends, its name is hidden. It is back when the same kind of agent runs there again, with the same conversation if one is known. Meanwhile another agent can take the name.
- The labels follow the document. A name that another client wrote only as a label is taken over.
