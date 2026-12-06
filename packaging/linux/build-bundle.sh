#!/usr/bin/env bash
# Assembles the self-contained Linux bundle used by both the tarball and the .deb.
#
#   packaging/linux/build-bundle.sh [--skip-build] [--no-settings]
#
# The bundle is written to $OUT_DIR (default: dist/nayuta-linux-x64) with this layout:
#
#   bin/nayuta-daemon, bin/nayuta-cli, bin/ibus-engine-nayuta, bin/nayuta-settings
#   lib/nayuta/libonnxruntime.so
#   lib/fcitx5/nayuta.so
#   share/nayuta/assets/{dict,model}/...
#   share/fcitx5/addon/nayuta.conf, share/fcitx5/inputmethod/nayuta.conf
#   share/ibus/component/nayuta.xml
#   share/applications/nayuta-settings.desktop
#   share/icons/hicolor/128x128/apps/nayuta-settings.png
#   share/doc/nayuta/README.md
#   install.sh, uninstall.sh
#
# Both the tarball's install.sh and the .deb consume this tree, so the two installs cannot drift.
#
# Environment:
#   NAYUTA_ORT_LIB       path to libonnxruntime.so (required unless --skip-ort)
#   NAYUTA_ASSETS_DIR    assets directory (default: <repo>/assets; run scripts/setup_assets.sh)
#   NAYUTA_VERSION       version recorded in the addon/component metadata (default: git describe)
#   NAYUTA_SKIP_BUILD    any non-empty value = do not run cargo (same as --skip-build)
#   OUT_DIR              output directory (default: <repo>/dist/nayuta-linux-x64)

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$REPO_ROOT"

OUT_DIR="${OUT_DIR:-$REPO_ROOT/dist/nayuta-linux-x64}"
ASSETS_DIR="${NAYUTA_ASSETS_DIR:-$REPO_ROOT/assets}"
ORT_LIB="${NAYUTA_ORT_LIB:-}"
SKIP_BUILD="${NAYUTA_SKIP_BUILD:-0}"
WITH_SETTINGS=1
SKIP_ORT=0

while [ $# -gt 0 ]; do
  case "$1" in
  --skip-build) SKIP_BUILD=1 ;;
  --no-settings) WITH_SETTINGS=0 ;;
  --skip-ort) SKIP_ORT=1 ;;
  --out)
    shift
    OUT_DIR="${1:?--out needs a directory}"
    ;;
  --out=*) OUT_DIR="${1#--out=}" ;;
  -h | --help)
    sed -n '2,32p' "$0" | sed 's/^# \{0,1\}//'
    exit 0
    ;;
  *)
    echo "error: unknown option: $1" >&2
    exit 1
    ;;
  esac
  shift
done

log() { printf '\033[36m==>\033[0m %s\n' "$*"; }
die() {
  printf '\033[31merror:\033[0m %s\n' "$*" >&2
  exit 1
}

VERSION="${NAYUTA_VERSION:-}"
if [ -z "$VERSION" ]; then
  VERSION="$(git -C "$REPO_ROOT" describe --tags --abbrev=0 2>/dev/null || echo "0.1.0")"
fi
VERSION="${VERSION#v}"

# ---------------------------------------------------------------------------
# Build
# ---------------------------------------------------------------------------
if [ "$SKIP_BUILD" = 0 ]; then
  log "building release binaries"
  cargo build --release \
    -p nayuta-daemon -p nayuta-cli -p nayuta-ibus -p nayuta-client-ffi
  if [ "$WITH_SETTINGS" -eq 1 ]; then
    log "building nayuta-settings (tauri, outside the workspace)"
    # The app is excluded from the workspace, so it keeps its own target directory.
    cargo build --release --manifest-path apps/nayuta-settings/Cargo.toml
  fi
fi

RELEASE_DIR="${CARGO_TARGET_DIR:-$REPO_ROOT/target}/release"
[ -f "$RELEASE_DIR/nayuta-daemon" ] || die "missing $RELEASE_DIR/nayuta-daemon"
[ -f "$RELEASE_DIR/ibus-engine-nayuta" ] || die "missing $RELEASE_DIR/ibus-engine-nayuta"
[ -f "$RELEASE_DIR/libnayuta_client_ffi.a" ] || die "missing $RELEASE_DIR/libnayuta_client_ffi.a"

