# DLC (contenu additionnel) : dans le build et dans le jeu

État au 2026-11-29. Vérifié sur ce Mac (M1 Pro) ; **rien n'a tourné sur un iPhone**. Les commandes de preuve sont en bas.

## 1. Résumé

* Un DLC de Switch est un **titre** à part (`id d'application + 0x1000 + n`), avec sa propre méta (`AddOnContent`, type `0x82`) et **une NCA de données avec un RomFS**. Le jeu le
  demande par son **indice** `n` (1 à 2000) : `nn::aoc::ListAddOnContent` donne les indices possédés, `nn::fs::MountAddOnContent(nom, n)` monte le RomFS.
* **Le moteur sait déjà le servir** : l'hôte lit `DM_AOC_DIR`, un dossier avec un **`<indice>.img`** par DLC (une image RomFS, pleine `DMROMFS1` ou DirectArchive
  `DMROMFS2` + sidecar `DMSRC002`) ou un sous-dossier `<indice>/`. Pas de fusion : **une image par DLC**, montée séparément, en lecture seule.
* iBuilderRust faisait pareil : une image `aoc/<indice>.img` par DLC (`GameAppMain.ExtractDlc`, `nx_extract --aoc <dlc> aoc/<indice>.img <titre> --romfs-image`, une **image pleine**
  par DLC ; un `.nsz` est d'abord reconvertie en `.nsp`), pas de RomFS unique. L'expression « DLC fusionnés » de l'ancienne app est un abus de langage : rien n'y est fusionné
  (seule la **mise à jour** est superposée à sa base, `BKTR`). Différences voulues ici : le jumelage se fait par la **méta** du DLC (iBuilderRust : par le `[titre]` du nom de fichier,
  `GameAppUi.DlcFor`) ; un DLC illisible ou d'un autre jeu **arrête l'étape 1 en nommant le fichier** (iBuilderRust le « laissait de côté, le jeu se construit quand même ») ; une image
  DirectArchive (quelques Kio) plutôt que pleine ; le `.nsz` est lu en place.
* Ce qui est fait ici : l'étape 1 de la chaîne prend N conteneurs DLC (`nsp_dlc=`, `--dlc`), lit chaque NCA de DLC avec **le ticket de son rights id**, les **jumelle au jeu par
  identifiant de titre**, et écrit `Documents/games/<id>/aoc/<indice>.img` (DirectArchive quand c'est possible : quelques Kio par DLC, les données restent dans le conteneur).
  La fiche du jeu a une liste « DLC ». Un correctif moteur (`engine-patches-next/0551`) : un DLC illisible n'arrête plus le processus.
* MK8D : la SuperXCI « ALL DLC » ne contient **qu'un seul** titre de DLC (`0100152000023001`, 2 fichiers, 4 752 octets de RomFS). Les six DLC de South Park (`.nsp` avec tickets)
  servent à prouver le chemin « un ticket par DLC ».

## 2. Comment le DLC existe sur Switch (lu dans le code)

| Élément | Où | Valeur |
|---|---|---|
| Titre du DLC | `NCA.title_id`, méta | `AddOnContentBaseId + n`, par défaut `application + 0x1000 + n` (`scan.rs` `aoc_base`, `GameAppUi.AocIndex`) |
| `AddOnContentBaseId` | `control.nacp` + `0x3070` (u64) | 0 = pas de valeur : `application + 0x1000` |
| Méta | NCA `Meta` (type 1) → `*.cnmt` | type `0x82`, en-tête étendu : u64 de l'**application** à laquelle le DLC appartient (`hc_vfs::extract::Cnmt::application`), puis version requise |
| Contenu | NCA `Data` (type 4) ou **`PublicData` (type 5, MK8D)** | une section RomFS (IVFC), AES-CTR |
| Clé | clé de zone de la NCA, **ou** `rights id` → ticket `<rights id>.tik` du conteneur | les DLC d'eShop ont un rights id (South Park ×6) ; MK8D non |
| Indice | `titre − AddOnContentBaseId` | `1..2000` (l'hôte n'en liste pas d'autres, `hle_misc.c`) |

Un `.nsp` de DLC contient sa NCA, sa méta et son `.tik`. Une SuperXCI contient tout, **un ticket par rights id** : avant ce travail `hc-vfs` ne gardait que le **premier** `.tik`
(suffisant pour le programme) ; `Pack.tickets` les garde tous, `Source::ticket_for(nca)` choisit par rights id (repli : le premier, comme avant).

## 3. Ce que le moteur fait des DLC (`target/engine-sync/base-next`, série `engine-patches-next/`)

* `dm/host/hle_misc.c` : `nn::aoc::CountAddOnContent`, `ListAddOnContent`, `GetAddOnContentListChangedEvent` (jamais signalé). Au premier appel, l'hôte lit **`DM_AOC_DIR`** :
  chaque entrée `N` ou `N.img` (1 ≤ N ≤ 2000) est un indice possédé, **une seule fois** (`N.img.src` n'est pas compté), triés. `DM_AOC_OWNED=0` : aucun. Pas de
  `DM_AOC_DIR` : aucun. `nn::aoc::Initialize` (`hle_sdkinit.c`) n'ouvre aucune session.
* `dm/host/hle_fs.c` : `nn::fs::QueryMountAddOnContentCacheSize(&n, indice)` (la taille des tables du RomFS, comme Horizon : MK8D monte son DLC avec un cache pris dans un tas de
  `0x3130` octets), `nn::fs::MountAddOnContent(nom, indice, cache, taille)` : `DM_AOC_DIR/<indice>.img` (fichier régulier) sinon `DM_AOC_DIR/<indice>/`, montage **en lecture seule
  qui libère son nom à `Unmount`** (Pokémon Friends monte chaque DLC sous un même nom, l'un après l'autre). Un indice sans image : « cible introuvable » (fs 2-1002).
* Une image **DirectArchive** (`DMROMFS2`) est lue par `romfs_image.h` à travers la **couture 1** de l'app (`dm_romfs_set_fs_ops`, `engine-patches/0550`) : l'hôte appelle
  `romfs_open(NULL, "<image>.src")`, l'app décode le RomFS de la NCA avec ses clés, l'hôte ne voit jamais une clé. **La couture est générique : elle sert tout `<image>.src`**, donc
  les DLC sans une ligne de moteur en plus. Le sidecar `DMSRC002` d'un DLC porte le drapeau 8 (`FLAG_AOC`) : le titre est celui du DLC, la NCA nommée est sa NCA de données, jamais
  d'update.
* `dm/ios/Sources/main.m` : `DM_AOC_DIR` explicite d'abord ; sinon `Documents/games/<id>/aoc` (le dossier du jeu), `Documents/aoc`, `<App>/aoc`. L'app fixe `DM_AOC_DIR` elle-même
  (`ibuilder_pipeline::profile::set_game_env`, quand le dossier a au moins un `.img`).
* **Pas pris en charge** (aucun jeu des tables `dm/games/*/usage.tsv` ne les importe) : `nn::aoc::PrepareAddOnContent`, `GetAddOnContentBaseId`, `CheckAddOnContentMountStatus` (SDK
  plus récents). Un jeu qui les importerait irait à l'IPC du SDK, sans session. À ajouter quand un jeu le demandera, avec son binaire sous les yeux.
* **Corrigé ici, `0551`** : `MountAddOnContent` d'une image qu'`img_open` ne peut pas ouvrir (DLC DirectArchive dont le conteneur, le sidecar ou les clés ont disparu, copie
  tronquée) **arrêtait le processus** (`die("the game files ... are not a complete RomFS image")`, la branche du RomFS du jeu). Trouvé par `scripts/test-aoc-direct.sh` : sans
  couture enregistrée, et avec le sidecar déplacé, le test s'arrêtait. Désormais : ligne `[RED]`, réponse fs 2-1002 (celle d'un DLC que le joueur n'a pas), rien n'est monté.
  Le RomFS du jeu garde l'arrêt. La **liste** ne change pas (un indice est listé d'après le nom de son image : `t_pctl` l'exige) : le jeu peut lister un DLC qu'il ne pourra pas monter.

## 4. Ce qui est fait dans iBuilderNX

### Étape 1 (`crates/ibuilder-pipeline` config, `ibuilder-cli`, `ibuilder-nup`, `hc-vfs`)

* **Config** : `nsp_dlc=<chemin>|<chemin>|…` (`ibuilder_pipeline::config::NSP_DLC_SEP`, `Config::nsp_dlc()`). **CLI** : `--dlc FILE` (répétable, avec `--nsp`) ; le même fichier que
  `--nsp` et `--update` convient pour une SuperXCI.
* `hc_vfs::extract` (additif) : `add_on_content` (titre, application de la méta, version, NCA, ticket trouvé ou non, longueur du RomFS), `logical_aoc_romfs` (le RomFS d'un DLC
  comme flux positionné, le même lecteur `Image` que celui d'un programme), `verify_aoc_ivfc` (la chaîne IVFC recalculée sur toute la section et comparée au hash maître du
  fs-header : la preuve forte que clé, compteurs et disposition sont bons). `direct::Spec.aoc` : le flux d'un DLC est monté par `DirectRomFs` comme tout RomFS.
* `ibuilder_nup::romfs_nca` : `write_aoc_descriptor` (DMROMFS2 + DMSRC002 drapeau 8, chemins relatifs à Documents), `write_aoc_image` (repli : image pleine DMROMFS1), `Mount` monte
  un sidecar de DLC sans changement d'API.
* `ibuilder_nup::dlc` : `inspect`, `aoc_base` (NACP sinon application + 0x1000), `plan`, `write`, `prune`.
  * **Jumelage par identifiant de titre** : la méta d'un DLC nomme son application ; un fichier dont **aucun** DLC n'est de ce jeu est **refusé par son nom** (« DLC X.nsp is not for
    this game: it holds … of …, the game being built is … »). Dans un fichier qui mêle des DLC de plusieurs jeux, seuls ceux du jeu sont pris, les autres sont dits « left out ».
  * Refusés par leur nom aussi : un fichier sans DLC, un ticket absent pour un rights id, un titre hors de `1..=2000`. Le même DLC dans deux fichiers : la version la plus récente.
  * `write` : un descripteur DirectArchive par DLC quand `IBUILDER_ROMFS_SOURCE` le demande et que le conteneur est sous Documents, **monté aussitôt et chaque fichier relu**
    (sinon image pleine, avec la raison dans le journal) ; l'IVFC d'un DLC jusqu'à 1 Gio est recalculée. `prune` : les images (`.img`, `.img.src`, `.part`) d'un DLC qui n'est
    plus attaché sont supprimées ; une liste vide vide le dossier.
* `ibuilder-cli` `stage_dlc` (appelée par `RustNsp` après le jeu) ; `prepare_romfs` enregistre aussi les images `aoc/*.img` du jeu pour les lecteurs de la chaîne (la coupe des shaders lit les DLC
  à côté du RomFS).
* `ibuilder-ffi` (additif) : `ibuilder_dlc_inspect(conteneur, buf, cap)` (une ligne par DLC : titre, application, version, taille du RomFS, `ok` ou la raison) ; un montage de DLC
  (sidecar drapeau 8) prend 2 threads de décodage et un petit cache au lieu de 4 (`romfs_open`).

### App

* **Fiche du jeu › « DLC »** (`ios-app/HyperCore/Library/DLCSheet.swift`, une ligne dans `GameSheet.swift`) : la liste, « Depuis Fichiers… » (le fichier est copié ou cloné dans `games/`, comme une mise
  à jour, puis **vérifié par `ibuilder_dlc_inspect`** ; refusé par son nom s'il est d'un autre jeu, ou retiré de `games/` s'il y a été mis par cette action), les fichiers de la
  bibliothèque qui contiennent des DLC de ce jeu, et **« Ce fichier contient ses DLC »** (la SuperXCI du jeu). Supprimer une ligne l'ôte de la liste ; le **prochain build** l'ôte du jeu.
* La liste est `Documents/games/<id>/dlc.list` (un chemin par ligne, relatif à Documents) ; `ChainRunner.writeConfig` écrit `nsp_dlc=` (et `content=dlc:<noms>`) pour la prochaine construction.
  Le flux « Ajouter une mise à jour… » est inchangé.
* Un jeu dont l'identifiant n'est connu ni par son nom ni par un build ne peut pas avoir de DLC attachés (la fiche l'indique par « — ») : construis-le une fois, ou nomme le fichier avec son `[id]`.

## 5. Preuves (ce Mac)

Outils : `target/release/romfs-direct` (`aoc-list`, `write-aoc`, `check`, `manifest-dm`, `synth-aoc`), `target/release/ibuilder`.

**MK8D, une XCI fusionnée (jeu + mise à jour + DLC, 12,13 Go, lue en place, `brctl evict` après)**

* `romfs-direct aoc-list <xci> <prod.keys> --verify` : **1** contenu additionnel, `0100152000023001`, application `0100152000022000`, v1.0.0, NCA `a3e030a3…0b63.nca`
  (114 688 octets, **PublicData**, sans rights id), RomFS 4 752 octets ; **IVFC 6 niveaux, 5 blocs, hash maître `5cf46bc2…dd10` == celui du fs-header**. La SuperXCI n'a que cette
  NCA de DLC (12 NCA en tout : programme, update 22.0.0, manuels, contrôle, 3 métas).
* Étape 1 de la chaîne : `ibuilder --nsp <xci> --update <xci> --dlc <xci> --keys … --out …` (`IBUILDER_ROMFS_SOURCE=1`) : base `0100152000022000`, base d'AOC `0100152000023000`,
  `0100152000023001 -> index 1`, `games/0100152000022000/aoc/1.img` (4 879 octets) + `1.img.src` (244 octets), « mounted and read back », étape 1 en 1,0 s ; sans `--dlc` au build suivant :
  « the images of the DLC taken off the game are removed (index [1]) », dossier vide.
* `romfs-direct check` sur ce descripteur : `/contents.dat` 4 096 octets, `/version.txt` 5 octets, **SHA-256 identiques** à ceux de l'image pleine (`write-aoc --full` + `manifest-dm`).
* **Au niveau de l'hôte** (`scripts/test-aoc-direct.sh <docs> <prod.keys> "<xci>=0100152000023001:1"`, le code de l'hôte compilé comme lui, `hle_fs.c` et `hle_misc.c` en `swforce`) :
  `ListAddOnContent` = {1}, `QueryMountAddOnContentCacheSize` = 136, `MountAddOnContent`, `GetFileSize`/`ReadFile` des 2 fichiers par la couture, SHA-256 égaux, 18 vérifications, 0 échec.

**South Park The Fractured but Whole : six DLC `.nsp`, chacun avec son ticket** (`[01008F2005155001…006]`, `[01008F2005154000]` l'application, indices 1 à 6)

* `aoc-list --verify` sur chaque fichier : rights id, ticket trouvé, IVFC == fs-header (6 sur 6). `write-aoc` + `check` + `write-aoc --full` + `manifest-dm` : descripteur == image pleine,
  fichier par fichier, 6 sur 6. Hôte : `scripts/test-aoc-direct.sh` sur les indices 1 et 6 : 18 vérifications chacun, 0 échec.

**Synthétique** (`scripts/test-aoc-direct.sh` sans argument ; SuperXCI de trois DLC, un PublicData sans ticket, deux avec leur propre clé de titre) : 33 vérifications, 0 échec :
compte et liste (chaque DLC une fois malgré son sidecar), pages, cache, montage, tous les fichiers relus par la couture avec le SHA-256 de l'image pleine, un nom pour chaque DLC à tour de
rôle, indice absent (fs 2-1002), image sans sidecar (fs 2-1002, `0551`).

**Tests Rust ajoutés** : `hc-vfs/tests/aoc.rs` (6), `ibuilder-nup/tests/dlc.rs` (7), `romfs_nca` (drapeau 8), `dlc` (2), `ibuilder-cli` `dlc_tests` (étapes 1 à 5 + enregistrement pour la coupe des shaders),
`Config::nsp_dlc`. Moteur : `t_fs` 310 vérifications, 0 échec (4 nouvelles).

**Portes** (2026-11-29, ce Mac) : `cargo test --release --workspace` **1 298 réussis, 0 échec** (1 281 avant) ; `scripts/build-ios-ffi.sh` 75 symboles `ibuilder_*` (74 + `ibuilder_dlc_inspect`),
identiques à l'en-tête, appareil et simulateur ; `scripts/build-host.sh device` avec `HOST_TESTS=1` sur la série avec `0551` : 0 fuzz, exports 3 331 → 3 532 aucun perdu, **70 PASS, 0 FAIL, 4 SKIP**
(`host-unit` dont `t_fs` 310 vérifications et `t_pctl`) ; `scripts/package-ipa.sh device` + `verify-ipa.sh` **20/20** (le Swift de `DLCSheet.swift` est compilé là ; `swiftc -typecheck` du dossier
`ios-app/HyperCore` : 0 erreur). Un premier passage de `HOST_TESTS` sous une charge de 137 avait vu `gfx-pso_binary_archive` échouer (une session sur 22, temporisation) : relancé seul, et dans le
passage complet suivant, il passe ; il n'a aucun rapport avec `0551`.

## 6. Limites et non vérifié

* **Aucun iPhone.** Ni le montage d'un DLC par un vrai jeu en boot, ni la fiche « DLC », ni `GameSheet` n'ont tourné sur l'appareil ; le Swift est compilé par `package-ipa.sh`.
* Un jeu qui appelle `PrepareAddOnContent` / `GetAddOnContentBaseId` / `CheckAddOnContentMountStatus` (voir §3) n'est pas couvert.
* **Ticket personnalisé** (titlekey chiffrée en RSA) : non pris en charge (comme pour le programme) ; seuls les tickets communs sont lus. Un `.nsz` / `.xcz` de DLC : lu comme les autres
  conteneurs, mais jamais essayé sur un vrai fichier ici ; un `.nsz` solide est refusé par DirectArchive (image pleine en repli).
* Les **mises à jour de données** (`DataPatch`, `0x83`) et les DLC dont le RomFS est un delta ou sparse sont refusés par leur nom, pas lus.
* La signature de la bibliothèque de shaders d'un jeu compte les DLC par `indice:taille` (`dlc_signature`) : un DLC remplacé par une autre version de **même taille apparente** ne
  redécoupe pas les shaders. L'export en IPA (`ibuilder-export`) n'embarque pas les DLC DirectArchive (non touché, autre chantier).
* Un chemin qui contient `|` ne peut pas être attaché (le séparateur de `nsp_dlc`) ; la fiche et la CLI le refusent.
* La **liste** du moteur ne vérifie pas que l'image est lisible (voir `0551`) : un DLC dont le conteneur a été supprimé est listé, puis son montage répond « introuvable ».

## 7. Rejouer

```
cargo test --release -p hc-vfs --test aoc
cargo test --release -p ibuilder-nup --test dlc
cargo test --release -p ibuilder-cli --lib dlc_tests
target/release/romfs-direct aoc-list <conteneur> <prod.keys> --verify [--app <id>]
target/release/romfs-direct write-aoc <racine Documents> <conteneur relatif> <titre du DLC> <prod.keys> <image> [--full]
target/release/ibuilder --nsp <jeu> [--update <fichier>] --dlc <fichier> [--dlc …] --keys <prod.keys> --out <dossier>      # IBUILDER_DOCS_ROOT, IBUILDER_ROMFS_SOURCE=1
scripts/test-aoc-direct.sh [<racine Documents> <prod.keys> "<conteneur>=<titre>:<indice>[,…]"…]                              # ENGINE_TREE : l'arbre moteur patché
```
