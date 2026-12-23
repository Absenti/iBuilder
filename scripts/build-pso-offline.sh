#!/usr/bin/env bash
# build-pso-offline.sh -- Wrapper Mac pour generer une archive de pipelines Metal 4 hors-ligne
# (`pso/` : <arch>.mtl4a + prebuilt.tsv + rest_pairs.tsv) via `dm/gfx/tools/pso_offline.py` de nxnative.
#
# Usage :
#   scripts/build-pso-offline.sh --msl <dossier b-<chain>> --out <dossier pso> --work <dossier de travail>
#                                [--game <title_id>]
#                                [--gpu g18p[,g17p]] [--depth gl|zero] [--os-min 27.0] [--jobs N]
#                                [--engine-dir <checkout nxnative>] [args supplementaires...]
#
# Une fois genere, copier le dossier `--out` dans `Documents/games/<title_id>/pso/` sur l'iPhone
# (ou l'importer depuis la fiche du jeu dans iBuilderNX -> « Archives Metal 4 (pso/) »).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ENGINE_DIR="${NXNATIVE_DIR:-}"
PASS_ARGS=()

while [ $# -gt 0 ]; do
  case "$1" in
    --engine-dir)
      [ $# -ge 2 ] || { echo "build-pso-offline.sh: --engine-dir requiert un chemin" >&2; exit 2; }
      ENGINE_DIR="$2"
      shift 2
      ;;
    -h|--help)
      sed -n '2,13p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      PASS_ARGS+=("$1")
      shift
      ;;
  esac
done

PSO_SCRIPT=""
for cand in \
  "${ENGINE_DIR:+$ENGINE_DIR/dm/gfx/tools/pso_offline.py}" \
  "$ROOT/target/deps/engine/dm/gfx/tools/pso_offline.py" \
  "$ROOT/target/deps/nx2apple/engine/dm/gfx/tools/pso_offline.py"
do
  if [ -n "$cand" ] && [ -f "$cand" ]; then
    PSO_SCRIPT="$cand"
    break
  fi
done

if [ -z "$PSO_SCRIPT" ]; then
  echo "[RED] pso_offline.py introuvable. Passe --engine-dir <checkout nxnative> ou definis NXNATIVE_DIR." >&2
  exit 1
fi

if ! command -v xcrun >/dev/null 2>&1; then
  echo "[RED] xcrun est requis sur macOS (Xcode / metal-tt)." >&2
  exit 1
fi

exec python3 "$PSO_SCRIPT" --platform ios "${PASS_ARGS[@]}"
