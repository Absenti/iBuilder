//! Lecture PNG — ce que le moteur écrit (`ab_shot_<frame>.png`, ImageIO), sans dépendance.
//!
//! Le moteur (`engine-patches/0544`, `DM_NVN_MEMLESS_AB`) encode ses captures comme `DM_NVN_SHOT` :
//! ImageIO, 8 bits par canal, RGB (alpha ignoré), non entrelacé, avec des blocs annexes (`sRGB`,
//! `eXIf`). Ce module lit exactement cette famille, et refuse explicitement le reste :
//!
//! * profondeur 8 bits seulement ; types de couleur 0 (gris), 2 (RGB), 4 (gris + alpha),
//!   6 (RGBA) — une palette (type 3) ou du 16 bits est refusé, jamais deviné ;
//! * non entrelacé (Adam7 refusé) ;
//! * chaque bloc vérifié par son CRC-32, le flux zlib par son Adler-32 : un fichier abîmé en
//!   transit (partage, AirDrop) est une erreur de lecture, pas une image différente ;
//! * inflate complet (RFC 1951 : blocs stockés, Huffman fixe et dynamique), filtres PNG 0-4,
//!   écrits ici d'après la RFC et `puff.c` de zlib — le crate reste sans dépendance.
//!
//! L'alpha est ignoré, comme pour [`Image::from_rgba8`] : la cible du protocole est RGB8.

use crate::image::{Image, ImageError};
use core::fmt;

