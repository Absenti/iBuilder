#!/bin/bash
# before / after of the build driver on the subset, interleaved (the machine is shared: only runs made in the same minutes compare): ab.sh OLD_SHADERBUILD N [subset.sh options...]
# OLD_SHADERBUILD: a shaderbuild binary of the code before (built from `git archive` of the earlier commit); the new one is target/release/shaderbuild.
WT=${IBNX_ROOT:?set IBNX_ROOT to the iBuilderNX checkout}
A=$WT/target/agent
OLD=${1:?old shaderbuild}; N=${2:-3}; shift 2
S=$WT/tools/shaders-ocarina/subset.sh
for i in $(seq 1 "$N"); do
  for v in old new; do
    if [ $v = old ]; then export SB=$OLD; else export SB=$WT/target/release/shaderbuild; fi
    IBUILDER_SHADER_PRIORITY=${PRIO:-1} bash $S ab-$v-$i "$@" > /dev/null 2>&1
    printf '%s %s load %s -> %s | ' $v $i "$(cat $A/runs/ab-$v-$i/load.before | cut -d' ' -f1)" "$(cat $A/runs/ab-$v-$i/load.after | cut -d' ' -f1)"
    grep -E " real " $A/runs/ab-$v-$i/log | awk '{printf "wall %s s, user %s s, sys %s s | ", $1, $3, $5}'
    shasum -a 256 $A/runs/ab-$v-$i/out/b-*.img | cut -c1-16
    rm -rf $A/runs/ab-$v-$i/out
  done
done
