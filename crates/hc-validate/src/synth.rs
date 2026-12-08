//! Scènes synthétiques **déterministes** : elles servent au `--selftest` et aux tests.
//!
//! Aucun aléa système : un petit générateur `xorshift64` amorcé par une graine fixe produit le
//! même tampon sur toutes les machines et toutes les versions de la bibliothèque standard. C'est
//! ce qui permet d'affirmer des valeurs de fenêtre et de `net_bad` exactes, pas seulement des
//! ordres de grandeur.
//!
//! La scène de base porte les trois traits qu'un vrai rendu a et qu'un dégradé seul n'a pas :
//! un dégradé lent (banding), des **occlusions** à bord franc (l'endroit où un défaut de tuile se
//! voit), et un **bruit fixe** déterministe (la texture que le contrôle local doit apprendre à
//! ignorer sans pour autant effacer un vrai défaut).

use crate::image::{Image, ImageError};

/// Générateur déterministe minimal — pas de dépendance, pas d'horloge, pas d'OS.
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    /// Amorce en évitant l'état nul (qui bloque `xorshift`).
    pub fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    /// Prochain `u64` (xorshift64, période 2⁶⁴-1).
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    /// Entier uniforme dans `[lo, hi]` (inclus), par rejet pour rester non biaisé.
    pub fn range(&mut self, lo: i32, hi: i32) -> i32 {
        debug_assert!(lo <= hi);
        let span = (hi - lo + 1) as u64;
        let limit = u64::MAX - (u64::MAX % span);
        loop {
            let v = self.next_u64();
            if v < limit {
                return lo + (v % span) as i32;
            }
        }
    }
}

