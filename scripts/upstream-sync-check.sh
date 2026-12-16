#!/usr/bin/env bash
# #10 — Local upstream engine sync check (read-only report, NEVER pushes or mutates the repo).
# Applies our engine-patches-next series against a temporary copy of the upstream engine tree
# and writes a Markdown status report to build/upstream-sync-report.md.
#
# Usage:
#   scripts/upstream-sync-check.sh [upstream_engine_dir]
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
UPSTREAM="${1:-$REPO_ROOT/target/engine-sync/base-next}"
REPORT="$REPO_ROOT/build/upstream-sync-report.md"
mkdir -p "$REPO_ROOT/build"

if [[ -z "$UPSTREAM" || ! -d "$UPSTREAM" ]]; then
  echo "Usage: $0 <unpatched_upstream_engine_dir>  (default: target/engine-sync/base-next)" >&2
  exit 2
fi

TMP_WORK="$(mktemp -d "${TMPDIR:-/tmp}/ibnx-upstream-check.XXXXXX")"
trap 'rm -rf "$TMP_WORK"' EXIT

cp -R "$UPSTREAM" "$TMP_WORK/engine"
UP_REV="unknown"
if git -C "$UPSTREAM" rev-parse --short HEAD >/dev/null 2>&1; then
  UP_REV="$(git -C "$UPSTREAM" rev-parse --short HEAD) ($(git -C "$UPSTREAM" log -1 --format=%cs 2>/dev/null || true))"
fi

APPLIED=0
FAILED=0
FAIL_LIST=""

shopt -s nullglob
for p in "$REPO_ROOT"/engine-patches-next/*.patch "$REPO_ROOT"/engine-patches-next/host/*.patch; do
  base="$(basename "$p")"
  if patch -d "$TMP_WORK/engine" -p1 --forward --dry-run --batch --silent < "$p" >/dev/null 2>&1; then
    patch -d "$TMP_WORK/engine" -p1 --forward --batch --silent < "$p" >/dev/null 2>&1
    APPLIED=$((APPLIED + 1))
  else
    FAILED=$((FAILED + 1))
    FAIL_LIST+="- \`$base\`"$'\n'
  fi
done

{
  echo "# Rapport de suivi moteur amont"
  echo ""
  echo "- **Date :** $(date '+%Y-%m-%d %H:%M:%S')"
  echo "- **Base amont :** \`$UPSTREAM\` (\`$UP_REV\`)"
  echo "- **Patchs appliqués sans conflit :** $APPLIED"
  echo "- **Patchs en conflit :** $FAILED"
  echo ""
  if [[ "$FAILED" -gt 0 ]]; then
    echo "## Conflits détectés"
    printf "%s" "$FAIL_LIST"
  else
    echo "Tous les patchs s'appliquent proprement sur cette base amont."
  fi
} > "$REPORT"

echo "[upstream-sync-check] applied=$APPLIED failed=$FAILED report=$REPORT"
if [[ "$FAILED" -gt 0 ]]; then
  exit 1
fi
