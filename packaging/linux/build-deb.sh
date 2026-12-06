#!/usr/bin/env bash
# Builds the Nayuta .deb (amd64) from the bundle produced by build-bundle.sh.
#
#   packaging/linux/build-deb.sh [--bundle DIR] [--version VER] [--out DIR]
#
# Target distributions: Ubuntu 24.04+ and Debian 13+ (fcitx5 5.1, glibc 2.39). Building on an older
# distribution would produce a package that installs but cannot load the fcitx5 addon, because the
# addon links libFcitx5Core.so.7.
#
# Uses dpkg-deb when available and otherwise assembles the archive directly with ar + tar, so the
# package can be built and inspected on a non-Debian host (e.g. Arch) too.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$REPO_ROOT"

BUNDLE="$REPO_ROOT/dist/nayuta-linux-x64"
OUT_DIR="$REPO_ROOT/dist"
VERSION="${NAYUTA_VERSION:-}"
MAINTAINER="${NAYUTA_MAINTAINER:-Nayuta project <nayuta@example.invalid>}"
HOMEPAGE="${NAYUTA_HOMEPAGE:-https://github.com/mineral232323/nayuta-desktop}"

while [ $# -gt 0 ]; do
  case "$1" in
  --bundle)
    shift
    BUNDLE="${1:?--bundle needs a directory}"
    ;;
  --bundle=*) BUNDLE="${1#--bundle=}" ;;
  --version)
    shift
    VERSION="${1:?--version needs a value}"
    ;;
  --version=*) VERSION="${1#--version=}" ;;
  --out)
    shift
    OUT_DIR="${1:?--out needs a directory}"
    ;;
  --out=*) OUT_DIR="${1#--out=}" ;;
  -h | --help)
    sed -n '2,13p' "$0" | sed 's/^# \{0,1\}//'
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

[ -f "$BUNDLE/bin/nayuta-daemon" ] || die "no bundle at $BUNDLE (run build-bundle.sh first)"
[ -f "$BUNDLE/lib/nayuta/libonnxruntime.so" ] || die "the bundle has no libonnxruntime.so"

if [ -z "$VERSION" ]; then
  VERSION="$(git -C "$REPO_ROOT" describe --tags --abbrev=0 2>/dev/null || echo "0.1.0")"
fi
VERSION="${VERSION#v}"

# The fcitx5 addon directory is multiarch on Debian/Ubuntu and plain `lib` elsewhere.
ARCH="${NAYUTA_DEB_ARCH:-amd64}"
case "$ARCH" in
amd64) MULTIARCH="x86_64-linux-gnu" ;;
arm64) MULTIARCH="aarch64-linux-gnu" ;;
*) die "unsupported architecture: $ARCH" ;;
esac

STAGE="$REPO_ROOT/dist/deb-staging"
log "staging into ${STAGE#$REPO_ROOT/} (version $VERSION, $ARCH)"
rm -rf "$STAGE"
mkdir -p "$STAGE"/DEBIAN \
  "$STAGE/usr/bin" \
  "$STAGE/usr/lib/nayuta" \
  "$STAGE/usr/lib/$MULTIARCH/fcitx5" \
  "$STAGE/usr/share/nayuta" \
  "$STAGE/usr/share/fcitx5/addon" \
  "$STAGE/usr/share/fcitx5/inputmethod" \
  "$STAGE/usr/share/ibus/component" \
  "$STAGE/usr/share/applications" \
  "$STAGE/usr/share/icons/hicolor/128x128/apps" \
  "$STAGE/usr/share/doc/nayuta"

# ---------------------------------------------------------------------------
# Files
# ---------------------------------------------------------------------------
log "installing files"
install -m 0755 "$BUNDLE/bin/nayuta-daemon" "$BUNDLE/bin/nayuta-cli" "$STAGE/usr/bin/"
install -m 0755 "$BUNDLE/bin/ibus-engine-nayuta" "$STAGE/usr/bin/"
[ -f "$BUNDLE/bin/nayuta-settings" ] && install -m 0755 "$BUNDLE/bin/nayuta-settings" "$STAGE/usr/bin/"

