#!/usr/bin/env bash
# test-romfs-source.sh -- exercises engine-patches/0539 on the built host headers.
#
#   scripts/test-romfs-source.sh
#
# It compiles contracts/tests/romfs_src_test.c against target/host-work/engine/dm/host/romfs_image.h
# (the tree the host was built from, i.e. with 0539 applied) and runs it: mapped reads of a
# DMROMFS2 image, a window that straddles two files, and the refusal of an image whose sidecar is
# missing.  No engine, no device, no game needed.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
INC="$ROOT/target/host-work/engine"
[ -f "$INC/dm/host/romfs_image.h" ] || { echo "test-romfs-source.sh: no built host tree at $INC (run scripts/build-host.sh first)" >&2; exit 2; }
OUT="$ROOT/build/romfs-src-test"
mkdir -p "$OUT"
clang -std=c11 -O1 -Wall -Wextra -Werror -I"$INC" \
  "$ROOT/contracts/tests/romfs_src_test.c" -o "$OUT/romfs_src_test"
"$OUT/romfs_src_test"
