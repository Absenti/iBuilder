# Pipeline de publication : source SideStore, bump du moteur, release locale

État : publié dans `Absenti/iBuilder` ; `engine-bump.yml` reste désactivé (§3). Trois pièces, qui font la même chose à des endroits différents :

| Pièce | Où | Réseau |
|---|---|---|
| `apps.json` + `scripts/make-source.sh` | la source SideStore / AltStore et l'outil qui y ajoute une version à partir d'une IPA | aucun |
| `scripts/release-local.sh` | portes, IPA, entrée de source, sur ce Mac | aucun (sauf `--next` : clone de NX2Apple) |
| `.github/workflows/engine-bump.yml` | la même chaîne, planifiée, sur un runner macOS qui a les entrées du moteur | GitHub |

C'est la **seule** source du dépôt : `.github/workflows/release.yml` (une release publiée à la main) et `engine-bump.yml` y ajoutent leurs versions.

## 0. L'identifiant : celui d'iBuilder (`dev.ibuilder.app`)

Décision du propriétaire (2026-12-07) : iBuilderNX est publié sous l'identifiant d'iBuilder, `dev.ibuilder.app`, pour **remplacer** l'app iBuilder installée au lieu de s'installer à côté d'elle. iOS garde alors le dossier de l'app (Documents) : sauvegardes, `prod.keys`, fichiers de jeux.

* **Mêmes chemins de sauvegarde** (vérifié dans le code des deux apps) : `Documents/games/<TitleID>/save` et `save_device` (le `DM_SAVE` du moteur, identifiant en majuscules), et les copies `Documents/SaveBackups/<Jeu> [<TitleID>]/<date> <origine>.zip` au même format. `prod.keys` est à la racine de Documents dans les deux.
* **Les builds d'iBuilder ne sont pas repris** : ils viennent d'un autre moteur, l'app les présente à reconstruire. Les sauvegardes restent.
* **Version** : SideStore ne propose une mise à jour que si `CFBundleShortVersionString` est plus grande que celle installée (iBuilder publiait 0.1.8) : iBuilderNX a donc commencé à 0.2.0, et chaque release augmente `MARKETING_VERSION` (0.2.7 après la 0.2.6). `CFBundleVersion` (`YYYYMMDDHHMM`) est toujours plus grand que les numéros d'iBuilder (12).
* **Source** : SideStore cherche les mises à jour d'une app dans la source qui l'a installée. Pour que les installations d'iBuilder la reçoivent, l'IPA doit être publiée dans la source d'iBuilder (`Absenti/iBuilder`, `apps.json`, identifiant de source `dev.ibuilder.source`), ou installée à la main par-dessus (même identifiant : Documents est gardé).
* Les autres identifiants ne changent pas : les jeux exportés (`dev.ibuildernx.game.<id>`), le type de fichier `dev.ibuildernx.switch-archive`, les services du trousseau.

## 1. La source (`apps.json`)

