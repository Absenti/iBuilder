#!/usr/bin/env bash
# scripts/test-build-scripts.sh -- self-test of what decides whether a prebuilt or pinned input is accepted, on made-up files (no Xcode, no engine, no network):
#   * the shader bridge's stamp (scripts/lib-bridge-stamp.sh): same sources, same stamp, whatever folder the checkout is in; another source, another stamp;
#   * scripts/make-engine-inputs.sh -> scripts/fetch-engine-inputs.sh in another checkout: the host manifest and the stamp arrive, and an archive without them, or of other sources, is refused and
#     installs nothing;
#   * the pins of scripts/build-app.sh: a difference is a warning, on GitHub too, and fatal only with PIN_STRICT=1.
#   exit 0 every case behaves; 1 a case failed
set -u
HERE="$(cd "$(dirname "$0")" && pwd)"
W="$(mktemp -d "${TMPDIR:-/tmp}/test-build-scripts.XXXXXX")" || exit 1
trap 'rm -rf "$W"' EXIT
BAD=0
ok()  { echo "ok    $*"; }
bad() { echo "FAIL  $*"; BAD=$((BAD + 1)); }
CHAIN=0123456789ab

checkout() {   # <folder>: a made-up checkout with the real scripts
  mkdir -p "$1/scripts" "$1/shader-bridge/src" "$1/sidestore"
  cp "$HERE/make-engine-inputs.sh" "$HERE/fetch-engine-inputs.sh" "$HERE/lib-bridge-stamp.sh" "$HERE/scrub-build-paths.py" "$HERE/build-shader-bridge.sh" "$1/scripts/"
  echo "$CHAIN" > "$1/scripts/rust-shader-chain.txt"
  echo "<Project/>" > "$1/shader-bridge/RyujinxShaderBridge.csproj"
  echo "class A {}" > "$1/shader-bridge/src/A.cs"
}
A="$W/one/repo"; B="$W/another place/repo"
checkout "$A"; checkout "$B"
T="$A/target/host-work-next/engine"
mkdir -p "$T/dm/games/g" "$T/dm/host" "$T/dm/gfx/nvn" "$T/dm/gfx/vk" "$T/dm/gfx/tools/dmsh_xlate" "$A/dist/host-next" "$A/dist/font" "$A/dist/frameworks/device/RyujinxShaderBridge.framework"
echo x > "$T/dm/games/g/game.tsv"
echo "#define DMSH_CHAIN \"$CHAIN\"" > "$T/dm/gfx/nvn/dmsh_chain.h"; echo "int x;" > "$T/dm/gfx/nvn/x.c"
echo "class P {}" > "$T/dm/gfx/tools/dmsh_xlate/Program.cs"
echo "$CHAIN" > "$A/dist/host-next/host-prebuilt-loadable-ios.dylib"
echo f > "$A/dist/font/f.ttf"
echo bridge > "$A/dist/frameworks/device/RyujinxShaderBridge.framework/RyujinxShaderBridge"
HM="$A/dist/host-next/HOST-MANIFEST.txt"; ST="$A/dist/frameworks/device/.bridge-stamp"
{ echo "  engine-patches/0412-x.patch  aaaa  5 files"; echo "  paches/0007-y.patch  bbbb  (re-cut, /Users/somebody/repo/host)"
  echo "  device host $(shasum -a 256 < "$A/dist/host-next/host-prebuilt-loadable-ios.dylib" | cut -d' ' -f1)"; } > "$HM"

# 1. the stamp
. "$HERE/lib-bridge-stamp.sh"
s1="$(bridge_stamp "$A" "$T" 1)"; s2="$(bridge_stamp "$B" "$T" 1)"
[ -n "$s1" ] && [ "$s1" = "$s2" ] && ok "same sources in two folders: same stamp" || bad "the stamp depends on the folder: '$s1' / '$s2'"
case "$s1" in "engine_next=1 chain=$CHAIN src="*) ok "the stamp names the engine and its chain" ;; *) bad "unexpected stamp '$s1'" ;; esac
for f in "$B/shader-bridge/src/A.cs" "$B/shader-bridge/RyujinxShaderBridge.csproj" "$B/scripts/build-shader-bridge.sh"; do
  cp "$f" "$W/kept"; echo "// changed" >> "$f"
  [ "$(bridge_stamp "$B" "$T" 1)" != "$s1" ] && ok "another $(basename "$f"): another stamp" || bad "a change of $(basename "$f") is not seen"
  cp "$W/kept" "$f"
done
[ "$(bridge_stamp "$B" "$W" 1)" != "$s1" ] && ok "another translator (Program.cs): another stamp" || bad "a missing Program.cs is not seen"

