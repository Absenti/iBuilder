#!/usr/bin/env bash
# scripts/lib-engine-next.sh -- the ONE switch between the shipped engine and the next one. Sourced (never run) by build-host.sh, bundle-data.sh and package-ipa.sh,
# after scripts/local.env and with $ROOT set.
#
#   unset / 1 / true           (default: IBUILDER_ENGINE_NEXT:-1) the next base (nxnative c0c465fa + LNPANDY/NX2Apple main 65e00769 + engine-patches-next/base, `scripts/make-next-base.sh`),
#                              engine-patches-next/ instead of engine-patches/, the host-level patches of engine-patches-next/host, shader chain 802d58183c87,
#                              its own work folder (target/host-work-next), its own output folder (dist/host-next: dist/host is never touched),
#                              and the data of the IPA (game tables, host sources, chain id) from the patched tree that build left in the work folder.
#   0 / false / no / off / ""  the shipped engine, exactly as before (none of this file's exports is made).
#
# Defaults only (`${X:-...}`): a variable already in the environment wins, so a single piece can still be pointed elsewhere. docs/BUILDING.md has the commands, docs/ENGINE-UPSTREAM-SYNC.md
# the decisions behind each value.
#
# What this file exports with the switch ON (and ENGINE_NEXT=1 for the scripts to branch on):
#   NXPOCKET_ENGINE_BASE        the next base tree (target/engine-sync/base-next)
#   ENGINE_PATCH_DIR            engine-patches-next/ (04NN / 05NN, name order)
#   HOST_PACHES_DIR             engine-patches-next/host (paches/0006 .. 0013 re-cut; 0014 and up: iBuilderNX, nvn_mtl.m after 0009, engine-patches-next/load/0210)
#   EXPECT_CHAIN                802d58183c87, the pin's shader chain (1c374d88f11f on 3eaf86bc)
#   HOST_WORK / HOST_OUT        target/host-work-next / dist/host-next
#   DM_DATA_ADDR                0x30000000: the host's __DATA. dyld takes the image's whole span in ONE piece, the unused gap included, and an iPhone app without the memory entitlements (LiveContainer)
#                               has one 6.00 GB hole for the image AND the guest's 5 GB block: at the recipe's 0x80000000 the image took 2.04 GB and 3.96 GB were left ("reserve guest AS", 2026-12-16)
#   DM_DATA_CONST_ADDR          0x2ff80000: the host's __DATA_CONST, right below __DATA; build-host.sh checks the layout
#   HOST_GAP_MIN / HOST_GAP_MAX the gap left for the game: 640 MB at least (the largest framework built so far is 195 MB), 800 MB at most (over it the 5 GB block no longer fits beside the image)
#   HOST_DC_MARGIN              the room that must stay free between __DATA_CONST's end and __DATA (0x10000)
#   HOST_MARKERS_SKIP           the switches of patches that are not in the next series (DM_NO_BC_GPU: engine-patches/0510, replaced by NX2Apple 0081)
#   HOST_EXPORTS_ALLOW_LOST     the internal exports of the shipped host that the next one no longer has (none used by the app, load/ or contracts/)
#   HOST_ENV_CHECK=1            build-host.sh checks that every DM_* switch the app sets is still read by the host
#   HOST_TESTS_SKIP / _EXTRA    (with HOST_TESTS=1) the shipped tests whose patch is not in the series, and the ones the next series adds
#   HOST_OLD_IOS / HOST_OLD_SIM the shipped hosts, to say what the next one lost
# and what the other scripts read: NEXT_HOST_DIR (where the hosts are), NEXT_ENGINE_TREE (the patched tree whose tables and sources go to the bundle) and NEXT_RUST_CHAIN (the chain the Rust stage 3
# builds libraries for, scripts/rust-shader-chain.txt: package-ipa.sh refuses a host whose chain it is not).
ENGINE_NEXT=0
case "${IBUILDER_ENGINE_NEXT:-1}" in
  1|true|TRUE|yes|YES|on|ON) ENGINE_NEXT=1 ;;
  0|false|FALSE|no|NO|off|OFF|"") ENGINE_NEXT=0 ;;
  *) echo "FAIL: IBUILDER_ENGINE_NEXT='${IBUILDER_ENGINE_NEXT}' is not 1 or 0" >&2; exit 2 ;;
