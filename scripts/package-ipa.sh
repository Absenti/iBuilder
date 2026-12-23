#!/usr/bin/env bash
# package-ipa.sh -- the app, its Rust core and its shader bridge, assembled and signed.
#
#   scripts/package-ipa.sh [device|simulator]                    (default: device)
#   scripts/package-ipa.sh device light                          (sans RyujinxShaderBridge)
#   scripts/package-ipa.sh device slot <dossier-ou-liste>        (un ou plusieurs jeux construits)
#
# `slot` embeds already-built games in the bundle under `SlotGames/<TitleID>/` (game.tsv, name.txt,
# icon.jpg when present, and the DmGameProbe.framework the chain produced).  At launch the app copies
# them into Documents/games/ -- only where that title id is absent, so a game already installed and
# its saves are never overwritten -- and writes one line per install to the run journal.  The bundle
# id does not change, so Documents/ survives a reinstall and a second IPA cannot replace what the
# user already has.
#
# IBUILDER_ENGINE_NEXT=1 (scripts/lib-engine-next.sh, docs/BUILDING.md): the IPA carries the NEXT engine host (dist/host-next, built by `IBUILDER_ENGINE_NEXT=1 scripts/build-host.sh device`) and the data
# of the patched next tree (bundle-data.sh). It stops, before the build, when the Rust shader stage does not implement that host's chain (scripts/rust-shader-chain.txt): see below.
#
# There is no .pbxproj in this repository: ios-app/project.yml is the only project definition and
# XcodeGen generates the project here, in build/, every time (blueprint lock #1).
#
# Signing: xcodebuild runs with CODE_SIGNING_ALLOWED=NO, so the entitlements would be lost; this
# script signs every Mach-O itself (`ldid -S<entitlements>` when ldid is installed, ad-hoc
# codesign with the same entitlements otherwise) and then checks the result -- the app's
# increased-memory-limit must be in the signature, or the Jetsam ceiling is not raised.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
[ -f "$ROOT/scripts/local.env" ] && . "$ROOT/scripts/local.env"
. "$ROOT/scripts/lib-engine-next.sh"   # IBUILDER_ENGINE_NEXT=1 (default): the next host, the next tree's data (0: shipped engine, nothing is exported)
KIND="${1:-device}"
if [ $# -gt 0 ]; then shift; fi
# `device light`: the same app without the shader-translation framework (~35 MB less).  A build needs
# it; a device that only plays games already built elsewhere does not, and on a free SideStore account
# the difference is the whole budget of an update.
# `device slot <source>`: the same app plus the games named by <source>, a directory holding built
# `Documents/games/<TitleID>/` folders, a single such folder, or a text file listing them.
VARIANT=full
SLOT_SRC=""
while [ $# -gt 0 ]; do
  case "$1" in
    full|light) VARIANT="$1" ;;
    slot)
      VARIANT=slot; shift
      [ $# -gt 0 ] || { echo "package-ipa.sh: slot attend un dossier ou une liste" >&2; exit 2; }
      SLOT_SRC="$1" ;;
    *) echo "usage: package-ipa.sh [device|simulator] [light] | [device slot <dossier-ou-liste>]" >&2; exit 2 ;;
  esac
  shift
done
case "$KIND" in
  device)    SDK=iphoneos;        RID=ios-arm64;          PLATFORM=device;    DEST="generic/platform=iOS" ;;
  simulator) SDK=iphonesimulator; RID=iossimulator-arm64; PLATFORM=simulator; DEST="generic/platform=iOS Simulator"; ARCHFLAGS="ARCHS=arm64 ONLY_ACTIVE_ARCH=YES" ;;
  *) echo "usage: package-ipa.sh [device|simulator]" >&2; exit 2 ;;
esac
# Fail before the two-minute build, not after it: the slot source is checked here, its games there.
if [ "$VARIANT" = slot ] && [ ! -e "$SLOT_SRC" ]; then
  echo "package-ipa.sh: source slot introuvable : $SLOT_SRC" >&2; exit 2
fi

