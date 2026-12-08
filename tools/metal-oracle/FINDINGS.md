# metal-oracle — résultats réels

Machine : **Apple M1 Pro**, macOS **27.3** (26C5035r), Xcode **27.2**, Metal
toolchain `metalfe-32023.922.4`, SDK macOS 27.2. Aucun iPhone, aucun
simulateur, aucune modification de l'arbre moteur.

Les deux sorties complètes sont dans `out/` (ignorées par git — `*.log` — : §9 les régénère ; les extraits
cités ci-dessous en sont copiés tels quels) :

```
out/assert.log   MTL_DEBUG_LAYER=1 MTL_DEBUG_LAYER_ERROR_MODE=assert MTL_SHADER_VALIDATION=1 ./build/metal-oracle
out/plain.log    ./build/metal-oracle
```

Chaque test tourne dans un processus fils : `MTL_DEBUG_LAYER_ERROR_MODE=assert`
tue le processus au premier écart de validation, donc un cas interdit ne peut
pas masquer les suivants, et le texte de l'assertion remonte dans le tableau
final.

## Verdict

| # | Question | Réponse sur cette machine |
|---|----------|---------------------------|
| A | depth `.memoryless` (Clear/DontCare) ≡ depth `.private` (Clear/Store) ? | **OUI, octet pour octet** — 3 scènes, `memcmp == 0` sur 16 384 octets, sha identique |
| A2 | 4x MSAA, couleur **et** depth memoryless (`MultisampleResolve`) ≡ twin private ? | **OUI, octet pour octet** — 3 scènes |
| B | argument buffer Tier 2 (index dynamique) ≡ bindings classiques, même MSL ? | **OUI, octet pour octet** — 1 draw dynamique vs 16 draws, sha identique |
| C(a) | memoryless + `mipmapLevelCount=2` refusé ? | **NON — accepté**, même avec API+GPU validation et `assert` |
| C(b) | memoryless + `loadAction=Load` refusé ? | **OUI** — assert à la validation du render pass descriptor |
| C(c) | memoryless + `storeAction=Store` refusé ? | **OUI** — assert à la validation du render pass descriptor |
| C(d) | memoryless MSAA couleur sans `resolveTexture` + `StoreAndMultisampleResolve` refusé ? | **OUI** — deux motifs, dont un qui ne dit rien de Gemini |
| D | argument buffer zéro → entrée dans `[cmdBuf logs]` avec `MTL_SHADER_VALIDATION=1` ? | **OUI** — `Null texture access … used in fragment function: "fs_stripe"`, status reste `Completed` |
| F / F4 | resolve MSAA 4x dans la passe qui dessine (0542) ≡ resolve dans une passe à part (le moteur aujourd'hui) ? | **OUI, octet pour octet** — 3 scènes (6 à 48 triangles à tous les angles), encodeurs classiques **et** Metal 4, y compris le store différé du moteur (`Unknown` → `setColorStoreAction:StoreAndMultisampleResolve`) |
| F_cancel | `resolveTexture` posé, store différé finalement `Store` (annuler la fusion en fin de passe) ? | **REFUSÉ** par la validation (« must be one of MultisampleResolve or StoreAndMultisampleResolve ») — accepté sans elle : une fois la cible posée, la passe **doit** résoudre |
| F_srgb(_mix) | attache vue sRGB d'une texture linéaire : résoudre dans la passe ≡ le resolve linéaire d'aujourd'hui ? | **NON** — vue sRGB → vue sRGB : 2 486 octets sur 16 384 diffèrent (jusqu'à 73) ; vue sRGB → linéaire : **refusé** (« PixelFormat … does not match Resolve PixelFormat ») |
| G | la forme exacte de 0543 (encodeurs Metal 4, store différé `Unknown` → `setDepthStoreAction:DontCare` en fin de passe) ≡ private, en Depth32Float, en Depth32Float_Stencil8 **sur les deux slots** (stencil écrit puis testé dans la passe), et en 4x couleur + 4x depth résolus dans la passe ? | **OUI, octet pour octet** — 9 cas (3 scènes × 3 formes), `memcmp == 0`, aucune erreur de feedback, 0 message de log state |
| G_d32_res | une texture memoryless dans un residency set (ce que `res_add` fait de toute texture du moteur) ? | **REFUSÉ** par la validation (« residency sets do not support memoryless resources ») — accepté sans elle : le jumeau de 0543 n'est **jamais** `res_add`é |
| H | rendre la mémoire d'une cible promue : `setPurgeableState:Empty` sur sa texture privée, ou la libérer ? | **libérer** — `Empty` ne rend **rien** de l'empreinte (0,0 Mo sur 64, texture seule ou seule dans un tas de placement), le contenu reste lisible, et un command buffer qui la référence est **refusé au commit** (« is in volatile or empty purgeable state at commit ») ; libérer la texture (ou son tas) rend 64,5 Mo de `currentAllocatedSize` à l'instant et 64,5 Mo d'empreinte en 0,5 s ; un jumeau memoryless coûte 0 octet (`allocatedSize` 0) |

Deux pièges découverts en construisant l'oracle, tous deux **silencieux sans
debug layer** : le sampler d'un argument buffer exige
`supportArgumentBuffers=YES`, et `newArgumentEncoderWithBufferBinding:` perd les
tableaux (136 octets au lieu de 144). Voir §6.

