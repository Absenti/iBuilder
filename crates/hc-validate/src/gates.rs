//! Les quatre portes du §8.3, le prérequis P0/P1, et le verdict structuré.
//!
//! Ordre d'évaluation : `P0` (stabilité) puis `P1` (couverture) sont des **prérequis** — s'ils
//! tombent, on ne conclut pas sur la fidélité. Ensuite `P4` (local) est examiné avant `P2`/`P3`
//! parce qu'une corruption groupée est *toujours* aussi un échec global : nommer la tuile est
//! strictement plus utile qu'un « PSNR trop bas » anonyme. L'exception est une dérive uniforme
//! (plus de la moitié des fenêtres en échec) : là, ce n'est pas un amas, et le verdict reste
//! global.

use crate::image::{Image, ImageError};
use crate::metrics::{DeltaMap, Metrics, OUTLIER_LOW, compare};
use core::fmt;

/// Les seuils du protocole, en un seul endroit lisible.
///
/// `SPEC` est la valeur du §8.3. Un test peut en construire une copie modifiée : c'est ainsi
/// qu'on vérifie qu'un seuil plus dur change bien le verdict, sans toucher au code des portes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Thresholds {
    /// `P0` : `PSNR(A1,A2) >= 52.0`.
    pub p0_min_psnr: f64,
    /// `P0` : `rate_8(A1,A2) <= 0.0005`.
    pub p0_max_rate_8: f64,
    /// `P2` : `PSNR(A1,B) >= 48.0`.
    pub p2_min_psnr: f64,
    /// `P2` : plancher de `MAE(A1,B)`.
    pub p2_mae_floor: f64,
    /// `P2` : facteur appliqué à `MAE(A1,A2)`.
    pub p2_mae_factor: f64,
    /// `P3` : plancher de `rate_8(A1,B)`.
    pub p3_rate_floor: f64,
    /// `P3` : facteur appliqué à `rate_8(A1,A2)`.
    pub p3_rate_factor: f64,
    /// `P3` : plancher de `outliers_32(A1,B)`.
    pub p3_outliers_floor: u64,
    /// `P3` : facteur appliqué à `outliers_32(A1,A2)`.
    pub p3_outliers_factor: u64,
    /// `P4` : côté de la fenêtre.
    pub p4_window: u32,
    /// `P4` : pas de la grille.
    pub p4_stride: u32,
    /// `P4` : seuil de `delta` qui compte comme pixel faux.
    pub p4_delta: u8,
    /// `P4` : `net_bad` maximal toléré par fenêtre.
    pub p4_max_net_bad: u32,
}

impl Thresholds {
    /// Les valeurs exactes du §8.3.
    pub const SPEC: Thresholds = Thresholds {
        p0_min_psnr: 52.0,
        p0_max_rate_8: 0.0005,
        p2_min_psnr: 48.0,
        p2_mae_floor: 0.15,
        p2_mae_factor: 1.5,
        p3_rate_floor: 0.0001,
        p3_rate_factor: 2.0,
        p3_outliers_floor: 4,
        p3_outliers_factor: 2,
        p4_window: 16,
        p4_stride: 8,
        p4_delta: OUTLIER_LOW,
        p4_max_net_bad: 8,
    };

    /// `MAE` maximale autorisée pour B, dérivée de la stabilité mesurée.
    pub fn to_mae(&self, stability: &Metrics) -> f64 {
        self.p2_mae_floor.max(self.p2_mae_factor * stability.mae())
    }

    /// `rate_8` maximale autorisée pour B.
    pub fn to_rate_8(&self, stability: &Metrics) -> f64 {
        self.p3_rate_floor
            .max(self.p3_rate_factor * stability.rate_8())
    }

    /// `outliers_32` maximal autorisé pour B.
    pub fn to_outliers_32(&self, stability: &Metrics) -> u64 {
        self.p3_outliers_floor
            .max(self.p3_outliers_factor * stability.outliers_32)
    }
}

