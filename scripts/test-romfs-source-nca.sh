#!/usr/bin/env bash
# test-romfs-source-nca.sh -- DirectArchive for .nsp / .xci (engine-patches/0550) through the C ABI and the patched host header.
#
#   scripts/test-romfs-source-nca.sh                                              synthetic container only
#   scripts/test-romfs-source-nca.sh <docs root> <prod.keys> <case>...           plus real containers, read only
#       <case> = <container>[+<update>]=<manifest.tsv>   container paths relative to <docs root>;
#                <manifest.tsv> = `romfs-direct manifest <RomFS.img>` of the full extraction (hc-vfs extract / extract_update)
#   RANDOM_READS=<n>  random 64 KiB reads measured per case (default 500)
#
# It compiles contracts/tests/romfs_nca_test.c against <host tree>/dm/host/romfs_image.h (ENGINE_TREE, default
# target/host-work/engine: the tree scripts/build-host.sh patched, 0550 included) and crates/ibuilder-ffi/include/ibuilder.h,
# links target/release/libibuilder_ffi.a, and for each case: writes the DMROMFS2 image + DMSRC002 sidecar with
# ibuilder_direct_write, checks a DMSRC002 image is refused with no seam registered, registers ibuilder_hyper_fs_ops,
# reads EVERY file of the index through romfs_image_src_pread (hle_fs.c's ReadFile path) and compares the SHA-256 of
# each with the full extraction's.  The containers are only read; the images go under target/romfs-nca-test/.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
INC="${ENGINE_TREE:-$ROOT/target/host-work/engine}"
[ -f "$INC/dm/host/hyper_fs_seam.h" ] || { echo "test-romfs-source-nca.sh: no host tree with engine-patches/0550 at $INC (run scripts/build-host.sh first, or set ENGINE_TREE)" >&2; exit 2; }
OUT="$ROOT/target/romfs-nca-test"
mkdir -p "$OUT"
# two invocations: `--bin` filters every selected package, so `-p ibuilder-ffi -p ibuilder-nup --bin romfs-direct` never builds
# libibuilder_ffi.a (a fresh worktree had none and the link failed)
( cd "$ROOT" && cargo build --release -q -p ibuilder-ffi --lib && cargo build --release -q -p ibuilder-nup --bin romfs-direct )
LIB="$ROOT/target/release/libibuilder_ffi.a"
clang -std=c11 -O1 -Wall -Wextra -Werror -Wno-deprecated-declarations -I"$INC" -I"$ROOT/crates/ibuilder-ffi/include" \
  "$ROOT/contracts/tests/romfs_nca_test.c" "$LIB" -framework CoreFoundation -lc -lm -o "$OUT/romfs_nca_test"
RD="$ROOT/target/release/romfs-direct"
N="${RANDOM_READS:-500}"

run_case() {   # docs root, keys, container, update or -, expected manifest, tag
  local docs=$1 keys=$2 c=$3 u=$4 want=$5 tag=$6
  local img="$OUT/$tag/RomFS.img" got="$OUT/$tag/manifest-direct-c.tsv"
  mkdir -p "$OUT/$tag"
  echo "== $tag: $c$([ "$u" = - ] || echo " + $u")"
  IBUILDER_DOCS_ROOT="$docs" "$OUT/romfs_nca_test" "$c" "$u" "$img" "$keys" "$got.unsorted" "$N"
  LC_ALL=C sort "$got.unsorted" > "$got"; rm -f "$got.unsorted"
  LC_ALL=C sort "$want" > "$OUT/$tag/manifest-extract.tsv"
  if cmp -s "$got" "$OUT/$tag/manifest-extract.tsv"; then
    echo "   $(wc -l < "$got" | tr -d ' ') files: SHA-256 identical to the full extraction ($want)"
  else
    diff "$OUT/$tag/manifest-extract.tsv" "$got" | head -10 >&2
    echo "FAIL: $tag differs from the full extraction" >&2; exit 1
  fi
  echo "   image $(stat -f %z "$img") bytes apparent, $(( $(stat -f %b "$img") * 512 )) allocated; sidecar $(stat -f %z "$img.src") bytes"
}

# the synthetic container: LZ4-stored RomFS, nested and empty directories (hc_vfs::testgen)
S="$OUT/synth"; rm -rf "$S"
"$RD" synth "$S" > /dev/null
"$RD" manifest "$S/RomFS.full.img" > "$S/manifest-full.tsv" 2>/dev/null
run_case "$S/Documents" "$S/prod.keys" games/synth.nsp - "$S/manifest-full.tsv" synth

if [ $# -ge 3 ]; then
  docs=$1 keys=$2; shift 2
  for spec in "$@"; do
    cont="${spec%%=*}" want="${spec#*=}"
    case "$cont" in *+*) c="${cont%%+*}" u="${cont#*+}" ;; *) c="$cont" u=- ;; esac
    run_case "$docs" "$keys" "$c" "$u" "$want" "$(basename "$c" | tr -c 'A-Za-z0-9._\n-' _)"
  done
fi
echo "romfs source nca: OK"
