#!/usr/bin/env bash
# Headless end-to-end test for the Nayuta fcitx5 addon.
#
# Starts a real `nayuta-daemon` on a temporary socket with the repository `assets/`, then runs the
# in-process fcitx5 harness (tests/harness.cpp), which loads the freshly built addon into a real
# `fcitx::Instance`, sends `k y o u Space Return` and friends, and asserts on the resulting
# preedit / candidate window / committed text. Everything is isolated: the addon directory, the
# XDG config/data/cache/runtime directories and the daemon socket live under target/e2e-fcitx5,
# and bwrap is used to make the built module visible as $FCITX5_ADDON_DIR without touching the
# user's installation.
#
# Usage:
#   scripts/test_e2e.sh              # build if needed, then run
#   scripts/test_e2e.sh --build      # force a rebuild
#   scripts/test_e2e.sh --no-build   # reuse the existing build
#   scripts/test_e2e.sh --keep       # keep the isolated test tree
#
# Exit codes: 0 = PASS, 1 = FAIL, 77 = SKIP (missing prerequisites).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
FRONTEND_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
ROOT="$(cd "$FRONTEND_DIR/../.." && pwd)"

BUILD_DIR="${NAYUTA_E2E_BUILD_DIR:-$FRONTEND_DIR/build}"
WORK_ROOT="$ROOT/target/e2e-fcitx5"
WORK="$WORK_ROOT/tree"
LOGS="$WORK_ROOT/logs"
HARNESS_SRC="$FRONTEND_DIR/tests/harness.cpp"
HARNESS_BIN="$WORK_ROOT/harness"
CONF="$FRONTEND_DIR/data/nayuta.conf"
IM_CONF="$FRONTEND_DIR/data/inputmethod/nayuta.conf"
TESTFRONTEND_CONF="$FRONTEND_DIR/tests/testfrontend.conf"
PROFILE="$FRONTEND_DIR/tests/fcitx5-profile"

ENGINE_WAIT_MS="${NAYUTA_E2E_ENGINE_WAIT_MS:-2000}"
ENGINE_TIMEOUT_MS="${NAYUTA_E2E_ENGINE_TIMEOUT_MS:-30000}"
LIVE_MS="${NAYUTA_E2E_LIVE_MS:-500}"
TIMEOUT_SEC="${NAYUTA_E2E_TIMEOUT:-180}"
BUILD_MODE=auto # auto | force | never
KEEP=0

CHECKS=0
FAILS=0
DAEMON_PID=""

ok() {
  CHECKS=$((CHECKS + 1))
  printf '[ok]   %s\n' "$*"
}

ng() {
  CHECKS=$((CHECKS + 1))
  FAILS=$((FAILS + 1))
  printf '[NG]   %s\n' "$*"
}

section() {
  printf '\n== %s ==\n' "$*"
}

die() {
  printf 'FAIL: %s\n' "$*" >&2
  exit 1
}

cleanup() {
  if [ -n "$DAEMON_PID" ] && kill -0 "$DAEMON_PID" 2>/dev/null; then
    kill "$DAEMON_PID" 2>/dev/null || true
    for _ in $(seq 1 50); do
      kill -0 "$DAEMON_PID" 2>/dev/null || break
      sleep 0.1
    done
    if kill -0 "$DAEMON_PID" 2>/dev/null; then
      kill -9 "$DAEMON_PID" 2>/dev/null || true
    fi
    wait "$DAEMON_PID" 2>/dev/null || true
  fi
  if [ "$KEEP" -eq 0 ]; then
    rm -rf "$WORK/lib" "$WORK/bin"
  fi
}
trap cleanup EXIT

usage() {
  sed -n '2,/^$/p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
}

while [ $# -gt 0 ]; do
  case "$1" in
  --build) BUILD_MODE=force ;;
  --no-build) BUILD_MODE=never ;;
  --keep) KEEP=1 ;;
  -h | --help)
    usage
    exit 0
    ;;
  *)
    die "unknown argument: $1 (see --help)"
    ;;
  esac
  shift
