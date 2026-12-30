#!/usr/bin/env bash
# gate-all.sh [--no-tests|--debug] -- every local quality gate of the blueprint (§3.1 #2, #6, ABI parity and
# the workspace test suite), in one run, with one exit status. GitHub CI (.github/workflows/ci.yml) runs
# the Rust, C and script jobs on Linux/macOS runners; this script is the local gate, Swift tests included.
#
#   scripts/gate-all.sh              # the gates, then the release-arithmetic tests and cargo test --profile test-fast --workspace
#   scripts/gate-all.sh --debug      # use unoptimized dev profile instead of test-fast
#   scripts/gate-all.sh --no-tests   # the gates only, under a minute: what you run before a commit
#
# What runs, in order, each one stopping nothing else (all are reported so one red gate does not hide
# the next):
#   1. scripts/gate-stubs.sh           no todo!/unimplemented!/TODO/fatalError("not implemented")/, and
#                                      no macOS-only XPC / workgroup / security-scope API, no raw statvfs
#   2. scripts/gate-manual-pbxproj.sh  ios-app/HyperCore.xcodeproj untracked and byte-identical to a
#                                      fresh `xcodegen generate` of ios-app/project.yml
#   3. scripts/gate-abi.sh             contracts/hyper_abi.h and crates/hc-flags agree on the 10
#                                      HyperExperimentalFlags bits (runs `cargo test -p hc-flags`)
#      scripts/gate-host-surface.sh    contracts/host-surface.tsv against the code: every dm_*/mtl_*
#                                      the app resolves is declared, with its provenance and whether
#                                      it can change during a game (prints the unverified ones)
#      scripts/gate-licenses.sh        licenses/ is whole and names the Rust crates the app links today
#   4. scripts/check-l10n.sh           en/es/zh-Hans/fr .strings catalogs match ios-app/HyperCore/Localization/keys.tsv
#                                      (missing/extra keys, format specifiers, syntax)
#      scripts/check-port-drift.sh     each Rust port follows the engine tool it was made from, as the engine has it today
#                                      (scripts/port-sources.tsv; says SKIP without an engine tree)
#   5. scripts/gate-c-tests.sh         syntax check of app/c/inapp_shim.cpp and app/c/test/run.sh (runs
#                                      spvc_test when SPVC_INC is present, says SKIP without it)
#   6. scripts/gate-swift-tests.sh     fast native Swift unit tests for HyperCore logic modules
#   7. scripts/gate-swift-compile.sh   EVERY Swift file of the app compiles for the iOS Simulator SDK (~25 s; needs
#                                      Xcode + XcodeGen, says SKIP without them; no simulator booted, its ~200 MB
#                                      temporary build is deleted on exit)
#   8. scripts/gate-release-tests.sh   (with the tests) the parsers' tests with the shipped app's arithmetic:
#                                      overflow wraps instead of panicking (~1.5 min, target/release-check ~0.7 GB)
#   9. cargo test --profile test-fast --workspace --exclude ibuilder-glvk
#
# Why `--exclude ibuilder-glvk`: measured on this tree on 2026-11-27, `cargo test --workspace`
# WITHOUT the exclusion is red only in the Gl/GLSL/Vulkan stage-3 crate -- its tests drive external
# tools (glslangValidator, spirv-cross) and byte-identical fixtures, and it is exercised by
# scripts/build-glslang.sh and the shader-bridge runs instead. That is the only exclusion; everything
# else passes today. Measured with it: 167 test binaries, 887 tests passed, 9 ignored, 0 failed,
# 13 min 50 s on this machine (M-series, debug profile, warm target/). First run on a cold target/
# takes longer (the workspace builds).
#
# Exit status: 0 every gate green, 1 at least one red (each printed, with its own message), 2 bad
# argument. Nothing is written outside $TMPDIR; the logs of this run are kept and their path printed.
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DIR="$ROOT/scripts"
RUN_TESTS=1
CARGO_PROFILE="test-fast"
for arg in "$@"; do
  case "$arg" in
    --no-tests|--fast) RUN_TESTS=0 ;;
    --debug) CARGO_PROFILE="" ;;
    -h|--help) sed -n '2,35p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "gate-all.sh: unknown argument: $arg (use --no-tests or --debug)" >&2; exit 2 ;;
  esac
