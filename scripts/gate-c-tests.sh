#!/usr/bin/env bash
# gate-c-tests.sh -- verify the C/C++ shim syntax and run app/c/test/run.sh when its C source inputs exist.
#
#   scripts/gate-c-tests.sh
#   ZSTD_SRC=<zstd/lib> SPVC_INC=<spirv-cross-dir> scripts/gate-c-tests.sh
#
# Always checks:
#   - `clang++ -std=c++17 -Wall -Wextra -fsyntax-only` on `app/c/inapp_shim.cpp` (the non-zsign build path;
#     needs clang++, says SKIP if clang++ is not installed).
# Runs `app/c/test/run.sh` (nsz_decompress + spvc_cli host tests) when both `ZSTD_SRC` (zstd `lib/` sources)
# and `SPVC_INC` (folder containing `spirv_cross_c.h`) are available via env or standard local/CI locations;
# prints a clear SKIP line for `run.sh` when those external C source trees are absent.
#
# Exit status: 0 checks passed (or skipped when tools/inputs are absent), 1 compile/test failure, 2 setup.
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

if ! command -v clang++ >/dev/null 2>&1; then
  echo "SKIP c-tests: clang++ is not installed; not checked"
  exit 0
fi

WORK="$(mktemp -d "${TMPDIR:-/tmp}/gate-c-tests.XXXXXX")" || exit 2
cleanup() { rm -rf "$WORK"; }
trap cleanup EXIT
trap 'exit 130' INT TERM

if ! clang++ -std=c++17 -Wall -Wextra -fsyntax-only -I"$ROOT/app/c" "$ROOT/app/c/inapp_shim.cpp" >"$WORK/shim.log" 2>&1; then
  echo "FAIL c-tests: app/c/inapp_shim.cpp syntax check failed"
  sed 's/^/  /' "$WORK/shim.log" | head -30
  exit 1
fi
echo "PASS c-tests: app/c/inapp_shim.cpp syntax check OK"

# Locate zstd sources (lib/) and SPIRV-Cross header (spirv_cross_c.h) if not passed via env.
ZSTD_DIR="${ZSTD_SRC:-}"
if [ -z "$ZSTD_DIR" ]; then
  for cand in \
    "$ROOT/ext/zstd/lib" \
    "${IOSBUILDER:-}/out/src/zstd/lib" \
    "${IOSBUILDER_MAIN:-}/out/src/zstd/lib"; do
    if [ -n "$cand" ] && [ -f "$cand/zstd.h" ] && [ -d "$cand/decompress" ]; then
      ZSTD_DIR="$cand"
      break
    fi
  done
fi

SPVC_DIR="${SPVC_INC:-}"
if [ -z "$SPVC_DIR" ]; then
  for cand in \
    "$ROOT/ext/spirv-cross" \
    "/opt/homebrew/include/spirv_cross" \
    "/usr/local/include/spirv_cross"; do
    if [ -n "$cand" ] && [ -f "$cand/spirv_cross_c.h" ]; then
      SPVC_DIR="$cand"
      break
    fi
  done
fi

if [ -z "$ZSTD_DIR" ] || [ -z "$SPVC_DIR" ]; then
  missing=""
  [ -z "$ZSTD_DIR" ] && missing="ZSTD_SRC"
  [ -z "$SPVC_DIR" ] && missing="${missing:+$missing and }SPVC_INC"
  echo "SKIP c-tests (app/c/test/run.sh): $missing not found (set ZSTD_SRC=<zstd/lib> SPVC_INC=<dir with spirv_cross_c.h>)"
  exit 0
fi

if ! ZSTD_SRC="$ZSTD_DIR" SPVC_INC="$SPVC_DIR" OUT="$WORK/ctest" sh "$ROOT/app/c/test/run.sh" >"$WORK/run.log" 2>&1; then
  echo "FAIL c-tests: app/c/test/run.sh failed"
  sed 's/^/  /' "$WORK/run.log" | head -30
  exit 1
fi
if ! grep -q 'ALL OK (0 failures)' "$WORK/run.log"; then
  echo "FAIL c-tests: app/c/test/run.sh did not report ALL OK (0 failures)"
  sed 's/^/  /' "$WORK/run.log" | tail -20
  exit 1
fi
echo "PASS c-tests: app/c/test/run.sh (ALL OK)"
exit 0
