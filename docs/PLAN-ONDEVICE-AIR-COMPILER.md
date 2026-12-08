# Plan d'architecture : compilateur `.metallib` (AIR) 100 % sur iPhone

> **Objectif long terme :** générer directement sur iPhone de vrais fichiers `.metallib` (Apple Intermediate Representation, AIR 2.7/2.8 pour iOS 18/26) sans Mac, sans Xcode et sans LLVM, afin d'éliminer la compilation MSL à la volée et de sortir du plafond ~1 Gio du cache système Metal (`libraries.data`).

---

## 1. Pourquoi ce projet est possible et sans régression

### 1.1 `nxnative` supporte déjà le chargement hybride `.metallib` / `.metal`
Dans `nvn_mtl.m` (`lib_from_file` et `lib_from_map`), le moteur charge les bibliothèques via `MTLDevice newLibraryWithData:` depuis `b-<chain>/` ou `b-<chain>.img` :
- Si `<key>_b.metallib` est présent dans le dossier ou l'image du jeu, le moteur charge le bytecode AIR en **1–5 ms**, **hors du cache système de 1 Gio**.
- Si `<key>_b.metallib` est absent, le moteur retombe sur `<key>_b.metal` (`newLibraryWithSource:`).

Conséquence directe : on peut déployer un **compilateur hybride progressif** (`ibuilder-air`). Chaque shader pris en charge émet `<key>_b.metallib` ; les shaders non encore supportés retombent sur le pipeline `.metal` existant (`SPIRV-Cross` + `crates/ibuilder-shader/src/post.rs`). La couverture monte palier par palier (`0 % → 30 % → 60 % → 85 %+`) sans jamais casser un jeu.

### 1.2 Pourquoi partir du SPIR-V (et non du texte MSL)
| Approche | Forces | Verdict |
|---|---|---|
| **MSL → AIR** | Conserverait les ~25 passes texte de `post.rs` | **Écarté** : le MSL émis par `SPIRV-Cross` est du C++14 complet (`spvUnsafeArray`, templates, surcharges, références, macros). Écrire un parseur/typeur C++14 sans Clang/LLVM est irréaliste. |
| **SPIR-V → IR SSA → passes `nxnative` → `airbc` + `mtlb`** | SPIR-V est déjà un graphe SSA typé binaire ; zéro LLVM ; léger dans l'IPA | **Retenu** : on s'appuie sur `airbc` + `mtlb` (BSD-3-Clause, issus de `xenios-jp/spirv2air`), et on construit un front-end + passes IR dédiés à l'ABI `nxnative`. |

```text
Shader Switch → RyujinxShaderBridge → SPIR-V
   ├─ [Éligible AIR] → ibuilder-air (SPIR-V → IR SSA → passes nxnative → airbc → mtlb) → <key>_b.metallib
   └─ [Fallback]     → SPIRV-Cross (--msl-version 30200 --msl-argument-buffers ...) → post.rs → <key>_b.metal
```

---

## 2. Contrat technique `nxnative` et fondation `airbc` / `mtlb`

### 2.1 Surface ABI exigée par `nxnative`
Actuellement, `crates/ibuilder-shader/src/finish/spv.rs::XC` appelle `spirv-cross` avec :
```text
--msl --msl-version 30200 --msl-argument-buffers --msl-texture-buffer-native --msl-pad-fragment-output
```
Le backend AIR doit reproduire exactement l'interface attendue par `nvn_mtl.m` et la réflexion `<key>.json` :
- **Entrées/sorties :** `[[stage_in]]` et `[[attribute(N)]]` (tags `VATT`/`VATY` dans le `.metallib`), varyings `[[user(locnN)]]`, sorties couleur `[[color(N)]]`.
- **Bindings :** argument buffers (`spvDescriptorSetBuffer*`), buffers directs `[[buffer(N)]]`, textures `[[texture(N)]]`, samplers `[[sampler(N)]]`.
- **Function constants :** `[[function_constant(N)]]` (tag public `CNST` + globale `air.fc_initializer` dans le bitcode).
- **Points d'entrée multiples :** `main0` (et `main0_z` pour `vs_depth`, `main0_u` / `main0_f` / `main0_a` / `main0_l` pour les variantes fragment).
- **Identité de chaîne :** `DMSH_CHAIN` (`ce42b3f44d72` dans `crates/ibuilder-shader/src/lib.rs`).

