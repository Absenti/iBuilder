# Le split des shaders : 34a7b06 → 2b67b381 (NX2Apple v1.5.3, chaîne `da51882ee408`)

Pendant de la section 11 de [SHADER-CHAIN-PORT.md](SHADER-CHAIN-PORT.md) (lignes **F** / **T** : finisseur et traducteur) pour le **split** (`crates/ibuilder-shadersplit`, étape 1
de l'étage 3, [reference/shader-split.md](reference/shader-split.md)) : les lignes **S**. Même base : seedds/nxnative **2b67b381**, commit racine (historique écrasé), donc une seule
différence d'arbres à lire. Les fichiers du split aux deux bouts sont exportés dans `target/split-port-v153/up-34a7b06` et `up-2b67b381` ; l'arbre moteur complet de 2b67b381 (plus
`dm/gfx/nvn`) dans `target/split-port-v153/engine-2b67b381`. L'oracle est le Python de 2b67b381.

Fichiers de l'amont qui diffèrent (lignes `<`/`>` de `diff`) : `shader_split.py` 1227, `kpka.py` 160 (sorti de `shader_split.py`), `spelunky_assets.py` 129 (nouveau), `lzham.py` 117 et
`lzham_api.cpp` 23 (nouveaux), `datnx.py` 112 (nouveau), `shader_binary.py` 76, `visual_concepts.py` 59 (nouveau), `unityfs.py` 45, `yaz0.c` 42 (nouveau), `uepak.py` 13.
`dmsh_meshstage.py` ne change pas.

`SPLIT_REV` passe de 4 à **5** (`split.rs`) : le memo des jobs et le cache des paquets d'avant sont invalidés. Les révisions de lecteurs du record (`record.rs`) : apf 2, bahs 2,
redengine 2, ue3 4, unity 3, unreal-pak 4 ; familles nouvelles bethesda, bl, datnx, pak2, ppkg, renderdragon, spelunky, vc (révision 1).

## 1. Ce qui change, et où c'est porté

Classe **S** : change ce que le split écrit (paquets `pkg/*.bin`, tables `tables/*.tsv`, ligne rouge d'erreur). **S-** : vitesse seulement, sortie identique. Les chemins sont ceux de
`crates/ibuilder-shadersplit/src/`.

| changement de l'amont | classe | porté où |
|---|---|---|
| Lecteurs NVN : BAHS saute les `.sharcfb` ; Needle lit la longueur du contrôle NVN2 ; `raw_shaders` lit aussi les enregistrements de 0x28 octets de Tomodachi (relocation à s+8 vers la magie GFX/CS, triplet u64 `(0, nctl, n)` à s+0x10) | S | `nvn.rs` (`bahs_shaders`, `needle_shaders`) ; `glslc.rs` (`raw_shaders`, boucle `code_of`) |
| `adjacent_shader(..., require_compute_exit)` ; `ttdat_programs(data, label, strict)` | S | `glslc.rs` (paramètre `require_compute_exit`) ; `ttdat.rs` (`programs_strict`) |
| PACx v4 : racines `PACX4_ROOTS`, messages d'erreur PACx revus ; SARC : marque d'ordre des octets ; KTGL `.ZL_` (`ktgl_zl`) ; paquets d11 (membres bruts stockés 0, dédoublonnage, contrôle des chevauchements) | S | `archive.rs` (`is_pacx4`, `ktgl_zl`, d11) ; `scan.rs` (`.ZL_`, relecture de `head` après gust) |
| UE3 : quand le fichier n'a pas de magie de contrôle, la forme compacte (`ue3_compact_shaders` : enregistrement repéré par un octet 0x41..0x65 après six zéros, contrôle reconstruit sur le gabarit, étiquettes `#UE3@{p:x}`) | S | `archive.rs` (`UE3_COMPACT_*`, `ue3_compact_template`, `ue3_compact_build`, `ue3_compact_shaders`, appel en fin de `ue3_shaders`) |
| APF : bombe zlib (rapport 1032:1), flux zlib lu jusqu'à `usz+1` (fin exigée, octets stockés tous consommés, longueur juste) ; contrôle de plage seulement si `csz != 0` (données dans [en-tête, taille) sans chevaucher le répertoire, message nouveau) ; une entrée sautée seulement si ses deux longueurs sont nulles ; compression inconnue comptée avant lecture ; plages dédoublonnées ; `csz == 0` : entrée brute vide | S | `apf.rs` (`apf_decompress`, `apf_entries`, `apf_shaders`) |
| Unreal : `ue_inline_shaders` prend d'abord un fichier qui est **en entier** une sortie GLSLC ; `pak_shader_sources` reconnaît ses marqueurs en ASCII ou UTF-16LE (`.ushaderbytecode`, `.uexp`, `GlobalShaderCache-`) | S | `uepak.rs` (`inline_shaders`, `pak_shader_sources`) |
| Unity compute : une variante dont `targetRenderer` n'est ni 22 ni 29 est sautée (`KeyError: 'targetRenderer'` si le champ manque) ; le nom du noyau est lu avant les variantes et déballé s'il est un `FastPropertyName` ; arbres de types connus : 21 au lieu de 16 (`unityfs.py`) | S | `scan.rs` (`unity_compute`) ; `unity_trees.rs` régénéré par `tools/gen_known_trees.py` (l'ancien arbre refait l'ancien fichier) |
| Couverture des entrées du pixel : le SPH est à code+0 pour un contrôle NVN2 (base 0x18), à code+0x30 sinon (base 0x48) ; `IndexError: index out of range` hors limites | S | `scan.rs` (`ps_inputs`, `ps_inputs_pub`, `pixel_input_cover*` sur des paires (contrôle, code), `PS_INPUTS_PREFIX`) ; `split.rs` (lit les 8 premiers octets du contrôle pour savoir s'il est NVN2) |
| `shader_binary.py` : REDengine `cache_kind` (RDHS3 / NVN2), `#RDHS4@` (`rdhs_nvn2_shaders`), archives RDAR `.archive` → résultat vide | S | `redengine.rs` (`CacheKind`, `cache_kind`, `RDHS_MATERIAL`, `RDHS_STATIC`, `rdhs_nvn2_shaders` ; `is_rdhs` retiré) ; `scan.rs` (branche après FZLC) |
| Nouveaux lecteurs dans `scan_file_in` : RenderDragon (Mojang, `0x0A11DA1A`), PAK2 v1.1 (Super Evil Megacorp, RSC0 → `#RSC0@`), BSA 105 / `.fxp` (Bethesda, `#FXP@`), PPKG 2 / `.PFX` (Kylotonn, `#PFX@`) | S | `renderdragon.rs`, `pak2.rs`, `bethesda.rs` (avec `lz4_frame`), `ppkg.rs` ; branches de `scan.rs` (après NXSD, DBX, FZLC) |
| `.DATNX` (TT Games / Double Eleven, `datnx.py`) : jobs à part, membres bruts ou LZHAM | S | `datnx.rs` ; `split.rs` (`Work::Datnx`, `datnx::plan` après ttdat, ses fichiers retirés des fichiers simples). **LZHAM : `Failure::Unsupported`** (pas de décodeur ici) |
| Visual Concepts (`visual_concepts.py`) : magasins numérotés `0A`…, entrées ZIP trouvées par nom (`<étage>.<16 hex>.shader`), deflate ou Oodle (méthode 27) ; entrées embarquées dans `main` | S | `vc.rs` ; `split.rs` (`Work::Vc`, `vc::plan` en premier, fichiers des magasins filtrés de tous les planificateurs, jobs insérés à `ea_at` donc avant ceux d'EA ; type « Visual Concepts ZIP shaders », `#VC@`) ; `scan.rs` (`scan_main_image` : `vc::has_header` → `vc::embedded`). **Oodle méthode 27 : `Failure::Unsupported`** |
| Spelunky 2 (`spelunky_assets.py`) : archive chiffrée dans `main` (entre PLT et tables de déroulement, chemins `spel2:/Data/ShadersNX/…`, ChaCha, zstd) | S | `spelunky.rs` (avec la part de `nso_code.py` qu'il faut : `eh_frame_hdr`, FDE) ; `scan.rs` (`scan_main_image`, après `retro_main_forms`) |
| Tactics Ogre: Reborn (`bl_shader_archive`) : `Data/Shaders/Shader.dat`, ZIP d'un ARC GLSLC brouillé (rotation de 3 bits, deux tables XOR lues dans `main`) | S | `bl.rs` ; `scan.rs` (`scan_main_image(.., bl)`, après `glslc_shaders`) ; `split.rs` (octets de `Data/Shaders/Shader.dat`, étiquette `/[tag/]Data/Shaders/Shader.dat`) |
| Kinds à un seul étage : + `#RDHS4@`, `#FXP@`, `#PFX@` (24 entrées) | S | `split.rs` (`SINGLE_STAGE`) |
| `kpka.py` sorti de `shader_split.py` : les PAK sont lus dans l'ordre des chemins triés | S | `jobs.rs` (`by_rel` trié, stable) |
| Ordre des jobs (`big + files`) : VC avant EA, DATNX après ttdat et avant pka ; le record classe **tous** les fichiers (magasins VC compris) | S | `split.rs` (`files_all` pour `classify_files`) ; `record.rs` (`classify_source` : redengine par `cache_kind` ou `.archive`, bethesda, ppkg, pak2, renderdragon, vc, bl, datnx) |
| `spill.read_ctl_prefix` | S | `spill.rs` (`read_ctl_prefix`) |
| `yaz0.c` : Yaz0 natif (`DM_YAZ0_NATIVE`) | S- | non porté : le décodeur Rust est déjà natif ; sortie identique (oracles générés avec `DM_YAZ0_NATIVE=0`, le Python pur) |
| `write_packages` en flux, drapeau Oodle `legacy_lzna`, lectures RomFS plus rapides | S- | non porté (vitesse seulement ; `legacy_lzna` ne sert qu'à l'Oodle de l'hôte Mac, absent ici) |

## 2. Preuve

Oracle : `shader_split.py` de 2b67b381 et ses modules (`target/split-port-v153/engine-2b67b381`), Python 3.14 du venv de référence (`out/pydeps-venv`, avec `lz4`), `python3 -I`,
`PYTHONDONTWRITEBYTECODE=1`, `DM_YAZ0_NATIVE=0`, `SHADER_DEVICE_DIR` = copie de `gameapp/shader_device.py` à laquelle on ajoute, comme `tools/chain-port/oracle.py`, le vrai `ctypes.util`
(`forge.py` l'importe ; la doublure du téléphone n'en a pas).

**Oracles régénérés.** Tous les générateurs de `crates/ibuilder-shadersplit/tools/gen_*.py` rejoués avec l'arbre 2b67b381 dans `tests/data` (le générateur des vecteurs, rejoué avec
l'ancien arbre, refait `vectors-skip770` à l'identique). `gen_vectors_containers.py` : les vecteurs « cover » portent des paires (contrôle, code), un shader sur trois NVN2 (SPH à
code+0), sans tirage de plus. Nouveau générateur `tools/gen_sync153.py` : jeux synthétiques `sync153-packs`, `-cover`, `-datnx`, `-vc`, `-bl`, `-spelunky`, `-misc` et jeux d'erreur
`err153-bl-arc`, `err153-spel-cut` ; `tests/games.rs` : `sync153-packs` et `sync153-vc` dans `CARVE_ADDS_TO`.

Ce que la régénération a changé dans `tests/data` (le reste ressort à l'identique, octet pour octet une fois l'horodatage gzip écarté ; les `.gz` dont seul cet en-tête
changeait sont laissés tels quels) :

| fichier | changement | cause |
|---|---|---|
| `vectors-skip0.jsonl.gz` | 1918 → 1942 vecteurs ; `cover` (25), `unity_obj` / `unity_file`, `live` (25) | paires (contrôle, code) et NVN2 ; 21 arbres Unity connus au lieu de 16 ; vecteurs `live` refaits avec `SHADER_DEVICE_DIR` |
| `vectors-split-rest.jsonl.gz` | 91 vecteurs `pacx` sur 4164 | messages PACx de 2b67b381 (« PACx 403 root is not … », `KeyError: b'…'` sur la magie) |
| `vectors-uepak.jsonl.gz` | 3 vecteurs sur 497 | marqueurs UTF-16LE de `pak_shader_sources`, GLSLC entier dans `ue_inline_shaders` |
| `games/sync153-*` (7), `games-err/err153-*` (2) | nouveaux | `tools/gen_sync153.py` |

`vectors-skip770`, `vectors-cpk`, `-cra`, `-rpf6`, `-smash-trinity`, `-sync5`, `-ttdat-frostbite`, `-rebase`, `-snowdrop` et tous les jeux synthétiques d'avant (`expected.json`) ne
changent pas : 2b67b381 écrit pour eux les mêmes octets que 34a7b06.

Corrections faites en route : `tools/gen_games.py` lit `SDF_STAGES` dans `kpka.py` quand `shader_split.py` ne l'a plus (2b67b381 l'y a déplacé) ; le `KeyError` de
`pacx4_parts` affiche la magie comme `repr(bytes)` (`casc::py_bytes_repr`) et non en liste ; `tests/record.rs` admet que les jeux `sync153-*` soient refaits par une bibliothèque sans
record (familles nouvelles et révisions relevées) et l'exige de `sync153-bl`, `-datnx`, `-packs`, `-spelunky`, `-vc`. `gen_games.py`, `gen_rebase.py` et `gen_snowdrop.py` écrivent
leurs jeux d'erreur dans `games/` : identiques à ceux déjà rangés dans `games-err/`, ces copies sont retirées.

**Tests.** `cargo test --release -p ibuilder-shadersplit --no-fail-fast` : **173 réussis, 0 échec, 3 ignorés** (24 binaires de test ; 160 / 0 / 3 avant le portage).
`cargo test -p ibuilder-shadersplit --no-fail-fast` (profil debug) : **173 / 0 / 3** aussi.

**Différentiel sur un vrai jeu : Grizzy and the Lemmings** (`0100DFA027504000`, v0, Unity, extrait du `.nsp` par `hc-vfs extract` ; le `RomFS.img` qu'il écrit est le RomFS brut de
Nintendo, que ni le split Rust ni le Python ne lisent, donc déplié en dossier : 227 fichiers, tailles et 32 premiers octets égaux au `romfs_manifest.tsv` de référence). Rust
`shadersplit --jobs 6` contre `tools/chain-port/oracle.py split --engine target/split-port-v153/engine-2b67b381`, même profil (`game.tsv` de Grizzy) : **21 990 shaders**
(compute 767, géométrie 145, pixel 10 541, vertex 10 537 ; 3 couvertures), 7 paquets et 6 tables **identiques octet pour octet**, à la ligne 2 de `shader_map.tsv` près (le
commentaire « names the chosen source » de l'amont, écart voulu et documenté dans `reference/shader-split.md`). Rust 6,9 s, Python 27 s.
`tests/grizzy.rs` (1, 2 et 8 fils, puis reprise depuis le memo) passe contre cet oracle 2b67b381 (`SHADERSPLIT_ROMFS` = le dossier, `SHADERSPLIT_ORACLE` = la sortie
Python avec la ligne 2 du port, comme le font les générateurs).
**Second jeu réel : Mario Kart 8 Deluxe** (`0100152000022000`, programme v0 du XCI, 4669 fichiers dépliés de la même façon ; SARC, Yaz0 et BNSH, donc les lecteurs
`bahs` et `sarc` de ce portage). Profil minimal des deux côtés (`title_id`, `shader_groups /=data`). **19 966 shaders** (compute 18, géométrie 1, pixel 11 597, vertex 8 350 ;
12 016 paires de variations), 6 paquets et 6 tables identiques octet pour octet, toujours à la ligne 2 de `shader_map.tsv` près. Rust 6,2 s, Python 241 s.
Ocarina of Time (`.nup`, 25 Go) est là aussi, mais un split Python d'un jeu de cette taille n'a pas été refait pour 2b67b381 ; Jack Move (`.nsp` de base seul) ne s'extrait pas
(NCA sparse, il faut sa mise à jour) ; aucun jeu des familles nouvelles (Skyrim, WRC,
LEGO Harry Potter, NBA 2K, Spelunky 2, Tactics Ogre, Minecraft, Splintered Fate) n'est disponible ici : elles ne sont prouvées que sur les jeux synthétiques de `gen_sync153.py` et
les vecteurs des lecteurs.


## 3. Ce qui n'est pas porté, ou pas sûr

- **LZHAM** (`.DATNX` à drapeau 0x04040404) et **Oodle méthode 27** (Visual Concepts) : pas de décodeur dans le crate ; le split s'arrête en `Failure::Unsupported` au lieu d'écrire
  une sortie différente du Python.
- Vitesse seulement : Yaz0 natif, `write_packages` en flux, `legacy_lzna`, lectures RomFS.
- Approximations connues (aucun jeu synthétique ne les atteint) : textes d'erreur des trames LZ4 (seul `ERROR_frameType_unknown` vérifié) ; cas limites de `zipfile` pour BL
  (« Overlapped entries », noms cp437) non modélisés ; textes des exceptions de Spelunky autres que `ValueError` ; `OSError` d'un `.cache` de 8 à 15 octets.
- Le filtre `targetRenderer` de Unity compute n'a pas de jeu synthétique à lui (vecteurs Unity seulement).
