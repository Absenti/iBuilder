#!/usr/bin/env bash
# build-shader-bridge.sh -- the engine's Switch-shader translator as an iOS NativeAOT framework.
#
# Blueprint section 3.1 #9 and the architecture decision's five rules: TFM net9.0 (never
# net9.0-ios), PublishAot + PublishAotUsingRuntimePack, NativeLib=Shared, flat .framework
# (no Versions/A), Info.plist, install_name @rpath/..., signed before it is embedded.
#
#   scripts/build-shader-bridge.sh [device|simulator|both]     (default: device)
#
# Inputs (never modified in place, copied per run):
#   $ENGINE/dm/gfx/tools/dmsh_xlate/{Program.cs,dmsh_xlate.csproj}
#   $ENGINE/dm/third_party/ryujinx/src/{Ryujinx.Graphics.Shader,Spv.Generator}
#   $ENGINE/dm/third_party/ryujinx/src/Ryujinx.Common/{Utilities,Memory,Pools} files the
#   translator needs (the list below).
#
# Output:
#   dist/frameworks/<device|simulator>/RyujinxShaderBridge.framework
#   dist/frameworks/shader-bridge-<kind>.txt      the build's report (hashes, symbols, platform)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
[ -f "$ROOT/scripts/local.env" ] && . "$ROOT/scripts/local.env"
. "$ROOT/scripts/lib-engine-next.sh"
. "$ROOT/scripts/lib-bridge-stamp.sh"
if [ "$ENGINE_NEXT" = 1 ]; then
  ENGINE="${IBUILDER_ENGINE_DM:-$NEXT_ENGINE_TREE}"
else
  ENGINE="${IBUILDER_ENGINE_DM:-${DEPS_DIR:-$ROOT/target/deps}/engine}"
fi
[ -n "$ENGINE" ] || { echo "build-shader-bridge.sh: no engine tree (run scripts/fetch-deps.sh, or set IBUILDER_ENGINE_DM)" >&2; exit 2; }
ENGINE="${ENGINE%/}"
[ -d "$ENGINE/dm" ] || ENGINE="$ENGINE/engine"
[ -d "$ENGINE/dm" ] || { echo "build-shader-bridge.sh: no dm/ under $ENGINE" >&2; exit 2; }

KIND="${1:-device}"
case "$KIND" in
  device)    RIDS=(ios-arm64) ;;
  simulator) RIDS=(iossimulator-arm64) ;;
  both)      RIDS=(ios-arm64 iossimulator-arm64) ;;
  *) echo "usage: build-shader-bridge.sh [device|simulator|both]" >&2; exit 2 ;;
esac

PROJ="$ROOT/shader-bridge"
GEN="$PROJ/generated"
RYU="$ENGINE/dm/third_party/ryujinx/src"
XT="$ENGINE/dm/gfx/tools/dmsh_xlate"
[ -f "$XT/Program.cs" ] || { echo "build-shader-bridge.sh: no $XT/Program.cs" >&2; exit 2; }
[ -d "$RYU/Ryujinx.Graphics.Shader" ] || { echo "build-shader-bridge.sh: no Ryujinx sources under $RYU" >&2; exit 2; }

say() { printf '\033[1m%s\033[0m\n' "$*" >&2; }

say "1. translator sources -> shader-bridge/generated/ (engine tree untouched)"
rm -rf "$GEN"
mkdir -p "$GEN/ryu/Common/Utilities" "$GEN/ryu/Common/Memory" "$GEN/ryu/Common/Pools"
rsync -a --exclude obj --exclude bin --exclude '._*' --exclude '*.csproj' \
  "$RYU/Ryujinx.Graphics.Shader" "$RYU/Spv.Generator" "$GEN/ryu/"
for f in Utilities/BitUtils.cs Utilities/BitfieldExtensions.cs Pools/ObjectPool.cs \
         Memory/ArrayPtr.cs Memory/IArray.cs Memory/StructArrayHelpers.cs Memory/Ptr.cs Memory/Box.cs; do
  cp "$RYU/Ryujinx.Common/$f" "$GEN/ryu/Common/$f" || { echo "missing Ryujinx.Common/$f" >&2; exit 2; }
