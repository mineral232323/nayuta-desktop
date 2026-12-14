#!/usr/bin/env bash
# Nayuta Japanese IME — Linux installer.
#
# Two ways to run it:
#
#   1. One-liner (downloads the latest release tarball, no sudo, installs into ~/.local):
#        curl -fsSL https://raw.githubusercontent.com/mineral232323/nayuta/main/packaging/linux/install.sh | bash
#        curl -fsSL .../install.sh | bash -s -- --system       # /usr/local, needs sudo
#
#   2. From an unpacked tarball (the files sit next to this script):
#        ./install.sh [--system]
#
# Everything installed into a custom prefix stays self-contained: the fcitx5 addon definition
# points at the addon by absolute path, so no environment variable has to be exported.
#
# Layout written under PREFIX (default ~/.local, /usr/local with --system):
#   bin/{nayuta-daemon,nayuta-cli,ibus-engine-nayuta,nayuta-settings}
#   lib/nayuta/libonnxruntime.so
#   lib/fcitx5/nayuta.so
#   share/nayuta/assets/{dict,model}/...
#   share/fcitx5/addon/nayuta.conf, share/fcitx5/inputmethod/nayuta.conf
#   share/ibus/component/nayuta.xml
#   share/applications/nayuta-settings.desktop
#   share/icons/hicolor/128x128/apps/nayuta-settings.png
#   share/nayuta/install-manifest.txt      (used by uninstall.sh)

set -euo pipefail

REPO="${NAYUTA_REPO:-mineral232323/nayuta}"
# Base URL of the release downloads; overridable so the installer can be exercised against a local
# file server (or a mirror) without publishing anything.
RELEASE_BASE="${NAYUTA_RELEASE_BASE:-https://github.com/$REPO/releases}"
ASSET_NAME="nayuta-linux-x64.tar.gz"

SELF="${BASH_SOURCE[0]:-}"
SELF_DIR=""
if [ -n "$SELF" ] && [ -f "$SELF" ]; then
  SELF_DIR="$(cd "$(dirname "$SELF")" && pwd)"
fi

SYSTEM=0
PREFIX=""
VERSION=""
WITH_FCITX5=1
WITH_IBUS=1
FORCE=0

usage() {
  cat <<'EOF'
Usage: install.sh [options]

  --system            install into /usr/local (needs sudo) instead of ~/.local
  --prefix DIR        install into DIR
  --version TAG       release tag to download, e.g. v0.1.0 (default: latest)
  --no-fcitx5         skip the fcitx5 addon
  --no-ibus           skip the IBus engine
  --force             reinstall/replace an existing installation
  -h, --help          show this help

Environment:
  NAYUTA_REPO         GitHub owner/repo to download from (default mineral232323/nayuta)
  NAYUTA_RELEASE_BASE base URL for downloads (default https://github.com/$NAYUTA_REPO/releases)
  NAYUTA_SUDO         command used for --system when not root (default: sudo)
EOF
}

log() { printf '\033[36m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[33mwarning:\033[0m %s\n' "$*" >&2; }
die() {
  printf '\033[31merror:\033[0m %s\n' "$*" >&2
  exit 1
}

# curl with HTTPS enforced for the default GitHub base, but plain HTTP allowed for an explicit
# NAYUTA_RELEASE_BASE (a local file server or an internal mirror).
curl_dl() {
  if printf '%s' "$RELEASE_BASE" | grep -q '^https://'; then
    curl -fL --retry 3 --proto '=https' "$@"
  else
    curl -fL --retry 3 "$@"
  fi
}

while [ $# -gt 0 ]; do
  case "$1" in
  --system) SYSTEM=1 ;;
  --prefix)
    shift
    [ $# -gt 0 ] || die "--prefix needs a directory"
    PREFIX="$1"
    ;;
  --prefix=*) PREFIX="${1#--prefix=}" ;;
  --version)
    shift
    [ $# -gt 0 ] || die "--version needs a tag"
    VERSION="$1"
    ;;
  --version=*) VERSION="${1#--version=}" ;;
  --no-fcitx5) WITH_FCITX5=0 ;;
  --no-ibus) WITH_IBUS=0 ;;
  --force) FORCE=1 ;;
  -h | --help)
    usage
    exit 0
    ;;
  *) die "unknown option: $1 (see --help)" ;;
  esac
  shift
done