say() { printf '\033[1m%s\033[0m\n' "$*" >&2; }
OUT="$ROOT/dist"; BUILD="$ROOT/build"; APPNAME=HyperCore
mkdir -p "$OUT" "$BUILD"

# the host this IPA carries: the shipped one (dist/host), or with the switch the next one (dist/host-next)
HOSTDIR="$ROOT/dist/host"; [ "$ENGINE_NEXT" = 1 ] && HOSTDIR="$NEXT_HOST_DIR"
HOSTSRC="$HOSTDIR/host-prebuilt-loadable-$([ "$KIND" = device ] && echo ios || echo sim).dylib"
if [ "$ENGINE_NEXT" = 1 ]; then
  [ -f "$HOSTSRC" ] || { echo "package-ipa.sh: IBUILDER_ENGINE_NEXT=1 and no next host at $HOSTSRC: run IBUILDER_ENGINE_NEXT=1 scripts/build-host.sh $KIND first" >&2; exit 2; }
  [ -d "$NEXT_ENGINE_TREE/dm/games" ] || { echo "package-ipa.sh: IBUILDER_ENGINE_NEXT=1 and no patched next tree at $NEXT_ENGINE_TREE (bundle-data.sh needs it): run IBUILDER_ENGINE_NEXT=1 scripts/build-host.sh $KIND first" >&2; exit 2; }
  # the host and the tree must be one finished build-host.sh run (it removes $HOST_WORK/.complete first and writes it last: an interrupted run wiped the tree under a published host)
  if [ -z "${IBUILDER_ENGINE_NEXT_DM:-}" ] && [ ! -f "$(dirname "$NEXT_ENGINE_TREE")/.complete" ]; then
    echo "package-ipa.sh: $NEXT_ENGINE_TREE is not from a finished scripts/build-host.sh run (no $(dirname "$NEXT_ENGINE_TREE")/.complete): run IBUILDER_ENGINE_NEXT=1 scripts/build-host.sh $KIND first" >&2; exit 2
  fi
  # ... and built from the patches in this checkout: every engine-patches-next/0[4567]*, host/*, load/*, and base/* patch, with its sha256, is in the host's HOST-MANIFEST.txt
  NEXT_MANIFEST="$HOSTDIR/HOST-MANIFEST.txt"
  [ -f "$NEXT_MANIFEST" ] || { echo "package-ipa.sh: no $NEXT_MANIFEST: run IBUILDER_ENGINE_NEXT=1 scripts/build-host.sh $KIND first" >&2; exit 2; }
  if grep -qE "^  ${KIND}[[:space:]].*NOT built by this run" "$NEXT_MANIFEST"; then
    echo "package-ipa.sh: $HOSTSRC is marked 'NOT built by this run' in $NEXT_MANIFEST: run IBUILDER_ENGINE_NEXT=1 scripts/build-host.sh $KIND first" >&2; exit 2
  fi
  STALE=""
  for p in "${ENGINE_PATCH_DIR:-$ROOT/engine-patches-next}"/0[4567]*.patch; do
    [ -f "$p" ] || continue
    grep -qF "  engine-patches/$(basename "$p")  $(shasum -a 256 "$p" | cut -d' ' -f1)" "$NEXT_MANIFEST" || STALE="$STALE $(basename "$p")"
  done
  for p in "${HOST_PACHES_DIR:-$ROOT/engine-patches-next/host}"/00[0-9][0-9]-*.patch; do
    [ -f "$p" ] || continue
    grep -qF "  paches/$(basename "$p")  $(shasum -a 256 "$p" | cut -d' ' -f1)" "$NEXT_MANIFEST" || STALE="$STALE $(basename "$p")"
  done
  for sub in load base; do
    # .patch only: the manifest also lists the recipe's own load/ files, in an older one too
    if grep -qE "^  $sub/[^ ]+\.patch  " "$NEXT_MANIFEST"; then
      for p in "$ROOT/engine-patches-next/$sub"/*.patch; do
        [ -f "$p" ] || continue
        grep -qF "  $sub/$(basename "$p")  $(shasum -a 256 "$p" | cut -d' ' -f1)" "$NEXT_MANIFEST" || STALE="$STALE $sub/$(basename "$p")"
      done
    else
      say "WARNING: $NEXT_MANIFEST has no $sub/ patch entries (older manifest): skipping $sub/ freshness check"
    fi
  done
  if [ -n "$STALE" ]; then
    echo "package-ipa.sh: the next host was not built from this checkout's patches (new or changed since:$STALE): run IBUILDER_ENGINE_NEXT=1 scripts/build-host.sh $KIND first" >&2; exit 2
  fi
  # The Rust stage 3 names its libraries and stamps their json with the chain it is GIVEN (the host's, from HyperBuild.plist): if it implements another chain than this host's, every library it
  # builds would carry the host's id with the other chain's contents, and the host would accept it and read it wrong, instead of refusing it by name. So the next host goes in an IPA only
  # when scripts/rust-shader-chain.txt (what crates/ibuilder-shader* implement) is the host's chain. IBUILDER_NEXT_OLD_RUST_CHAIN_OK=1: package anyway, to verify the artifact; do not install it
  # to build games.
  if [ -n "$NEXT_RUST_CHAIN" ] && { strings -a "$HOSTSRC" 2>/dev/null || true; } | grep -qxF "$NEXT_RUST_CHAIN"; then
    NEXT_HOST_CHAIN="$NEXT_RUST_CHAIN"
  else
    NEXT_TREE_CHAIN="$( { grep -o 'DMSH_CHAIN "[0-9a-f]*"' "$NEXT_ENGINE_TREE/dm/gfx/nvn/dmsh_chain.h" 2>/dev/null || true; } | cut -d'"' -f2)"
    if [ -n "$NEXT_TREE_CHAIN" ] && { strings -a "$HOSTSRC" 2>/dev/null || true; } | grep -qxF "$NEXT_TREE_CHAIN"; then
      NEXT_HOST_CHAIN="$NEXT_TREE_CHAIN"
    else
      NEXT_HOST_CHAIN=""
    fi
  fi
  if [ -z "$NEXT_RUST_CHAIN" ] || [ "$NEXT_RUST_CHAIN" != "$NEXT_HOST_CHAIN" ]; then
    msg="the next host carries the shader chain ${NEXT_HOST_CHAIN:-?}, the Rust stage 3 builds for ${NEXT_RUST_CHAIN:-?} (scripts/rust-shader-chain.txt): a library it built would carry this host's id and another chain's contents"
    if [ "${IBUILDER_NEXT_OLD_RUST_CHAIN_OK:-0}" = 1 ]; then
      say "WARNING (IBUILDER_NEXT_OLD_RUST_CHAIN_OK=1): $msg. This IPA is for verification: games built with it are not valid."
    else
      echo "package-ipa.sh: $msg. Port the chain (crates/ibuilder-shader*) and change scripts/rust-shader-chain.txt, or IBUILDER_NEXT_OLD_RUST_CHAIN_OK=1 to package for verification only." >&2; exit 1
    fi
  fi
fi

# ---- 1. the two native halves ---------------------------------------------------------------
say "1. Rust core ($RID)"
# ALWAYS through build-ios-ffi.sh: its cache is keyed on the exact sources (a HIT costs no cargo run), so the IPA can never carry
# a core older than the tree. It used to run only when target/dist/ios had no archive at all: every IPA of 2026-11-29 23:45
# -> 2026-11-30 01:24 shipped the 23:45 core (the device logs printed the old memory line and the old profile values).
FFI_TARGET="$([ "$KIND" = device ] && echo aarch64-apple-ios || echo aarch64-apple-ios-sim)"
FFI_OUT="$ROOT/target/app-work/$KIND/ffi"
TARGETS="$FFI_TARGET" "$ROOT/scripts/build-ios-ffi.sh" "$FFI_OUT" > "$BUILD/ffi.log" 2>&1 \
  || { tail -30 "$BUILD/ffi.log" >&2; echo "package-ipa.sh: the Rust core did not build (log: $BUILD/ffi.log)" >&2; exit 1; }
grep -h '^== ffi cache' "$BUILD/ffi.log" | sed 's/^== /   /' || true
ARCHIVE="$FFI_OUT/libibuilder_ffi-$([ "$KIND" = device ] && echo ios || echo ios-sim).a"
[ -f "$ARCHIVE" ] || { echo "package-ipa.sh: no $ARCHIVE after build-ios-ffi.sh" >&2; exit 1; }
mkdir -p "$BUILD/lib/$SDK"
cp "$ARCHIVE" "$BUILD/lib/$SDK/libibuilder_ffi.a"

say "2. C shim (SPIRV-Cross, glslang, zsign, OpenSSL)"
SHIM_KIND="$([ "$KIND" = device ] && echo device || echo simulator)"
# The engine tree the shader bridge (2b) is built from must be the one whose shader chain the bundled
# host carries: a newer tree's chain is refused by the host (measured).
[ -f "$ROOT/scripts/local.env" ] && . "$ROOT/scripts/local.env"
ENGINE_DIR="${IBUILDER_ENGINE_DM:-${DEPS_DIR:-$ROOT/target/deps}/engine}"
[ "$ENGINE_NEXT" = 1 ] && ENGINE_DIR="$NEXT_ENGINE_TREE"
SHIM_DIR="$ROOT/build/shim/$SHIM_KIND"
SHIM_STAMP="$SHIM_DIR/.shim-stamp"
shim_sources_hash() {
  local spvc_dir="${SPVC_DIR:-$ROOT/target/spvc}"
  local spvc_lib="$spvc_dir/libspvc-$([ "$SHIM_KIND" = device ] && echo ios || echo sim).a"
  {
    for f in \
      "$ROOT/app/gameapp_shim_rust.c" \
      "$ROOT/app/patches/zsign-inapp.patch" \
      "$ROOT/ios-app/HyperCore/Support/gameapp_shim.h" \
      "$ROOT/crates/ibuilder-ffi/include/ibuilder.h" \
      "$ROOT/scripts/build-app.sh" \
      "${ZSIGN_SRC:-${DEPS_DIR:-$ROOT/target/deps}/zsign}/.patched" \
      "${DEPS_DIR:-$ROOT/target/deps}/OpenSSL.xcframework/.version" \
      "${DEPS_DIR:-$ROOT/target/deps}/zstd/.version" \
      "$spvc_lib"; do
      if [ -f "$f" ]; then shasum -a 256 "$f"; else printf 'missing %s\n' "$f"; fi
    done
    for d in \
      "$ROOT/app/c" \
      "$spvc_dir/include" \
      "${ZSIGN_SRC:-${DEPS_DIR:-$ROOT/target/deps}/zsign}/src" \
      "${ZSTD_SRC:-$ROOT/target/deps/zstd/lib}" \
      "${GLSLANG_OUT:-$ROOT/target/glslang}"; do
      if [ -d "$d" ]; then
        find "$d" -maxdepth 2 -type f ! -name '.*' | LC_ALL=C sort | while IFS= read -r f; do
          shasum -a 256 "$f"
        done
      fi
    done
  } | shasum -a 256 | cut -d' ' -f1
}
SHIM_HASH="$(shim_sources_hash)"
if [ ! -f "$SHIM_DIR/libgameappshim_rust.a" ] || [ ! -f "$SHIM_STAMP" ] || [ "$(cat "$SHIM_STAMP" 2>/dev/null)" != "$SHIM_HASH" ]; then
  "$ROOT/scripts/build-app.sh" "$SHIM_KIND"
  shim_sources_hash > "$SHIM_STAMP"
fi
ln -sfn "$SHIM_DIR" "$ROOT/build/shim/current"

say "2b. shader bridge ($RID)"
FW="$ROOT/dist/frameworks/$PLATFORM/RyujinxShaderBridge.framework"
FW_STAMP="$ROOT/dist/frameworks/$PLATFORM/.bridge-stamp"
. "$ROOT/scripts/lib-bridge-stamp.sh"
FW_WANT="$(bridge_stamp "$ROOT" "$ENGINE_DIR" "$ENGINE_NEXT")"
if [ ! -d "$FW" ] || [ ! -f "$FW_STAMP" ] || [ "$(cat "$FW_STAMP" 2>/dev/null)" != "$FW_WANT" ]; then
  IBUILDER_ENGINE_DM="$ENGINE_DIR" "$ROOT/scripts/build-shader-bridge.sh" "$KIND"
fi

# XcodeGen resolves the framework path at generation time: one project.yml, one symlink.
ln -sfn "$ROOT/dist/frameworks/$PLATFORM" "$ROOT/ios-app/Frameworks"

# ---- 3. the project, generated, never committed ---------------------------------------------
say "3. xcodegen (no .pbxproj in the tree)"
[ -e "$ROOT/ios-app/HyperCore.xcodeproj" ] && rm -rf "$ROOT/ios-app/HyperCore.xcodeproj"
(cd "$ROOT/ios-app" && xcodegen generate --quiet)

# ---- CFBundleVersion: strictly monotonic on this machine ------------------------------------
# installd refuses an install whose CFBundleVersion is lower than the installed one (BundleVersion-
# Downgrade), and SideStore/FlareStore reinstall the same bundle id to keep Documents/.  The value is
# UTC build time YYYYMMDDHHMM (a plain integer), max'ed with last+1 where `last` is the highest value
# ever packaged here for this KIND (device and simulator installs are distinct) (dist/.last-bundle-version-<kind>, gitignored): a clock that steps back, or two builds
# in the same minute, still go up.  Recorded only once the build has succeeded.
LASTFILE="$ROOT/dist/.last-bundle-version-$KIND"
mkdir -p "$ROOT/dist"
LAST="0"
if [ -f "$LASTFILE" ]; then
  LAST="$(tr -dc '0-9' < "$LASTFILE" 2>/dev/null || true)"
  LAST="${LAST:-0}"
fi
BUNDLE_VERSION="$(date -u +%Y%m%d%H%M)"
if [ "$BUNDLE_VERSION" -le "$LAST" ]; then BUNDLE_VERSION=$((LAST + 1)); fi
say "   CFBundleVersion $BUNDLE_VERSION (previous: $LAST)"

# ---- 4. build -------------------------------------------------------------------------------
say "4. xcodebuild -sdk $SDK (signing off: the scripts sign)"
DD="$BUILD/DerivedData-$PLATFORM"
rm -rf "$BUILD/$APPNAME.app"
xcodebuild \
  -project "$ROOT/ios-app/HyperCore.xcodeproj" \
  -scheme HyperCore -configuration Release -sdk "$SDK" \
  -derivedDataPath "$DD" \
  -destination "$DEST" \
  ${ARCHFLAGS:-} \
  IBUILDER_SHIM_KIND="$SHIM_KIND" \
  CURRENT_PROJECT_VERSION="$BUNDLE_VERSION" \
  CODE_SIGNING_ALLOWED=NO CODE_SIGNING_REQUIRED=NO CODE_SIGN_IDENTITY="" \
  > "$BUILD/xcodebuild-$PLATFORM.log" 2>&1 || {
    echo "xcodebuild failed; see $BUILD/xcodebuild-$PLATFORM.log" >&2
    grep -E "error:|Undefined symbols|ld: " "$BUILD/xcodebuild-$PLATFORM.log" | head -20 >&2
    exit 1
  }

APP="$(find "$DD/Build/Products/Release-$SDK" -maxdepth 1 -name "$APPNAME.app" -print -quit)"
[ -d "$APP" ] || { echo "no $APPNAME.app under $DD/Build/Products" >&2; exit 1; }
rm -rf "$BUILD/$APPNAME.app"
cp -R "$APP" "$BUILD/$APPNAME.app"
APP="$BUILD/$APPNAME.app"
printf '%s\n' "$BUNDLE_VERSION" > "$LASTFILE"

# ---- 4b. the prebuilt engine host the assembler grafts a game onto ------------------------
if [ -f "$HOSTSRC" ]; then
  cp "$HOSTSRC" "$APP/host-prebuilt.dylib"
  codesign -f -s - --timestamp=none "$APP/host-prebuilt.dylib" >/dev/null 2>&1 || true
  echo "  host-prebuilt.dylib  $(shasum -a 256 "$APP/host-prebuilt.dylib" | cut -d' ' -f1)" >&2
else
  echo "  no $HOSTSRC: the app carries no engine host (a build would stop at assemble)" >&2
fi

# ---- 4c. the data the Rust chain reads from the bundle --------------------------------
say "4c. bundle data (game tables, host sources, fonts, build identity)"
"$ROOT/scripts/bundle-data.sh" "$APP" "$KIND"

# ---- 4d. the games the IPA carries (SlotGames/<TitleID>/) -----------------------------------
# Only what a build leaves behind and a boot needs: the tables, the name, the cover and the
# framework.  No extract/, no save/ -- those belong to Documents/, not to the bundle.
slot_dirs() {
  local src="$1" sub found=1
  if [ -f "$src" ]; then
    local base; base="$(cd "$(dirname "$src")" && pwd)"
    while IFS= read -r line; do
      line="${line%%#*}"
      line="$(printf '%s' "$line" | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//')"
      [ -n "$line" ] || continue
      case "$line" in
        /*) printf '%s\n' "$line" ;;
        *)  printf '%s\n' "$base/$line" ;;
      esac
    done < "$src"
    return 0
  fi
  [ -d "$src" ] || return 1
  if [ -f "$src/game.tsv" ] || [ -f "$src/name.txt" ] || compgen -G "$src/*.framework" >/dev/null; then
    printf '%s\n' "$src"; return 0
  fi
  for sub in "$src"/*/; do
    [ -d "$sub" ] || continue
    sub="${sub%/}"
    if [ -f "$sub/game.tsv" ] || [ -f "$sub/name.txt" ] || compgen -G "$sub/*.framework" >/dev/null; then
      printf '%s\n' "$sub"; found=0
    fi
  done
  return $found
}
SLOT_COUNT=0
if [ "$VARIANT" = slot ]; then
  say "4d. slot games (embarqués sous SlotGames/, installés au lancement)"
  [ -n "$SLOT_SRC" ] || { echo "package-ipa.sh: slot sans source" >&2; exit 2; }
  SLOT_LIST="$(slot_dirs "$SLOT_SRC")" || SLOT_LIST=""
  [ -n "$SLOT_LIST" ] || { echo "package-ipa.sh: aucun jeu construit dans $SLOT_SRC" >&2; exit 2; }
  mkdir -p "$APP/SlotGames"
  while IFS= read -r SLOT_GAME; do
    [ -n "$SLOT_GAME" ] || continue
    if [ ! -f "$SLOT_GAME/game.tsv" ] && [ ! -f "$SLOT_GAME/name.txt" ] && \
       ! compgen -G "$SLOT_GAME/*.framework" >/dev/null; then
      echo "  ignoré : $SLOT_GAME (ni game.tsv, ni name.txt, ni framework)" >&2
      continue
    fi
    SLOT_ID="$(basename "$SLOT_GAME")"
    if [ -d "$APP/SlotGames/$SLOT_ID" ]; then
      echo "  ignoré : $SLOT_GAME (TitleID $SLOT_ID déjà embarqué)" >&2
      continue
    fi
    SLOT_DEST="$APP/SlotGames/$SLOT_ID"
    mkdir -p "$SLOT_DEST"
    for meta in game.tsv name.txt icon.jpg hyperflags.tsv; do
      if [ -f "$SLOT_GAME/$meta" ]; then cp "$SLOT_GAME/$meta" "$SLOT_DEST/$meta"; fi
    done
    for slot_fw in "$SLOT_GAME"/*.framework; do
      [ -d "$slot_fw" ] || continue
      cp -R "$slot_fw" "$SLOT_DEST/"
    done
    if compgen -G "$SLOT_DEST/*.framework" >/dev/null; then
      echo "  $SLOT_ID : $(cd "$SLOT_DEST" && printf '%s ' *.framework)" >&2
    else
      echo "  $SLOT_ID : metadata seulement -- listé dans la Bibliothèque, pas encore jouable (aucun framework)" >&2
    fi
    SLOT_COUNT=$((SLOT_COUNT + 1))
  done <<SLOTS
$SLOT_LIST
SLOTS
  [ "$SLOT_COUNT" -gt 0 ] || { echo "package-ipa.sh: rien d'embarqué depuis $SLOT_SRC" >&2; exit 2; }
  echo "  $SLOT_COUNT jeu(x) sous $APP/SlotGames" >&2
fi

# ---- 4d-bis. strip local/debug symbols from Mach-O binaries ---------------------------------
# `strip -x` drops local/static symbols (~26 MB raw / ~3.5 MB zipped) while keeping every global
# export (`ibuilder_*`, `gameapp_*`, `dm_*`, `mtl_*`) required by verify-ipa.sh and runtime dlsym.
say "4d-bis. strip -x (local Mach-O symbols)"
for bin in "$APP/$APPNAME" "$APP/host-prebuilt.dylib" "$APP/Frameworks/OpenSSL.framework/OpenSSL"; do
  [ -f "$bin" ] || continue
  strip -x "$bin" 2>/dev/null || true
done
[ -f "$APP/host-prebuilt.dylib" ] && codesign -f -s - --timestamp=none "$APP/host-prebuilt.dylib" >/dev/null 2>&1 || true

# ---- 4e. the build machine's home directory, blanked out of the bundle ----------------------
# Compilers write absolute paths into what they produce (the executable's __FILE__ strings, the host's object paths): an IPA
# that is shared must not tell who built it. Every `/Users/<this user>` in every file of the bundle becomes `/Users/xxxx` of
# the same length (scripts/scrub-build-paths.py: in place, no size or offset changes). Here, once everything is in the
# bundle and before step 5, so every Mach-O it changes is signed again below; step 7 (verify-ipa.sh) fails if one is left.
say "4e. blank the build machine's home directory (scrub-build-paths.py)"
SCRUBBED="$BUILD/scrubbed-$PLATFORM.txt"
python3 -I "$ROOT/scripts/scrub-build-paths.py" --changed-list "$SCRUBBED" "$APP" | sed 's/^scrub-build-paths: /   /' >&2 \
  || { echo "package-ipa.sh: scrub-build-paths.py failed" >&2; exit 1; }

# ---- 5. sign every Mach-O, entitlements included -------------------------------------------
say "5. sign (entitlements: HyperCore.entitlements)"
ENT="$ROOT/ios-app/HyperCore/Support/HyperCore.entitlements"
SIGNER=""
# ldid's plist reader refuses the DOCTYPE line and multi-line formatting that a well-formed
# entitlements file has: hand it a flattened copy (same single key, one line).
ENT_ONELINE="$BUILD/entitlements-oneline.plist"
sed '/DOCTYPE/d' "$ENT" | tr -d '\n\t' | tr -s ' ' > "$ENT_ONELINE"
sign_one() {
  local target="$1" ; local with_ent="$2"
  if [ "$KIND" = simulator ]; then
    # The simulator validates the bundle seal as it goes: every Mach-O is codesigned, not ldid'd.
    # It also refuses to launch an ad-hoc app that carries increased-memory-limit (measured here:
    # the same bundle launches as soon as that entitlement is dropped), so the simulator build is
    # signed without entitlements; the device build keeps them.
    codesign -f -s - --timestamp=none "$target" >/dev/null 2>&1
    SIGNER="codesign(ad-hoc, simulator, no entitlements)"
  elif command -v ldid >/dev/null 2>&1; then
    if [ "$with_ent" = yes ]; then ldid -S"$ENT_ONELINE" "$target"; else ldid -S "$target"; fi
    SIGNER="ldid"
  else
    if [ "$with_ent" = yes ]; then
      codesign -f -s - --entitlements "$ENT_ONELINE" --timestamp=none "$target" >/dev/null 2>&1
    else
      codesign -f -s - --timestamp=none "$target" >/dev/null 2>&1
    fi
    SIGNER="codesign(ad-hoc)"
  fi
}
if [ "$VARIANT" = light ]; then
  say "5b. variante Light: sans RyujinxShaderBridge.framework"
  rm -rf "$APP/Frameworks/RyujinxShaderBridge.framework"
fi

# Every Mach-O step 4e changed loses its signature: sign it again the way it was signed. The loops below sign the frameworks and
# the executable again anyway; this is for the rest, the engine host above all (signed in 4b, at the bundle's root).
while IFS= read -r f; do
  [ -f "$f" ] || continue   # the bridge, when the Light variant removed it
  file -b "$f" | grep -q 'Mach-O' || continue
  if [ "$f" = "$APP/host-prebuilt.dylib" ]; then
    codesign -f -s - --timestamp=none "$f" >/dev/null 2>&1
  else
    sign_one "$f" no
  fi
done < "$SCRUBBED"

# Every embedded framework: its binary, then the bundle itself (the simulator validates the seal).
for fw in "$APP"/Frameworks/*.framework; do
  [ -d "$fw" ] || continue
  fwbin="$(basename "$fw" .framework)"
  [ -f "$fw/$fwbin" ] && sign_one "$fw/$fwbin" no
  [ "$KIND" = simulator ] && codesign -f -s - --timestamp=none "$fw" >/dev/null 2>&1
done
find "$APP/Frameworks" -name '*.dylib' -type f 2>/dev/null | while read -r f; do sign_one "$f" no; done
# The frameworks a slot game carries are not under Frameworks/: sign them the same way, or the copy
# the app makes into Documents/ holds a signature dyld can refuse.
for fw in "$APP"/SlotGames/*/*.framework; do
  [ -d "$fw" ] || continue
  fwbin="$(basename "$fw" .framework)"
  [ -f "$fw/$fwbin" ] && sign_one "$fw/$fwbin" no
  [ "$KIND" = simulator ] && codesign -f -s - --timestamp=none "$fw" >/dev/null 2>&1
