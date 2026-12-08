#!/usr/bin/env bash
# l10n-extract.sh -- the authoritative list of what the app asks to be localized (docs/LOCALIZATION.md).
#
#   scripts/l10n-extract.sh            build for the simulator SDK, read the .stringsdata, write the list, regenerate fr.lproj
#   scripts/l10n-extract.sh --no-build read the .stringsdata of the last build (build/DerivedData-l10n, or L10N_DERIVED=<dir>,
#                                      or the one scripts/package-ipa.sh simulator left in build/DerivedData-simulator)
#
# Writes
#   ios-app/HyperCore/Localization/keys.tsv                       the key list: table, key, French source, specifiers, kind, where used
#   ios-app/HyperCore/Localization/fr.lproj/{Localizable,AppShortcuts,InfoPlist}.strings   every key maps to itself (generated, never edited)
# The columns of keys.tsv are described at the top of scripts/l10n.py.  Phase 3 (the translators) fills en / es / zh-Hans from it;
# scripts/check-l10n.sh compares their files with it.
#
# Why not `xcodebuild -exportLocalizations`: it builds the project for the device SDK and links it, and the Rust core, the C shim and the
# OpenSSL framework are built per SDK by scripts/package-ipa.sh (simulator or device): with the simulator ones in build/ the link fails.
# The compiler writes one .stringsdata per Swift file BEFORE the link (SWIFT_EMIT_LOC_STRINGS=YES, the same data the export reads), so this
# script compiles only, tolerates a failing link, and stops on any Swift compile error.
# It needs the generated project: scripts/package-ipa.sh simulator (once) leaves the symlinks the project refers to; this script sets
# them itself when they are absent.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DD="${L10N_DERIVED:-$ROOT/build/DerivedData-l10n}"
LOG="$ROOT/build/xcodebuild-l10n.log"
say() { printf '\033[1m%s\033[0m\n' "$*" >&2; }

BUILD=1
case "${1:-}" in
  --no-build) BUILD=0 ;;
  "") ;;
  *) echo "usage: scripts/l10n-extract.sh [--no-build]" >&2; exit 2 ;;
esac

if [ "$BUILD" = 1 ]; then
  command -v xcodegen >/dev/null || { echo "l10n-extract: xcodegen is not installed (brew install xcodegen)" >&2; exit 1; }
  mkdir -p "$ROOT/build"
  # the paths project.yml refers to (package-ipa.sh creates them; a compile does not read them, the project only has to open)
  [ -e "$ROOT/ios-app/Frameworks" ] || { [ -d "$ROOT/dist/frameworks/simulator" ] && ln -sfn "$ROOT/dist/frameworks/simulator" "$ROOT/ios-app/Frameworks"; } || true
  [ -e "$ROOT/build/shim/current" ] || { [ -d "$ROOT/build/shim/simulator" ] && ln -sfn "$ROOT/build/shim/simulator" "$ROOT/build/shim/current"; } || true
  say "1. xcodegen"
  rm -rf "$ROOT/ios-app/HyperCore.xcodeproj"
  (cd "$ROOT/ios-app" && xcodegen generate --quiet)
  say "2. compile for the simulator SDK with SWIFT_EMIT_LOC_STRINGS=YES (log: build/xcodebuild-l10n.log)"
  set +e
  xcodebuild \
    -project "$ROOT/ios-app/HyperCore.xcodeproj" -scheme HyperCore -configuration Debug -sdk iphonesimulator \
    -destination "generic/platform=iOS Simulator" -derivedDataPath "$DD" \
    ARCHS=arm64 ONLY_ACTIVE_ARCH=YES SWIFT_EMIT_LOC_STRINGS=YES \
    CODE_SIGNING_ALLOWED=NO CODE_SIGNING_REQUIRED=NO CODE_SIGN_IDENTITY="" \
    build > "$LOG" 2>&1
  rc=$?
  set -e
  if grep -E '\.swift:[0-9]+:[0-9]+: error:' "$LOG" | sort -u | head -20 | grep .; then
    echo "l10n-extract: the Swift sources do not compile (see above, $LOG)" >&2
    exit 1
  fi
  if [ "$rc" != 0 ]; then
    say "   xcodebuild exited $rc without a Swift error: the link (or the embed) failed, which is fine here (no .stringsdata depends on it)"
  fi
elif [ ! -d "$DD" ] && [ -d "$ROOT/build/DerivedData-simulator" ]; then
  DD="$ROOT/build/DerivedData-simulator"
fi

say "3. read the .stringsdata under ${DD#$ROOT/}"
python3 -I "$ROOT/scripts/l10n.py" extract --derived "$DD"
