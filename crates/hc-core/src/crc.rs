//! CRC-32 (IEEE 802.3, polynôme réfléchi 0xEDB88320): la même somme que `zlib.crc32`, donc la même
//! que celle du chaîne Python et des outils de diagnostic. Table de 256 entrées calculée à la
//! compilation: aucune dépendance, aucun état global, aucun `unsafe`.

const TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut bit = 0;
        while bit < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            bit += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

/// `zlib.crc32(data)` sur 32 bits.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc = TABLE[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

/// La mise à jour incrémentale, pour les blobs lus par morceaux (`crc32_begin`, puis
/// `crc32_update`, puis `crc32_end`).
pub fn crc32_begin() -> u32 {
    0xFFFF_FFFF
}

pub fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc = TABLE[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc
}

pub fn crc32_end(crc: u32) -> u32 {
    crc ^ 0xFFFF_FFFF
}

#[cfg(test)]
mod tests {
    use super::*;

    /// La valeur de référence de la norme (`cksum`/zlib) pour "123456789".
    #[test]
    fn reference_vector() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32(b"a"), 0xE8B7_BE43);
    }

    #[test]
    fn incremental_matches_whole() {
        let data = b"preparation shaders: 0xdead10cc\0\xff";
        let mut crc = crc32_begin();
        for chunk in data.chunks(3) {
            crc = crc32_update(crc, chunk);
        }
        assert_eq!(crc32_end(crc), crc32(data));
    }
}
