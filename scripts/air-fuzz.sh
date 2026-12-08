#!/usr/bin/env bash
# air-fuzz.sh [N] [START] [OUT_DIR] [JOBS] [SUITE] -- GPU differential fuzz campaign of the SPIR-V -> AIR translator.
#
# Suites (SUITE, default: core):
#   core               -- direct-mode f32/f16/i32/u32/i16/u16/i8/u8 SSA arithmetic, bit ops, conversions,
#                         comparisons, select/phi, composites, GLSL.std.450.
#   argbuf-tex         -- ArgumentBuffer compute kernels with color & depth 2D-array textures/samplers (single and
#                         descriptor arrays): OpImageSampleExplicitLod, OpImageSampleDrefExplicitLod, OpImageFetch,
#                         OpImageGather, OpImageDrefGather, OpImageQuerySizeLod, OpImageQueryLevels.
#   atomics-subgroups  -- OpAtomic* (StorageBuffer & Workgroup memory + OpControlBarrier) and OpGroupNonUniform*
#                         (vote, ballot, broadcast, shuffle, quad, arithmetic/bitwise/logical reduce & scan).
#   all                -- run core, argbuf-tex, and atomics-subgroups (N seeds each).
#
# Validates each module with spirv-val, translates it with crates/ibuilder-air and with SPIRV-Cross (MSL), runs both
# on this Mac's GPU and compares every output word (crates/ibuilder-air/src/difffuzz.rs).
#
# Each translator finding is written to OUT_DIR/ (report, SPIR-V, reference MSL, our metallib); Metal compiler defects
# that both paths hit are written to OUT_DIR/platform-seed<S>-... for triage.
#
# Defaults: N=2000, START=0, OUT_DIR=target/air-fuzz, JOBS=6, SUITE=core.
# Needs macOS with a Metal GPU, spirv-val and spirv-cross on PATH (brew install spirv-tools spirv-cross).
# Exit status: 0 no finding, 1 findings (see OUT_DIR), 2 missing tool / bad argument.
set -uo pipefail

N="${1:-2000}"
START="${2:-0}"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="${3:-$ROOT/target/air-fuzz}"
JOBS="${4:-6}"
SUITE="${5:-core}"

for v in "$N" "$START" "$JOBS"; do
  case "$v" in ''|*[!0-9]*) echo "air-fuzz.sh: not a number: $v" >&2; exit 2 ;; esac
done
case "$SUITE" in
  core|argbuf-tex|atomics-subgroups|all) ;;
  *) echo "air-fuzz.sh: unknown suite: $SUITE (expected core|argbuf-tex|atomics-subgroups|all)" >&2; exit 2 ;;
esac
for tool in spirv-val spirv-cross; do
  command -v "$tool" >/dev/null 2>&1 || { echo "air-fuzz.sh: $tool is not installed" >&2; exit 2; }
done

cd "$ROOT" || exit 2
cargo run --quiet --profile test-fast -p ibuilder-air --bin air_fuzz -- \
  --suite "$SUITE" --start "$START" --count "$N" --jobs "$JOBS" --out "$OUT"
