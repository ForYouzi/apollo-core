# 钩子

[English](Hooks)

Apollo TUI 的插件和 Apollo app 的 mod 可以在某件事发生时运行一条命令，例如新建了一个标签页。两者的做法相同。本页是这两个客户端和 apollo-core 之间的约定。对应的代码是本仓库中的 crate `crates/apollo-hooks`，两者都使用它。core 本身不使用它。编码智能体运行的钩子是另一回事：参见[智能体](Agents-zh-CN)。

## 由谁运行

钩子由一个脚本运行，它在插件所在的计算机上。那台计算机只需要 `apollo-core`。脚本运行在 core 的一个名为 `apollo-hooks` 的终端里。任何客户端都不显示这个终端。因此无论有没有窗口，无论在本机还是在另一台机器上，钩子都会运行。

钩子只能得知它所在计算机上的事，即插件所在的那个 core 上的事。文档 `apollo.hooks` 和布局也都是那个 core 的。

每个会话有一个这样的终端。它运行所有客户端的钩子。只要有客户端拥有钩子，它就存在；最后一个钩子消失时，它也随之结束。它丢失后，core 会再次启动它。如果脚本在十秒内两次终止，core 会在原处启动一个 shell。下一个连接的客户端会发现这一点，并再次启动脚本。

当插件的文件夹不在时，例如它所在的磁盘不在，它的钩子不会得知任何事。文件夹恢复后，钩子继续工作。其间发生的事不会补报。

无论有多少客户端，一个事件只会让一个钩子运行一次。如果脚本在中途终止，钩子会在脚本恢复后运行。如果钩子当时已经开始，它会在没有脚本的情况下继续运行，并且不会再次运行。

## 清单中的写法

客户端从插件文件夹中的 `apollo-plugin.toml` 读取钩子。文件的其他部分属于客户端。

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

| 字段 | 含义 |
| --- | --- |
| `id` | 字母、数字、`:`、`.`、`_` 和 `-`，最多 120 个。没有它时，文件夹名就是 id |
| `platforms` | `macos`、`linux` 和 `windows`。没有它时，适用于所有系统。每个钩子可以有自己的 `platforms` |
| `startup` | 会话开始时运行一次 |
| `events` | `on` 所写的事件发生时运行 |
| `command` | 一个程序及其参数。它在插件的文件夹中启动。没有 shell 解析它。在 Windows 上，不带文件夹的名称先在插件的文件夹中查找，再在 `PATH` 中查找 |

当 core 启动，并且它的终端中没有更早的程序在运行时，会话开始：计算机启动之后，或 `apc server stop` 之后；后者会先结束所有程序，之后下一个 core 才能启动。保留程序的 core 重启不算开始。打开窗口也不算。客户端第一次进入会话时，它的启动钩子会运行。如果所有程序随 core 一起结束，仍在等待的钩子会丢失。如果 core 崩溃而它的程序继续运行，这些钩子会在 core 恢复后运行。

如果 core 在停止的过程中崩溃，下一个 core 出现时，最后的几个程序可能仍在结束。如果其中最后一个在该 core 启动后十秒内结束，会话就从那时开始。其他钩子不会为此等待。

错误会指出文件和字段，例如 `events[0].command: it is missing`。为未知事件写的钩子会被略去；这不是错误，因为更新的版本可能有它。

## 钩子得到什么

| 变量 | 值 |
| --- | --- |
| `APOLLO_PLUGIN_ID` | 插件的 id |
| `APOLLO_PLUGIN_ROOT` | 它的文件夹 |
| `APOLLO_PLUGIN_CONFIG_DIR`、`APOLLO_PLUGIN_STATE_DIR` | 存放其设置和状态的文件夹。钩子运行时它们已经存在 |
| `APOLLO_PLUGIN_EVENT` | 事件，或 `startup` |
| `APOLLO_PLUGIN_EVENT_JSON` | 事件及其数据。`startup` 没有它 |
| `APOLLO_PLUGIN_CONTEXT_JSON` | 相关的工作区、标签页和窗格，带有名称和文件夹 |
| `APOLLO_WORKSPACE_ID`、`APOLLO_TAB_ID`、`APOLLO_PANE_ID` | 同样的 id，存在时才有 |
| `APC_TERMINAL_ID` | 该窗格的终端 |
| `APOLLO_BIN_PATH` | Apollo TUI 的程序。在没有它的计算机上，是一个说明这一点并以 127 结束的替代程序 |
| `APOLLO_ENV` | `1` |

它还有 core 给予程序的变量，其中 `PATH` 与登录 shell 相同。

