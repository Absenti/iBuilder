#!/usr/bin/env bash
# verify-ipa.sh -- what an iBuilderNX artifact must be, checked on the archive or the .app itself.
#
#   scripts/verify-ipa.sh <ipa|app> [device|simulator]
#
# Every line is a claim about the artifact, not about the source tree:
#   * the bundle carries dev.ibuilder.app and the iBuilderNX display name;
#   * Documents are visible (UIFileSharingEnabled + LSSupportsOpeningDocumentsInPlace);
#   * the Rust core is linked (ibuilder_* symbols in the executable);
#   * the shader bridge is embedded as an iOS framework with our install name, and is NOT in the
#     executable's load commands (link: false -- dyld must not pull .NET in at launch);
#   * no .NET / Mono runtime and no managed assembly is in the bundle;
#   * the signature carries the increased-memory-limit entitlement;
#   * the data a build reads is in it (HyperBuild.plist, dm/: scripts/bundle-data.sh);
#   * the licence texts of what it embeds travel with it (Licenses/, scripts/licenses.py);
#   * when the IPA carries games (SlotGames/), each one has its metadata, and the installer tests
#     for an existing title id before it copies (a reinstall keeps Documents/, saves included).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ARTIFACT="${1:?usage: verify-ipa.sh <ipa|app> [device|simulator]}"
# Absolute: the .ipa is unzipped from a scratch directory below.
case "$ARTIFACT" in /*) ;; *) ARTIFACT="$PWD/$ARTIFACT" ;; esac
KIND="${2:-device}"
# A Light build ships without the shader bridge on purpose: the four bridge claims are then stated,
# not silently dropped.
VARIANT="${3:-${VARIANT:-full}}"
EXPECT_ID="dev.ibuilder.app"
EXPECT_NAME="iBuilderNX"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/ibuildernx-verify.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

case "$ARTIFACT" in
  *.ipa) ( cd "$WORK" && unzip -q "$ARTIFACT" ) ; APP="$(/usr/bin/find "$WORK/Payload" -maxdepth 1 -name '*.app' -print -quit)" ;;
  *.app) APP="$ARTIFACT" ;;
  *) echo "verify-ipa.sh: not an .ipa or .app: $ARTIFACT" >&2; exit 2 ;;
esac
[ -d "$APP" ] || { echo "FAIL no .app inside the artifact" >&2; exit 1; }

PASS=0; FAIL=0
ok()   { printf '  PASS %s\n' "$1"; PASS=$((PASS+1)); }
bad()  { printf '  FAIL %s\n' "$1"; FAIL=$((FAIL+1)); }
# The claim `$2` is a fixed script text: the values it reads (paths, Info.plist strings) reach it as exported
# variables, never spliced into its code, so a quote in a path or a forged plist value cannot run anything.
check(){ if bash -o pipefail -c "$2" >/dev/null 2>&1; then ok "$1"; else bad "$1"; fi; }
export APP WORK PLIST CFBV LASTV EXE EXE_SYMS FWBIN
skip(){ printf '  SKIP %s -- %s\n' "$1" "$2"; skipped=$((skipped+1)); }
skipped=0

PLIST="$APP/Info.plist"
check "bundle id is $EXPECT_ID" \
      "[ \"\$(plutil -extract CFBundleIdentifier raw \"\$PLIST\")\" = '$EXPECT_ID' ]"
check "display name is $EXPECT_NAME" \
      "[ \"\$(plutil -extract CFBundleDisplayName raw \"\$PLIST\")\" = '$EXPECT_NAME' ]"
check "Documents are visible in Files" \
      "[ \"\$(plutil -extract UIFileSharingEnabled raw \"\$PLIST\")\" = true ]"
check "Documents open in place" \
      "[ \"\$(plutil -extract LSSupportsOpeningDocumentsInPlace raw \"\$PLIST\")\" = true ]"

# CFBundleVersion: installd rejects a downgrade of the same bundle id (what SideStore/FlareStore
# do to keep Documents/), so it must be a real number and never below the last one packaged here.
CFBV="$(plutil -extract CFBundleVersion raw "$PLIST" 2>/dev/null || true)"
LASTV="$(tr -dc '0-9' < "$ROOT/dist/.last-bundle-version-$KIND" 2>/dev/null || true)"
check "CFBundleVersion is a plain numeric/dotted version (is '$CFBV')" \
      "printf '%s' \"\$CFBV\" | grep -Eq '^[0-9]+(\\.[0-9]+){0,2}\$'"
if [ -z "$LASTV" ]; then
  skip "CFBundleVersion not below the last packaged" "no dist/.last-bundle-version-$KIND here"
else
  check "CFBundleVersion $CFBV is not below the last packaged ($LASTV)" \
        "printf '%s' \"\$CFBV\" | grep -Eq '^[0-9]+\$' && [ \"\$CFBV\" -ge \"\$LASTV\" ]"
fi

EXE="$APP/HyperCore"
check "executable HyperCore exists" "[ -x \"\$EXE\" ]"
# The executable's symbols, listed ONCE into a file: `nm | grep -q` under pipefail fails at random on a large
# binary (grep exits at the first match, nm gets SIGPIPE and the pipeline reports it), which made a linked
# shim read as missing.
EXE_SYMS="$WORK/exe_syms.txt"; nm -gU "$EXE" > "$EXE_SYMS" 2>/dev/null || true
check "Rust core is linked (ibuilder_version)" "grep -q ' _ibuilder_version$' \"\$EXE_SYMS\""
check "Rust core exposes the flags ABI" "grep -q ' _ibuilder_flags_save$' \"\$EXE_SYMS\""
check "C shim is linked (SPIRV-Cross, zsign, glslang)" \
      "grep -q ' _gameapp_spirv_cross$' \"\$EXE_SYMS\" && grep -q ' _gameapp_sign$' \"\$EXE_SYMS\""
check "OpenSSL.framework is embedded" "[ -f \"\$APP/Frameworks/OpenSSL.framework/OpenSSL\" ]"

check "engine host is embedded (host-prebuilt.dylib)" "[ -f \"\$APP/host-prebuilt.dylib\" ]"

# What a build reads in the bundle (scripts/bundle-data.sh, which goes on without them under ALLOW_NO_ENGINE=1): without the shader chain of HyperBuild.plist no shader is translated, without the
# tables no game has its profile, and the app says neither before a game is built.
if [ "$KIND" = simulator ] && [ ! -d "$APP/dm/games" ]; then
  skip "the data a build reads is in it" "no dm/games (ALLOW_NO_ENGINE=1)"
else
  check "the data a build reads is in it (HyperBuild.plist, game tables, settings, host hooks)" \
        "plutil -extract shader_chain raw \"\$APP/HyperBuild.plist\" | grep -Eq '^[0-9a-f]{12}\$' && [ -s \"\$APP/dm/games/settings.tsv\" ] && [ -n \"\$(/usr/bin/find \"\$APP/dm/games\" -name game.tsv -print -quit)\" ] && [ -n \"\$(/usr/bin/find \"\$APP/dm/host\" -name '*.c' -print -quit)\" ]"
fi

# The licences ask for their text beside what they cover: a component without one, or no list at all, is a failed artifact.
if LICENCES="$(python3 -I "$ROOT/scripts/licenses.py" check "$APP/Licenses" 2>&1)"; then
  ok "the licence texts of what it embeds are in it (Licenses/, $(/usr/bin/find "$APP/Licenses" -name '*.txt' | wc -l | tr -d ' ') texts)"
else
  bad "the licence texts of what it embeds are in it ($(printf '%s' "$LICENCES" | head -3 | tr '\n' ' '))"
fi

# The seed lists are published beside the app, not in it: its index must be whole, and none may be left in the bundle (68 MB). A build that keeps them (bundle-data.sh, SEED_LISTS_IN_IPA) has no index.
if [ ! -d "$APP/dm/games" ]; then
  skip "the seed lists are out of the app" "no dm/games (ALLOW_NO_ENGINE=1)"
elif [ ! -f "$APP/dm/games/pso_lists.tsv" ] && [ -n "$(/usr/bin/find "$APP/dm/games" -name 'pso_manifest.tsv*' -print -quit)" ]; then
  skip "the seed lists are out of the app" "they are in it (SEED_LISTS_IN_IPA=1, or their file is not online): nothing to publish"
elif LISTS="$(python3 -I "$ROOT/scripts/seed-lists.py" check "$APP/dm/games" 2>&1)"; then
  ok "the seed lists are out of the app (${LISTS#seed-lists: })"
else
  bad "the seed lists are out of the app (${LISTS#seed-lists: })"
fi

# ---- the games the IPA carries (SlotGames/) --------------------------------------------------
# Present only when the packaging script was asked for them: an IPA without a slot is not a failure,
# so the claim is stated as SKIP rather than left out.
SLOTROOT="$APP/SlotGames"
if [ -d "$SLOTROOT" ]; then
  SLOT_IDS="$(/usr/bin/find "$SLOTROOT" -mindepth 1 -maxdepth 1 -type d ! -name '.*' -exec basename {} \; 2>/dev/null | sort | tr '\n' ' ' | sed 's/[[:space:]]*$//')"
  SLOT_BAD=""
  SLOT_SEEN=0
  for id in $SLOT_IDS; do
    d="$SLOTROOT/$id"
    SLOT_SEEN=$((SLOT_SEEN + 1))
    if [ ! -f "$d/game.tsv" ] && [ ! -f "$d/name.txt" ]; then SLOT_BAD="$SLOT_BAD $id(sans game.tsv ni name.txt)"; fi
    for fwb in "$d"/*.framework; do
      [ -d "$fwb" ] || continue
      [ -f "$fwb/$(basename "$fwb" .framework)" ] || SLOT_BAD="$SLOT_BAD $id(framework vide)"
    done
  done
  if [ "$SLOT_SEEN" -eq 0 ]; then
    bad "slot games embedded (SlotGames/ est vide)"
  elif [ -n "$SLOT_BAD" ]; then
    bad "slot games embedded (${SLOT_BAD# })"
  else
    ok "slot games embedded ($SLOT_SEEN: $SLOT_IDS)"
  fi
else
  skip "slot games embedded" "aucun SlotGames/ dans cette IPA"
fi

# The copy at launch must test for an existing title id BEFORE it writes: Documents/ survives a
# reinstall, so a blind copy would lose the saves.  The artifact cannot show that ordering -- it
# lives in the installer's source -- so this one check reads the source.
SLOT_SRC="$ROOT/ios-app/HyperCore/System/SlotGames.swift"
if [ ! -f "$SLOT_SRC" ]; then
  skip "slot games do not overwrite Documents" "source absente (vérification statique hors dépôt)"
else
  GUARD_LINE="$(grep -n 'guard !fm.fileExists(atPath: dest.path)' "$SLOT_SRC" | head -1 | cut -d: -f1)"
  COPY_LINE="$(grep -n 'try install(slot, at: dest)' "$SLOT_SRC" | head -1 | cut -d: -f1)"
  FW_GUARD_LINE="$(grep -n 'guard !fm.fileExists(atPath: target.path)' "$SLOT_SRC" | head -1 | cut -d: -f1)"
  FW_COPY_LINE="$(grep -n 'moveItem(at: source, to: target)' "$SLOT_SRC" | head -1 | cut -d: -f1)"
  if [ -n "$GUARD_LINE" ] && [ -n "$COPY_LINE" ] && [ "$GUARD_LINE" -lt "$COPY_LINE" ] && \
     [ -n "$FW_GUARD_LINE" ] && [ -n "$FW_COPY_LINE" ] && [ "$FW_GUARD_LINE" -lt "$FW_COPY_LINE" ]; then
    ok "slot games do not overwrite Documents (existence tested before the copy)"
  else
    bad "slot games do not overwrite Documents (copie sans test d'existence)"
  fi
fi
FWBIN="$APP/Frameworks/RyujinxShaderBridge.framework/RyujinxShaderBridge"
if [ "$VARIANT" = light ]; then
  skip "shader bridge is embedded" "variante Light: absent par construction"
  skip "shader bridge exports hc_ryujinx_translate" "variante Light"
  skip "shader bridge is an arm64 iOS Mach-O" "variante Light"
  skip "shader bridge install name is ours" "variante Light"
else
check "shader bridge is embedded" "[ -f \"\$FWBIN\" ]"
# `grep >/dev/null`, not `grep -q`: under pipefail, -q exits at the first match and nm's SIGPIPE fails the check (line 70)
check "shader bridge exports hc_ryujinx_translate" "nm -gU \"\$FWBIN\" | grep ' _hc_ryujinx_translate$' >/dev/null"
check "shader bridge is an arm64 iOS Mach-O" \
      "file -b \"\$FWBIN\" | grep -q 'Mach-O 64-bit dynamically linked shared library arm64'"
check "shader bridge install name is ours" \
      "[ \"\$(otool -D \"\$FWBIN\" | tail -1)\" = '@rpath/RyujinxShaderBridge.framework/RyujinxShaderBridge' ]"
fi
if otool -L "$EXE" | grep 'RyujinxShaderBridge' >/dev/null; then
  bad "the bridge is NOT linked into the executable (link: false)"
else
  ok "the bridge is not in the executable's load commands"
fi

# the first match is enough (-print -quit): `find | grep -q .` under pipefail read as « none » when several files made find die of SIGPIPE
if [ -n "$(/usr/bin/find "$APP" \( -name '*.dll' -o -name 'libmonosgen*' -o -name 'libcoreclr*' -o -name '*.pdb' \) -print -quit)" ]; then
  bad "no .NET / Mono runtime or managed assembly in the bundle"
else
  ok "no .NET / Mono runtime or managed assembly in the bundle"
fi

# The build machine's home directory must not be in what is shared (package-ipa.sh step 4e blanks it): the same rule as
# scripts/scrub-build-paths.py, `/Users/<this user>` not followed by a name byte.
HOME_USER="$(basename "${HOME:-/Users/${USER:-x}}")"
LEAKS="$(LC_ALL=C grep -rlaE "/Users/${HOME_USER}([^A-Za-z0-9._-]|\$)" "$APP" 2>/dev/null | sed "s|^$APP/||" | head -5 | tr '\n' ' ' || true)"   # no match is the good case: grep's 1 must not stop the script
if [ -z "$LEAKS" ]; then
  ok "no /Users/$HOME_USER path in the bundle"
else
  bad "no /Users/$HOME_USER path in the bundle (found in: $LEAKS)"
fi

if [ "$KIND" = simulator ]; then
  ok "signature: entitlements not applied on a simulator build (iOS refuses to launch with increased-memory-limit there)"
elif command -v ldid >/dev/null 2>&1; then
  # ldid's own reader: it is what signed the binary, and codesign does not read every ldid
  # signature shape.
  if ldid -e "$EXE" 2>/dev/null | grep -q 'increased-memory-limit'; then
    ok "signature carries increased-memory-limit (ldid)"
  else
    bad "signature carries increased-memory-limit (ldid)"
  fi
elif command -v codesign >/dev/null 2>&1; then
  if codesign -d --entitlements :- "$EXE" 2>/dev/null | grep -q 'increased-memory-limit'; then
    ok "signature carries increased-memory-limit"
  else
    bad "signature carries increased-memory-limit"
  fi
fi

printf '\n%s checks: %d passed, %d failed\n' "$(basename "$ARTIFACT")" "$PASS" "$FAIL"
[ "$FAIL" -eq 0 ]
