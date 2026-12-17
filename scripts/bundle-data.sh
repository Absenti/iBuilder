#!/usr/bin/env bash
# bundle-data.sh -- the data the Rust chain reads from inside the app bundle.
#
#   scripts/bundle-data.sh <App.app> [device|simulator]
#
# Nothing here is code: the game tables the profile stage reads, the host sources the hook set is
# derived from, the shared-font stand-ins, and the build identity the chain stamps into a built
# game.  Same inputs the .NET app shipped (scripts/build-app.sh step 5), minus everything that
# only the managed app used.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP="${1:?usage: bundle-data.sh <App.app> [device|simulator]}"
KIND="${2:-device}"
[ -d "$APP" ] || { echo "bundle-data.sh: no $APP" >&2; exit 2; }
[ -f "$ROOT/scripts/local.env" ] && . "$ROOT/scripts/local.env"
. "$ROOT/scripts/lib-engine-next.sh"   # IBUILDER_ENGINE_NEXT=1: the data of the bundle comes from the patched NEXT tree (and the shipped tree, below, only fills what the next one lacks)
ENGINE="${IBUILDER_ENGINE_DM:-${DEPS_DIR:-$ROOT/target/deps}/engine}"
ENGINE="${ENGINE%/}"; [ -d "$ENGINE/dm" ] || ENGINE="$ENGINE/engine"
OLD_ENGINE=""
if [ "$ENGINE_NEXT" = 1 ]; then
  # the game tables, the host sources the hook set is derived from, the settings catalogue and the chain id are the NEXT host's own: the tree build-host.sh patched and linked, not the shipped one's
  OLD_ENGINE="$ENGINE"; ENGINE="${NEXT_ENGINE_TREE%/}"
  [ -d "$ENGINE/dm/games" ] && [ -f "$ENGINE/dm/gfx/nvn/dmsh_chain.h" ] || { echo "bundle-data.sh: IBUILDER_ENGINE_NEXT=1 and no patched next engine tree at $ENGINE: run IBUILDER_ENGINE_NEXT=1 scripts/build-host.sh device first (it leaves the tree in its work folder), or point IBUILDER_ENGINE_NEXT_DM at one" >&2; exit 2; }
  [ -d "$OLD_ENGINE/dm" ] || OLD_ENGINE=""
  printf '  engine NEXT: tables, host sources and chain from %s\n' "$ENGINE" >&2
fi
if [ ! -d "$ENGINE/dm" ]; then
  if [ "${ALLOW_NO_ENGINE:-0}" = 1 ]; then
    echo "bundle-data.sh: no engine tree (ALLOW_NO_ENGINE=1) -- game tables left out" >&2
    exit 0
  fi
  echo "bundle-data.sh: no engine tree (run scripts/fetch-deps.sh, set IBUILDER_ENGINE_DM, or pass ALLOW_NO_ENGINE=1)" >&2
  exit 1
fi

say() { printf '  %s\n' "$*" >&2; }
mkdir -p "$APP/dm/games" "$APP/dm/host" "$APP/dm/gfx/nvn" "$APP/dm/gfx/vk"

