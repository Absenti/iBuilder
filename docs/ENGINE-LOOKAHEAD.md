# ENGINE-LOOKAHEAD — le squelette « fusion MSAA Resolve » de Gemini, confronté au moteur

> **Mise à jour du 2026-11-28 (nuit) — le scan élargi, §6.** La limite décrite à la fin du §4 (seules les
> passes dont le draw d'ouverture est le dernier fusionnaient) est levée : `msf_scan` traverse tous les draws
> de la passe et leur état jusqu'au Downsample, prouve pour chacun qu'il ne lit pas la destination et ne
> peut pas couper la passe, et fusionne aussi deux attachements résolus par deux Downsamples. Règles, tests,
> coût mesuré, les trois règles d'une revue externe (barrières, mises à jour inline d'UBO, coupes implicites —
> dont un correctif de 0543 : `msf_cut`) et ce qui reste non vérifié : §6. Les §3–§5 décrivent la première
> version (portée étroite).

> **Correction du 2026-11-28 (soir), mesurée — à lire avant le reste.** Ce document avait été écrit sur le
> mauvais arbre. L'arbre que `scripts/build-host.sh` construit, donc celui de l'hôte que l'app embarque, n'est
> **pas** `target/deps/engine` (→ `iPorterNX/third_party/NX2Apple/engine`, `e9f2af6`, `nvn_mtl.m` = 18 050
> lignes) : c'est `$IBUILDER_HOST_WORKTREE/out-stage/out-engine/engine` (`nvn_mtl.m` = 20 792 lignes, blob
> `81ed2a5961a9`, stamp `75c73361`) **plus** `engine-patches/0401..0539` appliqués dans l'ordre des noms
> → `nvn_mtl.m` = **22 946** lignes, blob **`35d43858ab76`** — exactement la base des lignes `index` de 0541.
> 0541 était donc juste, et c'était 0542 qui était coupé contre le mauvais arbre : `scripts/build-host.sh
> device` échouait sur lui (« 2 out of 6 hunks failed »). 0542 a été recoupé après 0541 ; les deux
> s'appliquent en série sans fuzz, compilent dans le vrai build (78/78) et sont testés sur ce Mac — §4 et §5.
> Les numéros de ligne des §1–§3 ci-dessous sont ceux de l'arbre à 18 050 lignes : les **symboles** y sont les
> mêmes que dans la base réelle (le recensement reste valable), pas les lignes. Les lignes dans la base réelle
> sont au §5.

Vérification datée du **2026-11-28**. Moteur lu **en lecture seule** :
`target/deps/engine` → `iPorterNX/third_party/NX2Apple/engine`, dépôt propre sur la branche `nx2apple`
(HEAD `e9f2af6`), `dm/gfx/nvn/nvn_mtl.m` = **18 050 lignes**, `dm/gfx/nvn/hle_nvn.c` = 3 907 lignes.
**Aucun fichier du moteur n'a été modifié.** Le patch 0542 de ce passage a été vérifié sur une copie
`/tmp` (`git apply --check` puis `git apply`), jamais sur l'arbre lié.

Méthode : chaque symbole du squelette a été cherché en mot entier dans tout le moteur, pas seulement
dans `nvn_mtl.m` :

```
cd engine && grep -rnw --include='*.c' --include='*.h' --include='*.m' --include='*.inc' 'SYMBOLE' .
```

---

## 1. Tableau de vérification — 21 symboles

| # | Symbole cité | Occurrences | Verdict | Réalité du moteur |
|---|---|---|---|---|
| 1 | `op_stays_in_current_rp` | 0 | **N'EXISTE PAS** | Aucun prédicat « cette op reste dans le render pass ». Deux listes jouent ce rôle : `lc_keeps` (nvn_mtl.m:14109) et la liste blanche interne de `csh_dispatch_ahead` (14199). Le patch 0542 en recopie la forme. |
| 2 | `p_downsample` | 0 | **NOM DIFFÉRENT** | `p_copy_t2t` (nvn_obj.h:256), discriminé par `flags & DM_COPY_RESOLVE` (nvn_obj.h:255). |
| 3 | `OP_DOWNSAMPLE` | 0 | **NOM DIFFÉRENT** | `OP_COPY_T2T` (nvn_obj.h:175), enregistré par `rec_downsample` (hle_nvn.c:3715). |
| 4 | `OP_TILED_DOWNSAMPLE` | 0 | **NOM DIFFÉRENT** | `nvnCommandBufferTiledDownsample` existe (hle_nvn.c:3729) mais enregistre **le même** `OP_COPY_T2T` : il n'y a pas d'opcode distinct. |
| 5 | `tex_mtl` | 237 | **EXISTE** | `static id<MTLTexture> tex_mtl(const tex_t *)` nvn_mtl.m:4832 ; variante `tex_mtl_all` 4934. |
| 6 | `tex_mark_gpu_written` | 0 | **NOM DIFFÉRENT** | `mtl_tex_gpu_written(const tex_t *)` nvn_mtl.m:4606 (appelé par `rec_downsample`, hle_nvn.c:3719). Côté hôte après résolution : `sparse_gpu_wrote` (4253) et `tu_wrote` (581). |
| 7 | `tex_blacklist_memoryless` | 0 | **N'EXISTE PAS** | Zéro occurrence de `memoryless` dans tout le moteur ; `storageMode` n'est que `Private` / `Shared`. La conception memoryless est un *audit* (patch 0541), pas une API présente ici : il n'y a rien à blacklister. |
| 8 | `barrier_ends_rp` | 0 | **N'EXISTE PAS** | Décision **inline** dans le `case OP_BARRIER` de `mtl_exec` (16005) : `split = order && g_pass_swrite` → `rp_end()`. |
| 9 | `set_rt_ends_rp` | 0 | **N'EXISTE PAS** | Décision **inline** dans le `case OP_SET_RT` (15916) : continuation `rt_same()` sinon `sub_cut(); R.rt = *r;`. Le pass se ferme à la première op qui en a besoin (`rp_begin`, `rp_end_at`). |
| 10 | `csh_dispatch_ahead` | 2 | **EXISTE** | nvn_mtl.m:14199 (pré-scan) + usage 14222. C'est le modèle de lookahead à copier. |
| 11 | `lc_keeps` | 2 | **EXISTE** | nvn_mtl.m:14109, usage 15872. |
| 12 | `vis_need_scan` | 0 | **N'EXISTE PAS** | La visibilité, ce sont des *slots*, pas un scan : `g_vis_on`, `g_enc_vis`, `vis_take()` (1540, 2456). |
| 13 | `sub_cut` | 21 | **EXISTE** | nvn_mtl.m:15653 (déclaré nvn_geometry.inc:13), appelé aussi par les tests. |
| 14 | `udc_on` | 3 | **EXISTE** | nvn_mtl.m:5494. |
| 15 | `g_rce` | 0 | **N'EXISTE PAS** | Le plus proche est `g_rc_skip` (1330), l'état du render-enable conditionnel. Aucun `g_rce`. |
| 16 | `rp_begin` | 15 | **EXISTE** | nvn_mtl.m:5948 ; chaîne `rp_begin_ex` 5950, `rp_begin_ex_` 5952. |
| 17 | `rp_end` | 110 | **EXISTE** | Macro `#define rp_end() rp_end_at(__func__, __LINE__)` 1775, corps `rp_end_at` 5757. |
| 18 | `encode_args` | 49 | **EXISTE** | nvn_mtl.m:12330 (`encode_args`) / 12331 (`encode_args_`). |
| 19 | `tex_t` | 675 | **EXISTE** | nvn_obj.h:43. |
| 20 | `op_hdr` | 118 | **EXISTE** | nvn_obj.h:120 : `typedef struct { uint32_t op, size; } op_hdr;`. |
| 21 | `mtl_exec` | 65 | **EXISTE** | nvn_mtl.m:15859 : `void mtl_exec(const uint8_t *p)`, la boucle de rejeu (`h.op`, `h.size`, `a = p + 8`). |

