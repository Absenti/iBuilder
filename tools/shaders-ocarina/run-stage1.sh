#!/bin/bash
# task 0: stage 1 of Ocarina with DirectArchive asked for (IBUILDER_ROMFS_SOURCE=1), the chain without shaders
WT=${IBNX_ROOT:?set IBNX_ROOT to the iBuilderNX checkout}
A=$WT/target/agent
D=$A/docs
OUT=$D/${1:-s1}
rm -rf "$OUT"
export IBUILDER_DOCS_ROOT=$D IBUILDER_ROMFS_SOURCE=1
uptime > "$A/s1.uptime"
/usr/bin/time -l "$WT/target/release/ibuilder" --nup "$D/games/oot.nup" --out "$OUT" --bundle "$A/eng" \
  --host "$WT/dist/host/host-prebuilt-loadable-ios.dylib" --report "$A/s1.report.tsv" -v > "$A/s1.stdout" 2> "$A/s1.time"
echo "rc=$?"
grep -E "real|maximum resident|peak memory" "$A/s1.time"
du -sk "$OUT" ; ls -la "$OUT/extract" 2>/dev/null | head -30
df -h / | tail -1
