#!/usr/bin/env bash
# scripts/build-host.sh [device] [simulator] -- the engine HOST dylibs (device + simulator) from the patched engine plus engine-patches/04NN.
#
#   scripts/build-host.sh                 -> dist/host/host-prebuilt-loadable-ios.dylib, host-prebuilt-loadable-sim.dylib, HOST-MANIFEST.txt
#   HOST_WORK=<dir> HOST_OUT=<dir> scripts/build-host.sh device
#
# What it does (docs/ENGINE.md has the why):
#   1. APFS-clones the patched engine tree the app ships ($W/out-stage/out-engine/engine = nxnative a3663659 + 54 NX2Apple patches + base engine patches) into $HOST_WORK/engine,
#      applies engine-patches/0[4567]*.patch in name order (04NN: upstream and our own; 05NN: adapted from other MIT ports; 06NN and 07NN: per-game engine data such as dm/games profiles, and iBuilderNX's own; a patch kept for a decision lives in engine-patches/optional/, never applied) with `patch -p1 --forward` (the first that does not apply stops the build and is named), then paches/0006 (hle_svc.c:
#      DM_AS_AT; tools/build_host_ios.sh applies it to the tree itself with git for the length of its compile, which a copy does not need).
#   2. checks the shader chain id of that tree (dm/gfx/nvn/dmsh_chain.h, and dmsh_chain.py --header regenerated) equals EXPECT_CHAIN: if it moved, every game's shader library would have to be
#      rebuilt, so the build STOPS (CHAIN_ANY=1 only prints it).
#   3. makes a mirror "repo" under $HOST_WORK/repo from COPIES of the worktree's tools/, load/ and paches/ (without 0006, see above) and of out-stage/out-video's decoder archives, and runs the
#      worktree's own load/prebuild_loadable.sh (-> tools/build_host_ios.sh, tools/fix_tlv.py, the engine's DmGameMarker.m / ShellGlue.m, load/front_*.m) from that copy, with
#      NXPOCKET_ENGINE and IBUILDER_OUT pointing into $HOST_WORK. The mirror's tools/build_video_ios.sh is a stub that fails: the decoder archives are inputs, never rebuilt here.
#   4. verifies each dylib (platform and minos, every symbol the old prebuilt exported still exported, every symbol the app's shim and boot.rs resolve, the chain id and the patch markers as
#      strings) and only then writes dist/host/: the two dylibs and HOST-MANIFEST.txt (what the tree is made of, sha256 of every patch, toolchain, chain id, sha256 of the dylibs).
#
# Reads (never written): the host build worktree ($IBUILDER_HOST_WORKTREE: its out-stage engine, tools/, load/, paches/, out-load-ui/ prebuilt for the export
# comparison, out-stage/out-video/) and engine-patches/. Writes only $HOST_WORK (default <repo>/target/host-work) and $HOST_OUT (default <repo>/dist/host). No git anywhere; nothing of the app is built.
# No machine path is built in: IBUILDER_HOST_WORKTREE comes from the environment or from the optional gitignored scripts/local.env, which this script sources first
# (scripts/local.env.example documents it); when neither is set the script stops and names the variable.
# IBUILDER_ENGINE_NEXT=1 (scripts/lib-engine-next.sh, docs/BUILDING.md, docs/ENGINE-UPSTREAM-SYNC.md): the same script on the NEXT engine base (nxnative 34a7b06 + NX2Apple v1.5.2, `scripts/make-next-base.sh`)
# with engine-patches-next/ and the re-cut host-level patches, into target/host-work-next and dist/host-next (dist/host is never written). Without it every line below is the shipped build.
# Two checks run in both modes and read only: the segment layout of each dylib (step 5: the gap the assembler needs, __DATA_CONST below __DATA with room to spare), and with the switch
# the next series against the shipped one (scripts/check-next-series.sh: a patch shipped since the cut stops the build) and the DM_* switches the app sets (HOST_ENV_CHECK).
# scripts/package-ipa.sh device|simulator copies the new host from dist/host/host-prebuilt-loadable-{ios,sim}.dylib into the app (dist/host-next with IBUILDER_ENGINE_NEXT=1).
set -uo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
[ -f "$ROOT/scripts/local.env" ] && . "$ROOT/scripts/local.env"
. "$ROOT/scripts/lib-engine-next.sh"   # IBUILDER_ENGINE_NEXT=1 (default): the next engine base and every variable that goes with it (0: shipped engine, nothing is exported)
W="${IBUILDER_HOST_WORKTREE:-${IOSBUILDER_WORKTREE:-${IOSBUILDER:-}}}"
[ -n "$W" ] || { echo "FAIL: IBUILDER_HOST_WORKTREE is not set: point it at the host build tree that holds out-stage/, tools/, load/ and paches/ (environment or scripts/local.env; see scripts/local.env.example)" >&2; exit 2; }
BASE_ENGINE="${NXPOCKET_ENGINE_BASE:-$W/out-stage/out-engine/engine}"
VIDEO_SRC="${HOST_VIDEO_DIR:-$W/out-stage/out-video}"
HOST_WORK="${HOST_WORK:-$ROOT/target/host-work}"
HOST_OUT="${HOST_OUT:-$ROOT/dist/host}"
EXPECT_CHAIN="${EXPECT_CHAIN:-6c53446391cc}"
PATCH_DIR="${ENGINE_PATCH_DIR:-$ROOT/engine-patches}"
# opt-in, for an engine base other than the shipped one (docs/ENGINE-UPSTREAM-SYNC.md): HOST_PACHES_DIR holds re-cut copies of the host patches 0006, 0007, 0008, 0009, 0012, 0013
# (engine-patches-next/host); each replaces the same-named file of $W/paches (the one in the mirror repo for 0007..0013, the one applied to the engine copy for 0006).
# HOST_MARKERS_SKIP names switches (markers) that a patch dropped from the series no longer puts in the dylib. Both unset: the shipped build, unchanged.
HOST_PACHES_DIR="${HOST_PACHES_DIR:-}"
HOST_MARKERS_SKIP="${HOST_MARKERS_SKIP:-}"
KINDS=("$@"); [ ${#KINDS[@]} -gt 0 ] || KINDS=(device simulator)
export PYTHONDONTWRITEBYTECODE=1

say() { printf '\033[1m%s\033[0m\n' "$*" >&2; }
die() { printf '\033[31mFAIL: %s\033[0m\n' "$*" >&2; exit 1; }
sha()  { shasum -a 256 "$1" | cut -d' ' -f1; }
tree_fingerprint() { ( cd "$1" && find . -type f ! -name .DS_Store ! -name '*.pyc' -print0 | xargs -0 stat -f '%m %z %N' | LC_ALL=C sort | shasum -a 256 | cut -d' ' -f1 ); }

# The host's segment layout, the contract with the framework assembler (crates/ibuilder-macho assemble.rs, `Plan::new`): the assembler never moves a host segment, it grows __TEXT into the vm range
# between __TEXT's end and the first of the host's high segments (__DATA_CONST, __DATA: placed high by load/prebuild_loadable.sh, -Wl,-segaddr, DM_DATA_CONST_ADDR / DM_DATA_ADDR) and puts the
# game's x0 / x1 sections and one rw segment per module there. Nothing else reads these addresses: the engine's loader finds the game's pieces by section name (getsectiondata), the guest's
# address space is a block the app reserves at launch (DM_AS_AT), outside the image. So a host is acceptable when, from `otool -l`:
#   - __DATA_CONST and __DATA sit high (>= 0x10000000) on a 16 KiB page, and no two segments overlap (the linker checks only the custom ones against each other);
#   - the gap [__TEXT end, lowest high segment) is at least HOST_GAP_MIN (default 0x40000000, 1 GiB: the largest framework built so far is 195 MB, the next host sets 640 MiB; the assembler checks the real game against the real gap);
#   - that gap is at most HOST_GAP_MAX (default 2 GiB; the next host: 800 MiB, scripts/lib-engine-next.sh): dyld takes the whole span, the empty part included;
#   - __DATA_CONST ends at least HOST_DC_MARGIN (default 0) below __DATA when it is the lower of the two: the next host's __DATA_CONST grew from 0x10000 to 0x14000 bytes and no longer fit the 64 KiB the
#     shipped address left, so a layout with no margin stops here before the next growth does (the switch sets 0x10000: scripts/lib-engine-next.sh).
check_layout() {   # <dylib> <kind>
  local dyl="$1" kind="$2" rows name vm sz a
  rows="$(otool -l "$dyl" | awk '$1=="segname" {n=$2} $1=="vmaddr" && n!="" {a=$2} $1=="vmsize" && n!="" {print n, a, $2; n=""}')"
  [ -n "$rows" ] || die "$kind: otool -l shows no segment of $dyl"
  local text_end=0 dc_a="" dc_e=0 dd_a="" prev_end=0 prev_n="" min_high="" gap
  while read -r name vm sz; do
    vm=$((vm)); sz=$((sz))
    [ "$name" = __PAGEZERO ] && continue
    [ $vm -ge $prev_end ] || die "$kind: segment $name at $(printf '%#x' $vm) overlaps $prev_n, which ends at $(printf '%#x' $prev_end)"
    prev_end=$((vm + sz)); prev_n="$name"
    case "$name" in
      __TEXT) text_end=$((vm + sz)) ;;
      __DATA_CONST) dc_a=$vm; dc_e=$((vm + sz)) ;;
      __DATA) dd_a=$vm ;;
    esac
  done <<< "$rows"
  [ -n "$dc_a" ] && [ -n "$dd_a" ] || die "$kind: the host has no __DATA_CONST / __DATA (the assembler needs both)"
  for a in $dc_a $dd_a; do
    [ $a -ge $((0x10000000)) ] && [ $((a % 0x4000)) -eq 0 ] || die "$kind: a high segment is at $(printf '%#x' $a): not high on a 16 KiB page (the prebuild must place __DATA_CONST and __DATA with -segaddr)"
  done
  min_high=$dc_a; [ $dd_a -lt $min_high ] && min_high=$dd_a
  gap=$((min_high - text_end))
  [ $gap -ge $((${HOST_GAP_MIN:-0x40000000})) ] || die "$kind: the gap for the game is $(printf '%#x' $gap) bytes ([$(printf '%#x' $text_end), $(printf '%#x' $min_high))), under HOST_GAP_MIN $((${HOST_GAP_MIN:-0x40000000}))"
  [ $gap -le $((${HOST_GAP_MAX:-0x80000000})) ] || die "$kind: the gap for the game is $(printf '%#x' $gap) bytes, over HOST_GAP_MAX $(printf '%#x' $((${HOST_GAP_MAX:-0x80000000}))): dyld takes the whole span and the guest's block no longer fits beside it on an iPhone without the memory entitlements"
  if [ $dc_a -lt $dd_a ]; then
    local room=$((dd_a - dc_e)) need=$((${HOST_DC_MARGIN:-0}))
    [ $room -ge $need ] || die "$kind: __DATA_CONST ends at $(printf '%#x' $dc_e), $(printf '%#x' $room) bytes below __DATA at $(printf '%#x' $dd_a); the margin required is $(printf '%#x' $need) (HOST_DC_MARGIN). Lower DM_DATA_CONST_ADDR (a 16 KiB multiple) and rebuild"
    say "   layout: __TEXT ends $(printf '%#x' $text_end), game gap $(printf '%#x' $gap) bytes, __DATA_CONST $(printf '%#x' $dc_a)-$(printf '%#x' $dc_e) ($(printf '%#x' $((dc_e - dc_a))) bytes), $(printf '%#x' $room) bytes of room below __DATA at $(printf '%#x' $dd_a) (margin required $(printf '%#x' $need))"
  else
    say "   layout: __TEXT ends $(printf '%#x' $text_end), game gap $(printf '%#x' $gap) bytes, __DATA at $(printf '%#x' $dd_a) below __DATA_CONST at $(printf '%#x' $dc_a)"
  fi
  LAYOUT_NOTE="$LAYOUT_NOTE$kind: __DATA_CONST $(printf '%#x' $dc_a) size $(printf '%#x' $((dc_e - dc_a))), __DATA $(printf '%#x' $dd_a), game gap $(printf '%#x' $gap) bytes; "
}
LAYOUT_NOTE=""

