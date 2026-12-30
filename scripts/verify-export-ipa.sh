#!/usr/bin/env bash
# verify-export-ipa.sh -- what an exported game IPA must be (docs/EXPORT-LIVECONTAINER.md), checked on the archive itself.
#
#   scripts/verify-export-ipa.sh <Name.ipa> [adhoc|identity]
#
# The structural claims of verify-ipa.sh that apply to a player (bundle id, executable, Mach-O architecture, no managed
# runtime, no spawn symbol, memory entitlement in the signature) plus the ones that are the export's own:
#   * a Payload/<Name>.app with its own bundle id (dev.ibuildernx.game.<title id>), the game's name and IBExportedGame;
#   * the archive is sound (`unzip -t`), every file under Payload/, the executable keeps its x bit;
#   * the game is Frameworks/DmGameProbe.framework (Mach-O arm64) and ExportedGame/manifest.tsv says what travels;
#   * every Mach-O is signed; in `adhoc` mode with an ad hoc CodeDirectory, the memory entitlement on the executable, the
#     resource seal and `codesign --verify --strict --deep` clean; in `identity` mode with an Authority (a certificate);
#   * nothing that must not leave the device: no prod.keys / title.keys, no save folder, no embedded.mobileprovision,
#     no stale _CodeSignature of a nested bundle (`adhoc`: a certificate seals each framework again).
# Exit 0 when every claim holds.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
IPA="${1:?usage: verify-export-ipa.sh <ipa> [adhoc|identity]}"
case "$IPA" in /*) ;; *) IPA="$PWD/$IPA" ;; esac
MODE="${2:-adhoc}"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/ibuildernx-verify-export.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

PASS=0; FAIL=0; skipped=0
ok()   { printf '  PASS %s\n' "$1"; PASS=$((PASS+1)); }
bad()  { printf '  FAIL %s\n' "$1"; FAIL=$((FAIL+1)); }
skip() { printf '  SKIP %s -- %s\n' "$1" "$2"; skipped=$((skipped+1)); }
# The claim `$2` is a fixed script text: the values it reads (paths, Info.plist strings) reach it as exported
# variables, never spliced into its code, so a quote in a path or a forged plist value cannot run anything.
# the checks pipe into a plain grep, not grep -q: under pipefail, grep -q can stop before the command has written all, and the check failed now and then
check(){ if bash -o pipefail -c "$2" >/dev/null 2>&1; then ok "$1"; else bad "$1"; fi; }
export IPA WORK APP PLIST TID BID EXE_NAME FW MAN

[ -f "$IPA" ] || { echo "FAIL no such file: $IPA" >&2; exit 1; }
check "the archive is sound (unzip -t)" "unzip -tq \"\$IPA\""
( cd "$WORK" && unzip -q "$IPA" )
check "every entry is under Payload/" "[ \"\$(unzip -Z1 \"\$IPA\" | grep -vc '^Payload/')\" = 0 ]"
APP="$(/usr/bin/find "$WORK/Payload" -maxdepth 1 -name '*.app' -print -quit)"
[ -d "$APP" ] || { echo "FAIL no .app inside the archive" >&2; exit 1; }
check "exactly one .app in Payload/" "[ \"\$(/usr/bin/find \"\$WORK/Payload\" -maxdepth 1 -name '*.app' | wc -l | tr -d ' ')\" = 1 ]"

PLIST="$APP/Info.plist"
TID="$(plutil -extract IBExportedGame raw "$PLIST" 2>/dev/null || true)"
BID="$(plutil -extract CFBundleIdentifier raw "$PLIST" 2>/dev/null || true)"
EXE_NAME="$(plutil -extract CFBundleExecutable raw "$PLIST" 2>/dev/null || true)"
check "Info.plist is readable" "plutil -lint \"\$PLIST\""
check "IBExportedGame is a title id (is '$TID')" "printf '%s' \"\$TID\" | grep -Eq '^[0-9A-F]{16}\$'"
check "bundle id is its own: dev.ibuildernx.game.<title id> (is '$BID')" \
      "[ \"\$BID\" = \"dev.ibuildernx.game.\$(printf '%s' \"\$TID\" | tr 'A-F' 'a-f')\" ]"
check "it is not the app's own bundle id" "[ \"\$BID\" != dev.ibuilder.app ]"
check "the game's name is the display name" "[ -n \"\$(plutil -extract CFBundleDisplayName raw \"\$PLIST\")\" ]"
check "executable $EXE_NAME exists and is executable" "[ -x \"\$APP/\$EXE_NAME\" ]"
check "the executable keeps its x bit in the archive" "unzip -Z \"\$IPA\" | grep -E \"^-rwx.* Payload/[^/]+\\.app/\$EXE_NAME\$\""
check "the app's document types, URL schemes, and background tasks stayed behind" \
      "! plutil -extract CFBundleDocumentTypes raw \"\$PLIST\" && ! plutil -extract CFBundleURLTypes raw \"\$PLIST\" && ! plutil -extract LSApplicationQueriesSchemes raw \"\$PLIST\" && ! plutil -extract BGTaskSchedulerPermittedIdentifiers raw \"\$PLIST\""
check "the executable is arm64" "file -b \"\$APP/\$EXE_NAME\" | grep 'Mach-O 64-bit executable arm64'"
nm -gU "$APP/$EXE_NAME" >"$WORK/exe.syms" 2>/dev/null || true   # a missing or non-Mach-O executable: the checks below FAIL, the run goes on
check "Rust core is linked in the player (ibuilder_version)" "grep -q ' _ibuilder_version$' \"\$WORK/exe.syms\""
check "engine host is embedded (host-prebuilt.dylib)" "[ -f \"\$APP/host-prebuilt.dylib\" ]"
if LICENCES="$(python3 -I "$ROOT/scripts/licenses.py" check "$APP/Licenses" 2>&1)"; then
  ok "the licence texts of what it embeds travel with it (Licenses/)"
else
  bad "the licence texts of what it embeds travel with it ($(printf '%s' "$LICENCES" | head -3 | tr '\n' ' '))"
fi

# ---- the game ------------------------------------------------------------------------------------------------------
FW="$APP/Frameworks/DmGameProbe.framework"
check "the game is Frameworks/DmGameProbe.framework/DmGameProbe (Mach-O arm64 dylib)" \
      "file -b \"\$FW/DmGameProbe\" | grep 'Mach-O 64-bit dynamically linked shared library arm64'"
check "the game framework has its own Info.plist and id" \
      "[ \"\$(plutil -extract CFBundleIdentifier raw \"\$FW/Info.plist\")\" = \"\$BID.DmGameProbe\" ]"
MAN="$APP/ExportedGame/manifest.tsv"
check "ExportedGame/manifest.tsv names the title" "grep -q \"^title_id.\$TID\$\" \"\$MAN\""
check "the manifest says how the game's files travel (romfs full|reference)" "grep -Eq '^romfs.(full|reference)\$' \"\$MAN\""
check "the rewritten modules travel (ExportedGame/extract/flat)" "[ -n \"\$(ls \"\$APP/ExportedGame/extract/flat\" 2>/dev/null)\" ]"
check "the shader library travels (ExportedGame/pack)" "[ -n \"\$(ls \"\$APP/ExportedGame/pack\" 2>/dev/null)\" ]"
if grep -q $'^romfs\tfull$' "$MAN"; then
  check "a full image is DMROMFS1" "head -c 8 \"\$APP/ExportedGame/extract/RomFS.img\" | grep DMROMFS1"
else
  check "the index of a DirectArchive image travels (RomFS.img.sparse + .src)" \
        "head -c 8 \"\$APP/ExportedGame/extract/RomFS.img.sparse\" | grep DMROMFS2 && [ -f \"\$APP/ExportedGame/extract/RomFS.img.src\" ]"
fi
check "the stamp is a player's (no signature=adhoc-export)" \
      "[ -f \"\$APP/ExportedGame/documents/gameapp.framework\" ] && ! grep -q '^signature=' \"\$APP/ExportedGame/documents/gameapp.framework\""

# ---- nothing that must not leave the device -------------------------------------------------------------------------------
check "no prod.keys / title.keys in the archive" "[ \"\$(unzip -Z1 \"\$IPA\" | grep -Eic '(prod|title|dev)\\.keys\$')\" = 0 ]"
check "no save folder in the archive" "[ \"\$(unzip -Z1 \"\$IPA\" | grep -Ec '/games/[^/]+/(save|saves|save_device|snapshots|captures)/|/games/[^/]+/save(_device)?\\.size$')\" = 0 ]"
check "no dotfiles or sessions.json in exported game folder" "[ \"\$(unzip -Z1 \"\$IPA\" | grep -Ec '/games/[^/]+/(\\.|sessions\\.json$)')\" = 0 ]"
check "no embedded.mobileprovision (an installer brings its own)" "[ ! -e \"\$APP/embedded.mobileprovision\" ]"
if [ -n "$(/usr/bin/find "$APP" \( -name '*.dll' -o -name 'libmonosgen*' -o -name 'libcoreclr*' -o -name '*.pdb' \) -print -quit)" ]; then
  bad "no .NET / Mono runtime or managed assembly in the bundle"
else
  ok "no .NET / Mono runtime or managed assembly in the bundle"
fi
# No Mach-O imports a call that starts a process (the list of scripts/lib-spawn.sh, the one the app's own verifier uses). The game framework carries the
# engine host, so it imports what host-prebuilt.dylib does: _popen (the frame capture runs a command; iOS refuses the process).
# shellcheck source=lib-spawn.sh
. "$ROOT/scripts/lib-spawn.sh"
SPAWN_BAD=""
while IFS= read -r f; do
  [ -n "$f" ] || continue
  rel="${f#"$APP"/}"
  if ! spawn_scan "$f"; then
    SPAWN_BAD="$SPAWN_BAD $rel:unreadable"
    continue
  fi
  for sym in $SCAN_HITS; do
    spawn_allow_reason "$rel" "$sym" >/dev/null && continue
    [ "$rel" = Frameworks/DmGameProbe.framework/DmGameProbe ] && [ "$sym" = _popen ] && continue
    SPAWN_BAD="$SPAWN_BAD $rel:$sym"
  done
done <<EOF
$(list_macho "$APP")
EOF
[ -z "$SPAWN_BAD" ] && ok "no process-spawn import in any Mach-O of the bundle" || bad "no process-spawn import in any Mach-O of the bundle ($SPAWN_BAD)"

# ---- signatures ----------------------------------------------------------------------------------------------------------
MACHOS="$(list_macho "$APP")"
NM=0; NBAD=0
while IFS= read -r f; do
  [ -n "$f" ] || continue
  NM=$((NM+1))
  if ! codesign -dv "$f" >/dev/null 2>&1; then NBAD=$((NBAD+1)); echo "    unsigned: ${f#$APP/}"; fi
done <<EOF
$MACHOS
EOF
[ "$NM" -gt 0 ] && [ "$NBAD" -eq 0 ] && ok "every Mach-O is signed ($NM)" || bad "every Mach-O is signed ($NM, $NBAD unsigned)"

ENT="$(codesign -d --entitlements :- "$APP/$EXE_NAME" 2>/dev/null || true)"
case "$ENT" in
  *com.apple.developer.kernel.increased-memory-limit*) ok "the executable's signature carries increased-memory-limit" ;;
  *) if [ "$MODE" = identity ]; then skip "increased-memory-limit in the signature" "identity mode: the entitlements are the signer's (the provisioning profile's)"; else bad "the executable's signature carries increased-memory-limit"; fi ;;
esac

if [ "$MODE" = adhoc ]; then
  check "the executable's signature is ad hoc" "codesign -dv \"\$APP/\$EXE_NAME\" 2>&1 | grep 'flags=0x2(adhoc)'"
  check "its identifier is the bundle id" "codesign -dv \"\$APP/\$EXE_NAME\" 2>&1 | grep \"^Identifier=\$BID\$\""
  check "the Info.plist is bound (Info.plist entries=... not 'not bound')" "! codesign -dv \"\$APP/\$EXE_NAME\" 2>&1 | grep 'Info.plist=not bound'"
  check "the resource seal is there (_CodeSignature/CodeResources)" "[ -f \"\$APP/_CodeSignature/CodeResources\" ]"
  check "codesign --verify --strict --deep on the .app" "codesign --verify --strict --deep \"\$APP\""
  check "no stale _CodeSignature in a nested bundle" "[ -z \"\$(/usr/bin/find \"\$APP/Frameworks\" -name _CodeSignature)\" ]"
else
  check "the signer sealed the game's framework (_CodeSignature/CodeResources)" "[ -f \"\$FW/_CodeSignature/CodeResources\" ]"
  AUTH="$(codesign -dvv "$APP/$EXE_NAME" 2>&1 || true)"
  case "$AUTH" in
    *$'\nAuthority='*) ok "the executable carries an Authority (a certificate)" ;;
    *) bad "the executable carries an Authority (a certificate)" ;;
  esac
  case "$AUTH" in
    *flags=0x2\(adhoc\)*) bad "the signature is not ad hoc" ;;
    *) ok "the signature is not ad hoc" ;;
  esac
fi

echo
echo "  $PASS passed, $FAIL failed, $skipped skipped"
[ "$FAIL" -eq 0 ]
