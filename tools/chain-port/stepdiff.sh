#!/bin/bash
# stepdiff.sh <corpus dir> [fuzz options...]: the per-step differential test of the chain (crates/ibuilder-shader/tools/difftest) with the 34a7b06 generators (fuzz34.py), or with
# FUZZ=fuzz153.py those of 2b67b381 too (discard_outputs, pool_early_variant, screen_uv, row-fetch pools, depth-gated fs_uint):
# the cases are generated into <corpus dir>, run through the engine's own Python functions (stepdiff.py) and through the Rust ones (step_diff), and compared (compare.py).
# Env: FUZZ (fuzz34.py), ENGINE (default target/engine-sync/base-next), PY (python3 with the engine's modules' imports: the Python of tools/chain-port/oracle.py), JOBS (4)
set -uo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
C=${1:?corpus dir}; shift
ENGINE=${ENGINE:-$ROOT/target/engine-sync/base-next}; PY=${PY:-python3}
T=$ROOT/crates/ibuilder-shader/tools/difftest
rm -rf "$C"; mkdir -p "$C/res"
python3 -B "$T/${FUZZ:-fuzz34.py}" "$C" "$@" || exit 2
"$PY" -B "$T/stepdiff.py" "$ENGINE" "$C/cases.tsv" "$C/res/py.tsv" --jobs "${JOBS:-4}" || exit 2
"$ROOT/target/release/step_diff" --cases "$C/cases.tsv" --out "$C/res/rs.tsv" || exit 2
python3 -B "$T/compare.py" "$C/res/py.tsv" "$C/res/rs.tsv" "$C/cases.tsv"
