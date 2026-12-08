# Le split des shaders : 2b67b381 → 100a5f2 (NX2Apple v1.5.4, chaîne `e35f77e5041d`)

Pendant de [SHADER-SPLIT-PORT-v153.md](SHADER-SPLIT-PORT-v153.md) pour le passage du **split** (`crates/ibuilder-shadersplit`) de seedds/nxnative **2b67b381** (NX2Apple v1.5.3) à **100a5f2** (NX2Apple v1.5.4, pin `e64ecbb`). L'oracle est le Python de `100a5f2` (`dm/gfx/tools/shader_split.py` et ses modules).

Fichiers de l'amont qui diffèrent entre `2b67b381` et `100a5f2` dans `dm/gfx/tools/` :
- Modifiés (6) : `shader_split.py` (+1082/-56), `uepak.py` (+133/-15), `ttdat.py` (+68/-10), `rpf6.py` (+30/-2), `shader_binary.py` (+13), `forge.py` (+2/-2).
- Nouveaux (7) : `tiger.py`, `halley_pack.py`, `vfs3.py`, `idcl.py`, `parc.py`, `iga.py`, `drp.py`.

`SPLIT_REV` passe de 5 à **6** (`split.rs`) : le memo des jobs et le cache des paquets d'avant sont invalidés (changements transversaux : couverture des BNSH mono-étage non appariés, appariement MVGL `_vp`/`_fp`, `SLLZ` embarqués dans `main`, vérifications d'en-tête de section GLSLC).

Révisions de lecteurs (`record.rs`) :
- Nouvelles familles (révision 1) : `bpak`, `drp`, `glslcobj`, `halley`, `hbh1`, `hvp`, `idcl`, `iga`, `ktgl-databin`, `liquid`, `parc`, `saber`, `tiger`, `vfs3`.
- Révisions relevées : `mvgl` 2, `phyre` 3, `redengine` 3, `rpf6` 2, `snowdrop` 3, `ttdat` 3, `ue3` 6, `unreal-pak` 6, `zip` 4.

## 1. Ce qui change, et où c'est porté

