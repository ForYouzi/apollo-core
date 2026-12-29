#!/bin/sh
# Builds a release binary into ~/.local/bin (replacing any older one), then
# restarts the core the planned way so running terminals pick up the new build
# (never handing this shell's environment to a core it has to start).
set -eu
cd "$(dirname "$0")/.."
nice -n 10 cargo build --locked --release
bin="${APC_INSTALL_DIR:-$HOME/.local/bin}"
mkdir -p "$bin"
if [ "$(uname -s)" = Darwin ]; then
  app="target/release/Apollo Core.app"
  rm -rf "$app"
  sh scripts/mac-bundle target/release/apc "$app"
  bash scripts/mac-sign "$app"
  "$app/Contents/MacOS/apc" --apc-install-bundle "$app/Contents/MacOS/apc" "$bin/apc"
else
  case "$([ ! -e "$bin/apc" ] || "$bin/apc" --version 2>/dev/null || echo unknown)" in
    "" | "apollo-core "*) ;;
    *) echo "$bin/apc is another program; move it, or set APC_INSTALL_DIR" >&2; exit 1 ;;
  esac
  install -m 755 target/release/apc "$bin/apc.new"
  mv -f "$bin/apc.new" "$bin/apc"
fi
sh scripts/restart-core.sh "$bin/apc"
