#!/bin/bash
# bridge-engine.sh <engine tree> <out dir>: an engine-shaped folder whose dm/gfx/tools/dmsh_xlate_bin/dmsh_xlate is the APP's translator (the NativeAOT shader bridge, shader-bridge/,
# published for osx-arm64 from the sources scripts/build-shader-bridge.sh copied into shader-bridge/generated/) behind tools/chain-port/bridge-cli.c, and spirv-cross the engine's.
# `shaderbuild --engine <out dir>` then translates with the bridge's code: a library identical to one translated by the engine's own dmsh_xlate proves the two translators agree.
# Run scripts/build-shader-bridge.sh first (it fills shader-bridge/generated/ from the engine tree it is given).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
E=${1:?engine tree}; O=${2:?out dir}
[ -f "$ROOT/shader-bridge/generated/Program.cs" ] || { echo "no shader-bridge/generated: run scripts/build-shader-bridge.sh" >&2; exit 2; }
mkdir -p "$O/pub" "$O/dm/gfx/tools/dmsh_xlate_bin" "$O/dm/gfx/tools/spirv_cross_bin"
dotnet publish "$ROOT/shader-bridge/RyujinxShaderBridge.csproj" -r osx-arm64 -c Release -o "$O/pub" -nologo -v:minimal > "$O/publish.log" 2>&1 || { tail -30 "$O/publish.log" >&2; exit 1; }
rm -rf "$ROOT/shader-bridge/bin" "$ROOT/shader-bridge/obj"   # the iOS publishes rebuild their own
cc -O2 -o "$O/bridge-cli" "$ROOT/tools/chain-port/bridge-cli.c"
printf '#!/bin/sh\nexec "%s" "%s" "$@"\n' "$O/bridge-cli" "$O/pub/RyujinxShaderBridge.dylib" > "$O/dm/gfx/tools/dmsh_xlate_bin/dmsh_xlate"
chmod +x "$O/dm/gfx/tools/dmsh_xlate_bin/dmsh_xlate"
ln -sf "$E/dm/gfx/tools/spirv_cross_bin/spirv-cross" "$O/dm/gfx/tools/spirv_cross_bin/spirv-cross"
echo "bridge translator: $("$O/dm/gfx/tools/dmsh_xlate_bin/dmsh_xlate" --source-sha) (the engine's dmsh_xlate: $("$E/dm/gfx/tools/dmsh_xlate_bin/dmsh_xlate" --source-sha))"