done

# ---------------------------------------------------------------------------
# Prerequisites
# ---------------------------------------------------------------------------
section "prerequisites"
# fcitx5's addon module directory is <libdir>/fcitx5: /usr/lib/fcitx5 on Arch and Fedora,
# /usr/lib/x86_64-linux-gnu/fcitx5 on Debian and Ubuntu.
FCITX5_ADDON_DIR="$(pkg-config --variable=libdir Fcitx5Core 2>/dev/null || echo /usr/lib)/fcitx5"

missing=()
for tool in bwrap g++ pkg-config cmake timeout nm nproc; do
  command -v "$tool" >/dev/null 2>&1 || missing+=("$tool")
done
for pc in Fcitx5Core Fcitx5Utils Fcitx5Module; do
  pkg-config --exists "$pc" 2>/dev/null || missing+=("$pc.pc")
done
[ -f "$FCITX5_ADDON_DIR/libtestfrontend.so" ] ||
  missing+=("$FCITX5_ADDON_DIR/libtestfrontend.so (fcitx5-modules / fcitx5 package)")
[ -d "$ROOT/assets/dict" ] || missing+=("assets (scripts/setup_assets.sh)")
[ -f "$ROOT/target/debug/nayuta-daemon" ] || missing+=("target/debug/nayuta-daemon (cargo build)")

