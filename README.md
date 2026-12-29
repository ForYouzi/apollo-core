# apollo-core

`apc` runs programs and coding agents in terminals that stay alive after you leave. Agents can start other agents, send them work, and hear back. You can attach to any terminal and take over. It is the server for the Apollo app and Apollo TUI.

```sh
curl -fsSL https://github.com/ForYouzi/apollo-core/releases/latest/download/install.sh | sh
apc run --bg --name web bun dev     # start it and return
apc attach web                      # take over; Ctrl+\ detaches
```

Windows: `powershell -c "irm https://github.com/ForYouzi/apollo-core/releases/latest/download/install.ps1 | iex"`

**Everything else is in the [wiki](https://github.com/ForYouzi/apollo-core/wiki)** · [简体中文](https://github.com/ForYouzi/apollo-core/wiki/Home-zh-CN). Agents: run `apc --skill`.

## Thanks, herdr

apollo-core is a fork of [herdr-core](https://github.com/herdrdev/herdr-core) by [Can](https://github.com/ogulcancelik) and the other contributors. The hard parts, terminals that survive restarts and agents that talk to each other, are their work. Thank you.

## License

[Apache-2.0](LICENSE), inherited from herdr-core. [NOTICE](NOTICE) says what changed.
