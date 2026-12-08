#!/bin/bash
# a quick representative run of the build driver over a subset of Ocarina's shaders (every STEPth key of the shader map, default 21 = ~2 040 shaders, plus the
# paired pixel shaders the driver adds), on the split `mk-split.sh` kept. usage: subset.sh NAME [shaderbuild options...]
# env: SB (the shaderbuild binary), STEP, OFFSET (the keys whose rank mod STEP is OFFSET: 0 by default; STEP=2 with OFFSET 0 and 1 together cover the whole map), CAS (default: a fresh cache in the run folder), JOBS (default 6)
WT=${IBNX_ROOT:?set IBNX_ROOT to the iBuilderNX checkout}
A=$WT/target/agent
W=$A/docs/split/shaders/0400486024DEC000.work
NAME=${1:?name}; shift
R=$A/runs/$NAME
STEP=${STEP:-21}
OFFSET=${OFFSET:-0}
mkdir -p "$A/runs"
KEYS="$A/runs/keys.$STEP.$OFFSET"
[ -f "$KEYS" ] || awk -F'\t' -v s="$STEP" -v o="$OFFSET" '!/^#/ && $1!="package" && NF>=4 { n++; if (n % s == o) print $4 }' "$W/profile/0400486024DEC000/shader_map.tsv" > "$KEYS"
CAS_GIVEN=${CAS:-}
CAS=${CAS:-$R/cas}
rm -rf "$R/out"; mkdir -p "$R" "$CAS"
uptime | sed 's/.*load averages: //' > "$R/load.before"
/usr/bin/time -l "${SB:-$WT/target/release/shaderbuild}" build --pkg "$W/pkg" --profile "$W/profile" --game 0400486024DEC000 --out "$R/out" \
  --chain ce42b3f44d72 --engine "$A/eng" --finisher rust --keys "$KEYS" --jobs "${JOBS:-6}" --pulling 0 --cas "$CAS" "$@" \
  > "$R/stdout" 2> "$R/log"; echo "rc=$?" >> "$R/log"
uptime | sed 's/.*load averages: //' > "$R/load.after"
[ -n "${KEEP_CAS:-}" ] || [ -n "${CAS_GIVEN:-}" ] || rm -rf "$R/cas"
grep -v "^compiling:\|^cache check:" "$R/log" | tail -${TAILN:-14}
