//! # hc-validate — la preuve A/B du rendu `.memoryless`
//!
//! Ce crate implémente le protocole chiffré du §8 : comparer deux images rendues par le moteur
//! (la référence `.private` et la candidate `.memoryless`) et rendre un **verdict structuré**,
//! jamais un booléen nu. Il ne produit pas d'image, ne parle à aucun GPU, ne lit aucun fichier :
//! il prend des tampons RGB8 et des chiffres de couverture, et il calcule.
//!
//! ## Ce que cet outil prouve
//!
//! Une **égalité statistique chirurgicale** entre deux rendus de la *même* scène, à la même
//! résolution, dans le même état du moteur :
//!
//! * la stabilité est établie d'abord (`P0` : deux rendus `.private` successifs, A1 et A2, doivent
//!   être identiques à 52 dB près et à moins de 0,05 % de pixels au-delà de 8 niveaux) — sans quoi
//!   la scène bougeait et rien d'autre n'a de sens ;
//! * l'exercice réel du chemin est établi ensuite (`P1` : la passe `.memoryless` a bien tourné dans
//!   B, elle a bien économisé des octets, et elle n'a **pas** tourné dans A1) — sans quoi on
//!   comparerait deux rendus `.private` et « validé » ne voudrait rien dire ;
//! * la fidélité globale est bornée (`P2`, `P3`) par des seuils *relatifs à la stabilité mesurée*,
//!   pas des constantes en l'air : `MAE(A1,B) <= max(0.15, 1.5*MAE(A1,A2))` et
//!   `rate_8(A1,B) <= max(1e-4, 2*rate_8(A1,A2))` ;
//! * la fidélité **locale** est bornée (`P4`) par fenêtres 16×16 au pas de 8, chacune comparée à
//!   ses 3×3 voisines dans A1↔A2 : une zone qui bouge légitimement d'une frame à l'autre (contrôle
//!   local élevé) ne compte pas comme défaut, et un amas de pixels faux qui n'existe pas dans le
//!   contrôle est nommé par sa fenêtre (`FailedTileCluster { wx, wy, net_bad }`).
//!
//! Autrement dit : sur une scène en pause, si `ab-check` dit `Validated`, alors la sortie
//! `.memoryless` est indistinguable de la sortie `.private` au niveau du bruit de quantification
//! (≥ 48 dB), les rares écarts sont dispersés et non groupés, et aucune tuile 16×16 ne dérive de
//! plus de 8 pixels au-delà de ce que la scène faisait déjà toute seule.
//!
//! ## Ce que cet outil ne prouve PAS
//!
//! * **Il ne remplace pas une inspection visuelle.** 48 dB, c'est déjà une différence visible sur
//!   un aplat : un décalage systématique de teinte, un flou de mip, un liseré de bord peuvent
//!   passer les quatre portes. Le verdict dit « pas de corruption mesurable », pas « beau ».
//! * **Il exige une scène en pause.** Sur une caméra qui bouge, P0 échoue et le verdict est
//!   `Inconclusive(MovingScene)` : c'est un refus de conclure, pas un échec du rendu. Il faut
//!   geler la caméra (ou choisir une frame de menu) avant de mesurer.
//! * **Il ne prouve rien sur l'exercice du chemin** : les trois chiffres de couverture sont fournis
//!   par l'appelant (`memoryless_passes_in_B`, `saved_bytes_in_B`, `memoryless_passes_in_A1`) et le
//!   crate les croit. Un `P1` vert avec des chiffres inventés valide une comparaison qui n'a pas eu
//!   lieu ; c'est pourquoi ils sont affichés dans le rapport à côté du verdict.
//! * **Il ne couvre que ce qu'on lui donne** : un tampon RGB8, une frame, une résolution. Ni
//!   l'alpha (ignoré, comme spécifié : la cible est RGB8), ni les métadonnées, ni le comportement
//!   multi-frame, ni les performances.
//! * **Il ne remplace pas `P0` par une seconde source de vérité** : `PSNR=+inf` sur A1↔A2 signifie
//!   « mêmes octets », pas « même scène » — deux rendus également faux seraient stables.
//!
//! ## Formules (§8.2), toutes exactes
//!
//! Pour chaque pixel, `delta = max_c |a_c - b_c|` sur les trois canaux. Puis, sur les échantillons
//! (3 par pixel) :
//!
//! * `MAE = Σ|a-b| / (3·N)` et `MSE = Σ(a-b)² / (3·N)`, en entiers (`u128`) jusqu'à la division
//!   finale en `f64` — aucun arrondi intermédiaire ;
//! * `PSNR = 10·log10(255² / MSE)`, et `+inf` si `MSE == 0` (égalité exacte, pas un plancher) ;
//! * `outliers_8` / `outliers_32` = nombre de pixels dont `delta > 8` / `> 32` ;
//! * `rate_8 = outliers_8 / N` (fraction de pixels, pas d'échantillons).
//!
//! ## Format d'image
//!
//! RGB8 entrelacé, `w·h·3` octets. Les constructeurs sont [`Image::from_rgba8`] (alpha ignoré),
//! [`Image::from_rgb8`], [`Image::from_ibraw`] pour le conteneur minimal auto-descriptif `IBRAW1`
//! (magie + `w h` + pixels), et [`png::decode`] pour les PNG 8 bits non entrelacés que le moteur
//! écrit (`ab_shot_<frame>.png`, ImageIO) — un lecteur écrit ici (CRC-32, zlib, inflate, filtres),
//! si bien que le crate reste **sans dépendance**. Palette, 16 bits et Adam7 sont refusés, jamais
//! devinés.
//!
//! ## Ce que le moteur écrit, et comment le lire
//!
//! `DM_NVN_MEMLESS_AB=<N>` (`engine-patches/0544`) dépose dans un dossier quatre captures (B = la
//! frame N avec la promotion memoryless de 0543, A1/A2/A3 = les trois suivantes dessinées privées)
//! et une ligne `[memless-ab]` par capture dans `log.txt`. [`memless_log::last_complete_run`] choisit
//! la dernière passe complète ; `ab-check --memless-ab <dossier>` en tire les trois images et les
//! trois chiffres de couverture, et rend le même verdict que la forme positionnelle.

#![deny(unsafe_code)]
#![deny(missing_debug_implementations)]

pub mod gates;
pub mod image;
pub mod memless_log;
pub mod metrics;
pub mod png;
pub mod selftest;
pub mod synth;

pub use gates::{
    Coverage, Failure, FidelityFailure, GateReport, GlobalDriftFailure, Inconclusive, MovingScene,
    NotExercised, Report, Thresholds, Tile, TileClusterFailure, TileScan, Verdict, evaluate,
};
pub use image::{Image, ImageError};
pub use metrics::{DeltaMap, Difference, Metrics, compare};
