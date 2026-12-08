# MEMORYLESS-PROOF — le protocole sur iPhone, pas à pas

Ce que ce document fait faire : **une** exécution d'un jeu sur l'iPhone, qui produit quatre captures et
un journal, puis **une** commande sur le Mac, qui rend un verdict. Il ne promet rien que ces deux étapes
ne mesurent pas.

État au 2026-11-29 : `engine-patches/0543` (promotion `.memoryless`, `DM_NVN_MEMLESS`), `0544` (capture
A/B, `DM_NVN_MEMLESS_AB`) et `0547` (compteurs par plan, jumeaux privés déjà résidents) sont **compilés
dans le vrai build de l'hôte et testés sur un Mac** (M1 Pro, sous la couche de validation Metal, à travers
le rejeu du moteur : `dm/gfx/tests/t_memless`, `t_memless_ab`), avec `hc-validate` qui lit leur sortie de
bout en bout (`VALIDATED` sur des captures identiques, `FAILED_TILE_CLUSTER` sur une capture abîmée,
`NOT_EXERCISED` quand la cible a de la profondeur et qu'aucun plan de profondeur n'a tourné memoryless).
**Rien n'a encore tourné sur un iPhone ni avec un jeu** : c'est ce protocole qui le fera. Le détail
technique est dans `docs/ENGINE-ACCEL.md` §3.1.6 et dans les en-têtes des trois patchs.

## 0. Ce qu'il faut avoir

* Une IPA dont l'hôte est construit **avec** 0543, 0544 et 0547 : `scripts/build-host.sh device` (le glob
  `engine-patches/0[45]*.patch` les prend), puis `scripts/package-ipa.sh device`. Vérification sur le Mac :
  `grep 0543 dist/host/HOST-MANIFEST.txt`, `grep 0547 dist/host/HOST-MANIFEST.txt` et
  `strings dist/host/host-prebuilt-loadable-ios.dylib | grep -c 'engine-patches/0544'` (≥ 1). Un hôte sans
  0543 / 0544 ignore les lignes du protocole : la carte *Preuves memoryless* dira alors « 0 ligne
  [memless-ab] ». Un hôte sans 0547 écrit des lignes sans les champs de plan : `hc-validate` les lit comme
  avant, mais ne peut pas dire si la profondeur a tourné memoryless (le rapport imprime `n/a`).
* Un jeu déjà construit dans l'app.
* Sur le Mac : ce dépôt (`cargo` suffit, `hc-validate` n'a aucune dépendance).

## 1. Les lignes de `Documents/env.txt`

Réglages › Accélérateurs › **Validation memoryless** › *Écrire le protocole* écrit exactement :

```
DM_NVN_MFX_DIRECT=0
DM_NVN_GPU_TS=submission
DM_NVN_MEMLESS=1
DM_NVN_MEMLESS_AB=600
```

* `DM_NVN_MEMLESS=1` — la promotion : une cible de profondeur (ou profondeur + stencil) que rien ne relit
  devient memoryless après 3 frames propres, sa texture privée est rendue (0543).
* `DM_NVN_MEMLESS_AB=600` — la capture : la frame **600** est B (dessinée comme la promotion la dessine),
  601, 602, 603 sont A1, A2, A3 (dessinées privées : chaque cible promue y retrouve un jumeau privé), et à
  la frame 604 le moteur écrit dans `Documents/` `ab_shot_600.png` … `ab_shot_603.png` et ajoute à
  `log.txt` une ligne `[memless-ab]` par capture, puis une ligne `done` (0544).
* `DM_NVN_GPU_TS=submission` — les horodatages de compteurs du jeu, un par soumission ; chaque ligne
  `[memless-ab]` porte aussi le temps GPU de sa frame (`gpu_ms`).
* `DM_NVN_MFX_DIRECT=0` — l'entrée MetalFX copiée (sans effet si MetalFX est éteint : le laisser éteint
  pour ce protocole ; la carte avertit si le drapeau MetalFX d'une partie le remettrait à 1).

Ce que 0547 change dans la sortie, sans rien demander de plus dans `env.txt` :

* chaque ligne `[memless-ab]` porte `memless_depth_passes=` (passes de la frame dont l'attachement de
  **profondeur** a tourné memoryless), `memless_stencil_passes=` (le stencil) et `depth_scope_passes=` (les
  passes qui attachaient une cible de profondeur du périmètre de 0543, promue ou non : « la cible a de la
  profondeur »). Avant, `memless_passes` comptait aussi une passe couleur MSAA fusionnée : `memless_passes ≥ 1`
  pouvait être vrai sans qu'aucun plan de profondeur ait été testé. La ligne `[memless]` du journal (toutes les
  300 frames) donne les totaux ;
