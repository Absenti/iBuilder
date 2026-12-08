# ENGINE-ACCEL — ce que le moteur a réellement pour le blueprint §3.4

Inventaire daté du **2026-11-28**, moteur lu **en lecture seule** dans
`$IBUILDER_ENGINE_DM` (la copie locale du dépôt hôte, arbre `engine/dm/gfx/nvn/nvn_mtl.m`, 18 050 lignes), app
`iBuilderNX` à `3fac9a2` + ce passage. Aucun fichier du moteur n'a été modifié (ni patch appliqué).

Note d'arborescence : `target/deps/engine` est un lien symbolique vers
`iPorterNX/third_party/NX2Apple/engine` (HEAD `c7b3dd3`) — c'est ce tree physique qui a été lu, et il
est resté intact.

Périmètre : les accélérateurs GPU du blueprint v5, verrous **#29 à #38** — memoryless, bindless
Tier 2 / argument buffers / `useHeaps:`, MetalFX, ICB, mip drop. Pour chacun : **ce qui existe**, la
variable `DM_*` qui le pilote, **ce qui manque (fichier + fonction)**, et **ce qui ne peut être
vérifié que sur appareil**.

Ce document n'est pas un plan de sprint : il ne promet aucun chemin qui n'a pas de code derrière.

---

## 0. Décisions arrêtées — 2026-11-28

Trois arbitrages ont clos les questions laissées ouvertes par l'inventaire ci-dessous. Ils sont
**datés** et font autorité : le code, les tests et l'écran Réglages les suivent, et une décision ne se
reprend qu'en modifiant cette section dans le même passage.

| # | Accélérateur | Décision | Raison (celle que l'UI affiche) |
|---|---|---|---|
| 0.1 | **Bindless Tier 2** (`HYPER_EXP_MTL_BINDLESS_TIER2`) et `useHeaps:` | **ÉCARTÉ — ne pas implémenter** | Coût de cache : deux profils de **76 000 shaders** à compiler et à stocker, pour **aucun gain** tant que les bindings discrets (argument buffer Tier 1, un par draw) tiennent. Le chemin Tier 2 n'existerait de toute façon pas dans l'arbre moteur (§3.2). |
| 0.2 | **ICB — `MTLIndirectCommandBuffer`** (`HYPER_EXP_INDIRECT_CMD_BUFFER`) | **ÉCARTÉ** | `MTLDrawIndexedPrimitivesIndirectArguments` couvre déjà les draws NVN ; un ICB ajouterait 30 à 50 % de temps PSO sans rendre possible un draw que le moteur n'émet pas aujourd'hui. |
| 0.3 | **MetalFX** (`HYPER_EXP_METALFX_UPSCALER`) | **RETENU, option explicite** — géométrie **A1** par défaut (`DM_FX_DIRECT=0` : `mfxOutTex` 16:9 + passe finale 1:1), **off par défaut**, activable jeu par jeu ; **A2** (`DM_FX_DIRECT=1`) sur demande seulement | C'est le seul accélérateur réellement implémenté (§3.4). A1 ne touche pas au `framebufferOnly` de la couche et rend les bandes noires sans étirer ; `DM_NVN_MFX_DIRECT=1` reste le choix du format d'entrée, pas de la sortie (§0.3, Q11). |

### 0.1 et 0.2 — ce que « écarté » veut dire dans le code

* `crates/hc-flags/src/lib.rs` : nouvelle table `DISCARDED = [(bit, nom, raison)]` et
  `pub fn verdict(bit) -> Verdict { Wired | Pending | Discarded(&str) }`. Les deux bits **ne sont pas**
  dans `ENGINE_ENV` — ils n'y ont jamais été — et les tests l'affirment maintenant par écrit
  (`crates/hc-flags/tests/engine_env.rs` : `bindless_tier2_is_closed_and_sets_no_switch`,
  `icb_is_closed_and_claims_no_engine_switch`, `the_closed_set_is_the_two_decided_against`,
  `no_flag_is_both_wired_and_closed`). La régression gardée est **l'inverse** de celle d'avant : un
  passage futur qui recâblerait l'un des deux fait échouer `cargo test -p hc-flags`.
* Les deux bits restent **connus** (dans `KNOWN` et `CATALOGUE`) : un `hyperflags.tsv` écrit par une
  version antérieure fait toujours l'aller-retour, et `shader_cache_dir()` continue de rendre
  `bindless_v1` pour ce fichier — aucun nouveau build ne choisit ce sous-dossier, il ne sert qu'à ne
  pas invalider un pack déjà construit.
* `ibuilder_flags_statuses()` (nouvelle fonction FFI) rend une ligne par drapeau :
  `0x00000080<TAB>HYPER_EXP_…<TAB>wired|pending|discarded<TAB>raison`. C'est la seule source des trois
  états affichés (« câblé », « à câbler », « écarté : … ») — l'app ne déduit plus rien des noms de
  commutateurs.
* `contracts/hyper_abi.h` : les commentaires des deux bits disent « écarté 2026-11-28 » et renvoient
  ici ; les valeurs ne changent pas (ABI intacte).

### 0.3 — A1 est la géométrie par défaut ; ce que A2 exige, côté app

La réponse Q11 tranche le cadrage 19.5:9 : la voie retenue est **A1**, et elle est le défaut de l'app
depuis ce passage. Le jeu rend en 16:9 ; MetalFX écrit une texture privée `mfxOutTex` de **la taille du
rectangle 16:9 pillarboxé** (`rectH = drawableHeight`, `rectW = round(rectH·16/9)`, centré,
`x = (drawableW − rectW)/2`), puis une **passe finale 1:1** dessine cette texture centrée dans le
drawable — bandes noires, jamais d'étirement. A2 (le scaler écrit le drawable) reste une option
explicite (`-mfxMode a2` ou `IBUILDER_MFX_MODE=a2`) et n'est retenue que si l'image remplit le drawable.

| | A1 pillarbox (défaut) | A2 direct (option) |
|---|---|---|
| sortie du scaler | `mfxOutTex`, privée, `rectW×rectH` | le drawable lui-même |
| passe finale | oui, 1:1, viewport = rectangle | aucune |
| `CAMetalLayer.framebufferOnly` | **YES** (le drawable n'est qu'une cible de rendu) | **NO** (`shaderWrite` du scaler) |
| commutateurs | `DM_PRESENT_UPSCALE=metalfx`, `DM_FX_DIRECT=0` | idem, `DM_FX_DIRECT=1` |
| surface | n'importe quel ratio (bandes) | drawable == vue et image qui le remplit |

`DM_NVN_MFX_DIRECT` reste à `1` dans les deux cas : c'est le commutateur du **format d'entrée** du
scaler, pas de la destination de sa sortie. L'ancien repli qui l'écrivait à `0` quand la couche était
framebuffer-only confondait les deux et n'existe plus.

Conséquence assumée : sur les écrans intégrés (19.5:9 d'un iPhone, 4:3 d'un iPad), **A2 n'est jamais
retenu** — aucun drawable n'y est 16:9, donc l'image ne le remplit pas et `-mfxMode a2` est replié en
A1 avec sa raison dans le journal. A2 ne s'applique qu'à une surface exactement 16:9 (le selftest le
vérifie sur 1920×1080) ; c'est une option de laboratoire, pas le chemin des appareils actuels.

Les trois vérifications que l'app fait avant de promettre A2 (elles ne s'appliquent pas à A1) :

1. **`CAMetalLayer.framebufferOnly = NO`** — A2 fait écrire le drawable par un scaler (compute), donc la
   texture doit porter `shaderWrite` ; une couche framebuffer-only ne le peut pas. `GameLayerRegistry`
   pose la propriété **selon le plan** (`MetalFXPlan.framebufferOnly`) avant `attach()` et à chaque
   layout ; A1 et `off` gardent `YES`.
2. **Aucun encodeur actif avant `encodeToCommandBuffer`** — c'est le moteur qui encode la frame ; l'app
   ne peut pas l'observer et ne prétend pas le faire. C'est noté comme prérequis moteur, pas comme
   vérification app.
3. **Un drawable à la taille de la vue, sans crop décalé** — l'app compare `drawableSize` à
   `bounds × contentsScale` : un drawable recadré ou un resize en retard décale la sortie du scaler.
   Dans ce cas `GameLayerRegistry.directSurfaceIssue` rend la raison, le plan **replie en A1** (pas en
   « sans MetalFX ») et le journal porte `MetalFX : A1 pillarbox — …`.

### Mesure — ce qui juge les trois décisions

`Documents/.diag/perf.jsonl`, une ligne par seconde plus une au démarrage et une à l'arrêt :

```json
{"event":"start","frame":0,"gpu_ms_mean":null,"gpu_ms_n":0,"gpu_source":"none","metalFX":true,"t":"…","thermal":"nominal"}
{"frame":912,"gpu_ms_mean":4.317,"gpu_ms_n":300,"gpu_ms_p95":6.802,"gpu_source":"engine","metalFX":true,"t":"…","thermal":"fair","warn":"GPU 4.3 ms > budget MetalFX 3 ms"}
```

* le temps GPU est `([cb GPUEndTime] - [cb GPUStartTime]) * 1000`. L'app le prend de deux sources, et
  chaque ligne dit laquelle : `app` (un `MTLCommandBuffer` qu'elle encode elle-même, via
  `PerfMeter.record(_:)`) et `engine` (les frames du jeu, dont les command buffers appartiennent au
  moteur : il les tague et exporte `mtl_gpu_ms(frame)`, la même soustraction sommée sur la frame —
  l'app l'échantillonne ; `-1` signifie « pas encore terminée » et la frame est réessayée, jamais
  comptée zéro) ;
* `gpu_ms_mean` est la moyenne glissante sur 300 frames, `gpu_ms_p95` le 95ᵉ centile ;
* `thermal` est `ProcessInfo.processInfo.thermalState` (`nominal`, `correct`, `sérieux`, `critique`) ;
* `warn` apparaît au-delà de **3 ms de GPU** sur un run MetalFX et dès que l'état thermique atteint
  `.serious`. L'écran de jeu affiche la même ligne (`PlayerView`, HUD en haut à gauche) et le journal
  du run en reçoit un résumé à l'arrêt.

Limite écrite noir sur blanc : `gpu_ms` est le temps GPU **de la frame entière** (tous ses command
buffers), pas l'overhead isolé du scaler. Le budget de 3 ms est celui de MetalFX ; pour juger le
scaler, on compare deux runs identiques, l'un avec le drapeau, l'autre sans — le champ `metalFX` de
chaque ligne rend ce diff mécanique.

---

## 1. Méthode

```sh
cd "$IBUILDER_ENGINE_DM"
grep -rniI 'memoryless' engine/dm/gfx --include=*.m --include=*.c --include=*.h --include=*.inc
grep -rniIE 'argument_buffers|useHeaps|tier2' engine/dm/gfx
grep -rn  'MTLFX' engine/dm/gfx --include=*.m
grep -rniI 'IndirectCommandBuffer' engine/dm/gfx
grep -rn  'storageMode *=' engine/dm/gfx --include=*.m | grep -v /tests/
grep -rn  'setPurgeableState' engine/dm/gfx
grep -rn  'resolveTexture\|MultisampleResolve' engine/dm/gfx          # §3.1.1 : resolve attaché ou passe séparée
grep -rn  'Downsample\|copy_t2t\|framebufferOnly' engine/dm/gfx/nvn   # §3.1.1 : les quatre points d'entrée, le rejeu
grep -rhoI 'DM_[A-Z0-9_]*' engine/dm/gfx --include=*.m --include=*.c | sort -u   # 300+ commutateurs
```

Les noms de commutateurs et leur sémantique sont recoupés avec le manifeste du moteur lui-même,
`engine/docs/env_switches.tsv` (`switch` = interne, `player` = réglage joueur, `diagnostic`), et
`engine/docs/settings.md`. C'est ce manifeste que le test Rust ajouté ici vérifie (cf. §5).

---

## 2. Tableau de synthèse

