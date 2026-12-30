# Install

[简体中文](Install-zh-CN)

## Install apollo-core

The command is `apollo-core`; `apc` is short for it. Both do the same, and the examples use the short one.

Linux and macOS:

```sh
curl -fsSL https://github.com/ForYouzi/apollo-core/releases/latest/download/install.sh | sh
```

Windows (PowerShell):

```powershell
powershell -c "irm https://github.com/ForYouzi/apollo-core/releases/latest/download/install.ps1 | iex"
```

There are builds for Linux on x86_64 and aarch64, for macOS on Apple silicon, and for Windows on x86_64. There are none for Intel Macs. Linux builds are static. On Windows, templates need `sh` on PATH, such as Git for Windows provides; a quoted command line runs in `cmd.exe`.

You find it at `~/.local/bin/apollo-core` (Windows: `%LOCALAPPDATA%\Programs\apollo-core\apollo-core.exe`). Beside it is `apc`, a link to it. Run the installer again when the link is missing. `APC_INSTALL_DIR` picks another folder, and `APC_VERSION=0.0.1` another version.

Another program is never replaced. If one called `apollo-core` is there, the installer stops and changes nothing. If one called `apc` is there, it stays, and only `apollo-core` is installed.

## macOS

Builds are signed ad hoc, not with an Apple Developer ID. The install command above works as it is. A file you download in a browser is held back by macOS; use the command instead.

Under your home folder, core is installed as `Apollo Core.app`, which is the name macOS shows when a program in a terminal asks for access. After an update macOS may ask again.

## Update

```sh
apc update
apc update --version 0.0.1
```

Running terminals keep running. The second form takes that version, and does nothing when this one is as new or newer.

v0.0.1 is only called `apc`. After an update from it, both names are there. `apc update --version 0.0.1 --force` goes back to it: then only `apc` is left.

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