[ -f "$ENGINE/dm/games/settings.tsv" ] && cp "$ENGINE/dm/games/settings.tsv" "$APP/dm/games/"
tables=0; carried=""
for p in "$ENGINE"/dm/games/*/game.tsv; do
  [ -f "$p" ] || continue
  d="$(basename "$(dirname "$p")")"
  mkdir -p "$APP/dm/games/$d"; cp "$p" "$APP/dm/games/$d/game.tsv"
  for extra in bf_want.tsv dual_want.tsv geo_mesh.tsv shader_facts_manual.tsv pso_manifest.tsv pso_manifest.tsv.gz shader_seen.tsv bench.tsv gl_capture.tsv; do
    [ -f "$(dirname "$p")/$extra" ] && cp "$(dirname "$p")/$extra" "$APP/dm/games/$d/$extra"
    # NEXT: a table the shipped tree has for this game and the next one does not (upstream dropped dual_want.tsv for its general rule, three games lost a manual-facts or mesh table; v1.5.3
    # dropped bf_want.tsv everywhere and ships the prewarm seed list gzipped, pso_manifest.tsv.gz) is kept: nothing that ships today is left out. The next tree's own table always wins.
    # pso_manifest.tsv.gz goes to the bundle as it is (the next host reads it before pso_manifest.tsv, beside the shader map: nvn_mtl.m pso_manifest_seed_path); the shipped tree's
    # pso_manifest.tsv still comes along for what reads only that name (the Rust pack top-up, stage 3's shader order). 405 MiB once unpacked: never unpacked here.
    if [ -n "$OLD_ENGINE" ] && [ ! -f "$APP/dm/games/$d/$extra" ] && [ -f "$OLD_ENGINE/dm/games/$d/$extra" ]; then
      cp "$OLD_ENGINE/dm/games/$d/$extra" "$APP/dm/games/$d/$extra"; carried="$carried $d/$extra"
    fi
  done
  # this repo's learned tables win over the engine's (same rule as the .NET build); a folder imported from upstream (upstream.txt) only fills what the engine lacks:
  # once the engine registers that game, its own tables win (review C-4)
  for over in "$ROOT/app/game-tables/$d"/*.tsv; do
    [ -f "$over" ] || continue
    [ -f "$ROOT/app/game-tables/$d/upstream.txt" ] && [ -f "$APP/dm/games/$d/$(basename "$over")" ] && continue
    cp "$over" "$APP/dm/games/$d/$(basename "$over")"
  done
  tables=$((tables + 1))
done
# NEXT: a game the shipped tree registers and the next one does not keeps its whole folder of tables (none is known to be in that case: v1.5.3 registers all 187 of the shipped tree's, 376 in all)
if [ -n "$OLD_ENGINE" ]; then
  for p in "$OLD_ENGINE"/dm/games/*/game.tsv; do
    [ -f "$p" ] || continue
    d="$(basename "$(dirname "$p")")"
    [ -f "$ENGINE/dm/games/$d/game.tsv" ] && continue
    mkdir -p "$APP/dm/games/$d"; cp "$p" "$APP/dm/games/$d/game.tsv"
    for extra in bf_want.tsv dual_want.tsv geo_mesh.tsv shader_facts_manual.tsv pso_manifest.tsv pso_manifest.tsv.gz shader_seen.tsv bench.tsv gl_capture.tsv; do
      [ -f "$(dirname "$p")/$extra" ] && cp "$(dirname "$p")/$extra" "$APP/dm/games/$d/$extra"
    done
    for over in "$ROOT/app/game-tables/$d"/*.tsv; do
      [ -f "$over" ] || continue
      [ -f "$ROOT/app/game-tables/$d/upstream.txt" ] && [ -f "$APP/dm/games/$d/$(basename "$over")" ] && continue
      cp "$over" "$APP/dm/games/$d/$(basename "$over")"
    done
    carried="$carried $d/(all)"; tables=$((tables + 1))
  done
fi
for over_dir in "$ROOT"/app/game-tables/*/; do
  d="$(basename "$over_dir")"
  [ -f "$over_dir/game.tsv" ] || continue
  [ -d "$APP/dm/games/$d" ] && continue
  mkdir -p "$APP/dm/games/$d"
  cp "$over_dir"*.tsv "$APP/dm/games/$d/" 2>/dev/null || true
  tables=$((tables + 1))
done
# Prewarm-only game folders: upstream nxnative ships hundreds of dm/games/<tid>/pso_manifest.tsv.gz without a game.tsv
# (games that run with a derived profile still benefit from their bundled prewarm seed list).
pso_only=0
for p in "$ENGINE"/dm/games/*/pso_manifest.tsv.gz; do
  [ -f "$p" ] || continue
  d="$(basename "$(dirname "$p")")"
  [ -f "$APP/dm/games/$d/pso_manifest.tsv.gz" ] && continue
  mkdir -p "$APP/dm/games/$d"
  cp "$p" "$APP/dm/games/$d/pso_manifest.tsv.gz"
  pso_only=$((pso_only + 1))
done
say "game tables: $tables (+ $pso_only pso_manifest-only folders)"
if [ -n "$OLD_ENGINE" ]; then
  say "per-game tables, next tree -> bundle (game.tsv, then the kinds the chain reads), and what the shipped tree had that the next one lacks:"
  for k in game.tsv bf_want.tsv dual_want.tsv geo_mesh.tsv shader_facts_manual.tsv pso_manifest.tsv pso_manifest.tsv.gz shader_seen.tsv bench.tsv gl_capture.tsv; do
    say "  $k: shipped tree $(ls "$OLD_ENGINE"/dm/games/*/"$k" 2>/dev/null | wc -l | tr -d ' '), next tree $(ls "$ENGINE"/dm/games/*/"$k" 2>/dev/null | wc -l | tr -d ' '), bundle $(ls "$APP"/dm/games/*/"$k" 2>/dev/null | wc -l | tr -d ' ')"
  done
  say "  carried from the shipped tree (absent in the next one):${carried:- none}"
fi

cp "$ENGINE/dm/host/"*.c "$APP/dm/host/" 2>/dev/null || true
cp "$ENGINE/dm/gfx/"*.c "$APP/dm/gfx/" 2>/dev/null || true
cp "$ENGINE/dm/gfx/nvn/"*.c "$APP/dm/gfx/nvn/" 2>/dev/null || true
cp "$ENGINE/dm/gfx/vk/"*.m "$APP/dm/gfx/vk/" 2>/dev/null || true
say "host sources: dm/host $(ls "$APP/dm/host" | wc -l | tr -d ' '), dm/gfx/nvn $(ls "$APP/dm/gfx/nvn" | wc -l | tr -d ' ')"