一个会话中最多同时运行 32 条插件命令。再多的只会被记录。每个输出最多保留 64 KB，即它的开头部分。列表中保留每个插件最近的 200 次运行，保留 30 天。每运行十六条命令后，更早的记录会被删除。

如果钩子得到的内容超过所在系统允许的长度，它不会运行。列表会说明这一点和原因，并且不把它算作钩子的错误。其他钩子都会运行。在 Linux 上，每个变量连同名称最多有 131,071 个字节。在 macOS 上，所有变量和参数合计最多 1 MB。在 Windows 上，每个变量最多有 32,766 个字符。

## 事件

crate 中的 `examples/events.json` 有每种事件的一个例子，带有它的数据。

| 由谁告知 | 事件 |
| --- | --- |
| 做这件事的客户端 | `workspace.created`、`workspace.updated`、`workspace.closed`、`workspace.renamed`、`workspace.moved`、`workspace.reordered`、`workspace.focused`、`worktree.created`、`worktree.opened`、`worktree.removed`、`tab.created`、`tab.closed`、`tab.renamed`、`tab.moved`、`tab.focused`、`pane.created`、`pane.closed`、`pane.focused`、`pane.moved` |
| 从 core 得知的脚本 | `pane.exited`、`pane.agent_detected`、`pane.agent_status_changed` |

由人关闭的窗格不算退出：那是 `pane.closed`。脚本从[布局](Layout-zh-CN)和[智能体](Agents-zh-CN)描述的标签中得到 id 和智能体的状态。

数据中只有 `type` 和 id 是确定存在的。客户端会加入它所知道的内容，例如新标签页的完整记录。

## 两个文档

两者都只在 core 的内存中。客户端写入 `apollo.hooks`：

| 部分 | 内容 |
| --- | --- |
| `wants` | 有钩子需要的事件。客户端不记录其他事件。没有它时，客户端记录所有事件 |
| `began` | 曾在没有钩子时连接的客户端。对它们来说会话已经开始，之后得到的启动钩子要等到下一个会话 |
| `waiting` | 发生的事，以按时间排序的 id 为键。每一项有 `event`，还可以有 `context` 和 `layout` |
| `shown` | 客户端如何显示终端中的智能体，例如它的 `title`。它会进入 `pane.agent_status_changed` 的数据 |

`layout` 是 `apollo.layout` 随这次更改得到的版本。客户端在写入布局之前记录事件。更改写入后，它去掉 `layout`；没有写入时，它去掉整个事件。`layout` 消失后，钩子运行。如果客户端在中途终止，并且布局已有该版本，钩子会在十秒或稍久之后运行。

只有脚本写入 `apollo.hooks.told`：

| 部分 | 内容 |
| --- | --- |
| `started`、`session`、`begun` | 会话已经开始、它的 id，以及启动钩子在 `waiting` 中或已经运行的客户端。在更早的最后几个程序仍可能结束时，`started` 为 false，等待它的每个客户端的 `begun` 也为 false |
| `agents` | 钩子已得知的每个终端中智能体的情况 |
| `panes` | 每个程序正在运行的终端所在的窗格。钩子刚得知程序结束时，它为空 |
| `waiting` | 脚本发现但尚未告知的内容。core 崩溃后，还有客户端在崩溃前记录的内容 |
| `over` | `apollo.hooks` 中钩子已启动的 id。下一个写入那里的客户端会去掉它们 |

## 客户端的钩子

每个客户端有一个包含其钩子的文件，即文件夹 `apollo.hooks` 中的 `sessions/<session>/tables/<client>`。`XDG_STATE_HOME` 是完整路径时，该文件夹在其中。否则它在 `~/.local/state` 中，在 Windows 上则在 `%LOCALAPPDATA%` 中。客户端只更改自己的文件，并且只在文件与读取时相同的情况下更改。

两个客户端可以有同一个插件。此时以最后写入的文件为准，钩子列表会说明这一点。

该终端有标签 `apollo.hooks`，值是脚本的版本；还有 `apollo.hooks.<client>`，值是各客户端文件的校验和。因此客户端从终端的记录中就能看出一切是否正常。core 刚刚再次启动该终端时，有一小段时间不会说明其中运行的是什么，那可能是一个 shell。客户端会等到 core 说明为止。较旧的客户端连接时，较新的脚本会保留。

人卸载客户端后，它的钩子会保留。要手动结束它们，请在每个会话中删除 `tables` 里属于它的文件。如果那是唯一的文件，脚本会在没有钩子的情况下等待。`apc kill apollo-hooks` 会结束它。
