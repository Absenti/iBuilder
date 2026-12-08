#!/bin/bash
# difftest-game.sh <out dir> <title id> <RomFS.img> <ExeFS main> <profile folder holding <id>/game.tsv> [keys file]   (docs/SHADER-CHAIN-PORT.md)
# The Rust stage 3 against the engine's own Python (tools/chain-port/oracle.py) on one game, step by step, every output compared byte for byte:
#   1. the split: Rust `shadersplit` and the Python's shader_split.py into split-rs/ and split-py/ (packages and tables, the tables' generated-time line aside: none has one)
#   2. a profile folder per side as the app lays it out (the game's derived profile + the split's tables: ibuilder-pipeline SHADER_TABLES)
#   3. the build: Rust `shaderbuild --finisher rust` and the Python's dmsh_build.py (source mode), the same translator and SPIRV-Cross (the engine tree's Mac binaries), then `libdiff`
#      (c1_full.tsv / cb_extent.tsv: their header line holds the build's time). [keys file]: a partial build of those shader keys (both sides).
# Env: ENGINE (default target/engine-sync/base-next), CHAIN (default ce42b3f44d72), JOBS (6), PULLING (0), STEP (split | build | build-rs: the Rust build and the comparison only | all, default all),
#      PY (python3), SHADER_DEVICE / IBUILDER_FIXTURES_WORKTREE, RS_ENGINE (the engine folder the Rust build takes its tools from, default ENGINE: tools/chain-port/bridge-engine.sh makes one with the bridge)
set -uo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
[ -f "$ROOT/scripts/local.env" ] && . "$ROOT/scripts/local.env"
O=${1:?out dir}; TID=${2:?title id}; ROMFS=${3:?RomFS.img}; MAIN=${4:?main}; PROF=${5:?profile folder}; KEYS=${6:-}
ENGINE=${ENGINE:-$ROOT/target/engine-sync/base-next}; CHAIN=${CHAIN:-ce42b3f44d72}; JOBS=${JOBS:-6}; PULLING=${PULLING:-0}; STEP=${STEP:-all}; PY=${PY:-python3}
T=$ROOT/target/release
mkdir -p "$O"
say() { printf '\033[1m%s\033[0m\n' "$*" >&2; }
if [ "$STEP" = split ] || [ "$STEP" = all ]; then
  rm -rf "$O/split-rs" "$O/split-py"; mkdir -p "$O/split-rs/pkg" "$O/split-rs/tables" "$O/split-py/pkg" "$O/split-py/tables"
  say "1. split (Rust)"
  /usr/bin/time -l "$T/shadersplit" --romfs "$ROMFS" --main "$MAIN" --pkg "$O/split-rs/pkg" --tables "$O/split-rs/tables" --profile "$PROF" --game "$TID" --jobs "$JOBS" > "$O/split-rs.log" 2>&1
  echo "   rc=$? $(grep -m1 '^shaders:' "$O/split-rs.log")" >&2
  say "1. split (Python, the engine's shader_split.py)"
  /usr/bin/time -l "$PY" -B "$ROOT/tools/chain-port/oracle.py" split --engine "$ENGINE" --romfs "$ROMFS" --main "$MAIN" --pkg "$O/split-py/pkg" --tables "$O/split-py/tables" --profile "$PROF" --game "$TID" --jobs "$JOBS" > "$O/split-py.log" 2>&1
  echo "   rc=$? $(grep -m1 'oracle split' "$O/split-py.log")" >&2
  say "1. compare"
  if diff -r "$O/split-rs" "$O/split-py" > "$O/split.diff"; then echo "   split: identical ($(ls "$O/split-rs/pkg" | wc -l | tr -d ' ') packages, tables $(ls "$O/split-rs/tables" | tr '\n' ' '))" >&2
  else echo "   split: DIFFERENT (see $O/split.diff)" >&2; head -20 "$O/split.diff" >&2; fi
fi
if [ "$STEP" = build ] || [ "$STEP" = build-rs ] || [ "$STEP" = all ]; then
  for side in rs py; do   # the same split for both builds: the Rust one (identical to the Python's when step 1 passed)
    rm -rf "$O/profile-$side"; mkdir -p "$O/profile-$side/$TID"
    cp "$PROF/$TID/"* "$O/profile-$side/$TID/" 2>/dev/null
    for t in shader_map.tsv shader_facts.tsv shader_pairs.tsv pso_pairs.tsv geo_pairs.tsv mesh_pairs.tsv; do [ -f "$O/split-rs/tables/$t" ] && cp "$O/split-rs/tables/$t" "$O/profile-$side/$TID/"; done
  done
  K=(); [ -n "$KEYS" ] && K=(--keys "$KEYS")
  say "3. build (Rust)"
  rm -rf "$O/build-rs"
  /usr/bin/time -l "$T/shaderbuild" build --pkg "$O/split-rs/pkg" --profile "$O/profile-rs" --game "$TID" --out "$O/build-rs" --chain "$CHAIN" --engine "${RS_ENGINE:-$ENGINE}" --finisher rust \
    --jobs "$JOBS" --pulling "$PULLING" --tables 1 --cas "$O/build-rs.cas" ${K[@]+"${K[@]}"} > "$O/build-rs.log" 2>&1
  echo "   rc=$? $(grep -m1 '^shaders ' "$O/build-rs.log")" >&2
  rm -rf "$O/build-rs.cas"
  if [ "$STEP" != build-rs ]; then
  say "3. build (Python, the engine's dmsh_build.py through shader_device)"
  rm -rf "$O/build-py"
  /usr/bin/time -l "$PY" -B "$ROOT/tools/chain-port/oracle.py" build --engine "$ENGINE" --pkg "$O/split-rs/pkg" --profile "$O/profile-py" --game "$TID" --out "$O/build-py" --chain "$CHAIN" \
    --jobs "$JOBS" --pulling "$PULLING" ${KEYS:+--keys "$KEYS"} > "$O/build-py.log" 2>&1
  echo "   rc=$? $(grep -m1 '^shaders ' "$O/build-py.log")" >&2
  fi
  say "3. compare"
  "$T/libdiff" "$O/build-py/b-$CHAIN.img" "$O/build-rs/b-$CHAIN.img" --ignore-first-line c1_full.tsv --ignore-first-line cb_extent.tsv > "$O/libdiff.txt" 2>&1
  echo "   libdiff rc=$?: $(tail -3 "$O/libdiff.txt" | tr '\n' ' ')" >&2
fi
