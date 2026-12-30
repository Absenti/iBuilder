#!/usr/bin/env bash
# gate-licenses.sh -- licenses/ holds a text for everything the app embeds: the list is whole, and its Rust part names the crates the library links today
# (a dependency added or updated without `scripts/licenses.py collect` would travel without its licence).
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/gate-licenses.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
cp "$ROOT"/licenses/* "$ROOT/NOTICE.md" "$WORK/"   # as bundle-data.sh puts them in the app
python3 -I "$ROOT/scripts/licenses.py" check "$WORK"
python3 -I "$ROOT/scripts/licenses.py" lock
