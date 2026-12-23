#!/usr/bin/env bash
# scripts/make-engine-inputs.sh [<out-dir>] -- the maintainer side of the GitHub IPA build (.github/workflows/build-ipa.yml): pack the prebuilt ENGINE half of the app, as this Mac built
# and tested it, into one archive that the workflow downloads (scripts/fetch-engine-inputs.sh, pinned by sidestore/engine-inputs.env). The APP half (Swift, Rust core, C shim) is
# built from source by the workflow; only what needs the engine's own toolchain and a multi-hour build is prebuilt.
#
# What goes in (the next engine, IBUILDER_ENGINE_NEXT=1, the default of scripts/lib-engine-next.sh):
#   host/host-prebuilt-loadable-ios.dylib             dist/host-next/ (scripts/build-host.sh device)
#   host/HOST-MANIFEST.txt                            dist/host-next/ (the patches the host was built from, which package-ipa.sh checks), without this machine's paths
#   frameworks/device/RyujinxShaderBridge.framework   dist/frameworks/device/ (scripts/build-shader-bridge.sh device), and its .bridge-stamp (scripts/lib-bridge-stamp.sh)
#   engine/dm/...                                     what scripts/bundle-data.sh reads from the patched tree (target/host-work-next/engine): dm/games, dm/host/*.c, dm/gfx/*.c,
#                                                     dm/gfx/nvn/*.c + dmsh_chain.h, dm/gfx/vk/*.m, and dm/gfx/tools/dmsh_xlate/Program.cs (an input of the bridge's stamp)
#   font/                                             dist/font/ (the freely licensed stand-ins of scripts/make-free-fonts.py and their LICENSE)
#   MANIFEST.txt                                      shader chain, sizes and sha256 of every file
#
# Checks before writing: the host manifest names this host, the bridge's stamp is this checkout's, the host's shader chain = the tree's dmsh_chain.h = scripts/rust-shader-chain.txt, and no file holds this machine's home directory (/Users/<name>).
# Prints the archive path and its sha256: put both in sidestore/engine-inputs.env and upload the archive to a release (docs/BUILDING.md, "IPA on GitHub").
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT="${1:-$ROOT/dist/engine-inputs}"
HOST="${NEXT_HOST_DIR:-$ROOT/dist/host-next}/host-prebuilt-loadable-ios.dylib"
FW="${SHADER_BRIDGE_FW:-$ROOT/dist/frameworks/device/RyujinxShaderBridge.framework}"
TREE="${IBUILDER_ENGINE_NEXT_DM:-$ROOT/target/host-work-next/engine}"
FONTS="${FONT_STANDINS_DIR:-$ROOT/dist/font}"
die() { echo "make-engine-inputs: FAIL: $*" >&2; exit 1; }

[ -f "$HOST" ] || die "no $HOST (IBUILDER_ENGINE_NEXT=1 scripts/build-host.sh device)"
HOST_MANIFEST="$(dirname "$HOST")/HOST-MANIFEST.txt"
[ -f "$HOST_MANIFEST" ] || die "no $HOST_MANIFEST (IBUILDER_ENGINE_NEXT=1 scripts/build-host.sh device): package-ipa.sh refuses a host without it"
HOST_SHA="$(shasum -a 256 < "$HOST" | cut -d' ' -f1)"
grep -F "$HOST_SHA" "$HOST_MANIFEST" | grep -qvF "NOT built by this run" \
  || die "$HOST_MANIFEST does not show $HOST as built by that run (missing or 'NOT built by this run'): run IBUILDER_ENGINE_NEXT=1 scripts/build-host.sh device"
