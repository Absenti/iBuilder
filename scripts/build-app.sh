#!/bin/bash
# scripts/build-app.sh [device|simulator] -- the C shim the SwiftUI app links: libgameappshim_rust.a and its native companions.
#
# scripts/package-ipa.sh runs it (`SHIM_ONLY=1 scripts/build-app.sh <kind>`, SHIM_ONLY is accepted and ignored: this script only builds the shim) when
# build/shim/<kind>/libgameappshim_rust.a is missing, and links what it leaves:
#   build/shim/<kind>/{libgameappshim_rust.a,libspvc.a,libglslang.a,OpenSSL.framework,manifest.txt}
#
# What goes into libgameappshim_rust.a: app/gameapp_shim_rust.c (the C functions ios-app/HyperCore/Support/gameapp_shim.h declares), zsign (+ OpenSSL, zlib, minizip) and its
# adapter app/c/inapp_shim.cpp, SPIRV-Cross's C wrapper app/c/spvc_cli.c, glslang's C++ wrapper app/c/glslang_cli.cpp (glslangValidator's subset for OpenGL games), the NSZ
# converter app/c/nsz_decompress.c and a standard zstd decoder (app/c/stdzstd.c). The Rust core (libibuilder_ffi.a) and the shader bridge are built by package-ipa.sh itself.
#
# Prerequisites (a Mac): Xcode with the iOS SDK, and the READ-ONLY inputs below (nothing in them is ever written). They are not in this repository.
# No machine path is built in: the inputs come from the environment, or from the optional gitignored file scripts/local.env that this script sources first (scripts/local.env.example
# documents it). IOSBUILDER must be set, else the script stops and says so.
#   IOSBUILDER           a checkout of the original iOSBuilder project (IOSBUILDER_MAIN is accepted as an older name): the defaults of ZSIGN_SRC, OPENSSL_XC, ZSTD_SRC below live in it
#   IOSBUILDER_WORKTREE  the iOSBuilder tree with the newest work (default $IOSBUILDER): its out-spvc/ (SPIRV-Cross archives) and tools/build_spvc_ios.sh
#   ZSIGN_SRC, OPENSSL_XC, ZSTD_SRC   zsign checkout, OpenSSL.xcframework, zstd sources (defaults: $IOSBUILDER/out-sign/ and $IOSBUILDER/out/src/zstd/lib)
#   IOSBUILDER_SPVC      SPIRV-Cross archives and headers (default $IOSBUILDER_WORKTREE/out-spvc; rebuilt under $APP_WORK with the worktree's tools/build_spvc_ios.sh when missing)
#   GLSLANG_OUT          glslang's archives and headers (default <repo>/target/glslang: scripts/build-glslang.sh, the pinned release 16.6.0, run here when the kind's archive is missing)
# Each is compared with its pin in app/inputs.tsv (size + sha256 as measured when the pin was taken); a mismatch is a WARNING in the log (PIN_STRICT=1 makes it fatal).
#
# Where it writes: only $APP_WORK (default <repo>/target/app-work), $GLSLANG_OUT and build/shim/<kind>.
set -uo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
[ -f "$ROOT/scripts/local.env" ] && . "$ROOT/scripts/local.env"
. "$ROOT/scripts/lib-hash.sh"      # dir_tree_hash
KIND="${1:-device}"
APP_WORK="${APP_WORK:-$ROOT/target/app-work}"
case "$APP_WORK" in /*) ;; *) APP_WORK="$PWD/$APP_WORK" ;; esac
IOSBUILDER="${IOSBUILDER:-${IOSBUILDER_MAIN:-}}"
[ -n "$IOSBUILDER" ] || { echo "FAIL: IOSBUILDER is not set: point it at a checkout of the original iOSBuilder project (environment or scripts/local.env; see scripts/local.env.example)" >&2; exit 2; }
[ -d "$IOSBUILDER" ] || { echo "FAIL: IOSBUILDER=$IOSBUILDER is not a folder" >&2; exit 2; }
W="${IOSBUILDER_WORKTREE:-$IOSBUILDER}"
MAIN_CHECKOUT="$IOSBUILDER"
ZSIGN="${ZSIGN_SRC:-$MAIN_CHECKOUT/out-sign/signing/zsign}"
OSSL_XC="${OPENSSL_XC:-$MAIN_CHECKOUT/out-sign/signing/OpenSSL/Frameworks/OpenSSL.xcframework}"
ZSTD_SRC="${ZSTD_SRC:-$MAIN_CHECKOUT/out/src/zstd/lib}"
SPVC="${IOSBUILDER_SPVC:-$W/out-spvc}"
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
                [ "${PIN_STRICT:-0}" = 1 ] && die "PIN_STRICT=1 and $name differs from its pin" ;; esac
}
command -v xcrun >/dev/null && [ -d "$SDK" ] || die "no $SDKNAME SDK (Xcode)"
for f in "$ROOT/app/gameapp_shim_rust.c" "$ROOT/crates/ibuilder-ffi/include/ibuilder.h" "$SHIM_HEADER"; do [ -f "$f" ] || die "missing $f"; done
note_input zsign "$ZSIGN/src" "zsign sources (patched: in-memory asset, dylib entitlements) compiled into the shim"
note_input "openssl-$KIND" "$OSSL_FW/OpenSSL" "OpenSSL.framework for zsign (embedded in the app)"
note_input zstd-src "$ZSTD_SRC/decompress" "zstd sources: the standard decoder object (NSZ)"
[ -d "$OSSL_FW" ] && [ -d "$ZSIGN/src" ] && [ -f "$ZSTD_SRC/zstd.h" ] || die "a required input is missing (see above)"
SPVC_LIB="$SPVC/$SPVC_LIB_NAME"
if [ ! -f "$SPVC_LIB" ]; then
  say "  no $SPVC_LIB: building SPIRV-Cross under $SHARED/spvc with the worktree's tools/build_spvc_ios.sh (writes only there)"
  IOSBUILDER_OUT="$SHARED/spvc" SPVC_SRC="${SPVC_SRC:-$MAIN_CHECKOUT/out/src/SPIRV-Cross}" bash "$W/tools/build_spvc_ios.sh" > "$WD/spvc-build.log" 2>&1 || die "build_spvc_ios.sh failed (see $WD/spvc-build.log)"
  SPVC="$SHARED/spvc"; SPVC_LIB="$SPVC/$SPVC_LIB_NAME"
fi
note_input "spvc-$KIND" "$SPVC_LIB" "SPIRV-Cross (pin f11ba9f, tools/build_spvc_ios.sh) as a static library: the C wrapper app/c/spvc_cli.c drives its C API in process"
note_input spvc-include "$SPVC/include" "spirv_cross_c.h and spirv.h of that build"
GLSLANG_LIB="$GLSLANG_OUT/libglslang-$GLSLANG_KIND.a"
if [ ! -f "$GLSLANG_LIB" ] || [ ! -f "$GLSLANG_OUT/include/glslang/build_info.h" ]; then
  say "  no $GLSLANG_LIB: building glslang (the pinned release) under $GLSLANG_OUT with scripts/build-glslang.sh $GLSLANG_KIND (writes only there)"
  GLSLANG_OUT="$GLSLANG_OUT" bash "$ROOT/scripts/build-glslang.sh" "$GLSLANG_KIND" > "$WD/glslang-build.log" 2>&1 || die "build-glslang.sh failed (see $WD/glslang-build.log)"
fi
note_input "glslang-$KIND" "$GLSLANG_LIB" "glslang (release 16.6.0, e1b562a, scripts/build-glslang.sh: ENABLE_OPT=OFF, no binaries, no HLSL) as a static library: the C++ wrapper app/c/glslang_cli.cpp drives its API in process (OpenGL games)"
note_input glslang-include "$GLSLANG_OUT/include" "glslang's and SPIRV's headers of that build, DirStackFileIncluder.h, the generated build_info.h and glsl_intrinsic_header.h"

# ---------------------------------------------------------------- 1. zsign + the shim + the C helpers -> one archive
say "1. zsign + libz/minizip + app/gameapp_shim_rust.c + spvc_cli.c + glslang_cli.cpp + nsz/zstd -> libgameappshim-rust-$KIND.a"
OBJ="$WD/obj"; rm -rf "$OBJ" "$WD/include"; mkdir -p "$OBJ" "$WD/include"
ln -s "$OSSL_FW/Headers" "$WD/include/openssl"
CXXFLAGS=(-target "$TRIPLE" -isysroot "$SDK" -std=c++11 -Oz -fPIC -I"$ZSIGN/src" -I"$ZSIGN/src/common" -I"$ZSIGN/src/third-party/zlib" -I"$ZSIGN/src/third-party/minizip" -I"$WD/include")
failed=0
while IFS= read -r src; do
  [ -n "$src" ] || continue
  xcrun --sdk "$SDKNAME" clang++ "${CXXFLAGS[@]}" -c "$src" -o "$OBJ/z_$(basename "${src%.cpp}").o" || { echo "  FAILED compiling $(basename "$src")" >&2; failed=1; }
done < <(find "$ZSIGN/src" -name '*.cpp' ! -name 'zsign.cpp' | sort)
[ "$failed" = 0 ] || die "zsign did not compile for $KIND"
CFLAGS3=(-target "$TRIPLE" -isysroot "$SDK" -Oz -fPIC -I"$ZSIGN/src/third-party/zlib" -I"$ZSIGN/src/third-party/minizip")
while IFS= read -r src; do
  [ -n "$src" ] || continue
  xcrun --sdk "$SDKNAME" clang "${CFLAGS3[@]}" -c "$src" -o "$OBJ/c_$(basename "${src%.c}").o" || { echo "  FAILED compiling C $(basename "$src")" >&2; failed=1; }
done < <(find "$ZSIGN/src/third-party/zlib" "$ZSIGN/src/third-party/minizip" -name '*.c' ! -name 'iowin32.c' | sort)
[ "$failed" = 0 ] || die "zsign's C libraries did not compile for $KIND"
xcrun --sdk "$SDKNAME" clang++ "${CXXFLAGS[@]}" -DNXPOCKET_WITH_ZSIGN -I"$ROOT/app/c" -c "$ROOT/app/c/inapp_shim.cpp" -o "$OBJ/z_nxpocket_inapp_shim.o" || die "inapp_shim.cpp does not compile against zsign's API ($KIND)"
# the drop-in shim: plain C against ibuilder.h, no Python.h
xcrun --sdk "$SDKNAME" clang -target "$TRIPLE" -isysroot "$SDK" -O1 -g0 -Wall -I"$ROOT/app/c" -I"$ROOT/crates/ibuilder-ffi/include" \
  -c "$ROOT/app/gameapp_shim_rust.c" -o "$OBJ/c_gameapp_shim_rust.o" || die "app/gameapp_shim_rust.c did not compile"
xcrun --sdk "$SDKNAME" clang -target "$TRIPLE" -isysroot "$SDK" -O2 -g0 -I"$SPVC/include" -c "$ROOT/app/c/spvc_cli.c" -o "$OBJ/c_spvc_cli.o" || die "spvc_cli.c did not compile"
# glslang's command line (OpenGL games): C++17 against the headers of the pinned build; libglslang-<kind>.a goes to the app next to the shim (libglslang.a)
xcrun --sdk "$SDKNAME" clang++ -target "$TRIPLE" -isysroot "$SDK" -std=c++17 -O2 -g0 -fPIC -I"$GLSLANG_OUT/include" -I"$GLSLANG_OUT/include/glslang" \
  -c "$ROOT/app/c/glslang_cli.cpp" -o "$OBJ/z_glslang_cli.o" || die "glslang_cli.cpp did not compile"
# NSZ converter + a STANDARD zstd stream decoder as ONE relocatable object whose only external symbols are gameapp_nsz_to_nsp and gameapp_stdzstd_*: zstd's own symbols become local
# (`ld -r` with an export list), so the standard decoder is the one the NSZ converter uses and nothing clashes. (The worktree's app linked the ZBIC-variant zstd of libpyext_static.a for NSZ.)
ZOBJ="$WD/zstd-obj"; rm -rf "$ZOBJ"; mkdir -p "$ZOBJ"
zo=()
for f in "$ZSTD_SRC"/common/{debug,entropy_common,error_private,fse_decompress,xxhash,zstd_common}.c "$ZSTD_SRC"/decompress/*.c "$ROOT/app/c/stdzstd.c" "$ROOT/app/c/nsz_decompress.c"; do
  o="$ZOBJ/$(basename "$f" .c).o"
  xcrun --sdk "$SDKNAME" clang -target "$TRIPLE" -isysroot "$SDK" -O2 -g0 -DZSTD_DISABLE_ASM=1 -DZSTD_MULTITHREAD=0 -DZSTD_LEGACY_SUPPORT=0 -I"$ZSTD_SRC" -I"$ZSTD_SRC/common" -c "$f" -o "$o" || die "$(basename "$f") did not compile"
  zo+=("$o")
done
printf '_gameapp_stdzstd_new\n_gameapp_stdzstd_feed\n_gameapp_stdzstd_free\n_gameapp_nsz_to_nsp\n' > "$ZOBJ/exports"
xcrun ld -r -arch arm64 -exported_symbols_list "$ZOBJ/exports" "${zo[@]}" -o "$OBJ/c_nsz_stdzstd.o" || die "ld -r of the zstd/nsz object failed"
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
grep -q '^_gameapp_stdzstd_new$' "$WD/shim-exports.txt" && grep -q '^_gameapp_nsz_to_nsp$' "$WD/shim-exports.txt" || die "the zstd/nsz object lost its exports"

# ---------------------------------------------------------------- 2. hand the shim to the app build
#   build/shim/<kind>/{libgameappshim_rust.a,libspvc.a,libglslang.a,OpenSSL.framework,manifest.txt}
DEST="$ROOT/build/shim/$KIND"
rm -rf "$DEST"; mkdir -p "$DEST"
cp "$LIBSHIM" "$DEST/libgameappshim_rust.a"   # -lgameappshim_rust needs the underscore
cp "$SPVC_LIB" "$DEST/libspvc.a"
cp "$GLSLANG_LIB" "$DEST/libglslang.a"
cp -R "$OSSL_FW" "$DEST/OpenSSL.framework"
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
