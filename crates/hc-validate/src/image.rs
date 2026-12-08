//! Tampon RGB8 minimal — le seul type d'entrée du protocole.

use core::fmt;

/// Nombre de canaux conservés par pixel (l'alpha est ignoré, comme spécifié).
pub const CHANNELS: usize = 3;

/// Une image RGB8 entrelacée, `rgb.len() == w * h * 3`.
///
/// Les champs sont publics parce que le protocole est un format d'échange, mais tout constructeur
/// de ce module valide la longueur : une [`Image`] construite ici est toujours cohérente, et
/// [`crate::metrics::compare`] peut donc indexer sans se défendre.
#[derive(Clone, PartialEq, Eq)]
pub struct Image {
    pub w: u32,
    pub h: u32,
    pub rgb: Vec<u8>,
}

impl fmt::Debug for Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Image")
            .field("w", &self.w)
            .field("h", &self.h)
            .field("bytes", &self.rgb.len())
            .finish()
    }
}

impl Image {
    /// Construit depuis un tampon RGB8 déjà entrelacé.
    pub fn new(w: u32, h: u32, rgb: Vec<u8>) -> Result<Self, ImageError> {
        let expected = expected_len(w, h)?;
        if rgb.len() != expected {
            return Err(ImageError::LengthMismatch {
                expected,
                got: rgb.len(),
            });
        }
        Ok(Self { w, h, rgb })
    }

    /// Construit depuis un tampon RGB8 emprunté (copie).
    pub fn from_rgb8(w: u32, h: u32, rgb: &[u8]) -> Result<Self, ImageError> {
        Self::new(w, h, rgb.to_vec())
    }

    /// Construit depuis un tampon RGBA8 : **l'octet alpha est ignoré**, pas pré-multiplié.
    ///
    /// C'est la spécification du §8 (la cible est RGB8) et c'est aussi ce qui rend la comparaison
    /// insensible à un alpha que le chemin `.memoryless` remplirait autrement.
    pub fn from_rgba8(w: u32, h: u32, rgba: &[u8]) -> Result<Self, ImageError> {
        let expected = expected_len(w, h)?;
        if rgba.len() != expected / CHANNELS * 4 {
            return Err(ImageError::LengthMismatch {
                expected: expected / CHANNELS * 4,
                got: rgba.len(),
            });
        }
        let mut rgb = Vec::with_capacity(expected);
        for px in rgba.as_chunks::<4>().0 {
            rgb.extend_from_slice(&px[..CHANNELS]);
        }
        Ok(Self { w, h, rgb })
    }

    /// Décode le conteneur `IBRAW1` (magie, ligne `w h`, puis `w*h*3` octets).
    ///
    /// C'est le format d'échange du binaire `ab-check` quand aucun crate PNG n'est disponible :
    /// auto-descriptif, donc un fichier mal nommé ne peut pas être interprété avec les mauvaises
    /// dimensions.
    pub fn from_ibraw(bytes: &[u8]) -> Result<Self, ImageError> {
        const MAGIC: &[u8] = b"IBRAW1\n";
        let rest = bytes
            .strip_prefix(MAGIC)
            .ok_or(ImageError::BadMagic { expected: "IBRAW1" })?;
        let nl = rest
            .iter()
            .position(|&b| b == b'\n')
            .ok_or(ImageError::Truncated {
                what: "l'en-tête `w h`",
            })?;
        let header = core::str::from_utf8(&rest[..nl]).map_err(|_| ImageError::BadHeader)?;
        let mut parts = header.split_ascii_whitespace();
        let w: u32 = parts
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or(ImageError::BadHeader)?;
        let h: u32 = parts
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or(ImageError::BadHeader)?;
        if parts.next().is_some() {
            return Err(ImageError::BadHeader);
        }
        Self::from_rgb8(w, h, &rest[nl + 1..])
    }

