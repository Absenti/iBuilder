# Portage de l'étape 3 vers la chaîne de shaders de nxnative 34a7b06 (`ce42b3f44d72`)

**Branche** : `worktree-agent-a77bbcf65279d237c` (fusionnée avec `claude/ibuilder-v2-blueprint-feasibility-a263a5` à `dc070c2` pour `scripts/rust-shader-chain.txt` et `IBUILDER_ENGINE_NEXT`).
**Base** : l'arbre que `scripts/make-next-base.sh` construit (`target/engine-sync/base-next` : LNPANDY/NX2Apple v1.5.2 = seedds/nxnative **34a7b06** + 41 patchs + `engine-patches-next/base`).
Les 72 fichiers que `dmsh_chain.py` hache (`FILES`) y sont **octet pour octet ceux de nxnative 34a7b06** (vérifié fichier par fichier : NX2Apple et `engine-patches-next/base` ne touchent
aucun fichier de la chaîne) : l'identifiant `ce42b3f44d72` est celui de l'amont, et l'oracle de ce portage est le Python de l'amont à ce commit. De même, les fichiers de chaîne de l'hôte
livré (`target/host-work/engine`) sont exactement ceux de 033793f0 (`6c53446391cc`).

> **Mise à jour.** La chaîne courante de l'étape 3 est maintenant `e2490ba328fe` : nxnative **9f59267e** (`bfe61e92d46e`, voir `docs/ENGINE-UPSTREAM-SYNC.md` §14) avec nos patchs `engine-patches-next/0950` à `0993`. Ce n'est l'identifiant d'aucune version de l'amont. Les sections 1 à 10 décrivent le portage initial
> 033793f0 → 34a7b06 (`ce42b3f44d72`) ; le portage 34a7b06 → 2b67b381 (`da51882ee408`, NX2Apple v1.5.3) est au **§11**.

## 1. Résumé

