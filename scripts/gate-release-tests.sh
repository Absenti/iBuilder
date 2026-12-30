#!/usr/bin/env bash
# gate-release-tests.sh -- the tests of the crates that read untrusted formats, with the shipped app's arithmetic.
#
# `cargo test` runs a profile where a u64 sum that wraps panics; the app is built in release, where it wraps silently and
# ships as a wrong value. This gate runs the same tests with release semantics (profile `release-check` in Cargo.toml).
# Overflow checks stay off in the app: a panic there is an abort.
#
# Storage: target/release-check/, about 0.6 GB (incremental off). Exit status: cargo's (0 green).
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CRATES=(hc-vfs ibuilder-nup ibuilder-macho ibuilder-sign hc-ota ibuilder-mods ibuilder-export ibuilder-shadersplit ibuilder-shaderbuild)

ARGS=()
for c in "${CRATES[@]}"; do ARGS+=(-p "$c"); done

LOG="$(mktemp "${TMPDIR:-/tmp}/gate-release-tests.XXXXXX")" || exit 2
trap 'rm -f "$LOG"' EXIT
start=$(date +%s)
( cd "$ROOT" && cargo test --profile release-check --no-fail-fast "${ARGS[@]}" ) >"$LOG" 2>&1
rc=$?
secs=$(( $(date +%s) - start ))
NBIN=$(grep -cE '^test result:' "$LOG")
NPASS=$(grep -oE '[0-9]+ passed' "$LOG" | awk '{s+=$1} END {print s+0}')
NFAIL=$(grep -oE '[0-9]+ failed' "$LOG" | awk '{s+=$1} END {print s+0}')
if [ "$rc" -eq 0 ] && [ "$NBIN" -gt 0 ] && [ "$NPASS" -gt 0 ]; then
  echo "PASS release-tests: ${#CRATES[@]} crates, $NBIN test binaries, $NPASS passed with release arithmetic (${secs}s)"
  exit 0
fi
if [ "$rc" -eq 0 ]; then
  echo "FAIL release-tests: cargo returned 0 but ran $NBIN test binaries / $NPASS passed (${secs}s)"
  exit 1
fi
echo "FAIL release-tests: exit $rc, $NFAIL failed (${secs}s)"
grep -E '^test .* FAILED$|^---- .* stdout ----|^error(\[|:)|panicked at' "$LOG" | head -30 | sed 's/^/  /'
exit 1
