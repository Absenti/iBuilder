# shellcheck shell=bash
# scripts/lib-bridge-stamp.sh -- what says that dist/frameworks/<kind>/RyujinxShaderBridge.framework is the one THIS checkout builds (sourced, never run): `.bridge-stamp`, beside the framework.
# One definition for the four scripts that write or read it: build-shader-bridge.sh and package-ipa.sh (which builds the bridge again when the stamp differs), make-engine-inputs.sh (which ships the
# stamp with the prebuilt bridge) and fetch-engine-inputs.sh (which refuses a prebuilt bridge of other sources).
#
#   bridge_stamp <repo root> <engine tree> <ENGINE_NEXT 0|1>   `engine_next=<0|1> chain=<shader chain> src=<sha256>`
#
# The hash covers names relative to the two trees and contents, never an absolute path: the same sources give the same stamp on any machine. A missing file counts as "-".
bridge_sources_hash() {
  local root="$1" engine="$2" f
  {
    for f in shader-bridge/RyujinxShaderBridge.csproj scripts/build-shader-bridge.sh; do
      if [ -f "$root/$f" ]; then printf '%s %s\n' "$(shasum -a 256 < "$root/$f" | cut -d' ' -f1)" "$f"; else printf -- '- %s\n' "$f"; fi
    done
    f=dm/gfx/tools/dmsh_xlate/Program.cs
    if [ -f "$engine/$f" ]; then printf '%s %s\n' "$(shasum -a 256 < "$engine/$f" | cut -d' ' -f1)" "$f"; else printf -- '- %s\n' "$f"; fi
    if [ -d "$root/shader-bridge/src" ]; then
      (cd "$root" && find shader-bridge/src -type f ! -name '.*' | LC_ALL=C sort | while IFS= read -r f; do
        printf '%s %s\n' "$(shasum -a 256 < "$f" | cut -d' ' -f1)" "$f"
      done)
    fi
  } | shasum -a 256 | cut -d' ' -f1
}

bridge_stamp() {
  local root="$1" engine="$2" next="$3" chain
  chain="$({ grep -o 'DMSH_CHAIN "[0-9a-f]*"' "$engine/dm/gfx/nvn/dmsh_chain.h" 2>/dev/null || true; } | cut -d'"' -f2)"
  printf 'engine_next=%s chain=%s src=%s\n' "$next" "${chain:-unknown}" "$(bridge_sources_hash "$root" "$engine")"
}
