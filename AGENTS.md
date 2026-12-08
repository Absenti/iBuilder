# iBuilderNX — Règles de développement et d'audit

## Symétrie et invariants avant correctif
- **Zéro rustine locale sur une famille de cas** : lorsqu'un bug touche un opcode, une règle de priorité de fichiers ou une machine à états, auditer immédiatement tous les cas frères avant d'éditer et poser un invariant ou helper central plutôt qu'un `if` ponctuel.
- **Alignement complet des contrats** : toute fonction qui prédit ou reflète le comportement d'un autre module (ex. `profile::pso_nowait_default` face à `shaderpack::top_up_pack` et `shaderpack::refresh_pack_tables`) doit reproduire l'ensemble de ses conditions (validation `refresh.txt`, limites de taille, tampons `refresh-applied.txt`, portée `packs_are_the_apps`), pas uniquement l'existence d'un fichier.
- **Relecture adverse avant les longues vérifications** : avant de lancer `scripts/gate-all.sh` ou `scripts/package-ipa.sh`, relire son propre diff pour vérifier la symétrie sur les variantes voisines (modes de liaison, types scalaires/vecteurs, ordre d'exécution).
- **Tests d'équivalence et matriciels** : privilégier des tests qui balaient les combinaisons critiques ou comparent directement le prédicteur au comportement réel plutôt que des tests sur un seul cas isolé.

## Côté iOS / Swift et moteur
- **Symboles moteur (`RTLD_LOCAL`)** : `host-prebuilt.dylib` est chargé avec `RTLD_LOCAL` ; côté Swift, toujours résoudre les exports `dm_*` / `mtl_*` via `ibuilder_host_symbol(...)` (jamais `dlsym(RTLD_DEFAULT, ...)` seul).
- **Vérifications Swift & l10n** : après modification de la logique Swift, lancer `scripts/gate-swift-tests.sh` (ou `scripts/gate-all.sh --no-tests`), et lancer `scripts/l10n-extract.sh && scripts/check-l10n.sh` dès qu'une chaîne localisée Swift est ajoutée ou modifiée.

## Contraintes du dépôt
- Ne jamais modifier `engine-patches/` (série livrée figée ; les correctifs suivants vont dans `engine-patches-next/`), `ios-app/HyperCore/System/SlotGames.swift`, ni `ios-app/HyperCore.xcodeproj` (généré par `xcodegen`).
- Ne jamais pousser (`git push`) vers le dépôt distant sans demande explicite de l'utilisateur.
- **Ne jamais générer d'IPA automatiquement** : toujours demander confirmation à l'utilisateur avant de lancer `scripts/package-ipa.sh`.