const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// Pourquoi un fichier n'a pas été lu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PngError {
    /// Pas la signature PNG.
    NotPng,
    /// Le fichier s'arrête au milieu d'un bloc.
    Truncated,
    /// Le CRC-32 d'un bloc ne correspond pas.
    BadCrc { chunk: [u8; 4] },
    /// `IHDR` absent, mal placé ou de mauvaise taille.
    BadHeader,
    /// Ce que ce lecteur refuse de lire (et pourquoi).
    Unsupported(&'static str),
    /// Le flux zlib / deflate est invalide.
    BadZlib(&'static str),
    /// L'Adler-32 du flux zlib ne correspond pas.
    BadAdler,
    /// Les données décompressées n'ont pas la taille que l'en-tête annonce.
    BadLength { expected: usize, got: usize },
    /// Un octet de filtre hors de 0..=4.
    BadFilter(u8),
    /// Dimensions refusées par [`Image`].
    Image(ImageError),
}

impl fmt::Display for PngError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotPng => write!(f, "signature PNG absente"),
            Self::Truncated => write!(f, "fichier PNG tronqué"),
            Self::BadCrc { chunk } => write!(
                f,
                "CRC-32 faux dans le bloc {}",
                String::from_utf8_lossy(chunk)
            ),
            Self::BadHeader => write!(f, "en-tête IHDR absent ou invalide"),
            Self::Unsupported(w) => write!(f, "PNG non lu : {w}"),
            Self::BadZlib(w) => write!(f, "flux zlib invalide : {w}"),
            Self::BadAdler => write!(f, "Adler-32 du flux zlib faux"),
            Self::BadLength { expected, got } => write!(
                f,
                "données décompressées : {got} octets, {expected} attendus"
            ),
            Self::BadFilter(b) => write!(f, "filtre PNG {b} inconnu"),
            Self::Image(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for PngError {}

/// Vrai si `bytes` commence par la signature PNG.
pub fn is_png(bytes: &[u8]) -> bool {
    bytes.starts_with(&SIGNATURE)
}

/// Décode un PNG 8 bits non entrelacé en [`Image`] RGB8 (alpha ignoré).
pub fn decode(bytes: &[u8]) -> Result<Image, PngError> {
    if !is_png(bytes) {
        return Err(PngError::NotPng);
    }
    let mut pos = SIGNATURE.len();
    let mut header: Option<(u32, u32, u8)> = None;
    let mut idat: Vec<u8> = Vec::new();
    let mut ended = false;
    while pos < bytes.len() {
        let len = read_u32(bytes, pos)? as usize;
        let kind: [u8; 4] = bytes
            .get(pos + 4..pos + 8)
            .ok_or(PngError::Truncated)?
            .try_into()
            .map_err(|_| PngError::Truncated)?;
        let end = pos
            .checked_add(8)
            .and_then(|p| p.checked_add(len))
            .ok_or(PngError::Truncated)?;
        let data = bytes.get(pos + 8..end).ok_or(PngError::Truncated)?;
        let crc = read_u32(bytes, end)?;
        if crc32(&bytes[pos + 4..end]) != crc {
            return Err(PngError::BadCrc { chunk: kind });
        }
        pos = end + 4;
        match &kind {
            b"IHDR" => {
                if header.is_some() || data.len() != 13 {
                    return Err(PngError::BadHeader);
                }
                let w = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                let h = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
                let (depth, color, comp, filter, interlace) =
                    (data[8], data[9], data[10], data[11], data[12]);
                if depth != 8 {
                    return Err(PngError::Unsupported(
                        "profondeur autre que 8 bits par canal",
                    ));
                }
                if !matches!(color, 0 | 2 | 4 | 6) {
                    return Err(PngError::Unsupported(
                        "type de couleur palette (3) ou inconnu",
                    ));
                }
                if comp != 0 || filter != 0 {
                    return Err(PngError::Unsupported(
                        "méthode de compression ou de filtre inconnue",
                    ));
                }
                if interlace != 0 {
                    return Err(PngError::Unsupported("image entrelacée (Adam7)"));
                }
                header = Some((w, h, color));
            }
            b"IDAT" => {
                if header.is_none() {
                    return Err(PngError::BadHeader);
                }
                idat.extend_from_slice(data);
            }
            b"IEND" => {
                ended = true;
                break;
            }
            b"PLTE" => return Err(PngError::Unsupported("palette")),
            // Les blocs annexes (première lettre minuscule : sRGB, eXIf, iCCP, pHYs …) ne changent
            // pas les octets des pixels ; un bloc critique inconnu, si.
            k if k[0].is_ascii_uppercase() => {
                return Err(PngError::Unsupported("bloc critique inconnu"));
            }
            _ => {}
        }
    }
    let (w, h, color) = header.ok_or(PngError::BadHeader)?;
    if !ended {
        return Err(PngError::Truncated);
    }
    if w == 0 || h == 0 {
        return Err(PngError::Image(ImageError::ZeroDimension { w, h }));
    }
    let channels: usize = match color {
        0 => 1,
        2 => 3,
        4 => 2,
        _ => 4,
    };
    let stride = (w as usize)
        .checked_mul(channels)
        .ok_or(PngError::Image(ImageError::TooLarge { w, h }))?;
    let expected = (stride + 1)
        .checked_mul(h as usize)
        .ok_or(PngError::Image(ImageError::TooLarge { w, h }))?;
    let raw = zlib_decompress(&idat, expected)?;
    if raw.len() != expected {
        return Err(PngError::BadLength {
            expected,
            got: raw.len(),
        });
    }
    let px = unfilter(&raw, stride, h as usize, channels)?;
    let mut rgb = Vec::with_capacity(w as usize * h as usize * 3);
    match channels {
        1 => px.iter().for_each(|&g| rgb.extend_from_slice(&[g, g, g])),
        2 => px
            .as_chunks::<2>()
            .0
            .iter()
            .for_each(|c| rgb.extend_from_slice(&[c[0], c[0], c[0]])),
        3 => rgb = px,
        _ => px
            .as_chunks::<4>()
            .0
            .iter()
            .for_each(|c| rgb.extend_from_slice(&c[..3])),
    }
    Image::new(w, h, rgb).map_err(PngError::Image)
}

fn read_u32(b: &[u8], at: usize) -> Result<u32, PngError> {
    let s = b.get(at..at + 4).ok_or(PngError::Truncated)?;
    Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

/// CRC-32 (IEEE 802.3, polynôme réfléchi 0xEDB88320), celui des blocs PNG.
pub fn crc32(data: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let t = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, e) in t.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
            *e = c;
        }
        t
    });
    let mut c = !0u32;
    for &b in data {
        c = t[((c ^ b as u32) & 0xff) as usize] ^ (c >> 8);
    }
    !c
}

/// Adler-32, celui de la fin d'un flux zlib.
pub fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for chunk in data.chunks(5552) {
        for &x in chunk {
            a += x as u32;
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    (b << 16) | a
}

/// Un flux zlib (RFC 1950) : en-tête, deflate, Adler-32. `limit` borne la sortie (la taille que
/// l'en-tête PNG annonce) : un flux qui en produirait plus est refusé avant d'allouer.
pub fn zlib_decompress(data: &[u8], limit: usize) -> Result<Vec<u8>, PngError> {
    if data.len() < 6 {
        return Err(PngError::BadZlib("flux trop court"));
    }
    let (cmf, flg) = (data[0], data[1]);
    if cmf & 0x0f != 8 || cmf >> 4 > 7 {
        return Err(PngError::BadZlib("méthode autre que deflate"));
    }
    if !(((cmf as u16) << 8) | flg as u16).is_multiple_of(31) {
        return Err(PngError::BadZlib("contrôle FCHECK faux"));
    }
    if flg & 0x20 != 0 {
        return Err(PngError::BadZlib("dictionnaire prédéfini"));
    }
    let (out, used) = inflate(&data[2..], limit)?;
    let tail = data
        .get(2 + used..2 + used + 4)
        .ok_or(PngError::BadZlib("Adler-32 absent"))?;
    if u32::from_be_bytes([tail[0], tail[1], tail[2], tail[3]]) != adler32(&out) {
        return Err(PngError::BadAdler);
    }
    Ok(out)
}

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u32,
    cnt: u32,
}

