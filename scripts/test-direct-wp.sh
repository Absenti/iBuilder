#!/usr/bin/env bash
# test-direct-wp.sh -- DirectArchive's guest copy against the engine's REAL write tracker (contracts/tests/t_direct_wp.c).
#
#   scripts/test-direct-wp.sh                 RUNS x 500 ms, then SOAK_RUNS x 10 s, then the slow-fault run
#   RUNS=20 SOAK_RUNS=20 scripts/test-direct-wp.sh
#   MUTANTS=1 scripts/test-direct-wp.sh       also: each mutation must FAIL (stamp-after-protect, guest-pc-only, copy-under-lock)
#   SEED=<n>                                  the same seed for every run (default: a new one each run)
#
# It compiles contracts/tests/t_direct_wp.c with <host tree>/dm/gfx/nvn/nvn_dirty.c (#included: the tracker's statics are
# inspected), <host tree>/dm/host/crash.c (the fault handler the host installs) and <host tree>/dm/host/romfs_image.h (0550's
# seam branch of romfs_image_src_pread, hle_fs.c's ReadFile path) -- ENGINE_TREE, default target/host-work/engine, the tree
# scripts/build-host.sh patched -- and links target/release/libibuilder_ffi.a (ibuilder_hyper_fs_ops).  The container is the
# synthetic one of `romfs-direct synth` (LZ4-stored, 700 000-byte /a/big.bin); its full extraction is the oracle.  No game.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ENG="${ENGINE_TREE:-$ROOT/target/host-work/engine}"
[ -f "$ENG/dm/host/hyper_fs_seam.h" ] && [ -f "$ENG/dm/gfx/nvn/nvn_dirty.c" ] || { echo "test-direct-wp.sh: no host tree with engine-patches/0550 at $ENG (run scripts/build-host.sh first, or set ENGINE_TREE)" >&2; exit 2; }
GAME_H="$(ls -d "$ENG"/dm/host/gen/*/game_profile.h 2>/dev/null | head -1)"
[ -n "$GAME_H" ] || { echo "test-direct-wp.sh: no generated game_profile.h under $ENG/dm/host/gen (dm.h includes it)" >&2; exit 2; }
OUT="$ROOT/target/direct-wp-test"
mkdir -p "$OUT"
( cd "$ROOT" && cargo build --release -q -p ibuilder-ffi --lib && cargo build --release -q -p ibuilder-nup --bin romfs-direct )
LIB="$ROOT/target/release/libibuilder_ffi.a"
CF=(-std=gnu11 -O1 -g -Wall -Wextra -Werror -Wno-unused-function -Wno-unused-parameter -Wno-sign-compare -Wno-missing-field-initializers
    -I"$ENG" -I"$ENG/dm/gfx/nvn/include" -I"$(dirname "$GAME_H")" -I"$ROOT/crates/ibuilder-ffi/include")
clang "${CF[@]}" -c "$ENG/dm/host/crash.c" -o "$OUT/crash.o"
clang "${CF[@]}" "$ROOT/contracts/tests/t_direct_wp.c" "$OUT/crash.o" "$LIB" -framework CoreFoundation -lc -lm -o "$OUT/t_direct_wp"

rm -f "$OUT"/*.log
S="$OUT/synth"; rm -rf "$S"
"$ROOT/target/release/romfs-direct" synth "$S" > /dev/null
BIN="$OUT/t_direct_wp"

one() {   # <tag> <duration ms> [env...] -- runs once, prints the verdict lines, names the fault sites; returns the test's status
  local tag=$1 dur=$2; shift 2
  local log="$OUT/$tag.log" rc=0
  env "$@" IBUILDER_DOCS_ROOT="$S/Documents" "$BIN" games/synth.nsp "$S/RomFS.img" "$S/prod.keys" "$S/RomFS.full.img" "$dur" ${SEED:+"$SEED"} > "$log" 2>&1 || rc=$?
  local atos_line; atos_line="$(grep '^  ATOS ' "$log" || true)"
  if [ -n "$atos_line" ] && [ "$(echo "$atos_line" | wc -w)" -gt 6 ]; then
    local load seam lrs; load="$(echo "$atos_line" | awk '{print $3}')"; seam="$(echo "$atos_line" | awk '{print $5}')"; lrs="$(echo "$atos_line" | awk '{for (i = 7; i <= NF; i++) printf "%s ", $i}')"
    # shellcheck disable=SC2086
    echo "  fault callers (atos): $(atos -o "$BIN" -l "$load" $lrs 2>/dev/null | sed 's/ (in t_direct_wp)//; s/ +.*//' | sort | uniq -c | awk '{printf "%s x%s; ", $2, $1}')seam entry: $(atos -o "$BIN" -l "$load" "$seam" 2>/dev/null | sed 's/ (in t_direct_wp)//')" >> "$log"
  fi
  return $rc
}

