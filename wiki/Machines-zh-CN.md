# 机器

[English](Machines)

在另一台机器上运行程序，之后随时从本地回来继续操作。
程序驻留在远端机器上。在使用 systemd 的 Linux 上，apc 会尝试启用 lingering，
让程序在你退出最后一个登录会话后继续运行。如果服务器拒绝且 logind 设有有限的停止延迟，
添加机器仍会成功但给出警告，`apc machine ls` 会显示 `! stops at logout`。
在该机器上运行一次提示的 `sudo loginctl enable-linger -- <user>` 即可。
管理员启用后，警告会自动清除。

API 会报告 `keeps_running_after_logout` 和 `logout_linger_user`，
出现在 `hello`、`server.status` 和机器结果中。为 false 表示 lingering 未启用且 logind 设有有限的用户停止延迟。
无限延迟或无法读取延迟时会返回 null，其他操作系统同样返回 null。
检查会在后台运行：启动时、core 自身尝试启用后，以及大约每分钟一次。
在首次检查完成前，结果为 null。
这只报告登出保护状态，不代表重启后仍会存活。

## 通过 SSH 添加机器

使用与传给 SSH 相同的目标格式，包括 SSH 配置中的 Host：

```sh
apc machine add user@host --name box
apc machine ls
apc run --on box --cwd /srv/app cargo test
```

目标可以是以下任意一种：

| 你输入的内容 | ssh 连接目标 |
| --- | --- |
| `vps` | Host `vps`，来自 `~/.ssh/config`（含其用户、端口和密钥） |
| `user@10.0.0.7` | 连接 `10.0.0.7`，用户为 `user`，端口 22 |
| `user@10.0.0.7:2222` | 连接 `10.0.0.7`，用户为 `user`，端口 2222 |
| `ssh://user@10.0.0.7:2222` | 同上，采用 ssh 自身的 URL 形式 |

端口号写在冒号后面，例如 `user@host:2222`；apc 会将其作为 `ssh://user@host:2222` 传给 ssh。
对于常用机器，可以使用 Host 条目将配置集中在一处：

```text
Host box
  HostName 10.0.0.7
  Port 2222
  User user
```

之后只需执行 `apc machine add box` 即可。相同的目标也适用于 Apollo 应用的添加机器对话框，该对话框还会列出 SSH 配置中的 Host。

省略 `--name` 时，会取主机名的第一段作为名称（IP 地址保持完整），并截断至 32 个字符。
已被占用或形似终端 ID 的名称会追加数字后缀：`t14` 会变成 `t14-2`。

机器换了地址时，`apc machine add user@new-host --replace box` 会用它取代 `box`；除非另给名称，否则沿用原名。
新地址有回应后，一步完成；如果出错，`box` 保持原样。它的终端视图会关闭，线路改连新地址。

远端机器需要 core。在交互式终端中，如果远端缺少 apc 或版本过旧无法通信，add 会在复制前询问确认。
在脚本中，使用 `apc machine add user@host --name box --install` 可直接复制而无需询问。
已安装 apollo-core 的机器也可直接使用。当操作系统和 CPU 架构匹配时，会复制你当前的构建；否则（Windows 上始终如此）会使用该版本对应目标平台的发布构建。对于通过 `--via` 连接的 Windows 机器，请自行安装。

SSH 密码、验证码和主机密钥提示需要有人在终端操作，或由一个程序来询问：`apc machine add user@host --askpass <program>`，`apc machine login` 也支持。SSH 把问题作为参数交给该程序，并把它打印的内容当作回答。此时不会询问是否安装：没有 core 的机器会以 `apc_missing` 失败，`--install` 则允许复制。
在 Windows 上，请使用 SSH 密钥或 SSH 代理；apc 在 Windows 上不共享交互式密码登录。

要访问同一主机上独立的 core 会话：

```sh
apc machine add user@host --name sandbox --session scratch
```

会话隔离的是终端和状态，而非权限。参阅[安全与信任](Security-zh-CN)。

## 使用其他连接方式

自定义连接命令会接收一行 shell 命令作为最后一个参数。
它必须原样传递 stdin 和 stdout，且不能有任何交互提示：

