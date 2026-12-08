//! Les scénarios du `--selftest` : cinq cas **exigés** (a → e) et trois supplémentaires.
//!
//! Ils vivent dans la lib et pas dans le binaire pour une raison précise : les tests d'intégration
//! et `ab-check --selftest` exécutent alors *exactement* les mêmes images, et une régression de
//! scène se voit dans `cargo test` avant d'être crue sur parole par une démo.

use crate::gates::{Coverage, Report, Verdict, evaluate};
use crate::image::ImageError;
use crate::synth;

/// Taille des scènes du selftest (assez grande pour 1000+ fenêtres 16×16).
pub const W: u32 = 320;
/// Taille des scènes du selftest.
pub const H: u32 = 240;

/// Position et taille du cluster corrompu du cas (b) : 20×20 pixels à (112, 72).
pub const CLUSTER: (u32, u32, u32, u32) = (112, 72, 20, 20);

/// La fenêtre 16×16 entièrement contenue dans ce cluster, donc la pire : `wx = 112/8 = 14`,
/// `wy = 72/8 = 9`.
pub const CLUSTER_WINDOW: (u32, u32) = (CLUSTER.0 / 8, CLUSTER.1 / 8);

/// Ce que le selftest affirme d'un scénario.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expectation {
    /// Les cinq portes passent.
    Validated,
    /// `Failed(TileCluster)` avec cette fenêtre nommée et au moins ce `net_bad`.
    TileCluster { wx: u32, wy: u32, min_net_bad: u32 },
    /// `Failed(Fidelity)` : le PSNR ou la MAE globale tranche.
    Fidelity,
    /// `Failed(GlobalDrift)` : les outliers tranchent, sans amas.
    GlobalDrift,
    /// `Inconclusive(MovingScene)` : la scène a bougé, on refuse de conclure.
    MovingScene,
    /// `NotExercised` : le chemin n'a pas tourné comme attendu.
    NotExercised,
}

impl Expectation {
    /// Vérifie le verdict réellement obtenu.
    pub fn holds(&self, verdict: &Verdict) -> bool {
        match self {
            Self::Validated => verdict.is_validated(),
            Self::TileCluster {
                wx,
                wy,
                min_net_bad,
            } => match verdict {
                Verdict::Failed(crate::gates::Failure::TileCluster(t)) => {
                    t.tile.wx == *wx && t.tile.wy == *wy && t.tile.net_bad >= *min_net_bad
                }
                _ => false,
            },
            Self::Fidelity => {
                matches!(verdict, Verdict::Failed(crate::gates::Failure::Fidelity(_)))
            }
            Self::GlobalDrift => {
                matches!(
                    verdict,
                    Verdict::Failed(crate::gates::Failure::GlobalDrift(_))
                )
            }
            Self::MovingScene => matches!(verdict, Verdict::Inconclusive(_)),
            Self::NotExercised => matches!(verdict, Verdict::NotExercised(_)),
        }
    }
}

/// Un scénario exécuté : son verdict, son attente, et la raison de cette attente.
#[derive(Clone, Debug)]
pub struct Case {
    pub id: &'static str,
    pub title: &'static str,
    /// `true` pour les cinq cas a→e exigés par la mission ; `false` pour les supplémentaires.
    pub required: bool,
    pub note: &'static str,
    pub report: Report,
    pub expectation: Expectation,
}

impl Case {
    /// Vrai si le verdict obtenu est celui que le scénario annonce.
    pub fn holds(&self) -> bool {
        self.expectation.holds(&self.report.verdict)
    }
}