[ -d "$FW" ] || die "no $FW (scripts/build-shader-bridge.sh device)"
[ -f "$TREE/dm/gfx/nvn/dmsh_chain.h" ] && [ -d "$TREE/dm/games" ] || die "no patched engine tree at $TREE"
ls "$FONTS"/*.ttf >/dev/null 2>&1 || die "no fonts in $FONTS (scripts/make-free-fonts.py)"

TREE_CHAIN="$( { grep -o 'DMSH_CHAIN "[0-9a-f]*"' "$TREE/dm/gfx/nvn/dmsh_chain.h" 2>/dev/null || true; } | cut -d'"' -f2)"
HOST_CHAIN=""
if [ -n "$TREE_CHAIN" ] && { strings -a "$HOST" 2>/dev/null || true; } | grep -qxF "$TREE_CHAIN"; then
  HOST_CHAIN="$TREE_CHAIN"
fi
RUST_CHAIN="$(grep -v '^#' "$ROOT/scripts/rust-shader-chain.txt" | head -1 | tr -d '[:space:]')"
[ -n "$HOST_CHAIN" ] && [ "$HOST_CHAIN" = "$TREE_CHAIN" ] && [ "$TREE_CHAIN" = "$RUST_CHAIN" ] \
  || die "shader chains differ: host ${HOST_CHAIN:-?}, tree ${TREE_CHAIN:-?}, rust-shader-chain.txt ${RUST_CHAIN:-?}"

. "$ROOT/scripts/lib-bridge-stamp.sh"
FW_STAMP="$(dirname "$FW")/.bridge-stamp"
FW_WANT="$(bridge_stamp "$ROOT" "$TREE" 1)"
[ -f "$FW_STAMP" ] && [ "$(cat "$FW_STAMP")" = "$FW_WANT" ] || die "$FW was not built from this checkout's sources (no $FW_STAMP, or a different one): run scripts/build-shader-bridge.sh device"

STAGE="$(mktemp -d "${TMPDIR:-/tmp}/engine-inputs.XXXXXX")"
trap 'rm -rf "$STAGE"' EXIT
S="$STAGE/engine-inputs"
mkdir -p "$S/host" "$S/frameworks/device" "$S/engine/dm/host" "$S/engine/dm/gfx/nvn" "$S/engine/dm/gfx/vk" "$S/font"
cp "$HOST" "$S/host/"
sed -E 's#/Users/[^[:space:];)]*#<local path>#g' "$HOST_MANIFEST" > "$S/host/HOST-MANIFEST.txt"
cp -R "$FW" "$S/frameworks/device/"
cp "$FW_STAMP" "$S/frameworks/device/.bridge-stamp"
find "$S/frameworks" -name .DS_Store -delete
cp -R "$TREE/dm/games" "$S/engine/dm/games"
# CARRIED_GAMES_DIR: the dm/games of a tested IPA (or the shipped tree's): every table it has that the next tree lacks is added (bundle-data.sh carries them from the shipped tree when
# that tree is on the machine; on GitHub it is not, so they travel in the archive), never replacing one the next tree has
if [ -n "${CARRIED_GAMES_DIR:-}" ]; then
  [ -d "$CARRIED_GAMES_DIR" ] || die "CARRIED_GAMES_DIR $CARRIED_GAMES_DIR is not a folder"
  carried=0
  while IFS= read -r f; do
    rel="${f#"$CARRIED_GAMES_DIR"/}"
    [ -e "$S/engine/dm/games/$rel" ] && continue
    mkdir -p "$(dirname "$S/engine/dm/games/$rel")"; cp "$f" "$S/engine/dm/games/$rel"; carried=$((carried + 1))
  done < <(find "$CARRIED_GAMES_DIR" -type f)
  echo "make-engine-inputs: $carried tables carried from $CARRIED_GAMES_DIR" >&2
fi
cp "$TREE/dm/host/"*.c "$S/engine/dm/host/" 2>/dev/null || true
cp "$TREE/dm/gfx/"*.c "$S/engine/dm/gfx/" 2>/dev/null || true
cp "$TREE/dm/gfx/nvn/"*.c "$TREE/dm/gfx/nvn/dmsh_chain.h" "$S/engine/dm/gfx/nvn/"
if [ -f "$TREE/dm/gfx/tools/dmsh_xlate/Program.cs" ]; then
  mkdir -p "$S/engine/dm/gfx/tools/dmsh_xlate"; cp "$TREE/dm/gfx/tools/dmsh_xlate/Program.cs" "$S/engine/dm/gfx/tools/dmsh_xlate/"
fi
cp "$TREE/dm/gfx/vk/"*.m "$S/engine/dm/gfx/vk/" 2>/dev/null || true
cp "$FONTS"/*.ttf "$S/font/"
for lic in "$FONTS"/LICENSE*; do [ -f "$lic" ] && cp "$lic" "$S/font/"; done

# nothing may say who built it: blank /Users/<name> as package-ipa.sh does (same length; package-ipa.sh signs every Mach-O again), then check
python3 -I "$ROOT/scripts/scrub-build-paths.py" "$S" >/dev/null || die "scrub-build-paths.py failed"
HOME_DIR="$(cd ~ && pwd)"
case "$HOME_DIR" in /Users/?*) if grep -rlF "$HOME_DIR/" "$S" >/dev/null 2>&1; then grep -rlF "$HOME_DIR/" "$S" | head -5 >&2; die "files above hold $HOME_DIR"; fi ;; esac

{
  echo "engine inputs for scripts/package-ipa.sh (IBUILDER_ENGINE_NEXT=1), made by scripts/make-engine-inputs.sh"
  echo "shader_chain $HOST_CHAIN"
  (cd "$S" && find . -type f ! -name MANIFEST.txt | LC_ALL=C sort | while read -r f; do printf '%s  %s\n' "$(shasum -a 256 "$f" | cut -d' ' -f1)" "${f#./}"; done)
} > "$S/MANIFEST.txt"

mkdir -p "$OUT"
NAME="engine-inputs-$HOST_CHAIN-$(shasum -a 256 "$S/MANIFEST.txt" | cut -c1-12).tar.gz"
(cd "$STAGE" && find engine-inputs -print | LC_ALL=C sort | COPYFILE_DISABLE=1 tar -czf "$OUT/$NAME" --no-recursion -T -)
SHA="$(shasum -a 256 "$OUT/$NAME" | cut -d' ' -f1)"
echo "$SHA  $NAME" > "$OUT/$NAME.sha256"
echo "archive: $OUT/$NAME ($(du -h "$OUT/$NAME" | cut -f1))"
echo "ENGINE_INPUTS_FILE=$NAME"
echo "ENGINE_INPUTS_SHA256=$SHA"