Classe **S** : change ce que le split écrit (paquets `pkg/*.bin`, tables `tables/*.tsv`, ligne rouge d'erreur). **S-** : plomberie / robustesse de l'hôte Mac seulement, sortie identique. Les chemins sont ceux de `crates/ibuilder-shadersplit/src/`.

| changement de l'amont (`2b67b381 → 100a5f2`) | classe | porté où |
|---|---|---|
| `drp.py` : archives Bandai Namco DRP v4 (déchiffrement XOR big-endian par mots, membres `NSNX` bruts ou zlib) | S | `drp.rs` ; `scan.rs` (`.drp` avant `.zxnb`) |
| `halley_pack.py` : packs Halley (`HALLEYPK`, base legacy ou typée, AES-128-CBC dont la graine MT19937 est extraite de `main`, BNSH à +12) | S | `halley_pack.rs` ; `split.rs` (`Work::Halley`, planifié avec le `main` de chaque version) |
| `idcl.py` : archives id Tech 6/7 IDCL v12 (`IDCL\x0c\0\0\0`, en-tête standard `0x78` ou étendu `0x7c`, `renderProgResource`, Oodle via `OodleDecoder`) | S | `idcl.rs` ; `split.rs` (`Work::Idcl`, filtré avant les autres planificateurs) |
| `iga.py` : archives Alchemy IGA v13 (`IGA\x1a\x0d\0\0\0`, `shaders/*.igz` bruts `0xf` ou blocs LZMA1 bruts de 32 Kio `2`) | S | `iga.rs` ; `scan.rs` |
| `parc.py` + `parc_shaders` : archives Ryu Ga Gotoku PARC v2 (LE/BE, SLLZ v1, effets `GSFX4` multi-étages) + flux `SLLZ` embarqués dans `main` | S | `parc.rs` ; `scan.rs` (`scan_file_in`, `scan_main_image`) |
| `tiger.py` : archives Foundation Engine `.000.tiger` (`TAFS\x03`, `nx-`, collections v22, `CDRM` brut/zlib, bibliothèques `BAADF00D` v1/v2, `#TIGER@`) | S | `tiger.rs` ; `scan.rs` (`.tiger`, sans paires) |
| `vfs3.py` : archives Level-5 VFS3 (`VFS3\x10\0\0\0\x01\0\0\0`, `.vfxo`/`.pfxo`/`.gfxo`/`.cfxo`, blocs zstd reconstruits en trame avec dictionnaire optionnel) | S | `vfs3.rs` ; `scan.rs` |
| `glslcobj_shaders` (`.glslcobj`, Monster Boy, paires `vs`/`ps`) et `hbh1_shader` (`HBH1`/`NXGL` v1, Level-5, `#HBH1@`) | S | `nvn.rs` ; `scan.rs` (`scan_blob`, `scan_file_in`, `plain_start`, `scan_after_read`) |
| `liquid_index` / `liquid_names` / `liquid_shaders` (Liquid Engine / Frostpunk : triplet `.idx`/`.str`/`.dat`, brut ou zstd, `#LIQUID@`, type d'en-tête `Liquid Engine shaders`) | S | `liquid.rs` ; `split.rs` (`Work::Liquid`, consomme `.idx`/`.str`/`.dat`) |
| `saber_sdc_blocks` / `saber_sdc_shaders` (`shadercachenx.sdc` combiné et `common_nx64_*.sdc` indexé dans ZIP, membres stockés alignés lus sur `file_size`, `#SDC@`, `Saber shader caches`) | S | `saber.rs` ; `jobs.rs` (`zip_member_viper` lit `e.size` si `method == 0`, dispatch `.sdc` dans `Special::Zip`) |
| `hvp_shaders` (Godot Switch `.hvp` `HVP6`, effets `.zfx` `SERZ` bruts ou LZO1X via `forge::lzo1x_decompress_safe`) | S | `hvp.rs` ; `scan.rs` (`.hvp`, sans paires) |
| `bpak_shaders` (Jade Engine `BPAK`, `.sbc` LZ4, `#BPAK@`) | S | `bpak.rs` ; `scan.rs` (sans paires) |
| `ktgl_databin_shaders` (Team Ninja `databin`/`patchbin`, layouts 32 o / 24 o compact, alignement 64 Kio, `tdpack\0\0` brut ou zlib) | S | `ktgl.rs` ; `scan.rs` |
| `glslc_shaders` (en-tête de section vérifié avant le second `CTL_MAGIC` pour les métadonnées Team Ninja) ; `rgxd_shaders` (NVN2) ; `referenced_shader_copy` (`MOV Xd, Xn` avec `d ∉ {1,2}`) | S | `glslc.rs` |
| `snowdrop_lz4_shaders` (`BERG\x17\0\0\0`, blocs LZ4 bruts de 64 Kio) | S | `archive.rs` (`snowdrop_lz4_block`, `snowdrop_lz4_shaders`, appel dans `snowdrop_shaders`) |
| `redengine` : `RDHS` v5 Switch 2 (`rdhs_switch2_shaders` matériel zlib + statique brut, `#RDHS5@`) et sauts rapides (`.bundle` `POTATO70`, `.cache` `CC3W`/`CS3W`/`HCXT`, `.w3speech` `CSPW`) | S | `redengine.rs` (`RDHS_SWITCH2`, `CacheKind::Switch2`, `CacheKind::Skip`, `rdhs_nvn2_payload`, `rdhs_switch2_shaders`) ; `scan.rs` |
| `ue3` : paquets enveloppés `.xxx`/`.upk` (`UE3_WRAPPED`), `ue3_compact_build` v2 (Arkham City), révision 727/78 LZ4 + `ue3_dnbc_shaders` (BioShock Infinite) | S | `archive.rs` (`UE3_WRAPPED`, `ue3_package_ext`, `ue3_chunk_start`, `ue3_body`, `ue3_compact_build`, `ue3_dnbc_shaders`) ; `scan.rs` |
| `ttdat.py` : layout `-11` (hachages 32 bits, offsets 64 bits pleins) et décompresseur `RFPK` | S | `ttdat.rs` (`name_hash_kind`, `entries`, `inflate_rfpk`) |
| `uepak.py` : paks v5/v6 + layout compact v6 (Borderlands 3), drapeau `deleted` (`pak_shader_sources`, `legacy_jobs`, `archives`), IoStore chiffré via `key_guid`, `inline_shaders` (`probe` + cadrage Oodle `{u64 raw, u32 stored}`) | S | `uepak.rs` ; `uestore.rs` (`key_guid`, `set_key`) |
| `rpf6.py` : `SETUP_OUNCE` + `key_from_immediates` (Switch 2) | S | `rpf6.rs` (`key_from_immediates`, appelé dans `find_key`) |
| `mvgl` : `mvgl_stem`, regroupement par racine dans `mvgl_jobs`, appariement `_vp.shad`/`_fp.shad`, exclusion de la couverture mono-étage, en-tête `Media.Vision NXSH` | S | `mvgl.rs` ; `split.rs` (`separable_pairs`, `shader_map.tsv`) |
| `separable_pairs` : couverture des BNSH mono-étage non appariés + 6 tags `SINGLE_STAGE` (`#TIGER@`, `#RDHS5@`, `#LIQUID@`, `#HBH1@`, `#SDC@`, `#BPAK@`) | S | `split.rs` |
| `scan_blob` / `scan_file_in` : `VPAK\x03\x00\x01\x00` (MGS4 → `phyre_shaders`), `DMXM` (Monolith → `monolith_shaders`), `.pkdounce`/`.pkiounce` (Double Eleven) | S | `scan.rs` |
| `oodle_stop` / `_oodle_close` / `Finalize`, normalisation `source_files` Windows | S- | non nécessaire (Oodle passe par `OodleDecoder`, `walk_root` normalise déjà en `/`) |

## 2. Preuve

- **Suite Rust (`cargo test --release -p ibuilder-shadersplit -p ibuilder-shaderbuild -p ibuilder-pipeline`)** : **789 passed, 0 failed, 3 ignored** (les 3 tests `#[ignore]` sont les sondes manuelles sur un jeu réel local). `cargo clippy -p ibuilder-shadersplit --all-targets --no-deps` : **0 avertissement** dans tout le code ajouté ou modifié.
- **Jeux synthétiques (`tests/games.rs`)** : **70 / 70 jeux synthétiques** identiques octet par octet à l'oracle Python `100a5f2` sur 1, 4 et 8 fils ainsi qu'avec le mode de découpe de secours (`carve`), incluant les 3 nouveaux jeux `sync154-archives1`, `sync154-archives2` et `sync154-engines` (66 shaders, 0 `[RED]`, générés par `tools/gen_sync154.py`) et les 5 jeux existants mis à jour d'après `100a5f2` (`sync-cpk`, `sync-mvgl`, `sync153-misc`, `update-dlc`, `ue-v8-kakarot`).
- **Vecteurs endommagés (`tests/uepak.rs` et suites vecteurs)** : `tests/data/vectors-uepak.jsonl.gz` (497 vecteurs) régénéré contre `100a5f2` (`pak` v5/v6 acceptés + `probe=True` dans `ue_inline_shaders`), **7/7** tests `uepak` verts ; toutes les autres suites vecteurs (`split_rest`, `sync5`, `ttdat_frostbite`, `cpk`, `smash_trinity`, `snowdrop`, `record`) vertes sans changement de vecteurs.
- **Jeu réel — Kirby and the Forgotten Land (`01004D300C5AE000`, XCI 7,4 Gio, 9 373 fichiers RomFS)** :
  - `shadersplit --jobs 6` (Rust `--release`) : **14,0 s** ; `shader_split.py` (`100a5f2`, `J=6`) : **37,2 s** (accélération **2,7×**).
  - **27 288 shaders** (72 compute, 10 geometry, 18 451 pixel, 8 755 vertex ; 21 398 paires de variations ; 0 fichier illisible).
  - **13 / 13 `pkg/*.bin`** (156,6 Mio au total) : SHA-256 strictement identiques octet par octet (`cs_ptcl`, `cs_shader`, `gs_gfx`, `ps_gfx`, `ps_lyt`, `ps_main`, `ps_ptcl`, `ps_shader`, `vs_gfx`, `vs_lyt`, `vs_main`, `vs_ptcl`, `vs_shader`).
  - **5 / 5 tables** (`geo_pairs.tsv`, `mesh_pairs.tsv`, `pso_pairs.tsv`, `shader_facts.tsv`, `shader_pairs.tsv`) : SHA-256 strictement identiques ; **`shader_map.tsv`** (27 291 lignes) : ligne 1 et lignes 3..27291 identiques octet par octet (seul le commentaire de la ligne 2 diffère entre le Rust et le Python).
