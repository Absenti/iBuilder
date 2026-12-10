#!/usr/bin/env bash
# scripts/make-next-base.sh [DEST] -- the NEXT engine base tree (docs/ENGINE-UPSTREAM-SYNC.md):
#   1. LNPANDY/NX2Apple at NX2APPLE_REF (default 3eaf86bc, NX2Apple main of 2026-12-10) cloned into target/engine-sync/nx2apple (blobless, only tools/ and patches/ checked out), and its own
#      `python3 tools/engine.py sync`: seedds/nxnative at the pin of .upstream-ref (12809b7d0fa1) + the patches of patches/series (git am -3) + one commit of generated files;
#   2. engine-patches-next/base/*.patch (the four base engine patches that are not upstream: 0202, 0203, 0206, 0301, re-cut) applied with patch -p1.
# The result is a tree WITHOUT .git: NXPOCKET_ENGINE_BASE for scripts/build-host-next.sh. It needs the network (GitHub), about 1.2 GB, and never touches the engine checkouts of
# scripts/local.env. Defaults: DEST = target/engine-sync/base-next.
#
# Verified 2026-11-29 piece by piece (not as one run of this script): `engine.py sync` gave the tree the 24 + 4 patches of engine-patches-next were cut on, and the four base patches
# reproduce it (checked file by file against the cut tree).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
WORK="${ENGINE_SYNC_DIR:-$ROOT/target/engine-sync}"
DEST="${1:-$WORK/base-next}"
REF="${NX2APPLE_REF:-3eaf86bcc8d63cde906347724abfc11e9414153a}"   # was e64ecbbc (v1.5.4) until 2026-12-10
say() { printf '\033[1m%s\033[0m\n' "$*" >&2; }
command -v git >/dev/null && command -v python3 >/dev/null || { echo "git and python3 are needed" >&2; exit 2; }
free_gb="$(df -g "$ROOT" | awk 'NR==2 {print $4}')"; [ "${free_gb:-0}" -ge 12 ] || { echo "FAIL: ${free_gb:-?} GB free: this needs about 3 GB and the owner's rule is to keep 10 GB free" >&2; exit 1; }
mkdir -p "$WORK"
N="${NX2APPLE_DIR:-$WORK/nx2apple}"
if [ ! -d "$N/.git" ]; then
  say "clone LNPANDY/NX2Apple (blobless) into $N"
  git clone --filter=blob:none --no-checkout https://github.com/LNPANDY/NX2Apple "$N"
  git -C "$N" sparse-checkout set tools patches
fi
git -C "$N" cat-file -e "$REF^{commit}" 2>/dev/null || git -C "$N" fetch --filter=blob:none origin "$REF"
git -C "$N" checkout -q "$REF"
say "engine.py sync (nxnative at $(cat "$N/.upstream-ref") + $(grep -vc '^#' "$N/patches/series") patches)"
( cd "$N" && python3 tools/engine.py sync )
E="$N/engine"
rm -rf "$DEST"; mkdir -p "$(dirname "$DEST")"
cp -cR "$E" "$DEST" 2>/dev/null || cp -R "$E" "$DEST"
rm -rf "$DEST/.git"
say "engine-patches-next/base/*.patch"
for p in "$ROOT"/engine-patches-next/base/*.patch; do
  ( cd "$DEST" && patch -p1 --forward --no-backup-if-mismatch < "$p" ) > "$WORK/base-apply-$(basename "$p").log" 2>&1 || { cat "$WORK/base-apply-$(basename "$p").log" >&2; echo "FAIL: $(basename "$p") does not apply" >&2; exit 1; }
  echo "   applied $(basename "$p")" >&2
done
chain="$(grep -o 'DMSH_CHAIN "[0-9a-f]*"' "$DEST/dm/gfx/nvn/dmsh_chain.h" | cut -d'"' -f2)"
say "next base: $DEST (shader chain $chain, nvn_mtl.m $(wc -l < "$DEST/dm/gfx/nvn/nvn_mtl.m" | tr -d ' ') lines)"
echo "$DEST"
