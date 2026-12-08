#!/bin/bash
# tools/prepare/run-proof.sh <prep_proof> <source pack dir> <title id> <chain> <libraries to salt, 0 = all mains> <cap> <workers> <out dir>: the proof of « Préparer les shaders » on one game
# (docs/SHADERS-PREPARE.md). <source pack dir>: the game's pack as the app lays it out (b-<chain>.img, shader_map.tsv, and pso_manifest.tsv / shader_seen.tsv when it has them).
# Metal's compile cache is shared by every process of the user on this Mac, so the proof runs on SALTED copies of the library (tools/prepare/mkpack.py: loose files with a first line the
# image does not have, read before the image's bytes by the host and by the plan): sources nobody has compiled, one salt for the preparation and the play that follows it (pack A), another
# for the "before" (pack B). Nothing of the shared cache is deleted.
#   1. the PREPARATION of pack A, cold (the Rust core + the app's Swift compile)
#   2. the host's play-time path on the libraries it covered, after the preparation (pack A)                  -> "after": every library should be a cache hit
#   3. the preparation again at once: rows trusted, nothing compiled; then with its rows forgotten: the compiles are all hits ("déjà dans le cache")
#   4. the same play-time path on pack B, never prepared (cold)                                                -> "before"
set -u
P=${1:?prep_proof}; SRC=${2:?source pack}; TID=${3:?title id}; CHAIN=${4:?chain}; SALTN=${5:?libraries to salt}; CAP=${6:?cap}; WK=${7:?workers}; O=${8:?out dir}
HERE="$(cd "$(dirname "$0")" && pwd)"
mkdir -p "$O"; O="$(cd "$O" && pwd)"
say() { printf '\033[1m%s\033[0m\n' "$*"; }
S1="$(date +%s)-a-$RANDOM"; S2="$(date +%s)-b-$RANDOM"; S3="$(date +%s)-c-$RANDOM"
EXTRA=(); for t in shader_map.tsv pso_manifest.tsv shader_seen.tsv; do [ -f "$SRC/$t" ] && EXTRA+=("$SRC/$t"); done
for side in A B C; do
  D="$O/docs$side"; rm -rf "$D"; mkdir -p "$D/shaders/$TID" "$D/games/$TID"
  salt="$S1"; [ $side = B ] && salt="$S2"; [ $side = C ] && salt="$S3"
  cp -c "$SRC/b-$CHAIN.img" "$D/shaders/$TID/b-$CHAIN.img" 2>/dev/null || cp "$SRC/b-$CHAIN.img" "$D/shaders/$TID/b-$CHAIN.img"
  python3 -I "$HERE/mkpack.py" "$SRC/b-$CHAIN.img" "$D/shaders/$TID" "$CHAIN" "$salt" "$SALTN" "${EXTRA[@]}"
done
A="$O/docsA"; B="$O/docsB"; C="$O/docsC"
echo "load: $(uptime | sed 's/.*load averages: //')" | tee "$O/load.txt"
say "1. preparation of pack A, cold (cap $CAP, $WK workers, utility QoS)"
"$P" prepare "$A" "$A/shaders" "$TID" "$CHAIN" "$CAP" "$WK" 1 "$O/s-rows.tsv" > "$O/1-prepare-cold.log" 2>&1; grep -E "^plan|^end|S rows|^  log" "$O/1-prepare-cold.log" | cut -c1-420
N=$(wc -l < "$O/s-rows.tsv" | tr -d ' ')
say "2. the host's compile path (src_compile, library by library) on the $N libraries it covered, pack A, right after the preparation: the 'after'"
"$P" lib "$A/shaders/$TID" "$O/s-rows.tsv" "$WK" > "$O/2-lib-after.log" 2>&1; grep -E "^lib|FAIL" "$O/2-lib-after.log" | head -5 | cut -c1-400
say "2b. the same libraries through the host's own prepare step (warm_start -> warm_task -> shader_load), pack A"
"$P" play "$A/shaders/$TID" "$O/s-rows.tsv" "$WK" > "$O/2b-play-after.log" 2>&1; grep -E "^play|FAIL" "$O/2b-play-after.log" | head -5 | cut -c1-400
say "3a. preparation of pack A again, rows kept: nothing compiled"
"$P" prepare "$A" "$A/shaders" "$TID" "$CHAIN" "$CAP" "$WK" 1 "$O/s-rows-2.tsv" > "$O/3a-prepare-resume.log" 2>&1; grep -E "^end|^  log" "$O/3a-prepare-resume.log" | cut -c1-300
say "3b. rows forgotten (the app's « Refaire »): the compiles are served by Metal's cache"
rm -f "$A/games/$TID/prepare.tsv"
"$P" prepare "$A" "$A/shaders" "$TID" "$CHAIN" "$CAP" "$WK" 1 "$O/s-rows-3.tsv" > "$O/3b-prepare-redo.log" 2>&1; grep -E "^end|^  log" "$O/3b-prepare-redo.log" | cut -c1-300
say "4. the same two paths on packs B and C, never prepared (cold, a salt of their own each): the 'before'"
"$P" lib "$B/shaders/$TID" "$O/s-rows.tsv" "$WK" > "$O/4-lib-before.log" 2>&1; grep -E "^lib|FAIL" "$O/4-lib-before.log" | head -5 | cut -c1-400
"$P" play "$C/shaders/$TID" "$O/s-rows.tsv" "$WK" > "$O/4b-play-before.log" 2>&1; grep -E "^play|FAIL" "$O/4b-play-before.log" | head -5 | cut -c1-400
echo "load: $(uptime | sed 's/.*load averages: //')" | tee -a "$O/load.txt"
