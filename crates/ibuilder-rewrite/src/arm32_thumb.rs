//! Pure-Rust port of `dm/tools/arm32_thumb.py` for iOS and macOS (no Python Capstone, no `clang`).
//!
//! Follows ARM `BLX <imm>` calls into Thumb functions that save `LR`, decodes reachable Thumb-1
//! (16-bit) and Thumb-2 (32-bit) instructions (including `IT` blocks, `CBZ`/`CBNZ`, `TBB`/`TBH`,
//! `LDRD`/`STRD`, `ORN`, and VFP/NEON), and emits the exact 16-byte `(pc, kind, arg, word)` records
//! consumed by `arm32_xlate.c`'s `translate_thumb()`.

use std::collections::{BTreeMap, BTreeSet};

/// A single 16-byte record consumed by `arm32_xlate.c`'s `translate_thumb`.
pub type ThumbRecord = [u32; 4];

const ARM_NOP: u32 = 0xE320_F000;

/// Find ARM `BLX <imm>` targets that land on a Thumb function prologue saving `LR`
/// (`PUSH {..., lr}` = `xx B5`, or `PUSH.W {..., lr}` = `2D E9 xx [40..7F|C0..FF]`).
pub fn find_roots(text: &[u8]) -> Vec<usize> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at + 4 <= text.len() {
        let b3 = text[at + 3];
        if b3 == 0xFA || b3 == 0xFB {
            let w = u32::from_le_bytes([text[at], text[at + 1], text[at + 2], b3]);
            let imm24 = (w & 0x00FF_FFFF) as i64;
            let sign = ((w & 0x0080_0000) as i64) << 3;
            let h = ((w >> 23) & 2) as i64;
            let target = (at as i64) + 8 + (imm24 << 2) + h - sign;
            if target >= 0 && (target as usize) + 4 <= text.len() {
                let t = target as usize;
                let is_push16_lr = text[t + 1] == 0xB5;
                let is_push32_lr =
                    text[t] == 0x2D && text[t + 1] == 0xE9 && (text[t + 3] & 0x40) != 0;
                if is_push16_lr || is_push32_lr {
                    out.push(t);
                }
            }
        }
        at += 4;
    }
    out
}

/// Encode an ARM32 modified 12-bit immediate `(rot4 << 8) | imm8`, or `None` if unencodable.
fn encode_arm_imm(val: u32) -> Option<u32> {
    for rot in 0..16u32 {
        let v = val.rotate_left(rot * 2);
        if v <= 0xFF {
            return Some((rot << 8) | v);
        }
    }
    None
}

/// The ARM `(opcode, modified immediate)` of a data-processing instruction with immediate `val`. Thumb-2 encodes replicated patterns
/// (`0xffffffff`, `0x00ff00ff`) that ARM has no immediate for: as the assembler of `arm32_thumb.py` does, the complementary opcode then
/// takes the inverted or negated value (`mov r3, #-1` = `mvn r3, #0`).
fn encode_dp_imm(op: u32, val: u32) -> Option<(u32, u32)> {
    if let Some(imm) = encode_arm_imm(val) {
        return Some((op, imm));
    }
    let (alt, v) = match op {
        0b1101 => (0b1111, !val), // MOV <-> MVN
        0b1111 => (0b1101, !val),
        0b0000 => (0b1110, !val), // AND <-> BIC
        0b1110 => (0b0000, !val),
        0b0101 => (0b0110, !val), // ADC <-> SBC
        0b0110 => (0b0101, !val),
        0b0100 => (0b0010, val.wrapping_neg()), // ADD <-> SUB
        0b0010 => (0b0100, val.wrapping_neg()),
        0b1010 => (0b1011, val.wrapping_neg()), // CMP <-> CMN
        0b1011 => (0b1010, val.wrapping_neg()),
        _ => return None,
    };
    encode_arm_imm(v).map(|imm| (alt, imm))
}

/// `imm << 2` (an 8-bit `imm`) as the ARM modified immediate the assembler picks: the smallest rotation.
fn scaled_arm_imm(imm: u32) -> u32 {
    encode_arm_imm(imm << 2).unwrap_or((15 << 8) | imm)
}

/// Thumb-2 modified immediate expansion (`ThumbExpandImm`).
fn thumb_expand_imm(i: u32, imm3: u32, imm8: u32) -> u32 {
    let imm12 = (i << 11) | (imm3 << 8) | imm8;
    if (imm12 >> 10) == 0 {
        match (imm12 >> 8) & 3 {
            0 => imm8,
            1 => (imm8 << 16) | imm8,
            2 => (imm8 << 24) | (imm8 << 8),
            _ => (imm8 << 24) | (imm8 << 16) | (imm8 << 8) | imm8,
        }
    } else {
        let unrot = 0x80 | (imm8 & 0x7F);
        unrot.rotate_right((imm12 >> 7) & 0x1F)
    }
}

fn sign_extend(val: u32, bits: u32) -> i32 {
    let shift = 32 - bits;
    ((val << shift) as i32) >> shift
}

/// ARM `UDF #imm16` (always unconditional).
fn arm_udf(imm16: u32) -> u32 {
    0xE7F0_00F0 | ((imm16 & 0xFFF0) << 4) | (imm16 & 0xF)
}

/// A Thumb NEON / VFP word as the ARM word the translator reads. NEON data processing is `111U 1111 ...` in Thumb and `1111 001U ...`
/// in ARM, NEON element and structure loads and stores `1111 1001 ...0` and `1111 0100 ...0`; the low 24 bits are the same. VFP and
/// the coprocessor forms (`EC..EE`) take the condition, the ARMv8 unconditional VFP forms (`FC..FE`) are the same word.
fn thumb_simd_to_arm(full: u32, cond: u32) -> u32 {
    match full >> 24 {
        0xEF => 0xF200_0000 | (full & 0x00FF_FFFF),
        0xFF => 0xF300_0000 | (full & 0x00FF_FFFF),
        0xF9 => 0xF400_0000 | (full & 0x00FF_FFFF),
        0xFC..=0xFE => full,
        _ => (cond << 28) | (full & 0x0FFF_FFFF),
    }
}

/// `ldrh/ldrsh/ldrsb rt, [rn, #+-imm12]` with an offset ARM's 8-bit extra load immediate cannot hold: `add/sub rt, rn, #(imm12 & 0xf00)`,
/// then the load from `[rt, #+-(imm12 & 0xff)]` (rt is overwritten by the load, so it is free to hold the address). `rn_is_pc` marks the
/// first record PC-relative (Thumb literal: `Align(PC, 4)`).
#[allow(clippy::too_many_arguments)]
fn split_extra_load(
    pc: usize,
    cond: u32,
    u: u32,
    rn: u32,
    rt: u32,
    imm12: u32,
    s_bit: u32,
    h_bit: u32,
) -> Result<Decoded, String> {
    let pc_rel = u32::from(rn == 15);
    if imm12 <= 0xFF {
        let w = arm_extra_ls_imm(cond, 1, u, 0, 1, rn, rt, imm12, s_bit, h_bit);
        return Ok(Decoded::single(4, [pc as u32, 0, pc_rel, w]));
    }
    if rt == 15 {
        return Err(format!("unsupported Thumb32 load to pc at {pc:#x}"));
    }
    let hi = encode_arm_imm(imm12 & 0xF00).expect("0x100..0xf00 is an ARM immediate");
    let add = arm_dp_imm(cond, if u == 1 { 0b0100 } else { 0b0010 }, 0, rn, rt, hi);
    let load = arm_extra_ls_imm(cond, 1, u, 0, 1, rt, rt, imm12 & 0xFF, s_bit, h_bit);
    let mut d = Decoded::single(4, [pc as u32, 0, pc_rel, add]);
    d.records.push([pc as u32, 0, 0, load]);
    Ok(d)
}

fn arm_dp_imm(cond: u32, op: u32, s: u32, rn: u32, rd: u32, imm12: u32) -> u32 {
    (cond << 28) | (1 << 25) | (op << 21) | (s << 20) | (rn << 16) | (rd << 12) | (imm12 & 0xFFF)
}

#[allow(clippy::too_many_arguments)]
fn arm_dp_reg(cond: u32, op: u32, s: u32, rn: u32, rd: u32, rm: u32, stype: u32, simm: u32) -> u32 {
    (cond << 28)
        | (op << 21)
        | (s << 20)
        | (rn << 16)
        | (rd << 12)
        | ((simm & 0x1F) << 7)
        | ((stype & 3) << 5)
        | (rm & 0xF)
}

#[allow(clippy::too_many_arguments)]
fn arm_dp_reg_shift(
    cond: u32,
    op: u32,
    s: u32,
    rn: u32,
    rd: u32,
    rm: u32,
    stype: u32,
    rs: u32,
) -> u32 {
    (cond << 28)
        | (op << 21)
        | (s << 20)
        | (rn << 16)
        | (rd << 12)
        | ((rs & 0xF) << 8)
        | ((stype & 3) << 5)
        | (1 << 4)
        | (rm & 0xF)
}

#[allow(clippy::too_many_arguments)]
fn arm_ldr_str_imm(
    cond: u32,
    p: u32,
    u: u32,
    b: u32,
    w: u32,
    l: u32,
    rn: u32,
    rt: u32,
    imm12: u32,
) -> u32 {
    (cond << 28)
        | (1 << 26)
        | (p << 24)
        | (u << 23)
        | (b << 22)
        | (w << 21)
        | (l << 20)
        | (rn << 16)
        | (rt << 12)
        | (imm12 & 0xFFF)
}

#[allow(clippy::too_many_arguments)]
fn arm_ldr_str_reg(
    cond: u32,
    p: u32,
    u: u32,
    b: u32,
    w: u32,
    l: u32,
    rn: u32,
    rt: u32,
    rm: u32,
    stype: u32,
    simm: u32,
) -> u32 {
    (cond << 28)
        | (0b011 << 25)
        | (p << 24)
        | (u << 23)
        | (b << 22)
        | (w << 21)
        | (l << 20)
        | (rn << 16)
        | (rt << 12)
        | ((simm & 0x1F) << 7)
        | ((stype & 3) << 5)
        | (rm & 0xF)
}