| | |
|---|---|
| Commits de chaîne `033793f0..34a7b06` | **41** (`git log` sur l'union des `FILES` de `dmsh_chain.py` aux deux bouts : 71 + `dmsh_metalwa.py`), aucune fusion |
| Classement | 21 lecteurs du split seuls ; 12 finisseur / réécritures / ABI seuls ; 2 finisseur + split ; 4 traducteur C# seul ; 2 traducteur + finisseur (dont 1 aussi split) |
| Porté | **tout** ce qui change la sortie d'une bibliothèque faite par le pilote du téléphone (`shader_device.build`, mode source) ; 4 commits sans effet sur cette sortie sont notés « — » (§3), et 410f0c9e, hors des 41, est porté |
| Chaîne par défaut | **la nouvelle** : `ibuilder_shader::CHAIN` (alors `"ce42b3f44d72"`, aujourd'hui `"e2490ba328fe"`) ; l'étape estampille ses bibliothèques avec SA chaîne et refuse, par son nom, une construction pour une autre (celle de l'hôte, `shader_chain` lu dans le dylib) ; `scripts/rust-shader-chain.txt` suit la même valeur (un test vérifie l'accord) |
| Ancienne chaîne | **non conservée** (pas « bon marché » : deux ABI, deux gabarits, deux jeux de réécritures). Conséquence : avec l'hôte livré (`6c53446391cc`), l'étape 3 de cette app refuse de construire, par nom (§6) |
| Traducteur | `shader-bridge/` recompilé depuis les sources Ryujinx et `Program.cs` de l'arbre neuf (`scripts/build-shader-bridge.sh both` : OK, appareil + simulateur) ; son `--source-sha` est `f1523485f5de798c`, celui de l'amont (`dmsh_chain.lock xlate_source`) |
| Preuve | §7 : oracles committés refaits par le Python 34a7b06 et tests verts ; 31 000 cas différentiels identiques ; **Grizzy** (21 990 shaders) : split identique (à une ligne de commentaire documentée près), image **sha256-identique** au Python (`8720355838da96f9…`), avec le `dmsh_xlate` de l'amont comme avec le traducteur du pont ; **Ocarina** (sous-ensemble, 3 889 shaders dont 500 mesh / 20 task) : image sha256-identique (`240f91c20702c745…`) ; **le code du nouvel hôte charge toutes ces bibliothèques** (21 990 + 3 889 shaders, 0 refus, 0 échec de compilation) et refuse par nom un json d'une autre chaîne |

## 2. Méthode

1. `scripts/make-next-base.sh` (réseau ; 1,2 Go) puis un clone **nu et sans blobs** de seedds/nxnative (`target/engine-sync/nxnative.git`, 71 Mo : l'historique et les seuls blobs lus, pas un arbre) pour le `git log`.
2. Les fichiers de la chaîne aux deux bouts exportés (`target/chain-port/up-033793f0`, `up-34a7b06`), différences cumulées par fichier, puis lecture commit par commit.
3. Le port suit le Python ligne à ligne. Les deux motifs nouveaux à références arrière (la boucle d'ajout flottant bornée, les écritures bornées de `first_store`) sont pris tels quels avec `fancy-regex` (`crates/ibuilder-shader/src/pyre.rs` : `(?P=x)` → `\k<x>`), essayés seulement aux débuts de ligne possibles, sur une fenêtre (§7.4) ; les gardes d'inclusion de `dmsh_mesh` et les jetons de KK9 sont des scanners ; le reste en curseurs ou en `regex`, comme le reste du crate.
4. Les fichiers générés (`finish/abi.rs`, `templates.rs`, `finish/texts.rs`) sont refaits par leurs générateurs depuis l'arbre neuf (les générateurs refont à l'identique les fichiers d'avant depuis l'ancien arbre : vérifié avant de changer quoi que ce soit) ; `gen_templates.py` suit le nouveau format de `BLEND_ZERO` et ajoute `FLOAT_ADD_HELPER`.
5. Chaque oracle committé est régénéré par le Python 34a7b06 : `tests/fixtures/*.expect` (7 sur 99 changent : `float_add_msl` ×4, `pool_arrays` ×3), `tests/data/finish_cases.json`, `tests/data/tessmesh_cases.json` (29 sur 977), les jeux synthétiques et vecteurs du split.

## 3. Les 41 commits, et où ils sont portés

Classe : **S** lecteurs du split (`ibuilder-shadersplit`), **F** finisseur / réécritures / ABI (`ibuilder-shader`, `ibuilder-shaderbuild`), **T** traducteur C# (pont NativeAOT à recompiler), **—** sans effet sur la sortie du pilote du téléphone.

| commit | date | sujet (abrégé) | classe | porté où |
|---|---|---|---|---|
| 610baa4d | 11-23 | mesh libraries for every variation's geometry pair (PR #3191) | F+S | split : `geo_pairs.tsv` (paires `geo`, `scan::var_pairs_by`, `PairKind`) ; build : `Game::mesh_pairs(package)` + `asked_mesh_pairs`, `INPUT_TABLES` (`geo_pairs.tsv` à la place de `dual_want.tsv`), `build_mesh_libs` (`no lean geometry kernel`, `variation pairs not composed` sans ligne rouge) ; `finish::mesh::guards` + `#undef` dans `compose` ; pipeline : `SHADER_TABLES` += `geo_pairs.tsv` |
| 3cf75061 | 11-23 | blend fix-up off when both blend words are 0 (PR #3176) | F | `DMSH_BLEND_OFF_FC` (abi), gabarit `BLEND_ZERO` (`dm_blend_off`) régénéré, `blend.rs` inchangé |
| d9a70339 | 11-23 | Monolith DMPA / NDSR packs (PR #3135) | S | `scan.rs`, `archive.rs` |
| 48781edc | 11-23 | sparse misaligned shadows, bounded c[0] storage buffers, Anvil split (PR #3126) | T+F+S | pont (`ResourceManager.cs`) ; `reflect.rs` (genres bornés `sbuf`, `ubo_ptr`, `sbuf_ubo`, `sbuf_push`), `vs.rs` (l'approximation `reflect_rw` des sommets suit la même règle), `ampere::float_add_msl` (boucle bornée `FLOAT_ADD_BOUND`), `cs::first_store` (écritures bornées) ; split : `glslc.rs`, Anvil `GPUCODEONLY` |
| 2fc4e70a | 11-23 | pool runtime-selected NVN2 storage images | T+F | pont (`BindlessElimination.cs`) ; `pool.rs` (`pool_fallback`, `pool_image`, refus d'une table d'images d'un uniforme, images non marquées), `reflect.rs` (`DMSH_KIND_IMG_POOL`) |
| c25a8670 | 11-23 | dual-source blending into main0_u, drop dual_want.tsv (PR #2736) | F | `fsuint::fs_uint` (`dm_du`, `DMSH_TYPED_DUAL_FC`, sortie 1 en `[[color(0), index(1)]]`), `typed_ops` → `TypedOps {alpha, logic, dual}` (`entry_u_dual`), `fs_dual` / `main0_d` / `Job::dual_want` / `Ctx::dual_want` / la clé `dual` supprimés ; `shaderpack.rs` : `dual_want.tsv` ne change plus la construction |
| c22289c0 | 11-23 | unify Ubisoft Anvil and Scimitar forge readers (PR #3238) | S | `forge.rs` (nouveau) |
| ef8b25d2 | 11-23 | default W=1.0 for absent attributes (PR #3237) | F | `dmsh_pull.metal` → `finish/texts.rs` régénéré |
| 5205e2bb | 11-23 | narrow fu before concatenation | — | aucun effet à l'exécution (typage pyright) ; le Rust se comportait déjà ainsi |
| ba82ccb9 | 11-23 | WriteTexels bounds, VFS2 archives (PR #2906) | S | `vfs2.rs` (nouveau) |
| 811091e7 | 11-23 | ue3 wide chunks, small-window zlib, control-first records (PR #2808) | S | `archive.rs` |
| d2939c1e | 11-23 | post-compile phases through DMSH_PROGRESS (PR #2684) | — | fichier de progression du script NSP du Mac ; le Rust a ses propres lignes de progression ; aucune sortie de bibliothèque |
| d58f8a79 | 11-24 | uepak shared v8 shaders, Oceanhorn 2 | S | `uepak.rs` |
| 3bcf8213 | 11-24 | MGFX v10, raw-DEFLATE .zxnb (PR #2546) | S | `nvn.rs` |
| df20cc25 | 11-24 | DrinkBox SHADERS containers (PR #2810) | S | `dbx.rs` (nouveau) |
| 685d2aec | 11-24 | Metal 4 mesh pipeline bases, mesh_pairs.tsv prebuild | F+S | `meshstage::to_stage` (`prim`), `MeshInfo::prim`, réflexion `mesh_stage.prim` ; split : `mesh_pairs.tsv` (triplets `M`) ; pipeline : `SHADER_TABLES` += `mesh_pairs.tsv` (l'hôte le lit à côté de la carte) |
| 2f0210db | 11-24 | keep nested Else/If blocks for SPIR-V (PR #3253) | T | pont (`SpirvGenerator.cs`, `AstOptimizer.cs`, `StructuredProgram.cs`) |
| ca4ffed4 | 11-24 | Unity shaders in CRI CPK archives | S | `cpk.rs`, `unity.rs` (Unity différé, deuxième passe) |
| f856c78d | 11-24 | vendored Ryujinx sources in xlate_source_sha | T | `scripts/build-shader-bridge.sh` écrit `XlateSourceSha.g.cs` (`static partial class SwshXlate { const string SourceSha }`) avec `dmsh_chain.py --xlate-source-sha` de l'arbre |
| 5e907fb8 | 11-24 | Scimitar v27 shader archives | S | `forge.rs` (LZO1X en Rust pur) |
| 73150dd9 | 11-24 | float atomic adds out of the constant program | F | `ampere::float_add_msl` (`dm_atomic_add_f32`, `FLOAT_ADD_HELPER` après `using namespace metal;`, `ValueError` → `float atomic add rewrite failed`) |
| bd3fc779 | 11-25 | BioShock Remastered + shadercache.nx reader (PR #3247) | S | `archive.rs` (`shadercache_nx`) |
| ba15f55d | 11-25 | XCOM 2 Collection | S | `archive.rs` (tampons partagés UE3) |
| 4be2de4a | 11-25 | share the zlib header check | S | `zlib_header_at` (sans changement de sortie) |
| c07a3cc5 | 11-25 | report invalid PACx LZ4 chunks | S | message d'erreur |
| 551228c9 | 11-25 | ... zxnb reader table, nx_extract literal opens ... | S | `nvn.rs`, `nxcx.rs` (partie split) |
| 48c1154d | 11-25 | UIMAD.WIDE carry out to uniform predicate (PR #1548) | T | pont (`InstEmitAmpereAlu.cs`) |
| faf91a9d | 11-25 | skip synthetic # cover padding pairs | S | sections `# cover:` de `shader_pairs.tsv` / `pso_pairs.tsv` |
| 3736ce6a | 11-25 | Outer Wilds | F | `jobs::unity_acescc_lut` (le seul shader de 4 304 octets au sha256 `4beffc02…` reçoit ses 7 mots) |
| b89b2fee | 11-25 | Apple Metal divergent ballot and loop-break bugs (PR #2397) | F | `metalwa.rs` (nouveau : `dmsh_metalwa.apply`, KK3 + KK9, refus fermés) appliqué comme le Python : ps et cs (tâche / mesh compris) après `blend_zero`, hull après sa réécriture de tessellation, noyaux de géométrie (`_bg*`, pas le lecteur `_bgv`) ; jamais vs / ds ; `DMSH_MWA_FC` |
| 6b352934 | 11-25 | nested zstd archive members (PR #1764) | S | `archive.rs`, `scan::Left` |
| 62bcfd20 | 11-26 | preserve shared cache blobs in library images | — | `shader_lib.write(share=)` partage les octets identiques de l'image du **Mac** (blobs de son cache SQLite) ; le pilote du téléphone écrit son image finale sans `share` : aucun effet sur la bibliothèque de l'app |
| eed6ffc9 | 11-26 | bounded int(cond) word-1 indices in first_store and float_add_msl | F | `cs::first_store` (`FIRST_STMT`, `block` → refus si le bloc n'est pas fait d'écritures), `ampere::float_add_msl` |
| 59fc8445 | 11-26 | float colours into 16-bit float targets toward zero (PR #3348) | F | `DMSH_BLEND_ROUND_BITS` 2 → 3, `DMSH_ROUND_F16` (abi), `dm_rop` du gabarit régénéré |
| f90ba1de | 11-26 | Fenrir NSGZ shader records (PR #3236) | S | `nsgz.rs` (nouveau), `inflate::gzip_member` |
| 58c30cd3 | 11-27 | preserve commas in source paths | S | garde des clés de paires de capture ; la partie chemins JSON ne concerne que la ligne de commande Python |
| f7f128a4 | 11-27 | dm_mwa_ballot always_inline, KK3 off by default (#3405) | F | `metalwa::helper3` (porté à l'état final) ; `DMSH_MWA_FC` |
| a7df99f8 | 11-27 | per-location interpolation on indexed fragment inputs (PR #3408) | T | pont (`CodeGenContext.cs`, `Declarations.cs`, `Instructions.cs`, `SpirvGenerator.cs`) |
| 715a9403 | 11-27 | CRA member sizes and bounds | S | `cra.rs` |
| fed937db | 11-27 | Yaz0 in batches of whole groups (PR #3295) | — | vitesse seule, sortie et erreurs identiques : non porté |
| d67a69af | 11-27 | Dragon Ball Xenoverse 2 | S | `archive.rs` (membres EMZ) |

**Hors des 41, mais dans la bibliothèque** : les modules que le split et la construction importent sans que `dmsh_chain.py` les hache ont aussi été passés en revue sur `033793f0..34a7b06`
(`c1_guard.py`, `cb_extent.py`, `shader_lib.py`, `romfs.py`, `shader_cache.py`, `game.py`, `unityfs.py`, `cpk.py`, `cra.py`, `uepak.py`, `forge.py`…) :

* **410f0c9e** (PR #3172) retire l'horodatage de la première ligne de `c1_full.tsv` et `cb_extent.tsv` : `tablerows::table_head(chain, inputs)` ne l'écrit plus. Trouvé par la preuve (§7) :
  sans lui, ces deux tables étaient les deux seuls fichiers différents de l'image de Grizzy. Les images sont maintenant identiques **octet pour octet**, et deux constructions des mêmes
  entrées écrivent les mêmes tables ;
* **de4ca24d** (disposition Unity 2017.2, `unityfs.py`) : `unity_trees.rs` régénéré depuis l'arbre neuf ;
* sans effet sur la sortie : 5fa41f31 (cache SQLite du Mac compressé), c6cfe86b (progression), c6842143 (`romfs.py` glob plus rapide), 73d19ea8 (`uepak.py` : chemins `.ucas`
  factorisés), ee63b843 et a694f179 (`game.py` : validation de `shader_covers`, défauts mémoire Switch 2 : pas des clés `nvn_*` / `shader_*`).

Révisions du split : `SPLIT_REV` 3 → 4 (tous les jeux sont refendus : les tables de paires changent pour tous) ; familles nouvelles dbx, forge, nsgz, shadercache-nx, vfs2, zxnb ; cpk 2, cra 2, ue3 3, unity 2, unreal-pak 3 ; format de mémo `SSMEMO02`.

## 4. L'ABI (`dmsh_abi.h`)

`KIND_IMG_POOL "img_pool"`, `BLEND_ROUND_BITS` 2 → 3, `ROUND_F16 4`, `BLEND_OFF_FC 217`, `MWA_FC 220`, `TYPED_DUAL_FC 234` : `finish/abi.rs` régénéré (générateur inchangé). Rien n'est retiré à 34a7b06
(`DMSH_NVN2_STAGE_BANK` ne part qu'après le pin, sur `main`).

## 5. Le traducteur

* `scripts/build-shader-bridge.sh both` avec `IBUILDER_ENGINE_DM=target/engine-sync/base-next` : 235 fichiers C#, `Program.cs` sha256 `b01ef914…`, condensé de sources `f1523485f5de798c`
  (= `xlate_source` de `dmsh_chain.lock`), deux frameworks signés (appareil plateforme 2, simulateur plateforme 7), exports `hc_ryujinx_translate`, `hyper_shader_bridge_*`.
* Seul changement du script : écrire la classe partielle `SourceSha` quand le `Program.cs` de l'arbre est partiel (f856c78d) ; un arbre ancien garde son chemin (ressources `src0` / `src1`).
* Le pont est ensuite publié **pour osx-arm64** depuis les mêmes sources (`tools/chain-port/bridge-engine.sh`, `bridge-cli.c` : le dylib derrière la ligne de commande de `dmsh_xlate`)
  pour comparer SA traduction à celle du binaire de l'amont sur un jeu entier (§7).

## 6. La chaîne vient de l'hôte, l'étape dit la sienne

Avant : l'étape 3 nommait sa bibliothèque et estampillait ses json avec la chaîne qu'on lui DONNE (celle de l'hôte). Une étape d'une chaîne associée à un hôte d'une autre aurait produit des
bibliothèques que l'hôte accepte et lit de travers. Maintenant :

* `ibuilder_shader::CHAIN` (= `ibuilder_shaderbuild::SHADER_CHAIN`) : la chaîne que ce code implémente ; `chain_mismatch(asked)` donne le refus, par nom ;
* `ibuilder_shaderbuild::build` et `live::live_translate` refusent une chaîne demandée autre que la leur, avant de lire ou d'écrire quoi que ce soit ;
* `ibuilder-pipeline` : `ShaderBackend::shader_chain()` (le backend de `ibuilder-cli` répond `SHADER_CHAIN`) ; l'étape 3 s'arrête **avant le split** si elle diffère de `shader_chain`
  (« this app's stage 3 builds shader chain X, the host expects Y ») ;
* `scripts/rust-shader-chain.txt` = `ce42b3f44d72` (`package-ipa.sh` n'associe l'hôte neuf qu'à cette valeur) ; `crates/ibuilder-shader/tests/chain_id.rs` vérifie l'accord du fichier et de la constante.

Conséquence voulue : l'app construite avec l'hôte **livré** (`6c53446391cc`) ne construit plus aucune bibliothèque (refus nommé à l'étape 3) ; `package-ipa.sh` ne vérifie l'association
qu'avec `IBUILDER_ENGINE_NEXT=1`, il faudra donc faire de l'hôte neuf l'hôte par défaut en même temps que ce portage.

## 7. Preuve

L'oracle est partout le Python de l'arbre neuf (= nxnative 34a7b06) : ses fonctions pour les cas unitaires, et pour un jeu entier le pilote du téléphone du dépôt hôte
(`gameapp/shader_device.py` : `shader_split.py` puis `dmsh_build.py` dans le processus, en mode source), lancé par `tools/chain-port/oracle.py` avec les binaires Mac de l'arbre
(`dmsh_xlate` de l'amont, `--source-sha f1523485f5de798c`, et `spirv-cross`). Deux adaptations du pilote, sans toucher le fichier : le vrai `ctypes.util` et le vrai
`multiprocessing.util` sont importés avant son bac à sable (`forge.py` et `shader_split.py` de 34a7b06 les importent, ses doublures ne les ont pas) ; le Python est un 3.14 avec `lz4`.
Mac M1 Pro, machine partagée (charge 20 à 85) : les temps sont indicatifs.

**7.1 Cas unitaires et fixtures (committés).** Tout ce qui sert d'oracle dans les tests est refait par le Python 34a7b06 : `tests/fixtures/*.expect` (99 ; 7 changent),
`tests/data/finish_cases.json` (dont 18 cas où `main0_u` porte le double source et 80 cas nouveaux de pools d'images : `img_pool` 67 fois), `tests/data/tessmesh_cases.json`
(977 ; 29 changent : `mesh_stage.prim`, sorties de `to_stage`), les jeux et vecteurs du split (dix jeux synthétiques nouveaux `sync34-*`). Résultats :
`cargo test --release -p ibuilder-shader` tout vert ; `-p ibuilder-shadersplit` 141 réussis, 3 ignorés ; `-p ibuilder-shaderbuild --features host-tools,f2-finish` 80 réussis. `cargo test --release --workspace --no-fail-fast` : **1 265 réussis, 0 échec**, 17 ignorés (1 216 avant ; les tests nouveaux : `chain_id`, le refus du pipeline `a_backend_of_another_chain_than_the_hosts_builds_nothing_and_says_so`, `metalwa`, `pyre`, ceux du split). `scripts/build-ios-ffi.sh` : appareil et simulateur, 70 symboles `ibuilder_*` exportés, identiques à l'en-tête.

**7.2 Corpus différentiels (`tools/chain-port/stepdiff.sh`, non committés : régénérables).** Mêmes cas, fonction du Python contre fonction du Rust, texte + méta + message d'erreur :

| corpus | cas | identiques |
|---|---|---|
| les 25 générateurs de `fuzz.py` + `fuzz34.py`, 300 chacun (graine 11) | 7 500 | 7 500 |
| `metalwa`, `float_add_msl`, `first_store`, `pool_arrays`, `fs_uint`, `include_guards`, `pool_names`, 1 500 chacun | 10 500 | 10 500 |
| `metalwa`, `float_add_msl`, `first_store`, `include_guards` après le passage en scanners (graine 33), 2 500 chacun ; `metalwa` seul (graine 21) 3 000 | 13 000 | 13 000 |

(dont, pour `metalwa`, 1 191 + 1 424 cas où le Python lève `ValueError` : mêmes messages.)

**7.3 Grizzy and the Lemmings (`.nsp` d'iCloud, `brctl download` puis `evict`), jeu entier : 21 990 shaders.**

| étape | résultat |
|---|---|
| extraction (chaîne Rust, `--nsp`) | ExeFS + `RomFS.img` |
| split : Rust 0,7 s, Python 13,3 s | **identiques** (7 paquets, 6 tables) à la ligne 2 de `shader_map.tsv` près (§8) ; 767 compute, 145 geometry, 10 541 pixel, 10 537 vertex ; `geo_pairs.tsv` 145 paires, `mesh_pairs.tsv` vide |
| construction, traducteur de l'amont : Rust 93-118 s, Python 511 s | 21 990 ok des deux côtés ; image **identique octet pour octet** : 56 885 fichiers, 1 956 912 036 octets, sha256 `8720355838da96f9…d601` |
| construction, traducteur du **pont** (le code de l'app, publié pour osx-arm64) | la **même** image (sha256 `8720355838da96f9…`) ; refaite avec le code final (après §7.4) : la même encore |
| chargement par le **nouvel hôte** (`hostcheck.sh`) | 21 990 shaders demandés, **21 990 chargés**, 0 refusé (767 compute, 145 geometry, 10 541 pixel, 10 537 vertex) ; 8 200 sources compilées par l'hôte, 0 échec (887 s à froid, 4,3 s au second passage : cache de compilation de Metal) |
| refus par nom | un json réécrit avec la chaîne `6c53446391cc` : « shader … has translation chain version 6c53446391cc, but this host expects ce42b3f44d72 », refusé, les 439 autres chargés |

La preuve a trouvé deux écarts, corrigés avant ce résultat : l'approximation de `reflect` des sommets (`vs.rs reflect_rw`) refusait encore un tampon borné de `c[0]`
(160 sommets en `fatal` dans le Rust, `ok` dans le Python : 48781edc) ; et les en-têtes des deux tables (410f0c9e, §3).

**7.4 Ocarina of Time (`.nup` de `~/Downloads`, lu seulement), sous-ensemble.** Le split Rust du jeu entier (42 847 shaders : 4 125 compute, 500 mesh, 20 task, 22 352 pixel,
15 850 vertex ; DirectArchive, le conteneur relié en dur sous la racine Documents le temps du split puis délié) ; pas de split Python (il lui faudrait les 24 Go de RomFS déballés : le
split est prouvé sur Grizzy et sur les jeux synthétiques). Clés : une sur 28 de la carte, plus tous les shaders task et mesh, soit **2 029** clés ; avec les pixel shaders appariés que
les deux pilotes ajoutent, **3 889** shaders construits.

| | résultat |
|---|---|
| Python (traducteur de l'amont) 1 083 s ; Rust (traducteur du **pont**) 45 s | 3 889 ok des deux côtés ; image **identique octet pour octet** : 12 056 fichiers, 1 521 200 122 octets, sha256 `240f91c20702c745…5ded` |
| ce que l'image contient de neuf (`tools/chain-port/imgstats.py`) | `dmsh_metalwa` dans 1 160 fichiers (ballots KK3 232, `break` gardés KK9 976), `dm_atomic_add_f32` 45, `main0_u` à double source 162 (`entry_u_dual` 81), 520 `mesh_stage` dont 4 `prim` ; Grizzy : KK3 8, double source 78 |
| chargement par le nouvel hôte | les 42 847 clés de la carte demandées : les **3 889** du sous-ensemble **chargées** (147 compute, 500 mesh, 20 task, 2 648 pixel, 574 vertex), 0 refusée, les 38 958 autres sans bibliothèque (hors du sous-ensemble) ; 3 685 sources compilées par l'hôte (Metal du Mac), 0 échec ; 652 s |

La première tentative Rust sur Ocarina s'est arrêtée : un motif à références arrière (`FLOAT_ADD_BOUND`) cherché sur tout un shader épuisait le budget de pas de `fancy-regex`.
Les motifs à plusieurs lignes ne sont plus cherchés que, ancrés, aux débuts de ligne où leur première ligne peut commencer, sur une fenêtre de lignes (`pyre::sub_lines`) ; les gardes
d'inclusion et les jetons de KK9 sont des scanners. Les corpus de 7.2 ont été refaits après ce changement.

## 8. Différences voulues avec le Python

* Ligne 2 de `shader_map.tsv` : le port garde « records where each key first appears » (déjà documenté, `docs/reference/shader-split.md`) : c'est la seule différence du split de Grizzy.
* Clé de cache (déjà le cas) : la clé `dual` disparaît comme dans le Python ; le reste de la clé du Rust est la sienne (sources des crates, outils).
* **Le repli par découpe (`crates/ibuilder-shadersplit/src/carve.rs`), Rust seul, absent du Python** : pour les fichiers dont aucun lecteur n'a tiré de shader (ou dont le lecteur a refusé le conteneur), il cherche dans les octets les signatures BNSH / BAHS / GLSLC et les flux zstd, zlib, gzip, Yaz0 et LZ4 (décodés avec bornes : sortie par flux et par fichier, rapport de décompression 64, profondeur 3, octets lus par fichier 512 Mio et par jeu 2 Gio), et ne garde un candidat que si le lecteur du même format, celui qui l'ouvre en place, l'accepte avec ses contrôles (`ctl::check`). Les shaders ajoutés portent la source `carve:/<fichier>@<décalage>...` et ne le sont que si leur clé (`dm_ctl_sha16`, un hachage du contenu) n'est pas déjà dans le split : les lignes que les lecteurs ont trouvées restent telles quelles. **Désactivé par défaut** (`CARVE_DEFAULT_ON = false`) : `IBUILDER_SHADER_CARVE=1`, `--carve` du CLI `shadersplit` ou `SplitOptions::carve = Carve::On(..)`. Sur les 60 jeux synthétiques, 50 donnent les mêmes octets avec le repli ; 10 gagnent des lignes `carve:` (ce sont des jeux faits pour montrer un lecteur qui REFUSE un conteneur : mauvaise version, champs échangés, tâche en échec ; `tests/games.rs`, `CARVE_ADDS_TO`). **L'identifiant de chaîne n'en change pas** : `ibuilder_shader::CHAIN` (`ce42b3f44d72`) est une constante écrite à la main (le pin nxnative 34a7b06), pas un hachage calculé sur le code, et `scripts/rust-shader-chain.txt` n'a pas bougé ; `crates/ibuilder-shader/tests/chain_id.rs` le vérifie. `SPLIT_REV` n'est pas relevé (rien ne change tant que le repli est éteint) : qui l'allume doit refaire le split de ses jeux.
* Les lignes de progression (`DMSH_PROGRESS`, d2939c1e) et le partage d'octets de l'image du Mac (62bcfd20) ne sont pas reproduits : ni l'un ni l'autre n'atteint la bibliothèque du téléphone.

## 9. Ce qui n'est pas vérifié

* **Rien n'a tourné sur un iPhone** : ni le rendu, ni la compilation des sources par le Metal de l'iPhone, ni KK3 (`DM_NVN_METALWA=1`), ni l'arrondi F16 sur un GPU qui arrondit au
  plus proche, ni le préchargement des bases de pipelines mesh Metal 4 depuis `mesh_pairs.tsv` (la table est produite et va dans le pack ; l'hôte qui la lit n'a pas tourné).
* Le chargement par l'hôte (§7) est celui du **code source** de l'hôte neuf (la copie de `nvn_mtl.m` patchée par `paches/0007`, sha256 `198fc4b2…`, de l'arbre `target/host-work-next`
  que `IBUILDER_ENGINE_NEXT=1 scripts/build-host.sh device` a laissé dans le worktree de l'agent d'adoption, lu sans y écrire) compilé **pour macOS** et lancé sur le Metal du Mac
  (M1 Pro) ; pas le dylib iOS lui-même.
* Le traducteur du pont est prouvé par **ses sources** publiées pour osx-arm64 (même projet, même NativeAOT) ; les frameworks iOS faits des mêmes sources n'ont pas traduit ici.
* Ocarina : pas de split Python (24 Go de RomFS à déballer) ; le sous-ensemble a 3 889 shaders sur 42 847.
* Les lecteurs nouveaux du split ne sont prouvés que sur des jeux synthétiques faits par les règles du Python (aucun jeu réel de ces formats ici) ; `fed937db` (vitesse Yaz0) non porté.
* Le repli par découpe n'a tourné sur aucun jeu réel : on ne sait pas quels titres ont un conteneur que les lecteurs ratent ni ce qu'il y trouverait, ni son coût sur un RomFS de plusieurs dizaines de Go (mesuré seulement sur 2 Gio d'octets quelconques et sur les jeux synthétiques).
* Les 16 commits de chaîne entre le pin 34a7b06 et `main` (chaîne `e2de2a014976`) ne sont pas portés.
* `docs/reference/shaders.md` / `shader-split.md` décrivent encore 033793f0 (`dual_want.tsv`, horodatage des tables, `main0_d`) : à mettre à jour avec l'adoption.

## 9 bis. Pour l'adoption (ce que ce portage laisse aux autres)

* Avec ce portage, l'étape 3 refuse l'hôte livré (§6) : une IPA faite **sans** `IBUILDER_ENGINE_NEXT=1` ne construit plus de bibliothèque (refus nommé, rien de mal lu). L'hôte neuf
  doit devenir l'hôte par défaut avec ce portage ; `package-ipa.sh` ne vérifie l'association qu'avec `IBUILDER_ENGINE_NEXT=1`.
* Toutes les bibliothèques déjà construites sont à refaire (nouvelle chaîne) ; le split aussi (`SPLIT_REV` 4).
* `scripts/build-shader-bridge.sh both` avec `IBUILDER_ENGINE_DM` = l'arbre neuf (le patché de `host-work-next` convient : les fichiers de la chaîne y sont ceux de l'amont).

## 10. Reproduire

```bash
scripts/make-next-base.sh                                                     # target/engine-sync/base-next
git clone --bare --filter=blob:none https://github.com/seedds/nxnative.git target/engine-sync/nxnative.git
cargo test --release -p ibuilder-shader -p ibuilder-shadersplit; cargo test --release -p ibuilder-shaderbuild --features host-tools,f2-finish
PY=<python 3.14 avec lz4> tools/chain-port/stepdiff.sh target/chain-port/sd --n 1500 --steps metalwa,float_add_msl,first_store,pool_arrays,fs_uint,include_guards,pool_names
PY=... tools/chain-port/difftest-game.sh <dossier> <title id> <RomFS.img> <ExeFS/main> <profile-derived>        # split + build, Rust contre Python, libdiff
IBUILDER_ENGINE_DM=target/engine-sync/base-next scripts/build-shader-bridge.sh both
tools/chain-port/bridge-engine.sh target/engine-sync/base-next <dossier>; RS_ENGINE=<dossier> STEP=build-rs tools/chain-port/difftest-game.sh ...   # traducteur du pont
tools/chain-port/hostcheck.sh <target/host-work-next> <dossier> <pack: b-ce42b3f44d72.img + shader_map.tsv> [1] [--tamper]                       # chargement par le nouvel hôte
```

## 11. 34a7b06 → 2b67b381 (NX2Apple v1.5.3, chaîne `da51882ee408`)

**Base** : seedds/nxnative **2b67b381**, le pin de LNPANDY/NX2Apple v1.5.3 (`aae4c75` : moteur suivant relevé de v1.5.2 à v1.5.3). 2b67b381 est un **commit racine** (historique
écrasé) : il n'y a pas de commits à lire un par un, seulement la différence des deux arbres. Les fichiers de la chaîne aux deux bouts sont exportés du clone
`target/engine-sync/nx2apple/engine` dans `target/chain-port-v153/up-34a7b06` et `up-2b67b381` (lus seulement) ; l'oracle est le Python de 2b67b381.
`ibuilder_shader::CHAIN = "da51882ee408"`, `scripts/rust-shader-chain.txt` aussi (son commentaire disait à tort « nxnative 34a7b06 … v1.5.2 » : corrigé) ; `tests/chain_id.rs` vérifie l'accord.

### 11.1 Ce qui change, et où c'est porté

Fichiers de l'amont qui diffèrent (lignes `<`/`>` de `diff`) : `dmsh_rewrite.py` 206, `dmsh_reflect.py` 140, `dmsh_fetch.py` 91, `dmsh_build.py` 61, `dmsh_tess.py` 46, `dmsh_entry.py` 27,
`dmsh_chain.py` 18, `dmsh_wide.py` 17, `dmsh_side.py` 2, `dmsh_live.py` 1, `dmsh_abi.h`, `dmsh_xlate/Program.cs` 1. Classe comme au §3 (**F** finisseur, **T** traducteur, **—** sans effet sur la
bibliothèque du téléphone).

| changement de l'amont (fichier) | classe | porté où |
|---|---|---|
| ABI : `DMSH_POOL_MARK_FC 218`, `DMSH_TYPED_DEPTH_FC 235`, `DMSH_KIND_TEX_QUERY` / `DMSH_TEX_QUERY_MEMBER` / `DMSH_TEX_QUERY_WORDS`, `DMSH_POOL_ROW_WORDS`, `DMSH_POOL_BUFFER_ABSENT` ; `DMSH_NVN2_STAGE_BANK` retiré (`dmsh_abi.h`) | F | `finish/abi.rs` régénéré par `tools/finish/gen_abi.py` (générateur inchangé ; il refait l'ancien fichier depuis l'ancien arbre) |
| `dm_pool_mark` sous la constante `dm_pool_mark_off` (FC 218) : l'hôte compile la marque hors du shader quand il n'en a pas besoin (`dmsh_reflect.POOL_MARK`) | F | `templates.rs` régénéré par `tools/gen_templates.py` (`POOL_MARK`) |
| pools « row fetch » `_cb0_40000001` : `pool_fallback` accepte `4000000[01]`, `pool_row_fetch`, struct `spvPoolRows_` / `spvPoolBuffers_` / enveloppe `spvPool_`, lecture `dm_pool_read_1d` (`ROW_POOL_READ`), marquée ; `pool_index_end` (index non équilibré : `ValueError` nommée) | F | `pool.rs` (`pool_fallback`, `pool_row_fetch`, `pool_index_end`, `pool_arrays`) ; `templates.rs` (`ROW_POOL_READ`, ajouté au générateur avec `hasattr` : un arbre ancien n'en a pas) |
| atomiques de texture sur un pool BUFFER (`.atomic_*(coord, …)` : coordonnée décalée par `dm_buffer_coord`) ; un `spvImageFence(pool[i])` n'est plus réécrit (`_buffer_pool_operation`, `pool_arrays`) | F | `pool.rs` (`has_atomic_member`, `dm_buffer_coord` dans `BUFFER_POOL_READ`, saut de la clôture) |
| `pool_early_variant` : un fragment dont la seule écriture est la marque de l'hôte (ou dont l'accesseur `device` de `spvUnsafeArray` est celui du gabarit) reçoit `main0_early`, jumeau `[[early_fragment_tests]]` de main0 sur le corps partagé ; `read_only` s'il fait `discard` ; reflet `entry_early` / `early_read_only` (`dmsh_reflect.py`, `dmsh_build.py` l.997-1048) | F | `pool::pool_early_variant` ; `post.rs` (branche ps : corps partagé si `fu` ou `early`, `side::calling(... "main0_early" ...)`, `PostOut::early`) ; `finish/mod.rs` (`entry_early`, `early_read_only` après le `side`, ordre des clés du Python) ; `dmsh_side.unit` saute `main0_early` → `finish/unit.rs` (`entries_except`) |
| reflet : pool d'images avec atomique → `atomic` + `rw` (accès de CE pool seulement, `\b`), `fetch1d` pour un pool row fetch, membre `nvn_texture_query` → `KIND_TEX_QUERY` (`dmsh_reflect.reflect`) | F | `finish/reflect.rs` (détection fidèle : frontière de mot, erreur sur index non équilibré avant le premier atomique, comme `any(...)` paresseux) |
| `discard_outputs` : un `return out;` d'un chemin déjà `discard` perd ses écritures de sorties pures et sa garde `dm_blend0` ; appelé par `finish()` après `blend_zero` (`dmsh_rewrite.py` l.1029-1189, `dmsh_build.py` l.940) | F | `blend::discard_outputs` existait (c471aaa, d'après `acc79240`) : branché dans `post.rs` après `blend_zero` ; relu contre 2b67b381 (masquage des commentaires `/*` seulement s'ils se ferment, `_immutable_bools` en scanner) |
| HMMA : `FlagAGather`, `FlagAFromD` / `FlagDKeep` / `FlagDKeepOnly` (`dm_dk[48]`), `FlagBMovm` (`bx0`, `bx1`), `HMMA_ARGS` à 20 (`dmsh_rewrite.py` l.283-355, l.605-612) | F | `hmma.rs` (`ARGS` 20, `dk[48]`, `agather`, `shm_words`, `dm_dk`) ; gabarit régénéré |
| `fs_uint` : un membre `[[depth(any\|greater\|less)]]` gardé sous `dm_wd` (FC 235), `main0_u` aussi pour un struct sans couleur ; `typed_ops['depth']` → `entry_u_depth` (`dmsh_entry.py`) | F | `fsuint.rs` (`depth_attr`, `dm_wd`, `TypedOps::depth`) ; `finish/mod.rs` (`entry_u_depth` après `entry_u_dual`) ; `ibuilder-shaderbuild/src/build.rs` : le chemin AIR (opt-in) ne fait pas la variante `bx` quand `entry_u_depth` |
| `fold` : UV en espace écran que la preuve statique ne suit pas (`_screen_uv_vars` : `gl_FragCoord.x` et `.y`, réciproque d'un `.w` interpolé, à travers produits arrondis, `fma`, `clamp`, blocs imbriqués, `bool` ignorés) → appels `tiled` ; une constante par (registre, clé de partage) pour tous ses sites ; proj / frag_pos / tiled avant les varyings simples pour les 32 constantes ; jusqu'à `NFB` (8) sorties (`dmsh_fetch.py`) | F | `finish/fetch.rs` (`screen_uv_vars`, port ligne à ligne avec `pycompat::splitlines` / `strip` ; boucle `fold` réécrite : `raw`, `slot_fc`, `sites`) |
| domaine de tessellation sans entrée de patch (`main0_patchIn` absent) (`dmsh_tess.domain`) | F | `finish/tess.rs` (paramètre et struct doivent s'accorder, sinon erreur nommée ; `dm_ncp` et chargements de patch seulement s'il y en a un) |
| références `device` d'éléments larges (`dmsh_wide.py`, `_has_elem_device_ref`) | F | `wide.rs` `device_reference` (déjà dans 8af120c, revérifié) |
| NVN2 compute : le c0 compte les mots des **huit** blocs poussés (+0xa9..+0xb0) ; `nvn2_cs` = `[+0xb1..+0xb3, u16 +0xba, push0, +0xb4, +0xb5, push1..push7]` (14 valeurs) ; `stage_bank` (banque propre d'un étage graphique) retiré (`dmsh_build.py` l.559-564) | F+T | `ibuilder-shaderbuild/src/jobs.rs` (`NVN2_STAGE_BANK`, `nvn2_stage_index` supprimés) ; le traducteur lit ces clés : `Program.cs` perd `QueryAmpereStageBank` → **pont à recompiler** (§11.3) |
| `pso_manifest.tsv.gz` préféré à `pso_manifest.tsv`, lu dégzippé (`dmsh_chain.manifest_path`, `table_pairs`) | F | `game.rs` (`Game::manifest_path`, `table_pairs` via `flate2::MultiGzDecoder` ; dépendance `flate2` dans `ibuilder-shaderbuild`) |
| `shader_map.tsv.conflicts.tsv` facultatif (`dmsh_build.py` l.457-469) ; toutes les tables de paires (pas seulement `pso_pairs.tsv`) retombent sur la copie du split à côté du paquet (`load_pairs`) | F | `game.rs` (`load_pairs` : repli sur `package_dir.parent()/table`, table absente ignorée) ; la carte des conflits était déjà tolérante (commentaire mis à jour) |
| `dmsh_live.py` ne crée plus `shader_map.tsv.conflicts.tsv` vide | — | rien : `live.rs` ne touche pas ce fichier |
| `dmsh_chain.FILES` += `shader_binary.py`, `visual_concepts.py`, `spelunky_assets.py` ; `import gzip` | — | l'identifiant `da51882ee408` est une constante (historique) ; les lecteurs du split ne sont pas de ce portage |
| `dmsh_chain.lock` : `xlate_source` `f1523485f5de798c` → `d13a72c72c62c2ce`, `dmsh_xlate` `93d25d05083e17cd` → `3b7237e41457b46e` | T | non fait ici (§11.3) |

### 11.2 Preuve

Oracle : les fonctions du Python 2b67b381 (`ENGINE=target/chain-port-v153/up-2b67b381`, Python 3.14.1, `python3 -I`, `PYTHONDONTWRITEBYTECODE=1`).

**Fichiers générés.** `gen_abi.py`, `gen_templates.py`, `finish/gen_texts.py`, `tessmesh/gen_texts.py` refont à l'identique les fichiers committés d'avant depuis l'arbre 34a7b06, puis
`abi.rs` et `templates.rs` depuis 2b67b381 ; `texts.rs` et `tess_text.rs` ne changent pas.

**Oracles committés, refaits par le Python 2b67b381.**

* `tests/data/finish_cases.json` : `gen_diff_cases.py` refait d'abord le fichier committé à l'octet près avec l'arbre 34a7b06 ; avec 2b67b381, 115 cas `frag` sur 260 et 266 `typed` sur 300
  changent (`fold`, `fs_uint`). Trois familles nouvelles, ajoutées en fin de fichier avec leur propre graine (les cas d'avant gardent leurs entrées) : 160 `reflect` faits par
  `pool_arrays` (pools row fetch : `fetch1d` 40 fois ; pools d'images avec atomiques : `atomic` 82 fois ; `tex_query` ; 6 index non équilibrés → erreur), 200 `frag` à UV d'écran
  (159 `fold` réussis dont 785 appels `tiled`, 2 à 32 appels, 85 à registres mixtes ; 41 refus), 120 `typed` à sortie de profondeur (160 `main0_u` avec `dm_wd` en tout).
  `tests/finish_cases.rs` compare aussi `typed_ops.depth`. Total : 860 reflect, 460 frag, 420 typed, … ; **0 différence**.
* `tests/fixtures/*.expect` (`regen_fixtures.py`) : 9 sur 99 changent (`hmma_msl` ×4, `pool_arrays` ×5) ; 12 fixtures nouvelles des étapes nouvelles (`discard_outputs` ×5,
  `pool_early_variant` ×5 dont `standard`, `read_only` et une erreur, `screen_uv` ×2), prises dans le corpus de la graine 21.
* `tests/data/tessmesh_cases.json` (`regen_cases.py`) : 1 cas sur 977 change, un `tess_domain` sans `main0_patchIn` : `ERR` (« domain without main0_patchIn ») → `OK`.

**Tests.** `cargo test --release -p ibuilder-shader --no-fail-fast` et `cargo test --release -p ibuilder-shaderbuild --features host-tools,f2-finish --no-fail-fast` : tout vert :
**81 réussis, 0 échec, 2 ignorés** (`ibuilder-shader`) et **98 réussis, 0 échec, 2 ignorés** (`ibuilder-shaderbuild` avec ces fonctions ; 94 / 0 / 0 sans). Les tests qui dépendent de captures locales absentes de cette machine (`jobs_*_are_the_pythons`, `live_*`, échantillons Grizzy 300 / 1800, …) se signalent
dans `target/skipped-tests.log` et passent sans rien vérifier : **les clés `nvn2_cs` (14 valeurs) et la disparition de `stage_bank` ne sont vérifiées que par lecture**.

**Corpus différentiels** (`tools/chain-port/stepdiff.sh` avec `FUZZ=fuzz153.py`, nouveau : `fuzz34.py` + `discard_outputs`, `pool_early_variant` (sur la sortie de `pool_arrays` avec
`arrays`), `screen_uv`, pools row fetch / atomiques BUFFER / clôtures dans `pool_arrays`, `fs_uint` à profondeur, `pool_names` avec `pool_row_fetch`). `stepdiff.py` et `difftest.rs`
suivent `finish()` de 2b67b381 : `discard_outputs` après `blend_zero`, `main0_early` dans `chain`, méta `depth` / `early`. Les cas `chain` ont pris des réponses de traducteur
**synthétiques** (`--chain-res` : 63 `res.json` faits à la main, ps / vs / cs, 0 à 2 tampons de stockage), faute de capture réelle ici.

| corpus | cas | identiques |
|---|---|---|
| les 28 générateurs (graine 11, 300 chacun) + leurs jumeaux `chain` | 16 800 | 16 800 |
| `discard_outputs`, `pool_early_variant`, `screen_uv`, `pool_arrays`, `fs_uint`, `pool_names`, 2 500 chacun + jumeaux `chain`, graine 21 | 30 000 | 30 000 |
| idem, graine 33 | 30 000 | 30 000 |

Le premier passage des graines 21 et 33 a trouvé **un écart chacune**, `fs_uint`, corrigé avant ces chiffres : un struct qui nomme deux fois un même membre dont l'un est
`[[depth(...)]]` ; le Python écrit chaque membre de ce nom avec **son propre** attribut (`at[:-2]`, vide s'il n'en a pas), le Rust prenait celui du membre de profondeur.

**Pas refait** : aucun jeu entier (Grizzy, Ocarina) n'a été reconstruit et comparé octet pour octet au Python 2b67b381 (§7.3-7.4 valent pour 34a7b06), ni chargé par l'hôte v1.5.3.

### 11.3 Ce qui n'est pas porté, et pourquoi

* **Le traducteur.** `Program.cs` (2b67b381) ne lit plus `stage_bank` et le C# vendu (Ryujinx, `InstEmitAmpere.cs` `APushBlock`) lit les huit blocs poussés ; `xlate_source` passe à
  `d13a72c72c62c2ce`. Le pont (`shader-bridge/`) est à recompiler depuis l'arbre 2b67b381 (`IBUILDER_ENGINE_DM=<arbre> scripts/build-shader-bridge.sh both`) : ce n'est pas de ce
  portage (sources C# hors de mon périmètre). Avec l'ancien pont, la job NVN2 compute (14 valeurs `nvn2_cs`, 8 avant) serait lue par un traducteur fait pour l'ancienne disposition.
* **`('pool early depth', early_src)` dans `entries_lost`** : le Python retire `main0_early` (avec `main0_u` et le calque) quand **la compilation Metal du Mac** échoue ; le pilote du
  téléphone construit en mode source, sans compiler : rien à porter.
* **`dmsh_live.py`** ne crée plus le fichier de conflits vide : `live.rs` ne l'a jamais créé.
* **`dmsh_chain.FILES` / `dmsh_chain.lock`** : ne servent qu'au calcul de l'identifiant de chaîne, constant dans le Rust.
* **`order.rs`** (ordre de construction propre au Rust, pas une sortie) lit encore `pso_manifest.tsv` seul, pas le `.gz` : un jeu qui n'a que le `.gz` est construit dans l'ordre par
  défaut, les bibliothèques sont les mêmes.
* **Écart voulu** : `table_pairs` d'un `.gz` corrompu (ou d'un texte non UTF-8, déjà le cas avant) rend une table vide là où le Python lèverait et arrêterait la construction.
* **`shader_split.py` / `shader_binary.py`** : le split est porté par un autre agent (`crates/ibuilder-shadersplit`), pas ici.
* Le chemin AIR (`IBUILDER_AIR_EMIT`, expérimental) n'émet pas `main0_early` : `try_emit_air_for_shader` renonce pour un ps dont le reflet a `entry_early`, et la variante `bx` n'est
  pas faite quand `entry_u_depth` (repli sur la source, comme les autres formes qu'il ne connaît pas).

### 11.4 Reproduire

```bash
S=target/chain-port-v153; E=$S/up-2b67b381      # les fichiers de la chaîne de 2b67b381, exportés du clone target/engine-sync/nx2apple/engine
cd crates/ibuilder-shader
PYTHONDONTWRITEBYTECODE=1 F2_TMP=$S/tmp ENGINE=$E python3 -I tools/finish/gen_diff_cases.py > tests/data/finish_cases.json
PYTHONDONTWRITEBYTECODE=1 python3 -I tools/difftest/regen_fixtures.py $E tests/fixtures
PYTHONDONTWRITEBYTECODE=1 python3 -I tools/tessmesh/regen_cases.py $E tests/data/tessmesh_cases.json
cd ../..; cargo test --release -p ibuilder-shader --no-fail-fast; cargo test --release -p ibuilder-shaderbuild --features host-tools,f2-finish --no-fail-fast
cargo build --release -p ibuilder-shader --bin step_diff
ENGINE=$E FUZZ=fuzz153.py tools/chain-port/stepdiff.sh $S/sd --seed 21 --n 2500 --steps discard_outputs,pool_early_variant,screen_uv,pool_arrays,fs_uint,pool_names --chain-res <dossier de res.json>
```
