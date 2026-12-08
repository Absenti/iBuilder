#!/bin/bash
# t_oot_prepare cold (its Metal compile cache removed first), with N prepare workers: run-prep.sh <workers> [keep-cache]
A=${IBNX_ROOT:?set IBNX_ROOT to the iBuilderNX checkout}/target/agent
C="$(getconf DARWIN_USER_CACHE_DIR)com.apple.metal"
[ "${2:-}" = keep ] || rm -rf "$C/t_oot_prepare" "$C"/*/t_oot_prepare 2>/dev/null
ls -d "$C"/*t_oot_prepare* "$C"/t_oot_prepare 2>/dev/null
echo "load: $(uptime | sed 's/.*load averages: //')"
cd "$A/eng-rt/dm/gfx/tests" || exit 1
OOT_PACK="$A/docs/cold/shaders/0400486024DEC000" OOT_LIST_S="$A/oot-l.S.tsv" OOT_LIST_P="$A/oot-l.P.tsv" DM_PSO_PREPARE_THREADS="$1" ./t_oot_prepare 2> "$A/prep-$1.log"
grep -E "pipeline prepare:|RED|failed" "$A/prep-$1.log" | head -8
echo "load: $(uptime | sed 's/.*load averages: //')"
