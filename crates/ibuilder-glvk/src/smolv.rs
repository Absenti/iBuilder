//! Pure-Rust SMOL-V decoder (ported from Aras Pranckevičius's public-domain `smolv.cpp`,
//! `dm/gfx/tools/smolv/smolv.cpp`, nxnative c0c465fa).

const SPIRV_MAGIC: u32 = 0x0723_0203;
const SMOL_MAGIC: u32 = 0x534D_4F4C; // "LOMS" in little-endian
const SMOL_CURR_VERSION: u32 = 1;

// Key SPIR-V opcodes used by SMOL-V remapping / special handling
const OP_NOP: u32 = 0;
const OP_UNDEF: u32 = 1;
const OP_SOURCE_CONTINUED: u32 = 2;
const OP_SOURCE: u32 = 3;
const OP_SOURCE_EXTENSION: u32 = 4;
const OP_STRING: u32 = 7;
const OP_LINE: u32 = 8;
const OP_EXTENSION: u32 = 10;
const OP_EXT_INST_IMPORT: u32 = 11;
const OP_VECTOR_SHUFFLE_COMPACT: u32 = 13;
const OP_MEMORY_MODEL: u32 = 14;
const OP_ENTRY_POINT: u32 = 15;
const OP_TYPE_POINTER: u32 = 32;
const OP_VARIABLE: u32 = 59;
const OP_LOAD: u32 = 61;
const OP_STORE: u32 = 62;
const OP_ACCESS_CHAIN: u32 = 65;
const OP_DECORATE: u32 = 71;
const OP_MEMBER_DECORATE: u32 = 72;
const OP_VECTOR_SHUFFLE: u32 = 79;
const OP_FNEGATE: u32 = 127;
const OP_FADD: u32 = 129;
const OP_FMUL: u32 = 133;
const OP_LABEL: u32 = 248;
const OP_MODULE_PROCESSED: u32 = 330;
const OP_GROUP_NON_UNIFORM_QUAD_SWAP: u32 = 366;