impl Bits<'_> {
    fn bits(&mut self, need: u32) -> Result<u32, PngError> {
        let mut val = self.buf;
        while self.cnt < need {
            let b = *self
                .data
                .get(self.pos)
                .ok_or(PngError::BadZlib("flux deflate tronqué"))? as u32;
            self.pos += 1;
            val |= b << self.cnt;
            self.cnt += 8;
        }
        self.buf = if need >= 32 { 0 } else { val >> need };
        self.cnt -= need;
        Ok(if need >= 32 {
            val
        } else {
            val & ((1u32 << need) - 1)
        })
    }
}

/// Un code de Huffman canonique : `count[l]` codes de longueur `l`, `symbol` triés par code.
struct Huffman {
    count: [u16; 16],
    symbol: Vec<u16>,
}

impl Huffman {
    /// D'après les longueurs ; refuse un code sur-souscrit. Un code incomplet n'est permis que pour
    /// les tables fixes (`fixed`, la table des distances fixe n'utilise que 30 des 32 codes) et pour
    /// un code d'un seul symbole, comme zlib (`puff.c`, `dynamic`).
    fn new(lengths: &[u8], fixed: bool) -> Result<Self, PngError> {
        let mut count = [0u16; 16];
        for &l in lengths {
            count[l as usize] += 1;
        }
        let mut left: i32 = 1;
        for &c in &count[1..] {
            left <<= 1;
            left -= c as i32;
            if left < 0 {
                return Err(PngError::BadZlib("code de Huffman sur-souscrit"));
            }
        }
        let mut offs = [0u16; 16];
        for l in 1..15 {
            offs[l + 1] = offs[l] + count[l];
        }
        let mut symbol = vec![0u16; lengths.len()];
        for (s, &l) in lengths.iter().enumerate() {
            if l != 0 {
                symbol[offs[l as usize] as usize] = s as u16;
                offs[l as usize] += 1;
            }
        }
        let used = lengths.iter().filter(|&&l| l != 0).count();
        if left > 0 && used > 1 && !fixed {
            return Err(PngError::BadZlib("code de Huffman incomplet"));
        }
        Ok(Self { count, symbol })
    }

    fn decode(&self, s: &mut Bits<'_>) -> Result<u16, PngError> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..16 {
            code |= s.bits(1)? as i32;
            let count = self.count[len] as i32;
            if code - count < first {
                return Ok(self.symbol[(index + (code - first)) as usize]);
            }
            index += count;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        Err(PngError::BadZlib("code de Huffman inconnu"))
    }
}

const LBASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEXT: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DBASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DEXT: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

/// Deflate (RFC 1951). → la sortie et le nombre d'octets d'entrée consommés (le dernier octet
/// partiellement lu compte : l'Adler-32 commence à l'octet suivant).
pub fn inflate(data: &[u8], limit: usize) -> Result<(Vec<u8>, usize), PngError> {
    let mut s = Bits {
        data,
        pos: 0,
        buf: 0,
        cnt: 0,
    };
    let mut out: Vec<u8> = Vec::with_capacity(limit.min(1 << 26));
    loop {
        let last = s.bits(1)?;
        match s.bits(2)? {
            0 => {
                s.buf = 0;
                s.cnt = 0; // un bloc stocké commence à l'octet suivant
                let hdr = s
                    .data
                    .get(s.pos..s.pos + 4)
                    .ok_or(PngError::BadZlib("bloc stocké tronqué"))?;
                let len = u16::from_le_bytes([hdr[0], hdr[1]]);
                let nlen = u16::from_le_bytes([hdr[2], hdr[3]]);
                if len != !nlen {
                    return Err(PngError::BadZlib("longueur de bloc stocké incohérente"));
                }
                s.pos += 4;
                let body = s
                    .data
                    .get(s.pos..s.pos + len as usize)
                    .ok_or(PngError::BadZlib("bloc stocké tronqué"))?;
                if out.len() + body.len() > limit {
                    return Err(PngError::BadZlib(
                        "plus de données que l'en-tête n'en annonce",
                    ));
                }
                out.extend_from_slice(body);
                s.pos += len as usize;
            }
            1 => {
                let mut l = [0u8; 288];
                l[..144].fill(8);
                l[144..256].fill(9);
                l[256..280].fill(7);
                l[280..].fill(8);
                let lit = Huffman::new(&l, true)?;
                let dist = Huffman::new(&[5u8; 30], true)?;
                codes(&mut s, &lit, &dist, &mut out, limit)?;
            }
            2 => {
                let nlen = s.bits(5)? as usize + 257;
                let ndist = s.bits(5)? as usize + 1;
                let ncode = s.bits(4)? as usize + 4;
                if nlen > 286 || ndist > 30 {
                    return Err(PngError::BadZlib("trop de codes dans un bloc dynamique"));
                }
                const ORDER: [usize; 19] = [
                    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
                ];
                let mut cl = [0u8; 19];
                for &i in ORDER.iter().take(ncode) {
                    cl[i] = s.bits(3)? as u8;
                }
                let lencode = Huffman::new(&cl, false)?;
                let mut lengths = vec![0u8; nlen + ndist];
                let mut i = 0;
                while i < nlen + ndist {
                    let sym = lencode.decode(&mut s)?;
                    if sym < 16 {
                        lengths[i] = sym as u8;
                        i += 1;
                        continue;
                    }
                    let (val, rep) = match sym {
                        16 => {
                            if i == 0 {
                                return Err(PngError::BadZlib(
                                    "répétition sans longueur précédente",
                                ));
                            }
                            (lengths[i - 1], 3 + s.bits(2)? as usize)
                        }
                        17 => (0, 3 + s.bits(3)? as usize),
                        _ => (0, 11 + s.bits(7)? as usize),
                    };
                    if i + rep > nlen + ndist {
                        return Err(PngError::BadZlib("trop de longueurs"));
                    }
                    lengths[i..i + rep].fill(val);
                    i += rep;
                }
                if lengths[256] == 0 {
                    return Err(PngError::BadZlib("pas de code de fin de bloc"));
                }
                let lit = Huffman::new(&lengths[..nlen], false)?;
                let dist = Huffman::new(&lengths[nlen..], false)?;
                codes(&mut s, &lit, &dist, &mut out, limit)?;
            }
            _ => return Err(PngError::BadZlib("type de bloc 3 (réservé)")),
        }
        if last == 1 {
            break;
        }
    }
    Ok((out, s.pos))
}