| # | Accélérateur (blueprint) | État dans le moteur | Preuve (fichier:ligne) | `DM_*` qui le pilote | Ce qui manque | Validable hors appareil ? |
|---|---|---|---|---|---|---|
| 1 | **Memoryless** (#31, #36) | **ABSENT** — aucune allocation `.memoryless` ; 3 gardes qui *sautent* les textures memoryless ; **la résolution MSAA est une passe séparée** (§3.1.1) | `nvn_mtl.m:3250` (`storageMode = Private` pour tout), `:542` (`rh_place` refuse non-private), `:13284`, `:16201`, `nvn_capture.inc:285` ; resolve : `hle_nvn.c:3715` → `nvn_mtl.m:15335/15357/15358` | **aucune** en production ; `DM_MEMORYLESS_AUDIT` en **patch candidat** `0541` (audit seulement) | `tex_desc` + `tex_mtl_` (allocation), `attach` (5920), `sd_finish` (12721, décision de store), `rh_place` (541, exclusion des heaps), tracker 2 frames (`nvn_dirty.c`), **et le repli du resolve dans la passe de jeu** | **Non** : `MTLStorageModeMemoryless` est déclaré disponible dès macOS 11 dans l'en-tête du SDK, mais le simulateur rend avec le GPU du Mac et aucun chemin du moteur ne l'exerce. Les compteurs de l'audit, eux, sont du CPU et se lisent sur Mac. |
| 2 | **Bindless Tier 2 / argument buffers** (#30) | **ABSENT pour Tier 2** ; l'*argument buffer* existe mais comme ABI de binding (Tier 1 : un buffer par shader) | `:6701` `newArgumentEncoderWithBufferIndex:o->rf.abi`, `:6704` `arg_len`, `:12330` `encode_args`, `:11825` `bind_args`, `nvn_refl.h:61-67` | **aucune** (le cache `bindless_v1/` est purement côté app, `hc-flags`) | Émission MSL `array<texture2d<…>, N>` + tier 2 = **hors arbre moteur** (traducteur Ryujinx NativeAOT, pas SPIRV-Cross) ; binding : `encode_args_` + heaps partagés | **Partiel** : un Mac M-series expose les argument buffers Tier 2, mais le tier et les limites diffèrent d'un A de téléphone. Aucun test. |
| 3 | **`useHeaps:` O(1)** (#31) | **ABSENT** — 0 occurrence de `useHeap` ; résidence = `MTLResidencySet` objet par objet | `grep -rn useHeap engine/dm/gfx` → *rien* ; `:192` `g_res`, `:414` `rh_trim`, `:510-549` `rh_heap`/`rh_place` (un heap **par** texture, offset 0) | `DM_NVN_RT_RECYCLE` (recyclage de heaps, pas de résidence groupée) | heaps partagés à sous-allocation + `useHeaps:count:stages:` autour de `enc_r_begin_pass` | **Partiel** Mac seulement (même réserve que 2). |
| 4 | **MetalFX** (#36, `HYPER_EXP_METALFX_UPSCALER`, `HYPER_EXP_BYPASS_NEURAL_UPSCALE`) | **IMPLÉMENTÉ**, trois chemins | present : `:16506` `fx_mode`, `:16547` `fx_encode` ; upscaler neuronal du jeu : `:16613` `up_mfx_on`, `:16620` `up_mfx_encode` ; DLSS NVN2 → `MTLFXTemporalScaler` : `:15432-15520` `dlss_scaler_for`/`dlss_eval` | `DM_PRESENT_UPSCALE=metalfx` (off par défaut), `DM_NVN_MFX_DIRECT` (défaut 1), `DM_FX_DIRECT`, `DM_FX_INPLACE`, `DM_UPSCALER=metalfx`, `DM_GAME_UPSCALER_KEYS`/`_N` | **rien côté moteur** ; côté app le drapeau était inerte (cf. §4) | **Non pour la qualité/le coût** : `supportsMetal4FX` dépend de l'OS et du GPU ; seul l'appel d'API est vérifiable sur Mac. |
| 5 | **ICB — `MTLIndirectCommandBuffer`** (#35, `HYPER_EXP_INDIRECT_CMD_BUFFER`) | **ABSENT** — `supportIndirectCommandBuffers` n'apparaît que dans la **clé de PSO**, jamais mis à 1, jamais de `newIndirectCommandBuffer` | `:9159`, `:9168`, `:9173` (`akb_u(&k, …supportIndirectCommandBuffers)`) | **aucune** | `hle_nvn.c` (encodage du draw), `nvn_mtl.m` (draw), `MTLIndirectCommandBufferDescriptor` + ré-émission des PSO avec le flag | **Non** : le gain/perte (+30–50 % de temps PSO) est par définition un mesure appareil ; le simulateur ne prouve que la compilation. |
| 6 | **Mip drop** (#36, `HYPER_EXP_SMART_MIP_DROP_8GB`) | **ABSENT dans l'arbre** ; **PRÉPARÉ** en patch non appliqué `engine-patches/0501-nvn-texture-memory-saver.patch` | arbre : `grep -rn 'mip_skip\|DM_NVN_TEX_MIP'` → *rien* ; `tex_desc` `:3197-3262` ; patch : `0501` (test `t_mip_skip_limits`, 18 checks) | patch : `DM_NVN_TEX_MIP_SKIP` (px, `1`=512), `DM_NVN_TEX_MIP_LEVELS` (1–3) | exposition app + **gate RAM ≤ 8 Go** (le moteur n'a pas de gate RAM) ; le patch ne couvre que les textures **compressées écrites par le CPU** | **Non** : qualité d'image et décalage de `textureLod` ne se voient qu'à l'écran. |
| 7 | *(vu au passage, hors périmètre)* purgeable `setPurgeableState` (#37) | **ABSENT** | `grep -rn setPurgeableState engine/dm/gfx` → *rien* | aucune | `defer_obj_release` (`:702`) | Non (comportement mémoire appareil). |
| 8 | *(vu au passage)* élagage des stores non écrits — **prérequis** de memoryless | **IMPLÉMENTÉ** | `:5494` `udc_on`, `:12730` `MTLLoadActionDontCare`/`MTLStoreActionDontCare` | `DM_NVN_UNWRITTEN_DC` (actif par défaut ; `=0` coupe) | rien | Oui partiellement : le choix d'action est du CPU, testé par `t_*` du moteur ; l'effet mémoire non. |

Lecture : **un seul** des cinq accélérateurs est implémenté (MetalFX, et il l'est trois fois — present,
upscaler neuronal du jeu, DLSS). Les quatre autres sont absents ; le mip drop existe sous forme de
patch hors arbre, avec ses limites documentées.

**Depuis le 2026-11-28 (§0)**, deux des quatre absents ne sont plus « à faire » mais **écartés** : la
ligne 2 (bindless Tier 2, coût de cache) et la ligne 5 (ICB, déjà couvert par les draws indirects
NVN). La ligne 1 (memoryless) et la ligne 6 (mip drop) restent à câbler ; pour memoryless, la seule
chose produite est un **audit** (`engine-patches/0541`), pas une bascule : la mesure §3.1.1 montre que
la résolution MSAA se fait dans une passe séparée, ce qu'un stockage sans mémoire ne peut pas servir.

**Mise à jour du 2026-11-28 (soir)** — la ligne 1 n'est plus « absente » : `engine-patches/0542` fusionne
le resolve dans la passe (`DM_NVN_MS_FUSE`), `0543` promeut les cibles de profondeur en `.memoryless`
(`DM_NVN_MEMLESS`, désactivé par défaut) et `0544` fait la preuve A/B en un seul run
(`DM_NVN_MEMLESS_AB`) ; compilés dans le vrai build de l'hôte, testés sur Mac, **pas encore sur
iPhone**. Ce qui est construit et mesuré : §3.1.6 ; le protocole sur appareil : `docs/MEMORYLESS-PROOF.md`.
Le reste de cette section décrit l'arbre **avant** ces patchs et reste vrai de lui.

---

## 3. Détail par accélérateur

### 3.1 Memoryless — absent de l'arbre de base, construit par 0541-0544 (§3.1.6), et **la résolution MSAA y est une passe séparée** (mesuré)

Tout est alloué en `MTLStorageModePrivate` dans l'arbre de base (sans 0543) :

```
nvn_mtl.m:3250:  d.storageMode = MTLStorageModePrivate;   // Render targets and assets both go in GPU private storage (lossless compression available)
nvn_mtl.m:542 :  if (!sw_on(rh_mode()) || d.storageMode != MTLStorageModePrivate || …) return nil;   // rh_place
```

Les trois seules occurrences de `Memoryless` sont des **gardes de refus** — preuve que le reste du
code est déjà écrit pour en rencontrer une, mais que rien n'en fabrique :

```
nvn_mtl.m:13284: if (… || t.storageMode == MTLStorageModeMemoryless || …) continue;   // chaîne de mips / snapshot d'attachement
nvn_mtl.m:16201: if (t.storageMode == MTLStorageModeMemoryless || t.pixelFormat == MTLPixelFormatInvalid) return;   // copie du present
nvn_capture.inc:285: if (mt.buffer || mt.storageMode == MTLStorageModeMemoryless) return;   // capture: pas de contenu à lire
```

#### 3.1.1 La question « resolve attaché ou passe séparée » — tranchée par le code

Hypothèse soumise : « `nvnCommandBufferDownsample` est une passe séparée **sauf si** `nvn_mtl.m`
contient déjà `resolveTexture` ou `MTLStoreActionMultisampleResolve` ». Verdict : **la conclusion est
juste, le test est faux, et le détail qui compte manque.**

```
$ grep -rn "resolveTexture|MultisampleResolve" engine/dm/gfx/nvn/
nvn_mtl.m:15357:  a.texture = s; a.level = sl; a.slice = sz0; a.resolveTexture = d; a.resolveLevel = dl; a.resolveSlice = dz0;
nvn_mtl.m:15358:  a.loadAction = MTLLoadActionLoad; a.storeAction = MTLStoreActionStoreAndMultisampleResolve;
$ grep -c "resolveTexture" engine/dm/gfx/nvn/nvn_mtl.m
1
$ grep -rn "MTLStoreActionMultisampleResolve\b" engine/dm/gfx/nvn/
(rien — la seule variante écrite est StoreAndMultisampleResolve)
```

Ces deux lignes sont **dans la passe que le Downsample fabrique pour lui-même**, pas dans une passe
de jeu. La chaîne complète, enregistrement puis rejeu :

```
hle_nvn.c:3715  static void rec_downsample(…)                       // nvnCommandBufferDownsample / …TiledDownsample / …TextureView (3724-3732)
hle_nvn.c:3716-3722:  p_copy_t2t *o = REC_SNAP(c, OP_COPY_T2T, …); … o->flags = DM_COPY_RESOLVE;
nvn_obj.h:255   #define DM_COPY_RESOLVE 0x40000000                 // « recorded as a texture copy so everything else treats it as one »
nvn_mtl.m:15335 if (c->flags & DM_COPY_RESOLVE) { …                 // copy_t2t_enc
nvn_mtl.m:15352-15359: rp_end(); … MTL4RenderPassDescriptor *rp = [MTL4RenderPassDescriptor new];
                       a.texture = s; a.resolveTexture = d; a.loadAction = MTLLoadActionLoad;
                       a.storeAction = MTLStoreActionStoreAndMultisampleResolve;
                       ser_gate(); enc_r_end(enc_r_begin(rp));
```

Donc : le jeu appelle une **commande explicite** (`nvnCommandBufferDownsample`), l'interface
l'enregistre comme un **copy texture→texture** porteur d'un drapeau hôte, et le rejeu **ferme la passe
courante** (`rp_end()`), puis ouvre une passe d'un seul attachement qui charge la surface multisample
et la résout. Aucune passe de jeu ne pose de `resolveTexture` : dans le chemin NVN il n'existe
**aucun** resolve attaché à la passe qui dessine. (Le backend Vulkan, lui, en attache un pour de vrai —
`vk/hle_vk.m:1369` `ca.resolveTexture = fb->v[r]->tex` avec `MultisampleResolve` quand le store Vulkan
est `DONT_CARE` — c'est un autre chemin, et un grep sur tout l'arbre y trouverait « resolveTexture »
sans que cela dise rien du NVN.)

Trois conséquences que l'hypothèse ne dit pas, et qui décident de la faisabilité :

1. **La surface MSAA doit survivre entre deux passes, en mémoire.** Le rejeu fait
   `loadAction = Load` sur la source : à l'instant du resolve, le contenu multisample est relu depuis
   la mémoire private parce que la passe qui l'a dessiné est terminée. C'est exactement ce qu'un
   stockage memoryless interdit.
2. **Le rejeu demande un *store* de la surface MSAA** (`StoreAndMultisampleResolve`, jamais
   `MultisampleResolve` seul). Une texture memoryless n'a pas de mémoire où écrire : seule la forme
   `MultisampleResolve` (sans store) est utilisable, donc celle que le moteur n'écrit pas.
3. **Même le repli « blit » est fermé** : à échantillons égaux, `copy_t2t_enc` (15336) fait un
   `enc_b_copy_texture(blit(), …)`. Apple interdit les blits sur une memoryless : « The only way to
   populate such resource is to perform rendering operations on it. Blit operations are disallowed. »
   (`Metal.framework/Headers/MTLResource.h`, `MTLStorageModeMemoryless`).

Bascule A/B naïve (« passer `tex_desc` en memoryless et comparer les images ») : le resolve lirait du
contenu indéfini **sur toutes les cibles MSAA**, et le build A serait cassé avant d'être mesuré. La
seule forme correcte est **de replier la résolution dans la passe qui dessine** (attacher
`resolveTexture` + `storeAction = MultisampleResolve` sur la passe de jeu), ce qui est un changement de
structure, pas un changement de `storageMode`.

#### 3.1.2 Ce qui manque, et pourquoi aucun patch de bascule n'est proposé ici

`tex_desc()` (3197) reçoit un mode d'allocation ; `tex_mtl_()` (4988) crée la cible sur le device au
lieu de `rh_place()` ; `attach()` (5920) attache sans décider des actions, et c'est `rp_begin_ex_`
(5967-6002) qui les pose — c'est là que la règle « `defined`, pas `storageMode` » s'écrit ;
`sd_finish()` (12721) est déjà
le bon point pour la décision de store (`dead ? DontCare : Store`) ; `rh_place()` (541) doit exclure
explicitement une cible memoryless (elle l'exclut déjà par `!= Private`) ; le tracker 2 frames se
branche sur `nvn_dirty.c`/`g_fb_pass` (13319). S'y ajoute, pour le MSAA, le repli du resolve dans la
passe — donc dans `rp_begin_ex_` (5952) et dans `rec_downsample`/`copy_t2t_enc`, pas seulement dans
l'allocation.

**Ce qui est produit ici** : `engine-patches/0541-nvn-memoryless-audit.patch`, **audit seulement** —
le commutateur `DM_MEMORYLESS_AUDIT` et la trappe qui compte et nomme. Aucun `storageMode` n'y change.
La conception exécutable qui le rend lisible, et qui dit où la bascule devra se faire, est en §3.1.3.

`MTLStorageModeMemoryless` est déclaré `API_AVAILABLE(macos(11.0), …)` dans l'en-tête du SDK (donc
« indisponible sur macOS », écrit dans une version antérieure de ce document, était trop fort) ; mais
le simulateur iOS rend avec le GPU du Mac et **aucun** chemin du moteur ne l'exerce : le mode reste non
vérifiable hors appareil, et une promotion à tort ne plante pas — elle rend du contenu indéfini, le bug
le plus coûteux à diagnostiquer sur un jeu commercial.

#### 3.1.3 memoryless — conception exécutable

Cette section est la spécification à implémenter (pas le code) : l'audit de 0541 mesure exactement les
grandeurs qu'elle nomme, et le protocole de §3.1.5 décide avec ces mesures.

**A. Le contrat, et ce qu'il interdit.** Une texture memoryless n'a ni mémoire GPU ni mémoire CPU :
son contenu vit dans les tuiles de la passe qui l'écrit, « undefined and does not persist », les blits
sont interdits (MTLResource.h, ci-dessus). Donc, pour un intervalle donné :

| Opération sur la cible | Memoryless | Conséquence pour le moteur |
|---|---|---|
| `loadAction = Clear` | permis | la passe définit le contenu, rien n'est lu |
| `loadAction = DontCare` | permis | contenu perdu à l'entrée ; la passe ne lit rien |
| `loadAction = Load` | **interdit** | la cible doit être `Private` pour cette passe |
| `storeAction = DontCare` | permis | contenu perdu à la sortie |
| `storeAction = MultisampleResolve` | permis | **seule** façon de faire sortir un contenu |
| `storeAction = Store` / `StoreAndMultisampleResolve` | **interdit** | la cible doit être `Private` |
| blit / copie depuis la cible | **interdit** | idem, ou replier la copie dans la passe |

Conséquence de conception : **memoryless n'est pas un attribut de texture, c'est un attribut
d'intervalle** [passe qui écrit → passe qui lit]. Une cible peut être memoryless pour la frame N et
`Private` pour la frame N+1 sans que rien ne casse, à condition que la décision soit prise **à
l'allocation** (le `storageMode` est immuable) et que l'intervalle soit vide.

**B. Machine à états, par cible et par (niveau, tranche).** Un enregistrement par identité de stockage
(voir D) :

```
état        0 OFF        Private, jamais observée (défaut de tout le moteur aujourd'hui)
            1 OBSERVE    Private, on compte ce qui la touche (frames 0 à 2)
            2 CANDIDATE  3 frames propres consécutives : promotion autorisée à la frame suivante
            3 MEMORYLESS  allouée sans mémoire pour la frame en cours
            4 DEMOTED     Private jusqu'à la fin de la session, avec une raison écrite une fois
```

- **Frames 0, 1 et 2 : jamais de promotion.** Le masque d'observation n'est pas encore stable (un jeu
  charge, Change de scène, redimensionne sa cible dynamique : la frame 0 d'une scène n'est pas la
  frame 0 du jeu). La première promotion possible est donc à la frame 3, après **3 frames propres**
  (0, 1, 2) sans un seul bit `OBS_*` et sans un seul `[RED]`. `mla_frame()` de 0541 implémente cette
  horloge et n'imprime le point de promotion qu'à la 3ᵉ frame propre consécutive.
- **Le masque `OBS_*`** (un bit par observation ; tout bit armé interdit CANDIDATE pour la session,
  et dégrade immédiatement si la cible est déjà MEMORYLESS) :

  | bit | posé par | pourquoi il disqualifie |
  |---|---|---|
  | `OBS_SAMPLE` | bind en slot texture (state_op, `OP_BIND_TEX`) | une texture échantillonnée doit avoir un contenu lisible |
  | `OBS_COPY_SRC` | `copy_t2t` / `copy_t2b` source (hors `DM_COPY_RESOLVE`) | blit interdit sur memoryless |
  | `OBS_RESOLVE_LATER` | `copy_t2t_enc` avec `DM_COPY_RESOLVE` sur une cible écrite par une **autre** passe | c'est le cas MSAA actuel : contenu relu en mémoire |
  | `OBS_CPU` | `WriteTexels`, `mtl_read_texels`, capture (`nvn_capture.inc:285`) | pas de mémoire à lire ni à écrire |
  | `OBS_PRESENT` | `mtl_present` / `DM_NVN_SHOT` / `DM_CAPTURE` | la swapchain doit exister en mémoire |
  | `OBS_IMAGE` | bind en slot image `rw`/atomique (`image_prepare`, 11790) | écriture de shader hors passe : contenu non tuilé |
  | `OBS_ALIAS` | une autre `NVNtexture` sur les mêmes octets (voir D) | promouvoir l'une déplace les octets de l'autre |

- **Promotion** : à la frontière de frame, si `clean_frames >= 3` et `obs_mask == 0`, l'état passe à
  CANDIDATE ; la frame suivante alloue la cible en memoryless (une fois par frame, pas par passe).
  Tout `[RED]` de la trappe remet `clean_frames = 0` et l'état à OBSERVE. C'est la règle que
  `mla_frame()` de 0541 implémente déjà (3 frames propres, remise à zéro sur faute).
- **Dégradation** : un bit `OBS_*` armé sur une cible MEMORYLESS la fait passer DEMOTED **à la
  prochaine allocation** (le `storageMode` ne se change pas) ; la frame en cours reste memoryless si
  ses passes sont légales (voir E, le garde de passe), sinon elle est rendue en Private dès la
  première passe de la frame suivante. Compteur `demotions` + une ligne `[RED]` nommant le bit et
  l'opération.

**C. Règles load/store, dérivées de `depth_defined` / `stencil_defined` — pas du `storageMode`.**
Le mode de stockage ne dit rien de ce qu'une passe peut charger : c'est l'**état de définition** du
plan (profondeur et stencil séparément, comme `sd_att` les sépare déjà — `nvn_mtl.m:5485` : « depth: 0
color 1 depth 2 stencil ») qui le dit. Deux booléens par (cible, niveau, tranche) :

```
depth_defined   = le plan profondeur de ce niveau/tranche contient un contenu qu'un Load rendrait
stencil_defined = idem pour le plan stencil
```

Mis à jour par, et seulement par :

| événement | effet |
|---|---|
| allocation / promotion memoryless | `false` (une memoryless neuve n'a rien) |
| passe avec `loadAction = Clear` sur ce plan | `true` après la passe |
| passe avec `storeAction = Store` sur ce plan | `true` après la passe (Private seulement) |
| passe avec `storeAction = DontCare` sur une cible **Private** | inchangé (les octets restent, cf. `udc_on()`, 5494) |
| passe avec `storeAction = DontCare` sur une cible **memoryless** | `false` (les tuiles sont perdues) |
| écriture GPU hors passe (clear_tex, copie, image) | `true` sur la région écrite, par conservatisme le plan entier |
| upload CPU (`WriteTexels`) | `true` |

Règles qui en découlent, dans cet ordre, à chaque attachement (`attach`, 5920, et `rp_begin_ex_`, 5952) :

1. `loadAction` : `Clear` si le jeu clear **ou** si `!defined` (charger un plan non défini n'a pas de
   sens : le contenu rendu serait indéfini de toute façon) ; `DontCare` si `defined` mais que la
   passe couvre la cible sans la lire (écriture pleine, sans blend ni test — la preuve de couverture
   existe déjà, `nvn_cover.h`) ; `Load` seulement si `defined`, que la passe lit un contenu partiel
   (blend, test depth/stencil, scissor partiel) **et** que la cible est `Private`. Pour une cible
   memoryless, `Load` n'est jamais légal → l'attachement doit être refusé (garde de E), la cible
   rendue `Private` pour cette frame.
2. `storeAction` : `DontCare` si personne ne lit après (règle `dead` de `sd_finish`, 12730, déjà en
   place) ; `MultisampleResolve` si une cible de resolve est attachée ; `Store` **seulement** si la
   cible est `Private`. Une cible memoryless qui aurait besoin d'un `Store` n'est pas éligible.
3. **Profondeur et stencil sont deux décisions**, même sur un `Depth32Float_Stencil8` : le code actuel
   attache la **même** texture aux deux slots et prend `loadAction` de `R.clear_d` / `R.clear_s`
   (5984-6003), donc un plan stencil jamais défini est chargé quand même. Une cible memoryless dont un
   seul plan est défini doit soit ne pas être memoryless, soit être attachée avec un `DontCare`
   explicite sur le plan non défini — ce que `MTLRenderPassDescriptor` permet (deux slots, un
   `texture` chacun) mais que le moteur ne fait pas aujourd'hui. C'est le seul endroit où la règle
   « définie, pas storageMode » change une ligne existante.

**D. Suivi par (pool, offset, size), et l'alias qui disqualifie.** `tex_t` porte déjà l'identité de
stockage : `pool` (`pool_t *`), `off` (`int64_t`), et `L.size` (`nvntexlayout.size`, octets totaux)
— `nvn_obj.h:39-43`. La clé du tracker est donc `(pool, off, L.size)` **plus** l'objet Metal
(`id<MTLTexture>`), pas le `serial` : le `serial` identifie un *objet NVNtexture*, que le jeu peut
copier par valeur (`nvn_obj.h:42`), et deux sérialisations distinctes sur les mêmes octets sont une
seule texture Metal.

L'alias est déjà instrumenté par le moteur : `nvn_owner.h:80` `typedef struct { uint64_t pool;
int64_t off; nvn_texdesc d; } alias_key` — la table de partage résout deux `NVNtexture` de **même
description** sur les mêmes octets en **une** texture Metal (`own_alias_publish`), et
`own_alias_at_locked(pool, off, ^(k, o){…})` énumère les descriptions qui commencent à cet offset.
Règle :

- deux clés au même `(pool, off)` avec un `d` **différent** (taille, format, cible) : **disqualification
  des deux** (`OBS_ALIAS`) — promouvoir l'une sortirait les octets que l'autre lit ;
- même description, sérialisations différentes : une seule texture Metal → la promotion suit
  **l'objet**, et l'enregistrement doit être tenu par objet ; compter `alias_same` sans disqualifier ;
- l'appel `own_alias_at_locked` prend `g_smu` : il se fait **hors** du chemin de passe (à l'allocation,
  ou au point de promotion d'une frame), jamais dans `sd_finish` — l'ordre de verrouillage n'est pas
  vérifiable sans build (c'est la raison pour laquelle 0541 se limite à l'alias intra-frame, cf. son
  en-tête).

**E. Le point de bascule défensif.** Un seul endroit décide, et un seul vérifie :

- **Décision : l'allocation.** `tex_mtl_()` (4988) est le seul endroit où un `MTLTextureDescriptor`
  devient une texture ; c'est là (et dans `tex_desc()`, 3197, pour `d.storageMode`) que l'état du
  tracker est lu. Une cible MEMORYLESS est créée `storageMode = Memoryless`, `usage = RenderTarget`
  (jamais `ShaderRead`, jamais `PixelFormatView`), hors `rh_place()` (qui refuse déjà tout ce qui
  n'est pas `Private`, 542). Tout ce qui n'est pas explicitement MEMORYLESS reste `Private` : la
  valeur par défaut du moteur ne change pas.
- **Garde : avant l'ouverture de la passe.** Dans `rp_begin_ex_`, après `attach()` et avant
  `ser_gate(); enc_r_begin(pd)`, une fonction lit les actions décidées et les `defined` : une cible
  memoryless attachée avec `Load`, avec `Store`, ou un plan non défini chargé → **elle n'est pas
  attachée memoryless**. Comme le `storageMode` est immuable, la garde ne répare pas la frame en
  cours : elle **compte** (`guard_refusals`), écrit une ligne `[RED]` nommant la passe et l'action, et
  marque la cible DEMOTED pour l'allocation suivante. C'est volontairement défensif : une promotion
  ratée coûte une frame de contenu indéfini, jamais une session.
- **Interdits structurels** (à écrire comme des invariants, pas comme des espoirs) : pas de
  `tex_upgrade()` sur une memoryless (la copie de l'ancienne texture est un blit) ; pas de
  `rh_heap`/`rh_place` ; pas de `setPurgeableState` ; pas de vue de format ; pas de cible de DLSS ni
  d'upscaler (ce sont des entrées/sorties lues par un autre pass).

**F. Ce que l'audit de 0541 apporte à cette conception** — un chiffre par règle, sans rien changer :

| compteur `[mla]` | règle de la conception | lecture attendue |
|---|---|---|
| `att` / `att_msaa` | y a-t-il des cibles MSAA à promouvoir ? | > 0 sur les jeux qui résolvent |
| `store_msaa` | (b) aucun store : le rejeu en demande un aujourd'hui | > 0 ⇒ promotion impossible en l'état |
| `resolve_later` | `OBS_RESOLVE_LATER` : resolve dans une autre passe | ≈ `resolve` ⇒ il faut replier le resolve |
| `resolve_same` | resolve dans la passe qui a écrit | **0** attendu par construction (§3.1.1 : aucune passe de jeu n'attache de resolve) — c'est le chiffre que le volet 1 doit confirmer, pas un résultat |
| `load_undef` | (a) aucun Load non défini | > 0 ⇒ ces passes ne peuvent pas être memoryless |
| `alias` / `alias_same` | D | alias « taille différente » = disqualification |

#### 3.1.4 Le lookahead borné et la fusion du resolve (Q7)

La question Q7 demandait si `rp_end()` doit être différé jusqu'à voir la commande suivante, et si le
moteur a déjà une file d'opérations. Réponses, dans l'ordre.

**1. Non, `rp_end()` n'est pas différé — le lookahead se fait à l'ouverture.** Metal fixe
`resolveTexture` et `storeAction` dans le `MTLRenderPassDescriptor`, c'est-à-dire **avant**
`renderCommandEncoderWithDescriptor:`. Un resolve découvert à la fermeture arriverait trop tard : on ne
peut pas ajouter une attache de resolve à un encodeur déjà créé. Le moteur doit donc savoir, au moment
d'ouvrir la passe (au premier draw), si elle se terminera par un resolve de sa cible. C'est un
**pre-read**, pas un post-read.

**2. La file d'opérations existe déjà.** Le rejeu NVN est enregistré puis rejoué ; `op_cursor` /
`op_next` (`nvn_mtl.m:15834-15866`) savent avancer dans le flux en suivant `OP_JUMP`, `OP_CALL`,
`OP_END` et la pile de retour, avec des bornes dures. Plusieurs lookaheads s'en servent déjà :
`csh_dispatch_ahead` (17896, garde 4096 ops), `lc_keeps` (17806, la liste des ops d'état qu'un clear
en attente peut traverser), `vis_need_scan` (15876, 20 000 ops), `pso_predict_rest`, `ixc`/`wide`.
Ce qui manque n'est donc **pas** un scanner : c'est la décision de resolve et le câblage du descripteur.
La réponse à « 10 jours ou 2 mois » est : **des semaines, pas des mois** — un seul nouveau parcours
borné, pas une seconde file.

**3. L'algorithme, en trois temps.**

```
A. pré-lecture avant rp_begin (celle de Q7.1)
   curseur = g_exec_next (l'op qui suit le SET_RT / l'état courant)
   répéter, au plus 64 ops :
       op = op_next(curseur)
       si op ∈ état non exécutant (sous-ensemble de lc_keeps : SET_RT, SCISSOR, BIND_*,
                                  VIEWPORTS, STENCIL, POLY_OFFSET, PUSH_CONST, BARRIER sans
                                  bits, … ; un CLEAR_* n'en fait pas partie, il est exécutant)
           continuer
       sinon arrêter
   → le premier op exécutant est un Draw/DrawIdx : une passe s'ouvre ;
     Dispatch / Copy / Clear / Discard / Present : pas de passe (le SET_RT reste de l'état).

B. pré-lecture du resolve (celle qui décide la fusion)
   depuis ce premier Draw, avancer tant que l'op ne peut pas terminer la passe :
       Draw, DrawIdx, et le même ensemble d'ops d'état non exécutantes
   s'arrêter au premier Dispatch / Copy / Clear / Discard / Present, ou sur
       OP_MULTI_DRAW (un scan spéculatif ne traverse pas un draw indirect vivant),
       OP_BARRIER avec bits != 0,
       OP_CALL dont la pile dépasserait 8,
       SET_RT qui change les attaches.
   au plus 256 ops ; borne atteinte = pas de fusion (conservateur, comme les scans existants).
   si l'op d'arrêt est OP_COPY_T2T + DM_COPY_RESOLVE, et que sa source est l'attache MSAA de la
   passe et que sa destination satisfait C4, c'est le resolve à fusionner.

C. à rp_begin, pour le slot concerné seulement
   a.resolveTexture / resolveLevel / resolveSlice = destination du Downsample
   a.storeAction = MTLStoreActionStoreAndMultisampleResolve
   le rejeu saute l'OP_COPY_T2T fusionné (compté, une ligne) ; aucune passe séparée, aucun Load.
```

Pourquoi B doit passer sur les draws alors que A s'arrête au premier : A ne cherche qu'à savoir si une
passe s'ouvre ; B cherche la **fin** de cette même passe, et les draws en font partie. Les deux
parcours partagent le même sous-ensemble d'ops d'état et les mêmes bornes dures.

**4. Ce que le scan doit refuser** (tout refus = pas de fusion, jamais une supposition) :

* un `SET_RT` intermédiaire : il termine la passe, la cible n'est plus celle du resolve ;
* `OP_BIND_TEX`/`OP_BIND_TEX1` liant la cible MSAA comme texture échantillonnée **dans** la passe :
  elle serait lue avant d'être résolue ;
* un `OP_BARRIER` avec des bits non nuls, un `OP_MULTI_DRAW`, une pile de retour > 8 : le flux n'est
  plus linéaire, le scan ne peut pas prouver l'adjacence ;
* tout `Dispatch`/`Copy`/`Clear`/`Discard`/`Present` entre le dernier draw et le resolve (Q7.2) : Metal
  ne peut pas garder un encodeur de rendu ouvert à travers un autre encodeur. `DM_NVN_CS_HOIST`
  déplace certains dispatches **avant** la passe quand il prouve leur indépendance, mais un dispatch
  qui reste sur place interdit la fusion ;
* `nvnCommandBufferTiledDownsample` (Q7.3) : il enregistre le même `OP_COPY_T2T` + `DM_COPY_RESOLVE`
  (`hle_nvn.c`, `rec_downsample`), donc il suit la même règle ; s'il est émis tuile par tuile, chaque op
  est jugée seule et seule celle qui couvre le niveau entier peut fusionner. Une région partielle
  (`NVNcopyRegion` ≠ niveau complet) ne peut pas devenir un `storeAction` : refus.

**5. Les six conditions d'éligibilité à la fusion du resolve.** Une cible MSAA couleur `S` de la passe
`P`, résolue vers `D` par un `Downsample`, ne fusionne que si **les six** tiennent :

| # | Condition | Où le code la lit |
|---|---|---|
| **C1** | `P` écrit `S` (attache couleur, au moins un draw), `S.sampleCount > 1`, et aucune autre passe n'écrit `S` entre `P` et le resolve. L'identité est `(pool, off, L.size)` + l'objet Metal, pas le `serial` (deux sérialisations peuvent partager une texture, cf. D). | `sd_att`, `own_alias_*`, le tracker de §3.1.3 D |
| **C2** | `S` entre dans `P` avec `loadAction = Clear` ou `DontCare`, **jamais** `Load`. | `attach()` / `rp_begin_ex_`, `depth_defined` de C |
| **C3** | `S` n'a **aucun autre lecteur** : pas de bind texture après `P`, pas de source de copie, pas de `WriteTexels`/capture. Le resolve est son seul consommateur. | `mla_att`/`mla_resolve` de 0541, `sd_need` |
| **C4** | `S` et `D` ont **exactement** la même géométrie : `S.width >> sl == D.width >> dl`, idem hauteur, mêmes indices de niveau/tranche, **niveau entier** (pas de région partielle) ; `S.sampleCount > 1`, `D.sampleCount == 1` ; même `MTLPixelFormat`. | `copy_t2t_enc` (19390-19420) refuse déjà les autres cas |
| **C5** | Le premier op exécutant après le dernier draw de `P` est **ce** resolve : aucun Dispatch/Copy/Clear/Discard/Present, aucun barrier à bits, aucun `SET_RT` entre les deux. | le scan B ci-dessus |
| **C6** | Le slot est **indépendant** : la fusion ne change que le `storeAction` de ce slot ; tous les autres slots de `P` gardent le leur, et aucun autre slot n'attache un resolve dont la destination n'a pas sa taille. | `setColorStoreAction:atIndex:`, `setDepthStoreAction:`, `setStencilStoreAction:` (`sd_finish`, 15890-15910) |

**6. Règles multi-cibles.** Une passe peut attacher jusqu'à huit couleurs, une profondeur et un
stencil ; chacune a **son** `storeAction` et **son** resolve, et la fusion est décidée **par slot** :

* un slot qui remplit C1-C6 reçoit `StoreAndMultisampleResolve` ; les autres gardent `Store` ou
  `DontCare` — la décision `dead` de `sd_finish` continue de s'appliquer à eux, indépendamment ;
* **pas de resolve entre dimensions différentes** : `resolveTexture` doit avoir la taille de la source
  (Metal le refuse sinon). Le moteur a déjà ce chemin pour les cas réels (une cible 1920×1080 4x vers
  une 1280×720 : texture de transit privée puis blit non mis à l'échelle, `copy_t2t_enc`), mais ce
  chemin **n'est pas fusionnable** : il restera une passe séparée, et la cible reste `Private` ;
* profondeur et stencil sont **deux slots et deux décisions**, même sur un `Depth32Float_Stencil8` :
  fusionner le resolve couleur ne dit rien du plan profondeur, et un plan stencil non défini ne doit
  jamais être chargé pour rendre le slot couleur éligible ;
* une cible qui est aussi destination d'un autre slot (même texture attachée deux fois, ou resolve
  croisé) est disqualifiée : deux `storeAction` contradictoires sur les mêmes octets.

**7. Ce que ce passage n'écrit pas.** Aucun code de fusion : `0541` reste un **audit** (compteurs
`resolve_same`/`resolve_later`, aucune action changée). L'ordre reste celui de §3.1.3 : d'abord les
chiffres `[mla]` sur appareil, ensuite un patch séparé qui ajoute le scan B et le câblage C. Tant que
`resolve_same` n'est pas mesuré > 0 sur un jeu, la fusion n'est pas une conception validée, seulement
une conception exécutable.

*(Mise à jour du 2026-11-28, nuit : le scan B et le câblage C sont construits par `engine-patches/0542` —
d'abord étroit, un seul draw avant le Downsample, puis élargi à tous les draws de la passe et à plusieurs
attachements : §3.1.7. Ce qui y diffère de l'esquisse ci-dessus : le scan traverse `OP_MULTI_DRAW` et les
barrières quand il prouve qu'ils ne coupent pas la passe, son plafond est 4096 ops et non 256, et C2 / C3 ne
sont pas des conditions de la fusion elle-même — un `Load` de la cible ou un lecteur après le resolve ne
changent pas ses octets ; ce sont des conditions de 0543, la promotion memoryless, qui les vérifie à part.)*

#### 3.1.5 Le protocole de preuve, en deux volets

**Volet 1 — audit runtime (aucun changement de rendu).** Sur appareil, un jeu à la fois :

```sh
# l'app lance le jeu avec, dans son environnement (Documents/env.txt ou le lanceur Mac) :
DM_MEMORYLESS_AUDIT=2        # 1 = compteurs, 2 = compteurs + une ligne [RED] par cas fautif (64 max)
```

On lit la ligne `[mla]` toutes les 300 frames et les `[RED] memoryless audit: …`. **Règle de
décision, écrite d'avance** : si `resolve_same == 0` et `resolve_later ≈ resolve` sur les trois jeux
testés, alors la bascule `storageMode` seule est **exclue** (le resolve relit une surface qui n'existe
plus) et le patch suivant doit être **le repli du resolve dans la passe**, pas la promotion. Si au
contraire un jeu montre `resolve_same > 0` et `store_msaa == 0` sur ses cibles MSAA, la promotion est
mesurable sur ce jeu-là, et seulement là.

**Volet 2 — A/B déterministe (`DM_DETCLOCK` + `DM_NVN_SHOT`).** Le moteur sait déjà rendre deux
passes comparables octet pour octet : « `DM_DETCLOCK=<step ns>` … frame N in a run is byte-for-byte
comparable between two passes of the same replay (the foundation of byte-for-byte picture proof) »
(`hle_os.c:45-48`), et l'entropie devient un flux à graine fixe (`hle_os.c:121`). Le protocole, avec
A = build sans promotion, B = build avec (ou `DM_MEMORYLESS=0/1` quand il existera) :

```sh
export DM_DETCLOCK=16666667 DM_DETCLOCK_PACE=1 DM_NVN_SHOT=600,900,1200:/tmp/ab/%d.png
# DM_DETCLOCK=16666667 = 1/60 s par present ; DM_DETCLOCK_PACE=1 fait que chaque frame dure au moins
# un pas, pour que le chargement de fond suive (hle_nvn.c:1965, le même réglage que la porte à captures).
# DM_NVN_SHOT compte les PRESENTS (g_present_n), pas les frames de jeu : les deux passes doivent
# présenter le même nombre de fois avant la capture, sinon on compare deux instants différents.
# Un jeu qui recadre sa fenêtre demande DM_NVN_SHOT_OUT=<W>x<H> (env_switches.tsv:237).
```

Ordre obligatoire, et c'est le point que la plupart des A/B sautent :

1. **Contrôle A/A′** : deux exécutions du **même** build, même environnement. Les captures doivent
   être identiques (`shasum -a 256`). Sinon rien de ce qui suit n'est lisible — et l'écart doit être
   expliqué avant de toucher à B (chargement asynchrone, shader compilé à la volée, `DM_DETCLOCK`
   absent).
2. **A/B** : mêmes indices de present, mêmes réglages. Comparaison :
   `shasum -a 256 /tmp/ab-a/*.png /tmp/ab-b/*.png` ; si les PNG diffèrent, comparer les pixels
   décodés (`sips -s format bmp … --out …` puis `cmp`), jamais l'œil.
3. **Mémoire** : `DM_MEMSTAT=<tsv>` dans les deux passes (une ligne par seconde : empreinte, octets
   Metal alloués, résidents par classe). Le gain attendu est là, pas dans les images.
4. **Verdict** : images identiques **et** octets alloués en baisse → promotion valide pour ce jeu ;
   une seule différence de pixel → la cible retourne `Private` (DEMOTED) et le jeu est noté ; pas de
   baisse d'octets → la promotion ne sert à rien, on la retire.

Le volet 2 ne s'exécute **que sur appareil** : sur Mac, ni le mode ni le gain ne sont exerçables ; seul
le volet 1 y a un sens (les compteurs sont du CPU), et il n'y prouve que les règles, pas le rendu.

> **Remplacé par 0544 pour la comparaison d'images** : la capture A/B se fait désormais en **un seul run**
> (`DM_NVN_MEMLESS_AB=<N>` : B = frame N, A1-A3 = N+1..N+3 privées), ce qui supprime la dérive entre deux
> lancements, et `ab-check --memless-ab` lit ses fichiers directement (§3.1.6, `docs/MEMORYLESS-PROOF.md`).
> Le contrôle A/A′ y est la porte P0 (A1 contre A2). `DM_MEMSTAT` reste la mesure du gain mémoire.

#### 3.1.6 Ce qui est construit (0543, 0544) — et ce qui est mesuré (2026-11-28, M1 Pro, macOS 27.3)

**Construit.** Deux patchs, appliqués après 0542 et avant 0550, désactivés par défaut (en-têtes complets
dans les fichiers, lignes et hooks compris) :

* `engine-patches/0543-nvn-memoryless-depth.patch` — `DM_NVN_MEMLESS=1`. La machine à états de §3.1.3 B,
  **indexée par la plage physique** `(NVNmemoryPool, offset, size, format, width, height, samples)`, jamais
  par le pointeur `NVNtexture*` : OBSERVE → MEMLESS (promotion) → PRIVATE (rétrogradation,
  `permanently_private`) ; OBSERVE → PRIVATE (rejet, pour la session, avec sa raison). Portée : Depth16 /
  Depth32F / D24S8 / D32FS8 (Metal Depth16Unorm, Depth32Float, Depth32Float_Stencil8), 2D ou 2D
  multisample, un niveau, une couche, pool GPU-only physique, attachée telle quelle (aucune vue), texture
  privée seule dans son allocation ou son tas recyclé ; une cible couleur 4x n'entre que si 0542 fusionne
  son resolve dans la passe (stockée `MultisampleResolve`, jamais `StoreAndMultisampleResolve`). Deux
  validités par plan : celle du jeu (`g_dv`/`g_sv` : 1 dès qu'une passe écrit ou efface le plan, 0 quand
  une autre surface est attachée sur la plage, jamais 0 pour un store `DontCare`) et celle de la mémoire
  (`h_dv`/`h_sv`). Un `Load` d'un plan que le jeu n'a jamais écrit n'est pas une lecture : le jumeau le
  prend `DontCare` (D24S8 dont aucun draw n'écrit le stencil : stencil `DontCare`/`DontCare`).
  Interception de toute relecture : passe qui charge un plan écrit, ID de texture sur les octets
  (`mtl_reg_tex`, et un balayage des enregistrements à la première vue de la plage — un shader ne peut
  échantillonner une texture, par handle, en bindless ou par table de pool, qu'à travers un ID), toute
  résolution de texture d'un shader (`tex_fast_rid` : liaisons des stages vertex / fragment / compute,
  handles 32 bits lus d'un UBO `NVN_RB_TEXU`, TEXD, TEXA, images, tables), copies (`copy_t2t` y compris un
  Downsample dans une passe à lui, `copy_t2b`, `copy_b2t`), `clear_tex`, lectures / écritures CPU, entrées
  DLSS, et — une fois promue — un op plus loin dans la même soumission qui la relit (pré-lecture
  `mlz_ahead`, 4096 ops). Promotion après **3 frames propres** (au plus tôt à la frame 3), à la prochaine
  passe qui peut prendre le jumeau, **avant l'ouverture de son encodeur** : jumeau `Memoryless` créé
  (`usage = RenderTarget` seul, **jamais** dans un residency set), texture privée **libérée** des tables du
  moteur (`own_alias_release_locked`, `nvn_owner.m` : comme une cible que la passe RT_DEAD libère).
  Tout autre chemin qui redemande la texture en refait une privée (mise à zéro) : la réallocation
  synchrone en privé, et la plage devient privée pour la session ; à l'ouverture d'une passe c'est sans
  perte si la passe efface, à un op hors passe (une copie d'une soumission plus tardive) le contenu de la
  frame est perdu, compté « lossy », en `[RED]` — et avec `DM_MEMORYLESS_AUDIT` le processus s'arrête là.
  `pass_split_try` ne coupe pas une passe qui tient un jumeau. Le « `g_rce` » du blueprint n'existe pas :
  l'encodeur de rendu ouvert est `g_enc`, et `sub_cut` sort déjà tant qu'il est ouvert ; c'est
  `pass_split_try` qui ferme une passe pour couper, et c'est lui qui est gardé. Compteurs dans la ligne
  `[memless]` (frame 2 puis toutes les 300) : `memless_passes`, `saved_bytes`, promotions, rétrogradations
  (avec raison, « lossy » à part), plages gardées privées (avec raison).
* `engine-patches/0544-nvn-memless-ab-capture.patch` — `DM_NVN_MEMLESS_AB=<N>` (+ `DM_NVN_MEMLESS_AB_DIR`) :
  §5.1.3 du blueprint. Frame N = B, N+1/N+2/N+3 = A1/A2/A3 dessinées privées (chaque cible promue y
  retrouve un jumeau privé, `ab_backup_priv_tex`, rendu à la frame N+4), copie GPU du **crop de présent**
  (`present_crop_rect`) de chacune, fichiers écrits à la frame N+4 hors du chemin de rendu :
  `ab_shot_<frame>.png` + une ligne `[memless-ab]` par capture dans `log.txt` (`memless_passes`,
  `saved_bytes`, `demotions`, `rt_sig`, `crop`, `gpu_ms`, `gpu_t0_ns`/`gpu_t1_ns`, `gpu_ts`), puis `done`.
* `crates/hc-validate` lit ce que le moteur écrit : lecteur PNG sans dépendance (`png.rs` : CRC-32, zlib /
  Adler-32, inflate, filtres), journal (`memless_log.rs` : la dernière passe complète), et
  `ab-check --memless-ab <dossier>`. L'app affiche cette commande (`MemorylessCard.swift`,
  `MemorylessProof.abCheckCommand`) et ne dit plus que le moteur ignore `DM_NVN_MEMLESS_AB`.

**Refusé, avec sa raison (dans le code et l'en-tête de 0543)** : la purge (`setPurgeableState:Empty`)
comme moyen de rendre la mémoire — mesurée inutile et dangereuse (ci-dessous, H) ; `guest_valid = 0` sur
`nvnCommandBufferDiscardDepthStencil` — `hle_nvn.c` n'enregistre rien pour cette commande, et l'enregistrer
changerait ce que `GetCommandMemoryUsed` rend, dont les jeux dimensionnent leurs tas ; un tas de plusieurs
textures comme texture privée (rien n'est rendu en la libérant) ; l'alternance `DM_AB` de
`DM_NVN_MEMLESS` (une plage memoryless ne repasse pas privée sans perdre son contenu) ; les jumeaux
couleur pendant un diagnostic qui relit les attaches (`DM_NVN_MAGSCAN`, `TEXDUMP`, `TEXSNAP`).

**Mesuré sur ce Mac** (sorties complètes dans les en-têtes des patchs et `tools/metal-oracle/FINDINGS.md` §7c) :

| quoi | résultat |
|---|---|
| `scripts/build-host.sh device`, série 0401..0544 + 0550 | 0 fuzz pour chaque patch, **78/78**, exports 3331 → 3364 (aucune perdue ; +1 : `own_alias_release_locked`), `nvn_mtl.m` : les 65 mêmes avertissements, texte pour texte, qu'avant 0543/0544 |
| `scripts/build-host.sh simulator` | 73/78 comme avant : les 5 mêmes échecs, dont `nvn_mtl.m` (ligne 5, `MetalFX/MetalFX.h` absent du SDK simulateur, avant toute ligne des patchs) |
| `HOST_TESTS=1 scripts/build-host.sh device simulator` | les 68 auto-tests du moteur : **68 PASS, 0 FAIL** commutateurs éteints, et **68 PASS, 0 FAIL** avec `DM_NVN_MEMLESS=1` dans leur environnement (deux d'entre eux attachent une profondeur, `lazy_clear_order` et `readback`, et lisent le commutateur ; aucune de leurs cibles n'est dans la portée : rien n'est promu — la preuve que le commutateur laisse le reste intact ; l'exercice, c'est `t_memless`) ; `t_tiled_resolve`, `t_clear_msaa`, `t_pso_msaa`, `t_unwritten_store`, `t_image_attachment_store`, `t_attachment_capacity`, `t_dead_targets`, `t_lazy_clear_order`, `t_readback` repassent avec `DM_NVN_MEMLESS=1 DM_NVN_MS_FUSE=1 DM_MEMORYLESS_AUDIT=2`, et `t_ms_fuse` (0542 : 45 contrôles × 4) sur l'arbre avec 0543/0544 |
| `dm/gfx/tests/t_memless` (0543) | **819 contrôles, 0 échec** (820 sans la couche) × `DM_PSO_MTL4` 0/1 × `DM_NVN_ENC_THREAD` 0/1 sous `MTL_DEBUG_LAYER=1` + assert + `MTL_SHADER_VALIDATION=1`, puis une fois sans la couche ; chaque frame `memcmp == 0` contre le commutateur éteint ; relecture legacy `errorOptions = EncoderExecutionStatus` : `Completed`, `[cmdBuf logs]` vide. Cas 1 promu à la frame 3, texture privée sortie des tables ; une autre surface sur ses octets (R32F enregistrée à son offset) n'en lit rien et elle reste memoryless, la profondeur elle-même enregistrée après la promotion la rétrograde ; 1b : une 2048×2048 derrière une couleur 64×64, sa texture et son tas désalloués, **−18,0 Mo alloués** (43,1 → 25,2, sans la couche) ; 2 : enregistrée / rechargée → jamais promue, copiée dans la même soumission → rétrogradée avant l'encodeur (images et copie identiques), copiée dans une soumission suivante → rétrogradée à la copie, « lossy », la copie relit la texture refaite (la perte documentée) ; avec `DM_MEMORYLESS_AUDIT=1` le même cas s'arrête (SIGABRT, `[RED] memoryless audit …`) ; 3 : D24S8 stencil dans la passe → memoryless, stencil relu par la passe suivante → gardée privée, stencil jamais écrit → `DontCare`/`DontCare` ; 4 : 4x couleur fusionnée (0542) + 4x profondeur → les deux memoryless, texture résolue identique |
| contre-épreuve | le store du jumeau laissé à `Store` : refusé par la couche (« storeAction unsupported for Memoryless attachment ») |
| `dm/gfx/tests/t_memless_ab` (0544) | **58 contrôles, 0 échec** × 4 modes : 4 PNG décodés identiques, B `memless_passes=1 saved_bytes=33024`, A1-A3 0/0, `rt_sig` identique, `gpu_ms` présent ; `ab-check --memless-ab` → **VALIDATED** sur les 4 dossiers, **FAILED_TILE_CLUSTER** (« 256 pixels faux nets dans la fenêtre wx=5 wy=3 ») sur chaque copie dont B a un bloc 16×16 décalé de 60 |
| `cargo test --release --workspace` ; `scripts/package-ipa.sh device` + `scripts/verify-ipa.sh` | 195 binaires de test, **1 124 réussis, 0 échec**, 15 ignorés (dont les 9 nouveaux de `hc-validate`, `tests/memless_ab.rs`) ; IPA `iBuilderNX-20261128-195146.ipa` avec l'hôte de cette série embarqué (`host-prebuilt.dylib` : `DM_NVN_MEMLESS`, `DM_NVN_MEMLESS_AB`, `DM_NVN_MEMLESS_AB_DIR` dans ses chaînes), **20/20** |
| `tools/metal-oracle` G / H | la forme exacte (Metal 4, store différé, D32S8 sur deux slots, 4x + resolve) ≡ private, `memcmp == 0` ×9 ; memoryless dans un residency set : refusé ; `Empty` : 0,0 Mo d'empreinte rendue, commit refusé tant qu'une référence reste ; libération : −64,5 Mo ; jumeau memoryless : 0 octet |

**Pas mesuré, et pourquoi** : rien sur iPhone (aucun appareil ici) ni avec un jeu — donc ni quelles cibles
un vrai jeu laisse promouvoir (un jeu qui échantillonne sa profondeur, ou l'enregistre dans un pool de
textures, la garde privée par construction), ni la mémoire de tuile d'un jumeau sur Apple9 (A17 Pro ; le
M1 est Apple7), ni la comptabilité jetsam d'une texture libérée (le recyclage iOS libère un tas inactif en
2 s au plus, `nvn_rt_recycle.h`), ni le gain de bande passante et de temps GPU. Sous `MTL_DEBUG_LAYER`,
l'allocation du device ne baisse pas à la libération (la couche garde ce qu'elle a suivi) : la mesure
mémoire se fait sans elle. Le protocole qui mesurera tout cela : `docs/MEMORYLESS-PROOF.md`.

#### 3.1.7 La fusion élargie (0542, le scan sur toute la passe — 2026-11-28, nuit)

La première 0542 ne fusionnait que la passe dont le draw d'ouverture précède directement le Downsample :
presque jamais dans un jeu. Elle traverse maintenant **tous les draws** de la passe (directs, indexés,
indirects, indirects à compte) et leur état, et fusionne aussi **plusieurs Downsamples** d'attachements de la
même passe (les deux ou aucun). Comme la fusion ne peut pas être annulée une fois la passe ouverte (F_cancel),
la décision est prise à `rp_begin_ex_` par une **preuve** : l'état est rejoué en lecture seule jusqu'au
Downsample et remis exactement, chaque draw est jugé tel qu'il sera exécuté, et tout ce que le scan ne peut
pas prouver laisse le chemin d'aujourd'hui, mêmes octets. Règles complètes, lignes et sorties :
`docs/ENGINE-LOOKAHEAD.md` §6 et l'en-tête du patch. En bref :

| | refusé quand |
|---|---|
| lecture | un draw traversé lie (texture, image, texel buffer, ou handle TEXU lu d'un UBO, résolu comme `encode_args` et l'observateur de 0543) un ID qui recouvre une destination, ou un attachement de la passe (feedback) ; un handle que le scan ne peut pas résoudre (tables, ID non enregistré, mot couvert par une écriture en attente) |
| coupe de passe | tout ce que `draw_` ferait dans la passe et qui la fermerait (conversions indirectes, copies de multi-draw, attente d'un compte, flux non alignés, upgrade de vue de format, mises à jour inline différées en conflit, géométrie / tessellation / mesh / lignes larges / couches, écritures shader), une barrière `ORDER_INDIRECT_DATA` ou d'ordre après des écritures shader, la coupe `DM_NVN_PASS_SPLIT` atteignable avant le resolve |
| op | changement de cible, clear, copie, dispatch, compteur, événement, fence, mise à jour inline, fin de soumission, plafond de 4096 ops |
| resolve | les règles strictes de toujours (formats égaux, 1:1 au niveau, RenderTarget, pas de profondeur / stencil / entier / couches / 3D) ; une destination sur le stockage d'un attachement de la passe ou d'une autre destination |

Une revue externe (Gemini) a posé trois règles ; vérifiées contre le code, les trois s'appliquent
(détail : `docs/ENGINE-LOOKAHEAD.md` §6) :

| règle | comment |
|---|---|
| barrières (Metal 4 ne suit pas les aléas) | la passe fusionnée prend la barrière consommatrice complète à son ouverture et la passe de draw suivante aussi (`g_last_end_relaxed = 0` dans `msf_scan` et `msf_take`), comme autour de la passe de resolve séparée ; cela ne change quelque chose qu'avec `DM_NVN_BARRIER=game` |
| mises à jour inline d'UBO au milieu de la passe | refusées : `OP_UPDATE_UB` arrête le scan ; un mot de handle couvert par une mise à jour différée ou une écriture GPU en attente est refusé ; les binds traversés sont rejoués |
| pas de coupe implicite entre les draws | les règles « coupe de passe » ci-dessus ; un upload CPU part dans le command buffer d'upload et ne coupe rien. **Le même trou existait dans 0543** (seule `pass_split_try` était gardée pour une passe à attachement memoryless) : corrigé, `mlz_take` demande `msf_cut()` et une passe qui peut être coupée ne prend pas de jumeau memoryless (privé avant l'ouverture de l'encodeur, sans perte) |

| mesuré sur ce Mac (M1 Pro) | résultat |
|---|---|
| `build-host.sh device`, série 0401..0544 + 0550 | 0 fuzz / décalage partout (0543 recoupé, 0544 intact), **78/78**, exports 3331 → 3364 (aucune perdue), les 65 mêmes avertissements de `nvn_mtl.m` ; `HOST_TESTS=1` : les 68 auto-tests passent, interrupteurs absents puis avec `DM_NVN_MS_FUSE=1 DM_NVN_MEMLESS=1` |
| `t_ms_fuse` (réécrit) | **314 contrôles × 8 modes** (`DM_PSO_MTL4` × `DM_NVN_ENC_THREAD` × `DM_NVN_BARRIER` full / game ; 270 sans 0543), 0 échec, sous `MTL_DEBUG_LAYER=1` + assert + `MTL_SHADER_VALIDATION=1` : 2 / 16 / 200 draws fusionnés (1 encodeur au lieu de 2, octets identiques) ; draw qui échantillonne la destination (liaison et handle TEXU) refusé ; mise à jour inline, clear, barrière `ORDER_INDIRECT_DATA`, 300 draws refusés ; deux attachements fusionnés (1 encodeur au lieu de 3) ; avec 0543 : couleur 4x + profondeur 4x memoryless, chaque frame identique, puis une frame qu'un draw couperait : les deux plages privées avant l'encodeur, sans perte ; plafond refusé ; les règles de la revue (cas 7) ; `early = late = 0` |
| `t_memless` / `t_memless_ab` | 819 × 4 + 820 / 58 × 4, inchangés |
| audit 0541 (16 draws, off puis on) | `resolve` +2, `resolve_later` +1, `resolve_same` +1 ; deux attachements : +4, +2, +1 (`resolve_same` compte des passes) |
| `tools/metal-oracle` | F / F4 (6-48 draws) PASS, **F_mrt / F4_mrt** (nouveaux, deux attachements) PASS `diff=0` |
| coût du scan | 3,5-4,4 µs par passe de 2-16 draws finissant par un resolve, 11-12 µs pour 200 draws, 15 µs au plafond, 0,1-0,4 µs pour une passe refusée au code d'op (machine au repos ; chargée, 8-23 µs) |

Non vérifié : un jeu, un iPhone, le gain, et combien de passes d'un vrai jeu finissent par un resolve que le
scan peut prouver (les passes à mises à jour inline avant leur Downsample restent non fusionnées ; avec
`DM_NVN_MEMLESS=1`, elles gardent aussi leurs plages privées, ce qui peut réduire la couverture de 0543).


### 3.2 Bindless Tier 2 / argument buffers — le mot « argument buffer » est déjà pris

Le blueprint demande `msl_options.argument_buffers = true` + `Tier2` chez SPIRV-Cross. Ce n'est pas
le traducteur du moteur : les shaders viennent du traducteur Ryujinx (NativeAOT, `shader-bridge/`),
où cette option n'existe pas. Dans le moteur, `argument_buffers` / `useHeaps` / `tier2` : **0
occurrence**.

En revanche, le binding passe **déjà** par un argument buffer, au sens Tier 1 : un buffer encodé par
shader, à l'index `rf.abi`, qui porte les textures/samplers/buffers du draw.

```
nvn_mtl.m:6701:  o->ae = [o->fn newArgumentEncoderWithBufferIndex:o->rf.abi];
nvn_mtl.m:6705:  if (o->arg_len != (NSUInteger)(8 * (max_aid + 1)) || …) MDIE("shader %s has an unexpected argument buffer layout…");
nvn_mtl.m:12330: static int encode_args(id<MTLCommandEncoder> en, NvShader *sh, int nvn_stage, int metal_vertex)
nvn_mtl.m:11825: static void bind_args(id<MTLCommandEncoder> en, int nvn_stage, int metal_vertex, id<MTLBuffer> ab, uint64_t gpu, size_t off, NSUInteger ai)
```

Donc : la *forme* argument buffer existe (et le `MDIE` de 6705 dit que sa disposition est un contrat
strict, 8 octets par slot), mais **pas** les tableaux de ressources Tier 2, **pas** `useHeaps:`, et
**pas** de cache `bindless_v1/` côté moteur (ce répertoire est choisi par `crates/hc-flags`).

Le « bindless » réellement présent est celui du **jeu** (NVN) émulé : `htab_gpu()` (12067) construit
un buffer de handles de textures réelles, et `nvn_refl.h:61-67` marque `bindless`, `pool`, `htab`.
C'est un émulateur de bindless invité, pas l'accélérateur Metal du blueprint — la distinction compte :
activer `HYPER_EXP_MTL_BINDLESS_TIER2` aujourd'hui ne changerait **que** le répertoire de cache de
shaders, rien dans le rendu.

### 3.3 `useHeaps:` O(1) — absent ; la résidence est objet par objet

```
grep -rn 'useHeap' engine/dm/gfx        →  (aucun résultat)
nvn_mtl.m:192:  static id<MTLResidencySet> g_res;
nvn_mtl.m:414:  // RH_CAP bytes waiting, leave the residency set when a submission begins (rh_trim)
nvn_mtl.m:510:  static id<MTLHeap> rh_heap(uint64_t size, …)   // un heap de placement par texture
nvn_mtl.m:541:  static id<MTLTexture> rh_place(MTLTextureDescriptor *d)   // newTextureWithDescriptor:offset:0
```

Le moteur a bien des heaps de placement (`MTLHeapTypePlacement`, aussi pour les pools sparse à 3985)
et un recyclage par liste libre (`DM_NVN_RT_RECYCLE`), mais chaque texture occupe **son** heap à
l'offset 0 : il n'y a pas de sous-allocation, donc pas de `useHeaps:` groupé possible sans réécrire
`rh_heap`/`rh_place`. `useResource:` n'est jamais appelé non plus (0 occurrence) : Metal 4 passe par
des tables d'arguments (`enc_r_args`, 1958) + le `MTLResidencySet`.

### 3.4 MetalFX — implémenté, trois chemins, tous pilotés par des commutateurs existants

| Chemin | Code | Commutateur | Défaut |
|---|---|---|---|
| Present (image plus petite que son rectangle) | `fx_mode` (16518), `fx_encode` (16547) | `DM_PRESENT_UPSCALE=metalfx` | **off** |
| Upscaler neuronal du jeu (NDSR d'agl) remplacé | `up_mfx_on` (16613), `up_mfx_encode` (16620) | `DM_UPSCALER=metalfx` (+ `DM_GAME_UPSCALER_KEYS`) | game |
| DLSS NVN2 | `dlss_scaler_for` (15450), `dlss_eval` (15504) | automatique (pas de commutateur) | — |

Sous-commutateurs du present : `DM_FX_DIRECT` (le scaler écrit le drawable), `DM_FX_INPLACE` (le
scaler lit directement la texture présentée), `DM_NVN_MFX_DIRECT` (entrée dans son format d'origine,
`sw_mode("DM_NVN_MFX_DIRECT", 1)`, 16728).

Les deux géométries de sortie ont maintenant un nom, côté app et dans ce document (§0.3) :
**A1** = `DM_FX_DIRECT=0`, le scaler écrit une texture privée de la taille du rectangle 16:9 et la
passe de present la dessine 1:1 (`fx_encode` rend `fx->out`, puis `present_encode` avec
`loadAction = Clear` + viewport = rectangle, 20744-20800) ; **A2** = `DM_FX_DIRECT=1`, le scaler écrit
le drawable (`direct = canvas && …`, 20950). Le moteur implémentait déjà les deux ; l'app choisit
désormais A1 par défaut et ne pose A2 que sur demande et sur un drawable que l'image remplit.
`CAMetalLayer.framebufferOnly` n'est exigé `NO` que par A2 ; A1 le garde `YES`.

La normalisation sRGB/usage que demande le blueprint est **dans le code** :
`fx_tex(...)` (16534) et le commentaire de `up_mfx_scaler` — « `read`: what the game's image is drawn
from (out, or its sRGB view) » — plus un refus explicite si la texture n'a pas l'usage attendu. Côté
app, `MetalFXColorPipeline` choisit **les deux** formats et le `colorProcessingMode` ensemble
(`bgra8Unorm` des deux côtés, `perceptual`, comme `fx_encode`) et refuse un couple mixte
Unorm/`_sRGB` avant toute création de scaler (§7.5).

Conclusion : pour MetalFX, **rien à ajouter au moteur**. Le seul défaut était côté app (§4).

### 3.5 ICB — absent, et le commutateur du blueprint ne doit pas être maquillé

```
nvn_mtl.m:9159: akb_u(&k, (uint64_t)r.colorAttachmentMappingState); akb_u(&k, (uint64_t)r.supportIndirectCommandBuffers);   // clé de PSO
nvn_mtl.m:9168: … akb_u(&k, (uint64_t)m.supportIndirectCommandBuffers);   // idem, pipeline mesh
nvn_mtl.m:9173: … akb_u(&k, (uint64_t)c.supportIndirectCommandBuffers);   // idem, compute
grep -rn 'newIndirectCommandBuffer' engine/dm/gfx  →  (aucun résultat)
```

Le champ est **haché dans la clé** de pipeline (donc le changer invaliderait tous les PSO, exactement
le coût de +30–50 % annoncé) mais il n'est jamais mis à 1 et aucun ICB n'est créé. Les draws indirects
du moteur passent par `drawIndexedPrimitives:…indirectBuffer:` et une émulation des multi-draws à
compteur GPU (`p_draw.ind`, `nvn_obj.h:243` ; `hle_nvn.c:3512`), pas par un ICB.

**À ajouter** : un chemin d'encodage ICB dans `hle_nvn.c` (record → commandes), le draw correspondant
dans `nvn_mtl.m`, et la ré-émission des PSO avec `supportIndirectCommandBuffers = YES`
(`pso4_desc` autour de 10268, et la clé `arch_key` 9147).

### 3.6 Mip drop — absent de l'arbre, présent en patch, avec ses limites écrites

`tex_desc` (3197) prend les niveaux du jeu tels quels et ne les coupe que si la taille ne les tient pas
(3239-3243, `RED_ONCE(114)`). Aucun `DM_NVN_TEX_MIP_*` dans l'arbre.

Le patch `engine-patches/0501-nvn-texture-memory-saver.patch` (rev. 3, non appliqué) implémente un
saut de mips **pour les textures compressées écrites par le CPU** : `DM_NVN_TEX_MIP_SKIP` (pixels,
`1` = 512), `DM_NVN_TEX_MIP_LEVELS` (1–3), avec 18 checks (`t_mip_skip_limits`) et une liste de
limites assumées (copie GPU **vers** une texture réduite laisse le storage périmé ; `textureLod` /
`texelFetch` / `textureSize` voient les niveaux décalés ; une paire d'alias BC/non-BC n'est jamais
réduite). Ce n'est **pas** la règle du blueprint (« sauter le mip 0 des textures ≥ 2048 si RAM ≤ 8
Go ») : le patch est plus prudent (compressées seulement) et plus agressif (décalage de niveaux), et
il n'a **aucune** gate RAM — le moteur ne connaît pas la RAM de l'appareil.

Donc, pour la parité blueprint il manque, dans l'ordre : (1) exposer `DM_NVN_TEX_MIP_SKIP` côté app,
(2) décider du gate RAM côté app (le seul endroit qui connaît `ProcessInfo.physicalMemory`), (3)
optionnellement un patch « mip 0 seulement, sans décalage de niveaux » pour les textures non
compressées — celui-là demanderait de régénérer la chaîne de mips à l'upload (donc un chemin GPU), et
c'est précisément ce que §6 explique ne pas écrire ici.

---

## 4. Ce que l'app câble (fait dans ce passage, vérifiable sans appareil)

### 4.1 Deux erreurs corrigées

La table drapeau → commutateur vivait en Swift (`Engine.swift:142`) et contenait deux erreurs :

| drapeau | avant (faux) | pourquoi c'était faux | après |
|---|---|---|---|
| `HYPER_EXP_METALFX_UPSCALER` (bit 1) | `DM_NVN_MFX_DIRECT=1` | Ce commutateur ne fait que choisir le **format d'entrée** de MetalFX. Tant que `DM_PRESENT_UPSCALE` reste à son défaut `off`, il ne se passe rien : le drapeau « MetalFX » était **inerte**. | `DM_PRESENT_UPSCALE=metalfx` **+** `DM_NVN_MFX_DIRECT=1` **+** `DM_FX_DIRECT=0|1` (A1/A2, §0.3) |
| `HYPER_EXP_INDIRECT_CMD_BUFFER` (bit 9) | `DM_PSO_HYBRID=1` | Aucun rapport : `DM_PSO_HYBRID` règle l'attente d'un pipeline non construit (actif par défaut avec Metal 4), et le moteur n'a aucun chemin ICB. L'UI affichait « câblé » pour un drapeau qui ne pouvait rien faire. | **aucun** commutateur (listé comme non câblé) |

Les 9 autres drapeaux restent **non câblés** et l'UI le dit — c'est désormais calculé, plus codé en
dur : memoryless, mip drop, bypass neuronal, function constants, UMA zero-copy, vm_remap, bindless
tier 2, nv2msl, et l'ICB.

### 4.2 Une seule source de vérité, testée

| Fichier | Rôle |
|---|---|
| `crates/hc-flags/src/lib.rs` | `ENGINE_ENV` : la table `(bit, DM_*, valeur)` + `Flags::engine_env()` / `has_engine_env()`. Chaque entrée cite le code moteur qui lit le commutateur. |
| `crates/hc-flags/tests/engine_env.rs` | 5 tests : MetalFX → present scaler ; ICB → **rien** (régression explicite sur `DM_PSO_HYBRID`) ; les 8 autres → rien ; pas de doublon ; **et** chaque nom `DM_*` doit exister dans `$IBUILDER_ENGINE_DM/docs/env_switches.tsv` avec le genre `switch`/`player`. |
| `crates/ibuilder-ffi/src/lib.rs` | `ibuilder_flags_engine_env(flags, buf, cap)` → `"DM_NAME=valeur\n"` par commutateur. |
| `crates/ibuilder-ffi/include/ibuilder.h` | déclaration + contrat (protocole buf/cap habituel). |
| `ios-app/HyperCore/Engine/Engine.swift` | `engineEnv` **parse le FFI** (plus de table en Swift) ; `unwiredFlags` = « ce bit ne produit aucun commutateur » ; `logAccelerators()` écrit la table au lancement (`NSLog`). |
| `ios-app/HyperCore/App/HyperCoreApp.swift` | appelle `Engine.logAccelerators()` dans `init()` — pas besoin de jeu ni de moteur. |

Le test « le nom existe dans le manifeste moteur » est ce qui empêche de réintroduire un faux
commutateur : il a été vérifié **négatif** en renommant temporairement `DM_NVN_MFX_DIRECT` en
`DM_NVN_MFX_DIRECTX` (échec attendu, puis restauré) — sortie en §7.

### 4.3 La géométrie A1, dans l'app (ce passage)

| Fichier | Ce qu'il porte |
|---|---|
| `ios-app/HyperCore/Build/MetalFXPlan.swift` | `MetalFXMode` (off / A1 / A2 + `-mfxMode`), `MetalFXGeometry.fit` (rectangle 16:9, bandes égales, letterbox quand l'écran est plus étroit), `MetalFXColorPipeline` (un seul choix de gamma pour les deux côtés), `MetalFXPlan` (mode retenu, explication, `DM_FX_DIRECT`), `MetalFXPresenter` (création de `mfxOutTex` privée + passe finale 1:1). |
| `ios-app/HyperCore/Build/MetalFXSelftest.swift` | `-geometrySelftest` : trois drawables (2556×1179, 1179×2556, 2732×2048), symétrie, écart 16:9, `framebufferOnly` réel A1/A2, refus du couple gamma mixte, et la passe finale encodée sur le GPU avec lecture des pixels. |
| `ios-app/HyperCore/Build/GameLayer.swift` | `requestedMode` / `plan` / `refresh(for:)` : `framebufferOnly` suit le mode (YES en A1 et off, NO en A2), le plan est recalculé à chaque layout, et A2 est replié en A1 si le drawable n'est pas la vue ou si l'image ne le remplit pas. |
| `ios-app/HyperCore/Engine/Engine.swift` | `metalFXRequestedMode(word:)` et `engineEnvForRun` : `DM_PRESENT_UPSCALE=metalfx`, `DM_NVN_MFX_DIRECT=1`, `DM_FX_DIRECT=0` (A1) / `1` (A2). Plus de repli qui écrivait `DM_NVN_MFX_DIRECT=0`. |
| `ios-app/HyperCore/Build/PlayerView.swift` | HUD : `MetalFXPlan.summary` sous la ligne GPU (mode, drawable, image, `mfxOutTex`, bandes, `framebufferOnly`). |
| `ios-app/HyperCore/Settings/SettingsView.swift` | Carte « MetalFX — géométrie A1 » : mode demandé, écran, rectangle calculé, A2 demandé/refusé, gamma, `framebufferOnly`, bouton de selftest. |

Ce que l'app **ne fait pas** : elle n'encode pas la passe finale d'un vrai run — le moteur possède
cette passe (`present_encode`) et le ferait deux fois. `MetalFXPresenter` est le modèle vérifiable de
la géométrie : il sert au selftest, pas au chemin de jeu. Aucune crate `hc-vfs`/`hc-validate` n'est
touchée.

---

## 5. Ce qui n'a **pas** été produit, et pourquoi

**Un seul patch moteur produit ici, et c'est un audit.** `engine-patches/0541-nvn-memoryless-audit.patch` ajoute
`DM_MEMORYLESS_AUDIT` (compteurs + lignes `[RED]`), **et rien d'autre** : aucun `storageMode`, aucun
`loadAction`/`storeAction`. Ce checkout ne contient pas les en-têtes générés que `nvn_mtl.m` inclut :

```
nvn_mtl.m:45: #include "dmsh_chain.h"
nvn_mtl.m:46: #include "game_profile.h"
$ ls engine/host/gen        →  (absent)          # ni dans l'arbre lu, ni dans target/host-work/engine (après 0401..0539)
```

`game_profile.h` est produit par `engine/host/Makefile` (`make game_profile GAME=<title id>`), et
`host_msl_gen.h` par `make host_msl` — deux étapes qui demandent les données du jeu. Sans elles,
`clang -fsyntax-only` sur `nvn_mtl.m` échoue à la première ligne incluse : **on ne peut pas compiler
une ligne de patch ici**. Le patch 0501 a été vérifié par son auteur avec ces en-têtes ; nous ne les
avons pas.

C'est la raison de la forme choisie, et elle n'est pas cosmétique :

- un patch de **bascule** (`storageMode`, resolve replié) serait un diff dont la justesse tient
  entièrement à des règles d'action (`Load`/`Store`/`resolve`) qu'aucune compilation ni exécution ne
  vérifierait ici — il serait « prêt » sur parole, exactement ce que la mission interdit ;
- un patch d'**audit** n'ajoute que des compteurs et des appels d'observation : il ne peut pas changer
  le rendu, et un auditeur peut le lire ligne à ligne sans compilateur (les cinq points d'accroche
  sont nommés dans son en-tête, chacun sur un symbole existant). Il a en plus été vérifié :
  `git apply --check` sur une copie de l'arbre après 0539, et le bloc d'audit extrait tel quel compile
  en Objective-C contre des stubs des deux propriétés Metal qu'il lit (§7.4).

Les patches existants qui couvrent déjà deux accélérateurs restent la référence :

- `engine-patches/0501-nvn-texture-memory-saver.patch` — mip drop, **non appliqué**, test fourni ;
- `engine-patches/0402-nvn-rt-recycle-slack-cap-4mib.patch` — le recyclage de heaps (`rh_*`) qu'un
  `useHeaps:` devrait réutiliser ;
- `engine-patches/0414-nvn-device-pipeline-archive.patch` — l'archive de PSO, prérequis de fait du
  coût ICB (+30–50 % de compilation).

---

## 6. Risques de validation, par accélérateur

| Accélérateur | Ce qu'un Mac / le simulateur peut prouver | Ce qui exige un iPhone |
|---|---|---|
| Memoryless | les **règles CPU** de l'audit (`0541` : quelles passes chargent, stockent, résolvent, et sur quel alias) — les compteurs ne dépendent d'aucun mode de stockage | le mode lui-même, le gain mémoire réel, l'absence de contenu indéfini sur resolve/copie, l'interaction avec `udc` |
| Bindless Tier 2 / `useHeaps:` | que le MSL compile et que le pipeline se crée (Mac M-series, tier 2 présent) | limites de argument buffer (taille, nombre de ressources), temps de compilation PSO, commits de résidence |
| MetalFX | l'appel d'API et les formats acceptés | `supportsMetal4FX`, qualité, coût GPU (≈1 ms annoncé par le code), thermique |
| ICB | que le descriptor et l'encodage compilent | le +30–50 % de temps PSO et le gain CPU de submission |
| Mip drop | l'arithmétique des niveaux (le patch a un test hôte) | qualité d'image, `textureLod` décalé, aliasing sur les surfaces vues de près |

Le simulateur reste utile pour **une** chose dans ce périmètre : prouver que l'app expose la bonne
table et que le FFI répond (fait, §7). Pas pour valider un accélérateur.

---

## 7. Vérification (sorties réelles)

Les réponses de cadrage Q7/Q8 du handoff sont dans §3.1.4 (lookahead borné et fusion du resolve) et
§8.2-8.3 (critère numérique, dans `hc-validate`) ; cette section ne contient que des sorties.

### 7.1 Greps du moteur (extraits)

```
$ grep -rniI 'memoryless' engine/dm/gfx --include=*.m --include=*.c --include=*.h --include=*.inc
nvn_mtl.m:13284:  … (t.width >> g_ms_lv[i]) < 64 || t.storageMode == MTLStorageModeMemoryless || …
nvn_mtl.m:16201:  if (t.storageMode == MTLStorageModeMemoryless || t.pixelFormat == MTLPixelFormatInvalid) return;
nvn_capture.inc:285:  if (mt.buffer || mt.storageMode == MTLStorageModeMemoryless) return;

$ grep -rniIE 'argument_buffers|useHeaps|tier2' engine/dm/gfx | wc -l
0
$ grep -rn 'useHeap' engine/dm/gfx | wc -l
0
$ grep -rn 'newIndirectCommandBuffer' engine/dm/gfx | wc -l
0
$ grep -rn 'setPurgeableState' engine/dm/gfx | wc -l
0
$ grep -rn 'mip_skip\|DM_NVN_TEX_MIP' engine/dm/gfx | wc -l
0

$ grep -c 'MTLFX' nvn/nvn_mtl.m
10
$ grep -c 'useResource' nvn/nvn_mtl.m
0
```

### 7.2 Tests Rust (preuve de la table)

```
$ cargo test -p hc-flags
Running tests/engine_env.rs …
test a_word_never_lists_a_switch_twice_and_the_core_sets_nothing ... ok
test icb_claims_no_engine_switch ... ok
test metalfx_drives_the_present_scaler ... ok
test the_other_accelerators_claim_no_engine_switch ... ok
test every_switch_is_one_the_engine_documents ... ok
test result: ok. 5 passed; 0 failed
```

Le dernier test lit réellement `…/engine/docs/env_switches.tsv` (pas de ligne « skipped »).
Contre-épreuve, avec un nom falsifié :

```
DM_NVN_MFX_DIRECTX is not in …/engine/docs/env_switches.tsv: the engine does not read it
test result: FAILED. 0 passed; 1 failed
```

### 7.3 App sur simulateur — sortie réelle (2026-11-28 00:39, iPhone 17 / iOS 27.2)

```
$ ./scripts/package-ipa.sh simulator
** BUILD SUCCEEDED **
$ xcrun simctl install booted dist/iBuilderNX-simulator.app
$ xcrun simctl launch booted dev.ibuilder.app -startTab Build
dev.ibuilder.app: 428
$ xcrun simctl spawn booted log show --last 60s --predicate 'eventMessage CONTAINS "[accel]"' --style compact
2026-11-28 00:39:17.526 Df HyperCore[428:3004a3] (Foundation) [accel] flags wired to engine switches: HYPER_EXP_METALFX_UPSCALER -> DM_PRESENT_UPSCALE=metalfx DM_NVN_MFX_DIRECT=1
2026-11-28 00:39:17.526 Df HyperCore[428:3004a3] (Foundation) [accel] flags with no engine switch yet: HYPER_EXP_MEMORYLESS_2FRAME HYPER_EXP_SMART_MIP_DROP_8GB HYPER_EXP_BYPASS_NEURAL_UPSCALE HYPER_EXP_FUNC_CONST_FOLDING HYPER_EXP_UMA_ZERO_COPY_64K HYPER_EXP_VM_REMAP_16K_ONLY HYPER_EXP_MTL_BINDLESS_TIER2 HYPER_EXP_NV2MSL_COMPILER HYPER_EXP_INDIRECT_CMD_BUFFER
```

**Piège rencontré** : `package-ipa.sh` ne reconstruit la bibliothèque Rust que si
`target/dist/ios/libibuilder_ffi-ios-sim.a` est **absent** (`[ -f "$ARCHIVE" ] || build-ios-ffi.sh`).
Un changement de `hc-flags`/`ibuilder-ffi` sans relancer `scripts/build-ios-ffi.sh` donne un lien
avec l'ancienne archive : `Undefined symbols: _ibuilder_flags_engine_env`. C'est mesuré ici, pas
théorique. Après `TARGETS=aarch64-apple-ios-sim ./scripts/build-ios-ffi.sh`, le build passe.

L'écran Build du même lancement (jeu à `0x0206` = MetalFX + mip drop + ICB) affiche, sous le titre
`HyperExperimentalFlags` :

```
moteur : DM_PRESENT_UPSCALE=metalfx DM_NVN_MFX_DIRECT=1 · sans commutateur : HYPER_EXP_SMART_MIP_DROP_8GB, HYPER_EXP_INDIRECT_CMD_BUFFER
```

Le drapeau MetalFX produit donc bien les deux commutateurs, et les deux accélérateurs absents du
moteur sont annoncés comme tels au lieu d'être maquillés.

---

### 7.4 Memoryless : la résolution MSAA, et ce que le patch 0541 prouve (et ne prouve pas)

Greps réels, sur l'arbre lu (`target/deps/engine`, HEAD `c7b3dd3`) :

```
$ grep -rn "resolveTexture" engine/dm/gfx
dm/gfx/vk/hle_vk.m:1369:  … { ca.resolveTexture = fb->v[r]->tex; s->st_col[i] = at->store == VK_ATTACHMENT_STORE_OP_DONT_CARE ? MTLStoreActionMultisampleResolve : MTLStoreActionStoreAndMultisampleResolve; }
dm/gfx/nvn/nvn_mtl.m:15357:  a.texture = s; a.level = sl; a.slice = sz0; a.resolveTexture = d; a.resolveLevel = dl; a.resolveSlice = dz0;
$ grep -c "resolveTexture" engine/dm/gfx/nvn/nvn_mtl.m
1
$ grep -c "MTLStoreActionMultisampleResolve" engine/dm/gfx/nvn/nvn_mtl.m
0
$ grep -c "MTLStoreActionStoreAndMultisampleResolve" engine/dm/gfx/nvn/nvn_mtl.m
1
$ grep -rn "framebufferOnly" engine/dm/gfx/nvn | wc -l
0
$ grep -rn "Downsample" engine/dm/gfx/nvn/hle_nvn.c | head -4
3715: static void rec_downsample(NVNcommandBuffer *c, …)
3724: NVN(nvnCommandBufferDownsample, void, …) { rec_downsample(…); }
3725: NVN(nvnCommandBufferDownsampleTextureView, …)
3729: NVN(nvnCommandBufferTiledDownsample, void, …) { rec_downsample(…); }
```

Lecture : **une seule** occurrence de `resolveTexture` dans tout le rejeu NVN, et elle est dans la
passe que le Downsample ouvre pour lui-même (§3.1.1) ; la variante « resolve seul » n'est écrite
**nulle part** dans le NVN ; `framebufferOnly` n'apparaît que sur des `CAMetalLayer` (3 occurrences,
`front_ios.m:59`, `t_present_alloc.m:30`, `t_vk_swapchain_life.m:47`) — ce n'est pas un levier pour
une cible de rendu du jeu.

Le patch `engine-patches/0541-nvn-memoryless-audit.patch` :

```
$ cp -R target/host-work/engine /tmp/mla/check && cd /tmp/mla/check && git init -q .
$ git apply --check -v …/engine-patches/0541-nvn-memoryless-audit.patch
Checking patch dm/gfx/nvn/nvn_mtl.m...
Checking patch docs/env_switches.tsv...
$ echo $?
0
$ patch -p1 --dry-run -i …/engine-patches/0541-nvn-memoryless-audit.patch
patching file 'dm/gfx/nvn/nvn_mtl.m'
patching file 'docs/env_switches.tsv'
$ echo $?
0
```

L'arbre cible est `target/host-work/engine`, c'est-à-dire **après 0401..0539** (celui que
`scripts/build-host.sh` utilise, `nvn_mtl.m` = 22 946 lignes) : la vérification porte donc sur l'ordre
réel d'application, 0541 venant après 0539. L'arbre moteur d'origine n'a pas été touché.

Le bloc d'audit extrait **tel quel** du fichier patché (de la ligne `// ---------- DM_MEMORYLESS_AUDIT`
à la ligne précédant `void mtl_set_frame`) compile en Objective-C contre des stubs des deux propriétés
Metal qu'il lit (`colorAttachments[i].texture`, `depthAttachment.resolveTexture`), et son exécution
donne ce qu'il doit donner :

```
$ clang -x objective-c -fobjc-runtime=macosx -Wall -Wextra -o mla_probe mla_probe.m -framework Foundation
(0 erreur, 2 warnings « unused function » pour mla_resolve/mla_pass, non appelées par cette sonde)
$ ./mla_probe
[RED] memoryless audit: alias (two NVNtextures, one pool offset, two sizes), serial 8: another texture of this frame starts at the same pool offset with another size (a memoryless target would read undefined content here)
[mla] frame 2: 2 attachments, 2 multisample; 0 multisample stores, 0 resolves (0 in a pass of their own, 0 in the pass that wrote them); 0 loads of unwritten content, 1 aliases (different size), 1 aliases (same size); clean frames in a row 1
[mla] frame 4: 3 frames in a row with no fault — this is the point where the design would promote a target out of Private (this build does not: DM_MEMORYLESS_AUDIT only counts)
after 3 clean frames (0,1,2): clean=3 promoted=1
```

**Ce que cela ne prouve pas, et qui reste ouvert** : le patch n'a **pas** été compilé dans l'arbre
(pas de `engine/host/gen/game_profile.h`) et **pas** exécuté sur appareil ; la sonde compile le bloc
d'audit, pas `nvn_mtl.m`. Aucun chiffre `[mla]` réel n'existe donc encore : la première mesure est le
volet 1 de §3.1.5, et c'est elle — pas ce document — qui dira si `resolve_same` vaut 0 sur les jeux
visés.

### 7.5 Géométrie A1 — sortie réelle du selftest (2026-11-28 13:27, iPhone 17 / iOS 27.2)

```
$ ./scripts/package-ipa.sh simulator
iBuilderNX-simulator.app checks: 18 passed, 0 failed
$ xcrun simctl install booted dist/iBuilderNX-simulator.app
$ xcrun simctl launch booted dev.ibuilder.app -startTab Réglages -geometrySelftest
$ cat "$(xcrun simctl get_app_container booted dev.ibuilder.app data)/Documents/.diag/mfx-geometry.txt"
=== iBuilderNX · selftest géométrie MetalFX A1 ===
règle : rectH = drawableHeight, rectW = round(rectH·16/9), centré ; si rectW > drawableWidth, même règle sur l'autre axe (letterbox), jamais de crop ; dimension arrondie déplacée au plus proche multiple laissant des bandes égales
[mfxgeom] iPhone 17 Pro Max paysage (19.5:9) · drawable 2556×1179 → rect 230,0 2096×1179 · mfxOutTex 2096×1179 · bandes L230 R230 T0 B0 · 16:9 écart 0.000% · symétrique=oui · formule littérale : rectW=2096, x=230
[mfxgeom] iPhone 17 Pro Max portrait · drawable 1179×2556 → rect 0,946 1179×664 · mfxOutTex 1179×664 · bandes L0 R0 T946 B946 · 16:9 écart 0.122% · symétrique=oui · formule littérale : rectW=4544 > drawableWidth=1179 → letterbox par la largeur
[mfxgeom] iPad 4:3 paysage · drawable 2732×2048 → rect 0,256 2732×1536 · mfxOutTex 2732×1536 · bandes L0 R0 T256 B256 · 16:9 écart 0.049% · symétrique=oui · formule littérale : rectW=3641 > drawableWidth=2732 → letterbox par la largeur
[mfxgeom] mode A1 (A1 pillarbox) → framebufferOnly=OUI (attendu OUI) · MetalFX A1 pillarbox · drawable 2556×1179 · image 2096×1179+230+0 · mfxOutTex 2096×1179 · bandes 230/230/0/0 · framebufferOnly OUI
[mfxgeom] mode A2 (A2 direct) → framebufferOnly=NON (attendu NON) · MetalFX A2 direct · drawable 1920×1080 · image 1920×1080+0+0 · mfxOutTex 1920×1080 · bandes 0/0/0/0 · framebufferOnly NON
[mfxgeom] A2 demandé sur 2556×1179 → A1 pillarbox : A2 exige que l'image remplisse le drawable (bandes 230/230/0/0) : A1 retenu
[mfxgeom] env A1 : DM_PRESENT_UPSCALE=metalfx DM_NVN_MFX_DIRECT=1 DM_FX_DIRECT=0
[mfxgeom] env A2 : DM_PRESENT_UPSCALE=metalfx DM_NVN_MFX_DIRECT=1 DM_FX_DIRECT=1
[mfxgeom] gamma : bgra8Unorm → bgra8Unorm · perceptual · violation=aucune
[mfxgeom] gamma : bgra8Unorm → bgra8Unorm_srgb REFUSÉ (entrée bgra8Unorm et sortie bgra8Unorm_srgb : un seul côté porte la courbe sRGB)
[mfxgeom] passe finale 2556×1179 : PASS · 4 coins noirs · contenu 1:1 sans étirement · 2096×1179 @ 230,0
[mfxgeom] passe finale 1179×2556 : PASS · 4 coins noirs · contenu 1:1 sans étirement · 1179×664 @ 0,946
[mfxgeom] passe finale 2732×2048 : PASS · 4 coins noirs · contenu 1:1 sans étirement · 2732×1536 @ 0,256
[mfxgeom] bilan : 3/3 symétriques · policy=OK · gamma=OK · passes 3/3 → OK
```

Lecture :

* la formule littérale de A1 **déborde** sur un drawable plus étroit que 16:9 (portrait, 4:3) — c'est
  écrit, pas masqué ; le rectangle applique alors la même règle sur l'autre axe, sans crop ;
* les trois rectangles sont **symétriques** (`x·2 + w == drawableW`, `y·2 + h == drawableH`) : aucun
  arrondi asymétrique, donc aucune bande d'un pixel de plus d'un côté ;
* `framebufferOnly` est **YES** en A1 et **NO** en A2, mesuré sur de vrais `CAMetalLayer`, et A2
  demandé sur le drawable 19.5:9 est refusé (l'image ne remplit pas le drawable) → A1 ;
* la passe finale est encodée sur le GPU pour les trois tailles : quatre coins noirs, contenu 1:1 aux
  pixels comparés, pas d'étirement ;
* le couple gamma est unique (`bgra8Unorm → bgra8Unorm`, perceptual) et un couple mixte
  Unorm → `_sRGB` est refusé par `MetalFXColorPipeline.violation` avant toute création de scaler.

Le code est `ios-app/HyperCore/Build/MetalFXPlan.swift` (géométrie, plan, passe finale) et
`MetalFXSelftest.swift` (le test) ; l'écran Réglages et le HUD du joueur affichent le mode et les
dimensions calculées (`MetalFXPlan.summary`).

---

## 8. Comment rejouer la vérification, et ce qui décide

Deux choses distinctes, souvent confondues : **rejouer** les mesures (§8.1), et le **critère
numérique** qui transforme deux images en verdict (§8.2-8.3). Le critère n'est pas défini ici : il est
implémenté et testé dans `crates/hc-validate`, et ce document ne fait que le nommer. Toute modification
de seuil se fait dans ce crate, avec ses tests, jamais dans une phrase de cette page.

### 8.1 Rejouer les mesures

```sh
# la table, sans appareil
cargo test -p hc-flags

# l'app (2 min) puis la ligne [accel] dans le log du simulateur
./scripts/package-ipa.sh simulator
xcrun simctl bootstatus booted -b
xcrun simctl install booted dist/iBuilderNX-simulator.app
xcrun simctl launch booted dev.ibuilder.app -startTab Build
xcrun simctl spawn booted log show --last 60s --predicate 'eventMessage CONTAINS "[accel]"' --style compact
```

Si `hc-flags` ou `ibuilder-ffi` a changé, relancer d'abord
`TARGETS=aarch64-apple-ios-sim ./scripts/build-ios-ffi.sh` (cf. le piège en §7.3).

```sh
# la géométrie A1 et la passe finale 1:1, sur trois drawables, sans jeu (§7.5)
xcrun simctl launch booted dev.ibuilder.app -startTab Réglages -geometrySelftest
xcrun simctl spawn booted log show --last 60s --predicate 'eventMessage CONTAINS "[mfxgeom]"' --style compact
# la même trace, lisible depuis le Mac :
C=$(xcrun simctl get_app_container booted dev.ibuilder.app data)
cat "$C/Documents/.diag/mfx-geometry.txt"
```

```sh
# le patch 0541 : applicable, ou non (jamais sur l'arbre d'origine : une copie)
cp -R target/host-work/engine /tmp/mla/check && ( cd /tmp/mla/check && git init -q . \
  && git apply --check -v "$OLDPWD/engine-patches/0541-nvn-memoryless-audit.patch" )

# le protocole de preuve memoryless, sur appareil (§3.1.5) : d'abord le contrôle A/A′, puis A/B
DM_DETCLOCK=16666667 DM_DETCLOCK_PACE=1 DM_MEMORYLESS_AUDIT=2 \
DM_NVN_SHOT=600,900,1200:/tmp/ab/%d.png DM_MEMSTAT=/tmp/ab/mem.tsv <lancement du jeu>
```

Depuis 0543/0544 (§3.1.6), sur ce Mac et sur appareil :

```sh
# la série complète, le vrai build, puis les auto-tests du moteur commutateurs éteints et avec la promotion
scripts/build-host.sh device simulator
HOST_TESTS=1 scripts/build-host.sh device simulator
DM_NVN_MEMLESS=1 HOST_TESTS=1 scripts/build-host.sh device simulator
# les tests de 0542 / 0543 / 0544 sur l'arbre construit (4 modes chacun, couche de validation + assert)
make -C target/host-work/engine/dm/gfx/tests GAME=010015100B514000 check_t_ms_fuse check_t_memless check_t_memless_ab
# leur sortie, jugée par hc-validate (VALIDATED ; la copie abîmée : FAILED_TILE_CLUSTER)
cargo run --release -p hc-validate --bin ab-check -- --memless-ab /tmp/t_memless_ab-pso0-enc0
cargo run --release -p hc-validate --bin ab-check -- --memless-ab /tmp/t_memless_ab-pso0-enc0-corrupt
# les faits Metal de 0543 (tools/metal-oracle G / H)
(cd tools/metal-oracle && ./build.sh && MTL_DEBUG_LAYER=1 MTL_DEBUG_LAYER_ERROR_MODE=assert MTL_SHADER_VALIDATION=1 ./build/metal-oracle)
# sur iPhone : docs/MEMORYLESS-PROOF.md (une exécution, cinq fichiers, une commande)
```

### 8.2 Le critère numérique — dans `crates/hc-validate`

Le §8 de la question Q8 (« quel critère suffit ? ») a une seule réponse exécutable : **`hc-validate`**.
Le crate prend deux images RGB8 et des chiffres de couverture, et rend un `Verdict` structuré — jamais
un booléen nu. Les formules, à ne pas recopier ailleurs :

* par pixel, `delta = max_c |a_c − b_c|` sur les trois canaux (`DeltaMap`) ;
* `MAE = Σ|a−b| / (3·N)`, `MSE = Σ(a−b)² / (3·N)`, en entiers `u128` jusqu'au quotient final ;
* `PSNR = 10·log10(255² / MSE)`, et `+inf` **seulement** si `MSE == 0` (égalité exacte, pas un
  plancher) ;
* `outliers_8` / `outliers_32` = pixels à `delta > 8` / `> 32` ; `rate_8` / `rate_32` = leur fraction
  **de pixels** (pas d'échantillons).

Références : `crates/hc-validate/src/metrics.rs` (`compare`, `Metrics`, `DeltaMap`),
`crates/hc-validate/src/gates.rs` (constantes et portes), `crates/hc-validate/src/lib.rs` (le contrat
et ses limites).

### 8.3 Les cinq portes et le verdict

`gates.rs` évalue `P0` (stabilité) puis `P1` (couverture) comme **prérequis** ; ensuite `P4` (local)
avant `P2`/`P3` (global). Une porte qui tombe ne se compense pas par une autre.

| porte | ce qu'elle exige | constante (gates.rs) |
|---|---|---|
| `P0` | A1/A2, deux rendus `.private` du même build, sont identiques : `PSNR ≥ 52 dB` et `rate_8 ≤ 0.0005` | `P0_PSNR_MIN = 52.0`, `P0_RATE_8_MAX = 0.0005` |
| `P1` | la passe `.memoryless` a réellement tourné en B, économisé des octets, et **pas** en A1 (chiffres fournis par l'appelant, affichés dans le rapport) | `Coverage` |
| `P2` | fidélité globale : `PSNR(A1,B) ≥ 48 dB`, `MAE(A1,B) ≤ max(0.15, 1.5·MAE(A1,A2))` | `P2_PSNR_MIN = 48.0`, plancher et facteur |
| `P3` | `rate_8(A1,B) ≤ max(1e-4, 2·rate_8(A1,A2))` | seuils relatifs à la stabilité mesurée |
| `P4` | fenêtres 16×16 au pas de 8, comparées à leurs 3×3 voisines dans A1↔A2 : un amas de pixels faux qui n'existe pas dans le contrôle est nommé (`FailedTileCluster`) | `delta_map.count_above` |

Verdicts : `Validated` (les cinq passent), `Failure` (`FidelityFailure`, `GlobalDriftFailure`, …),
`Inconclusive` (`MovingScene` quand `P0` échoue — la scène bougeait, on refuse de conclure). Le
rapport imprime les seuils appliqués, pas des seuils supposés. **Ce que le critère ne prouve pas** :
il ne remplace pas l'inspection visuelle, il exige une scène en pause, il croit les chiffres de
couverture qu'on lui donne, et il ne couvre que le tampon RGB8 d'une frame — c'est écrit en tête de
`lib.rs`, et ce document n'ajoute rien.