impl Default for Thresholds {
    fn default() -> Self {
        Self::SPEC
    }
}

/// Les chiffres que le crate **ne peut pas** mesurer lui-même.
///
/// Ils viennent des compteurs du moteur. `P1` les exige non ambigus : la passe `.memoryless` doit
/// avoir tourné dans B au moins une fois, avoir économisé des octets, et ne pas avoir tourné dans
/// A1 (sinon A1 n'est pas la référence `.private`).
///
/// Depuis `engine-patches/0547`, le journal sépare aussi les plans : `memless_depth_passes` (les
/// attachements de profondeur qui ont tourné memoryless dans la frame), `memless_stencil_passes`
/// (stencil) et `depth_scope_passes` (les passes de la frame qui attachaient une cible de profondeur
/// dans le périmètre de 0543, promue ou non : « la cible a de la profondeur »). Un journal d'avant
/// 0547 n'en a pas : `None`, et `P1` retombe sur les trois conditions de toujours. Sans cette
/// séparation, `memless_passes >= 1` pouvait n'être qu'une passe couleur MSAA memoryless : le
/// protocole n'aurait rien dit de la profondeur.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Coverage {
    /// `memoryless_passes_in_B` — doit être `>= 1`.
    pub memoryless_passes_in_b: u32,
    /// `saved_bytes_in_B` — doit être `> 0`.
    pub saved_bytes_in_b: u64,
    /// `memoryless_passes_in_A1` — doit être `== 0`.
    pub memoryless_passes_in_a1: u32,
    /// `memless_depth_passes` de B (0547) — doit être `>= 1` quand la cible a de la profondeur.
    pub depth_passes_in_b: Option<u32>,
    /// `memless_stencil_passes` de B (0547) — rapporté, jamais exigé (selon le format de la cible).
    pub stencil_passes_in_b: Option<u32>,
    /// `depth_scope_passes` de B (0547) : `>= 1` = la cible a de la profondeur.
    pub depth_scope_passes_in_b: Option<u32>,
}

impl Coverage {
    /// Construit et laisse `P1` juger (on ne refuse pas la saisie, on documente le refus).
    pub fn new(
        memoryless_passes_in_b: u32,
        saved_bytes_in_b: u64,
        memoryless_passes_in_a1: u32,
    ) -> Self {
        Self {
            memoryless_passes_in_b,
            saved_bytes_in_b,
            memoryless_passes_in_a1,
            ..Self::default()
        }
    }

    /// Ajoute les compteurs par plan de 0547 (`None` = le journal n'a pas le champ).
    pub fn with_planes(
        mut self,
        depth_passes_in_b: Option<u32>,
        stencil_passes_in_b: Option<u32>,
        depth_scope_passes_in_b: Option<u32>,
    ) -> Self {
        self.depth_passes_in_b = depth_passes_in_b;
        self.stencil_passes_in_b = stencil_passes_in_b;
        self.depth_scope_passes_in_b = depth_scope_passes_in_b;
        self
    }

    /// La cible a de la profondeur : B a dessiné au moins une passe qui en attachait une dans le
    /// périmètre de 0543. Faux quand le journal ne le dit pas (avant 0547).
    pub fn target_has_depth(&self) -> bool {
        self.depth_scope_passes_in_b.is_some_and(|n| n >= 1)
    }

