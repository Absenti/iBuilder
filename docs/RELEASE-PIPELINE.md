# Pipeline de publication : source SideStore, bump du moteur, release locale

État : publié dans `Absenti/iBuilder` ; `engine-bump.yml` reste désactivé (§3). Trois pièces, qui font la même chose à des endroits différents :

| Pièce | Où | Réseau |
|---|---|---|
| `apps.json` + `scripts/update-source.py` | la source SideStore / AltStore et l'outil qui y ajoute une version à partir d'une IPA | aucun |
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
* `appPermissions.entitlements` : AltStore compare cette liste à l'IPA et **refuse l'installation si elles diffèrent**. `update-source.py --update-permissions` la relit donc dans la signature de l'exécutable ; aujourd'hui : `com.apple.developer.kernel.increased-memory-limit`. `appPermissions.privacy` : les clés `*UsageDescription` de l'Info.plist (aucune aujourd'hui).
* `news` : une entrée (`identifier` unique).
* La liste `versions` reprend celles d'iBuilder (0.1.0 à 0.1.8) ; chaque nouvelle entrée vient de `release-local.sh` ou du workflow `release.yml`, jamais d'une édition à la main.

### Le dépôt hébergeur : `Absenti/iBuilder`

`sourceURL`, `iconURL`, `website` et `downloadURL` pointent vers `Absenti/iBuilder`. Les outils gardent `OWNER/REPO` comme valeur par défaut pour un fork : `update-source.py --repo <owner>/<repo>` (pour `release-local.sh`, aussi la variable d'environnement `SOURCE_REPO`) le remplace dans l'URL de téléchargement, et le workflow passe le dépôt où il tourne. L'URL de téléchargement est :

```
https://github.com/<owner>/<repo>/releases/download/<tag>/<nom-de-l-ipa>
```

avec le tag `v<version>-<build>` par défaut (par exemple `v0.1.0-202611290610`). L'IPA doit être jointe à la release de ce tag sous exactement ce nom.

### `scripts/update-source.py`

Lit l'IPA (jamais modifiée) : identifiant, version, build, iOS minimum, taille, sha256, entitlements, clés de confidentialité. Ajoute la version ou remplace celle qui a le même couple version + build, trie par date, garde les 10 dernières (`--keep`), valide tout le fichier **avant** d'écrire, écrit de façon atomique. `--file` travaille sur une copie, `--dry-run` n'écrit rien, `--validate` ne fait que valider :

```
cp apps.json /tmp/apps-test.json
python3 -I scripts/update-source.py --file /tmp/apps-test.json --tag v0.1.0-202611290610 --ipa ~/Downloads/iBuilderNX-test.ipa --repo example-owner/iBuilderNX --update-permissions
```

## 2. En local : `scripts/release-local.sh`

```
scripts/release-local.sh [--next] [--skip-tests] [--repo OWNER/REPO] [--notes TEXTE] [--dry-run]
```

Dans l'ordre, chaque étape rouge arrête la course : `gate-all.sh --no-tests` ; `cargo test --release --workspace --exclude ibuilder-glvk` (`ibuilder-glvk` pilote des outils externes : la seule exclusion connue de `gate-all.sh`) ; `build-host.sh device` avec `HOST_TESTS=1` ; `package-ipa.sh device` ; `verify-ipa.sh` ; copie de l'IPA et de son `.sha256` dans `dist/release/` ; `update-source.py`. Rien n'est commité ni poussé : `git diff apps.json` montre le résultat ; téléverser l'IPA sur la release est à faire à la main, après le fichier des listes de départ que le script nomme à la fin (ci-dessous).

`--next` part de la base moteur suivante (`make-next-base.sh`, qui clone NX2Apple) et compare son **identifiant de chaîne de shaders** à `SHIPPED_CHAIN` (`sidestore/engine-pin.env`). S'il a bougé : arrêt (code 3) et le message que la CI mettrait dans une issue, sans rien construire. `--skip-tests` fait une version « rapide » qui n'est **pas** ce que la CI publierait.

## Les listes de départ

La liste de départ d'un jeu (`dm/games/<id>/pso_manifest.tsv.gz`) nomme les shaders et les pipelines à préparer avant sa première image. Il y en a 1 546, 71 Mo : elles ne sont plus dans l'IPA. `bundle-data.sh` appelle `scripts/seed-lists.py take`, qui

* les met bout à bout dans **un seul fichier**, `dist/seed-lists/pso-lists-<empreinte>.bin` (et son `.sha256`), l'empreinte étant les 16 premiers caractères de son SHA-256 ;
* laisse dans l'app un index, `dm/games/pso_lists.tsv` : pour chaque jeu la position, la taille, le SHA-256, le nombre de lignes, et l'adresse de téléchargement.

L'app télécharge la partie utile (`Range`) quand un jeu en a besoin, depuis `https://github.com/Absenti/iBuilder/releases/download/pso-lists-<empreinte>/pso-lists-<empreinte>.bin` ([UPSTREAM-PROFILES.md](UPSTREAM-PROFILES.md), « The seed lists the app downloads »). Le même contenu donne toujours le même nom : tant que les listes ne changent pas, une nouvelle version de l'app n'a **rien** à publier ; quand elles changent, le nom change et l'ancien fichier reste pour les anciennes versions.

Les lignes d'iBuilderNX pour un jeu sont à part, dans `app/game-tables/<id>/pso_extra.tsv` (même format, enregistré avec le moteur sur Mac) : celles d'une version du jeu que la liste du moteur ne couvre pas. Elles restent dans l'app et `shaderpack::merge_program_lists` les ajoute à la liste du paquet, même quand une liste plus récente du moteur la remplace.

**À publier avant l'IPA**, une fois par empreinte :

```
F=$(ls dist/seed-lists/pso-lists-*.bin); T=$(basename "$F" .bin)
gh release view "$T" --repo Absenti/iBuilder >/dev/null 2>&1 ||
  gh release create "$T" "$F" "$F.sha256" --repo Absenti/iBuilder --prerelease --latest=false \
    --title "Listes de départ $T" --notes "Données lues par iBuilderNX, une partie à la fois. Ne pas supprimer ni remplacer."
python3 -I scripts/seed-lists.py online <App>/dm/games
```

La dernière commande lit l'index de l'app, demande au serveur une vraie partie du fichier publié et vérifie son SHA-256 : à lancer sur l'app de l'IPA qu'on publie. `build-ipa.yml`, `engine-bump.yml` et `release.yml` la lancent aussi et s'arrêtent si les listes manquent. `dist/seed-lists/` ne garde que le fichier de la dernière app faite.

* **Ne jamais supprimer ni remplacer** une release `pso-lists-*` : chaque version installée de l'app lit la sienne. `--prerelease --latest=false` : ce n'est pas une version de l'app, et les workflows ne réagissent qu'aux tags `v*`.
* Oubli ou panne : rien ne casse. Un build et un jeu continuent sans la liste, le journal le dit, l'app réessaie plus tard ; le jeu compile alors plus de shaders pendant la partie.
* `SEED_LISTS_IN_IPA=1 scripts/package-ipa.sh device` garde les listes dans l'IPA (68 Mo de plus), sans index ni téléchargement. Hors CI, une IPA dont le fichier n'est pas en ligne les garde d'elle-même (`SEED_LISTS_IN_IPA=0` les retire quand même) : sans liste nulle part, chaque pipeline se compile pendant la partie.
* `scripts/verify-ipa.sh` refuse une IPA qui a encore des listes à côté de l'index, ou des jeux sans l'un ni l'autre.

## 3. Le workflow `engine-bump.yml`

Désactivé tant que la variable de dépôt `ENGINE_BUMP_ENABLED` n'est pas `true` (chaque job la teste), jamais lancé dans un fork, et de toute façon rien n'est poussé.

**Sécurité : sur le dépôt public, laisser `ENGINE_BUMP_ENABLED` non défini** tant que le runner auto-hébergé n'est pas une machine dédiée et de confiance, réservée à ce dépôt : un runner auto-hébergé exécute le code des workflows du dépôt avec les droits de la machine. Le workflow ne part que d'une planification ou d'un `workflow_dispatch`, jamais d'une pull request. Déclencheurs : lundi 05:17 UTC et `workflow_dispatch` (`force`, `nx2apple_ref`).

1. **check** (Ubuntu) : le dernier release de `LNPANDY/NX2Apple` (résolu en commit) et celui de `seedds/nxnative` (sinon la tête de la branche par défaut) contre `sidestore/engine-pin.env`. Rien de neuf et pas de `force` : fin. Un nxnative neuf seul est signalé, pas construit : `engine.py sync` suit le pin porté par NX2Apple.
2. **engine** (macOS auto-hébergé) :
   * `scripts/make-next-base.sh` au nouveau commit NX2Apple (série de patchs de NX2Apple + `engine-patches-next/base`) ;
   * **chaîne de shaders changée** : rien n'est construit ni publié, une issue est ouverte (ou commentée) : il faut d'abord une mise à jour de l'app avec un nouveau portage Rust des shaders (`docs/ENGINE-UPSTREAM-SYNC.md`), puis `SHIPPED_CHAIN` est changé à la main ;
   * **même chaîne** : `cargo test --release`, `gate-all.sh`, `IBUILDER_ENGINE_NEXT=1 scripts/build-host.sh device` avec `HOST_TESTS=1` (applique `engine-patches-next/`, `EXPECT_CHAIN=SHIPPED_CHAIN` : le script lui-même refuse une chaîne différente), `package-ipa.sh device`, `verify-ipa.sh` ;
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
