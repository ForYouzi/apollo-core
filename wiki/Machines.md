# Machines

[简体中文](Machines-zh-CN)

Run a program on another machine and come back to it from here.
The program lives there. On Linux with systemd, apc tries to enable lingering
so it survives your last login ending. If the server refuses and logind has a finite stop delay,
adding still succeeds with a warning and `apc machine ls` shows `! stops at logout`.
Run the suggested `sudo loginctl enable-linger -- <user>` on that machine once.
The warning clears automatically when an administrator enables it.

The API reports `keeps_running_after_logout` and `logout_linger_user` in
`hello`, `server.status` and machine results. False means lingering is off
and logind has a finite user stop delay. An infinite or unreadable delay
returns null, as do other OSes. Checks run in the background
at startup, after the core's own enable attempt, and about every minute.
Until the first check finishes, the result is null.
This reports logout protection, not survival across a reboot.

## Add a machine over SSH

Use the same target you would give SSH, including a Host from your SSH config:

```sh
apc machine add user@host --name box
apc machine ls
apc run --on box --cwd /srv/app cargo test
```

The target can be any of these:

| You write | ssh connects to |
| --- | --- |
| `vps` | the Host `vps` from `~/.ssh/config` (its user, port and key) |
| `user@10.0.0.7` | `10.0.0.7` as `user`, on port 22 |
| `user@10.0.0.7:2222` | `10.0.0.7` as `user`, on port 2222 |
| `ssh://user@10.0.0.7:2222` | the same, in ssh's own URL form |

A port goes after a colon, as in `user@host:2222`; apc passes it to ssh as `ssh://user@host:2222`.
For a machine you use often, a Host entry keeps the details in one place:

```text
Host box
  HostName 10.0.0.7
  Port 2222
  User user
```

Then `apc machine add box` is enough. The same targets work in the Apollo app's add-machine dialog, which also lists the Hosts from your SSH config.

Without `--name`, the first host label becomes its name (IPs stay whole), shortened to 32 characters.
Names that are taken or look like terminal ids get a numbered suffix: `t14` becomes `t14-2`.

When a machine has a new address, `apc machine add user@new-host --replace box` puts it in the place of `box`, under
the same name unless you give another. That happens in one step, once the new address answers; after an error `box` is as it was.
Views of its terminals close, and its line goes to the new address.

The other machine needs core. In an interactive terminal, add asks before copying apc there if it is missing or too old to talk to.
For a script, `apc machine add user@host --name box --install` allows that copy without asking.
A machine with apollo-core works too, as it is. When the OS and CPU match, it copies your current build. Otherwise, and always for Windows, it uses this version's released build for that target. On a Windows machine reached with `--via`, install it yourself.

SSH passwords, codes, and host-key prompts need a person at a terminal, or a program that asks:
`apc machine add user@host --askpass <program>`, also on `apc machine login`. SSH gives it the question as
its argument and takes what it prints as the answer. Then nothing asks about an install: a machine without core
fails with `apc_missing`, and `--install` allows the copy.
On Windows, use SSH keys or an SSH agent; apc does not share interactive password logins there.

To reach a separate core session on the same host:

```sh
apc machine add user@host --name sandbox --session scratch
```

Sessions separate terminals and state, not permissions. See [security](Security).

## Use another way in

A custom connection command receives a shell line as its last argument.
It must carry stdin and stdout unchanged and ask no questions:

```sh
apc machine add --name box --via 'ssh -i /home/me/.ssh/key -o ProxyJump=bastion user@host'
apc machine add --name sandbox --hidden --via 'fly ssh console -a my-app --pty=false -C'
```

The command runs on your local machine. The shell line runs on the destination and connects to apc there.
Log in with that tool first if it needs credentials.
`--hidden` keeps a short-lived machine out of pickers and app sidebars. It deletes nothing: remove the machine with `apc machine rm`.

On Windows, `--via` is a program and its arguments (CommandLineToArgvW split,
no shell), with the remote line appended as one argument, no console window.
Double quotes keep an executable path or argument with spaces together.
Unix stays an sh line.
Name the `.exe` explicitly, or use the full path to a `.cmd` shim; bare names
do not search Windows' other executable extensions (PATHEXT).
Type a quoted `--via` command from PowerShell 7 (`pwsh`): Windows PowerShell 5.1
and cmd mangle embedded quotes.

For a WSL distro, without an SSH server:

```powershell
apc machine add --via 'wsl.exe -d Ubuntu -e sh -c' --name wsl
```

### Vercel Sandbox

