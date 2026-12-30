# 安装

[English](Install)

## 安装 apollo-core

命令是 `apollo-core`，`apc` 是它的简称。两者作用相同，示例使用简称。

Linux 和 macOS：

```sh
curl -fsSL https://github.com/ForYouzi/apollo-core/releases/latest/download/install.sh | sh
```

Windows（PowerShell）：

```powershell
powershell -c "irm https://github.com/ForYouzi/apollo-core/releases/latest/download/install.ps1 | iex"
```

提供 Linux 的 x86_64 与 aarch64 构建版本、面向 Apple 芯片的 macOS 构建版本，以及 Windows 的 x86_64 构建版本。没有面向 Intel Mac 的构建版本。Linux 构建为静态链接。在 Windows 上，模板需要 PATH 中存在 `sh`，例如 Git for Windows 提供的版本；带引号的命令行由 `cmd.exe` 运行。

主程序位于 `~/.local/bin/apollo-core`（Windows 上为 `%LOCALAPPDATA%\Programs\apollo-core\apollo-core.exe`）。同一目录下的 `apc` 是指向它的链接。如果链接丢失，请再次运行安装程序。`APC_INSTALL_DIR` 用于指定其他目录，`APC_VERSION=0.0.1` 用于指定其他版本。

安装程序绝不替换其他程序。如果该处已有其他名为 `apollo-core` 的程序，安装程序会停止，不做任何更改。如果该处已有其他名为 `apc` 的程序，它会保留，此时只安装 `apollo-core`。

## macOS

构建版本采用临时签名（ad hoc），未使用 Apple Developer ID 签名。上述安装命令可直接运行。通过浏览器下载的文件会被 macOS 拦截，请改用该命令安装。

在你的主目录下，core 会安装为 `Apollo Core.app`，当终端中的程序请求权限时，macOS 会显示此名称。更新后，macOS 可能会再次询问权限。

## 更新

```sh
apc update
apc update --version 0.0.1
```

运行中的终端会继续运行。第二种形式会使用该版本；当前版本相同或更新时，不做任何更改。

v0.0.1 只有 `apc` 这一个名称。从它更新后，两个名称都会存在。`apc update --version 0.0.1 --force` 会退回该版本，此时只剩下 `apc`。

## 环境

当命令或应用启动已停止的 core 时，Linux 和 macOS 会加载非交互式登录 shell 的导出变量，包括 macOS 上的 `.zprofile` 设置。登录 shell 的 PATH 优先，仅在调用方 shell 中存在的目录会追加到末尾。通过 systemd 或 launchd 启动时，也会保留用户服务管理器的设置，但登录导出变量优先。在 Windows 上，程序使用用户和系统环境变量，包括 PATH。

当 SSH 或 `--via` 连接启动已停止的 core 时，还会保留该连接远端设置的变量。Linux 和 macOS 上的登录导出变量以及 Windows 上的用户和系统设置优先。重新连接不会改变正在运行的 core 的环境。崩溃后，恢复起来的 core 可能缺少连接变量，直到你将其停止并重新连接。使用不同凭据的连接请使用单独的会话。

更新和 `apc server restart` 会保留正在运行的 core 的环境。对已停止的 core 使用 `apc server start`，或使用 `apc server restart --fresh`，可采用 core 外部 shell 的环境。如果更新在没有已保存环境的情况下隐式启动新进程，则使用平台默认环境。

如果保存失败，重启仍会继续，并按上述启动规则加载环境。已保存的设置会在三分钟后过期，且在 Linux 或 macOS 上无法跨系统重启保留。在 Windows 上，若重启因系统快速重启而中断，这些设置仍可复用一次。普通的 SIGTERM 会保留终端和屏幕，但不会保存设置。新的启动器仍会决定会话的位置，并在 macOS 上决定其通过 SSH 还是 launchd 启动。