    /// Les conditions manquantes, nommées telles quelles dans le rapport.
    pub fn gaps(&self) -> Vec<&'static str> {
        let mut v = Vec::new();
        if self.memoryless_passes_in_b < 1 {
            v.push("memoryless_passes_in_B >= 1");
        }
        if self.saved_bytes_in_b == 0 {
            v.push("saved_bytes_in_B > 0");
        }
        if self.memoryless_passes_in_a1 != 0 {
            v.push("memoryless_passes_in_A1 == 0");
        }
        if self.target_has_depth() && self.depth_passes_in_b.unwrap_or(0) < 1 {
            v.push("memoryless_depth_passes_in_B >= 1 (la cible a de la profondeur)");
        }
        v
    }

    /// Vrai si le chemin a réellement été exercé dans B et pas dans A1.
    pub fn exercised(&self) -> bool {
        self.gaps().is_empty()
    }

    /// Les compteurs par plan, tels que le rapport les imprime (`n/a` : journal d'avant 0547).
    pub fn render_planes(&self) -> String {
        let f = |v: Option<u32>| v.map_or_else(|| "n/a".to_string(), |n| n.to_string());
        let need = match (self.target_has_depth(), self.depth_scope_passes_in_b) {
            (true, _) => "la cible a de la profondeur : memoryless_depth_passes_in_B >= 1 exigé",
            (false, Some(_)) => "la cible n'a pas de profondeur dans le périmètre : non exigé",
            (false, None) => "journal d'avant 0547 : la profondeur n'est pas séparée, non exigée",
        };
        format!(
            "memoryless_depth_passes_in_B={}  memoryless_stencil_passes_in_B={}  depth_scope_passes_in_B={}  ({need})",
            f(self.depth_passes_in_b),
            f(self.stencil_passes_in_b),
            f(self.depth_scope_passes_in_b)
        )
    }
}

/// Une fenêtre 16×16 de la grille (pas 8), avec son contrôle local.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tile {
    /// Indice de colonne dans la grille.
    pub wx: u32,
    /// Indice de ligne dans la grille.
    pub wy: u32,
    /// Origine en pixels.
    pub x: u32,
    /// Origine en pixels.
    pub y: u32,
    /// Largeur effective (16, ou moins si l'image est plus petite qu'une fenêtre).
    pub w: u32,
    /// Hauteur effective.
    pub h: u32,
    /// `count(delta(A1,B) > 8)` dans la fenêtre.
    pub bad: u32,
    /// `max` sur les 3×3 voisines de `count(delta(A1,A2) > 8)` — le bruit légitime de la scène.
    pub ctrl: u32,
    /// `bad - 2*ctrl`, saturé à 0 : les pixels faux que la scène n'explique pas.
    pub net_bad: u32,
}

/// Le balayage complet en fenêtres, et son pire point.
#[derive(Clone, Debug)]
pub struct TileScan {
    pub w: u32,
    pub h: u32,
    pub window: u32,
    pub stride: u32,
    /// Nombre de colonnes de la grille.
    pub nx: u32,
    /// Nombre de lignes de la grille.
    pub ny: u32,
    /// `nx * ny`.
    pub windows: u32,
    /// Fenêtres dont `net_bad > limite`.
    pub failing: u32,
    /// Toutes les fenêtres, en ordre ligne-major (inspectable par les tests).
    pub tiles: Vec<Tile>,
    /// Fenêtre au `net_bad` maximal (la première en ordre ligne-major en cas d'égalité).
    pub worst: Option<Tile>,
}

impl TileScan {
    /// Vrai si l'échec est **groupé** : moins de la moitié des fenêtres échouent.
    ///
    /// Une dérive uniforme fait échouer toute la grille ; l'appeler « amas de tuiles » serait un
    /// mauvais diagnostic. En dessous de la moitié, c'est bien une zone.
    pub fn localized(&self) -> bool {
        self.windows == 0 || self.failing * 2 < self.windows
    }

    /// Fenêtres en échec, de la pire à la moins pire (utile à un futur mode `--dump`).
    pub fn failing_tiles(&self, limit: u32) -> Vec<&Tile> {
        let mut v: Vec<&Tile> = self.tiles.iter().filter(|t| t.net_bad > limit).collect();
        v.sort_by(|a, b| {
            b.net_bad
                .cmp(&a.net_bad)
                .then(a.wy.cmp(&b.wy))
                .then(a.wx.cmp(&b.wx))
        });
        v
    }
}

