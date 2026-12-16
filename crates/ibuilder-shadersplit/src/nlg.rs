//! Next Level Games archives (`.dict` + `.data` / `.patch`):
//! - Revision 1 (Luigi's Mansion 3): `nlg_dict`, `nlg_walk`, `nlg_patch_section`, `nlg_shaders`
//! - Revision 4 (Mario Strikers: Battle League): `zstd_frame_len`, `nlg4_unzs`, `nlg4_programs`, `nlg4_place`, `nlg4_shaders`
//!
//! Ported from `dm/gfx/tools/shader_split.py`.

use crate::bytes::*;
use crate::ctl::*;
use crate::error::{Failure, Res};
use crate::inflate;
use crate::red;
use crate::scan::{FileRef, scan_blob};
use crate::scan_types::{Ctx, Shader};
use crate::source::Source;
use crate::zstd::{ZSTD_MAGIC, Zstd};
use std::collections::HashMap;

pub const NLG_MAGIC: [u8; 4] = [0x58, 0x24, 0xf3, 0xa9]; // 0xa9f32458 LE
const NLG4_DICT: [u8; 2] = [0x04, 0x04];
const NLG4_PATCH: [u8; 2] = [0x04, 0x05];
const NLG4_GROUP: [(u32, u32); 4] = [(1, 1), (2, 2), (1, 3), (2, 4)];
const MAX_NLG_BYTES: usize = 1 << 30; // 1 GiB cap

struct NlgDict {
    comp: u8,
    recs: Vec<(usize, [u8; 16])>,
    chunks: Vec<(usize, usize, usize, u8)>, // (offset, length, stored, file_idx)
    names: Vec<String>,
}

fn nlg_dict(d: &[u8], label: &str) -> Res<NlgDict> {
    let (nchunk, nrec) = if d.len() >= 0x10 {
        (d[0xc] as usize, d[0xd] as usize)
    } else {
        (0, 0)
    };
    let co = 0x10 + 0x18 * nrec;
    let bad_chunk = (0..nrec).any(|i| {
        d.get(0x18 + 0x18 * i..0x28 + 0x18 * i)
            .is_none_or(|s| s.iter().any(|&c| c as usize >= nchunk))
    });
    if d.len() < co + 0x10 * nchunk || nrec > nchunk || bad_chunk {
        let hdr = at(d, 4, 12)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(" ");
        red!(
            "{label}: the index ({:#x} bytes, header {hdr}) is not in the layout of Luigi's Mansion 3's archives, the only one nlg_dict reads",
            d.len()
        );
    }
    let comp = d[6];
    let nname = d[0xe] as usize;
    let mut recs = Vec::with_capacity(nrec);
    for i in 0..nrec {
        let top = u16le(d, 0x14 + 0x18 * i)? as usize;
        let mut secs = [0u8; 16];
        secs.copy_from_slice(&d[0x18 + 0x18 * i..0x28 + 0x18 * i]);
        recs.push((top, secs));
    }
    let mut chunks = Vec::with_capacity(nchunk);
    for i in 0..nchunk {
        let o = co + 0x10 * i;
        let off = u32le(d, o)? as usize;
        let len = u32le(d, o + 4)? as usize;
        let stored = u32le(d, o + 8)? as usize;
        let file = d[o + 14];
        chunks.push((off, len, stored, file));
    }
    let names_raw = &d[co + 0x10 * nchunk..];
    let names = names_raw
        .split(|&b| b == 0)
        .take(nname)
        .map(|s| s.iter().map(|&b| b as char).collect())
        .collect();
    Ok(NlgDict {
        comp,
        recs,
        chunks,
        names,
    })
}