#[allow(clippy::too_many_arguments)]
fn arm_extra_ls_imm(
    cond: u32,
    p: u32,
    u: u32,
    w: u32,
    l: u32,
    rn: u32,
    rt: u32,
    imm8: u32,
    s_bit: u32,
    h_bit: u32,
) -> u32 {
    (cond << 28)
        | (p << 24)
        | (u << 23)
        | (1 << 22)
        | (w << 21)
        | (l << 20)
        | (rn << 16)
        | (rt << 12)
        | (((imm8 >> 4) & 0xF) << 8)
        | (1 << 7)
        | (s_bit << 6)
        | (h_bit << 5)
        | (1 << 4)
        | (imm8 & 0xF)
}

#[allow(clippy::too_many_arguments)]
fn arm_extra_ls_reg(
    cond: u32,
    p: u32,
    u: u32,
    w: u32,
    l: u32,
    rn: u32,
    rt: u32,
    rm: u32,
    s_bit: u32,
    h_bit: u32,
) -> u32 {
    (cond << 28)
        | (p << 24)
        | (u << 23)
        | (w << 21)
        | (l << 20)
        | (rn << 16)
        | (rt << 12)
        | (1 << 7)
        | (s_bit << 6)
        | (h_bit << 5)
        | (1 << 4)
        | (rm & 0xF)
}

fn arm_movw(cond: u32, rd: u32, imm16: u32) -> u32 {
    (cond << 28)
        | 0x0300_0000
        | (((imm16 >> 12) & 0xF) << 16)
        | ((rd & 0xF) << 12)
        | (imm16 & 0xFFF)
}

fn arm_movt(cond: u32, rd: u32, imm16: u32) -> u32 {
    (cond << 28)
        | 0x0340_0000
        | (((imm16 >> 12) & 0xF) << 16)
        | ((rd & 0xF) << 12)
        | (imm16 & 0xFFF)
}

struct Decoded {
    width: u8,
    records: Vec<ThumbRecord>,
    targets: Vec<usize>,
    is_uncond_term: bool,
    /// `ldr.w pc` and `add pc, rm` outside an `IT` block: nothing falls through, but what follows is read all the same (a table of branches, or
    /// code that only an address reaches, can be there)
    jumps_away: bool,
    is_tbb_tbh: Option<(u8, u8, bool)>, // (base, idx, is_tbh)
    addw_pc: Option<(u8, u32)>,
    cmp_imm: Option<(u8, u32)>,
    sets_it: Option<(u8, u8)>, // (cond, mask)
}

impl Decoded {
    fn call(width: u8, cond: u32, rec: ThumbRecord) -> Self {
        let mut d = Self::single(width, rec);
        d.skip_unless(cond);
        d
    }

    /// For a record with no condition of its own (a call, a table branch, a trap, a NEON word): inside an `IT` block (`it ne; blxne r3`) it is
    /// preceded, at the same pc, by a branch on the opposite condition to the next instruction, so that it is skipped when its condition is false.
    fn skip_unless(&mut self, cond: u32) {
        if cond != 14 {
            let pc = self.records[0][0];
            let next = (pc + u32::from(self.width)) | 1;
            self.records.insert(0, [pc, 1, cond ^ 1, next]);
        }
    }

    /// Whether every branch of these records lands in a text of `len` bytes, as the translator requires
    fn branches_inside(&self, len: usize) -> bool {
        self.records
            .iter()
            .all(|r| !matches!(r[1], 1 | 2 | 4) || (r[3] as usize) < len)
    }

    /// Where the branches of these records go, each of which the translator looks up
    fn branches(&self) -> impl Iterator<Item = usize> {
        self.records
            .iter()
            .filter(|r| matches!(r[1], 1 | 2 | 4))
            .map(|r| r[3] as usize & !1)
    }

    fn single(width: u8, rec: ThumbRecord) -> Self {
        Self {
            width,
            records: vec![rec],
            targets: Vec::new(),
            is_uncond_term: false,
            jumps_away: false,
            is_tbb_tbh: None,
            addw_pc: None,
            cmp_imm: None,
            sets_it: None,
        }
    }
}

