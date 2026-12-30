#!/usr/bin/env bash
# gate-swift-compile.sh -- every Swift file of the app compiles for the iOS Simulator SDK (types, the bridging header, the C
# API of ibuilder.h), not only the logic modules gate-swift-tests.sh runs.
#
#   scripts/gate-swift-compile.sh                         # compile, then delete everything it wrote
#   GATE_SWIFT_DERIVED=<dir> scripts/gate-swift-compile.sh  # keep the build in <dir>: incremental re-runs (~300 MB there)
#
# Nothing is written in the repository nor in ~/Library/Developer/Xcode/DerivedData, and no simulator is created or booted.
# XcodeGen generates the project in a scratch copy, and everything is removed on exit.
#
# The Rust core, the C shim and the frameworks are built by scripts/package-ipa.sh, so a link or embed failure is only a
# note; any `<file>.swift:L:C: error:` fails the gate.
#
# Exit status: 0 compiles (or skipped: no Xcode / XcodeGen on this machine, said in one line), 1 a Swift error, 2 setup.
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

for tool in xcodebuild xcodegen; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "SKIP swift-compile: $tool is not installed (needs Xcode and XcodeGen: brew install xcodegen); not checked"
    exit 0
  fi
done
if ! xcrun --sdk iphonesimulator --show-sdk-path >/dev/null 2>&1; then
  echo "SKIP swift-compile: the iOS Simulator SDK is not installed in this Xcode; not checked"
  exit 0
fi

WORK="$(mktemp -d "${TMPDIR:-/tmp}/gate-swift-compile.XXXXXX")" || exit 2
WORK="$(cd "$WORK" && pwd)" # $TMPDIR ends with a slash on macOS: the messages below strip this exact prefix
cleanup() { rm -rf "$WORK"; }
trap cleanup EXIT
trap 'exit 130' INT TERM

DD="${GATE_SWIFT_DERIVED:-$WORK/DerivedData}"
LOG="$WORK/xcodebuild.log"

# The scratch layout mirrors the repository so the spec's relative paths ($(SRCROOT)/../crates/..., ../build/shim/...)
# resolve: the spec is copied, everything else is a symlink (nothing is copied, nothing in the repository is written).
mkdir -p "$WORK/ios-app"
cp "$ROOT/ios-app/project.yml" "$WORK/ios-app/project.yml"
ln -s "$ROOT/ios-app/HyperCore" "$WORK/ios-app/HyperCore"
for d in crates contracts build; do
  [ -e "$ROOT/$d" ] && ln -s "$ROOT/$d" "$WORK/$d"
done
[ -e "$ROOT/ios-app/Frameworks" ] && ln -s "$ROOT/ios-app/Frameworks" "$WORK/ios-app/Frameworks"

if ! ( cd "$WORK/ios-app" && xcodegen generate --quiet ) >"$WORK/xcodegen.log" 2>&1; then
  echo "FAIL swift-compile: xcodegen could not generate the project from ios-app/project.yml"
  sed 's/^/  /' "$WORK/xcodegen.log" | head -20
  exit 2
fi

start=$(date +%s)
xcodebuild \
  -project "$WORK/ios-app/HyperCore.xcodeproj" -scheme HyperCore -configuration Debug -sdk iphonesimulator \
  -destination "generic/platform=iOS Simulator" -derivedDataPath "$DD" \
  ARCHS=arm64 ONLY_ACTIVE_ARCH=YES COMPILER_INDEX_STORE_ENABLE=NO SWIFT_EMIT_LOC_STRINGS=NO \
  CODE_SIGNING_ALLOWED=NO CODE_SIGNING_REQUIRED=NO CODE_SIGN_IDENTITY="" \
  build >"$LOG" 2>&1
rc=$?
secs=$(( $(date +%s) - start ))

# the scratch path is noise in the messages: show them relative to the repository
ERRORS="$(grep -E '\.swift:[0-9]+:[0-9]+: error:' "$LOG" | sed "s#$WORK/ios-app/HyperCore/#ios-app/HyperCore/#; s#$ROOT/##" | sort -u)"
if [ -n "$ERRORS" ]; then
  n=$(printf '%s\n' "$ERRORS" | wc -l | tr -d ' ')
  echo "FAIL swift-compile: $n Swift error(s) for the iOS Simulator SDK (${secs}s)"
  printf '%s\n' "$ERRORS" | head -30 | sed 's/^/  /'
  exit 1
fi
NSWIFT=$(find "$ROOT/ios-app/HyperCore" -name '*.swift' | wc -l | tr -d ' ')
if [ "$rc" -ne 0 ]; then
  # no Swift error: check that the only failure is missing linked/embedded artifacts from package-ipa.sh, not a C/bridging-header/module compile error
  if ! grep -qE 'SwiftCompile|CompileSwiftSources|SwiftDriver' "$LOG"; then
    echo "FAIL swift-compile: xcodebuild stopped (exit $rc) before compiling any Swift file"
    grep -E 'error:' "$LOG" | sort -u | head -10 | sed 's/^/  /'
    exit 2
  fi
  OTHER_ERR="$(grep -E '(^| )error:' "$LOG" | grep -Ev 'library .* not found|framework .* not found|Undefined symbols|linker command failed|No such file or directory.*(\.a|\.dylib|\.framework)|RyujinxShaderBridge|libibuilder_ffi|libgameappshim' | sort -u)"
  if [ -n "$OTHER_ERR" ]; then
    echo "FAIL swift-compile: non-link compile error(s) for the iOS Simulator SDK (${secs}s)"
    printf '%s\n' "$OTHER_ERR" | head -20 | sed 's/^/  /'
    exit 1
  fi
  echo "PASS swift-compile: $NSWIFT Swift files compile for the iOS Simulator SDK (${secs}s; the link was not checked: it needs the libraries scripts/package-ipa.sh builds)"
else
  echo "PASS swift-compile: $NSWIFT Swift files compile and link for the iOS Simulator SDK (${secs}s)"
fi
[ -n "${GATE_SWIFT_DERIVED:-}" ] && echo "  build kept in $DD ($(du -sh "$DD" 2>/dev/null | cut -f1))"
exit 0