## 1. Porte d'entrée

```
name                     : Apple M1 Pro
hasUnifiedMemory         : 1
argumentBuffersSupport   : MTLArgumentBuffersTier2 (raw 1)
supportsFamily Apple6    : 1
supportsFamily Apple7    : 1
supportsFamily Apple8    : 0
supportsFamily Apple9    : 0
supportsFamily Mac2      : 1
Apple7 + Tier2 gate      : OPEN
```

`MTLGPUFamilyApple7` et `MTLArgumentBuffersTier2` sont bien les deux conditions
qui ouvrent le chemin rapide, et elles sont vraies ici. M1 = Apple7 ; un iPhone
15/16 (A17/A18) est Apple9, donc **la famille diffère** : voir §8.

## 2. Test A — memoryless depth vs private depth

Géométrie : quad plein écran, `depthCompareFunction=Less`, écriture depth
active, 3 scènes (5 quads entrelacés près/loin, 64 quads en grille avec
profondeurs pseudo-aléatoires, 6 quads arrière→avant dont tous les suivants
doivent échouer le test). Couleur 64x64 RGBA8Unorm `.private`, pas de MSAA,
`mipmapLevelCount=1`, `usage=RenderTarget`.

| scène | quads | sha private | sha memoryless | memcmp |
|-------|-------|-------------|----------------|--------|
| 0 | 5 | `8e31a43f5b36c065` | `8e31a43f5b36c065` | 0 (16 384 o) |
| 1 | 64 | `57e37ad9e4ada725` | `57e37ad9e4ada725` | 0 |
| 2 | 6 | `64ec63a25b24aea5` | `64ec63a25b24aea5` | 0 |

Aucune entrée `[cmdBuf logs]`, `status=Completed`, aucun `error` pour les six
command buffers. Les deux variantes ne diffèrent que par la cible depth :

```
depth: storage=Private    mip=1 usage=RenderTarget -> created   storeAction=Store
depth: storage=Memoryless mip=1 usage=RenderTarget -> created   loadAction=Clear, storeAction=DontCare
```

## 3. Test A2 — la configuration réelle du moteur (MSAA4)

Même comparaison, mais avec la combinaison que `nvn_mtl.m` veut utiliser :
couleur 4x MSAA **memoryless** + depth 4x MSAA **memoryless**, résolus vers une
texture 1x `.private`, contre le twin tout-`.private`.

| scène | sha private | sha memoryless | memcmp |
|-------|-------------|----------------|--------|
| 0 | `17afbf3c4bcfd69d` | `17afbf3c4bcfd69d` | 0 (16 384 o) |
| 1 | `57e37ad9e4ada725` | `57e37ad9e4ada725` | 0 |
| 2 | `55bb58f24ca5de05` | `55bb58f24ca5de05` | 0 |

(La scène 1 retombe exactement sur le sha du test A : ses cellules font 8x8 px
pile, alignées sur les pixels, donc aucun échantillon de bord n'est partiellement
couvert et le MSAA n'a rien à moyenner. La scène 2, décalée en diagonale, passe
bien de 6 à 13 couleurs distinctes : c'est le resolve MSAA qu'on voit.)

Les deux chemins n'utilisent même pas le même `storeAction` sur la couleur :

| | couleur MSAA | depth MSAA |
|---|---|---|
| private | `StoreAndMultisampleResolve` + resolve | `Store` |
| memoryless | `MultisampleResolve` + resolve | `DontCare` |

Résultat identique au pixel ⇒ **le resolve, pas le stockage, détermine l'image**.
C'est la preuve que la promotion memoryless est neutre visuellement, y compris
avec MSAA.

## 4. Test B — bindless Tier 2 vs classic

Une seule source MSL (`shaders/quad.metal`), compilée deux fois
(`-DUSE_AB=0` / `-DUSE_AB=1`). Même arithmétique d'échantillonnage :

```metal
uint idx = min(uint(in.uv.x * float(p.count)), p.count - 1u);   // variante AB
float2 luv = float2((in.uv.x - float(idx)/float(p.count)) * float(p.count), in.uv.y);
return ab.t[idx].sample(ab.s[idx & 1u], luv);
```

* **classic** : 16 draws, un `[[texture(0)]]` + `[[sampler(0)]]` par draw,
  scissor de 4 px par bande.
* **argument buffer** : 1 draw, index dynamique dans `texture2d<float> t[16]` et
  `sampler s[2]` portés par `[[buffer(0)]]`.

La réflexion du pipeline confirme la disposition et **l'espace d'index
partagé** entre types de ressources :

```
binding index=0 name=ab type=buffer dataSize=144
  member t  offset=0    dataType=array arrayLength=16 elementType=texture
  member s  offset=128  dataType=array arrayLength=2  elementType=sampler
```

donc textures 0..15, samplers 16..17 — pas deux espaces séparés.

| variante | draws | sha | couleurs distinctes |
|----------|-------|-----|---------------------|
| classic | 16 | `3001a3581f767a85` | 2296 |
| argument buffer | 1 | `3001a3581f767a85` | 2296 |

