# apollo-core

[简体中文](Home-zh-CN)

`apc` runs programs and coding agents in terminals that stay alive after you leave. Agents can start other agents, send them work, and hear back. You can attach to any terminal and take over.

Core draws nothing. Use it from your shell, from an agent, or from an app such as [Apollo](https://github.com/ForYouzi/apollo-app).

apollo-core is a fork of [herdr-core](https://github.com/herdrdev/herdr-core). It does what herdr-core does, and apps made for herdr-core work with it. `hc` is the same command as `apc`, so nothing that calls `hc` has to change.

## What is different from herdr-core

- **The command is `apc`.** `hc` stays, for apps, agents and other machines.
- **Helpers see the same terminal.** An app gives an agent its terminal type, and a helper that agent starts gets it too. See [Usage](Usage#the-terminal-type-programs-see).
- **Its own releases.** Installs and updates come from [this repository](https://github.com/ForYouzi/apollo-core/releases). See [Install](Install).

## Pages

- [Install](Install): install, update, and what environment programs get.
- [Usage](Usage): run programs, come back to them, and let agents run agents.
- [Commands](Commands): every command and option.
- [Machines](Machines): run on another machine from here.
- [Templates](Templates): start an agent by name, with a role.
- [Security](Security): who can connect, where state is, and how releases are checked.
- [API](API): build your own client.
- [Development](Development): build, test, release, and take changes from herdr-core.
