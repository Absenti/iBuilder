#!/usr/bin/env bash
# gate-stubs.sh [<root>] -- blueprint §3.1 #6: no stub, no placeholder and no closed Apple API in the tree.
#
#   scripts/gate-stubs.sh            # checks the repository this script lives in
#   scripts/gate-stubs.sh <root>     # checks another checkout
#
# What it refuses, anywhere under crates/, ios-app/ and host/ (a file a build would compile):
#   todo!(                        an unfinished function left in the code
#   unimplemented!(               the same, spelled honestly
#   // TODO                       a note to self that never got done (also inside tests)
#   fatalError("not implemented"  a Swift app that dies instead of failing its own way
#   xpc_shmem_create              raw XPC shared memory: not reachable from an App Store entitlement set
#   os_workgroup_                 workgroup APIs are macOS-only: they do not exist on iOS
#   withSecurityScope             macOS-only URL scope API (iOS uses open-in-place + bookmarks)
#   statvfs(                      must go through the platform seam (libc::statvfs on the host, the
#                                 volumeAvailableCapacity keys on Apple) so the two never drift
#
# The scan skips generated trees (target/, build/, dist/, .build/, DerivedData/), never follows the
# ios-app/Frameworks symlink, and only reads the three roots below -- docs/, shader-bridge/ and this
# script quote the patterns on purpose and are not source.
#
# Exceptions are explicit and line-precise: a file may carry an allowed *occurrence* only when the
# offending line also contains the required text (EXCL_NEED). A real call added next to the allowed
# one therefore still fails. Every entry says why. Nothing else is exempt -- not even tests: a test
# that needs to quote a pattern must be listed here with its reason, so the list stays the review
# point for the rule.
#
# Exit status: 0 nothing found, 1 at least one hit (printed as file:line, with the pattern), 2 bad
# argument or missing tool. Never writes to the tree; only mktemp under $TMPDIR.
set -uo pipefail

ROOT="${1:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
[ -d "$ROOT" ] || { echo "gate-stubs.sh: not a directory: $ROOT" >&2; exit 2; }
command -v grep >/dev/null 2>&1 || { echo "gate-stubs.sh: grep is missing" >&2; exit 2; }
cd "$ROOT" || exit 2

# The three roots. host/ is the prebuilt engine's seam folder; it does not exist in every checkout
# (dist/ carries the prebuilt dylib today) and an absent root is not an error.
ROOTS=()
for d in crates ios-app host; do [ -d "$d" ] && ROOTS+=("$d"); done
[ "${#ROOTS[@]}" -gt 0 ] || { echo "gate-stubs.sh: no crates/, ios-app/ or host/ under $ROOT" >&2; exit 2; }
SCOPE="${ROOTS[*]}"
for d in crates ios-app host; do
  [ -d "$d" ] || SCOPE="$SCOPE ($d/ absent)"
done

# Never read generated output: it is not code we wrote, and a stub in it is not ours to fix.
PRUNE=(--exclude-dir=target --exclude-dir=build --exclude-dir=dist --exclude-dir=.build
       --exclude-dir=DerivedData --exclude-dir=.git --exclude-dir=node_modules)

PATTERNS=(
  'todo!('
  'unimplemented!('
  '// TODO'
  'fatalError("not implemented"'
  'xpc_shmem_create'
  'os_workgroup_'
  'withSecurityScope'
  'statvfs('
)

# ---- exceptions ------------------------------------------------------------------------------
# Parallel arrays (bash 3.2: no associative arrays). Every entry is (file, pattern, the text the
# offending line MUST also contain, why). Keep them few and justified in review.
EXCL_FILE=()
EXCL_PAT=()
EXCL_NEED=()
EXCL_WHY=()

