#!/usr/bin/env bash
# gate-abi.sh [<root>] -- blueprint §3.1: contracts/hyper_abi.h and crates/hc-flags/src/lib.rs must
# agree on the ten bits of HyperExperimentalFlags, name for name and shift for shift.
#
#   scripts/gate-abi.sh            # checks the repository this script lives in
#   scripts/gate-abi.sh <root>     # checks another checkout
#
# The comparison itself already exists as a Rust integration test (crates/hc-flags/tests/header_sync.rs,
# which `include_str!`s the header, so the test cannot read a stale copy). This script is the gate
# around it, and it fails when any of these is false:
#   * both sides still exist: contracts/hyper_abi.h, crates/hc-flags/src/lib.rs;
#   * the integration test is still there and still declares its two cases -- deleting the test would
#     otherwise turn a red gate into "0 tests, success";
#   * `cargo test -p hc-flags` is green (exit 0) AND both named cases really ran and passed, which is
#     stronger than trusting the exit code on a filtered or empty run.
#
# Exit status: 0 parity holds, 1 parity broken or the gate could not run its cases, 2 missing tool or
# missing checkout. Read-only; the cargo output is kept under $TMPDIR and shown again on failure.
set -uo pipefail

ROOT="${1:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
[ -d "$ROOT" ] || { echo "gate-abi.sh: not a directory: $ROOT" >&2; exit 2; }
cd "$ROOT" || exit 2
command -v cargo >/dev/null 2>&1 || { echo "gate-abi.sh: cargo is missing" >&2; exit 2; }

HEADER="contracts/hyper_abi.h"
RUST="crates/hc-flags/src/lib.rs"
TEST="crates/hc-flags/tests/header_sync.rs"
CASES="header_lists_every_flag_with_the_same_bit header_default_is_the_core"

for f in "$HEADER" "$RUST" "$TEST"; do
  [ -f "$f" ] || { echo "FAIL abi: $f is missing -- the two sides of the contract cannot be compared"; exit 1; }
done
for c in $CASES; do
  grep -q "fn $c(" "$TEST" || {
    echo "FAIL abi: $TEST no longer declares $c -- the flag/header parity gate has been removed"
    exit 1
  }
done

WORK="$(mktemp -d "${TMPDIR:-/tmp}/gate-abi.XXXXXX")" || exit 2
trap 'rm -rf "$WORK"' EXIT
LOG="$WORK/cargo-test.log"

cargo test -p hc-flags >"$LOG" 2>&1
RC=$?

if [ "$RC" -ne 0 ]; then
  echo "FAIL abi: \`cargo test -p hc-flags\` exited $RC -- $HEADER and $RUST disagree (or hc-flags does not build)"
  grep -E '^(error|test .* FAILED)' "$LOG" | head -10 | sed 's/^/  /'
  # The assertion itself names the flag and the two bits; that line is the whole point of the gate.
  grep -E 'disagree|is in .* but not|panicked at|assertion .* failed|left:|right:' "$LOG" | head -10 | sed 's/^/  /'
  trap - EXIT   # keep the log: it is the evidence the message above points at
  echo "  full log: $LOG"
  exit 1
fi

# The exit code alone is not enough: the two cases must be in the run, and marked ok.
MISSING=""
for c in $CASES; do
  grep -qE "^test $c \.\.\. ok$" "$LOG" || MISSING="$MISSING $c"
done
if [ -n "$MISSING" ]; then
  echo "FAIL abi: hc-flags passed but the parity case(s) did not run:$MISSING"
  echo "  (a green run that does not exercise header_sync.rs proves nothing about the header)"
  grep -E '^test result:' "$LOG" | sed 's/^/  /'
  trap - EXIT
  echo "  full log: $LOG"
  exit 1
fi

NBITS=$(grep -cE '^[[:space:]]*HYPER_EXP_[A-Z0-9_]+[[:space:]]*=' "$HEADER")
NFLAGS=$(sed -n '/^pub const CATALOGUE:/,/^];/p' "$RUST" | grep -cE '"HYPER_EXP_[A-Z0-9_]+"')
if [ "$NBITS" -lt 2 ] || [ "$NFLAGS" -lt 1 ]; then
  echo "FAIL abi: could not read the flag tables ($NBITS header entries, $NFLAGS catalogue entries)"
  exit 1
fi
echo "PASS abi: contracts/hyper_abi.h and crates/hc-flags/src/lib.rs agree on all $((NBITS - 1)) flag bits ($NFLAGS catalogue entries + HYPER_EXP_NONE = 0)"
grep -E "^test ($(echo $CASES | sed 's/ /|/g')) \.\.\. ok$" "$LOG" | sed 's/^/  /'
grep -E '^test result:' "$LOG" | sed 's/^/  /'
exit 0
