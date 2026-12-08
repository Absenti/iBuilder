#!/bin/bash
# the kept cache over the subset: cold, warm (first level), warm with a "changed finishing code" (second level), and a plain reader of the packed cache; the image hash of each.
# usage: seq.sh PREFIX     (runs PREFIX-cold, PREFIX-warm, PREFIX-code, PREFIX-plain in a fresh cache folder; see subset.sh for STEP and JOBS)
WT=${IBNX_ROOT:?set IBNX_ROOT to the iBuilderNX checkout}
A=$WT/target/agent
P=${1:?prefix}
export CAS=$A/runs/cas-$P
rm -rf "$CAS"
S=$WT/tools/shaders-ocarina/subset.sh
bash $S $P-cold --cache-keep 1 --tool-memo 1 > /dev/null 2>&1
bash $S $P-warm --cache-keep 1 --tool-memo 1 > /dev/null 2>&1
bash $S $P-code --cache-keep 1 --tool-memo 1 --finisher-salt "$P-changed" > /dev/null 2>&1
bash $S $P-plain > /dev/null 2>&1
for n in cold warm code plain; do
  echo "== $P-$n"
  grep -E "^REPORT|^CACHE|shader cache: (hit|[0-9]+ entries)| real " "$A/runs/$P-$n/log" | cut -c1-250
  shasum -a 256 "$A"/runs/$P-$n/out/b-*.img | cut -c1-24
  rm -rf "$A/runs/$P-$n/out"
done
du -sh "$CAS"