**Bilan sur 21 noms : 11 existent, 4 nomment une chose réelle sous un autre nom, 6 n'existent pas.**

Les six introuvables ne sont pas équivalents entre eux :

- `op_stays_in_current_rp`, `barrier_ends_rp`, `set_rt_ends_rp` : la **décision** existe, mais elle est
  écrite inline dans le `switch` de `mtl_exec`. Appeler ces noms ne lie pas ; il faut lire les cases ou
  recopier leur liste, ce que fait 0542.
- `vis_need_scan`, `g_rce` : inventions. Rien à réutiliser, rien à brancher.
- `tex_blacklist_memoryless` : suppose un état d'allocation memoryless qui n'existe pas dans cet arbre.
  C'est le seul nom qui trahit une API **d'une autre version** du moteur (ou de 0541, qui n'est pas
  appliqué ici).

---

## 2. Ce que le squelette suppose, et ce que le moteur offre vraiment

### Ce qui tient debout

1. **La prémisse.** Une résolution MSAA est bien enregistrée comme une copie, relue comme un pass isolé.
   `rec_downsample` (hle_nvn.c:3715) pose `sr`/`dr` = **le niveau entier** de la source et de la
   destination, puis `o->flags = DM_COPY_RESOLVE`. Côté rejeu, la branche `DM_COPY_RESOLVE` de
   `copy_t2t_enc` (15335) commence par `rp_end()` puis ouvre un `MTL4RenderPassDescriptor` à part avec
   `loadAction = Load` et `storeAction = StoreAndMultisampleResolve` (15357-15359) : le pass qui vient de
   dessiner **store** les échantillons en entier, le pass de résolution les **recharge** en entier et les
   **restore** à nouveau. C'est exactement le trafic que la fusion supprime, et c'est ce que l'audit 0541
   compte (`resolve_same` / « resolves in a pass of their own »).
2. **Le besoin de lookahead.** Un `MTL4RenderPassDescriptor` ne peut plus recevoir de `resolveTexture`
   une fois l'encodeur créé (`enc_r_begin_pass(pd)`, 6145). L'op de résolution arrive **après** les draws,
   donc après la construction du descripteur. Sans anticipation, pas de fusion possible : le squelette a
   raison sur ce point.
3. **L'outillage du lookahead existe déjà** et fait exactement ce qu'il faut :
   `op_cursor` + `op_next()` (12694-12716), `g_exec_next` / `g_exec_cur` (12690-12692), la pile de retour
   `g_ret[]` / `g_ret_n`, `mtl_exec_rest()` / `g_rest` pour suivre les handles suivants de la soumission, et
   `csh_dispatch_ahead` (14199) comme précédent complet : il marche jusqu'à « la première op qui fermerait
   le pass de toute façon » avec une liste blanche d'ops inoffensives.
