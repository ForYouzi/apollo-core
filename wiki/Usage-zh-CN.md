# 用法

[English](Usage)

## 运行并随时回来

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

`apc read --lines` 会滚动全屏程序来读取历史，然后恢复原位。`--scroll never` 不会滚动它。`--scroll idle` 只滚动报告自己为 idle 或 done 的程序。

`apc clear` 会保留光标所在的行，因此输入到一半的命令不会丢失。它不会改动全屏程序。

关闭查看器不会结束程序。再次附着时，你会看到当前的屏幕：文本、颜色和图像。使用[快照](API-zh-CN#快照重绘)的应用还会得到链接和全部历史。每个终端最多保留 64 MiB 图像。能够绘制图像的终端（例如 kitty 和 Ghostty）会显示它们。`apc attach` 会询问你的终端。与另一台机器的连接丢失后重新连接时，也会恢复同样的屏幕。

默认情况下，等待中的运行会在 180 秒后返回并汇报状态，程序继续运行。它会输出该终端的地址，方便你读取输出或再次等待。

如果希望即使程序意外丢失也保留终端，请使用 `apc run --keep`。恢复时会优先使用程序或其应用提供的继续命令，若没有则启动一个新的 shell，绝不会重新执行原任务。正常退出或显式终止仍会结束该终端。

若想自己决定它何时恢复，请添加 `--recovery manual`，或之后再设置：

```sh
apc keep web --recovery manual      # after a loss it waits, without a program
apc recover web                     # its resume command, else a shell
apc recover web --cwd /srv/app bun dev
```

`apc ls` 将其显示为 `waiting`。重启后它会继续等待。详情参阅 [API 文档](API-zh-CN#手动恢复)。

若想在新 shell 上方显示已丢失的保留程序最后保存的屏幕内容，可在下文提到的 config.toml 中设置 `restore_screen = true`。该选项默认为 false。修改在下一次恢复时生效。一条分隔线会标出旧程序结束的位置；在 Windows 上，旧屏幕内容位于历史记录中。`apc read` 包含这部分旧输出，因此读取输出的脚本可以匹配到已丢失程序的文本。每份已保存的屏幕只会被使用或丢弃一次，即使该选项处于关闭状态也是如此。

启用该选项后，core 还会大约每分钟保存一次每个仍在运行、且有新输出的保留终端的屏幕和历史，因此断电大约只会丢失最后一分钟的内容。图像不会保存；占用内存超过 110 MB 的终端在运行期间也不会保存。如果在下一次保存之前再次断电，会再次显示同一份屏幕。执行 `apc clear` 或 `apc keep --off`、程序结束，或 core 发现该选项已关闭之后，之前保存的屏幕不再有效。

## 查看终端中运行的程序

```sh
apc ps web
```

它以树的形式输出终端的进程：shell、shell 启动的程序、挂起的程序，以及管道的每个部分。实心圆点标记位于前台的进程。输出到管道时，它会输出 JSON，包含目录和启动时间。它也适用于 `box/t3`。[API 文档](API-zh-CN#进程)说明了每个字段。

## 选择程序启动时的环境

```sh
apc run --bg --unset TMUX --unset STY zsh   # without these variables of core
apc run --literal reviewer --help           # the program, not the template of that name
```

`--unset` 会去掉 core 的某个变量。`APC_*`、`TERM` 和 `PWD` 始终保留。保留的终端恢复后，也同样没有该变量。

每个终端保留 5 MB 回滚历史。在 config.toml 中设置 `history_mb`，可更改所有新终端的大小。应用可以为单个终端指定大小，参见[运行选项](API-zh-CN#运行选项)。

## 默认 shell

不指定程序时，`apc run --bg` 会启动本机的默认 shell：Unix 上为 `$SHELL`（或 `/bin/sh`），Windows 上若有 PowerShell 7 则使用它，否则使用 Windows PowerShell。可在 `~/.config/apollo-core/config.toml` 中覆盖此设置（Windows 上为 `%APPDATA%\apollo-core\config.toml`）。在这两类系统上，设置 `XDG_CONFIG_HOME` 后，都以它代替最前面的目录：

```toml
shell = ["nu"]
# Windows Git Bash (literal strings keep backslashes):
# shell = ['C:\Program Files\Git\bin\bash.exe', '--login', '-i']
```

列表第一项是可执行文件，后面依次是独立参数，无需对路径额外加引号。可执行文件不能为空。修改会在下一次新建 shell 或 `keep` 恢复时生效，包括重启后的恢复；无需重启。正在运行的终端、显式指定的程序以及带引号的命令行行为不变。无效配置会报告配置错误；无法启动的 shell 会报告 `spawn_failed`。恢复会保持待处理状态并重试，错误在 `core.log` 中记录一次，绝不会静默回退到其他 shell。

## 草稿等待

发送的消息和父终端通知会等待你发出或清空未完成的草稿，最长至最后一次按键后的 60 秒。移动鼠标和切换窗口不会造成等待。在同一个 config.toml 中配置：

```toml
notes_quiet = 3 # seconds of quiet before a parent note
draft_wait = 60 # seconds a draft holds sends and notes; 0 keeps only the quiet pause
```

两项设置均在下一次投递时生效，无需重启 core。数值必须是可表示为时间段的有限秒数（负值表示 0）。如果配置无效，投递会使用默认值，并在 `core.log` 中记录一次配置错误。反向发送至少允许默认的 60 秒草稿等待。如果父终端配置的时长超过 60 秒，仍可能比配置低于该父终端上限的子终端等待更久，从而导致子终端的反向发送超时。

## 其他设置

在同一个 config.toml 中设置，以下为默认值：

```toml
detach_key = 'ctrl+\' # detaches apc attach: ctrl and one key
headless = "200x120" # columns x rows of a terminal started without a size
machine_timeout = 30 # seconds another machine gets to answer before its line is dialed again
```

## 日志

core 写入 `core.log`，它的 holder 写入 `holder.log`，两者都在[状态目录](Security-zh-CN#状态与端点)中。每条记录占一行：UTC 时间、级别、写入者及其进程 ID，以及发生的事情。`core.log` 中由 `apc` 写入的行来自当时正在启动 core 的命令。

```text
2026-12-29T17:30:12.123Z info  core[4242]: started, apollo-core 0.1.0, session default
2026-12-29T17:31:40.007Z error core[4242]: cannot save terminals: No space left on device
2026-12-29T17:31:41.950Z debug holder[4250]: core connected
2026-12-29T17:32:08.310Z error core[4242]: holder 4250 lost with 2 live terminals: t7 (web, agent "Fix login", pane "server", space "storefront"), t9
```

`core.log` 用地址指明终端，并在括号中写出你对它的称呼：先是它自己的名称（`--name`），然后是智能体、窗格和空间的[名称](#名称)，没有的则省略。名称以写入该行时为准。超过 60 个字符的名称会被截断，并以 `…` 结尾。涉及十个以上终端的行只写出十个，其余只计数。
`holder.log` 只知道地址。

core 会找出终端中的智能体，并读取不报告状态的智能体的屏幕（参见[智能体](Agents-zh-CN#正在运行哪个智能体)）。在同一个 config.toml 中设置 `agents = false` 可关闭此功能，core 会在几秒内生效。

也可以在其中选择记录多少内容：

```toml
log = "info" # error, info or debug
```

| 级别 | 增加的内容 |
| --- | --- |
| `error` | 某件事没有成功，你失去了某些内容，或可能需要处理 |
| `info` | core 的运行过程：启动、停止、重启、holder、恢复的保留终端、机器和网络。这是默认级别 |
| `debug` | 有助于查找故障的内容，例如每次重新尝试连接某台机器，以及每个终端何时启动、结束或丢失 |

修改在几秒内生效，无需重启。其他任何词都会记录一行 `error`，并按 `info` 处理。
`APC_LOG=debug apc server start` 只设置由它启动的这一个 core 的级别，优先于配置。它的 holder 和下一个 core 仍按配置执行。

反复失败的事情只在开始失败时记录一行，之后的每次尝试都是 `debug`。当机器或网络恢复，或终端又能保存时，会再记录一行。
无法启动的 core 只说明一次原因，不会每次尝试都重复。
记录中的换行符和控制字符会被转义。

日志绝不包含程序的输出或你输入的内容、程序的参数和环境变量、文档、剪贴板文本、通知、密钥，以及邀请码和登录码。标签中只包含人给出名称的那三个。会话标题绝不会出现在日志中。
ssh、服务器或损坏的文件给出的信息可能引用这些内容。因此日志只记录错误的种类、退出码或 HTTP 状态，或者所在的行和列。`apc machine ls` 会显示 ssh 的完整信息。
日志会包含终端地址和名称、机器名、路径和程序名。

## 智能体运行智能体

把 `apc --skill` 提供给智能体。它会一次性输出智能体文档，包含如何委派任务、等待、回报结果和清理。

[模板](Templates-zh-CN)可为智能体指定命令和角色。保存该页面中的 reviewer 示例后：

```sh
apc templates
apc run --bg --name review reviewer "Review src/x.rs. Read-only."
apc send review "Focus on the error path."
apc read review --lines 100
```

在 apc 终端中启动的智能体会成为其子终端。它们可以用 `apc send` 回报结果，用 `apc wait --children all` 等待自己的子终端。当子终端需要关注或结束时，父终端会收到通知。除非启动时指定了 `--outlive-parent`，否则子终端会随父终端一同结束。在 Unix 上，结束终端会向其主程序和前台作业发送挂断信号，而不会追杀已脱离的程序。使用 `nohup` 或 `setsid` 刻意脱离的程序可以继续运行，包括后台服务（其端口仍会被占用）。发生意外的 holder 丢失时，仍会通过继承的清理令牌结束遗留程序，包括已脱离的程序。Windows 则继续使用作业对象清理。在更新过程中存活下来的终端在重新创建前会保留旧 holder 的行为。

## 名称

`--name` 为终端指定地址：先运行 `apc run --bg --name review ...`，再运行 `apc send review ...`。名称长度为 1 到 32 个字符，允许 `a-z 0-9 - _ .`，以字母或数字开头，不能形似地址（`t7`），在存活终端中唯一且不可更改。

智能体、它的标签页和工作区叫什么是另一回事。core 会为每个终端算出这些名称，因此 `apc ls`、消息和每个客户端说的都一样。

| 在工作区“Shop”中 | 智能体的名称 |
| --- | --- |
| `~/code/api` 中的新智能体，位于窗格 2 | `Shop · api #2` |
| 它的会话有了标题“Fix the login” | `Shop · Fix the login` |
| 人把它叫作“Backend” | `Backend` |

- **智能体：** 人给它、它的窗格起的名称；如果标签页中没有其他智能体，也可以是标签页的名称。否则是它的 `--name`。否则是工作区加会话标题。否则是工作区加文件夹和窗格编号。
- **没有窗格时**，智能体没有工作区。在会话有标题之前，它用模板名称，否则用程序名称。
- **标签页：** 人给出的名称，否则是其中第一个智能体的名称，不带工作区。其中没有智能体时，是其中第一个终端的名称，例如 `api #2`。
- **工作区：** 人给出的名称，否则是其中第一个终端的文件夹。
- **文件夹：** 它当前所在的检出目录，在其内部的文件夹中也一样。不在 git 中时是文件夹本身，主目录则为 `~`。
- 只有当程序上报状态，并且标题不只是路径或程序名称时，标题才算数。标题前面的转动符号会被去掉。
- 智能体的名称属于得到它的那个程序。该终端中的 shell 或其他程序不会得到它。同一个程序回来并上报后，会重新得到该名称。
- 已结束的智能体保留它最后的名称。

`apc ls` 以 AGENT、TAB、WORKSPACE 和 FOLDER 列出它们，在 JSON 中则为 `agent_name`、`tab_name`、`workspace_name` 和 `folder`。其中的 `cwd` 是程序当前所在的文件夹。在终端的记录中，它们是 [`names`](API-zh-CN#名称)。

人给出的名称和终端的位置是客户端写入的标签：

| 标签 | 含义 |
| --- | --- |
| `apollo.name` | 智能体的名称，按用户输入原样保存，支持任意语言 |
| `apollo.name-kind` | 该名称对应的智能体类型，例如 `claude`。只有客户端读取它 |
| `apollo.given-pane`、`apollo.given-tab`、`apollo.given-space` | 人给窗格、标签页和工作区起的名称 |
| `apollo.pane`、`apollo.tab-id`、`apollo.pane-number`、`apollo.order` | 它的位置，参见[布局](Layout-zh-CN#标签) |

核心会将标签随终端一同保存。重启、更新、系统重启或保留终端恢复后，标签依然存在，且每个客户端都可以读取：

```sh
apc label t7 "apollo.name=Fix Login" apollo.name-kind=claude
apc get t7
```

请在一次调用中同时写入 `apollo.name` 和 `apollo.name-kind`；要移除名称，则将两者均设为空。人给窗格、标签页或工作区改名后，请重新写入相应标签。

一个智能体发给另一个智能体的消息会说明发送者：

```text
<apc from="Fix login" id="t7">tests pass</apc>
```

- `id` 是地址（在另一台机器上为 `box/t7`）。core 不会重复使用地址，重启、更新和恢复后地址保持不变。只有前面的 `box/` 是你给那台机器起的名称：重命名机器后它会随之改变。请回复到该地址：`apc send t7 ...`。
- `from` 是它的名称。名称可以更改，两个智能体也可以同名。`<`、`>`、`"` 和不可见字符会被省略，每个部分第 60 个字符之后的内容也会被省略。
- core 向智能体通报其他智能体的情况时，开头方式相同：`Fix login (t7) is blocked`。错误以及 `apc send`、`apc wait` 和 `apc run` 的结果也是如此。

## 程序看到的终端类型

程序通过读取 `TERM`、`COLORTERM`、`TERM_PROGRAM` 和 `TERM_PROGRAM_VERSION` 来了解终端的能力，也可能直接向终端查询（XTVERSION）。核心返回的结果始终与这些变量一致。

- 启动程序的应用可以自行指定这些值。恢复后这些值仍会保留。
- 该程序通过 `apc run` 启动的程序也会获得相同的值，使用 `--on` 时同样如此。这样，帮手智能体的行为会与启动它的智能体保持一致。
- 显式传给新程序的值优先。程序名和版本号成对处理：只要指定了其中之一，另一项就不会取自启动它的终端。
- 否则，程序看到的将是 `xterm-256color`、`truecolor` 和 `ghostty`，版本号为 core 内置的 Ghostty 版本。调用 `apc` 的 shell 中的这些变量不会被传递下去。

## 会话

`APC_SESSION=scratch` 会让命令使用独立的 core 和终端。`apc server ls` 会列出你的所有会话，以及哪些正在运行。参见[会话](Security-zh-CN#会话)。

## 向程序发送文件

`apc put web ./shot.png` 会在终端所在的机器上、终端旁边放一份副本，并输出其路径。把该路径粘贴给程序即可。文件最大 16 MB。终端移除时，副本也会一并删除。

## 在另一台机器上

```sh
apc machine add my-ssh-host --name box
apc run --on box --cwd /srv/app cargo test
apc attach box/t3
```

请使用你实际运行返回的地址，不要照抄示例中的 `box/t3`。程序和文件都留在该机器上。本地 core 会将其终端汇总到同一个列表中。[机器](Machines-zh-CN)介绍了 SSH、自定义连接、远程文件和重新连接。

## 状态由程序上报

智能体可以通过 OSC 7501（Program Status Protocol）上报自己处于工作中、已完成、受阻或出错状态。核心保存程序上报的内容。对于不上报状态的智能体，核心会读取它的屏幕（参见[智能体](Agents-zh-CN#正在运行哪个智能体)）；智能体自己上报的状态始终优先。其他不上报状态的程序就没有状态。用 Ctrl+Z 挂起的智能体会保留其状态，并标记为 `suspended`，直到它结束或转到后台运行。在你用 `fg` 恢复它之前，消息和通知都不会送达：`apc send` 会被拒绝，通知会等待。程序用 OSC 9;4 上报的进度条在 `apc get` 中显示为 `progress`，它不是状态。

智能体的钩子运行时往往没有终端。它可以用命令上报，针对的是智能体所在的终端：

```sh
apc report working --app claude
apc report blocked --kind permission --message "Run the tests?"
apc report done
```

`--terminal t7` 指定另一个终端。`apc report clear` 移除状态。钩子或应用还可以指定丢失后要启动什么：[`terminal.resume`](API-zh-CN#事件)。

使用 `apc get review` 获取当前快照，或使用 `apc events` 持续跟踪状态变化。

## 构建自己的客户端

`apc schema` 会以带有 JSON Schema 的 OpenRPC 格式输出请求/响应 API。[API 文档](API-zh-CN)介绍了连接方式、终端数据流、事件和状态。使用 `apc connect` 可通过 stdin 和 stdout 传输协议，包括经由 SSH 传输。

同一个 core 的客户端无需自己的服务器就能共享内容：

- [文档](API-zh-CN#文档)存放需要保留的内容，例如布局。文档也可以只保存在内存中。
- [主题](API-zh-CN#主题)告诉其他客户端此刻发生了什么。脚本也可以参与：

```sh
apc events --topic 'build.*'
apc emit build.done '{"ok": true}'
```
