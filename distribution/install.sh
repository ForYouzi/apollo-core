#!/bin/sh
# Installs apollo-core (apc), or updates it:
#
#   curl -fsSL https://github.com/ForYouzi/apollo-core/releases/latest/download/install.sh | sh
#
# Into ~/.local/bin/herdr-core, with `apc` and `hc` beside it, each only if no
# program of that name exists (some window managers ship an hc). An hc that is already there is swapped
# the planned way (hc update --from): running terminals keep running. One
# from a package manager is left to it. HC_VERSION=0.0.1 picks a version;
# HERDR_RELEASES_URL points at another server (tests, mirrors).
set -eu

releases=https://github.com/ForYouzi/apollo-core/releases
bin=${HC_INSTALL_DIR:-$HOME/.local/bin}

say() { printf '%s\n' "$*"; }
fail() { say "hc: $*" >&2; exit 1; }
need() { command -v "$1" >/dev/null 2>&1 || fail "needs $1"; }
need curl
need tar

case "$(uname -s)" in
  Linux) os=linux ;;
  Darwin) os=macos ;;
  *) fail "hc runs on Linux and macOS for now" ;;
esac
case "$(uname -m)" in
  x86_64 | amd64) arch=x86_64 ;;
  arm64 | aarch64) arch=aarch64 ;;
  *) fail "no build for $(uname -m)" ;;
esac
target="$os-$arch"

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1
  else shasum -a 256 "$1" | cut -d' ' -f1; fi
}

tmp=$(mktemp -d)
trap 'rm -rf "$tmp" "$bin/herdr-core.staged"' EXIT

if [ -n "${HERDR_RELEASES_URL:-}" ]; then
  manifest="${HERDR_RELEASES_URL%/}/core/latest.json"
  [ -z "${HC_VERSION:-}" ] || manifest="${HERDR_RELEASES_URL%/}/core/$HC_VERSION/manifest.json"
elif [ -n "${HC_VERSION:-}" ]; then
  manifest="$releases/download/v$HC_VERSION/manifest.json"
else
  manifest="$releases/latest/download/manifest.json"
fi
curl -fsSL "$manifest" -o "$tmp/manifest.json" || fail "cannot reach $manifest"
# Read without jq: the manifest is flat enough for sed once spaces are gone.
flat=$(tr -d '\n ' < "$tmp/manifest.json")
entry=$(printf '%s' "$flat" | sed -n "s/.*\"$target\":{\([^}]*\)}.*/\1/p")
url=$(printf '%s' "$entry" | sed -n 's/.*"url":"\([^"]*\)".*/\1/p')
want=$(printf '%s' "$entry" | sed -n 's/.*"sha256":"\([^"]*\)".*/\1/p')
version=$(printf '%s' "$flat" | sed -n 's/^{"version":"\([^"]*\)".*/\1/p')
[ -n "$url" ] && [ -n "$want" ] || fail "no build for $target in $manifest"

curl -fsSL "$url" -o "$tmp/hc.tar.gz" || fail "download failed: $url"
[ "$(sha256 "$tmp/hc.tar.gz")" = "$want" ] || fail "the download is damaged (checksum mismatch); try again"
tar -xzf "$tmp/hc.tar.gz" -C "$tmp"
core=$tmp/herdr-core
if ! "$core" --version >/dev/null 2>&1; then
  # A noexec mount under the temp dir fails the check with EACCES, which is
  # not "cannot run here": stage on the destination filesystem and re-check.
  mkdir -p "$bin"
  core=$bin/herdr-core.staged
  cp "$tmp/herdr-core" "$core" && chmod 755 "$core" || fail "cannot stage hc in $bin"
  "$core" --version >/dev/null 2>&1 || fail "the downloaded hc does not run on this machine"
fi
# App completion must converge even before the first bundled release exists.
if [ "${HC_BUNDLE_ONLY:-0}" = 1 ] && [ ! -x "$tmp/Herdr Core.app/Contents/MacOS/herdr-core" ]; then
  exit 0
fi
mkdir -p "$bin"

bundle=0
if [ "$os" = macos ] && [ "$(id -u)" != 0 ]; then
  case "$bin" in "$HOME"/*) bundle=1 ;; esac
fi
if [ "$bundle" = 1 ] && [ -x "$tmp/Herdr Core.app/Contents/MacOS/herdr-core" ]; then
  action=installed
  [ ! -x "$bin/herdr-core" ] || action=updated
  bundled="$tmp/Herdr Core.app/Contents/MacOS/herdr-core"
  if [ "$action" = updated ]; then
    # Two of ours compare by release; one of Herdr's own by the herdr-core they match.
    if installed=$("$bin/herdr-core" --release 2>/dev/null); then candidate=$("$bundled" --release)
    else installed=$("$bin/herdr-core" --version) candidate=$("$bundled" --version); fi
    awk -v old="$installed" -v new="$candidate" 'BEGIN {
      sub(/^hc /, "", old); sub(/^hc /, "", new)
      split(old, a, /[.-]/); split(new, b, /[.-]/)
      for (i=1; i<=3; i++) { if (a[i]+0 > b[i]+0) exit 1; if (a[i]+0 < b[i]+0) exit 0 }
    }' || fail "$candidate is older than $installed; use hc update --from with --force to downgrade"
  fi
  # Signed ad hoc: the checksum above says the download is whole.
  /usr/bin/codesign --verify --strict -R '=identifier "dev.herdr.core"' "$tmp/Herdr Core.app" || fail "the download's signature is damaged"
  "$bundled" --hc-install-bundle "$bundled" "$bin/herdr-core" || fail "installing Herdr Core.app failed"
  # A fresh install must not start a core (especially not a system/root core).
  if [ "$action" = updated ]; then
    "$bin/herdr-core" server restart >/dev/null || fail "restarting the core failed"
  fi
  say "apc $version $action as Herdr Core.app. Recreate pre-update terminals if macOS privacy access is broken; running terminals were kept."
elif [ -x "$bin/herdr-core" ]; then
  # Swapped the planned way, so its terminals keep running.
  "$bin/herdr-core" update --from "$core" >/dev/null || fail "updating $bin/herdr-core failed (see above)"
  say "apc updated to $version."
else
  cp "$core" "$bin/herdr-core.new"
  chmod 755 "$bin/herdr-core.new"
  mv -f "$bin/herdr-core.new" "$bin/herdr-core"
  say "apc $version installed into $bin/herdr-core."
fi
if ! command -v hc >/dev/null 2>&1 && [ ! -e "$bin/hc" ]; then
  ln -s herdr-core "$bin/hc"
fi
# The same command: apc is what people type, hc what apps and agents already call.
if ! command -v apc >/dev/null 2>&1 && [ ! -e "$bin/apc" ] && [ ! -L "$bin/apc" ]; then
  ln -s herdr-core "$bin/apc"
fi

case ":$PATH:" in
  *":$bin:"*) ;;
  *) say "Add $bin to your PATH to use apc." ;;
esac
say "Agents: hc --skill. People: apc --help (hc is the same command)."
