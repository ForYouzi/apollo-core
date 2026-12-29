# Install

[简体中文](Install-zh-CN)

## Install apollo-core

Linux and macOS:

```sh
curl -fsSL https://github.com/ForYouzi/apollo-core/releases/latest/download/install.sh | sh
```

Windows (PowerShell):

```powershell
powershell -c "irm https://github.com/ForYouzi/apollo-core/releases/latest/download/install.ps1 | iex"
```

There are builds for Linux and macOS on x86_64 and aarch64, and for Windows on x86_64. Linux builds are static. On Windows, templates need `sh` on PATH, such as Git for Windows provides; a quoted command line runs in `cmd.exe`.

You find it at `~/.local/bin/herdr-core` (Windows: `%LOCALAPPDATA%\Programs\herdr-core\herdr-core.exe`). `apc` and `hc` are links beside it. A link is not made when a program of that name is already on PATH, and an existing file is never replaced. `HC_INSTALL_DIR` picks another folder, and `HC_VERSION=0.0.1` another version.

If herdr-core is installed there, apollo-core takes its place. Its terminals keep running, and state and settings stay where they are.

## macOS

Builds are signed ad hoc, not with an Apple Developer ID. The install command above works as it is. A file you download in a browser is held back by macOS; use the command instead.

Under your home folder, core is installed as `Herdr Core.app`, which is the name macOS shows when a program in a terminal asks for access. After an update macOS may ask again.

## Update

```sh
apc update
apc update --version 0.0.1
```

Running terminals keep running. The second form takes that version, and does nothing when this one is as new or newer. Coming from herdr-core, run the install command: `hc update` there fetches herdr-core.

## Versions

`apc --version` prints two numbers: the release, such as 0.0.1, and the herdr-core it matches, such as 0.1.23. Apps check the second, so `hc --version` prints only that one. `hc update --version` is what apps use, and is satisfied when either number is high enough.

## Environment

When a command or app starts a stopped core, Linux and macOS load exports from
your non-interactive login shell, including macOS `.zprofile` settings. Login
PATH takes precedence. Directories available only in the calling shell are
appended. Starts through systemd or launchd also keep settings from the user
service manager, with login exports taking precedence. On Windows, programs
use the user and system environment, including PATH.

When an SSH or `--via` connection starts a stopped core, it also keeps variables
set on the remote side of that connection. Login exports on Linux and macOS
and user and system settings on Windows take precedence. Reconnecting leaves
the running core's environment alone. After a crash, the recovered core may
lack connection variables until you stop it and reconnect.
Use separate sessions for connections with different credentials.

Updates and `apc server restart` keep the running core's environment.
Use `apc server start` for a stopped core or `apc server restart --fresh` to
adopt the environment of a shell outside core.
An update that starts the replacement implicitly without a saved environment
uses the platform defaults.

If saving fails, the restart still goes ahead using the start rules above.
Saved settings expire after three minutes and cannot carry over to another boot
on Linux or macOS. On Windows, a restart cut short by a fast reboot can reuse them
once. A plain SIGTERM keeps terminals and screens, but does not save settings.
The new launcher still chooses the session's location and, on macOS, whether it
starts from SSH or launchd.
