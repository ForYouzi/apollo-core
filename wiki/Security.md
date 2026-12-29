# Security and trust

[简体中文](Security-zh-CN)

Core runs commands with your account's access. It is not a sandbox or a permission broker for agents.
Anyone who can connect to its API can run commands, read and change files, and control its terminals with that access.

## What runs

The CLI starts a background core when it needs one.
Holder processes own the terminals so a core restart or update can leave programs running.
Programs run as the account that runs core, with its filesystem and network access.
Templates are shell commands and opening instructions, not isolation rules.

Do not run core as root or as an administrator unless you intend to give its clients that access.
A status of blocked can prevent a normal send, but it is not an access boundary against another client.

## Who can connect

On Unix, core listens on a local Unix socket, not a public TCP port.
It creates its state and socket directories with mode 0700.
It does not repair permissions on directories that already exist.
Its sockets, for clients and for holders, have mode 0600 from the moment they exist, whatever the umask or the directory.
Core and holders also ask the system who connects. They hang up on everyone but your account and root, before reading anything.
`apc` checks the same of the socket it connects to.
Keep custom socket paths in directories only your account can enter: in an open one, others can still replace the socket.
There is no separate API password or per-client permission check.
Other programs running as your account are part of the trust boundary.

On Windows, core uses named pipes. Their access rules allow the current account and SYSTEM.
The integrity label prevents a lower-integrity process from controlling an elevated core.
See [Windows: an elevated core](#windows-an-elevated-core) for the exception.
A state directory that core creates is open only to that account and SYSTEM. It does not change one that already exists.

Do not expose the socket or forward the raw API to people you would not trust with a shell on that machine.

## Windows: an elevated core

A core started as administrator, or over SSH as one, is elevated. It refuses programs that aren't elevated, such as the desktop app. To let them in, stop it and start it from an elevated terminal with:

```sh
apc server start --allow-unelevated-clients
```

**This gives every program of this account the rights of the elevated core.** Any of them can then run commands as administrator, without a prompt. Leave it off unless you want exactly that.

- It is off by default, and no file or variable turns it on.
- Another account, anything below a normal program (a browser's sandbox), and other sessions stay out. Holder pipes stay closed too.
- It lasts through `apc server restart` and `apc update`, whoever asks for them. The core then starts the next one itself, elevated, from its own program file.
- Going back to v0.0.1 while it is on leaves no core running: that version doesn't know the option. Stop the core first.
- It ends when the core stops or crashes, and with `apc server restart --fresh`.
- `server.status` has `unelevated_clients: true` while it is on.
- It is refused with `usage` on Unix and in a terminal that isn't elevated, and with `refused` when a core already runs without it.

## Sessions

The default session is named default.
Setting `APC_SESSION` selects a separate core, terminals, and state directory. A socket set with `APC_SOCKET` or in the config is used for every session, so leave it unset when you need them apart:

```sh
APC_SESSION=scratch apc ls
```

`apc server ls` lists every session of your account: its state, its socket, and how many terminals are live.
It starts no core and creates nothing. It works over SSH too:

```sh
ssh box apc server ls --json
```

- `running`: its core answers.
- `stopped`: nobody listens on its socket, and no core has its lock.
- `unknown`: that can't be told, and `why` says what is in the way: you have no access to it, nothing answered within a second, or a core is just starting or stopping.

`apc server rm <session>` deletes a stopped session: its state folder and what is left of its sockets.
That includes its documents, its saved screens, the machines it added, and its credentials for an Apollo Network, but not its membership there. It can't be undone.

- It first takes the locks a core needs to start, so none can start meanwhile.
- It refuses a session that is running, starting or `unknown`, and one whose programs still run although its core is gone.
- It refuses a folder that is a link, one without a sign that a core made it, and one with something else in it: a socket of another session, your config or templates, or apc itself. A link inside the folder is deleted, not what it leads to.
- It refuses the default session, and a session with kept terminals that wait to come back, unless you add `--force`. That option helps with nothing else.
- A socket that another session uses too stays. Of the others, only those go on which nobody listens. `left` in the answer names what had to stay, and why.
- The folder first gets a mark, the file `removing`, and the name ` removing <session>`, so a removal that breaks off never leaves half a session. `apc server ls` then says so in `why`, and the same command ends it. A folder with that name but without the mark stays. A new session can have the name meanwhile.

Sessions are useful for tests and separate sets of work.
They are not security boundaries: another process under the same account can select the same session.
Config and templates are shared across sessions in the same config home.
Tests should also use scratch XDG directories so they do not touch your real state or config.

## Remote trust

SSH handles login, host keys, and encryption. Core carries its protocol through that connection.
A custom connection command must provide its own trust and transport guarantees.
Core does not add another encryption layer or authenticate a remote user itself.

Adding a machine gives local clients access to its apc account's commands, files, and terminals.
Trust the destination, the SSH target, and any custom connection command.
Machine installation or update copies executable code there and restarts that session's core.
Forgetting a machine removes the connection here, not its remote programs or state. For a device of an Apollo Network, `apc machine rm` also revokes its membership; `--ssh` removes only an SSH entry.
See [machines](Machines).

## Forwarded SSH agent

Forwarding your SSH agent lets programs on that machine use your keys while you are connected.
They can't copy the keys, but they can log in and sign as you.
Core never turns forwarding on: your SSH config does. Turn it on only for machines you trust.

When an SSH login brings an agent, `apc connect` lends it to all programs of that core session, not only to yours.
So everybody who can run programs there as that account can use it: other clients, agents, and network devices with access.
It ends with your connection. Root on that machine can always use it.

Core accepts only a socket of its own account, with no other user's folder on the way.
Programs reach it through a link beside core's socket, `<session>.sock.ssh-agent`.
Core uses no agent when others can enter that folder.
A login from the same machine brings no agent, since the two could then lead to each other. It isn't lent to other programs, but a core which that login started has it in its environment, and so have its programs.
Core connects to an agent to see whether it is there, waits up to a second whether it hangs up, and closes the connection. It never sends it a request.
It does so when it chooses an agent, when a program starts, and every 30 seconds, since an agent can die while its connection stays up.
A `--via` command is yours, and core doesn't change it: two machines that forward core's link to each other that way lead to each other, and requests to that agent never end.
See [machines](Machines#use-your-ssh-keys-there).

## State and endpoints

| Item | Default |
| --- | --- |
| Unix state | `~/.local/state/apollo-core/<session>/` |
| Unix config | `~/.config/apollo-core/config.toml` |
| Windows state | `%LOCALAPPDATA%\apollo-core\<session>\` |
| Windows config | `%APPDATA%\apollo-core\config.toml` |
| Templates | A templates directory beside the config file |

`XDG_STATE_HOME` and `XDG_CONFIG_HOME` override the state and config homes on both platforms.
On Unix, sockets live under `$XDG_RUNTIME_DIR/apollo-core/` when set.
Otherwise core uses `/run/user/<uid>/apollo-core/` if that runtime directory exists, then falls back to the session's state directory.
The client socket is named `<session>.sock`; holder sockets sit beside it.
On Windows, pipe names include the account name and session.

`APC_SOCKET` overrides the client endpoint. Otherwise the socket setting in config can override it.
A custom endpoint does not move the state directory.
Keep Unix socket paths short; the OS limits their length.

State includes terminal records, saved screens and history, machine connections, peer records, and API documents.
Core and holder [logs](Usage#logs) also live there. They hold no terminal output, but other files there do. Treat the whole directory as private: terminal output and saved screens may contain secrets.
A log over 8 MB is moved to `core.log.1` or `holder.log.1`, in place of the older one, and a new log begins. Core checks this when it starts and every five minutes, and moves a log at most once an hour. By then every holder has gone on to the new one. A holder that was stopped for longer than that can lose lines.
A holder of v0.0.1 can't move to a new log. While one runs, or core can't reach one, `holder.log` stays as it is and can grow.
State is not encrypted by core. Removing state is destructive, not a way to stop running programs safely.

## Updates and signing

```sh
apc update
apc update --version 0.0.1
```

The version form takes at least that version. It never goes back: a newer one stays.
Updates restart the core while holders keep the terminals running.
An update may also restart an older running core when the installed binary is already current.

Release installers and updates download a manifest and check the archive's SHA-256 against it.
The default release service is GitHub Releases of `ForYouzi/apollo-core`, over HTTPS.
This trusts the release service and HTTPS; a checksum is not an independently signed release manifest.
The manifest is not verified with a separate signing key.

Windows builds are not signed. Windows may warn about them or block them.

`apc update --from /path/to/apollo-core` installs a local build instead of downloading one.
Only use a build you trust. The updater's compatibility checks are not a review of its code.

On macOS, a release installs as `Apollo Core.app` when it goes under your home folder and you are not root. The app is signed ad hoc: `codesign` checks that it is whole and has the identifier `io.github.foryouzi.apollo-core`, but the signature does not say who made it. The checksum does the rest, so you trust GitHub and this repository.
Once core runs from the app, an update will not replace it with a bare executable.
As root or outside your home folder, the plain `apollo-core` executable is installed, checked by its SHA-256.

`APC_RELEASES_URL` names another server. That server is trusted as it is.

## Report a vulnerability

Please report security bugs privately through GitHub's [Report a vulnerability](https://github.com/ForYouzi/apollo-core/security/advisories/new). Don't open a public issue with exploit details.

Include `apc --version`, your OS, whether the problem is local or remote, steps to reproduce, and the impact you expect. Remove secrets from logs and examples.

Only the latest release is supported. A bug that apollo-core has too is also theirs to know: we pass it on privately.