/// `P0`, `P1`, `P2`, `P3`, `P4` — cinq booléens nommés, jamais un booléen agrégé.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GateReport {
    pub p0_stability: bool,
    pub p1_coverage: bool,
    pub p2_fidelity: bool,
    pub p3_global: bool,
    pub p4_local: bool,
}

impl GateReport {
    /// Toutes les portes passent (le verdict `Validated` l'exige).
    pub fn all(&self) -> bool {
        self.p0_stability && self.p1_coverage && self.p2_fidelity && self.p3_global && self.p4_local
    }

    fn render(&self) -> String {
        [
            ("P0", self.p0_stability),
            ("P1", self.p1_coverage),
            ("P2", self.p2_fidelity),
            ("P3", self.p3_global),
            ("P4", self.p4_local),
        ]
        .iter()
        .map(|(name, ok)| format!("{name}={}", if *ok { "ok" } else { "FAIL" }))
        .collect::<Vec<_>>()
        .join("  ")
    }
}

/// `P2` échoue : fidélité globale insuffisante.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FidelityFailure {
    pub psnr: f64,
    pub psnr_min: f64,
    pub mae: f64,
    pub mae_limit: f64,
}

/// `P3` échoue : trop de pixels faux pour la stabilité mesurée, mais dispersés.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlobalDriftFailure {
    pub rate_8: f64,
    pub rate_limit: f64,
    pub outliers_32: u64,
    pub outliers_limit: u64,
}

/// `P4` échoue et l'échec est groupé : une tuile est nommée.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TileClusterFailure {
    /// Fenêtre la plus mauvaise.
    pub tile: Tile,
    /// `net_bad` maximal toléré.
    pub limit: u32,
    /// Fenêtres en échec.
    pub failing_windows: u32,
    /// Fenêtres totales.
    pub windows: u32,
}

/// Pourquoi la comparaison échoue — avec les chiffres qui l'ont décidé.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Failure {
    /// `P4` groupé : `net_bad` d'une fenêtre au-delà de la limite.
    TileCluster(TileClusterFailure),
    /// `P2` : PSNR ou MAE hors bornes.
    Fidelity(FidelityFailure),
    /// `P3` : taux d'outliers ou gros outliers hors bornes, sans amas.
    GlobalDrift(GlobalDriftFailure),
}

/// Pourquoi la comparaison n'a pas pu être faite (scène instable).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MovingScene {
    pub psnr: f64,
    pub psnr_min: f64,
    pub rate_8: f64,
    pub rate_max: f64,
}

/// Verdict d'inconclusion : la mesure est refusée, pas le rendu condamné.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Inconclusive {
    /// `P0` échoue : A1 et A2 diffèrent trop pour que la scène soit en pause.
    MovingScene(MovingScene),
}

/// `P1` échoue : le chemin `.memoryless` n'a pas été exercé comme attendu.
#[derive(Clone, Debug, PartialEq)]
pub struct NotExercised {
    pub coverage: Coverage,
    /// Conditions manquantes, dans l'ordre du protocole.
    pub gaps: Vec<&'static str>,
}

/// Le verdict. Un [`Verdict::Failed`] porte toujours sa [`Failure`] chiffrée.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// Les cinq portes passent.
    Validated,
    /// Le rendu est mesurablement différent, et la raison le dit.
    Failed(Failure),
    /// La mesure n'a pas de sens (scène mobile) : refus de conclure.
    Inconclusive(Inconclusive),
    /// Le chemin n'a pas tourné dans B, ou a tourné dans A1 : rien n'a été comparé.
    NotExercised(NotExercised),
}

impl Verdict {
    /// Vrai seulement pour [`Verdict::Validated`].
    pub fn is_validated(&self) -> bool {
        matches!(self, Self::Validated)
    }

