#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
NAYUTA_SRC="${NAYUTA_SRC:-$HOME/products/Nayuta}"
SRC_ASSETS="$NAYUTA_SRC/android/app/src/main/assets"
DST_ASSETS="$REPO_ROOT/assets"

if [ ! -d "$SRC_ASSETS" ]; then
  echo "error: Nayuta assets not found at $SRC_ASSETS" >&2
  echo "hint: set NAYUTA_SRC=/path/to/Nayuta" >&2
  exit 1
fi

MODE="${1:---symlink}"
rm -rf "$DST_ASSETS"

case "$MODE" in
  --symlink)
    ln -s "$SRC_ASSETS" "$DST_ASSETS"
    echo "linked $DST_ASSETS -> $SRC_ASSETS"
    ;;
  --copy)
    cp -rL "$SRC_ASSETS" "$DST_ASSETS"
    echo "copied $SRC_ASSETS -> $DST_ASSETS"
    ;;
  *)
    echo "usage: $0 [--symlink|--copy]" >&2
    exit 1
    ;;
esac