    /// Encode au format `IBRAW1` (utile aux tests d'aller-retour et aux captures manuelles).
    pub fn to_ibraw(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + 24 + self.rgb.len());
        out.extend_from_slice(b"IBRAW1\n");
        out.extend_from_slice(format!("{} {}\n", self.w, self.h).as_bytes());
        out.extend_from_slice(&self.rgb);
        out
    }

    /// Nombre de pixels (`w * h`), sur `u64` pour ne pas déborder en 32 bits.
    pub fn pixels(&self) -> u64 {
        self.w as u64 * self.h as u64
    }

    /// Mêmes dimensions : prérequis de toute comparaison.
    pub fn same_dims(&self, other: &Image) -> bool {
        self.w == other.w && self.h == other.h
    }

    /// Les trois canaux du pixel `(x, y)`.
    ///
    /// Panique si `x >= w` ou `y >= h` : c'est une erreur d'appel, pas une donnée.
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 3] {
        assert!(
            x < self.w && y < self.h,
            "pixel ({x}, {y}) hors de {}x{}",
            self.w,
            self.h
        );
        let i = ((y as usize) * (self.w as usize) + x as usize) * CHANNELS;
        [self.rgb[i], self.rgb[i + 1], self.rgb[i + 2]]
    }

    /// Écrit un pixel. Panique hors bornes, pour la même raison que [`Image::pixel`].
    pub fn set_pixel(&mut self, x: u32, y: u32, value: [u8; 3]) {
        assert!(
            x < self.w && y < self.h,
            "pixel ({x}, {y}) hors de {}x{}",
            self.w,
            self.h
        );
        let i = ((y as usize) * (self.w as usize) + x as usize) * CHANNELS;
        self.rgb[i..i + CHANNELS].copy_from_slice(&value);
    }
}

/// Erreurs de construction ou de décodage d'une [`Image`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageError {
    /// Une dimension est nulle : une image vide n'a pas de métrique.
    ZeroDimension { w: u32, h: u32 },
    /// `w * h * 3` dépasse `usize` : dimensions absurdes (fichier corrompu).
    TooLarge { w: u32, h: u32 },
    /// La longueur du tampon ne correspond pas aux dimensions.
    LengthMismatch { expected: usize, got: usize },
    /// Deux images de dimensions différentes ont été comparées.
    DimensionMismatch { a: (u32, u32), b: (u32, u32) },
    /// La magie du conteneur n'est pas celle attendue.
    BadMagic { expected: &'static str },
    /// La ligne d'en-tête `w h` est illisible.
    BadHeader,
    /// Le tampon s'arrête avant la fin annoncée.
    Truncated { what: &'static str },
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroDimension { w, h } => {
                write!(
                    f,
                    "dimensions nulles ({w}x{h}) : aucune métrique n'a de sens"
                )
            }
            Self::TooLarge { w, h } => write!(f, "dimensions {w}x{h} : w*h*3 dépasse usize"),
            Self::LengthMismatch { expected, got } => {
                write!(f, "tampon de {got} octets, {expected} attendus")
            }
            Self::DimensionMismatch { a, b } => {
                write!(
                    f,
                    "images de dimensions différentes : {}x{} contre {}x{}",
                    a.0, a.1, b.0, b.1
                )
            }
            Self::BadMagic { expected } => write!(f, "magie attendue {expected} absente"),
            Self::BadHeader => write!(f, "en-tête `w h` illisible"),
            Self::Truncated { what } => write!(f, "tampon tronqué : {what}"),
        }
    }
}

impl std::error::Error for ImageError {}

fn expected_len(w: u32, h: u32) -> Result<usize, ImageError> {
    if w == 0 || h == 0 {
        return Err(ImageError::ZeroDimension { w, h });
    }
    let px = (w as usize)
        .checked_mul(h as usize)
        .ok_or(ImageError::TooLarge { w, h })?;
    px.checked_mul(CHANNELS)
        .ok_or(ImageError::TooLarge { w, h })
}
