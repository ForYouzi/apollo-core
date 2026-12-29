#!/bin/sh
# Builds a release binary into ~/.local/bin (replacing any older one), then
# restarts the core the planned way so running terminals pick up the new build
# (never handing this shell's environment to a core it has to start).
set -eu
cd "$(dirname "$0")/.."
nice -n 10 cargo build --locked --release
bin="${APC_INSTALL_DIR:-$HOME/.local/bin}"
mkdir -p "$bin"
other() { { [ -e "$1" ] || [ -L "$1" ]; } && case "$("$1" --version 2>/dev/null)" in "apollo-core "*) false ;; esac; }
if [ "$(uname -s)" = Darwin ]; then
  app="target/release/Apollo Core.app"
  rm -rf "$app"
  sh scripts/mac-bundle target/release/apollo-core "$app"
  bash scripts/mac-sign "$app"
  "$app/Contents/MacOS/apollo-core" --apc-install-bundle "$app/Contents/MacOS/apollo-core" "$bin/apollo-core"
else
  if other "$bin/apollo-core"; then
    echo "$bin/apollo-core is another program; move it, or set APC_INSTALL_DIR" >&2
    exit 1
  fi
  install -m 755 target/release/apollo-core "$bin/apollo-core.new"
  mv -f "$bin/apollo-core.new" "$bin/apollo-core"
  if ! other "$bin/apc"; then
    ln -s apollo-core "$bin/apollo-core.new"
    mv -f "$bin/apollo-core.new" "$bin/apc"
  fi
fi
if other "$bin/apc"; then echo "$bin/apc is another program and stays: here the command is only apollo-core."; fi
sh scripts/restart-core.sh "$bin/apollo-core"
