#!/usr/bin/env bash
# scripts/fetch-engine-inputs.sh [<archive-path-or-url>] -- install the prebuilt engine half of the IPA (scripts/make-engine-inputs.sh) where scripts/package-ipa.sh looks for it with the
# next engine (IBUILDER_ENGINE_NEXT=1, the default):
#   dist/host-next/{host-prebuilt-loadable-ios.dylib,HOST-MANIFEST.txt}, dist/frameworks/device/RyujinxShaderBridge.framework, target/engine-inputs/engine (export IBUILDER_ENGINE_NEXT_DM to it), dist/font/
# Without an argument the archive pinned by sidestore/engine-inputs.env is downloaded from the GitHub release ENGINE_INPUTS_TAG of RELEASE_REPO (default Absenti/iBuilder).
# The archive's sha256 must equal ENGINE_INPUTS_SHA256, and the host's shader chain must equal scripts/rust-shader-chain.txt.
# The bridge's stamp (scripts/lib-bridge-stamp.sh) must be this checkout's.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
. "$ROOT/sidestore/engine-inputs.env"
RELEASE_REPO="${RELEASE_REPO:-Absenti/iBuilder}"
SRC="${1:-https://github.com/$RELEASE_REPO/releases/download/$ENGINE_INPUTS_TAG/$ENGINE_INPUTS_FILE}"
die() { echo "fetch-engine-inputs: FAIL: $*" >&2; exit 1; }

DL="$ROOT/target/deps/dl"; mkdir -p "$DL"
case "$SRC" in
  http://*|https://*)
    ARCHIVE="$DL/$ENGINE_INPUTS_FILE"
    if [ ! -f "$ARCHIVE" ]; then
      echo "fetch-engine-inputs: downloading $SRC" >&2
      curl -fsSL --retry 3 -o "$ARCHIVE.part" "$SRC" && mv "$ARCHIVE.part" "$ARCHIVE" || die "download failed: $SRC"
    fi ;;
  *) ARCHIVE="$SRC"; [ -f "$ARCHIVE" ] || die "no file $ARCHIVE" ;;
esac
GOT="$(shasum -a 256 "$ARCHIVE" | cut -d' ' -f1)"
[ "$GOT" = "$ENGINE_INPUTS_SHA256" ] || die "$ARCHIVE has sha256 $GOT, sidestore/engine-inputs.env pins $ENGINE_INPUTS_SHA256"

X="$ROOT/target/engine-inputs"
rm -rf "$X"; mkdir -p "$X"
tar -xzf "$ARCHIVE" -C "$X" --strip-components 1
[ -f "$X/MANIFEST.txt" ] || die "no MANIFEST.txt in the archive"
# every file of the manifest, at its sha256
(cd "$X" && grep -E '^[0-9a-f]{64}  ' MANIFEST.txt | shasum -a 256 -c --quiet -) || die "a file of the archive differs from its MANIFEST.txt"

CHAIN="$(awk '$1 == "shader_chain" { print $2 }' "$X/MANIFEST.txt")"
RUST_CHAIN="$(grep -v '^#' "$ROOT/scripts/rust-shader-chain.txt" | head -1 | tr -d '[:space:]')"
[ "$CHAIN" = "$RUST_CHAIN" ] || die "the archive's host has the shader chain $CHAIN, scripts/rust-shader-chain.txt says $RUST_CHAIN"

# What package-ipa.sh checks later, checked here, before anything is installed. An archive without the host's manifest or the bridge's stamp cannot say what it was built from: refused, never
# stamped here as if it matched this checkout.
REDO="make a new archive with scripts/make-engine-inputs.sh and pin it in sidestore/engine-inputs.env"
[ -f "$X/host/HOST-MANIFEST.txt" ] || die "the archive has no host/HOST-MANIFEST.txt (made by an older make-engine-inputs.sh): $REDO"
[ -f "$X/frameworks/device/.bridge-stamp" ] || die "the archive's shader bridge has no .bridge-stamp (made by an older make-engine-inputs.sh): $REDO"
. "$ROOT/scripts/lib-bridge-stamp.sh"
[ "$(cat "$X/frameworks/device/.bridge-stamp")" = "$(bridge_stamp "$ROOT" "$X/engine" 1)" ] || die "the archive's shader bridge was built from other sources than this checkout's: $REDO"

mkdir -p "$ROOT/dist/host-next" "$ROOT/dist/frameworks/device" "$ROOT/dist/font"
cp "$X/host/host-prebuilt-loadable-ios.dylib" "$X/host/HOST-MANIFEST.txt" "$ROOT/dist/host-next/"
rm -rf "$ROOT/dist/frameworks/device/RyujinxShaderBridge.framework"
cp -R "$X/frameworks/device/RyujinxShaderBridge.framework" "$ROOT/dist/frameworks/device/"
cp "$X/frameworks/device/.bridge-stamp" "$ROOT/dist/frameworks/device/"
cp "$X/font/"* "$ROOT/dist/font/"
echo "fetch-engine-inputs: shader chain $CHAIN, $(ls "$X/engine/dm/games" | wc -l | tr -d ' ') game folders; export IBUILDER_ENGINE_NEXT_DM=$X/engine" >&2