fn decode_thumb16(pc: usize, hw: u16, cond: u32, in_it: bool) -> Result<Decoded, String> {
    let u = hw as u32;
    let s = u32::from(!in_it);
    let top5 = u >> 11;
    let top6 = u >> 10;

    // 000xx: Shift (imm), add, sub, mov, cmp
    if top5 <= 0b00010 {
        // LSL/LSR/ASR imm
        let stype = (u >> 11) & 3;
        let imm5 = (u >> 6) & 0x1F;
        let rm = (u >> 3) & 7;
        let rd = u & 7;
        let w = if stype == 0 && imm5 == 0 {
            arm_dp_reg(cond, 0b1101, s, 0, rd, rm, 0, 0)
        } else {
            arm_dp_reg(cond, 0b1101, s, 0, rd, rm, stype, imm5)
        };
        return Ok(Decoded::single(2, [pc as u32, 0, 0, w]));
    }
    if top5 == 0b00011 {
        let op = (u >> 9) & 3;
        let rm_imm3 = (u >> 6) & 7;
        let rn = (u >> 3) & 7;
        let rd = u & 7;
        let w = match op {
            0 => arm_dp_reg(cond, 0b0100, s, rn, rd, rm_imm3, 0, 0), // ADD reg
            1 => arm_dp_reg(cond, 0b0010, s, rn, rd, rm_imm3, 0, 0), // SUB reg
            2 => arm_dp_imm(cond, 0b0100, s, rn, rd, rm_imm3),       // ADD imm3
            _ => arm_dp_imm(cond, 0b0010, s, rn, rd, rm_imm3),       // SUB imm3
        };
        return Ok(Decoded::single(2, [pc as u32, 0, 0, w]));
    }
    if top5 <= 0b00111 {
        let op = (u >> 11) & 3;
        let rd = (u >> 8) & 7;
        let imm8 = u & 0xFF;
        let mut d = match op {
            0 => Decoded::single(
                2,
                [pc as u32, 0, 0, arm_dp_imm(cond, 0b1101, s, 0, rd, imm8)],
            ), // MOV
            1 => Decoded::single(
                2,
                [pc as u32, 0, 0, arm_dp_imm(cond, 0b1010, 1, rd, 0, imm8)],
            ), // CMP
            2 => Decoded::single(
                2,
                [pc as u32, 0, 0, arm_dp_imm(cond, 0b0100, s, rd, rd, imm8)],
            ), // ADD
            _ => Decoded::single(
                2,
                [pc as u32, 0, 0, arm_dp_imm(cond, 0b0010, s, rd, rd, imm8)],
            ), // SUB
        };
        if op == 1 {
            d.cmp_imm = Some((rd as u8, imm8));
        }
        return Ok(d);
    }

    // 010000: Data-processing (register)
    if top6 == 0b010000 {
        let op = (u >> 6) & 0xF;
        let rm = (u >> 3) & 7;
        let rd = u & 7;
        let w = match op {
            0x0 => arm_dp_reg(cond, 0b0000, s, rd, rd, rm, 0, 0), // AND
            0x1 => arm_dp_reg(cond, 0b0001, s, rd, rd, rm, 0, 0), // EOR
            0x2 => arm_dp_reg_shift(cond, 0b1101, s, 0, rd, rd, 0, rm), // LSL
            0x3 => arm_dp_reg_shift(cond, 0b1101, s, 0, rd, rd, 1, rm), // LSR
            0x4 => arm_dp_reg_shift(cond, 0b1101, s, 0, rd, rd, 2, rm), // ASR
            0x5 => arm_dp_reg(cond, 0b0101, s, rd, rd, rm, 0, 0), // ADC
            0x6 => arm_dp_reg(cond, 0b0110, s, rd, rd, rm, 0, 0), // SBC
            0x7 => arm_dp_reg_shift(cond, 0b1101, s, 0, rd, rd, 3, rm), // ROR
            0x8 => arm_dp_reg(cond, 0b1000, 1, rd, 0, rm, 0, 0),  // TST
            0x9 => arm_dp_imm(cond, 0b0011, s, rm, rd, 0),        // RSB #0 (NEG)
            0xA => arm_dp_reg(cond, 0b1010, 1, rd, 0, rm, 0, 0),  // CMP
            0xB => arm_dp_reg(cond, 0b1011, 1, rd, 0, rm, 0, 0),  // CMN
            0xC => arm_dp_reg(cond, 0b1100, s, rd, rd, rm, 0, 0), // ORR
            0xD => (cond << 28) | (s << 20) | (rd << 16) | (rd << 8) | 0x90 | rm, // MUL
            0xE => arm_dp_reg(cond, 0b1110, s, rd, rd, rm, 0, 0), // BIC
            _ => arm_dp_reg(cond, 0b1111, s, 0, rd, rm, 0, 0),    // MVN
        };
        return Ok(Decoded::single(2, [pc as u32, 0, 0, w]));
    }

    // 010001: Special data instructions and branch/exchange
    if top6 == 0b010001 {
        let op = (u >> 8) & 3;
        let dn = (u >> 7) & 1;
        let rm = (u >> 3) & 0xF;
        let rdn = (dn << 3) | (u & 7);
        match op {
            0 => {
                // ADD high regs
                // PC read as a register is PC+4 as it is: only literal accesses (LDR, ADR) align it down
                let w = arm_dp_reg(cond, 0b0100, 0, rdn, rdn, rm, 0, 0);
                let mut d = Decoded::single(2, [pc as u32, 0, 0, w]);
                d.jumps_away = rdn == 15 && !in_it;
                return Ok(d);
            }
            1 => {
                // CMP high regs
                let w = arm_dp_reg(cond, 0b1010, 1, rdn, 0, rm, 0, 0);
                return Ok(Decoded::single(2, [pc as u32, 0, 0, w]));
            }
            2 => {
                // MOV high regs
                let w = arm_dp_reg(cond, 0b1101, 0, 0, rdn, rm, 0, 0);
                let mut d = Decoded::single(2, [pc as u32, 0, 0, w]);
                if rdn == 15 && !in_it {
                    d.is_uncond_term = true;
                }
                return Ok(d);
            }
            _ => {
                if dn == 0 {
                    // BX Rm
                    let w = (cond << 28) | 0x012F_FF10 | rm;
                    let mut d = Decoded::single(2, [pc as u32, 0, 0, w]);
                    if !in_it {
                        d.is_uncond_term = true;
                    }
                    return Ok(d);
                } else {
                    // BLX Rm -> kind 3
                    return Ok(Decoded::call(2, cond, [pc as u32, 3, 2, rm]));
                }
            }
        }
    }

    // 01001: LDR (literal)
    if top5 == 0b01001 {
        let rt = (u >> 8) & 7;
        let imm8 = (u & 0xFF) << 2;
        let w = arm_ldr_str_imm(cond, 1, 1, 0, 0, 1, 15, rt, imm8);
        return Ok(Decoded::single(2, [pc as u32, 0, 1, w]));
    }

    // 0101: Load/store register offset
    if (u >> 12) == 0b0101 {
        let op = (u >> 9) & 7;
        let rm = (u >> 6) & 7;
        let rn = (u >> 3) & 7;
        let rt = u & 7;
        let w = match op {
            0 => arm_ldr_str_reg(cond, 1, 1, 0, 0, 0, rn, rt, rm, 0, 0), // STR
            1 => arm_extra_ls_reg(cond, 1, 1, 0, 0, rn, rt, rm, 0, 1),   // STRH
            2 => arm_ldr_str_reg(cond, 1, 1, 1, 0, 0, rn, rt, rm, 0, 0), // STRB
            3 => arm_extra_ls_reg(cond, 1, 1, 0, 1, rn, rt, rm, 1, 0),   // LDRSB
            4 => arm_ldr_str_reg(cond, 1, 1, 0, 0, 1, rn, rt, rm, 0, 0), // LDR
            5 => arm_extra_ls_reg(cond, 1, 1, 0, 1, rn, rt, rm, 0, 1),   // LDRH
            6 => arm_ldr_str_reg(cond, 1, 1, 1, 0, 1, rn, rt, rm, 0, 0), // LDRB
            _ => arm_extra_ls_reg(cond, 1, 1, 0, 1, rn, rt, rm, 1, 1),   // LDRSH
        };
        return Ok(Decoded::single(2, [pc as u32, 0, 0, w]));
    }

    // 0110/0111/1000: Load/store word/byte/halfword imm
    if (u >> 13) == 0b011 {
        let b = (u >> 12) & 1;
        let l = (u >> 11) & 1;
        let imm5 = (u >> 6) & 0x1F;
        let rn = (u >> 3) & 7;
        let rt = u & 7;
        let off = if b == 1 { imm5 } else { imm5 << 2 };
        let w = arm_ldr_str_imm(cond, 1, 1, b, 0, l, rn, rt, off);
        return Ok(Decoded::single(2, [pc as u32, 0, 0, w]));
    }
    if (u >> 12) == 0b1000 {
        let l = (u >> 11) & 1;
        let imm5 = ((u >> 6) & 0x1F) << 1;
        let rn = (u >> 3) & 7;
        let rt = u & 7;
        let w = arm_extra_ls_imm(cond, 1, 1, 0, l, rn, rt, imm5, 0, 1);
        return Ok(Decoded::single(2, [pc as u32, 0, 0, w]));
    }

    // 1001: Load/store SP-relative
    if (u >> 12) == 0b1001 {
        let l = (u >> 11) & 1;
        let rt = (u >> 8) & 7;
        let imm8 = (u & 0xFF) << 2;
        let w = arm_ldr_str_imm(cond, 1, 1, 0, 0, l, 13, rt, imm8);
        return Ok(Decoded::single(2, [pc as u32, 0, 0, w]));
    }

    // 1010: ADR (PC-relative) / ADD SP+imm
    if (u >> 12) == 0b1010 {
        let sp_bit = (u >> 11) & 1;
        let rd = (u >> 8) & 7;
        let imm8 = u & 0xFF;
        let arm_imm = scaled_arm_imm(imm8);
        let rn = if sp_bit == 1 { 13 } else { 15 };
        let pc_rel = u32::from(sp_bit == 0);
        let w = arm_dp_imm(cond, 0b0100, 0, rn, rd, arm_imm);
        return Ok(Decoded::single(2, [pc as u32, 0, pc_rel, w]));
    }

    // 1011: Miscellaneous 16-bit instructions
    if (u >> 12) == 0b1011 {
        // ADD/SUB SP, #imm7
        if (u & 0xFF00) == 0xB000 {
            let sub = (u >> 7) & 1;
            let imm7 = u & 0x7F;
            let arm_imm = scaled_arm_imm(imm7);
            let op = if sub == 1 { 0b0010 } else { 0b0100 };
            let w = arm_dp_imm(cond, op, 0, 13, 13, arm_imm);
            return Ok(Decoded::single(2, [pc as u32, 0, 0, w]));
        }
        // CBZ / CBNZ
        if (u & 0xF500) == 0xB100 {
            let nz = (u >> 11) & 1;
            let i = (u >> 9) & 1;
            let imm5 = (u >> 3) & 0x1F;
            let rn = u & 7;
            let target = pc + 4 + (((i << 6) | (imm5 << 1)) as usize);
            let mut d = Decoded::single(2, [pc as u32, 4, rn | (nz << 4), (target as u32) | 1]);
            d.targets.push(target);
            return Ok(d);
        }
        // SXTH/SXTB/UXTH/UXTB
        if (u & 0xFF00) == 0xB200 {
            let op = (u >> 6) & 3;
            let rm = (u >> 3) & 7;
            let rd = u & 7;
            let base = match op {
                0 => 0x06BF_0070, // SXTH
                1 => 0x06AF_0070, // SXTB
                2 => 0x06FF_0070, // UXTH
                _ => 0x06EF_0070, // UXTB
            };
            let w = (cond << 28) | base | (rd << 12) | rm;
            return Ok(Decoded::single(2, [pc as u32, 0, 0, w]));
        }
        // PUSH / POP
        if (u & 0xFE00) == 0xB400 {
            let lr = (u >> 8) & 1;
            let rlist = (u & 0xFF) | (lr << 14);
            let w = (cond << 28) | 0x092D_0000 | rlist; // STMDB sp!, rlist
            return Ok(Decoded::single(2, [pc as u32, 0, 0, w]));
        }
        if (u & 0xFE00) == 0xBC00 {
            let p_bit = (u >> 8) & 1;
            let rlist = (u & 0xFF) | (p_bit << 15);
            let w = (cond << 28) | 0x08BD_0000 | rlist; // LDMIA sp!, rlist
            let mut d = Decoded::single(2, [pc as u32, 0, 0, w]);
            if p_bit == 1 && !in_it {
                d.is_uncond_term = true;
            }
            return Ok(d);
        }
        // REV / REV16 / REVSH
        if (u & 0xFF00) == 0xBA00 {
            let op = (u >> 6) & 3;
            let rm = (u >> 3) & 7;
            let rd = u & 7;
            let base = match op {
                0 => 0x06BF_0F30, // REV
                1 => 0x06BF_0FB0, // REV16
                3 => 0x06FF_0FB0, // REVSH
                _ => return Err(format!("unsupported Thumb16 misc {u:#06x} at {pc:#x}")),
            };
            let w = (cond << 28) | base | (rd << 12) | rm;
            return Ok(Decoded::single(2, [pc as u32, 0, 0, w]));
        }
        // IT / Hints (NOP, YIELD, WFE, WFI, SEV)
        if (u & 0xFF00) == 0xBF00 {
            let mask = (u & 0xF) as u8;
            let firstcond = ((u >> 4) & 0xF) as u8;
            let mut d = Decoded::single(2, [pc as u32, 0, 0, ARM_NOP]);
            if mask != 0 {
                d.sets_it = Some((firstcond, mask));
            }
            return Ok(d);
        }
        return Err(format!("unsupported Thumb16 misc {u:#06x} at {pc:#x}"));
    }

    // 1100: STMIA / LDMIA
    if (u >> 12) == 0b1100 {
        let l = (u >> 11) & 1;
        let rn = (u >> 8) & 7;
        let rlist = u & 0xFF;
        // LDMIA writes back iff Rn not in rlist; STMIA always writes back
        let wb = if l == 0 || (rlist & (1 << rn)) == 0 {
            1
        } else {
            0
        };
        let w =
            (cond << 28) | (0b100 << 25) | (1 << 23) | (wb << 21) | (l << 20) | (rn << 16) | rlist;
        return Ok(Decoded::single(2, [pc as u32, 0, 0, w]));
    }

    // 1101: Conditional branch (except 1110 UDF, 1111 SVC)
    if (u >> 12) == 0b1101 {
        let bcond = (u >> 8) & 0xF;
        if bcond < 14 {
            let imm = sign_extend((u & 0xFF) << 1, 9);
            let target = (pc as i64 + 4 + imm as i64) as usize;
            let mut d = Decoded::single(2, [pc as u32, 1, bcond, (target as u32) | 1]);
            d.targets.push(target);
            return Ok(d);
        }
        if bcond == 15 {
            let w = (cond << 28) | 0x0F00_0000 | (u & 0xFF);
            return Ok(Decoded::single(2, [pc as u32, 0, 0, w]));
        }
        // UDF #imm8 (`__builtin_trap`): the ARM UDF, which the translator leaves to its fallback, so the guest still traps there
        let mut d = Decoded::single(2, [pc as u32, 0, 0, arm_udf(u & 0xFF)]);
        d.skip_unless(cond);
        d.is_uncond_term = !in_it;
        return Ok(d);
    }

    // 11100: Unconditional branch B
    if top5 == 0b11100 {
        let imm = sign_extend((u & 0x7FF) << 1, 12);
        let target = (pc as i64 + 4 + imm as i64) as usize;
        let mut d = Decoded::single(2, [pc as u32, 1, cond, (target as u32) | 1]);
        d.targets.push(target);
        if !in_it {
            d.is_uncond_term = true;
        }
        return Ok(d);
    }

    Err(format!("unsupported Thumb16 {u:#06x} at {pc:#x}"))
}

/// A Thumb-2 single load or store: a load of the PC (`ldr.w pc`, in all its forms) jumps away
fn load_single(rec: ThumbRecord, l: u32, rt: u32, in_it: bool) -> Decoded {
    let mut d = Decoded::single(4, rec);
    d.jumps_away = l == 1 && rt == 15 && !in_it;
    d
}

