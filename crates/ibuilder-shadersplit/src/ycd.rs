//! YCD v8 packs (Yacht Club Games, Mina the Hollower): separate NVN stages in `.pak.yc` archives (`ycd_shaders` of `shader_split.py`, nxnative 4a226034).
//!
//! Header: `'YCD\0'`, u32 version 8; u64 index, payload and end offsets at +0x28. At the index: u32 table size, u32 words (table size / 4), u32 stride (16), u32 start (8); the table
//! (at index + 8 + start) has two 16-byte descriptors per entry (32 bytes), the names follow it (2 × table size on). Each offset is relative to its descriptor's second half: an entry's
//! name at entry + 8 + name offset, its data at entry + 24 + data offset. A `.vert.bin` / `.frag.bin` entry is u32 control length, u32 code length, the control section, the code area.

use crate::bytes::field_ok;
use crate::ctl::{St, check, glslc_stage};
use crate::error::{Failure, Res};
use crate::scan_types::Shader;

/// `'YCD\0'` + version 8: the head `scan_file_in` reads a `.pak.yc` by
pub const MAGIC: &[u8; 8] = b"YCD\0\x08\0\0\0";

fn u32_at(d: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(d[o..o + 4].try_into().unwrap())
}

fn u64_at(d: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(d[o..o + 8].try_into().unwrap())
}

