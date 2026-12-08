#!/bin/bash
# hostcheck.sh <host work folder of the next host> <out dir> <pack dir> [every Nth] [--tamper]: tools/chain-port/t_chainport_load.m built against the NEW host's own sources and run on a
# library the Rust stage 3 made (docs/SHADER-CHAIN-PORT.md). <host work folder>: what `IBUILDER_ENGINE_NEXT=1 scripts/build-host.sh device` leaves (target/host-work-next): engine/ (the
# patched tree) and out-ios/patched-src-ios/dm/gfx/nvn/nvn_mtl.m (the copy paches/0007 patched, which the host is compiled from). Nothing is written there: the generated headers the
# engine's test Makefile would make (game_profile.h, host_msl_gen.h) are made into <out dir>, and the program is built there, as dm/gfx/tests builds its tests.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
H=${1:?host work folder}; O=${2:?out dir}; PACK=${3:?pack dir}; shift 3
mkdir -p "$O"; O="$(cd "$O" && pwd)"   # absolute: the generators run in the engine's folders
case "$PACK" in /*) ;; *) PACK="$PWD/$PACK" ;; esac
E=$H/engine/dm; M=$H/out-ios/patched-src-ios/dm/gfx/nvn/nvn_mtl.m
[ -f "$M" ] || { echo "no patched nvn_mtl.m at $M" >&2; exit 2; }
TG=010015100B514000   # the self-tests' game profile (build-host.sh HOST_TESTS): no game file is read
mkdir -p "$O/gen/$TG" "$O/gen/msl-macosx"
(cd "$E/games" && python3 -B game.py header "$TG" "$O/gen/$TG/game_profile.h") > "$O/gen.log" 2>&1
MIN=$(sed -n 's/^MACOS_MIN := //p' "$E/mac/min_os.mk")
python3 -B "$E/gfx/tools/host_msl.py" --sdk macosx --min "$MIN" "$O/gen/msl-macosx/host_msl_gen.h" "$E"/gfx/msl/*.metal >> "$O/gen.log" 2>&1
GFX=()
for f in "$E"/gfx/nvn/*.c "$E"/gfx/nvn/*.m "$E"/gfx/nvn/*.S "$E"/gfx/tex/*.c "$E"/gfx/tex/*.m; do
  case "$(basename "$f")" in hle_nvn.c|nvn_mtl.m) continue ;; esac; [ -f "$f" ] && GFX+=("$f")
done
cp "$M" "$O/nvn_mtl.m"   # the host's source of this check (its sha256 is printed)
clang -O1 -g -Wall -Wno-unused-function -fobjc-arc -I"$E/gfx/nvn/include" -I"$E/gfx/nvn" -I"$E/gfx/tests" -I"$O/gen/$TG" -I"$O/gen/msl-macosx" \
  -DNVN_MTL_M="\"$O/nvn_mtl.m\"" -o "$O/t_chainport_load" "$ROOT/tools/chain-port/t_chainport_load.m" \
  "$E/gfx/nvn/hle_nvn.c" "$E/host/crash.c" "$E/host/hle_bigstack.c" "$E/gfx/tests/t_host_stubs.c" "${GFX[@]}" \
  -framework Metal -framework MetalFX -framework Foundation -framework IOKit -framework QuartzCore -framework ImageIO -framework CoreGraphics -framework UniformTypeIdentifiers \
  > "$O/build.log" 2>&1 || { grep -m20 "error" "$O/build.log" >&2; exit 1; }
echo "host source nvn_mtl.m sha256 $(shasum -a 256 "$O/nvn_mtl.m" | cut -d' ' -f1), chain $(grep -o '"[0-9a-f]*"' "$E/gfx/nvn/dmsh_chain.h")" >&2
"$O/t_chainport_load" "$PACK" "$@"