fn decode_thumb32(
    pc: usize,
    hw1: u16,
    hw2: u16,
    cond: u32,
    in_it: bool,
) -> Result<Decoded, String> {
    let h1 = hw1 as u32;
    let h2 = hw2 as u32;
    let op1 = (h1 >> 11) & 3;
    let op2 = (h1 >> 4) & 0x7F;
    let op = (h2 >> 15) & 1;

    // VFP / NEON / Coprocessor (op1 == 0b11 or op1 == 0b01 with op2 >= 0x40, i.e. hw1 in 0xEC00..0xEFFF or 0xFC00..0xFFFF)
    // and NEON element / structure loads and stores (hw1 = 1111 1001 xxx0), which would otherwise reach the load/store decoder
    if (h1 & 0xEC00) == 0xEC00 || (h1 & 0xFF10) == 0xF900 {
        let full = (h1 << 16) | h2;
        let w = thumb_simd_to_arm(full, cond);
        let pc_rel = u32::from(((full >> 16) & 0xF) == 15 && (full & 0x0E00_0000) == 0x0C00_0000);
        let rec = [pc as u32, 0, pc_rel, w];
        // ARM NEON has no condition: inside an IT block it is skipped by a branch on the opposite condition, as a call is
        let neon = (w >> 25) == 0b111_1001 || (w >> 24) == 0xF4;
        return Ok(if neon {
            Decoded::call(4, cond, rec)
        } else {
            Decoded::single(4, rec)
        });
    }

    // UDF.W #imm16: 1111 0111 1111 imm4 | 1010 imm12
    if (h1 & 0xFFF0) == 0xF7F0 && (h2 & 0xF000) == 0xA000 {
        let mut d = Decoded::single(
            4,
            [pc as u32, 0, 0, arm_udf(((h1 & 0xF) << 12) | (h2 & 0xFFF))],
        );
        d.skip_unless(cond);
        d.is_uncond_term = !in_it;
        return Ok(d);
    }

    // op1 == 0b01: Load/store multiple, load/store dual/exclusive/table branch, data-processing (shifted reg)
    if op1 == 0b01 {
        // Load/store multiple (STM/LDM/PUSH.W/POP.W)
        if (op2 & 0x64) == 0x00 {
            let opc = (h1 >> 7) & 3;
            let w_bit = (h1 >> 5) & 1;
            let l_bit = (h1 >> 4) & 1;
            let rn = h1 & 0xF;
            let rlist = h2;
            let (p, u) = match opc {
                1 => (0, 1), // IA
                2 => (1, 0), // DB
                _ => {
                    return Err(format!(
                        "unsupported Thumb32 LDM/STM {h1:#06x} {h2:#06x} at {pc:#x}"
                    ));
                }
            };
            let w = (cond << 28)
                | (0b100 << 25)
                | (p << 24)
                | (u << 23)
                | (w_bit << 21)
                | (l_bit << 20)
                | (rn << 16)
                | rlist;
            let mut d = Decoded::single(4, [pc as u32, 0, 0, w]);
            if l_bit == 1 && (rlist & (1 << 15)) != 0 && !in_it {
                d.is_uncond_term = true;
            }
            return Ok(d);
        }

        // TBB / TBH: 1110 1000 1101 Rn | 1111 0000 000 H Rm
        if (h1 & 0xFFF0) == 0xE8D0 && (h2 & 0xFFE0) == 0xF000 {
            let rn = (h1 & 0xF) as u8;
            let is_tbh = ((h2 >> 4) & 1) != 0;
            let rm = (h2 & 0xF) as u8;
            let mut d = Decoded::single(
                4,
                [
                    pc as u32,
                    5,
                    rn as u32,
                    (rm as u32) | (u32::from(is_tbh) << 4),
                ],
            );
            // as the last instruction of an `IT` block it goes on to the next one when its condition is false. With the PC as its base the next
            // bytes are its own table: nothing can go on there
            if rn != 15 {
                d.skip_unless(cond);
            }
            d.is_uncond_term = cond == 14 || rn == 15;
            d.is_tbb_tbh = Some((rn, rm, is_tbh));
            return Ok(d);
        }

        // LDRD / STRD (immediate)
        if (op2 & 0x64) == 0x04 && ((op2 & 0x12) != 0) {
            let p = (h1 >> 8) & 1;
            let u = (h1 >> 7) & 1;
            let wb = (h1 >> 5) & 1;
            let l = (h1 >> 4) & 1;
            let rn = h1 & 0xF;
            let rt = (h2 >> 12) & 0xF;
            let rt2 = (h2 >> 8) & 0xF;
            let imm = (h2 & 0xFF) << 2;
            // Split Thumb LDRD/STRD into two single-register LDR/STR accesses (plus optional base writeback),
            // preserving rt2, full 10-bit immediate offset, and post-indexed addressing.
            if wb == 1 && l == 1 && (rt == rn || rt2 == rn) {
                return Err(format!(
                    "LDRD writeback clobbering base register r{rn} at {pc:#x}"
                ));
            }
            let off0 = if p == 1 {
                if u == 1 { imm as i32 } else { -(imm as i32) }
            } else {
                0
            };
            let off1 = off0 + 4;
            let mk = |reg: u32, off: i32| {
                let (ub, mag) = if off >= 0 {
                    (1, off as u32)
                } else {
                    (0, (-off) as u32)
                };
                arm_ldr_str_imm(cond, 1, ub, 0, 0, l, rn, reg, mag)
            };
            let pc_rel = u32::from(rn == 15);
            let mut records = if l == 1 && rt == rn {
                vec![
                    [pc as u32, 0, pc_rel, mk(rt2, off1)],
                    [pc as u32, 0, pc_rel, mk(rt, off0)],
                ]
            } else {
                vec![
                    [pc as u32, 0, pc_rel, mk(rt, off0)],
                    [pc as u32, 0, pc_rel, mk(rt2, off1)],
                ]
            };
            if wb == 1 && imm != 0 {
                let op = if u == 1 { 0b0100 } else { 0b0010 }; // ADD / SUB
                let op2_imm = (15u32 << 8) | ((imm >> 2) & 0xFF); // ror 30 == << 2
                records.push([pc as u32, 0, 0, arm_dp_imm(cond, op, 0, rn, rn, op2_imm)]);
            }
            return Ok(Decoded {
                width: 4,
                records,
                targets: Vec::new(),
                is_uncond_term: false,
                jumps_away: false,
                is_tbb_tbh: None,
                addw_pc: None,
                cmp_imm: None,
                sets_it: None,
            });
        }

        // Data-processing (shifted register): op2 in 0x20..0x3F
        if (op2 & 0x60) == 0x20 {
            let dp_op = (h1 >> 5) & 0xF;
            let s = (h1 >> 4) & 1;
            let rn = h1 & 0xF;
            let imm3 = (h2 >> 12) & 7;
            let rd = (h2 >> 8) & 0xF;
            let imm2 = (h2 >> 6) & 3;
            let stype = (h2 >> 4) & 3;
            let rm = h2 & 0xF;
            let simm = (imm3 << 2) | imm2;

            // ORN (dp_op == 0b0011, rn != 15) -> kind 6 when unshifted & !s & AL
            if dp_op == 0b0011 && rn != 15 && simm == 0 && stype == 0 && s == 0 && cond == 14 {
                return Ok(Decoded::single(4, [pc as u32, 6, rd, rn | (rm << 4)]));
            }

            let (arm_op, eff_rn, eff_rd, eff_s) = match dp_op {
                0b0000 => {
                    if rd == 15 && s == 1 {
                        (0b1000, rn, 0, 1) // TST
                    } else {
                        (0b0000, rn, rd, s) // AND
                    }
                }
                0b0001 => (0b1110, rn, rd, s), // BIC
                0b0010 => {
                    if rn == 15 {
                        (0b1101, 0, rd, s) // MOV / shift
                    } else {
                        (0b1100, rn, rd, s) // ORR
                    }
                }
                0b0011 => {
                    if rn == 15 {
                        (0b1111, 0, rd, s) // MVN
                    } else {
                        return Err(format!(
                            "unsupported shifted/flag ORN {h1:#06x} {h2:#06x} at {pc:#x}"
                        ));
                    }
                }
                0b0100 => {
                    if rd == 15 && s == 1 {
                        (0b1001, rn, 0, 1) // TEQ
                    } else {
                        (0b0001, rn, rd, s) // EOR
                    }
                }
                0b1000 => {
                    if rd == 15 && s == 1 {
                        (0b1011, rn, 0, 1) // CMN
                    } else {
                        (0b0100, rn, rd, s) // ADD
                    }
                }
                0b1010 => (0b0101, rn, rd, s), // ADC
                0b1011 => (0b0110, rn, rd, s), // SBC
                0b1101 => {
                    if rd == 15 && s == 1 {
                        (0b1010, rn, 0, 1) // CMP
                    } else {
                        (0b0010, rn, rd, s) // SUB
                    }
                }
                0b1110 => (0b0011, rn, rd, s), // RSB
                _ => {
                    return Err(format!(
                        "unsupported Thumb32 DP reg {h1:#06x} {h2:#06x} at {pc:#x}"
                    ));
                }
            };
            let w = arm_dp_reg(cond, arm_op, eff_s, eff_rn, eff_rd, rm, stype, simm);
            return Ok(Decoded::single(4, [pc as u32, 0, 0, w]));
        }
    }

    // op1 == 0b10: Branches, misc control, data-processing (modified imm / plain binary imm)
    if op1 == 0b10 {
        if op == 1 {
            // Branches and miscellaneous control
            let b_op2 = (h2 >> 12) & 7;
            // B<cond>.W: (b_op2 & 5) == 0 and (op2 & 0x38) != 0x38
            if (b_op2 & 5) == 0 && (op2 & 0x38) != 0x38 {
                let s_bit = (h1 >> 10) & 1;
                let bcond = (h1 >> 6) & 0xF;
                let imm6 = h1 & 0x3F;
                let j1 = (h2 >> 13) & 1;
                let j2 = (h2 >> 11) & 1;
                let imm11 = h2 & 0x7FF;
                let raw = (s_bit << 20) | (j2 << 19) | (j1 << 18) | (imm6 << 12) | (imm11 << 1);
                let target = (pc as i64 + 4 + sign_extend(raw, 21) as i64) as usize;
                let mut d = Decoded::single(4, [pc as u32, 1, bcond, (target as u32) | 1]);
                d.targets.push(target);
                return Ok(d);
            }
            // B.W: (b_op2 & 5) == 1
            if (b_op2 & 5) == 1 {
                let s_bit = (h1 >> 10) & 1;
                let imm10 = h1 & 0x3FF;
                let j1 = (h2 >> 13) & 1;
                let j2 = (h2 >> 11) & 1;
                let imm11 = h2 & 0x7FF;
                let i1 = !(j1 ^ s_bit) & 1;
                let i2 = !(j2 ^ s_bit) & 1;
                let raw = (s_bit << 24) | (i1 << 23) | (i2 << 22) | (imm10 << 12) | (imm11 << 1);
                let target = (pc as i64 + 4 + sign_extend(raw, 25) as i64) as usize;
                let mut d = Decoded::single(4, [pc as u32, 1, cond, (target as u32) | 1]);
                d.targets.push(target);
                if !in_it {
                    d.is_uncond_term = true;
                }
                return Ok(d);
            }
            // BL (b_op2 & 5) == 5, BLX (b_op2 & 5) == 4
            if (b_op2 & 5) == 5 || (b_op2 & 5) == 4 {
                let is_bl = (b_op2 & 1) == 1;
                let s_bit = (h1 >> 10) & 1;
                let imm10 = h1 & 0x3FF;
                let j1 = (h2 >> 13) & 1;
                let j2 = (h2 >> 11) & 1;
                let imm11 = h2 & 0x7FF;
                let i1 = !(j1 ^ s_bit) & 1;
                let i2 = !(j2 ^ s_bit) & 1;
                let raw = if is_bl {
                    (s_bit << 24) | (i1 << 23) | (i2 << 22) | (imm10 << 12) | (imm11 << 1)
                } else {
                    (s_bit << 24) | (i1 << 23) | (i2 << 22) | (imm10 << 12) | ((imm11 & !1) << 1)
                };
                let base_pc = if is_bl { pc + 4 } else { (pc + 4) & !3 };
                let target = (base_pc as i64 + sign_extend(raw, 25) as i64) as usize;
                let mut d = Decoded::call(
                    4,
                    cond,
                    [pc as u32, 2, 4, (target as u32) | u32::from(is_bl)],
                );
                if is_bl {
                    d.targets.push(target);
                }
                return Ok(d);
            }
            // Hints (NOP.W etc.)
            if h1 == 0xF3AF && (h2 & 0xFF00) == 0x8000 {
                return Ok(Decoded::single(4, [pc as u32, 0, 0, ARM_NOP]));
            }
            // DMB / DSB / ISB
            if h1 == 0xF3BF && (h2 & 0xFF00) == 0x8F00 {
                let opc = (h2 >> 4) & 0xF;
                let opt = h2 & 0xF;
                let w = match opc {
                    4 => 0xF57F_F040 | opt, // DSB
                    5 => 0xF57F_F050 | opt, // DMB
                    6 => 0xF57F_F060 | opt, // ISB
                    _ => ARM_NOP,
                };
                return Ok(Decoded::single(4, [pc as u32, 0, 0, w]));
            }
        } else {
            // op == 0: Data-processing (modified immediate) or (plain binary immediate)
            let i_bit = (h1 >> 10) & 1;
            let imm3 = (h2 >> 12) & 7;
            let rd = (h2 >> 8) & 0xF;
            let imm8 = h2 & 0xFF;
            let rn = h1 & 0xF;

            if (op2 & 0x20) == 0 {
                // Modified immediate
                let dp_op = (h1 >> 5) & 0xF;
                let s = (h1 >> 4) & 1;
                let mut val = thumb_expand_imm(i_bit, imm3, imm8);
                let (arm_op, eff_rn, eff_rd, eff_s) = match dp_op {
                    0b0000 => {
                        if rd == 15 && s == 1 {
                            (0b1000, rn, 0, 1) // TST
                        } else {
                            (0b0000, rn, rd, s) // AND
                        }
                    }
                    0b0001 => (0b1110, rn, rd, s), // BIC
                    0b0010 => {
                        if rn == 15 {
                            (0b1101, 0, rd, s) // MOV
                        } else {
                            (0b1100, rn, rd, s) // ORR
                        }
                    }
                    0b0011 => {
                        if rn == 15 {
                            (0b1111, 0, rd, s) // MVN
                        } else {
                            if s == 1 {
                                return Err(format!("unsupported Thumb32 ORNS imm at {pc:#x}"));
                            }
                            // ARM has no ORN: ORR with the inverted immediate
                            val = !val;
                            (0b1100, rn, rd, 0)
                        }
                    }
                    0b0100 => {
                        if rd == 15 && s == 1 {
                            (0b1001, rn, 0, 1) // TEQ
                        } else {
                            (0b0001, rn, rd, s) // EOR
                        }
                    }
                    0b1000 => {
                        if rd == 15 && s == 1 {
                            (0b1011, rn, 0, 1) // CMN
                        } else {
                            (0b0100, rn, rd, s) // ADD
                        }
                    }
                    0b1010 => (0b0101, rn, rd, s), // ADC
                    0b1011 => (0b0110, rn, rd, s), // SBC
                    0b1101 => {
                        if rd == 15 && s == 1 {
                            (0b1010, rn, 0, 1) // CMP
                        } else {
                            (0b0010, rn, rd, s) // SUB
                        }
                    }
                    0b1110 => (0b0011, rn, rd, s), // RSB
                    _ => {
                        return Err(format!(
                            "unsupported Thumb32 DP imm {h1:#06x} {h2:#06x} at {pc:#x}"
                        ));
                    }
                };
                let Some((arm_op, arm_imm)) = encode_dp_imm(arm_op, val) else {
                    // A replicated Thumb immediate (`0x00ff00ff`) that ARM cannot hold: build it in rd with MOVW / MOVT, then the
                    // register form. Only without flags, and only when rd is not also the source.
                    let is_mov = arm_op == 0b1101 || arm_op == 0b1111;
                    if eff_s == 1 || eff_rd >= 13 || (!is_mov && (eff_rn == eff_rd || eff_rn == 15))
                    {
                        return Err(format!(
                            "unencodable ARM imm {val:#x} from Thumb32 {h1:#06x} {h2:#06x} at {pc:#x}"
                        ));
                    }
                    let v = if arm_op == 0b1111 { !val } else { val };
                    let mut d =
                        Decoded::single(4, [pc as u32, 0, 0, arm_movw(cond, eff_rd, v & 0xFFFF)]);
                    if v >> 16 != 0 {
                        d.records
                            .push([pc as u32, 0, 0, arm_movt(cond, eff_rd, v >> 16)]);
                    }
                    if !is_mov {
                        let w = arm_dp_reg(cond, arm_op, 0, eff_rn, eff_rd, eff_rd, 0, 0);
                        d.records.push([pc as u32, 0, 0, w]);
                    }
                    return Ok(d);
                };
                let mut d = Decoded::single(
                    4,
                    [
                        pc as u32,
                        0,
                        0,
                        arm_dp_imm(cond, arm_op, eff_s, eff_rn, eff_rd, arm_imm),
                    ],
                );
                if dp_op == 0b1101 && rd == 15 && s == 1 {
                    d.cmp_imm = Some((rn as u8, val));
                }
                return Ok(d);
            } else {
                // Plain binary immediate: ADDW / SUBW / MOVW / MOVT / UBFX / SBFX / BFI / BFC
                let subop = (h1 >> 4) & 0x1F;
                match subop {
                    0b00000 | 0b01010 => {
                        // ADDW (0b00000) / SUBW (0b01010)
                        let imm12 = (i_bit << 11) | (imm3 << 8) | imm8;
                        let is_sub = subop == 0b01010;
                        let arm_op = if is_sub { 0b0010 } else { 0b0100 };
                        let pc_rel = u32::from(rn == 15);
                        let mut d = if let Some(arm_imm) = encode_arm_imm(imm12) {
                            Decoded::single(
                                4,
                                [
                                    pc as u32,
                                    0,
                                    pc_rel,
                                    arm_dp_imm(cond, arm_op, 0, rn, rd, arm_imm),
                                ],
                            )
                        } else if rd != 15 {
                            // `addw r3, r4, #0x801`: no ARM immediate holds it, two do (rd = rn +- 0x800, then rd +- 0x1)
                            let hi = encode_arm_imm(imm12 & 0xF00).expect("0x100..0xf00");
                            let lo = imm12 & 0xFF;
                            let mut d = Decoded::single(
                                4,
                                [
                                    pc as u32,
                                    0,
                                    pc_rel,
                                    arm_dp_imm(cond, arm_op, 0, rn, rd, hi),
                                ],
                            );
                            d.records.push([
                                pc as u32,
                                0,
                                0,
                                arm_dp_imm(cond, arm_op, 0, rd, rd, lo),
                            ]);
                            d
                        } else {
                            return Err(format!("unencodable ADDW/SUBW imm {imm12:#x} at {pc:#x}"));
                        };
                        if !is_sub && rn == 15 {
                            d.addw_pc = Some((rd as u8, imm12));
                        }
                        return Ok(d);
                    }
                    0b00100 => {
                        // MOVW
                        let imm16 = (rn << 12) | (i_bit << 11) | (imm3 << 8) | imm8;
                        return Ok(Decoded::single(
                            4,
                            [pc as u32, 0, 0, arm_movw(cond, rd, imm16)],
                        ));
                    }
                    0b01100 => {
                        // MOVT
                        let imm16 = (rn << 12) | (i_bit << 11) | (imm3 << 8) | imm8;
                        return Ok(Decoded::single(
                            4,
                            [pc as u32, 0, 0, arm_movt(cond, rd, imm16)],
                        ));
                    }
                    0b10100 | 0b11100 => {
                        // SBFX (0b10100) / UBFX (0b11100)
                        let lsb = (imm3 << 2) | ((h2 >> 6) & 3);
                        let widthm1 = h2 & 0x1F;
                        let base = if subop == 0b10100 {
                            0x07A0_0050
                        } else {
                            0x07E0_0050
                        };
                        let w =
                            (cond << 28) | base | (widthm1 << 16) | (rd << 12) | (lsb << 7) | rn;
                        return Ok(Decoded::single(4, [pc as u32, 0, 0, w]));
                    }
                    0b10110 => {
                        // BFI / BFC
                        let lsb = (imm3 << 2) | ((h2 >> 6) & 3);
                        let msb = h2 & 0x1F;
                        let w =
                            (cond << 28) | 0x07C0_0010 | (msb << 16) | (rd << 12) | (lsb << 7) | rn;
                        return Ok(Decoded::single(4, [pc as u32, 0, 0, w]));
                    }
                    _ => {}
                }
            }
        }
    }

    // op1 == 0b11: Load/store single, Data-processing (register), Multiply, Long multiply / divide
    if op1 == 0b11 {
        // Load/store single data item: (op2 & 0x60) == 0x00
        if (op2 & 0x60) == 0x00 {
            let size = (h1 >> 5) & 3; // 0=byte, 1=half, 2=word
            let l = (h1 >> 4) & 1;
            let sign_ext = (h1 >> 8) & 1;
            let u_imm12 = (h1 >> 7) & 1;
            let rn = h1 & 0xF;
            let rt = (h2 >> 12) & 0xF;

            // Literal load (rn == 15, l == 1)
            // PLD / PLI / the byte and halfword memory hints (a load to pc that is not a word load): no effect to translate
            if l == 1 && rt == 15 && size != 2 {
                return Ok(Decoded::single(4, [pc as u32, 0, 0, ARM_NOP]));
            }

            if rn == 15 && l == 1 {
                let u = (h1 >> 7) & 1;
                let imm12 = h2 & 0xFFF;
                let w = match (size, sign_ext) {
                    (2, 0) => arm_ldr_str_imm(cond, 1, u, 0, 0, 1, 15, rt, imm12),
                    (0, 0) => arm_ldr_str_imm(cond, 1, u, 1, 0, 1, 15, rt, imm12),
                    (0, 1) => return split_extra_load(pc, cond, u, 15, rt, imm12, 1, 0),
                    (1, 0) => return split_extra_load(pc, cond, u, 15, rt, imm12, 0, 1),
                    (1, 1) => return split_extra_load(pc, cond, u, 15, rt, imm12, 1, 1),
                    _ => return Err(format!("unsupported Thumb32 literal load at {pc:#x}")),
                };
                return Ok(load_single([pc as u32, 0, 1, w], l, rt, in_it));
            }

            if u_imm12 == 1 {
                // Positive 12-bit immediate
                let imm12 = h2 & 0xFFF;
                let w = match (size, sign_ext) {
                    (2, 0) => arm_ldr_str_imm(cond, 1, 1, 0, 0, l, rn, rt, imm12),
                    (0, 0) => arm_ldr_str_imm(cond, 1, 1, 1, 0, l, rn, rt, imm12),
                    (0, 1) if l == 1 => return split_extra_load(pc, cond, 1, rn, rt, imm12, 1, 0),
                    (1, 0) if l == 1 => return split_extra_load(pc, cond, 1, rn, rt, imm12, 0, 1),
                    (1, 1) if l == 1 => return split_extra_load(pc, cond, 1, rn, rt, imm12, 1, 1),
                    (1, 0) if imm12 <= 0xFF => {
                        arm_extra_ls_imm(cond, 1, 1, 0, l, rn, rt, imm12, 0, 1)
                    }
                    _ => {
                        return Err(format!(
                            "unsupported Thumb32 LS imm12 {h1:#06x} {h2:#06x} at {pc:#x}"
                        ));
                    }
                };
                return Ok(load_single([pc as u32, 0, 0, w], l, rt, in_it));
            } else if (h2 & 0x0800) != 0 {
                // 8-bit imm with P/U/W
                let p = (h2 >> 10) & 1;
                let u = (h2 >> 9) & 1;
                // Thumb writes a post-indexed access as P=0 W=1; in ARM P=0 always writes back and W=1 is the unprivileged LDRT/STRT
                let wb = if p == 1 { (h2 >> 8) & 1 } else { 0 };
                let imm8 = h2 & 0xFF;
                let w = match (size, sign_ext) {
                    (2, 0) => arm_ldr_str_imm(cond, p, u, 0, wb, l, rn, rt, imm8),
                    (0, 0) => arm_ldr_str_imm(cond, p, u, 1, wb, l, rn, rt, imm8),
                    (0, 1) => arm_extra_ls_imm(cond, p, u, wb, 1, rn, rt, imm8, 1, 0),
                    (1, 0) => arm_extra_ls_imm(cond, p, u, wb, l, rn, rt, imm8, 0, 1),
                    (1, 1) => arm_extra_ls_imm(cond, p, u, wb, 1, rn, rt, imm8, 1, 1),
                    _ => {
                        return Err(format!(
                            "unsupported Thumb32 LS imm8 {h1:#06x} {h2:#06x} at {pc:#x}"
                        ));
                    }
                };
                return Ok(load_single([pc as u32, 0, 0, w], l, rt, in_it));
            } else if (h2 & 0x0FC0) == 0x0000 {
                // Register offset (shifted by imm2)
                let imm2 = (h2 >> 4) & 3;
                let rm = h2 & 0xF;
                let w = match (size, sign_ext) {
                    (2, 0) => arm_ldr_str_reg(cond, 1, 1, 0, 0, l, rn, rt, rm, 0, imm2),
                    (0, 0) => arm_ldr_str_reg(cond, 1, 1, 1, 0, l, rn, rt, rm, 0, imm2),
                    (0, 1) if imm2 == 0 => arm_extra_ls_reg(cond, 1, 1, 0, 1, rn, rt, rm, 1, 0),
                    (1, 0) if imm2 == 0 => arm_extra_ls_reg(cond, 1, 1, 0, l, rn, rt, rm, 0, 1),
                    (1, 1) if imm2 == 0 => arm_extra_ls_reg(cond, 1, 1, 0, 1, rn, rt, rm, 1, 1),
                    _ => {
                        return Err(format!(
                            "unsupported Thumb32 LS reg {h1:#06x} {h2:#06x} at {pc:#x}"
                        ));
                    }
                };
                return Ok(load_single([pc as u32, 0, 0, w], l, rt, in_it));
            }
        }

        // Data-processing (register): op2 in 0x20..0x2F (shifts, SXTH/UXTH/SXTB/UXTB, REV/CLZ/RBIT)
        if (op2 & 0x70) == 0x20 {
            let dp_op1 = (h1 >> 4) & 0xF;
            let rn = h1 & 0xF;
            let rd = (h2 >> 8) & 0xF;
            let dp_op2 = (h2 >> 4) & 0xF;
            let rm = h2 & 0xF;

            // Register-controlled shifts: dp_op1 in 0..7, dp_op2 == 0
            if dp_op1 <= 7 && dp_op2 == 0 {
                let stype = dp_op1 >> 1;
                let s = dp_op1 & 1;
                let w = arm_dp_reg_shift(cond, 0b1101, s, 0, rd, rn, stype, rm);
                return Ok(Decoded::single(4, [pc as u32, 0, 0, w]));
            }
            // SXTH/UXTH/SXTB/UXTB (.W), and with a register other than PC in Rn their adding forms SXTAH/UXTAH/SXTAB/UXTAB
            if (dp_op2 & 0xC) == 0x8 && dp_op1 <= 7 {
                let rot = (dp_op2 & 3) << 10;
                let base = match dp_op1 {
                    0 => 0x06BF_0070, // SXTH
                    1 => 0x06FF_0070, // UXTH
                    4 => 0x06AF_0070, // SXTB
                    5 => 0x06EF_0070, // UXTB
                    _ => {
                        return Err(format!(
                            "unsupported Thumb32 ext {h1:#06x} {h2:#06x} at {pc:#x}"
                        ));
                    }
                };
                let w = (cond << 28) | (base & !0x000F_0000) | (rn << 16) | (rd << 12) | rot | rm;
                return Ok(Decoded::single(4, [pc as u32, 0, 0, w]));
            }
            // REV / REV16 / RBIT / REVSH / CLZ
            if dp_op1 == 0b1001 && (dp_op2 & 0xC) == 0x8 {
                let base = match dp_op2 & 3 {
                    0 => 0x06BF_0F30, // REV
                    1 => 0x06BF_0FB0, // REV16
                    2 => 0x06FF_0F30, // RBIT
                    _ => 0x06FF_0FB0, // REVSH
                };
                let w = (cond << 28) | base | (rd << 12) | rm;
                return Ok(Decoded::single(4, [pc as u32, 0, 0, w]));
            }
            if dp_op1 == 0b1011 && dp_op2 == 0b1000 {
                let w = (cond << 28) | 0x016F_0F10 | (rd << 12) | rm; // CLZ
                return Ok(Decoded::single(4, [pc as u32, 0, 0, w]));
            }
        }

        // Multiply / MLA / MLS: op2 in 0x30..0x37
        if (op2 & 0x78) == 0x30 {
            let mop1 = (h1 >> 4) & 7;
            let rn = h1 & 0xF;
            let ra = (h2 >> 12) & 0xF;
            let rd = (h2 >> 8) & 0xF;
            let mop2 = (h2 >> 4) & 3;
            let rm = h2 & 0xF;
            if mop1 == 0 && mop2 == 0 {
                let w = if ra == 15 {
                    (cond << 28) | (rd << 16) | (rm << 8) | 0x90 | rn // MUL
                } else {
                    (cond << 28) | 0x0020_0090 | (rd << 16) | (ra << 12) | (rm << 8) | rn // MLA
                };
                return Ok(Decoded::single(4, [pc as u32, 0, 0, w]));
            }
            if mop1 == 0 && mop2 == 1 {
                let w = (cond << 28) | 0x0060_0090 | (rd << 16) | (ra << 12) | (rm << 8) | rn; // MLS
                return Ok(Decoded::single(4, [pc as u32, 0, 0, w]));
            }
        }

        // Long multiply / SDIV / UDIV: op2 in 0x38..0x3F
        if (op2 & 0x78) == 0x38 {
            let mop1 = (h1 >> 4) & 7;
            let rn = h1 & 0xF;
            let rdlo = (h2 >> 12) & 0xF;
            let rdhi = (h2 >> 8) & 0xF;
            let mop2 = (h2 >> 4) & 0xF;
            let rm = h2 & 0xF;
            if mop1 == 0b000 && mop2 == 0 {
                let w = (cond << 28) | 0x00C0_0090 | (rdhi << 16) | (rdlo << 12) | (rm << 8) | rn; // SMULL
                return Ok(Decoded::single(4, [pc as u32, 0, 0, w]));
            }
            if mop1 == 0b010 && mop2 == 0 {
                let w = (cond << 28) | 0x0080_0090 | (rdhi << 16) | (rdlo << 12) | (rm << 8) | rn; // UMULL
                return Ok(Decoded::single(4, [pc as u32, 0, 0, w]));
            }
            if mop1 == 0b100 && mop2 == 0 {
                let w = (cond << 28) | 0x00E0_0090 | (rdhi << 16) | (rdlo << 12) | (rm << 8) | rn; // SMLAL
                return Ok(Decoded::single(4, [pc as u32, 0, 0, w]));
            }
            if mop1 == 0b110 && mop2 == 0 {
                let w = (cond << 28) | 0x00A0_0090 | (rdhi << 16) | (rdlo << 12) | (rm << 8) | rn; // UMLAL
                return Ok(Decoded::single(4, [pc as u32, 0, 0, w]));
            }
            if mop1 == 0b001 && mop2 == 0xF {
                let w = (cond << 28) | 0x0710_F010 | (rdhi << 16) | (rm << 8) | rn; // SDIV
                return Ok(Decoded::single(4, [pc as u32, 0, 0, w]));
            }
            if mop1 == 0b011 && mop2 == 0xF {
                let w = (cond << 28) | 0x0730_F010 | (rdhi << 16) | (rm << 8) | rn; // UDIV
                return Ok(Decoded::single(4, [pc as u32, 0, 0, w]));
            }
        }
    }

    Err(format!(
        "unsupported Thumb32 {h1:#06x} {h2:#06x} at {pc:#x}"
    ))
}

