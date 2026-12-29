# apollo-core

[English](Home)

`apc` 在终端中运行程序和编程智能体，你离开后终端仍保持运行。智能体可以启动其他智能体、分派任务并接收回复。你可以附加到任意终端并接管控制。

核心不绘制任何界面。你可以从 shell、智能体，或 [Apollo](https://github.com/ForYouzi/apollo-app) 等应用中使用它。

apollo-core 是 [herdr-core](https://github.com/herdrdev/herdr-core) 的派生项目。它具备 herdr-core 的全部功能，为 herdr-core 构建的应用也可直接使用。`hc` 与 `apc` 是同一命令，因此调用 `hc` 的地方无需修改。

## 与 herdr-core 的区别

- **命令为 `apc`。** 保留 `hc`，供应用、智能体和其他机器使用。
- **帮手智能体看到相同的终端。** 应用为智能体指定终端类型，该智能体启动的帮手智能体也会获得相同类型。见[用法](Usage-zh-CN#程序看到的终端类型)。
- **独立发布。** 安装与更新来自[本仓库](https://github.com/ForYouzi/apollo-core/releases)。见[安装](Install-zh-CN)。

## 页面

- [安装](Install-zh-CN)：安装、更新，以及程序获得的环境。
- [用法](Usage-zh-CN)：运行程序、重新接入，以及让智能体运行智能体。
- [命令](Commands-zh-CN)：所有命令与选项。
- [机器](Machines-zh-CN)：从本地在另一台机器上运行。
- [模板](Templates-zh-CN)：按名称和角色启动智能体。
- [安全](Security-zh-CN)：谁能连接、状态存放在哪里，以及如何校验发布版本。
- [API](API-zh-CN)：构建自己的客户端。
- [开发](Development-zh-CN)：构建、测试、发布，以及同步来自 herdr-core 的变更。