/// Exécute tous les scénarios, dans l'ordre a, b, c, c2, d, e, e2, e3.
pub fn cases() -> Result<Vec<Case>, ImageError> {
    let scene = synth::scene(W, H)?;
    let coverage = Coverage::new(3, 1_048_576, 0);

    // (a) B identique à A1 : les quatre portes doivent passer, sans tolérance.
    let a = evaluate(&scene, &scene, &scene, coverage)?;

    // (b) un cluster de 20×20 pixels de profondeur corrompue (couleurs inversées).
    let corrupted = synth::invert_rect(&scene, CLUSTER.0, CLUSTER.1, CLUSTER.2, CLUSTER.3);
    let b = evaluate(&corrupted, &scene, &scene, coverage)?;

    // (c) bruit uniforme ±3 sur tous les échantillons : PSNR ≈ 42 dB, MAE ≈ 1.7 → P2 tranche.
    let noisy = synth::uniform_noise(&scene, 3, 0xC0FF_EE01);
    let c = evaluate(&noisy, &scene, &scene, coverage)?;

    // (c2) bruit ±3 mais un pixel sur 32 : dispersé, sous les seuils → validé. Montre que la porte
    // n'est pas « tout bruit échoue ».
    let sparse = synth::sparse_noise(&scene, 3, 32, 0xC0FF_EE02);
    let c2 = evaluate(&sparse, &scene, &scene, coverage)?;

    // (d) la scène bouge entre A1 et A2 : on ne compare plus rien.
    let moved = synth::translated(&scene, 6, 4);
    let d = evaluate(&scene, &scene, &moved, coverage)?;

    // (e) couverture : la passe n'a pas tourné dans B.
    let e = evaluate(&scene, &scene, &scene, Coverage::new(0, 1_048_576, 0))?;
    // (e2) elle a tourné mais n'a rien économisé.
    let e2 = evaluate(&scene, &scene, &scene, Coverage::new(3, 0, 0))?;
    // (e3) elle a aussi tourné dans A1 : A1 n'est plus la référence .private.
    let e3 = evaluate(&scene, &scene, &scene, Coverage::new(3, 1_048_576, 2))?;

    Ok(vec![
        Case {
            id: "a",
            title: "B identique à A1",
            required: true,
            note: "aucun écart mesurable : les cinq portes passent, PSNR = +inf",
            report: a,
            expectation: Expectation::Validated,
        },
        Case {
            id: "b",
            title: "cluster 20x20 de couleurs inversées à (112,72)",
            required: true,
            note: "l'amas doit être nommé par sa fenêtre 16x16 (wx=14, wy=9), pas par un PSNR global",
            report: b,
            expectation: Expectation::TileCluster {
                wx: CLUSTER_WINDOW.0,
                wy: CLUSTER_WINDOW.1,
                min_net_bad: 240,
            },
        },
        Case {
            id: "c",
            title: "bruit uniforme ±3 partout",
            required: true,
            note: "PSNR ≈ 42 dB < 48 et MAE ≈ 1.7 > 0.15 : P2 tranche, sans outlier (delta <= 6)",
            report: c,
            expectation: Expectation::Fidelity,
        },
        Case {
            id: "c2",
            title: "bruit ±3 sur un pixel sur 32 (dispersé)",
            required: false,
            note: "supplémentaire : même amplitude, mais dispersée sous les seuils → Validated",
            report: c2,
            expectation: Expectation::Validated,
        },
        Case {
            id: "d",
            title: "scène qui bouge entre A1 et A2 (translation 6,4)",
            required: true,
            note: "P0 tombe (PSNR < 52, rate_8 élevé) : Inconclusive(MovingScene), on ne conclut pas",
            report: d,
            expectation: Expectation::MovingScene,
        },
        Case {
            id: "e",
            title: "memoryless_passes_in_B = 0",
            required: true,
            note: "le chemin n'a pas tourné dans B : NotExercised, quelles que soient les images",
            report: e,
            expectation: Expectation::NotExercised,
        },
        Case {
            id: "e2",
            title: "saved_bytes_in_B = 0",
            required: false,
            note: "supplémentaire : la passe a tourné mais n'a rien économisé → NotExercised",
            report: e2,
            expectation: Expectation::NotExercised,
        },
        Case {
            id: "e3",
            title: "memoryless_passes_in_A1 = 2",
            required: false,
            note: "supplémentaire : A1 n'est plus .private, la comparaison n'a pas de référence",
            report: e3,
            expectation: Expectation::NotExercised,
        },
    ])
}
