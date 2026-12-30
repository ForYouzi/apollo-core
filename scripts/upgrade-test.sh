#!/bin/sh
# Checks that an update keeps every terminal and machine running: tests/upgrade.rs, and that a device
# still on <ref> and one of this build reach each other: tests/network.
# Usage: scripts/upgrade-test.sh <ref>
# It updates from a build of <ref> (CI: the last release tag).
set -eu
ref=${1:?usage: scripts/upgrade-test.sh <ref>}
root=$(git rev-parse --show-toplevel)
cd "$root"
sha=$(git rev-parse --short "$ref")
bin=/var/tmp/apc-upgrade/$sha/apc
if [ ! -x "$bin" ]; then
    src=/var/tmp/apc-upgrade/$sha-src
    rm -rf "$src"
    git worktree add --detach "$src" "$ref"
    # Ghostty: this checkout's when the ref pins the same commit, else fetched.
    if [ "$(git ls-tree "$ref" vendor/ghostty)" = "$(git ls-tree HEAD vendor/ghostty)" ]; then
        rmdir "$src/vendor/ghostty" && ln -s "$root/vendor/ghostty" "$src/vendor/ghostty"
    else
        git -C "$src" submodule update --init --depth 1 vendor/ghostty
    fi
    # v0.0.1 calls its program apc.
    name=$(sed -n '/^\[\[bin\]\]/,/^name/s/^name = "\(.*\)"/\1/p' "$src/crates/apollo-core/Cargo.toml")
    (cd "$src" && CARGO_TARGET_DIR=/var/tmp/apc-upgrade/target cargo build --locked -q --bin "$name")
    mkdir -p "$(dirname "$bin")"
    cp "/var/tmp/apc-upgrade/target/debug/$name" "$bin"
    git worktree remove --force "$src"
fi
APC_OLD_BIN="$bin" cargo test --locked -q --test upgrade -- --include-ignored --nocapture
APC_OLD_BIN="$bin" cargo test --locked -q --test network -- --ignored --nocapture