`memcmp == 0` sur 16 384 octets, aucun log, aucun `error`. L'indexation
dynamique d'un tableau de textures et d'un tableau de samplers dans un argument
buffer Tier 2 est donc **exactement** équivalente aux bindings classiques, y
compris pour la sélection nearest/linear par bande.

## 5. Test C — les quatre configurations interdites

Chaque ligne est un processus séparé. « Sans debug layer » = exécution
normale ; « assert » = `MTL_DEBUG_LAYER=1 MTL_DEBUG_LAYER_ERROR_MODE=assert`
(+ `MTL_SHADER_VALIDATION=1`).

| cas | configuration | sans debug layer | avec assert | message exact |
|-----|---------------|------------------|-------------|---------------|
| **C_a** | memoryless depth, `mipmapLevelCount=2`, Clear/DontCare | accepté | **accepté** | — (aucun écart détecté) |
| **C_b** | memoryless depth, `loadAction=Load` | accepté | **refusé** | `Memoryless attachment cannot be loaded as it have no memory to load from.` |
| **C_c** | memoryless depth, `storeAction=Store` | accepté | **refusé** | `Memoryless attachment content cannot be stored in memory.` |
| **C_d** | memoryless MSAA4 couleur, `StoreAndMultisampleResolve`, `resolveTexture=nil` | accepté | **refusé** | `Memoryless attachment content cannot be stored in memory.` **+** `MTLStoreActionStoreAndMultisampleResolve store action at attachment 0 requires resolve texture` |
| C_a2 | *contrôle* private depth, mip=2, Clear/Store | accepté | accepté | — |
| C_b2 | *contrôle* private depth, `Load`, Store | accepté | accepté | — |
| C_c2 | *contrôle* private depth, Clear, Store | accepté | accepté | — |
| **C_d2** | *contrôle* memoryless MSAA4, `StoreAndMultisampleResolve`, **avec** resolve | accepté | **refusé** | `Memoryless attachment content cannot be stored in memory.` |
| **C_d3** | memoryless MSAA4, **`MultisampleResolve`**, avec resolve | accepté | **accepté** | — |
| C_d4 | memoryless MSAA4, `MultisampleResolve`, **sans** resolve | accepté | **refusé** | `MTLStoreActionMultisampleResolve store action at attachment 0 requires resolve texture` |
| C_e | memoryless couleur, `usage=RenderTarget\|ShaderRead`, Clear/DontCare | accepté | accepté | — (le flag `ShaderRead` seul ne déclenche rien) |
| **C_f** | blit **depuis** une texture memoryless | **refusé à l'exécution** | refusé | `sourceTexture is Memoryless and cannot be used for copy operations!` / `status=Error code=9 Invalid Resource` |
| C_f2 | *contrôle* blit depuis une texture private | accepté | accepté | — |

Trois choses à retenir, contre Gemini sur un point :

1. **(a) est faux sur macOS.** `mipmapLevelCount=2` sur une texture memoryless
   n'est rejeté par aucune couche (ni création, ni encodage, ni GPU validation,
   ni `assert`). Le garde-fou doit rester dans le moteur, mais on ne peut pas
   compter sur Metal pour l'attraper ici.
2. **(d) est refusé, mais pas pour la raison annoncée.** `C_d` viole **deux**
   règles : le `StoreAndMultisampleResolve` sur une attachment memoryless est
   illégal *en soi* (`C_d2`, avec resolve, est refusé pareil), et le resolve
   manquant est un second motif. La combinaison légale pour du MSAA memoryless
   est **`MTLStoreActionMultisampleResolve` + `resolveTexture`** (`C_d3`,
   accepté) — jamais `StoreAndMultisampleResolve`.
3. **Rien de tout ça n'est visible sans debug layer** sauf `C_f`, qui échoue en
   `Invalid Resource` à l'exécution. Les cas `C_b`/`C_c`/`C_d` sortent
   `status=Completed`, `error=none`, zero log : en release, la promotion est
   silencieusement acceptée avec un comportement indéfini.

## 6. Test D — resourceID nul

Argument buffer `ABArgs` alloué à `encodedLength` (144 o) et laissé à zéro,
`setTexture:` / `setSamplerState:` jamais appelés, un draw, puis
`MTL_SHADER_VALIDATION=1`.

```
[cmdBuf logs] #1 type=0 encoder=<no label> function=fs_stripe at (no file):0
    description: Null texture access
MTLTexture:<resource description unavailable> used in fragment function: "fs_stripe",
pipeline: "(null)", pipeline UID: "B5676F6C…B95C"
Error detected in drawPrimitives:vertexStart:vertexCount: in encoder with label "<no label>"
[cmdBuf logs] count=1   logState messages=0
RESULT|D|PASS|logs=1 logState=0 status=Completed
```

* l'entrée existe, avec le texte `Null texture access` et le nom de la fonction ;
* **`status` reste `Completed`** et `error` reste `nil` : Gemini a raison, il ne
  faut pas attendre un échec de status ;
* sans `MTL_SHADER_VALIDATION=1` : **zéro entrée, zéro erreur**, et l'image
  sort entièrement à zéro (`sha=9c1bda7f8c872325`, 1 couleur) — le draw est
  simplement perdu.

## 7. Deux pièges d'implémentation trouvés en construisant l'oracle

Ils coûtent des heures s'ils ne sont pas connus, et **aucun ne produit
d'erreur sans debug layer**.

