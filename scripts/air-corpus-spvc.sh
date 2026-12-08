#!/usr/bin/env bash
# air-corpus-spvc.sh [WORK_DIR] -- the SPIR-V -> AIR translator against a public corpus: SPIRV-Cross's own test shaders.
#
# Game shaders are not published anywhere (they come out of each game's files on the device), so this is the corpus a Mac
# can always rebuild: SPIRV-Cross (Apache-2.0) at a pinned commit, every vertex / fragment / compute test shader compiled
# to SPIR-V (GLSL with glslangValidator, .asm with spirv-as), then translated by crates/ibuilder-air and given to this
# Mac's Metal compiler (air_corpus --verify-pso, direct binding mode). It prints, per stage, what the translator refuses
# and what Metal refuses, and writes every shader Metal refused to WORK_DIR/metal-fail-<stage>.tsv.
#
# Read the Metal column with care: the PSO check builds a pipeline with a fixed BGRA8 target and no paired vertex shader,
# so "not enough components for the pixel format" and "mismatching vertex shader output" are the harness, not a defect.
# "Failed to materializeAll" and XPC_ERROR_CONNECTION_INTERRUPTED (the compiler service crashed) are translator defects.
#
# Needs macOS with a Metal GPU, git, glslangValidator and spirv-as (brew install glslang spirv-tools).
# Default WORK_DIR: target/air-corpus-spvc. Exit status: 0 done, 2 missing tool.
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORK="${1:-$ROOT/target/air-corpus-spvc}"
SPVC_REPO="https://github.com/KhronosGroup/SPIRV-Cross.git"
SPVC_COMMIT="41c2648c7d1d45b9c97922af2f6ad75e26802c29"

for tool in git glslangValidator spirv-as; do
  command -v "$tool" >/dev/null 2>&1 || { echo "air-corpus-spvc.sh: $tool is not installed" >&2; exit 2; }
done

mkdir -p "$WORK"
SRC="$WORK/SPIRV-Cross"
if [ ! -d "$SRC/.git" ]; then
  git init -q "$SRC" && git -C "$SRC" remote add origin "$SPVC_REPO"
fi
if [ "$(git -C "$SRC" rev-parse HEAD 2>/dev/null)" != "$SPVC_COMMIT" ]; then
  git -C "$SRC" fetch -q --depth 1 origin "$SPVC_COMMIT" && git -C "$SRC" checkout -q FETCH_HEAD || { echo "air-corpus-spvc.sh: cannot fetch SPIRV-Cross $SPVC_COMMIT" >&2; exit 2; }
fi

SPV="$WORK/spv"
rm -rf "$SPV"
for d in shaders shaders-msl shaders-msl-no-opt shaders-no-opt; do
  while IFS= read -r f; do
    base=$(basename "$f"); stage="${base##*.}"
    case "$stage" in vert|frag|comp) ;; *) continue ;; esac
    name="${d}__$(printf '%s' "${f#"$SRC/$d/"}" | tr '/' '_')"
    mkdir -p "$SPV/$stage"
    if [[ "$base" == *.asm.* ]]; then
      spirv-as --preserve-numeric-ids "$f" -o "$SPV/$stage/$name.spv" >/dev/null 2>&1 || rm -f "$SPV/$stage/$name.spv"
    else
      glslangValidator -V --target-env vulkan1.1 -S "$stage" "$f" -o "$SPV/$stage/$name.spv" >/dev/null 2>&1 || rm -f "$SPV/$stage/$name.spv"
    fi
  done < <(find "$SRC/$d" -type f | sort)
done

cargo build -q --profile test-fast -p ibuilder-air --bin air_corpus || exit 2
BIN="${CARGO_TARGET_DIR:-$ROOT/target}/test-fast/air_corpus"
# a Metal compiler service that stopped answering (it happens after a run of crashes) must not hold the run forever
TIMEOUT=""
command -v timeout >/dev/null 2>&1 && TIMEOUT="timeout 600"
for stage in vert frag comp; do
  out=$($TIMEOUT "$BIN" --mode direct --verify-pso --list "$SPV/$stage") || echo "air-corpus-spvc.sh: $stage did not finish (exit $?): Metal's compiler service may be stuck; run again" >&2
  grep '^METAL-FAIL' <<<"$out" | cut -f2- | sed "s|$SPV/||" > "$WORK/metal-fail-$stage.tsv"
  grep -v '^METAL-FAIL' <<<"$out"
done
echo "every shader Metal refused: $WORK/metal-fail-{vert,frag,comp}.tsv"
