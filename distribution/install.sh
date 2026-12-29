#!/bin/sh
# Installs apollo-core, or updates it:
#
#   curl -fsSL https://github.com/ForYouzi/apollo-core/releases/latest/download/install.sh | sh
#
# Into ~/.local/bin/apollo-core, with apc beside it, a link to it. One that is
# already there is swapped the planned way (apc update --from): running
# terminals keep running. Another program called apollo-core stops this; one
# called apc stays, and then only apollo-core is installed. APC_VERSION=0.0.1
# picks a version; APC_RELEASES_URL points at another server (tests, mirrors).
set -eu

releases=https://github.com/ForYouzi/apollo-core/releases
bin=${APC_INSTALL_DIR:-$HOME/.local/bin}

say() { printf '%s\n' "$*"; }
fail() { say "apollo-core: $*" >&2; exit 1; }
need() { command -v "$1" >/dev/null 2>&1 || fail "needs $1"; }
need curl
need tar

case "$(uname -s)" in
  Linux) os=linux ;;
  Darwin) os=macos ;;
  *) fail "it runs on Linux and macOS for now" ;;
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
staged=
trap 'rm -rf "$tmp"; [ -z "$staged" ] || rm -f "$staged"' EXIT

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

curl -fsSL "$url" -o "$tmp/core.tar.gz" || fail "download failed: $url"
[ "$(sha256 "$tmp/core.tar.gz")" = "$want" ] || fail "the download is damaged (checksum mismatch); try again"
tar -xzf "$tmp/core.tar.gz" -C "$tmp"
# A version before 0.0.2 is only called apc.
name=apollo-core
[ -e "$tmp/$name" ] || name=apc
core=$tmp/$name
if ! "$core" --version >/dev/null 2>&1; then
  # A noexec mount under the temp dir fails the check with EACCES, which is
  # not "cannot run here": stage on the destination filesystem and re-check.
  mkdir -p "$bin"
  staged=$(mktemp "$bin/.apc.XXXXXX") || fail "cannot write to $bin"
  core=$staged
  cp "$tmp/$name" "$core" && chmod 755 "$core" || fail "cannot stage it in $bin"
  "$core" --version >/dev/null 2>&1 || fail "the downloaded program does not run on this machine"
fi
mkdir -p "$bin"
# What is in the place of a name: nothing, one of ours, or another program,
# which is never replaced. Our own link that leads nowhere is nothing.
place() {
  if [ -e "$bin/$1" ]; then
    case "$("$bin/$1" --version 2>/dev/null)" in "apollo-core "*) echo ours ;; *) echo taken ;; esac
  elif [ -L "$bin/$1" ]; then
    case "$(readlink "$bin/$1")" in apollo-core | apc) echo free ;; *) echo taken ;; esac
  else
    echo free
  fi
}
short=$(place apc)
[ "$(place $name)" != taken ] || fail "$bin/$name is another program; move it, or set APC_INSTALL_DIR"
installed=
[ "$short" != ours ] || installed=$bin/apc
[ "$(place apollo-core)" != ours ] || installed=$bin/apollo-core

bundle=0
if [ "$os" = macos ] && [ "$(id -u)" != 0 ]; then
  case "$bin" in "$HOME"/*) bundle=1 ;; esac
fi
bundled="$tmp/Apollo Core.app/Contents/MacOS/$name"
if [ "$bundle" = 1 ] && [ -x "$bundled" ]; then
  action=installed
  if [ -n "$installed" ]; then
    action=updated
    was=$("$installed" --version) candidate=$("$bundled" --version)
    awk -v old="$was" -v new="$candidate" 'BEGIN {
      sub(/^apollo-core /, "", old); sub(/^apollo-core /, "", new)
      split(old, a, /[.-]/); split(new, b, /[.-]/)
      for (i=1; i<=3; i++) { if (a[i]+0 > b[i]+0) exit 1; if (a[i]+0 < b[i]+0) exit 0 }
    }' || fail "$candidate is older than $was; use apc update --from with --force to downgrade"
  fi
  # Signed ad hoc: the checksum above says the download is whole.
  /usr/bin/codesign --verify --strict -R '=identifier "io.github.foryouzi.apollo-core"' "$tmp/Apollo Core.app" || fail "the download's signature is damaged"
  "$bundled" --apc-install-bundle "$bundled" "$bin/$name" || fail "installing Apollo Core.app failed"
  # A fresh install must not start a core (especially not a system/root core).
  if [ "$action" = updated ]; then
    "$bin/$name" server restart >/dev/null || fail "restarting the core failed"
  fi
  say "apollo-core $version $action as Apollo Core.app."
elif [ -n "$installed" ]; then
  # Swapped the planned way, so its terminals keep running.
  "$installed" update --from "$core" >/dev/null || fail "updating $installed failed (see above)"
  say "apollo-core updated to $version."
else
  [ -n "$staged" ] || staged=$(mktemp "$bin/.apc.XXXXXX") || fail "cannot write to $bin"
  [ "$core" = "$staged" ] || cp "$core" "$staged"
  chmod 755 "$staged"
  mv -f "$staged" "$bin/$name"
  if [ "$name" = apollo-core ] && [ "$short" = free ]; then
    ln -s apollo-core "$staged"
    mv -f "$staged" "$bin/apc"
  fi
  say "apollo-core $version installed into $bin/$name."
fi
command=apc
if [ "$short" = taken ]; then
  command=apollo-core
  say "$bin/apc is another program and stays: here the command is only apollo-core."
fi

case ":$PATH:" in
  *":$bin:"*) ;;
  *) say "Add $bin to your PATH to use it." ;;
esac
say "Agents: $command --skill. People: $command --help."