# 2. make -> fetch
make_in() { bash "$A/scripts/make-engine-inputs.sh" "$W/out" > "$W/log" 2>&1; }
make_in && bad "an archive was made from a bridge without a stamp" || ok "make-engine-inputs.sh refuses a bridge without a stamp"
echo "$s1" > "$ST"
mv "$HM" "$W/hm"; make_in && bad "an archive was made without HOST-MANIFEST.txt" || ok "make-engine-inputs.sh refuses a host without its manifest"; mv "$W/hm" "$HM"
cp "$HM" "$W/hm"
printf '  device\thost-prebuilt-loadable-ios.dylib\t13\t%s\tpresent in dist/host-next, NOT built by this run\n' "$(shasum -a 256 < "$A/dist/host-next/host-prebuilt-loadable-ios.dylib" | cut -d' ' -f1)" > "$HM"
make_in && bad "an archive was made from a host marked NOT built by this run" || ok "make-engine-inputs.sh refuses a host marked NOT built by this run"
mv "$W/hm" "$HM"
rm -rf "$W/out"
make_in && ok "make-engine-inputs.sh makes the archive" || { bad "make-engine-inputs.sh failed:"; cat "$W/log"; }
AR="$(ls "$W/out"/*.tar.gz 2>/dev/null | head -1)"
fetch() {   # <archive>: into checkout B, from scratch
  rm -rf "$B/dist"
  printf 'ENGINE_INPUTS_TAG=t\nENGINE_INPUTS_FILE=%s\nENGINE_INPUTS_SHA256=%s\n' "$(basename "$1")" "$(shasum -a 256 "$1" | cut -d' ' -f1)" > "$B/sidestore/engine-inputs.env"
  bash "$B/scripts/fetch-engine-inputs.sh" "$1" > "$W/log" 2>&1
}
if fetch "$AR"; then ok "fetch-engine-inputs.sh installs it in another checkout"; else bad "fetch-engine-inputs.sh failed:"; cat "$W/log"; fi
[ "$(cat "$B/dist/frameworks/device/.bridge-stamp" 2>/dev/null)" = "$(bridge_stamp "$B" "$B/target/engine-inputs/engine" 1)" ] && ok "package-ipa.sh will find the bridge up to date there" || bad "the installed stamp is not the one package-ipa.sh expects"
grep -qF "  engine-patches/0412-x.patch  aaaa" "$B/dist/host-next/HOST-MANIFEST.txt" 2>/dev/null && ok "the host's patch list is installed" || bad "no usable HOST-MANIFEST.txt installed"
grep -q '/Users/' "$B/dist/host-next/HOST-MANIFEST.txt" 2>/dev/null && bad "the shipped manifest holds a home folder" || ok "the shipped manifest holds no home folder"

repack() {   # <file to drop>: the archive as an older make-engine-inputs.sh made it
  rm -rf "$W/x"; mkdir "$W/x"; tar -xzf "$AR" -C "$W/x"; rm "$W/x/engine-inputs/$1"
  grep -vF "  $1" "$W/x/engine-inputs/MANIFEST.txt" > "$W/m"; cp "$W/m" "$W/x/engine-inputs/MANIFEST.txt"
  (cd "$W/x" && tar -czf "$W/old.tar.gz" engine-inputs)
}
refused() {   # <what> <word of the reason>
  if fetch "$W/old.tar.gz"; then bad "$1 was accepted"
  elif ! grep -q "$2" "$W/log"; then bad "$1: refused for another reason:"; cat "$W/log"
  elif [ -e "$B/dist/frameworks/device" ]; then bad "$1 was refused but left files in dist/"
  else ok "$1 is refused, nothing installed"; fi
}
repack frameworks/device/.bridge-stamp; refused "an archive without the bridge's stamp" 'no .bridge-stamp'
repack host/HOST-MANIFEST.txt; refused "an archive without the host's manifest" 'no host/HOST-MANIFEST.txt'
cp "$AR" "$W/old.tar.gz"; echo "// newer" >> "$B/shader-bridge/src/A.cs"; refused "a bridge of other sources" 'other sources'

# 3. the pins of build-app.sh, as the script defines them
awk '/^pin_state\(\)/ { on = 1 } on { print } /^note_input\(\)/ { last = 1 } last && /^}/ { exit }' "$HERE/build-app.sh" > "$W/pins.sh"
grep -q '^note_input()' "$W/pins.sh" || bad "note_input not found in build-app.sh"
mkdir -p "$W/p/app"; printf 'lib\t-\t1\tabc\n' > "$W/p/app/inputs.tsv"; echo other > "$W/p/lib"
pins() {   # [VAR=value ...]: note_input on a file that differs from its pin, under set -e as build-app.sh runs
  env -u CI -u PIN_STRICT "$@" ROOT="$W/p" INPUTS="$W/p/inputs.txt" bash -c '
    set -euo pipefail; die() { echo "die: $*" >&2; exit 1; }
    stat() { if [ "$2" = %z ]; then echo 6; else echo 2026-01-01T00:00:00; fi; }   # BSD stat, for a run on Linux
    . "$1"; note_input lib "$ROOT/lib" test; echo reached' _ "$W/pins.sh" > "$W/log" 2>&1
}
for e in LOCAL=1 CI=true; do
  if pins "$e" && grep -q WARNING "$W/log" && grep -qx reached "$W/log"; then ok "$e: a pin that differs is a warning, the build goes on"; else bad "$e: a pin that differs stops the build:"; cat "$W/log"; fi
done
pins PIN_STRICT=1 && bad "PIN_STRICT=1 did not stop the build" || { grep -q 'die: PIN_STRICT=1' "$W/log" && ok "PIN_STRICT=1 stops it" || { bad "PIN_STRICT=1: stopped for another reason:"; cat "$W/log"; }; }

[ "$BAD" -eq 0 ] && echo "test-build-scripts: ALL OK" || { echo "test-build-scripts: $BAD failed"; exit 1; }
