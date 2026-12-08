//! DrinkBox Studios' SHADERS container (Guacamelee! STCE, Guacamelee! 2: `shaders.dat.nx`): `dbx_shaders` of `shader_split.py` (nxnative df20cc25, PR #2810), read whole by
//! its magic in `scan_file_in` and `scan_blob`.
//!
//! `SHADERS\0`, u8 endian (1 = little-endian), u32 string table length + the table (NUL-terminated UTF-8 names), u32 uniform count + 127-byte uniform descriptors, u32 data length +
//! the data (16-byte-aligned shader blobs), u32 shader count + 29-byte entries ending at the file's end (`<6IBI`: name, entry, uniform start, uniform count, data offset, data length,
//! kind 0 vs / 1 ps, shader id). A blob is a 20-byte header (`<5I`: code length, control length, uniforms, constant buffer size, flags), its uniforms, the code area, the control
//! section. Single-stage programs (`#SHDR#` in `SINGLE_STAGE`): the engine pairs its vertex and pixel shaders in a table at draw time.

use crate::bytes::{field_ok, span, u32le};
use crate::ctl::{GFX_MAGIC, St, check, nvn2_ctl, sph_stage};
use crate::error::Res;
use crate::red;
use crate::scan_types::Shader;

pub const MAGIC: &[u8] = b"SHADERS\0";
/// a uniform descriptor: char name[124] + 3 binding bytes
const UNIFORM: usize = 127;
/// an entry: `<6IBI`
const ENTRY: usize = 29;
/// a blob's header: `<5I`
const BLOB_HEAD: usize = 20;

/// `repr(st)` of a stage name or None
fn st_repr(st: Option<St>) -> String {
    match st {
        Some(s) => format!("'{}'", s.short()),
        None => "None".into(),
    }
}

/// Python's `repr()` of a str for the message that names a control character (`'a\tb'`)
fn str_repr(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut o = String::new();
    o.push(q);
    for c in s.chars() {
        match c {
            '\t' => o.push_str("\\t"),
            '\r' => o.push_str("\\r"),
            '\n' => o.push_str("\\n"),
            '\\' => o.push_str("\\\\"),
            c if c == q => {
                o.push('\\');
                o.push(c)
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                o.push_str(&format!("\\x{:02x}", c as u32))
            }
            c => o.push(c),
        }
    }
    o.push(q);
    o
}

