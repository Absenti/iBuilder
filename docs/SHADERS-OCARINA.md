# Shaders d'Ocarina of Time (0400486024DEC000) : inventaire, temps, et le cache sur iPhone

État au 2026-11-29 : **la partie côté appareil est faite** (patch moteur 0545 dans `engine-patches/`, `shader_seen.tsv` livré sur l'iPhone) ; **rien n'a été essayé sur un iPhone**. Restent côté Rust l'ordre de traduction et le différé du reste du stage 3, et les mesures à charge basse (voir « Reprise »).
Machine : Mac M1 Pro (6 cœurs P + 2 cœurs E, 16 Go), macOS 27.3, Xcode 27.2. **Charge très élevée pendant les mesures** (d'autres agents compilaient : load average 15 à 100) :
les temps de mur sont pessimistes, les comparaisons faites dans un même intervalle restent valables. Le Mac est un substitut de l'A17 Pro (iPhone 15 Pro, 2 P + 4 E) :
aucun chiffre ici n'a été mesuré sur un iPhone.

## 0. DirectArchive sur le `.nup` d'Ocarina : oui

| | valeur |
|---|---|
| conteneur | 25 622 267 860 o, 2 paquets (base v65536 + mise à jour v131072), 372 587 fichiers |
| fichiers stockés compressés (zstd) dans le conteneur | **0** ; bruts : 372 587 (48,94 Gio de fichiers : la base et la mise à jour partagent leurs extents) |
| résultat `IBUILDER_ROMFS_SOURCE=1` | **descripteur écrit** : `DirectArchive: image without data (186583 files, 26.24 GB stay in …/oot.nup)` |
| image | `DMROMFS2` creuse : 26 247 576 430 o apparents, **10,9 Mo alloués** ; sidecar `RomFS.img.src` (DMSRC001) 4 478 021 o |
| stage 1 | **0,44 s** sur le Mac (l'iPhone dépaquetait 24,44 Go en 88,6 s) ; le profil et le split lisent ensuite le RomFS par `pread` dans le `.nup` |

Les fichiers du RomFS sont eux-mêmes des `.zs` (zstd avec dictionnaires, `Pack/ZsDic.pack.zs`) : c'est le jeu qui les décompresse, ce qui ne gêne pas DMSRC001
(le conteneur, lui, est brut). Commande : `tools/shaders-ocarina/run-stage1.sh` (racine Documents de test avec un clone APFS `cp -c` du `.nup`).

## 1. Inventaire

### Les tables du profil (`dm/games/0400486024DEC000/`)

| table | lignes / clés | détail |
|---|---|---|
| `shader_map.tsv` | 42 848 clés (le split en trouve 42 847) | pixel 22 352, vertex 15 851, compute 4 125, mesh 500, task 20 ; sources `/Effect/` 22 403, `/Shader/` 14 712, `/Lib/` 5 566, autres 167 |
| `shader_seen.tsv` | 7 278 clés, toutes dans la carte | pixel 3 090, vertex 2 907, compute 761, mesh 500, task 20 (le titre, l'ouverture, la maison de Link, la forêt Kokiri) |
| `pso_manifest.tsv` | 25 163 lignes | S 16 818, R 7 138 (5 166 paires), C 1 043, M 164 ; 16 828 clés ; 23 191 tâches pour `warm_parse` (émulation) |
| `shader_pairs.tsv` / `pso_pairs.tsv` | 28 178 / 6 471 | 15 713 vertex shaders ont des paires |
| `shader_facts.tsv` | 4 125 | une ligne par compute shader |

Recouvrements : `shader_seen` ∩ manifeste **7 034** clés ; 244 clés de `shader_seen` ne sont dans aucune ligne du manifeste ; 9 794 clés du manifeste ne sont pas dans
`shader_seen` ; **25 776 clés (60 %) ne sont nommées par aucune des deux listes**. Ce qu'une traduction priorisée devrait faire d'abord, avec les pixel shaders appariés
(`vs_pad` en a besoin) : `shader_seen` + paires **14 855** ; `shader_seen` + manifeste + paires **22 274** (52 %) ; le reste **20 573** (vertex 9 862, pixel 8 202, compute 2 509).

Le manifeste est à peu près chronologique, mais ses premières lignes ne sont presque que des bibliothèques : lignes R par fenêtre de 5 000 lignes : 16 / 1 232 / 2 506 / 1 646 / 1 738.
D'où la tête à 2 % (`DM_PSO_PREPARE_PERCENT=2`, choisi par `profile.rs` pour ~500 lignes) : **464 tâches, toutes S, 0 pipeline**.

### Stage 3 sur le Mac (chaîne complète, CLI `ibuilder --nup … --shaders`, DirectArchive)

Le traducteur `dmsh_xlate` a été compilé pour macOS **depuis les sources 0536** de l'arbre patché (`--source-sha` = `4aa79dd6d845934b`, celui de `dmsh_chain.lock`) ;
le binaire de `out-stage/out-engine/engine` (`98b0d981…`) est celui de l'ancienne chaîne et ne doit pas servir. SPIRV-Cross : le binaire épinglé (`76fd1e68…`).

| phase | mur | détail |
|---|---|---|
| split (`ibuilder-shadersplit`, lecture par DMSRC001) | **113,1 s** | 42 847 shaders ; pic RSS **1 174 Mio**, pic d'empreinte **1 440 Mio** (le pic de toute la chaîne) |
| traduction + finish (6 threads) | **1 005 s** | traducteur **974 s** en 12 401 appels ; SPIRV-Cross **1 341 s** en 44 531 appels (sommés sur les threads, processus fils sur le Mac) ; 42 847 ok, 0 échec, cache 0 touché |
| CPU | | chaîne entière 2 065,7 s user + 464,4 s sys pour 1 134 s de mur ; le processus lui-même pendant le stage 3 : 604 s user + 186 s sys (finish Rust, empreintes, écriture de l'image) ; le reste du CPU est surtout celui des outils natifs |
| MSL → bibliothèque à la construction | — | aucune : la bibliothèque est du **source Metal** (pas de `xcrun metal` sur l'iPhone) |
| empaquetage | inclus dans les 1 005 s | non séparé (à mesurer, Reprise 5) |
| sortie | | image `b-6c53446391cc.img` **11 160 073 497 o (11,2 Go)**, 119 515 fichiers ; table `.digests` 11,6 Mo |
| cache de traduction | | **10,39 Go** après la construction, **supprimé après la construction** (`shader_cache_keep=0`) et de toute façon au-dessus de la limite de 2 Gio (`shader_cache_gib`) : toute reconstruction retraduit les 42 847 shaders |

Sur l'iPhone il faut donc ~22 Go libres à la fin du stage 3 (image 11,2 Go + cache 10,4 Go, transitoirement), en plus de ce que DirectArchive économise.
Mémoire pendant la traduction : RSS 418 Mio, empreinte 696 Mio au plus.

Contenu de l'image (MSL) : `_b.metal` 42 847 fichiers 5 766 Mo (134,6 Ko en moyenne), `_bx` 22 296 / 3 040 Mo, `_bf` 9 839 / 2 040 Mo, `_bv` 1 683 / 107 Mo, `_b.json` 199 Mo.

### Doublons (c)

| | fichiers | sources distinctes | doublons |
|---|---|---|---|
| tous les `.metal` | 76 665 (10 953 Mo) | 62 588 (8 452 Mo) | 18,4 % |
| `_b.metal` | 42 847 | 41 229 | 3,8 % |
| `_bx` / `_bf` / `_bv` | 22 296 / 9 839 / 1 683 | 21 407 / 9 072 / 1 400 | ~10 500 doublons sont entre familles (un `_bx` identique à son `_b`) |
| bibliothèques des lignes S+C du manifeste | 17 861 | 15 924 | 10,8 % |
| bibliothèques de `shader_seen` | 7 278 | 6 820 | 6,3 % |

* À l'exécution, l'hôte compile déjà **une fois par source** (paches/0007 : `g_src_libs` par empreinte du texte) : les doublons ne coûtent rien de plus sur l'iPhone.
* À la traduction, seuls 3,8 % des `_b` sont identiques : traduire « une fois par contenu » économiserait au mieux ~4 % du stage 3 et demanderait de changer les clés du cache. **Non fait** (la règle est de ne pas invalider les caches `DMSH_CHAIN`).
* Sur disque, une image qui ferait pointer deux entrées sur la même plage gagnerait **2,5 Go sur 11,2 Go**. Non fait : il faut vérifier que le lecteur `romfs_image` de l'hôte accepte des plages partagées, et l'image ne serait plus octet pour octet celle d'aujourd'hui (le cache, lui, ne change pas).

### Ce que fait l'iPhone : à la construction, au premier jeu (lu dans le code)

* À la construction : split + traduction + MSL dans l'image. Aucune compilation Metal. iBuilderNX a maintenant une pré-compilation côté app, **à la demande** (« Préparer les shaders », `docs/SHADERS-PREPARE.md`, 2026-11-29 : bibliothèques seulement, ordre vu en test / liste du jeu, plafond en octets de source) ; sans elle, chaque bibliothèque est compilée par `newLibraryWithSource` à sa première utilisation (options : Relaxed, invariance, `optimizationLevel` Size, MSL 4.0 si `vertex_value<`). Le cache Metal du système n'en garde que ~5 500-5 800 entre deux sessions (0415, DEVICE-FINDINGS) : pré-compiler « le reste » le viderait.
* Ocarina sur iOS : `DM_PSO_NOWAIT` laissé à l'hôte (liste > 10 000 lignes) = **1** ; une frame attend au plus 50 ms en tout (`DM_PSO_NOWAIT_MS`) les pipelines **et** les bibliothèques des étages graphiques, puis la draw est sautée jusqu'à la fin de la compilation ; **les compute attendent toujours** (0007 : `t_src_budget` seulement pour les étages < 5). `DM_PSO_PREPARE_PERCENT=2` ; tête sur `hw.activecpu` workers (6) en user-initiated ; queue (0412) **1 worker en utility**, reprise et chaleur (0415) ; pipelines à la demande : file `dm.nvn.pso-nowait` user-initiated, sémaphore = `hw.perflevel0.physicalcpu` (2 sur A17 Pro) ; prefetch user-initiated ; archive binaire 0414 plafonnée à 400 pipelines / 24 Mo.
* Un shader de la carte absent de la bibliothèque : `[RED] failed to load shader` puis draw sautée (rien d'autre). Un shader **absent de la carte** : traduction pendant le jeu (paches/0008, `DM_LIVE_SHADERS` = `pause` par défaut) : la soumission attend jusqu'à 8 s, puis la draw est sautée avec la ligne « translating it while the game runs ».

### Coûts à l'exécution, mesurés sur le Mac (substitut de l'A17 Pro)

Outils : `tools/shaders-ocarina/mtlqos.m` (compilations à froid des vraies sources, avec les options de l'hôte ; un commentaire unique par source contourne le cache Metal),
`mtlmix.m` (deux pools sur un même `MTLDevice` : les « draws » et la « queue »), `t_oot_prepare.m` (le vrai `warm_start` de l'hôte iOS : 0401..0545 + paches/0007, pipelines par `MTLDevice`).

| mesure | résultat |
|---|---|
| compilation d'une bibliothèque d'Ocarina (1 worker user-initiated, charge ~4) | **3,14/s**, p50 153 ms, moyenne 318 ms, max 1,4 s |
| 2 / 4 / 6 workers user-initiated | 5,15/s / 4,48/s / 4,55/s : **saturé à ~2 compilations simultanées**, alors que `maximumConcurrentCompilationTaskCount` vaut 8 sur le M1 Pro (`shouldMaximizeConcurrentCompilation` est NON par défaut, et **macOS seulement**) |
| 2 workers utility / background (charge 6-9) | 2,26-4,59/s / **0,73-1,50/s** (p50 665-1 013 ms : cœurs E) ; à charge ~100, background : 10 compilations en 411 s |
| **le service hérite-t-il de la QoS ?** | **oui sur le Mac** : le thread de `MTLCompilerService` (une instance par client) qui compile tourne en priorité **37** pour un client user-initiated, **20** en utility, **4** en background (`ps -M`) |
| draws à côté d'une queue (charge 20-41) | 1 worker user-initiated, 20 bibliothèques : 2,45-2,61/s, p50 171-190 ms, **identique** seul ou à côté d'une queue de 1-2 workers utility ou 1-4 background ; la queue fait pendant ce temps 0,12-0,26/s (utility), 0/s (background) |
| prepare réel de l'hôte, 2 workers (charge 36-43) | 136 bibliothèques depuis le source en 69,2 s (973 ms chacune, sommées) ; puis 237 pipelines de rendu + 40 compute en 53,0 s (**~383 ms par pipeline**, bibliothèques déjà compilées) |

SDK iOS 27.2 : `maximumConcurrentCompilationTaskCount` est `API_AVAILABLE(ios(26.0))` (lisible, journalisé par 0545) ; `shouldMaximizeConcurrentCompilation` est `API_UNAVAILABLE(ios)`.
Non vérifié : que le service iOS hérite de la QoS comme sur macOS (même mécanisme XPC, mais pas mesuré) ; les compteurs CPU (Instruments) n'ont pas été utilisés.

### L'ordre de la préchauffe (émulation de `warm_parse` sur le vrai manifeste)

| ordre | tête 2 % | après 5 506 tâches (ce que la queue du 15 Pro a fait en 37 min) | 90 % des shaders vus chargés | 100 % |
|---|---|---|---|---|
| fichier (aujourd'hui) | 464 S dont 431 vus | 66 % des shaders vus, 17 pipelines vus | tâche 8 500 | jamais (244 vus hors manifeste) |
| `shader_seen` d'abord (0545) | 469 S, tous vus | 75 %, 18 pipelines | tâche 7 112 | tâche 11 277 |

Le gain de l'ordre est modeste ; le levier est le débit de la queue et ce qu'elle dérange.

## 2. Changements

### 2a/2b. Patch moteur 0545 (fait, **dans `engine-patches/`**, appliqué par `build-host.sh`)

Fichier : `engine-patches/0545-nvn-prewarm-tail-workers-qos-seen-first.patch` (diff contre l'arbre après 0544 ; `0550` s'applique après, 0 fuzz). En-tête complet (origine, ce qu'il ajoute, STATUS). Lignes ajoutées au manifeste des interrupteurs du moteur (`docs/env_switches.tsv`, classe `switch`) : `DM_PSO_SEEN_FIRST`, `DM_PSO_TAIL_QOS`, `DM_PSO_TAIL_THREADS`.

* `DM_PSO_TAIL_THREADS=<1..8>` (défaut **2**) et `DM_PSO_TAIL_QOS=utility|background` (défaut **background**) : la queue sur N workers qui prennent les tâches de la même liste (comme la tête), un coordinateur qui les rejoint avant la fin (balayage de l'archive, libération du dictionnaire, une seule fois). La pause en arrière-plan et l'attente à chaud (0415) valent pour chaque worker.
* La position de reprise (0415) est la ligne de la **première tâche de la graine non finie** : avec plusieurs workers, une tâche prise et pas finie retient la position (rien n'est sauté pour de bon). Avec un worker, c'est la position de 0415.
* Lignes du journal : workers, QoS, `maximumConcurrentCompilationTaskCount`, temps par sorte de tâche (S, R, C, M) toutes les 60 s et à la fin.
* `DM_PSO_SEEN_FIRST` (défaut on) : avec `shader_seen.tsv` à côté de la carte, les tâches de la graine dont tous les shaders y sont passent d'abord (ordre gardé), puis les shaders vus qu'aucune liste ne nomme (bibliothèque, ou pipeline compute), puis le reste ; la liste de l'appareil (`pso_user.tsv`) reste devant. Les tâches de la graine portent alors leur rang comme ligne, et l'ordre fait partie de l'identité de `pso_tail.tsv` (changer de variante repart donc du début de la graine). Sans le fichier : rien ne change. **Le fichier arrive maintenant sur l'iPhone** (2b ci-dessous). Attention : `DM_PSO_TAIL_QOS=utility DM_PSO_TAIL_THREADS=1` rend la queue de 0415, mais l'ordre de la graine ne revient qu'avec `DM_PSO_SEEN_FIRST=0` en plus (c'est un interrupteur à part).
* Justification des défauts : le service de compilation tourne à la QoS du demandeur (mesuré sur Mac : 4 en background), donc une queue background ne prend pas de CPU aux compilations des draws (user-initiated) ni au jeu, et tourne sur les cœurs E (4 sur l'A17 Pro) ; 2 workers parce que Metal compile au plus 4 choses à la fois sur le 15 Pro (journal de 0415) et que la moitié reste aux draws. Le risque mesuré : en background la queue avance **beaucoup moins vite** quand la machine est chargée (0/s à charge 20-41 sur le Mac). `DM_PSO_TAIL_QOS=utility DM_PSO_TAIL_THREADS=1` rend exactement la queue de 0415.
* Tests (Mac) : nouveau `t_pso_tail_workers` 73 vérifications × 2 compilateurs (3 workers background : tout une fois, chargements côte à côte ≤ 3, QoS background de chaque chargement de la queue ; arrêt avec un worker retenu dans une tâche : rien de perdu sur deux démarrages ; valeurs invalides ; `shader_seen` d'abord et sa position propre ; chaleur avec 3 workers). Inchangés : `t_pso_head` 348, `t_pso_tail_resume` 55, `t_pso_user_first` 44 (épinglés à 1 worker utility, ce qu'ils testent), `t_warm_head` 455 404, `t_pso_warm` 123, `t_session_reset` 9, `t_shmap_warm` 16, `t_gfx_suspend` 22. ThreadSanitizer (avant correction) : 1 rapport par exécution, dans la variable de la sonde thermique **du test** (`th_value`) ; elle est maintenant un `_Atomic int` dans `t_pso_tail_workers.m` (celle de `t_pso_tail_resume.m`, du patch 0415, reste un `int`), aucun rapport dans le moteur.

### 2b. `shader_seen.tsv` sur l'iPhone (fait)

* `scripts/bundle-data.sh` copie `shader_seen.tsv` avec les autres tables du jeu (liste `extra`) dans `dm/games/<id>/` du bundle de l'IPA. Dans le moteur local (`$IBUILDER_ENGINE_DM`), 9 jeux en ont un, dont Ocarina (123 854 o, 7 278 clés) : tous prennent donc l'ordre `shader_seen` d'abord (`DM_PSO_SEEN_FIRST=0` pour l'éviter).
* `PACK_INPUT_TABLES` (`crates/ibuilder-pipeline/src/shaderpack.rs`) contient `shader_seen.tsv` : à la construction (stage 3) comme au démarrage (`top_up_pack`), un paquet qui ne l'a pas le reçoit à côté de `shader_map.tsv`, là où le moteur le cherche (`warm_seen_first`). Un paquet déjà installé (Ocarina construit avant) le reçoit au prochain démarrage de l'app ; un fichier déjà dans le paquet n'est jamais remplacé. Ce n'est pas une entrée de la construction : ni `INPUT_TABLES`, ni la clé du cache, ni le message `[ORANGE]` du top-up. Test : `the_games_shader_seen_table_is_topped_up_beside_the_shader_map_for_the_prewarm_order`.
* Le téléchargement des profils amont (`crates/ibuilder-profile/src/upstream.rs`, `CONSUMED`) prend `shader_seen.tsv` quand le dossier amont l'a (une ligne ; `docs/UPSTREAM-PROFILES.md` mis à jour).
* Non fait : `scripts/build-app.sh` (chemin hérité de l'app .NET) a sa propre liste `extra` sans `shader_seen.tsv`, hors périmètre ici ; `package-ipa.sh` utilise `bundle-data.sh`.

### 2a côté Rust (ordre de traduction), 2c, 2d : pas commencés (Reprise 3-4)
### 2a côté Rust, 2d : pas commencés ; 2c (l'ordre de traduction) et le cache qui survit : faits, voir la section 4

### Différer la traduction du reste : conception (non implémentée)

1. Le stage 3 traduit d'abord la fermeture `shader_seen` + manifeste + paires (22 274 shaders, 52 %), installe le paquet avec une **carte réduite** aux clés traduites (`shader_map.tsv` du paquet), et marque le paquet « partiel » dans `pack.txt`.
2. En jeu, une clé hors de la carte réduite passe par la traduction en jeu (paches/0008, mode `pause`) : la draw **attend** jusqu'à 8 s, puis elle est sautée avec une ligne de journal, et le shader appris est gardé (`learned_shaders`). Les compute attendent aussi (même chemin, mode `pause`). Jamais de draw silencieusement vide : un shader de la carte réduite est dans l'image.
3. Le reste (20 573 shaders) est traduit plus tard (prochaine construction, ou quand l'app est au premier plan sans jeu), depuis le cache, puis le paquet complet remplace le partiel.
4. Conditions : le cache doit survivre entre les deux passes (aujourd'hui il est supprimé après chaque construction et dépasse 2 Gio : `shader_cache_keep=1` et une limite plus haute pour ce jeu) ; `c1_full.tsv` / `cb_extent.tsv` ne sont écrits que par une construction complète (sinon chaque c1 prend 64 Kio : mémoire) ; le tampon de traduction en jeu ne connaît pas les partenaires non traduits d'un vertex shader (vs_pad). Gain attendu : ~48 % du stage 3 avant le premier jeu ; à mesurer.

## 3. Vérification (2026-11-29, Mac M1 Pro ; rien sur un iPhone)
## 3. Vérification : voir 4.9 (les portes de cette section 4 sont passées ; celles du patch 0545 restent à faire, Reprise 6)

## 4. Accélération du build

Date : 2026-11-29. Machine : le même Mac M1 Pro (6 P + 2 E, 16 Go) que plus haut, **partagée avec d'autres agents** : la charge (`uptime`) allait de 7 à plus de 500 d'une minute à l'autre, donc **le temps de mur n'est comparable que d'une même série de minutes** ; le CPU (user + sys de tout l'arbre de processus, `/usr/bin/time -l`) et les comptes de fichiers et d'octets sont ce qui se compare d'un jour à l'autre. Rien n'a été mesuré sur un iPhone. Le jeu : Ocarina of Time `.nup` v131072, DirectArchive (`IBUILDER_ROMFS_SOURCE=1`), chaîne `6c53446391cc`, 42 847 shaders, traducteur `dmsh_xlate` compilé pour macOS depuis les sources 0536, SPIRV-Cross épinglé.

### 4.1 Avant / après (jeu entier : `full-guard.sh`, `run-full.sh`, `full-post.sh`)

« Avant » = le binaire du commit `1dda2eb` (tel que ce document le mesurait, relancé aujourd'hui) ; « après » = ce travail, réglages par défaut sauf mention. Mêmes entrées, même machine, l'un après l'autre (charge de 16 à 20 pendant « avant », de 12 à 35 pendant « après »).

| mesure | avant (1dda2eb) | après, construction à froid, cache gardé (`shader_cache_keep=1`, mémo des outils éteint, ordre prioritaire) | après, reconstruction (cache et split gardés, bibliothèque supprimée) |
|---|---|---|---|
| chaîne entière, mur | 1 042 s | **576 s** | **40,6 s** |
| split | 65,7 s | 135 s (charge : voir ci-dessous) | **0,02 s** (gardé) |
| traduction + finish + image, mur | 955 s | **426 s** | **39,6 s** |
| CPU de la chaîne entière (user + sys, avec les processus fils) | 1 922 + 403 = **2 325 s** | 1 647 + 421 = **2 068 s** (−11 %) | 11,4 + 49,6 = **61 s** (−97 %) |
| CPU du processus pendant le stage 3 (hors outils) | 573 + 167 = 740 s | 302 + 191 = 493 s (−33 %) | 11 + 49 = 60 s |
| traducteur / SPIRV-Cross (sommés sur les threads) | 900 s / 1 345 s | 732 s / 839 s | 0 / 0 (42 847 entrées du cache, aucun appel) |
| pic RSS / pic d'empreinte (chaîne) | 1 207 Mio / 1 429 Mio | 1 268 Mio / 1 429 Mio | 265 Mio / 254 Mio |
| bibliothèque | 11 160 073 497 o, 119 515 fichiers | 11 160 073 497 o, 119 515 fichiers | idem |
| cache sur le disque après la construction | supprimé (10,39 Go pendant) | **0,97 Go** (42 847 fichiers, paquets zstd) | 0,97 Go |
| dossier de travail gardé (split) | supprimé | 0,51 Go | 0,51 Go |

Lecture :
* **Le temps de mur du jeu entier ne se compare pas d'une ligne à l'autre** : le split a pris 66 s dans « avant » et 135 s dans « après » alors que son code n'a pas changé (lecture du `.nup` de 25 Go : cache de pages et charge de la machine). Le CPU, lui, parle : la partie Rust du stage 3 passe de 740 s à 493 s, la chaîne entière de 2 325 s à 2 068 s ; le reste est dans les outils natifs lancés comme processus fils (traducteur 900 s et SPIRV-Cross 1 345 s passés dans les appels, sommés sur les threads, avant ; 732 s et 839 s après, la différence venant surtout de la charge de la machine).
* **Ce qui rend la reconstruction rapide** : le cache (42 847 entrées dépaquetées et copiées dans la bibliothèque : 61 s de CPU dont 50 s « système » pour écrire les 11 Go, 40 s de mur) et le split gardé (0,5 Go). La chaîne de départ coûte 1 042 s ; avec un cache gardé la reconstruction coûte 40 s, soit **25 fois moins** de mur et 38 fois moins de CPU. Cette reconstruction n'a lieu que si le cache a gardé ses entrées : même jeu, même chaîne, même code de finition (voir 4.2 pour le cas « le code a changé »). La reconstruction qui s'aide seulement de la bibliothèque précédente (B6) reste possible et n'a pas besoin du cache ; le cache sert quand la bibliothèque n'est plus là (supprimée pour libérer 11 Go, ou invalidée).
* **Le cache gardé coûte 0,97 Go** de disque (10,39 Go en entrées nues) : le paquet zstd niveau 1 réduit la bibliothèque d'Ocarina de 10,39 Gio à 0,89 Gio (×11,7) en 15,4 s de CPU (6 threads), à la fin de la construction (le pic de disque pendant la construction est celui d'aujourd'hui : les entrées sont des liens vers l'étage jusqu'à la composition de la bibliothèque).

### 4.2 Sous-ensemble de 3 506 shaders (itérations rapides, `subset.sh`, `ab.sh`, `seq.sh`)

Une clé de la carte sur 21 (2 040 shaders) et les pixel shaders qu'ils appariaient : **3 506 shaders**, 10 874 fichiers, 1 156 432 009 o ; image de référence `1ce98f08166edaed0b9d85d8c33b2139f0f520680a34e40b2b453e5e0ab7f14c`, produite par le binaire d'avant et par tous ceux d'après (aucune table n'est écrite avec une liste de clés : les images se comparent telles quelles).

| série (3 × avant / après, entrelacées, `ab.sh`) | avant | après |
|---|---|---|
| CPU user + sys, trois essais | 210,7 / 198,3 / 195,0 s | **168,1 / 164,3 / 167,6 s** (−17 %) |
| mur, les deux essais à charge ≤ 30 | 54,0 / 53,1 s | 32,4 / 46,3 s |
| CPU du processus seul (Rust) | non mesuré (le rapport ne le séparait pas) | 33 s (19 + 14) ; les outils : 132 s |

Deux moitiés du jeu (`half.sh` : une clé de la carte sur deux et les pixel shaders appariés, 28 994 puis 29 891 shaders ; `OFFSET=0` et `1` ensemble couvrent tous les shaders), avant / après, machine calme (charge 5-12) :

| moitié | avant : mur, CPU user + sys | après : mur, CPU user + sys | écart de CPU |
|---|---|---|---|
| 0 (28 994 shaders, 85 553 fichiers, 8 337 274 016 o) | 314 s, 1 190 + 219 = **1 408 s** | 264 s, 991 + 217 = **1 208 s** | **−14 %** |
| 1 (29 891 shaders, 88 528 fichiers, 8 592 244 476 o) | (819 s : la compilation du workspace tournait en même temps) 1 276 + 252 = **1 528 s** | 280 s, 1 024 + 237 = **1 261 s** | **−17 %** |

Cache gardé et mémo des outils (`seq.sh`, un dossier de cache neuf) :

| exécution | mur | CPU user + sys | entrées |
|---|---|---|---|
| à froid, `--cache-keep 1 --tool-memo 1` | 35,2 s | 137 + 36 s | 3 506 + 3 586 écrites, empaquetées en 0,8 s (1,08 Gio → 0,09 Gio) |
| même code (premier niveau) | **2,3 s** | 1,2 + 4,1 s | 3 506 hits |
| « code de finition changé » (`--finisher-salt` : tous les digests changent, le mémo des outils répond) | **7,9 s** | 16,9 + 14,9 s | 0 hit, 3 586 appels du traducteur et 3 586 de SPIRV-Cross servis par le mémo, 0 lancés |
| le cache gardé pèse | | | 0,34 Gio sur le disque après la construction à froid (0,25 de mémo, 0,09 de premier niveau), 0,44 Gio après la passe « code changé » (qui ajoute son premier niveau) |

Le second niveau (mémo, `shader_tool_memo`) est ce qui survit à un changement du code de finition : c'est le cas de chaque mise à jour de l'app qui touche `ibuilder-shader` ou `ibuilder-shaderbuild` (leur empreinte de source est dans chaque digest du premier niveau). Il coûte plus que le premier (0,25 Gio de mémo pour 0,09 Gio de premier niveau : extrapolé à Ocarina, ~2,6 Gio en plus des 0,97 Go du premier niveau, ~3,6 Gio en tout), d'où la borne par défaut de 4 Gio pour un cache gardé.

### 4.3 Les sorties sont les mêmes (preuves par hachage)

| comparaison | résultat |
|---|---|
| sous-ensemble : avant, après (6 essais), à froid avec cache gardé, rechaud, « code changé » par le mémo, lecteur d'un cache gardé | **le même sha256** `1ce98f08…14c` pour les 20 images |
| jeu entier, `libdiff --manifest` (une ligne `nom TAB taille TAB sha256` par fichier, les deux tables sans leur ligne d'horodatage, qui change à chaque construction) : construction à froid avec cache gardé / reconstruction depuis le cache et le split gardés | **listings identiques**, 119 515 fichiers, sha256 du listing `bab09bd8d38cf86ab82d8ae0ab89aa8f66aa3f23c03cf4d43f7e657b79331384` |
| jeu entier, `c1_full.tsv` / `cb_extent.tsv` (sans ligne d'horodatage) : avant / après | identiques : `25c5ffcc…c73f83` / `326ca8f3…67f375` ; taille de l'image et nombre de fichiers égaux |
| les deux moitiés du jeu (`half.sh`), avant / après | **identiques** : moitié `OFFSET=0` (28 994 shaders) sha256 `1d5d11513c130b13…c581f3`, moitié `OFFSET=1` (29 891 shaders) sha256 `06a932d59139fb1e…250afa`, les mêmes avant et après. Chaque shader du jeu est dans l'une des deux moitiés : tous les shaders ont été construits par les deux binaires, aux mêmes octets |
| jeu entier, avant / après | la bibliothèque « avant » du jeu entier n'a pas été gardée (11 Go, et le disque partagé n'en tenait pas deux : une seconde construction « avant » aurait fait tomber l'espace libre sous 8 Go) ; les deux moitiés ci-dessus la remplacent (le jeu entier est ces shaders, plus deux tables et un tampon, et les tables sont identiques avant / après) |

L'image entière change d'un build à l'autre par les deux lignes d'horodatage des tables (écrites dans l'image) : `8ad3287b…` contre `0aa3be09…` n'est donc pas une différence de contenu, et c'est pourquoi la preuve du jeu entier passe par les listings. Les digests de premier niveau, les clés du cache et tout ce que le moteur lit sont inchangés ; l'empreinte de source de `ibuilder-shader` et `ibuilder-shaderbuild` fait partie de chaque digest (`build.rs`), donc un cache écrit par un binaire d'avant ne répond pas à ce binaire : aucun cache n'existe sur l'iPhone entre deux constructions aujourd'hui (il est supprimé après chaque construction), et le mémo des outils, lui, ne dépend pas du code Rust.

### 4.4 Ce qui a changé, réglages et défauts

| changement | où | réglage | défaut |
|---|---|---|---|
| **recherche de sous-chaînes par `memchr::memmem`** dans le repli des échantillons (`fetch::fold`), `lit_then`, `find_lit_iter`, `once`, `sample_matches`, et `Finder` construit une fois pour les `matches` / `replace` de `vs_unit` | `ibuilder-shader` (`finish/rx.rs`, `fetch.rs`, `vsunit.rs`) | aucun | toujours (sorties identiques) |
| **ordre de traduction** : `shader_seen.tsv`, puis `pso_manifest.tsv`, puis le reste (4.6) | `ibuilder-shaderbuild` (`order.rs`, `build.rs`) | `IBUILDER_SHADER_PRIORITY=0` le coupe | **activé** (sans les deux tables dans le profil : ordre d'avant) |
| **cache de traduction gardé entre deux constructions**, paquets zstd, borné (les entrées les moins récemment utilisées partent d'abord), avec le **mémo des outils** et le **split gardé** | `ibuilder-shaderbuild` (`cache.rs`, `toolmemo.rs`, `library.rs`), `ibuilder-pipeline` (`shaderpack.rs`, `shaders.rs`) | `shader_cache_keep=1` ; `shader_cache_gib` (4 quand le cache est gardé, 2 sinon) ; `shader_tool_memo` (par défaut comme `shader_cache_keep`) | **`shader_cache_keep=0`** : le cache et le dossier de travail sont supprimés après la construction, comme avant |
| `libdiff --manifest`, CPU « processus / outils » dans le rapport de `shaderbuild`, `--cache-keep`, `--cache-gib` | `ibuilder-shaderbuild` (bins) | | |

Détail du cache gardé : une entrée du premier niveau est écrite en clair et liée à l'entrée de l'étage comme aujourd'hui (le disque ne coûte rien de plus pendant la construction) ; quand la bibliothèque est composée, `Store::pack_pending` remplace chaque entrée écrite ou touchée par ce build par sa forme paquet `DMSBCAS2` (même en-tête, les octets des fichiers en une seule trame zstd niveau 1 avec somme de contrôle). Un hit sur un paquet est vérifié (la trame est dépaquetée une fois, un paquet abîmé est supprimé et refait), lié dans l'étage, et la bibliothèque dépaquette ses fichiers à l'écriture (`Source::Packed`) : aucune copie claire de 10 Go sur le disque, le disque d'une reconstruction depuis le cache est l'image (11 Go) plus le paquet (1 Go). Un hit touche la date de modification de l'entrée ; `prune_lru` (dans le pipeline) ramène le dossier à `shader_cache_gib` en retirant les plus anciennes, mémo compris. Les entrées claires d'avant se lisent toujours. Le split gardé : à la fin d'une construction terminée avec `shader_cache_keep=1`, `<jeu>.work/` ne garde que `pkg/`, `tables/`, `split.ok`, `resume.json` et un marqueur `kept.split` ; la construction suivante des mêmes entrées (jeu, DLC, version du split, chaîne, tables du profil) ne relit aucun shader et ne se prend pas pour une construction que le système a tuée (pas de demi-vitesse). Les deux réglages atteignent le build par deux cellules du processus (`shaderpack::set_cache_keep`, `set_tool_memo`) : `BuildRequest` est construit à la main par ses appelants.

**Pourquoi le défaut reste `shader_cache_keep=0`** : un cache gardé, ce sont 42 847 petits fichiers sous `Documents` (Ocarina) ; l'app les compte à chaque parcours (« view built in » passait de 173 ms à 2-3 s avec deux jeux construits, 2026-11-19). Le paquet de zstd règle la taille (0,97 Go au lieu de 10,39), pas le nombre de fichiers. Un cache en un seul fichier (journal ajouté en fin, index en mémoire, élagage par réécriture) réglerait les deux, mais la traduction en jeu et le stage 3 partagent le dossier : il faudrait un verrou entre processus ; non fait. En attendant `shader_cache_keep=1` est un réglage à activer pour une session de développement ou pour un utilisateur qui reconstruit.


### 4.5 Où va le temps, les threads, le pont NativeAOT

* **Profil du build (Mac, `sample` sur `shaderbuild`, 6 threads)** : avant, 75 % du temps d'un worker était dans `finish`, dont **`finish::fetch::fold` = 20 521 échantillons sur 67 968 (30 % du temps des workers)** : le repli des échantillons projectifs d'un pixel shader cherche, pour chaque variable, `float _N = …` dans tout le corps du shader (100 Ko et plus) avec `str::find` (recherche deux-sens sans SIMD : `StrSearcher::next_match` = 63 % du CPU Rust à lui seul), et `once()` parcourt le corps entier à chaque appel. Les appels de `lit_then`, `once`, `find_lit_iter`, `sample_matches` passent maintenant par `memchr::memmem` (`rx::find_from`) ; `once` s'arrête à la deuxième occurrence ; `sample_matches` ne cherche plus `dm_bs(` jusqu'à la fin du corps à chaque échantillon ; `vs_unit` fait ses `matches` / `replace` du corps entier (le « motif » est une fonction de dizaines de Ko) avec un `Finder` construit une fois. Après : `fold` = 3 026 échantillons ; sur le sous-ensemble le CPU total baisse de ~35 s (4.2) et le processus Rust seul en prend 33 (19 user + 14 sys ; le rapport d'avant ne séparait pas le processus de ses fils).
* **Ce qui reste côté Rust** (échantillons, après) : `raster_facts` et `screen_varyings` (regex à captures sur tout le texte, ~3 % chacun), `vs_unit` (~7 %), `Store::commit` (~8 %, E/S), `post_rewrites` (~9 %). Rien de plus gros qu'un dixième : pas touché.
* **Sur le Mac le temps est dominé par les processus fils** (le traducteur et SPIRV-Cross sont lancés un par groupe de 4 et un par shader : 43 % du CPU de la machine est du « sys » pendant le build, `syspolicyd` et `fseventsd` en tête des processus, la charge atteint plusieurs centaines quand deux builds tournent). Sur l'iPhone il n'y a pas de processus : les outils sont des appels de fonction dans le processus, donc **les mesures de mur du Mac ne se transposent pas** ; le CPU de la partie Rust, lui, se transpose (le gain de `fold` vaut davantage là-bas, où il n'y a ni lancement de processus ni `dyld` à payer).
* **Threads** : `shader_jobs` vaut `clamp(cœurs, 2, 6)` : 6 sur l'A17 Pro (2 P + 4 E) et sur ce Mac (6 P + 2 E : `sysctl hw.perflevel0.physicalcpu` = 6, `hw.perflevel1.physicalcpu` = 2). Mesuré sur le sous-ensemble de 3 506 shaders (charge 7-13, une exécution chacun, `JOBS=n subset.sh`) :

  | threads | 3 | 4 | 6 | 8 | 12 |
  |---|---|---|---|---|---|
  | mur | 53,4 s | 42,6 s | 32,6 s (puis 34,9) | 31,7 s | 33,3 s |
  | CPU user + sys | 147 s | 151 s | 163 s | 169 s | 170 s |

  Le gain s'arrête à 6-8 sur ce Mac (6 cœurs P) et le CPU monte de 3 % par 2 threads de plus : **le défaut (6) ne change pas**. Sur l'iPhone, les workers tournent en QoS utility (mode Cool), donc d'abord sur les 4 cœurs E, et leur nombre n'est pas mesuré : pas de raison de le changer sans mesure.
* **Le pont NativeAOT est-il sérialisé quelque part ?** Lu dans le code (`shader-bridge/src/ShaderExports.cs`, `Program.cs` de `dmsh_xlate`, les sources Ryujinx copiées) : le seul verrou du pont est `InstallGate` (une fois, à la première traduction) ; la console est redirigée par des `ThreadStatic` ; `SwshXlate.Main` n'a aucun verrou ni état statique modifiable ; le générateur SPIR-V prend deux verrous de l'ordre d'une affectation de pointeur (`SpirvGenerator._poolLock`, autour de `ObjectPool.Allocate` / `Release`). Une trouvaille mineure : `GeneratorPoolCount = 1` (« Increase count when more threads are being used ») : avec 6 appels simultanés, un seul jeu de pools est réutilisé, les 5 autres sont recréés (200 + 200 objets et une liste de 2 000 cases par shader) puis jetés : de l'allocation en plus, pas de contention ; c'est dans les sources du moteur (non modifiables ici) : à passer à 6 dans un patch moteur si le GC pèse sur l'iPhone. **Non mesuré** (pas d'iPhone, et la bibliothèque NativeAOT macOS n'est pas construite ici) : le coût du GC .NET partagé par les 6 threads du processus.
* **SPIRV-Cross / traducteur** : 12 401 appels du traducteur pour 42 847 shaders (groupes de 4 + le deuxième passage entier) et 44 531 appels de SPIRV-Cross : sur le Mac un lancement de processus par appel ; sur l'iPhone ce sont des appels de fonction, sans coût fixe : le groupage (`IBUILDER_XLATE_GROUP`) ne change que la taille des fichiers `job.json`.

### 4.6 L'ordre de traduction (priorité)

`shader_seen.tsv` d'abord, puis les clés du manifeste de préchauffe (`pso_manifest.tsv` : lignes `S`, `C`, `R` (les deux noms de 24 octets au début de la clé de pipeline), `M`), puis le reste ; les pixel shaders qu'un vertex shader apparié attend prennent la classe du meilleur de leurs vertex shaders. Aucune sortie n'en dépend (digests, entrées du cache et bibliothèque, composée par ordre de nom, sont ce qu'ils seraient dans n'importe quel ordre : hachages identiques en 4.3). Mesuré sur le jeu entier (le journal de la construction « après ») : 7 278 shaders de `shader_seen`, 9 794 de plus dans le manifeste, 25 775 pour le reste ; la classe `shader_seen` (avec les pixel shaders appariés qu'elle tire) est **finie après 17 240 shaders (40 %), à 177 s de la traduction (41 % de ses 426 s)**, le manifeste après 24 337 (57 %) à 230 s. Avant, l'ordre était celui des clés : la moitié des shaders vus n'était atteinte qu'à 53 % du build, 90 % à 91 %, tous seulement à la fin (100 %, calculé sur la carte, `shader_seen` et l'ordre des clés). Une construction arrêtée à 40 % des shaders couvre donc tout ce que le titre et le premier parcours demandent, au lieu d'environ 40 % de ce qu'ils demandent. Le journal dit quand chaque classe est finie (`shader order: … are all finished: N of M shaders (x %) at T s`). Sans ces deux tables dans le dossier du profil (cas de l'iPhone aujourd'hui : `scripts/bundle-data.sh` ne livre pas `shader_seen.tsv`, Reprise 2), l'ordre est celui de la carte, comme avant. `IBUILDER_SHADER_PRIORITY=0` le coupe.

### 4.7 Préchauffe à la construction : conception (non implémentée)

Compiler des bibliothèques (`newLibraryWithSource`) ou des pipelines pendant la session de construction est possible (Metal est disponible dans l'app au premier plan), mais ce n'est **pas fait** : le code est dans l'app et dans le moteur (`ios-app/`, `engine-patches/`, hors de mes limites), et les chiffres ne plaident pas pour :

| mesure (Mac, section 1) | valeur | conséquence |
|---|---|---|
| compilation d'une bibliothèque depuis le source | 3,1/s à 1 worker, **5,2/s à 2** (saturé à ~2 compilations simultanées), 973 ms chacune sommées | les 7 278 bibliothèques de `shader_seen` : **24 à 40 min** ; les 42 847 : ~2,3 h |
| pipelines | ~383 ms (bibliothèques déjà compilées) ; 5 166 paires R du manifeste | ~33 min à 2 workers |
| ce que garde le cache Metal du système entre deux sessions | 5 500 à 5 800 bibliothèques (0415, DEVICE-FINDINGS) | compiler « le reste » vide le cache : la limite est à ~5 800, pas à 42 847 |
| `MTLBinaryArchive` (0414, `DM_PSO_ARCHIVE`) | 400 pipelines / 24 Mo au plus | contient des pipelines, pas des bibliothèques |

Conclusion : une préchauffe à la construction **déplace** ~20 à 40 min de compilation du début du jeu vers la fin de la construction (au premier plan, en mode Cool : plus lent sur l'iPhone) sans en retirer ; elle ne vaut que pour les ~5 800 premières bibliothèques (celles que `shader_seen` + l'ordre de 4.6 désignent), avec **exactement** les options de l'hôte (Relaxed, invariance, `optimizationLevel` Size, MSL 4.0 si `vertex_value<`) sinon le cache système ne répond pas. Forme possible : une phase 3b optionnelle de l'app après le stage 3, bornée à 5 000 bibliothèques dans l'ordre de `shader_seen`, annulable ; elle demande la même source et les mêmes options que `g_src_libs` (patch moteur 0007) : à décider avec le propriétaire de l'hôte.

### 4.8 Non vérifié sur l'iPhone

* tout temps de mur : le Mac (processus fils, charge variable) n'est pas l'iPhone ; seuls le CPU de la partie Rust et les comptes de fichiers / d'octets se transposent ;
* la compression zstd du cache gardé (C `libzstd`, déjà liée par `ibuilder-nup`) : compilée pour `aarch64-apple-ios` (voir 4.9), pas exécutée sur l'appareil ; le débit de `pack_pending` (0,7 Gio/s sur le jeu entier, 1,4 Gio/s sur le sous-ensemble, 6 threads du Mac) est à revoir sur les cœurs E ;
* l'effet de `shader_cache_keep=1` sur la durée de `Documents` : un cache gardé ce sont 43 000 petits fichiers (Ocarina), qui ralentissaient les parcours de l'app (« view built in » de 173 ms à 2-3 s, 2026-11-19) : c'est pourquoi **le défaut reste `shader_cache_keep=0`** ; un cache en un seul fichier (format paquet, journal ajouté en fin, index en mémoire) réglerait ce point mais demande un verrou entre le build et la traduction en jeu ;
* le gain du split gardé et du cache chaud sur un iPhone dont l'espace libre est de 22 Go.

### 4.9 Vérifications et reprise

Vérifié (Mac) : `cargo test --release --workspace` : **1 173 passés, 0 échec, 16 ignorés** (1 159 passés avant ce travail ; 14 de plus, tous à nous) ; `scripts/gate-all.sh --no-tests` : **vert** (gate-stubs, gate-manual-pbxproj, gate-abi) ; `scripts/build-ios-ffi.sh` (symboles) : **vert**, 46 symboles `ibuilder_*` exportés, identiques à l'en-tête, pour `aarch64-apple-ios` et `aarch64-apple-ios-sim` (zstd compilé pour les deux) ; `scripts/package-ipa.sh device` + `scripts/verify-ipa.sh` : **20 vérifications passées, 0 échec** (`iBuilderNX-20261129-054944.ipa`, 18 Mo ; `verify-ipa.sh` relancé à la main : 20 / 0). Les nouveaux tests : `cache::tests` (paquet, hit, touch, dommage), `toolmemo::tests` (paquet), `library::tests` (image depuis des paquets = image depuis des entrées claires, même table des digests), `order::tests` et `build::order_tests` (ordre, héritage, jalons), `shader_cache_keep_spec` (`prune_lru`, les deux cellules), `resume_spec` (split gardé).

À faire / décider :
1. **Mesurer sur l'iPhone** : la partie Rust de la construction avec et sans le correctif de `fold` (le CPU gagné ici est de la même nature là-bas, sans lancement de processus), le coût de `pack_pending` sur les cœurs E, une reconstruction avec `shader_cache_keep=1` (22 Go libres sont nécessaires à la première, ~12 Go à la suivante).
2. **Décider du défaut de `shader_cache_keep`** : `0` aujourd'hui (43 000 fichiers sous `Documents`). Si l'utilisateur veut des reconstructions rapides par défaut, le bon pas est un cache en un seul fichier (4.4) ; sinon l'activer par un réglage de l'app (`app_setting`, comme `xlate_optimized`).
3. **Livrer `shader_seen.tsv` et `pso_manifest.tsv` dans le dossier du profil de l'iPhone** (`scripts/bundle-data.sh`, et `PACK_INPUT_TABLES` pour qu'elles entrent dans le paquet : un autre agent) : sans elles l'ordre de 4.6 est celui de la carte.
4. **Patch moteur** : `SpirvGenerator.GeneratorPoolCount = 1` → 6 (ou le nombre de workers) si le GC pèse sur l'iPhone (4.5) ; le pont NativeAOT lui-même n'a rien à changer.
5. **Différer la traduction du reste** (section 2) : ses prérequis sont maintenant là (ordre de 4.6, cache et split gardés) ; la décision reste à prendre.
6. Une préchauffe des bibliothèques à la construction (4.7) : seulement si l'hôte la demande, bornée à ~5 000 bibliothèques.

| porte | résultat |
|---|---|
| `scripts/build-host.sh device` avec la série complète 0401..0545 + 0550 | 0 fuzz et 0 décalage pour chaque patch ; 78/78 objets compilés ; exports 3331 -> 3377, aucun perdu |
| `HOST_TESTS=1` | **69 PASS**, 0 FAIL (68 avant + `pso_tail_workers`) |
| tests PSO avec `DM_PSO_TAIL_THREADS=2 DM_PSO_TAIL_QOS=background DM_PSO_SEEN_FIRST=1` exportés, puis avec `DM_PSO_TAIL_THREADS=1 DM_PSO_TAIL_QOS=utility DM_PSO_SEEN_FIRST=0` (12 tests chacun) | 24/24 ; un `pso_binary_archive` a échoué une fois pendant que le Mac faisait aussi tourner `cargo test`, puis 3 passages réussis |
| `t_pso_tail_workers` | 73 vérifications, 0 échec, sur les deux compilateurs |
| `cargo test --release --workspace` | **1160** réussis (1159 + le test du top-up de `shader_seen.tsv`), 0 échec |
| `scripts/gate-all.sh --no-tests` | GREEN (3 portes) |
| `scripts/package-ipa.sh device` + `scripts/verify-ipa.sh` | IPA construit, 20 contrôles réussis, 0 échec (hôte reconstruit une dernière fois avec le patch final, mêmes chiffres) |
| contenu de l'IPA | `Payload/*.app/dm/games/0400486024DEC000/` : `game.tsv`, `pso_manifest.tsv`, `bench.tsv` et **`shader_seen.tsv` (123 854 o, 7 279 lignes, identique octet pour octet à celui du moteur)** |


## Protocole sur l'iPhone, avec 0545 (à faire : jamais exécuté)

Une session de 15-20 minutes par variante, même parcours (nouvelle partie jusqu'à la forêt Kokiri), même charge de l'iPhone (pas de charge en cours, même niveau de batterie si possible).
Avant chaque session : vérifier que `Documents/shaders/0400486024DEC000/shader_seen.tsv` existe (123 854 o ; l'app l'ajoute au démarrage si le paquet date d'avant) et supprimer
`Documents/games/0400486024DEC000/pso_tail.tsv` (sinon une position gardée d'une autre variante repart de zéro de toute façon, mais d'une même variante elle saute les tâches déjà faites : on ne
comparerait pas la même chose). `Documents/games/0400486024DEC000/pso_user.tsv` : noter sa taille avant et après.

`Documents/games/0400486024DEC000/env.txt`, une ligne `NOM=valeur` par ligne :

| variante | env.txt |
|---|---|
| A (la queue de 0415 et l'ordre d'origine) | `DM_PSO_TAIL_THREADS=1`, `DM_PSO_TAIL_QOS=utility`, `DM_PSO_SEEN_FIRST=0` |
| B (défauts de 0545) | fichier vide, ou sans ces trois lignes |
| C (2 workers, utility) | `DM_PSO_TAIL_THREADS=2`, `DM_PSO_TAIL_QOS=utility` |
| D (défauts sauf l'ordre d'origine) | `DM_PSO_SEEN_FIRST=0` |

Lignes à chercher dans `gameapp.guest.log` (toutes préfixées `pipeline prewarm`) :

* le paquet : `shader pack: Documents/shaders/0400486024DEC000 topped up with its game's tables it lacked: … shader_seen.tsv` (une fois, au premier démarrage avec cette app) ;
* l'ordre (variantes B, C ; absente en A et D) : `pipeline prewarm: shader_seen.tsv first (engine-patches/0545): N of the seed's M tasks have every shader among its K and go first, then X of its shaders no list names, then the seed's other R tasks` ;
  attendu avec les chiffres du Mac : K = 7 278 ; si `(… not in the shader map: left out)` apparaît, la liste ne correspond pas à la carte du paquet ;
* la queue : `pipeline prewarm tail: started in the background, N tasks (L lines), 2 workers at background QoS, … s after the prewarm began` (A : `one worker at utility QoS`, le texte de 0412 ; C : `2 workers at utility QoS`) ;
  puis `pipeline prewarm tail: 2 workers at background QoS (DM_PSO_TAIL_THREADS, DM_PSO_TAIL_QOS: engine-patches/0545); Metal compiles side by side: M (maximumConcurrentCompilationTaskCount)` : **noter M** (0 : l'appareil ne répond pas) ;
* le débit : `pipeline prewarm tail: N of T tasks done, X of Y lines, after S s; S n (x ms each) R n (x ms each) C … M …` toutes les 60 s (temps sommés sur les workers), et à la fin ou à l'arrêt `pipeline prewarm tail: finished …` / `stopped after …` puis
  `pipeline prewarm tail: time per task, summed over its N workers: …` ;
* la reprise (sessions suivantes de la même variante) : `earlier sessions walked the seed list to its line L (pso_tail.tsv): K of the tail's N seed tasks are left out` ;
* ce que la queue dérange : les `[longframe]`, `shader library … is compiled in the background: its draws are skipped meanwhile (N so far)`, `draws skipped for a pipeline in the background: N`, `the device is hot (thermal state T)` / `cool again after S s`, l'état thermique.

Questions que ces sessions tranchent : (1) en background, la queue avance-t-elle encore (tâches par minute en B contre A) ou presque plus (le risque mesuré sur le Mac) ? (2) le service de compilation d'iOS suit-il la QoS du demandeur (les compilations des draws, user-initiated,
sont-elles plus lentes en C qu'en B) ? (3) l'ordre `shader_seen` : à tâches égales, plus de shaders vus chargés et moins de `skipped` dans la forêt Kokiri ? À renvoyer : le journal entier de chaque session, `pso_tail.tsv`, la taille de `pso_user.tsv`, et le ressenti (objets qui apparaissent tard, saccades).

## Reprise

Sorties intermédiaires (non versionnées, dans le worktree de l'époque) : `target/agent/` : `logs/` (journaux des deux chaînes, rapports, `dedup.txt`, `prep-2.log`), `eng-0544/`
(arbre après 0544), `eng-work/` (arbre avec 0545), `eng-rt/` (+ paches/0007, harnais), `xlate-pub/dmsh_xlate` (traducteur Mac depuis 0536), `msl-sample/` (800 sources),
`docs/games/oot.nup` (clone APFS), `docs/cold/shaders/0400486024DEC000/` (tables du paquet ; **l'image de 11,2 Go a été supprimée**, `run-full.sh cold` la refait en ~20 min).
Les outils sont versionnés dans `tools/shaders-ocarina/` (chemins via `IBNX_ROOT`, `IBUILDER_HOST_WORKTREE`, `OOT_NUP`).

1. **Fait (2026-11-29)** : patch 0545 dans `engine-patches/` (en-tête, lignes du manifeste des interrupteurs, `th_value` atomique, `pso_tail_workers` dans la liste `HOST_TESTS` de `scripts/build-host.sh`, s'applique après 0544 et avant 0550 sans fuzz).
2. **Fait (2026-11-29)** : `shader_seen.tsv` livré (`bundle-data.sh`, `PACK_INPUT_TABLES` + test, `CONSUMED` du téléchargement amont). Reste le même fichier dans la liste `extra` de `scripts/build-app.sh` (chemin hérité).
3. ~~Ordre de traduction~~ : **fait** (section 4, `order.rs`, `IBUILDER_SHADER_PRIORITY=0` le coupe).
4. Décider de l'implémentation du différé (section ci-dessus) avec l'utilisateur.
5. Mesures à refaire à charge basse : `run-full.sh` (CPU par phase, empaquetage séparé : `shaderbuild build … --keep-work` sur le `pkg/`), `run-prep.sh 1|2|4` (prepare réel), `qos/mix.sh` et `qos/series.sh`.
6. **Essais sur l'iPhone** : le protocole ci-dessus (variantes A à D). Rien de 0545 n'a tourné sur un appareil.
7. Compatibilité du cache : rien de ce qui est fait ne change les sorties traduites ni les clés (0545 est côté hôte ; `shader_seen.tsv` n'entre ni dans `INPUT_TABLES` ni dans la clé ; l'ordre Rust prévu ne change que l'ordre du travail). La clé du cache de réécriture (`rewrite_key`) hache toutes les `.tsv` du dossier de table du jeu (dérivé, sinon bundle, sinon cache amont), `shader_seen.tsv` du bundle compris : elle change donc pour les jeux qui en ont un, à cette mise à jour de l'app, où l'identifiant du framework (hôte + chaîne, `bundle-data.sh`) change de toute façon avec le nouvel hôte ; ensuite elle est stable. La signature du travail de stage 3 interrompu ne lit que le dossier dérivé : inchangée.