RUNS="${RUNS:-20}" SOAK_RUNS="${SOAK_RUNS:-1}"
pass=0
for ((i = 1; i <= RUNS; i++)); do
  if one "run-$i" 500; then pass=$((pass + 1)); else echo "FAIL: 500 ms run $i (log $OUT/run-$i.log):" >&2; cat "$OUT/run-$i.log" >&2; exit 1; fi
done
if [ "$RUNS" -gt 0 ]; then echo "500 ms: $pass/$RUNS passed; the last one:"; grep -v '^  ATOS ' "$OUT/run-$RUNS.log" | grep -v '^\[DirectArchive\]'; fi
spass=0
for ((i = 1; i <= SOAK_RUNS; i++)); do
  if one "soak-$i" 10000; then spass=$((spass + 1)); else echo "FAIL: 10 s soak $i (log $OUT/soak-$i.log):" >&2; cat "$OUT/soak-$i.log" >&2; exit 1; fi
done
if [ "$SOAK_RUNS" -gt 0 ]; then echo "10 s soak: $spass/$SOAK_RUNS passed; the last one:"; grep -v '^  ATOS ' "$OUT/soak-$SOAK_RUNS.log" | grep -v '^\[DirectArchive\]'; fi
# the faulting copy holds no lock another reader of the mount needs: from inside the handler, another thread reads through the same mount
if one probe 1000 T_DIRECT_WP_PROBE=1; then echo "probes from inside the handler:"; grep -E 'probes|faults on the buffer|fault callers' "$OUT/probe.log"
else echo "FAIL: probe run (log $OUT/probe.log):" >&2; cat "$OUT/probe.log" >&2; exit 1; fi

if [ "${MUTANTS:-0}" = 1 ]; then
  # each mutation must be caught: a FAILED verdict or a crash, never "all passed"
  for m in "stamp-after-protect:0" "stamp-after-protect:20" "guest-pc-only:0" "copy-under-lock:0"; do
    name="${m%%:*}" gap="${m#*:}" tag="mutant-${m%%:*}-gap$gap" caught=0
    for k in 1 2 3; do
      rc=0; one "$tag-$k" 500 T_DIRECT_WP_MUTATE="$name" T_DIRECT_WP_GAP_US="$gap" T_DIRECT_WP_PROBE="$([ "$name" = copy-under-lock ] && echo 1 || echo 0)" || rc=$?
      # caught = the test's own verdict or the host's crash report; any other failure (a setup error) is not a catch
      if [ $rc -ne 0 ]; then
        grep -qE '^t_direct_wp: FAILED|^\[dm\] CRASH' "$OUT/$tag-$k.log" || { echo "FAIL: mutant $name: exit $rc without a verdict (log $OUT/$tag-$k.log)" >&2; cat "$OUT/$tag-$k.log" >&2; exit 1; }
        caught=$k; break
      fi
    done
    if [ $caught -gt 0 ]; then
      echo "mutant $name (gap $gap us): caught on try $caught, exit $rc:"; grep -E 'FAIL|INVARIANT|CRASH|t_direct_wp:' "$OUT/$tag-$caught.log" | head -8 | sed 's/^/    /'
    else echo "FAIL: mutant $name (gap $gap us) passed 3 times: the test does not see it" >&2; exit 1; fi
  done
fi
echo "direct wp: OK"