Format : la spécification AltStore (<https://faq.altstore.io/developers/make-a-source>), que SideStore lit à l'identique. La documentation de SideStore (docs.sidestore.io) n'a pas de page sur le format (404 le 2026-11-29) : les noms de champs viennent de la page AltStore, pas d'une supposition.

* App : `bundleIdentifier` `dev.ibuilder.app` (sensible à la casse), `name`, `developerName`, `localizedDescription` (français), `category` `utilities`, `iconURL`, `versions`, `appPermissions`.
* Version : `version` = `CFBundleShortVersionString`, `buildVersion` = `CFBundleVersion` (l'entier monotone `YYYYMMDDHHMM` UTC que `package-ipa.sh` injecte : le plus récent d'abord, c'est le premier de la liste qui est « la dernière »), `date`, `downloadURL`, `size` (octets), `minOSVersion`, `localizedDescription` (notes), et `sha256`.
  La page AltStore ne documente **pas** `sha256` pour une version ; il est écrit quand même (les clients qui ne le connaissent pas l'ignorent) et sert aux vérifications du pipeline.
* `appPermissions.entitlements` : AltStore compare cette liste à l'IPA et **refuse l'installation si elles diffèrent**. `make-source.sh` la relit donc dans la signature de l'exécutable (`codesign`, sinon `ldid`) ; aujourd'hui : `com.apple.developer.kernel.increased-memory-limit`. `appPermissions.privacy` : les clés `*UsageDescription` de l'Info.plist (aucune aujourd'hui).
* `news` : une entrée (`identifier` unique).
* La liste `versions` reprend celles d'iBuilder (0.1.0 à 0.1.8) ; chaque nouvelle entrée vient de `release-local.sh` ou du workflow `release.yml`, jamais d'une édition à la main.

### Le dépôt hébergeur : `Absenti/iBuilder`

`sourceURL`, `iconURL`, `website` et `downloadURL` pointent vers `Absenti/iBuilder`. Les outils gardent `OWNER/REPO` comme valeur par défaut pour un fork : `make-source.sh --repo <owner>/<repo>` (ou la variable d'environnement `SOURCE_REPO`) le remplace dans tout le fichier, et le workflow passe le dépôt où il tourne. L'URL de téléchargement est :

```
https://github.com/<owner>/<repo>/releases/download/<tag>/<nom-de-l-ipa>
```

avec le tag `v<version>-<build>` par défaut (par exemple `v0.1.0-202611290610`). L'IPA doit être jointe à la release de ce tag sous exactement ce nom (`--url` pour une autre adresse).

### `scripts/make-source.sh <ipa>`

Lit l'IPA (jamais modifiée) : identifiant, version, build, iOS minimum, taille, sha256, entitlements, clés de confidentialité. Ajoute la version ou remplace celle qui a le même couple version + build, trie, garde les 10 dernières (`--keep`), valide tout le fichier **avant** d'écrire, écrit de façon atomique. `--out` écrit ailleurs sans toucher la source ; `--validate` ne fait que valider. Exemple sur l'IPA de test (copie de travail, la vraie source n'est pas modifiée) :

```
scripts/make-source.sh ~/Downloads/iBuilderNX-test.ipa --repo example-owner/iBuilderNX --out /tmp/apps-test.json
{
  "version": "0.1.0",
  "buildVersion": "202611290610",
  "date": "2026-11-29T06:10:00Z",
  "localizedDescription": "iBuilderNX 0.1.0 (build 202611290610).",
  "downloadURL": "https://github.com/example-owner/iBuilderNX/releases/download/v0.1.0-202611290610/iBuilderNX-test.ipa",
  "size": 20549376,
  "sha256": "c49f46a42aa183defa2bb241334d2ad1b5f01046f8efaf7818f05f722beead56",
  "minOSVersion": "17.0"
}
```

## 2. En local : `scripts/release-local.sh`

```
scripts/release-local.sh [--next] [--skip-tests] [--repo OWNER/REPO] [--notes TEXTE] [--dry-run]
```

Dans l'ordre, chaque étape rouge arrête la course : `gate-all.sh --no-tests` ; `cargo test --release --workspace --exclude ibuilder-glvk` (`ibuilder-glvk` pilote des outils externes : la seule exclusion connue de `gate-all.sh`) ; `build-host.sh device` avec `HOST_TESTS=1` ; `package-ipa.sh device` ; `verify-ipa.sh` ; copie de l'IPA et de son `.sha256` dans `dist/release/` ; `make-source.sh`. Rien n'est commité ni poussé : `git diff apps.json` montre le résultat ; téléverser l'IPA sur la release est à faire à la main.

`--next` part de la base moteur suivante (`make-next-base.sh`, qui clone NX2Apple) et compare son **identifiant de chaîne de shaders** à `SHIPPED_CHAIN` (`sidestore/engine-pin.env`). S'il a bougé : arrêt (code 3) et le message que la CI mettrait dans une issue, sans rien construire. `--skip-tests` fait une version « rapide » qui n'est **pas** ce que la CI publierait.

## 3. Le workflow `engine-bump.yml`

Désactivé tant que la variable de dépôt `ENGINE_BUMP_ENABLED` n'est pas `true` (chaque job la teste), jamais lancé dans un fork, et de toute façon rien n'est poussé.

**Sécurité : sur le dépôt public, laisser `ENGINE_BUMP_ENABLED` non défini** tant que le runner auto-hébergé n'est pas une machine dédiée et de confiance, réservée à ce dépôt : un runner auto-hébergé exécute le code des workflows du dépôt avec les droits de la machine. Le workflow ne part que d'une planification ou d'un `workflow_dispatch`, jamais d'une pull request. Déclencheurs : lundi 05:17 UTC et `workflow_dispatch` (`force`, `nx2apple_ref`).

1. **check** (Ubuntu) : le dernier release de `LNPANDY/NX2Apple` (résolu en commit) et celui de `seedds/nxnative` (sinon la tête de la branche par défaut) contre `sidestore/engine-pin.env`. Rien de neuf et pas de `force` : fin. Un nxnative neuf seul est signalé, pas construit : `engine.py sync` suit le pin porté par NX2Apple.
2. **engine** (macOS auto-hébergé) :
   * `scripts/make-next-base.sh` au nouveau commit NX2Apple (série de patchs de NX2Apple + `engine-patches-next/base`) ;
   * **chaîne de shaders changée** : rien n'est construit ni publié, une issue est ouverte (ou commentée) : il faut d'abord une mise à jour de l'app avec un nouveau portage Rust des shaders (`docs/ENGINE-UPSTREAM-SYNC.md`), puis `SHIPPED_CHAIN` est changé à la main ;
   * **même chaîne** : `cargo test --release`, `gate-all.sh`, `build-host-next.sh device` avec `HOST_TESTS=1` (applique `engine-patches-next/`, `EXPECT_CHAIN=SHIPPED_CHAIN` : le script lui-même refuse une chaîne différente), `package-ipa.sh device`, `verify-ipa.sh` ;
   * **tout vert** : release GitHub (IPA + `.sha256`), puis `apps.json` et `engine-pin.env` mis à jour sur la branche `release/engine-bump-<tag>` et une pull request (`main` est protégée : fusionner la PR est ce qui publie la mise à jour auprès des iPhone). Une étape rouge : une issue, pas de release.

Une release créée avec le `GITHUB_TOKEN` du job ne déclenche pas `release.yml` (règle de GitHub contre les exécutions récursives) ; ce workflow liste donc lui-même la version dans `apps.json`. De même, la PR ouverte ainsi ne lance pas la CI toute seule (voir `release.yml`).

`.github/actionlint.yaml` (nouveau) déclare l'étiquette `ibuildernx-engine`, sans quoi le job `workflows` de `ci.yml` rejetterait ce workflow.

### Ce qu'il lui faut pour tourner vraiment

| Besoin | Pourquoi |
|---|---|
| Un runner **auto-hébergé** `[self-hosted, macOS, ARM64, ibuildernx-engine]` | voir ci-dessous |
| Secret `ENGINE_LOCAL_ENV` (le texte de `scripts/local.env`) **ou** variable `ENGINE_LOCAL_ENV_PATH` (un fichier sur le runner) | surcharges locales optionnelles (`IBUILDER_HOST_WORKTREE`, `IBUILDER_ENGINE_DM`, … : `scripts/local.env.example`) ; pour un build autonome d'IPA, `./scripts/fetch-deps.sh` suffit |
| Variable `ENGINE_BUMP_ENABLED=true` | l'interrupteur |
| Réglage Actions > Workflow permissions > « Allow GitHub Actions to create and approve pull requests » | la PR de la source (comme `release.yml`) |
| Xcode, XcodeGen, la chaîne Rust du dépôt, `ldid` (sinon signature ad hoc), `gh`, `python3`, ~12 Go libres | `make-next-base.sh` refuse sous 12 Go libres ; la base fait ~1,2 Go |
| Le projet GitHub (`OWNER/REPO`) et un `iconURL` accessible | les URL de la source |

**Note sur les runners hébergés par GitHub :** le build de l'IPA est autonome (`scripts/fetch-deps.sh device --app-only` et `scripts/fetch-engine-inputs.sh`), mais leur Xcode le plus récent (26.6) ne compile pas l'app : les IPA depuis la 0.2.2 sont construites sur un Mac avec Xcode 27 et jointes à la main (docs/BUILDING.md, « Releasing ») ; en revanche, `HOST_TESTS=1` (reconstruction complète du moteur hôte avec tests graphiques) demande un GPU Metal qu'une VM macOS hébergée n'offre pas de façon fiable, et la suite complète de tests + build moteur reste plus rapide sur un runner macOS M-series avec cache chaud.
**Comment ça pourrait :** publier les entrées du moteur dans une archive privée (artefact de release d'un dépôt privé, lu avec un jeton), la dérouler sur `macos-latest` et écrire `scripts/local.env` à partir d'elle, puis passer `HOST_TESTS_SKIP` pour les tests qui demandent un GPU. Rien de cela n'est essayé ; c'est une piste, pas un état.

### État actuel du pin

`sidestore/engine-pin.env` garde le point de départ d'origine (NX2Apple `e39f6123…` v1.5.2, nxnative `34a7b06`, `SHIPPED_CHAIN=6c53446391cc`) : il ne sert qu'à `engine-bump.yml` (désactivé) et à `release-local.sh --next`, et **ne décrit plus le moteur courant**. `scripts/lib-engine-next.sh` cible nxnative `9f59267e` + NX2Apple `c2a619b3` (rebasé dans `engine-patches-next/fork/`), chaîne `bfe61e92d46e` ; l'archive `sidestore/engine-inputs.env` pointe encore le moteur des versions 0.2.3 à 0.2.6 (nxnative `c0c465fa`, NX2Apple `65e00769`, chaîne `802d58183c87`, après `1c374d88f11f` en 0.2.2) et devra être republiée pour `bfe61e92d46e` avant tout build IPA en CI. Avant de réactiver `engine-bump.yml` ou `release-local.sh --next`, remettre `engine-pin.env` à jour ; d'ici là ils s'arrêtent sur « chaîne changée ».
