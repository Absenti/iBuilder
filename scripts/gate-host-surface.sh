#!/usr/bin/env bash
# gate-host-surface.sh [<root>] -- le contrat de la surface hote (contracts/host-surface.tsv) contre le depot.
#
#   scripts/gate-host-surface.sh            # verifie ce checkout
#   scripts/gate-host-surface.sh <root>     # verifie un autre checkout
#
# Ce que le gate refuse (chaque cas imprime la liste exacte) :
#   1. un symbole DEMANDE par le code (hostSym / engineSymbol / resolve / sym / host_symbol / lookup,
#      et la forme "<nom>".withCString({ ibuilder_host_symbol ... })) qui n'est pas dans le contrat ;
#   2. une ligne du contrat dont le symbole n'est plus demande nulle part (contrat perime) ;
#   3. une ligne dont un fichier de `requested_by` n'existe pas, ou n'y demande plus ce symbole ;
#   4. une colonne `verified_by` ou `from_patch` qui ne correspond plus au depot -- c'est-a-dire un
#      symbole ajoute a scripts/build-host.sh, a crates/hc-ota/src/host/gate.rs ou a un patch du
#      moteur sans que le contrat suive.
#
# Il imprime aussi, a chaque passage, ce que le depot ne peut pas garantir : les symboles demandes
# avec `verified_by=none` (aucune liste du depot ne dit qu'ils sont exportes : un hote qui ne les a
# pas degrade en silence), et les reglages `live=yes` -- ceux qui peuvent changer PENDANT une partie.
#
# Exit status: 0 contrat tenu, 1 desaccord, 2 outil ou checkout manquant. Lecture seule.
set -uo pipefail

ROOT="${1:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
[ -d "$ROOT" ] || { echo "gate-host-surface.sh: not a directory: $ROOT" >&2; exit 2; }
cd "$ROOT" || exit 2
command -v grep >/dev/null 2>&1 || { echo "gate-host-surface.sh: grep is missing" >&2; exit 2; }

TSV="contracts/host-surface.tsv"
BUILD="scripts/build-host.sh"
GATE="crates/hc-ota/src/host/gate.rs"
for f in "$TSV" "$BUILD" "$GATE"; do
  [ -f "$f" ] || { echo "FAIL host-surface: $f is missing -- the contract cannot be checked"; exit 1; }
done

WORK="$(mktemp -d "${TMPDIR:-/tmp}/gate-host-surface.XXXXXX")" || exit 2
trap 'rm -rf "$WORK"' EXIT

# ---- what the code asks for -------------------------------------------------------------------
# Only resolution call sites: a bare "dm_..." string elsewhere (a settings key, a shader variable in
# generated MSL) is not a symbol request, and must not enter the contract.
{
  grep -rhoE --include='*.swift' --include='*.c' --include='*.rs' \
    --exclude-dir=target --exclude-dir=tests --exclude-dir=Tests \
    '(hostSym|engineSymbol|resolve|host_sym|host_symbol|lookup|sym)\( *"[a-z0-9_]+"' \
    ios-app app crates | sed -E 's/.*"([a-z0-9_]+)"/\1/'
  grep -rhoE --include='*.swift' --exclude-dir=target --exclude-dir=tests --exclude-dir=Tests \
    '(^|[^A-Za-z0-9_])(int|void)\( *"dm_[a-z0-9_]+"' ios-app \
    | sed -E 's/.*"([a-z0-9_]+)"/\1/'
  grep -rhoE --include='*.swift' --exclude-dir=target --exclude-dir=tests --exclude-dir=Tests \
    '"[a-z0-9_]+"\.withCString\( *\{ *ibuilder_host_symbol' ios-app \
    | sed -E 's/^"([a-z0-9_]+)".*/\1/'
} | sort -u >"$WORK/asked"

# ---- what the contract declares ---------------------------------------------------------------
grep -v '^#' "$TSV" | grep -v '^[[:space:]]*$' | cut -f1 | sort -u >"$WORK/declared"

if [ ! -s "$WORK/declared" ]; then
  echo "FAIL host-surface: $TSV declares no symbol -- the contract has been emptied"
  exit 1
fi

# ---- 1 and 2: both directions ------------------------------------------------------------------
comm -23 "$WORK/asked" "$WORK/declared" >"$WORK/missing"
comm -13 "$WORK/asked" "$WORK/declared" >"$WORK/stale"
if [ -s "$WORK/missing" ]; then
  echo "FAIL host-surface: the code asks the host for symbols the contract does not declare:"
  sed 's/^/  /' "$WORK/missing"
  echo "  add a line to $TSV (symbol, kind, requested_by, verified_by, from_patch, live, note)"
