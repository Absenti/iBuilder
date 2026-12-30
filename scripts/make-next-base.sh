#!/usr/bin/env bash
# scripts/make-next-base.sh [DEST] -- the NEXT engine base tree (docs/ENGINE-UPSTREAM-SYNC.md, section 14):
#   1. seedds/nxnative at NXNATIVE_REF (default 9f59267e, nxnative main of 2026-12-18) fetched shallowly into target/engine-sync/nxnative (no partial/blobless filter), and the NX2Apple series RE-CUT on it, which lives
#      in this repository: engine-patches-next/fork/*.patch (the 44 patches of LNPANDY/NX2Apple v1.5.5 c2a619b3 rebased on 9f59267e + the commit of NX2Apple's generated files), applied in name
#      order with `git am -3`; the tree that gives is checked against FORK_TREE (the git tree id of the rebase, `fork` d70893f6), so a base that is not the one the series was cut on stops here;
#   2. engine-patches-next/base/*.patch (the four base engine patches that are not upstream: 0202, 0203, 0206, 0301, re-cut) applied with patch -p1;
#   3. the shader chain id of the result checked against EXPECT_CHAIN (default: nxnative 9f59267e's, bfe61e92d46e; CHAIN_ANY=1 to go on anyway; with NX2APPLE_REF only when set).
# The result is a tree WITHOUT .git: NXPOCKET_ENGINE_BASE for scripts/build-host.sh (IBUILDER_ENGINE_NEXT=1). It needs the network (GitHub; NXNATIVE_URL may name a mirror or a local clone that has the commit),
# about 1.2 GB, and never touches the engine checkouts of scripts/local.env. Defaults: DEST = target/engine-sync/base-next.
#
# NX2APPLE_REF set (the engine-bump workflow, `release-local.sh --next` against a new NX2Apple): the previous way instead of step 1: LNPANDY/NX2Apple at that commit cloned into
# target/engine-sync/nx2apple and its own `python3 tools/engine.py sync` (nxnative at NX2Apple's pin, or at NXNATIVE_REF with `engine.py bump`); engine-patches-next/fork/ is then not read
# and FORK_TREE not checked. Until NX2Apple follows nxnative main that base is NOT the one engine-patches-next/ is cut on (4a226034, chain 52ce8b6964cb).
#
# Status: NOT verified in a single end-to-end run of this script (a prior blobless-clone check triggered a runaway lazy-fetch loop and panicked the host; switched to shallow fetch with no partial/blobless filter).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
WORK="${ENGINE_SYNC_DIR:-$ROOT/target/engine-sync}"
DEST="${1:-$WORK/base-next}"
UP_REF="${NXNATIVE_REF:-9f59267eda5fd6016e9987ccd9efe05566e543d0}"   # nxnative main 9f59267e (was: NX2Apple's pin 4a226034 through NX2Apple c2a619b3, until 2026-12-19)
UP_URL="${NXNATIVE_URL:-https://github.com/seedds/nxnative.git}"
FORK="${NEXT_FORK_DIR:-$ROOT/engine-patches-next/fork}"
FORK_TREE="${FORK_TREE-dd6e075dbe176634eb4f1a577fdd18ad320d9557}"   # git tree of 9f59267e + engine-patches-next/fork (empty: not checked)
want_chain="${EXPECT_CHAIN:-bfe61e92d46e}"   # the base's own: engine-patches-next/0993 gives the patched tree its number (EXPECT_CHAIN of scripts/lib-engine-next.sh)
say() { printf '\033[1m%s\033[0m\n' "$*" >&2; }
command -v git >/dev/null && command -v python3 >/dev/null || { echo "git and python3 are needed" >&2; exit 2; }
free_gb="$(df -g "$ROOT" | awk 'NR==2 {print $4}')"; [ "${free_gb:-0}" -ge 12 ] || { echo "FAIL: ${free_gb:-?} GB free: this needs about 3 GB and the owner's rule is to keep 10 GB free" >&2; exit 1; }
mkdir -p "$WORK"
if [ -n "${NX2APPLE_REF:-}" ]; then
  N="${NX2APPLE_DIR:-$WORK/nx2apple}"
  if [ ! -d "$N/.git" ]; then
    say "init LNPANDY/NX2Apple (shallow) in $N"
    mkdir -p "$N"
    git -C "$N" init -q
    git -C "$N" remote add origin https://github.com/LNPANDY/NX2Apple
    git -C "$N" sparse-checkout set tools patches
  fi
  if ! git -C "$N" cat-file -e "$NX2APPLE_REF^{commit}" 2>/dev/null; then
    git -C "$N" fetch --depth 1 --no-tags origin "$NX2APPLE_REF"
  fi
  git -C "$N" checkout -f -q "$NX2APPLE_REF" 2>/dev/null || git -C "$N" checkout -f -q FETCH_HEAD
  if [ -n "${NXNATIVE_REF:-}" ] && [ "$(tr -d '[:space:]' < "$N/.upstream-ref")" != "$NXNATIVE_REF" ]; then
    say "engine.py bump --to $NXNATIVE_REF"
    ( cd "$N" && python3 tools/engine.py bump --to "$NXNATIVE_REF" )
  fi
  say "engine.py sync (nxnative at $(cat "$N/.upstream-ref") + $(grep -vc '^#' "$N/patches/series") patches)"
  ( cd "$N" && python3 tools/engine.py sync --force )
  E="$N/engine"
  want_chain="${EXPECT_CHAIN:-}"   # NX2Apple's own base: its chain is what the caller compares (engine-bump.yml, release-local.sh), checked here only when EXPECT_CHAIN is set