done
sign_one "$APP/$APPNAME" yes
if [ "$KIND" = simulator ]; then
  # The simulator wants a sealed bundle; codesign re-signs the main executable without
  # entitlements, so it runs first and the executable is re-signed with them afterwards.
  codesign -f -s - --timestamp=none "$APP" >/dev/null 2>&1 || true
  sign_one "$APP/$APPNAME" no
fi

# ---- 6. the artifact ------------------------------------------------------------------------
say "6. package"
if [ "$KIND" = simulator ]; then
  IPA="$OUT/iBuilderNX-simulator.app"
  rm -rf "$IPA"; cp -R "$APP" "$IPA"
else
  STAGE="$BUILD/stage"; rm -rf "$STAGE"; mkdir -p "$STAGE/Payload"
  cp -R "$APP" "$STAGE/Payload/"
  SUFFIX=""; [ "$VARIANT" = light ] && SUFFIX="-Light"; [ "$VARIANT" = slot ] && SUFFIX="-Slot"
  IPA="$OUT/iBuilderNX$SUFFIX-$(date +%Y%m%d-%H%M%S).ipa"
  ( cd "$STAGE" && zip -9qry "$IPA" Payload )
  shasum -a 256 "$IPA" > "$IPA.sha256"
fi

say "7. verify"
# `slot` is a full build with games added: the bridge claims still apply.  The variant is passed
# explicitly -- `VARIANT` is a shell local, the verifier is another process.
VERIFY_VARIANT="$VARIANT"; [ "$VERIFY_VARIANT" = slot ] && VERIFY_VARIANT=full
"$ROOT/scripts/verify-ipa.sh" "$IPA" "$KIND" "$VERIFY_VARIANT" | tee "$OUT/verify-$PLATFORM.txt"
echo >&2
say "done: $IPA"
