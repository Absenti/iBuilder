#!/usr/bin/env bash
# gate-release-tests.sh -- the tests of the crates that read untrusted formats, with the shipped app's arithmetic.
#
#   scripts/gate-release-tests.sh
#
# Why: `cargo test` runs the dev (or test-fast) profile, where a u64 sum that wraps panics; the app is built in release,
# where it wraps silently. A parser bug of this kind (a PFS0/HFS0 extent of u64::MAX that passed the bound check, fixed in
# hc-vfs) fails a dev test by a panic but ships as a wrong value: this gate runs the same tests with release semantics
# (profile `release-check` in Cargo.toml: release without `lto` and with 16 codegen units, so it builds in about a minute).
# The shipped binary is unchanged: overflow checks stay off in the app (a panic there is an abort, a crash for the player).
#
# The crates: every one that parses bytes it did not write -- containers (hc-vfs, ibuilder-nup), Mach-O (ibuilder-macho,
# ibuilder-sign), OTA packs (hc-ota), mods (ibuilder-mods), the export ZIP and seal (ibuilder-export), the shader
# decompressors (ibuilder-shadersplit).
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