    /// Code de sortie du binaire : 0 seulement si validé.
    pub fn exit_code(&self) -> i32 {
        if self.is_validated() { 0 } else { 1 }
    }

    /// Nom court, stable (grep-able).
    pub fn label(&self) -> &'static str {
        match self {
            Self::Validated => "VALIDATED",
            Self::Failed(Failure::TileCluster(_)) => "FAILED_TILE_CLUSTER",
            Self::Failed(Failure::Fidelity(_)) => "FAILED_FIDELITY",
            Self::Failed(Failure::GlobalDrift(_)) => "FAILED_GLOBAL_DRIFT",
            Self::Inconclusive(Inconclusive::MovingScene(_)) => "INCONCLUSIVE_MOVING_SCENE",
            Self::NotExercised(_) => "NOT_EXERCISED",
        }
    }

    /// Explication d'une ligne, avec les chiffres.
    pub fn detail(&self) -> String {
        match self {
            Self::Validated => "les cinq portes passent".to_string(),
            Self::Failed(Failure::TileCluster(t)) => format!(
                "amas de {} pixels faux nets dans la fenêtre wx={} wy={} (16x16 à px({},{})) ; \
                 {} fenêtres en échec sur {}, limite net_bad <= {}",
                t.tile.net_bad,
                t.tile.wx,
                t.tile.wy,
                t.tile.x,
                t.tile.y,
                t.failing_windows,
                t.windows,
                t.limit
            ),
            Self::Failed(Failure::Fidelity(f)) => format!(
                "fidélité insuffisante : PSNR {:} dB (min {:.1}), MAE {:.6} (max {:.6})",
                fmt_psnr(f.psnr),
                f.psnr_min,
                f.mae,
                f.mae_limit
            ),
            Self::Failed(Failure::GlobalDrift(g)) => format!(
                "dérive dispersée : rate_8 {:.6} (max {:.6}), outliers_32 {} (max {})",
                g.rate_8, g.rate_limit, g.outliers_32, g.outliers_limit
            ),
            Self::Inconclusive(Inconclusive::MovingScene(m)) => format!(
                "scène instable : PSNR(A1,A2) {:} dB (min {:.1}), rate_8 {:.6} (max {:.6}) — \
                 geler la caméra avant de mesurer",
                fmt_psnr(m.psnr),
                m.psnr_min,
                m.rate_8,
                m.rate_max
            ),
            Self::NotExercised(n) => format!(
                "chemin non exercé : {} (passes_B={}, saved_bytes_B={}, passes_A1={}, {})",
                n.gaps.join(", "),
                n.coverage.memoryless_passes_in_b,
                n.coverage.saved_bytes_in_b,
                n.coverage.memoryless_passes_in_a1,
                n.coverage.render_planes()
            ),
        }
    }
}

/// Tout ce que la mesure a produit : les deux comparaisons, les portes, les tuiles, le verdict.
///
/// Le verdict ne résume jamais le rapport : le rapport le contient, chiffres à l'appui.
#[derive(Clone, Debug)]
pub struct Report {
    pub dims: (u32, u32),
    /// `A1` contre `B` (référence contre candidate).
    pub ab: Metrics,
    /// `A1` contre `A2` (les deux rendus `.private`).
    pub stability: Metrics,
    pub coverage: Coverage,
    pub thresholds: Thresholds,
    pub gates: GateReport,
    pub tiles: TileScan,
    pub verdict: Verdict,
}

impl Report {
    /// Code de sortie du binaire.
    pub fn exit_code(&self) -> i32 {
        self.verdict.exit_code()
    }

    /// `MAE` maximale que `P2` a appliquée à B.
    pub fn mae_limit(&self) -> f64 {
        self.thresholds.to_mae(&self.stability)
    }

    /// `rate_8` maximale que `P3` a appliquée à B.
    pub fn rate_8_limit(&self) -> f64 {
        self.thresholds.to_rate_8(&self.stability)
    }

