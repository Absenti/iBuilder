#!/bin/bash
# tools/prepare/build.sh <host work folder of the next host> <out dir>: prep_proof (prep_proof.m, ProofGlue.swift) built against the NEW host's own sources, as tools/chain-port/hostcheck.sh builds its program,
# plus the Rust core (libibuilder_ffi.a, the preparation's plan and workers) and the app's own Swift compile (ios-app/HyperCore/Engine/ShaderPrepCompile.swift, as it is).
# <host work folder>: what `scripts/build-host.sh device` leaves (target/host-work-next): engine/ and out-ios/patched-src-ios/dm/gfx/nvn/nvn_mtl.m (the copy paches/0007 patched, which the host is compiled from,
# with engine-patches-next/0548's dm_prep_compile in it). Nothing is written there.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
H=${1:?host work folder}; O=${2:?out dir}
mkdir -p "$O"; O="$(cd "$O" && pwd)"
E=$H/engine/dm; M=$H/out-ios/patched-src-ios/dm/gfx/nvn/nvn_mtl.m
[ -f "$M" ] || { echo "no patched nvn_mtl.m at $M" >&2; exit 2; }
grep -q 'int dm_prep_compile' "$M" || { echo "the host's nvn_mtl.m has no dm_prep_compile (engine-patches-next/0548)" >&2; exit 2; }
TG=010015100B514000
mkdir -p "$O/gen/$TG" "$O/gen/msl-macosx"
(cd "$E/games" && python3 -B game.py header "$TG" "$O/gen/$TG/game_profile.h") > "$O/gen.log" 2>&1
MIN=$(sed -n 's/^MACOS_MIN := //p' "$E/mac/min_os.mk")
python3 -B "$E/gfx/tools/host_msl.py" --sdk macosx --min "$MIN" "$O/gen/msl-macosx/host_msl_gen.h" "$E"/gfx/msl/*.metal >> "$O/gen.log" 2>&1
GFX=()
for f in "$E"/gfx/nvn/*.c "$E"/gfx/nvn/*.m "$E"/gfx/nvn/*.S "$E"/gfx/tex/*.c "$E"/gfx/tex/*.m; do
  case "$(basename "$f")" in hle_nvn.c|nvn_mtl.m) continue ;; esac; [ -f "$f" ] && GFX+=("$f")
done
cp "$M" "$O/nvn_mtl.m"
# the Rust core, for this Mac (default features: the preparation needs no stage)
(cd "$ROOT" && cargo build --release -p ibuilder-ffi > "$O/cargo.log" 2>&1) || { tail -20 "$O/cargo.log" >&2; exit 1; }
FFI="$ROOT/target/release/libibuilder_ffi.a"
# the app's Swift compile and the glue, as one object
SDK="$(xcrun --sdk macosx --show-sdk-path)"
swiftc -O -wmo -parse-as-library -emit-object -swift-version 5 -module-name ProofSwift -import-objc-header "$ROOT/crates/ibuilder-ffi/include/ibuilder.h" \
  -o "$O/proof_swift.o" "$ROOT/ios-app/HyperCore/Engine/ShaderPrepCompile.swift" "$ROOT/tools/prepare/ProofGlue.swift" > "$O/swift.log" 2>&1 || { grep -m20 "error" "$O/swift.log" >&2; exit 1; }
clang -O1 -g -Wall -Wno-unused-function -fobjc-arc -I"$E/gfx/nvn/include" -I"$E/gfx/nvn" -I"$E/gfx/tests" -I"$O/gen/$TG" -I"$O/gen/msl-macosx" -I"$ROOT/crates/ibuilder-ffi/include" \
  -DNVN_MTL_M="\"$O/nvn_mtl.m\"" -o "$O/prep_proof" "$ROOT/tools/prepare/prep_proof.m" \
  "$E/gfx/nvn/hle_nvn.c" "$E/host/crash.c" "$E/host/hle_bigstack.c" "$E/gfx/tests/t_host_stubs.c" "${GFX[@]}" "$O/proof_swift.o" "$FFI" \
  -L"$SDK/usr/lib/swift" -Wl,-rpath,/usr/lib/swift \
  -framework Metal -framework MetalFX -framework Foundation -framework IOKit -framework QuartzCore -framework ImageIO -framework CoreGraphics -framework UniformTypeIdentifiers -framework Security -framework CoreFoundation \
  > "$O/build.log" 2>&1 || { grep -m20 "error" "$O/build.log" >&2; exit 1; }
echo "built $O/prep_proof (host source nvn_mtl.m sha256 $(shasum -a 256 "$O/nvn_mtl.m" | cut -d' ' -f1), chain $(grep -o '"[0-9a-f]*"' "$E/gfx/nvn/dmsh_chain.h"))"