4. **Le point d'accroche unique** : `rp_begin_ex_` (5952), juste avant `enc_r_begin_pass(pd)` (6145).
5. **Le point de sortie** : `copy_t2t_enc` (15326), dont la branche `DM_COPY_RESOLVE` devient un simple
   `rp_end()` quand la fusion a eu lieu.

### Ce qui ne tient pas

1. Les six noms inexistants ci-dessus : un squelette qui les cite **ne compile pas**.
2. Toute API de type « marquer/blacklister une texture memoryless » : il n'y a pas de mode d'allocation
   memoryless dans cet arbre. Une fusion de resolve n'en a d'ailleurs pas besoin — elle n'a besoin que du
   `resolveTexture` du descripteur. La partie du squelette qui prétend « libérer la cible MSAA » via
   memoryless est hors sujet pour ce moteur.
3. Un opcode dédié au downsample (`OP_DOWNSAMPLE` / `OP_TILED_DOWNSAMPLE`) : il n'y en a pas, il ne faut
   pas en ajouter — `OP_COPY_T2T` + bit `DM_COPY_RESOLVE` porte déjà toute l'information, y compris le cas
   « tiled ».
4. L'idée d'un prédicat `op_stays_in_current_rp()` par op : le moteur ne l'a pas, et 0542 ne l'ajoute pas
   (il recopie la liste blanche de `csh_dispatch_ahead`, comme le moteur le fait déjà deux fois).

---

## 3. Fonctions créées, et où (état livré : patch 0542, recoupé après 0541)