# the work folder is ours: refuse anything that is not under it or under $HOST_OUT when cleaning
case "$HOST_WORK" in ""|/|/Users|/Users/*/Documents|"$W"|"$W"/*) die "HOST_WORK=$HOST_WORK is not an acceptable work folder" ;; esac
# HOST_WORK is wiped below (engine/, repo/, logs/): it must not be, or contain, the home directory, this repository, the worktree or the output folder (review r5 L8). A relative path is made absolute first.
case "$HOST_WORK" in /*) ;; *) HOST_WORK="$PWD/$HOST_WORK" ;; esac
HOST_WORK="${HOST_WORK%/}"
for _keep in "$HOME" "$ROOT" "$W" "$HOST_OUT" "$PWD"; do
  [ -n "$_keep" ] || continue
  case "${_keep%/}/" in "$HOST_WORK"/*) die "HOST_WORK=$HOST_WORK is, or contains, $_keep: it would be wiped" ;; esac
done
[ -d "$BASE_ENGINE/dm/host" ] || die "no patched engine at $BASE_ENGINE$( [ "$ENGINE_NEXT" = 1 ] && echo ": run scripts/make-next-base.sh (or set NXPOCKET_ENGINE_BASE)" )"
# the next series is a re-cut of the shipped one: it must still be the shipped one's twin (scripts/check-next-series.sh), or a patch shipped since the cut would silently not be in the host
if [ "$ENGINE_NEXT" = 1 ] && [ "$PATCH_DIR" = "$ROOT/engine-patches-next" ]; then
  if ! "$ROOT/scripts/check-next-series.sh"; then
    [ "${IBUILDER_NEXT_DRIFT_OK:-0}" = 1 ] && say "WARNING: IBUILDER_NEXT_DRIFT_OK=1: building with a next series that is not the shipped one's twin (above)" \
      || die "engine-patches-next/ is not the shipped series re-cut (above): re-cut what drifted, then scripts/check-next-series.sh --record (IBUILDER_NEXT_DRIFT_OK=1 builds anyway)"
  fi
fi
[ -f "$W/load/prebuild_loadable.sh" ] || die "no worktree at $W"
ls "$PATCH_DIR"/0[4567]*.patch >/dev/null 2>&1 || die "no engine-patches/04*.patch in $PATCH_DIR"
xcrun --sdk iphoneos --show-sdk-path >/dev/null 2>&1 || die "no iphoneos SDK (xcrun)"
T0=$SECONDS

# ---------------------------------------------------------------- 1. the engine tree: a clone of the shipped patched tree + engine-patches
say "1. the engine tree: clone of $BASE_ENGINE, engine-patches/04*, paches/0006"
BASE_BEFORE="$(tree_fingerprint "$BASE_ENGINE")"
rm -f "${HOST_WORK:?}/.complete"   # written last: package-ipa.sh packages the tree and the host only from a finished run
rm -rf "${HOST_WORK:?}/engine" "${HOST_WORK:?}/repo" "${HOST_WORK:?}/logs"
rm -f "$HOST_WORK"/exports-*.txt "$HOST_WORK"/imports-*.txt "$HOST_WORK"/strings-*.txt "$HOST_WORK"/build-summary.tsv "$HOST_WORK"/applied-patches.tsv
mkdir -p "$HOST_WORK/logs"
ENGINE="$HOST_WORK/engine"
cp -cR "$BASE_ENGINE" "$ENGINE" 2>/dev/null || { rm -rf "${ENGINE:?}"; cp -R "$BASE_ENGINE" "$ENGINE" || die "cannot copy the engine tree"; }
rm -rf "$ENGINE/.git"; find "$ENGINE" -name __pycache__ -type d -prune -exec rm -rf {} + 2>/dev/null
APPLIED="$HOST_WORK/applied-patches.tsv"; : > "$APPLIED"
for p in "$PATCH_DIR"/0[4567]*.patch; do
  n="$(basename "$p")"
  if ( cd "$ENGINE" && patch -p1 --batch --forward --no-backup-if-mismatch < "$p" ) > "$HOST_WORK/logs/apply-$n.log" 2>&1; then
    printf '%s\t%s\t%s files\n' "$n" "$(sha "$p")" "$(grep -c '^patching file' "$HOST_WORK/logs/apply-$n.log")" >> "$APPLIED"
    say "   applied $n ($(grep -c '^patching file' "$HOST_WORK/logs/apply-$n.log") files; fuzz/offset lines: $(grep -ciE 'fuzz|offset' "$HOST_WORK/logs/apply-$n.log"))"
  else
    cat "$HOST_WORK/logs/apply-$n.log" >&2
    die "$n does not apply to the patched engine ($BASE_ENGINE + the patches before it): stopped, nothing guessed"
  fi
done
[ -z "$(find "$ENGINE" \( -name '*.rej' -o -name '*.orig' \) | head -1)" ] || die "rejected hunks left behind"
P06="$W/paches/0006-guest-as-at.patch"
[ -z "$HOST_PACHES_DIR" ] || { [ -f "$HOST_PACHES_DIR/0006-guest-as-at.patch" ] || die "HOST_PACHES_DIR=$HOST_PACHES_DIR has no 0006-guest-as-at.patch"; P06="$HOST_PACHES_DIR/0006-guest-as-at.patch"; }
( cd "$ENGINE" && patch -p1 --batch --forward --no-backup-if-mismatch < "$P06" ) > "$HOST_WORK/logs/apply-0006.log" 2>&1 || { cat "$HOST_WORK/logs/apply-0006.log" >&2; die "paches/0006 does not apply"; }
grep -q DM_AS_AT "$ENGINE/dm/host/hle_svc.c" || die "paches/0006 applied but DM_AS_AT is not in hle_svc.c"
say "   applied paches/0006-guest-as-at.patch (hle_svc.c: DM_AS_AT)"

# ---------------------------------------------------------------- 2. the shader chain id
say "2. shader chain id"
HDR_CHAIN="$(grep -o 'DMSH_CHAIN "[0-9a-f]*"' "$ENGINE/dm/gfx/nvn/dmsh_chain.h" | cut -d'"' -f2)"
GEN_CHAIN="$( cd "$ENGINE" && python3 -I dm/gfx/tools/dmsh_chain.py --header )"
say "   dmsh_chain.h says $HDR_CHAIN, dmsh_chain.py --header regenerates $GEN_CHAIN, expected $EXPECT_CHAIN"
if [ "$HDR_CHAIN" != "$EXPECT_CHAIN" ] || [ "$GEN_CHAIN" != "$EXPECT_CHAIN" ]; then
  [ "${CHAIN_ANY:-0}" = 1 ] || die "the shader chain id moved ($EXPECT_CHAIN -> header $HDR_CHAIN / regenerated $GEN_CHAIN): every game's shader library would have to be rebuilt. Stopped (CHAIN_ANY=1 to build anyway)"
fi
CHAIN="$HDR_CHAIN"

# ---------------------------------------------------------------- 3. the mirror repo (copies of the worktree's scripts), then the worktree's own recipe
say "3. mirror repo of the worktree's tools/ load/ paches/ (copies) and the decoder archives"
MIR="$HOST_WORK/repo"
mkdir -p "$MIR/paches" "$MIR/out-video"
cp -R "$W/tools" "$MIR/tools"; cp -R "$W/load" "$MIR/load"
if [ -n "$HOST_PACHES_DIR" ] && ls "$ROOT/engine-patches-next/load"/*.patch >/dev/null 2>&1; then
  for p in "$ROOT/engine-patches-next/load"/*.patch; do
    ( cd "$MIR" && patch -p1 --batch --forward --no-backup-if-mismatch < "$p" ) > "$HOST_WORK/logs/apply-load-$(basename "$p").log" 2>&1 || { cat "$HOST_WORK/logs/apply-load-$(basename "$p").log" >&2; die "load patch $(basename "$p") does not apply"; }
    say "   applied load patch $(basename "$p")"
  done
fi
for p in "$W"/paches/*.patch; do [ "$(basename "$p")" = 0006-guest-as-at.patch ] || cp "$p" "$MIR/paches/"; done
if [ -n "$HOST_PACHES_DIR" ]; then for p in "$HOST_PACHES_DIR"/*.patch; do [ "$(basename "$p")" = 0006-guest-as-at.patch ] || cp "$p" "$MIR/paches/"; done; say "   host-level patches re-cut in $HOST_PACHES_DIR replace the worktree's paches/"; fi
# the engine's ShellGlue.m (compiled by the recipe with -I dm/host only) includes dm/ios/Sources/DmRotation.h since the 2026-11 engine: the MIRROR's copy of the recipe gets that include path
# (nothing of the worktree changes), only with HOST_PACHES_DIR (an engine base newer than the shipped one)
if [ -n "$HOST_PACHES_DIR" ]; then
  grep -qF -e '-I"$ENGINE/dm/host" -c "$ENGINE/dm/ios/framework/ShellGlue.m"' "$MIR/load/prebuild_loadable.sh" || die "the recipe's ShellGlue.m compile line is not the one expected (build-host.sh adds -I dm/ios/Sources to it for a newer engine)"
  sed -i '' 's#-I"\$ENGINE/dm/host" -c "\$ENGINE/dm/ios/framework/ShellGlue.m"#-I"\$ENGINE/dm/host" -I"\$ENGINE/dm/ios/Sources" -c "\$ENGINE/dm/ios/framework/ShellGlue.m"#' "$MIR/load/prebuild_loadable.sh"
  grep -qF -e 'dm/ios/Sources" -c "$ENGINE/dm/ios/framework/ShellGlue.m"' "$MIR/load/prebuild_loadable.sh" || die "could not add -I dm/ios/Sources to the mirror recipe's ShellGlue.m compile"
  say "   mirror recipe: ShellGlue.m compiled with -I dm/ios/Sources (DmRotation.h)"
fi
for k in ios sim; do for l in libvpx libdav1d; do
  [ -f "$VIDEO_SRC/$l-$k.a" ] || die "no $VIDEO_SRC/$l-$k.a (the movie decoders are an input, they are not rebuilt here)"
  cp "$VIDEO_SRC/$l-$k.a" "$MIR/out-video/"
done; done
printf '#!/bin/sh\necho "build-host.sh: tools/build_video_ios.sh must not run here (the decoder archives are inputs)" >&2; exit 1\n' > "$MIR/tools/build_video_ios.sh"

OLDHOST_ios="${HOST_OLD_IOS:-$W/out-load-ui/host-prebuilt-loadable-ios.dylib}"; OLDHOST_sim="${HOST_OLD_SIM:-$W/out-load-ui/host-prebuilt-loadable-sim.dylib}"   # HOST_OLD_IOS / HOST_OLD_SIM: compare with another host (e.g. dist/host's)
# the symbols the app resolves from the loaded host (app/gameapp_shim_rust.c host_sym, crates/ibuilder-pipeline/src/sys/boot.rs host_symbol, load/ ShellGlue entries);
# dm_romfs_set_fs_ops is engine-patches/0550 (hle_fs.c: both hosts), resolved by boot.rs before the boot (DirectArchive for .nsp/.xci)
REQ_COMMON="dm_host_probe_boot dm_front_set_layer dm_front_pad_create dm_front_pad_layout dm_front_pad_layout_tv dm_front_tv_attached dm_game_menu dm_gamepad_view dm_glue_start_game dm_glue_present_game dm_glue_focus_event dm_glue_version dmgame_image_marker dm_gfx_suspend dm_audio_suspend dm_romfs_set_fs_ops"
[ "$ENGINE_NEXT" = 1 ] && REQ_COMMON="$REQ_COMMON dm_oodle_open dm_oodle_decode dm_oodle_close"
REQ_ios="$REQ_COMMON nvn_live_set nvn_live_ready"
REQ_sim="$REQ_COMMON"
SUMMARY="$HOST_WORK/build-summary.tsv"; : > "$SUMMARY"
for KIND in "${KINDS[@]}"; do
  case "$KIND" in device) PLAT=ios; WANT_PLATFORM=2; WANT_MINOS=26.0 ;; simulator) PLAT=sim; WANT_PLATFORM=7; WANT_MINOS=27.2 ;; *) die "usage: $0 [device] [simulator]" ;; esac
  say "4. $KIND: load/prebuild_loadable.sh $KIND  (engine $ENGINE, out $HOST_WORK/out-$PLAT)"
  K0=$SECONDS
  rm -rf "${HOST_WORK:?}/out-$PLAT"   # prebuild_loadable.sh compiles the host objects only when its output folder has none: a stale folder would be reused as is
  # External prebuild_loadable.sh / build_host_ios.sh read IOSBUILDER_OUT for their output folder.
  NXPOCKET_ENGINE="$ENGINE" IOSBUILDER_OUT="$HOST_WORK/out-$PLAT" bash "$MIR/load/prebuild_loadable.sh" "$KIND" > "$HOST_WORK/logs/prebuild-$PLAT.log" 2>&1
  rc=$?
  DYL="$HOST_WORK/out-$PLAT/host-prebuilt-loadable-$PLAT.dylib"
  [ $rc -eq 0 ] && [ -f "$DYL" ] || { tail -30 "$HOST_WORK/logs/prebuild-$PLAT.log" >&2; die "prebuild_loadable.sh $KIND failed (rc=$rc), log $HOST_WORK/logs/prebuild-$PLAT.log"; }
  # the recipe turns every symbol the link misses into a generated 'return 0' stand-in: the runtime SPIR-V -> MSL path (vk_spirv_*, SPIRV-Cross, the C++ runtime) must never be one,
  # or a missing libspirv-cross archive silently turns the Vulkan fallback off (C-1.26)
  STUBS="$HOST_WORK/out-$PLAT/embed/gfx_stubs-$PLAT.c"
  if [ -f "$STUBS" ] && grep -E '^long (vk_spirv_|_ZN11spirv_cross|_ZNSt|_ZNKSt|__cxa_|_Znwm|_ZdlPv)' "$STUBS" > "$HOST_WORK/logs/forbidden-stubs-$PLAT.txt"; then
    head -5 "$HOST_WORK/logs/forbidden-stubs-$PLAT.txt" >&2
    die "$KIND: the recipe made stand-ins for SPIR-V/C++ symbols ($(wc -l < "$HOST_WORK/logs/forbidden-stubs-$PLAT.txt" | tr -d ' ')): libspirv-cross-$PLAT.a missing or not linked"
  fi
  ELAPSED=$((SECONDS - K0))
  say "   built $DYL in ${ELAPSED}s ($(stat -f %z "$DYL") bytes); $(grep -m1 'host objects:' "$HOST_WORK/logs/prebuild-$PLAT.log" | sed 's/^-- //'), compiled: $(grep -m1 'compiled OK' "$HOST_WORK/out-$PLAT/host-build-$PLAT.log" 2>/dev/null | sed 's/\x1b\[[0-9;]*m//g')"

  # ------------------------------------------------------------ 5. verification
  GOT_PLATFORM="$(otool -l "$DYL" | grep -A4 LC_BUILD_VERSION | awk '/platform/ {print $2; exit}')"
  GOT_MINOS="$(otool -l "$DYL" | grep -A4 LC_BUILD_VERSION | awk '/minos/ {print $2; exit}')"
  [ "$GOT_PLATFORM" = "$WANT_PLATFORM" ] && [ "$GOT_MINOS" = "$WANT_MINOS" ] || die "$KIND: platform/minos is $GOT_PLATFORM/$GOT_MINOS, want $WANT_PLATFORM/$WANT_MINOS"
  check_layout "$DYL" "$KIND"
  nm -gU "$DYL" | awk '{print $2" "$3}' | sort > "$HOST_WORK/exports-$PLAT.new.txt"
  OLD="$(eval echo "\$OLDHOST_$PLAT")"
  if [ -f "$OLD" ]; then
    nm -gU "$OLD" | awk '{print $2" "$3}' | sort > "$HOST_WORK/exports-$PLAT.old.txt"
    comm -23 "$HOST_WORK/exports-$PLAT.old.txt" "$HOST_WORK/exports-$PLAT.new.txt" > "$HOST_WORK/exports-$PLAT.missing.txt"
    comm -13 "$HOST_WORK/exports-$PLAT.old.txt" "$HOST_WORK/exports-$PLAT.new.txt" > "$HOST_WORK/exports-$PLAT.added.txt"
    # opt-in: HOST_EXPORTS_ALLOW_LOST="sym sym ..." (nm names, with the leading underscore) lists exports a newer engine no longer has and that nothing consumes; they are named in the log, nothing else may be lost
    if [ -n "${HOST_EXPORTS_ALLOW_LOST:-}" ] && [ -s "$HOST_WORK/exports-$PLAT.missing.txt" ]; then
      for s in $HOST_EXPORTS_ALLOW_LOST; do grep -q " $s\$" "$HOST_WORK/exports-$PLAT.missing.txt" && say "   export no longer present (allowed by HOST_EXPORTS_ALLOW_LOST): $s"; done
      awk -v allow="$HOST_EXPORTS_ALLOW_LOST" 'BEGIN { n = split(allow, a, " "); for (i = 1; i <= n; i++) ok[a[i]] = 1 } !($2 in ok)' "$HOST_WORK/exports-$PLAT.missing.txt" > "$HOST_WORK/exports-$PLAT.missing.tmp" && mv "$HOST_WORK/exports-$PLAT.missing.tmp" "$HOST_WORK/exports-$PLAT.missing.txt"
    fi
    [ ! -s "$HOST_WORK/exports-$PLAT.missing.txt" ] || { head -20 "$HOST_WORK/exports-$PLAT.missing.txt" >&2; die "$KIND: exports the old prebuilt had and this one lacks (above)"; }
    say "   exports: old $(wc -l < "$HOST_WORK/exports-$PLAT.old.txt" | tr -d ' ') -> new $(wc -l < "$HOST_WORK/exports-$PLAT.new.txt" | tr -d ' ') (none lost, $(wc -l < "$HOST_WORK/exports-$PLAT.added.txt" | tr -d ' ') added)"
  elif [ "${IBUILDER_NO_OLD_HOST_OK:-0}" = 1 ]; then
    say "   WARNING (IBUILDER_NO_OLD_HOST_OK=1): no old host at $OLD -- export and import comparison skipped"
  else
    die "$KIND: no old host at $OLD to check exports against (set HOST_OLD_IOS/HOST_OLD_SIM, or IBUILDER_NO_OLD_HOST_OK=1 to skip)"
  fi
  if [ -f "$OLD" ]; then   # what the dylib asks of the system: a new import that is not in the system's libraries would stop the dlopen
    nm -u "$OLD" | sort -u > "$HOST_WORK/imports-$PLAT.old.txt"; nm -u "$DYL" | sort -u > "$HOST_WORK/imports-$PLAT.new.txt"
    comm -13 "$HOST_WORK/imports-$PLAT.old.txt" "$HOST_WORK/imports-$PLAT.new.txt" > "$HOST_WORK/imports-$PLAT.added.txt"
    comm -23 "$HOST_WORK/imports-$PLAT.old.txt" "$HOST_WORK/imports-$PLAT.new.txt" > "$HOST_WORK/imports-$PLAT.removed.txt"
  fi
  REQ="$(eval echo "\$REQ_$PLAT")"
  for s in $REQ; do grep -qE " _$s\$" "$HOST_WORK/exports-$PLAT.new.txt" || die "$KIND: the app resolves $s and the host does not export it"; done
  say "   every symbol the app resolves is exported ($(echo $REQ | wc -w | tr -d ' ') checked)"
  STR="$HOST_WORK/strings-$PLAT.txt"; strings -a "$DYL" > "$STR"
  CHAIN_HITS="$(grep -c "^$CHAIN\$" "$STR")"      # dmsh_chain.h's DMSH_CHAIN, a plain string next to the library directory format "b-%s"
  [ "$CHAIN_HITS" -ge 1 ] || die "$KIND: the chain id $CHAIN is not in the dylib's strings"
  # markers: paches/0006 (DM_AS_AT), 0401 (DM_AUDREN_TRACE: both hosts), and on the device host (the simulator has no nvn_mtl.m) 0202/0203 (still there), 0404/0405 ... 0512, 0525 (DM_NVN_TEX_EVICT_IDLE), 0535 (DM_MTL_OPT_SIZE); 0538 below
  for m in DM_AS_AT DM_AUDREN_TRACE; do case " $HOST_MARKERS_SKIP " in *" $m "*) continue ;; esac; grep -q "$m" "$STR" || die "$KIND: marker $m missing from the dylib"; done
  if [ "$PLAT" = ios ]; then for m in DM_PSO_NOWAIT DM_LOW_MEMORY DM_RT_SHARE DM_NVN_UPLOAD_IDLE_MS DM_NVN_UPLOAD_SRC_MB DM_PSO_PREPARE_PERCENT DM_PSO_PREPARE_TAIL DM_PSO_USER_FIRST DM_PSO_TAIL_RESUME DM_PSO_TAIL_HOT DM_NVN_TEX_MIP_SKIP DM_STALL_DUMP DM_NVN_VBUF_CLAMP DM_NVN_PRESENT_KEEP DM_NVN_RENDER_COND DM_PSO_ARCHIVE_NOFRAG DM_TEST_NO_BC DM_NO_BC_GPU DM_NO_BC_ASTC DM_MEM_PRESSURE DM_NVN_TEX_EVICT_IDLE DM_MTL_OPT_SIZE; do case " $HOST_MARKERS_SKIP " in *" $m "*) continue ;; esac; grep -q "$m" "$STR" || die "$KIND: marker $m missing from the dylib"; done; fi
  # a library of another shader chain is refused BY NAME, not read: the two texts the host logs when the folder b-<chain> is missing and when one shader's json says another chain (nvn_mtl.m
  # shmap_read and shader_load; tests t_chain_refuse in the next series): the Rust stage 3 of an older chain must meet these, not a crash (docs/ENGINE-UPSTREAM-SYNC.md)
  if [ "$PLAT" = ios ]; then
    for m in "has translation chain version" "but this host expects" "of this source tree has not been built yet"; do grep -qF -e "$m" "$STR" || die "$KIND: the host's refusal of a library of another chain is not in the dylib (missing: $m)"; done
  fi
  # HOST_ENV_CHECK=1 (the switch sets it): every DM_* switch the app sets (a quoted "DM_..." in crates/, ios-app/, app/) that the old host reads must still be read by this one: a switch the app sets
  # and a new engine dropped would be a silent loss. DM_PROF_<KEY> is the profile key <KEY> (hle_profile.c read_env). HOST_ENV_ALLOW_LOST names switches given up on purpose.
  if [ "$PLAT" = ios ] && [ "${HOST_ENV_CHECK:-0}" = 1 ]; then
    if [ -f "$OLD" ]; then
      OSTR="$HOST_WORK/strings-$PLAT.old.txt"; strings -a "$OLD" > "$OSTR"
      ( cd "$ROOT" && grep -rhoE --exclude-dir=tests --exclude-dir=target --exclude-dir=.build --exclude-dir=node_modules --include='*.rs' --include='*.swift' --include='*.c' --include='*.h' --include='*.m' '"DM_[A-Z0-9_]{3,}"' crates ios-app app contracts 2>/dev/null | tr -d '"' | sort -u ) > "$HOST_WORK/env-keys-app.txt"
      : > "$HOST_WORK/env-keys-lost.txt"; nk=0; nboth=0
      while read -r k; do
        nk=$((nk + 1))
        case "$k" in DM_PROF_*) pat="${k#DM_PROF_}"; mode=-qx ;; *) pat="$k"; mode=-qF ;; esac
        if grep $mode -e "$pat" "$OSTR"; then
          if grep $mode -e "$pat" "$STR"; then nboth=$((nboth + 1)); else case " ${HOST_ENV_ALLOW_LOST:-} " in *" $k "*) say "   switch no longer read (allowed by HOST_ENV_ALLOW_LOST): $k" ;; *) echo "$k" >> "$HOST_WORK/env-keys-lost.txt" ;; esac; fi
        fi
      done < "$HOST_WORK/env-keys-app.txt"
      [ ! -s "$HOST_WORK/env-keys-lost.txt" ] || { cat "$HOST_WORK/env-keys-lost.txt" >&2; die "$KIND: the app sets these switches, the old host read them and this one does not (above): re-add the code in engine-patches-next/ or map the app's setting (docs/ENGINE-UPSTREAM-SYNC.md, section 4)"; }
      say "   app switches: $nk DM_* names set by the app, $nboth read by both hosts, none lost"
    elif [ "${IBUILDER_NO_OLD_HOST_OK:-0}" = 1 ]; then
      say "   WARNING (IBUILDER_NO_OLD_HOST_OK=1): no old host at $OLD -- app DM_* switch check skipped"
    else
      die "$KIND: HOST_ENV_CHECK=1 but no old host at $OLD (set HOST_OLD_IOS, or IBUILDER_NO_OLD_HOST_OK=1 to skip)"
    fi
  fi
  # engine-patches/0538: the GL and Vulkan layers' source mode (dm/gfx/layer_msl.h), on the device host (the simulator host has no GL or Vulkan layer): sh_load's log line of each layer
  if [ "$PLAT" = ios ]; then
    n538="$(grep -c 'shaders from Metal source: %s/<name>.metal, one library per function, compiled at first use (engine-patches/0538' "$STR")"
    [ "$n538" = 2 ] || die "$KIND: engine-patches/0538's source mode is not in both layers (log lines found: $n538, want 2: hle_gl.m and hle_vk.m)"
  fi
  # engine-patches/0535: paches/0007's src_compile makes its options with [MTLCompileOptions new]; on the copy prebuild_loadable.sh patched and compiled, that line must lie between
  # 0535's "#define MTLCompileOptions DmMslCompileOptions" and its #undef, or the libraries compiled from source would not be compiled for size (and not match the app's warm-up)
  if [ "$PLAT" = ios ]; then
    P7SRC="$(ls "$HOST_WORK/out-$PLAT"/patched-src-*/dm/gfx/nvn/nvn_mtl.m 2>/dev/null | head -1)"
    [ -f "$P7SRC" ] || die "$KIND: no copy of nvn_mtl.m patched by paches/0007 under $HOST_WORK/out-$PLAT"
    SPAN="$(awk '/^#define MTLCompileOptions DmMslCompileOptions/ {d = NR} /MTLCompileOptions \*o = \[MTLCompileOptions new\];/ {n++; o = NR} /^#undef MTLCompileOptions/ {u = NR} END {print d + 0, o + 0, u + 0, n + 0}' "$P7SRC")"
    read -r SPAN_D SPAN_O SPAN_U SPAN_N <<< "$SPAN"
    [ "$SPAN_D" -gt 0 ] && [ "$SPAN_N" = 1 ] && [ "$SPAN_D" -lt "$SPAN_O" ] && [ "$SPAN_O" -lt "$SPAN_U" ] || die "$KIND: paches/0007's [MTLCompileOptions new] is not inside engine-patches/0535's span (#define line $SPAN_D, options line $SPAN_O (found $SPAN_N times), #undef line $SPAN_U)"
    say "   paches/0007's src_compile options are 0535's DmMslCompileOptions (lines $SPAN_D < $SPAN_O < $SPAN_U of the patched copy): libraries from source are compiled for size"
    # engine-patches-next/host/0014 ... (nvn_mtl.m after 0009, engine-patches-next/load/0210): each one there was applied to the copy that was compiled
    if [ -n "$HOST_PACHES_DIR" ]; then
      for p in "$HOST_PACHES_DIR"/00[1-9][0-9]-*.patch; do n="$(basename "$p")"; [ -f "$p" ] && [ "${n%%-*}" -ge 14 ] || continue
        grep -q "^+++ b/dm/gfx/nvn/nvn_mtl.m" "$p" || continue
        grep -qF -- "-- paches/$n applied to the copy of nvn_mtl.m" "$HOST_WORK/logs/prebuild-$PLAT.log" || die "$KIND: host-level patch $n is in $HOST_PACHES_DIR but the recipe did not apply it to nvn_mtl.m (engine-patches-next/load/0210 missing?)"
        say "   host-level patch $n applied to the compiled copy of nvn_mtl.m"
      done
    fi
    # engine-patches-next/0548: dm_prep_compile (the app's "Préparer les shaders" oracle) repeats src_compile's options, line for line. The copy that is compiled must say each of the three lines twice
    # (src_compile's and prep_options'), or the preparation fills a cache key the game never asks for. The app's own compile (ios-app ShaderPrep.swift) is checked against this one by tools/prepare/.
    if grep -q 'dm_prep_compile' "$P7SRC"; then
      NORM="$(sed -e 's@//.*$@@' -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//' "$P7SRC")"
      for L in 'o.mathMode = MTLMathModeRelaxed;' 'o.preserveInvariance = YES;' 'if ([text rangeOfString:@"vertex_value<"].location != NSNotFound) { if (@available(iOS 26.0, macOS 26.0, *)) o.languageVersion = MTLLanguageVersion4_0; }'; do
        N="$(printf '%s\n' "$NORM" | grep -cxF -- "$L")"
        [ "$N" = 2 ] || die "$KIND: the src_compile options check: '$L' is said $N times in the host's nvn_mtl.m, want 2 (paches/0007's src_compile and engine-patches-next/0548's prep_options): the preparation would fill another cache key than the game's"
      done
      say "   engine-patches-next/0548's prep_options says what paches/0007's src_compile says (mathMode, invariance, vertex_value language version): the preparation fills the key the game asks for"
    fi
  fi
  printf '%s\t%s\t%s\t%s\t%s\t%s\t%ss\n' "$KIND" "$(basename "$DYL")" "$(stat -f %z "$DYL")" "$(sha "$DYL")" "platform $GOT_PLATFORM minos $GOT_MINOS" "chain id $CHAIN x$CHAIN_HITS in strings" "$ELAPSED" >> "$SUMMARY"
