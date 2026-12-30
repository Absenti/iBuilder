//! # hc-validate — la preuve A/B du rendu `.memoryless`
//!
//! Compare deux images rendues par le moteur (la référence `.private` et la candidate `.memoryless`)
//! et rend un **verdict structuré**. Le crate, sans dépendance, prend des tampons RGB8 et des
//! chiffres de couverture, et il calcule.
//!
//! ## Les portes
//!
//! * `P0`: la scène ne bouge pas: deux rendus `.private` successifs, A1 et A2, identiques à 52 dB
//!   près et à moins de 0,05 % de pixels au-delà de 8 niveaux;
//! * `P1`: le chemin a servi: la passe `.memoryless` a tourné dans B, elle a économisé des octets, et
//!   elle n'a **pas** tourné dans A1;
//! * `P2`, `P3`: la fidélité globale, par des seuils relatifs à la stabilité mesurée: `MAE(A1,B) <=
//!   max(0.15, 1.5*MAE(A1,A2))` et `rate_8(A1,B) <= max(1e-4, 2*rate_8(A1,A2))`;
//! * `P4`: la fidélité **locale**, par fenêtres 16×16 au pas de 8, chacune comparée à ses 3×3
//!   voisines dans A1↔A2: un amas de pixels faux absent du contrôle est nommé par sa fenêtre
//!   (`FailedTileCluster { wx, wy, net_bad }`).
//!
//! ## Ce que cet outil ne prouve PAS
//!
//! * Il ne remplace pas une inspection visuelle: un décalage systématique de teinte, un flou de mip,
//!   un liseré de bord peuvent passer les portes.
//! * Il exige une scène en pause: sinon `Inconclusive(MovingScene)`, un refus de conclure et non un
//!   échec du rendu.
//! * Il croit les trois chiffres de couverture que l'appelant fournit; ils sont affichés dans le
//!   rapport.
//! * Il ne couvre qu'une frame, une résolution, sans l'alpha. Deux rendus également faux seraient
//!   stables.
//!
//! ## Formules, exactes
//!
//! Pour chaque pixel, `delta = max_c |a_c - b_c|`; puis, sur les échantillons (3 par pixel):
//!
//! * `MAE = Σ|a-b| / (3·N)` et `MSE = Σ(a-b)² / (3·N)`, en entiers (`u128`) jusqu'à la division
//!   finale;
//! * `PSNR = 10·log10(255² / MSE)`, et `+inf` si `MSE == 0`;
//! * `outliers_8` / `outliers_32` = nombre de pixels dont `delta > 8` / `> 32`;
//! * `rate_8 = outliers_8 / N` (fraction de pixels, pas d'échantillons).
//!
//! ## Les images
//!
//! RGB8 entrelacé, `w·h·3` octets: [`Image::from_rgba8`] (alpha ignoré), [`Image::from_rgb8`],
//! [`Image::from_ibraw`] (`IBRAW1`), et [`png::decode`] pour les PNG que le moteur écrit.
//!
//! `DM_NVN_MEMLESS_AB=<N>` (`engine-patches/0544`) dépose dans un dossier quatre captures (B = la
//! frame N avec la promotion memoryless, A1/A2/A3 = les trois suivantes dessinées privées) et une
//! ligne `[memless-ab]` par capture dans `log.txt`; `ab-check --memless-ab <dossier>` les lit
//! ([`memless_log::last_complete_run`]).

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
