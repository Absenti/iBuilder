#!/usr/bin/env bash
# scripts/build-spvc.sh [ios] [sim] -- SPIRV-Cross as static libraries for the app: the in-process replacement of the engine's spirv-cross binary
# (app/c/spvc_cli.c drives its C API in these archives).
#
#   scripts/build-spvc.sh                -> $SPVC_OUT/libspvc-ios.a, libspvc-sim.a, include/
#   SPVC_OUT=<dir> scripts/build-spvc.sh ios
#
# Fetches the pinned KhronosGroup/SPIRV-Cross tarball (upstream main 2026-12-04, commit 41c2648c7d1d45b9c97922af2f6ad75e26802c29) into $SPVC_OUT/dl,
# checks its SHA-256 against SPVC_SHA256, and builds static libraries for iOS device (arm64, iphoneos) and simulator (arm64, iphonesimulator)
# with CMake (HLSL and CPP backends OFF; GLSL, MSL, JSON reflection, C API and util ON).
#
# Idempotent: an archive that is already present is kept (delete it to rebuild). Writes only $SPVC_OUT (default <repo>/target/spvc).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
COMMIT="${SPVC_COMMIT:-41c2648c7d1d45b9c97922af2f6ad75e26802c29}"
SHA256="${SPVC_SHA256:-4048936f59eb4992a2a6bfbbd421b4a8b7797bc443e74827beb140168c9f0173}"
URL="https://github.com/KhronosGroup/SPIRV-Cross/archive/$COMMIT.tar.gz"
OUT="${SPVC_OUT:-$ROOT/target/spvc}"
MIN="${SPVC_MIN_IOS:-18.0}"
KINDS=("$@"); [ ${#KINDS[@]} -gt 0 ] || KINDS=(ios sim)

say() { printf '[spvc] %s\n' "$*" >&2; }
die() { printf '[spvc] FAIL: %s\n' "$*" >&2; exit 1; }

command -v cmake >/dev/null || die "cmake is required (brew install cmake)"
command -v curl >/dev/null || die "curl is required"
mkdir -p "$OUT/dl" "$OUT/include"

SRC="${SPVC_SRC:-$OUT/src/SPIRV-Cross-$COMMIT}"
if [ ! -f "$SRC/spirv_cross_c.cpp" ]; then
  TGZ="$OUT/dl/SPIRV-Cross-$COMMIT.tar.gz"
  if [ ! -f "$TGZ" ]; then
    say "fetching $URL"
    curl -fsSL -o "$TGZ.part" "$URL" && mv "$TGZ.part" "$TGZ" || die "cannot fetch $URL"
  fi
  got="$(shasum -a 256 "$TGZ" | cut -d' ' -f1)"
  [ "$got" = "$SHA256" ] || die "$TGZ has sha256 $got, expected $SHA256 (delete it to fetch again)"
  rm -rf "$OUT/src.tmp"; mkdir -p "$OUT/src.tmp"
  tar -xzf "$TGZ" -C "$OUT/src.tmp" || die "cannot unpack $TGZ"
  [ -f "$OUT/src.tmp/SPIRV-Cross-$COMMIT/spirv_cross_c.cpp" ] || die "$TGZ does not hold SPIRV-Cross-$COMMIT/"
  mkdir -p "$OUT/src"; rm -rf "$SRC"; mv "$OUT/src.tmp/SPIRV-Cross-$COMMIT" "$SRC"; rm -rf "$OUT/src.tmp"
fi
say "source $SRC (commit ${COMMIT:0:7}, sha256 $SHA256)"

for h in spirv_cross_c.h spirv.h; do
  cmp -s "$SRC/$h" "$OUT/include/$h" 2>/dev/null || cp "$SRC/$h" "$OUT/include/$h"
done

export SOURCE_DATE_EPOCH=0 TZ=UTC ZERO_AR_DATE=1
build_one() {
  local kind="$1" sysroot archive b
  case "$kind" in
    ios) sysroot=iphoneos;        archive="$OUT/libspvc-ios.a" ;;
    sim) sysroot=iphonesimulator; archive="$OUT/libspvc-sim.a" ;;
    *) die "unknown kind '$kind' (use ios or sim)" ;;
  esac
  if [ -f "$archive" ]; then say "$archive present, kept"; return; fi
  b="$OUT/build-$kind"
  rm -rf "$b"
  cmake -S "$SRC" -B "$b" \
    -DCMAKE_SYSTEM_NAME=iOS -DCMAKE_OSX_SYSROOT="$sysroot" -DCMAKE_OSX_ARCHITECTURES=arm64 \
    -DCMAKE_OSX_DEPLOYMENT_TARGET="$MIN" -DCMAKE_BUILD_TYPE=Release \
    -DSPIRV_CROSS_CLI=OFF -DSPIRV_CROSS_ENABLE_TESTS=OFF -DSPIRV_CROSS_SKIP_INSTALL=ON \
    -DSPIRV_CROSS_ENABLE_HLSL=OFF -DSPIRV_CROSS_ENABLE_CPP=OFF \
    -DSPIRV_CROSS_ENABLE_GLSL=ON -DSPIRV_CROSS_ENABLE_MSL=ON -DSPIRV_CROSS_ENABLE_REFLECT=ON \
    -DSPIRV_CROSS_ENABLE_C_API=ON -DSPIRV_CROSS_ENABLE_UTIL=ON \
    > "$OUT/cfg-$kind.log" 2>&1 || { tail -20 "$OUT/cfg-$kind.log" >&2; die "cmake configure ($kind) failed"; }
  cmake --build "$b" -j "$(sysctl -n hw.ncpu)" \
    > "$OUT/bld-$kind.log" 2>&1 || { tail -30 "$OUT/bld-$kind.log" >&2; die "cmake build ($kind) failed"; }
  libtool -static -o "$archive.tmp" "$b"/libspirv-cross-{c,core,glsl,msl,reflect,util}.a 2>/dev/null \
    || die "libtool refused $archive"
  mv "$archive.tmp" "$archive"
  say "$archive: $(stat -f %z "$archive") bytes, $(lipo -archs "$archive")"
}

for k in "${KINDS[@]}"; do build_one "$k"; done