# ---------------------------------------------------------------------------
# Bundle skeleton
# ---------------------------------------------------------------------------
log "assembling $OUT_DIR"
rm -rf "$OUT_DIR"
mkdir -p "$OUT_DIR"/{bin,lib/nayuta,lib/fcitx5,share/nayuta,share/fcitx5/addon,share/fcitx5/inputmethod,share/ibus/component,share/applications,share/icons/hicolor/128x128/apps,share/doc/nayuta}

install -m 0755 "$RELEASE_DIR/nayuta-daemon" "$RELEASE_DIR/nayuta-cli" "$OUT_DIR/bin/"
install -m 0755 "$RELEASE_DIR/ibus-engine-nayuta" "$OUT_DIR/bin/"
SETTINGS_BIN=""
for candidate in \
  "$RELEASE_DIR/nayuta-settings" \
  "$REPO_ROOT/apps/nayuta-settings/target/release/nayuta-settings" \
  "$REPO_ROOT/apps/nayuta-settings/target/release/nayuta-settings.exe"; do
  if [ -f "$candidate" ]; then
    SETTINGS_BIN="$candidate"
    break
  fi
done
if [ "$WITH_SETTINGS" -eq 1 ]; then
  if [ -n "$SETTINGS_BIN" ]; then
    install -m 0755 "$SETTINGS_BIN" "$OUT_DIR/bin/nayuta-settings"
  else
    echo "warning: no nayuta-settings binary found; the bundle has no settings app" >&2
  fi
fi

# ---------------------------------------------------------------------------
# fcitx5 addon
# ---------------------------------------------------------------------------
log "building the fcitx5 addon"
FCITX5_BUILD_DIR="$REPO_ROOT/target/fcitx5-linux-bundle"
rm -rf "$FCITX5_BUILD_DIR"
cmake -S frontends/fcitx5 -B "$FCITX5_BUILD_DIR" \
  -DCMAKE_BUILD_TYPE=Release \
  -DNAYUTA_FFI_LIB="$RELEASE_DIR/libnayuta_client_ffi.a" \
  >/dev/null
cmake --build "$FCITX5_BUILD_DIR" -j"$(nproc)" >/dev/null

ADDON_SO="$(find "$FCITX5_BUILD_DIR" -name "nayuta.so" -type f | head -n1)"
[ -n "$ADDON_SO" ] || die "the fcitx5 build produced no nayuta.so"
install -m 0755 "$ADDON_SO" "$OUT_DIR/lib/fcitx5/nayuta.so"

# fcitx5 5.1.12+ also looks for fcitx_addon_factory_instance_<addon>; older 5.1.x only resolve the
# plain entry point, so either one is a valid factory export.
if nm -D --defined-only "$OUT_DIR/lib/fcitx5/nayuta.so" 2>/dev/null |
  grep -qE "fcitx_addon_factory_instance(_nayuta)?$"; then
  log "addon exports the fcitx5 addon factory"
else
  die "$ADDON_SO exports no fcitx_addon_factory_instance entry point"
fi
# A dangling nayuta_client_* symbol means the FFI static library was not linked in, which only
# fails at runtime when the addon is loaded.
if nm -D -u "$OUT_DIR/lib/fcitx5/nayuta.so" 2>/dev/null | grep -q "nayuta_client_"; then
  die "the FFI library is linked dynamically; expected libnayuta_client_ffi.a statically"
fi

install -m 0644 frontends/fcitx5/data/nayuta.conf "$OUT_DIR/share/fcitx5/addon/nayuta.conf"
install -m 0644 frontends/fcitx5/data/inputmethod/nayuta.conf \
  "$OUT_DIR/share/fcitx5/inputmethod/nayuta.conf"
# The version in the metadata is cosmetic but users report it, so keep it in sync with the tag.
sed -i -e "s|^Version=.*|Version=$VERSION|" "$OUT_DIR/share/fcitx5/addon/nayuta.conf"

# ---------------------------------------------------------------------------
# IBus component
# ---------------------------------------------------------------------------
log "copying the IBus component"
install -m 0644 frontends/ibus/data/nayuta.xml "$OUT_DIR/share/ibus/component/nayuta.xml"

