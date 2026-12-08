#!/bin/bash
# the split of Ocarina, kept for the quick subset runs: the full chain is started and killed as soon as the translation begins, so that
# <docs>/shaders/<id>.work holds pkg/ and tables/ (the split's output) -- the work folder a stop keeps
WT=${IBNX_ROOT:?set IBNX_ROOT to the iBuilderNX checkout}
A=$WT/target/agent
D=$A/docs
OUT=$D/${1:-split}
rm -rf "$OUT"
cp -f "$A/xlate-pub/dmsh_xlate" "$A/eng/dm/gfx/tools/dmsh_xlate_bin/dmsh_xlate"
export IBUILDER_DOCS_ROOT=$D IBUILDER_ROMFS_SOURCE=1
"$WT/target/release/ibuilder" --nup "$D/games/oot.nup" --out "$OUT" --bundle "$A/eng" \
  --host "$WT/dist/host/host-prebuilt-loadable-ios.dylib" --shaders --shader-chain ce42b3f44d72 --engine "$A/eng" \
  --report "$A/split.report.tsv" -v > "$A/split.stdout" 2> "$A/split.log" &
PID=$!
until grep -q "compiling: [1-9][0-9]*/" "$A/split.log" 2>/dev/null || ! kill -0 $PID 2>/dev/null; do sleep 2; done
kill $PID 2>/dev/null   # SIGTERM: a background job ignores SIGINT
wait $PID
echo "rc=$?"
ls "$OUT/shaders" 2>/dev/null
du -sk "$OUT"