done
cp "$XT/Program.cs" "$GEN/Program.src0"
cp "$XT/Program.cs" "$XT/dmsh_xlate.csproj" "$GEN/"
# nxnative f856c78d (chain ce42b3f44d72 on): `--source-sha` prints a constant stamped at build time (dmsh_xlate.csproj's WriteXlateSourceSha target, from dm/tools/native_tools.sh),
# dmsh_chain.py --xlate-source-sha: Program.cs, the csproj and every compiled source of dm/third_party/ryujinx. The bridge compiles its own copy of the sources, so it writes the same
# partial class with the digest of the ENGINE's tree (the files the copy was made from). An older Program.cs embeds its sources instead (src0 / src1 below) and is not partial.
if grep -q 'static partial class SwshXlate' "$GEN/Program.cs"; then
  XSHA="$(cd "$ENGINE/dm/gfx/tools" && python3 -B dmsh_chain.py --xlate-source-sha)" || { echo "build-shader-bridge.sh: dmsh_chain.py --xlate-source-sha failed" >&2; exit 2; }
  [[ "$XSHA" =~ ^[0-9a-f]{16}$ ]] || { echo "build-shader-bridge.sh: '$XSHA' is not a source digest" >&2; exit 2; }
  printf 'internal static partial class SwshXlate { const string SourceSha = "%s"; }\n' "$XSHA" > "$GEN/XlateSourceSha.g.cs"
  echo "  translator source digest $XSHA (stamped as dmsh_xlate's --source-sha)" >&2
fi
# The bridge's own code (src/ShaderMemBatch.cs) calls into the translator's classes, which the engine declares without a modifier (private nested / internal): made `internal`, once each (a
# declaration that already says `internal` is left as it is, so a run on a Program.cs that changed upstream does not produce `internal internal`). A miss is an error, not a silent no-op.
python3 - "$GEN/Program.cs" <<'PY'
import re, sys
p = sys.argv[1]
t = open(p, 'r', encoding='utf-8').read()
def need(pattern, repl, what):
    global t
    if repl in t:   # already so
        return
    if not re.search(pattern, t):
        sys.exit("build-shader-bridge.sh: Program.cs has no " + what + ": the engine's translator changed, update this step")
    t = re.sub(pattern, repl, t, count=1)
need(r'(?<!internal )(?<!public )static partial class SwshXlate\b|(?<!internal )(?<!public )static class SwshXlate\b', 'internal static partial class SwshXlate', 'SwshXlate class')
need(r'(?<!internal )(?<!public )sealed class Accessor\b', 'internal sealed class Accessor', 'Accessor class')
need(r'(?<!internal )(?<!public )static bool UsesFloat64\b', 'internal static bool UsesFloat64', 'UsesFloat64')
need(r'(?<!internal )(?<!public )static class VertexCounterLowering\b', 'internal static class VertexCounterLowering', 'VertexCounterLowering class')
need(r'(?<!internal )(?<!public )static RayTracingProgram ReadRayTracingProgram\b', 'internal static RayTracingProgram ReadRayTracingProgram', 'ReadRayTracingProgram')
open(p, 'w', encoding='utf-8').write(t)
PY
# src/ShaderMemBatch.cs repeats SwshXlate.Main with the files replaced by one blob, and the phone takes that path whenever the bridge exports it. A key Main writes into a
# shader's reflection and the copy does not (row_bias was missing: the host then read a wrapped 1D fetch's offset table with one group instead of two) is a library read
# wrong with no error anywhere: refused here, by name, before anything is published.
python3 - "$GEN/Program.cs" "$PROJ/src/ShaderMemBatch.cs" <<'PY'
import re, sys
prog, mem = (open(f, encoding='utf-8').read() for f in sys.argv[1:3])
m = re.search(r'static int Main\(string\[\] args\)(.*?)Console\.WriteLine\(\$"translated', prog, re.S)
if not m:
    sys.exit("build-shader-bridge.sh: no SwshXlate.Main in Program.cs: the engine's translator changed, update this check")
keys = set(re.findall(r'\["([a-z_0-9]+)"\]', m.group(1)))
keys.discard('code')   # the job's code file: the copy takes the code buffer the caller passed for the key instead
missing = sorted(k for k in keys if '["%s"]' % k not in mem)
if missing:
    sys.exit("build-shader-bridge.sh: src/ShaderMemBatch.cs does not handle what SwshXlate.Main reads or writes: " + ", ".join(missing) + " (port Main's change into it)")
PY
# The one stand-in for Ryujinx.Common (EmbeddedResources) the translator uses is src/XlateCommonShim.cs
# (compiled with src/**/*.cs); the real file needs a NuGet package the bridge does not take.
echo "  $(find "$GEN" -name '*.cs' | wc -l | tr -d ' ') C# files, Program.cs sha256 $(shasum -a 256 "$GEN/Program.cs" | cut -d' ' -f1)" >&2