/// `dbx_shaders(d, label)`
pub fn dbx_shaders(d: &[u8], label: &str) -> Res<Vec<Shader>> {
    let wh = format!("{label} SHADERS");
    if d.len() < 13 || &d[..8] != MAGIC {
        red!("{wh}: truncated header");
    }
    let (endian, strtab_len) = (d[8], u32le(d, 9)? as usize);
    if endian != 1 {
        red!("{wh}: unsupported endian flag {endian}");
    }
    let strtab = span(d, 13, strtab_len, &format!("{wh} string table"))?;
    let mut pos = 13 + strtab_len;
    field_ok(d, pos, 4, &format!("{wh} uniform count"))?;
    let uniform_cnt = u32le(d, pos)? as usize;
    pos += 4;
    let uniform_bytes = uniform_cnt * UNIFORM;
    if uniform_bytes > d.len() - pos {
        red!(
            "{wh}: {uniform_cnt} uniform records ({uniform_bytes:#x} bytes at {pos:#x}) lie outside the {:#x} bytes there are",
            d.len()
        );
    }
    pos += uniform_bytes;
    field_ok(d, pos, 4, &format!("{wh} data length"))?;
    let data_len = u32le(d, pos)? as usize;
    pos += 4;
    if data_len > d.len() - pos {
        red!(
            "{wh}: {data_len:#x} bytes of shader data at {pos:#x} lie outside the {:#x} bytes there are",
            d.len()
        );
    }
    let data_start = pos;
    pos += data_len;
    field_ok(d, pos, 4, &format!("{wh} entry count"))?;
    let shader_cnt = u32le(d, pos)? as usize;
    pos += 4;
    let table_bytes = shader_cnt * ENTRY;
    if pos + table_bytes != d.len() {
        red!(
            "{wh}: {shader_cnt} entries ({table_bytes:#x} bytes at {pos:#x}) do not end at file size {:#x}",
            d.len()
        );
    }
    let cstr = |off: usize, what: &str| -> Res<String> {
        if off >= strtab.len() {
            red!(
                "{what}: string offset {off:#x} lies outside the {:#x}-byte string table",
                strtab.len()
            );
        }
        let Some(end) = strtab[off..].iter().position(|&b| b == 0).map(|p| p + off) else {
            red!("{what}: unterminated string at {off:#x}");
        };
        let Ok(text) = std::str::from_utf8(&strtab[off..end]) else {
            red!("{what}: string at {off:#x} is not UTF-8");
        };
        if text.contains(['\t', '\r', '\n']) {
            red!(
                "{what}: string {} contains a control character that would break the shader map",
                str_repr(text)
            );
        }
        Ok(text.to_string())
    };
    struct E {
        i: usize,
        name: String,
        entry: String,
        u_cnt: usize,
        d_off: usize,
        d_sz: usize,
        kind: u8,
    }
    let mut entries: Vec<E> = Vec::with_capacity(shader_cnt);
    for i in 0..shader_cnt {
        let item = format!("{wh} entry {i}");
        let at = pos + i * ENTRY;
        let w = |k: usize| u32le(d, at + 4 * k).map(|v| v as usize);
        let (name_off, entry_off, u_start, u_cnt, d_off, d_sz) =
            (w(0)?, w(1)?, w(2)?, w(3)?, w(4)?, w(5)?);
        let kind = d[at + 24];
        let name = cstr(name_off, &format!("{item} name"))?;
        let entry = cstr(entry_off, &format!("{item} entry"))?;
        if u_start > uniform_cnt || u_cnt > uniform_cnt - u_start {
            red!(
                "{item} ({name}:{entry}): uniform range [{u_start}, {}) lies outside {uniform_cnt} uniforms",
                u_start + u_cnt
            );
        }
        if kind > 1 {
            red!("{item} ({name}:{entry}): unsupported shader kind {kind}");
        }
        if d_sz < BLOB_HEAD || d_off > data_len || d_sz > data_len - d_off {
            red!(
                "{item} ({name}:{entry}): blob ({d_sz:#x} bytes at {d_off:#x}) lies outside the {data_len:#x}-byte data section"
            );
        }
        entries.push(E {
            i,
            name,
            entry,
            u_cnt,
            d_off,
            d_sz,
            kind,
        });
    }
    // non-overlapping blobs before any code or control section is copied
    let mut order: Vec<&E> = entries.iter().collect();
    order.sort_by_key(|e| (e.d_off, e.d_sz)); // a stable sort, as Python's
    let mut cursor = 0usize;
    for e in order {
        if e.d_off < cursor {
            red!(
                "{wh} ({}:{}): shader blob at {:#x} overlaps preceding blob ending at {cursor:#x}",
                e.name,
                e.entry,
                e.d_off
            );
        }
        cursor = e.d_off + e.d_sz;
    }
    let mut out = Vec::with_capacity(entries.len());
    for e in &entries {
        let item = format!("{wh} entry {} ({}:{})", e.i, e.name, e.entry);
        let base = data_start + e.d_off;
        let (code_len, nctl, n_uni) = (
            u32le(d, base)? as usize,
            u32le(d, base + 4)? as usize,
            u32le(d, base + 8)? as usize,
        );
        if n_uni != e.u_cnt {
            red!(
                "{item}: blob uniform count {n_uni} does not match entry count {}",
                e.u_cnt
            );
        }
        let code_off = BLOB_HEAD + UNIFORM * n_uni;
        let ctl_off = code_off + code_len;
        if ctl_off + nctl != e.d_sz {
            red!(
                "{item}: blob spans ({code_off:#x} + {code_len:#x} + {nctl:#x}) do not match entry size {:#x}",
                e.d_sz
            );
        }
        let code = &d[base + code_off..base + ctl_off];
        let ctl = &d[base + ctl_off..base + ctl_off + nctl];
        if nvn2_ctl(ctl) {
            red!("{item}: unsupported NVN2 control section");
        }
        if code.len() < 4 || code[..4] != GFX_MAGIC || code.len() < 0x80 {
            red!(
                "{item}: graphics code area ({:#x} bytes) missing header or truncated SPH",
                code.len()
            );
        }
        let st = sph_stage(code);
        let expected = if e.kind == 0 { St::Vs } else { St::Ps };
        if st != Some(expected) {
            red!(
                "{item}: code stage {} does not match entry stage {}",
                st_repr(st),
                st_repr(Some(expected))
            );
        }
        if let Some(why) = check(expected, ctl, code)? {
            red!("{item}: {why}");
        }
        out.push(Shader::new(
            format!("{label}#SHDR#{}:{}", e.name, e.entry),
            expected,
            ctl,
            code,
        ));
    }
    Ok(out)
}