# ---------------------------------------------------------------------------
# Target prefix
# ---------------------------------------------------------------------------
ROOT_CMD=()
if [ -z "$PREFIX" ]; then
  if [ "$SYSTEM" -eq 1 ]; then
    PREFIX="/usr/local"
  else
    PREFIX="$HOME/.local"
  fi
fi
PREFIX="${PREFIX%/}"
case "$PREFIX" in
/*) ;;
*) die "prefix must be an absolute path: $PREFIX" ;;
esac

# Escape for the sed replacement below (the prefix becomes a literal path in an ini file).
PREFIX_SED="$(printf '%s' "$PREFIX" | sed -e 's/[\\&|]/\\&/g')"

# Empty arrays are unset for `set -u` on bash < 4.4, so this always exists.
ROOT_CMD=()
if [ ! -w "$(dirname "$PREFIX")" ] && [ ! -w "$PREFIX" ] && [ "$(id -u)" -ne 0 ]; then
  if command -v "${NAYUTA_SUDO:-sudo}" >/dev/null 2>&1; then
    ROOT_CMD=("${NAYUTA_SUDO:-sudo}")
  else
    die "$PREFIX is not writable by $(id -un); re-run as root or pass an explicit --prefix"
  fi
fi

log "installing into $PREFIX"

# Newest release tag of the repository, prereleases included. GitHub's `releases/latest` only
# points at a full release and every Nayuta release is currently a prerelease, so the tag has to be
# looked up: `gh` when present, the API next, and the releases Atom feed last (it has no rate
# limit, and a bare curl one-liner cannot assume `gh` exists).
latest_release_tag() {
  local api_url="https://api.github.com/repos/$REPO/releases?per_page=30"
  local tag=""
  if command -v gh >/dev/null 2>&1; then
    tag="$(gh api "repos/$REPO/releases?per_page=30" \
      --jq "[.[] | select(.draft != true) | select([.assets[]?.name] | index(\"$ASSET_NAME\"))] | .[0].tag_name // empty" \
      2>/dev/null)" || tag=""
  fi
  if [ -z "$tag" ] && command -v python3 >/dev/null 2>&1; then
    tag="$(curl -fsL --retry 3 \
      -H 'Accept: application/vnd.github+json' -H 'User-Agent: nayuta-install' \
      "$api_url" 2>/dev/null |
      python3 -c '
import json
import sys

asset = sys.argv[1]
try:
    releases = json.load(sys.stdin)
except Exception:
    sys.exit(1)
for rel in releases:
    if rel.get("draft"):
        continue
    if any(a.get("name") == asset for a in rel.get("assets") or []):
        print(rel.get("tag_name") or "")
        break
' "$ASSET_NAME" 2>/dev/null)" || tag=""
  fi
  if [ -z "$tag" ]; then
    # python3 が無い／JSON が想定外のときの予備経路。アセットでは絞れないので先頭の tag を採る。
    tag="$(curl -fsL --retry 3 \
      -H 'Accept: application/vnd.github+json' -H 'User-Agent: nayuta-install' \
      "$api_url" 2>/dev/null |
      sed -n 's/.*"tag_name": *"\([^"]*\)".*/\1/p' | head -n 1)" || tag=""
  fi
  if [ -z "$tag" ]; then
    tag="$(curl -fsL --retry 3 \
      "${NAYUTA_RELEASES_PAGE:-https://github.com/$REPO}/releases.atom" 2>/dev/null |
      sed -n 's|.*releases/tag/\([^"/]*\)".*|\1|p' | head -n 1)" || tag=""
  fi
  [ -n "$tag" ] || return 1
  printf '%s\n' "$tag"
}