```sh
apc machine add --name box --via 'ssh -i /home/me/.ssh/key -o ProxyJump=bastion user@host'
apc machine add --name sandbox --hidden --via 'fly ssh console -a my-app --pty=false -C'
```

该命令在本地机器上运行，这行 shell 命令在目标机器上运行并连接到远端的 apc。
如果该工具需要凭据，请先用它完成登录。
`--hidden` 让短期机器不出现在选择器和应用侧边栏中。它不会删除任何内容：请用 `apc machine rm` 移除该机器。

在 Windows 上，`--via` 是程序及其参数（按 CommandLineToArgvW 拆分，
不经由 shell），远端命令行作为单个参数附加在末尾，且不打开控制台窗口。
双引号可将带空格的可执行文件路径或参数保持为一个整体。
Unix 上仍为 sh 命令行。
请显式写出 `.exe`，或使用 `.cmd` 垫片脚本的完整路径；裸名称
不会搜索 Windows 的其他可执行扩展名（PATHEXT）。
输入带引号的 `--via` 命令时，请使用 PowerShell 7（`pwsh`）：Windows PowerShell 5.1
和 cmd 会破坏嵌套引号。

对于未运行 SSH 服务器的 WSL 发行版：

```powershell
apc machine add --via 'wsl.exe -d Ubuntu -e sh -c' --name wsl
```

### Vercel Sandbox

