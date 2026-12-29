#!/bin/sh
# The wiki against the program (help, commands in examples) and against itself (languages, links, navigation).
set -eu
case "${1:---check}" in
  --write) export APC_UPDATE_DOCS=1 ;;
  --check) unset APC_UPDATE_DOCS ;;
  *) echo 'usage: sh scripts/docs.sh [--write|--check]' >&2; exit 2 ;;
esac
cargo test --locked -p apollo-core --test cli_docs
python3 scripts/check-wiki.py "${1:---check}"