### 2.2 Structure `airbc` + `mtlb` (référence `xenios-jp/spirv2air`, BSD-3-Clause)
- **`mtlb`** : écrit le conteneur binaire `.metallib` (en-tête `0x58` octets `MTLB`, plateforme iOS `0x82`, sections liste de fonctions avec tags `NAME`, `TYPE`, `HASH` SHA-256, `MDSZ`, `OFFT`, `VERS`, `TESS`, métadonnées publiques `CNST`/`VATT`/`VATY`, puis blobs bitcode).
- **`airbc`** : sérialise du bitcode LLVM 13 typé sans linker LLVM (`air64_v27-apple-ios18.0.0` ou `air64_v28-apple-ios26.0.0`), avec les 4 espaces d'adresses (`private=0`, `device=1`, `constant=2`, `threadgroup=3`), les intrinsics `air.*` et les métadonnées `!air.vertex` / `!air.fragment` / `!air.kernel` / `!air.function_constants`.

### 2.3 Les 6 écarts à combler par rapport à `spirv2air` brut
1. **ABI de bindings** : `spirv2air` utilise le layout bindless Xenia (`buffer(2)` + heaps), pas `[[stage_in]]` / `user(locnN)` / `spvDescriptorSetBuffer*` de `nxnative`.
2. **Types Switch / Switch 2** : matrices, `half` (FP16), `int8` / `int16` / `int64`.
3. **Structure de programme** : appels de fonctions (`OpFunctionCall` → inliner), multi-entrées dans un même `.metallib`.
4. **Images & descripteurs** : `storage image` (`OpImageWrite`), `OpImageFetch` en graphique, sampling en compute, tableaux de descripteurs.
5. **Constantes de spécialisation SPIR-V** : au-delà des `uint4` de Xenia.
6. **Passes de `crates/ibuilder-shader/src/post.rs`** : `vs_depth`, `vs_init`, `vs_pad`, `bit0_mask`, `select_guards`, `wide_loads`, `constant_reads`, `metalwa`, `tg_spill`, `compute_loops`, etc.

---

## 3. Feuille de route en 6 phases

### Phase 0 — Mesure & Cartographie (outil `air_audit`)
- **Livrables :** `crates/ibuilder-shader/src/air_audit.rs` et binaire `air_audit` (`crates/ibuilder-shader/src/bin/air_audit.rs`).
- **But :** analyser des dossiers `.spv`, des dossiers `.metal` ou des archives `b-<chain>.img` (`DMROMFS1`) pour chiffrer :
  - les opcodes SPIR-V et extensions `GLSL.std.450` les plus fréquents ;
  - la fréquence des types bloquants (`half`, `int8/16/64`, matrices, `storage image`, `function_constant`, multi-entrées) ;
  - la distribution des tailles (p50, p90, p99, max) et le repérage des shaders > 1 Mio (risque XPC `MTLCompilerService`) ;
  - l'estimation de couverture par palier (Phase 2 / Phase 3 / Phase 4).
- **Sortie :** tableau chiffré guidant l'ordre exact d'implémentation.