* les jumeaux privés des frames A1 à A3 sont faits à la frame **N − 1** (la frame qui précède B), avec leur
  entrée dans l'ensemble de résidence, et gardés jusqu'à A3 : le passage B → A1 ne fait plus ni allocation ni
  commit de résidence dans la frame mesurée. La ligne `done` dit `twins_premade=` (faits avant B) et
  `twins_late=` (faits à A1 faute de mieux : une cible promue trop tard, ou non dessinée à N − 1 ; avec N=600
  et une promotion à la frame 3 c'est 0 sauf cible rare). Entre N − 1 et A3 une cible promue porte donc de
  nouveau les octets de sa texture privée : le gain mémoire ne se lit pas dans cette fenêtre
  (`DM_NVN_MEMLESS_AB_PREMAKE=0` redonne le comportement de 0544, jumeaux faits à A1).

Lignes facultatives, à ajouter à la main (app Fichiers › Sur mon iPhone › iBuilderNX › `env.txt`) :

```
DM_NVN_MS_FUSE=1          # un jeu qui résout du MSAA : la cible 4x devient memoryless aussi, si son resolve est fusionné (0542)
DM_MEMSTAT=memstat.tsv    # une ligne par seconde d'empreinte mémoire dans Documents/memstat.tsv : le gain se lit là
DM_MEMORYLESS_AUDIT=1     # run de diagnostic : une rétrogradation qui perd du contenu ARRÊTE le jeu avec une ligne [RED] (0541/0543)
```

Le fichier est lu au lancement de l'app, avant le moteur : quitter l'app (elle se ferme quand on quitte un
jeu) et la relancer après l'avoir modifié.

Avec `DM_NVN_MS_FUSE=1`, la fusion couvre depuis le 2026-11-28 (nuit) les passes de **plusieurs draws** et
plusieurs attachements résolus (0542, `docs/ENGINE-LOOKAHEAD.md` §6) : la ligne `[msf]` du journal dit
combien de resolves ont été fusionnés et pourquoi les autres ne l'ont pas été (`read by a draw`, `work first`,
`pass split`, …), et une cible couleur 4x n'entre dans la promotion memoryless que si chaque passe qui la
dessine est fusionnée. À relever avec les lignes `[memless]` du même run. Depuis le même recoupage, une passe
qu'un de ses draws pourrait couper (conversion, copie, instantané, mise à jour différée : `msf_cut` de 0542)
ne prend aucun jumeau memoryless : la plage reste ou redevient privée avant l'encodeur, raison « a draw that
may end it early: 0542's msf_cut » dans la ligne `[memless]` — à compter aussi, c'est ce qui peut réduire la
couverture dans un jeu.

## 2. La scène

`600` compte les **frames du jeu depuis son lancement** (le compteur du moteur, pas les secondes) : 10 s à
60 fps, 20 s à 30 fps. Les quatre frames 600 à 603 doivent montrer **la même image** : un écran titre
sans animation, un menu, un jeu en pause. `hc-validate` le vérifie (porte P0 : A1 contre A2) et refuse de
conclure sinon.