`sandbox` CLI 不以普通管道传递 stdin，因此需要一个小型辅助脚本：
[`scripts/via/vercel-sandbox.py`](https://github.com/apollo-dev-tools/apollo-core/blob/master/scripts/via/vercel-sandbox.py)（Python 3，支持 macOS 或 Linux）。
请先使用 `sandbox login` 登录，并为沙箱设置足够长的超时时间：
沙箱停止时，其中的终端也会随之停止。

```sh
sandbox create --name my-box --timeout 1h
apc machine add --name my-box --hidden --install --via '/path/to/vercel-sandbox.py my-box'
apc run --bg --on my-box --cwd /vercel/app npm run build
```

## 本地与远端分别运行什么

本地 core 维护机器连接，并汇总终端列表和事件。
远端 core 持有其程序、终端历史和文件。
本地名称（如 `box`）只是你为该连接起的名字，并不要求与远端主机名一致。

```sh
apc run --bg --on box --cwd /srv/app --name build cargo build
apc ls
apc read box/build --lines 100
apc attach box/build
```

返回的地址（如 `box/t3`）指向 box 上的某个终端。
从本地发送输入、读取、等待或附着时，请使用完整地址。
按 Ctrl+\ 可退出附着的终端，而不会结束其程序。

除非指定工作目录，否则远端路径默认从远端用户主目录开始。
本地路径从当前目录开始。建议显式写出远端路径。

### 智能体在远端启动助手

本地的智能体可以用 `apc run --bg --on box` 在 box 上启动助手。它与本机上的子智能体一样：

- 启动者会收到它的通知，也可以等待它。
- 它在 `apc get $APC_TERMINAL_ID` 的 `parent` 中找到启动者，并用 `apc send <parent> "..."` 报告。启动者的地址 `t7` 在那里指的是另一个终端。
- Apollo app 和 Apollo TUI 在同一个工作区中把它显示在启动者下方。
- 它随启动者一起结束。如果那时 box 离线，它会在 box 恢复后立即结束。如果其间本地的 core 重新启动过，它会在没有启动者的情况下继续运行。
- 如果带有标签 `apollo.space`，其值为工作区[标识](Layout-zh-CN#跨多台机器的工作区)的 id，它会在那里得到自己的标签页。客户端给它标签页之后，它就不依赖启动者继续运行。用 `--outlive-parent` 启动时，从一开始就是如此。

## 在远端使用你的 SSH 密钥

在 box 上的终端里，`git push` 或 `ssh` 可以使用你本地 SSH 代理中的密钥。
请在 SSH 配置中为该机器开启代理转发。core 绝不会自行开启：

```text
Host box
  ForwardAgent yes
```

之后 box 上的程序会得到一个始终不变的 `SSH_AUTH_SOCK`。
在你连接期间，它通向你的代理。重新连接后它会再次可用，一直在运行的程序也一样。
有多个连接时，使用最新且其代理能应答的那个。
一个都不剩时，它通向 box 上 core 启动时自带的代理（如果有）。

在转发任何代理之前启动的程序会保留原有的值。请重新启动它。
为单个程序给出的值优先：`apc exec --env SSH_AUTH_SOCK=...`，或 API 中的 `env`。
这适用于 Linux 和 macOS 机器之间，不适用于 Windows 目标机器。
请先阅读[谁可以使用你的密钥](Security-zh-CN#转发的-ssh-代理)。

## 无需终端的命令与文件操作

需要短命令的精确输出时，使用 exec：

```sh
apc exec --on box --cwd /srv/app git diff
printf 'hello\n' | apc exec -i --on box cat
```

读取和精确编辑远端文件时，使用 file：

```sh
apc file read --on box /srv/app/src/main.rs --offset 1 --limit 100
apc file edit --on box /srv/app/config.txt --old 'port=3000' --new 'port=4000'
apc file write --on box /srv/app/note.txt < note.txt
```

查看那里的目录或路径。不给出路径时，`ls` 列出主目录：

```sh
apc file ls --on box '~/app'
apc file stat --on box /srv/app/config.txt
```

请给 `~` 加引号，否则你自己的 shell 会把它替换成本机的主目录。

write 会替换整个文件，并在需要时创建父目录。
edit 要求旧文本在文件中恰好出现一次；如果找不到或出现多次，请补充上下文。
一次进行多处编辑时可重复传入 old/new 参数对，所有编辑要么全部成功，要么全部不生效。
`apc put box/build ./report.txt` 会将本地文件发送到该终端旁，并打印文件的存放路径。
文件会分小块传输，因此在慢速链路上，向该机器输入和其他调用仍可继续，
传输会按链路需要的时间完成。

## 暂时不连接某台机器

```sh
apc machine disconnect box
apc machine connect box
```

执行 disconnect 后，core 会关闭到 box 的链路，并且不再拨号，重启后也是如此。
box 保留其名称，并在 `apc machine ls` 中显示为 `disconnected`。它的终端会从你的列表中消失，
本地对这些终端的查看会结束。程序会在远端继续运行。
connect 会向 box 拨号，并恢复它的终端。

这也适用于你的网络中的设备。它仍是成员，它向本机打开的链路也会保留。

## 故障排查

- 先检查 `apc machine ls`。它会显示连接状态和上次观测到的对应 apollo-core 版本。
- 如果 SSH 再次需要密码或验证码，请在终端中运行 `apc machine login box`。在 Windows 上，先修复密钥，再使用 login 重新连接。
- 如果缺少 apc 或版本不兼容，使用 `apc machine update box` 将当前 apc 复制过去并重启远端 core。其终端会继续运行。这项工作由 core 完成，你离开后也会继续；`apc machine ls` 会显示进度。
- 如果更新提示本机的 apc 已被替换，请先运行 `apc server restart`。core 只发送它正在运行的构建。
- 链路中断时，复制会从中断处继续。如果最终仍然失败，错误信息会说明已送达多少。
- 如果连接立即关闭，请检查远端登录是否向 stdout 打印了多余文本。该连接承载的是字节协议，而非终端会话。
- 使用自定义连接时，请确认它原样传递字节且不会产生提示。不要请求远端 PTY。
- 如果套接字路径过长，请使用更短的会话名称或套接字路径。参阅[状态与端点](Security-zh-CN#状态与端点)。

机器添加后，连接断开时 core 会自动重试。如果 SSH 认证失败，
它会显示 `needs_login`，并在 2 分钟后重试，接着 5 分钟后重试，此后每 10 分钟重试一次。
在终端中运行 `apc machine login box` 可立即登录并重连。
连接成功后会重置这些延迟。恢复后重新附着即可。
要在本地移除该连接，请使用 `apc machine rm box`。这不会停止远端终端。