### Phase 1 — Brique bas-niveau `crates/ibuilder-air/` + Oracle GPU
- **Livrables :** crate `crates/ibuilder-air/` intégrant `airbc` + `mtlb` (C++17 via FFI, licence BSD-3-Clause dans `NOTICE.md`) étendue avec l'ABI `nxnative` (`[[stage_in]]`, `VATT`/`VATY`, `user(locnN)`, `CNST` bool/uint/uint4, `buffer(N)`/`texture(N)`/`sampler(N)`).
- **Validation (Oracle GPU) :** harnais Mac Metal comparant automatiquement chaque `.metallib` émis par `ibuilder-air` à la compilation de référence `xcrun -sdk iphoneos metal` (chargement `newLibraryWithData:`, création PSO, et rendu pixel/buffer identique).
- **Critère de sortie :** 1 vertex + 1 fragment + 1 compute aux normes `nxnative` valides sur Mac et iPhone.

### Phase 2 — Front-end SPIR-V « Cœur » (Vertex & Fragment simples)
- **Livrables :** décodeur SPIR-V → IR SSA typé, inliner de fonctions, passes SSA (`mem2reg`, `cse`, `instsimplify`, `dce`, `simplifycfg`), support 32-bit (`float`/`int`/`uint`/`bool`), matrices (décomposées en colonnes), structs, tableaux locaux, textures 2D/Array/3D/Cube (`sample`/`bias`/`lod`/`grad`/`fetch`), `discard_fragment`, dérivées `dFdx`/`dFdy`, `GLSL.std.450`.
- **Critère de sortie :** `23/23` fixtures de `crates/ibuilder-glvk/tests/fixtures/` + premiers shaders réels simples validés bit-à-bit sur l'Oracle GPU.

### Phase 3 — Types Switch/Switch 2 & Passes `nxnative` essentielles
- **Livrables :** types `half` (FP16), `int8`/`int16`/`int64`, `storage image` (`OpImageWrite`), multi-entrées (`main0` + `main0_z` / `main0_u` / `main0_a` / `main0_l`), et port en passes IR des transformations prioritaires de `post.rs` identifiées en Phase 0 (`vs_depth`, `vs_init`, `vs_pad`, `bit0_mask`, `select_guards`, `wide_loads`, `constant_reads`, `metalwa` KK3/KK9).
- **Critère de sortie :** > 60–75 % des shaders d'Ocarina compilés en `.metallib` valide sur Oracle GPU.

### Phase 4 — Compute Shaders & Réduction des monstres 2–5 Mo
- **Livrables :** support complet `kernel` (`threadgroup`, barrières, atomiques 32-bit et float, sampling compute, `OpImageWrite`, `tg_spill`, `compute_loops`).
- **Critère de sortie :** les compute shaders de 2–5 Mo d'Ocarina émettent des `.metallib` compacts sans passer par `MTLCompilerService` (plus de crash XPC).

### Phase 5 — Intégration hybride dans `ibuilder-shaderbuild` & `prepare.rs`
- **Livrables :** câblage derrière `IBUILDER_AIR_EMIT=1` (puis option UI) dans `crates/ibuilder-shaderbuild/src/build.rs` (fallback transparent vers `.metal` en cas de construct non supporté), mise à jour de `crates/ibuilder-pipeline/src/prepare.rs` pour sauter les `.metallib` déjà prêts, vérification `DMSH_CHAIN` et benchmarks FPS A/B sur iPhone.
- **Critère de sortie :** build complet d'Ocarina 100 % autonome sur iPhone, comparaison visuelle frame-à-frame et mesure FPS/RAM/temps de préparation.

---

## 4. Utilisation de l'outil d'audit Phase 0 (`air_audit`)

Depuis la racine du dépôt :
```sh
# Sur les fixtures du dépôt
cargo run -p ibuilder-shader --bin air_audit -- crates/ibuilder-glvk/tests/fixtures

# Sur un pack de shaders déjà construit (archive DMROMFS1 ou dossier)
cargo run -p ibuilder-shader --bin air_audit -- --top 15 /chemin/vers/b-ce42b3f44d72.img

# Sur un dossier de modules SPIR-V (.spv) avec sortie JSON
cargo run -p ibuilder-shader --bin air_audit -- --json /chemin/vers/spv_dump
```

---

