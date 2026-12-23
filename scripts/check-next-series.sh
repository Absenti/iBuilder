#!/usr/bin/env bash
# scripts/check-next-series.sh [--record] -- engine-patches-next/ against engine-patches/: has the shipped series moved since the next one was cut?
#
#   scripts/check-next-series.sh            exit 0 when every shipped patch is accounted for, 1 and the list when not
#   scripts/check-next-series.sh --record   rewrite engine-patches-next/SHIPPED.sha256 from the shipped series as it is now (after a re-cut, never before)
#
# engine-patches-next/ is a re-cut of engine-patches/ on another engine base (docs/ENGINE-UPSTREAM-SYNC.md). It stays right only while the shipped series stays what it was when it was cut, so this
# checks three things, none of which needs an engine tree:
#   1. SHIPPED.sha256 (sha256 of every engine-patches/0[45]*.patch at the cut) still matches the shipped series: a patch that changed, or one that came after (0547 ...), has to be re-cut, or
#      recorded as dropped in PORTING.tsv, and then --record run;
#   2. PORTING.tsv has one row per shipped patch (PORTING.tsv is where "why is it not in the next series" is answered);
#   3. the rows and the files agree: UNCHANGED / RECUT / KEPT / NEW rows have their .patch in engine-patches-next/, DROPPED / DEFERRED rows do not.
# build-host.sh runs it with IBUILDER_ENGINE_NEXT=1 and stops on a failure (IBUILDER_NEXT_DRIFT_OK=1 builds anyway, naming what drifted).
set -uo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SHIP="$ROOT/engine-patches"; NEXT="$ROOT/engine-patches-next"; REC="$NEXT/SHIPPED.sha256"; POR="$NEXT/PORTING.tsv"
sha() { shasum -a 256 "$1" | cut -d' ' -f1; }
if [ "${1:-}" = --record ]; then
  tmp="$REC.tmp.$$"
  for p in "$SHIP"/0[45]*.patch; do printf '%s  %s\n' "$(sha "$p")" "$(basename "$p")"; done > "$tmp"
  mv "$tmp" "$REC"
  echo "recorded $(wc -l < "$REC" | tr -d ' ') shipped patches in $REC"; exit 0
fi
[ -f "$REC" ] && [ -f "$POR" ] || { echo "FAIL: $REC or $POR is missing" >&2; exit 1; }
bad=0
say_bad() { echo "  - $*" >&2; bad=$((bad + 1)); }
for p in "$SHIP"/0[45]*.patch; do
  n="$(basename "$p")"
  want="$(awk -v n="$n" '$2 == n {print $1}' "$REC")"
  if [ -z "$want" ]; then say_bad "$n is a shipped patch the next series was not cut with (not in SHIPPED.sha256): port it to engine-patches-next/ (or add a DROPPED row to PORTING.tsv), then scripts/check-next-series.sh --record"
  elif [ "$want" != "$(sha "$p")" ]; then say_bad "$n changed since the next series was cut (sha256 differs from SHIPPED.sha256): re-cut engine-patches-next/$n, then --record"
  fi
  row="$(awk -F'\t' -v n="$n" '$1 == n && $2 == "engine-patches" {print $3}' "$POR")"
  [ -n "$row" ] || say_bad "$n has no row in PORTING.tsv"
done
while IFS= read -r line; do
  n="${line#*  }"; [ -f "$SHIP/$n" ] || say_bad "$n is in SHIPPED.sha256 but no longer in engine-patches/ (removed from the shipped series): decide whether engine-patches-next/ keeps it, then --record"
done < "$REC"
while IFS=$'\t' read -r n series status note; do
  [ "$n" = patch ] && continue
  case "$series" in
    "engine-patches"|"engine-patches-next only") target="$NEXT/$n"; label="engine-patches-next/$n" ;;
    "paches/engine (base)") target="$NEXT/base/$n"; label="engine-patches-next/base/$n" ;;
    "engine-patches-next/host") target="$NEXT/host/$n"; label="engine-patches-next/host/$n" ;;
    "engine-patches-next/load") target="$NEXT/load/$n"; label="engine-patches-next/load/$n" ;;
    "engine-patches-next only (load/)") target="$NEXT/$n"; label="engine-patches-next/$n" ;;
    *) say_bad "PORTING.tsv: $n has unknown series '$series'"; continue ;;
  esac
  case "$status" in
    UNCHANGED|RECUT|KEPT|NEW) [ -f "$target" ] || say_bad "PORTING.tsv says $n is $status but $label does not exist" ;;
    DROPPED*|DEFERRED*|REDUCED*) [ ! -f "$target" ] || say_bad "PORTING.tsv says $n is $status but $label exists" ;;
    RESERVED*) ;;   # a slot kept for a shipped patch that is not there yet (a glob in the first column): nothing to check
    *) say_bad "PORTING.tsv: $n has the status '$status' (UNCHANGED, RECUT, KEPT, NEW, DROPPED (...), DEFERRED, REDUCED (...), RESERVED)" ;;
  esac
done < "$POR"
for f in "$NEXT"/0*.patch; do
  n="$(basename "$f")"
  awk -F'\t' -v n="$n" '$1 == n && ($2 == "engine-patches" || $2 == "engine-patches-next only" || $2 == "engine-patches-next only (load/)") {f = 1} END {exit !f}' "$POR" || say_bad "engine-patches-next/$n has no row in PORTING.tsv"
done
for pair in "base:paches/engine (base)" "host:engine-patches-next/host" "load:engine-patches-next/load"; do
  sub="${pair%%:*}"; ser="${pair#*:}"
  for f in "$NEXT/$sub"/0*.patch; do
    [ -f "$f" ] || continue
    n="$(basename "$f")"
    awk -F'\t' -v n="$n" -v s="$ser" '$1 == n && $2 == s {f = 1} END {exit !f}' "$POR" || say_bad "engine-patches-next/$sub/$n has no row in PORTING.tsv (series '$ser')"
  done
done
if [ $bad -gt 0 ]; then echo "check-next-series: $bad problem(s): the next series is not the shipped one re-cut" >&2; exit 1; fi
echo "check-next-series: engine-patches-next/ matches the shipped series it was cut from ($(wc -l < "$REC" | tr -d ' ') patches, every one accounted for in PORTING.tsv)"
