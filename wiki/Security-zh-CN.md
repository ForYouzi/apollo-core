# 安全与信任

[English](Security)

core 以你当前账户的权限运行命令。它不是沙箱，也不是智能体的权限代理。
任何能连接到其 API 的人都拥有同等权限，可以运行命令、读取和修改文件以及控制终端。

## 运行内容

CLI 在需要时会在后台启动 core。
holder 进程持有终端，因此重启或更新 core 时程序仍可继续运行。
程序以运行 core 的账户身份执行，并拥有该账户的文件系统和网络访问权限。
模板只是 shell 命令和开场指令，并非隔离规则。

除非你有意向客户端授予相应权限，否则不要以 root 或管理员身份运行 core。
blocked 状态可以阻止普通发送，但并不是防范其他客户端的访问边界。

## 谁可以连接

在 Unix 上，core 监听本地 Unix 套接字，而不是公开的 TCP 端口。
它以 0700 权限创建状态目录和套接字目录。
它不会修复已存在目录的权限。
它的套接字，无论供客户端还是 holder 使用，从创建的那一刻起权限就是 0600，与 umask 和所在目录无关。
core 和 holder 还会向系统查询连接者的身份。除你的账户和 root 外，对其他任何人都会在读取任何内容之前断开连接。
`apc` 也会对它所连接的套接字做同样的检查。
自定义套接字路径应放在只有你账户可以进入的目录中：在开放的目录里，其他人仍可以替换套接字。
core 没有独立的 API 密码，也不做按客户端区分的权限检查。
以你同一账户运行的其他程序都属于同一信任边界。