## 5. Risques et garde-fous
1. **Conformité stricte à l'ABI `nxnative`** : toute divergence d'index `buffer`/`texture`/`user(locnN)` ou de `function_constant` casse le pipeline en silence → l'Oracle GPU automatisé est obligatoire dès la Phase 1.
2. **Performance GPU** : sans passes SSA (`mem2reg`, `cse`, `dce`), les registres explosent → benchmarks FPS A/B sur iPhone dès la Phase 3.
3. **Évolutions iOS** : cibler AIR 2.7/2.8 bénéficie de la rétrocompatibilité App Store d'Apple, et le fallback `.metal` garantit qu'un jeu reste toujours jouable.

---

## 6. Résultats réels Phase 0 — *Ocarina of Time* (`0400486024DEC000`, v131072)

Mesurés directement sur le `.nup` (25,6 Go) via `ibuilder-nup extract-romfs` (4 886 fichiers / 844,5 Mio en 2,1 s) → `shadersplit` (9,0 s) → `shaderbuild` (1 526 shaders représentatifs traduits en 46,2 s) → `air_audit` :

### 6.1 Volumétrie globale du jeu (`shadersplit`)
- **Total shaders extraits :** **56 214**
  - `pixel` : **32 318**
  - `vertex` : **18 913**
  - `compute` : **4 103**
  - `mesh` : **854**
  - `task` : **26**
- **Paires de variations (`shader_pairs`) :** 41 906

### 6.2 Audit SPIR-V (1 509 modules `.spv`)
- **Répartition par palier :**
  - Phase 2 (Core Graphics) : **221 / 1 509 (14,6 %)**
  - Phase 3 (Switch Graphics) : **1 034 / 1 509 (68,5 %)**
  - Phase 4 (Compute) : **254 / 1 509 (16,8 %)**
- **Fonctionnalités SPIR-V dominantes :**
  - `descriptor_arrays` : **84,5 %** (1 275) → **priorité #1 à intégrer dès la Phase 2** (le classement brut initial plaçait `descriptor_arrays` en Phase 3, mais sans lui on perd 85 % des shaders d'Ocarina)
  - `function_calls` : **21,1 %** (319)
  - `subgroups` : **13,8 %** (208)
  - `int64` : **6,2 %** (93)
  - `workgroup_mem` : **3,1 %** (47), `atomics` : **2,9 %** (44), `image_fetch` : **1,1 %**, `storage_image`/`image_write` : **0,9 %**, `fp16` : **0,1 %**, **`matrices` : 0,0 %**
- **Découverte clé sur les opcodes :**
  - `OpLoad` : **6 224 926** | `OpStore` : **4 145 539** | `OpVariable` : **3 805 198** | `OpBitcast` : **1 180 149**
  - Le traducteur `RyujinxShaderBridge` émet des millions de variables locales (`OpVariable` + `OpLoad`/`OpStore`). Une passe **`mem2reg` + `dce` + `cse`** dans `ibuilder-air` est essentielle : elle réduira massivement la taille du code avant même la génération AIR.

### 6.3 Audit Metal (1 526 fichiers `.metal`, 208,34 Mio)
- **Tailles :** **p50 = 106,2 Ko** | **p90 = 289,0 Ko** | **p99 = 396,2 Ko** | **max = 9 140,3 Ko**
- **Shaders `>= 1 Mio` (risque crash XPC `MTLCompilerService` sur iPhone) :** **4**, tous en `compute` :
  - `63c503a42355558a_b.metal` : **9 140,3 Ko** (217 492 lignes)
  - `e124fe4b4064ac83_b.metal` : **3 488,2 Ko** (91 688 lignes)
  - `5c7a86728b475517_b.metal` : **3 303,3 Ko** (88 478 lignes)
  - `04033d299ca5cfe1_b.metal` : **1 133,0 Ko** (19 502 lignes)
