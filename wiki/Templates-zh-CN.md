# 智能体模板

[English](Templates)

将命令和角色保存一次，之后即可按名称启动智能体并传入任务。
模板不会安装智能体，也不会配置其状态上报。

## 创建一个审查智能体

在 Linux 或 macOS 上，将以下内容保存为 `~/.config/apollo-core/templates/reviewer.md`：

```markdown
---
description: Read-only code review. Give it file paths and scope.
command: pi
---
You are a focused review agent. Read the code before giving findings.
Do not edit files or start other agents.
Report bugs with file paths, lines, and a short reason.
If a parent assigned the review, report back with apc send.
```

请使用已安装的交互式智能体命令，并将模型选择等智能体选项写在该命令中。
在 Windows 上，模板默认位于 `%APPDATA%\apollo-core\templates` 下。
在任一平台上设置 `XDG_CONFIG_HOME` 都会更改配置主目录。

```sh
apc templates
apc run --bg --name review --cwd /path/to/repo reviewer "Review src/x.rs only."
apc read review --lines 100
apc send review "Recheck the error path."
```

为智能体使用后台模式，以免其屏幕内容流入调用方的输出中。
你仍可随时使用 `apc attach review` 附着并接管。

## 文件格式

每个模板都是一个以 `.md` 结尾的 Markdown 文件。
去掉该后缀的文件名即为模板名称。
可选的 name 字段会被忽略，以文件名为准。
每次使用模板时都会重新读取文件。

文件以一行三个连字符开头，头部也以同样的方式结束。
头部是一种简化的按行格式，而非完整的 YAML：

| 字段 | 含义 |
| --- | --- |
| `command` | 必填，用于启动智能体的 shell 命令。 |
| `description` | 显示在模板列表中的简短说明。 |
| `ready` | 默认等待 OSC 7501 状态报告。设为 `quiet` 时改为等待输出趋于平静。 |
| `submit` | 覆盖用于提交文本的按键序列。 |
| `stop` | 覆盖用于中断当前回合的按键序列。 |
| `paste_gap_ms` | 覆盖粘贴文本后提交前的停顿时间（单位：毫秒）。 |

字段值是第一个冒号后的字面文本，会去除首尾空白。
不要在值的两侧添加 YAML 引号，也不要使用多行 YAML 值。
未知字段会被忽略。
正文是智能体的开场指令，core 会在其后空一行并追加你的任务。
命令通过 `sh` 执行，在 Windows 上它也必须在 PATH 中。

## 就绪检测与输入

默认情况下，core 会等待智能体发来首次状态报告后再发送开场消息。
如果 60 秒内未收到报告，core 会保持屏幕原样不作处理。
此时可能有信任对话框在等待确认。再次发送前请先读取屏幕内容。
运行结果会报告首条消息是否已发送。

对于不上报状态的程序，可以启用静默就绪检测：

```markdown
---
description: An interactive assistant without status reports.
command: my-assistant
ready: quiet
submit: enter
stop: ctrl+c
paste_gap_ms: 100
---
Stay within the assigned files. Ask when blocked.
```

输出平静并不能证明智能体已就绪，仅在你清楚其启动流程时才使用此选项。
它不会为程序提供智能体状态；core 从屏幕读出的状态也不表示智能体已就绪：屏幕上可能是一个对话框。
按键表示法见 `apc keys --help`，委派工作流见 `apc --skill`。

在另一台机器上启动终端时，由该机器解析模板并执行命令。
请先将模板和智能体放到那台机器上。
