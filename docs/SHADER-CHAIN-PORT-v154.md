# Portage de la chaîne de shaders : 2b67b381 → 100a5f2 (NX2Apple v1.5.4-rc7, chaîne `e35f77e5041d`) — finisseur et pont portés

Suite de la §11 de [SHADER-CHAIN-PORT.md](SHADER-CHAIN-PORT.md) et de [SHADER-SPLIT-PORT-v153.md](SHADER-SPLIT-PORT-v153.md), même méthode. Base visée : seedds/nxnative
**100a5f2**, le pin de NX2Apple v1.5.4-rc7 (e64ecbb). `dm/gfx/nvn/dmsh_chain.h` y vaut `e35f77e5041d` (2b67b381 : `da51882ee408`). nxnative main (efdac60) est déjà à
`dc8b73ebcd7b` : on suit le pin de NX2Apple, pas main.

**État : finisseur (F) et pont (T) portés, `CHAIN = "e35f77e5041d"`.** Le split (S) est porté à part (Gemini, `SPLIT_REV` 6, [SHADER-SPLIT-PORT-v154.md](SHADER-SPLIT-PORT-v154.md)),
et l'hôte v1.5.4 (moteur suivant relevé, même tâche). Le changement de `CHAIN` ne s'intègre qu'**avec** l'hôte v1.5.4 : un hôte v1.5.3 refuse par nom ces bibliothèques
(et l'app refuse de construire pour lui), ce qui est voulu.

Fichiers de l'amont exportés (lus seulement) dans `/tmp/chainport154/up-2b67b381` et `up-100a5f2` (`git archive` de `dm/gfx/tools`, `dm/gfx/nvn`, `dm/ios/tools`, `dm/tools`).
Les oracles d'avant sont refaits **à l'octet près** avec l'arbre 2b67b381 avant chaque régénération (`finish_cases.json`, fixtures, `tessmesh_cases.json`, `abi.rs`).

## 1. Les commits de l'amont qui touchent la chaîne, et où ils vont

Classes : **F** finisseur (`crates/ibuilder-shader`), **T** traducteur (pont C#, `shader-bridge/`, recompilé depuis les sources Ryujinx + `Program.cs` de l'arbre),
**S** split (`crates/ibuilder-shadersplit`), **—** sans effet sur la bibliothèque du téléphone (outils du Mac, cache, mise en scène des fichiers).

| commit | sujet | classe | état |
|---|---|---|---|
| 3c2793ed | dmsh_fetch : divisions par des valeurs dérivées des varyings = lectures en espace écran ; priorité proj/frag_pos > tiled > varying_locn | F | **porté** (`finish/fetch.rs` : `var_dep`, `RE_DIV_DEN`, prio 0/1/2) |
| 5a4e444f | reflet ps : `early_z`, `writes_depth` | F | **porté** (`finish/reflect.rs` `raster_facts` ; `spv_direct.rs`) |
| c01f2964 | Frostpunk : handle entier lu dans la table des samplers de c2 (`KIND_TEX_C2A`), sampler type 0 sur slot c2 → `KIND_SAMP` | F | **porté** (`reflect.rs` ; `spv_direct.rs` : même sampler, la texture repasse par la source) |
| 22dd3354 | DOOM Eternal : type 2 (SeparateSamplerId) avec la texture aussi dans un tampon uniforme → `KIND_TEX_UBO` / `KIND_TBUF_UBO` + `sreg`/`soff` | F | **porté** (`decode_ubo_samp_id` rend (texture?, sampler)) |
| 05855df1 | tableaux de slots c2 prouvés (`KIND_TEX_C2D` / `KIND_SAMP_C2D`, `c2_slots` du traducteur) | F + T | F **porté** (`c2_slot_array`, `abi.rs` régénéré) ; T avec le pont |
| 99417aac | tess : section de contrôle NVN2 (mode à +0x58) | F | **porté** (`finish/tess.rs` `control_mode`, test unitaire NVN2) |
| abc92036 | ps : plusieurs `discard` conditionnels de tête unifiés en une branche (Metal 4) — `dmsh_rewrite.discard_unify`, +289 lignes | F | **porté** (`blend::discard_unify` ; `discard_outputs` suit les conjonctions SSA) |
| 8b45c672 | insertion du discard seulement pour un `return` final | F | **porté** (même fonction, forme finale) |
| 58394982, fed17fe7 | stockage clairsemé dimensionné (`DMSH_SBLEN_BYTES`), replis en helpers `static` (`sparse_storage_inline`), `dmsh_wide` | F + T | **porté** (`ampere::float_add_msl` FLOAT_ADD_SPARSE, `steps::sparse_storage_inline` partout où l'amont l'appelle ; `dmsh_wide` : seul `if not edits` change, déjà le cas) |
| bb260083 | premières écritures du compute hissées dans le traducteur (`FirstStoreHoist.cs`) : `res['first_store']` remplace `dmsh_rewrite.first_store` | T + F | **porté** : `post.rs` ne réécrit plus, `finish::mod` recopie `res.first_store` ; `ShaderMemBatch.cs` l'écrit |
| 14c5075e, a4167f00, e707fe35, 60795286, 47ffe938, cdbefc99, 5210eb71, 90d577af | Ampere : MUFU.TANH, PRMT, F2I 64 bits, I2I.SAT, PLOP3, HMNMX2, IMMA 8 bits, ALU flottante 64 bits | T | pont à recompiler |
| e381c5b6, 70eeb9af, a863179c | arrondis : FMUL.RZ différés, 1/(2π), accumulateurs HMMA f16 | T | pont |
| eac92f34, 7220f305, bc569425, 49406fa8 | SPIR-V clairsemé, phis chaînés, ordre Slot B / Slot A | T | pont |
| `dmsh_chain.lock`, `Program.cs` (+9) | empreintes du traducteur ; `MetalFirstStore`, `c2_slots`, `first_store` | T | **pont recompilé** (source `b9484bde934a2b95`, celle du `dmsh_xlate` de l'amont) |
| b2c9cee4, 1f3cd98d, bc517ec9, db1f0560, 463c765b, fb00bee1, 5edba6ba, 3aa26e46, 9fc98342, dbdd313b, bff6a92e, 1ecba679, f1d0d4a7 | split : Halley, Monolith DMXM, VPAK, RDR Switch 2, BNSH un étage, MVGL `_vp/_fp`, VFS3, BioShock, Tomb Raider, Batman AC, Pokkén, CTR, Chrono Cross ; nouveaux `halley_pack.py`, `vfs3.py`, `drp.py`, `parc.py`, `iga.py` | S | à faire (`shader_split.py` : 1066 lignes de diff, `shader_binary.py` 13) ; `SPLIT_REV` 5 → 6 |
| 442acc37, d80f3d75, 1930891e, a886c5a1 | `posix_spawn` verrouillé, outils Metal iOS, diagnostics en octets, clé de cache sans la version de macOS, scratch hors exFAT | — | rien à porter (le téléphone construit en mode source) |

## 2. Preuve (ce qui est fait)

* `tests/data/finish_cases.json` refait par le Python 100a5f2 : reflect 42 / 860 cas changent, ps `raster` 120 / 120 (deux clés nouvelles), frag `fold` 72 / 460, typed 1 / 420.
  **0 différence** avec le Rust. Le générateur (`tools/finish/gen_diff_cases.py`) prête `stage_dir` (a886c5a1) et `dmsh_pch.spawn_run` (442acc37) aux fonctions qu'il extrait ;
  avec l'arbre 2b67b381 il refait toujours l'ancien fichier à l'octet près.
* `tests/fixtures/*.expect` (`regen_fixtures.py`) : 0 sur 107 changent ; les 4 fixtures `first_store` gardent la réponse du dernier Python qui l'avait (bb260083).
* `tests/data/tessmesh_cases.json` : inchangé.
* `cargo test --release -p ibuilder-shader --no-fail-fast` et `-p ibuilder-shaderbuild --features host-tools,f2-finish` : tout vert.

**Pas encore couvert par l'oracle** : les formes nouvelles du reflet (tableaux `c2_slots`, texture de type 2 dans un tampon uniforme, handle c2 de Frostpunk) ne sont
exercées que si le générateur en produit ; une famille `v154 reflect` est à ajouter, comme `v153` l'a été.

### 2.1 Finisseur et pont (deuxième commit)

* `stepdiff` avec `tools/difftest/fuzz154.py` (générateurs de `discard_unify`, conjonctions de `discard_outputs`, boucle FLOAT_ADD_SPARSE, `sparse_storage_inline`) et des
  réponses de traducteur synthétiques (`--chain-res`, 63 `res.json`) : graines 41 et 57, 24 000 cas chacune (dont 12 000 `chain`), **0 différence** ; 817 textes changés
  par `discard_unify`, 353 boucles FLOAT_ADD_SPARSE réécrites.
* `tests/discard_unify.rs` : les tests de `test_dmsh_discard_unify.py` (FUR, DITHER, sortie de fin, refus) et de `sparse_storage_inline`, sur les textes de l'amont.
* 9 fixtures nouvelles (`discard_unify` ×4, `discard_outputs` ×1, `float_add_msl` ×2, `sparse_storage_inline` ×2) ; `regen_fixtures.py` : aucune ancienne ne change.
* `cargo test -p ibuilder-shader` et `-p ibuilder-shaderbuild --features host-tools,f2-finish` : 216 réussis, 0 échec.
* Pont : `scripts/build-shader-bridge.sh both` avec l'arbre v1.5.4 ; il refusait d'abord `ShaderMemBatch.cs` (clés `c2_slots`, `first_store`, `local`, `mesh_stage`
  absentes), complété comme `SwshXlate.Main`. `tools/chain-port/bridge-engine.sh` : le traducteur du pont annonce la même source que le `dmsh_xlate` de l'amont (`b9484bde934a2b95`).

## 3. Reste à faire

1. S : le split (Gemini), puis un jeu entier comparé au Python 100a5f2 octet pour octet. Le seul jeu de ce Mac (Hogwarts) a sa RomFS en archive directe, que
   `tools/chain-port/oracle.py` ne lit pas : la comparaison d'un jeu entier reste à faire sur un jeu extrait.
2. Chargement des bibliothèques par l'hôte v1.5.4 (`tools/chain-port/hostcheck.sh`) quand l'hôte est construit.
