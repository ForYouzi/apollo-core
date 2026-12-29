# Development

[简体中文](Development-zh-CN)

## What core is

Core is a terminal runtime that knows no agent by name. It is not a multiplexer: what only makes sense with a layout or a workspace belongs in an app. Status comes only from what a program reports (OSC 7501); see [API](API#status). Support for one agent belongs in that agent or its integration.

## Setup

Install Rust (CI pins 1.95.0), Zig 0.16.0, [just](https://just.systems/), Python 3, and a C toolchain for your OS. On Windows, use the MSVC toolchain and Git for Windows' `sh`.

```sh
rustup toolchain install 1.95.0 --component rustfmt,clippy
rustup target add --toolchain 1.95.0 x86_64-pc-windows-msvc
cargo install cargo-deny --locked
git submodule update --init --depth 1
cargo build --locked -p herdr-core
```

The Windows target is used to check Windows code from Linux and macOS.

## Checks

```sh
just check
just docs-check
```

- `just check` runs formatting, cargo-deny, clippy, and all tests. On Windows, `just test` fetches the pinned ConPTY first.
- `just docs-check` compares the [command reference](Commands) and every command in the wiki with the built program, and checks the wiki's pages, languages and links. `just docs` writes the reference and the navigation.
- After a change to a method, its params or results: `HC_UPDATE_SCHEMA=1 cargo test -p herdr-core --test m0`.
- After a dependency change: `just notices` (Unix; needs `jq`). `apc --licenses` and every archive carry these texts.

Tests use sessions of their own. Don't point them at a running core.

`just install` installs this checkout and restarts your core. Terminals keep running. A core it has to start gets only your login's variables, never the rest of the build shell's.

Code for one OS stays in `platform/`, behind the interface all of them share.

## Documentation

`wiki/` is the only documentation. Each page is `<Page>.md` in English and `<Page>-zh-CN.md` in Simplified Chinese, with the same headings and facts, changed together. A push to `master` that changes it publishes it to the GitHub wiki, and overwrites what was edited there. There is no changelog: a release lists the issues it resolves.

## Changes from herdr-core

```sh
git remote add upstream https://github.com/herdrdev/herdr-core
git fetch upstream
git switch -c chore/sync-herdr-core origin/master
git merge upstream/master
```

- The version in `crates/herdr-core/Cargo.toml` stays herdr-core's: apps check it. Ours is `distribution/version`.
- Leave out upstream's `docs/` and `CHANGELOG.md`, and carry what they say into the wiki pages.
- Keep both names of the command, the inherited terminal type, and our release addresses.
- Merge such a pull request with a merge commit, so the next sync knows where it left off.

## Releases

Milestones, tags and releases are named `vX.Y.Z`, with nothing before it.

1. Set `distribution/version` in a pull request. Copy `schema/hc.openrpc.json` over `schema/released.openrpc.json`: the API as released can only grow.
2. Merge it, and wait until CI passes on that commit of `master`.
3. Run `just release`. It checks the version, the branch and CI, then pushes the tag.

```mermaid
flowchart LR
  tag["tag vX.Y.Z"] --> check["on master, CI passed, version matches"]
  check --> build["build and pack five platforms"]
  build --> draft["draft release: archives, installers, manifest, checksums"]
  draft --> verify["install from the draft's files and run it"]
  verify --> publish["publish as latest"]
```

The release stays a draft until every file is there, its checksum is right, and the Linux build has been installed and run. So an update never sees half of one. Once it is published, the workflow installs it on Linux, macOS and Windows with the commands from [Install](Install). Its notes list the issues of the milestone that were closed as completed. A tag is never moved, and a release is never replaced: a mistake is fixed in the next one.

## macOS signing

`scripts/mac-bundle` puts together `Herdr Core.app`, and `scripts/mac-sign` signs it with the identifier `dev.herdr.core`. Without a certificate it signs ad hoc, which is what releases have now. To sign with a Developer ID, add these secrets to the `release` environment, and the workflow signs and notarizes:

- `APPLE_CERTIFICATE_P12`: the Developer ID Application certificate with its private key, as base64.
- `APPLE_CERTIFICATE_PASSWORD`: its password.
- `APPLE_API_KEY`, `APPLE_API_KEY_ID` and `APPLE_API_ISSUER`: an App Store Connect API key.

A new team also has to be added to the check in `platform/macos_bundle.rs`. Keep the team and the identifier the same afterwards: macOS ties a person's privacy choices to them.

The entitlement `com.apple.security.cs.allow-dyld-environment-variables` keeps `DYLD_*` for programs in terminals. Camera, microphone and Apple Events entitlements let those programs ask; they grant nothing by themselves.

An installed app is always at `~/.local/share/herdr-core/active/Herdr Core.app`, and the links in `HC_INSTALL_DIR` (default `~/.local/bin`) lead there. Older ones stay beside it while their programs run, and a later install removes them.

After launchd starts it, core is its own subject for macOS privacy, and so is each holder. Programs in a terminal belong to their holder, which must stay the same across core restarts. A restart can't repair a holder from before the app was used: open that terminal again.

`tests/macos.rs` checks this without a person. Prompts, System Settings and Local Network access still need a try by hand on a Mac.
