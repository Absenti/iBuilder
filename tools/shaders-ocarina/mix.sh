#!/bin/bash
# the draws' compiles (1 user-initiated worker, 20 of Ocarina's seen libraries) alone, and beside a tail of N workers at utility / background; twice each, interleaved
A=${IBNX_ROOT:?set IBNX_ROOT to the iBuilderNX checkout}/target/agent
IMG=$A/docs/cold/shaders/0400486024DEC000/b-ce42b3f44d72.img
N=$A/names.seen-names.txt
cd "$A/qos" && clang -O2 -fobjc-arc -Wall -o mtlmix mtlmix.m -framework Metal -framework Foundation || exit 1
for rep in 1 2; do
  for cfg in "0 none" "1 utility" "2 utility" "1 background" "2 background" "4 background"; do
    set -- $cfg
    echo "$(uptime | sed 's/.*load averages/load/') | $(./mtlmix "$IMG" "$N" 20 1 "$1" "$2" "mix$rep$1$2$RANDOM")"
  done
done
