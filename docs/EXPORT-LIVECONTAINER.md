# Exporter un jeu construit en IPA, pour LiveContainer (et SideStore)

Statut au 2026-11-29 : l'export est écrit et vérifié **sur le Mac** (tests, vrai jeu Grizzy, `codesign`) et son interface
tourne sur le simulateur. **Rien n'a été lancé dans LiveContainer ni sur un iPhone** : la section « Non vérifié » dit quoi.

* [1. Ce que LiveContainer exige d'un IPA](#1-ce-que-livecontainer-exige-dun-ipa) (recherche, avec les URL)
* [2. Ce que l'export produit](#2-ce-que-lexport-produit)
* [3. Les deux signatures](#3-les-deux-signatures)
* [4. Les données du jeu : ce qui voyage, ce qui se référence](#4-les-données-du-jeu--ce-qui-voyage-ce-qui-se-référence)
* [5. Dans l'app](#5-dans-lapp)
* [6. Preuves](#6-preuves)
* [7. Non vérifié, et ce qu'il faut regarder sur l'iPhone](#7-non-vérifié-et-ce-quil-faut-regarder-sur-liphone)

## 1. Ce que LiveContainer exige d'un IPA

Sources lues le 2026-11-29 (dépôt officiel `LiveContainer/LiveContainer`, branche `main`, dernière version publiée **3.8.0**, 2026-07-17 ;
licence AGPL v3) et le site de documentation officiel. Les chemins ci-dessous sont ceux du dépôt.

| Sujet | Ce que dit le code / la doc | Source |
|---|---|---|
| Ce que c'est | « Un lanceur d'apps, pas un émulateur » : les apps s'exécutent **dans le processus de LiveContainer**. Pas d'extensions d'app, pas de push distant, permissions et conteneurs non isolés, **les entitlements de l'app invitée ne sont pas appliqués à l'hôte**. | [README](https://github.com/LiveContainer/LiveContainer) (Limitations) |
| Import | « + » dans l'onglet Apps, partage iOS, ou URL. Prérequis iOS/iPadOS 15+, AltStore 2.0+ ou SideStore 0.6.0+. | [README](https://github.com/LiveContainer/LiveContainer), [installation](https://livecontainer.github.io/docs/installation) |
| Dépaquetage | `installIpaFile` : décompresse (libarchive, `unarchive.m`) vers `<tmp>/Payload`, prend **le premier `*.app` de `Payload/`**, lit son `Info.plist`, déplace le dossier dans le stockage de LiveContainer, puis « patch + signe ». Le dossier s'appelle `<CFBundleIdentifier>.app` (non ASCII retiré) ; si l'identifiant existe déjà, LiveContainer propose de remplacer ou d'installer à côté (`<id>_<horodatage>.app`). Il n'y a pas de streaming : IPA + dépaquetage coexistent (compter ≈ 2 × la taille). **Aucune limite de taille n'a été trouvée** dans le code. | [`LCAppListView.swift` (`installIpaFile`)](https://github.com/LiveContainer/LiveContainer/blob/main/LiveContainerSwiftUI/Views/AppList/LCAppListView.swift) |
| Clés d'`Info.plist` lues | `CFBundleExecutable` (**obligatoire** : le chemin de l'exécutable), `CFBundleIdentifier` (**obligatoire**, déréférencé de force à l'import), `CFBundleDisplayName` puis `CFBundleName` puis `CFBundleExecutable` (le nom affiché), `CFBundleShortVersionString` puis `CFBundleVersion` (la version affichée), `CFBundleURLTypes` (schémas d'URL enregistrés dans LiveContainer). L'icône est **générée** depuis le bundle par IconServices (`CFBundleIcons` / `CFBundleIconFiles` / catalogue), puis mise en cache (`LCAppIconLight.png`). LiveContainer ajoute ses propres clés dans `LCAppInfo.plist` (jamais dans l'IPA). | [`LCAppInfo.m`](https://github.com/LiveContainer/LiveContainer/blob/main/LiveContainerSwiftUI/Models/LCAppInfo.m) |
| Exécutable principal | Doit être un **Mach-O arm64 déchiffré** (une app chiffrée FairPlay est refusée : « The app you tried to install is encrypted »). Un exécutable 32 bits n'est accepté qu'avec JIT et en « mode classique ». LiveContainer **réécrit l'en-tête de l'exécutable sur place** : `MH_EXECUTE` devient `MH_DYLIB`, `__PAGEZERO` est réduit à une page, un `LC_ID_DYLIB` est inséré, et une commande de chargement `TweakLoader.dylib` est injectée. Il lui faut donc de la **place dans les load commands** (`-headerpad` ; sans place, il n'injecte pas TweakLoader et le note, sans échouer). Puis il charge l'exécutable avec `dlopen` et **saute à `LC_MAIN`** : l'exécutable doit avoir un `LC_MAIN` (une app UIKit/SwiftUI normale). | [`LCAppInfo.m` (`patchExecAndSignIfNeed`)](https://github.com/LiveContainer/LiveContainer/blob/main/LiveContainerSwiftUI/Models/LCAppInfo.m), [`LCMachOUtils.m` (`LCPatchExecSlice`)](https://github.com/LiveContainer/LiveContainer/blob/main/LiveContainer/LCMachOUtils.m), [`LCBootstrap.m` (`getAppEntryPoint`, `dlopen_nolock`)](https://github.com/LiveContainer/LiveContainer/blob/main/LiveContainer/LCBootstrap.m) |
| Un « tweak » ou un framework seul ? | **Non.** Il n'existe pas de format « framework/dylib nu » : tout IPA doit être une app avec un exécutable `MH_EXECUTE`. Un jeu qui est une dylib (c'est le cas ici : `DmGameProbe.framework`) ne peut être lancé que par un exécutable d'app qui la charge. D'où le choix de l'export : **l'app iBuilderNX elle-même devenue le lecteur d'un jeu** (§2). | `LCBootstrap.m` (rien n'accepte autre chose que l'exécutable du bundle) |
| Frameworks et dylibs du bundle | Chargés par dyld normalement : `@executable_path` est **redirigé** vers le bundle invité (`_NSGetExecutablePath` et `_CFGetProcessPath` réécrits), `NSBundle.mainBundle` est **remplacé** par le bundle invité. `Frameworks/*.framework` du bundle se résout donc comme dans l'app d'origine. `PlugIns/*.appex` est patché mais **les extensions ne fonctionnent pas**. | `LCBootstrap.m` ; [README](https://github.com/LiveContainer/LiveContainer) (« How does it work ») |
| Signature (mode sans JIT) | **Tous les fichiers du bundle qui sont des Mach-O 64 bits** (parcours récursif, n'importe quel dossier : `Frameworks/`, `SlotGames/`, `ExportedGame/`…) sont signés **au niveau Mach-O** avec le certificat importé, `bundleId` = **l'identifiant de LiveContainer** lui-même, **sans entitlements** et sans profil. La signature d'origine (ad hoc, `.p12`, ldid…) est remplacée : **elle n'a aucune importance pour LiveContainer.** `_CodeSignature/CodeResources` n'est pas réécrit. | [`ZSign/zsign.mm` (`signWithAppPath`)](https://github.com/LiveContainer/LiveContainer/blob/main/ZSign/zsign.mm), [`LCUtils.m` (`signAppBundleWithZSign`)](https://github.com/LiveContainer/LiveContainer/blob/main/LiveContainerSwiftUI/Utilities/LCUtils.m) |
| Avec JIT (iOS < 26) | Si le JIT est disponible, **la signature est contournée** (la validation de bibliothèques est désactivée) : l'IPA n'a pas besoin d'être signé. **Depuis iOS 26 le mode sans JIT est obligatoire** (« JITLess mode is required since iOS 26 »). | [README](https://github.com/LiveContainer/LiveContainer), `LCBootstrap.m` |
| Exigences du mode sans JIT | Le `.p12` importé doit être de **la même équipe Apple** que LiveContainer ; un certificat de distribution n'est pas pris en charge ; `get-task-allow` doit être vrai chez LiveContainer, plus des app groups et ≈128 `keychain-access-groups`. | [FAQ « JIT-less mode »](https://livecontainer.github.io/docs/faq/jit-less-mode-setup) |
| Entitlements de l'app invitée | **Ignorés.** Le processus est celui de LiveContainer, dont les entitlements (`entitlements.xml` du dépôt : `com.apple.developer.kernel.increased-memory-limit`, `get-task-allow`, app groups, keychain groups, healthkit) dépendent du profil que le magasin de sideload lui a donné. Donc `increased-memory-limit` du jeu **n'a aucun effet** ; c'est celui de LiveContainer qui compte. | [`entitlements.xml`](https://github.com/LiveContainer/LiveContainer/blob/main/entitlements.xml), [README](https://github.com/LiveContainer/LiveContainer) |
| Conteneur de données | `HOME` et `CFFIXED_USER_HOME` sont redirigés vers un conteneur propre à l'app invitée (`Documents`, `Library/Caches`, `SystemData` créés) ; `tmp` est lié. Un `Documents` de l'app invitée existe donc, vide au premier lancement. | `LCBootstrap.m` |
| Options par app utiles | « Use LiveContainer's bundle id », « Spoof SDK version » (activé à l'import), « Fix file picker », « Orientation lock » (paysage pour un jeu), « Launch with JIT », « Force sign ». | [App settings](https://livecontainer.github.io/docs/guides/app-settings) |
| Pannes courantes | `could not register fairplay decryption` : IPA chiffré. `App returned from its main function with code 0` : IPA invalide. Plantage sur iOS 18.2+ : LiveContainer ≥ 3.0.0 ; iOS 26.4+ : ≥ 3.6.65. | [FAQ « App crashes »](https://livecontainer.github.io/docs/faq/app-crashes) |

**Ce que cela impose à l'export**

1. L'IPA est **l'app iBuilderNX copiée** (exécutable `HyperCore`, `LC_MAIN`, thin arm64, déchiffré, marge de load commands suffisante) avec **son identifiant, son nom et son icône** ; le jeu est dedans.
2. La signature d'origine ne compte pas pour LiveContainer : **ad hoc est le bon défaut**. L'option `.p12` doit tout de même produire un IPA valide pour SideStore/AltStore et pour qui veut une signature « à son nom ».
3. Les entitlements de l'IPA sont ignorés par LiveContainer. Ils comptent pour SideStore/AltStore (ils les conservent en partie) : l'export garde **seulement les entitlements mémoire** (`increased-memory-limit`) en ad hoc, rien de lié à une équipe.
4. Tout Mach-O du bundle est resigné, où qu'il soit : le jeu peut vivre dans `Frameworks/DmGameProbe.framework`, il sera signé avec les autres, **avec l'identifiant de LiveContainer**, ce qui est aussi ce qu'iOS exige d'une image chargée par un processus (§7).
5. Pas de limite de taille connue, mais **IPA + dépaquetage + copie** : prévenir de la taille avant (fait, §5).

## 2. Ce que l'export produit

Le jeu n'est pas un programme : c'est une dylib (`DmGameProbe.framework`, l'hôte du moteur avec le jeu réécrit greffé dessus) que
l'app iBuilderNX charge et démarre dans son propre processus. L'IPA exporté est donc **cette app, devenue le lecteur d'un seul jeu**
(`Documents/Exports/<Nom>.ipa`) :

```
Payload/<Nom du jeu>.app/
  Info.plist                          dev.ibuildernx.game.<title id en minuscules>, nom du jeu, icône, IBExportedGame=<title id>
  HyperCore                           l'exécutable de l'app (le lecteur)
  host-prebuilt.dylib, dm/, HyperBuild.plist, PkgInfo
  Frameworks/OpenSSL.framework        + RyujinxShaderBridge.framework, le traducteur de shaders (10 Mo, 4 dans l'IPA) : le lecteur traduit pendant la partie ceux qui manquent à sa bibliothèque
  Frameworks/DmGameProbe.framework    le jeu, chargé depuis le bundle (signé comme tout Frameworks/ par tous les installateurs)
  GameIcon60x60@2x.png, @3x.png       la jaquette (120 et 180 px)
  _CodeSignature/CodeResources        le sceau des ressources (mode ad hoc)
  ExportedGame/manifest.tsv           ce que cet export est et ce qu'il demande (CLÉ<TAB>valeur)
  ExportedGame/documents/…            petits fichiers copiés dans Documents au premier lancement : tampon du framework, profile.tsv,
                                      profile-derived/<id>/, profiles-cache/<id>/, profile-packs/<id>/ si le build s'en est servi, games/<id>/ (nom, jaquette,
                                      réglages, commandes tactiles par défaut ; jamais save/ ni save.work/), Mii et archives système (option, éteinte par défaut)
  ExportedGame/extract/flat/          les modules réécrits et leurs tables (le boot les lit)
  ExportedGame/extract/programs.tsv, html/, romfs-defaults/   le programme choisi d'une collection, les pages web du jeu, les fichiers RomFS par défaut des mods
  ExportedGame/pack/                  la bibliothèque de shaders du jeu (b-<chaîne>.img)
  ExportedGame/shader-tables/         À LA PLACE de pack/ (export « sans les shaders ») : les petites tables de la bibliothèque (shader_map.tsv, pso_manifest.tsv, shader_seen.tsv…, pack.txt)
  ExportedGame/extract/RomFS.img      les fichiers du jeu, image complète (si embarquée)
  ExportedGame/extract/RomFS.img.sparse + RomFS.img.src   l'index et le descripteur DirectArchive (si référencée)
```

* **Rien n'est copié en entier avant d'être écrit** : seuls les Mach-O (que la signature réécrit) passent par un dossier de travail ; tout le reste est lu là où il est et écrit dans l'archive. Le ZIP est écrit en flux, **ZIP64** (entrées > 4 Gio, archive > 4 Gio), bit UTF-8, droits Unix conservés (`HyperCore` garde son bit x), dossiers explicites, `Info.plist` en premier dans l'app. Les gros fichiers sont stockés (pas de compression de dizaines de Go sur un téléphone), les petits sont compressés (deflate rapide).
* **Le sceau `_CodeSignature/CodeResources`** (ad hoc) liste **tous** les fichiers de l'app (données du jeu comprises, hachés en parallèle sur tous les cœurs), sauf `Info.plist` et `PkgInfo` comme Xcode le fait : une règle « omit » sur `ExportedGame/` a été essayée et `codesign --verify --strict` la refuse (« resource envelope is obsolete (custom omit rules) »). Les Mach-O du sceau sont les versions **déjà signées**.
* Un binaire **universel** (le `OpenSSL.framework` du simulateur est arm64 + x86_64) est **aminci à sa tranche arm64**, puis signé ; un binaire sans tranche arm64 ou 32 bits est refusé par son nom.
* Écrit en `.part`, renommé à la fin ; un échec ou une annulation ne laisse **rien** (ni `.part`, ni dossier de travail).
* **Au premier lancement du lecteur** (`ExportedGame.swift`) : les petits fichiers vont dans `Documents` (jamais par-dessus un fichier existant : les réglages du joueur restent ; le tampon est toujours réécrit) ; les modules, la bibliothèque de shaders et les fichiers du jeu sont **clonés** (APFS : mêmes blocs, pas de seconde copie) ; un marqueur par export évite de recommencer. Le lecteur démarre le jeu depuis `Bundle.main/Frameworks/DmGameProbe.framework`.
* Le tampon `gameapp.framework` est celui du build, **sans `signature=adhoc-export`** (un build ad hoc « pour export seulement » ne se lance pas dans l'app qui l'a construit ; l'IPA, lui, est resigné par l'installateur) ; l'export refuse (`Stale`) un jeu construit par **une autre version de l'app** (même règle que `framework_matches` du pipeline : il lancerait un ancien hôte).
* **Avec un hôte OTA actif** (docs/HOST-OTA.md) la chaîne tamponne un `framework_id` où l'hôte actif est **replié** (`ibuilder_host_framework_id`) : comparer ce tampon au `framework_id` nu de `HyperBuild.plist` demandait une reconstruction à tort (limite connue du rapport d'export). Désormais l'app passe à l'export l'identité qu'**elle attend maintenant** (`FrameworkCheck.appIdentity`, hôte actif replié ; `Request::expected_framework_id`) et l'hôte actif (`host_sha`, `host_label`). L'IPA **porte l'hôte avec lequel le jeu a été assemblé** : le `DmGameProbe.framework` est cet hôte greffé du jeu, le `HyperBuild.plist` du lecteur reçoit le `framework_id` du tampon (sans quoi le lecteur, qui n'a pas de tranche d'hôte OTA dans ses Documents, jugerait son propre jeu périmé), et le manifeste dit `host=ota`, `host_sha`, `host_label` (ou `host=bundled`), plus `shader_chain`, `app_version` et `signing=adhoc|identity`. Une autre identité reste refusée.
* Seul **le dernier jeu construit** peut être exporté : le framework, `extract/` et le profil sont ceux du dernier build (`ibuilder_export_built_game` lit `title_id` dans `profile.tsv`).

## 3. Les deux signatures

Choix à l'export (et défaut dans Réglages › Export IPA).

| | **Ad hoc (sans certificat)** — défaut | **Certificat de l'app (.p12)** |
|---|---|---|
| Qui signe | `ibuilder-sign` (Rust pur, dans le processus, aucun `fork`) | `gameapp_sign` : zsign + OpenSSL de l'app, `.p12` et phrase **dans le Keychain**, jamais lus par le Rust ni journalisés ; branché par le seam `CodeSigner` (`ibuilder-export` n'a aucune dépendance de signature de certificat) |
| Chaque Mach-O | CodeDirectory SHA-256, identifiant = id du bundle (l'exécutable), id du framework (les frameworks), nom d'installation (les dylibs) | un appel du signeur par Mach-O, dans un dossier de travail `<dossier>/<exécutable>` avec son `Info.plist` à côté (c'est la forme que zsign attend) |
| Exécutable principal | **liés** : `Info.plist` (slot spécial −1), `CodeResources` (−3), entitlements (−5, blob `0xFADE7171`) ; champs « exec segment » (`CS_EXECSEG_MAIN_BINARY`) comme `ld`/`codesign` ; sceau `_CodeSignature/CodeResources` écrit et vérifiable | ceux que zsign écrit (entitlements du profil embarqué de l'app, identifiant de l'app qui exporte) |
| Entitlements | **réduits aux entitlements mémoire** (`increased-memory-limit`, `extended-virtual-addressing`, `increased-debugging-memory-limit`) : rien qui dépende d'une équipe (`application-identifier`, `team-identifier`, groupes). Sans entitlements dans l'exécutable source : `increased-memory-limit`. | ceux du profil de l'app |
| Sans identité | sans objet | **l'export échoue avec la raison** (aucun `.p12` : Réglages › Certificat…), **pas de repli silencieux** vers l'ad hoc : on a demandé un certificat |
| Pour LiveContainer | suffit : il remplace tout | idem (la signature est remplacée) ; si le `.p12` est de la même équipe que LiveContainer, `checkCodeSignature` peut la trouver valide, mais l'import re-signe de toute façon au premier patch |
| Pour SideStore / AltStore | ils resignent | idem |

L'extension de `crates/ibuilder-sign` est **additive** (`Binding`, `plan_bound`, `sign_file_bound`) : `plan_with` appelle `plan_bound` avec `Binding::default()`
et donne les mêmes octets qu'avant (les tests d'oracle contre le Python passent) ; `verify` accepte maintenant un SuperBlob à plusieurs blobs.

## 4. Les données du jeu : ce qui voyage, ce qui se référence

Trois choses ne se discutent pas : le framework du jeu, les modules réécrits et la bibliothèque de shaders **voyagent par défaut** (sans eux le lecteur ne dessine rien ; l'option « Sans les shaders » les laisse dehors, §4 bis ;
la bibliothèque de shaders est la plus lourde : plusieurs Go à 11 Go selon le jeu). Les **fichiers du jeu** (RomFS) dépendent de la façon dont le jeu a été construit :

| `extract/RomFS.img` | Ce que fait l'export | Le lecteur a besoin de |
|---|---|---|
| **image complète** `DMROMFS1` (jeu ouvert sur place, ou ancien format) | l'image est embarquée telle quelle (de plusieurs Go) | rien |
| **DirectArchive `.nsp`/`.xci`** (`DMROMFS2` + `DMSRC002`, l'image par défaut de l'app) — *« Inclure les fichiers du jeu » coché* | l'app **écrit une image complète** depuis le conteneur avec ses clés (`ibuilder_export_full_image`, fichier temporaire supprimé ensuite), puis l'embarque | rien : autonome, **sans `prod.keys`** |
| idem — *décoché* (**référence**) | seuls l'index (en-tête 32 octets + index) et le descripteur `RomFS.img.src` partent ; le lecteur recrée l'image creuse à la taille d'origine | le **conteneur** (`.nsp`/`.xci`) **et `prod.keys`** dans ses `Documents`, au même chemin relatif que le descripteur nomme |
| **DirectArchive `.nup`** (`DMROMFS2` + `DMSRC001`) | référence seulement (un `.nup` se référence, il ne se copie pas) | le `.nup` dans ses `Documents` (aucune clé) |

* **`prod.keys` ne voyage jamais** dans un IPA (un IPA se partage). C'est pourquoi l'autonomie passe par l'image complète, écrite à l'export avec les clés de l'appareil.
* **Jamais de duplication silencieuse** : la fenêtre d'export affiche le poids de chaque part (lecteur, jeu construit, shaders, fichiers du jeu), le **total de l'IPA** et ce qui sera **écrit au plus** (IPA + image temporaire), compare à l'espace libre, **refuse de démarrer** sans la place (`Pas assez de place`) et demande une confirmation au-delà de 2 Gio. Le commutateur « Inclure les fichiers du jeu » est **coché par défaut jusqu'à 4 Gio** (et seulement si `prod.keys` est là), **décoché au-delà**.
* **Une bibliothèque incomplète (« Essentiels ») s'exporte** : le lecteur ouvre le traducteur comme iBuilderNX (`ShaderBridge.sessionTool`), traduit un shader quand le jeu le demande et le garde dans `games/<id>/learned_shaders/`. Ceux déjà traduits en jeu dans iBuilderNX partent avec l'export ; un nouvel export **ajoute** les siens à ceux du lecteur (`ExportInstallLogic.mergeLearnedMap`), sauf si le compilateur AIR a changé : ils sont alors retraduits au lancement suivant depuis `raw/`. Depuis une app sans traducteur (variante Light), l'export demande confirmation comme avant.
* Les choix faits pour tous les jeux partent aussi : la disposition tactile par défaut (`touch_layout.json`) et les profils de réglages (`custom-profiles.json`). Un nouvel export **ajoute** ses profils à ceux de l'app exportée, sans toucher à ceux qui y sont.
* L'export garde `games/<id>/` sans `save/`, `saves/`, `snapshots/` : **les sauvegardes du joueur ne partent pas dans un IPA qui se partage** (Réglages › Sauvegardes les exporte à part).
* Côté LiveContainer, la dépense réelle est : IPA + dépaquetage dans `tmp` + copie dans le stockage de LiveContainer (≈ 2 à 3 fois l'IPA transitoirement), puis les petits fichiers clonés dans le conteneur de l'app invitée. Un jeu de 10 Go avec ses shaders n'a pas de sens en autonome : utiliser la référence et placer le conteneur.

### 4 bis. « Sans les shaders »

Ocarina of Time : la bibliothèque (`b-<chaîne>.img`) pèse environ 11 Go, l'IPA dépasse 4 Go et devient difficile, voire impossible, à installer. La fenêtre d'export a donc un commutateur **« Sans les shaders »** : **coché par défaut quand l'IPA avec les shaders dépasse 4 Gio**, décoché sinon ; elle montre l'IPA avec et sans, et dit ce que le joueur devra faire.

* **Export** (`ibuilder-export`, `Request.include_shaders = false`, drapeau FFI `IBUILDER_EXPORT_NO_SHADERS`) : pas de `ExportedGame/pack/` ; les petites tables de la bibliothèque (`bf_want`, `dual_want`, `geo_mesh`, `shader_facts_manual`, `pso_manifest`, `shader_seen`, `bench`, `shader_map.tsv`, `pack.txt`, au plus 32 Mio chacune, au premier niveau) vont dans `ExportedGame/shader-tables/`. Le manifeste dit `shaders=absent` (rangée `shaders`, valeur `absent`), `shaders_omitted_bytes` et `shader_map_rows` ; `shader_pack` reste (où le lecteur installera la sienne). Le plan pèse toujours les deux façons (`shaders_omitted`, `total_with_shaders`, `total_without_shaders`). Sans bibliothèque sur disque l'export « sans » réussit ; avec elle demandée, il refuse comme avant.
* **Ce que fait le lecteur, relevé dans le code** : il lance `boot_only`, qui appelle l'étape 3 (`build_shaders`) ; la config de l'app (`ChainRunner.writeConfig`) pointe `shader_packs=` sur son `Documents/shaders/<profil de cache>` (**inscriptible**, `packs_are_the_apps`) et ne met **pas** `shader_build=0`. L'étape 3 ne peut pourtant pas traduire dans un lecteur : il lui manque `extract/ExeFS/main` (l'export ne porte que `extract/flat`, les modules réécrits) (le traducteur, lui, voyage depuis le 23 décembre 2026 : il complète une bibliothèque, il n'en fait pas une entière). Elle échoue donc, et `boot_only` **refuse le boot** (`RC_NO_SHADER_LIBRARY`, 4) avec une ligne qui nomme le fichier à fournir. « Préparer les shaders » (`ShaderPrep.launch`) ne tourne pas dans un lecteur non plus. **Traduire sur l'appareil (a) n'est donc pas possible sans changer l'export ; le chemin retenu est (b) l'import d'un `<id>.shaders.tar`** fait par l'app (fiche du jeu › Partager le pack de shaders, `ShaderPackTransfer`), que `install_shader_packs` déballe dans `Documents/shaders/<profil de cache>/<id>`. `shader_build=0` ne doit surtout pas être posé pour un lecteur sans shaders : l'étape 3 rendrait « rien à construire » et le jeu démarrerait sans bibliothèque (écran noir) ; `configtext::PlayerPaths::shaders_in_bundle = false` le garantit.
* **Côté lecteur** (`Player/PlayerShaderPack.swift`, `ExportedGame.shaderLibrary()` / `installShaderPack()`, FFI `ibuilder_shader_pack_state` / `_install`) : tant que la bibliothèque manque, « Jouer » est désactivé et une carte demande le pack, avec **Importer le pack de shaders…** (sélecteur de fichiers, nom `<id>.shaders.tar` vérifié, copie avec barre de progression, contrôle de la place : deux fois le pack) puis installation avec progression ; un tar déposé à la main dans Documents (Fichiers › Sur mon iPhone) est reconnu (« Installer le pack »). Un pack d'une autre chaîne n'est pas « prêt » : c'est dit en clair. Au lancement, un export sans les shaders **ne supprime pas** la bibliothèque qu'un export précédent a laissée dans Documents.
* Limite connue : `IncomingFileRouter` (« Ouvrir avec » de l'app) refuse un pack de plus de 1 Gio (`ShaderPackTransfer.maxPackBytes`) ; l'import depuis l'écran d'accueil du lecteur n'a pas cette limite (le noyau accepte jusqu'à 16 Gio).


## 5. Dans l'app

* **Bibliothèque** : sur la jaquette du jeu construit (le dernier), une pastille *Exporter en IPA* ouvre la fenêtre d'export (`ExportSheet.swift`, cartes du thème de l'app) : signature (ad hoc / certificat, le second grisé tant qu'aucun `.p12` n'est importé), fichiers du jeu, poids, progression (signature, archive), annuler, résultat (partager, ouvrir `Exports`).
* **Réglages › Export IPA** (`ExportSettings.swift`) : la signature proposée par défaut (ad hoc).
* **Bibliothèque › Apps exportées** (`ExportedAppsSection.swift`, `ExportedAppsModel.swift` ; à la place d'iBuilderRust : sous les jeux de la bibliothèque) : chaque IPA de `Documents/Exports/` avec la jaquette, le nom, le poids, la signature (ad hoc / certificat), la date, le moteur, la chaîne de shaders et l'hôte (relus **dans l'IPA** : `IPAManifest` lit le répertoire central du ZIP, ZIP64 compris, et décompresse la seule entrée `ExportedGame/manifest.tsv`, sans charger l'archive), et trois actions : **Partager** (la feuille de partage : AirDrop, Fichiers, « Ouvrir avec » LiveContainer/SideStore), **Réexporter**, **Supprimer** (confirmation ; seul l'IPA part, ni le jeu, ni ses sauvegardes, ni son build). La section est masquée tant qu'aucun IPA n'existe et dans un lecteur exporté.
* **Un seul jeu exportable, et pourquoi** : comme `GameAppExport.cs` d'iBuilderRust (qui lit `Documents/DmGameProbe.framework`), l'export prend le framework, `extract/` et le profil **du dernier build** ; une autre construction les remplace, il n'y a pas de sortie de build conservée par jeu. *Réexporter* n'est donc actif que pour le jeu du dernier build ; pour les autres IPA la ligne dit quel jeu reconstruire, et la note sous la liste nomme le jeu exportable. Garder les sorties de plusieurs builds serait un autre chantier (un dossier de build par jeu, des dizaines de Go de shaders par jeu).
* **Le lecteur exporté** (`Player/PlayerHome.swift`, `Player/PlayerSheets.swift`) : `RootView` rend `PlayerRoot` à la place des onglets quand `ExportedGame.isPlayer`. Un seul écran, comme `BuildPlayerPage` d'iBuilderRust : la jaquette, le nom, la dernière sauvegarde, **Jouer**, les tuiles (**Sauvegardes** : copie, restauration avec confirmation, export par la feuille de partage ; **Réglages** : la carte de la fiche du jeu, sans ce qui demande un build ou le traducteur ; **Commandes** : boutons de la manette, taille et disposition des boutons tactiles ; **Mods et cheats** ; **Captures** : voir, partager, supprimer ; **NAS** ; **Langue** ; **Diagnostic**), les logs partagés dans un zip, **Diagnostics** (l'export, le moteur, l'hôte, l'espace, la dernière partie, les journaux) et « Fait avec iBuilderNX ». Un export par référence dit, avant *Jouer*, quel conteneur (et `prod.keys`) manque. **Rien d'import, de build, de sources, de clés, d'autres jeux** : ces écrans ne sont pas construits (`standardBody` n'est pas évalué, donc `SourceStore`, `BuildQueue`, `Shelf` ne sont jamais créés ; aucun code du dossier `Player/` ne les lit), `ChainRunner.startInner` refuse toute construction dans un lecteur (seul `play()` entre dans la chaîne), le `.onOpenURL` n'existe pas et l'`Info.plist` de l'IPA a perdu ses types de documents.
* ABI C (`ibuilder.h`) : `ibuilder_export_plan`, `ibuilder_export_ipa`, `ibuilder_export_full_image`, `ibuilder_export_built_game`, `ibuilder_export_cancel` (additif ; le contrôle des symboles de `build-ios-ffi.sh` les connaît).

## 6. Preuves

Tout ce qui suit a été exécuté sur ce Mac (M1 Pro, macOS 27, iOS 27.2 simulateur), le 2026-11-29.

**Tests** (`cargo test --release -p ibuilder-export -p ibuilder-ffi -p ibuilder-sign`)

* `ibuilder-export` : 8 tests unitaires (plist XML + binaire, ZIP, noms, entitlements) ; `tests/export.rs` 13 tests : la structure de l'IPA (entrées présentes / absentes : `save/`, caches, anciens sceaux, pont, image complète), l'`Info.plist` et celui du framework, le tampon, le manifeste, l'index creux, les modes, les signatures **relues dans le CodeDirectory** (identifiants, slots spéciaux −1/−3/−5 = SHA-256 de l'`Info.plist`, du `CodeResources` et du blob d'entitlements, drapeau `MAIN_BINARY`), le sceau (hache les frameworks **signés**), l'image complète, le signeur d'identité appelé une fois par Mach-O dans son dossier (doublure de test), un signeur qui refuse (rien ne reste), les refus (framework d'une autre version, pas de bibliothèque de shaders, pas de framework, descripteur sans image, image coupée, shaders hors Documents, pas de place), l'annulation, la réexportation, le lien symbolique, le binaire universel aminci, **ZIP64 avec une limite basse lu par `unzip -t`, `bsdtar` (libarchive, comme LiveContainer) et Python `zipfile`** (+ un test ignoré à 4,4 Go) ; `tests/macos.rs` 2 tests avec de vrais Mach-O : `codesign --verify --strict --deep` sur le bundle ad hoc, et le mode `.p12` avec **un certificat auto-signé jetable généré par `openssl` et importé dans un trousseau jetable** (jamais commité, passphrase lue dans l'environnement, jamais affichée) : chaque Mach-O porte `Authority=iBuilderNX Export Test`.
* `ibuilder-ffi` `tests/export_abi.rs` 7 tests par l'ABI C (plan, IPA ad hoc avec callbacks de journal et de progression, signeur C d'identité, signeur sans certificat → « aucun certificat dans le Keychain… », arguments, place, annulation depuis un callback, image complète refusée si ce n'est pas un descripteur, `built_game`).
* `cargo test --release --workspace --no-fail-fast` : **1190 passés, 0 échec**, 17 ignorés (1159 avant ce travail).
* `ibuilder-sign` : les tests d'oracle existants (octets identiques au Python) passent avec `Binding::default()`.

**Un vrai jeu** : Grizzy (`.nsp`, 1,41 Go, lu en place depuis iCloud, `prod.keys` jamais affiché) construit par la CLI Mac (profil → réécriture → shaders → assemblage → signature ad hoc, **310 s**, bibliothèque de 1,73 Go, image DirectArchive de 2,5 Go creuse + descripteur de 188 octets), exporté **depuis l'IPA réel de l'app** (`iBuilderNX-20261128-154147.ipa`, signature ldid) :

| Export | Taille | Durée | `scripts/verify-export-ipa.sh` |
|---|---|---|---|
| ad hoc, **référence** (index 10 Ko + descripteur) | 2 134 796 674 o | 4,1 s | **35 / 35** (dont `unzip -t`, `codesign --verify --strict --deep`) |
| ad hoc, **image complète** (écrite avec `prod.keys` en 4,0 s, 227 fichiers, 2 498 048 341 o) | **4 632 840 413 o (> 4 Gio : ZIP64)** | 7,8 s | **35 / 35** |
| **`.p12`** (certificat jetable, `codesign` du Mac comme signeur) | 2 133 544 101 o | 4 s | **32 / 32** (`Authority=iBuilderNX Export Test`, pas ad hoc) |

Ce test réel a trouvé **un défaut que les tests synthétiques ne voyaient pas** : la signature du localisateur ZIP64 était fausse (`PK\x07\x07` au lieu de `PK\x06\x07`) ; `unzip`, `bsdtar` et Python rejetaient l'archive de 4,6 Go (« extra bytes at beginning »). Corrigé, et couvert par le test à limite basse + le test ignoré à 4,4 Go.

Extraits, sur le vrai IPA ad hoc (`codesign -dv --verbose=4 HyperCore`) :

```
Identifier=dev.ibuildernx.game.0100dfa027504000
Format=app bundle with Mach-O thin (arm64)
CodeDirectory v=20400 size=149341 flags=0x2(adhoc) hashes=4658+5 location=embedded
Executable Segment flags=0x1        Signature=adhoc    Info.plist entries=32
Sealed Resources version=2 rules=10 files=670
ldid -e HyperCore  ->  { com.apple.developer.kernel.increased-memory-limit: true }
```

**Simulateur** : `scripts/build-ios-ffi.sh` (symboles `ibuilder_*` = en-tête : 51 / 51 sur les deux cibles) puis `scripts/package-ipa.sh simulator` + `verify-ipa.sh` **20 / 20** ; l'export a été lancé **dans l'app du simulateur** (iPhone 17, iOS 27.2, sur le vrai jeu Grizzy posé dans son `Documents`, son tampon pointé sur le build simulateur : une maquette d'interface, le framework est celui de l'appareil) : pastille *Exporter en IPA* sur la jaquette, fenêtre (signature, fichiers du jeu, poids, confirmation au-delà de 2 Gio), progression, résultat « 2,13 Go ». L'IPA ainsi écrit **par l'app** passe `verify-export-ipa.sh` **35 / 35** (le `OpenSSL.framework` universel du simulateur y est aminci, c'est ce que le simulateur a révélé). Capture : `docs/screenshots/export/export-sheet.png`.

**Appareil** : `scripts/package-ipa.sh device` → `iBuilderNX-20261129-034602.ipa`, `verify-ipa.sh` **20 / 20** (les cinq symboles `_ibuilder_export_*` sont dans l'exécutable) ; le même export du vrai Grizzy **depuis cet app d'appareil** (Mach-O arm64 réels signés par ldid, aminci d'aucun) : 2 135 936 252 o, `verify-export-ipa.sh` **35 / 35**.

**Le lecteur, côté simulateur** : l'`.app` de cet IPA a été installé dans le simulateur (nouveau conteneur, bundle `dev.ibuildernx.game.0100dfa027504000`) et lancé : la bibliothèque montre le jeu « prêt » avec *Jouer*, sans pastille d'export ; le journal dit `export : 12 petit(s) fichier(s) dans Documents`, `modules réécrits installés (clone APFS)`, `bibliothèque de shaders installés (clone APFS)`, `index du jeu recréé (… image de 2498048341 octets, trou compris)`, puis que le conteneur et `prod.keys` sont à placer. Vérifié octet à octet contre le build d'origine : `RomFS.img` recréé (32 Kio alloués pour 2,5 Go), `RomFS.img.src` et `extract/flat` **identiques** (`cmp`, `diff -r`). Limite de ce test : le simulateur **refuse de lancer** une app ad hoc qui porte `increased-memory-limit` (déjà noté dans `package-ipa.sh`) ; l'app a donc été resignée sans entitlements (`codesign -f -s -`) avant l'installation. Le jeu lui-même n'a pas été démarré (le framework est celui de l'appareil).

**Reproduire**

```sh
cargo test --release -p ibuilder-export -p ibuilder-ffi              # tests synthétiques + outils du Mac (codesign, unzip, bsdtar, openssl)
cargo run --release -p ibuilder-export -- --app <HyperCore.app> --docs <Documents> --out <dossier> \
      --tid <ID> --name "<Nom>" --pack <Documents>/shaders/<cache>/<ID> [--full <image DMROMFS1>] [--p12 <f> --p12-pass-env <VAR>]
scripts/verify-export-ipa.sh <Nom>.ipa [adhoc|identity]              # 35 / 32 contrôles sur l'archive elle-même
# le jeu réel : IBUILDER_EXPORT_REAL_{DOCS,KEYS,APP,PACK,OUT}=… cargo test --release -p ibuilder-ffi --test export_real -- --ignored --nocapture
cargo test --release -p ibuilder-export --test export -- --ignored zip64      # une entrée de 4,4 Go (ZIP64 réel)
```

Les limites connues de l'export lui-même : un seul jeu (le dernier construit) ; la signature `.p12` écrit l'identifiant et les entitlements de l'app qui exporte ; pas de bouton d'export dans l'onglet Build (la bibliothèque suffit).

## 7. Non vérifié, et ce qu'il faut regarder sur l'iPhone

À regarder au premier essai dans LiveContainer (un `LiveContainer+SideStore` à jour, un `.p12` de la même équipe) :

1. **L'import** : `Payload/<Nom>.app` est accepté, le nom et l'icône s'affichent, pas d'erreur de signature (`lc.signer.*`). L'exécutable a de la marge de load commands (vérifié : `-headerpad`/réserve d'Xcode ; `LCPatchExecSlice` le dit s'il n'a pas de place).
2. **Le lancement** : le lecteur démarre, **sa bibliothèque montre le jeu**, le journal (Réglages › Journaux) montre `export : …` (clones, index recréé).
3. **La mémoire** : le jeu dépasse-t-il la limite Jetsam de LiveContainer ? `increased-memory-limit` est demandé par LiveContainer, mais n'existe que si le profil du magasin le donne.
4. **Le chargement de `DmGameProbe`** depuis le bundle de l'app invitée : LiveContainer le signe avec son identifiant et son certificat (même équipe que le processus). Le moteur (réécriture ahead-of-time, pas de JIT) ne doit pas demander de JIT ; si le boot dit le contraire, ouvrir « Launch with JIT » de l'app.
5. **L'orientation** : paysage verrouillé (réglage « Orientation lock » de l'app invitée) si le jeu s'ouvre de travers.
6. **DirectArchive en référence** : où LiveContainer expose le dossier `Documents` d'une app invitée dans Fichiers (son conteneur est `…/LiveContainer/Data/Application/<UUID>/Documents`), et si `prod.keys` s'y copie.
7. **SideStore/AltStore sur l'IPA direct** : le resignent-ils bien tous les Mach-O de `Frameworks/` (le jeu y est volontairement) ; l'identifiant `dev.ibuildernx.game.<id>` reçoit le suffixe d'équipe comme `dev.ibuilder.app`.
8. **Espace** : le comportement de LiveContainer quand le dépaquetage manque de place (pas de limite dans le code ; l'erreur vient de libarchive).
9. En mode `.p12` : l'identifiant de signature écrit par le shim est celui de **l'app qui exporte** (`dev.ibuilder.app…`), pas celui du jeu ; sans effet pour LiveContainer/SideStore (ils remplacent), à connaître pour une installation directe.
