# Development

[简体中文](Development-zh-CN)

## What core is

Core is a terminal runtime that knows no agent by name. It is not a multiplexer: what only makes sense with a layout or a workspace belongs in an app. Status comes only from what a program reports (OSC 7501); see [API](API#status). Support for one agent belongs in that agent or its integration.

## Setup

Install [rustup](https://rustup.rs/), Zig 0.16.0, [just](https://just.systems/), Python 3, and a C toolchain for your OS. On Windows, use the MSVC toolchain and Git for Windows' `sh`.

```sh
rustup toolchain install
cargo install cargo-deny --locked
git submodule update --init --depth 1
cargo build --locked -p apollo-core
```

`rust-toolchain.toml` names the Rust version, its components and its targets, for you, CI and releases. The Windows target is used to check Windows code from Linux and macOS.
With a new Rust version, refresh the texts that `distribution/notices/README.md` lists for it, then run `just notices`.

## Checks

```sh
just check
just docs-check
```

- `just check` runs formatting, cargo-deny, clippy, a check for code that nothing uses, and all tests. On Windows, `just test` fetches the pinned ConPTY first.
- `just docs-check` compares the [command reference](Commands) and every command in the wiki with the built program, and checks the wiki's pages, languages and links. `just docs` writes the reference and the navigation.
- After a change to a method, its params or results: `APC_UPDATE_SCHEMA=1 cargo test -p apollo-core --test m0`.
- After a dependency change: `just notices` (Unix; needs `jq`). `apc --licenses` and every archive carry these texts.
- `scripts/upgrade-test.sh <ref>` builds another version and checks that an update from it keeps terminals and machines. CI does it from the last release, once there is one from v0.1.0 on.
- `python3 scripts/same-versions.py <checkout>...` compares the Rust version and the libraries used directly between checkouts of core, the Apollo app and Apollo TUI. An exception and its reason stand in the script.

Tests use sessions of their own. Don't point them at a running core.

`tests/sshd.rs` starts a real `sshd` as you, with keys and folders of its own. Where it can't, it says so and skips.
OpenSSH 10.1 and newer put a forwarded agent into the account's real `~/.ssh/agent`, so the tests of forwarding are skipped there too. To run them, put an older OpenSSH first in `PATH`.
CI sets two variables for its Linux job:

- `APC_TEST_NEEDS_SSHD=1`: a test that would be skipped fails instead.
- `APC_TEST_THROWAWAY_ACCOUNT=1`: this account is thrown away afterwards, so sockets may go into its `~/.ssh/agent`. Never set it for your own account.

`just install` installs this checkout and restarts your core. Terminals keep running. A core it has to start gets only your login's variables, never the rest of the build shell's.

Code for one OS stays in `platform/`, behind the interface all of them share.

## Documentation

`wiki/` is the only documentation. Each page is `<Page>.md` in English and `<Page>-zh-CN.md` in Simplified Chinese, with the same headings and facts, changed together. A push to `master` that changes it publishes it to the GitHub wiki, and overwrites what was edited there. There is no changelog: a release lists the issues it resolves.

## Releases

Milestones, tags and releases are named `vX.Y.Z`, with nothing before it.

1. Set the version in `crates/apollo-core/Cargo.toml` in a pull request. Copy `schema/apc.openrpc.json` over `schema/released.openrpc.json`: from v0.1.0 on, the API as released can only grow.
2. Run `just check` on a Mac on that commit: GitHub has too few Macs for pull requests. Merge it, and wait until the workflows `ci` and `mac` pass on that commit of `master`. Start `mac` again when it got no Mac.
3. Run `just release`. It checks the version, the branch, `ci` and `mac`, then pushes the tag.

```mermaid
flowchart LR
  tag["tag vX.Y.Z"] --> check["on master, ci and mac passed, version matches"]
  check --> build["build and pack four platforms"]
  build --> try["install, run and update each package on its own system"]
  try --> draft["draft release: archives, installers, manifest, checksums"]
  draft --> publish["publish as latest"]
  publish --> links["install through the public links"]
```

The program is built and packed as `apollo-core`, with `apc` beside it: a link, on macOS also inside the app, and in the Windows zip a copy.

Nothing is public before all four packages have been installed, run and updated on their own systems, and the draft holds the very same files. So an update never sees half of a release. A manual run of the workflow on a branch does all of this except publishing. Once a release is published, the workflow installs it on Linux, macOS and Windows with the commands from [Install](Install). `scripts/release-notes` writes its page: what is new, the downloads, the issues of the milestone that were closed as completed, the changes since the last release, and how it was tested. What is new is the description of the milestone, so write that before the tag. A tag is never moved, and a release is never replaced: a mistake is fixed in the next one.

### The shared crates

`apollo-layout`, `apollo-agents` and `apollo-hooks` are on [crates.io](https://crates.io/crates/apollo-layout) with versions of their own. Change one crate in a pull request of its own, and raise the version in its `Cargo.toml` there. The workflow `crates` checks it on Linux and Windows in a few minutes, without the long tests of core. After the merge it publishes each version that is not there yet. No release of core is needed, and the clients take the new version when they want it. A published version can't be replaced.

## macOS signing

`scripts/mac-bundle` puts together `Apollo Core.app`, and `scripts/mac-sign` signs it with the identifier `io.github.foryouzi.apollo-core`. Without a certificate it signs ad hoc, which is what releases have now. To sign with a Developer ID, add these secrets to the `release` environment, and the workflow signs and notarizes:

- `APPLE_CERTIFICATE_P12`: the Developer ID Application certificate with its private key, as base64.
- `APPLE_CERTIFICATE_PASSWORD`: its password.
- `APPLE_API_KEY`, `APPLE_API_KEY_ID` and `APPLE_API_ISSUER`: an App Store Connect API key.

Keep the team and the identifier the same afterwards: macOS ties a person's privacy choices to them.

The entitlement `com.apple.security.cs.allow-dyld-environment-variables` keeps `DYLD_*` for programs in terminals. Camera, microphone and Apple Events entitlements let those programs ask; they grant nothing by themselves.

An installed app is always at `~/.local/share/apollo-core/active/Apollo Core.app`, and the links in `APC_INSTALL_DIR` (default `~/.local/bin`) lead there. Older ones stay beside it while their programs run, and a later install removes them.

After launchd starts it, core is its own subject for macOS privacy, and so is each holder. Programs in a terminal belong to their holder, which must stay the same across core restarts. A restart can't repair a holder that was started without the app: open that terminal again.

`tests/macos.rs` checks this without a person. Prompts, System Settings and Local Network access still need a try by hand on a Mac.
