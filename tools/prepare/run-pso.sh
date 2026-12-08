#!/bin/bash
# tools/prepare/run-pso.sh <prep_proof> <pack dir (docsA/shaders/<id> of a run-proof.sh run: library image + loose salted mains + shader_map.tsv)> <pso_manifest.tsv> <rows> <threads> <out dir>
# The pipeline half of the evidence for « Préparer les shaders » (docs/SHADERS-PREPARE.md): pipelines are not prepared by the app, the engine builds them while the game runs (its prewarm, 0412 / 0415 /
# 0545) and keeps them in 0414's MTLBinaryArchive and in Metal's cache. This runs the host's own prepare step on <rows> render-pipeline rows of the seed list (those whose libraries the pack has),
# through the MTLDevice as on iOS (DM_PSO_MTL4=0), in three processes:
#   0. the libraries first (the S rows of those pipelines), so that what follows times pipelines;
#   1. the pipelines with an empty archive folder: built, offered to the archive, written at the end;
#   2. a new process, the same rows, the same archive folder: taken from the archive;
#   3. a new process with no archive: only Metal's own cache.
set -u
P=${1:?prep_proof}; PACK=${2:?pack dir}; MAN=${3:?manifest}; N=${4:?rows}; WK=${5:?threads}; O=${6:?out dir}
HERE="$(cd "$(dirname "$0")" && pwd)"
mkdir -p "$O"; O="$(cd "$O" && pwd)"
say() { printf '\033[1m%s\033[0m\n' "$*"; }
IMG=$(ls "$PACK"/b-*.img | head -1)
python3 "$HERE/rows.py" "$IMG" "$MAN" "$N" "$PACK/b-$(basename "$IMG" .img | sed 's/^b-//')" > "$O/r-rows.tsv"
echo "$(wc -l < "$O/r-rows.tsv" | tr -d ' ') render-pipeline rows whose libraries the pack has"
python3 - "$O/r-rows.tsv" > "$O/s-rows.tsv" <<'EOF'
import sys
seen = set()
for line in open(sys.argv[1]):
    c = line.rstrip('\n').split('\t')
    raw = bytes.fromhex(c[1])
    for a in (0, 24):
        n = raw[a:a + 24].split(b'\0')[0].decode()
        if n and n not in seen:
            seen.add(n); print('S\t%s\t0' % n)
EOF
say "0. the libraries of those pipelines ($(wc -l < "$O/s-rows.tsv" | tr -d ' ')), compiled first"
"$P" play "$PACK" "$O/s-rows.tsv" "$WK" > "$O/0-libs.log" 2>&1; grep -E "^play" "$O/0-libs.log" | cut -c1-300
rm -rf "$O/arch"; mkdir -p "$O/arch"
say "1. the pipelines, empty archive folder"
"$P" pso "$PACK" "$O/r-rows.tsv" "$WK" "$O/arch" > "$O/1-pso-cold.log" 2>&1; grep -E "^pso|binary archive|written" "$O/1-pso-cold.log" | cut -c1-360
say "2. a new process, the same rows, the same archive folder"
"$P" pso "$PACK" "$O/r-rows.tsv" "$WK" "$O/arch" > "$O/2-pso-archive.log" 2>&1; grep -E "^pso|binary archive|written" "$O/2-pso-archive.log" | cut -c1-360
say "3. a new process, no archive: Metal's own cache only"
"$P" pso "$PACK" "$O/r-rows.tsv" "$WK" off > "$O/3-pso-nocache.log" 2>&1; grep -E "^pso" "$O/3-pso-nocache.log" | cut -c1-360