* Écran titre fixe atteint en moins de 10 s : garder 600, ne rien toucher pendant que le jeu démarre.
* Sinon : choisir N pour tomber dans une pause. Lancer le jeu une première fois, mettre en pause, compter
  les secondes depuis le lancement, multiplier par le taux du jeu (30 ou 60) et ajouter une marge (par
  exemple pause atteinte à 90 s dans un jeu à 30 fps → `DM_NVN_MEMLESS_AB=3600`, ce qui laisse 30 s de
  marge) ; remplacer `600` dans `env.txt`, relancer, mettre en pause avant ce moment et ne plus bouger
  jusqu'à quelques secondes après.
* Le journal du run (`Documents/gameapp.guest.log`, aussi lisible dans Réglages) porte une ligne
  `[memless] frame … : … ranges memoryless …` toutes les 300 frames : elle dit où en est le compteur, et
  combien de cibles sont promues. Une ligne `[memless] … promoted to memoryless …` par promotion, et la
  raison de chaque cible gardée privée (`stays private: …`) ou rétrogradée (`demoted to private …`, en
  `[RED]` si du contenu a été perdu).

## 3. Ce qu'il faut renvoyer

Les **cinq** fichiers que liste la carte *Preuves memoryless* (Réglages) : `ab_shot_<N>.png`,
`ab_shot_<N+1>.png`, `ab_shot_<N+2>.png`, `ab_shot_<N+3>.png` et `log.txt` (bouton *Partager* de chaque
ligne, ou l'app Fichiers). Avec, si possible : `Documents/gameapp.guest.log` (les lignes `[memless]`) et
`memstat.tsv` si la ligne `DM_MEMSTAT` était posée ; le nom du jeu et la scène.

`log.txt` est ouvert en ajout : plusieurs captures peuvent s'y suivre, la dernière complète décide (les
PNG du dossier sont toujours ceux de la dernière, réécrits sous les mêmes noms).

## 4. Sur le Mac

```sh
mkdir -p ~/memless-ab     # y copier les cinq fichiers
cargo run --release -p hc-validate --bin ab-check -- --memless-ab ~/memless-ab
# le journal ailleurs (gameapp.guest.log contient aussi les lignes [memless-ab]) :
cargo run --release -p hc-validate --bin ab-check -- --memless-ab ~/memless-ab --log ~/memless-ab/gameapp.guest.log
```

