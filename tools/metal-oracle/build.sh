#!/usr/bin/env bash
# Build the macOS Metal oracle (no external dependency beyond Xcode).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BUILD="$ROOT/build"
SH="$BUILD/shaders"
mkdir -p "$SH"

SDK=macosx
METAL=(xcrun -sdk "$SDK" metal)
METALLIB=(xcrun -sdk "$SDK" metallib)

echo "== metal: $("${METAL[@]}" --version | head -1)"
echo "== sdk:   $(xcrun --show-sdk-version)  arch: $(uname -m)"

# The SAME source, compiled twice.
"${METAL[@]}" -c -DUSE_AB=0 "$ROOT/shaders/quad.metal" -o "$SH/quad_classic.air"
"${METAL[@]}" -c -DUSE_AB=1 "$ROOT/shaders/quad.metal" -o "$SH/quad_ab.air"
"${METALLIB[@]}" "$SH/quad_classic.air" -o "$SH/quad_classic.metallib"
"${METALLIB[@]}" "$SH/quad_ab.air"     -o "$SH/quad_ab.metallib"

clang -fobjc-arc -O1 -g \
      -Wall -Wextra -Wno-unused-parameter -Wno-deprecated-declarations \
      -isysroot "$(xcrun --show-sdk-path)" -mmacosx-version-min=15.0 \
      "$ROOT/src/main.m" \
      -framework Metal -framework Foundation \
      -o "$BUILD/metal-oracle"

echo "== built: $BUILD/metal-oracle"
echo "== shaders: $SH/quad_classic.metallib $SH/quad_ab.metallib"