install -m 0755 "$BUNDLE/lib/nayuta/libonnxruntime.so" "$STAGE/usr/lib/nayuta/"
install -m 0755 "$BUNDLE/lib/fcitx5/nayuta.so" "$STAGE/usr/lib/$MULTIARCH/fcitx5/"

cp -R "$BUNDLE/share/nayuta/assets" "$STAGE/usr/share/nayuta/"
chmod -R u+rwX,go+rX,go-w "$STAGE/usr/share/nayuta/assets"

# Installed into the compile-time addon directory, so the bare library name resolves.
install -m 0644 "$BUNDLE/share/fcitx5/addon/nayuta.conf" "$STAGE/usr/share/fcitx5/addon/"
sed -i -e 's|^Library=.*|Library=nayuta|' "$STAGE/usr/share/fcitx5/addon/nayuta.conf"
sed -i -e "s|^Version=.*|Version=$VERSION|" "$STAGE/usr/share/fcitx5/addon/nayuta.conf"
install -m 0644 "$BUNDLE/share/fcitx5/inputmethod/nayuta.conf" "$STAGE/usr/share/fcitx5/inputmethod/"

install -m 0644 "$BUNDLE/share/ibus/component/nayuta.xml" "$STAGE/usr/share/ibus/component/"
# /usr/bin is on PATH, so the component keeps its plain `ibus-engine-nayuta --ibus` exec line.

install -m 0644 "$BUNDLE/share/applications/nayuta-settings.desktop" "$STAGE/usr/share/applications/"
# Same for the settings app: the plain Exec + an AppStream-less icon in the hicolor theme.
sed -i -e 's|^Exec=[^ ]*|Exec=nayuta-settings|' \
  "$STAGE/usr/share/applications/nayuta-settings.desktop"
install -m 0644 "$BUNDLE/share/icons/hicolor/128x128/apps/nayuta-settings.png" \
  "$STAGE/usr/share/icons/hicolor/128x128/apps/"

for doc in README.md INSTALL_LINUX.md LICENSE; do
  [ -f "$BUNDLE/share/doc/nayuta/$doc" ] &&
    install -m 0644 "$BUNDLE/share/doc/nayuta/$doc" "$STAGE/usr/share/doc/nayuta/"
done

# The tarball installer must not be mixed with a dpkg-managed tree.
install -m 0755 packaging/linux/install.sh "$STAGE/usr/share/doc/nayuta/install-tarball.sh"
install -m 0755 packaging/linux/uninstall.sh "$STAGE/usr/share/doc/nayuta/uninstall-tarball.sh"

# ---------------------------------------------------------------------------
# Control data
# ---------------------------------------------------------------------------
INSTALLED_SIZE="$(du -sk --exclude=DEBIAN "$STAGE" | cut -f1)"

# Runtime dependencies, kept in sync with ldd output of the shipped binaries and the fcitx5 ABI:
# libFcitx5Core.so.7 / libFcitx5Config.so.6 / libFcitx5Utils.so.2 are the SONAMEs shipped by the
# Debian/Ubuntu packages libfcitx5core7 / libfcitx5config6 / libfcitx5utils2 (fcitx5 5.1.x).
DEPENDS="libc6 (>= 2.39), libstdc++6 (>= 13), libgcc-s1, libfcitx5core7, libfcitx5config6, libfcitx5utils2"
if [ -f "$STAGE/usr/bin/nayuta-settings" ]; then
  DEPENDS="$DEPENDS, libgtk-3-0t64, libwebkit2gtk-4.1-0"
fi
# IBus and fcitx5 themselves are only needed by the frontend a user actually runs.
RECOMMENDS="fcitx5, ibus, fonts-noto-cjk"