`ab-check` prend la dernière passe complète du journal (quatre lignes de capture + `done`, même `run=`),
lit les trois PNG B, A1, A2 (son lecteur PNG est écrit dans le crate, sans dépendance ; il vérifie les CRC
et l'Adler-32 : un fichier abîmé en transit est une erreur de lecture, code 2) et les trois chiffres de
couverture : `memless_passes` et `saved_bytes` de B, `memless_passes` de A1. Code de sortie : 0 =
`VALIDATED`, 1 = tout autre verdict, 2 = fichier illisible ou journal sans passe complète.

Sortie réelle sur la capture du test moteur avec 0547 (`crates/hc-validate/tests/fixtures/memless-ab-0547/`) :

```
passe 1744-6 (…/log.txt) : B = frame 6, A1 = 7, A2 = 8, A3 = 9
  B  ab_shot_6.png        memless_passes=1    depth=1   stencil=0   depth_scope=1   saved_bytes=33024      demotions=0 rt_sig=319d84ccfe0ff869 crop=0,0,96,64 gpu_ms=0.040 gpu_ts=submission
  A1 ab_shot_7.png        memless_passes=0    depth=0   stencil=0   depth_scope=1   saved_bytes=0          demotions=0 rt_sig=319d84ccfe0ff869 crop=0,0,96,64 gpu_ms=0.044 gpu_ts=submission
  …
  jumeaux privés (0547) : 1 faits avant B (déjà dans l'ensemble de résidence), 0 faits à A1
  rt_sig : identique (B, A1, A2 ont dessiné les mêmes passes ; ligne done : rt_sig_same=yes)
…
couverture    memoryless_passes_in_B=1  saved_bytes_in_B=33024  memoryless_passes_in_A1=0
plans         memoryless_depth_passes_in_B=1  memoryless_stencil_passes_in_B=0  depth_scope_passes_in_B=1  (la cible a de la profondeur : memoryless_depth_passes_in_B >= 1 exigé)
…
portes        P0=ok  P1=ok  P2=ok  P3=ok  P4=ok
VERDICT       VALIDATED — les cinq portes passent
```

Le même verdict sur la capture d'avant 0547 (`…/fixtures/memless-ab/`, sans champs de plan) : la ligne
`plans` dit `n/a  (journal d'avant 0547 : la profondeur n'est pas séparée, non exigée)` et `P1` retombe sur
ses trois conditions d'origine.

## 5. Lire les portes

`P0` et `P1` sont des **prérequis** : tant qu'ils tombent, le verdict ne parle pas du rendu. Puis les
quatre portes de fidélité, `P4` (locale) avant `P2`/`P3` (globales). Les seuils sont ceux de
`crates/hc-validate/src/gates.rs` (`Thresholds::SPEC`), imprimés par le rapport lui-même.

| porte | compare | exige | sinon |
|---|---|---|---|
| **P0** stabilité | A1 ↔ A2 (deux frames privées) | PSNR ≥ 52 dB **et** `rate_8` ≤ 0,0005 | `INCONCLUSIVE_MOVING_SCENE` : la scène bougeait — recommencer sur une scène immobile (§2), rien n'est conclu sur la promotion |
| **P1** couverture | les lignes du journal | `memless_passes_in_B` ≥ 1, `saved_bytes_in_B` > 0, `memless_passes_in_A1` = 0 ; **et**, depuis 0547, `memless_depth_passes_in_B` ≥ 1 quand `depth_scope_passes_in_B` ≥ 1 (la cible a de la profondeur) | `NOT_EXERCISED` : aucune cible promue à la frame N (lire les `stays private: …` du journal), ou la frame A1 n'était pas privée, ou la cible a de la profondeur mais seule de la couleur MSAA a tourné memoryless — rien n'a été comparé |
| **P2** fidélité | A1 ↔ B | PSNR ≥ 48 dB et MAE ≤ max(0,15 ; 1,5 × MAE(A1,A2)) | `FAILED_FIDELITY` |
| **P3** dérive | A1 ↔ B | `rate_8` ≤ max(1e-4 ; 2 × rate_8(A1,A2)) et `outliers_32` ≤ max(4 ; 2 × outliers_32(A1,A2)) | `FAILED_GLOBAL_DRIFT` |
| **P4** local | fenêtres 16×16 au pas de 8, contre leurs 3×3 voisines dans A1↔A2 | `net_bad` ≤ 8 par fenêtre | `FAILED_TILE_CLUSTER`, avec la fenêtre (`wx`, `wy`, pixel en haut à gauche) : c'est là qu'il faut regarder dans les deux PNG |

`memless_stencil_passes_in_B` est rapporté, jamais exigé : un plan stencil n'existe que sur une cible D24S8 /
D32FS8 dont le stencil est écrit. Une cible sans profondeur dans le périmètre de 0543 (`depth_scope_passes` = 0,
par exemple une seule cible couleur MSAA fusionnée) n'est pas soumise à la condition de profondeur.

Ce qui se lit aussi dans l'en-tête du rapport : `rt_sig` identique sur B, A1, A2 (sinon les frames n'ont
pas dessiné les mêmes passes : la comparaison porte sur deux scènes), `demotions` inchangé entre B et A1
(sinon une cible est redevenue privée pendant la capture), et `gpu_ms` par frame (une frame chacune :
indicatif, pas une mesure du gain).

Ce qu'un `VALIDATED` prouve : sur cette scène, ce jeu, cet iPhone, l'image de la frame dessinée avec les
cibles promues est indiscernable (au sens des cinq portes) de la même frame dessinée privée. Ce qu'il ne
prouve pas : le gain (lire `saved_bytes` et `memstat.tsv`), les autres scènes (une cible peut être relue
ailleurs : la promotion se retire alors d'elle-même, et le journal le dit), ni qu'aucune rétrogradation
avec perte ne survient plus tard (un run avec `DM_MEMORYLESS_AUDIT=1` s'arrête net au premier cas).