fn codes(
    s: &mut Bits<'_>,
    lit: &Huffman,
    dist: &Huffman,
    out: &mut Vec<u8>,
    limit: usize,
) -> Result<(), PngError> {
    loop {
        let sym = lit.decode(s)? as usize;
        if sym < 256 {
            if out.len() >= limit {
                return Err(PngError::BadZlib(
                    "plus de données que l'en-tête n'en annonce",
                ));
            }
            out.push(sym as u8);
        } else if sym == 256 {
            return Ok(());
        } else {
            let k = sym - 257;
            if k >= 29 {
                return Err(PngError::BadZlib("code de longueur invalide"));
            }
            let len = LBASE[k] as usize + s.bits(LEXT[k] as u32)? as usize;
            let d = dist.decode(s)? as usize;
            if d >= 30 {
                return Err(PngError::BadZlib("code de distance invalide"));
            }
            let back = DBASE[d] as usize + s.bits(DEXT[d] as u32)? as usize;
            if back > out.len() {
                return Err(PngError::BadZlib("distance avant le début"));
            }
            if out.len() + len > limit {
                return Err(PngError::BadZlib(
                    "plus de données que l'en-tête n'en annonce",
                ));
            }
            let start = out.len() - back;
            for i in 0..len {
                let b = out[start + i];
                out.push(b);
            }
        }
    }
}

/// Les filtres PNG (0 aucun, 1 Sub, 2 Up, 3 Average, 4 Paeth), ligne par ligne, octet par octet
/// (`bpp` = nombre de canaux en 8 bits).
fn unfilter(raw: &[u8], stride: usize, rows: usize, bpp: usize) -> Result<Vec<u8>, PngError> {
    let mut out = vec![0u8; stride * rows];
    for y in 0..rows {
        let f = raw[y * (stride + 1)];
        let src = &raw[y * (stride + 1) + 1..(y + 1) * (stride + 1)];
        let (done, rest) = out.split_at_mut(y * stride);
        let prev: &[u8] = if y > 0 {
            &done[(y - 1) * stride..]
        } else {
            &[]
        };
        let cur = &mut rest[..stride];
        for x in 0..stride {
            let a = if x >= bpp { cur[x - bpp] as i32 } else { 0 };
            let b = if y > 0 { prev[x] as i32 } else { 0 };
            let c = if y > 0 && x >= bpp {
                prev[x - bpp] as i32
            } else {
                0
            };
            let pred = match f {
                0 => 0,
                1 => a,
                2 => b,
                3 => (a + b) / 2,
                4 => {
                    let p = a + b - c;
                    let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
                    if pa <= pb && pa <= pc {
                        a
                    } else if pb <= pc {
                        b
                    } else {
                        c
                    }
                }
                other => return Err(PngError::BadFilter(other)),
            };
            cur[x] = src[x].wrapping_add(pred as u8);
        }
    }
    Ok(out)
}