    /// `outliers_32` maximal que `P3` a appliqué à B.
    pub fn outliers_32_limit(&self) -> u64 {
        self.thresholds.to_outliers_32(&self.stability)
    }

    /// Rend le rapport complet, prêt à être affiché par `ab-check`.
    ///
    /// Aucune I/O : c'est une `String`, l'appelant décide où elle va.
    pub fn render(&self) -> String {
        let (w, h) = self.dims;
        let mut s = String::new();
        s.push_str("hc-validate — protocole A/B §8 (.memoryless contre .private)\n");
        s.push_str(&format!("images        {w}x{h} (B, A1, A2)\n"));
        s.push_str(&format!(
            "couverture    memoryless_passes_in_B={}  saved_bytes_in_B={}  memoryless_passes_in_A1={}\n",
            self.coverage.memoryless_passes_in_b,
            self.coverage.saved_bytes_in_b,
            self.coverage.memoryless_passes_in_a1
        ));
        s.push_str(&format!(
            "plans         {}\n",
            self.coverage.render_planes()
        ));
        s.push_str(&format!(
            "stabilité     A1↔A2 : {}\n",
            render_metrics(&self.stability)
        ));
        s.push_str(&format!(
            "fidélité      A1↔B  : {}\n",
            render_metrics(&self.ab)
        ));
        s.push_str(&format!(
            "seuils        P0 PSNR>={:.1} dB rate_8<={:.4}  |  P2 MAE<={:.6}  |  \
             P3 rate_8<={:.6} outliers_32<={}\n",
            self.thresholds.p0_min_psnr,
            self.thresholds.p0_max_rate_8,
            self.mae_limit(),
            self.rate_8_limit(),
            self.outliers_32_limit()
        ));
        s.push_str(&format!("portes        {}\n", self.gates.render()));
        s.push_str(&format!(
            "tuiles        {} fenêtres {}x{} au pas de {}, {} en échec, pire net_bad={} @ wx={} wy={} px({},{})\n",
            self.tiles.windows,
            self.thresholds.p4_window,
            self.thresholds.p4_window,
            self.thresholds.p4_stride,
            self.tiles.failing,
            self.tiles.worst.map(|t| t.net_bad).unwrap_or(0),
            self.tiles.worst.map(|t| t.wx).unwrap_or(0),
            self.tiles.worst.map(|t| t.wy).unwrap_or(0),
            self.tiles.worst.map(|t| t.x).unwrap_or(0),
            self.tiles.worst.map(|t| t.y).unwrap_or(0),
        ));
        s.push_str(&format!(
            "VERDICT       {} — {}\n",
            self.verdict.label(),
            self.verdict.detail()
        ));
        s
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.render())
    }
}

/// Évalue le protocole complet.
///
/// L'ordre des paramètres suit celui du binaire et du §8 : `B` (candidate), `A1` et `A2` (les deux
/// rendus `.private`). Toutes les métriques sont calculées même quand une porte tombe tôt : le
/// rapport sert aussi à comprendre *pourquoi*.
pub fn evaluate(
    b: &Image,
    a1: &Image,
    a2: &Image,
    coverage: Coverage,
) -> Result<Report, ImageError> {
    evaluate_with(b, a1, a2, coverage, Thresholds::SPEC)
}