Toutes dans `dm/gfx/nvn/nvn_mtl.m`, aucune dans `hle_nvn.c` (l'enregistrement est déjà correct). Lignes dans
la base réelle après 0401..0539 + 0541 + 0542 (`nvn_mtl.m` = 23 185 lignes, blob `af711d617234`).

| Fonction / état | Ligne | Rôle | Appelée par |
|---|---|---|---|
| `g_msf_mode`, `g_msf_n` + déclarations | 2559-2561 | le mode lu une fois (`-1` jusqu'à la première passe), le nombre de plans (0 ou 1) | les quatre crochets |
| `g_msf` | 17997 | le plan de la passe en cours : op, passe, serials, destination (référence forte), slot, `ended` | |
| `msf_on()` | 18001 | `sw_mode("DM_NVN_MS_FUSE", 0)` une fois, puis `sw_on` (donc `ab` marche) | `msf_attach` |
| `msf_log()` | 18005 | ligne `[msf]` à 1, 10, 100, 1000 puis toutes les 10 000 fusions, avec les causes de refus | `msf_plan` |
| `msf_have(t)` | 18015 | la texture hôte que `tex_mtl_all` rendrait, **sans rien fabriquer ni rafraîchir** (table des serials seulement) ; nil si emballée / écrite CPU / sparse / vue / buffer | `msf_plan`, `msf_take` |
| `msf_draw_reads(dt, st)` | 18025 | le draw d'ouverture peut-il lire la destination (texture, image, texel buffer sur son stockage ; bindless, dyn, pool, tables, handles en UBO = lecture) | `msf_plan` |
| `msf_plan(pd, op, c)` | 18047 | toutes les validations (§4), puis `resolveTexture` / `resolveLevel` / `resolveSlice` sur le descripteur | `msf_attach` |
| `msf_attach(pd)` | 18084 | vide le plan, puis le scan strict depuis `g_exec_next` (que de l'état, arrêt au premier travail) | `rp_begin_ex_` (7898) |
| `msf_store(slot)` | 18108 | 1 si ce slot de la passe qui finit porte la cible : son store **doit** résoudre | `sd_finish` (15986) |
| `msf_take(c)` | 18113 | à l'op de resolve : si la passe du plan est encore ouverte, la ferme (le store résout) et rend la destination ; sinon nil (chemin copie) | `copy_t2t_enc` (19613) |

Champ ajouté à `sd_att` : **aucun** par 0542 (le `samples` vient de 0541). Ligne ajoutée à
`docs/env_switches.tsv` (le manifeste du moteur, vérifié par son `dm/tools/env_switches.py --check`) :
`DM_NVN_MS_FUSE`, classe `switch`, **désactivé par défaut**. Test ajouté : `dm/gfx/tests/t_ms_fuse.m` et sa
règle `check_t_ms_fuse` du Makefile.

---

## 4. Le patch 0542, et son état exact

`engine-patches/0542-nvn-msaa-resolve-fusion.patch` — **COMPILÉ dans le vrai build de l'hôte et TESTÉ sur ce
Mac ; ni jeu, ni appareil.** En-tête complet dans le fichier (statut, base, validations, lignes).

Ce qui a changé par rapport au premier jet (cut contre le mauvais arbre), et pourquoi :

| Point de revue | Premier jet | Livré |
|---|---|---|
| défaut | **activé** (`DM_NVN_MS_FUSE` absent = on) | **désactivé** : absent ou `0` = le chemin d'avant, un test d'entier par crochet |
| (a) effet de bord du scan | `tex_mtl_all(c->dst)` dans le scan (pouvait allouer / uploader) | `msf_have` : lecture de la table des serials, rien fabriqué ; une destination sans texture GPU simple est refusée |
| (b) fermeture précoce | le scan traversait les draws ; une passe coupée plus tôt aurait résolu plus tôt | scan **strict** : que de l'état entre le draw d'ouverture et le Downsample, arrêt au premier Draw / Clear / Dispatch / Copy / compteur / événement ; un plan dont la passe n'est plus ouverte n'est pas pris (resolve refait à part) |
| annulation en fin de passe | `sd_finish` pouvait ne pas résoudre un slot planifié | **interdit par Metal** (oracle F_cancel) : un slot planifié résout toujours (`Store` → `StoreAndMultisampleResolve`, `DontCare` → `MultisampleResolve`) |
| (c) formats / tailles | formats NVN égaux, vues acceptées | formats Metal **strictement** égaux, attache = texture de base (pas de vue) : la paire sRGB / linéaire est refusée (oracle F_srgb : jusqu'à 73 d'écart ; F_srgb_mix : refusé par Metal) ; profondeur, stencil, entiers, 3D, passes en couches, zone de rendu partielle refusés |
| feedback | non vérifié | `msf_draw_reads` : le draw d'ouverture ne doit rien lire de la destination |
| barrières | inchangées | après une passe fusionnée, la passe de dessin suivante prend la barrière consommateur complète (comme après la passe de resolve d'avant) |
| audit 0541 | composait « conceptuellement » | compose textuellement : `msf_attach` passe avant `mla_pass` (qui compte `resolve_same`), `msf_take` compte `g_mla.resolve` |

Vérifications réellement exécutées (2026-11-28, M1 Pro, macOS 27.3, Xcode 27.2) :

```
scripts/build-host.sh device                (0541 + 0542 dans le glob)
  applied 0541-nvn-memoryless-audit.patch (2 files; fuzz/offset lines: 0)
  applied 0542-nvn-msaa-resolve-fusion.patch (4 files; fuzz/offset lines: 0)
  compiled OK: 78   FAIL: 0  (of 78)
  exports: old 3331 -> new 3361 (none lost, 30 added)       # les mêmes 3361 / 781 imports que sans 0541-0542
  nvn_mtl.m : 65 warnings, texte identique au build sans 0541-0542 (aucun dans leurs lignes)
scripts/build-host.sh simulator             applique et construit, 73/78 comme avant : les 5 mêmes échecs, dont nvn_mtl.m
                                            (ligne 5, MetalFX/MetalFX.h absent du SDK simulateur, avant toute ligne des patches)
HOST_TESTS=1 scripts/build-host.sh device simulator      les 68 auto-tests du moteur : 68 PASS, 0 FAIL (switches non posés)
  + DM_NVN_MS_FUSE=1 DM_MEMORYLESS_AUDIT=2 : t_tiled_resolve, t_clear_msaa, t_pso_msaa, t_unwritten_store,
    t_image_attachment_store, t_attachment_capacity, t_dead_targets repassent tous (0 failed)
make -C dm/gfx/tests GAME=010015100B514000 check_t_ms_fuse      (DM_PSO_MTL4 0/1 x DM_NVN_ENC_THREAD 0/1, MTL_DEBUG_LAYER=1 + assert)
  off: samples averaged inside (75 px), clear outside (157 px), partly covered pixels between (24 px)
  encoders the records open: off 2, on 1
  audit after both: 2 resolves, 1 in a pass of their own, 1 in the pass that wrote them, 2 multisample stores
  ms fuse: 45 checks, 0 failed (planned 4, taken 4, late 0)          # x4
tools/metal-oracle (MTL_DEBUG_LAYER=1 MTL_DEBUG_LAYER_ERROR_MODE=assert MTL_SHADER_VALIDATION=1)
  F_s0..2 / F4_s0..2 PASS diff=0 ; f_cancel / f4_cancel REJECTED(assert) ; F_srgb DIFFERENT ; f_srgb_mix REJECTED(assert)
```

Ce qui n'a **pas** été fait : un jeu, un appareil, une comparaison de frames `DM_NVN_MS_FUSE=0` / `=1` sur
iPhone (protocole d'ENGINE-ACCEL §3.1.5, volet 2), la mesure du gain. Et la portée est étroite par
construction : seules les passes dont le draw d'ouverture est le dernier fusionnent. L'élargir aux passes de
plusieurs draws demande un contrôle par draw (dans le chemin de draw, tant que `g_msf_n`) qu'aucun draw de la
passe ne lit la destination — l'annulation en fin de passe n'étant pas permise, c'est le seul moyen.
**→ Fait au §6, autrement :** le contrôle par draw est fait à l'ouverture, par le scan, sur l'état rejoué de
chaque draw (et non dans le chemin de draw, où il serait trop tard pour annuler).

---

## 5. La base, mesurée (ce qui remplace l'ancienne « divergence »)

```
candidat                                                      nvn_mtl.m   blob           qui l'utilise
engine -> NX2Apple/engine (e9f2af6)                18 050      636fe79c1aae   personne ici (lu par le recensement des §1-3)
$IBUILDER_HOST_WORKTREE/out-stage/out-engine/engine              20 792      81ed2a5961a9   NXPOCKET_ENGINE_BASE de scripts/build-host.sh
  + engine-patches/0401..0539 (patch -p1, ordre des noms)     22 946      35d43858ab76   = index de 0541 ; target/host-work/engine du build du 2026-11-27 (dist/host/HOST-MANIFEST.txt)
  + 0541                                                      23 025      d43f4ea7391d   = index de 0542
  + 0542                                                      23 185      af711d617234
```

`scripts/local.env` : `IBUILDER_HOST_WORKTREE` = le worktree `repo-review-5846ea` du dépôt hôte, dont
`out-stage/out-engine/engine` est la base de `build-host.sh` (stamp `75c73361…`, nxnative `a3663659`) ;
`IBUILDER_NX2APPLE_ENGINE` et `IBUILDER_ENGINE_DM` désignent l'arbre à 18 050 lignes, que seul l'oracle de
profils lit. Le build avec 0542 dans sa version précédente s'arrêtait : « 0542-nvn-msaa-resolve-fusion.patch
does not apply to the patched engine … 2 out of 6 hunks failed ». Les lignes des symboles de §1 dans la base
réelle : `mtl_sub_begin` 2562, `rp_end()` 2619, `enc_r_begin_pass` 2744, `tex_mtl` 6337, `tex_mtl_all` 6564,
`udc_on` 7216, `rp_end_at` 7569, `rp_begin` 7765, `rp_begin_ex_` 7769, `encode_args` 15531, `g_exec_next`
15919, `op_next` 15925, `sd_finish` 15970, `lc_keeps` 17894, `csh_dispatch_ahead` 18133, `copy_t2t_enc`
19612, `sub_cut` 20079, `mtl_exec` 20311 (`OP_SET_RT` 20373, `OP_BARRIER` 20478) ; `rec_downsample`
hle_nvn.c:3990 ; `DM_COPY_RESOLVE` / `p_copy_t2t` nvn_obj.h:271-272.

Avec le 0542 élargi (§6, règles de la revue comprises) : `+ 0542` = **23 482** lignes, blob **`a1486f2680f0`** ;
`+ 0543` = 23 895 (`717f8662c4a9`) ; `+ 0544` = 24 036 (`ea489aff4f56`).

---

## 6. Le scan élargi (0542, 2026-11-28, nuit) : la fusion à travers tous les draws de la passe

**La limite levée.** La première version ne fusionnait qu'une passe dont le draw d'ouverture était le dernier
(état seul jusqu'au Downsample) : elle s'arrêtait au second Draw. Les vrais jeux mettent des dizaines de draws
dans une passe, donc la fusion ne se déclenchait presque jamais. Comme une fusion ne peut pas être annulée une
fois la passe ouverte (Metal exige le resolve à n'importe quelle fin de passe, `tools/metal-oracle` F_cancel),
la décision doit être prise à `rp_begin_ex_` avec certitude. C'est ce que fait `msf_scan`.

**Ce qui est construit** (`engine-patches/0542-nvn-msaa-resolve-fusion.patch`, en-tête complet ; lignes de
`nvn_mtl.m` après 0401..0539 + 0541 + 0542) :

| où | lignes | quoi |
|---|---|---|
| déclarations | 2557-2561, 2565 | inchangées (texte des commentaires mis à jour), `g_msf_n = 0` dans `mtl_sub_begin` |
| `rp_begin_ex_` | 7898 | inchangé : `if (g_msf_mode) msf_attach(pd);` (0544 le porte en contexte) |
| `sd_finish` | 15986 | inchangé : un slot planifié résout toujours (`Store` → `StoreAndMultisampleResolve`, `DontCare` → `MultisampleResolve`) |
| `copy_t2t_enc` | 19613 | inchangé dans la forme : `msf_take(c)` en première ligne |
| bloc `msf_*` | 17981-18129 | le plan (jusqu'à 8 resolves : op, serials, destination, slot ; la passe ; `done` = finie à son premier resolve ou avant), compteurs, `msf_plan` (la validation de chaque resolve), `msf_attach`, `msf_store`, `msf_fused` (pour 0543), `msf_take` (ferme la passe, puis `g_last_end_relaxed = 0`) ; les prototypes de `msf_scan` et `msf_cut` |
| le scan | 23185-23481 | `msf_crosses`, `msf_prog`, `msf_bind_program`, `msf_shaders`, `msf_ubo_word`, `msf_tid`, `msf_ubd_clear`, `msf_draw_ok`, `msf_multi_ok`, `msf_put_back`, `msf_memless`, `msf_prove`, `msf_open_ok`, `msf_scan` (`g_last_end_relaxed = 0` quand il fusionne) ; pour 0543 : `msf_ends`, `msf_cut` |

Le scan est placé **à la fin du fichier**, après la dernière ligne que 0543 et 0544 portent en contexte : 0544
n'est pas touché dans ce passage, et toutes les autres lignes nouvelles de 0542 remplacent ligne pour ligne
celles de la version précédente — la série 0401..0544 + 0550 s'applique sans fuzz ni décalage (mesuré).
0543 est recoupé : son `mlz_pass` demande `msf_fused(slot)` au lieu de lire le plan unique de l'ancienne 0542,
et son `mlz_take` demande `msf_cut()` (règle 3 de la revue, plus bas).

**Le scan, en deux temps, lecture seule.**

1. *Par code d'op*, au plus `MSF_SCAN_MAX` = 4096 ops (comme `mlz_ahead`) : les draws (`OP_DRAW`, `OP_DRAW_IDX`,
   `OP_MULTI_DRAW` : direct, indexé, indirect, indirect à compte), les ops d'état que `state_op` prend
   (`msf_crosses` : `mtl_exec` ne fait rien d'autre pour elles, aucune ne peut fermer la passe) et les barrières,
   jusqu'à la première autre op. Si c'est le Downsample d'un attachement couleur de la passe, les Downsamples
   d'**autres** attachements qui le suivent (état seul entre eux) forment une suite ; chacun doit passer
   `msf_plan`, sinon aucun n'est fusionné (**les deux ou aucun**).
2. *La preuve*, seulement pour une passe qui finit par une telle suite : `S`, le scissor de `R` et les
   générations pipeline / tables d'arguments sont sauvegardés, les ops d'état traversées sont rejouées
   (`state_op` ; un bind de programme dans `S.bst` seulement, pour que `bind_stages` ne fabrique aucun
   programme combiné dans son anneau), chaque draw est jugé avec `S` tel qu'il sera à ce draw
   (`msf_draw_ok`, le draw d'ouverture compris), puis tout est remis exactement (seuls les blocs de 64 octets
   de `S` que le rejeu a changés sont réécrits : aucune table marquée sale, aucun pipeline recherché à nouveau).

**Un draw traversé passe** si, sur ses stages vertex et fragment :

| règle | refus (raison dans la ligne `[msf]`) |
|---|---|
| lecture | une liaison texture / image / texel buffer dont l'ID recouvre le stockage d'une destination (**read by a draw**) ou d'un attachement de la passe (**feedback** : `fb_prepare` couperait la passe pour un instantané). Les handles TEXU (mot dans un UBO) sont résolus comme `encode_args` et l'observateur de relecture de 0543 les résolvent — `ubo_bind_handle` (ou l'élément 8k d'un tableau) → `ubo_tex_id` → l'enregistrement que `tex_fast_rid` lie — depuis la mémoire ; refus si une mise à jour inline différée ou une écriture GPU de la soumission couvre le mot |
| handles | tables dynamiques, de pool, de handles ; TEXD / TEXA / IMGU / TBUFU ; un ID non enregistré ; un programme pas encore chargé (**handle not resolved**) |
| chemin | géométrie, tessellation, mesh, primitive 14, mesh tasks, sortie de couche (passe en couches), ligne large, rasterizer discard, transform feedback ; écriture shader ou atomique d'image (hors draw d'ouverture) (**draw path**) |
| préparation | ce que `draw_` lancerait dans la passe ouverte et qui la ferme : conversion indirecte non faite (`ixc_run`), indices 8 bits à élargir (`wide_run`), draw à compte dont la copie n'est pas faite (`mdx_run`) ou dont le compte serait lu au CPU (`mdi_count` peut attendre), flux de sommets non aligné ou rembourré (`vbuf_prepare`), vue d'ID de format non faite d'une texture sans l'usage format-view (l'upgrade de `tex_by_id` copie par `blit()`) (**draw preparation**) |
| mises à jour différées | avec `g_nubd` : aucune ne recouvre un tampon qu'il lit, hors liaisons uniformes qu'elles couvrent en entier (sinon `ubd_conflict` fermerait la passe) ; un multi-draw les atterrit d'abord (**deferred uniform update**) |

**La passe**, elle : pas de barrière `ORDER_INDIRECT_DATA`, pas de barrière d'ordre après un draw d'ouverture
qui écrit depuis ses shaders (`mtl_exec` y ferme la passe) (**barrier**) ; la coupe du moteur ne peut pas être
atteinte avant le resolve — `pass_split_try` à `DM_NVN_PASS_SPLIT` draws (256 par défaut) depuis la dernière
coupe, sauf attachement memoryless, et les slots de visibilité (**pass split**). Tout le reste arrête le scan
sans fusion : changement de cible, clear, copie, dispatch, compteur, événement, fence, mise à jour inline,
render-enable, DrawTexture, état de transform feedback (**work first**) ; fin de soumission ou pile > 8
(**stream end**) ; le plafond (**scan cap**). Validation de chaque resolve (`msf_plan`), inchangée et stricte :
formats Metal égaux, même taille au niveau visé, usage RenderTarget, pas de profondeur / stencil / entier /
compressé, pas de couches ni de 3D, attache = texture de base, destination déjà faite, pas de paire
compressée ; **une destination qui recouvre le stockage d'un attachement de la passe, ou d'une autre
destination de la suite, est refusée**.

**Filet.** Si la passe finit quand même avant son resolve (une coupe que le scan n'aurait pas vue), Metal impose
le resolve à cette fin : il a lieu, compté (`g_msf_early`), les ops de resolve reprennent le chemin copie
(`g_msf_late`), les octets sont ceux du resolve séparé, et la passe rouverte est scannée de nouveau. Les tests
ci-dessous mesurent `early = 0`, `late = 0` partout.

**Les règles d'une revue externe (Gemini), vérifiées contre le code.** Trois demandes, chacune confrontée au
moteur réel ; les trois s'appliquent, chacune a un cas de `t_ms_fuse` (cas 7, et le cas 5 pour 0543).

1. *Barrières (Metal 4 ne suit aucun aléa).* **Appliquée.** La passe de resolve séparée commençait par la
   barrière consommatrice complète (`enc_r_begin`) et finissait par des barrières complètes (`m4_end`) : tout
   accès antérieur à la destination était ordonné avant le resolve, et le resolve avant tout accès suivant. La
   passe fusionnée reçoit la même chose des deux côtés : `msf_scan` met `g_last_end_relaxed = 0` quand il
   fusionne, donc `enc_r_begin_pass` donne à la passe fusionnée la barrière complète (avec
   `DM_NVN_BARRIER=game`, une passe de draw juste après une passe finie « relaxed » la saute), et `msf_take` la
   remet à 0 à la fin de la passe, donc la passe de draw suivante la prend aussi. Sans `DM_NVN_BARRIER`, chaque
   passe de draw l'a déjà. Les barrières du jeu traversées dans la passe ordonnent ses draws entre eux (aucun ne
   lit une destination) ; les deux qui ferment la passe sont refusées. Test : la destination lue par la passe
   d'avant et par celle d'après, une barrière traversée, dans les deux modes : octets == off ; en mode `game`,
   off, la passe de draw qui suit la première saute la barrière, on, la passe fusionnée la prend (3 passes avec,
   0 sans).
2. *Mises à jour inline d'UBO au milieu de la passe.* **Appliquée, en refus.** Un `OP_UPDATE_UB` entre le draw
   d'ouverture et le resolve arrête le scan (**work first** : pas simulé) ; un mot de handle qu'une mise à jour
   différée avant la passe (`g_nubd`, pas encore atterrie) ou une écriture GPU de la soumission couvre : **handle
   not resolved**. Les binds d'UBO traversés sont rejoués : chaque draw lit ses handles dans le tampon qu'il
   aura lié, au point du flux où `encode_args` les lit. Tests : le mot TEXU mis à jour inline au milieu de la
   passe vers la destination (refusé) ; le même mot mis à jour avant la passe, différé (refusé).
3. *Pas de coupe implicite entre les draws.* **Appliquée** (les règles préparation, lecture, mises à jour,
   chemin, barrière et coupe ci-dessus sont chacune un endroit où `draw_` ou `mtl_exec` ferme une passe
   ouverte : instantané de `fb_prepare`, `ixc_run`, `wide_run`, `mdx_run` / `mdi_count`, `vbuf_prepare`,
   upgrade de vue de `tex_by_id`, `ubd_conflict`, barrière d'ordre après écritures shader, `pass_split_try`,
   slots de visibilité). L'upload d'une texture écrite par le CPU (`tex_sync`) part dans le command buffer
   d'upload (`g_up_cb`, commité avant le principal) et ne ferme aucune passe : il est traversé. La préparation
   du draw d'ouverture a eu lieu avant l'ouverture. Tests : quads indirects (`ixc_run`) et indices 8 bits
   qu'une copie de la soumission a écrits (`wide_run`) au milieu : cette passe refusée (**draw preparation**), la
   passe que le moteur rouvre fusionne, rien d'early ni de late ; une passe ouverte par un draw de quads dont la
   conversion couvre le suivant : fusionnée ; une texture écrite par le CPU échantillonnée d'abord dans la
   passe : fusionnée, uploadée. **Le même souci pour 0543, et il était réel** : une coupe au milieu d'une passe
   à attachement memoryless ne stocke rien de lui et le recharge pour la suite. 0543 ne gardait que
   `pass_split_try` (`g_mlz_att`) ; `mlz_ahead` lit les ops suivantes pour y chercher des lectures de la plage,
   pas la fin de la passe. Corrigé dans le recoupage de 0543 : `mlz_take` demande `msf_cut()` une fois que
   `mlz_ahead` ne trouve rien — la preuve du scan sans destination, jusqu'à une op qui ferme la passe (copie,
   clear de texture ou de tampon, DLSS, SET_RT vers d'autres cibles) ou la fin de la soumission, 4096 ops au
   plus, `S` remis exactement ; ce qu'elle ne sait pas placer (mise à jour inline, dispatch, compteur,
   événement, clear dans la passe) compte comme une coupe. À une telle passe un candidat n'est pas promu (plus
   tard), et une plage memoryless redevient privée avant l'ouverture de l'encodeur (`MLZ_W_PASS`, sans perte :
   `mlz_take` n'arrive à ce test que si la passe efface le plan ou si le jeu ne l'a jamais écrit). Test : le cas
   5 de `t_ms_fuse`, frame 8, dont un draw de quads indirects couperait la passe : 2 rétrogradations avant
   l'encodeur, 0 avec perte, == off.

**Vérifié sur ce Mac (M1 Pro, macOS 27.3, Xcode 27.2)** :

```
scripts/build-host.sh device   0401..0544 + 0550 : chaque patch "fuzz/offset lines: 0" ; compiled OK: 78 FAIL: 0 ;
                               exports 3331 -> 3364 (none lost) ; nvn_mtl.m : les 65 mêmes avertissements, texte pour texte
HOST_TESTS=1 ... device        68 PASS / 0 FAIL interrupteurs absents, puis 68 / 0 avec DM_NVN_MS_FUSE=1 DM_NVN_MEMLESS=1
                               (lazy_clear_order et readback lisent les deux interrupteurs : leurs bannières dans les journaux)
dm/gfx/tests/t_ms_fuse         314 contrôles x DM_PSO_MTL4 0/1 x DM_NVN_ENC_THREAD 0/1 x DM_NVN_BARRIER full/game, 0 échec,
                               MTL_DEBUG_LAYER=1 + assert + MTL_SHADER_VALIDATION=1 (270 sur un arbre sans 0543, dont le cas 5 a besoin)
  1. une draw + barrière vide + scissor ; 2, 16, 200 draws puis le Downsample   fusionné, encodeurs off 2 / on 1, octets == off
     16 draws mêlés (indexés, indirects, barrière ORDER_FRAGMENTS, scissors, bind)  fusionné
     draw à compte au milieu   1re soumission : refusé (sa copie couperait la passe ; le moteur la coupe, la passe rouverte
                               fusionne) ; ensuite mdx_prescan copie avant la passe : fusionné, encodeurs off 3 / on 2
  2. draw 9 sur 16 échantillonne la destination (liaison, handle TEXU)  refusé "read by a draw", octets == off ;
     la même draw sur une autre texture                                  fusionné
  3. mise à jour inline / clear dans la passe / barrière ORDER_INDIRECT_DATA   refusés ; 300 draws : refusé "pass split",
     le moteur coupe à 256 et la passe rouverte fusionne ; octets == off
  4. deux attachements, deux Downsamples   fusionnés dans une passe, encodeurs off 3 / on 1, les deux destinations == off ;
     les deux dans une même texture, ou la seconde pas encore faite : aucun ; destination sur le stockage d'un attachement : refusé
  5. (0543) 4x couleur + 4x profondeur, 16 draws par frame, frames 0-7   profondeur memoryless à la frame 3, couleur à la 4
     (MultisampleResolve), chaque frame == off, 7 resolves pris, 0 rétrogradation ; frame 8, qu'un draw de quads
     indirects couperait : msf_cut, les deux plages privées avant l'encodeur (2 rétrogradations, 0 avec perte), == off
  6. 4096 ops avant le resolve   refusé "scan cap"
  7. les règles de la revue (ci-dessus)   barrière : fusionné, les trois passes == off, 3 passes avec la barrière complète,
     0 sans, dans les deux modes ; mot TEXU mis à jour au milieu / avant la passe : refusés "work first" / "handle not
     resolved" ; ixc_run / wide_run au milieu : refusé "draw preparation", la suite fusionnée ; passe ouverte par des quads :
     fusionnée ; upload CPU dans la passe : fusionné
  + les règles de msf_draw_ok sur des draws fabriqués ; late 0, early 0 dans chaque exécution
audit 0541                     16 draws off puis on : resolve +2, resolve_later +1, resolve_same +1 ;
                               deux attachements : resolve +4, resolve_later +2, resolve_same +1 (resolve_same compte des passes)
t_memless (0543)               819 x 4 + 820 ; t_memless_ab (0544) 58 x 4
tools/metal-oracle             F / F4 (6-48 draws dans la passe) PASS ; F_mrt / F4_mrt (nouveaux : deux attachements, deux
                               resolves au store différé de la passe contre Store + deux passes de resolve) PASS diff=0 ;
                               F_cancel / F4_cancel REJECTED(assert) ; F_srgb DIFFERENT ; F_srgb_mix REJECTED(assert)
```

**Coût du scan** (compteurs `g_msf_scan_ns` / `g_msf_scan_ops` de la ligne `[msf]`, `t_ms_fuse` sans couche de
validation, meilleur de six) : 3,5-4,4 µs pour une passe de 2 à 16 draws qui finit par un resolve (la preuve),
11-12 µs pour 200 draws (≈ 35 ns par draw), 15 µs pour les 4096 ops du plafond ; 0,1-0,4 µs pour une passe
refusée au code d'op (la plupart des passes s'arrêtent à leur première op qui n'est ni draw ni état). Sous la
couche de validation, 1,5 à 2 fois plus. Une passe sans resolve à la fin ne paie que la lecture des en-têtes
d'ops (≈ 4 ns par op). La remise de `S` bloc par bloc a divisé le coût fixe par trois : une copie entière après
le rejeu coûtait 5-15 µs sur ce M1 Pro quand les lignes de `S` étaient encore dans le cache d'un autre cœur.
Mesures faites machine au repos ; remesuré sur le code final avec la machine chargée (charge moyenne 38 sur 10
cœurs), le meilleur de six était 8-23 µs pour 2-200 draws, 15 µs au plafond, 0,2-0,5 µs au refus par code d'op.

**Non vérifié** : un jeu, un appareil (A17 Pro, Apple9), le gain, le coût du scan sur le thread de soumission
d'un iPhone (et celui de `msf_cut`, une fois par plage surveillée et par passe avec `DM_NVN_MEMLESS=1`), et
quelles passes d'un vrai jeu finissent par un resolve que le scan peut prouver (une passe avec une mise à jour
inline, un dispatch, un clear ou une copie avant son Downsample reste non fusionnée par construction ; avec
`DM_NVN_MEMLESS=1`, une telle passe garde désormais ses plages privées : la couverture de 0543 dans un jeu peut
baisser). Risque résiduel : un mot de handle ou les handles d'un bind différé que le CPU réécrirait entre
l'ouverture de la passe et le draw qui les lit (le moteur les lit tous deux à l'encodage ; NVN interdit de
changer une mémoire que le GPU doit lire). La ligne `DM_NVN_MS_FUSE` de `docs/env_switches.tsv` garde le texte
de la version étroite, octet pour octet : 0543 et 0544 la portent en contexte (la changer mettrait du fuzz dans
0544, que ce passage ne touche pas) ; l'en-tête de 0542 et ce §6 font foi.
