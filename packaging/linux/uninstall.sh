#!/usr/bin/env bash
# Removes a Nayuta installation made by install.sh.
#
# It reads share/nayuta/install-manifest.txt, so only files that install.sh created are touched:
# user data (~/.local/share/nayuta) and the config (~/.config/nayuta) are left alone unless
# --purge is given.
#
#   uninstall.sh                 # remove the program files of the installation this script is in
#   uninstall.sh --purge         # also delete dictionaries, learned data and settings
#   uninstall.sh --prefix DIR    # uninstall the installation under DIR
#   uninstall.sh --system        # /usr/local
#   uninstall.sh --dry-run       # show what would be removed

set -euo pipefail

SELF="${BASH_SOURCE[0]:-}"
SELF_DIR=""
if [ -n "$SELF" ] && [ -f "$SELF" ]; then
  SELF_DIR="$(cd "$(dirname "$SELF")" && pwd)"
fi

PURGE=0
DRY_RUN=0
PREFIX=""
SYSTEM=0

usage() {
  cat <<'EOF'
Usage: uninstall.sh [options]

  --prefix DIR     uninstall the installation under DIR
  --system         shorthand for --prefix /usr/local
  --purge          also remove ~/.local/share/nayuta and ~/.config/nayuta
  --dry-run        print the paths that would be removed
  -h, --help       show this help
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
  --prefix)
    shift
    [ $# -gt 0 ] || {
      echo "error: --prefix needs a directory" >&2
      exit 1
    }
    PREFIX="$1"
    ;;
  --prefix=*) PREFIX="${1#--prefix=}" ;;
  --system) SYSTEM=1 ;;
  --purge) PURGE=1 ;;
  --dry-run) DRY_RUN=1 ;;
  -h | --help)
    usage
    exit 0
    ;;
  *)
    echo "error: unknown option: $1 (see --help)" >&2
    exit 1
    ;;
  esac
  shift
done

log() { printf '\033[36m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[33mwarning:\033[0m %s\n' "$*" >&2; }

# `install.sh` copies this script to <prefix>/share/nayuta/uninstall.sh, so the prefix is inferable.
if [ -z "$PREFIX" ] && [ -n "$SELF_DIR" ]; then
  PREFIX="$(cd "$SELF_DIR/../.." && pwd)"
fi
if [ -z "$PREFIX" ]; then
  [ "$SYSTEM" -eq 1 ] && PREFIX="/usr/local" || PREFIX="$HOME/.local"
fi
PREFIX="${PREFIX%/}"

MANIFEST="$PREFIX/share/nayuta/install-manifest.txt"
DATA_DIR="$PREFIX/share/nayuta"

if [ ! -f "$MANIFEST" ]; then
  warn "no manifest at $MANIFEST"
  warn "nothing was installed by install.sh into $PREFIX (a .deb is removed with apt/dpkg)"
  exit 1
fi

ROOT_CMD=()
if [ ! -w "$DATA_DIR" ] && [ "$(id -u)" -ne 0 ]; then
  if command -v "${NAYUTA_SUDO:-sudo}" >/dev/null 2>&1; then
    ROOT_CMD=("${NAYUTA_SUDO:-sudo}")
  else
    echo "error: $PREFIX is not writable; re-run with sudo" >&2
    exit 1
  fi
fi

run() {
  if [ ${#ROOT_CMD[@]} -gt 0 ]; then
    "${ROOT_CMD[@]}" "$@"
  else
    "$@"
  fi
}

if pgrep -u "$(id -u)" -x nayuta-daemon >/dev/null 2>&1; then
  log "stopping the running nayuta-daemon"
  pkill -u "$(id -u)" -x nayuta-daemon 2>/dev/null || true
  for _ in $(seq 1 50); do
    pgrep -u "$(id -u)" -x nayuta-daemon >/dev/null 2>&1 || break
    sleep 0.1
  done
fi

# Newest first so directories become empty before they are pruned.
log "removing installed files"
paths="$(grep -v '^prefix=' "$MANIFEST" | grep -v '^$' | sort -r || true)"
removed=0
while IFS= read -r path; do
  [ -n "$path" ] || continue
  case "$path" in
  "$PREFIX"/*) ;;
  *)
    warn "skipping a path outside $PREFIX: $path"
    continue
    ;;
  esac
  if [ ! -e "$path" ] && [ ! -L "$path" ]; then
    continue
  fi
  if [ "$DRY_RUN" -eq 1 ]; then
    printf 'would remove %s\n' "$path"
  else
    run rm -rf -- "$path"
  fi
  removed=$((removed + 1))
done <<<"$paths"

if [ "$DRY_RUN" -eq 0 ]; then
  # The manifest itself is not listed in the manifest, so remove it explicitly.
  run rm -f -- "$MANIFEST"

  # Remove empty directories left behind, deepest first, but never the prefix itself. Cache files
  # written by update-desktop-database / gtk-update-icon-cache are left alone: they belong to the
  # shared XDG directories, not to this installation.
  find "$PREFIX/share/nayuta" "$PREFIX/share/fcitx5" "$PREFIX/share/ibus" \
    "$PREFIX/share/applications" "$PREFIX/share/icons" "$PREFIX/lib" "$PREFIX/bin" \
    -mindepth 1 -depth -type d -empty -delete 2>/dev/null || true
fi

echo "$( [ "$DRY_RUN" -eq 1 ] && printf 'would remove' || printf 'removed' ) $removed path(s) from $PREFIX"

if [ "$PURGE" -eq 1 ]; then
  log "purging user data and settings"
  for path in "${XDG_DATA_HOME:-$HOME/.local/share}/nayuta" \
    "${XDG_CONFIG_HOME:-$HOME/.config}/nayuta" \
    "${XDG_CACHE_HOME:-$HOME/.cache}/nayuta" \
    "${XDG_RUNTIME_DIR:-/tmp}/nayuta/daemon.sock"; do
    if [ -e "$path" ] || [ -L "$path" ]; then
      if [ "$DRY_RUN" -eq 1 ]; then
        printf 'would remove %s\n' "$path"
      else
        rm -rf -- "$path"
      fi
    fi
  done
fi

cat <<EOF

Done. Restart the input method to unload the addon:
  fcitx5-remote -r     (fcitx5)
  ibus-daemon -drx     (IBus)
and remove "Nayuta" from the input method list if it is still listed there.
EOF
