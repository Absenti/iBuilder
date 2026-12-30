# Mise à jour du moteur sur `seedds/nxnative` et `LNPANDY/NX2Apple` (2026-11-29, nuit)

> **Mise à jour du 2026-11-29 (après la décision de l'utilisateur de mettre le moteur neuf en place)** : la recommandation « pas encore » ci-dessous est celle de la tentative ; les points (2) et (4) sont réglés, la bascule est une variable (`IBUILDER_ENGINE_NEXT=1`) et il reste le portage Rust de la chaîne (1) et l'essai sur iPhone (3). **Les décisions et les mesures sont au §9.**

**Branche de travail de la tentative** : `worktree-agent-a571340209a03bef8`. Rien du moteur livré n'a bougé : `engine-patches/`, `crates/`, `ios-app/` et le build par défaut de
`scripts/build-host.sh` sont ce qu'ils étaient. Tout ce qui est neuf est opt-in : `engine-patches-next/`, `scripts/build-host-next.sh`, `scripts/make-next-base.sh`, et sept variables
optionnelles dans `scripts/build-host.sh` (`HOST_PACHES_DIR`, `HOST_MARKERS_SKIP`, `HOST_OLD_IOS`/`HOST_OLD_SIM`, `HOST_EXPORTS_ALLOW_LOST`, `HOST_TESTS_SKIP`, `HOST_TESTS_EXTRA`) (aucune posée = octet pour octet le build d'aujourd'hui).

## 1. Résumé et recommandation

| | |
|---|---|
| Base cible | `seedds/nxnative` **34a7b06** (2026-11-27, le pin de NX2Apple v1.5.2) + les **41** patchs de `LNPANDY/NX2Apple` e39f6123 (2026-11-28) |
| Base livrée | nxnative a3663659 (2026-11-18) + 54 patchs NX2Apple refaits à la main (`75c7336`) + 7 `paches/engine` du dépôt hôte |
| Hôte | **construit** : `build-host.sh device` 83/83 objets (78 aujourd'hui), 3 532 exports (3 377 pour l'hôte de la série actuelle, reconstruit ici par le build par défaut ; 9 internes disparus, 164 ajoutés), marqueurs et vérifications du script passent |
| Tests du moteur | `HOST_TESTS=1` : 68 lancés, **66 passent** ; les 2 qui échouent (`t_rt_recycle`, `t_pool_chunks`) échouent à l'identique sur NX2Apple v1.5.2 seul. `t_ms_fuse`, `t_memless`, `t_memless_ab`, `t_pso_tail_workers`, `test-romfs-source*.sh`, `test-direct-wp.sh` : OK |
| Patchs | sur 71 `engine-patches/` : **24 gardés** (11 sans conflit, 12 refaits, 1 gardé en sur-ensemble) + **0546** (neuf : corrections trouvées par les tests), **46 abandonnés** (41 déjà en amont, 5 remplacés par NX2Apple), **1 reporté** (0512). Sur 7 `paches/engine` : 4 gardés (3 refaits), 3 abandonnés. Les 6 `paches/0006-0013` du dépôt hôte : tous refaits |
| Chaîne de shaders | `6c53446391cc` (livrée) -> **`ce42b3f44d72`** (pin) ; `e2de2a014976` dans l'en-tête de `main` à 8bb1d07 : 41 commits de la chaîne depuis 033793f0, 57 avec `main` |
| Recommandation | **PAS ENCORE** (celle de la tentative ; l'utilisateur a décidé depuis de mettre le moteur neuf en place, voir §9 : (2) et (4) ci-dessous sont réglés, (1) et (3) restent). Raisons de l'époque : L'hôte se construit et le moteur est rattrapable, mais l'app ne peut pas l'adopter : (1) **toutes** les bibliothèques de shaders, de **tous** les jeux, sont à refaire, et l'étape 3 de l'app (`ibuilder-shader*`, portage Rust de la chaîne à 033793f0) produit des bibliothèques de l'ancienne ABI : il faut la porter aux 41 commits de chaîne ; (2) `__DATA_CONST` de l'hôte passe de 0x10000 à 0x14000 octets et ne tient plus dans le trou de 64 Kio sous `__DATA` (0x80000000) : adresse à décider avec l'assembleur ; (3) rien n'a tourné sur un iPhone ; (4) 4 comportements propres (0512, `DM_NO_BC_GPU`, `DM_NVN_TEX_MIP_*` sous sa forme d'avant, `t_clock_freeze`) sont perdus ou changés (section 4) |

Ordre conseillé pour y aller : (a) décision sur l'adresse de `__DATA_CONST` ; (b) portage Rust de la chaîne (41 commits, `docs/UPSTREAM-PROFILES.md` §« Version coupling » en donne la méthode) ; (c) `bundle-data.sh` sur l'arbre neuf ;
(d) test sur iPhone d'un jeu simple (Grizzy) puis d'un jeu lourd (Ocarina) avant de remplacer `dist/host`. Tant que (b) n'est pas fait, on garde l'hôte d'aujourd'hui.

## 2. Inventaire : comment la base livrée a été faite

Recette retrouvée (`tools/patched_engine.sh`, `tools/fetch_engine.sh`, `out-nx2apple/`, `dist/host/HOST-MANIFEST.txt`) :

1. `out-nx2apple` = clone de NX2Apple, pin `.upstream-ref` = nxnative **a3663659**, série de **54** patchs, `python3 tools/engine.py sync` -> `out-nx2apple/engine` (git, HEAD `75c7336` « generated files ») ;
2. `tools/patched_engine.sh` clone cet arbre (APFS) et y applique `paches/engine/*` (7 : 0103 Joy-Con seul, 0104 Snowdrop PR #843, 0202 low-memory, 0203 nowait/rt-share, 0205 framegen, 0206 low-latency en jeu, 0301 threads du réécrivain), puis régénère `dmsh_chain.h` ; résultat `out-stage/out-engine/engine` (`nvn_mtl.m` 20 792 lignes, 1,6 Go avec les tables de jeux) ;
3. `scripts/build-host.sh` clone ce résultat, applique `engine-patches/0[45]*.patch` dans l'ordre, puis `paches/0006` ; `load/prebuild_loadable.sh` (hôte) compile les objets, applique `paches/0007`, `0008`, `0009` à une copie de `nvn_mtl.m` et `0012`, `0013` à une copie de `DmGamepad.m`, lie, `fix_tlv.py`. Hôte : 78 objets, chaîne `6c53446391cc` (celle de nxnative 033793f0, par `engine-patches/0536`).

L'autre arbre, `target/deps/engine` = `iPorterNX/third_party/NX2Apple/engine` à e9f2af6 (nxnative 94a0944 + 56 commits du fork, `nvn_mtl.m` 18 050 lignes), **n'est la base de rien** ici (c'est la leçon de `ENGINE-LOOKAHEAD.md` §5 : on coupe les patchs contre l'arbre que le build utilise vraiment). La nouvelle base suit la même recette, avec le pin de NX2Apple v1.5.2 : `nvn_mtl.m` y fait **25 882 lignes** (20 792 avant, +24 %).

## 3. Delta amont

### 3.1 `seedds/nxnative`

Depuis a3663659 : **928** commits (hors fusions), **1 103** depuis 94a0944, **262** entre le pin 34a7b06 et `main` (8bb1d07, 2026-11-29). Répartition par mots-clés du sujet (approximative) :

| thème | a3663659..main (928) | 34a7b06..main (262) |
|---|---|---|
| jeux : profils, ports, tables | 351 | 163 |
| services HLE et hôte (audio, hid, friends, fs, svc, loader) | 118 | 13 |
| CI, lint, docs, tests, outils | 81 | 25 |
| chaîne de shaders (traducteur, réécritures, codegen) | 71 | 10 |
| lecteurs d'archives de shaders (packing, shader_split) | 59 | 6 |
| mémoire (pools, résidence, éviction, pression) | 51 | 10 |
| textures, copies, alias, MSAA, formats | 51 | 10 |
| pacing, display link, frame step | 39 | 7 |
| chemin chaud du replay / submit NVN | 22 | 6 |
| GL / Vulkan | 17 | 3 |
| autres | 68 | 9 |

Ce qui compte pour iBuilderNX :

* **Performance CPU du replay NVN** (23-28 nov) : `nvn/replay: cache per-draw state, pipelines, streams, and arg patches` (25346cb0), `nvn/queue: bulk-copy flatten, pool buffers` (6ccaca8e), `eliminate bindless pool and view-cache churn` (7ba14f79), `trim hot-path ARC` (5c841a85), `cache per-draw feedback` (63611f3e), plus a359f9e6 / c1bd080a / e49e4814 / 3a7e53d3 / 5ccb82ad ; fusion de passes (`dc9c2374`, `0adf5bbc`). Gains annoncés par l'amont, **non mesurés ici**. C'est aussi ce qui a réécrit `nvn_mtl.m` sous nos patchs.
* **Mémoire** : d08d7da6 (trim à la pression mémoire, éviction des spares et des textures inactives), 9143b6ff (Ocarina : défauts de page de 6 000-15 600 à 100-400 par 10 s, 14-17 -> 27-30 fps), 3dd1f7a6, da242230, b6336876 (copy-on-write des pools) : déjà portés en 0514-0534 chez nous, désormais natifs.
* **Pipelines et Metal 4** : bases de pipelines mesh Metal 4 (685d2aec, 8ecae8c4), archives `p*.mtl4a` adoptées avant la frame 0 (4add5fbb), écritures d'archive en parallèle (4d62497c), écritures chronométrées différées (f539b2dc).
* **Présentation** : HDR (b78f3da0), file de présentation Metal 4 dédiée opt-in (ebf356dc), filtre de minification, `DM_PICTURE_FIT=fill`, frame step 40 fps en ticks de 1/120 s (Ocarina).
* **Corrections par jeu** : Cyberpunk 2077 (1a54371c), Tears of the Kingdom, Pokémon Legends Z-A (graines de préchauffage), South Park (PR #843), Beach Buggy Racing 2 (file de notifications `friends`), Digimon Time Stranger (MSAA), etc.
* **Chaîne de shaders** : voir 3.3.
* **Tables de jeux** : 293 dossiers de jeux à `main` (`docs/UPSTREAM-PROFILES.md`), 266 dans l'arbre du pin, contre 179 livrés ; `main` ne porte plus `shader_map.tsv` (génération au build, fa07c09f) : l'arbre de base passe de 1,6 Go à 1,2 Go.

### 3.2 `LNPANDY/NX2Apple`

513 commits depuis `3739300` (2026-11-16), dont 7 bumps de pin (94a0944 -> 34a7b06) ; la série passe de **55 à 41** patchs : consolidation (« 19 patchs fragmentés, 60 -> 41 », 1c96212e), 17 patchs sortis (repris par l'amont ou fondus dans d'autres : pilote Joy-Con, zstd des shaders en processus, `host-serve-nsd`…), 3 neufs (0075 triche iOS, 0080 Switch 2 virtuel, 0081 BC -> ASTC GPU). Ce qui nous recouvre :

* **0038** `bc-cpu-decode` consolide maintenant 0038 + **0063 + 0064** (nos `engine-patches/0410` et `0411`) ;
* **0081** GPU BC1-3 -> ASTC 4x4 et BC4-5 en calcul (**nos 0510 et 0511**, mêmes sources communautaires, `DM_NO_BC_ASTC=all|bc1|0`, `DM_TEST_NO_BC`, auto-activé sur GPU sans BC) ;
* **0055** consolide la mémoire iOS, **`DM_NVN_TEX_MIP_SKIP`** (notre 0501, version à 0|1|2 niveaux et avec « durcissement » des textures qui deviennent source de copie GPU, la limite que notre 0501 signalait en rouge), **la génération d'image MetalFX 30 -> 60** (notre `paches/engine/0205` : même `fgmv.metal` à des commentaires près, mêmes `DM_FRAMEGEN*`) et la compilation concurrente de shaders MTL4 ;
* **0020/0040/0041/0050/0053** : l'éditeur de commandes tactiles et l'arrêt hôte côté iOS (notre `paches/0012`, `0013` greffent leurs crochets dessus).

Le dry-run `engine.py bump --dry --to main` de NX2Apple (pin 34a7b06 -> 8bb1d07) : **17 patchs sur 41 s'appliquent, 24 en conflit** (dont 0009 `runtime-profile`, 0038, 0041, 0050, 0051, 0055, 0081 : ceux qui touchent `nvn_mtl.m`, `hle_fs.c`, `hle_audio.c`…). La base proposée reste donc au **pin 34a7b06** (testé par la CI de NX2Apple) ; aller sur `main` demande que NX2Apple fasse d'abord son propre bump.

### 3.3 Chaîne de shaders et ABI

`dmsh_chain.py` hache 72 fichiers (traducteur C#, `dmsh_*.py`, `dmsh_abi.h`, sources Ryujinx…). Commits qui les touchent : **38** entre a3663659 et 033793f0 (déjà pris par notre 0536), **41** entre 033793f0 et le pin, **16** de plus jusqu'à `main` (57 en tout depuis 033793f0). L'ABI hôte-bibliothèque a bougé : `dmsh_abi.h` perd `DMSH_NVN2_STAGE_BANK` (les étages lisent `c[DMSH_PUSH_BANK + b]`), gagne `DMSH_KIND_TEX_QUERY` / `DMSH_KIND_IMG_POOL` / `DMSH_POOL_ROW_WORDS`…

Sur la base neuve, `0536` (qui copiait les fichiers de chaîne d'amont à 033793f0) n'a plus d'objet : l'arbre porte la chaîne d'amont telle quelle, `ce42b3f44d72` (en-tête et `dmsh_chain.py --header` d'accord).

## 4. Ce qu'il est advenu de nos patchs

Tableau complet, patch par patch, avec la raison : `engine-patches-next/PORTING.tsv`. Méthode : un dépôt git minuscule reconstitue l'état livré (arbre NX2Apple + chaque patch, un commit chacun) ; chaque commit est rejoué par `git cherry-pick` (fusion à trois voies) sur la base neuve. Un patch dont le commit amont cité est dans le pin et dont le rejeu est **vide ou ne conflit que dans l'amont** est « déjà en amont » ; un rejeu propre et non vide est gardé ; le reste est refait à la main.

**Abandonnés, déjà en amont (41 + 2 de `paches/engine`)** : tous les patchs à commit amont cité (0401-0409, 0451-0461, 0514-0534 sauf 0532) ont leur commit dans le pin 34a7b06 (vérifié par `git merge-base --is-ancestor`) et un rejeu vide ou en conflit avec l'amont seul : 0401 (puis l'amont a **retiré** la file de rattrapage audren, #3272), 0402-0408, 0409, 0451, 0453, 0454, 0455-0458, 0460, 0461, 0513 (`friends`, repris par l'amont), 0514-0531 (la tranche « sync du 2026-11-23 » : tout), 0533, 0534 ; **0536/0537** (la chaîne et son côté hôte) ; et `paches/engine/0103` (amont 985ea6cf) et `0104` (amont e74c3fa7). Le 0532 est gardé : notre version enveloppe **tous** les `bg_async` dans un pool, l'amont seulement cinq travailleurs.

**Remplacés par NX2Apple (5 + 1)** : 0410, 0411 (-> NX2Apple 0038), 0510, 0511 (-> 0081), 0501 (-> 0055 `DM_NVN_TEX_MIP_SKIP`), `paches/engine/0205` (-> 0055 frame generation).

**Refaits (12 + 3)** : 0412 (ligne d'include), **0415** (reprise de la queue de préchauffage : `dm_gfx_suspend` a été réécrit en amont, `seen_mesh` indexé par tâche), 0503 (`DM_FPS_PAYBACK` à côté du `settle` amont), 0505 (`pool_census` avant le nouveau `mtl_mem_stat`), **0506** (le filet « jusqu'à la fin du pool » sur la nouvelle `bind_vbufs`), 0508 (comptage des dessins perdus sur le chemin de dessin refactoré), 0535 (portée `DmMslCompileOptions` recalée sur `lib_from_map`), **0538** (couches GL/VK sur `sh_library`/`geom_vp`), 0541-0544 (audit memoryless, fusion MSAA, memoryless de profondeur, capture A/B : crochets reposés sur `fam_san`/`fam_tex`, `tex_fast_rid_meta`, `present_now`) ; `paches/engine` 0202, 0203, 0206.

**Sans conflit (11 + 1)** : 0413, 0414, 0462 (un `ser_try_begin` en double retiré : on garde celui de l'amont, plus strict), 0500, 0502, 0504, 0507, 0509, 0539, 0545, 0550 ; `paches/engine/0301`.

**Reporté (1)** : **0512** (réponse à la pression mémoire). L'amont trime maintenant deux fois (d08d7da6, NX2Apple 0055). Il ne reste de nous que le seuil `os_proc_available_memory` (300 / 150 Mo), l'API `mtl_mem_pressure_request` et `DM_MEM_PRESSURE/TRIM/HEADROOM` ; l'app n'en appelle aucun. À décider après mesure sur iPhone.

**Hôte (`paches/0006`-`0013` du dépôt hôte), tous refaits** : 0006 (message d'entitlement d'amont dans la branche `else`), **0007** (le plus lourd : `prog_get` d'amont est devenu `prog_get_ref` avec un masque d'étages ; `prog_fill`, l'état « en attente » et `prog_pend_skip` reconstruits dessus), 0008 (`msl_data` : le dossier `learned` avant `live_artifact` d'amont), 0009, 0012, 0013 (`DmGamepad.m` : `pad_report`, `pad_listen`).

**Perdu ou changé de sens (à savoir)** :
* `DM_NO_BC_GPU=0` (référence tout-CPU de 0510) n'existe plus ; le reste (`DM_NO_BC_ASTC`, `DM_TEST_NO_BC`) existe sous la forme NX2Apple ;
* `DM_NVN_TEX_MIP_SKIP` vaut `0|1|2` niveaux (avant : seuil en pixels, `1` = 512, + `DM_NVN_TEX_MIP_LEVELS`) ; l'app n'y touche pas (grep) ;
* sans 0512 : plus de `mtl_mem_pressure_request/_tick` exportés (aucun appelant) ;
* tests perdus avec leurs patchs : `t_mip_skip_limits`, `t_nobc_order`, `t_bc_astc`, `t_mem_trim`, `t_clock_freeze` ; ceux de l'amont les remplacent (`t_mip_skip`, `t_bc_cpu`, `t_up_order`…) ;
* `docs/env_switches.tsv`, `docs/settings.md`, `dm/games/settings.tsv` : les lignes de nos interrupteurs ne sont pas toutes reportées (ces fichiers ne sont pas dans l'hôte ; à régénérer avec `tools/verify_env_switches.py` de NX2Apple avant tout dépôt de la base) ;
* `0205` : la version d'amont garde les mêmes `DM_FRAMEGEN*` ; pas comparée ligne à ligne la partie 120 Hz / HookLink.

## 5. Tentative : résultats

Construction (`scripts/build-host-next.sh device`, `target/host-work-next`, sortie `target/host-out-next`, sans toucher `dist/host`) :

* **les 24 patchs + 0546 + `paches/0006` s'appliquent, 0 fuzz, 0 décalage** (`patch -p1 --forward`, dans l'ordre des noms) ; `0007`-`0009`, `0012`, `0013` aussi (copies de fichiers de la recette) ;
* chaîne : `dmsh_chain.h` = `dmsh_chain.py --header` = `ce42b3f44d72` ;
* **83/83** objets de l'hôte compilent (78 aujourd'hui : cinq sources neuves d'amont) ;
* édition de liens : échoue d'abord (« custom segments overlap : `__DATA_CONST` 0x7fff0000-0x80004000 / `__DATA` 0x80000000 »). `ShellGlue.m` d'amont inclut `DmRotation.h` : la **copie miroir** de la recette reçoit `-I dm/ios/Sources` (dans `build-host.sh`, uniquement avec `HOST_PACHES_DIR`). Avec `DM_DATA_CONST_ADDR=0x7ffe0000` l'hôte lie : **7 624 856 octets** (7 022 928 pour l'hôte de la série actuelle) ;
* exports (`nm -gU`) : **3 377 -> 3 532** (3 377 = l'hôte de la série actuelle, reconstruit par `scripts/build-host.sh device` sans variable : même résultat qu'avant, « 3 331 -> 3 377, none lost » ; le `dist/host` du dépôt principal, plus ancien, en a 3 361), **9 perdus**, tous internes et sans appelant dans l'app, `load/` ou `contracts/` (`NvShader.fn_d`, `dm_guest_clock_advanced`, `dm_haptics_apple_controller_locality`, `dm_haptics_has_output`, `dm_vi_override_layer`, `pg_commit_ext`, `pg_sub_begin_ext`, et `mtl_mem_pressure_request/_tick` de 0512), **164 ajoutés** ; les 18 symboles que l'app résout sont exportés ; l'ordre `DmMslCompileOptions` < `[MTLCompileOptions new]` de 0007 < `#undef` de 0535 est vérifié sur la copie ;
* **non faits** : `package-ipa.sh device` + `verify-ipa.sh` (il faut le cœur Rust pour iOS : 13 Go de `target` dans le dépôt principal, hors budget disque ici, et sans objet tant que la chaîne Rust n'est pas portée) ; hôte simulateur (`simulator` : non lancé) ; tout essai sur iPhone.

**Tests du moteur** (`HOST_TESTS=1 scripts/build-host-next.sh device`, Mac M1 Pro, sans jeu ; 68 tests lancés, **66 passent, 2 échouent et ne sont pas les nôtres**, 4 sautés) :

| | résultat |
|---|---|
| `host-unit` (217 s), `host-memory`, `cpu-texture` | PASS |
| les 4 tests que nos patchs ont ajoutés, sur l'arbre final | `t_ms_fuse` 314 contrôles, 0 échec (x4 configurations, couche de validation Metal) ; `t_memless` 819 x4 (+ 820), 0 échec ; `t_memless_ab` 58 x4, 0 échec ; `t_pso_tail_workers` 73 x2, 0 échec |
| `t_geometry` (1 929 contrôles), `t_geometry_mesh` (85 + 89) | PASS : ils ne compilaient pas sur la base livrée (`g_mdi_v`), l'amont les a réparés |
| `t_rt_recycle` (ligne 85, « its heap is what the residency set holds »), `t_pool_chunks` (ligne 130) | **FAIL, mais identiques sur l'arbre NX2Apple v1.5.2 seul** (nxnative 34a7b06 + ses 41 patchs, rien de nous : mesuré dans un worktree git jetable) : non causés par nos patchs, laissés en échec |
| `t_pso_pending` | échoue aussi sur l'arbre NX2Apple seul (sa fausse `MTLDevice` n'a pas `supportsBCTextureCompression`, que NX2Apple 0081 lui envoie) ; corrigé dans 0546 (double de test) |
| sautés (`HOST_TESTS_SKIP`) | `mip_skip_limits`, `nobc_order`, `bc_astc`, `mem_trim` : les patchs qui les portaient (0501, 0510, 0511, 0512) ne sont pas dans la série |
| `scripts/test-romfs-source.sh` (0539), `test-romfs-source-nca.sh` (0550), `test-direct-wp.sh` (5 x 500 ms + 10 s, 0 mise à jour perdue) | OK sur l'arbre neuf (`ENGINE_TREE=target/host-work-next/engine` ; `test-romfs-source.sh` code son chemin en dur : ses deux commandes ont été lancées à la main) |
| règle de `bundle-data.sh` (« la chaîne vient de l'hôte ») | vérifiée : sur un `.app` de brouillon avec le nouvel hôte, `shader_chain` = `ce42b3f44d72`, identité de framework `7d9435cf…` (autre que celle d'aujourd'hui), 266 tables de jeux |

Ces tests ont trouvé trois vrais défauts de la refonte, tous corrigés par **0546** (nouveau, `engine-patches-next` seulement) : (1) `dva_rps` / `dva_mps` (0414) remplacent `dev_rps` / `dev_mps` et avaient perdu les gardes de l'amont (descripteur sans fonction de sommet : la couche de validation de Metal avorte) ; (2) la sonde `rop_f16_probe` de l'amont, lancée dans `mtl_init`, passait par l'archive de 0414 et l'ouvrait avant la lecture de l'environnement de la partie (elle compile maintenant sans archive) ; (3) l'écriture d'archive à la mise en arrière-plan est devenue asynchrone dans l'amont (`gfx_archive_worker`) : le test l'attend. Le reste de 0546 ajuste nos tests aux signatures de l'amont (`rh_trim_n`, `present_now`, `spec_fn`).

**Non fait** : `package-ipa.sh device` + `verify-ipa.sh` (le cœur Rust pour iOS : hors budget disque ici, et sans objet tant que la chaîne Rust n'est pas portée) ; hôte simulateur ; tout essai sur iPhone ; `HOST_TESTS` sur l'hôte simulateur.

## 6. Impact sur les caches et ce qu'un utilisateur doit refaire

Le blueprint interdit d'invalider en silence les caches `DMSH_CHAIN`. Avec cette base, **ce n'est pas silencieux, c'est total** :

| quoi | effet |
|---|---|
| bibliothèques de shaders `b-6c53446391cc` de **chaque** jeu | refusées par le nouvel hôte (`chain` du json différent) : **retraduire tout** (à titre d'ordre de grandeur, mesuré pour l'app : Ocarina 42 847 shaders, ~1 005 s de traduction, bibliothèque de 11,2 Go ; la durée suit le nombre de shaders de chaque jeu). Le cache de traduction de 10,4 Go d'Ocarina est supprimé à chaque build : rien n'est réutilisé |
| `learned_shaders/b-<chaîne>` (shaders traduits pendant le jeu) | dossier nommé par la chaîne : perdu, réappris |
| framework de jeu (`FRAMEWORK_ID` = sha256 de l'hôte + chaîne) | change : chaque jeu **construit** doit être réassemblé et signé, même si ses shaders n'avaient pas changé |
| archive de pipelines (`MTLBinaryArchive` de 0414, `pso_user.tsv`) | les fonctions Metal changent : recompilation au premier lancement ; `pso_user.tsv` (clés de contrôle des shaders) devrait rester lisible (non vérifié) |
| étapes 0-2 (extraction, profil, DirectArchive `DMSRC002`) | inchangées dans leur format ; `game.tsv` : voir `docs/UPSTREAM-PROFILES.md` (`tex_copy_staging`, `shader_covers`, `mem_map_limit` lu « activé » sur Switch 2) |
| `bundle-data.sh` | lit déjà la chaîne **dans l'hôte** (piège déjà rencontré) : la chaîne bundlée suivra ; mais il copie aussi les **sources** `dm/host` / `dm/gfx` d'où l'app dérive le jeu de crochets : il faut lui donner (`IBUILDER_ENGINE_DM`) l'arbre neuf **patché**, pas `target/deps/engine` |
| réécrivain Rust (`ibuilder-rewrite`) | `patch_nso.py` : 11 commits entre a3663659 et le pin, dont `0b5fd602` (notre 0409, dont l'en-tête exigeait déjà le même changement côté Rust), `81f8e8ce` (répartition des sauts entre zones de patch) et `65dfeb33` (tables de sauts en lecture seule) qui changent la **sortie** ; son oracle d'octets est à réenregistrer |

L'**obstacle principal est dans l'app, pas dans l'hôte** : `crates/ibuilder-shader`, `ibuilder-shaderbuild`, `ibuilder-shadersplit` suivent la chaîne à 033793f0 (STATE : bibliothèque d'Ocarina identique au bit près à celle du Python d'amont à ce commit). 41 commits de chaîne plus loin, la même app produirait des bibliothèques à l'ancienne ABI, que l'hôte neuf refuserait (id) ou, pire avec l'id forcé, lirait de travers.

## 7. Ce qu'il faut, précisément

*(État au 2026-11-29 après la mise en place : 1 est fait, 4 est fait pour l'hôte et le bundle (l'IPA est refusé tant que la chaîne Rust n'est pas portée), 6 est fait, 2, 3 et 5 restent. §9.6.)*

1. **Décider** l'adresse de `__DATA_CONST` (0x7ffe0000 lie ; l'assembleur et le chargeur doivent le savoir) ou réduire les données de l'hôte de 16 Kio ;
2. **Porter la chaîne Rust** : les 41 commits de `033793f0..34a7b06` touchant les 72 fichiers hachés (liste dans `docs/` à produire par `git log 033793f0..34a7b06 -- <72 fichiers>`), refaire l'identité sha256 contre le Python d'amont sur un jeu complet ; puis 16 commits jusqu'à `main` ;
3. **Recompiler `dmsh_xlate`** (NativeAOT, `shader-bridge/`) depuis les sources Ryujinx de l'arbre neuf ;
4. `bundle-data.sh` / `package-ipa.sh device` sur l'hôte neuf (`GAMEAPP_HOST`-équivalent : `package-ipa.sh` lit `dist/host/` en dur), `verify-ipa.sh` ;
5. **Mesurer sur iPhone** : un jeu simple puis Ocarina ; pression mémoire (0512 reporté), cadence (le replay d'amont est plus rapide, non mesuré), `DM_NVN_MS_FUSE` / `DM_NVN_MEMLESS` refaits (leurs tests Mac passent, voir 5) ;
6. **Écarter ou refaire 0512** selon la mesure ; régénérer les index d'interrupteurs ;
7. **Alternative moins coûteuse** : ne rien porter, rester sur l'hôte livré, et ne reprendre d'amont que des correctifs ciblés (c'est ce que fait la série 0401-0550 depuis le début).

## 8. Reproduire

```bash
scripts/make-next-base.sh                                       # NX2Apple v1.5.2 -> nxnative 34a7b06 + 41 patchs + engine-patches-next/base -> target/engine-sync/base-next (~1,2 Go, réseau)
IBUILDER_ENGINE_NEXT=1 scripts/build-host.sh device             # dist/host-next ; NXPOCKET_ENGINE_BASE=<autre arbre> pour une base déjà faite
IBUILDER_ENGINE_NEXT=1 HOST_TESTS=1 scripts/build-host.sh device    # + les tests du moteur
```

`engine-patches-next/` : `04NN-*.patch` / `05NN-*.patch` (24, mêmes noms, entête d'origine conservé + note de refonte, plus `0546` et `0549`, §9.4), `SHIPPED.sha256` (§9.3), `base/` (4 `paches/engine`), `host/` (6 `paches/0006`-`0013`), `PORTING.tsv` (une ligne par patch d'avant, plus 0546), `COVERAGE.txt` (part des lignes de chaque patch « déjà en amont » retrouvée telle quelle dans la base).
Les patchs sont des diffs git (`patch -p1 --forward`) sur l'arbre « NX2Apple v1.5.2 + base/ ». Aucun n'a tourné sur un iPhone.

## 9. Mise en place (2026-11-29, après la décision de l'utilisateur)

L'utilisateur a décidé de mettre le moteur neuf en place. Ce qui suit est tout ce qui se fait sans le portage Rust de la chaîne (fait par ailleurs, `ce42b3f44d72`) : une fois celui-ci fusionné, la bascule est **une variable**.
Le défaut reste le moteur livré ; `IBUILDER_ENGINE_NEXT=1` fait utiliser le neuf à `scripts/build-host.sh`, `scripts/bundle-data.sh` et `scripts/package-ipa.sh` (`scripts/lib-engine-next.sh`, documenté dans `docs/BUILDING.md`). Sans la variable, rien de ce qui est
ci-dessous ne change un octet de l'hôte livré (mesure au §9.5).

### 9.1 Où est placé `__DATA_CONST` (le contrat réel)

Qui place quoi, vérifié dans les sources :

* **la ligne d'édition de liens** de `load/prebuild_loadable.sh` (legacy, lu seulement) : `-Wl,-segaddr,__DATA_CONST,$DM_DATA_CONST_ADDR -Wl,-segaddr,__DATA,$DM_DATA_ADDR`, défauts `0x7fff0000` et `0x80000000`. `__TEXT` est à 0 ; tout ce qui est entre la fin de `__TEXT` et le plus bas des deux segments est **le trou du jeu** ;
* **`tools/fix_tlv.py`** (recette) ne regarde pas ces adresses : il retranche aux descripteurs TLV la constante que `-segaddr` fait ajouter à `__DATA` (relevée par comparaison avec une édition de liens naturelle ; 36 descripteurs corrigés sur l'hôte neuf, constante `0x7fb30000`, contre 33 et `0x7fb98000`) ;
* **l'assembleur** (`crates/ibuilder-macho`, `Plan::new`) lit les adresses **dans l'hôte** (`HIGH_SEGMENTS`) et ne déplace aucun segment de l'hôte : il agrandit `__TEXT` dans le trou (sections `x0`/`x1` du jeu), puis met un segment rw `__DM<nom>W` par module juste après, dans le même trou ; `__DATA_CONST` / `__DATA` ne bougent qu'en offset de fichier ;
* **le chargeur du moteur** (`dm/host/loader.c`) trouve les pièces du jeu par **nom de section** (`getsectiondata`), pas par adresse. **L'espace d'adresses du invité** (`paches/0006`, `DM_AS_AT`, `hle_svc.c`) est un bloc que l'app réserve au lancement (`sys/vm.rs`), **hors de l'image** : il ne peut pas heurter les segments de l'hôte, dyld réservant l'étendue de l'image d'un seul tenant. Rien d'autre ne lit ces adresses.

Donc la contrainte est interne à l'image : pas de chevauchement entre les segments de l'hôte, et un trou assez grand pour le jeu. Le trou mesure 2 Gio ; le plus gros framework construit à ce jour fait 195 Mo.

**Décision : `__DATA_CONST` à `0x7ffc0000`** (`DM_DATA_CONST_ADDR`, posé par `lib-engine-next.sh` ; `__DATA` reste à `0x80000000`). `__DATA_CONST` fait `0x14000` octets, il finit en `0x7ffd4000` et laisse `0x2c000` octets (176 Kio) sous `__DATA`, soit plus de deux fois sa croissance d'avant (de `0x10000` à `0x14000` en un cycle de mise à jour). Le trou perd 192 Kio sur 2 Gio. `0x7ffe0000` (la tentative) liait aussi, avec 48 Kio de réserve seulement. L'hôte livré garde `0x7fff0000` (octet pour octet).

**Garde-fous, qui échouent si un hôte futur ne tient pas** :

* `build-host.sh`, `check_layout` (les deux modes, après chaque édition de liens, `otool -l`) : `__DATA_CONST` et `__DATA` hauts sur une page de 16 Kio, aucun chevauchement entre segments, trou d'au moins 1 Gio (`HOST_GAP_MIN`), et, quand `__DATA_CONST` est le plus bas, `HOST_DC_MARGIN` d'espace libre jusqu'à `__DATA` (0 pour l'hôte livré, `0x10000` avec l'interrupteur : l'hôte neuf en a `0x2c000`) ;
* `ibuilder-macho` : trois refus nouveaux par leur nom, avec tests : des segments de l'hôte qui se chevauchent (le cas de la première édition de liens de la tentative, `__DATA_CONST` `0x7fff0000` + `0x14000` contre `__DATA`) ; un jeu dont les images inscriptibles `__DM*W` dépassent le début du premier segment haut (le test d'avant ne vérifiait que la croissance de `__TEXT` : un jeu assez gros aurait été posé **par-dessus** `__DATA_CONST`) ; une image assemblée dont des segments se chevaucheraient. Un test assemble la disposition de l'hôte neuf (`0x7ffc0000`, `0x14000`) et vérifie que rien ne bouge ni ne chevauche ;
* mesuré sur les deux vrais hôtes : `ibuilder-assemble --synthetic` assemble l'hôte livré et l'hôte neuf, `dyld_info -validate_only` valide les deux, les segments sortent `__TEXT` `0x4d4000`, `__DM*W`, `__DATA_CONST` `0x7ffc0000`, `__DATA` `0x80000000`, `__LINKEDIT` après.

### 9.2 `bundle-data.sh` sur l'arbre neuf

Avec `IBUILDER_ENGINE_NEXT=1`, les tables des jeux, les sources de l'hôte (`dm/host`, `dm/gfx`, `dm/gfx/nvn`, `dm/gfx/vk`), `dm/games/settings.tsv` et l'identité de chaîne viennent de **l'arbre patché que le build de l'hôte a laissé** (`target/host-work-next/engine` : base + `engine-patches-next/` + `paches/0006`), pas de `target/deps/engine` ; `IBUILDER_ENGINE_NEXT_DM` en désigne un autre. L'arbre absent arrête le script en nommant la commande à lancer. La chaîne reste lue dans les chaînes de l'hôte (piège déjà rencontré) et le script vérifie qu'elle est celle de l'en-tête de l'arbre : un hôte et un arbre qui ne sont pas le même build sont refusés.

Rien de ce que le bundle livre aujourd'hui n'est perdu : `shader_seen.tsv` et tous les types de tables par jeu (`game.tsv`, `bf_want`, `dual_want`, `geo_mesh`, `shader_facts_manual`, `pso_manifest`, `shader_seen`, `bench`) sont copiés comme avant, les tables de `app/game-tables/` priment comme avant, et **un tableau par type** (arbre livré / arbre neuf / bundle) est imprimé. Mesuré : 266 jeux (179 aujourd'hui). Ce que l'arbre livré avait et que le neuf n'a pas **est repris de l'arbre livré** (liste imprimée) : `dual_want.tsv` de 8 jeux (l'amont l'a remplacé par une règle générale, `main0_u` dans `dmsh_entry.py` : le portage de la chaîne le sait peut-être inutile, le fichier est inoffensif pour l'hôte), `shader_facts_manual.tsv` de 3 jeux et `geo_mesh.tsv` de 1 jeu qui n'existent que dans l'arbre `target/deps/engine`. Les 56 lignes de `settings.tsv` de l'arbre neuf contiennent toutes celles du livré (45). `HyperBuild.plist` porte en plus `engine` et `rust_shader_chain`.

### 9.3 Un seul interrupteur, et la série neuve

`scripts/lib-engine-next.sh` (source de `build-host.sh`, `bundle-data.sh`, `package-ipa.sh`) pose, avec la variable, la base neuve, `engine-patches-next/`, `engine-patches-next/host`, la chaîne attendue, les dossiers de travail et de sortie **séparés** (`target/host-work-next`, `dist/host-next` : `dist/host` n'est jamais écrit), l'adresse de `__DATA_CONST` et les listes de ce qui est permis de perdre (avec la raison de chaque entrée dans le fichier). `scripts/build-host-next.sh` n'est plus qu'un appel de `build-host.sh` avec la variable. `package-ipa.sh` copie l'hôte de `dist/host-next`, passe l'arbre neuf à `bundle-data.sh` et au calcul de l'identité.

**La série neuve contient tout ce qui a été livré depuis la tentative** : la tentative a été coupée sur `engine-patches/` tel qu'il est (aucun patch livré depuis : le dernier changement, 0545, du 2026-11-29 03:27, précède la coupe de 06:42). Vérifié, sur les lignes ajoutées de chaque patch livré retrouvées dans son jumeau : **0545** identique (337/337), **0542** 610/612 et **0543** 540/545 (les seules lignes absentes sont celles que la refonte a dû changer : `tex_mip_skipped` remplacé par `tex_mip_skip_for`, le crochet de `tex_fast_rid` déplacé dans `tex_fast_rid_meta`), 0544 219/220, 0541 45/50 (crochets reposés sur `fam_san` / `fam_tex`).

Pour que ça reste vrai : `engine-patches-next/SHIPPED.sha256` garde le sha256 de chacun des 71 patchs livrés au moment de la coupe, et `scripts/check-next-series.sh` (lancé par le build avec l'interrupteur) **arrête le build** si un patch livré a changé, ou s'il en est venu un (0547...) que la série neuve n'a pas, et vérifie que `PORTING.tsv` a une ligne par patch et que les lignes et les fichiers s'accordent. Le patch **0547** que quelqu'un ajoute à `engine-patches/` est donc refusé par nom jusqu'à ce qu'il soit recoupé dans `engine-patches-next/` (ou noté « DROPPED » dans `PORTING.tsv`) et `scripts/check-next-series.sh --record` lancé ; le numéro est réservé dans `PORTING.tsv` (ligne `0547-*`, `RESERVED`) et **rien de neuf ne l'utilise**. Essayé : un patch factice 0547 et un 0545 modifié sont refusés, la série d'aujourd'hui passe.

**Patchs livrés qui ne sont pas dans la série neuve, et pourquoi** (le détail, avec la raison patch par patch : `engine-patches-next/PORTING.tsv`) : 46 abandonnés (41 déjà en amont, 5 remplacés par NX2Apple : 0410 et 0411 par 0038, 0510 et 0511 par 0081, 0501 par 0055), 0536/0537 (la chaîne d'amont est celle de l'arbre), 0512 **réduit** à son seuil (0549, §9.4) ; côté `paches/engine` : 0103 et 0104 (amont), 0205 (remplacé par NX2Apple 0055). Dans la série neuve et pas dans la livrée : **0546** (garde-fous et corrections de tests) et **0549** (le seuil de mémoire).

### 9.4 Les quatre comportements, décidés avec les preuves

Méthode : recherche des appelants et des clés dans `crates/`, `ios-app/`, `app/`, `contracts/` ; puis, en plus, **un contrôle automatique** dans `build-host.sh` (`HOST_ENV_CHECK`, actif avec l'interrupteur) : chaque nom `DM_*` que l'app pose (71 relevés) et que l'hôte livré lit doit être lu par le neuf. Résultat : 57 lus par les deux, **aucun perdu**, sauf `DM_NVN_MFX_DIRECT` examiné ci-dessous.

* **0512 (seuil de pression mémoire + API)** : aucun appel de `mtl_mem_pressure_request`, aucune pose de `DM_MEM_PRESSURE` / `DM_MEM_TRIM` / `DM_MEM_HEADROOM` dans l'app, le Rust ou `ios-app`. L'amont fait déjà deux fois mieux que le corps de 0512 (source système -> `mem_trim` au début de la soumission suivante : ressorts, textures inactives, scratch de géométrie, blocs de staging ; `dm_gfx_memtrim` pour un appel de l'app). Ce qu'il n'a **pas** : le **seuil sur `os_proc_available_memory()`** (iOS arrête l'app sans événement de pression avant) qui, lui, est **actif par défaut aujourd'hui** sur le moteur livré. Perdre ce filet en silence aurait changé le comportement sous jetsam : **re-ajouté, réduit, en `0549`** (une cinquantaine de lignes, sur le trim d'amont : 300 Mo -> tier 1, 150 Mo -> tier 2, tous les 30 frames, redemandé après 300 frames sauf hausse de tier, oublié au-dessus de 600 Mo, même interrupteur de niveau `DM_NVN_MEM_PRESSURE`, `DM_MEM_PRESSURE=0` l'éteint, `DM_MEM_HEADROOM=<Mo>` le simule sur Mac). Il ne touche pas `g_rh_pressure`. Test neuf `t_mem_headroom` : 18 contrôles x 3 modes. Pas essayé sur iPhone. Non repris : le corps du trim de 0512, `mtl_mem_pressure_request` exporté (aucun appelant ; équivalent amont `dm_gfx_memtrim`), `DM_MEM_TRIM`.
* **`DM_NO_BC_GPU`** : posé nulle part dans l'app ni le Rust (diagnostic de 0510 : tout-CPU). Pas ré-ajouté ; le plus proche en amont est `DM_NO_BC_ASTC=0`. À noter : l'app pose `DM_PROF_TEX_BC_CPU=1` sur un GPU sans BC (`ibuilder-pipeline` `boot.rs`) ; le moteur neuf lit la clé de profil mais **choisit le chemin sans BC d'après l'appareil** (`no_bc()` : `!supportsBCTextureCompression`, NX2Apple 0081 : BC1-3 en ASTC, BC4-5 en calcul) : la ligne devient inerte et sans danger, rien à mapper.
* **`DM_NVN_TEX_MIP_*` (ancienne forme)** : l'app n'y touche pas ; `HYPER_EXP_SMART_MIP_DROP_8GB` reste « à câbler » (`hc-flags`, aucun `engine_env`). Rien à mapper maintenant, et **`crates/hc-flags` n'a pas été modifié** : le correspondant neuf est `DM_NVN_TEX_MIP_SKIP=1` (un niveau), qui n'a pas le sens du livré (`1` = seuil de 512 px) ; l'`engine_env` d'`hc-flags` ne dépend pas du moteur, câbler le drapeau tant que le défaut est le livré changerait le comportement de l'un des deux. À câbler au moment de la bascule du défaut.
* **`t_clock_freeze`** : test seulement. Son en-tête dit que c'est le contrôle de `t_sync_wait` d'amont (8d888054) fait pour lier `hle_os.c` seul ; `t_sync_wait` du moteur neuf couvre les raisons 2, 3, 4 et leur composition avec 1 (lignes 292-312) et fait partie du `make run` de `host-unit`. Pas repris.
* **`DM_NVN_MFX_DIRECT`** (trouvé par le contrôle automatique) : posé par l'app avec `HYPER_EXP_METALFX_UPSCALER`, **absent des chaînes de l'hôte neuf**. Cause : il ne règle que le chemin « l'upscaler du jeu dessiné par MetalFX » (`up_mfx_encode`), compilé derrière `DM_GAME_UPSCALER_N`, qui vaut **0** dans l'en-tête de profil synthétique contre lequel l'hôte générique est compilé (`host-gen/inc/game_profile.h`, 0 dans l'hôte livré aussi) : le chemin est mort dans les deux hôtes, le livré en garde seulement la chaîne. Le chemin vivant du drapeau, `DM_PRESENT_UPSCALE=metalfx`, est lu par le neuf. Permis par nom dans `lib-engine-next.sh`, avec cette raison. (Le test de `hc-flags` dit déjà que `DM_NVN_MFX_DIRECT` seul est inerte.)

Tests perdus avec leurs patchs : `t_mip_skip_limits`, `t_nobc_order`, `t_bc_astc`, `t_mem_trim` (sautés par `HOST_TESTS_SKIP`, remplacés par ceux d'amont : `t_mip_skip`, `t_bc_cpu`, `t_astc_hw`, `t_bc2astc_gpu`, et `t_mem_headroom` pour le seuil).

**`t_rt_recycle` et `t_pool_chunks`** échouaient sur NX2Apple v1.5.2 seul ; ce sont des **tests périmés par un changement voulu de l'amont**, pas des défauts du code : (1) `res_add_at` met maintenant dans le jeu résidentiel la texture placée **et** son tas (« l'échantillonnage par les vues d'une texture placée demande aussi le descripteur parent ») : le test affirmait « le tas, pas la texture » ; (2) une ID nouvellement lue entre dans une table par **copy-on-write** (`pool_snap_set` : « ne jamais muter un tampon qu'une soumission en vol peut lire ») : le test affirmait l'écriture sur place. Corrigés dans `0546` (le code n'est pas touché).

### 9.5 Contrôles, interrupteur posé et non posé

**Interrupteur posé** (`IBUILDER_ENGINE_NEXT=1`, M1 Pro, 2026-11-29) :

| contrôle | résultat |
|---|---|
| `build-host.sh device` | **83/83** objets, 57 s ; chaîne `ce42b3f44d72` (en-tête = régénérée = attendue) ; disposition : `__TEXT` finit en `0x4bc000`, trou de `0x7fb04000` octets, `__DATA_CONST` `0x7ffc0000`-`0x7ffd4000`, `0x2c000` d'espace sous `__DATA` ; exports 3 377 -> **3 532**, aucun perdu (les 9 internes permis, par nom) ; les 18 symboles que l'app résout (`host_symbol`, shim, `load/`) exportés ; marqueurs, chaîne, ordre 0007 < 0535 : passent ; textes de refus d'une bibliothèque d'une autre chaîne dans le dylib ; 71 noms `DM_*` posés par l'app : 57 lus par les deux hôtes, aucun perdu (`DM_NVN_MFX_DIRECT` permis, §9.4) ; 7 625 032 octets |
| `build-host.sh simulator` | 78 objets + les 5 sources réservées à l'appareil remplacées par la recette comme avant ; disposition : `__DATA_CONST` `0x7ffc0000`-`0x7ffcc000` (`0xc000`), `0x34000` d'espace ; exports 2 932 -> 3 046, aucun perdu (trois bouche-trous du simulateur permis) ; 16 symboles de l'app exportés |
| `HOST_TESTS=1` | **70 passent, 0 échec**, 4 sautés (`mip_skip_limits`, `nobc_order`, `bc_astc`, `mem_trim` : leurs patchs ne sont pas dans la série), 2348 s. Les 68 de la tentative (dont `t_rt_recycle` et `t_pool_chunks`, maintenant verts) plus `t_mem_headroom` (0549) et `t_chain_refuse` (0546) ; `t_ms_fuse`, `t_memless`, `t_memless_ab`, `t_pso_tail_workers` passent. Non relancés (aucun fichier touché) : `test-romfs-source*.sh`, `test-direct-wp.sh` |
| `ibuilder-macho` | `cargo test -p ibuilder-macho` : 40 tests (trois neufs), clippy propre ; `ibuilder-assemble --synthetic` assemble l'hôte livré **et** l'hôte neuf, `dyld_info -validate_only` les valide |
| `bundle-data.sh` | 266 jeux, tous les types de tables, `shader_seen.tsv` 11, chaîne `ce42b3f44d72` lue dans l'hôte et accordée à l'en-tête de l'arbre (§9.2) |
| `package-ipa.sh device` | **refuse** l'hôte neuf avec la chaîne Rust d'aujourd'hui, en nommant les deux chaînes ; avec `IBUILDER_NEXT_OLD_RUST_CHAIN_OK=1` : IPA fait (cœur Rust construit ici pour l'appareil, shim et pont de shaders repris du dépôt principal), signé (`ldid`, entitlement de mémoire accrue dans la signature), **`verify-ipa.sh` : 20 passent, 0 échec** ; l'IPA porte l'hôte neuf (validé par `dyld_info`), 266 tables, `HyperBuild.plist` avec `shader_chain` `ce42b3f44d72`, `engine` et `rust_shader_chain` `6c53446391cc` |
| bibliothèque d'une **ancienne** chaîne | **refusée par son nom, sans plantage** : `t_chain_refuse` (7 contrôles) lance le vrai code de l'hôte : `[RED] shader old-vs has translation chain version 6c53446391cc, but this host expects ce42b3f44d72` (`shader_load` rend nil, le dessin est abandonné) et `[RED] shader library <dossier>/b-ce42b3f44d72 (a folder or a .img file) does not exist: translation chain version ce42b3f44d72 of this source tree has not been built yet` (`shmap_read`) ; le dossier de l'ancienne chaîne n'est pas lu. Les deux textes sont dans le dylib de l'IPA, et côté app `set_shader_pack` dit déjà « [RED] ... carries chain X, this app's host is Y: the host will refuse it ». **Mais** voir le danger du §9.6-1 : le refus ne joue que si l'étape 3 Rust estampille sa propre chaîne |

**Interrupteur non posé** : `build-host.sh device` donne **le même hôte que les scripts d'avant** : trois constructions du script modifié et deux du script d'origine (`git show HEAD`, même dossier de travail pour que les chemins du débogage soient les mêmes, `SOURCE_DATE_EPOCH` fixé : sans lui l'engine met l'heure dans l'hôte, et le rangement de ses chaînes déplace des adresses) : **octet pour octet, aux seuls `LC_UUID`, signature ad hoc et dates des fichiers objet de la table de débogage près**, pour quatre des cinq (la cinquième, une construction du script modifié, a un autre ordre de stubs dans l'édition de liens, avec les mêmes entrées, tailles et chaînes : une variation de l'éditeur de liens, pas du script, dont les quatre autres sont identiques entre elles, d'origine comprise) ; 3 377 exports, 78 objets, même disposition (`__DATA_CONST` `0x7fff0000`, aucune marge exigée). Le sha256 du `dist/host` du dépôt principal (`HOST-MANIFEST.txt` du 2026-11-27) n'est pas comparable : il date d'avant 0541-0545. `bundle-data.sh` sans variable : même bundle (181 tables, plist identique à l'horodatage près).

### 9.6 Ce qui reste avant de basculer le défaut

1. **Le portage Rust de la chaîne** à `ce42b3f44d72` (en cours, autre agent), **puis** changer `scripts/rust-shader-chain.txt` (`6c53446391cc` -> `ce42b3f44d72`) : c'est ce qui lève le refus de `package-ipa.sh`. **Danger découvert** : l'étape 3 Rust nomme ses bibliothèques `b-<chaîne>.img` et écrit `"chain"` dans chaque json avec la chaîne **qu'on lui donne** (celle de l'hôte, lue par `bundle-data.sh` dans `HyperBuild.plist`) ; avec l'hôte neuf et l'ancienne chaîne Rust, elle fabriquerait des bibliothèques à l'ancienne ABI **portant le nom et l'id du nouvel hôte**, que celui-ci accepterait et lirait de travers au lieu de les refuser. `package-ipa.sh` refuse donc cet assemblage par défaut (`IBUILDER_NEXT_OLD_RUST_CHAIN_OK=1` pour un IPA de vérification, qui n'est pas à installer pour construire des jeux). Le portage devrait en plus estampiller **sa** chaîne (pas celle de la config) ou refuser une chaîne différente de la sienne ;
2. recouper dans `engine-patches-next/` tout patch livré depuis (0547) ; `check-next-series.sh` le refusera tant que ce n'est pas fait ;
3. **recompiler `dmsh_xlate`** (`shader-bridge/`) depuis les sources Ryujinx de l'arbre neuf ; réenregistrer l'oracle d'octets de `patch_nso.py` (11 commits, §6) ;
4. **essai sur iPhone** : un jeu simple (Grizzy) puis Ocarina ; le seuil mémoire (0549), la cadence, `DM_NVN_MS_FUSE` / `DM_NVN_MEMLESS`, l'hôte simulateur (non lancé ici) ;
5. basculer : `scripts/rust-shader-chain.txt`, le défaut de `IBUILDER_ENGINE_NEXT` dans `lib-engine-next.sh` (`:-0` -> `:-1`), `dist/host-next` devenant `dist/host`, `app/inputs.tsv`.

## 10. Rebase sur NX2Apple `main` (2026-12-10)

Base : `LNPANDY/NX2Apple` `3eaf86bcc8d63cde906347724abfc11e9414153a` (`main`), moteur `seedds/nxnative` `12809b7d0fa1`, chaîne de shaders **`1c374d88f11f`** (avant : `e64ecbbc`, `100a5f2f`). `make-next-base.sh` reproduit la base à l'identique (comparée au dépôt de rebase : aucune différence).

**Série** : les 74 patchs de `engine-patches-next/` (base, racine, `host/`) recoupés commit par commit, chacun avec une ligne `# RE-BASED 2026-12-10` qui dit ce qui a été résolu à la main. Réduits parce que l'amont a la même chose : `0587` (LAN/LDN par le `LocalCommunicationId` de `control.nacp` : −660 lignes), `0586` (réserve et éviction des paquets : −206 lignes). Résolutions notables : `hle_vk.m` (compilation SPIR-V à l'exécution de l'amont, `module_fn`, `spec_fn` avec la bibliothèque), `nvn_ndve.inc` (plusieurs modèles NDVE), clés de pipeline de calcul avec `FN_OFF_SPARSE`, `DmGamepad.m` (une seule disposition tactile + Tap, `applyOpacity`, `pad_map` avec GL/GR).

**Nouveaux** :
- `0597` : tests seulement (`t_pso_warm` : clés avec `FN_OFF_SPARSE` ; `t_vk_msl_src` : `spec_fn(nil, …)` ; `t_oodle`, nouveau test de l'amont : bouche-trous des appels de chargement de `0557`).
- `load/0211` : l'hôte iOS compile les sources C++ et `dm/third_party/spirv-cross` (`libspirv-cross-<plateforme>.a`, lié avec `-lc++`) : sans lui, `vk_spirv_translate` et `vk_spirv_free` devenaient des bouche-trous `return 0`. Et `front_pad.m` définit `dm_pad_layout*` sur `dm_pad_tap*` (l'amont n'a plus de 2D/3D) : sans lui, le menu « Controller layout » de la roue était vide ; l'éditeur tactile cache son choix 2D/3D.

**Contrôles** (M1 Pro) : `build-host-next.sh device` **94/94** objets, chaîne `1c374d88f11f`, exports 3 331 -> 3 945 (aucun perdu hors liste permise), 21 symboles de l'app exportés, 134 noms `DM_*` de l'app : aucun perdu ; bouche-trous 12 -> **7**, les mêmes 7 que l'hôte neuf précédent. Tests ciblés (pas toute la suite) : `gfx` `pso_warm`, `pso_prewarm`, `pkg_evict`, `shmap_warm`, `vk_spirv`, `vk_msl_src`, `vk_compute`, `pso_skip_safe`, `sparse_pool_cache`, `pso_warm_stall`, `pso_pending` ; hôte `t_ldn` (149), `t_lan_discovery` (54), `t_oodle`, `t_pad_hid` (186), `t_switch2` (178), `t_hid` (810), `t_haptics` : **tous passent**.

**Pour l'utilisateur** : nouvelle chaîne, donc **chaque jeu est à reconstruire** (les sauvegardes restent). Le portage Rust de la chaîne (étape 3) doit suivre (`scripts/rust-shader-chain.txt`), comme au §9.6-1.

## 11. Rebase sur NX2Apple `main` `ee669d76` / `nxnative` `fdbc3d0d` (2026-12-13)

Base : `LNPANDY/NX2Apple` `ee669d76d012880d39549927ffc80b41fd2d5406` (`main`), moteur `seedds/nxnative` `fdbc3d0d49537524a6e18fb760927bca8e132545`, chaîne de shaders **`297be8ad2fb8`** (avant : `3eaf86bc`, `12809b7d0fa1`, chaîne `1c374d88f11f`).

**Série** : les 4 patchs `base/`, les 86 patchs racine (`0412`–`0637`) et les 7 patchs `host/` (`0006`–`0014`) ont été rebasés à trois voies et exportés avec 0 fuzz / 0 offset. Résolutions notables : `nvn_mtl.m` (`sbq_trim` dans `0202`, `compile_only` dans `0412`/`0415`/`0558`/`0585`, `g_seg_work` dans `0542`/`0553`, `res_budget_pressure` dans `0613`, `cs_ro_publish` dans `host/0007`), et `t_pso_warm.m` (`0583`/`0597` : `warm_prepare` à 3 arguments).

**Nouveau (`load/0213`)** : `engine-patches-next/load/0213-nx2apple-fdbc3d0-arm32-bridges.patch` génère `arm32_bridges_gen.h` via `dm/tools/gen_arm32_bridges.py` avant la compilation de l'hôte iOS (`hle_arm32.c`).

**Chaîne Rust (étape 3)** : portée à `297be8ad2fb8` (`crates/ibuilder-shader/src/templates.rs` régénéré : `TG_FENCE` avec `mem_device | mem_threadgroup` et boucle HMMA déroulée ; `storage_subword_msl` ajouté dans `steps.rs` et câblé dans `post.rs`, `difftest.rs`, `finish/geometry.rs` ; `CHAIN` et `scripts/rust-shader-chain.txt` mis à `297be8ad2fb8`). SPIRV-Cross inchangé (`65302cea117c41f7`).

**Contrôles** : `build-host-next.sh device` **97/97** objets, exports 3 331 -> 4 020 (aucun perdu hors liste permise), 21/21 symboles app, 155 `DM_*` vérifiés ; `build-host-next.sh simulator` 92/97 objets (5 sources appareil), exports 2 932 -> 3 365 (aucun perdu hors liste permise, `_mtl_pool_add` ajouté à `HOST_EXPORTS_ALLOW_LOST`), 19/19 symboles app. `cargo test` vert sur `ibuilder-shader`, `ibuilder-profile`, `hc-flags`, `ibuilder-shaderbuild`, `ibuilder-pipeline`.

## 12. Rebase sur NX2Apple `main` `65e00769` / `nxnative` `c0c465fa` (2026-12-13 au 15, livré en 0.2.3)

Base : `LNPANDY/NX2Apple` `65e0076938f5d1f239f344e92358006cf0cad0b7` (`main`), moteur `seedds/nxnative` `c0c465fae981cc9b35f61e4042525d8ab8767568`, chaîne de shaders **`802d58183c87`** (avant : `297be8ad2fb8`, jamais publiée ; la 0.2.2 livrait `1c374d88f11f`).

**Nouveaux patchs** (`engine-patches-next/PORTING.tsv` a le détail) : `0644` (netteté des textures et tramage, sur option), `0645` (corrections de relecture), `0646` et `0647` (couches OpenGL et Vulkan : archives de pipelines gardées d'un lancement à l'autre, bibliothèques AIR précompilées), `0648` (archive de pipelines NVN découpée par type), `0649` (jeux 32 bits : chargements NEON par structures), `0650` et `0651` (tables de jeux ; SDK antérieur à 1.0, Mario Kart 8 Deluxe 1.0.0), `load/0214` (textes de l'overlay dans la langue de l'app).

**Chaîne Rust (étape 3)** : portée à `802d58183c87` (`scripts/rust-shader-chain.txt`) ; `SPLIT_REV` 9, avec les nouveaux formats d'archives de shaders de l'amont.

**Contrôles** : l'hôte iOS et celui du simulateur ne perdent aucun export (4 047 et 3 376). Les tests du dépôt passent ; pas d'essai sur un iPhone avec l'IPA publiée.

**Pour l'utilisateur** : nouvelle chaîne, donc **chaque jeu construit avec la 0.2.2 est à reconstruire** (les sauvegardes restent).

## 13. Rebase sur NX2Apple `v1.5.5` `c2a619b3` / `nxnative` `4a226034` (2026-12-18, local, pas encore livré)

Base : `LNPANDY/NX2Apple` `c2a619b3b56dee88531f14936442a29f1d8e1acd` (`main`, v1.5.5), moteur `seedds/nxnative` `4a226034aec17df6577aa6a1b7dd2e41eddb97aa` (le pin de NX2Apple, sans bump), chaîne de shaders **`52ce8b6964cb`** (avant : `802d58183c87`).

**Pourquoi pas `nxnative` `main`** *(décision historique de la §13, remplacée par la §14 ci-dessous)* : un essai sur `9f59267e` (2026-12-18, 167 commits après le pin) casse 26 des 44 patchs de NX2Apple (`engine.py bump` puis un rebase avec l'historique complet : `hle_nvn.c`, `nvn_mtl.m`, teardown iOS, `settings.tsv`, `pack_app.py`...). Recouper la série de NX2Apple ferait de nous un second fork ; à cette étape on attendait que NX2Apple suive l'amont (`make-next-base.sh` prenait alors le pin de NX2Apple par défaut). La §14 a finalement versionné ce recoupement dans `engine-patches-next/fork/` et basculé `make-next-base.sh` sur `9f59267e` par défaut.

**Méthode** : comme au §12 (un dépôt jetable : ancienne base, puis un commit par patch, puis `git rebase --onto` la nouvelle base, `.patch` régénérés depuis les commits). Les 103 patchs passent (4 `base/`, 92 de la racine, 7 `host/`), aucun n'est abandonné. 7 conflits résolus à la main, notés dans `PORTING.tsv` (« v1.5.5 ») et dans l'en-tête `# RE-BASED 2026-12-18` de chaque patch : `base/0203`, `0412` (l'ordre `warm_order` de l'amont s'applique à la tête seulement ; le dernier appel à 2 arguments de `t_pso_warm.m` corrigé), `0415`, `0539`, `0558`, `0591`, `host/0007`. Les `.patch` régénérés, appliqués dans l'ordre sur la base neuve, redonnent exactement l'arbre du rebase.

**Chaîne Rust (étape 3)** : portée à `52ce8b6964cb` ; `SPLIT_REV` 10 (cible NVN2 lue dans `sdk`/`subsdk*`, Retro NVN2, packs Yacht Club `.pak.yc`, forge v2, ttdat, saber, trinity). `dmsh_xlate` reconstruit depuis l'arbre neuf (`scripts/build-shader-bridge.sh both`). Non porté : une bibliothèque RT par empreinte RTCore (le Rust ne construit pas encore la bibliothèque RT) et `--sibling-roms`.

**Interrupteurs** : aucun `DM_*` réglé par l'app n'a disparu (126 noms vérifiés dans la base et dans nos patchs) ; `engine_reads.tsv` mis à jour. À noter : `DM_NVN_BARRIER` vaut maintenant `game` par défaut ; Metal 4 reste à l'option sur iOS.

**Contrôles** : hôtes iOS (4 049 → 4 061 exports, aucun perdu) et simulateur (aucun perdu hors `_mtl_cs_ro_mask`, bouche-trou du simulateur que l'amont n'appelle plus, ajouté à `HOST_EXPORTS_ALLOW_LOST`), 163 interrupteurs de l'app, `gate-host-surface` (51 symboles), tests ciblés du moteur et du Rust. Pas d'IPA, pas d'essai sur un iPhone.

**Pour l'utilisateur** : nouvelle chaîne, donc **chaque jeu est à reconstruire** (les sauvegardes restent). L'archive `engine-inputs` de la nouvelle chaîne (`sidestore/engine-inputs.env`) reste à publier avant une IPA.

## 14. Rebase sur `nxnative` `main` `9f59267e` + parité Rust & support NRO (2026-12-19, local, branche `engine/nxmain`)

Base : `seedds/nxnative` `9f59267e` (167 commits au-dessus du pin `4a226034`) + les **44 patchs NX2Apple** (`c2a619b3`) recoupés par Claude (`nxmain` branche `fork` `d70893f6`) + nos **104 patchs** (`engine-patches-next/` : 4 `base/`, 93 racine dont `0658-nxmain-compile-adaptations.patch`, 7 `host/`), chaîne de shaders **`bfe61e92d46e`** (avant : `52ce8b6964cb`).

**Rejeu des patchs** (`target/engine-sync/rebase-nxmain`, 103 patchs rejoués + 1 adaptation de compilation `0658`) : 73 sans conflit, 23 rebasés, 7 adaptés (`0503`, `0507`, `0508`, `0585`, `0591`, `0603`, `0607`), 0 abandonné. `0585`/`0591` abandonnent `WarmCpsItem` (repris par `1569b3ff`) mais gardent les gardes NDVE et `cs->fn_lazy`.

**Chaîne Rust (étape 3)** : `crates/ibuilder-shader` + `scripts/rust-shader-chain.txt` portés à **`bfe61e92d46e`** (Ampere TTU RayQuery ABI/réflexion, `dm_uword` bit-reversal, `dm_sb_fits` FC 223, shadow vertex inputs `uint4`/`int4` 0..30, `bias_depth` FC 222, `img_push`, pools 1D entiers, `RGB10A2UI`, `discard_unify` différé #4115 ; 254/254 tests verts, 0 diff sur `finish_cases`/`tessmesh_cases`/`vertex_cases`). `RyujinxShaderBridge.framework` reconstruit pour appareil et simulateur (`ee3e47315192dd59`).

**Parité Rust & support NRO (`feat/nxnative-parity` fusionné)** :
- Modules `.nro` sur appareil (`ibuilder-pipeline/src/nro.rs`, `ibuilder-macho/src/{assemble,embed}.rs`) : collecte (`.nro`, `.nrolz`, `.nro.zs` + `ZsDic.pack.zs`, `.snro`, `.dtz`), réécriture, `nro.tsv`, assemblage Mach-O. Vérifié de bout en bout sur *Horizon Chase 2* 1.6.9 (5/5 `.nro` embarqués dont `EOSSDK-Switch-Shipping.nro`, `dyld_info -validate_only` OK).
- Réécriture, extraction, profils, mods, Vulkan, shadersplit : `exclusive_swap_spill_sites`, `sdk_patches::place()`, `monolith_region`, `re_engine_region`, 8 détecteurs `fps_target`, UE3 malloc, UE Switch 2, Unity `icall_offset_table`, `saber_visibility_barrier`, `unreal_movie_end_marker`, `arm32_xlate.c` (`VSRA`/`UHADD8`/`SMMULR`), `hc-vfs` (`PatchKeepsData`, `SelfContainedSection`, sans RomFS, NACP compressé), `pchtxt` (`@little-endian`/`@big-endian`, chaînes `"..."`), `vk.rs` (bindings SPIR-V aliasés), `ibuilder-shadersplit` (Unity 2020.2, UbiArt IPK v7, PARC GSFX5, VFS3 wide, Remedy RFX v9 + RMDP, Smash ARC 1.0.0, Glacier RPKG, Frostbite `2NVN`/codec `0x15`), `ibuilder-shaderbuild` (`nvn2_cs` `ctl[0xb6..0xb7]`).

**Interrupteurs & contrôles** : `DM_NVN_MFX_DIRECT` retiré de `hc-flags` (`bcc66f48`) ; `DM_SCREEN_ASPECT` et `DM_VARIABLE_STEP` dans `HOST_ENV_ALLOW_LOST`. `build-host-next.sh device simulator` : appareil 98/98 objets (4 049 → 4 111 exports, 0 perdu), simulateur 93/98 objets (3 381 → 3 397 exports, 0 perdu), `gate-host-surface` (51 symboles), `gate-abi`, `check-l10n`, `gate-c-tests`, `gate-swift-compile` (175 fichiers), `gate-swift-tests` (2 798 checks, 0 échec), `check-forbidden-files` OK. Aucune IPA générée, aucun push.

## 15. Contrôle : un port Rust suit-il encore son original ?

`scripts/check-port-drift.sh` compare les outils Python de `target/host-work-next/engine` à `scripts/port-sources.tsv` : une ligne par original qui a un port (`dm/tools`, `dm/games`, `dm/ios/tools`, `dm/gfx/tools`, `scripts/`), avec le SHA-256 de la version que le port suit et les fichiers Rust. Il nomme chaque original qui a bougé, son port et son nouveau hachage, et sort 1 ; sans arbre du moteur il écrit une ligne « SKIP » et sort 0 ; il sort 2 quand la table nomme un fichier Rust disparu. À lancer après chaque changement de base ou de `engine-patches-next/`, une fois l'arbre reconstruit : porter ce qui a changé (ou constater qu'il n'y a rien à porter), puis écrire le nouveau hachage dans la table. Un hachage à jour dit que la version a été vue, pas que le port est complet : les tables par jeu (`dm/games/<id>/patches.py`) restent le travail de `check-patch-coverage.sh`. `scripts/gate-all.sh` le lance, à côté de `check-l10n`.