The `sandbox` CLI does not carry stdin as a plain pipe, so it needs a small helper:
[`scripts/via/vercel-sandbox.py`](https://github.com/apollo-dev-tools/apollo-core/blob/master/scripts/via/vercel-sandbox.py) (Python 3, macOS or Linux).
Log in with `sandbox login` first, and give the sandbox a timeout long enough for the work:
when it stops, its terminals stop with it.

```sh
sandbox create --name my-box --timeout 1h
apc machine add --name my-box --hidden --install --via '/path/to/vercel-sandbox.py my-box'
apc run --bg --on my-box --cwd /vercel/app npm run build
```

## What runs where

Your local core keeps the machine connection and combines terminal lists and events.
The remote core owns its programs, terminal history, and files.
A local name such as `box` is your name for that connection, not a remote hostname requirement.

```sh
apc run --bg --on box --cwd /srv/app --name build cargo build
apc ls
apc read box/build --lines 100
apc attach box/build
```

A returned address such as `box/t3` points to a terminal on box.
Use the full address when sending, reading, waiting, or attaching from here.
Ctrl+\ leaves an attached terminal without ending its program.

Remote paths start at the remote user's home unless you set a working directory.
Local paths start at your current folder. Prefer explicit remote paths.

### An agent that starts a helper there

An agent here can start a helper on box with `apc run --bg --on box`. It is a child as on this machine:

- Its starter gets the notes and can wait for it.
- It finds its starter in `parent` of `apc get $APC_TERMINAL_ID`, and reports with `apc send <parent> "..."`. The address `t7` of its starter names another terminal there.
- The Apollo app and Apollo TUI show it below its starter, in the same workspace.
- It ends with its starter. If box is away then, it ends as soon as box is back. If core here started again meanwhile, it runs on without a starter.
- With the label `apollo.space` and the id of the workspace's [mark](Layout#one-workspace-on-several-machines) it gets a tab of its own there. Once a client has given it the tab, it runs on without its starter. With `--outlive-parent` it does so from the start.

## Use your SSH keys there

`git push` or `ssh` in a terminal on box can use the keys of your SSH agent here.
Turn on agent forwarding for that machine in your SSH config. Core never turns it on:

```text
Host box
  ForwardAgent yes
```

Programs on box then get an `SSH_AUTH_SOCK` that stays the same.
It leads to your agent while you are connected. After a reconnect it works again, also in programs that ran on.
With several connections, the newest one whose agent answers is used.
When none is left, it leads to the agent core was started with on box, if there is one.

A program that started before any agent was forwarded keeps what it had. Start it again.
A value given for one program wins: `apc exec --env SSH_AUTH_SOCK=...`, or `env` in the API.
This works between Linux and macOS machines, not on a Windows destination.
Read [who can use your keys](Security#forwarded-ssh-agent) first.

## Commands and files without a terminal

Use exec for a short command whose exact output you need:

```sh
apc exec --on box --cwd /srv/app git diff
printf 'hello\n' | apc exec -i --on box cat
```

Use file for remote reads and exact edits:

```sh
apc file read --on box /srv/app/src/main.rs --offset 1 --limit 100
apc file edit --on box /srv/app/config.txt --old 'port=3000' --new 'port=4000'
apc file write --on box /srv/app/note.txt < note.txt
```

Look at a folder or a path there. Without a path, `ls` lists the home folder:

```sh
apc file ls --on box '~/app'
apc file stat --on box /srv/app/config.txt
```

Quote `~`, or your own shell replaces it with your home here.

Write replaces the whole file and creates parent folders.
Edit requires the old text exactly once. Add context if it is missing or repeated.
Repeat old/new pairs for several edits; all succeed or none do.
`apc put box/build ./report.txt` sends a local file beside that terminal and prints where it landed.
It travels in small pieces, so typing and other calls to that machine keep going on a slow link,
and it takes as long as the link needs.

## Leave a machine alone for a while

```sh
apc machine disconnect box
apc machine connect box
```

After disconnect, core closes its line to box and does not dial it, also after a restart.
Box keeps its name and stays in `apc machine ls` as `disconnected`. Its terminals leave your list, and
viewers of them end here. The programs keep running there.
Connect dials box and brings its terminals back.

This works for a device of your network too. It stays a member, and what it opened to this machine stays open.

## When something goes wrong

- Check `apc machine ls` first. It shows the connection state and the apollo-core version it last matched.
- If SSH needs a password or code again, run `apc machine login box` in a terminal. On Windows, fix the keys first and use login to reconnect.
- If apc is missing or incompatible, use `apc machine update box` to copy this apc there and restart that core. Its terminals keep running. Core does the work and goes on if you leave; `apc machine ls` shows how far it is.
- If an update says that apc was replaced here, run `apc server restart` first. Core sends only the build it runs.
- A copy over a line that breaks goes on where it stopped. If it ends anyway, the error says how much arrived.
- If the connection closes at once, check that the remote login prints no extra text to stdout. The connection carries a byte protocol, not a terminal session.
- With a custom connection, check that it passes bytes unchanged and does not prompt. Do not request a remote PTY.
- If a socket path is too long, use a shorter session name or socket path. See [state and endpoints](Security#state-and-endpoints).

Once a machine is added, core retries a lost connection. If SSH authentication fails,
it shows `needs_login` and retries after 2 minutes, then 5 minutes, then every 10 minutes.
Run `apc machine login box` in a terminal to log in and reconnect immediately.
A successful connection resets these delays. Reattach after it returns.
To forget the connection here, use `apc machine rm box`. That does not stop its remote terminals.
