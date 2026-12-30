#!/usr/bin/env bash
# Does each Rust port still look at the version of its Python original that the engine has today? scripts/port-sources.tsv names, for every engine tool with a port, the
# SHA-256 of the version the port follows. A tool that moved since is named with its port: a change of the engine that nothing else compares would otherwise ship unported.
# check-patch-coverage.sh covers the per-game patch files; this covers the tools.
#
# usage: scripts/check-port-drift.sh [<engine tree>]     (default: target/host-work-next/engine, the tree the next host build leaves)
# exit 0: nothing moved, or no engine tree (one "SKIP" line); 1: the originals that moved, each with its port and its new hash; 2: the table names a port that is gone
# After a port: write the hash printed here in the row of the table.
set -u
ROOT=$(cd "$(dirname "$0")/.." && pwd)
TABLE=$ROOT/scripts/port-sources.tsv
ENGINE=${1:-$ROOT/target/host-work-next/engine}
if [ ! -d "$ENGINE/dm/tools" ]; then
    echo "SKIP check-port-drift: no engine tree at $ENGINE"
    exit 0
fi
rows=0 moved=0 broken=0
while IFS=$'\t' read -r original want ports || [ -n "$original" ]; do
    case $original in ''|'#'*) continue ;; esac
    rows=$((rows + 1))
    for port in $ports; do
        [ -e "$ROOT/$port" ] || { echo "BAD ROW: $original: the port $port is not there any more"; broken=1; }
    done
    if [ ! -f "$ENGINE/$original" ]; then
        echo "MOVED: $original is not in the engine tree any more  ->  port: $ports"
        moved=$((moved + 1))
        continue
    fi
    have=$(shasum -a 256 < "$ENGINE/$original" | cut -d' ' -f1)
    if [ "$have" != "$want" ]; then
        echo "MOVED: $original (now $have)  ->  port: $ports"
        moved=$((moved + 1))
    fi
done < "$TABLE"
[ "$rows" -gt 0 ] || { echo "BAD TABLE: no row in $TABLE"; exit 2; }
[ "$broken" = 0 ] || exit 2
if [ "$moved" -gt 0 ]; then
    echo "check-port-drift: $moved of $rows originals moved since their port"
    exit 1
fi
echo "OK: the $rows originals are the ones their ports follow"
