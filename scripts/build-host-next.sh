#!/usr/bin/env bash
# scripts/build-host-next.sh [device] [simulator] -- scripts/build-host.sh on the NEXT engine base. Kept for the commands written before the switch existed: it is exactly
#
#     IBUILDER_ENGINE_NEXT=1 scripts/build-host.sh [device] [simulator]
#
# (scripts/lib-engine-next.sh has every variable that switch sets and why; docs/BUILDING.md and docs/ENGINE-UPSTREAM-SYNC.md say how to use it.)
#
#   scripts/make-next-base.sh                  # once: the base tree, in target/engine-sync/base-next
#   scripts/build-host-next.sh device          # the device host into dist/host-next; HOST_TESTS=1 also runs the engine self-tests
set -uo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
IBUILDER_ENGINE_NEXT=1 exec "$ROOT/scripts/build-host.sh" "$@"