在 Windows 上，core 使用命名管道，其访问规则允许当前账户和 SYSTEM 访问。
完整性标签会阻止低完整性进程控制提权运行的 core。
例外情况见 [Windows：提权运行的 core](#windows提权运行的-core)。
core 创建的状态目录只允许该账户和 SYSTEM 访问。已经存在的目录，core 不会更改其权限。

如果你不信任某人在该机器上拥有 shell，就不要向其暴露套接字或转发原始 API。

## Windows：提权运行的 core

以管理员身份启动的 core，或以管理员账户通过 SSH 启动的 core，是提权运行的。它会拒绝未提权的程序，例如桌面应用。要允许它们连接，请先停止该 core，再在提权的终端中这样启动：

```sh
apc server start --allow-unelevated-clients
```

**这会让该账户的每个程序都拥有这个提权 core 的权限。** 它们中的任何一个都可以以管理员身份运行命令，而且不会有提示。除非这正是你想要的，否则不要开启。

- 默认关闭，任何文件或环境变量都不能开启它。
- 其他账户、级别低于普通程序的进程（如浏览器沙箱）以及其他会话仍被拒绝。holder 的管道同样保持关闭。
- 无论由谁发起，`apc server restart` 和 `apc update` 之后它仍然有效。此时由 core 自己用它的程序文件启动下一个提权的 core。
- core 停止或崩溃，或执行 `apc server restart --fresh` 后，它即失效。
- 开启期间，`server.status` 中有 `unelevated_clients: true`。
- 在 Unix 上或未提权的终端中，会以 `usage` 拒绝；如果已有 core 在运行且未开启它，会以 `refused` 拒绝。

## 会话

默认会话名为 default。
设置 `APC_SESSION` 可选择独立的 core、终端和状态目录。通过 `APC_SOCKET` 或配置设置的套接字会用于所有会话，因此需要隔离时请不要设置它：

```sh
APC_SESSION=scratch apc ls
```

`apc server ls` 会列出你账户下的所有会话：core 是否在运行、套接字路径，以及存活终端的数量。
它不会启动 core，也不会创建任何内容。通过 SSH 同样可用：

```sh
ssh box apc server ls --json
```

一秒内没有应答的 core 视为已停止。

会话适合用于测试或区隔不同的工作集。
它们不是安全边界：同一账户下的其他进程也可以选择同一个会话。
同一配置主目录下的各会话共享配置和模板。
测试时还应使用临时的 XDG 目录，以免触动你真实的状态或配置。

## 远端信任

SSH 负责登录、主机密钥和加密，core 通过该连接传输协议。
自定义连接命令必须自行提供信任和传输保障。
core 不会额外添加加密层，也不会自行验证远端用户身份。

添加机器后，本地客户端即可访问该机器上 apc 对应账户的命令、文件和终端。
请确保信任目标机器、SSH 目标以及任何自定义连接命令。
安装或更新机器会将可执行代码复制到远端，并重启该会话的 core。
移除机器只会删除本地的连接记录，不会删除远端程序或状态。对于 Apollo Network 中的设备，`apc machine rm` 还会撤销其成员资格；`--ssh` 只移除 SSH 条目。
参阅[机器](Machines-zh-CN)。

## 转发的 SSH 代理

转发 SSH 代理后，在你连接期间，该机器上的程序可以使用你的密钥。
它们无法复制密钥，但可以以你的身份登录和签名。
core 绝不会开启转发：这由你的 SSH 配置决定。请只为你信任的机器开启。

SSH 登录带来代理时，`apc connect` 会将它借给该 core 会话的所有程序，而不只是你的程序。
因此，能以该账户在那里运行程序的任何人都可以使用它：其他客户端、智能体，以及有访问权限的网络设备。
它随你的连接一起结束。该机器上的 root 始终可以使用它。

core 只接受属于自身账户的套接字，且途中不能经过其他用户的目录。
程序通过 core 套接字旁的链接 `<session>.sock.ssh-agent` 访问它。
如果其他用户可以进入该目录，core 不使用任何代理。
从同一台机器登录不会带来代理，否则两者可能互相指向对方。
由 SSH 登录启动的 core 不会自行把该登录的代理转发给其他机器：它随该登录一起结束。
core 只检查代理是否应答，并立即关闭该连接，绝不会向它发送请求。
参阅[机器](Machines-zh-CN#在远端使用你的-ssh-密钥)。

## 状态与端点

| 项目 | 默认值 |
| --- | --- |
| Unix 状态 | `~/.local/state/apollo-core/<session>/` |
| Unix 配置 | `~/.config/apollo-core/config.toml` |
| Windows 状态 | `%LOCALAPPDATA%\apollo-core\<session>\` |
| Windows 配置 | `%APPDATA%\apollo-core\config.toml` |
| 模板 | 配置文件同级的 templates 目录 |

`XDG_STATE_HOME` 和 `XDG_CONFIG_HOME` 在两个平台上都会覆盖状态和配置的主目录。
在 Unix 上，设置了 XDG_RUNTIME_DIR 时，套接字位于 `$XDG_RUNTIME_DIR/apollo-core/` 下。
否则，如果该运行时目录存在，core 会使用 `/run/user/<uid>/apollo-core/`，再否则回退到会话的状态目录。
客户端套接字命名为 `<session>.sock`，holder 套接字位于其旁。
在 Windows 上，管道名称包含账户名和会话名。

`APC_SOCKET` 会覆盖客户端端点；否则可通过配置中的 socket 设置覆盖。
自定义端点不会移动状态目录。
Unix 套接字路径应保持简短，操作系统对其长度有限制。

状态目录包含终端记录、保存的屏幕与历史、机器连接、对等节点记录以及 API 文档。
core 和 holder 的日志也存放在这里。请将整个目录视为私密数据：终端输出和保存的屏幕可能包含机密信息。
超过 8 MB 的日志会移到 `core.log.1` 或 `holder.log.1`，替换其中更早的那份，然后开始新的日志。core 在启动时以及此后每五分钟检查一次，每份日志每小时最多移动一次。到那时，每个 holder 都已改用新日志。如果某个 holder 被暂停的时间超过一小时，它的日志可能会丢失几行。
v0.0.1 的 holder 无法切换到新日志。只要还有这样的 holder 在运行，或有 core 连接不上的 holder，`holder.log` 就保持原样，并可能继续变大。
core 不会对状态加密。删除状态目录具有破坏性，并不是安全停止运行中程序的方法。

## 更新与签名

```sh
apc update
apc update --version 0.0.1
```

指定版本表示至少使用该版本，绝不会降级：已安装的更新版本会保留。
更新会重启 core，同时 holder 会保持终端继续运行。
即使已安装的二进制文件已是最新，更新也可能会重启正在运行的旧版 core。

发布安装程序和更新器会下载清单文件，并对照其中的 SHA-256 校验压缩包。
默认发布服务为通过 HTTPS 访问的 `ForYouzi/apollo-core` GitHub Releases。
这一机制信任发布服务和 HTTPS；校验和并不等同于独立签名的发布清单。
清单本身不会使用单独的签名密钥验证。

Windows 构建未经签名，Windows 可能会发出警告或阻止运行。

`apc update --from /path/to/apc` 会安装本地构建而不从网络下载。
请仅使用你信任的构建。更新程序的兼容性检查并不是对其代码的审查。

在 macOS 上，如果安装到你的主目录下且当前不是 root，发布版会安装为 `Apollo Core.app`。该应用采用临时签名（ad hoc）：`codesign` 会检查应用是否完整且标识符为 `io.github.foryouzi.apollo-core`，但该签名不表明制作者身份。其余验证由校验和完成，因此你信任的是 GitHub 和本仓库。

一旦 core 从该应用运行，更新就不会将其替换为裸可执行文件。
如果以 root 身份或安装到主目录之外，则会安装普通的 `apc` 可执行文件，并通过 SHA-256 校验。

`APC_RELEASES_URL` 用于指定其他服务器，该服务器会按原样受到信任。

## 报告漏洞

请通过 GitHub 的 [Report a vulnerability](https://github.com/ForYouzi/apollo-core/security/advisories/new) 私下报告安全漏洞。不要在公开 Issue 中附带漏洞利用细节。

请在报告中附上 `apc --version`、操作系统、问题是本地还是远端、复现步骤以及预期影响。请先从日志和示例中移除机密信息。

仅支持最新发布版本。如果 apollo-core 也存在同一漏洞，他们同样需要知晓：我们会私下转告。
