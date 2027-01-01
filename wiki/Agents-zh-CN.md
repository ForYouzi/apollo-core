# 智能体

[English](Agents)

Apollo TUI 和 Apollo app 认识相同的编码智能体，并对它们给出相同的说法。本页是这两个客户端、钩子和 apollo-core 之间的约定。对应的代码是本仓库中的 crate `crates/apollo-agents`，core 和两个客户端都使用它。它不读取文件，也不调用任何程序：使用者把所需的内容交给它，再执行它给出的结果。它的 `examples` 文件夹中的文件展示了这些结果。每个客户端都可以在自己的测试中读取它们。

## 智能体

每个智能体有一个词，即它的标签。终端标签、报告、文档和命令只使用这个词。其他写法可以读取，但从不写入。

| 智能体 | 标签 | 钩子报告状态 | 能回到原来的会话 |
| --- | --- | --- | --- |
| Pi | `pi` | 是 | 是 |
| Claude Code | `claude` | 否 | 是 |
| Codex | `codex` | 否 | 是 |
| Gemini | `gemini` | 没有钩子 | 否 |
| Cursor | `cursor` | 否 | 是 |
| Devin | `devin` | 否 | 是 |
| Antigravity | `agy` | 否 | 是 |
| Cline | `cline` | 没有钩子 | 否 |
| oh-my-pi | `omp` | 是 | 是 |
| Mastra Code | `mastracode` | 是 | 是 |
| OpenCode | `opencode` | 是 | 是 |
| Copilot | `copilot` | 否 | 是 |
| Kimi | `kimi` | 是 | 是 |
| Kiro | `kiro` | 没有钩子 | 否 |
| Droid | `droid` | 否 | 是 |
| Amp | `amp` | 没有钩子 | 否 |
| Grok | `grok` | 否 | 是 |
| Hermes | `hermes` | 否 | 是 |
| Kilo Code | `kilo` | 是 | 是 |
| Qoder | `qodercli` | 否 | 是 |
| Qwen Code | `qwen` | 否 | 是 |
| Letta | `letta` | 否 | 是 |
| Maki | `maki` | 没有钩子 | 否 |
| Muse | `muse` | 没有钩子 | 否 |

`examples/agents.json` 包含每个智能体的名称、图标、颜色和命令。不在此列表中的智能体保留自己的词。

如果智能体的某个 `programs` 位于 `PATH` 中，就表示它已安装。Codex 以及 Windows 上的 Hermes 也可能把程序放在自己的设置文件夹中。对 Cursor 来说，`agent` 也算数。其他程序也可能使用这个名称，因此它只是一个提示。

## 正在运行哪个智能体