esac
export ENGINE_NEXT
if [ "$ENGINE_NEXT" = 1 ]; then
  : "${ROOT:?lib-engine-next.sh is sourced with ROOT set}"
  export NXPOCKET_ENGINE_BASE="${NXPOCKET_ENGINE_BASE:-$ROOT/target/engine-sync/base-next}"
  export ENGINE_PATCH_DIR="${ENGINE_PATCH_DIR:-$ROOT/engine-patches-next}"
  export HOST_PACHES_DIR="${HOST_PACHES_DIR:-$ROOT/engine-patches-next/host}"
  export EXPECT_CHAIN="${EXPECT_CHAIN:-802d58183c87}"
  export HOST_WORK="${HOST_WORK:-$ROOT/target/host-work-next}"
  export HOST_OUT="${HOST_OUT:-$ROOT/dist/host-next}"
  export DM_DATA_ADDR="${DM_DATA_ADDR:-0x30000000}"
  export DM_DATA_CONST_ADDR="${DM_DATA_CONST_ADDR:-0x2ff80000}"
  export HOST_GAP_MIN="${HOST_GAP_MIN:-0x28000000}"
  export HOST_GAP_MAX="${HOST_GAP_MAX:-0x32000000}"
  export HOST_DC_MARGIN="${HOST_DC_MARGIN:-0x10000}"
  export HOST_MARKERS_SKIP="${HOST_MARKERS_SKIP:-DM_NO_BC_GPU}"
  export HOST_ENV_CHECK="${HOST_ENV_CHECK:-1}"
  # exports of the shipped host the next one no longer has, none of them used by the app, the glue (load/) or contracts/ (grep, 2026-11-29): internal symbols a newer engine renamed or removed.
  # _mtl_drain, _mtl_present_screen_wait, _mtl_snap_acquire_wait: SIMULATOR host only: stand-ins the recipe generates for device-only nvn_mtl.m functions the sources still referenced; the next engine's
  # simulator sources no longer reference them (they are real exports of the device host, which has nvn_mtl.m).
  # mtl_mem_pressure_request / _tick were engine-patches/0512's exports: the next series keeps the watermark (0549) but not the app-callable request, which nothing calls (docs/ENGINE-UPSTREAM-SYNC.md)
  # v1.5.3 (nxnative 2b67b381): _dm_fs_clone_committed, _guest_thread_set_id, _own_notes_take are internal symbols removed/renamed upstream (none consumed by app, load/ or contracts/).
  # v1.5.4 (nxnative 100a5f2f): _mtl_set_present_fill, _own_alias_takeover_gen are internal symbols removed/made static upstream (none consumed by app, load/ or contracts/).
  # fdbc3d0d (NX2Apple ee669d76): _mtl_pool_add (SIMULATOR host only: stand-in no longer referenced by simulator sources; real export on device host).
  export HOST_EXPORTS_ALLOW_LOST="${HOST_EXPORTS_ALLOW_LOST:-_OBJC_IVAR_\$_NvShader.fn_d _dm_guest_clock_advanced _dm_haptics_apple_controller_locality _dm_haptics_has_output _dm_vi_override_layer _mtl_mem_pressure_request _mtl_mem_pressure_tick _pg_commit_ext _pg_sub_begin_ext _mtl_drain _mtl_present_screen_wait _mtl_snap_acquire_wait _mtl_pool_add _dm_fs_clone_committed _guest_thread_set_id _own_notes_take _mtl_set_present_fill _own_alias_takeover_gen}"
  # switches the app sets that the next host does not carry a string for, each looked at (docs/ENGINE-UPSTREAM-SYNC.md, section 4):
  # DM_NVN_MFX_DIRECT: the app sets it with HYPER_EXP_METALFX_UPSCALER (crates/hc-flags engine_env, ios-app MetalFXPlan), but it only feeds the game's-own-upscaler-through-MetalFX path
  # (up_mfx_encode), which is compiled behind DM_GAME_UPSCALER_N, and the generic host is built against a synthetic profile where that is 0 (host-gen/inc/game_profile.h, shipped host and next
  # host alike): the path is unreachable in both, the shipped host only kept the string. The live path of the flag, DM_PRESENT_UPSCALE=metalfx (the present pass), is read by the next host.
  export HOST_ENV_ALLOW_LOST="${HOST_ENV_ALLOW_LOST:-DM_NVN_MFX_DIRECT}"
  # the reference hosts to compare exports/switches against: prefer dist/host, else $HOST_OUT/previous (build-host.sh fails if none exists unless IBUILDER_NO_OLD_HOST_OK=1)
  if [ -z "${HOST_OLD_IOS:-}" ]; then
    if [ -f "$ROOT/dist/host/host-prebuilt-loadable-ios.dylib" ]; then
      export HOST_OLD_IOS="$ROOT/dist/host/host-prebuilt-loadable-ios.dylib"
    elif [ -f "$HOST_OUT/previous/host-prebuilt-loadable-ios.dylib" ]; then
      export HOST_OLD_IOS="$HOST_OUT/previous/host-prebuilt-loadable-ios.dylib"
    fi
  fi
  if [ -z "${HOST_OLD_SIM:-}" ]; then
    if [ -f "$ROOT/dist/host/host-prebuilt-loadable-sim.dylib" ]; then
      export HOST_OLD_SIM="$ROOT/dist/host/host-prebuilt-loadable-sim.dylib"
    elif [ -f "$HOST_OUT/previous/host-prebuilt-loadable-sim.dylib" ]; then
      export HOST_OLD_SIM="$HOST_OUT/previous/host-prebuilt-loadable-sim.dylib"
    fi
  fi
  if [ "${HOST_TESTS:-0}" = 1 ] && [ -z "${HOST_TESTS_SKIP:-}" ]; then
    # the shipped list's graphics tests whose source is not in the next tree: the patches that carried them are replaced by upstream's (0501 -> t_mip_skip, 0510 / 0511 -> t_bc_cpu, t_astc_hw,
    # t_bc2astc_gpu) or reduced (0512 -> 0549's t_mem_headroom)
    export HOST_TESTS_SKIP="mip_skip_limits nobc_order bc_astc mem_trim"
    # vk_spirv: upstream 1b7ed330's runtime SPIR-V -> MSL translator, which the iOS host links since engine-patches-next/load/0211
    export HOST_TESTS_EXTRA="${HOST_TESTS_EXTRA:-ms_fuse memless memless_ab mem_headroom chain_refuse prep_libs oom_relief pso_skip_safe present_rcas pso_warm_stall pso_seed_gz perf_tuning vk_spirv}"
  fi
  export NEXT_HOST_DIR="$HOST_OUT"
  export NEXT_ENGINE_DESC="${NEXT_ENGINE_DESC:-nxnative c0c465fae981 + NX2Apple 65e00769}"
  # the patched tree build-host.sh leaves in its work folder: base + engine-patches-next + paches/0006. IBUILDER_ENGINE_NEXT_DM points the data of the bundle at another one (IBUILDER_ENGINE_DM, which
  # names the SHIPPED engine's tree, is not read with the switch on)
  export NEXT_ENGINE_TREE="${IBUILDER_ENGINE_NEXT_DM:-$HOST_WORK/engine}"
  # the shader chain the Rust stage 3 (crates/ibuilder-shader*) implements: scripts/rust-shader-chain.txt, which the port of the chain to the next engine changes to the next host's (1c374d88f11f since NX2Apple main 3eaf86bc, 2026-12-10; ce42b3f44d72 before)
  export NEXT_RUST_CHAIN="${IBUILDER_RUST_CHAIN:-$(grep -v '^#' "$ROOT/scripts/rust-shader-chain.txt" 2>/dev/null | head -1 | tr -d '[:space:]')}"
fi