fn nlg_walk(tab: &[u8], start: usize, count: usize, out: &mut Vec<usize>, depth: usize) -> Res<()> {
    if depth > 64 {
        red!("NLG table recursion limit exceeded");
    }
    let max_entries = tab.len() / 12;
    for i in start..start.saturating_add(count) {
        if out.len() >= max_entries {
            red!("NLG table entry limit exceeded");
        }
        let o = i
            .checked_mul(12)
            .ok_or_else(|| Failure::Red("NLG table index overflow".into()))?;
        let w0 = u32le(tab, o)?;
        let w1 = u32le(tab, o + 4)? as usize;
        let w2 = u32le(tab, o + 8)? as usize;
        if (w0 >> 31) != 0 {
            nlg_walk(tab, w2, w1, out, depth + 1)?;
        } else {
            out.push(i);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn nlg_patch_section(
    tab: &mut [u8],
    order: &[usize],
    s: usize,
    old: &[u8],
    body: &[u8],
    cut: usize,
    end: usize,
    size: usize,
) -> Res<Vec<u8>> {
    if old.len() > MAX_NLG_BYTES || size > MAX_NLG_BYTES {
        red!("NLG patched section size {size:#x} exceeds limit");
    }
    let mut buf = vec![0u8; old.len().max(size)];
    buf[..old.len()].copy_from_slice(old);
    let keep = if end != 0 {
        span(old, cut, end.saturating_sub(cut), "NLG patch keep")?.to_vec()
    } else {
        Vec::new()
    };
    let mut cur = 0usize;
    for &i in order {
        let o = i * 12;
        let w0 = u32le(tab, o)?;
        if ((w0 >> 27) & 0xf) as usize != s {
            continue;
        }
        let n = u32le(tab, o + 4)? as usize;
        let src = u32le(tab, o + 8)? as usize;
        let shift = (w0 >> 22) & 0x1f;
        if shift > 28 {
            red!("NLG patch alignment {shift} too large");
        }
        let al = if (w0 & 0x7c0_0000) != 0 {
            1usize << shift
        } else {
            1
        };
        cur = cur
            .checked_add(al - 1)
            .ok_or_else(|| Failure::Red("NLG patch cursor overflow".into()))?
            & !(al - 1);
        if cur.saturating_add(n) > buf.len() {
            red!(
                "NLG patch write out of bounds ({cur:#x}+{n:#x} > {:#x})",
                buf.len()
            );
        }
        if src >= old.len() {
            let b_off = src - old.len();
            let slice = span(body, b_off, n, "NLG patch body")?;
            buf[cur..cur + n].copy_from_slice(slice);
        } else if end != 0 && cut <= src && src < end {
            let k_off = src - cut;
            let slice = span(&keep, k_off, n, "NLG patch keep")?;
            buf[cur..cur + n].copy_from_slice(slice);
        } else if src != cur {
            if src.saturating_add(n) > buf.len() {
                red!("NLG patch self-copy out of bounds");
            }
            buf.copy_within(src..src + n, cur);
        }
        tab[o + 8..o + 12].copy_from_slice(&(cur as u32).to_le_bytes());
        cur += n;
    }
    buf.truncate(size);
    Ok(buf)
}

fn read_sibling(cx: &Ctx<'_>, root: usize, rel: &str) -> Res<Option<Vec<u8>>> {
    let Some(loc) = cx.files.get(root, rel) else {
        return Ok(None);
    };
    let src = loc.open().map_err(|e| Failure::Red(e.to_string()))?;
    let bytes = src.read_all().map_err(|e| Failure::Red(e.to_string()))?;
    Ok(Some(bytes))
}

/// `nlg_shaders(path, label, out)`: extract shaders from a Next Level Games `.dict` archive (rev 1 or rev 4).
pub fn nlg_shaders(
    cx: &Ctx<'_>,
    f: &FileRef,
    src: &dyn Source,
    label: &str,
    out: &mut Vec<Shader>,
) -> Res<()> {
    let d = src.read_all().map_err(|e| Failure::Red(e.to_string()))?;
    let stem = f.rel.strip_suffix(".dict").unwrap_or(&f.rel);
    if d.get(4..6) == Some(&[0x01, 0x01]) {
        return nlg1_shaders(cx, f.root, &d, stem, label, out);
    }
    if d.get(4..6) == Some(&NLG4_DICT) {
        return nlg4_shaders(cx, f.root, &d, stem, label, out);
    }
    let dict = nlg_dict(&d, label)?;
    let mut files: HashMap<u8, Vec<u8>> = HashMap::new();
    for (i, nm) in dict.names.iter().enumerate() {
        let sib_rel = format!("{stem}{nm}");
        if let Some(bytes) = read_sibling(cx, f.root, &sib_rel)? {
            files.insert(i as u8, bytes);
        }
    }
    let patch = read_sibling(cx, f.root, &format!("{stem}.patch"))?;

    let mut cache: HashMap<usize, Vec<u8>> = HashMap::new();
    let get_chunk = |ci: usize, cache: &mut HashMap<usize, Vec<u8>>| -> Res<Vec<u8>> {
        if let Some(v) = cache.get(&ci) {
            return Ok(v.clone());
        }
        let &(off, n, stored, fidx) = dict
            .chunks
            .get(ci)
            .ok_or_else(|| Failure::Red(format!("{label}: chunk {ci} out of range")))?;
        let file = files
            .get(&fidx)
            .ok_or_else(|| Failure::Red(format!("{label}: missing file {fidx} for chunk {ci}")))?;
        let read_len = if dict.comp != 0 { stored } else { n };
        let raw = span(file, off, read_len, &format!("{label} chunk {ci}"))?;
        let data = if dict.comp != 0 {
            inflate::zlib_decompress(raw)
                .map_err(|e| Failure::Red(format!("{label}: chunk {ci}: {e}")))?
        } else {
            raw.to_vec()
        };
        if data.len() != n {
            red!(
                "{label}: chunk {ci} inflates to {:#x} bytes, the index says {n:#x}",
                data.len()
            );
        }
        cache.insert(ci, data.clone());
        Ok(data)
    };

    let (mask, body, bsec) = if let Some(ref p) = patch {
        if p.len() < 0x18 {
            red!("{label}: truncated .patch header");
        }
        let mask = u64le(p, 0)?;
        let boff = u32le(p, 8)? as usize;
        let bstored = u32le(p, 12)? as usize;
        let bn = u32le(p, 16)? as usize;
        let body_raw = span(p, boff, bstored, &format!("{label}.patch body"))?;
        let body = inflate::zlib_decompress(body_raw)
            .map_err(|e| Failure::Red(format!("{label}.patch body: {e}")))?;
        if body.len() != bn {
            red!(
                "{label}: the patch body inflates to {:#x} bytes, its header says {bn:#x}",
                body.len()
            );
        }
        if body.len() < 64 {
            red!("{label}: patch body too short for section offsets");
        }
        let mut bsec = [0usize; 16];
        for (i, slot) in bsec.iter_mut().enumerate() {
            *slot = u32le(&body, i * 4)? as usize;
        }
        (mask, body, bsec)
    } else {
        (0u64, Vec::new(), [0usize; 16])
    };

    for (v, &(_top, secs)) in dict.recs.iter().enumerate() {
        let need_var = dict.chunks.get(v).is_some_and(|c| files.contains_key(&c.3));
        let need_secs = secs.iter().filter(|&&c| c != 0).all(|&c| {
            dict.chunks
                .get(c as usize)
                .is_some_and(|ch| files.contains_key(&ch.3))
        });
        if !need_var || !need_secs {
            continue;
        }

        let mut sec_map: HashMap<usize, Vec<u8>> = HashMap::new();

        let live: Vec<usize> = if v < 64 && ((mask >> v) & 1) != 0 {
            let p = patch.as_ref().unwrap();
            let patched_idx = (mask & ((1u64 << v) - 1)).count_ones() as usize;
            let rec_off = 0x18 + 0xd0 * patched_idx;
            field_ok(p, rec_off, 0xd0, &format!("{label}.patch record {v}"))?;
            let r = |idx: usize| -> Res<usize> { Ok(u32le(p, rec_off + idx * 4)? as usize) };
            let tab_raw = span(p, r(0)?, r(1)?, &format!("{label}.patch tab {v}"))?;
            let mut tab = inflate::zlib_decompress(tab_raw)
                .map_err(|e| Failure::Red(format!("{label}.patch tab {v}: {e}")))?;
            let n_entries = r(2)?;
            if tab.len() != 12 * n_entries {
                red!(
                    "{label}: variant {v} patch table has {} bytes for {n_entries} entries",
                    tab.len()
                );
            }
            let top_count = r(3)? & 0xffff;
            let mut order = Vec::new();
            nlg_walk(&tab, 0, top_count, &mut order, 0)?;

            let mut lv = Vec::new();
            for s in 0..16 {
                let sz = r(4 + s)?;
                if sz != 0 {
                    lv.push(s);
                    let old = if secs[s] != 0 {
                        get_chunk(secs[s] as usize, &mut cache)?
                    } else {
                        Vec::new()
                    };
                    let b_start = bsec[s];
                    let b_end = if s < 15 { bsec[s + 1] } else { body.len() };
                    let b_slice = sl(&body, b_start, b_end);
                    let rebuilt = nlg_patch_section(
                        &mut tab,
                        &order,
                        s,
                        &old,
                        b_slice,
                        r(36 + s)?,
                        r(20 + s)?,
                        sz,
                    )?;
                    sec_map.insert(s, rebuilt);
                }
            }
            lv
        } else {
            let mut lv = Vec::new();
            for (s, &ci) in secs.iter().enumerate() {
                if ci != 0 {
                    lv.push(s);
                    let data = get_chunk(ci as usize, &mut cache)?;
                    sec_map.insert(s, data);
                }
            }
            lv
        };

        let ctl_secs: Vec<usize> = live
            .iter()
            .copied()
            .filter(|&s| sec_map.get(&s).is_some_and(|b| starts(b, &CTL_MAGIC)))
            .collect();
        for c in ctl_secs {
            let ctls = &sec_map[&c];
            let n = u32le(ctls, 0x20)? as usize;
            if n < 0x708 {
                continue;
            }
            let mut paired = false;
            for &k in &live {
                if k == c {
                    continue;
                }
                let code = &sec_map[&k];
                let mut found = Vec::new();
                let (mut p, mut i, mut ok) = (0usize, 0usize, true);
                while at(ctls, i * n, 4) == CTL_MAGIC {
                    if i * n + n > ctls.len() {
                        ok = false;
                        break;
                    }
                    let ctl = &ctls[i * n..(i + 1) * n];
                    let ln = u32le(ctl, 0x704)? as usize;
                    if p + ln > code.len() {
                        ok = false;
                        break;
                    }
                    let cd = &code[p..p + ln];
                    let Some(st) = glslc_stage(ctl, cd)? else {
                        ok = false;
                        break;
                    };
                    if check(st, ctl, cd)?.is_some() {
                        ok = false;
                        break;
                    }
                    found.push(Shader::new(
                        format!("{label}#NLG{v}:{c}@0x{:x}", i * n),
                        st,
                        ctl,
                        cd,
                    ));
                    p += ln;
                    i += 1;
                }
                if ok && !found.is_empty() {
                    out.extend(found);
                    paired = true;
                    break;
                }
            }
            if !paired {
                red!(
                    "{label}: variant {v} section {c} holds control sections, but no section of the variant holds their code areas in order"
                );
            }
        }
    }
    Ok(())
}

/// Stored length of a zstd frame at `p`, from RFC 8878 frame + block headers.
fn zstd_frame_len(d: &[u8], p: usize) -> Res<usize> {
    let fhd = u8at(d, p + 4)?;
    let single = ((fhd >> 5) & 1) as usize;
    let did_sz = [0usize, 1, 2, 4][(fhd & 3) as usize];
    let fcs_sz = [single, 2, 4, 8][(fhd >> 6) as usize];
    let mut q = p + 5 + (1 - single) + did_sz + fcs_sz;
    loop {
        if q + 3 > d.len() {
            red!("truncated zstd block header at {q:#x}");
        }
        let h = (d[q] as usize) | ((d[q + 1] as usize) << 8) | ((d[q + 2] as usize) << 16);
        let btype = (h >> 1) & 3;
        if btype == 3 {
            red!("reserved zstd block type at {q:#x}");
        }
        let bsize = if btype == 1 { 1 } else { h >> 3 };
        q = q
            .checked_add(3 + bsize)
            .ok_or_else(|| Failure::Red("zstd block offset overflow".into()))?;
        if q > d.len() {
            red!("truncated zstd block at {p:#x}");
        }
        if (h & 1) != 0 {
            let chk = if (fhd & 4) != 0 { 4 } else { 0 };
            if q + chk > d.len() {
                red!("truncated zstd frame at {p:#x}");
            }
            return Ok(q + chk - p);
        }
    }
}

fn nlg1_shaders(
    cx: &Ctx<'_>,
    root: usize,
    d: &[u8],
    stem: &str,
    label: &str,
    out: &mut Vec<Shader>,
) -> Res<()> {
    let hdr = span(d, 16, 4, label)?;
    let bundles = u16le(hdr, 0)? as usize;
    let variants = hdr[2] as usize;
    let files = hdr[3];
    let tables = 20 + 12 * variants;
    let start = tables + 4 * bundles * variants;
    let count = u32le(span(d, 8, 4, label)?, 0)? as usize;
    let end = start + 16 * count;
    if end > d.len() {
        red!("{label}: truncated NLG chunk table");
    }
    if files == 0 || !d[end..].starts_with(b".data\0") {
        return Ok(());
    }
    let Some(data_file) = read_sibling(cx, root, &format!("{stem}.data"))? else {
        return Ok(());
    };
    let mut chunks = Vec::with_capacity(count);
    for i in 0..count {
        let o = start + 16 * i;
        let pos = u32le(d, o)? as usize;
        let length = u32le(d, o + 4)? as usize;
        let stored = u32le(d, o + 8)? as usize;
        let file = d[o + 14];
        chunks.push((pos, length, stored, file));
    }
    let nentries = bundles * variants;
    for i in 0..nentries {
        let o = tables + 4 * i;
        let top = u16le(d, o)? as usize;
        let ci = u16le(d, o + 2)? as usize;
        if ci >= count {
            red!("{label}: invalid NLG table chunk {ci}");
        }
        let (pos, length, stored, file) = chunks[ci];
        if file != 0 || stored != 0 {
            continue;
        }
        if top * 12 > length {
            red!("{label}: truncated NLG entry table");
        }
        if pos
            .checked_add(top * 12)
            .is_none_or(|e| e > data_file.len())
        {
            red!("{label}: short NLG table read");
        }
        let table = &data_file[pos..pos + top * 12];
        let mut programs: Vec<(usize, usize)> = Vec::new();
        for k in 0..top {
            let kind = u32le(table, 12 * k)?;
            let size = u32le(table, 12 * k + 4)? as usize;
            let off = u32le(table, 12 * k + 8)? as usize;
            if (kind & 0x803f_ffff) == 0x1b400 {
                programs.push((size, off));
            }
        }
        if programs.is_empty() {
            continue;
        }
        let extent = programs
            .iter()
            .map(|&(s, o)| o.saturating_add(s))
            .max()
            .unwrap_or(0);
        let mut matched = false;
        for &(base, limit, cstored, cfile) in &chunks {
            if cfile != 0 || cstored != 0 || limit < extent {
                continue;
            }
            let first_off = base.saturating_add(programs[0].1);
            if data_file.get(first_off..first_off + 4) != Some(b"HSOG") {
                continue;
            }
            for &(size, off) in &programs {
                let s = base.saturating_add(off);
                let slice = data_file
                    .get(s..s.saturating_add(size))
                    .ok_or_else(|| Failure::Red(format!("{label}: truncated HSOG program")))?;
                nlg_hsog(slice, &format!("{label}#HSOG{i}@{off:#x}"), out)?;
            }
            matched = true;
            break;
        }
        if !matched {
            red!("{label}: missing HSOG program chunk");
        }
    }
    Ok(())
}

fn nlg_hsog(data: &[u8], label: &str, out: &mut Vec<Shader>) -> Res<()> {
    if data.len() < 128 || &data[..4] != b"HSOG" {
        red!("{label}: missing HSOG header");
    }
    let codes = u32le(data, 8)? as usize;
    let controls = u32le(data, 12)? as usize;
    let mut p = 128usize;
    let mut c = 128usize.saturating_add(codes);
    if controls == 0 || c.saturating_add(controls) != data.len() {
        red!("{label}: invalid HSOG lengths");
    }
    while c < data.len() {
        if c + 0x708 > data.len() || data[c..c + 4] != CTL_MAGIC {
            red!("{label}: invalid HSOG control at {c:#x}");
        }
        let n = u32le(data, c + 0x20)? as usize;
        let size = u32le(data, c + 0x704)? as usize;
        if n < 0x708 || c + n > data.len() || size == 0 || p + size > 128 + codes {
            red!("{label}: invalid HSOG stage lengths");
        }
        let ctl = &data[c..c + n];
        let code = &data[p..p + size];
        let Some(st) = glslc_stage(ctl, code)? else {
            red!("{label}: invalid HSOG stage at {c:#x}");
        };
        if check(st, ctl, code)?.is_some() {
            red!("{label}: invalid HSOG stage at {c:#x}");
        }
        out.push(Shader {
            label: format!("{label}#var"),
            st,
            ctl: ctl.to_vec(),
            code: code.to_vec(),
        });
        p += size;
        c += n;
    }
    if p != 128 + codes {
        red!("{label}: unused HSOG code");
    }
    Ok(())
}

fn nlg4_unzs(d: &[u8], zstd: &dyn Zstd) -> Res<Vec<u8>> {
    let mut out = Vec::new();
    let mut p = 0usize;
    while p < d.len() {
        if at(d, p, 4) == ZSTD_MAGIC {
            let n = zstd_frame_len(d, p)?;
            let dec = zstd
                .decompress(&d[p..p + n], None, None)
                .map_err(|e| Failure::Red(format!("nlg4 zstd: {e}")))?;
            if out.len() + dec.len() > MAX_NLG_BYTES {
                red!("nlg4 zstd output exceeds 1 GiB limit");
            }
            out.extend_from_slice(&dec);
            p += n;
        } else if d[p] == 0 {
            p += 1;
        } else {
            let hex_b = at(d, p, 8)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<Vec<_>>()
                .join(" ");
            red!("not a zstd frame at {p:#x} ({hex_b})");
        }
    }
    Ok(out)
}

fn nlg4_programs(idx: &[u8]) -> Vec<(usize, usize, usize, usize)> {
    let mut start = None;
    let mut p = 0usize;
    while p + 48 <= idx.len() {
        let mut e = [(0u32, 0u32, 0u32); 4];
        for (k, slot) in e.iter_mut().enumerate() {
            *slot = (
                u32le(idx, p + 12 * k).unwrap_or(0),
                u32le(idx, p + 12 * k + 4).unwrap_or(0),
                u32le(idx, p + 12 * k + 8).unwrap_or(0),
            );
        }
        let grp = [
            (e[0].0 & 0xff, e[0].0 >> 24),
            (e[1].0 & 0xff, e[1].0 >> 24),
            (e[2].0 & 0xff, e[2].0 >> 24),
            (e[3].0 & 0xff, e[3].0 >> 24),
        ];
        let kind0 = (e[0].0 >> 8) & 0xffff;
        let same_kind = e.iter().all(|x| ((x.0 >> 8) & 0xffff) == kind0);
        if grp == NLG4_GROUP && same_kind && (0x760..=0x880).contains(&e[1].1) {
            start = Some((p, kind0));
            break;
        }
        p += 4;
    }
    let Some((mut p, kind)) = start else {
        return Vec::new();
    };
    let mut out = Vec::new();
    while p + 48 <= idx.len() {
        let mut e = [(0u32, 0u32, 0u32); 4];
        for (k, slot) in e.iter_mut().enumerate() {
            *slot = (
                u32le(idx, p + 12 * k).unwrap_or(0),
                u32le(idx, p + 12 * k + 4).unwrap_or(0),
                u32le(idx, p + 12 * k + 8).unwrap_or(0),
            );
        }
        let grp = [
            (e[0].0 & 0xff, e[0].0 >> 24),
            (e[1].0 & 0xff, e[1].0 >> 24),
            (e[2].0 & 0xff, e[2].0 >> 24),
            (e[3].0 & 0xff, e[3].0 >> 24),
        ];
        if grp != NLG4_GROUP || e.iter().any(|x| ((x.0 >> 8) & 0xffff) != kind) {
            break;
        }
        out.push((
            e[0].1 as usize,
            e[0].2 as usize,
            e[1].1 as usize,
            e[1].2 as usize,
        ));
        p += 48;
    }
    out
}

fn nlg4_place(buf: &[u8], offs: &[usize], magics: &[&[u8]]) -> Option<usize> {
    let first = *offs.iter().min()?;
    let mut cand = Vec::new();
    for &m in magics {
        for pos in find_all(buf, m) {
            if pos % 4 == 0 {
                cand.push(pos);
            }
        }
    }
    cand.sort_unstable();
    cand.dedup();
    for q in cand {
        if q < first {
            continue;
        }
        let s = q - first;
        if offs
            .iter()
            .all(|&o| magics.iter().any(|m| eq_at(buf, s + o, m)))
        {
            return Some(s);
        }
    }
    None
}

fn nlg4_shaders(
    cx: &Ctx<'_>,
    root: usize,
    d: &[u8],
    stem: &str,
    label: &str,
    out: &mut Vec<Shader>,
) -> Res<()> {
    if d.len() < 0x40 {
        red!("{label}: truncated rev-4 .dict header");
    }
    let idx_raw = nlg4_unzs(&d[0x40..], cx.zstd)?;
    let mut progs = nlg4_programs(&idx_raw);
    let data_bytes = read_sibling(cx, root, &format!("{stem}.data"))?
        .ok_or_else(|| Failure::Red(format!("{label}: missing {stem}.data")))?;
    let data = nlg4_unzs(&data_bytes, cx.zstd)?;
    let patch = read_sibling(cx, root, &format!("{stem}.patch"))?;
    let body = if let Some(ref p) = patch {
        if p.get(4..6) != Some(&NLG4_PATCH) {
            let hdr = at(p, 4, 4)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<Vec<_>>()
                .join(" ");
            red!("{label}: the patch header {hdr} is not a revision-4 patch");
        }
        if p.len() < 0x18 {
            red!("{label}: truncated rev-4 .patch");
        }
        nlg4_unzs(&p[0x18..], cx.zstd)?
    } else {
        Vec::new()
    };

    for (suffix, buf) in [("", &data), (".patch", &body)] {
        if contains(buf, b"BNSH\0\0\0\0") {
            let sub_lbl = format!("{label}{suffix}");
            scan_blob(cx, buf, &sub_lbl, out, 0, None)?;
        }
    }
    if progs.is_empty() {
        return Ok(());
    }
    let old = progs.clone();
    let ctl_offs: Vec<usize> = old.iter().map(|p| p.3).collect();
    let code_offs: Vec<usize> = old.iter().map(|p| p.1).collect();
    let cs0 = nlg4_place(&data, &ctl_offs, &[&CTL_MAGIC]).ok_or_else(|| {
        Failure::Red(format!(
            "{label}: no start of the control / code section fits all {} programs of the shader table",
            old.len()
        ))
    })?;
    let ks0 = nlg4_place(&data, &code_offs, &[&GFX_MAGIC, &CS_MAGIC]).ok_or_else(|| {
        Failure::Red(format!(
            "{label}: no start of the control / code section fits all {} programs of the shader table",
            old.len()
        ))
    })?;
    let ctl_old = old.iter().map(|p| p.2 + p.3).max().unwrap_or(0);
    let code_old = old.iter().map(|p| p.0 + p.1).max().unwrap_or(0);

    let (mut cs1, mut ks1) = (0usize, 0usize);
    if let Some(ref p) = patch {
        let want_body = u32le(p, 8)? as usize;
        if body.len() != want_body {
            red!(
                "{label}: the patch body inflates to {:#x} bytes, its header says {want_body:#x}",
                body.len()
            );
        }
        progs = nlg4_programs(&body);
        if progs.is_empty() {
            red!("{label}: the patch body has no shader table");
        }
        let nc: Vec<usize> = progs
            .iter()
            .filter(|p| p.3 >= ctl_old)
            .map(|p| p.3 - ctl_old)
            .collect();
        let nk: Vec<usize> = progs
            .iter()
            .filter(|p| p.1 >= code_old)
            .map(|p| p.1 - code_old)
            .collect();
        cs1 = if nc.is_empty() {
            0
        } else {
            nlg4_place(&body, &nc, &[&CTL_MAGIC]).ok_or_else(|| {
                Failure::Red(format!("{label}: no start of the patch body's new control / code data fits its programs"))
            })?
        };
        ks1 = if nk.is_empty() {
            0
        } else {
            nlg4_place(&body, &nk, &[&GFX_MAGIC, &CS_MAGIC]).ok_or_else(|| {
                Failure::Red(format!("{label}: no start of the patch body's new control / code data fits its programs"))
            })?
        };
    }

    let tag = if patch.is_some() { "p" } else { "" };
    for (i, (kn, ko, cn, co)) in progs.into_iter().enumerate() {
        let ctl_off = if co < ctl_old {
            cs0.checked_add(co)
        } else {
            cs1.checked_add(co - ctl_old)
        }
        .ok_or_else(|| Failure::Red(format!("{label}: control offset overflow")))?;
        let code_off = if ko < code_old {
            ks0.checked_add(ko)
        } else {
            ks1.checked_add(ko - code_old)
        }
        .ok_or_else(|| Failure::Red(format!("{label}: code offset overflow")))?;
        let ctl = if co < ctl_old {
            span(&data, ctl_off, cn, label)?
        } else {
            span(&body, ctl_off, cn, label)?
        };
        let code = if ko < code_old {
            span(&data, code_off, kn, label)?
        } else {
            span(&body, code_off, kn, label)?
        };
        let st = glslc_stage(ctl, code)?;
        let why = match st {
            None => Some("no stage"),
            Some(s) => check(s, ctl, code)?,
        };
        if let Some(w) = why {
            red!(
                "{label}: program {i} of the shader table{}: {w}",
                if patch.is_some() { " (patched)" } else { "" }
            );
        }
        out.push(Shader::new(
            format!("{label}#NLG4{tag}:{i}"),
            st.unwrap(),
            ctl,
            code,
        ));
    }
    Ok(())
}
