//! Les métriques du §8.2 : exactes jusqu'à la division finale, jamais arrondies en route.
//!
//! Toutes les sommes sont entières (`u128`, large enough même pour 8K), et les flottants ne
//! servent qu'au dernier quotient. `MSE == 0` donne `PSNR = +inf` par décision explicite, pas par
//! division chanceuse.

use crate::image::{CHANNELS, Image, ImageError};
use core::fmt;

/// Seuil « outlier » bas : `delta > 8` (un niveau de quantification BC1/BC3 visible).
pub const OUTLIER_LOW: u8 = 8;
/// Seuil « outlier » haut : `delta > 32` (un écart structurel, pas du bruit).
pub const OUTLIER_HIGH: u8 = 32;

/// Sommes et comptes d'une comparaison pixel à pixel.
///
/// Les accumulateurs restent entiers : `abs_sum` et `sq_sum` portent sur les **échantillons**
/// (3 par pixel), `outliers_*` et `pixels` sur les **pixels**.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Metrics {
    /// Nombre de pixels comparés (dénominateur de `rate_8`, `outliers_*`).
    pub pixels: u64,
    /// Nombre d'échantillons comparés (`3 * pixels`, dénominateur de MAE/MSE).
    pub samples: u64,
    /// `Σ |a - b|` sur tous les échantillons.
    pub abs_sum: u128,
    /// `Σ (a - b)²` sur tous les échantillons.
    pub sq_sum: u128,
    /// Pixels dont `delta > 8`.
    pub outliers_8: u64,
    /// Pixels dont `delta > 32`.
    pub outliers_32: u64,
    /// Plus grand `delta` observé sur l'image (diagnostic, pas une porte).
    pub max_delta: u8,
}

impl Metrics {
    /// `MAE = Σ|a-b| / (3·N)`, en `f64` au dernier moment.
    pub fn mae(&self) -> f64 {
        if self.samples == 0 {
            return 0.0;
        }
        self.abs_sum as f64 / self.samples as f64
    }

    /// `MSE = Σ(a-b)² / (3·N)`.
    pub fn mse(&self) -> f64 {
        if self.samples == 0 {
            return 0.0;
        }
        self.sq_sum as f64 / self.samples as f64
    }

    /// `PSNR = 10·log10(255² / MSE)`, `+inf` si et seulement si `MSE == 0`.
    pub fn psnr(&self) -> f64 {
        if self.sq_sum == 0 {
            return f64::INFINITY;
        }
        let mse = self.mse();
        if mse == 0.0 {
            return f64::INFINITY;
        }
        10.0 * (255.0f64 * 255.0 / mse).log10()
    }

    /// `rate_8 = outliers_8 / N` : fraction de **pixels** à plus de 8 niveaux.
    pub fn rate_8(&self) -> f64 {
        if self.pixels == 0 {
            return 0.0;
        }
        self.outliers_8 as f64 / self.pixels as f64
    }

    /// `rate_32 = outliers_32 / N`.
    pub fn rate_32(&self) -> f64 {
        if self.pixels == 0 {
            return 0.0;
        }
        self.outliers_32 as f64 / self.pixels as f64
    }

    /// Vrai si les deux images sont **octet pour octet** identiques.
    pub fn is_identical(&self) -> bool {
        self.abs_sum == 0
    }
}

/// `delta` par pixel : le maximum, sur les trois canaux, de l'écart absolu.
///
/// C'est la définition du §8.2, et elle est conservée telle quelle par les fenêtres 16×16
/// (`count(delta > 8)`) : un défaut sur un seul canal compte comme un pixel faux.
#[derive(Clone, PartialEq, Eq)]
pub struct DeltaMap {
    pub w: u32,
    pub h: u32,
    pub d: Vec<u8>,
}

impl fmt::Debug for DeltaMap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeltaMap")
            .field("w", &self.w)
            .field("h", &self.h)
            .field("pixels", &self.d.len())
            .finish()
    }
}

impl DeltaMap {
    /// `delta` du pixel `(x, y)`. Panique hors bornes (erreur d'appel).
    pub fn at(&self, x: u32, y: u32) -> u8 {
        self.d[y as usize * self.w as usize + x as usize]
    }

    /// Nombre de pixels du rectangle `[x0, x0+w) × [y0, y0+h)` dont `delta > threshold`.
    ///
    /// Le rectangle est supposé inclus dans l'image ; les fenêtres du protocole le garantissent.
    pub fn count_above(&self, x0: u32, y0: u32, w: u32, h: u32, threshold: u8) -> u32 {
        let mut n = 0u32;
        for y in y0..y0 + h {
            let row = y as usize * self.w as usize;
            for x in x0..x0 + w {
                if self.d[row + x as usize] > threshold {
                    n += 1;
                }
            }
        }
        n
    }
}

/// Le résultat d'une comparaison : métriques globales + carte de `delta` réutilisable.
#[derive(Clone, Debug)]
pub struct Difference {
    pub metrics: Metrics,
    pub delta: DeltaMap,
}

/// Compare deux images de mêmes dimensions.
///
/// Un seul passage sur les octets : `delta` (par pixel) alimente à la fois les compteurs
/// d'outliers et les fenêtres locales, sans jamais recalculer.
pub fn compare(a: &Image, b: &Image) -> Result<Difference, ImageError> {
    if !a.same_dims(b) {
        return Err(ImageError::DimensionMismatch {
            a: (a.w, a.h),
            b: (b.w, b.h),
        });
    }

    let pixels = a.pixels();
    let mut delta = Vec::with_capacity(pixels as usize);
    let mut abs_sum = 0u128;
    let mut sq_sum = 0u128;
    let mut outliers_8 = 0u64;
    let mut outliers_32 = 0u64;
    let mut max_delta = 0u8;

    let (pa_px, _) = a.rgb.as_chunks::<CHANNELS>();
    let (pb_px, _) = b.rgb.as_chunks::<CHANNELS>();
    for (pa, pb) in pa_px.iter().zip(pb_px) {
        let mut d = 0u8;
        for (ca, cb) in pa.iter().zip(pb) {
            let diff = ca.abs_diff(*cb);
            abs_sum += diff as u128;
            sq_sum += (diff as u128) * (diff as u128);
            if diff > d {
                d = diff;
            }
        }
        delta.push(d);
        if d > OUTLIER_LOW {
            outliers_8 += 1;
        }
        if d > OUTLIER_HIGH {
            outliers_32 += 1;
        }
        if d > max_delta {
            max_delta = d;
        }
    }

    let metrics = Metrics {
        pixels,
        samples: pixels * CHANNELS as u64,
        abs_sum,
        sq_sum,
        outliers_8,
        outliers_32,
        max_delta,
    };
    let delta = DeltaMap {
        w: a.w,
        h: a.h,
        d: delta,
    };
    Ok(Difference { metrics, delta })
}