if [ ${#missing[@]} -ne 0 ]; then
  printf 'SKIP: prerequisites missing: %s\n' "${missing[*]}"
  exit 77
fi
printf 'fcitx5=%s / daemon=%s / assets=%s\n' \
  "$(pkg-config --modversion Fcitx5Core)" \
  "$ROOT/target/debug/nayuta-daemon" \
  "$ROOT/assets"

# ---------------------------------------------------------------------------
# Build the addon
# ---------------------------------------------------------------------------
section "build addon"
ADDON_SO="$BUILD_DIR/nayuta.so"
needs_build=0
if [ ! -f "$ADDON_SO" ]; then
  needs_build=1
elif [ -n "$(find "$FRONTEND_DIR/src" "$FRONTEND_DIR/data" "$FRONTEND_DIR/CMakeLists.txt" \
  -newer "$ADDON_SO" -print -quit 2>/dev/null)" ]; then
  needs_build=1
fi
[ "$BUILD_MODE" = force ] && needs_build=1

if [ "$needs_build" = 1 ] && [ "$BUILD_MODE" != never ]; then
  echo "cmake -S ${FRONTEND_DIR#$ROOT/} -B ${BUILD_DIR#$ROOT/}"
  cmake -S "$FRONTEND_DIR" -B "$BUILD_DIR" -DCMAKE_BUILD_TYPE=RelWithDebInfo >/dev/null
  cmake --build "$BUILD_DIR" -j"$(nproc)" >/dev/null
fi
if [ ! -f "$ADDON_SO" ]; then
  die "addon module not found: $ADDON_SO (build it or drop --no-build)"
fi
ok "module: ${ADDON_SO#$ROOT/}"

if ! nm -D --defined-only "$ADDON_SO" 2>/dev/null |
  grep -qE "fcitx_addon_factory_instance(_nayuta)?$"; then
  die "$ADDON_SO exports no fcitx_addon_factory_instance entry point"
fi
ok "symbol: fcitx_addon_factory_instance factory entry point"

if nm -D -u "$ADDON_SO" 2>/dev/null | grep -q "nayuta_client_new"; then
  die "the FFI library is not linked statically into $ADDON_SO"
fi
ok "links libnayuta_client_ffi.a statically"

# ---------------------------------------------------------------------------
# Build the harness
# ---------------------------------------------------------------------------
section "build harness"
mkdir -p "$WORK_ROOT"
if [ ! -x "$HARNESS_BIN" ] || [ "$HARNESS_SRC" -nt "$HARNESS_BIN" ]; then
  # shellcheck disable=SC2046
  g++ -std=c++20 -O2 -g \
    $(pkg-config --cflags Fcitx5Core Fcitx5Utils Fcitx5Module) \
    "$HARNESS_SRC" -o "$HARNESS_BIN" \
    $(pkg-config --libs Fcitx5Core Fcitx5Utils Fcitx5Module)
fi
ok "harness: ${HARNESS_BIN#$ROOT/}"

# ---------------------------------------------------------------------------
# Isolated test tree
# ---------------------------------------------------------------------------
section "test tree"
rm -rf "$WORK" "$LOGS"
mkdir -p "$WORK/lib" "$WORK/bin" "$WORK/cfg/fcitx5" \
  "$WORK/data/fcitx5/addon" "$WORK/data/fcitx5/inputmethod" \
  "$WORK/home" "$WORK/run" "$WORK/cache" "$WORK/daemon-data" \
  "$WORK/share-addon" "$WORK/share-inputmethod" "$LOGS"
chmod 700 "$WORK/run"

# $FCITX5_ADDON_DIR is copied (hardlinks when possible) and only the addon module is replaced, so
# the user's installation is never modified.
cp -al "$FCITX5_ADDON_DIR/." "$WORK/lib/" 2>/dev/null ||
  cp -a "$FCITX5_ADDON_DIR/." "$WORK/lib/"
cp "$ADDON_SO" "$WORK/lib/nayuta.so"
cp "$CONF" "$WORK/data/fcitx5/addon/nayuta.conf"
cp "$TESTFRONTEND_CONF" "$WORK/data/fcitx5/addon/testfrontend.conf"
cp "$IM_CONF" "$WORK/data/fcitx5/inputmethod/nayuta.conf"
cp "$PROFILE" "$WORK/cfg/fcitx5/profile"
# Hide the system-wide Nayuta definitions (another build of this IME is installed on this host)
# while keeping every other addon / input method definition available.
cp -a /usr/share/fcitx5/addon/. "$WORK/share-addon/" 2>/dev/null || true
cp -a /usr/share/fcitx5/inputmethod/. "$WORK/share-inputmethod/" 2>/dev/null || true
rm -f "$WORK/share-addon/nayuta.conf" "$WORK/share-inputmethod/nayuta.conf"
ok "isolated addon / config / data / runtime directories"

# ---------------------------------------------------------------------------
# Start nayuta-daemon
# ---------------------------------------------------------------------------
section "nayuta-daemon"
SOCKET="$WORK/run/nayuta.sock"
NAYUTA_SOCKET_PATH="$SOCKET" \
  NAYUTA_ASSETS_DIR="$ROOT/assets" \
  "$ROOT/target/debug/nayuta-daemon" \
  --socket "$SOCKET" \
  --assets "$ROOT/assets" \
  --data "$WORK/daemon-data" \
  --live-ms "$LIVE_MS" \
  >"$LOGS/daemon.log" 2>&1 &
DAEMON_PID=$!

for _ in $(seq 1 100); do
  [ -S "$SOCKET" ] && break
  if ! kill -0 "$DAEMON_PID" 2>/dev/null; then
    cat "$LOGS/daemon.log" >&2
    die "nayuta-daemon exited before binding $SOCKET"
  fi
  sleep 0.05
done
if [ ! -S "$SOCKET" ]; then
  cat "$LOGS/daemon.log" >&2
  die "nayuta-daemon did not bind $SOCKET"
fi
ok "nayuta-daemon listening on ${SOCKET#$ROOT/} (pid $DAEMON_PID)"

# ---------------------------------------------------------------------------
# Run the fcitx5 harness
# ---------------------------------------------------------------------------
section "headless fcitx5 + addon"
HARNESS_ARGS=(
  bwrap --dev-bind / /
  --bind "$WORK/lib" "$FCITX5_ADDON_DIR"
  --bind "$WORK/share-addon" /usr/share/fcitx5/addon
  --bind "$WORK/share-inputmethod" /usr/share/fcitx5/inputmethod
  --setenv XDG_CONFIG_HOME "$WORK/cfg"
  --setenv XDG_DATA_HOME "$WORK/data"
  --setenv XDG_CACHE_HOME "$WORK/cache"
  --setenv XDG_RUNTIME_DIR "$WORK/run"
  --setenv HOME "$WORK/home"
  --setenv LANG C.UTF-8
  --setenv NAYUTA_SOCKET_PATH "$SOCKET"
  --setenv NAYUTA_ASSETS_DIR "$ROOT/assets"
  --setenv NAYUTA_LIVE_CONVERSION_MS "$LIVE_MS"
  --unsetenv DBUS_SESSION_BUS_ADDRESS
  --chdir "$ROOT"
)

status=0
timeout "$TIMEOUT_SEC" "${HARNESS_ARGS[@]}" "$HARNESS_BIN" \
  --wait-engine-ms "$ENGINE_WAIT_MS" \
  --engine-timeout-ms "$ENGINE_TIMEOUT_MS" \
  --live-ms "$LIVE_MS" \
  >"$LOGS/harness.out" 2>"$LOGS/harness.err" || status=$?
cat "$LOGS/harness.out"
if [ "$status" -eq 124 ]; then
  echo "  (timeout: ${TIMEOUT_SEC}s)" >&2
fi

check_present() {
  local desc="$1" pattern="$2" file="$3"
  if grep -q -- "$pattern" "$file"; then
    ok "$desc"
  else
    ng "$desc"
    echo "  expected pattern: $pattern" >&2
    echo "  file: ${file#$ROOT/}" >&2
  fi
}

if [ "$status" -eq 0 ]; then
  ok "harness exited with 0"
else
  ng "harness exited with $status"
fi
check_present "harness assertions all passed" "E2E RESULT: PASS" "$LOGS/harness.out"
check_present "fcitx5 loaded the addon" "addon_nayuta_loaded" "$LOGS/harness.out"
check_present "kyou converts to 今日" "Commit: 今日" "$LOGS/harness.out"
check_present "live conversion fired through EventSourceTime" "live_converted" "$LOGS/harness.out"
if grep -qE '^[EW][0-9]{4}-' "$LOGS/harness.err" | grep -qi 'nayuta'; then
  ng "no addon errors in the fcitx5 log"
  grep -i 'nayuta' "$LOGS/harness.err" >&2 || true
else
  ok "no addon errors in the fcitx5 log"
fi

# No fcitx5 process survives the harness.
if pgrep -f "nayuta-fcitx5-e2e" >/dev/null 2>&1; then
  ng "fcitx5 instance exited"
else
  ok "fcitx5 instance exited"
fi

# ---------------------------------------------------------------------------
# Teardown
# ---------------------------------------------------------------------------
section "teardown"
kill "$DAEMON_PID" 2>/dev/null || true
daemon_stopped=0
for _ in $(seq 1 100); do
  if ! kill -0 "$DAEMON_PID" 2>/dev/null; then
    daemon_stopped=1
    break
  fi
  sleep 0.05
done
if [ "$daemon_stopped" -eq 1 ]; then
  ok "nayuta-daemon exited on SIGTERM"
else
  ng "nayuta-daemon did not exit on SIGTERM"
  kill -9 "$DAEMON_PID" 2>/dev/null || true
fi
wait "$DAEMON_PID" 2>/dev/null || true
DAEMON_PID=""
if [ -e "$SOCKET" ]; then
  ng "nayuta-daemon removed its socket"
else
  ok "nayuta-daemon removed its socket"
fi

section "result"
printf 'checks=%d failures=%d\n' "$CHECKS" "$FAILS"
printf 'logs: %s\n' "${LOGS#$ROOT/}"
if [ "$FAILS" -ne 0 ]; then
  printf '\nE2E: FAIL\n'
  exit 1
fi
printf '\nE2E: PASS\n'
