#!/bin/bash
# before / after on HALF of Ocarina (every 2nd key of the map and the pixel shaders they pair with: ~60 % of the game), when the disk cannot hold two full runs: the old and the new
# shaderbuild on the split `mk-split.sh` kept, one after the other, their libraries' sha256 (no tables are written with a key list: the images are comparable as they are).
# usage: [OFFSET=0|1] half.sh OLD_SHADERBUILD   (OFFSET 0 and 1 are the two halves of the map: together every shader)
WT=${IBNX_ROOT:?set IBNX_ROOT to the iBuilderNX checkout}
A=$WT/target/agent
OLD=${1:?old shaderbuild}
S=$WT/tools/shaders-ocarina/subset.sh
export STEP=2
export OFFSET=${OFFSET:-0}
for v in old new; do
  if [ $v = old ]; then export SB=$OLD; else export SB=$WT/target/release/shaderbuild; fi
  bash $S half$OFFSET-$v > /dev/null 2>&1
  P=$A/runs/half$OFFSET-$v
  { echo "== $v: load $(cat $P/load.before | cut -d' ' -f1) -> $(cat $P/load.after | cut -d' ' -f1)"
    grep -E "^REPORT|^shader order|shader cache: hit| real " $P/log | cut -c1-420
    shasum -a 256 $P/out/b-*.img | cut -c1-64; } > $P/summary.txt
  rm -rf $P/out
done
cat $A/runs/half$OFFSET-old/summary.txt $A/runs/half$OFFSET-new/summary.txt > $A/runs/half$OFFSET.txt
echo done >> $A/runs/half$OFFSET.txt