run() {
  if [ ${#ROOT_CMD[@]} -gt 0 ]; then
    "${ROOT_CMD[@]}" "$@"
  else
    "$@"
  fi
}

# ---------------------------------------------------------------------------
# Locate the bundle (local tarball contents, or download a release)
# ---------------------------------------------------------------------------
TMP_DIR="$(mktemp -d)"
MANIFEST="$TMP_DIR/manifest.txt"
: >"$MANIFEST"
cleanup() { rm -rf "$TMP_DIR"; }
trap cleanup EXIT

BUNDLE=""
if [ -n "$SELF_DIR" ] && [ -f "$SELF_DIR/bin/nayuta-daemon" ]; then
  BUNDLE="$SELF_DIR"
  log "using the bundle next to this script: $BUNDLE"
else
  command -v curl >/dev/null 2>&1 || die "curl is required to download the release"
  command -v tar >/dev/null 2>&1 || die "tar is required to unpack the release"

  # Resolve the release to download. `releases/latest` only ever points at a non-prerelease
  # release, and every Nayuta release so far is a prerelease, so fall back to the newest release
  # (prereleases included) when that 404s.
  if [ -n "$VERSION" ]; then
    URL="$RELEASE_BASE/download/$VERSION/$ASSET_NAME"
    log "downloading $URL"
    curl_dl -o "$TMP_DIR/$ASSET_NAME" "$URL" ||
      die "download failed: $URL (is $VERSION a published release with $ASSET_NAME?)"
  else
    URL="$RELEASE_BASE/latest/download/$ASSET_NAME"
    log "downloading $URL"
    if ! curl_dl -o "$TMP_DIR/$ASSET_NAME" "$URL"; then
      TAG="$(latest_release_tag)" || die "cannot find a release to download from $REPO"
      URL="$RELEASE_BASE/download/$TAG/$ASSET_NAME"
      log "no non-prerelease release named 'latest'; using $TAG"
      log "downloading $URL"
      curl_dl -o "$TMP_DIR/$ASSET_NAME" "$URL" ||
        die "download failed: $URL (does $TAG ship $ASSET_NAME?)"
    fi
  fi
  tar -xzf "$TMP_DIR/$ASSET_NAME" -C "$TMP_DIR" || die "cannot unpack $ASSET_NAME"
  BUNDLE="$TMP_DIR/nayuta-linux-x64"
  [ -d "$BUNDLE" ] || die "unexpected archive layout: nayuta-linux-x64/ not found"
fi

BIN_DIR="$PREFIX/bin"
LIB_DIR="$PREFIX/lib/nayuta"
ADDON_DIR="$PREFIX/lib/fcitx5"
DATA_DIR="$PREFIX/share/nayuta"
FCITX5_DATA_DIR="$PREFIX/share/fcitx5"
IBUS_DATA_DIR="$PREFIX/share/ibus"

if [ "$FORCE" -eq 0 ] && [ -e "$ADDON_DIR/nayuta.so" ]; then
  die "$ADDON_DIR/nayuta.so already exists; pass --force to overwrite (or use uninstall.sh first)"
fi

# ---------------------------------------------------------------------------
# Install files
# ---------------------------------------------------------------------------
log "creating directories"
run mkdir -p "$BIN_DIR" "$LIB_DIR" "$DATA_DIR" \
  "$PREFIX/share/applications" "$PREFIX/share/icons/hicolor/128x128/apps"
if [ "$WITH_FCITX5" -eq 1 ]; then
  run mkdir -p "$ADDON_DIR" "$FCITX5_DATA_DIR/addon" "$FCITX5_DATA_DIR/inputmethod"
fi
if [ "$WITH_IBUS" -eq 1 ]; then
  run mkdir -p "$IBUS_DATA_DIR/component"
fi

install_file() {
  # install_file SRC DEST MODE
  run install -D -m "$3" "$1" "$2"
  printf '%s\n' "$2" >>"$MANIFEST"
}

log "installing binaries"
for bin in nayuta-daemon nayuta-cli; do
  [ -f "$BUNDLE/bin/$bin" ] || die "bundle is missing bin/$bin"
  install_file "$BUNDLE/bin/$bin" "$BIN_DIR/$bin" 0755
done
if [ -f "$BUNDLE/bin/ibus-engine-nayuta" ]; then
  install_file "$BUNDLE/bin/ibus-engine-nayuta" "$BIN_DIR/ibus-engine-nayuta" 0755
elif [ "$WITH_IBUS" -eq 1 ]; then
  die "bundle is missing bin/ibus-engine-nayuta"
fi
if [ -f "$BUNDLE/bin/nayuta-settings" ]; then
  install_file "$BUNDLE/bin/nayuta-settings" "$BIN_DIR/nayuta-settings" 0755
else
  warn "bundle has no bin/nayuta-settings; skipping the settings app"
fi

log "installing ONNX Runtime (libonnxruntime.so)"
[ -f "$BUNDLE/lib/nayuta/libonnxruntime.so" ] ||
  die "bundle is missing lib/nayuta/libonnxruntime.so"
install_file "$BUNDLE/lib/nayuta/libonnxruntime.so" "$LIB_DIR/libonnxruntime.so" 0755

log "installing dictionary and model assets"
[ -f "$BUNDLE/share/nayuta/assets/dict/lexicon.ndict" ] ||
  die "bundle is missing share/nayuta/assets/dict/lexicon.ndict"
run mkdir -p "$DATA_DIR"
# A development setup often leaves assets/ as a symlink into a source tree. Copying into it would
# either fail cryptically or write into that tree, so replace the link instead of following it.
if [ -L "$DATA_DIR/assets" ]; then
  log "replacing the existing assets symlink"
  run rm -f "$DATA_DIR/assets"
elif [ -e "$DATA_DIR/assets" ] && [ -n "$(ls -A "$DATA_DIR/assets" 2>/dev/null)" ]; then
  log "replacing the existing assets directory"
  run rm -rf "$DATA_DIR/assets"
fi
run cp -R "$BUNDLE/share/nayuta/assets" "$DATA_DIR/"
# The daemon mmaps the dictionary read-only.
run chmod -R u+rwX,go+rX,go-w "$DATA_DIR/assets"
printf '%s\n' "$DATA_DIR/assets/dict" "$DATA_DIR/assets/model" >>"$MANIFEST"

if [ "$WITH_FCITX5" -eq 1 ]; then
  log "installing the fcitx5 addon"
  [ -f "$BUNDLE/lib/fcitx5/nayuta.so" ] || die "bundle is missing lib/fcitx5/nayuta.so"
  install_file "$BUNDLE/lib/fcitx5/nayuta.so" "$ADDON_DIR/nayuta.so" 0755

  # fcitx5 only searches its compile-time addon directory for the module, so a custom prefix needs
  # an absolute `Library` path (the loader appends `.so` and checks the path as-is).
  run install -D -m 0644 "$BUNDLE/share/fcitx5/addon/nayuta.conf" \
    "$FCITX5_DATA_DIR/addon/nayuta.conf"
  run sed -i \
    -e "s|^Library=.*|Library=$PREFIX_SED/lib/fcitx5/nayuta|" \
    "$FCITX5_DATA_DIR/addon/nayuta.conf"
  run install -D -m 0644 "$BUNDLE/share/fcitx5/inputmethod/nayuta.conf" \
    "$FCITX5_DATA_DIR/inputmethod/nayuta.conf"
  printf '%s\n' "$FCITX5_DATA_DIR/addon/nayuta.conf" \
    "$FCITX5_DATA_DIR/inputmethod/nayuta.conf" >>"$MANIFEST"
fi

if [ "$WITH_IBUS" -eq 1 ]; then
  log "installing the IBus component"
  [ -f "$BUNDLE/share/ibus/component/nayuta.xml" ] ||
    die "bundle is missing share/ibus/component/nayuta.xml"
  install_file "$BUNDLE/share/ibus/component/nayuta.xml" \
    "$IBUS_DATA_DIR/component/nayuta.xml" 0644
  # IBus launches the engine by the recorded path; a bare name would need $PREFIX/bin in PATH.
  run sed -i \
    -e "s|<exec>[^<]*</exec>|<exec>$PREFIX_SED/bin/ibus-engine-nayuta --ibus</exec>|" \
    "$IBUS_DATA_DIR/component/nayuta.xml"
fi

if [ -f "$BUNDLE/share/applications/nayuta-settings.desktop" ]; then
  log "installing the settings desktop entry"
  install_file "$BUNDLE/share/applications/nayuta-settings.desktop" \
    "$PREFIX/share/applications/nayuta-settings.desktop" 0644
  run sed -i \
    -e "s|^Exec=[^ ]*|Exec=$PREFIX_SED/bin/nayuta-settings|" \
    "$PREFIX/share/applications/nayuta-settings.desktop"
fi
if [ -f "$BUNDLE/share/icons/hicolor/128x128/apps/nayuta-settings.png" ]; then
  install_file "$BUNDLE/share/icons/hicolor/128x128/apps/nayuta-settings.png" \
    "$PREFIX/share/icons/hicolor/128x128/apps/nayuta-settings.png" 0644
fi
if [ -f "$BUNDLE/share/doc/nayuta/README.md" ]; then
  run install -D -m 0644 "$BUNDLE/share/doc/nayuta/README.md" "$DATA_DIR/README.md"
  printf '%s\n' "$DATA_DIR/README.md" >>"$MANIFEST"
fi

# Ship the uninstaller so an installed tree can always remove itself.
if [ -f "$BUNDLE/uninstall.sh" ]; then
  run install -D -m 0755 "$BUNDLE/uninstall.sh" "$DATA_DIR/uninstall.sh"
  printf '%s\n' "$DATA_DIR/uninstall.sh" >>"$MANIFEST"
fi

# Written last so a partially failed installation does not claim to be complete.
printf 'prefix=%s\n' "$PREFIX" >>"$MANIFEST"
run install -D -m 0644 "$MANIFEST" "$DATA_DIR/install-manifest.txt"

# ---------------------------------------------------------------------------
# Refresh caches and report
# ---------------------------------------------------------------------------
if command -v update-desktop-database >/dev/null 2>&1; then
  run update-desktop-database "$PREFIX/share/applications" >/dev/null 2>&1 || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1 && [ -d "$PREFIX/share/icons/hicolor" ]; then
  run gtk-update-icon-cache -qtf "$PREFIX/share/icons/hicolor" >/dev/null 2>&1 || true
fi

# A stale daemon from a previous installation would keep the old binary mapping.
if pgrep -u "$(id -u)" -x nayuta-daemon >/dev/null 2>&1; then
  log "restarting the running nayuta-daemon"
  pkill -u "$(id -u)" -x nayuta-daemon 2>/dev/null || true
  for _ in $(seq 1 50); do
    pgrep -u "$(id -u)" -x nayuta-daemon >/dev/null 2>&1 || break
    sleep 0.1
  done
fi

# `fcitx5-remote -r` only reloads config and leaves the previous `nayuta.so` mapped in RAM.
# When upgrading an installation whose addon path is currently loaded by the user's fcitx5,
# replace the running fcitx5 daemon so it loads the new addon immediately.
if [ "$WITH_FCITX5" -eq 1 ] && [ "$(id -u)" -ne 0 ] &&
  command -v pgrep >/dev/null 2>&1 && command -v fcitx5 >/dev/null 2>&1; then
  fcitx5_needs_restart=0
  for pid in $(pgrep -u "$(id -u)" -x fcitx5 2>/dev/null || true); do
    if [ -r "/proc/$pid/maps" ] && grep -qF "$ADDON_DIR/nayuta.so" "/proc/$pid/maps"; then
      fcitx5_needs_restart=1
      break
    fi
  done
  if [ "$fcitx5_needs_restart" -eq 1 ]; then
    log "restarting fcitx5 to load the updated nayuta addon"
    fcitx5 -dr </dev/null >/dev/null 2>&1 || true
  fi
fi

# Report legacy files that would shadow this installation (they win or lose depending on order).
for legacy in /usr/lib/fcitx5/nayuta.so /usr/lib/x86_64-linux-gnu/fcitx5/nayuta.so \
  /usr/share/fcitx5/addon/nayuta.conf; do
  if [ -e "$legacy" ]; then
    warn "found an older system-wide file: $legacy (remove it if Nayuta behaves oddly)"
  fi
done

if ! printf '%s' ":$PATH:" | grep -q ":$BIN_DIR:"; then
  warn "$BIN_DIR is not in PATH; add it so fcitx5/IBus can auto-start nayuta-daemon"
fi

# fcitx5 and IBus find the addon/engine definitions through the XDG data dirs.
data_home="${XDG_DATA_HOME:-$HOME/.local/share}"
data_dirs="${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
if [ "$PREFIX/share" != "$data_home" ] &&
  ! printf '%s:' "$data_dirs" | grep -q "$PREFIX/share:"; then
  warn "$PREFIX/share is not in XDG_DATA_DIRS, so fcitx5/IBus will not see the addon definition."
  warn "Add this to your shell profile and log in again:"
  warn "  export XDG_DATA_DIRS=\"$PREFIX/share:\${XDG_DATA_DIRS:-/usr/local/share:/usr/share}\""
fi

cat <<EOF

Nayuta is installed into $PREFIX.

Next steps:
  1. fcitx5: restart it, then add "Nayuta" in the input method list
       fcitx5 -dr                  (or log out and back in)
       fcitx5-configtool           -> Add input method -> Nayuta
  2. IBus:   ibus-daemon -drx && ibus-setup   -> Add input method -> Japanese -> Nayuta
  3. Settings app: nayuta-settings
  4. Uninstall: $DATA_DIR/uninstall.sh

The daemon starts automatically on first use; its user data lives in ~/.local/share/nayuta.
EOF
