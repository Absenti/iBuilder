#!/bin/bash
# task 1: the whole chain of Ocarina with stage 3 (DirectArchive image, the Mac's native tools: the translator built from the 0536 sources, the pinned SPIRV-Cross)
# usage: run-full.sh NAME [ibuilder options...]   (env: IBUILDER_BIN = the ibuilder binary, default target/release/ibuilder; a second run of the same NAME reuses its folder: the kept cache and split)
WT=${IBNX_ROOT:?set IBNX_ROOT to the iBuilderNX checkout}
A=$WT/target/agent
D=$A/docs
NAME=${1:?name}; shift
OUT=$D/$NAME
cp -f "$A/xlate-pub/dmsh_xlate" "$A/eng/dm/gfx/tools/dmsh_xlate_bin/dmsh_xlate"
export IBUILDER_DOCS_ROOT=$D IBUILDER_ROMFS_SOURCE=1
uptime > "$A/$NAME.uptime.before"
df -h / | tail -1
/usr/bin/time -l "${IBUILDER_BIN:-$WT/target/release/ibuilder}" --nup "$D/games/oot.nup" --out "$OUT" --bundle "$A/eng" \
  --host "$WT/dist/host/host-prebuilt-loadable-ios.dylib" --shaders --shader-chain ce42b3f44d72 --engine "$A/eng" \
  --report "$A/$NAME.report.tsv" -v "$@" > "$A/$NAME.stdout" 2> "$A/$NAME.time"
echo "rc=$?"
uptime > "$A/$NAME.uptime.after"
cat "$A/$NAME.uptime.before" "$A/$NAME.uptime.after"
grep -E "real|maximum resident|peak memory" "$A/$NAME.time"
cat "$A/$NAME.stdout" | tail -20
du -sk "$OUT" "$OUT"/shaders "$OUT"/shadercache 2>/dev/null
df -h / | tail -1