/// `(has_result, has_type, delta_from_result, varrest)` for opcodes `0..367`.
static OP_DATA: [(u8, u8, u8, u8); 367] = [
    (0, 0, 0, 0),
    (1, 1, 0, 0),
    (0, 0, 0, 0),
    (0, 0, 0, 1),
    (0, 0, 0, 0),
    (0, 0, 0, 0),
    (0, 0, 0, 0),
    (0, 0, 0, 0),
    (0, 0, 0, 1),
    (1, 1, 0, 0),
    (0, 0, 0, 0),
    (1, 0, 0, 0),
    (1, 1, 0, 1),
    (1, 1, 2, 1),
    (0, 0, 0, 1),
    (0, 0, 0, 1),
    (0, 0, 0, 1),
    (0, 0, 0, 1),
    (1, 1, 0, 0),
    (1, 0, 0, 1),
    (1, 0, 0, 1),
    (1, 0, 0, 1),
    (1, 0, 0, 1),
    (1, 0, 0, 1),
    (1, 0, 0, 1),
    (1, 0, 0, 1),
    (1, 0, 0, 1),
    (1, 0, 0, 1),
    (1, 0, 0, 1),
    (1, 0, 0, 1),
    (1, 0, 0, 1),
    (1, 0, 0, 1),
    (1, 0, 0, 1),
    (1, 0, 0, 1),
    (1, 0, 0, 1),
    (1, 0, 0, 1),
    (1, 0, 0, 1),
    (1, 0, 0, 1),
    (1, 0, 0, 1),
    (0, 0, 0, 1),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 9, 0),
    (1, 1, 0, 1),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 9, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 1),
    (1, 1, 0, 0),
    (0, 0, 0, 0),
    (1, 1, 9, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 1),
    (1, 1, 0, 0),
    (1, 1, 1, 1),
    (0, 0, 2, 1),
    (0, 0, 0, 0),
    (0, 0, 0, 0),
    (1, 1, 0, 1),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (0, 0, 0, 1),
    (0, 0, 0, 1),
    (1, 0, 0, 0),
    (0, 0, 0, 0),
    (0, 0, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 1, 1),
    (1, 1, 2, 1),
    (1, 1, 2, 1),
    (1, 1, 9, 0),
    (1, 1, 1, 1),
    (1, 1, 2, 1),
    (1, 1, 1, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 2, 1),
    (1, 1, 2, 1),
    (1, 1, 3, 1),
    (1, 1, 3, 1),
    (1, 1, 2, 1),
    (1, 1, 2, 1),
    (1, 1, 3, 1),
    (1, 1, 3, 1),
    (1, 1, 2, 1),
    (1, 1, 3, 1),
    (1, 1, 3, 1),
    (1, 1, 2, 1),
    (0, 0, 3, 1),
    (1, 1, 1, 0),
    (1, 1, 1, 0),
    (1, 1, 1, 0),
    (1, 1, 2, 0),
    (1, 1, 1, 0),
    (1, 1, 2, 0),
    (1, 1, 1, 0),
    (1, 1, 1, 0),
    (1, 1, 0, 0),
    (1, 1, 1, 0),
    (1, 1, 1, 0),
    (1, 1, 1, 0),
    (1, 1, 1, 0),
    (1, 1, 1, 0),
    (1, 1, 1, 0),
    (1, 1, 1, 0),
    (1, 1, 1, 0),
    (1, 1, 1, 0),
    (1, 1, 1, 0),
    (1, 1, 1, 0),
    (1, 1, 1, 0),
    (1, 1, 1, 0),
    (1, 1, 1, 0),
    (1, 1, 1, 1),
    (1, 1, 1, 0),
    (1, 1, 0, 0),
    (1, 1, 1, 0),
    (1, 1, 1, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 0, 0),
    (1, 1, 1, 0),
    (1, 1, 1, 0),
    (1, 1, 1, 0),
    (1, 1, 1, 0),
    (1, 1, 1, 0),
    (1, 1, 1, 0),
    (1, 1, 1, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 1, 0),
    (1, 1, 3, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 2, 0),
    (1, 1, 1, 0),
    (1, 1, 4, 0),
    (1, 1, 3, 0),
    (1, 1, 3, 0),
    (1, 1, 1, 0),
    (1, 1, 1, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (0, 0, 0, 0),
    (0, 0, 0, 0),
    (0, 0, 0, 0),
    (0, 0, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (0, 0, 3, 0),
    (0, 0, 2, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (0, 0, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (0, 0, 2, 1),
    (0, 0, 1, 1),
    (1, 0, 0, 0),
    (0, 0, 1, 0),
    (0, 0, 3, 1),
    (0, 0, 0, 0),
    (0, 0, 0, 0),
    (0, 0, 0, 0),
    (0, 0, 0, 0),
    (0, 0, 0, 0),
    (0, 0, 0, 0),
    (0, 0, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (0, 0, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (0, 0, 0, 0),
    (0, 0, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (0, 0, 0, 0),
    (0, 0, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (0, 0, 0, 0),
    (0, 0, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (0, 0, 0, 0),
    (0, 0, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 2, 1),
    (1, 1, 2, 1),
    (1, 1, 3, 1),
    (1, 1, 3, 1),
    (1, 1, 2, 1),
    (1, 1, 2, 1),
    (1, 1, 3, 1),
    (1, 1, 3, 1),
    (1, 1, 2, 1),
    (1, 1, 3, 1),
    (1, 1, 3, 1),
    (1, 1, 1, 0),
    (0, 0, 0, 0),
    (1, 1, 0, 0),
    (0, 0, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 0),
    (1, 1, 0, 1),
    (0, 0, 2, 1),
    (1, 1, 0, 0),
    (0, 0, 0, 1),
    (0, 0, 0, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
    (1, 1, 1, 1),
];

#[inline]
fn known_ops_count(version: u32) -> usize {
    match version {
        0 => (OP_MODULE_PROCESSED + 1) as usize,
        1 => (OP_GROUP_NON_UNIFORM_QUAD_SWAP + 1) as usize,
        _ => 0,
    }
}

#[inline]
fn decoration_extra_ops(dec: u32) -> i32 {
    if dec == 0 || (2..=5).contains(&dec) {
        0
    } else if (29..=37).contains(&dec) {
        1
    } else {
        -1
    }
}

#[inline]
fn zig_decode(u: u32) -> i32 {
    if (u & 1) != 0 {
        ((u >> 1) ^ !0u32) as i32
    } else {
        (u >> 1) as i32
    }
}

#[inline]
fn remap_op(op: u32) -> u32 {
    match op {
        OP_DECORATE => OP_NOP,
        OP_NOP => OP_DECORATE,
        OP_LOAD => OP_UNDEF,
        OP_UNDEF => OP_LOAD,
        OP_STORE => OP_SOURCE_CONTINUED,
        OP_SOURCE_CONTINUED => OP_STORE,
        OP_ACCESS_CHAIN => OP_SOURCE,
        OP_SOURCE => OP_ACCESS_CHAIN,
        OP_VECTOR_SHUFFLE => OP_SOURCE_EXTENSION,
        OP_SOURCE_EXTENSION => OP_VECTOR_SHUFFLE,
        OP_MEMBER_DECORATE => OP_STRING,
        OP_STRING => OP_MEMBER_DECORATE,
        OP_LABEL => OP_LINE,
        OP_LINE => OP_LABEL,
        OP_VARIABLE => 9,
        9 => OP_VARIABLE,
        OP_FMUL => OP_EXTENSION,
        OP_EXTENSION => OP_FMUL,
        OP_FADD => OP_EXT_INST_IMPORT,
        OP_EXT_INST_IMPORT => OP_FADD,
        OP_TYPE_POINTER => OP_MEMORY_MODEL,
        OP_MEMORY_MODEL => OP_TYPE_POINTER,
        OP_FNEGATE => OP_ENTRY_POINT,
        OP_ENTRY_POINT => OP_FNEGATE,
        _ => op,
    }
}

#[inline]
fn decode_len(op: u32, mut len: u32) -> u32 {
    len = len.wrapping_add(1);
    if op == OP_VECTOR_SHUFFLE || op == OP_VECTOR_SHUFFLE_COMPACT {
        len = len.wrapping_add(4);
    }
    if op == OP_DECORATE {
        len = len.wrapping_add(2);
    }
    if op == OP_LOAD || op == OP_ACCESS_CHAIN {
        len = len.wrapping_add(3);
    }
    len
}

#[inline]
fn read_u32(bytes: &[u8], pos: &mut usize) -> Option<u32> {
    if pos.checked_add(4)? > bytes.len() {
        return None;
    }
    let v = u32::from_le_bytes([
        bytes[*pos],
        bytes[*pos + 1],
        bytes[*pos + 2],
        bytes[*pos + 3],
    ]);
    *pos += 4;
    Some(v)
}

#[inline]
fn read_varint(bytes: &[u8], pos: &mut usize) -> Option<u32> {
    let mut v: u32 = 0;
    let mut shift: u32 = 0;
    while *pos < bytes.len() {
        let b = bytes[*pos];
        *pos += 1;
        if shift < 32 {
            v |= ((b & 127) as u32) << shift;
        }
        shift += 7;
        if (b & 128) == 0 {
            return Some(v);
        }
    }
    None
}

#[inline]
fn write_u32(out: &mut Vec<u8>, max_len: usize, v: u32) -> bool {
    if out.len() + 4 > max_len {
        return false;
    }
    out.extend_from_slice(&v.to_le_bytes());
    true
}

/// Return the decoded SPIR-V byte length if `data` has a valid SMOL-V header, else `None`.
pub fn decoded_buffer_size(data: &[u8]) -> Option<usize> {
    if data.len() < 24 {
        return None;
    }
    let magic = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
    if magic != SMOL_MAGIC {
        return None;
    }
    let ver_word = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
    let spirv_ver = ver_word & 0x00FF_FFFF;
    let smol_ver = ver_word >> 24;
    if !(0x0001_0000..=0x0001_0600).contains(&spirv_ver) || smol_ver > SMOL_CURR_VERSION {
        return None;
    }
    let size = u32::from_le_bytes([data[20], data[21], data[22], data[23]]) as usize;
    if size == 0 { None } else { Some(size) }
}

/// Decode a SMOL-V stream into a SPIR-V byte vector, capping decoded output at `max_size`.
pub fn decode(data: &[u8], max_size: usize) -> Option<Vec<u8>> {
    let needed = decoded_buffer_size(data)?;
    if needed < 24 || needed > max_size || !needed.is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(needed);
    let mut pos = 4usize;

    if !write_u32(&mut out, needed, SPIRV_MAGIC) {
        return None;
    }
    let ver_word = read_u32(data, &mut pos)?;
    let smol_ver = ver_word >> 24;
    if !write_u32(&mut out, needed, ver_word & 0x00FF_FFFF) {
        return None;
    }
    for _ in 0..3 {
        let w = read_u32(data, &mut pos)?;
        if !write_u32(&mut out, needed, w) {
            return None;
        }
    }
    pos += 4; // skip decoded buffer size word

    let ops_count = known_ops_count(smol_ver);
    let mut prev_result: u32 = 0;
    let mut prev_decorate: u32 = 0;

    while pos < data.len() {
        let raw_lo = read_varint(data, &mut pos)?;
        let raw_len = ((raw_lo >> 20) << 4) | ((raw_lo >> 4) & 0xF);
        let raw_op = ((raw_lo >> 4) & 0xFFF0) | (raw_lo & 0xF);
        let mut op = remap_op(raw_op);
        let instr_len = decode_len(op, raw_len);
        let was_swizzle = op == OP_VECTOR_SHUFFLE_COMPACT;
        if was_swizzle {
            op = OP_VECTOR_SHUFFLE;
        }
        if !write_u32(&mut out, needed, (instr_len << 16) | (op & 0xFFFF)) {
            return None;
        }
        let mut ioffs: u32 = 1;
        let op_info = if (op as usize) < ops_count {
            OP_DATA[op as usize]
        } else {
            (0, 0, 0, 0)
        };

        if op_info.1 != 0 {
            let val = read_varint(data, &mut pos)?;
            if !write_u32(&mut out, needed, val) {
                return None;
            }
            ioffs += 1;
        }
        if op_info.0 != 0 {
            let val = read_varint(data, &mut pos)?;
            let res = prev_result.wrapping_add(zig_decode(val) as u32);
            if !write_u32(&mut out, needed, res) {
                return None;
            }
            prev_result = res;
            ioffs += 1;
        }

        if op == OP_DECORATE || op == OP_MEMBER_DECORATE {
            let val = read_varint(data, &mut pos)?;
            let dec = prev_decorate.wrapping_add(zig_decode(val) as u32);
            if !write_u32(&mut out, needed, dec) {
                return None;
            }
            prev_decorate = dec;
            ioffs += 1;
        }

        if op == OP_MEMBER_DECORATE {
            if pos >= data.len() {
                return None;
            }
            let count = data[pos] as usize;
            pos += 1;
            let mut prev_index: u32 = 0;
            let mut prev_offset: u32 = 0;
            for m in 0..count {
                let member_index = read_varint(data, &mut pos)?.wrapping_add(prev_index);
                prev_index = member_index;

                let member_dec = read_varint(data, &mut pos)?;
                let known_extra = decoration_extra_ops(member_dec);
                let member_len = if known_extra == -1 {
                    read_varint(data, &mut pos)?.wrapping_add(4)
                } else {
                    4 + known_extra as u32
                };

                if m != 0 {
                    if !write_u32(&mut out, needed, (member_len << 16) | op) {
                        return None;
                    }
                    if !write_u32(&mut out, needed, prev_decorate) {
                        return None;
                    }
                }
                if !write_u32(&mut out, needed, member_index) {
                    return None;
                }
                if !write_u32(&mut out, needed, member_dec) {
                    return None;
                }
                if member_dec == 35 {
                    if member_len != 5 {
                        return None;
                    }
                    let off = read_varint(data, &mut pos)?.wrapping_add(prev_offset);
                    if !write_u32(&mut out, needed, off) {
                        return None;
                    }
                    prev_offset = off;
                } else {
                    for _ in 4..member_len {
                        let val = read_varint(data, &mut pos)?;
                        if !write_u32(&mut out, needed, val) {
                            return None;
                        }
                    }
                }
            }
            continue;
        }

        let rel_count = op_info.2 as u32;
        for _ in 0..rel_count {
            if ioffs >= instr_len {
                break;
            }
            let val = read_varint(data, &mut pos)?;
            let d = zig_decode(val) as u32;
            if !write_u32(&mut out, needed, prev_result.wrapping_sub(d)) {
                return None;
            }
            ioffs += 1;
        }

        if was_swizzle && instr_len <= 9 {
            if pos >= data.len() {
                return None;
            }
            let swizzle = data[pos] as u32;
            pos += 1;
            if instr_len > 5 && !write_u32(&mut out, needed, (swizzle >> 6) & 3) {
                return None;
            }
            if instr_len > 6 && !write_u32(&mut out, needed, (swizzle >> 4) & 3) {
                return None;
            }
            if instr_len > 7 && !write_u32(&mut out, needed, (swizzle >> 2) & 3) {
                return None;
            }
            if instr_len > 8 && !write_u32(&mut out, needed, swizzle & 3) {
                return None;
            }
        } else if op_info.3 != 0 {
            while ioffs < instr_len {
                let val = read_varint(data, &mut pos)?;
                if !write_u32(&mut out, needed, val) {
                    return None;
                }
                ioffs += 1;
            }
        } else {
            while ioffs < instr_len {
                let val = read_u32(data, &mut pos)?;
                if !write_u32(&mut out, needed, val) {
                    return None;
                }
                ioffs += 1;
            }
        }
    }

    if out.len() != needed {
        return None;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_varint_returns_none_on_eof_or_truncated_stream() {
        let mut pos = 0;
        assert_eq!(read_varint(&[], &mut pos), None);
        // High bit (0x80) set means more bytes follow in SMOL-V varint encoding: truncated at EOF.
        let mut pos = 0;
        assert_eq!(read_varint(&[0x81, 0x82], &mut pos), None);
        // Valid 1-byte varint (bit 7 clear = terminator).
        let mut pos = 0;
        assert_eq!(read_varint(&[0x05], &mut pos), Some(5));
        assert_eq!(pos, 1);
    }
}