else
  ls "$FORK"/*.patch >/dev/null 2>&1 || { echo "FAIL: no patch in $FORK" >&2; exit 1; }
  E="${NXNATIVE_DIR:-$WORK/nxnative}"
  if [ ! -d "$E/.git" ]; then
    say "init seedds/nxnative (shallow) in $E"
    mkdir -p "$E"
    git -C "$E" init -q
    git -C "$E" remote add origin "$UP_URL"
  fi
  git -C "$E" config core.autocrlf false
  if ! git -C "$E" cat-file -e "$UP_REF^{commit}" 2>/dev/null; then
    git -C "$E" fetch --depth 1 --no-tags origin "$UP_REF"
  fi
  git -C "$E" am --abort >/dev/null 2>&1 || true
  git -C "$E" checkout -f -q --detach "$UP_REF" 2>/dev/null || git -C "$E" checkout -f -q --detach FETCH_HEAD
  git -C "$E" clean -fdxq
  say "nxnative $(git -C "$E" rev-parse --short=12 HEAD) + $(ls "$FORK"/*.patch | wc -l | tr -d ' ') fork patches ($FORK, git am -3)"
  git -C "$E" -c user.name=make-next-base -c user.email=patches@localhost -c commit.gpgsign=false -c core.autocrlf=false am -3 --keep-cr --quiet "$FORK"/*.patch \
    || { git -C "$E" am --abort >/dev/null 2>&1 || true; echo "FAIL: engine-patches-next/fork does not apply to nxnative $UP_REF" >&2; exit 1; }
  tree="$(git -C "$E" rev-parse 'HEAD^{tree}')"
  if [ -n "$FORK_TREE" ] && [ "$tree" != "$FORK_TREE" ]; then
    echo "FAIL: nxnative $UP_REF + engine-patches-next/fork is tree $tree, not $FORK_TREE (the tree the series was cut on): stopped (FORK_TREE= to skip the check)" >&2; exit 1
  fi
  say "   fork tree $tree$([ -n "$FORK_TREE" ] && echo " (as recorded)")"
fi
rm -rf "$DEST"; mkdir -p "$(dirname "$DEST")"
cp -cR "$E" "$DEST" 2>/dev/null || cp -R "$E" "$DEST"
rm -rf "$DEST/.git"
say "engine-patches-next/base/*.patch"
for p in "$ROOT"/engine-patches-next/base/*.patch; do
  ( cd "$DEST" && patch -p1 --batch --forward --no-backup-if-mismatch < "$p" ) > "$WORK/base-apply-$(basename "$p").log" 2>&1 || { cat "$WORK/base-apply-$(basename "$p").log" >&2; echo "FAIL: $(basename "$p") does not apply" >&2; exit 1; }
  echo "   applied $(basename "$p")" >&2
done
chain="$(grep -o 'DMSH_CHAIN "[0-9a-f]*"' "$DEST/dm/gfx/nvn/dmsh_chain.h" | cut -d'"' -f2)"
if [ -n "$want_chain" ] && [ "$chain" != "$want_chain" ]; then
  [ "${CHAIN_ANY:-0}" = 1 ] || { echo "FAIL: the base's shader chain is $chain, engine-patches-next/ is cut on $want_chain (CHAIN_ANY=1 to keep it anyway)" >&2; exit 1; }
  say "WARNING: shader chain $chain, expected $want_chain (CHAIN_ANY=1)"
fi
say "next base: $DEST (shader chain $chain, nvn_mtl.m $(wc -l < "$DEST/dm/gfx/nvn/nvn_mtl.m" | tr -d ' ') lines)"
echo "$DEST"
