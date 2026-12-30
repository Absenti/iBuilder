#!/bin/bash
# scripts/test-real-games.sh -- the app's whole build on real games of yours, on the Mac, and what must come out of it.
#
#   scripts/test-real-games.sh <folder of .nsp / .xci> <prod.keys> [title id ...]
#
# Every game of the folder (and of its subfolders) that scripts/real-games.tsv lists is built as the app builds it (extraction, rewrite, shaders, assembly); a file with no base game in it is taken
# for the update of the game it lies beside. For each game:
#   1. every stage ends well;
#   2. the split finds at least the shaders of real-games.tsv, and every one of them is translated;
#   3. the framework is one that iOS 26 loads: dyld reads __objc_imageinfo there before it maps the segments (crates/ibuilder-macho, IMAGE_INFO_SEGMENT).
# The games and the keys are only read. The output (up to twice the size of a game) goes to $REAL_GAMES_OUT and is removed after each game (KEEP=1 keeps it). Not a gate: it needs the games.
#
# Build first:  cargo build --release -p ibuilder-cli --features shader-host-tools
# Environment:  IBUILDER [target/release/ibuilder]   ENGINE, the patched engine tree [target/host-work-next/engine]   HOST_DYLIB [dist/host-next/host-prebuilt-loadable-ios.dylib]
#               REAL_GAMES_OUT [$TMPDIR/ibuilder-real-games]   JOBS [6]
set -uo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DIR="${1:-}"; KEYS="${2:-}"
[ -d "$DIR" ] && [ -f "$KEYS" ] || { sed -n '2,5p' "$0" | sed 's/^# \{0,1\}//' >&2; exit 2; }
shift 2
BIN="${IBUILDER:-$ROOT/target/release/ibuilder}"; ENGINE="${ENGINE:-$ROOT/target/host-work-next/engine}"
HOST="${HOST_DYLIB:-$ROOT/dist/host-next/host-prebuilt-loadable-ios.dylib}"; OUT="${REAL_GAMES_OUT:-${TMPDIR:-/tmp}/ibuilder-real-games}"
for f in "$BIN" "$HOST" "$ENGINE/dm/gfx/nvn/dmsh_chain.h"; do [ -f "$f" ] || { echo "test-real-games.sh: no $f" >&2; exit 2; }; done
CHAIN="$(sed -n 's/.*DMSH_CHAIN "\([0-9a-f]*\)".*/\1/p' "$ENGINE/dm/gfx/nvn/dmsh_chain.h")"
mkdir -p "$OUT"; bad=0; ran=0; seen=" "

# the framework as dyld sees it before mapping: the first __objc_imageinfo of a __DATA* segment, read at its vm address in the file
image_info_in_file() {
  python3 -I - "$1" <<'PY'
import os, struct, sys
size = os.path.getsize(sys.argv[1])
with open(sys.argv[1], 'rb') as f:
    head = f.read(32); ncmds, cmds = struct.unpack_from('<II', head, 16); lc = f.read(cmds)
at = 0
for _ in range(ncmds):
    cmd, n = struct.unpack_from('<II', lc, at)
    if cmd == 0x19 and lc[at + 8:at + 24].startswith(b'__DATA'):
        for k in range(struct.unpack_from('<I', lc, at + 64)[0]):
            s = at + 72 + 80 * k
            if lc[s:s + 16].rstrip(b'\0') == b'__objc_imageinfo':
                addr = struct.unpack_from('<Q', lc, s + 32)[0]
                sys.exit(0 if addr + 8 <= size else f'__objc_imageinfo is looked for at {addr:#x} in a file of {size:#x} bytes: iOS 26 cannot load it')
    at += n
sys.exit('no __objc_imageinfo in a __DATA segment')
PY
}

check() { # <title id> <game file>
  local tid="$1" game="$2" want why upd="" f out log found ok=1
  want="$(awk -F'\t' -v t="$tid" '$1 == t {print $2}' "$ROOT/scripts/real-games.tsv")"; why="$(awk -F'\t' -v t="$tid" '$1 == t {print $3}' "$ROOT/scripts/real-games.tsv")"
  for f in "$(dirname "$game")"/*.nsp "$(dirname "$game")"/*.xci; do
    [ -f "$f" ] && [ "$f" != "$game" ] && "$BIN" titles "$f" --keys "$KEYS" 2>&1 | grep -q "no base CNMT" && upd="$f"
  done
  out="$OUT/$tid"; log="$out.log"; rm -rf "$out"; mkdir -p "$out"
  echo "== $tid  ${why%%:*}${upd:+  + $(basename "$upd")}"
  if ! "$BIN" --nsp "$game" ${upd:+--update "$upd"} --keys "$KEYS" --out "$out" --bundle "$ENGINE" --host "$HOST" --shaders --shader-chain "$CHAIN" --engine "$ENGINE" --shader-jobs "${JOBS:-6}" -v > "$log" 2>&1; then
    echo "   FAIL  the build ($log)"; tail -3 "$log" | cut -c1-200; ok=0
  fi
  found="$(sed -n 's/^shaders \([0-9]*\): ok \([0-9]*\).*/\1 \2/p' "$log" | tail -1)"
  if [ -n "$found" ] && [ "${found% *}" -ge "$want" ] && [ "${found% *}" = "${found#* }" ]; then echo "   ok    ${found% *} shaders, all translated (at least $want wanted)"
  else echo "   FAIL  shaders found and translated: ${found:-none}, at least $want wanted"; ok=0; fi
  if image_info_in_file "$out/DmGameProbe.framework/DmGameProbe"; then echo "   ok    the framework loads on iOS 26"; else echo "   FAIL  the framework"; ok=0; fi
  [ "$ok" = 1 ] || bad=1
  [ "${KEEP:-0}" = 1 ] || rm -rf "$out"
}

while IFS= read -r -d '' g; do
  for tid in $("$BIN" titles "$g" --keys "$KEYS" 2>/dev/null | awk '/^[0-9A-Fa-f]{16} /{print toupper($1)}'); do
    case "$seen" in *" $tid "*) continue ;; esac
    grep -q "^$tid	" "$ROOT/scripts/real-games.tsv" || continue
    [ $# = 0 ] || case " $* " in *" $tid "*) ;; *) continue ;; esac
    seen="$seen$tid "; ran=$((ran + 1)); check "$tid" "$g" < /dev/null
  done
done < <(find "$DIR" \( -iname '*.nsp' -o -iname '*.xci' \) -type f -print0)
[ "$ran" -gt 0 ] || { echo "test-real-games.sh: no game of scripts/real-games.tsv in $DIR" >&2; exit 2; }
[ "$bad" = 0 ] && echo "PASS: $ran game(s)" || echo "FAIL"
exit "$bad"
