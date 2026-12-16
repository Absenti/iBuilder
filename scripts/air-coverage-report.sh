#!/usr/bin/env bash
# #21 — Measure on-device AIR (.metallib) coverage and rank fallback reasons for a game's shader logs or SPV folder.
# Usage:
#   scripts/air-coverage-report.sh <build-log-or-spv-dir>
set -euo pipefail

if [[ $# -lt 1 ]]; then
  echo "Usage: $0 <build-log-or-dir>" >&2
  exit 2
fi

TARGET="$1"
if [[ -f "$TARGET" ]]; then
  echo "=== AIR coverage summary from log: $TARGET ==="
  grep -E "air:|metallib|fallback|unported|unsupported" "$TARGET" | \
    sed -E 's/^.*(air:[^:]+: ?|fallback:? ?|unsupported:? ?)//' | \
    sort | uniq -c | sort -rn | head -n 40 || true
elif [[ -d "$TARGET" ]]; then
  echo "=== AIR coverage audit on directory: $TARGET ==="
  TOTAL=$(find "$TARGET" -type f -name '*.metal' | wc -l | tr -d ' ')
  METALLIB=$(find "$TARGET" -type f -name '*.metallib' | wc -l | tr -d ' ')
  echo "metal_files=$TOTAL metallib_files=$METALLIB"
else
  echo "Not found: $TARGET" >&2
  exit 1
fi