# 1. A doc comment that says the API is absent on iOS. The word is the lesson, not a call: the same
#    line must also read "the bookmark is written with `options: []`", so `.withSecurityScope` used
#    for real still fails.
EXCL_FILE+=("ios-app/HyperCore/System/IncomingFileRouter.swift")
EXCL_PAT+=("withSecurityScope")
EXCL_NEED+=("the bookmark is written with")
EXCL_WHY+=("doc comment: iOS has no .withSecurityScope; bookmarks are written with options: []")

# 2. The host-side free-space query of the pipeline and of the NUP reader. Both call the libc
#    binding (never the C symbol directly), and Apple targets above them use
#    kCFURLVolumeAvailableCapacity*; this is the documented fallback, not a shortcut around the
#    seam (see crates/ibuilder-nup/src/sys.rs, free_bytes).
EXCL_FILE+=("crates/ibuilder-pipeline/src/sys/mod.rs")
EXCL_PAT+=("statvfs(")
EXCL_NEED+=("libc::statvfs(")
EXCL_WHY+=("host free-space query through the libc binding; the Apple path is the CF capacity key")
EXCL_FILE+=("crates/ibuilder-nup/src/sys.rs")
EXCL_PAT+=("statvfs(")
EXCL_NEED+=("libc::statvfs(")
EXCL_WHY+=("same query, same libc binding (free_bytes_strict; the one unsafe of the crate)")
EXCL_FILE+=("crates/hc-vfs/src/ncz.rs")
EXCL_PAT+=("statvfs(")
EXCL_NEED+=("libc::statvfs(")
EXCL_WHY+=("host free-space query before NCZ spill file allocation through the libc binding")
EXCL_FILE+=("crates/ibuilder-ffi/src/unpack.rs")
EXCL_PAT+=("statvfs(")
EXCL_NEED+=("libc::statvfs(")
EXCL_WHY+=("host free-space query before archive unpack through the libc binding")

# 3. Upstream Public-Domain LZHAM decompressor headers vendored verbatim in crates/ibuilder-lzham/vendor/.
EXCL_FILE+=("crates/ibuilder-lzham/vendor/include/lzham.h")
EXCL_PAT+=("// TODO")
EXCL_NEED+=("With large dictionaries this function could take a while")
EXCL_WHY+=("vendored upstream LZHAM header comment")
EXCL_FILE+=("crates/ibuilder-lzham/vendor/include/lzham.h")
EXCL_PAT+=("// TODO")
EXCL_NEED+=("Might be useful to provide an API to control this at runtime")
EXCL_WHY+=("vendored upstream LZHAM header comment")
EXCL_FILE+=("crates/ibuilder-lzham/vendor/lzhamdecomp/lzham_core.h")
EXCL_PAT+=("// TODO")
EXCL_NEED+=("compiled/tested on these platforms yet")
EXCL_WHY+=("vendored upstream LZHAM header comment")
EXCL_FILE+=("crates/ibuilder-lzham/vendor/lzhamdecomp/lzham_platform.h")
EXCL_PAT+=("// TODO")
EXCL_NEED+=("__sync_synchronize() on other platforms")
EXCL_WHY+=("vendored upstream LZHAM header comment")
# ---- end exceptions --------------------------------------------------------------------------

WORK="$(mktemp -d "${TMPDIR:-/tmp}/gate-stubs.XXXXXX")" || exit 2
trap 'rm -rf "$WORK"' EXIT
HITS="$WORK/hits.txt"
: >"$HITS"

# One grep pass per pattern; -I skips binaries, -n keeps the line, -F makes the pattern literal.
for pat in "${PATTERNS[@]}"; do
  grep -rInF "${PRUNE[@]}" -- "$pat" "${ROOTS[@]}" 2>/dev/null >>"$HITS"
done
# A line carrying two patterns is found twice: judge it once.
sort -u "$HITS" -o "$HITS" 2>/dev/null

# Expand only what an exception allowed; everything else is a violation.
VIOLATIONS="$WORK/violations.txt"
: >"$VIOLATIONS"
EXCL_USED="$WORK/used.txt"
: >"$EXCL_USED"