# ---------------------------------------------------------------------------
# Settings app data
# ---------------------------------------------------------------------------
install -m 0644 apps/nayuta-settings/data/nayuta-settings.desktop "$OUT_DIR/share/applications/"
install -m 0644 apps/nayuta-settings/icons/icon.png \
  "$OUT_DIR/share/icons/hicolor/128x128/apps/nayuta-settings.png"

# ---------------------------------------------------------------------------
# Assets
# ---------------------------------------------------------------------------
[ -f "$ASSETS_DIR/dict/lexicon.ndict" ] ||
  die "no dictionary at $ASSETS_DIR/dict/lexicon.ndict; run scripts/setup_assets.sh first"
log "copying assets from $ASSETS_DIR"
mkdir -p "$OUT_DIR/share/nayuta/assets"
# Only what the engine loads: the rest of the Android asset tree is dead weight here.
cp -RL "$ASSETS_DIR/dict" "$OUT_DIR/share/nayuta/assets/"
cp -RL "$ASSETS_DIR/model" "$OUT_DIR/share/nayuta/assets/"
[ -f "$OUT_DIR/share/nayuta/assets/model/scorer.onnx" ] ||
  die "assets/model/scorer.onnx is missing; the engine cannot convert without it"
[ -f "$OUT_DIR/share/nayuta/assets/model/vocab.txt" ] ||
  die "assets/model/vocab.txt is missing"
chmod -R u+rwX,go+rX,go-w "$OUT_DIR/share/nayuta/assets"

# ---------------------------------------------------------------------------
# ONNX Runtime
# ---------------------------------------------------------------------------
if [ "$SKIP_ORT" -eq 0 ]; then
  if [ -z "$ORT_LIB" ]; then
    for candidate in /usr/lib/nayuta/libonnxruntime.so "$REPO_ROOT/target/onnxruntime/libonnxruntime.so"; do
      [ -f "$candidate" ] && ORT_LIB="$candidate" && break
    done
  fi
  [ -n "$ORT_LIB" ] && [ -f "$ORT_LIB" ] ||
    die "libonnxruntime.so not found; set NAYUTA_ORT_LIB=/path/to/libonnxruntime.so"
  log "bundling $ORT_LIB"
  install -m 0755 "$ORT_LIB" "$OUT_DIR/lib/nayuta/libonnxruntime.so"
fi

# ---------------------------------------------------------------------------
# Documentation and installer scripts
# ---------------------------------------------------------------------------
install -m 0644 README.md "$OUT_DIR/share/doc/nayuta/README.md"
if [ -f docs/INSTALL_LINUX.md ]; then
  install -m 0644 docs/INSTALL_LINUX.md "$OUT_DIR/share/doc/nayuta/INSTALL_LINUX.md"
fi
if [ -f LICENSE ]; then
  install -m 0644 LICENSE "$OUT_DIR/share/doc/nayuta/LICENSE"
fi
install -m 0755 packaging/linux/install.sh "$OUT_DIR/install.sh"
install -m 0755 packaging/linux/uninstall.sh "$OUT_DIR/uninstall.sh"

# ---------------------------------------------------------------------------
# Report
# ---------------------------------------------------------------------------
SIZE="$(du -sh "$OUT_DIR" | cut -f1)"
log "bundle ready: ${OUT_DIR#$REPO_ROOT/} ($SIZE, version $VERSION)"
find "$OUT_DIR" -maxdepth 2 -mindepth 1 | sed "s|$OUT_DIR|.|" | sort | sed 's/^/    /'

# The tarball is what the curl one-liner downloads. It used to be assembled only by CI, so a local
# run left no archive behind; ownership is normalised so unprivileged users never care who built it.
TARBALL="$(dirname "$OUT_DIR")/$(basename "$OUT_DIR").tar.gz"
log "packing ${TARBALL#$REPO_ROOT/}"
rm -f "$TARBALL"
tar -C "$(dirname "$OUT_DIR")" --owner=0 --group=0 --numeric-owner \
  -czf "$TARBALL" "$(basename "$OUT_DIR")"
log "tarball: ${TARBALL#$REPO_ROOT/} ($(du -h "$TARBALL" | cut -f1))"