/// Whether `arm32_xlate` takes these records: every branch inside a text of `len` bytes, every Thumb destination a record
fn accepted(records: &[u8], len: usize) -> bool {
    let records = records.as_chunks::<16>().0;
    let word = |r: &[u8; 16], i: usize| u32::from_le_bytes(r.as_chunks::<4>().0[i]);
    let pcs: BTreeSet<u32> = records.iter().map(|r| word(r, 0) | 1).collect();
    records.iter().all(|r| {
        let to = word(r, 3);
        !matches!(word(r, 1), 1 | 2 | 4)
            || (to as usize) < len && (to & 1 == 0 || pcs.contains(&to))
    })
}

/// Discover reachable Thumb blocks from ARM `BLX <imm>` roots in `text` and lower them to
/// sorted 16-byte `(pc, kind, arg, word)` records for `arm32_xlate`.
pub fn lower_thumb_records(text: &[u8]) -> Result<Vec<u8>, String> {
    // A table branch that ends an `IT` block is read past, for when its condition is false. Data read as code can look like one and lead into
    // more data: a text that would then be refused keeps such a branch as a plain jump
    let obeyed = lower(text, true);
    if obeyed.as_ref().is_ok_and(|r| accepted(r, text.len())) {
        return obeyed;
    }
    match lower(text, false) {
        Ok(records) if accepted(&records, text.len()) => Ok(records),
        _ => obeyed,
    }
}