done
# ---------------------------------------------------------------- 5b. optional: the engine's own self-tests that need no game, on this Mac (HOST_TESTS=1; a few minutes)
TESTS_TXT="$HOST_WORK/HOST-TESTS.txt"; rm -f "$TESTS_TXT"
if [ "${HOST_TESTS:-0}" = 1 ]; then
  say "5b. engine self-tests on this Mac (no game files), logs in $HOST_WORK/logs/test-*.log"
  TG=010015100B514000   # the self-tests' game profile: 010015100B514000 = Super Mario Bros. Wonder (no game file is read)
  NJ="$(sysctl -n hw.ncpu 2>/dev/null || echo 4)"
  { echo "engine self-tests run on the built tree ($ENGINE), $(date '+%Y-%m-%d %H:%M:%S'), profile $TG (Super Mario Bros. Wonder), this Mac: $(sysctl -n machdep.cpu.brand_string 2>/dev/null)"
    echo "(commands as .github/workflows/tests.yml of the engine runs them; none needs a game or a key)"; } > "$TESTS_TXT"
  run_t() { local name=$1 t0=$SECONDS; shift
    if ( cd "$ENGINE" && "$@" ) > "$HOST_WORK/logs/test-$name.log" 2>&1; then echo "PASS  $name  ($((SECONDS - t0))s)  $*"; else echo "FAIL  $name  ($((SECONDS - t0))s)  $*"; fi; }
  { run_t host-unit make -C dm/host/tests GAME=$TG -j"$NJ" run
    run_t host-memory make -C dm/host/tests GAME=$TG memory
    run_t cpu-texture make -C dm/gfx/tex/tests run
    for t in rt_recycle_policy gfx_suspend lazy_clear_order zero_colour upload_idle upload_src pso_pending cbs_fault bc_cpu warm_head pso_head pso_user_first pso_binary_archive pso_tail_resume pso_tail_workers pso_warm pso_admission present_rescue res_commit dispatch_pipeline sparse_pool_cache pso_archive present_crop dispatch_zero env_flag mip_skip_limits pool_census stall_watch submit_compile session_reset vbuf_clamp present_keep drop_reasons render_cond_switch pso_archive_nofrag vbuf pull nobc_order bc_astc bc2astc_gpu astc_hw mem_trim dirty_race sbw addr_known file_wire fstep gpu_only_addr pool_chunks pkg_share cpu_tex cpu_storage linear_readback read_owner readback pkg_spare pkg_evict rt_recycle shmap_warm nvn ir_gpu_write present_history tiled_resolve mtl_opt_size vk_msl_src gl_msl_src; do case " ${HOST_TESTS_SKIP:-} " in *" $t "*) echo "SKIP  gfx-$t  (HOST_TESTS_SKIP: the patch that carried this test is not in the series)"; continue ;; esac; run_t "gfx-$t" make -C dm/gfx/tests GAME=$TG check_t_$t; done; for t in ${HOST_TESTS_EXTRA:-}; do run_t "gfx-$t" make -C dm/gfx/tests GAME=$TG check_t_$t; done   # HOST_TESTS_EXTRA: more dm/gfx/tests targets (check_t_<name>), e.g. the memoryless ones
  } | tee -a "$TESTS_TXT" >&2
  { echo "not run: dm/gfx/tests t_geometry_mesh (0408's test; 0520's upstream cases) and t_geometry (0515's part): t_geometry.m reads g_mdi_v, which nvn_mtl.m of the base tree (nxnative a3663659 + 54 NX2Apple patches, before any patch here) does not define: it does not compile there either;"
    echo "         with g_mdi_v renamed to g_mdi_waits in a scratch copy it passes (47 checks). dm/tools/tests/test_x18_select.py (0409): needs the Python module capstone, not installed."; } >> "$TESTS_TXT"
  ! grep -q '^FAIL' "$TESTS_TXT" || die "an engine self-test failed: $TESTS_TXT"