/// Bruit fixe par pixel, dans `[-2, 2]` : la texture de la scène, identique dans tous les rendus.
fn fixed_noise(x: u32, y: u32) -> i32 {
    let mut h = (x as u64).wrapping_mul(0x9E37_79B1_85EB_CA87)
        ^ (y as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    h ^= h >> 29;
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= h >> 32;
    (h % 5) as i32 - 2
}

fn clamp_u8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

/// La scène de référence : dégradé + deux occlusions + bruit fixe.
///
/// Dimensions minimales 4×4 (les formules de dégradé divisent par `w-1`).
pub fn scene(w: u32, h: u32) -> Result<Image, ImageError> {
    if w < 4 || h < 4 {
        return Err(ImageError::ZeroDimension { w, h });
    }
    let mut img = Image::new(w, h, vec![0u8; (w as usize) * (h as usize) * 3])?;
    let (wf, hf) = ((w - 1) as f64, (h - 1) as f64);

    // Occlusions : un rectangle sombre en haut à gauche, une zone claire en bas à droite, et un
    // disque dur au centre — trois bords francs, orientations différentes.
    let dark = (
        w as f64 * 0.12,
        h as f64 * 0.15,
        w as f64 * 0.42,
        h as f64 * 0.38,
    );
    let bright = (
        w as f64 * 0.55,
        h as f64 * 0.52,
        w as f64 * 0.92,
        h as f64 * 0.86,
    );
    let (cx, cy, radius) = (w as f64 * 0.72, h as f64 * 0.30, (w.min(h) as f64) * 0.16);

    for y in 0..h {
        for x in 0..w {
            let (xf, yf) = (x as f64, y as f64);
            // Dégradé lent sur deux axes + rampe bleue rapide (le canal qui bouge le plus quand la
            // caméra translate : c'est lui qui rend une scène mobile détectable).
            let mut r = 18.0 + 190.0 * xf / wf;
            let mut g = 24.0 + 170.0 * yf / hf;
            let mut b = 30.0 + 150.0 * ((xf * 0.6 + yf * 0.4) / wf.max(hf));

            if inside(xf, yf, dark) {
                r = r * 0.28 + 6.0;
                g = g * 0.22 + 14.0;
                b = 34.0 + 26.0 * yf / hf;
            }
            if inside(xf, yf, bright) {
                r = 236.0 - 40.0 * yf / hf;
                g = 224.0 - 30.0 * xf / wf;
                b = 208.0 - 36.0 * (xf / wf + yf / hf) * 0.5;
            }
            let (dx, dy) = (xf - cx, yf - cy);
            if dx * dx + dy * dy <= radius * radius {
                r = 250.0;
                g = 244.0 - 60.0 * (dx / radius).abs();
                b = 238.0 - 90.0 * (dy / radius).abs();
            }

            let n = fixed_noise(x, y);
            img.set_pixel(
                x,
                y,
                [
                    clamp_u8(r as i32 + n),
                    clamp_u8(g as i32 + n),
                    clamp_u8(b as i32 - n),
                ],
            );
        }
    }
    Ok(img)
}

fn inside(x: f64, y: f64, rect: (f64, f64, f64, f64)) -> bool {
    x >= rect.0 && x < rect.2 && y >= rect.1 && y < rect.3
}

/// Inverse les couleurs d'un rectangle (le défaut « profondeur corrompue » du §8.4).
///
/// Le rectangle est **tronqué** aux bords de l'image ; un rectangle entièrement dehors renvoie
/// l'image inchangée (et le test qui l'utilise échouerait alors bruyamment, ce qui est voulu).
pub fn invert_rect(img: &Image, x0: u32, y0: u32, w: u32, h: u32) -> Image {
    let mut out = img.clone();
    for y in y0..y0.saturating_add(h).min(img.h) {
        for x in x0..x0.saturating_add(w).min(img.w) {
            let p = img.pixel(x, y);
            out.set_pixel(x, y, [255 - p[0], 255 - p[1], 255 - p[2]]);
        }
    }
    out
}

/// Ajoute un bruit uniforme indépendant par **échantillon**, dans `[-amplitude, +amplitude]`.
pub fn uniform_noise(img: &Image, amplitude: i32, seed: u64) -> Image {
    let mut rng = Rng::new(seed);
    let mut out = img.clone();
    for v in out.rgb.iter_mut() {
        let d = rng.range(-amplitude, amplitude);
        *v = clamp_u8(*v as i32 + d);
    }
    out
}

/// Ajoute un bruit uniforme sur **un pixel sur `period`** (même offset sur les trois canaux) :
/// le cas « beaucoup de petits écarts dispersés » que P3 doit borner sans que P2 tombe.
pub fn sparse_noise(img: &Image, amplitude: i32, period: u32, seed: u64) -> Image {
    let mut rng = Rng::new(seed);
    let mut out = img.clone();
    let period = period.max(1);
    for y in 0..img.h {
        for x in 0..img.w {
            if !(y * img.w + x).is_multiple_of(period) {
                continue;
            }
            let d = rng.range(-amplitude, amplitude);
            let p = img.pixel(x, y);
            out.set_pixel(
                x,
                y,
                [
                    clamp_u8(p[0] as i32 + d),
                    clamp_u8(p[1] as i32 + d),
                    clamp_u8(p[2] as i32 + d),
                ],
            );
        }
    }
    out
}

/// Ajoute `delta` à un ensemble de pixels isolés (test de P3 : outliers dispersés, pas d'amas).
pub fn scatter_delta(img: &Image, positions: &[(u32, u32)], delta: i32) -> Image {
    let mut out = img.clone();
    for &(x, y) in positions {
        if x >= img.w || y >= img.h {
            continue;
        }
        let p = img.pixel(x, y);
        out.set_pixel(
            x,
            y,
            [
                clamp_u8(p[0] as i32 + delta),
                clamp_u8(p[1] as i32 + delta),
                clamp_u8(p[2] as i32 + delta),
            ],
        );
    }
    out
}

/// Ajoute `delta` (signe choisi pour ne pas saturer) à des pixels isolés : l'écart vaut
/// exactement `|delta|`, ce qui rend les compteurs d'outliers prévisibles.
pub fn bump(img: &Image, positions: &[(u32, u32)], delta: i32) -> Image {
    let mut out = img.clone();
    for &(x, y) in positions {
        if x >= img.w || y >= img.h {
            continue;
        }
        let mut p = img.pixel(x, y);
        for channel in p.iter_mut() {
            let v = *channel as i32;
            *channel = if v + delta <= 255 {
                (v + delta) as u8
            } else {
                (v - delta) as u8
            };
        }
        out.set_pixel(x, y, p);
    }
    out
}

/// Translation à bords répliqués — la caméra qui bouge entre A1 et A2.
pub fn translated(img: &Image, dx: i32, dy: i32) -> Image {
    let mut out = img.clone();
    for y in 0..img.h {
        for x in 0..img.w {
            let sx = (x as i32 + dx).clamp(0, img.w as i32 - 1) as u32;
            let sy = (y as i32 + dy).clamp(0, img.h as i32 - 1) as u32;
            out.set_pixel(x, y, img.pixel(sx, sy));
        }
    }
    out
}