fi
if [ -s "$WORK/stale" ]; then
  echo "FAIL host-surface: $TSV declares symbols nothing in the repository asks for (stale contract):"
  sed 's/^/  /' "$WORK/stale"
fi
[ -s "$WORK/missing" ] || [ -s "$WORK/stale" ] && exit 1

# ---- the two lists the repository keeps --------------------------------------------------------
REQ_COMMON="$(sed -nE 's/^REQ_COMMON="([^"]+)".*/\1/p' "$BUILD" | head -1)"
REQ_NEXT="$(sed -nE 's/^\[ "\$ENGINE_NEXT" = 1 \] && REQ_COMMON="\$REQ_COMMON ([^"]+)".*/\1/p' "$BUILD" | head -1)"
REQ_IOS="$REQ_COMMON nvn_live_set nvn_live_ready"
REQ_GATE="$(sed -n '/^pub const REQUIRED_COMMON/,/];/p' "$GATE" | grep -oE '"[a-z0-9_]+"' | tr -d '"')"
if [ -z "$REQ_COMMON" ] || [ -z "$REQ_GATE" ]; then
  echo "FAIL host-surface: could not read the export list from $BUILD or $GATE -- the gate cannot compare"
  exit 1
fi

# ---- per row: files, verified_by, from_patch ---------------------------------------------------
BAD=0
while IFS=$'\t' read -r sym kind req decl patch live note; do
  [ -z "${sym:-}" ] && continue

  # every file named in requested_by must still ask for this symbol
  IFS=',' read -r -a files <<<"$req"
  for f in "${files[@]}"; do
    if [ ! -f "$f" ]; then
      echo "FAIL host-surface: $sym names $f, which does not exist"
      BAD=1
      continue
    fi
    grep -qE "(hostSym|engineSymbol|resolve|host_sym|host_symbol|lookup|sym)\( *\"$sym\"|(^|[^A-Za-z0-9_])(int|void)\( *\"$sym\"|\"$sym\"\.withCString" "$f" || {
      echo "FAIL host-surface: $f no longer asks for $sym (stale requested_by)"
      BAD=1
    }
  done

  # verified_by, recomputed from the repository
  want=""
  case " $REQ_IOS " in *" $sym "*) want="build-host" ;; esac
  case " $REQ_NEXT " in *" $sym "*) [ -z "$want" ] && want="build-host:next" ;; esac
  if printf '%s\n' "$REQ_GATE" | grep -qxF "$sym"; then want="${want:+$want,}gate"; fi
  want="${want:-none}"
  if [ "$want" != "$decl" ]; then
    echo "FAIL host-surface: $sym is verified_by=\"$want\" in the repository, the contract says \"$decl\""
    BAD=1
  fi

  # from_patch, recomputed: which engine patches name this symbol (provenance, not a guarantee)
  got="$(grep -rlE --include='*.patch' "(^|[^A-Za-z0-9_])$sym([^A-Za-z0-9_]|$)" \
           engine-patches engine-patches-next 2>/dev/null \
         | xargs -n1 basename 2>/dev/null | sort -u | head -2 | paste -sd, -)"
  got="${got:-none}"
  if [ "$got" != "$patch" ]; then
    echo "FAIL host-surface: $sym from_patch=\"$got\" in the repository, the contract says \"$patch\""
    BAD=1
  fi

  case "$live" in
    yes|no|na|n/a) ;;
    *) echo "FAIL host-surface: $sym has live=\"$live\" (expected yes, no or n/a)"; BAD=1 ;;
  esac
done < <(grep -v '^#' "$TSV" | grep -v '^[[:space:]]*$')

if [ "$BAD" -ne 0 ]; then
  echo
  echo "FAIL host-surface: $TSV no longer describes the repository (see the lines above)"
  exit 1
fi

# ---- what the repository cannot guarantee, printed every run -----------------------------------
echo "PASS host-surface: $(wc -l <"$WORK/declared" | tr -d ' ') symbols, contract and repository agree"
echo
echo "settings that can change DURING a game (live=yes):"
grep -v '^#' "$TSV" | awk -F'\t' '$6=="yes" {printf "  %-28s %s\n", $1, $7}'
echo
UNVERIFIED="$(grep -v '^#' "$TSV" | awk -F'\t' '$4=="none" {print $1}' | sort)"
if [ -n "$UNVERIFIED" ]; then
  echo "asked with verified_by=none -- no list in this repository says the host exports them, so a host"
  echo "that lacks one degrades in silence (the app skips the call):"
  printf '%s\n' "$UNVERIFIED" | sed 's/^/  /'
fi
exit 0
