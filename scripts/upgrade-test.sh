#!/bin/sh
# Checks that an update keeps every terminal and machine running: tests/upgrade.rs.
# Usage: scripts/upgrade-test.sh [<ref>]
# It updates from a build of <ref> (CI: the last release tag). Without one, from
# a second build of this tree, which counts as another build all the same.
set -eu
ref=${1:-}
root=$(git rev-parse --show-toplevel)
cd "$root"
if [ -z "$ref" ]; then
    echo "no earlier release given: updating from a second build of this tree"
    bin=/var/tmp/apc-upgrade/second-$$/apc
    mkdir -p "$(dirname "$bin")"
    trap 'rm -rf "$(dirname "$bin")"' EXIT
    # Other symbol names, so other bytes and another build id.
    cargo rustc --locked -q -p apollo-core --bin apollo-core -- -C metadata=second-build
    cp "${CARGO_TARGET_DIR:-target}/debug/apollo-core" "$bin"
else
    sha=$(git rev-parse --short "$ref")
    bin=/var/tmp/apc-upgrade/$sha/apc
fi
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
