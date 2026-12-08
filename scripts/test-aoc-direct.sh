#!/usr/bin/env bash
# test-aoc-direct.sh -- DLC (add-on content) through the PATCHED HOST's own services, DirectArchive images (docs/DLC.md).
#
#   scripts/test-aoc-direct.sh                                         synthetic SuperXCI only (three DLC, one ticket each)
#   scripts/test-aoc-direct.sh <docs root> <prod.keys> <case>...        plus real containers, read only
#       <case> = <container>=<DLC title id>:<index>[,<DLC title id>:<index>...]   (container relative to <docs root>)
#
# For each container: `romfs-direct write-aoc` writes <index>.img + <index>.img.src (DMROMFS2 + DMSRC002, a few KiB), `write-aoc --full` + `manifest-dm` give the expected
# SHA-256 of every file (an independent route: the full DMROMFS1 image), then contracts/tests/aoc_direct_test.c does what the guest does through the host's own
# functions (hle_fs.c, hle_misc.c compiled as the host compiles them): nn::aoc::CountAddOnContent / ListAddOnContent, nn::fs::QueryMountAddOnContentCacheSize /
# MountAddOnContent / GetFileSize / ReadFile through the app's seam (ibuilder_hyper_fs_ops).  Containers are only read; images go under target/aoc-direct-test/.
#
# ENGINE_TREE: the patched engine tree (default target/host-work-next/engine, what scripts/build-host.sh leaves: engine-patches-next/ applied, 0539 and 0550 included).
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
E="${ENGINE_TREE:-$ROOT/target/host-work-next/engine}"
[ -f "$E/dm/host/hyper_fs_seam.h" ] || { echo "test-aoc-direct.sh: no host tree with engine-patches/0550 at $E (run scripts/build-host.sh first, or set ENGINE_TREE)" >&2; exit 2; }
G="${AOC_TEST_GAME:-010015100B514000}"
[ -f "$E/dm/host/gen/$G/game_profile.h" ] || { echo "test-aoc-direct.sh: no generated game profile $G in $E/dm/host/gen (AOC_TEST_GAME names one)" >&2; exit 2; }
OUT="$ROOT/target/aoc-direct-test"
mkdir -p "$OUT"
( cd "$ROOT" && cargo build --release -q -p ibuilder-ffi --lib && cargo build --release -q -p ibuilder-nup --bin romfs-direct )
clang -std=gnu11 -O1 -Wall -Wno-unused-function -Wno-deprecated-declarations \
  -I"$E" -I"$E/dm/host" -I"$E/dm/host/gen/$G" -I"$E/dm/games/$G" -I"$ROOT/crates/ibuilder-ffi/include" \
  -o "$OUT/aoc_direct_test" "$ROOT/contracts/tests/aoc_direct_test.c" "$ROOT/contracts/tests/aoc_direct_misc.c" \
  "$E/dm/host/tests/t_fs_stub.c" "$E/dm/host/hle_bigstack.c" "$E/dm/host/save_sync.c" "$E/dm/host/hle_account_users.c" "$E/dm/host/hle_profile.c" \
  "$ROOT/target/release/libibuilder_ffi.a" -framework CoreFoundation -framework Security -lc -lm
RD="$ROOT/target/release/romfs-direct"

run_case() {   # docs root, keys, container (relative), "<tid>:<index>,...", tag
  local docs=$1 keys=$2 c=$3 specs=$4 tag=$5
  local d="$OUT/$tag" idx=()
  rm -rf "$d"; mkdir -p "$d/aoc" "$d/manifest"
  echo "== $tag: $c"
  IFS=',' read -r -a list <<< "$specs"
  for s in "${list[@]}"; do
    local tid="${s%%:*}" i="${s##*:}"
    "$RD" write-aoc "$docs" "$c" "$tid" "$keys" "$d/aoc/$i.img" > "$d/write-$i.log"
    "$RD" write-aoc "$docs" "$c" "$tid" "$keys" "$d/full-$i.img" --full > /dev/null
    "$RD" manifest-dm "$d/full-$i.img" > "$d/manifest/$i.tsv"
    rm -f "$d/full-$i.img"
    echo "   index $i ($tid): $(wc -l < "$d/manifest/$i.tsv" | tr -d ' ') files, descriptor $(stat -f %z "$d/aoc/$i.img") + $(stat -f %z "$d/aoc/$i.img.src") bytes"
    idx+=("$i")
  done
  "$OUT/aoc_direct_test" "$docs" "$keys" "$d/aoc" "$d/manifest" "${idx[@]}"
}

# the synthetic container: three add-on contents of one application, two ticketed (each with its own title key), one PublicData like MK8D's
S="$OUT/synth-src"; rm -rf "$S"
"$RD" synth-aoc "$S" > "$S.log" && cat "$S.log"
run_case "$S/Documents" "$S/prod.keys" games/super.xci "$(cat "$S/specs")" synth

if [ $# -ge 3 ]; then
  docs=$1 keys=$2; shift 2
  for spec in "$@"; do
    c="${spec%%=*}" specs="${spec#*=}"
    run_case "$docs" "$keys" "$c" "$specs" "$(basename "$c" | tr -c 'A-Za-z0-9._\n-' _)"
  done
fi
echo "aoc direct test: OK"