/// `ycd_shaders(data, label)`: the vertex / pixel stages of a YCD v8 pack, each `{label}#{name}#NVN@{offset}` (no pairs: the pack does not say which go together)
pub fn ycd_shaders(data: &[u8], label: &str) -> Res<Vec<Shader>> {
    field_ok(data, 0x28, 24, label)?;
    let (index, payload, end) = (u64_at(data, 0x28), u64_at(data, 0x30), u64_at(data, 0x38));
    let ix = usize::try_from(index).unwrap_or(usize::MAX);
    field_ok(data, ix, 16, label)?;
    let (table_size, words, stride, start) = (
        u64::from(u32_at(data, ix)),
        u64::from(u32_at(data, ix + 4)),
        u32_at(data, ix + 8),
        u64::from(u32_at(data, ix + 12)),
    );
    let table = index + 8 + start;
    let names = table + 2 * table_size;
    if index < 0xc0
        || stride != 16
        || start != 8
        || table_size != words * 4
        || table_size % 16 != 0
        || !(names <= payload && payload <= end && end == data.len() as u64)
    {
        return Err(Failure::Red(format!("{label}: invalid YCD directory")));
    }
    let mut found = Vec::new();
    // names <= payload <= end == len(data): every 32-byte entry and every offset below lies in u64 range and the table inside the data
    let mut pos = table;
    while pos < names {
        let p = pos as usize;
        let (name_size, name_rel, size, offset) = (
            u64::from(u32_at(data, p + 4)),
            u64::from(u32_at(data, p + 12)),
            u64::from(u32_at(data, p + 16)),
            u64::from(u32_at(data, p + 28)),
        );
        let (name_at, at) = (pos + 8 + name_rel, pos + 24 + offset);
        if !(names <= name_at && name_at < name_at + name_size && name_at + name_size < payload)
            || data[(name_at + name_size) as usize] != 0
        {
            return Err(Failure::Red(format!(
                "{label}: invalid YCD name at entry {pos:#x}"
            )));
        }
        pos += 32;
        let name = &data[name_at as usize..(name_at + name_size) as usize];
        let st = if name.ends_with(b".vert.bin") {
            St::Vs
        } else if name.ends_with(b".frag.bin") {
            St::Ps
        } else {
            continue;
        };
        let name = std::str::from_utf8(name).map_err(|e| {
            Failure::Red(format!(
                "{label}: UnicodeDecodeError: 'utf-8' codec can't decode the YCD name at entry {:#x}: {e}",
                pos - 32
            ))
        })?;
        let wh = format!("{label}#{name}#NVN@{at:#x}");
        if at < payload || size < 8 || at + size > end {
            return Err(Failure::Red(format!("{wh}: invalid YCD shader range")));
        }
        let a = at as usize;
        let (cn, kn) = (u64::from(u32_at(data, a)), u64::from(u32_at(data, a + 4)));
        if 8 + cn + kn != size {
            return Err(Failure::Red(format!(
                "{wh}: inconsistent YCD shader lengths"
            )));
        }
        let (ctl, code) = (
            &data[a + 8..a + 8 + cn as usize],
            &data[a + 8 + cn as usize..a + size as usize],
        );
        if glslc_stage(ctl, code)? != Some(st) {
            return Err(Failure::Red(format!(
                "{wh}: YCD shader stage disagrees with its name"
            )));
        }
        if let Some(why) = check(st, ctl, code)? {
            return Err(Failure::Red(format!("{wh}: {why}")));
        }
        found.push(Shader::new(wh, st, ctl, code));
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bethesda::testkit::shader;

    fn put32(d: &mut [u8], o: usize, v: u32) {
        d[o..o + 4].copy_from_slice(&v.to_le_bytes());
    }

    /// a pack of the given (name, data) entries: index at 0xc0, two 16-byte descriptors per entry, the names, then the payload
    fn pack(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let index = 0xc0usize;
        let table_size = entries.len() * 16;
        let table = index + 16;
        let names = table + 2 * table_size;
        let mut name_bytes = Vec::new();
        let mut name_at = Vec::new();
        for (n, _) in entries {
            name_at.push(names + name_bytes.len());
            name_bytes.extend_from_slice(n.as_bytes());
            name_bytes.push(0);
        }
        let payload = names + name_bytes.len();
        let mut d = vec![0u8; payload];
        d[..8].copy_from_slice(MAGIC);
        d[0x28..0x30].copy_from_slice(&(index as u64).to_le_bytes());
        d[0x30..0x38].copy_from_slice(&(payload as u64).to_le_bytes());
        put32(&mut d, index, table_size as u32);
        put32(&mut d, index + 4, (table_size / 4) as u32);
        put32(&mut d, index + 8, 16);
        put32(&mut d, index + 12, 8);
        d[names..payload].copy_from_slice(&name_bytes);
        for (i, (n, body)) in entries.iter().enumerate() {
            let pos = table + 32 * i;
            let at = d.len();
            d.extend_from_slice(body);
            put32(&mut d, pos + 4, n.len() as u32);
            put32(&mut d, pos + 12, (name_at[i] - pos - 8) as u32);
            put32(&mut d, pos + 16, body.len() as u32);
            put32(&mut d, pos + 28, (at - pos - 24) as u32);
        }
        let end = d.len() as u64;
        d[0x38..0x40].copy_from_slice(&end.to_le_bytes());
        d
    }

    fn entry(st: St, seed: u64) -> Vec<u8> {
        let (ctl, code) = shader(seed, st, 0x100);
        let mut b = Vec::new();
        b.extend_from_slice(&(ctl.len() as u32).to_le_bytes());
        b.extend_from_slice(&(code.len() as u32).to_le_bytes());
        b.extend_from_slice(&ctl);
        b.extend_from_slice(&code);
        b
    }

    #[test]
    fn stages_by_name_and_other_entries_skipped() {
        let d = pack(&[
            ("a.vert.bin", entry(St::Vs, 1)),
            ("readme.txt", b"hello".to_vec()),
            ("a.frag.bin", entry(St::Ps, 3)),
        ]);
        let got = ycd_shaders(&d, "/x.pak.yc").unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].st, St::Vs);
        assert_eq!(got[1].st, St::Ps);
        assert!(got[0].label.starts_with("/x.pak.yc#a.vert.bin#NVN@0x"));
    }

    #[test]
    fn stage_must_match_the_name() {
        let d = pack(&[("a.frag.bin", entry(St::Vs, 1))]);
        let e = ycd_shaders(&d, "/x.pak.yc").unwrap_err().to_string();
        assert!(
            e.ends_with("YCD shader stage disagrees with its name"),
            "{e}"
        );
    }

    #[test]
    fn bad_directory_and_lengths_are_red() {
        let mut d = pack(&[("a.vert.bin", entry(St::Vs, 1))]);
        let mut bad = d.clone();
        bad.push(0); // end no longer the file's length
        let e = ycd_shaders(&bad, "/x").unwrap_err().to_string();
        assert!(e.ends_with("invalid YCD directory"), "{e}");
        let at = u64::from_le_bytes(d[0x30..0x38].try_into().unwrap()) as usize;
        put32(&mut d, at, 0x10); // the control length no longer adds up
        let e = ycd_shaders(&d, "/x").unwrap_err().to_string();
        assert!(e.ends_with("inconsistent YCD shader lengths"), "{e}");
    }
}