done

LOGDIR="$(mktemp -d "${TMPDIR:-/tmp}/gate-all.XXXXXX")" || exit 2
echo "gate-all: $ROOT"
echo "gate-all: logs in $LOGDIR"
echo

GATES=(gate-stubs gate-manual-pbxproj gate-abi gate-host-surface gate-licenses check-l10n check-port-drift gate-c-tests gate-swift-tests gate-swift-compile)
# the tests that need a build of their own run with the test suite, not with --no-tests
[ "$RUN_TESTS" = 1 ] && GATES+=(gate-release-tests)
NAMES=()
STATUS=()
DETAIL=()
FAILED=0

for g in "${GATES[@]}"; do
  script="$DIR/$g.sh"
  echo "== $g =="
  if [ ! -x "$script" ]; then
    echo "FAIL $g: $script is missing or not executable"
    STATUS+=("FAIL"); DETAIL+=("script missing"); FAILED=1
    echo
    continue
  fi
  start=$(date +%s)
  "$script" >"$LOGDIR/$g.log" 2>&1
  rc=$?
  secs=$(( $(date +%s) - start ))
  cat "$LOGDIR/$g.log"
  if [ "$rc" -eq 0 ]; then
    if grep -qE '^SKIP ' "$LOGDIR/$g.log"; then
      STATUS+=("SKIP"); DETAIL+=("${secs}s")
    else
      STATUS+=("PASS"); DETAIL+=("${secs}s")
    fi
  elif [ "$rc" -eq 77 ]; then
    STATUS+=("SKIP"); DETAIL+=("${secs}s")
  else
    STATUS+=("FAIL"); DETAIL+=("exit $rc, ${secs}s"); FAILED=1
  fi
  echo
done

if [ "$RUN_TESTS" = 1 ]; then
  if [ -n "$CARGO_PROFILE" ]; then
    CARGO_CMD=(cargo test --profile "$CARGO_PROFILE" --workspace --exclude ibuilder-glvk)
  else
    CARGO_CMD=(cargo test --workspace --exclude ibuilder-glvk)
  fi
  echo "== ${CARGO_CMD[*]} =="
  start=$(date +%s)
  ( cd "$ROOT" && "${CARGO_CMD[@]}" ) >"$LOGDIR/cargo-test.log" 2>&1
  rc=$?
  secs=$(( $(date +%s) - start ))
  # Whatever failed, then one line of counts: the per-binary "test result:" lines are 160+ of noise.
  grep -E '^test .* FAILED$|^---- .* stdout ----|^error(\[|:)' "$LOGDIR/cargo-test.log" | head -20 | sed 's/^/  /'
  NBIN=$(grep -cE '^test result:' "$LOGDIR/cargo-test.log")
  NPASS=$(grep -oE '[0-9]+ passed' "$LOGDIR/cargo-test.log" | awk '{s+=$1} END {print s+0}')
  NFAIL=$(grep -oE '[0-9]+ failed' "$LOGDIR/cargo-test.log" | awk '{s+=$1} END {print s+0}')
  NIGN=$(grep -oE '[0-9]+ ignored' "$LOGDIR/cargo-test.log" | awk '{s+=$1} END {print s+0}')
  echo "  $NBIN test binaries, $NPASS passed, $NFAIL failed, $NIGN ignored"
  if [ "$rc" -eq 0 ]; then
    STATUS+=("PASS"); DETAIL+=("${secs}s")
  else
    STATUS+=("FAIL"); DETAIL+=("exit $rc, ${secs}s"); FAILED=1
  fi
  echo "  full log: $LOGDIR/cargo-test.log"
  echo
fi

echo "== summary =="
i=0
LABELS=("${GATES[@]}")
[ "$RUN_TESTS" = 1 ] && LABELS+=("cargo-test")
while [ "$i" -lt "${#STATUS[@]}" ]; do
  printf '  %-4s %-22s %s\n' "${STATUS[$i]}" "${LABELS[$i]}" "${DETAIL[$i]}"
  i=$((i + 1))
done

if [ "$FAILED" -ne 0 ]; then
  echo "gate-all: RED -- fix the gate(s) marked FAIL above; logs in $LOGDIR"
  exit 1
fi
echo "gate-all: GREEN (${#STATUS[@]} checks)"
exit 0
