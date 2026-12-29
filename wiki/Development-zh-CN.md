# 开发

[English](Development)

## 什么是核心

核心是一个不识别具体智能体名称的终端运行时。它不是终端复用器：凡是只与布局或工作区相关的功能，都应放在应用中。状态只来自程序自身的上报（OSC 7501），见 [API](API-zh-CN#状态)。对特定智能体的支持应归属于该智能体或其集成层。

## 环境准备

请安装 Rust（CI 固定使用 1.95.0）、Zig 0.16.0、[just](https://just.systems/)、Python 3，以及对应操作系统的 C 工具链。在 Windows 上，请使用 MSVC 工具链和 Git for Windows 的 `sh`。

```sh
rustup toolchain install 1.95.0 --component rustfmt,clippy
rustup target add --toolchain 1.95.0 x86_64-pc-windows-msvc
cargo install cargo-deny --locked
git submodule update --init --depth 1
cargo build --locked -p herdr-core
```

该 Windows 目标用于在 Linux 和 macOS 上检查 Windows 代码。

## 检查

```sh
just check
just docs-check
```

- `just check` 运行格式检查、cargo-deny、clippy 和全部测试。在 Windows 上，`just test` 会先拉取固定版本的 ConPTY。
- `just docs-check` 会将[命令参考](Commands-zh-CN)及 wiki 中的每条命令与构建出的程序进行比对，并检查 wiki 的页面、语言和链接。`just docs` 用于生成命令参考和导航。
- 修改方法、参数或返回值后，运行：`HC_UPDATE_SCHEMA=1 cargo test -p herdr-core --test m0`。
- 变更依赖后，运行：`just notices`（仅 Unix，需要 `jq`）。`apc --licenses` 和每个压缩包都会包含这些许可文本。

测试使用各自的独立会话。切勿将其指向正在运行的 core。

`just install` 会安装当前工作副本并重启你的 core。终端会保持运行。如果它需要启动新的 core，新 core 只会获取你的登录环境变量，而不会继承构建 shell 中的其他变量。

特定操作系统的代码留在 `platform/` 中，隐藏在各平台共享的接口之后。

## 文档

`wiki/` 是唯一的文档来源。每个页面都包含英文的 `<Page>.md` 和简体中文的 `<Page>-zh-CN.md`，标题与事实一致且同步更新。推送到 `master` 且改动了它时，会将其发布到 GitHub wiki，并覆盖在线编辑的内容。本项目不维护 changelog：每次发布都会列出所解决的 issue。

## 同步 herdr-core 的变更

```sh
git remote add upstream https://github.com/herdrdev/herdr-core
git fetch upstream
git switch -c chore/sync-herdr-core origin/master
git merge upstream/master
```

- `crates/herdr-core/Cargo.toml` 中的版本号保持与 herdr-core 一致，因为应用会检查它。本项目的版本号位于 `distribution/version`。
- 不要引入上游的 `docs/` 和 `CHANGELOG.md`，将其内容整合进 wiki 页面。
- 保留命令的两个名称、继承的终端类型，以及本项目的发布地址。
- 使用合并提交合并此类 pull request，以便下次同步时知道上次同步的位置。

## 发布

里程碑、标签和发布版本均命名为 `vX.Y.Z`，前面不加任何前缀。

1. 在 pull request 中设置 `distribution/version`。将 `schema/hc.openrpc.json` 复制覆盖 `schema/released.openrpc.json`：已发布的 API 只增不减。
2. 合并后，等待 `master` 上该提交的 CI 通过。
3. 运行 `just release`。它会检查版本号、分支和 CI 状态，然后推送标签。

```mermaid
flowchart LR
  tag["标签 vX.Y.Z"] --> check["位于 master、CI 通过、版本一致"]
  check --> build["构建并打包五个平台"]
  build --> draft["草稿发布版本：压缩包、安装脚本、清单、校验和"]
  draft --> verify["从草稿文件安装并运行验证"]
  verify --> publish["发布为 latest"]
```

发布版本会保持草稿状态，直到所有文件齐备、校验和正确，并且 Linux 构建已安装并运行过，因此更新过程不会看到不完整的发布版本。发布后，工作流会用[安装](Install-zh-CN)中的命令在 Linux、macOS 和 Windows 上安装它。发布说明会列出该里程碑下以“已完成”状态关闭的 issue。标签绝不移动，发布版本绝不替换：若有失误，在下一个发布版本中修复。

## macOS 签名

`scripts/mac-bundle` 用于组装 `Herdr Core.app`，`scripts/mac-sign` 则使用标识符 `dev.herdr.core` 为其签名。没有证书时会采用临时签名（ad hoc），这也是当前发布版本的签名方式。如需使用 Developer ID 签名，请将以下密钥添加到 `release` 环境中，工作流即会自动签名并公证：

- `APPLE_CERTIFICATE_P12`：包含私钥的 Developer ID Application 证书，采用 base64 编码。
- `APPLE_CERTIFICATE_PASSWORD`：该证书的密码。
- `APPLE_API_KEY`、`APPLE_API_KEY_ID` 和 `APPLE_API_ISSUER`：App Store Connect API 密钥。

新的团队还需要添加到 `platform/macos_bundle.rs` 的检查中。此后务必保持团队和标识符不变：macOS 会将用户的隐私授权与它们绑定。

权限配置 `com.apple.security.cs.allow-dyld-environment-variables` 用于为终端中的程序保留 `DYLD_*` 变量。摄像头、麦克风和 Apple Events 权限仅允许这些程序发起请求，本身不会直接授予访问权。

已安装的应用始终位于 `~/.local/share/herdr-core/active/Herdr Core.app`，`HC_INSTALL_DIR`（默认为 `~/.local/bin`）中的链接指向此处。旧版本在其中仍有程序运行时会保留在同级目录中，待后续安装时清理。

由 launchd 启动后，core 在 macOS 隐私体系中是独立主体，每个 holder 也是如此。终端中的程序归属于各自的 holder，且 holder 在 core 重启前后必须保持不变。重启无法修复在启用该应用之前创建的 holder，需要重新打开该终端。

`tests/macos.rs` 可在无人值守的情况下验证这部分逻辑。权限弹窗、系统设置和本地网络访问仍需在 Mac 上手动验证。
