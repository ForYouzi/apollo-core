#!/usr/bin/env bash
# Updates the published v0.0.1 with the archives in <dist>, goes back to it, and forward again, on this
# system and in folders of its own below <scratch>: the release workflow's "try", or by hand.
# v0.0.1 is called `apc` only, and looks for that in what it downloads.
#   scripts/try-upgrade.sh <dist> <version> <scratch>
set -euo pipefail
dist=$(cd "$1" && pwd) version=$2
mkdir -p "$3" && scratch=$(cd "$3" && pwd)
export APC_SESSION=try-upgrade
github=https://github.com/ForYouzi/apollo-core/releases/download
ping=(ping -c 600 127.0.0.1)
if [ "${OS:-}" = Windows_NT ]; then
  export APC_INSTALL_DIR="$(cygpath -w "$scratch/old")"
  export MSYS2_ENV_CONV_EXCL=APC_RELEASES_URL
  bin=$scratch/old site=/$(cygpath -m "$scratch/site") ping=(ping -n 600 127.0.0.1)
  curl -fsSL "$github/v0.0.1/install.ps1" -o "$scratch/install.ps1"
  APC_RELEASES_URL= APC_VERSION=0.0.1 powershell -NoProfile -ExecutionPolicy Bypass -File "$(cygpath -w "$scratch/install.ps1")"
else
  export HOME=$scratch/old
  mkdir -p "$HOME"
  bin=$HOME/.local/bin site=$scratch/site
  curl -fsSL "$github/v0.0.1/install.sh" | APC_RELEASES_URL= APC_VERSION=0.0.1 sh
fi
trap '"$bin/apc" server stop' EXIT

mkdir -p "$scratch/site/core/$version" "$scratch/site/core/0.0.1"
cp "$dist"/apollo-core-* "$scratch/site/core/$version/"
sed "s|https://github.com/[^\"]*/v$version/|file://$site/core/$version/|" "$dist/manifest.json" > "$scratch/site/core/latest.json"
curl -fsSL "$github/v0.0.1/manifest.json" -o "$scratch/site/core/0.0.1/manifest.json"
export APC_RELEASES_URL=file://$site

says() { [ "$("$bin/$1" --version | tr -d '\r')" = "apollo-core $2" ] || { echo "$1 is not $2"; ls -l "$bin"; exit 1; }; }
lives() { "$bin/apc" --json get "$t" | grep -q '"state":"live"' || { echo "$t did not stay"; exit 1; }; }
says apc 0.0.1
"$bin/apc" server start
t=$("$bin/apc" --json run --bg "${ping[@]}" | sed 's/.*"address":"\([^"]*\)".*/\1/')

"$bin/apc" update
says apc "$version"; says apollo-core "$version"; lives
"$bin/apollo-core" update --force
says apc "$version"; says apollo-core "$version"; lives
"$bin/apollo-core" update --version 0.0.1 --force
says apc 0.0.1; lives
[ ! -e "$bin/apollo-core" ] && [ ! -L "$bin/apollo-core" ] || { echo "apollo-core stayed for v0.0.1"; exit 1; }
"$bin/apc" update
says apc "$version"; says apollo-core "$version"; lives
echo "v0.0.1 -> $version -> v0.0.1 -> $version: both names, and $t kept running"