/// Comme [`evaluate`], avec des seuils explicites (tests de sensibilité).
pub fn evaluate_with(
    b: &Image,
    a1: &Image,
    a2: &Image,
    coverage: Coverage,
    thresholds: Thresholds,
) -> Result<Report, ImageError> {
    if !a1.same_dims(b) {
        return Err(ImageError::DimensionMismatch {
            a: (a1.w, a1.h),
            b: (b.w, b.h),
        });
    }
    if !a1.same_dims(a2) {
        return Err(ImageError::DimensionMismatch {
            a: (a1.w, a1.h),
            b: (a2.w, a2.h),
        });
    }

    let ab = compare(a1, b)?;
    let stability = compare(a1, a2)?;
    let tiles = scan(&ab.delta, &stability.delta, &thresholds)?;

    let p0_stability = stability.metrics.psnr() >= thresholds.p0_min_psnr
        && stability.metrics.rate_8() <= thresholds.p0_max_rate_8;
    let p1_coverage = coverage.exercised();

    let mae_limit = thresholds.to_mae(&stability.metrics);
    let p2_fidelity = ab.metrics.psnr() >= thresholds.p2_min_psnr && ab.metrics.mae() <= mae_limit;

    let rate_limit = thresholds.to_rate_8(&stability.metrics);
    let outliers_limit = thresholds.to_outliers_32(&stability.metrics);
    let p3_global = ab.metrics.rate_8() <= rate_limit && ab.metrics.outliers_32 <= outliers_limit;

    let p4_local = tiles.failing == 0;

    let gates = GateReport {
        p0_stability,
        p1_coverage,
        p2_fidelity,
        p3_global,
        p4_local,
    };

    let verdict = if !p0_stability {
        Verdict::Inconclusive(Inconclusive::MovingScene(MovingScene {
            psnr: stability.metrics.psnr(),
            psnr_min: thresholds.p0_min_psnr,
            rate_8: stability.metrics.rate_8(),
            rate_max: thresholds.p0_max_rate_8,
        }))
    } else if !p1_coverage {
        Verdict::NotExercised(NotExercised {
            coverage,
            gaps: coverage.gaps(),
        })
    } else if !p4_local && tiles.localized() {
        // Une corruption groupée est aussi un échec global ; on nomme la tuile.
        Verdict::Failed(Failure::TileCluster(TileClusterFailure {
            tile: tiles
                .worst
                .expect("un échec P4 implique au moins une fenêtre"),
            limit: thresholds.p4_max_net_bad,
            failing_windows: tiles.failing,
            windows: tiles.windows,
        }))
    } else if !p2_fidelity {
        Verdict::Failed(Failure::Fidelity(FidelityFailure {
            psnr: ab.metrics.psnr(),
            psnr_min: thresholds.p2_min_psnr,
            mae: ab.metrics.mae(),
            mae_limit,
        }))
    } else if !p3_global {
        Verdict::Failed(Failure::GlobalDrift(GlobalDriftFailure {
            rate_8: ab.metrics.rate_8(),
            rate_limit,
            outliers_32: ab.metrics.outliers_32,
            outliers_limit,
        }))
    } else if !p4_local {
        // Custom thresholds can fail P4 across >= 50% of windows while P2/P3 still pass:
        // never return Validated when a gate in GateReport is false.
        Verdict::Failed(Failure::TileCluster(TileClusterFailure {
            tile: tiles
                .worst
                .expect("un échec P4 implique au moins une fenêtre"),
            limit: thresholds.p4_max_net_bad,
            failing_windows: tiles.failing,
            windows: tiles.windows,
        }))
    } else {
        Verdict::Validated
    };

    Ok(Report {
        dims: (a1.w, a1.h),
        ab: ab.metrics,
        stability: stability.metrics,
        coverage,
        thresholds,
        gates,
        tiles,
        verdict,
    })
}

