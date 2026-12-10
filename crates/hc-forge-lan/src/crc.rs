//! CRC-32 (IEEE 802.3, reflected polynomial `0xEDB88320`): the same sum as `zlib.crc32`, so the
//! frame check can be reproduced by any other implementation. Compile-time table, no dependency,
//! no global state, no `unsafe`.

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

/// Incremental CRC-32 update (`crc32(a || b) == crc32_update(crc32(a), b)`).
pub fn crc32_update(crc: u32, data: &[u8]) -> u32 {
    let mut c = crc ^ 0xFFFF_FFFF;
    for &b in data {
        c = TABLE[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
    }
    c ^ 0xFFFF_FFFF
}

/// `zlib.crc32(data)`.
pub fn crc32(data: &[u8]) -> u32 {
    crc32_update(0, data)
}

#[cfg(test)]
mod tests {
    use super::{crc32, crc32_update};

    #[test]
    fn matches_the_zlib_vector() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
        assert_eq!(
            crc32(b"The quick brown fox jumps over the lazy dog"),
            0x414F_A339
        );
    }

    #[test]
    fn incremental_update_matches_whole_buffer() {
        let full = b"The quick brown fox jumps over the lazy dog";
        let split = crc32_update(crc32(&full[..10]), &full[10..]);
        assert_eq!(split, crc32(full));
    }
}
