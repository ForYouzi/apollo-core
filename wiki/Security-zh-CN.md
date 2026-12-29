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
自定义套接字路径应放在只有你账户可以进入的目录中。
core 没有独立的 API 密码，也不做按客户端区分的权限检查。
以你同一账户运行的其他程序都属于同一信任边界。

在 Windows 上，core 使用命名管道，其访问规则允许当前账户和 SYSTEM 访问。
完整性标签会阻止低完整性进程控制提权运行的 core。
core 创建的状态目录只允许该账户和 SYSTEM 访问。已经存在的目录，core 不会更改其权限。

如果你不信任某人在该机器上拥有 shell，就不要向其暴露套接字或转发原始 API。

## 会话

默认会话名为 default。
设置 `HC_SESSION` 可选择独立的 core、终端和状态目录。通过 `HC_SOCKET` 或配置设置的套接字会用于所有会话，因此需要隔离时请不要设置它：

```sh
HC_SESSION=scratch apc ls
```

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
移除机器只会删除本地的连接记录，不会删除远端程序或状态。对于 Herdr Network 中的设备，`apc machine rm` 还会撤销其成员资格；`--ssh` 只移除 SSH 条目。
参阅[机器](Machines-zh-CN)。

## 状态与端点

| 项目 | 默认值 |
| --- | --- |
| Unix 状态 | `~/.local/state/herdr-core/<session>/` |
| Unix 配置 | `~/.config/herdr-core/config.toml` |
| Windows 状态 | `%LOCALAPPDATA%\herdr-core\<session>\` |
| Windows 配置 | `%APPDATA%\herdr-core\config.toml` |
| 模板 | 配置文件同级的 templates 目录 |

`XDG_STATE_HOME` 和 `XDG_CONFIG_HOME` 在两个平台上都会覆盖状态和配置的主目录。
在 Unix 上，设置了 XDG_RUNTIME_DIR 时，套接字位于 `$XDG_RUNTIME_DIR/herdr-core/` 下。
否则，如果该运行时目录存在，core 会使用 `/run/user/<uid>/herdr-core/`，再否则回退到会话的状态目录。
客户端套接字命名为 `<session>.sock`，holder 套接字位于其旁。
在 Windows 上，管道名称包含账户名和会话名。

`HC_SOCKET` 会覆盖客户端端点；否则可通过配置中的 socket 设置覆盖。
自定义端点不会移动状态目录。
Unix 套接字路径应保持简短，操作系统对其长度有限制。

状态目录包含终端记录、保存的屏幕与历史、机器连接、对等节点记录以及 API 文档。
core 和 holder 的日志也存放在这里。请将整个目录视为私密数据：终端输出和保存的屏幕可能包含机密信息。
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

`apc update --from /path/to/herdr-core` 会安装本地构建而不从网络下载。
请仅使用你信任的构建。更新程序的兼容性检查并不是对其代码的审查。

在 macOS 上，如果安装到你的主目录下且当前不是 root，发布版会安装为 `Herdr Core.app`。该应用采用临时签名（ad hoc）：`codesign` 会检查应用是否完整且标识符为 `dev.herdr.core`，但该签名不表明制作者身份。其余验证由校验和完成，因此你信任的是 GitHub 和本仓库。
使用其他团队证书签名的构建会被拒绝，但 Herdr 自身的证书除外。
一旦 core 从该应用运行，更新就不会将其替换为裸可执行文件。
如果以 root 身份或安装到主目录之外，则会安装普通的 `herdr-core` 可执行文件，并通过 SHA-256 校验。

`HERDR_RELEASES_URL` 用于指定其他服务器，该服务器会按原样受到信任。

## 报告漏洞

请通过 GitHub 的 [Report a vulnerability](https://github.com/ForYouzi/apollo-core/security/advisories/new) 私下报告安全漏洞。不要在公开 Issue 中附带漏洞利用细节。

请在报告中附上 `apc --version`、操作系统、问题是本地还是远端、复现步骤以及预期影响。请先从日志和示例中移除机密信息。

仅支持最新发布版本。如果 herdr-core 也存在同一漏洞，他们同样需要知晓：我们会私下转告。