# The shared-font stand-ins: without them a game that waits for the system font never boots.
FONTS=""
for cand in "${FONT_STANDINS_DIR:-}" "$ROOT/dist/font" "$ENGINE/dm/font"; do
  if [ -d "$cand" ] && ls "$cand"/*.ttf >/dev/null 2>&1; then FONTS="$cand"; break; fi
done
if [ -n "$FONTS" ]; then
  mkdir -p "$APP/dm/font"; cp "$FONTS"/*.ttf "$APP/dm/font/"
  # a freely licensed set (scripts/make-free-fonts.py) carries its licence: the OFL asks for it beside the fonts
  for lic in "$FONTS"/LICENSE*; do [ -f "$lic" ] && cp "$lic" "$APP/dm/font/"; done
  say "shared fonts: $(ls "$APP/dm/font"/*.ttf | wc -l | tr -d ' ') from $FONTS"
elif [ "$KIND" = device ] && [ "${ALLOW_NO_FONTS:-0}" != 1 ]; then
  # an IPA without them installs and builds, then a game that waits for the system font (Mario Kart 8 Deluxe) stays on the
  # « Préparation du jeu » screen for ever: refused, unless asked for (ALLOW_NO_FONTS=1)
  echo "FAIL: no shared-font stand-ins (FONT_STANDINS_DIR, dist/font/, the engine's dm/font/): see docs/BUILDING.md, Fonts; ALLOW_NO_FONTS=1 packages without them" >&2
  exit 1
else
  say "shared fonts: none found (a game that waits for the system font will not boot)"
fi

# ---- the build identity the chain stamps into a built game --------------------------------
# The chain is a property of the HOST we ship, not of whatever engine header is at hand: read it
# from the host's own strings (a 12-hex token), and fall back to the engine header only when the
# host says nothing.
TREE_CHAIN="$( { grep -o 'DMSH_CHAIN "[0-9a-f]*"' "$ENGINE/dm/gfx/nvn/dmsh_chain.h" 2>/dev/null || true; } | cut -d'"' -f2)"
CHAIN=""
if [ -f "$APP/host-prebuilt.dylib" ]; then
  if [ -n "$TREE_CHAIN" ] && { strings -a "$APP/host-prebuilt.dylib" 2>/dev/null || true; } | grep -qxF "$TREE_CHAIN"; then
    CHAIN="$TREE_CHAIN"
  elif [ "$ENGINE_NEXT" != 1 ]; then
    CHAIN="$( { strings -a "$APP/host-prebuilt.dylib" 2>/dev/null || true; } | awk '/^[0-9a-f]{12}$/ && !found { print; found = 1 }')"
  fi
fi
if [ "$ENGINE_NEXT" = 1 ]; then
  [ -n "$TREE_CHAIN" ] && [ "$CHAIN" = "$TREE_CHAIN" ] || { echo "bundle-data.sh: the host in the bundle does not carry the next engine tree's shader chain '${TREE_CHAIN:-?}' ($ENGINE): they are not the same build (rebuild the host: IBUILDER_ENGINE_NEXT=1 scripts/build-host.sh device)" >&2; exit 1; }
else
  [ -n "$CHAIN" ] || CHAIN="$TREE_CHAIN"
fi
HOSTSHA="$(shasum -a 256 "$APP/host-prebuilt.dylib" 2>/dev/null | cut -d' ' -f1)"
APP_BUILD="$(date -u +%Y%m%d-%H%M%S)-$(printf '%s' "$HOSTSHA" | cut -c1-8)"
# The framework id: what makes a built game "fresh" after an app update.  Here it is the engine host
# plus the translator chain -- the two things that change what a build produces and how it boots.
FRAMEWORK_ID="$(printf '%s%s' "$HOSTSHA" "$CHAIN" | shasum -a 256 | cut -c1-16)"

# with the next engine the artifact says so, and which chain the Rust stage 3 builds libraries for (absent keys, as before, with the shipped engine: that plist is unchanged)
EXTRA_KEYS=""
[ "$ENGINE_NEXT" = 1 ] && EXTRA_KEYS="
	<key>engine</key><string>next (${NEXT_ENGINE_DESC:-nxnative 12809b7d0fa1 + NX2Apple 3eaf86bc})</string>
	<key>rust_shader_chain</key><string>${NEXT_RUST_CHAIN:-unknown}</string>"
cat > "$APP/HyperBuild.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>app_build</key><string>$APP_BUILD</string>
	<key>framework_id</key><string>$FRAMEWORK_ID</string>
	<key>shader_chain</key><string>$CHAIN</string>
	<key>host_sha256</key><string>$HOSTSHA</string>$EXTRA_KEYS
</dict>
</plist>
PLIST
say "build id $APP_BUILD, framework id $FRAMEWORK_ID, shader chain ${CHAIN:-none}"
