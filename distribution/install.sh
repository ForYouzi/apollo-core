#!/bin/sh
# Installs apollo-core (apc), or updates it:
#
#   curl -fsSL https://github.com/ForYouzi/apollo-core/releases/latest/download/install.sh | sh
#
# Into ~/.local/bin/apc, with `apc` linked to it if no program of that
# name exists. One that is already there is swapped the planned way (apc update --from): running terminals keep running. One
# from a package manager is left to it. APC_VERSION=0.0.1 picks a version;
# APC_RELEASES_URL points at another server (tests, mirrors).
set -eu

releases=https://github.com/ForYouzi/apollo-core/releases
bin=${APC_INSTALL_DIR:-$HOME/.local/bin}

say() { printf '%s\n' "$*"; }
fail() { say "apc: $*" >&2; exit 1; }
need() { command -v "$1" >/dev/null 2>&1 || fail "needs $1"; }
need curl
need tar

case "$(uname -s)" in
  Linux) os=linux ;;
  Darwin) os=macos ;;
  *) fail "apc runs on Linux and macOS for now" ;;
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
trap 'rm -rf "$tmp" "$bin/apc.staged"' EXIT

if [ -n "${APC_RELEASES_URL:-}" ]; then
  manifest="${APC_RELEASES_URL%/}/core/latest.json"
  [ -z "${APC_VERSION:-}" ] || manifest="${APC_RELEASES_URL%/}/core/$APC_VERSION/manifest.json"
elif [ -n "${APC_VERSION:-}" ]; then
  manifest="$releases/download/v$APC_VERSION/manifest.json"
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

curl -fsSL "$url" -o "$tmp/apc.tar.gz" || fail "download failed: $url"
[ "$(sha256 "$tmp/apc.tar.gz")" = "$want" ] || fail "the download is damaged (checksum mismatch); try again"
tar -xzf "$tmp/apc.tar.gz" -C "$tmp"
core=$tmp/apc
if ! "$core" --version >/dev/null 2>&1; then
  # A noexec mount under the temp dir fails the check with EACCES, which is
  # not "cannot run here": stage on the destination filesystem and re-check.
  mkdir -p "$bin"
  core=$bin/apc.staged
  cp "$tmp/apc" "$core" && chmod 755 "$core" || fail "cannot stage apc in $bin"
  "$core" --version >/dev/null 2>&1 || fail "the downloaded apc does not run on this machine"
fi
# App completion must converge even before the first bundled release exists.
if [ "${APC_BUNDLE_ONLY:-0}" = 1 ] && [ ! -x "$tmp/Apollo Core.app/Contents/MacOS/apc" ]; then
  exit 0
fi
mkdir -p "$bin"
# Never over someone else's program of that name.
if [ -e "$bin/apc" ] || [ -L "$bin/apc" ]; then
  case "$("$bin/apc" --version 2>/dev/null)" in
    "apc "*) ;;
    *) fail "$bin/apc is another program; move it, or set APC_INSTALL_DIR" ;;
  esac
fi

bundle=0
if [ "$os" = macos ] && [ "$(id -u)" != 0 ]; then
  case "$bin" in "$HOME"/*) bundle=1 ;; esac
fi
if [ "$bundle" = 1 ] && [ -x "$tmp/Apollo Core.app/Contents/MacOS/apc" ]; then
  action=installed
  [ ! -x "$bin/apc" ] || action=updated
  bundled="$tmp/Apollo Core.app/Contents/MacOS/apc"
  if [ "$action" = updated ]; then
    installed=$("$bin/apc" --version) candidate=$("$bundled" --version)
    awk -v old="$installed" -v new="$candidate" 'BEGIN {
      sub(/^apc /, "", old); sub(/^apc /, "", new)
      split(old, a, /[.-]/); split(new, b, /[.-]/)
      for (i=1; i<=3; i++) { if (a[i]+0 > b[i]+0) exit 1; if (a[i]+0 < b[i]+0) exit 0 }
    }' || fail "$candidate is older than $installed; use apc update --from with --force to downgrade"
  fi
  # Signed ad hoc: the checksum above says the download is whole.
  /usr/bin/codesign --verify --strict -R '=identifier "io.github.foryouzi.apollo-core"' "$tmp/Apollo Core.app" || fail "the download's signature is damaged"
  "$bundled" --apc-install-bundle "$bundled" "$bin/apc" || fail "installing Apollo Core.app failed"
  # A fresh install must not start a core (especially not a system/root core).
  if [ "$action" = updated ]; then
    "$bin/apc" server restart >/dev/null || fail "restarting the core failed"
  fi
  say "apc $version $action as Apollo Core.app."
elif [ -x "$bin/apc" ]; then
  # Swapped the planned way, so its terminals keep running.
  "$bin/apc" update --from "$core" >/dev/null || fail "updating $bin/apc failed (see above)"
  say "apc updated to $version."
else
  cp "$core" "$bin/apc.new"
  chmod 755 "$bin/apc.new"
  mv -f "$bin/apc.new" "$bin/apc"
  say "apc $version installed into $bin/apc."
fi

case ":$PATH:" in
  *":$bin:"*) ;;
  *) say "Add $bin to your PATH to use apc." ;;
esac
say "Agents: apc --skill. People: apc --help."