while IFS= read -r line; do
  rel="${line%%:*}"
  rest="${line#*:}"
  lineno="${rest%%:*}"
  text="${rest#*:}"
  allowed=1
  matched=0
  bad=""
  # The pattern is not in the grep line: find which one matched (needed to pair it with EXCL_PAT).
  # Every pattern the line carries must be covered by an exception, not just one of them.
  for pat in "${PATTERNS[@]}"; do
    case "$text" in
      *"$pat"*)
        matched=1
        pat_allowed=0
        i=0
        while [ "$i" -lt "${#EXCL_FILE[@]}" ]; do
          if [ "$rel" = "${EXCL_FILE[$i]}" ] && [ "$pat" = "${EXCL_PAT[$i]}" ]; then
            need="${EXCL_NEED[$i]}"
            case "$text" in
              *"$need"*) pat_allowed=1; printf '%s|%s\n' "${EXCL_FILE[$i]}" "${EXCL_PAT[$i]}" >>"$EXCL_USED" ;;
            esac
          fi
          i=$((i + 1))
        done
        if [ "$pat_allowed" = 0 ]; then allowed=0; bad="$bad${bad:+ }$pat"; fi
        ;;
    esac
  done
  [ "$matched" = 1 ] || allowed=0
  [ "$allowed" = 1 ] || printf '%s\t%s\t%s\t%s\n' "$rel" "$lineno" "$bad" "$(printf '%s' "$text" | sed 's/^[[:space:]]*//' | cut -c1-100)" >>"$VIOLATIONS"
done <"$HITS"

# An exception nothing hits any more is dead weight that will silently cover a future call: say so.
STALE=0
i=0
while [ "$i" -lt "${#EXCL_FILE[@]}" ]; do
  if ! grep -qxF "${EXCL_FILE[$i]}|${EXCL_PAT[$i]}" "$EXCL_USED"; then
    STALE=1
    printf '  note: stale exception, nothing matched: %s [%s] -- %s\n' "${EXCL_FILE[$i]}" "${EXCL_PAT[$i]}" "${EXCL_WHY[$i]}"
  fi
  i=$((i + 1))
done

NFILES=$(find "${ROOTS[@]}" -type d \( -name target -o -name build -o -name dist -o -name .build \
           -o -name DerivedData -o -name .git -o -name node_modules \) -prune -o -type f -print 2>/dev/null \
         | wc -l | tr -d ' ')
NHITS=$(wc -l <"$VIOLATIONS" | tr -d ' ')
NEXCL=$(wc -l <"$EXCL_USED" | tr -d ' ')

if [ "$NHITS" -ne 0 ]; then
  echo "FAIL anti-stubs: $NHITS forbidden occurrence(s) in $SCOPE"
  sort -t"$(printf '\t')" -k1,1 -k2,2n "$VIOLATIONS" | while IFS="$(printf '\t')" read -r f l p t; do
    printf '  %s:%s: %s\n      %s\n' "$f" "$l" "$p" "$t"
  done
  echo "  rule: no todo!/unimplemented!/TODO/fatalError-not-implemented, no macOS-only XPC/workgroup/security-scope"
  echo "        API, no direct statvfs; replace the stub with code, or add a justified, line-precise exception"
  echo "        to scripts/gate-stubs.sh. The exceptions it already carries:"
  i=0
  while [ "$i" -lt "${#EXCL_FILE[@]}" ]; do
    printf '          %s  [%s]  %s\n' "${EXCL_FILE[$i]}" "${EXCL_PAT[$i]}" "${EXCL_WHY[$i]}"
    i=$((i + 1))
  done
  exit 1
fi

echo "PASS anti-stubs: 0 hit in $NFILES file(s) in $SCOPE; ${#PATTERNS[@]} patterns, $NEXCL allowed occurrence(s) in ${#EXCL_FILE[@]} documented exception(s)"
[ "$STALE" = 0 ] || echo "  (exceptions above need review: one no longer matches anything)"
exit 0
