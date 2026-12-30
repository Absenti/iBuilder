#!/bin/bash
# scripts/build-app.sh [device|simulator] -- the C shim the SwiftUI app links:
# build/shim/<kind>/{libgameappshim_rust.a,libspvc.a,libglslang.a,OpenSSL.framework,manifest.txt}.
# scripts/package-ipa.sh runs it when they are missing (SHIM_ONLY is accepted and ignored).
#
# libgameappshim_rust.a: app/gameapp_shim_rust.c (the C functions ios-app/HyperCore/Support/gameapp_shim.h declares), zsign (+ OpenSSL, zlib, minizip) and its
# adapter app/c/inapp_shim.cpp, SPIRV-Cross's C wrapper app/c/spvc_cli.c and glslang's C++ wrapper app/c/glslang_cli.cpp.
#
# Prerequisites (a Mac): Xcode with the iOS SDK, and `scripts/fetch-deps.sh`. Optional overrides, from the environment or the gitignored scripts/local.env:
#   DEPS_DIR             root folder holding zsign/, OpenSSL.xcframework/ (default <repo>/target/deps)
#   ZSIGN_SRC, OPENSSL_XC   individual overrides for zsign checkout, OpenSSL.xcframework
#   SPVC_DIR             SPIRV-Cross archives and headers (default <repo>/target/spvc; scripts/build-spvc.sh when missing)
#   GLSLANG_OUT          glslang's archives and headers (default <repo>/target/glslang; scripts/build-glslang.sh when missing)
# Each is compared with its pin in app/inputs.tsv (size + sha256); a mismatch is a WARNING in the log (PIN_STRICT=1 makes it fatal).
#
# Writes only $APP_WORK (default <repo>/target/app-work), $GLSLANG_OUT and build/shim/<kind>.
set -uo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
[ -f "$ROOT/scripts/local.env" ] && . "$ROOT/scripts/local.env"
. "$ROOT/scripts/lib-hash.sh"      # dir_tree_hash
KIND="${1:-device}"
APP_WORK="${APP_WORK:-$ROOT/target/app-work}"
case "$APP_WORK" in /*) ;; *) APP_WORK="$PWD/$APP_WORK" ;; esac
DEPS_DIR="${DEPS_DIR:-$ROOT/target/deps}"
ZSIGN="${ZSIGN_SRC:-$DEPS_DIR/zsign}"
OSSL_XC="${OPENSSL_XC:-$DEPS_DIR/OpenSSL.xcframework}"
SPVC="${SPVC_DIR:-$ROOT/target/spvc}"
GLSLANG_OUT="${GLSLANG_OUT:-$ROOT/target/glslang}"
case "$KIND" in
  device)    SDKNAME=iphoneos;        TRIPLE=arm64-apple-ios26.0;            OSSL_PLAT=ios-arm64;                  SPVC_LIB_NAME=libspvc-ios.a; GLSLANG_KIND=ios ;;
  simulator) SDKNAME=iphonesimulator; TRIPLE=arm64-apple-ios26.0-simulator; OSSL_PLAT=ios-arm64_x86_64-simulator; SPVC_LIB_NAME=libspvc-sim.a; GLSLANG_KIND=sim ;;
  *) echo "usage: $0 [device|simulator]" >&2; exit 2 ;;
esac
WD="$APP_WORK/$KIND"                               # this kind's working folder
SHARED="$APP_WORK/shared"
SDK="$(xcrun --sdk "$SDKNAME" --show-sdk-path)"
OSSL_FW="$OSSL_XC/$OSSL_PLAT/OpenSSL.framework"
say() { printf '\033[1m%s\033[0m\n' "$*" >&2; }
die() { printf '\033[31mFAIL: %s\033[0m\n' "$*" >&2; exit 1; }
mkdir -p "$APP_WORK" "$WD" "$SHARED"
INPUTS="$WD/inputs.txt"; : > "$INPUTS"
SHIM_HEADER="$ROOT/ios-app/HyperCore/Support/gameapp_shim.h"

# ---------------------------------------------------------------- 0. inputs: read-only, pinned, recorded
say "0. the read-only inputs (never written) and their pins (app/inputs.tsv)"
pin_state() {   # name path size sha: compares with app/inputs.tsv, prints MATCH / DIFFERS / UNPINNED
  local name="$1" size="$3" sha="$4" line
  line="$(awk -F'\t' -v n="$name" '$1==n {print $3 "\t" $4}' "$ROOT/app/inputs.tsv" 2>/dev/null)"
  if [ -z "$line" ]; then echo UNPINNED; elif [ "$line" = "$size	$sha" ]; then echo MATCH; else echo "DIFFERS (pinned ${line%%	*} bytes ${line##*	})"; fi
}
note_input() {  # name path description
  local name="$1" path="$2" why="$3" size sha mt st
  if [ -d "$path" ]; then
    size="dir"; sha="$(dir_tree_hash "$path")"
  else size="$(stat -f %z "$path")"; sha="$(shasum -a 256 < "$path" | cut -d' ' -f1)"; fi
  mt="$(stat -f '%Sm' -t '%Y-%m-%dT%H:%M:%S' "$path")"
  st="$(pin_state "$name" "$path" "$size" "$sha")"
  printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$name" "$path" "$size" "$sha" "$mt" "$st" "$why" >> "$INPUTS"
  printf '  %-14s %s  (%s bytes, %s)  pin: %s\n' "$name" "$path" "$size" "$mt" "$st" >&2
  case "$st" in DIFFERS*) printf '\033[33m  WARNING: %s is not what app/inputs.tsv pins; the MANIFEST records what was used\033[0m\n' "$name" >&2
                # opt-in, on GitHub too: the archives built on the machine (spvc, glslang) and the patched zsign never match a pin taken with another Xcode
                if [ "${PIN_STRICT:-0}" = 1 ]; then die "PIN_STRICT=1 and $name differs from its pin"; fi ;; esac
}
command -v xcrun >/dev/null && [ -d "$SDK" ] || die "no $SDKNAME SDK (Xcode)"
for f in "$ROOT/app/gameapp_shim_rust.c" "$ROOT/crates/ibuilder-ffi/include/ibuilder.h" "$SHIM_HEADER"; do [ -f "$f" ] || die "missing $f"; done
[ -d "$OSSL_FW" ] && [ -d "$ZSIGN/src" ] || die "a required input is missing (run scripts/fetch-deps.sh first)"
note_input zsign "$ZSIGN/src" "zsign sources (patched: in-memory asset, dylib entitlements) compiled into the shim"
note_input "openssl-$KIND" "$OSSL_FW/OpenSSL" "OpenSSL.framework for zsign (embedded in the app)"
SPVC_LIB="$SPVC/$SPVC_LIB_NAME"
if [ ! -f "$SPVC_LIB" ]; then
  say "  no $SPVC_LIB: building SPIRV-Cross under $SPVC with scripts/build-spvc.sh $GLSLANG_KIND"
  SPVC_OUT="$SPVC" bash "$ROOT/scripts/build-spvc.sh" "$GLSLANG_KIND" > "$WD/spvc-build.log" 2>&1 || die "build-spvc.sh failed (see $WD/spvc-build.log)"
fi
note_input "spvc-$KIND" "$SPVC_LIB" "SPIRV-Cross (pin 41c2648c, scripts/build-spvc.sh) as a static library: the C wrapper app/c/spvc_cli.c drives its C API in process"
note_input spvc-include "$SPVC/include" "spirv_cross_c.h and spirv.h of that build"
GLSLANG_LIB="$GLSLANG_OUT/libglslang-$GLSLANG_KIND.a"
if [ ! -f "$GLSLANG_LIB" ] || [ ! -f "$GLSLANG_OUT/include/glslang/build_info.h" ]; then
  say "  no $GLSLANG_LIB: building glslang (the pinned release) under $GLSLANG_OUT with scripts/build-glslang.sh $GLSLANG_KIND (writes only there)"
  GLSLANG_OUT="$GLSLANG_OUT" bash "$ROOT/scripts/build-glslang.sh" "$GLSLANG_KIND" > "$WD/glslang-build.log" 2>&1 || die "build-glslang.sh failed (see $WD/glslang-build.log)"
fi
note_input "glslang-$KIND" "$GLSLANG_LIB" "glslang (release 16.6.0, e1b562a, scripts/build-glslang.sh: ENABLE_OPT=OFF, no binaries, no HLSL) as a static library: the C++ wrapper app/c/glslang_cli.cpp drives its API in process (OpenGL games)"
note_input glslang-include "$GLSLANG_OUT/include" "glslang's and SPIRV's headers of that build, DirStackFileIncluder.h, the generated build_info.h and glsl_intrinsic_header.h"

# ---------------------------------------------------------------- 1. zsign + the shim + the C helpers -> one archive
say "1. zsign + libz/minizip + app/gameapp_shim_rust.c + spvc_cli.c + glslang_cli.cpp -> libgameappshim-rust-$KIND.a"
OBJ="$WD/obj"; rm -rf "$OBJ" "$WD/include"; mkdir -p "$OBJ" "$WD/include"
ln -s "$OSSL_FW/Headers" "$WD/include/openssl"
CXXFLAGS=(-target "$TRIPLE" -isysroot "$SDK" -std=c++11 -Oz -DNDEBUG -fPIC -I"$ZSIGN/src" -I"$ZSIGN/src/common" -I"$ZSIGN/src/third-party/zlib" -I"$ZSIGN/src/third-party/minizip" -I"$WD/include")
failed=0
while IFS= read -r src; do
  [ -n "$src" ] || continue
  xcrun --sdk "$SDKNAME" clang++ "${CXXFLAGS[@]}" -c "$src" -o "$OBJ/z_$(basename "${src%.cpp}").o" || { echo "  FAILED compiling $(basename "$src")" >&2; failed=1; }
done < <(find "$ZSIGN/src" -name '*.cpp' ! -name 'zsign.cpp' | sort)
[ "$failed" = 0 ] || die "zsign did not compile for $KIND"
CFLAGS3=(-target "$TRIPLE" -isysroot "$SDK" -Oz -DNDEBUG -fPIC -I"$ZSIGN/src/third-party/zlib" -I"$ZSIGN/src/third-party/minizip")
while IFS= read -r src; do
  [ -n "$src" ] || continue
  xcrun --sdk "$SDKNAME" clang "${CFLAGS3[@]}" -c "$src" -o "$OBJ/c_$(basename "${src%.c}").o" || { echo "  FAILED compiling C $(basename "$src")" >&2; failed=1; }
done < <(find "$ZSIGN/src/third-party/zlib" "$ZSIGN/src/third-party/minizip" -name '*.c' ! -name 'iowin32.c' | sort)
[ "$failed" = 0 ] || die "zsign's C libraries did not compile for $KIND"
xcrun --sdk "$SDKNAME" clang++ "${CXXFLAGS[@]}" -DNXPOCKET_WITH_ZSIGN -I"$ROOT/app/c" -c "$ROOT/app/c/inapp_shim.cpp" -o "$OBJ/z_nxpocket_inapp_shim.o" || die "inapp_shim.cpp does not compile against zsign's API ($KIND)"
# the drop-in shim: plain C against ibuilder.h, no Python.h
xcrun --sdk "$SDKNAME" clang -target "$TRIPLE" -isysroot "$SDK" -O1 -g0 -DNDEBUG -Wall -I"$ROOT/app/c" -I"$ROOT/crates/ibuilder-ffi/include" \
  -c "$ROOT/app/gameapp_shim_rust.c" -o "$OBJ/c_gameapp_shim_rust.o" || die "app/gameapp_shim_rust.c did not compile"
xcrun --sdk "$SDKNAME" clang -target "$TRIPLE" -isysroot "$SDK" -O2 -g0 -DNDEBUG -I"$SPVC/include" -c "$ROOT/app/c/spvc_cli.c" -o "$OBJ/c_spvc_cli.o" || die "spvc_cli.c did not compile"
# glslang's command line (OpenGL games): C++17 against the headers of the pinned build; libglslang-<kind>.a goes to the app next to the shim (libglslang.a)
xcrun --sdk "$SDKNAME" clang++ -target "$TRIPLE" -isysroot "$SDK" -std=c++17 -O2 -g0 -DNDEBUG -fPIC -I"$GLSLANG_OUT/include" -I"$GLSLANG_OUT/include/glslang" \
  -c "$ROOT/app/c/glslang_cli.cpp" -o "$OBJ/z_glslang_cli.o" || die "glslang_cli.cpp did not compile"
LIBSHIM="$WD/libgameappshim-rust-$KIND.a"
rm -f "$LIBSHIM"; libtool -static -o "$LIBSHIM" "$OBJ"/*.o 2>/dev/null || die "libtool refused $LIBSHIM"
nm -gU "$LIBSHIM" 2>/dev/null | awk '$2=="T"{print $3}' | sort > "$WD/shim-exports.txt"
echo "  $LIBSHIM ($(stat -f %z "$LIBSHIM") bytes), $(wc -l < "$WD/shim-exports.txt" | tr -d ' ') global functions" >&2
# every gameapp_* function the Swift app declares (ios-app/HyperCore/Support/gameapp_shim.h) must be defined here: the contract with the Swift half
IMPORTS="$(grep -o 'gameapp_[a-z_0-9]*(' "$SHIM_HEADER" | tr -d '(' | sort -u)"
[ -n "$IMPORTS" ] || die "no gameapp_* declaration in $SHIM_HEADER"
MISSING_SYMS="$(printf '_%s\n' $IMPORTS | grep -vxF -f "$WD/shim-exports.txt" || true)"
missing=0
for sym in $MISSING_SYMS; do echo "  MISSING export: ${sym#_}" >&2; missing=1; done
[ "$missing" = 0 ] || die "the shim does not export every gameapp_* function gameapp_shim.h declares"
echo "  every gameapp_* function of gameapp_shim.h is exported ($(echo "$IMPORTS" | wc -l | tr -d ' ')): $(echo $IMPORTS)" >&2

# ---------------------------------------------------------------- 2. hand the shim to the app build
#   build/shim/<kind>/{libgameappshim_rust.a,libspvc.a,libglslang.a,OpenSSL.framework,manifest.txt}
DEST="$ROOT/build/shim/$KIND"
rm -rf "$DEST"; mkdir -p "$DEST" || die "cannot create $DEST"
cp "$LIBSHIM" "$DEST/libgameappshim_rust.a" || die "failed to copy libgameappshim_rust.a"   # -lgameappshim_rust needs the underscore
cp "$SPVC_LIB" "$DEST/libspvc.a" || die "failed to copy libspvc.a"
cp "$GLSLANG_LIB" "$DEST/libglslang.a" || die "failed to copy libglslang.a"
cp -R "$OSSL_FW" "$DEST/OpenSSL.framework" || die "failed to copy OpenSSL.framework"
install_name_tool -id @rpath/OpenSSL.framework/OpenSSL "$DEST/OpenSSL.framework/OpenSSL" 2>/dev/null || true
{
  echo "shim             $DEST/libgameappshim_rust.a  $(shasum -a 256 "$DEST/libgameappshim_rust.a" | cut -d' ' -f1)"
  echo "spirv-cross      $DEST/libspvc.a  $(shasum -a 256 "$DEST/libspvc.a" | cut -d' ' -f1)"
  echo "glslang          $DEST/libglslang.a  $(shasum -a 256 "$DEST/libglslang.a" | cut -d' ' -f1)"
  echo "openssl          $DEST/OpenSSL.framework  $(shasum -a 256 "$DEST/OpenSSL.framework/OpenSSL" | cut -d' ' -f1)"
  echo "kind             $KIND"
} > "$DEST/manifest.txt"
say "2. -> $DEST"
cat "$DEST/manifest.txt" >&2
