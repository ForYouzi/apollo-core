# apollo-core

`apc` runs programs and coding agents in terminals that stay alive after you leave. Agents can start other agents, send them work, and hear back. You can attach to any terminal and take over.

```sh
curl -fsSL https://github.com/ForYouzi/apollo-core/releases/latest/download/install.sh | sh
apc run --bg --name web bun dev     # start it and return
apc attach web                      # take over; Ctrl+\ detaches
```

Windows: `powershell -c "irm https://github.com/ForYouzi/apollo-core/releases/latest/download/install.ps1 | iex"`

**Everything else is in the [wiki](https://github.com/ForYouzi/apollo-core/wiki)** · [简体中文](https://github.com/ForYouzi/apollo-core/wiki/Home-zh-CN). Agents: run `apc --skill`.

A fork of [herdr-core](https://github.com/herdrdev/herdr-core), and works with apps made for it. `hc` is the same command as `apc`. License: [Apache-2.0](LICENSE).
