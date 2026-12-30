<div align="center">

<img src="assets/logo.svg" alt="Apollo icon: a black A on a yellow rounded square" width="128" height="128"/>

# apollo-core

**Terminals that stay alive, for programs and coding agents.**

[![Release](https://img.shields.io/github/v/release/apollo-dev-tools/apollo-core?label=release&color=f5b82e)](https://github.com/apollo-dev-tools/apollo-core/releases/latest) [![CI](https://github.com/apollo-dev-tools/apollo-core/actions/workflows/ci.yml/badge.svg)](https://github.com/apollo-dev-tools/apollo-core/actions/workflows/ci.yml) [![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-5ab8ff.svg)](LICENSE)

**[Download](https://github.com/apollo-dev-tools/apollo-core/releases/latest)** · **[Wiki](https://github.com/apollo-dev-tools/apollo-core/wiki)** · [简体中文](https://github.com/apollo-dev-tools/apollo-core/wiki/Home-zh-CN)

<sub>macOS (Apple silicon) · Linux x86_64 and arm64 · Windows x64</sub>

</div>

The command is `apollo-core`; `apc` is short for it. It runs programs and coding agents in terminals that stay alive after you leave. Agents can start other agents, send them work, and hear back. You can attach to any terminal and take over. It is the server for the [Apollo app](https://github.com/apollo-dev-tools/apollo-app) and [Apollo TUI](https://github.com/apollo-dev-tools/apollo-tui).

```sh
curl -fsSL https://github.com/apollo-dev-tools/apollo-core/releases/latest/download/install.sh | sh
apc run --bg --name web bun dev     # start it and return
apc attach web                      # take over; Ctrl+\ detaches
```

Windows: `powershell -c "irm https://github.com/apollo-dev-tools/apollo-core/releases/latest/download/install.ps1 | iex"`

Everything else is in the [wiki](https://github.com/apollo-dev-tools/apollo-core/wiki). Agents: run `apc --skill`.

## Thanks, herdr

apollo-core is a fork of [herdr-core](https://github.com/herdrdev/herdr-core) by [Can](https://github.com/ogulcancelik) and the other contributors. The hard parts, terminals that survive restarts and agents that talk to each other, are their work. Thank you.

## License

[Apache-2.0](LICENSE), inherited from herdr-core. [NOTICE](NOTICE) says what changed.