- **Fonctionnalités MSL fréquentes :** `spvDescriptorSetBuffer` (**99,0 %**), `half` (**42,6 %**), `discard_fragment` (**25,2 %**), `int64` (**18,0 %**), `simd_groups` (**13,7 %**), `int8/int16` (**12,4 %**), `threadgroup` (**8,5 %**), `spvUnsafeArray` (**8,5 %**).

### 6.4 Conclusion opérationnelle pour la Phase 1 & Phase 2
1. **Intégrer `descriptor_arrays` + `spvDescriptorSetBuffer` dès la Phase 2** (couvre ~99 % du modèle de binding réel d'Ocarina).
2. **Ne pas perdre de temps sur les matrices en Phase 2** (0 % dans l'échantillon d'Ocarina).
3. **Prioriser `mem2reg` + `dce`** : s'attaquer en priorité aux `OpVariable` / `OpLoad` / `OpStore` redondants permet aussi d'alléger énormément les compute shaders de 3–9 Mo.

---

## 7. Statut & résultats mesurés (Phases 2b–5)

### 7.1 Progression du corpus SPIR-V (`air_corpus --mode argbuf --verify-metal`)

| Corpus | Modules `.spv` | Phase 2b (`38e10b5`) | Phase 3 (`bd0bc25`) | Phase 4 (`771dce2`) | Post-audit (Phase 5) |
| --- | ---: | ---: | ---: | ---: | ---: |
| `ibuilder-glvk` fixtures | 6 | 5/6 (83,3 %, `metal_ok=5`) | 6/6 (100,0 %, `metal_ok=6`) | 6/6 (100,0 %, `metal_ok=6`) | **6/6 (100,0 %, `metal_ok=6`)** |
| Grizzy (`0100DFA027504000`) | 11 | 10/11 (90,9 %, `metal_ok=10`) | 11/11 (100,0 %, `metal_ok=11`) | 11/11 (100,0 %, `metal_ok=11`) | **10/11 (90,9 %, `metal_ok=10`, rejet propre `BI_Layer`)** |
| Mario Kart 8 Deluxe (`0100152000022000`) | 447 | 446/447 (99,8 %, `metal_ok=446`) | 446/447 (99,8 %, `metal_ok=446`) | 446/447 (99,8 %, `metal_ok=446`) | **444/447 (99,3 %, `metal_ok=444`, rejet propre `BI_DrawIndex`)** |
| Zelda: Ocarina of Time (`0400486024DEC000`) | 1 649 | 1 326/1 649 (80,4 %, `metal_ok=1 326`) | 1 465/1 649 (88,8 %, `metal_ok=1 460`) | 1 633/1 649 (99,0 %, `metal_ok=1 480`) | **1 606/1 649 (97,4 %, `metal_ok=1 597`)** |

En mode `--only-compute` (post-audit) : Grizzy **1/1 (100,0 %)**, MK8D **28/28 (100,0 %)**, Zelda **251/251 (100,0 %, `metal_ok=242`)**.

### 7.2 Intégration `shaderbuild` hybride (Phase 5, `IBUILDER_AIR_EMIT=1`, OFF par défaut)

Exécution bout-en-bout (`cargo run --release -p ibuilder-shaderbuild --features host-tools,f2-finish --bin shaderbuild`) :

| Jeu | Shaders OK | `.metallib` émis | Fallback `.metal` | Fichiers image | Taille image | Temps mur | Peak RSS |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Grizzy (`0100DFA027504000`) | 11 / 11 | **11 (100,0 %)** | 0 | 32 | 171 131 o | 0,12 s | 52 MiB |
| MK8D (`0100152000022000`) | 11 167 / 11 167 | **10 152 (90,9 %)** | 1 015 | 32 076 | 652 486 434 o | 40,50 s | 300 MiB |
| Zelda: OoT (`0400486024DEC000`) | 28 258 / 28 258 | **28 202 (99,8 %)** | 56 | 99 812 | 10 532 922 887 o | 474,24 s | 718 MiB |