OUT="$ROOT/dist/frameworks"
mkdir -p "$OUT"
for RID in "${RIDS[@]}"; do
  say "2. dotnet publish -r $RID (NativeAOT shared library)"
  PUB="$PROJ/bin/Release/net9.0/$RID/publish"
  rm -rf "$PUB"
  dotnet publish "$PROJ/RyujinxShaderBridge.csproj" -r "$RID" -c Release -o "$PUB" \
    -nologo -v:minimal > "$PROJ/build-$RID.log" 2>&1 || {
      echo "dotnet publish failed; see $PROJ/build-$RID.log" >&2
      tail -40 "$PROJ/build-$RID.log" >&2
      exit 1
    }
  DYLIB="$PUB/RyujinxShaderBridge.dylib"
  [ -f "$DYLIB" ] || { echo "no dylib at $DYLIB" >&2; ls -la "$PUB" >&2; exit 1; }

  DEST="$OUT/$([ "$RID" = ios-arm64 ] && echo device || echo simulator)"
  FW="$DEST/RyujinxShaderBridge.framework"
  rm -rf "$FW" "$DEST/.bridge-stamp"; mkdir -p "$FW"
  cp "$DYLIB" "$FW/RyujinxShaderBridge"
  chmod +x "$FW/RyujinxShaderBridge"
  cat > "$FW/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>RyujinxShaderBridge</string>
    <key>CFBundleIdentifier</key><string>dev.ibuildernx.shaderbridge</string>
    <key>CFBundleVersion</key><string>1.0</string>
    <key>CFBundleShortVersionString</key><string>0.1.0</string>
    <key>CFBundleExecutable</key><string>RyujinxShaderBridge</string>
    <key>CFBundlePackageType</key><string>FMWK</string>
    <key>MinimumOSVersion</key><string>16.0</string>
    <key>UIDeviceFamily</key><array><integer>1</integer><integer>2</integer></array>
</dict>
</plist>
PLIST

  say "3. install name, strip rpath, sign ($RID)"
  install_name_tool -id @rpath/RyujinxShaderBridge.framework/RyujinxShaderBridge "$FW/RyujinxShaderBridge"
  # The published dylib carries @rpath/RyujinxShaderBridge.dylib as its id: replace it, and drop
  # any leftover rpath that pointed at the build machine.
  otool -l "$FW/RyujinxShaderBridge" | grep -A2 LC_RPATH | grep path: | awk '{print $2}' | while read -r rp; do
    install_name_tool -delete_rpath "$rp" "$FW/RyujinxShaderBridge" 2>/dev/null || true
  done || true
  if command -v ldid >/dev/null 2>&1; then
    ldid -S "$FW/RyujinxShaderBridge"
    SIGNED="ldid -S"
  else
    codesign -f -s - "$FW/RyujinxShaderBridge" >/dev/null 2>&1
    SIGNED="codesign -s - (ldid absent: install it with brew install ldid for device builds)"
  fi

  say "4. verify"
  REPORT="$OUT/shader-bridge-$( [ "$RID" = ios-arm64 ] && echo device || echo simulator ).txt"
  {
    echo "framework        $FW"
    echo "rid              $RID"
    echo "dylib sha256     $(shasum -a 256 "$FW/RyujinxShaderBridge" | cut -d' ' -f1)"
    echo "program.cs sha   $(shasum -a 256 "$GEN/Program.cs" | cut -d' ' -f1)"
    echo "signature        $SIGNED"
    echo "file             $(file -b "$FW/RyujinxShaderBridge")"
    echo "build version    $(otool -l "$FW/RyujinxShaderBridge" | grep -A4 LC_BUILD_VERSION | tr -s ' ' | paste -sd' ' -)"
    echo "install name     $(otool -D "$FW/RyujinxShaderBridge" | tail -1)"
    echo "exports          $(nm -gU "$FW/RyujinxShaderBridge" | grep -E ' _hc_ryujinx_translate| _hyper_shader_bridge_' | tr -s ' ' | paste -sd' ' -)"
  } > "$REPORT"
  cat "$REPORT" >&2
  nm -gU "$FW/RyujinxShaderBridge" | grep ' _hc_ryujinx_translate$' >/dev/null || { echo "hc_ryujinx_translate is not exported" >&2; exit 1; }
  bridge_stamp "$ROOT" "$ENGINE" "$ENGINE_NEXT" > "$DEST/.bridge-stamp"   # last: only a verified framework is stamped
done
say "done: $OUT"
