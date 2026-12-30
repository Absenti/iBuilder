//! Zero-allocation AArch64 instruction masks and LSE atomic encoder.
//!
//! Used on hot paths (`spin.rs`, `turbo.rs`) to avoid Capstone heap allocations
//! when inspecting millions of 32-bit instruction words.

/// Fast-path equivalent of `SPIN_STOP` mask matching.
#[inline]
pub fn is_spin_stop_fast(w: u32) -> bool {
    const MASKS: [(u32, u32); 12] = [
        (0xFC00_0000, 0x9400_0000),
        (0xFE00_0000, 0xD600_0000),
        (0xFF00_0000, 0xD400_0000),
        (0x3FC0_0000, 0x3900_0000),
        (0x3FC0_0000, 0x3D00_0000),
        (0x3FC0_0000, 0x3D80_0000),
        (0x3FE0_0000, 0x3800_0000),
        (0x3FE0_0C00, 0x3820_0800),
        (0x3FE0_0000, 0x3C00_0000),
        (0x3FE0_0000, 0x3C80_0000),
        (0x3A40_0000, 0x2800_0000),
        (0x3F20_0C00, 0x3820_0000),
    ];
    MASKS.iter().any(|&(m, v)| (w & m) == v)
}

/// Decodes `ldaxr` / `ldxr` (32-bit or 64-bit) into `(rt, rn, is_64, acquire)`.
#[inline]
pub fn decode_ldaxr(w: u32) -> Option<(u8, u8, bool, bool)> {
    // 0x885F_FC00 = ldaxr Wt, [Xn] ; 0xC85F_FC00 = ldaxr Xt, [Xn]
    // 0x885F_7C00 = ldxr  Wt, [Xn] ; 0xC85F_7C00 = ldxr  Xt, [Xn]
    if (w & 0xBFFF_7C00) != 0x885F_7C00 || (w & 0x001F_0000) != 0x001F_0000 {
        return None;
    }
    let is_64 = (w >> 30) & 1 == 1;
    let acq = (w >> 15) & 1 == 1;
    let rn = ((w >> 5) & 0x1F) as u8;
    let rt = (w & 0x1F) as u8;
    Some((rt, rn, is_64, acq))
}

/// Decodes `stlxr` / `stxr` (32-bit or 64-bit) into `(rs, rt, rn, is_64, release)`.
#[inline]
pub fn decode_stlxr(w: u32) -> Option<(u8, u8, u8, bool, bool)> {
    // 0x8800_FC00 = stlxr Ws, Wt, [Xn] ; 0xC800_FC00 = stlxr Ws, Xt, [Xn]
    if (w & 0xBFE0_7C00) != 0x8800_7C00 {
        return None;
    }
    let is_64 = (w >> 30) & 1 == 1;
    let rel = (w >> 15) & 1 == 1;
    let rs = ((w >> 16) & 0x1F) as u8;
    let rn = ((w >> 5) & 0x1F) as u8;
    let rt = (w & 0x1F) as u8;
    Some((rs, rt, rn, is_64, rel))
}

/// Encodes `ldaddal Rs, Rt, [Rn]` (ARMv8.1 LSE atomic add with acquire-release).
#[inline]
pub fn encode_ldaddal(rs: u8, rt: u8, rn: u8, is_64: bool) -> u32 {
    let size = if is_64 { 0b11u32 } else { 0b10u32 };
    (size << 30)
        | 0x38E0_0000
        | ((rs as u32 & 0x1F) << 16)
        | ((rn as u32 & 0x1F) << 5)
        | (rt as u32 & 0x1F)
}

/// Encodes `swpal Rs, Rt, [Rn]` (ARMv8.1 LSE atomic swap with acquire-release).
#[inline]
pub fn encode_swpal(rs: u8, rt: u8, rn: u8, is_64: bool) -> u32 {
    let size = if is_64 { 0b11u32 } else { 0b10u32 };
    (size << 30)
        | 0x38E0_8000
        | ((rs as u32 & 0x1F) << 16)
        | ((rn as u32 & 0x1F) << 5)
        | (rt as u32 & 0x1F)
}

/// Encodes `casal Rs, Rt, [Rn]` (ARMv8.1 LSE atomic compare-and-swap with acquire-release).
#[inline]
pub fn encode_casal(rs: u8, rt: u8, rn: u8, is_64: bool) -> u32 {
    let size = if is_64 { 0b11u32 } else { 0b10u32 };
    (size << 30)
        | 0x08E0_FC00
        | ((rs as u32 & 0x1F) << 16)
        | ((rn as u32 & 0x1F) << 5)
        | (rt as u32 & 0x1F)
}

/// Encodes `ldclral Rs, Rt, [Rn]` (ARMv8.1 LSE atomic bit clear with acquire-release).
#[inline]
pub fn encode_ldclral(rs: u8, rt: u8, rn: u8, is_64: bool) -> u32 {
    let size = if is_64 { 0b11u32 } else { 0b10u32 };
    (size << 30)
        | 0x38E0_1000
        | ((rs as u32 & 0x1F) << 16)
        | ((rn as u32 & 0x1F) << 5)
        | (rt as u32 & 0x1F)
}

/// Encodes `ldeoral Rs, Rt, [Rn]` (ARMv8.1 LSE atomic exclusive-OR with acquire-release).
#[inline]
pub fn encode_ldeoral(rs: u8, rt: u8, rn: u8, is_64: bool) -> u32 {
    let size = if is_64 { 0b11u32 } else { 0b10u32 };
    (size << 30)
        | 0x38E0_2000
        | ((rs as u32 & 0x1F) << 16)
        | ((rn as u32 & 0x1F) << 5)
        | (rt as u32 & 0x1F)
}

/// Encodes `ldsetal Rs, Rt, [Rn]` (ARMv8.1 LSE atomic bit set with acquire-release).
#[inline]
pub fn encode_ldsetal(rs: u8, rt: u8, rn: u8, is_64: bool) -> u32 {
    let size = if is_64 { 0b11u32 } else { 0b10u32 };
    (size << 30)
        | 0x38E0_3000
        | ((rs as u32 & 0x1F) << 16)
        | ((rn as u32 & 0x1F) << 5)
        | (rt as u32 & 0x1F)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cs;

    #[test]
    fn lse_encoders_match_capstone() {
        let ldaddal = encode_ldaddal(1, 0, 2, true);
        let ins = cs::decode(ldaddal, 0x1000).unwrap();
        assert_eq!(ins.mn(), "ldaddal");

        let swpal = encode_swpal(1, 0, 2, false);
        let ins = cs::decode(swpal, 0x1000).unwrap();
        assert_eq!(ins.mn(), "swpal");

        let casal = encode_casal(1, 0, 2, true);
        let ins = cs::decode(casal, 0x1000).unwrap();
        assert_eq!(ins.mn(), "casal");

        for is_64 in [false, true] {
            assert_eq!(
                cs::decode(encode_ldclral(1, 0, 2, is_64), 0x1000)
                    .unwrap()
                    .mn(),
                "ldclral"
            );
            assert_eq!(
                cs::decode(encode_ldeoral(1, 0, 2, is_64), 0x1000)
                    .unwrap()
                    .mn(),
                "ldeoral"
            );
            assert_eq!(
                cs::decode(encode_ldsetal(1, 0, 2, is_64), 0x1000)
                    .unwrap()
                    .mn(),
                "ldsetal"
            );
        }
    }
}
