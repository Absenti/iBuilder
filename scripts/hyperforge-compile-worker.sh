#!/usr/bin/env bash
# #13 — Mac Stage 3 compile worker for HyperForge LAN (+ optional metal-tt `.mtl4a` precompile).
# Usage:
#   scripts/hyperforge-compile-worker.sh <title_id> <split_dir> <profile_dir> <out_dir>
# Optional env:
#   METAL_TT_TARGET  e.g. apple-gpu-a17pro (runs xcrun metal-tt if available)
#   IOS_BUILD_ID     e.g. 23A341 (stamped into the .mtl4a filename for iOS-update invalidation)
#   SHADER_JOBS      parallel jobs (default: hw.ncpu)
# Required env:
#   ENGINE_DIR       the engine tree the shader tools come from (shaderbuild --engine)
set -euo pipefail

if [[ $# -lt 4 ]]; then
  echo "Usage: $0 <title_id> <split_dir> <profile_dir> <out_dir>" >&2
  exit 2
fi

TITLE_ID="$1"
SPLIT_DIR="$2"
PROFILE_DIR="$3"
OUT_DIR="$4"
case "$SPLIT_DIR" in /*) ;; *) SPLIT_DIR="$PWD/$SPLIT_DIR" ;; esac
case "$PROFILE_DIR" in /*) ;; *) PROFILE_DIR="$PWD/$PROFILE_DIR" ;; esac
case "$OUT_DIR" in /*) ;; *) OUT_DIR="$PWD/$OUT_DIR" ;; esac
if [[ -n "${ENGINE_DIR:-}" ]]; then
  case "$ENGINE_DIR" in /*) ;; *) ENGINE_DIR="$PWD/$ENGINE_DIR" ;; esac
fi
if [[ -n "${METAL_TT_PIPELINE_SCRIPT:-}" ]]; then
  case "$METAL_TT_PIPELINE_SCRIPT" in /*) ;; *) METAL_TT_PIPELINE_SCRIPT="$PWD/$METAL_TT_PIPELINE_SCRIPT" ;; esac
fi
JOBS="${SHADER_JOBS:-$(sysctl -n hw.ncpu 2>/dev/null || echo 8)}"
REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CHAIN_ID="$(grep -v '^#' "$REPO_ROOT/scripts/rust-shader-chain.txt" | grep -v '^[[:space:]]*$' | head -n 1 | tr -d '[:space:]')"

mkdir -p "$OUT_DIR"
echo "[forge-worker] title=$TITLE_ID chain=$CHAIN_ID jobs=$JOBS"

if [[ -z "${ENGINE_DIR:-}" || ! -d "$ENGINE_DIR" ]]; then
  echo "[forge-worker] ENGINE_DIR must name the engine tree (shaderbuild needs --engine <dir>)" >&2
  exit 2
fi
EXTRA_ARGS=(--engine "$ENGINE_DIR")

cd "$REPO_ROOT"
cargo run --release -p ibuilder-shaderbuild --features host-tools,f2-finish --bin shaderbuild -- \
  build \
  --pkg "$SPLIT_DIR" \
  --profile "$PROFILE_DIR" \
  --game "$TITLE_ID" \
  --out "$OUT_DIR" \
  --chain "$CHAIN_ID" \
  --finisher rust \
  --jobs "$JOBS" \
  ${EXTRA_ARGS[@]+"${EXTRA_ARGS[@]}"}

if [[ -n "${METAL_TT_TARGET:-}" && -n "${IOS_BUILD_ID:-}" ]]; then
  if xcrun --find metal-tt >/dev/null 2>&1; then
    MTL4A_OUT="$OUT_DIR/pso-${CHAIN_ID}-${METAL_TT_TARGET}-${IOS_BUILD_ID}.mtl4a"
    if [[ -n "${METAL_TT_PIPELINE_SCRIPT:-}" && -f "$METAL_TT_PIPELINE_SCRIPT" ]]; then
      echo "[forge-worker] metal-tt target=$METAL_TT_TARGET -> $MTL4A_OUT"
      xcrun metal-tt -o "$MTL4A_OUT" -target "$METAL_TT_TARGET" "$METAL_TT_PIPELINE_SCRIPT"
    else
      echo "[forge-worker] skip metal-tt: set METAL_TT_PIPELINE_SCRIPT to a valid pipeline descriptor file"
    fi
  else
    echo "[forge-worker] skip metal-tt: xcrun metal-tt not installed on this Mac"
  fi
fi

echo "[forge-worker] done: $OUT_DIR/b-${CHAIN_ID}.img"
