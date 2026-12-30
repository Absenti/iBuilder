#!/usr/bin/env bash
# release-local.sh -- the local twin of .github/workflows/engine-bump.yml: every gate, the IPA, the SideStore source entry, on THIS Mac. No network, no git push, no GitHub call
# (except --next, whose make-next-base.sh clones LNPANDY/NX2Apple; nothing is sent anywhere).
#
#   scripts/release-local.sh [--next] [--skip-tests] [--repo OWNER/REPO] [--notes TEXT] [--dry-run]
#
#   (default)      the shipped engine: scripts/build-host.sh device, then the IPA
#   --next         the NEXT engine base first: scripts/make-next-base.sh, its shader chain id compared with SHIPPED_CHAIN of sidestore/engine-pin.env; if it moved the run STOPS (exit 3)
#                  with the summary the CI would put in an issue (an app update with a new Rust shader port is needed); else IBUILDER_ENGINE_NEXT=1 scripts/build-host.sh with EXPECT_CHAIN=SHIPPED_CHAIN
#   --skip-tests   gate-all.sh --no-tests and no `cargo test --release`: the quick gates only (a release made like this is NOT what the CI would publish)
#   --repo         OWNER/REPO for the downloadURL of the source entry (default $SOURCE_REPO, else the placeholder of update-source.py)
#   --notes        release notes of the version (French)
#   --dry-run      print the steps, run nothing
#
# Steps, each one stops the run when red (all of them need scripts/local.env, docs/BUILDING.md):
#   1. scripts/gate-all.sh --no-tests        stubs, pbxproj, ABI
#   2. cargo test --release --workspace --exclude ibuilder-glvk      (ibuilder-glvk drives external tools and is the one known exclusion of gate-all.sh)
#   3. scripts/build-host.sh device          with HOST_TESTS=1: the engine's own self-tests, on this Mac
#   4. package-ipa.sh device                 CFBundleVersion = UTC YYYYMMDDHHMM, signs, runs verify-ipa.sh
#   5. verify-ipa.sh <ipa> device            again, on the file that is copied out
#   6. the IPA and its .sha256 are copied to dist/release/, then scripts/update-source.py adds the version to apps.json and validates it
# Nothing is committed: `git diff apps.json` shows what changed. Uploading dist/release/*.ipa as a release asset is yours (the URL in the entry assumes tag v<version>-<build>).
set -uo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
NEXT=0; SKIP_TESTS=0; REPO="${SOURCE_REPO:-}"; NOTES=""; DRY=0
while [ $# -gt 0 ]; do
  case "$1" in
    --next) NEXT=1 ;;
    --skip-tests) SKIP_TESTS=1 ;;
    --repo) REPO="${2:?}"; shift ;;
    --notes) NOTES="${2:?}"; shift ;;
    --dry-run) DRY=1 ;;
    -h|--help) sed -n '2,24p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "release-local.sh: unknown argument $1" >&2; exit 2 ;;
  esac
  shift
done
say() { printf '\033[1m== %s\033[0m\n' "$*" >&2; }
run() { echo "+ $*" >&2; [ "$DRY" = 1 ] && return 0; "$@"; }
die() { echo "release-local.sh: FAIL: $*" >&2; exit 1; }
[ -f "$ROOT/scripts/local.env" ] && . "$ROOT/scripts/local.env"
[ -f "$ROOT/sidestore/engine-pin.env" ] && . "$ROOT/sidestore/engine-pin.env"
[ "$DRY" = 1 ] || [ -f "$ROOT/scripts/local.env" ] || die "no scripts/local.env (scripts/local.env.example): the engine inputs are not in this repository"

say "1. gates (stubs, pbxproj, ABI)"
run scripts/gate-all.sh --no-tests || die "gate-all.sh"
if [ "$SKIP_TESTS" = 0 ]; then
  say "2. cargo test --release --workspace --exclude ibuilder-glvk"
  run cargo test --release --workspace --exclude ibuilder-glvk || die "cargo test"
else say "2. cargo test: skipped (--skip-tests)"; fi

HOST=scripts/build-host.sh
if [ "$NEXT" = 1 ]; then
  say "3a. next engine base (network: github.com/LNPANDY/NX2Apple)"
  if [ "$DRY" = 0 ]; then
    BASE="$(scripts/make-next-base.sh | tail -n 1)" || die "make-next-base.sh"
    CHAIN="$(grep -o 'DMSH_CHAIN "[0-9a-f]*"' "$BASE/dm/gfx/nvn/dmsh_chain.h" | cut -d'"' -f2)"
    echo "next base $BASE, shader chain $CHAIN (shipped: ${SHIPPED_CHAIN:-unknown})" >&2
    if [ "$CHAIN" != "${SHIPPED_CHAIN:-}" ]; then
      echo "release-local.sh: the shader chain id moved ($SHIPPED_CHAIN -> $CHAIN): every game's shader library must be rebuilt and the Rust stage-3 port updated. Nothing is built or listed (docs/RELEASE-PIPELINE.md, docs/ENGINE-UPSTREAM-SYNC.md)." >&2
      exit 3
    fi
    export NXPOCKET_ENGINE_BASE="$BASE" EXPECT_CHAIN="$SHIPPED_CHAIN"
  else echo "+ scripts/make-next-base.sh (then the chain id is compared with SHIPPED_CHAIN)" >&2; fi
  export IBUILDER_ENGINE_NEXT=1
fi

say "3. $HOST device (HOST_TESTS=1)"
if [ "$DRY" = 1 ]; then echo "+ HOST_TESTS=1 $HOST device" >&2; else HOST_TESTS=1 "$HOST" device || die "$HOST"; fi

say "4. package-ipa.sh device"
run scripts/package-ipa.sh device || die "package-ipa.sh"
if [ "$DRY" = 1 ]; then
  echo "+ verify-ipa.sh, copy to dist/release/, update-source.py (dry run: stopped here)" >&2; exit 0
fi
IPA="$(ls -t "$ROOT"/dist/iBuilderNX-[0-9]*.ipa 2>/dev/null | head -n 1)"
[ -f "$IPA" ] || die "package-ipa.sh left no dist/iBuilderNX-<date>.ipa"

say "5. verify-ipa.sh $(basename "$IPA")"
scripts/verify-ipa.sh "$IPA" device || die "verify-ipa.sh"

say "6. dist/release + apps.json"
mkdir -p "$ROOT/dist/release"
cp -f "$IPA" "$ROOT/dist/release/"
( cd "$ROOT/dist/release" && shasum -a 256 "$(basename "$IPA")" > "$(basename "$IPA").sha256" )
info() { unzip -p "$IPA" 'Payload/*.app/Info.plist' | plutil -extract "$1" raw -; }
args=(--tag "v$(info CFBundleShortVersionString)-$(info CFBundleVersion)" --ipa "$IPA" --update-permissions)
[ -n "$REPO" ] && args+=(--repo "$REPO")
[ -n "$NOTES" ] && args+=(--notes "$NOTES")
python3 -I scripts/update-source.py "${args[@]}" || die "update-source.py"
echo >&2
echo "done: dist/release/$(basename "$IPA") (+ .sha256), apps.json updated, nothing committed or pushed." >&2
# without its file online the app finds no start list for any game, and only its log says so
for f in "$ROOT"/dist/seed-lists/pso-lists-*.bin; do
  [ -f "$f" ] && echo "publish BEFORE the IPA, when its release does not exist yet: dist/seed-lists/$(basename "$f") (docs/RELEASE-PIPELINE.md, « Les listes de départ »)" >&2
done
exit 0