cat >"$STAGE/DEBIAN/control" <<EOF
Package: nayuta
Version: $VERSION
Architecture: $ARCH
Maintainer: $MAINTAINER
Installed-Size: $INSTALLED_SIZE
Depends: $DEPENDS
Recommends: $RECOMMENDS
Section: utils
Priority: optional
Homepage: $HOMEPAGE
Description: Nayuta Japanese input method (fcitx5 and IBus)
 Nayuta is a neural Japanese input method ported from the Nayuta Android IME. It provides
 romaji-to-kana input with neural segment conversion and live conversion.
 .
 This package installs the conversion engine (nayuta-daemon), the fcitx5 addon, the IBus
 engine, the dictionary and neural model, and the Nayuta Settings app, so it works offline.
EOF

cat >"$STAGE/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e

if [ "$1" = "configure" ]; then
  if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database -q /usr/share/applications || true
  fi
  if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -qtf /usr/share/icons/hicolor >/dev/null 2>&1 || true
  fi
  # IBus caches the component registry; without this the engine is not listed until a restart.
  if [ -x /usr/bin/ibus ] && [ -d /usr/share/ibus/component ]; then
    ibus write-cache --system >/dev/null 2>&1 || true
  fi

  cat <<'MSG'

Nayuta has been installed.

  fcitx5: restart it (fcitx5-remote -r) and add "Nayuta" in fcitx5-configtool.
  IBus:   run `ibus-daemon -drx`, then add Japanese -> Nayuta in ibus-setup.
  Settings: nayuta-settings
  Uninstall: apt remove nayuta   (add --purge to also delete user data)

MSG
fi

exit 0
EOF

cat >"$STAGE/DEBIAN/prerm" <<'EOF'
#!/bin/sh
set -e

if [ "$1" = "remove" ] || [ "$1" = "purge" ]; then
  if [ -x /usr/bin/ibus ] && [ -d /usr/share/ibus/component ]; then
    ibus write-cache --system >/dev/null 2>&1 || true
  fi
fi

exit 0
EOF

cat >"$STAGE/DEBIAN/postrm" <<'EOF'
#!/bin/sh
set -e

if [ "$1" = "purge" ]; then
  rm -rf /var/lib/ibus/.cache 2>/dev/null || true
fi

exit 0
EOF

chmod 0755 "$STAGE/DEBIAN/postinst" "$STAGE/DEBIAN/prerm" "$STAGE/DEBIAN/postrm"

# md5sums let `dpkg --verify` and `debsums` detect local modification.
(
  cd "$STAGE"
  find usr -type f ! -path 'usr/share/doc/nayuta/*' -print0 | sort -z |
    xargs -0 md5sum >DEBIAN/md5sums
)

# ---------------------------------------------------------------------------
# Package
# ---------------------------------------------------------------------------
mkdir -p "$OUT_DIR"
DEB="$OUT_DIR/nayuta_${VERSION}_${ARCH}.deb"
rm -f "$DEB"

if command -v dpkg-deb >/dev/null 2>&1; then
  log "dpkg-deb --build"
  dpkg-deb --root-owner-group -Zxz --build "$STAGE" "$DEB" >/dev/null
else
  # No dpkg on this host: assemble the ar archive by hand. Debian permits gzip for the members.
  log "no dpkg-deb; assembling the archive with ar + tar"
  WORK="$REPO_ROOT/dist/deb-archive"
  rm -rf "$WORK"
  mkdir -p "$WORK"
  printf '2.0\n' >"$WORK/debian-binary"
  tar -C "$STAGE/DEBIAN" --owner=0 --group=0 --numeric-owner -czf "$WORK/control.tar.gz" .
  tar -C "$STAGE" --exclude=./DEBIAN --owner=0 --group=0 --numeric-owner -czf "$WORK/data.tar.gz" .
  (
    cd "$WORK"
    ar rc "$DEB" debian-binary control.tar.gz data.tar.gz
  )
  rm -rf "$WORK"
fi

log "built ${DEB#$REPO_ROOT/} ($(du -h "$DEB" | cut -f1))"
if command -v dpkg-deb >/dev/null 2>&1; then
  dpkg-deb --info "$DEB" | sed 's/^/    /'
else
  ar t "$DEB" | sed 's/^/    /'
fi
