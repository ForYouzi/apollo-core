# 开发

[English](Development)

## 什么是核心

核心是一个不识别具体智能体名称的终端运行时。它不是终端复用器：凡是只与布局或工作区相关的功能，都应放在应用中。状态只来自程序自身的上报（OSC 7501），见 [API](API-zh-CN#状态)。对特定智能体的支持应归属于该智能体或其集成层。

## 环境准备

请安装 [rustup](https://rustup.rs/)、Zig 0.16.0、[just](https://just.systems/)、Python 3，以及对应操作系统的 C 工具链。在 Windows 上，请使用 MSVC 工具链和 Git for Windows 的 `sh`。

```sh
rustup toolchain install
cargo install cargo-deny --locked
git submodule update --init --depth 1
cargo build --locked -p apollo-core
```

`rust-toolchain.toml` 写明 Rust 版本、组件和目标平台，你、CI 和发布都以它为准。其中的 Windows 目标用于在 Linux 和 macOS 上检查 Windows 代码。
更换 Rust 版本时，请先更新 `distribution/notices/README.md` 中列出的相应文本，再运行 `just notices`。

## 检查

```sh
just check
just docs-check
```

- `just check` 运行格式检查、cargo-deny、clippy、未使用代码检查和全部测试。在 Windows 上，`just test` 会先拉取固定版本的 ConPTY。
- `just docs-check` 会将[命令参考](Commands-zh-CN)及 wiki 中的每条命令与构建出的程序进行比对，并检查 wiki 的页面、语言和链接。`just docs` 用于生成命令参考和导航。
- 修改方法、参数或返回值后，运行：`APC_UPDATE_SCHEMA=1 cargo test -p apollo-core --test m0`。
- 变更依赖后，运行：`just notices`（仅 Unix，需要 `jq`）。`apc --licenses` 和每个压缩包都会包含这些许可文本。
- `scripts/upgrade-test.sh <ref>` 会构建另一个版本，并检查从它更新时终端和机器保持运行。从 v0.1.0 起一旦有了发布版本，CI 就从上一个发布版本执行此检查。
- `python3 scripts/same-versions.py <checkout>...` 比较核心、Apollo 应用和 Apollo TUI 各检出目录中的 Rust 版本和直接使用的库版本。例外及其原因写在脚本里。

测试使用各自的独立会话。切勿将其指向正在运行的 core。

`tests/sshd.rs` 会以你的身份启动真正的 `sshd`，并使用自己的密钥和目录。无法启动时，它会说明原因并跳过。
OpenSSH 10.1 及更新版本会把转发的代理放进该账户真实的 `~/.ssh/agent`，因此那里也会跳过转发相关的测试。要运行它们，请将较旧的 OpenSSH 放在 `PATH` 最前面。
CI 为其 Linux 任务设置了两个变量：

- `APC_TEST_NEEDS_SSHD=1`：本应跳过的测试改为失败。
- `APC_TEST_THROWAWAY_ACCOUNT=1`：该账户用后即弃，因此套接字可以放进它的 `~/.ssh/agent`。切勿为你自己的账户设置。

`just install` 会安装当前工作副本并重启你的 core。终端会保持运行。如果它需要启动新的 core，新 core 只会获取你的登录环境变量，而不会继承构建 shell 中的其他变量。

特定操作系统的代码留在 `platform/` 中，隐藏在各平台共享的接口之后。

## 文档

`wiki/` 是唯一的文档来源。每个页面都包含英文的 `<Page>.md` 和简体中文的 `<Page>-zh-CN.md`，标题与事实一致且同步更新。推送到 `master` 且改动了它时，会将其发布到 GitHub wiki，并覆盖在线编辑的内容。本项目不维护 changelog：每次发布都会列出所解决的 issue。

## 发布

里程碑、标签和发布版本均命名为 `vX.Y.Z`，前面不加任何前缀。

1. 在 pull request 中设置 `crates/apollo-core/Cargo.toml` 中的版本号。将 `schema/apc.openrpc.json` 复制覆盖 `schema/released.openrpc.json`：从 v0.1.0 起，已发布的 API 只增不减。
2. 在 Mac 上对该提交运行 `just check`：GitHub 的 Mac 太少，不用于 pull request。合并后，等待 `master` 上该提交的工作流 `ci` 和 `mac` 通过。如果 `mac` 没有分到 Mac，请重新运行它。
3. 运行 `just release`。它会检查版本号、分支、`ci` 和 `mac`，然后推送标签。

```mermaid
flowchart LR
  tag["标签 vX.Y.Z"] --> check["位于 master、ci 和 mac 通过、版本一致"]
  check --> build["构建并打包四个平台"]
  build --> try["在各自的系统上安装、运行并更新每个包"]
  try --> draft["草稿发布版本：压缩包、安装脚本、清单、校验和"]
  draft --> publish["发布为 latest"]
  publish --> links["通过公开链接安装"]
```

程序以 `apollo-core` 为名构建和打包，旁边带有 `apc`：它是一个链接，在 macOS 上应用内部也有一个，在 Windows 的 zip 中则是一份副本。

四个包都在各自的系统上安装、运行并更新过，且草稿中的文件与之完全相同之前，不会公开任何内容。因此更新过程不会看到不完整的发布版本。在分支上手动运行该工作流会完成除发布之外的所有步骤。发布后，工作流会用[安装](Install-zh-CN)中的命令在 Linux、macOS 和 Windows 上安装它。`scripts/release-notes` 生成发布页面：新内容、下载、该里程碑下以“已完成”状态关闭的 issue、自上一版本以来的更改，以及测试方式。新内容取自里程碑的描述，因此请在推送标签之前写好它。标签绝不移动，发布版本绝不替换：若有失误，在下一个发布版本中修复。

### 共享的 crate

`apollo-layout`、`apollo-agents` 和 `apollo-hooks` 发布在 [crates.io](https://crates.io/crates/apollo-layout) 上，各有自己的版本号。请在单独的 pull request 中更改一个 crate，并在其中提高它的 `Cargo.toml` 中的版本号。工作流 `crates` 会在几分钟内在 Linux 和 Windows 上检查它，而不运行 core 的长测试。合并后，它会发布所有尚未发布的版本。这不需要发布新的 core，客户端可以在需要时采用新版本。已发布的版本无法替换。

## macOS 签名

`scripts/mac-bundle` 用于组装 `Apollo Core.app`，`scripts/mac-sign` 则使用标识符 `io.github.foryouzi.apollo-core` 为其签名。没有证书时会采用临时签名（ad hoc），这也是当前发布版本的签名方式。如需使用 Developer ID 签名，请将以下密钥添加到 `release` 环境中，工作流即会自动签名并公证：

- `APPLE_CERTIFICATE_P12`：包含私钥的 Developer ID Application 证书，采用 base64 编码。
- `APPLE_CERTIFICATE_PASSWORD`：该证书的密码。
- `APPLE_API_KEY`、`APPLE_API_KEY_ID` 和 `APPLE_API_ISSUER`：App Store Connect API 密钥。

此后务必保持团队和标识符不变：macOS 会将用户的隐私授权与它们绑定。

权限配置 `com.apple.security.cs.allow-dyld-environment-variables` 用于为终端中的程序保留 `DYLD_*` 变量。摄像头、麦克风和 Apple Events 权限仅允许这些程序发起请求，本身不会直接授予访问权。

已安装的应用始终位于 `~/.local/share/apollo-core/active/Apollo Core.app`，`APC_INSTALL_DIR`（默认为 `~/.local/bin`）中的链接指向此处。旧版本在其中仍有程序运行时会保留在同级目录中，待后续安装时清理。

由 launchd 启动后，core 在 macOS 隐私体系中是独立主体，每个 holder 也是如此。终端中的程序归属于各自的 holder，且 holder 在 core 重启前后必须保持不变。重启无法修复在启用该应用之前创建的 holder，需要重新打开该终端。

`tests/macos.rs` 可在无人值守的情况下验证这部分逻辑。权限弹窗、系统设置和本地网络访问仍需在 Mac 上手动验证。