fi
BASE_AFTER="$(tree_fingerprint "$BASE_ENGINE")"
[ "$BASE_BEFORE" = "$BASE_AFTER" ] || die "the read-only base engine tree changed during the build"

# ---------------------------------------------------------------- 6. stage manifest, then publish dylibs + manifest to $HOST_OUT only after every kind and check passed (C-8.2.13)
mkdir -p "$HOST_OUT/previous"
for k in ios sim; do o="$(eval echo "\$OLDHOST_$k")"
  [ -f "$o" ] && [ ! -f "$HOST_OUT/previous/host-prebuilt-loadable-$k.dylib" ] && cp -p "$o" "$HOST_OUT/previous/host-prebuilt-loadable-$k.dylib"
done
# ---------------------------------------------------------------- 6b. the manifest (built in $HOST_WORK first)
say "6. $HOST_OUT/HOST-MANIFEST.txt"
M="$HOST_OUT/HOST-MANIFEST.txt"
M_TMP="$HOST_WORK/HOST-MANIFEST.txt.new"
STAMP="$(dirname "$BASE_ENGINE")/stamp.txt"
{
  echo "HOST-MANIFEST: the engine host dylibs, built $(date '+%Y-%m-%d %H:%M:%S %z') by scripts/build-host.sh"
  echo
  echo "== source tree"
  if [ "$ENGINE_NEXT" = 1 ]; then
    NXD="${NX2APPLE_DIR:-$ROOT/target/engine-sync/nx2apple}"
    echo "NEXT ENGINE (IBUILDER_ENGINE_NEXT=1): nxnative (seedds/nxnative) at $(cat "$NXD/.upstream-ref" 2>/dev/null | tr -d '\n' || echo unknown) + the patches of LNPANDY/NX2Apple $(git -C "$NXD" rev-parse --short HEAD 2>/dev/null || echo unknown) (${NEXT_ENGINE_DESC:-nxnative 12809b7d0fa1 + NX2Apple 3eaf86bc}), then engine-patches-next/base"
  else
  echo "nxnative (seedds/nxnative) base commit: $(cat "$W/out-nx2apple/.upstream-ref" 2>/dev/null | tr -d '\n' || echo unknown)   (2026-11-18 18:25, the 54 NX2Apple patches rebased by hand on it)"
  fi
  echo "engine source HEAD (NX2Apple wrapper rebase): $(head -1 "$STAMP" 2>/dev/null || echo unknown)"
  echo "shipped patched tree: $BASE_ENGINE  (key $STAMP)"
  echo "base tree metadata fingerprint (find|stat|sha256, unchanged by this build): $BASE_AFTER"
  echo "built tree: a clone of it + engine-patches/0[4567]* + paches/0006; shader chain id $CHAIN (dmsh_chain.h = dmsh_chain.py --header = expected $EXPECT_CHAIN)"
  echo
  echo "== patches in the shipped tree (base engine patches, name \\t sha256 prefix; from its stamp)"
  tail -n +3 "$STAMP" 2>/dev/null | sed 's/^/  /'
  echo
  echo "== patches applied by this build, in order (name, sha256, files touched)"
  while IFS="$(printf '\t')" read -r n h f; do echo "  engine-patches/$n  $h  $f"; done < "$APPLIED"
  echo "  paches/0006-guest-as-at.patch  $(sha "$P06")  (dm/host/hle_svc.c, applied to the engine copy)"
  echo "== host-level patches the worktree's load/prebuild_loadable.sh applies to copies of single files (sha256)"
  for p in 0007-msl-source-at-runtime 0008-live-shaders 0009-pso-archive 0012-touch-layout-hook 0013-controllers-players-remap; do echo "  paches/$p.patch  $(sha "${HOST_PACHES_DIR:-$W/paches}/$p.patch")$( [ -n "$HOST_PACHES_DIR" ] && echo "  (re-cut, $HOST_PACHES_DIR)" )"; done
  # engine-patches-next/host/0014 ...: applied to the same copy of nvn_mtl.m after 0009 (engine-patches-next/load/0210)
  [ -z "$HOST_PACHES_DIR" ] || for p in "$HOST_PACHES_DIR"/00[1-9][0-9]-*.patch; do n="$(basename "$p")"; [ -f "$p" ] && [ "${n%%-*}" -ge 14 ] && echo "  paches/$n  $(sha "$p")  (engine-patches-next/host, nvn_mtl.m after 0009)"; done
  if [ "$ENGINE_NEXT" = 1 ]; then
    echo "== load/ and base/ patches (sha256)"
    for p in "$ROOT/engine-patches-next/load"/*.patch; do [ -f "$p" ] && echo "  load/$(basename "$p")  $(sha "$p")"; done
    for p in "$ROOT/engine-patches-next/base"/*.patch; do [ -f "$p" ] && echo "  base/$(basename "$p")  $(sha "$p")"; done
  fi
  echo
  echo "== recipe files (sha256) -- copies of these are run from $MIR"
  for f in load/prebuild_loadable.sh tools/build_host_ios.sh tools/host_probe_entry.c tools/front_stub.c tools/fix_tlv.py load/glue_front_standin.m load/front_pad.m load/front_pads.m load/front_edit.m load/front_capture.m load/front_tv.m; do echo "  $f  $(sha "$W/$f")"; done
  for k in ios sim; do for l in libvpx libdav1d; do echo "  out-video/$l-$k.a (from $VIDEO_SRC)  $(sha "$VIDEO_SRC/$l-$k.a")"; done; done
  echo
  echo "== toolchain"
  echo "  $(xcodebuild -version 2>/dev/null | tr '\n' ' ')"
  echo "  iphoneos SDK $(xcrun --sdk iphoneos --show-sdk-version) ; iphonesimulator SDK $(xcrun --sdk iphonesimulator --show-sdk-version)"
  echo "  $(clang --version | head -1)"
  echo "  $(ld -v 2>&1 | head -1)"
  echo "  python3 $(python3 --version 2>&1 | cut -d' ' -f2) ; $(sw_vers -productName) $(sw_vers -productVersion) ($(uname -m))"
  echo "  targets: device arm64-apple-ios26.0, simulator arm64-apple-ios27.2-simulator (prebuild_loadable.sh's own)"
  echo
  echo "== dylibs (kind, file, bytes, sha256, platform/minos, chain id string count, build seconds)"
  sed 's/^/  /' "$SUMMARY"
  # a run for one kind must not make the manifest forget the other kind's dylib that is still in $HOST_OUT (review r5 L8): it is listed from the file itself, marked as not built by this run
  for k in device simulator; do
    case " ${KINDS[*]} " in *" $k "*) continue ;; esac
    case "$k" in device) kf=ios ;; *) kf=sim ;; esac
    d="$HOST_OUT/host-prebuilt-loadable-$kf.dylib"
    [ -f "$d" ] && printf '  %s\t%s\t%s\t%s\t%s\n' "$k" "$(basename "$d")" "$(stat -f %z "$d")" "$(sha "$d")" "present in $HOST_OUT, NOT built by this run (platform, chain id and timing not re-measured)"
  done
  echo
  echo "== segment layout (the contract with the framework assembler; checked by build-host.sh)"
  echo "  $LAYOUT_NOTE"
  echo
  echo "== exports and imports against the old prebuilt (nm -gU / nm -u)"
  for k in ios sim; do
    [ -f "$HOST_WORK/exports-$k.new.txt" ] || continue
    if [ -f "$HOST_WORK/exports-$k.old.txt" ]; then
      echo "  $k: exports $(wc -l < "$HOST_WORK/exports-$k.old.txt" | tr -d ' ') -> $(wc -l < "$HOST_WORK/exports-$k.new.txt" | tr -d ' '); lost: $(wc -l < "$HOST_WORK/exports-$k.missing.txt" | tr -d ' '); added: $(awk '{printf "%s ", $2}' "$HOST_WORK/exports-$k.added.txt")"
      echo "  $k: imports $(wc -l < "$HOST_WORK/imports-$k.old.txt" | tr -d ' ') -> $(wc -l < "$HOST_WORK/imports-$k.new.txt" | tr -d ' '); new: $(awk '{printf "%s ", $NF}' "$HOST_WORK/imports-$k.added.txt")| gone: $(awk '{printf "%s ", $NF}' "$HOST_WORK/imports-$k.removed.txt")"
    else
      echo "  $k: exports $(wc -l < "$HOST_WORK/exports-$k.new.txt" | tr -d ' ') (no old host comparison: IBUILDER_NO_OLD_HOST_OK=1)"
    fi
  done
  echo "  every symbol the app resolves from the loaded host is exported: device: $REQ_ios"
  echo "                                                                   simulator: $REQ_sim (the simulator host has no nvn_live_set / nvn_live_ready, as before: no nvn_mtl.m there)"
  if [ -f "$TESTS_TXT" ]; then echo; echo "== engine self-tests on this Mac (HOST-TESTS.txt)"; sed 's/^/  /' "$TESTS_TXT"; fi
  echo
  echo "== the old prebuilt hosts these replace (the worktree's, left in place; copies in $HOST_OUT/previous/)"
  for k in ios sim; do o="$(eval echo "\$OLDHOST_$k")"; [ -f "$o" ] && echo "  $o  $(stat -f %z "$o") bytes  $(sha "$o")"
    [ -f "$HOST_OUT/previous/host-prebuilt-loadable-$k.dylib" ] && echo "  previous/host-prebuilt-loadable-$k.dylib  $(stat -f %z "$HOST_OUT/previous/host-prebuilt-loadable-$k.dylib") bytes  $(sha "$HOST_OUT/previous/host-prebuilt-loadable-$k.dylib")"; done
  echo
  echo "Use:  scripts/package-ipa.sh device   (simulator: scripts/package-ipa.sh simulator) takes the host from $HOST_OUT.  Roll back: copy $HOST_OUT/previous/host-prebuilt-loadable-{ios,sim}.dylib back over it."
} > "$M_TMP" || die "failed to write $M_TMP"
for KIND in "${KINDS[@]}"; do
  case "$KIND" in device) PLAT=ios ;; simulator) PLAT=sim ;; esac
  DYL="$HOST_WORK/out-$PLAT/host-prebuilt-loadable-$PLAT.dylib"
  cp "$DYL" "$HOST_OUT/host-prebuilt-loadable-$PLAT.dylib.new" \
    && mv "$HOST_OUT/host-prebuilt-loadable-$PLAT.dylib.new" "$HOST_OUT/host-prebuilt-loadable-$PLAT.dylib" \
    || die "failed to publish $HOST_OUT/host-prebuilt-loadable-$PLAT.dylib"
done
if [ -f "$TESTS_TXT" ]; then
  cp "$TESTS_TXT" "$HOST_OUT/HOST-TESTS.txt.new" \
    && mv "$HOST_OUT/HOST-TESTS.txt.new" "$HOST_OUT/HOST-TESTS.txt" \
    || die "failed to publish $HOST_OUT/HOST-TESTS.txt"
else
  rm -f "$HOST_OUT/HOST-TESTS.txt"
fi
cp "$M_TMP" "$M.new" && mv "$M.new" "$M" || die "failed to publish $M"
date '+%Y-%m-%d %H:%M:%S %z' > "$HOST_WORK/.complete" || die "failed to write $HOST_WORK/.complete"
say "done in $((SECONDS - T0))s: $(ls "$HOST_OUT" | tr '\n' ' ')"