fn lower(text: &[u8], obey_it_before_tables: bool) -> Result<Vec<u8>, String> {
    let mut todo: BTreeSet<usize> = find_roots(text).into_iter().collect();
    if todo.is_empty() {
        return Ok(Vec::new());
    }

    let mut seen: BTreeMap<usize, Decoded> = BTreeMap::new();
    // Read after a jump that nothing falls through: a literal pool may be there, so nothing proves it is code. Read once all that is proven to run has been, one
    // straight run at a time, and what it leads to is no better proven: an error there never stops the translation, it drops the run
    let mut guesses: BTreeSet<usize> = BTreeSet::new();
    // of each run kept: its instructions, and where it must be able to go on
    let mut runs: Vec<(Vec<usize>, Vec<usize>)> = Vec::new();
    loop {
        let (start, guess) = match (todo.pop_first(), &mut guesses) {
            (Some(s), _) => (s, false),
            (None, g) => match g.pop_first() {
                Some(s) => (s, true),
                None => break,
            },
        };
        if seen.contains_key(&start) || start >= text.len() {
            continue;
        }
        let limit = (start + 65536).min(text.len());
        let mut pc = start;
        let mut it_cond: u8 = 0;
        let mut it_mask: u8 = 0;
        // of a guess: what it read, the branch targets it found, and where it goes on
        let mut read: Vec<usize> = Vec::new();
        let mut found: Vec<usize> = Vec::new();
        let mut leads: Vec<usize> = Vec::new();

        while pc + 2 <= limit {
            if seen.contains_key(&pc) {
                leads.push(pc);
                break;
            }
            let in_it = it_mask != 0;
            let cond = if in_it {
                let c = it_cond as u32;
                if (it_mask & 0x7) == 0 {
                    it_mask = 0;
                } else {
                    it_cond = (it_cond & 0xE) | ((it_mask >> 3) & 1);
                    it_mask = (it_mask << 1) & 0xF;
                }
                c
            } else {
                14
            };

            let hw1 = u16::from_le_bytes([text[pc], text[pc + 1]]);
            let is32 = matches!(hw1 >> 11, 0b11101..=0b11111);
            let dec = if is32 {
                if pc + 4 > text.len() {
                    break;
                }
                let hw2 = u16::from_le_bytes([text[pc + 2], text[pc + 3]]);
                decode_thumb32(pc, hw1, hw2, cond, in_it)
            } else {
                decode_thumb16(pc, hw1, cond, in_it)
            };
            let mut dec = match dec {
                Ok(d) if !guess || d.branches_inside(text.len()) => d,
                Err(e) if !guess => return Err(e),
                // data: drop the run
                _ => {
                    for p in read.drain(..) {
                        seen.remove(&p);
                    }
                    found.clear();
                    break;
                }
            };

            if !obey_it_before_tables && dec.is_tbb_tbh.is_some() {
                // the table branch's own record, without the skip before it
                dec.records.drain(..dec.records.len() - 1);
                dec.is_uncond_term = true;
            }

            if let Some((c, m)) = dec.sets_it {
                it_cond = c;
                it_mask = m;
            }
            let mut targets = dec.targets.clone();

            if let Some((base, idx, is_tbh)) = dec.is_tbb_tbh {
                // Match arm32_thumb.py:45-61: discover jump table base & bound from preceding ADDW + CMP.
                let mut table: Option<usize> = if base == 15 { Some(pc + 4) } else { None };
                let lo = pc.saturating_sub(128);
                let mut p = pc;
                while p >= lo + 2 {
                    p -= 2;
                    let Some(prev) = seen.get(&p) else { continue };
                    if let Some((rd, imm)) = prev.addw_pc
                        && rd == base
                    {
                        table = Some(((p + 4) & !3) + imm as usize);
                    }
                    if let Some((rn, imm)) = prev.cmp_imm
                        && rn == idx
                    {
                        let n = imm as usize + 1;
                        let esz = if is_tbh { 2 } else { 1 };
                        if let Some(tbl) = table
                            && n > 0
                            && n <= 65536
                            && tbl + n * esz <= text.len()
                        {
                            for i in 0..n {
                                let v = if is_tbh {
                                    u16::from_le_bytes([text[tbl + i * 2], text[tbl + i * 2 + 1]])
                                        as usize
                                } else {
                                    text[tbl + i] as usize
                                };
                                targets.push(pc + 4 + 2 * v);
                            }
                        }
                        break;
                    }
                }
            }
            for t in targets {
                if seen.contains_key(&t) || t >= text.len() {
                    continue;
                }
                if guess {
                    found.push(t);
                } else {
                    todo.insert(t);
                }
            }

            let width = dec.width as usize;
            let stop = dec.is_uncond_term;
            let jumps_away = dec.jumps_away;
            if guess {
                read.push(pc);
                leads.extend(dec.branches());
            }
            seen.insert(pc, dec);
            if stop {
                break;
            }
            pc += width;
            if jumps_away {
                guesses.insert(pc);
                break;
            }
            if pc + 2 > limit && limit < text.len() {
                found.push(pc);
                leads.push(pc);
            }
        }
        if !read.is_empty() {
            guesses.extend(found);
            runs.push((read, leads));
        }
    }
    // a guess that leads into what was dropped was no code either
    loop {
        let before = runs.len();
        runs.retain(|(read, leads)| {
            let whole = leads.iter().all(|t| seen.contains_key(t));
            if !whole {
                for pc in read {
                    seen.remove(pc);
                }
            }
            whole
        });
        if runs.len() == before {
            break;
        }
    }

    // Completeness check matching arm32_thumb.py:65-67, for what is proven to run.
    let guessed: BTreeSet<usize> = runs.iter().flat_map(|r| &r.0).copied().collect();
    for (&pc, dec) in &seen {
        if !seen.contains_key(&(pc + dec.width as usize))
            && !dec.is_uncond_term
            && !dec.jumps_away
            && !guessed.contains(&pc)
        {
            return Err(format!("incomplete Thumb block after {pc:#x}"));
        }
    }

    let mut out = Vec::with_capacity(seen.len() * 16);
    for dec in seen.values() {
        for rec in &dec.records {
            for word in rec {
                out.extend_from_slice(&word.to_le_bytes());
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Forms Ni no Kuni 1.0.0 has in its Thumb code and 1.0.2 does not all reach; the words are the ones `arm32_thumb.py` gets from clang.
    #[test]
    fn inverted_immediates_extend_and_add_post_index_and_unaligned_pc() {
        let mut text = 0xFA00_0002u32.to_le_bytes().to_vec(); // BLX 0x10
        text.resize(0x10, 0);
        for h in [
            0xB500u16, // push {lr}
            0x4479,    // add r1, pc (at 0x12: PC must not be aligned down)
            0xF04F, 0x33FF, // mov.w r3, #-1
            0xFA50, 0xF381, // uxtab r3, r0, r1
            0xF811, 0x5B01, // ldrb r5, [r1], #1
            0xA903, // add r1, sp, #12
            0xBD00, // pop {pc}
        ] {
            text.extend_from_slice(&h.to_le_bytes());
        }
        let out = lower_thumb_records(&text).unwrap();
        let recs: Vec<u32> = out
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            .collect();
        let want: [ThumbRecord; 7] = [
            [0x10, 0, 0, 0xE92D_4000],
            [0x12, 0, 0, 0xE081_100F],
            [0x14, 0, 0, 0xE3E0_3000], // mvn r3, #0
            [0x18, 0, 0, 0xE6E0_3071],
            [0x1C, 0, 0, 0xE4D1_5001],
            [0x20, 0, 0, 0xE28D_100C],
            [0x22, 0, 0, 0xE8BD_8000],
        ];
        assert_eq!(recs, want.concat());
    }

    fn records_of(halves: &[u16]) -> Vec<ThumbRecord> {
        let mut text = 0xFA00_0002u32.to_le_bytes().to_vec(); // BLX 0x10
        text.resize(0x10, 0);
        for h in halves {
            text.extend_from_slice(&h.to_le_bytes());
        }
        let out = lower_thumb_records(&text).unwrap();
        out.as_chunks::<16>()
            .0
            .iter()
            .map(|r| {
                std::array::from_fn(|i| u32::from_le_bytes(r[i * 4..i * 4 + 4].try_into().unwrap()))
            })
            .collect()
    }

    /// `if (cb) cb();` as GCC writes it: the call must be skipped when its condition is false, and the module must still translate.
    #[test]
    fn conditional_call_in_it_block_is_skipped_by_the_opposite_branch() {
        // push {lr}; it ne; blxne r3; pop {pc}
        let recs = records_of(&[0xB500, 0xBF18, 0x4798, 0xBD00]);
        let at = recs.iter().position(|r| r[0] == 0x14).unwrap();
        assert_eq!(
            recs[at],
            [0x14, 1, 0, 0x16 | 1],
            "beq to the next instruction"
        );
        assert_eq!(recs[at + 1], [0x14, 3, 2, 3], "then the call");
        assert_eq!(recs[at + 2][0], 0x16);

        // push {lr}; it eq; bleq 0x10; pop {pc}
        let recs = records_of(&[0xB500, 0xBF08, 0xF7FF, 0xFFFC, 0xBD00]);
        let at = recs.iter().position(|r| r[0] == 0x14).unwrap();
        assert_eq!(
            recs[at],
            [0x14, 1, 1, 0x18 | 1],
            "bne to the next instruction"
        );
        assert_eq!(recs[at + 1], [0x14, 2, 4, 0x10 | 1], "then the call");

        // push {lr}; blx r3; pop {pc}: an unconditional call keeps its one record
        assert_eq!(records_of(&[0xB500, 0x4798, 0xBD00]).len(), 3);
    }

    #[test]
    fn ldrd_post_index_splits() {
        // PUSH {lr} (0xB500), LDRD R2, R3, [R0], #8 -> h1=0xE8F0 (p=0, u=1, wb=1, l=1, rn=0), h2=0x2302 (rt=2, rt2=3, imm8=2 -> 8), POP {pc} (0xBD00)
        let mut text2 = 0xFA00_0002u32.to_le_bytes().to_vec();
        text2.resize(0x10, 0);
        for h in [0xB500u16, 0xE8F0u16, 0x2302u16, 0xBD00u16] {
            text2.extend_from_slice(&h.to_le_bytes());
        }
        let out = lower_thumb_records(&text2).unwrap();
        // Expect 1 for PUSH + 3 records for LDRD (LDR r2,[r0,#0]; LDR r3,[r0,#4]; ADD r0,r0,#8) + 1 for POP = 5 * 16 bytes
        assert_eq!(out.len(), 5 * 16);
    }

    /// Thumb forms that were mistranslated or rejected (review 2026-12-18, P1 / P2 / P10); the ARM words are clang's for the same
    /// instruction (`--target=armv7a`), the Thumb ones clang's for `--target=thumbv7a`.
    #[test]
    fn neon_long_offsets_and_wide_immediates_translate() {
        let recs = records_of(&[
            0xB500, // 0x10 push {lr}
            0xEF21, 0x0802, // 0x12 vadd.i32 d0, d1, d2
            0xF921, 0x078F, // 0x16 vld1.32 {d0}, [r1]
            0xFFB2, 0x0803, // 0x1a vtbl.8 d0, {d2}, d3
            0xFE00, 0x0A81, // 0x1e vseleq.f32 s0, s1, s2
            0xF9BF, 0x0120, // 0x22 ldrsh.w r0, [pc, #0x120]
            0xF91F, 0x0120, // 0x26 ldrsb.w r0, [pc, #-0x120]
            0xF8B4, 0x0120, // 0x2a ldrh.w r0, [r4, #0x120]
            0xF604, 0x0301, // 0x2e addw r3, r4, #0x801
            0xF061, 0x00FF, // 0x32 orn r0, r1, #0xff
            0xF001, 0x10FF, // 0x36 and r0, r1, #0xff00ff
            0xF04F, 0x12FF, // 0x3a mov.w r2, #0xff00ff
            0xF891, 0xF010, // 0x3e pld [r1, #0x10]
            0xBD00, // 0x42 pop {pc}
        ]);
        let want: Vec<ThumbRecord> = vec![
            [0x10, 0, 0, 0xE92D_4000],
            [0x12, 0, 0, 0xF221_0802],
            [0x16, 0, 0, 0xF421_078F],
            [0x1A, 0, 0, 0xF3B2_0803],
            [0x1E, 0, 0, 0xFE00_0A81],
            [0x22, 0, 1, 0xE28F_0C01], // add r0, pc, #0x100
            [0x22, 0, 0, 0xE1D0_02F0], // ldrsh r0, [r0, #0x20]
            [0x26, 0, 1, 0xE24F_0C01], // sub r0, pc, #0x100
            [0x26, 0, 0, 0xE150_02D0], // ldrsb r0, [r0, #-0x20]
            [0x2A, 0, 0, 0xE284_0C01], // add r0, r4, #0x100
            [0x2A, 0, 0, 0xE1D0_02B0], // ldrh r0, [r0, #0x20]
            [0x2E, 0, 0, 0xE284_3B02], // add r3, r4, #0x800
            [0x2E, 0, 0, 0xE283_3001], // add r3, r3, #1
            [0x32, 0, 0, 0xE30F_0F00], // movw r0, #0xff00
            [0x32, 0, 0, 0xE34F_0FFF], // movt r0, #0xffff
            [0x32, 0, 0, 0xE181_0000], // orr r0, r1, r0
            [0x36, 0, 0, 0xE300_00FF], // movw r0, #0xff
            [0x36, 0, 0, 0xE340_00FF], // movt r0, #0xff
            [0x36, 0, 0, 0xE001_0000], // and r0, r1, r0
            [0x3A, 0, 0, 0xE300_20FF], // movw r2, #0xff
            [0x3A, 0, 0, 0xE340_20FF], // movt r2, #0xff
            [0x3E, 0, 0, ARM_NOP],
            [0x42, 0, 0, 0xE8BD_8000],
        ];
        assert_eq!(recs, want);

        // it eq; vaddeq.i32 d0, d1, d2: ARM NEON has no condition, so a bne skips it
        let recs = records_of(&[0xB500, 0xBF08, 0xEF21, 0x0802, 0xBD00]);
        assert_eq!(recs[2], [0x14, 1, 1, 0x18 | 1]);
        assert_eq!(recs[3], [0x14, 0, 0, 0xF221_0802]);

        // udf #0xfe (`__builtin_trap`) and udf.w #0x1234: ARM UDF, and the block ends there
        assert_eq!(records_of(&[0xB500, 0xDEFE])[1], [0x12, 0, 0, 0xE7F0_0FFE]);
        assert_eq!(
            records_of(&[0xB500, 0xF7F1, 0xA234])[1],
            [0x12, 0, 0, 0xE7F1_23F4]
        );
    }

    /// After `ldr.w pc` (in all its forms) and `add pc, rm` nothing falls through: what follows may be a literal pool, which must not make the module
    /// fail to translate. `b700` is no instruction, `d07f` a branch out of the text.
    #[test]
    fn data_after_a_jump_does_not_stop_the_translation() {
        let jumps: [&[u16]; 5] = [
            &[0xF85D, 0xFB04], // ldr.w pc, [sp], #4
            &[0xF8DF, 0xF000], // ldr.w pc, [pc]
            &[0xF851, 0xF020], // ldr.w pc, [r1, r0, lsl #2]
            &[0xF8D1, 0xF004], // ldr.w pc, [r1, #4]
            &[0x4487],         // add pc, r0
        ];
        for jump in jumps {
            let read = |data: &[u16]| {
                let halves: Vec<u16> = [0xB500].iter().chain(jump).chain(data).copied().collect();
                records_of(&halves).len()
            };
            for data in [&[0xB700u16][..], &[0x0012, 0xB700], &[0xD07F]] {
                assert_eq!(read(data), 2, "{jump:x?} {data:x?}");
            }
            // words that happen to read as code up to the end of the text are kept: nothing says they are not code
            assert_eq!(read(&[0x0012, 0x0012]), 4, "{jump:x?}");
            // ... nor do branches there prove what they lead to: `b.n` (the high half of most ARM words) into words that are no code, straight or through another
            // branch, and an `it eq` whose skip would land past the end, before the first half of a 32-bit instruction
            assert_eq!(read(&[0xE000, 0xBF00, 0xB700]), 2, "{jump:x?}");
            assert_eq!(
                read(&[0xE000, 0xB700, 0xE000, 0xBF00, 0xB700]),
                2,
                "{jump:x?}"
            );
            assert_eq!(read(&[0xBF08, 0x4798, 0xF000]), 2, "{jump:x?}");
        }
        // a jump inside an `IT` block falls through: what follows is code, and an error there is one
        let mut text = 0xFA00_0002u32.to_le_bytes().to_vec();
        text.resize(0x10, 0);
        for h in [0xB500u16, 0xBF08, 0x4487, 0xB700] {
            text.extend_from_slice(&h.to_le_bytes());
        }
        assert!(lower_thumb_records(&text).is_err());
    }

    /// A table branch that ends an `IT` block is read past; where that leads into data that is no code, the branch is kept as a plain jump
    /// rather than stop a translation that works.
    #[test]
    fn a_table_branch_in_an_it_block_never_stops_a_translation() {
        // push {lr}; it eq; tbbeq [r1, r0]; pop {pc}
        assert_eq!(
            records_of(&[0xB500, 0xBF08, 0xE8D1, 0xF000, 0xBD00]).len(),
            5
        );
        // the same with no instruction after it
        let recs = records_of(&[0xB500, 0xBF08, 0xE8D1, 0xF000, 0xB700]);
        assert_eq!(recs.len(), 3, "{recs:x?}");
        assert_eq!(recs[2], [0x14, 5, 1, 0]);
    }

    /// What can be read after such a jump still is: a table of branches, or code that nothing but an address reaches.
    #[test]
    fn code_after_a_jump_is_still_read() {
        // push {lr}; add pc, r0; nop; b.n 0x1a; nop; movs r0, #1 (0x1a); pop {pc}
        let recs = records_of(&[0xB500, 0x4487, 0xBF00, 0xE000, 0xBF00, 0x2001, 0xBD00]);
        let pcs: Vec<u32> = recs.iter().map(|r| r[0]).collect();
        assert_eq!(pcs, [0x10, 0x12, 0x14, 0x16, 0x1A, 0x1C]);
        // push {lr}; pop.w {pc} (the one-register form); push {lr}; pop {pc}
        let recs = records_of(&[0xB500, 0xF85D, 0xFB04, 0xB500, 0xBD00]);
        let pcs: Vec<u32> = recs.iter().map(|r| r[0]).collect();
        assert_eq!(pcs, [0x10, 0x12, 0x16, 0x18]);
    }
}