**(1) Sampler d'argument buffer.**
`MTLSamplerDescriptor.supportArgumentBuffers` doit être `YES` dès la création,
sinon :

```
-[MTLDebugArgumentEncoder setSamplerState:atIndex:]:585: failed assertion
Sampler state did not have supportArgumentBuffers flag set on creation,
but is used with argument buffers
```

Sans debug layer : l'AB s'encode, le rendu sort **partiellement faux et non
déterministe** (deux exécutions successives ont donné 512 puis 2049 couleurs
distinctes, une fois l'image entièrement zéro). Après le correctif : bit-exact
et stable sur toutes les exécutions.

**(2) L'encodeur dérivé du binding perd les tableaux.**
`[device newArgumentEncoderWithBufferBinding:]` renvoie un encodeur de
**136 octets** pour une structure que la réflexion mesure à **144** : il ne
compte qu'un élément des tableaux `t[16]` et `s[2]`, et les `setTexture:atIndex:`
au-delà du premier sont silencieusement ignorés (seul `t[0]` et un sampler
apparaissent dans le buffer, vérifiable avec `ORACLE_AB_DEBUG=1`). Le chemin qui
fonctionne est `[device newArgumentEncoderWithArguments:]` avec des
`MTLArgumentDescriptor` explicites (`arrayLength`, `index`, `textureType`) :
144 octets, tous les éléments encodés, rendu bit-exact.

À noter aussi : `-[MTLFunction newArgumentEncoderForBufferAtIndex:]` **n'existe
plus** dans le SDK macOS 27 (il n'est déclaré que par erreur dans le bloc
`@protocol MTLArgumentEncoder` ; l'appel lève `unrecognized selector`). Il faut
passer par la réflexion (`MTLPipelineOptionBindingInfo`) ou par des
descripteurs explicites.

## 7b. Test F — le resolve MSAA dans la passe qui dessine (`engine-patches/0542`, 2026-11-28)

Question : `copy_t2t_enc` résout aujourd'hui un `nvnCommandBufferDownsample` dans une passe à part — la passe
de jeu fait `Store` des échantillons 4x, puis une passe sans draw les recharge (`Load`) et
`StoreAndMultisampleResolve`. 0542 fait faire ce resolve au store de la passe qui a dessiné. Est-ce le même
résultat, et sous quelle forme exacte Metal l'accepte-t-il ?

Montage : cible couleur RGBA8Unorm 4x 64x64 `.private` + depth 4x, destination 1x `.private`, triangles
pseudo-aléatoires (LCG déterministe) à tous les angles avec test de profondeur `Less` — les bords traversent
l'intérieur des pixels, donc le resolve moyenne des échantillons inégaux. La destination est d'abord remplie
d'une sentinelle (magenta) dans une passe à part. Quatre modes, mêmes draws :

| mode | passe de dessin P | après P |
|---|---|---|
| 0 séparé (le moteur aujourd'hui) | `Clear` … `Store` | passe R : `Load` + `StoreAndMultisampleResolve` → D, aucun draw (comme `copy_t2t_enc`, textures de base) |
| 1 fusionné à la création | `resolveTexture = D`, `StoreAndMultisampleResolve` | rien |
| 2 fusionné, store différé (**ce que 0542 encode**) | `resolveTexture = D`, `storeAction = Unknown`, puis `setColorStoreAction:StoreAndMultisampleResolve` après les draws (c'est `sd_finish`) | rien |
| 3 annulé | `resolveTexture = D`, `Unknown`, puis `setColorStoreAction:Store` | lecture de D (doit être la sentinelle), puis R comme en 0 |

F utilise `MTLRenderCommandEncoder` ; **F4 refait tout avec les encodeurs Metal 4** du moteur
(`MTL4CommandQueue`, `MTL4CommandBuffer` sur un allocator, `MTL4RenderPassDescriptor`, tables d'arguments
`MTL4ArgumentTable` adressées par draw, residency set, barrière consommateur au début de chaque encodeur et
producteur à la fin, comme `enc_r_begin_pass` / `m4_end`). Un `MTL4CommandBuffer` n'a ni `logs` ni `status` :
l'état est l'`error` du `MTL4CommitFeedback`, les messages de validation shader passent par le `MTLLogState`.

Sortie réelle (`MTL_DEBUG_LAYER=1 MTL_DEBUG_LAYER_ERROR_MODE=assert MTL_SHADER_VALIDATION=1`, extrait de
`out/assert.log`) :

```
== TEST F: 4x MSAA RGBA8Unorm 64x64, resolve in a pass of its own vs in the pass that drew it (MTLRenderCommandEncoder encoders) ==
  --- scene 0 (6 triangles) ---
    separate     sha=6b6379dd6ccd86f7 distinct_colors=38 first_px=(0,0,0,255)
    fused        sha=6b6379dd6ccd86f7 distinct_colors=38 first_px=(0,0,0,255)
    fused        sha=6b6379dd6ccd86f7 distinct_colors=38 first_px=(0,0,0,255)
  mode 1 vs mode 0:  compare: memcmp == 0 (bit-identical, 16384 bytes)
  mode 2 vs mode 0:  compare: memcmp == 0 (bit-identical, 16384 bytes)
  distinct colours 38, of which at least 31 are averaged edge pixels
  --- scene 1 (24 triangles) ---       sha=3476920865abb435 (x3)  memcmp == 0 (x2)  175 colours, >= 150 averaged
  --- scene 2 (48 triangles) ---       sha=07a98b874eace791 (x3)  memcmp == 0 (x2)  481 colours, >= 432 averaged
== TEST F4 (Metal 4 encoders) ==       the same three shas, memcmp == 0 everywhere, "[MTL4] commit feedback: no error   logState messages=0"
== TEST F_cancel / F4_cancel ==
  _MTLDebugValidateDeferredStoreActionOnDevice:4497: failed assertion `Deferred Store Action Validation
  Store action for color attachment index 0 must be one of MTLStoreActionMultisampleResolve or MTLStoreActionStoreAndMultisampleResolve
== TEST F_srgb: RGBA8Unorm drawn through an RGBA8Unorm_sRGB view, resolved in the pass into an sRGB view of the destination ==
    separate     sha=9bb30fa33124b86c distinct_colors=481 first_px=(249,186,224,255)
    fused        sha=7c9aa76d086ac0e9 distinct_colors=481 first_px=(249,186,224,255)
  compare: memcmp != 0, 2486 differing bytes of 16384; first at 4 (7d vs b7)
  differing bytes 2486 of 16384, largest difference 73
== TEST F_srgb_mix: ... resolved in the pass into the LINEAR destination (formats differ) ==
  _MTLDebugValidateRenderPassDescriptorAndTrackAttachments:370: failed assertion `RenderPass Descriptor Validation
  Texture PixelFormat MTLPixelFormatRGBA8Unorm_sRGB does not match Resolve PixelFormat MTLPixelFormatRGBA8Unorm
```

Résumé (`out/assert.log`, exit 0 ; `out/plain.log` sans couche de validation, exit 1 à cause du seul D, voir §6) :

```
F_s0    PASS                 diff=0 colours=38 logs=0 logState=0        (idem F_s1 175, F_s2 481)
F4_s0   PASS                 diff=0 colours=38 logs=0 logState=0        (idem F4_s1, F4_s2)
f_cancel  REJECTED(assert)   Deferred Store Action Validation ...       sans validation : F_cancel_s2 PASS, D garde sa sentinelle
f4_cancel REJECTED(assert)   (le même message)                          sans validation : F4_cancel_s2 PASS
F_srgb  DIFFERENT            diff=1 bytes=2486 max=73 clean=1          (même résultat sans validation)
f_srgb_mix REJECTED(assert)  ... does not match Resolve PixelFormat     sans validation : EQUAL (comportement non contractuel)
```

Ce que ça décide pour 0542 :

1. **La fusion est exacte** sur cette machine : le resolve au store de la passe de dessin donne les mêmes
   octets que la passe de resolve d'aujourd'hui, sous les deux API d'encodage, y compris sous la forme exacte
   que le moteur emploie (store différé). La passe R, son `Load` et son second store disparaissent.
2. **On ne peut pas annuler une fusion en fin de passe.** Avec `resolveTexture` posé sur le descripteur, le
   store final doit résoudre (`MultisampleResolve` ou `StoreAndMultisampleResolve`) — sinon la validation
   refuse, et sans elle le résultat est un comportement non contractuel. Conséquence dans 0542 : `sd_finish`
   résout *toujours* un slot planifié, quelle que soit la fin de la passe, et la passe ne doit pouvoir finir
   qu'au resolve : d'où le scan strict (que de l'état entre le draw d'ouverture et le Downsample).
3. **La paire sRGB / linéaire n'est pas fusionnable à l'identique** : la seule forme légale (vue sRGB → vue
   sRGB) moyenne les valeurs décodées, pas les octets stockés comme le resolve linéaire d'aujourd'hui. 0542
   exige des formats Metal strictement égaux (attache = texture de base = destination).

Le même résultat, à travers le vrai rejeu du moteur (`mtl_exec` sur des enregistrements faits à la main,
encodeurs Metal 4 du moteur, `MTL_DEBUG_LAYER=1` + `assert`) : `dm/gfx/tests/t_ms_fuse` (livré par 0542),
45 contrôles × `DM_PSO_MTL4` 0/1 × `DM_NVN_ENC_THREAD` 0/1 — off : 2 encodeurs (la passe et le resolve), on :
1 encodeur, octets identiques ; voir l'en-tête de `engine-patches/0542-nvn-msaa-resolve-fusion.patch`.

Non couvert ici : le gain réel (bande passante, temps GPU) — à mesurer sur appareil ; un iPhone (Apple8/9)
plutôt que cet Apple7 ; les formats flottants (RGBA16F) et la profondeur MSAA (0542 la refuse).

### 7b bis. F_mrt / F4_mrt — deux attachements, deux resolves au store d'une seule passe (le scan élargi de 0542, 2026-11-28, nuit)

Le scan élargi de 0542 (`msf_scan`, `docs/ENGINE-LOOKAHEAD.md` §6) traverse tous les draws d'une passe
— F/F4 le couvrent déjà côté Metal : chaque triangle de leurs scènes 0-2 est **un draw** (6, 24, 48 draws
dans la passe), et le store différé de la passe résout à l'identique — et il fusionne aussi une **suite de
Downsamples de plusieurs attachements** de la même passe. Question nouvelle : deux slots couleur 4x portant
chacun un `resolveTexture`, leurs deux stores différés passés à `StoreAndMultisampleResolve` en fin de passe,
donnent-ils les mêmes octets que le moteur aujourd'hui (les deux `Store`, puis **deux** passes de resolve,
`Load` + `StoreAndMultisampleResolve` chacune) ?

Montage : celui de F (64×64, profondeur 4x `Less`, scènes 1 et 2 : 24 et 48 draws), un pipeline à deux
sorties (`fs_solid2` de `quad.metal` : la couleur du triangle sur `color(0)`, une autre fonction de la
même couleur sur `color(1)`, pour que les deux destinations diffèrent), deux destinations remplies de la
sentinelle. Mode séparé contre mode fusionné-différé, encodeurs legacy (F_mrt) et Metal 4 (F4_mrt : tables
d'arguments, residency set, barrières de début et de fin d'encodeur, comme F4).

Sortie réelle (`MTL_DEBUG_LAYER=1 MTL_DEBUG_LAYER_ERROR_MODE=assert MTL_SHADER_VALIDATION=1`, la suite
complète de l'oracle, exit 0) :

```
    separate d0  sha=3476920865abb435 distinct_colors=175      (= la sha de F_s1 : d0 est la scène de F)
    fused d0     sha=3476920865abb435 distinct_colors=175
  d0 fused vs separate:  compare: memcmp == 0 (bit-identical, 16384 bytes)
    separate d1  sha=32425c519843e402 distinct_colors=175
    fused d1     sha=32425c519843e402 distinct_colors=175
  d1 fused vs separate:  compare: memcmp == 0 (bit-identical, 16384 bytes)
F_mrt_s1  PASS   diff=0 colours=175/175 clean=1          F_mrt_s2  PASS   diff=0 colours=481/481 clean=1
F4_mrt_s1 PASS   diff=0 colours=175/175 clean=1          F4_mrt_s2 PASS   diff=0 colours=481/481 clean=1
```

Ce que ça décide pour 0542 : une passe peut porter les resolves de plusieurs de ses attachements, tous
décidés à l'ouverture et tous faits au store final ; le résultat est celui des passes de resolve séparées.
C'est la forme que 0542 encode quand un Downsample suit l'autre (état seul entre eux) : la passe se ferme au
premier, les deux slots résolvent là, le second Downsample prend sa destination déjà faite. Et la règle de
F_cancel vaut slot par slot : une fois l'une des cibles posée sur le descripteur, ce slot doit résoudre —
d'où « les deux ou aucun » quand l'un des Downsamples de la suite ne passe pas la validation. Le même
résultat à travers le rejeu du moteur : `dm/gfx/tests/t_ms_fuse` cas 4 (deux attachements, 16 draws, 1
encodeur au lieu de 3, les deux destinations identiques au chemin séparé), dans les quatre modes.

## 7c. Tests G et H — la promotion memoryless de `engine-patches/0543` (2026-11-28)

`src/memless_g.m` (inclus par `main.m`). Ce que 0543 encode et que les tests A–F ne couvraient pas :
les encodeurs **Metal 4** du moteur avec son **store différé** (attaches créées `storeAction = Unknown`,
`sd_finish` pose `setDepthStoreAction:` / `setStencilStoreAction:` / `setColorStoreAction:` en fin de
passe), une Depth32Float_Stencil8 attachée **aux deux slots** (c'est ce que fait `rp_begin_ex_`), le
residency set, et la question mémoire — comment une cible promue rend-elle vraiment ses octets ?

| cas | configuration | résultat (avec `MTL_DEBUG_LAYER=1` + assert + `MTL_SHADER_VALIDATION=1`) |
|---|---|---|
| G_d32 | Depth32Float memoryless, Clear, `Unknown` → `DontCare` contre private `Unknown` → `Store` | 3 scènes, `memcmp == 0` (7, 19, 45 couleurs), commit feedback sans erreur, 0 log |
| G_ds | Depth32Float_Stencil8 memoryless sur depth **et** stencil ; la moitié des triangles écrit stencil 1 (`Replace`), un triangle plein écran ne passe que là (`Equal 1`), puis le reste | 3 scènes, `memcmp == 0` (5, 10, 22 couleurs) : le stencil vit dans les tuiles de la passe |
| G_ms | 4x RGBA8 + 4x Depth32Float memoryless, `resolveTexture` posé, `Unknown` → `MultisampleResolve` / `DontCare` contre `StoreAndMultisampleResolve` / `Store` | 3 scènes, `memcmp == 0` (38, 175, 481 couleurs) |
| G_d32_res | G_d32 avec le jumeau ajouté au residency set | **REFUSÉ** : `-[MTLDebugResidencySet validateResource:]: residency sets do not support memoryless resources.` (accepté et `memcmp == 0` sans la couche) |
| G_usage | memoryless Depth32Float_Stencil8 avec l'usage de `tex_desc` (`RenderTarget \| ShaderRead \| PixelFormatView`) | créée (`allocatedSize` 0) ; 0543 crée son jumeau `RenderTarget` seul de toute façon |
| H_tex / H_heap | 64 Mo privés écrits, puis `setPurgeableState:Empty` (texture seule / seule dans un tas de placement : `[heap setPurgeableState:]`), puis `NonVolatile` | empreinte **+0,0 Mo** à l'`Empty` (attendu 0,1 s), `currentAllocatedSize` +0,0 Mo ; réutilisable après `NonVolatile` (clear + relecture justes) |
| H_read | lecture GPU (blit, échantillonnage) d'une texture en état `Empty` | **REFUSÉ au commit** : `MTLResource … referenced in cmd buffer … is in volatile or empty purgeable state at commit` ; sans la couche : `Completed`, **l'ancien contenu** relu (0,5 écrit avant) |
| H_free / H_free_heap | les mêmes 64 Mo, libérés (dernière référence ; le tas avec) | `currentAllocatedSize` **−64,5 Mo** à l'instant, empreinte −64,5 Mo en 0,5 s |
| H_memless | un jumeau 4096×4096 Depth32Float memoryless, créé, attaché Clear/DontCare, libéré | `allocatedSize` 0 ; `currentAllocatedSize` +0,0 Mo à la création (la passe elle-même : +6,3 Mo, le même coût de premier command buffer que H_tex) |

Piège rencontré en écrivant H (et corrigé) : une texture d'un tas de placement est **non suivie** (pas de
suivi de hazard) ; le clear puis le blit dans **un seul** command buffer, sans fence, ont relu une valeur
fausse sans erreur ni log. Le clear et la relecture sont maintenant dans deux command buffers (l'ordre de
la file les sépare). Le moteur, lui, est déjà écrit pour ça (barrières Metal 4 de `enc_r_begin_pass` /
`m4_end`).

Ce que ça décide pour 0543 :

1. **La forme du moteur est exacte** (G) : promouvoir la cible de profondeur d'une passe, y compris
   D24S8 sur ses deux slots et MSAA avec resolve fusionné, ne change aucun octet, sous Metal 4 et avec le
   store décidé en fin de passe.
2. **Jamais de `res_add` sur un jumeau** (G_d32_res) — un memoryless n'a pas de mémoire à rendre résidente.
3. **La mémoire se rend en libérant, pas en purgeant** (H) : sur cette machine `Empty` ne rend rien, et
   une référence restante (un chemin du moteur que la promotion n'aurait pas prévu) serait refusée au
   commit — sans la couche, relirait l'ancien contenu sans le dire. 0543 retire donc la texture privée des
   tables du moteur (`own_alias_release_locked`, `nvn_owner.m`) : tout chemin qui la redemande en refait
   une privée, valide (mise à zéro), et la plage passe privée pour la session. Mesuré dans le vrai rejeu
   (`dm/gfx/tests/t_memless`, cas 1b, sans couche de validation) : 43,1 → 25,2 Mo alloués (−18,0 Mo, le tas
   de la cible 2048×2048) une fois le tas sorti du pool de recyclage. **Sous `MTL_DEBUG_LAYER`, l'allocation
   ne bouge pas** alors que la texture et son tas sont désalloués (références faibles nulles) : la couche
   garde ce qu'elle a suivi — une mesure mémoire se fait sans elle.

Non couvert ici : la taille de mémoire de tuile qu'un jumeau prend sur Apple9 (une cible volumineuse peut
faire découper la passe en interne par Metal, sans signe d'API) ; la comptabilité d'empreinte iOS (jetsam)
d'une texture libérée ; le gain de bande passante (aucun store de la profondeur) et de temps GPU sur un jeu.

## 8. Conclusion pour `nvn_mtl.m`

### Règles qu'on peut coder en confiance (prouvées ici)

| règle | preuve |
|-------|--------|
| **R1.** Une attachment depth memoryless n'accepte que `loadAction=Clear` + `storeAction=DontCare`. Toute autre combinaison est invalide. | C_b, C_c, C_b2/C_c2 |
| **R2.** Aucune lecture d'une texture memoryless : pas de `copyFromTexture:`, pas d'échantillonnage, pas de resolve *depuis* l'attachment MSAA stocké. | C_f, C_d2 |
| **R3.** Couleur MSAA memoryless ⇒ `storeAction=MultisampleResolve` **et** `resolveTexture` non nul. `StoreAndMultisampleResolve` est toujours refusé. | C_d, C_d2, C_d3, C_d4 |
| **R4.** Remplacer une cible depth private par memoryless ne change **aucun pixel** (mono-sample et 4x MSAA). | A, A2 |
| **R5.** Remplacer les bindings classiques par un argument buffer Tier 2 à index dynamique ne change **aucun pixel**. | B |
| **R6.** Un sampler référencé par un argument buffer doit être créé avec `supportArgumentBuffers=YES`. | §7(1) |
| **R7.** Un argument buffer incomplet/nul ne produit **ni erreur ni status d'échec** : le draw est perdu. Le moteur doit valider/compléter ses argument buffers lui-même, sans compter sur Metal. | D |
| **R8.** Un `encodedLength` d'argument encoder doit être comparé à la taille réfléchie (`MTLBufferBinding.bufferDataSize`) avant d'allouer : les deux peuvent diverger. | §7(2) |
| **R9.** Résoudre au store de la passe qui dessine (`resolveTexture` + `StoreAndMultisampleResolve`, y compris en store différé `Unknown` → `setColorStoreAction:`) donne les mêmes octets que `Store` puis une passe `Load` + `StoreAndMultisampleResolve`, encodeurs classiques et Metal 4. | F, F4 |
| **R10.** Une attache qui porte un `resolveTexture` doit finir par un store qui résout : une fusion ne s'annule pas en fin de passe. | F_cancel, F4_cancel |
| **R11.** Une attache vue sRGB ne se résout ni dans sa jumelle linéaire (refusé) ni à l'identique dans une vue sRGB (moyenne des valeurs décodées). | F_srgb, F_srgb_mix |
| **R12.** Le store différé (`Unknown` à la création, `DontCare` / `MultisampleResolve` posé en fin de passe) est légal sur une attache memoryless, sous Metal 4, y compris Depth32Float_Stencil8 sur les deux slots ; et ne change aucun octet. | G_d32, G_ds, G_ms |
| **R13.** Une texture memoryless n'entre dans aucun residency set. | G_d32_res |
| **R14.** `setPurgeableState:Empty` ne rend pas de mémoire mesurable sur cette machine, et une ressource `Empty` encore référencée fait refuser le commit : pour rendre la mémoire d'une cible promue, la libérer. | H_tex, H_heap, H_read, H_free |
| **R15.** Une texture d'un tas de placement n'est pas suivie : deux encodeurs d'un même command buffer qui l'écrivent puis la lisent ont besoin d'une fence (sinon : valeur fausse, sans erreur ni log). | H_heap (le piège) |

Conséquence pratique : la promotion memoryless et le chemin bindless peuvent
être activés/balancés par passe **sans golden-image ni diff**, et sans risque de
régression visuelle. Les garde-fous à écrire dans `nvn_mtl.m` sont ceux de
R1–R3, plus R6/R7 côté argument buffers — pas ceux de la documentation Gemini
pour le cas (a).

### Ce qui reste à valider sur iPhone

Tout ce qui précède est **macOS 27.2 sur Apple7 (M1 Pro)**. La couche de
validation est la même codebase, mais l'appareil ne l'est pas :

1. **Famille GPU.** M1 Pro = Apple7 ; un iPhone récent = Apple8/Apple9. Les
   règles de promotion peuvent être implémentées par famille.
2. **C_a (mipmapLevelCount>1 sur memoryless).** Accepté sur macOS. Non prouvé
   sur iOS : garder le refus dans le moteur, mais le tester sur device avant de
   s'appuyer dessus dans un sens ou dans l'autre.
3. **MSAA + depth memoryless** n'a été prouvé qu'en combinaison couleur+depth
   (A2). Depth MSAA memoryless seul avec resolve de depth, et stencil
   memoryless, ne sont pas couverts.
4. **`supportArgumentBuffers`** : comportement identique attendu, mais la
   création de sampler sur iOS n'a pas été exercée ici.
5. **Limites Tier 2 sur device** : nombre max d'entrées d'argument buffer,
   argument buffers sur heap (resourceID d'un slot libéré) — non testés ; seul
   le cas « buffer entièrement à zéro » l'est.
6. **Coût réel** : l'oracle prouve l'équivalence fonctionnelle, pas le gain
   (bande passante tile memory, suppression des stores). À mesurer avec le
   profileur GPU sur device.
7. **Ce qui ne se transporte pas d'Apple7 (M1 Pro) à Apple9 (A17 Pro, iPhone16,1)**
   pour 0543/0544 : les verdicts de la couche de validation (R12, R13, le refus
   au commit de R14) sont le même code et devraient tenir ; **pas** ce qui
   dépend du GPU et du système : la mémoire de tuile d'un jumeau D32S8 ou 4x
   (Apple9 en a d'autres limites ; Metal peut découper une passe en interne),
   le fait qu'`Empty` ne rende rien (la purge iOS peut se comporter autrement —
   0543 ne s'en sert pas), la comptabilité jetsam d'une texture libérée (le
   recyclage iOS libère un tas inactif en 2 s au plus, `nvn_rt_recycle.h`), et
   le gain lui-même.

## 9. Reproduire

```bash
cd tools/metal-oracle
./build.sh
./build/metal-oracle                       # sans validation
MTL_DEBUG_LAYER=1 MTL_DEBUG_LAYER_ERROR_MODE=assert MTL_SHADER_VALIDATION=1 \
  ./build/metal-oracle                     # avec validation
```

Sorties de référence : `out/plain.log`, `out/assert.log`. Deux exécutions
consécutives du même mode donnent des résumés identiques (md5 comparés) et les
mêmes sha de pixels ; `ORACLE_AB_DEBUG=1` dump l'argument buffer encodé.

Un test seul : `./build/metal-oracle --test G_ds` (de même `G_d32`, `G_ms`, `G_d32_res`, `G_usage`,
`H_tex`, `H_heap`, `H_read`, `H_free`, `H_free_heap`, `H_memless`). Dernier passage (2026-11-28, après
0543/0544) : `assert` exit 0 — G 9/9 PASS, G_d32_res et H_read REJECTED(assert) comme attendu, H
MEASURED ; `plain` exit 1 à cause du seul D (§6), G et G_d32_res PASS, H_read relit l'ancien contenu.