core 找出每个终端中的智能体，并在终端记录的 `agent` 中说明，每次变更都有事件（参见 [API](API-zh-CN#事件)）。需要更多信息的客户端可以自己查看进程。

终端中的进程说明它运行着哪个智能体。core 通过 `terminal.processes` 给出这些进程。智能体可能在前台、在 shell 后面，或者已经结束。如果进程列表不完整，就什么也不能确定，也不做任何更改。智能体由进程及其启动时间确定：之后使用相同进程号的进程是另一个智能体。

Windows 没有进程组，core 只给出一个前台程序。它可能是一个仅用于启动智能体的 shell，或 core 的辅助程序。这时，它启动的唯一程序才算数。智能体结束后仍然保留的 shell（如使用 `-NoExit` 或 `/k`）不是智能体。

在智能体出现之前，前台只有它的启动程序：core 的辅助程序、带命令的 shell（例如 `cmd /c`）、`env` 或 `npx`。此时还无法确定任何内容，core 很快会再看一次。

Cursor 也叫 `agent`，许多其他程序也使用这个名称。只有当它运行 `cursor-agent/versions` 文件夹中的 Cursor 脚本时，才会被识别。

来自 npm 的智能体可能以 `node <script>` 的形式运行，而脚本只叫 `cli.js` 或 `index.js`。此时由路径中最后一个 `node_modules` 之后的包名说明它是哪个智能体。包中的其他脚本（例如 `install.cjs`）不是智能体。智能体恢复时，也由同一个包列表说明它的选项从哪里开始。

如果智能体不说明自己的状态，core 会读取它的屏幕，并报告一个猜测：弱报告，来源为 `apollo.core-screen`。智能体出现三秒后才开始读取。一旦智能体或它的钩子报告了状态、智能体被挂起或结束，就停止读取。被挂起的智能体保留最后读到的状态。

屏幕内容按规则读取，每个智能体有一个规则文件。规则随 core 一起提供。用户可以在 core 的 `config.toml` 旁边放一个文件 `agents/<label>.toml`（文件名为智能体的标签），替换某个智能体的规则；文件变更时 core 会重新读取，文件无效时使用自带的规则。oh-my-pi 和 Mastra Code 没有规则，因为它们的钩子会报告状态。

## 标签

这些标签位于智能体所在的终端上。

| 标签 | 值 | 写入者 |
| --- | --- | --- |
| `apollo.conversation` | `<agent>/<id>`，例如 `claude/98eb3f24-ff28-46d9-b8ef-923a94959ad1`。Pi 和 oh-my-pi 的 id 是文件路径 | 钩子 |
| `apollo.conversation-pid` | 打开该会话的进程 | 钩子，在同一次调用中 |
| `apollo.conversation-folder` | 该进程的 `CLAUDE_CONFIG_DIR` 或 `CODEX_HOME` 的值 | 钩子，在同一次调用中 |
| `apollo.conversation-new` | 只要该进程在 Claude Code 中的会话还没有用户的消息，就再次为 `apollo.conversation-pid` 的进程。其中的其他进程没有意义 | 钩子，在同一次调用中 |
| `apollo.resume` | 该进程如何重新启动 | 最先看到该智能体的客户端 |
| `apollo.name` | 用户给智能体起的名称 | 客户端，来自 `apollo.names` |
| `apollo.name-kind` | 该名称所属的智能体 | 客户端，来自 `apollo.names` |

- 只有当 `apollo.conversation-pid` 的进程在终端中时，`apollo.conversation` 及其文件夹才有效。因此旧标签绝不会用于新的智能体。
- core 会丢弃空标签。有该进程的标签而没有文件夹，表示默认文件夹。没有该进程的标签，则文件夹未知。此时无法读取该进程环境的客户端不会写入 `apollo.resume`。

## 报告

钩子用 `apollo-core report <state> --app <agent> --source apollo.<agent>` 报告状态。状态为 `working`、`idle` 或 `blocked`。给用户的文字通过 `--message=` 传递。只有上表中标为“是”的智能体会这样做。其他智能体的状态来自它们的屏幕（由 core 读取）以及程序自身的报告。

## 钩子

钩子是智能体文件夹中的一个小脚本或插件，由智能体的设置启动。

- 钩子只需要 core，不需要任何客户端程序。它先使用 `PATH` 中的 `apollo-core`，再使用 `~/.local/bin/apollo-core`（Windows 上为 `%LOCALAPPDATA%\Programs\apollo-core\apollo-core.exe`）；只有两者都不存在时才使用 `PATH` 中的 `apc`。其他程序也可能使用这个短名称。
- 在 core 的终端之外，即没有 `APC_TERMINAL_ID` 时，它什么也不做。
- 在 Windows 上，设置通过完整路径启动 PowerShell，并以 base64 的形式给出它的命令行。因此无论文件夹叫什么，每种 shell 读到的内容都相同。
- 它从不失败，也绝不会让智能体等待超过一秒。在 Windows 上，如果 core 卡住，它的两次询问各自最多可能等待三秒。
- 在会话开始时，以及 Claude Code 或 Codex 压缩会话之后，它会告诉 Claude Code、Codex 和 GitHub Copilot CLI：它们运行在 Apollo 中、ID 和名字是什么，以及一切都优先使用 `apc`：其他智能体、消息、助手和持续运行的程序。ID 供智能体使用，因为它从不改变；名字供人使用。其他智能体的钩子不输出任何会被智能体读取的内容。
- Claude Code 还会得到用户给该智能体起的名字，作为其会话的标题，效果与它自己的 `/rename` 相同。新名字随下一条消息到达，已在运行的会话也是如此。用户没有起名时，Claude Code 保留自己的标题，因为 core 会用它来生成名字。其他程序不接受来自钩子的标题。
- core 没有回应时，它在一秒后再试一次，智能体不会为此等待。在 Windows 上没有第二次尝试。
- 在另一个智能体内部运行的智能体不报告会话，也不会得到名字：该终端属于外层的智能体。

安装、检查和移除只生成一个计划：按顺序写入、更改和移除哪些文件。客户端负责读写文件，可以在本机上进行，也可以通过另一台机器的 core 进行。版本不同或只安装了一部分的钩子视为过期。没有任何设置启动的钩子也视为过期。重新安装会替换它。

属于用户的内容保持不变：

- 只有当用户的文件仍与生成计划时相同，才会更改它。`file.write` 用 `replaces` 做到这一点；原来没有文件时用 `create`。出现 `conflict` 时，客户端重新生成计划。尝试三次后，它会告诉用户。写入我们自己的文件时也是如此。
- 只有当文件仍与生成计划时相同，才会移除它。客户端在移除之前会再读一次。如果内容不同，就重新生成计划。
- 文件的顺序、格式、换行符和注释保持不变。
- 无法读取的设置不会更改。错误信息会说明是哪个文件。
- Kimi 中我们的块前后的两个标记只有作为单独的注释时才有效，在文本中则无效。如果只有其中一个，或两者之间有用户的内容，则不更改该文件。
- Hermes 的设置在写入之前会再读一次。如果修改会改变其他内容，或者 `plugins` 的写法未知，则不更改该文件。
- 与钩子同名但不属于我们的文件不会被替换，也不会被移除。安装时会说明这一点。用户在我们给 Grok 的文件或给 Antigravity 的块中添加的内容保持不变。

移除时还会去掉因此变空的内容：事件列表和钩子所在的文件夹。Codex 的 `config.toml` 中的 `hooks = true` 一行会保留。无法判断它是否由用户写入，而且用户自己的钩子也需要它。

`examples/hooks` 包含每个智能体的用户设置，以及安装和移除后的内容。

## 会话与恢复

终端丢失后，core 用 `terminal.resume` 中的命令重新启动智能体。它的键是 `apollo.conversation` 的文本，最多 256 字节；路径更长时取其末尾。一个键对应一条命令，因此一个会话只恢复一次。如果两个终端有相同的会话，则由较新的终端保留。

`apollo.resume` 是 JSON，字段按以下顺序排列：

```json
{"agent":"claude","pid":812,"started_ms":1798610951200,"argv":["claude","--model","opus","--resume","{conversation}"]}
```

1. 最先看到智能体的客户端检查它的选项，并写入不含会话的命令。`{conversation}` 是会话的位置。
2. 钩子把自己的会话填入该位置，并调用 `terminal.resume`。只有当 `agent`、`pid` 和 `started_ms` 属于它自己的进程时才会这样做。因此没有客户端打开时，以及用户打开另一个会话时，也能正常工作。
3. Claude Code 无法打开没有消息的会话。在第一条消息之前，钩子给出不含会话的相同命令，并写入 `apollo.conversation-new`。有了第一条消息后，它给出完整的命令，并去掉该标签。如果当时无法连接 core，则由下一条消息、下一次工具调用或回答结束时完成同样的操作。在 Windows 上工具调用不会这样做，因为 Claude Code 每次都要等待 PowerShell。
4. 如果标签属于另一个进程，或 `argv` 为空，钩子会让 core 忘记它的命令。因此新的智能体绝不会带着前一个智能体的选项启动。钩子在该调用中给出自己的进程，因此其他进程此时已设置的命令会保留。此时 core 返回 `invalid_params`，这在此不是错误。
5. 已打开的客户端在写入 `apollo.resume` 之后，或在 `apollo.conversation` 或 `apollo.conversation-new` 变化时，自己调用 `terminal.resume`。命令相同，因此重复调用没有坏处。没有钩子的智能体只能通过这种方式恢复。
6. core 重新启动智能体后，新进程的命令行中有该会话。为它写入 `apollo.resume` 的客户端也会为该进程写入 `apollo.conversation-pid` 和文件夹。因此即使在钩子报告之前终端再次丢失，会话也能恢复。客户端自己写入会话时（在此处或因为一次报告），会在同一次调用中去掉 `apollo.conversation-new`。

关于选项的规则只在该 crate 中：

- 智能体恢复时保留它的选项，尤其是有关权限的选项，但不带第一条消息。
- 它绝不会获得比原来更多的权限。如果有未知的选项，`argv` 为空，用户得到一个 shell。
- Claude Code 和 Codex 的选项是已知的。其他智能体只有在启动时没有选项，或只有选择会话的选项时才会恢复。
- 如果智能体的文件夹由变量指定，恢复时也使用该变量。在 Windows 上则得到一个 shell。

`examples/resume` 包含选项、标签和命令。钩子也用这些文件进行测试。

## 名称

用户给智能体起的名称保存在 core 的文档 `apollo.names` 中。

| 部分 | 内容 |
| --- | --- |
| `live` | 按名称：`terminal`、`kind`，以及已知时的 `session`。智能体启动期间还有 `starting_until_ms` |
| `dormant` | 按终端：当前未运行的智能体的 `name`，及其 `kind` 和 `session` |
| `cleared` | 按终端：用户已移除的名称的标签 |

- 一个名称属于一个正在运行的智能体。最先使用它的终端保留它。下一个终端得到带编号的名称，例如 `api 2`。
- 智能体结束后，它的名称会隐藏。当同类智能体再次在该终端运行，并且在会话已知时会话也相同，名称就会恢复。在此期间，其他智能体可以使用该名称。
- 标签跟随文档。其他客户端仅以标签形式写入的名称会被接管。
