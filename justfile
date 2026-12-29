set windows-shell := ["powershell.exe", "-NoLogo", "-NoProfile", "-Command"]

# Format, clippy here and for Windows, the whole suite: what CI runs on Linux.
check: lint test

# Refresh or check the wiki: command reference, examples, languages and links (no core is started).
[unix]
docs:
    sh scripts/docs.sh --write

[windows]
docs:
    $env:APC_UPDATE_DOCS='1'; cargo test --locked -p apollo-core --test cli_docs; python scripts/check-wiki.py --write

[unix]
docs-check:
    sh scripts/docs.sh --check

[windows]
docs-check:
    Remove-Item Env:APC_UPDATE_DOCS -ErrorAction SilentlyContinue; cargo test --locked -p apollo-core --test cli_docs; python scripts/check-wiki.py

[unix]
test:
    cargo test --locked

# Windows' own ConPTY swallows answers to programs: apc's tests need the one it ships.
[windows]
test:
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/fetch-conpty.ps1 -Dest target/debug
    cargo test --locked

# Format, clippy and dead code only (seconds once built). Windows is type-checked with zig stubbed.
[unix]
lint:
    cargo fmt --all -- --check
    cargo deny check
    cargo clippy --locked --all-targets -- -D warnings
    python3 scripts/dead-code.py
    PATH="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin:$PATH" AWS_LC_SYS_PREBUILT_NASM=1 ZIG="$PWD/scripts/zig-stub.sh" CC_x86_64_pc_windows_msvc="${CC_x86_64_pc_windows_msvc:-$PWD/scripts/zig-cc-cross.sh}" AR_x86_64_pc_windows_msvc="${AR_x86_64_pc_windows_msvc:-llvm-ar}" CARGO_TARGET_DIR=target/lint-windows sh -c 'cargo clippy --locked --target x86_64-pc-windows-msvc --all-targets -- -D warnings && python3 scripts/dead-code.py --target x86_64-pc-windows-msvc'

[windows]
lint:
    cargo fmt --all -- --check
    cargo deny check
    cargo clippy --locked --all-targets -- -D warnings
    python scripts/dead-code.py

fmt:
    cargo fmt --all

# After a dependency change: the licenses apc carries (`apc --licenses`).
[unix]
notices:
    scripts/notices

# Build and install this checkout; running terminals are kept.
[unix]
install:
    sh scripts/install-local.sh

[windows]
install:
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/install-local.ps1

# Release what is on master as v<version in Cargo.toml>: the tag starts the release workflow.
[unix]
release:
    #!/usr/bin/env bash
    set -euo pipefail
    tag="v$(sed -n 's/^version = "\(.*\)"/\1/p' crates/apollo-core/Cargo.toml)"
    git fetch -q origin master --tags
    sha=$(git rev-parse origin/master)
    git show "$sha:crates/apollo-core/Cargo.toml" | grep -qx "version = \"${tag#v}\"" || { echo "error: master is not at ${tag#v}"; exit 1; }
    ! git rev-parse -q --verify "refs/tags/$tag" >/dev/null || { echo "error: $tag exists; raise the version in Cargo.toml"; exit 1; }
    [ "$(gh run list --workflow ci --commit "$sha" --event push --json conclusion --jq '.[0].conclusion')" = success ] ||
      { echo "error: CI has not passed for $sha"; exit 1; }
    git tag "$tag" "$sha"
    git push origin "$tag"
    echo "$tag is on its way: gh run watch, workflow release"