/// Balaye la grille de fenêtres `p4_window` au pas `p4_stride`.
///
/// `net_bad = bad - 2*ctrl` saturé à 0 : `ctrl` est le maximum des 3×3 fenêtres voisines dans
/// `A1↔A2`, c'est-à-dire ce que la scène changeait déjà toute seule à cet endroit. Un défaut qui
/// n'existe que dans B doit donc dépasser le double du mouvement local légitime.
pub fn scan(ab: &DeltaMap, stability: &DeltaMap, t: &Thresholds) -> Result<TileScan, ImageError> {
    if ab.w != stability.w || ab.h != stability.h {
        return Err(ImageError::DimensionMismatch {
            a: (ab.w, ab.h),
            b: (stability.w, stability.h),
        });
    }
    let xs = origins(ab.w, t.p4_window, t.p4_stride);
    let ys = origins(ab.h, t.p4_window, t.p4_stride);
    let nx = xs.len() as u32;
    let ny = ys.len() as u32;

    let mut bad_grid = vec![0u32; xs.len() * ys.len()];
    let mut ctrl_grid = vec![0u32; xs.len() * ys.len()];
    for (iy, &y) in ys.iter().enumerate() {
        let h = t.p4_window.min(ab.h - y);
        for (ix, &x) in xs.iter().enumerate() {
            let w = t.p4_window.min(ab.w - x);
            bad_grid[iy * xs.len() + ix] = ab.count_above(x, y, w, h, t.p4_delta);
            ctrl_grid[iy * xs.len() + ix] = stability.count_above(x, y, w, h, t.p4_delta);
        }
    }

    let mut tiles = Vec::with_capacity(bad_grid.len());
    let mut failing = 0u32;
    let mut worst: Option<Tile> = None;
    for (iy, &y) in ys.iter().enumerate() {
        let h = t.p4_window.min(ab.h - y);
        for (ix, &x) in xs.iter().enumerate() {
            let idx = iy * xs.len() + ix;
            let ctrl = neighbourhood_max(&ctrl_grid, xs.len(), ys.len(), ix, iy);
            let bad = bad_grid[idx];
            let net_bad = bad.saturating_sub(2 * ctrl);
            let tile = Tile {
                wx: ix as u32,
                wy: iy as u32,
                x,
                y,
                w: t.p4_window.min(ab.w - x),
                h,
                bad,
                ctrl,
                net_bad,
            };
            if net_bad > t.p4_max_net_bad {
                failing += 1;
            }
            if worst.is_none_or(|w| tile.net_bad > w.net_bad) {
                worst = Some(tile);
            }
            tiles.push(tile);
        }
    }

    Ok(TileScan {
        w: ab.w,
        h: ab.h,
        window: t.p4_window,
        stride: t.p4_stride,
        nx,
        ny,
        windows: nx * ny,
        failing,
        tiles,
        worst,
    })
}

/// Origines de fenêtres : 0, pas, 2·pas… et **toujours** `len - window` en dernier pour couvrir le
/// bord droit / bas quand la dimension n'est pas un multiple du pas.
fn origins(len: u32, window: u32, stride: u32) -> Vec<u32> {
    if len <= window {
        return vec![0];
    }
    let last = len - window;
    let mut v: Vec<u32> = (0..=last).step_by(stride.max(1) as usize).collect();
    if v.last().copied() != Some(last) {
        v.push(last);
    }
    v
}

fn neighbourhood_max(grid: &[u32], nx: usize, ny: usize, ix: usize, iy: usize) -> u32 {
    let mut m = 0;
    for dy in -1i32..=1 {
        for dx in -1i32..=1 {
            let x = ix as i32 + dx;
            let y = iy as i32 + dy;
            if x < 0 || y < 0 || x >= nx as i32 || y >= ny as i32 {
                continue;
            }
            m = m.max(grid[y as usize * nx + x as usize]);
        }
    }
    m
}

fn render_metrics(m: &Metrics) -> String {
    format!(
        "MAE={:.6}  MSE={:.6}  PSNR={} dB  rate_8={:.6}  outliers_8={}  outliers_32={}  max_delta={}",
        m.mae(),
        m.mse(),
        fmt_psnr(m.psnr()),
        m.rate_8(),
        m.outliers_8,
        m.outliers_32,
        m.max_delta
    )
}

/// `+inf` plutôt que `inf` : le rapport est lu par des humains.
pub fn fmt_psnr(psnr: f64) -> String {
    if psnr.is_infinite() {
        "+inf".to_string()
    } else {
        format!("{psnr:.2}")
    }
}
