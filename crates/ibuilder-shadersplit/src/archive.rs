//! Archives and compression wrappers a scan opens member by member: Yaz0, SARC, gzip, zstd (with the dictionaries of Tears of the Kingdom), size-prefixed frames, PACx 403,
//! MT Framework ARC, Bezel Engine BEA, Game Freak GFPAK, Criterion bnd2, Heaps PAK, Koei Tecmo's chunked zlib, Monolith's XBC1 / cmp-zlib / HCPS, UbiArt IPK, XNB.
//! Port of the same-named functions of `shader_split.py`.

use crate::bytes::*;
use crate::ctl::*;
use crate::error::{Failure, Res};
use crate::inflate::{self, Wrap};
use crate::nvn::hcps_shaders;
use crate::scan_types::{Ctx, Shader};
use crate::snowdrop::snowdrop_objects;
use crate::zlibx;
use crate::zstd::{self, ZSTD_MAGIC};
use crate::{red, unsupported};
use std::collections::HashMap;

pub const NEST: usize = 16;

fn zerr(e: String) -> Failure {
    Failure::Red(format!("zlib.error: {e}"))
}

/// `vec![0u8; n]` for an LZ4 block whose decoded size is the file's word (a `u32`): over [`inflate::MAX_DECODED`] it is refused with the cap named (review r2, 4.1), not reserved
fn lz4_buffer(n: usize) -> Res<Vec<u8>> {
    if n > inflate::MAX_DECODED {
        red!(
            "LZ4BlockError: {} (a block declares {n})",
            inflate::cap_error(inflate::MAX_DECODED)
        );
    }
    Ok(vec![0u8; n])
}

/// `int.from_bytes(s[4:8], 'big')`: a slice shorter than four bytes is read as it is
pub fn yaz0_size(s: &[u8]) -> usize {
    sl(s, 4, 8).iter().fold(0usize, |a, &b| a << 8 | b as usize)
}

pub fn yaz0(s: &[u8], label: &str) -> Res<Vec<u8>> {
    let n = yaz0_size(s);
    if n > inflate::MAX_DECODED {
        red!("{label}: {}", inflate::cap_error(inflate::MAX_DECODED));
    }
    let mut out: Vec<u8> = Vec::with_capacity(n.min(64 << 20));
    let mut si = 16usize;
    macro_rules! byte {
        () => {{
            match s.get(si) {
                Some(&b) => {
                    si += 1;
                    b
                }
                None => red!(
                    "{label}: the Yaz0 stream ends at {:#x} with {:#x} of its {n:#x} bytes decoded",
                    s.len(),
                    out.len()
                ),
            }
        }};
    }
    while out.len() < n {
        let mut h = byte!() as u32;
        for _ in 0..8 {
            if h & 0x80 != 0 {
                let b = byte!();
                out.push(b);
            } else {
                let (b1, b2) = (byte!() as usize, byte!() as usize);
                let (dist, mut ln) = (((b1 & 15) << 8 | b2) + 1, b1 >> 4);
                if ln != 0 {
                    ln += 2;
                } else {
                    ln = byte!() as usize + 0x12;
                }
                if dist > out.len() {
                    red!(
                        "{label}: a back-reference at {si:#x} reaches {:#x} bytes before the start",
                        dist - out.len()
                    );
                }
                let st = out.len() - dist;
                for k in 0..ln {
                    let v = out[st + k];
                    out.push(v);
                }
            }
            if out.len() >= n {
                break;
            }
            h <<= 1;
        }
    }
    out.truncate(n);
    Ok(out)
}

/// `sarc_members(d, label)`: (name, bytes) of each member of a SARC, in the byte order its mark names (2b67b381: big-endian archives too)
pub fn sarc_members<'a>(d: &'a [u8], label: &str) -> Res<Vec<(String, &'a [u8])>> {
    let bom = sl(d, 6, 8);
    let be = match bom {
        [0xff, 0xfe] => false,
        [0xfe, 0xff] => true,
        _ => red!("{label}: invalid SARC byte-order mark {}", hex(bom)),
    };
    let r16 = |o: usize| if be { u16be(d, o) } else { u16le(d, o) };
    let r32 = |o: usize| if be { u32be(d, o) } else { u32le(d, o) };
    field_ok(d, 4, 12, &format!("{label} SARC header"))?;
    let (hl, doff) = (r16(4)? as usize, r32(12)? as usize);
    field_ok(d, hl + 6, 2, &format!("{label} SFAT header"))?;
    let n = r16(hl + 6)? as usize;
    let names = hl + 12 + 16 * n + 8;
    if !(names <= doff && doff <= d.len()) {
        red!(
            "{label}: SARC data at {doff:#x}, its {n} entries and the names end at {names:#x}, the archive at {:#x}",
            d.len()
        );
    }
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let o = hl + 12 + 16 * i;
        let (attr, s, e) = (
            r32(o + 4)? as usize,
            r32(o + 8)? as usize,
            r32(o + 12)? as usize,
        );
        // an empty member has no bytes to lose: the last one of an archive is often placed at its aligned offset, past the end (135 course archives of
        // Pikmin 3 Deluxe), and refusing it left every shader of the archive out
        if s != e && !(s <= e && e <= d.len() - doff) {
            red!(
                "{label}: SARC member {i} at {s:#x}..{e:#x} of the data lies outside its {:#x} bytes",
                d.len() - doff
            );
        }
        let nm = if attr >> 24 != 0 {
            let o = names + (attr & 0xffffff) * 4;
            let z = find(d, &[0], o);
            String::from_utf8_lossy(sl(d, o, z.unwrap_or(d.len()))).into_owned()
        } else {
            format!("#{i}")
        };
        out.push((nm, sl(d, doff + s, doff + e)));
    }
    Ok(out)
}

pub const GZIP_FLOOR: usize = 1 << 30;

/// `ungzip(d, label)`: validate every gzip member and bound decoded bytes
pub fn ungzip(d: &[u8], label: &str) -> Res<Vec<u8>> {
    let limit = GZIP_FLOOR.max(NEST * d.len());
    let out = inflate::gunzip(d, limit)
        .map_err(|e| Failure::Red(format!("{label}: invalid gzip stream ({e})")))?;
    if out.len() > limit {
        red!("{label}: gzip stream expands beyond its {limit:#x} byte budget");
    }
    Ok(out)
}

// ---- zstd files, dictionaries, size-prefixed frames --------------------------------------------------------------------------------

fn zstd_err(e: String) -> Failure {
    Failure::Red(format!("ZstdError: {e}"))
}

/// `unzs_dict(d, did, where)`: zstd frames that name dictionary did, decompressed with it from ZDICTS
pub fn unzs_dict(cx: &Ctx<'_>, d: &[u8], did: u32, wh: &str) -> Res<Vec<u8>> {
    match cx.zdicts.get(&did) {
        Some(dict) => cx.zstd.decompress(d, Some(dict), None).map_err(zstd_err),
        None => red!(
            "{wh}: a frame needs zstd dictionary {did}, which Pack/ZsDic.pack.zs does not have"
        ),
    }
}

/// `unzs(path)`'s decoding of file bytes: with the frame's dictionary when named
pub fn unzs(cx: &Ctx<'_>, d: &[u8], path: &str) -> Res<Vec<u8>> {
    let did = zstd::dict_id(d);
    if did != 0 {
        unzs_dict(cx, d, did, path).map_err(|e| match e {
            Failure::Red(m) if m.starts_with("ZstdError: ") => Failure::Red(format!(
                "{path}: invalid zstd stream ({})",
                &m["ZstdError: ".len()..]
            )),
            o => o,
        })
    } else {
        cx.zstd
            .decompress(d, None, None)
            .map_err(|e| Failure::Red(format!("{path}: invalid zstd stream ({e})")))
    }
}

/// All of an LZ4 frame, at most `cap` bytes (review r2, 4.1: an LZ4 frame is at most ~255:1, so 4 MB of input can make 1 GiB). Past `cap` it is the `Err` that names it, as for the zlib and zstd decoders; the
/// size-prefixed caller turns an `Err` into a `[RED]` line and reads the file as it is. Under `cap` the bytes are the ones `read_to_end` gave. (`cap` is a parameter for the tests.)
pub fn lz4_frame_capped(f: &[u8], cap: usize) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut v = Vec::new();
    // one byte more than the cap is read, to tell "fits exactly" from "passes it"
    lz4_flex::frame::FrameDecoder::new(f)
        .take((cap as u64).saturating_add(1))
        .read_to_end(&mut v)
        .map_err(|e| e.to_string())?;
    if v.len() > cap {
        return Err(inflate::cap_error(cap));
    }
    Ok(v)
}

/// `unsized(d, where)`: a size-prefixed frame (HAL's .cmp containers) → the frame decompressed; bytes that are not such a container are returned as they are
pub fn unsized_frame<'a>(cx: &Ctx<'_>, d: &'a [u8], wh: &str) -> Res<std::borrow::Cow<'a, [u8]>> {
    use std::borrow::Cow;
    let n = u32le(d, 0)? as u64;
    let f = &d[4..];
    if let Some(fs) = zstd::frame_size(f)
        && fs != n
    {
        return Ok(Cow::Borrowed(d));
    }
    let did = zstd::dict_id(f);
    let result: Result<Option<Vec<u8>>, String> = if f.len() >= 4 && f[..4] == zstd::LZ4_FRAME_MAGIC
    {
        lz4_frame_capped(f, inflate::MAX_DECODED).map(Some)
    } else if did != 0 && !cx.zdicts.contains_key(&did) {
        Ok(None)
    } else if did != 0 {
        cx.zstd
            .decompress(f, cx.zdicts.get(&did).map(|v| v.as_slice()), None)
            .map(Some)
    } else {
        cx.zstd.decompress(f, None, None).map(Some)
    };
    let why = match result {
        Ok(None) => {
            format!("the frame needs zstd dictionary {did}, which Pack/ZsDic.pack.zs does not have")
        }
        Ok(Some(dec)) => {
            if dec.len() as u64 == n {
                return Ok(Cow::Owned(dec));
            }
            format!(
                "the size prefix says {n} bytes, the frame holds {}",
                dec.len()
            )
        }
        Err(e) => e,
    };
    cx.print(&format!(
        "[RED] {wh}: a size-prefixed frame that did not open ({why}): the file is read as it is"
    ));
    Ok(Cow::Borrowed(d))
}

// ---- PACx 403 / 405 ---------------------------------------------------------------------------------------------------------------

/// `PACX4_ROOTS`: a PACx 4 archive's magic → its root's magic (a PACx 402 header in 403; in 405 a 405 header with a zero signature, 2b67b381)
pub const PACX4_ROOTS: [(&[u8], &[u8]); 2] = [
    (b"PACx403L", b"PACx402L"),
    (b"PACx405L", b"\x00\x00\x00\x00405L"),
];

pub const PACX402: &[u8; 8] = b"PACx402L";

/// `bytes(d[:8]) in PACX4_ROOTS`
pub fn is_pacx4(d: &[u8]) -> bool {
    PACX4_ROOTS.iter().any(|(m, _)| sl(d, 0, 8) == *m)
}

/// OLYMPIC GAMES TOKYO 2020's `NeedleShader.pac`: a PACx 402 file whose root is itself LZ4-chunked
/// at the end of the file, with no dependency table.
#[allow(clippy::type_complexity)]
pub fn pacx402_outer(d: &[u8]) -> Option<(usize, usize, usize, Vec<(usize, usize)>)> {
    if d.len() < 0x2c || sl(d, 0, 8) != PACX402 {
        return None;
    }
    let size = u32le(d, 0x0c).ok()? as usize;
    let roff = u32le(d, 0x10).ok()? as usize;
    let rstored = u32le(d, 0x14).ok()? as usize;
    let rlen = u32le(d, 0x18).ok()? as usize;
    let n = u32le(d, 0x20).ok()? as usize;
    if size != d.len()
        || n == 0
        || n > 0x10000
        || 0x24 + 8 * n > roff
        || roff.checked_add(rstored).is_none_or(|e| e > d.len())
        || rstored == 0
        || rlen < 0x30
    {
        return None;
    }
    let mut chunks = Vec::with_capacity(n);
    let mut sum_c = 0usize;
    let mut sum_u = 0usize;
    for i in 0..n {
        let c = u32le(d, 0x24 + 8 * i).ok()? as usize;
        let u = u32le(d, 0x24 + 8 * i + 4).ok()? as usize;
        if c > u {
            return None;
        }
        sum_c = sum_c.checked_add(c)?;
        sum_u = sum_u.checked_add(u)?;
        chunks.push((c, u));
    }
    if sum_c != rstored || sum_u != rlen {
        return None;
    }
    Some((roff, rstored, rlen, chunks))
}

fn pacx4_unchunk(
    d: &[u8],
    mut a: usize,
    chunks: &[(usize, usize)],
    n: usize,
    wh: &str,
) -> Res<Vec<u8>> {
    let mut out = Vec::new();
    for &(c, u) in chunks {
        let raw = span(d, a, c, wh)?;
        if c == u {
            if out.len().saturating_add(u) > inflate::MAX_DECODED {
                red!("{wh}: {}", inflate::cap_error(inflate::MAX_DECODED));
            }
            out.extend_from_slice(raw);
        } else {
            if u > i32::MAX as usize {
                // lz4.block.decompress takes the size as a C int
                red!("OverflowError: signed integer is greater than maximum");
            }
            if out.len().saturating_add(u) > inflate::MAX_DECODED {
                red!("{wh}: {}", inflate::cap_error(inflate::MAX_DECODED));
            }
            let mut buf = lz4_buffer(u)?;
            // c07a3cc5: a chunk that does not decode is the reader's red line, named by its offset (lz4's own words after it)
            let k = lz4_flex::block::decompress_into(raw, &mut buf).map_err(|e| {
                Failure::Red(format!(
                    "{wh}: invalid LZ4 chunk at {a:#x}: Decompression failed: corrupt input or insufficient space in destination buffer. ({e})"
                ))
            })?;
            buf.truncate(k);
            out.extend_from_slice(&buf);
        }
        a = a
            .checked_add(c)
            .ok_or_else(|| Failure::Red(format!("{wh}: chunk offset overflow")))?;
    }
    if out.len() != n {
        red!(
            "{wh}: its chunks give {:#x} bytes, its length is {n:#x}",
            out.len()
        );
    }
    Ok(out)
}

/// `pacx4_parts(d, label)`: (name, bytes) of the root and of each block of a PACx 402 (chunked), 403 or 405 archive whose root names a shader type
pub fn pacx4_parts(d: &[u8], label: &str) -> Res<Vec<(String, Vec<u8>)>> {
    let magic = sl(d, 0, 8);
    let outer = if magic == PACX402 {
        pacx402_outer(d)
    } else {
        None
    };
    let root_magic: &[u8] = if outer.is_some() {
        PACX402
    } else if let Some(&(_, rm)) = PACX4_ROOTS.iter().find(|(m, _)| *m == magic) {
        rm
    } else {
        red!("KeyError: {}", crate::casc::py_bytes_repr(magic)); // PACX4_ROOTS[d[:8]]
    };
    let wh = format!("{label}: PACx {}", String::from_utf8_lossy(&magic[4..7]));
    let root_version = String::from_utf8_lossy(&root_magic[4..7]).into_owned();
    let (roff, _rstored, rlen, chunks) = if let Some(o) = outer {
        o
    } else {
        // `field(d, '<III4xII', 0x10, ...)`: the root's offset, stored length, length, then the two table lengths (760c7fe8: both headers and the root's chunk table checked before they are read)
        let h = span(d, 0x10, 0x18, &format!("{wh} header"))?;
        let (roff, rstored, rlen) = (
            u32le(h, 0)? as usize,
            u32le(h, 4)? as usize,
            u32le(h, 8)? as usize,
        );
        let (deps, ctab) = (u32le(h, 0x10)? as usize, u32le(h, 0x14)? as usize);
        let table = format!("{wh} root chunk table");
        let nb = span(d, 0x30 + deps, 4, &table)?;
        let n = u32le(nb, 0)? as usize;
        if n == 0 || 4 + 8 * n > ctab {
            red!("{wh} root chunk count {n} in a table of {ctab:#x} bytes");
        }
        let ct = span(d, 0x34 + deps, 8 * n, &table)?;
        let mut chunks = Vec::new();
        for i in 0..n {
            chunks.push((u32le(ct, 8 * i)? as usize, u32le(ct, 8 * i + 4)? as usize));
        }
        if chunks.iter().map(|c| c.0).sum::<usize>() != rstored {
            red!("{wh} root chunks do not add up to its stored length {rstored:#x}");
        }
        (roff, rstored, rlen, chunks)
    };
    let root = pacx4_unchunk(d, roff, &chunks, rlen, &format!("{wh} root"))?;
    if !starts(&root, root_magic) {
        red!("{wh} root is not a PACx {root_version} archive");
    }
    if !contains(&root, b"Shader") {
        return Ok(vec![]); // the type tree names no shader type
    }
    let rh = span(
        &root,
        0x10,
        8,
        &format!("{label}: PACx {root_version} root header"),
    )?;
    let (trees, info) = (u32le(rh, 0)? as usize, u32le(rh, 4)? as usize);
    let mut out = vec![("root".to_string(), root.clone())];
    if info == 0 {
        return Ok(out);
    }
    let t = span(&root, 0x30 + trees, 16, &format!("{wh} block table"))?;
    let (nblocks, tab) = (u64le(t, 0)?, u64le(t, 8)?);
    // `span(root, tab, 0x20 * nb, ...)`: the whole entry array checked before any entry is read (2b67b381)
    let te = match nblocks
        .checked_mul(0x20)
        .and_then(|n| usize::try_from(n).ok())
        .zip(usize::try_from(tab).ok())
    {
        Some((n, a)) => span(&root, a, n, &format!("{wh} block entries"))?,
        None => red!(
            "{wh} block entries: {:#x} bytes at {tab:#x} lie outside the {:#x} bytes there are",
            nblocks as u128 * 0x20,
            root.len()
        ),
    };
    let mut blocks = Vec::new();
    for b in te.as_chunks::<0x20>().0 {
        blocks.push((
            u64le(b, 0)? as usize,
            u32le(b, 8)? as usize,
            u32le(b, 12)? as usize,
            u32le(b, 16)? as usize,
            u32le(b, 20)? as usize,
            u64le(b, 24)? as usize,
        ));
    }
    if 0x10 + blocks.iter().map(|b| 0x20 + 8 * b.4).sum::<usize>() != info {
        red!("{wh} block table is not {info:#x} bytes");
    }
    let mut total_decoded = root.len();
    for (i, (name, stored, ln, off, nch, cptr)) in blocks.into_iter().enumerate() {
        // a zero name pointer is an unnamed block (2b67b381); `root[name:root.find(b'\0', name)]` (no NUL: up to the last byte)
        let nm = if 0 < name && name < root.len() {
            let z = find(&root, &[0], name).unwrap_or(root.len() - 1);
            String::from_utf8_lossy(sl(&root, name, z)).into_owned()
        } else {
            i.to_string()
        };
        let mut cks = Vec::new();
        for k in 0..nch {
            let off_k = k
                .checked_mul(8)
                .and_then(|d| cptr.checked_add(d))
                .ok_or_else(|| Failure::Red(format!("{label}/{nm}: chunk {k} offset overflow")))?;
            let b = span(&root, off_k, 8, &format!("{label}/{nm}: chunk {k}"))?;
            cks.push((u32le(b, 0)? as usize, u32le(b, 4)? as usize));
        }
        if cks.iter().map(|c| c.0).sum::<usize>() != stored {
            red!("{label}/{nm}: the chunks do not add up to the block's stored length {stored:#x}");
        }
        total_decoded = total_decoded.saturating_add(ln);
        if total_decoded > inflate::MAX_DECODED {
            red!("{label}/{nm}: {}", inflate::cap_error(inflate::MAX_DECODED));
        }
        out.push((
            nm.clone(),
            pacx4_unchunk(d, off, &cks, ln, &format!("{label}/{nm}"))?,
        ));
    }
    Ok(out)
}

// ---- compressed archive members: nested zstd frames (6b352934), EMZ (d67a69af) --------------------------------------------------------

/// `EMZ`: the magic of an EMZ wrapper (Dragon Ball Xenoverse 2's shader archives)
pub const EMZ: &[u8] = b"#EMZ";

/// `nested_zstd(d, label, limit)`: one or more concatenated zstd frames, decoded within a byte budget (each frame starts with the magic: a skippable frame or trailing bytes are an error)
pub fn nested_zstd(cx: &Ctx<'_>, d: &[u8], label: &str, limit: i64) -> Res<Vec<u8>> {
    nested_zstd_capped(cx, d, label, limit, crate::inflate::MAX_DECODED)
}

/// [`nested_zstd`] with the memory cap as a parameter (the tests use a small one). `limit` is a budget derived from the stored size (256 times it), so it passes the cap for any member over
/// 4 MiB: that alone is no reason to refuse it, only a frame that declares or decodes to more than the cap is.
pub fn nested_zstd_capped(
    cx: &Ctx<'_>,
    d: &[u8],
    label: &str,
    limit: i64,
    cap: usize,
) -> Res<Vec<u8>> {
    let expand = || {
        Failure::Red(format!(
            "{label}: zstd archive members expand to more than {NEST} times the file"
        ))
    };
    let (mut out, mut rem, mut view) = (Vec::new(), limit, d);
    while !view.is_empty() {
        if !starts(view, &ZSTD_MAGIC) {
            red!("{label}: incomplete or trailing data in a nested zstd frame");
        }
        let did = zstd::dict_id(view);
        let dict = if did != 0 {
            match cx.zdicts.get(&did) {
                Some(x) => Some(x.as_slice()),
                None => red!(
                    "{label}: a frame needs zstd dictionary {did}, which Pack/ZsDic.pack.zs does not have"
                ),
            }
        } else {
            None
        };
        if let Some(declared) = zstd::frame_size(view)
            && declared as i128 > rem as i128
        {
            return Err(expand());
        }
        // below zero nothing can fit
        if rem < 0 {
            return Err(expand());
        }
        // what memory still allows over every frame; one byte more than the smaller limit is asked for, to tell "fits exactly" from "passes it"
        let room = cap.saturating_sub(out.len());
        if zstd::frame_size(view).is_some_and(|declared| declared > room as u64) {
            red!("{label}: {}", crate::inflate::cap_error(cap));
        }
        let most = (rem as u64).min(room as u64) as usize;
        // the frame's stored length from its block headers; a frame that runs past the data is not whole (`not dec.eof`)
        let Some(n) = zstd::frame_len(view, 0).filter(|&n| n <= view.len()) else {
            red!("{label}: incomplete or trailing data in a nested zstd frame");
        };
        let chunk = cx
            .zstd
            .decompress(&view[..n], dict, Some(most + 1))
            .map_err(|e| {
                if e.starts_with("zstd dictionary") {
                    Failure::Red(format!("{label}: invalid zstd dictionary {did} ({e})"))
                } else {
                    Failure::Red(format!("{label}: invalid nested zstd frame ({e})"))
                }
            })?;
        if chunk.len() as i64 > rem {
            return Err(expand());
        }
        if chunk.len() > room {
            red!("{label}: {}", crate::inflate::cap_error(cap));
        }
        rem -= chunk.len() as i64;
        out.extend_from_slice(&chunk);
        view = &view[n..];
    }
    Ok(out)
}

/// `emz_decode(d, label, limit)`: the raw Deflate stream of an EMZ wrapper (`#EMZ`, u32 at +4, u32 decoded size at +8, u32 stream offset at +0xc), within the archive budget
pub fn emz_decode(d: &[u8], label: &str, limit: i64) -> Res<Vec<u8>> {
    field_ok(d, 8, 8, &format!("{label} EMZ header"))?;
    let (size, start) = (u32le(d, 8)? as usize, u32le(d, 12)? as usize);
    if !(16 <= start && start < d.len()) {
        red!("{label}: invalid EMZ stream offset {start:#x}");
    }
    if size as i64 > limit {
        red!("{label}: EMZ expands beyond the archive byte budget");
    }
    let z = inflate::run_as_zlib(&d[start..], Wrap::Raw, Some(size + 1))
        .map_err(|e| Failure::Red(format!("{label}: invalid EMZ Deflate stream ({e})")))?;
    if z.out.len() != size || !z.eof || z.used != d.len() - start {
        red!("{label}: EMZ stream does not end at its declared size ({size} bytes)");
    }
    Ok(z.out)
}

// ---- shadercache.nx (Blind Squirrel's Unreal Engine 3 ports, bd3fc779) ----------------------------------------------------------------

/// `_zlib_header(d, at)` (4be2de4a): an RFC 1950 header at `at` (deflate, a window up to 32 KiB, the check bits)
pub fn zlib_header_at(d: &[u8], at: usize) -> bool {
    at + 2 <= d.len() && zlib_header(&d[at..])
}

/// `shadercache_nx_framing(d)` over any reader of the file's bytes (`get(offset, n)`, short at the end): the bytes before each block's stream (4: version 13, 8: version 28), or None
/// when the file is not one. The table is walked without inflating it: every stored length in range (and raw length, for v28), every block a zlib stream, the last ending at the file's end
pub fn shadercache_nx_framing_by(
    len: u64,
    get: &mut dyn FnMut(u64, usize) -> Vec<u8>,
) -> Option<u64> {
    if len < 16 {
        return None;
    }
    let h = get(0, 8);
    if h.len() < 8 {
        return None;
    }
    let (ver, count) = (
        u32::from_le_bytes(h[0..4].try_into().unwrap()),
        u32::from_le_bytes(h[4..8].try_into().unwrap()),
    );
    if !(1..=0x100).contains(&ver) || !(1..=1 << 20).contains(&count) {
        return None;
    }
    for word in [4u64, 8] {
        let (mut at, mut ok) = (8u64, true);
        for _ in 0..count {
            if at + word > len {
                ok = false;
                break;
            }
            let w = get(at, word as usize + 2);
            let stored = u32::from_le_bytes(w[0..4].try_into().unwrap()) as u64;
            if word == 8 {
                let raw = u32::from_le_bytes(w[4..8].try_into().unwrap());
                if !(1..=1 << 24).contains(&raw) {
                    ok = false;
                    break;
                }
            }
            let body = at + word;
            if stored < 8 || body + stored > len || !zlib_header_at(&w, word as usize) {
                ok = false;
                break;
            }
            at = body + stored;
        }
        if ok && at == len {
            return Some(word);
        }
    }
    None
}

/// `is_shadercache_nx(d)`
pub fn is_shadercache_nx(d: &[u8]) -> bool {
    shadercache_nx_framing_by(d.len() as u64, &mut |o, n| {
        sl(d, o as usize, o as usize + n).to_vec()
    })
    .is_some()
}

/// `shadercache_nx(d, label, need)`: the NVN graphics programs of shadercache.nx / startupshadercache.nx (BioShock Remastered v13, BioShock 2 Remastered v28): the zlib blocks joined
/// (records cross block boundaries), then records `{u32 control length (the record's own: 0x880..0x1000), u32 code length, u32, u32}`, the code area, the 0x880-byte control section
pub fn shadercache_nx(d: &[u8], label: &str, need: bool) -> Res<Vec<Shader>> {
    shadercache_nx_capped(d, label, need, inflate::MAX_DECODED)
}

fn shadercache_nx_capped(d: &[u8], label: &str, need: bool, cap: usize) -> Res<Vec<Shader>> {
    field_ok(d, 0, 8, label)?;
    let (ver, count) = (u32le(d, 0)?, u32le(d, 4)? as usize);
    let Some(word) = shadercache_nx_framing_by(d.len() as u64, &mut |o, n| {
        sl(d, o as usize, o as usize + n).to_vec()
    }) else {
        red!("{label}: {ver} version, {count} blocks that do not fill the file");
    };
    let word = word as usize;
    let mut s: Vec<u8> = Vec::new();
    let mut at = 8usize;
    for i in 0..count {
        let wh = format!("{label}: block {i} at {at:#x}");
        field_ok(d, at, 4, &wh)?;
        let stored = u32le(d, at)? as usize;
        let raw = if word == 8 {
            field_ok(d, at + 4, 4, &wh)?;
            Some(u32le(d, at + 4)? as usize)
        } else {
            None
        };
        let body = span(d, at + word, stored, &wh)?;
        if !zlib_header_at(body, 0) {
            red!("{wh}: {stored} stored bytes that are not a zlib stream");
        }
        let part = inflate::zlib_decompress(body)
            .map_err(|e| Failure::Red(format!("{wh}: invalid zlib stream ({e})")))?;
        if let Some(r) = raw
            && part.len() != r
        {
            red!(
                "{wh}: decompresses to {} bytes, its header says {r}",
                part.len()
            );
        }
        if s.len().saturating_add(part.len()) > cap {
            red!("{wh}: {}", inflate::cap_error(cap));
        }
        s.extend_from_slice(&part);
        at += word + stored;
    }
    if at != d.len() {
        red!(
            "{label}: {count} blocks end at {at:#x}, the file is {:#x} bytes",
            d.len()
        );
    }
    let mut out = Vec::new();
    let mut off = 0usize;
    while let Some(c) = find(&s, &CTL_MAGIC, off) {
        off = c + 4;
        if c + 0x708 > s.len() {
            break;
        }
        let n = u32le(&s, c + 0x704)? as usize;
        if n < 0x40 || c < n || c - n < 16 {
            continue;
        }
        let start = c - n;
        let (nctl, ncode) = (
            u32le(&s, start - 16)? as usize,
            u32le(&s, start - 12)? as usize,
        );
        if ncode != n || !(0x880..=0x1000).contains(&nctl) || c + 0x880 > s.len() {
            continue; // a control magic in code or descriptor bytes, not a record
        }
        let (code, ctl) = (&s[start..c], &s[c..c + 0x880]);
        if code[..4] != GFX_MAGIC {
            continue;
        }
        let wh = format!("{label}#NXBLK@0x{c:x}");
        let Some(st) = sph_stage(code).filter(|&st| st != St::Cs) else {
            red!("{wh}: stage None with a graphics code area");
        };
        if let Some(why) = check(st, ctl, code)? {
            red!("{wh}: {why}");
        }
        out.push(Shader::new(wh, st, ctl, code));
    }
    if out.is_empty() && need {
        red!("{label}: {ver} version, {count} blocks, no NVN record");
    }
    Ok(out)
}

// ---- MT Framework ARC, Bezel Engine BEA, Game Freak GFPAK ----------------------------------------------------------------------------

pub const MTARC: &[u8] = b"ARC\0";
pub const MTSPK: &[u8] = b"SPK\0";

/// `_zlib_header(d)`: the two bytes of a zlib header (deflate, a window up to 32 KB, the check bits)
fn zlib_header(d: &[u8]) -> bool {
    d.len() >= 2
        && d[0] & 0xf == 8
        && d[0] >> 4 <= 7
        && (d[0] as u32 * 256 + d[1] as u32).is_multiple_of(31)
}

/// `mtarc_members(d, label)`'s directory: (version, entry count, path width, extra bytes per entry), checked as the Python checks it before the first member
fn mtarc_layout(d: &[u8], label: &str) -> Res<(u16, usize, usize, usize)> {
    field_ok(d, 4, 4, label)?;
    let (ver, n) = (u16le(d, 4)?, u16le(d, 6)? as usize);
    if ver != 7 && ver != 9 {
        red!("{label}: ARC version {ver}: only versions 7 and 9 are known");
    }
    if n == 0 {
        return Ok((ver, 0, 0, 0));
    }
    let mask: u32 = if ver == 7 { 0x1fffffff } else { 0xffffffff };
    // Check every member against the end of its candidate directory and the archive; the last member need not end at EOF. Version 7 does not name the width: prefer the wide layout when both fit
    let directory_rank = |width: usize, extra: usize| -> Res<i32> {
        let step = width + 16 + extra;
        let table_end = 8 + n * step;
        if table_end > d.len() {
            return Ok(-1);
        }
        let mut has_data = false;
        let mut o = 8;
        while o < table_end {
            let (stored, size) = (u32le(d, o + width + 4)? as usize, u32le(d, o + width + 8)?);
            let offset = u32le(d, o + width + 12 + extra)? as usize;
            o += step;
            if stored == 0 && size & mask == 0 && offset == 0 {
                continue; // an empty member needs no offset
            }
            if offset < table_end || offset + stored > d.len() {
                return Ok(-1);
            }
            has_data |= stored != 0;
        }
        Ok(has_data as i32) // zero-filled padding can look like an all-empty directory
    };
    if ver == 9 {
        if directory_rank(64, 4)? < 0 {
            red!("{label}: ARC v9 has no complete directory with in-bounds members");
        }
        return Ok((ver, n, 64, 4));
    }
    let wide = directory_rank(128, 0)?;
    let width = if wide == 1 {
        128
    } else {
        let short = directory_rank(64, 0)?;
        if wide < 0 && short < 0 {
            red!("{label}: ARC v7 has no complete directory with in-bounds members");
        }
        if wide >= short { 128 } else { 64 }
    };
    Ok((ver, n, width, 0))
}

/// Member `i` of `mtarc_members(d, label)`: (path, data). The data is a zlib stream bounded to the declared length, or stored when the two lengths are equal and (version 9) it is not a
/// complete zlib stream of that length
fn mtarc_member(
    d: &[u8],
    label: &str,
    lay: (u16, usize, usize, usize),
    i: usize,
) -> Res<(String, Vec<u8>)> {
    let (ver, _, width, extra) = lay;
    let mask: u32 = if ver == 7 { 0x1fffffff } else { 0xffffffff };
    let o = 8 + i * (width + 16 + extra);
    let pb = at(d, o, width);
    let pb = pb.split(|&b| b == 0).next().unwrap_or(&[]);
    let path: String = pb.iter().map(|&b| b as char).collect(); // latin-1
    let (csz, usz) = (
        u32le(d, o + width + 4)? as usize,
        (u32le(d, o + width + 8)? & mask) as usize,
    );
    let off = u32le(d, o + width + 12 + extra)? as usize;
    let mut data = at(d, off, csz).to_vec();
    if csz != usz {
        let z = inflate::run_as_zlib(&data, inflate::Wrap::Zlib, Some(usz + 1))
            .map_err(|e| Failure::Red(format!("{label}#{path}: invalid ARC zlib stream: {e}")))?;
        if !z.eof || z.out.len() != usz {
            red!(
                "{label}#{path}: incomplete ARC zlib stream or {:#x} bytes, the entry says {usz:#x}",
                z.out.len()
            );
        }
        data = z.out;
    } else if ver == 9
        && zlib_header(&data)
        && let Ok(z) = inflate::run_as_zlib(&data, inflate::Wrap::Zlib, Some(usz + 1))
        && z.eof
        && z.used == data.len()
        && z.out.len() == usz
    {
        data = z.out;
    }
    if data.len() != usz {
        red!(
            "{label}#{path}: {:#x} bytes, the entry says {usz:#x}",
            data.len()
        );
    }
    Ok((path.replace('\\', "/"), data))
}

/// `mtspk_headed(d, c)`: the 0x20-byte shader header of Resident Evil HD Remaster's packages directly before the control section at c
fn mtspk_headed(d: &[u8], c: usize) -> Res<bool> {
    if c < 0x28 || c + 0x708 > d.len() {
        return Ok(false);
    }
    let h = c - 0x20;
    let w = |k: usize| u32le(d, h + 4 + 4 * k);
    let (total, zero, nctl, ncode, nctl2) = (w(0)?, w(3)?, w(4)?, w(5)?, w(6)?);
    Ok(at(d, h, 4) == at(d, 4, 4)
        && zero == 0
        && nctl >= 0x708
        && nctl == nctl2
        && total as u64 == nctl as u64 + ncode as u64
        && nctl == u32le(d, c + 0x20)?
        && ncode == u32le(d, c + 0x704)?)
}

/// `mtspk_headed_shaders(d, label)`: every shader a record of binding data, the 0x20-byte header, the control section and directly after it the code area; every control magic in the
/// package must belong to one
fn mtspk_headed_shaders(d: &[u8], label: &str) -> Res<Vec<Shader>> {
    let mut out = Vec::new();
    let n = count_nonoverlapping(d, &CTL_MAGIC);
    let (mut c, mut end) = (find(d, &CTL_MAGIC, 0), 8usize);
    while let Some(cc) = c {
        if cc < end + 0x20 || !mtspk_headed(d, cc)? {
            red!("{label} SPK: control section at {cc:#x} without a shader header");
        }
        let (nctl, ncode) = (u32le(d, cc - 0x0c)? as usize, u32le(d, cc - 8)? as usize);
        let g = cc + nctl;
        if ncode < 0x34 || g + ncode > d.len() || !eq_at(d, g, &GFX_MAGIC) {
            red!("{label} SPK: no graphics code area after the control at {cc:#x}");
        }
        let (ctl, code) = (&d[cc..g], &d[g..g + ncode]);
        let st = sph_stage(code);
        let why = match st {
            Some(st) => check(st, ctl, code)?.map(str::to_string),
            None => Some("no stage in the SPH".to_string()),
        };
        if let Some(w) = why {
            red!("{label} SPK @{cc:#x}: {w}");
        }
        out.push(Shader::new(
            format!("{label}#MTSPK@{cc:#x}"),
            st.unwrap(),
            ctl,
            code,
        ));
        end = g + ncode;
        c = find(d, &CTL_MAGIC, end);
    }
    if out.len() != n {
        red!(
            "{label} SPK: {n} control magics, {} shaders read",
            out.len()
        );
    }
    Ok(out)
}

/// `mtspk_shaders(d, label)`: MT Framework's shader package ('SPK\0')
pub fn mtspk_shaders(d: &[u8], label: &str) -> Res<Vec<Shader>> {
    let mut out: Vec<Shader> = Vec::new();
    let mut end: Option<usize> = None;
    let mut c = match find(d, &CTL_MAGIC, 0) {
        Some(c) => c,
        None => red!("{label} SPK: no shader control section"),
    };
    if mtspk_headed(d, c)? {
        return mtspk_headed_shaders(d, label);
    }
    field_ok(d, c + 0x704, 4, &format!("{label} SPK"))?;
    let ncode0 = u32le(d, c + 0x704)? as usize;
    // In a code-first package the next shader's code also follows this control. Its *own* code comes before it at the declared distance.
    let control_first = c < ncode0 || !eq_at(d, c - ncode0, &GFX_MAGIC);
    loop {
        if c + 0x708 > d.len() || !eq_at(d, c, &CTL_MAGIC) {
            red!("{label} SPK: no complete control header at {c:#x}");
        }
        let (nctl, ncode) = (u32le(d, c + 0x20)? as usize, u32le(d, c + 0x704)? as usize);
        let g: i64 = if control_first {
            (c + nctl) as i64
        } else {
            c as i64 - ncode as i64
        };
        let start = if control_first { c as i64 } else { g };
        if nctl < 0x708
            || g < 0
            || c + nctl > d.len()
            || g as usize + ncode > d.len()
            || !eq_at(d, g as usize, &GFX_MAGIC)
        {
            red!("{label} SPK: no matching graphics code area for control at {c:#x}");
        }
        let g = g as usize;
        if let Some(e) = end
            && start != e as i64
        {
            red!("{label} SPK: noncontiguous shader at {start:#x} after {e:#x}");
        }
        let (ctl, code) = (at(d, c, nctl), at(d, g, ncode));
        let st = sph_stage(code);
        let why = match st {
            Some(st) => check(st, ctl, code)?.map(str::to_string),
            None => Some("no stage in the SPH".to_string()),
        };
        if let Some(w) = why {
            red!("{label} SPK @{start:#x}: {w}");
        }
        out.push(Shader::new(
            format!("{label}#MTSPK@{start:#x}"),
            st.unwrap(),
            ctl,
            code,
        ));
        let e = if control_first { g + ncode } else { c + nctl };
        end = Some(e);
        if e == d.len() {
            return Ok(out);
        }
        match if control_first {
            Some(e)
        } else {
            find(d, &CTL_MAGIC, e)
        } {
            Some(nc) => c = nc,
            None => break,
        }
    }
    red!(
        "{label} SPK: last shader ends at {}, before the end of the package",
        end.unwrap_or(0)
    )
}

/// `mtarc_shaders(d, label, out)`: the shader packages of an MT Framework archive (`mtarc_members` is a generator in the Python: a member is decoded and read before the next one is decoded)
pub fn mtarc_shaders(d: &[u8], label: &str, out: &mut Vec<Shader>) -> Res<()> {
    let lay = mtarc_layout(d, label)?;
    for i in 0..lay.1 {
        let (path, m) = mtarc_member(d, label, lay, i)?;
        if starts(&m, MTSPK) {
            out.extend(mtspk_shaders(&m, &format!("{label}#{path}"))?);
        }
    }
    Ok(())
}

/// `bea_members(d, label)`: (path, data) of each entry of a NintendoWare Bezel Engine archive
pub fn bea_members(cx: &Ctx<'_>, d: &[u8], label: &str) -> Res<Vec<(String, Vec<u8>)>> {
    let (n, arr) = (u64le(d, 0x20)? as usize, u64le(d, 0x28)? as usize);
    let inline = eq_at(d, arr, b"ASST");
    let mut o = arr;
    let mut out = Vec::new();
    let mut total_decoded = 0usize;
    for i in 0..n {
        if !inline {
            let slot = i
                .checked_mul(8)
                .and_then(|d| arr.checked_add(d))
                .ok_or_else(|| Failure::Red(format!("{label}: entry {i} table offset overflow")))?;
            o = u64le(d, slot)? as usize;
        }
        if !eq_at(d, o, b"ASST") {
            red!("{label}: entry {i} @{o:#x} is not an ASST entry");
        }
        let size = if inline {
            let off_sz = o
                .checked_add(4)
                .ok_or_else(|| Failure::Red(format!("{label}: entry {i} offset overflow")))?;
            u32le(d, off_sz)? as usize
        } else {
            0x30
        };
        if size < 0x20 {
            red!("{label}: entry {i} @{o:#x} is {size:#x} bytes, shorter than an ASST entry");
        }
        let end_o = o
            .checked_add(size)
            .ok_or_else(|| Failure::Red(format!("{label}: entry {i} size overflow")))?;
        let (csz, usz) = (u32le(d, o + 0x14)? as usize, u32le(d, o + 0x18)? as usize);
        let (off, nm) = (
            u64le(d, end_o - 0x10)? as usize,
            u64le(d, end_o - 8)? as usize,
        );
        if inline {
            o = end_o;
        }
        let nl = u16le(d, nm)? as usize;
        let nm_body = nm
            .checked_add(2)
            .ok_or_else(|| Failure::Red(format!("{label}: entry {i} name offset overflow")))?;
        let path = String::from_utf8_lossy(at(d, nm_body, nl)).into_owned();
        if total_decoded.saturating_add(usz) > inflate::MAX_DECODED {
            red!(
                "{label}/{path}: {}",
                inflate::cap_error(inflate::MAX_DECODED)
            );
        }
        let mut data = at(d, off, csz).to_vec();
        if data.len() >= 4 && data[..4] == ZSTD_MAGIC {
            data = cx.zstd.decompress(&data, None, None).map_err(zstd_err)?;
        }
        if data.len() != usz {
            red!(
                "{label}/{path}: {:#x} bytes, the entry says {usz:#x}",
                data.len()
            );
        }
        total_decoded = total_decoded.saturating_add(data.len());
        out.push((path, data));
    }
    Ok(out)
}

pub const GFPAK: &[u8] = b"GFLXPACK";

/// `gfpak_members(d, label, oodle)`: (#index, data) of each entry of a Game Freak GFPAK archive.
pub fn gfpak_members(
    d: &[u8],
    label: &str,
    oodle: Option<&dyn crate::oodle::OodleDecoder>,
) -> Res<Vec<(String, Vec<u8>)>> {
    if !eq_at(d, 8, b"\0\x10\0\0") {
        red!("{label}: GFPAK version {}, not 0x1000", hex(at(d, 8, 4)));
    }
    let (n, files) = (u32le(d, 0x10)? as usize, u64le(d, 0x18)? as usize);
    let mut out = Vec::new();
    let mut total_decoded = 0usize;
    for i in 0..n {
        let b = i
            .checked_mul(0x18)
            .and_then(|d| files.checked_add(d))
            .ok_or_else(|| Failure::Red(format!("{label}: GFPAK entry {i} offset overflow")))?;
        let (ct, usz, csz, off) = (
            u16le(d, b + 2)?,
            u32le(d, b + 4)? as usize,
            u32le(d, b + 8)? as usize,
            u64le(d, b + 16)? as usize,
        );
        if total_decoded.saturating_add(usz) > inflate::MAX_DECODED {
            red!("{label}#{i}: {}", inflate::cap_error(inflate::MAX_DECODED));
        }
        let raw = at(d, off, csz);
        let data: Vec<u8> = match ct {
            2 => {
                let mut buf = lz4_buffer(usz)?;
                let k = lz4_flex::block::decompress_into(raw, &mut buf)
                    .map_err(|e| Failure::Red(format!("LZ4BlockError: {e}")))?;
                buf.truncate(k);
                buf
            }
            1 => inflate::zlib_decompress(raw).map_err(zerr)?,
            0 => raw.to_vec(),
            3 => match oodle {
                Some(dec) => dec
                    .decode(raw, usz, false)
                    .map_err(|e| Failure::Red(format!("{label}#{i} Oodle: {e}")))?,
                None => unsupported!(
                    "Oodle Kraken (GFPAK entry {i} of {label}: the game's own decoder in the Mac host)"
                ),
            },
            _ => red!("{label}: entry {i} has compression {ct}, which this reader does not decode"),
        };
        if data.len() != usz {
            red!(
                "{label}#{i}: {:#x} bytes, the entry says {usz:#x}",
                data.len()
            );
        }
        total_decoded = total_decoded.saturating_add(data.len());
        out.push((format!("#{i}"), data));
    }
    Ok(out)
}

// ---- Criterion bnd2, Heaps PAK -----------------------------------------------------------------------------------------------------

/// `BND2_LAYOUTS`: version -> (blocks per resource, entry size): 2 in Burnout Paradise Remastered, 3 in Need for Speed: Hot Pursuit Remastered
fn bnd2_layout(ver: usize) -> (usize, usize) {
    match ver {
        2 => (3, 0x40),
        3 => (4, 0x50),
        _ => (0, 0),
    }
}

/// One BND2 resource: (id, flags, index, bytes).
pub type Bnd2Resource = (u64, u32, usize, Vec<u8>);

/// `bnd2_resources(d, label)`: the resources of a Criterion Bundle 2 → [(resource ID, type, block, data)]. The version sets the number of blocks a resource has, B (3 or 4), and every offset
/// after the first array follows from it: header +0x04 version, +0x10 entry count, +0x14 entry table offset, +0x18 B block data offsets (u32), then the flags (bit 0: zlib-compressed);
/// an entry (0x40 bytes in v2, 0x50 in v3): +0x00 resource ID u64, +0x10 B uncompressed sizes, then B sizes on disk, then B offsets, then the import offset and the type ID
pub fn bnd2_resources(d: &[u8], label: &str) -> Res<Vec<Bnd2Resource>> {
    field_ok(d, 4, 20, &format!("{label}: bnd2 header"))?;
    let g = |i: usize| u32le(d, 4 + 4 * i).map(|v| v as usize);
    let (ver, cnt, eoff) = (g(0)?, g(3)?, g(4)?);
    let (blocks, entry) = bnd2_layout(ver);
    let table_end = eoff + cnt * entry;
    if blocks == 0 || eoff < 0x30 || table_end > d.len() {
        red!(
            "{label}: bnd2 version {ver} with {cnt} entries at {eoff:#x} is not a layout this reader knows"
        );
    }
    field_ok(d, 0x18, 4 * (blocks + 1), &format!("{label}: bnd2 header"))?;
    let datoff: Vec<usize> = (0..blocks)
        .map(|k| u32le(d, 0x18 + 4 * k).map(|v| v as usize))
        .collect::<Res<_>>()?;
    let flags = u32le(d, 0x18 + 4 * blocks)? as usize;
    let mut out = Vec::new();
    let mut total_out = 0usize;
    for i in 0..cnt {
        let e = eoff + i * entry;
        let rid = u64le(d, e)?;
        let typ = u32le(d, e + 0x14 + 12 * blocks)?;
        let arr = |a: usize| -> Res<Vec<usize>> {
            (0..blocks)
                .map(|k| u32le(d, e + 0x10 + 4 * blocks * a + 4 * k).map(|v| v as usize))
                .collect()
        };
        let (unpacked, sizes, offs) = (arr(0)?, arr(1)?, arr(2)?);
        for k in 0..blocks {
            let n = sizes[k] & 0x0FFF_FFFF;
            let expected = unpacked[k] & 0x0FFF_FFFF;
            let wh = format!("{label}: bnd2 resource {rid:016x} block {k}");
            if n == 0 {
                if expected != 0 {
                    red!("{wh}: declares {expected} bytes and has none stored");
                }
                continue;
            }
            let start = datoff[k] + offs[k];
            if start < table_end {
                red!("{wh}: its data at {start:#x} starts inside the resource table");
            }
            let mut raw = span(d, start, n, &wh)?.to_vec();
            if flags & 1 != 0 {
                if total_out.saturating_add(expected) > crate::inflate::MAX_DECODED {
                    red!("{}", crate::inflate::cap_error(crate::inflate::MAX_DECODED));
                }
                let z = zlibx::decompress(&raw, Some(expected + 1))
                    .map_err(|e| Failure::Red(format!("{wh}: damaged zlib stream ({e})")))?;
                if !z.eof || z.out.len() != expected {
                    red!(
                        "{wh}: incomplete zlib stream or decompressed size differs from declared size {expected}"
                    );
                }
                raw = z.out;
            } else if raw.len() != expected {
                red!("{wh}: stored size differs from declared size {expected}");
            }
            total_out = total_out.saturating_add(raw.len());
            if total_out > crate::inflate::MAX_DECODED {
                red!("{}", crate::inflate::cap_error(crate::inflate::MAX_DECODED));
            }
            out.push((rid, typ, k, raw));
        }
    }
    Ok(out)
}

pub fn bnd2_shaders(d: &[u8], label: &str) -> Res<Vec<Shader>> {
    let mut found = Vec::new();
    for (rid, typ, k, r) in bnd2_resources(d, label)? {
        if contains(&r, &GLSLC_MAGIC) {
            found.extend(crate::glslc::glslc_shaders(
                &r,
                &format!("{label}/{rid:016x}.{typ:x}.{k}"),
                false,
                &[],
            )?);
        }
    }
    Ok(found)
}

/// Python's `base64.b64decode(s)` for text matching `[A-Za-z0-9+/]+={0,2}`
pub fn b64decode(s: &[u8]) -> Result<Vec<u8>, String> {
    let pads = s.iter().rev().take_while(|&&c| c == b'=').count();
    let body = &s[..s.len() - pads];
    if !(body.len() + pads).is_multiple_of(4) {
        return Err("Incorrect padding".into());
    }
    if body.len() % 4 == 1 {
        return Err("Invalid base64-encoded string: number of data characters cannot be 1 more than a multiple of 4".into());
    }
    let val = |c: u8| -> u32 {
        match c {
            b'A'..=b'Z' => (c - b'A') as u32,
            b'a'..=b'z' => (c - b'a') as u32 + 26,
            b'0'..=b'9' => (c - b'0') as u32 + 52,
            b'+' => 62,
            _ => 63,
        }
    };
    let mut out = Vec::with_capacity(body.len() * 3 / 4);
    for ch in body.chunks(4) {
        let mut n = 0u32;
        for &c in ch {
            n = n << 6 | val(c);
        }
        n <<= 6 * (4 - ch.len()) as u32;
        let b = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        out.extend_from_slice(&b[..(ch.len() * 6 / 8)]);
    }
    Ok(out)
}

pub const HEAPS_CACHE: &str = "shaders.cache.nx";

/// `heaps_pak_files(f)`: the files of a Heaps PAK archive, open at +0 → [(path, offset in the archive, size)], or None when it is not one
pub fn heaps_pak_files(src: &dyn crate::source::Source) -> Res<Option<Vec<(String, u64, u32)>>> {
    let head = src
        .read(0, 12)
        .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
    if head.len() < 12 || &head[..3] != b"PAK" || head[3] > 1 {
        return Ok(None);
    }
    let (size, dsize) = (i32le(&head, 4)?, i32le(&head, 8)?);
    if !(12 < size && size <= 1 << 28) || dsize < 0 {
        return Ok(None);
    }
    let size = size as usize;
    let h = src
        .read(12, size - 12)
        .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
    let mut out = Vec::new();
    fn entry(
        h: &[u8],
        p: usize,
        path: &str,
        size: usize,
        out: &mut Vec<(String, u64, u32)>,
        depth: usize,
    ) -> Option<usize> {
        if depth > 200 {
            return None;
        }
        let n = *h.get(p)? as usize;
        let name = std::str::from_utf8(h.get(p + 1..p + 1 + n)?).ok()?;
        let fl = *h.get(p + 1 + n)?;
        let mut p = p + n + 2;
        let path = if name.is_empty() {
            path.to_string()
        } else {
            format!("{path}/{name}")
        };
        if fl & 1 != 0 {
            let cnt = i32::from_le_bytes(h.get(p..p + 4)?.try_into().ok()?);
            p += 4;
            for _ in 0..cnt.max(0) {
                p = entry(h, p, &path, size, out, depth + 1)?;
            }
            return Some(p);
        }
        let pos: i64 = if fl & 2 != 0 {
            let v = f64::from_le_bytes(h.get(p..p + 8)?.try_into().ok()?);
            p += 8;
            v as i64
        } else {
            let v = i32::from_le_bytes(h.get(p..p + 4)?.try_into().ok()?);
            p += 4;
            v as i64
        };
        let n = i32::from_le_bytes(h.get(p..p + 4)?.try_into().ok()?);
        let at = (size as i64).checked_add(pos).filter(|v| *v >= 0)?;
        out.push((path, at as u64, n as u32));
        Some(p + 8)
    }
    let end = match entry(&h, if head[3] != 0 { 64 } else { 0 }, "", size, &mut out, 0) {
        Some(e) => e,
        None => return Ok(None),
    };
    Ok(if eq_at(&h, end, b"DATA") {
        Some(out)
    } else {
        None
    })
}

/// `heaps_shaders(d, label)`: Heaps' hxsl.CacheFile for the Switch: a GLSL that was compiled ends with a comment holding the base64 of its GLSLC output, `//BIN=<base64>#`
pub fn heaps_shaders(d: &[u8], label: &str) -> Res<Vec<Shader>> {
    let mut found = Vec::new();
    for m in find_all(d, b"//BIN=") {
        let s = m + 6;
        let mut e = s;
        while e < d.len() && (d[e].is_ascii_alphanumeric() || d[e] == b'+' || d[e] == b'/') {
            e += 1;
        }
        if e == s {
            continue;
        }
        let mut pe = e;
        while pe < d.len() && pe < e + 2 && d[pe] == b'=' {
            pe += 1;
        }
        if d.get(pe) != Some(&b'#') {
            continue;
        }
        let bin = b64decode(&d[s..pe]).map_err(|e| Failure::Red(format!("binascii.Error: {e}")))?;
        found.extend(crate::glslc::glslc_shaders(
            &bin,
            &format!("{label}@{m:#x}"),
            false,
            &[],
        )?);
    }
    if found.is_empty() {
        red!("{label}: no GLSLC output in //BIN= comments");
    }
    Ok(found)
}

// ---- Koei Tecmo's chunked zlib ---------------------------------------------------------------------------------------------------

/// `kt_gz(d)`: the older KTGL's chunked zlib → the inflated data, or None when d is not in that form
pub fn kt_gz(d: &[u8]) -> Option<Vec<u8>> {
    kt_gz_capped(d, inflate::MAX_DECODED)
}

fn kt_gz_capped(d: &[u8], cap: usize) -> Option<Vec<u8>> {
    if d.len() < 16 {
        return None;
    }
    let (cs, n, tot) = (
        u32le(d, 0).ok()? as usize,
        u32le(d, 4).ok()? as usize,
        u32le(d, 8).ok()? as usize,
    );
    if cs < 0x10000 || cs & (cs - 1) != 0 || n == 0 || n != tot.div_ceil(cs) || 12 + 4 * n > d.len()
    {
        return None;
    }
    let mut sizes = Vec::new();
    for i in 0..n {
        sizes.push(u32le(d, 12 + 4 * i).ok()? as usize);
    }
    let mut o = (12 + 4 * n + 0x7f) & !0x7f;
    let mut out = Vec::new();
    for (i, &s) in sizes.iter().enumerate() {
        if o > d.len() || s > d.len() - o {
            return None;
        }
        if s == cs.min(tot - i * cs) {
            if out.len().saturating_add(s) > cap {
                return None;
            }
            out.extend_from_slice(&d[o..o + s]);
        } else {
            if s < 4 {
                return None;
            }
            let ln = u32le(d, o).ok()? as usize;
            if ln > s - 4 {
                return None;
            }
            let part = inflate::zlib_decompress(at(d, o + 4, ln)).ok()?;
            if out.len().saturating_add(part.len()) > cap {
                return None;
            }
            out.extend_from_slice(&part);
        }
        o = (o + s + 0x7f) & !0x7f;
    }
    Some(out)
}

/// `gust_gz(d)`: Gust's chunked zlib → the inflated data, or None when d is not in that form
pub fn gust_gz(d: &[u8]) -> Option<Vec<u8>> {
    gust_gz_capped(d, inflate::MAX_DECODED)
}

fn gust_gz_capped(d: &[u8], cap: usize) -> Option<Vec<u8>> {
    let (mut o, mut out) = (0usize, Vec::new());
    while o + 4 <= d.len() {
        let n = u32le(d, o).ok()? as usize;
        o += 4;
        if n == 0 {
            return if !out.is_empty() && o == d.len() {
                Some(out)
            } else {
                None
            };
        }
        if n > d.len() - o || d[o] != 0x78 {
            return None;
        }
        let z = inflate::run_capped(
            &d[o..o + n],
            Wrap::Zlib,
            None,
            cap.saturating_sub(out.len()),
        )
        .ok()?;
        if !z.eof || z.used != n {
            return None;
        }
        if out.len().saturating_add(z.out.len()) > cap {
            return None;
        }
        out.extend_from_slice(&z.out);
        o += n;
    }
    None
}

/// `ktgl_zl(d)` (2b67b381): Team Ninja's `.ZL_` files (Marvel Ultimate Alliance 3): a u32 inflated length, then [`gust_gz`]'s chunks up to a zero length → the inflated data, or None when
/// d is not in that form or its length disagrees
pub fn ktgl_zl(d: &[u8]) -> Option<Vec<u8>> {
    if d.len() < 9 || d[8] != 0x78 {
        return None;
    }
    let z = gust_gz(&d[4..])?;
    (z.len() == u32le(d, 0).ok()? as usize).then_some(z)
}

/// `kt_shaders(d, label, out)`: Three Houses' KTGL: every inflated file or entry is searched for GLSLC outputs, and its SARC archives for BNSH
pub fn kt_shaders(cx: &Ctx<'_>, d: &[u8], label: &str, out: &mut Vec<Shader>) -> Res<()> {
    let z = kt_gz(d);
    let d: &[u8] = z.as_deref().unwrap_or(d);
    if contains(d, &GLSLC_MAGIC) {
        out.extend(crate::glslc::glslc_shaders(d, label, false, &[])?);
    }
    if starts(d, b"SARC") || contains(d, b"BNSH\0\0\0\0") {
        crate::scan::scan_blob(cx, d, label, out, 0, None)?;
    }
    Ok(())
}

// ---- Monolith ------------------------------------------------------------------------------------------------------------------

/// `xbc_data(d, off)`: an XBC1 stream: 48-byte header, stored / zlib / zstd payload → (decoded bytes, end), or None for bytes that merely resemble a header
fn xbc_data(cx: &Ctx<'_>, d: &[u8], off: usize) -> Res<Option<(Vec<u8>, usize)>> {
    if off + 48 > d.len() || !eq_at(d, off, b"xbc1") {
        return Ok(None);
    }
    let (kind, raw, size) = (
        u32le(d, off + 4)?,
        u32le(d, off + 8)? as usize,
        u32le(d, off + 12)? as usize,
    );
    if !matches!(kind, 0 | 1 | 3) || size == 0 || off + 48 + size > d.len() {
        return Ok(None);
    }
    let data = &d[off + 48..off + 48 + size];
    let data: Vec<u8> = match kind {
        1 => inflate::zlib_decompress(data).map_err(zerr)?,
        3 => cx.zstd.decompress(data, None, None).map_err(zstd_err)?,
        _ => data.to_vec(),
    };
    if data.len() != raw {
        red!(
            "XBC1 @{off:#x}: expected {raw} bytes, decoded {}",
            data.len()
        );
    }
    Ok(Some((data, off + 48 + size)))
}

/// `monolith_cmp_data(d, off)`: Firehawk effect archives: cmp\0zlib, stored/raw sizes, zlib payload
fn monolith_cmp_data(d: &[u8], off: usize) -> Res<Option<(Vec<u8>, usize)>> {
    if off + 16 > d.len() || !eq_at(d, off, b"cmp\0zlib") {
        return Ok(None);
    }
    let (size, raw) = (u32le(d, off + 8)? as usize, u32le(d, off + 12)? as usize);
    if size == 0 || size > d.len() - off - 16 {
        return Ok(None);
    }
    let z = inflate::run(&d[off + 16..off + 16 + size], Wrap::Zlib, None)
        .map_err(|e| Failure::Red(format!("cmp zlib @{off:#x}: damaged payload ({e})")))?;
    if !z.eof || z.used != size || z.out.len() != raw {
        red!("cmp zlib @{off:#x}: payload does not match stored/raw sizes");
    }
    Ok(Some((z.out, off + 16 + size)))
}

/// `monolith_shaders(d, label, out)`: decoded archive entries and their XBC1 streams, without relying on extensions
pub fn monolith_shaders(
    cx: &Ctx<'_>,
    d: &[u8],
    label: &str,
    out: &mut Vec<Shader>,
    depth: usize,
) -> Res<()> {
    if depth > 64 {
        red!("{label}: XBC1 streams nest too deep");
    }
    // an NDSR pack (the upscaler's networks; d9a70339): Xenoblade Chronicles 2's Switch 2 Edition keeps /monolib/shader/ndsr.pck as an XBC1 member of bf2.ard, whose decoded payload
    // comes back here
    if starts(d, b"NDSR") {
        out.extend(crate::nvn::ndsr_shaders(cx, d, label)?);
        return Ok(());
    }
    let mut pos = 0usize;
    let mut compressed: Vec<(usize, usize)> = Vec::new();
    let mut markers: Vec<(usize, bool, usize)> = Vec::new();
    for (magic, xbc) in [(&b"xbc1"[..], true), (&b"cmp\0zlib"[..], false)] {
        for m in find_all(d, magic) {
            markers.push((m, xbc, magic.len()));
        }
    }
    markers.sort();
    for (off, xbc, size) in markers {
        if off < pos {
            continue;
        }
        let result = if xbc {
            xbc_data(cx, d, off)?
        } else {
            monolith_cmp_data(d, off)?
        };
        match result {
            None => pos = off + size,
            Some((data, end)) => {
                pos = end;
                compressed.push((off, pos));
                monolith_shaders(
                    cx,
                    &data,
                    &format!("{label}#{}@{off:#x}", if xbc { "XBC1" } else { "cmp-zlib" }),
                    out,
                    depth + 1,
                )?;
            }
        }
    }
    let mut ci = 0usize;
    for base in find_all(d, b"HCPS") {
        while ci < compressed.len() && compressed[ci].1 <= base {
            ci += 1;
        }
        if ci < compressed.len() && compressed[ci].0 <= base {
            continue; // a zstd literal is not a decoded container
        }
        if base + 8 <= d.len() && matches!(u32le(d, base + 4)?, 1000 | 1010) {
            out.extend(hcps_shaders(d, base, label)?);
        }
    }
    // Effect asset packs keep complete GLSLC outputs alongside HCPS programs
    out.extend(crate::glslc::glslc_shaders(d, label, false, &compressed)?);
    Ok(())
}

// ---- Zs dictionaries --------------------------------------------------------------------------------------------------------------

/// `zs_dicts(romfs)`'s decoding of `Pack/ZsDic.pack.zs`: a SARC (itself plain zstd) of `*.zsdic` files → {ID: dictionary}
pub fn zs_dicts_from(zstd_impl: &dyn crate::zstd::Zstd, file: &[u8]) -> Res<HashMap<u32, Vec<u8>>> {
    let d = zstd_impl.decompress(file, None, None).map_err(zstd_err)?;
    let mut out = HashMap::new();
    for (_, m) in sarc_members(&d, "/Pack/ZsDic.pack.zs")? {
        if m.len() >= 4 && m[..4] == [0x37, 0xa4, 0x30, 0xec] {
            out.insert(u32le(m, 4)?, m.to_vec());
        }
    }
    Ok(out)
}

// ---- XNB -----------------------------------------------------------------------------------------------------------------------

/// `xnb_decompress(d, first_block)`: the decompressed content of a compressed XNB (flags 0x80 LZX, 0x40 LZ4)
pub fn xnb_decompress(d: &[u8], _label: &str, first_block: bool) -> Res<Vec<u8>> {
    let dec_size = u32le(d, 10)? as usize;
    let body = sl(d, 14, u32le(d, 6)? as usize);
    if d[5] & 0x80 != 0 {
        return crate::lzx::xnb_lzx_decompress(body, dec_size, first_block);
    }
    if d[5] & 0x40 != 0 {
        let mut buf = lz4_buffer(dec_size)?;
        let k = lz4_flex::block::decompress_into(body, &mut buf)
            .map_err(|e| Failure::Red(format!("LZ4BlockError: {e}")))?;
        buf.truncate(k);
        return Ok(buf);
    }
    Ok(sl(d, 14, d.len()).to_vec())
}

// ---- Koei Tecmo RDB (IDRK / PDRK), UbiArt IPK, Double Eleven packs ---------------------------------------------------------------------

pub const IDRK: &[u8] = b"IDRK0000";
pub const PDRK: &[u8] = b"PDRK0000";

/// Koei Tecmo KTGL `type_info_ktid` hashes (IDRK header offset +0x28) of binary asset types that have their own
/// dedicated 4-byte magic and can never hold `_S2G` (`0x7bcd279f`) or `_DOK` (`0x20a6a0bb`) shaders.
/// Skipping these during shader scanning avoids decompressing tens of thousands of textures, models, animations
/// and audio streams in giant RDBs (e.g. Pokopia: ~40k non-shader entries / ~2.1 GB skipped).
pub const fn is_known_non_shader_ktid(t_ktid: u32) -> bool {
    matches!(
        t_ktid,
        0x6fa9_1671 // G1A / G2A (_A1G / _A2G animations)
            | 0xafbe_c60c // G1T (GT1G textures)
            | 0x563b_def1 // G1M (_M1G 3D models)
            | 0xb097_d41f // G1FX (XF1G particle effects)
            | 0xbbd3_9f2d // SRSA (ASRS KTSR sound archive)
            | 0x0d34_474d // SRST (TSRS KTSR streaming audio)
            | 0x786d_cd84 // G1N (_N1G)
            | 0xb163_0f51 // KGR (_RGK)
            | 0x4d01_02ac // G1EM (ME1G)
            | 0x5473_8c76 // G1CO (OC1G)
            | 0x27bc_54b7 // RIGB (BGIR)
    )
}

fn idrk_entries_filtered(
    src: &dyn crate::source::Source,
    skip_non_shaders: bool,
) -> Res<Vec<(u64, u64, u32)>> {
    let io = |e: std::io::Error| Failure::Red(format!("OSError: {e}"));
    let len = src.len();
    let (mut o, mut out) = (0u64, Vec::new());
    // Python's integers never wrap: an `o` past `u64::MAX - 0x30` simply ends the scan.
    while o.checked_add(0x30).is_some_and(|e| e <= len) {
        let mut hdr = src.read(o, 0x30).map_err(io)?;
        if hdr.len() < 8 || &hdr[..8] != IDRK {
            // Entries are padded to 16 bytes: look there before the chunked search, which reads a whole chunk.
            let pad = src.read(o, 0x40).map_err(io)?;
            if let Some(p) = pad.windows(8).position(|w| w == IDRK) {
                o += p as u64;
                hdr = src.read(o, 0x30).map_err(io)?;
            } else {
                match crate::source::find_from(src, IDRK, o).map_err(io)? {
                    Some(p) => {
                        o = p;
                        hdr = src.read(o, 0x30).map_err(io)?;
                    }
                    None => return Ok(out),
                }
            }
        }
        if hdr.len() < 0x30 {
            return Err(short("idrk"));
        }
        let (esz, csz) = (u64le(&hdr, 0x08)?, u64le(&hdr, 0x10)?);
        let t_ktid = u32le(&hdr, 0x28)?;
        let flags = u32le(&hdr, 0x2c)?;
        let Some(end) = o.checked_add(esz) else {
            red!("IDRK entry at {o:#x} of length {esz:#x} wraps past u64");
        };
        if !skip_non_shaders || !is_known_non_shader_ktid(t_ktid) {
            out.push((end.saturating_sub(csz), end, flags));
        }
        o = end;
        if esz == 0 {
            red!("IDRK entry of length 0 at {o:#x}");
        }
    }
    Ok(out)
}

/// `idrk_entries(d)` over a source: (start of the stored data, its end, flags) of each entry. `find` of the next entry's magic goes in chunks.
pub fn idrk_entries(src: &dyn crate::source::Source) -> Res<Vec<(u64, u64, u32)>> {
    idrk_entries_filtered(src, false)
}

/// Like [`idrk_entries`], but omits entries whose `type_info_ktid` is a known non-shader KTGL asset type.
pub fn idrk_shader_entries(src: &dyn crate::source::Source) -> Res<Vec<(u64, u64, u32)>> {
    idrk_entries_filtered(src, true)
}

/// `idrk_data(d, a, b, flags, head)`: an entry's data (head: only the first bytes)
pub fn idrk_data(
    src: &dyn crate::source::Source,
    a: u64,
    b: u64,
    flags: u32,
    head: Option<usize>,
) -> Res<Vec<u8>> {
    idrk_data_capped(src, a, b, flags, head, inflate::MAX_DECODED)
}

fn idrk_data_capped(
    src: &dyn crate::source::Source,
    mut a: u64,
    b: u64,
    flags: u32,
    head: Option<usize>,
    cap: usize,
) -> Res<Vec<u8>> {
    let io = |e: std::io::Error| Failure::Red(format!("OSError: {e}"));
    let (new, lz4b) = (flags & 0x400000 != 0, flags & 0x500000 == 0x500000);
    if flags & 0x500000 == 0 {
        let end = match head {
            Some(h) if h != 0 => b.min(a.saturating_add(h as u64)),
            _ => b,
        };
        return src.read(a, end.saturating_sub(a) as usize).map_err(io);
    }
    let hdr_len: u64 = if new { 10 } else { 4 };
    let mut out: Vec<u8> = Vec::new();
    while b.saturating_sub(a) >= hdr_len {
        let cs = if new {
            u16le(&src.read(a, 2).map_err(io)?, 0)? as u64
        } else {
            u32le(&src.read(a, 4).map_err(io)?, 0)? as u64
        };
        a += hdr_len;
        if cs == 0 {
            break;
        }
        if cs > b - a {
            red!("IDRK chunk at {a:#x} of length {cs:#x} exceeds entry end {b:#x}");
        }
        if cs > inflate::MAX_DECODED as u64 {
            red!("{}", inflate::cap_error(inflate::MAX_DECODED));
        }
        let raw = src.read(a, cs as usize).map_err(io)?;
        let r: Vec<u8>;
        if lz4b {
            let mut buf = vec![0u8; 0x4000];
            let k = lz4_flex::block::decompress_into(&raw, &mut buf)
                .map_err(|e| Failure::Red(format!("LZ4BlockError: {e}")))?;
            buf.truncate(k);
            if let Some(h) = head.filter(|&h| h != 0) {
                return Ok(buf[..h.min(buf.len())].to_vec());
            }
            r = buf;
        } else if let Some(h) = head.filter(|&h| h != 0) {
            let z = inflate::run(at(&raw, 0, 1024.min(cs as usize)), Wrap::Zlib, Some(h))
                .map_err(zerr)?;
            return Ok(z.out);
        } else {
            r = inflate::zlib_decompress(&raw).map_err(zerr)?;
        }
        if out.len().saturating_add(r.len()) > cap {
            red!("{}", inflate::cap_error(cap));
        }
        out.extend_from_slice(&r);
        a += cs;
    }
    Ok(out)
}

fn is_idrk_shader_magic(head: &[u8]) -> bool {
    head.len() >= 4 && (&head[..4] == b"_S2G" || &head[..4] == b"_DOK")
}

/// Reads and decompresses an IDRK entry only if its payload starts with `_S2G` or `_DOK`.
/// Unlike calling `idrk_data(..., Some(4))` followed by `idrk_data(..., None)`, chunk 0 is read
/// from disk once (and for LZ4B, decompressed only once).
pub fn idrk_data_if_shader(
    src: &dyn crate::source::Source,
    a: u64,
    b: u64,
    flags: u32,
) -> Res<Option<Vec<u8>>> {
    idrk_data_if_shader_capped(src, a, b, flags, inflate::MAX_DECODED)
}

fn idrk_data_if_shader_capped(
    src: &dyn crate::source::Source,
    mut a: u64,
    b: u64,
    flags: u32,
    cap: usize,
) -> Res<Option<Vec<u8>>> {
    let io = |e: std::io::Error| Failure::Red(format!("OSError: {e}"));
    let (new, lz4b) = (flags & 0x400000 != 0, flags & 0x500000 == 0x500000);
    if flags & 0x500000 == 0 {
        let len = b.saturating_sub(a);
        if len < 4 {
            return Ok(None);
        }
        let head = src.read(a, 4).map_err(io)?;
        if !is_idrk_shader_magic(&head) {
            return Ok(None);
        }
        return src.read(a, len as usize).map_err(io).map(Some);
    }
    let hdr_len: u64 = if new { 10 } else { 4 };
    let mut out: Vec<u8> = Vec::new();
    let mut first = true;
    while b.saturating_sub(a) >= hdr_len {
        let cs = if new {
            u16le(&src.read(a, 2).map_err(io)?, 0)? as u64
        } else {
            u32le(&src.read(a, 4).map_err(io)?, 0)? as u64
        };
        a += hdr_len;
        if cs == 0 {
            break;
        }
        if cs > b - a {
            red!("IDRK chunk at {a:#x} of length {cs:#x} exceeds entry end {b:#x}");
        }
        if cs > inflate::MAX_DECODED as u64 {
            red!("{}", inflate::cap_error(inflate::MAX_DECODED));
        }
        let raw = src.read(a, cs as usize).map_err(io)?;
        if lz4b {
            let mut buf = vec![0u8; 0x4000];
            let k = lz4_flex::block::decompress_into(&raw, &mut buf)
                .map_err(|e| Failure::Red(format!("LZ4BlockError: {e}")))?;
            buf.truncate(k);
            if first {
                if !is_idrk_shader_magic(&buf) {
                    return Ok(None);
                }
                out.reserve(b.saturating_sub(a).min(256 << 10) as usize);
                first = false;
            }
            if out.len().saturating_add(buf.len()) > cap {
                red!("{}", inflate::cap_error(cap));
            }
            out.extend_from_slice(&buf);
        } else {
            if first {
                let z = inflate::run(at(&raw, 0, 1024.min(cs as usize)), Wrap::Zlib, Some(4))
                    .map_err(zerr)?;
                if !is_idrk_shader_magic(&z.out) {
                    return Ok(None);
                }
                out.reserve(b.saturating_sub(a).min(256 << 10) as usize);
                first = false;
            }
            let r = inflate::zlib_decompress(&raw).map_err(zerr)?;
            if out.len().saturating_add(r.len()) > cap {
                red!("{}", inflate::cap_error(cap));
            }
            out.extend_from_slice(&r);
        }
        a += cs;
    }
    if first { Ok(None) } else { Ok(Some(out)) }
}

/// `idrk_entries_shaders`: G2S containers and bare GLSLC outputs in a slice of Koei Tecmo RDB entries
pub fn idrk_entries_shaders(
    src: &dyn crate::source::Source,
    entries: &[(u64, u64, u32)],
    label: &str,
    out: &mut Vec<Shader>,
) -> Res<()> {
    for &(a, b, flags) in entries {
        if let Some(data) = idrk_data_if_shader(src, a, b, flags)? {
            out.extend(crate::glslc::glslc_shaders(
                &data,
                &format!("{label}#IDRK@{a:#x}"),
                false,
                &[],
            )?);
        }
    }
    Ok(())
}

/// `idrk_shaders(path, label, out)`: G2S containers and bare GLSLC outputs in the entries of a Koei Tecmo RDB file
pub fn idrk_shaders(
    src: &dyn crate::source::Source,
    label: &str,
    out: &mut Vec<Shader>,
) -> Res<()> {
    let entries = idrk_shader_entries(src)?;
    idrk_entries_shaders(src, &entries, label, out)
}

/// `ipk_shaders(path, rel, out)`: the `.fxb` effect files of a UbiArt IPK archive (big-endian; version 7: a 0x38-byte header, directory then name; version 5 (e0c30043, Just Dance 2022): a
/// 0x30-byte header, name then directory), each scanned like a file
pub fn ipk_shaders(
    cx: &Ctx<'_>,
    src: &dyn crate::source::Source,
    rel: &str,
    out: &mut Vec<Shader>,
) -> Res<()> {
    let io = |e: std::io::Error| Failure::Red(format!("OSError: {e}"));
    let label = format!("/{rel}");
    let mut h = src.read(0, 0x30).map_err(io)?;
    if h.len() < 0x30 {
        red!(
            "{label}: {} bytes, shorter than a UbiArt IPK header (0x30)",
            h.len()
        );
    }
    let (ver, plat, base, n) = (
        u32be(&h, 4)?,
        u32be(&h, 8)?,
        u32be(&h, 12)? as u64,
        u32be(&h, 16)? as usize,
    );
    if ver != 5 && ver != 7 {
        red!("{label}: UbiArt IPK version {ver} (only versions 5 and 7 are read)");
    }
    let hdr_len: u64 = if ver == 5 { 0x30 } else { 0x38 };
    if hdr_len > 0x30 {
        h.extend(src.read(0x30, (hdr_len - 0x30) as usize).map_err(io)?);
        if (h.len() as u64) < hdr_len {
            red!(
                "{label}: {} bytes, shorter than a UbiArt IPK header ({hdr_len:#x})",
                h.len()
            );
        }
    }
    if base < hdr_len || base > src.len() {
        red!("{label}: the IPK header puts its data at {base:#x}, outside the file");
    }
    let table_len = (base - hdr_len) as usize;
    if table_len > inflate::MAX_DECODED {
        red!("{label}: {}", inflate::cap_error(inflate::MAX_DECODED));
    }
    let t = src.read(hdr_len, table_len).map_err(io)?;
    if t.len() as u64 != base - hdr_len {
        red!("{label}: the IPK header puts its data at {base:#x}, outside the file");
    }
    let latin1 = |b: &[u8]| -> String { b.iter().map(|&c| c as char).collect() };
    // Version 7 on platform 12 (Valiant Hearts) repeats the file count at +0x38
    // instead of +0x34. Check the platform too: a single entry's offset count can also be 1.
    let mut p = if ver == 7
        && plat == 12
        && h.get(0x34..0x38) == Some(&[0, 0, 0, 0][..])
        && t.get(..4) == h.get(0x10..0x14)
    {
        4usize
    } else {
        0usize
    };
    for i in 0..n {
        // `struct.error` (an unpack past the table, or one of the reader's own length checks) is the one red line below
        let r = (|| -> Option<(String, u32, u32, u64)> {
            let (noff, size, csize) = (
                u32be(&t, p).ok()? as usize,
                u32be(&t, p + 4).ok()?,
                u32be(&t, p + 8).ok()?,
            );
            p += 20;
            if p + 8 * noff > t.len() {
                return None; // offset list truncated
            }
            let off = if noff != 0 { u64be(&t, p).ok()? } else { 0 };
            p += 8 * noff;
            let l1 = u32be(&t, p).ok()? as usize;
            if p + 4 + l1 > t.len() {
                return None; // entry string 1 truncated
            }
            let s1 = latin1(&t[p + 4..p + 4 + l1]);
            p += 4 + l1;
            let l2 = u32be(&t, p).ok()? as usize;
            if p + 4 + l2 + 8 > t.len() {
                return None; // entry string 2 or trailer truncated
            }
            let s2 = latin1(&t[p + 4..p + 4 + l2]);
            p += 4 + l2 + 8;
            // Version 5 archives can store either (name, directory) or (directory, name).
            // Only .fxb entries are read, so check the suffix (works even for empty or slashless directories).
            let (d, fname) = if ver == 5 && !s2.ends_with(".fxb") {
                (s2, s1)
            } else {
                (s1, s2)
            };
            let name = if !d.is_empty() && !d.ends_with('/') {
                format!("{d}/{fname}")
            } else {
                format!("{d}{fname}")
            };
            Some((name, size, csize, off))
        })();
        let Some((name, size, csize, off)) = r else {
            red!(
                "{label}: entry {i} of {n} runs past the IPK table ({:#x} bytes): not the layout of a version {ver} archive",
                t.len() as u64 + hdr_len
            )
        };
        if !name.ends_with(".fxb") || format!("/{name}").contains("/shaders_dev/") {
            continue;
        }
        let want = if csize != 0 { csize } else { size } as usize;
        let Some(pos) = base.checked_add(off) else {
            red!("{label}/{name}: IPK entry offset overflow");
        };
        if pos.checked_add(want as u64).is_none_or(|e| e > src.len()) {
            red!("{label}/{name}: the entry at {pos:#x} runs past the end of the archive");
        }
        if want > inflate::MAX_DECODED {
            red!(
                "{label}/{name}: {}",
                inflate::cap_error(inflate::MAX_DECODED)
            );
        }
        let mut b = src.read(pos, want).map_err(io)?;
        if b.len() != want {
            red!("{label}/{name}: the entry at {pos:#x} runs past the end of the archive");
        }
        if csize != 0 {
            b = inflate::zlib_decompress(&b)
                .map_err(|e| Failure::Red(format!("{label}/{name}: invalid zlib stream ({e})")))?;
        }
        if b.len() != size as usize {
            red!(
                "{label}/{name}: {} bytes decoded, the entry says {size}",
                b.len()
            );
        }
        let mut found = Vec::new();
        crate::scan::scan_blob(cx, &b, &format!("{label}/{name}"), &mut found, 0, None)?;
        if found.is_empty() {
            found = crate::glslc::glslc_shaders(&b, &format!("{label}/{name}"), false, &[])?;
        }
        out.extend(found);
    }
    Ok(())
}

/// `d11_pack_shaders(path, label, out)`: Double Eleven's resource pack: the data file with its index (`.pkiswitch`) beside it
pub fn d11_pack_shaders(
    cx: &Ctx<'_>,
    idx: &[u8],
    d: &[u8],
    label: &str,
    out: &mut Vec<Shader>,
) -> Res<()> {
    if idx.len() < 12 {
        red!("{label}: the pack index is cut short ({} bytes)", idx.len());
    }
    let (ver, n) = (u32le(idx, 0)?, u32le(idx, 8)? as usize);
    if ver != 3 {
        red!("{label}: pack index version {ver}: only 3 is known");
    }
    if 12 + 16 * n > idx.len() {
        red!(
            "{label}: the pack index lists {n} members but holds {}",
            (idx.len() - 12) / 16
        );
    }
    let mut ents: Vec<(usize, usize, usize, u32)> = Vec::with_capacity(n);
    for k in 0..n {
        ents.push((
            u32le(idx, 12 + 16 * k)? as usize,
            u32le(idx, 16 + 16 * k)? as usize,
            u32le(idx, 20 + 16 * k)? as usize,
            u32le(idx, 24 + 16 * k)?,
        ));
    }
    // 2b67b381: stored length 0 marks a raw member of `length` bytes (LEGO Harry Potter Collection's launcher.pkdswitch); such a member must not overlap its neighbours. The spans are
    // checked once per distinct (offset, length, stored length), the first member that names it
    let mut seen: HashMap<(usize, usize, usize), (usize, u32)> = HashMap::new();
    for (k, &(size, stored, off, h)) in ents.iter().enumerate() {
        if stored != 0 || size != 0 {
            seen.entry((off, size, stored)).or_insert((k, h));
        }
    }
    let mut spans: Vec<(usize, usize, usize, usize, usize, u32)> = seen
        .iter()
        .map(|(&(off, size, stored), &(k, h))| {
            (
                off,
                off + if stored != 0 { stored } else { size },
                size,
                stored,
                k,
                h,
            )
        })
        .collect();
    spans.sort();
    let (mut end, mut end_k): (i64, i64) = (-1, -1);
    for (i, &(off, stop, size, stored, k, h)) in spans.iter().enumerate() {
        if stored == 0 {
            if (off as i64) < end {
                red!(
                    "{label}: member {k} ({h:08x}) at {off:#x} overlaps member {end_k} ending at {end:#x}"
                );
            }
            if i + 1 < spans.len() && stop > spans[i + 1].0 {
                red!(
                    "{label}: member {k} ({h:08x}) has stored length 0 and length {size}, overlapping member {} at {:#x}",
                    spans[i + 1].4,
                    spans[i + 1].0
                );
            }
        }
        if stop as i64 > end {
            (end, end_k) = (stop as i64, k as i64);
        }
    }
    for (k, &(size, stored, off, h)) in ents.iter().enumerate() {
        let nbytes = if stored != 0 { stored } else { size };
        if off + nbytes > d.len() {
            red!("{label}: member {k} runs past the end of the data file");
        }
        let mut m = d[off..off + nbytes].to_vec();
        if stored != 0 && stored != size {
            m = inflate::zlib_decompress(&m).map_err(|e| {
                Failure::Red(format!(
                    "{label}: member {k} ({h:08x}) is no zlib stream: {e}"
                ))
            })?;
            if m.len() != size {
                red!(
                    "{label}: member {k} ({h:08x}) inflates to {} bytes, the index says {size}",
                    m.len()
                );
            }
        }
        let lb = format!("{label}#{h:08x}");
        let mut found = Vec::new();
        crate::scan::scan_blob(cx, &m, &lb, &mut found, 0, None)?;
        if found.is_empty() {
            found = crate::glslc::glslc_shaders(&m, &lb, false, &[])?;
        }
        out.extend(found);
    }
    Ok(())
}

// ---- Snowdrop BERG -----------------------------------------------------------------------------------------------------------------

fn snowdrop_record_at(d: &[u8], h: usize) -> bool {
    // SNOWDROP_RECORD = rb'(?:[\xc5\xc6]\x00\xcd\xab|\xef\x02\xbc\xda)'
    h + 4 <= d.len()
        && (((d[h] == 0xc5 || d[h] == 0xc6)
            && d[h + 1] == 0
            && d[h + 2] == 0xcd
            && d[h + 3] == 0xab)
            || (d[h] == 0xef && d[h + 1] == 0x02 && d[h + 2] == 0xbc && d[h + 3] == 0xda))
}

/// `snowdrop_wrapped(d, label)`: shader cache records that are themselves zstd chunks: (start, end, decoded bytes)
fn snowdrop_wrapped(cx: &Ctx<'_>, d: &[u8], label: &str) -> Res<Vec<(usize, usize, Vec<u8>)>> {
    let mut out = Vec::new();
    for h in find_all(d, &ZSTD_MAGIC) {
        // peek at the decoded header of the frame: 20 bytes; a magic inside another compressed asset gives a decoder error or a short frame
        // a frame whose block headers run past the data is cut short: the Python's streaming decoder still gives the first 20 bytes when the first block is whole, and then reads on to the end of the data
        let flen = zstd::frame_len(d, h).filter(|l| h + l <= d.len());
        let src = match flen {
            Some(l) => &d[h..h + l],
            None => &d[h..],
        };
        let cut = if flen.is_none() {
            match zstd::peek_cut(src, 20) {
                Ok(v) => v,
                Err(()) => continue, // a ZstdError: a magic inside another compressed asset
            }
        } else {
            None
        };
        let head = match cut {
            Some(v) => v,
            None => match cx.zstd.decompress(src, None, Some(20)) {
                Ok(v) => v,
                Err(_) => continue,
            },
        };
        if head.len() != 20 || !snowdrop_record_at(&head, 0) {
            continue;
        }
        let Some(flen) = flen else {
            red!("{label} Snowdrop chunk @{h:#x}: truncated frame");
        };
        let full = cx
            .zstd
            .decompress(src, None, None)
            .map_err(|e| Failure::Red(format!("{label} Snowdrop chunk @{h:#x}: {e}")))?;
        out.push((h, h + flen, full));
    }
    Ok(out)
}

/// `SNOWDROP_CACHE`: 0xabcd00d4, the decoded head of a bare cache record (`.mcache`)
const SNOWDROP_CACHE: [u8; 4] = [0xd4, 0x00, 0xcd, 0xab];

/// `snowdrop_zlib(d, label)` (`paches/engine/0104`, upstream nxnative PR 843): older SDF data slices (South Park: The Fractured But Whole) store each shader cache file
/// (`camel/shadercache/nx/*.mcache`) as a bare zlib stream, without the 20-byte c5 / c6 header. Each stream is found by its zlib header (`ZLIB_CMF` byte, FCHECK) and a peek at its first 20 decoded
/// bytes (the 0xabcd00d4 head, kind, 0, twice the length that follows), then decoded in full: a file over 64 KB is a run of consecutive 64 KB streams, decoded one after another up to the length
/// in its head. The bytes inside a decoded record are skipped by position (`end`). zlib's own `inflate` semantics matter here (`zlibx`): the peek stops at 20 bytes of output, and the text
/// of a damaged stream is part of the `[RED]` line.
fn snowdrop_zlib(d: &[u8], label: &str) -> Res<Vec<Shader>> {
    snowdrop_zlib_capped(d, label, SNOWDROP_ZLIB_MAX_RAW)
}

/// The most ONE bare cache file may decode to: [`inflate::MAX_DECODED`], 1 GiB. `nraw` is the file's own word (up to 4 GiB) and zlib's best ratio is ~1032:1,
/// so a few MB of well-formed input would make `raw` grow to GBs before `raw.len() != nraw` is looked at. No real `.mcache` comes near 1 GiB; past the cap the
/// file is refused with a `[RED]` line that names it. Nothing under the cap behaves differently: `decompress(seg, Some(room + 1))` is `decompress(seg, None)`
/// whenever the turn's output fits in `room`.
pub const SNOWDROP_ZLIB_MAX_RAW: usize = inflate::MAX_DECODED;

/// `snowdrop_zlib` with the decoded-size cap as a parameter (the tests use a small one)
pub fn snowdrop_zlib_capped(d: &[u8], label: &str, max_raw: usize) -> Res<Vec<Shader>> {
    let mut out = Vec::new();
    let mut end = 0usize;
    for h in 0..d.len() {
        // ZLIB_CMF = rb'[\x08\x18\x28\x38\x48\x58\x68\x78]': deflate, any window
        if d[h] & 0x8f != 0x08 {
            continue;
        }
        if h < end
            || h + 26 > d.len()
            || !(((d[h] as u32) << 8) | d[h + 1] as u32).is_multiple_of(31)
        {
            continue;
        }
        let head = match zlibx::decompress(&d[h..(h + 256).min(d.len())], Some(20)) {
            Ok(z) => z.out,
            Err(_) => continue,
        };
        if head.len() < 20
            || head[..4] != SNOWDROP_CACHE
            || head[8..12] != [0u8; 4]
            || head[12..16] != head[16..20]
        {
            continue; // +4: the record's kind (0x13c, 0x65, ...)
        }
        let nraw = u32le(&head, 12)? as usize + 20; // the length after the 20-byte header
        let mut raw: Vec<u8> = Vec::new();
        let (mut got, mut pos) = (0usize, h);
        while got < nraw {
            // a file over 64 KB is stored as consecutive zlib streams of 64 KB each (the list's Block column): each block must decode to exactly its size (nxnative e74c3fa7)
            let size = (nraw - got).min(0x10000);
            if raw.len() + size > max_raw {
                red!(
                    "{label} Snowdrop zlib record @{h:#x}: block @{pos:#x} decodes past {max_raw} bytes, the most one cache file may take (its head announces {nraw})"
                );
            }
            let lim = (pos + size + 0x500).min(d.len());
            let seg = &d[pos.min(lim)..lim];
            let part = match zlibx::decompress(seg, Some(size + 1)) {
                Ok(z) => z,
                Err(e) => red!("{label} Snowdrop zlib record @{h:#x}, block @{pos:#x}: {e}"),
            };
            if part.out.len() != size || !part.eof {
                red!(
                    "{label} Snowdrop zlib record @{h:#x}: block @{pos:#x} did not finish at {size} raw bytes"
                );
            }
            got += size;
            raw.extend_from_slice(&part.out);
            pos = pos.min(lim) + part.used;
        }
        end = pos;
        out.extend(snowdrop_objects(&raw, &format!("{label}#SDFZLIB@{h:#x}"))?);
    }
    Ok(out)
}

const SNOWDROP_LZ4_MAGIC: [u8; 4] = [0x91, 0xd9, 0xcd, 0xbb];
const SNOWDROP_LZ4_HEADER_SIZE: usize = 20;
const SNOWDROP_BLOCK: usize = 0x10000;

fn lz4_seq_len(d: &[u8], pos: &mut usize, mut n: usize) -> Result<usize, &'static str> {
    if n == 15 {
        loop {
            let extra = *d.get(*pos).ok_or("truncated length")? as usize;
            *pos += 1;
            n = n.checked_add(extra).ok_or("length overflow")?;
            if extra != 255 {
                break;
            }
        }
    }
    Ok(n)
}

fn snowdrop_lz4_block(
    d: &[u8],
    mut pos: usize,
    size: usize,
    prefix: bool,
) -> Result<(usize, Vec<u8>), &'static str> {
    let mut out = Vec::with_capacity(size.min(SNOWDROP_BLOCK));
    loop {
        let token = *d.get(pos).ok_or("truncated token")?;
        pos += 1;
        let literals = lz4_seq_len(d, &mut pos, (token >> 4) as usize)?;
        let remaining = size - out.len();
        if pos.checked_add(literals).is_none_or(|e| e > d.len())
            || (literals > remaining && !prefix)
        {
            return Err("literal run exceeds the block");
        }
        let copy = literals.min(remaining);
        out.extend_from_slice(&d[pos..pos + copy]);
        pos += literals;
        if out.len() == size {
            return Ok((pos, out));
        }
        let lo = *d.get(pos).ok_or("truncated match distance")? as usize;
        let hi = *d.get(pos + 1).ok_or("truncated match distance")? as usize;
        pos += 2;
        let distance = lo | (hi << 8);
        if distance == 0 || distance > out.len() {
            return Err("invalid match distance");
        }
        let mut length = lz4_seq_len(d, &mut pos, (token & 15) as usize)? + 4;
        let remaining = size - out.len();
        if length >= remaining && !prefix {
            return Err("block ends in a match");
        }
        length = length.min(remaining);
        let start = out.len() - distance;
        for i in 0..length {
            let b = out[start + (i % distance)];
            out.push(b);
        }
        if out.len() == size {
            return Ok((pos, out));
        }
    }
}

/// `snowdrop_lz4_shaders(d, label)`: SDF v23 raw LZ4 cache blocks of at most 64 KiB each.
fn snowdrop_lz4_shaders(d: &[u8], label: &str) -> Res<Vec<Shader>> {
    let mut out = Vec::new();
    let mut end = 8usize;
    for m in find_all(d, &SNOWDROP_LZ4_MAGIC) {
        if m == 0 {
            continue;
        }
        let start = m - 1;
        let lit_nib = d[start] >> 4;
        if start < end || !(4..15).contains(&lit_nib) {
            continue;
        }
        let Ok((_, header)) = snowdrop_lz4_block(d, start, SNOWDROP_LZ4_HEADER_SIZE, true) else {
            continue;
        };
        let zero = u32le(&header, 8)?;
        let body = u32le(&header, 12)? as usize;
        let reserved = u32le(&header, 16)?;
        if header[..4] != SNOWDROP_LZ4_MAGIC || zero != 0 || reserved != 0 || body < 0x760 {
            continue;
        }
        let wh = format!("{label}#SNOWDROP@{start:#x}");
        let size = body + SNOWDROP_LZ4_HEADER_SIZE;
        let max_size = (16usize << 20).min((d.len() - start).saturating_mul(255));
        if size > max_size {
            red!("{wh}: invalid LZ4 cache length {size}");
        }
        let mut parts: Vec<u8> = Vec::with_capacity(size);
        end = start;
        let mut offset = 0usize;
        while offset < size {
            let want = SNOWDROP_BLOCK.min(size - offset);
            match snowdrop_lz4_block(d, end, want, false) {
                Ok((next_end, block)) => {
                    end = next_end;
                    parts.extend_from_slice(&block);
                }
                Err(e) => red!("{wh}: incomplete LZ4 cache block at {end:#x}: {e}"),
            }
            offset += want;
        }
        out.extend(snowdrop_objects(&parts, &wh)?);
    }
    Ok(out)
}

/// `snowdrop_shaders(d, label, wrapped)`: BERG data slices: compressed shader records with a 20-byte header {0xabcd00c5 / 0xabcd00c6, flags, 0, raw length, stored length}, then zlib / zstd data;
/// and, in the older slices (SDF version 22 with the ubisoft tag), bare zlib streams (`snowdrop_zlib`), or SDF v23 raw LZ4 caches (`snowdrop_lz4_shaders`)
pub fn snowdrop_shaders(cx: &Ctx<'_>, d: &[u8], label: &str, wrapped: bool) -> Res<Vec<Shader>> {
    let chunks = if wrapped {
        snowdrop_wrapped(cx, d, label)?
    } else {
        Vec::new()
    };
    let mut out = if wrapped {
        snowdrop_zlib(d, label)?
    } else {
        Vec::new()
    };
    if wrapped && starts(d, b"BERG\x17\0\0\0") {
        out.extend(snowdrop_lz4_shaders(d, label)?);
    }
    let mut ci = 0usize;
    let mut p = 0usize;
    while let Some(i) = memchr::memchr3(0xc5, 0xc6, 0xef, &d[p.min(d.len())..]) {
        let h = p + i;
        p = h + 1;
        if !snowdrop_record_at(d, h) {
            continue;
        }
        while ci < chunks.len() && h >= chunks[ci].1 {
            ci += 1;
        }
        if ci < chunks.len() && h >= chunks[ci].0 {
            continue; // literal bytes inside a zstd block are not a separately stored record
        }
        if h + 24 > d.len() {
            continue;
        }
        let is_zstd = d[h] == 0xc6;
        if is_zstd {
            if d[h + 20..h + 24] != ZSTD_MAGIC {
                continue;
            }
        } else if d[h + 20] & 0xf != 8
            || !((d[h + 20] as u32) << 8 | d[h + 21] as u32).is_multiple_of(31)
        {
            continue;
        }
        let (nraw, nstored) = (u32le(d, h + 12)? as usize, u32le(d, h + 16)? as usize);
        if nstored == 0
            || h.checked_add(20)
                .and_then(|v| v.checked_add(nstored))
                .is_none_or(|e| e > d.len())
        {
            red!("{label} Snowdrop record @{h:#x}: stored bytes out of bounds");
        }
        let stored = &d[h + 20..h + 20 + nstored];
        let raw = if is_zstd {
            cx.zstd.decompress(stored, None, None).map_err(zstd_err)?
        } else {
            inflate::zlib_decompress(stored).map_err(zerr)?
        };
        if raw.len() != nraw {
            red!(
                "{label} Snowdrop record @{h:#x}: expected {nraw} raw bytes, got {}",
                raw.len()
            );
        }
        out.extend(snowdrop_objects(&raw, &format!("{label}#SNOWDROP@{h:#x}"))?);
    }
    for (h, _, raw) in chunks {
        out.extend(snowdrop_shaders(
            cx,
            &raw,
            &format!("{label}#SDFZSTD@{h:#x}"),
            false,
        )?);
    }
    Ok(out)
}

// ---- Unreal Engine 3 caches ---------------------------------------------------------------------------------------------------------

pub const UE3_TAG: [u8; 4] = [0xc1, 0x83, 0x2a, 0x9e];
/// Whole-file compression starts with the 128 KiB chunk size (Arkham City).
pub const UE3_WRAPPED: [u8; 8] = [0xc1, 0x83, 0x2a, 0x9e, 0x00, 0x00, 0x02, 0x00];
const UE3_LZ4_PACKAGE: [u8; 8] = [0xc1, 0x83, 0x2a, 0x9e, 0xd7, 0x02, 0x4e, 0x00];
/// Bulletstorm: Duke of Switch Edition (UE3 888/41, `CompressionFlags = 0x8`) stores compressed chunks as raw LZ4 blocks.
const UE3_BULLETSTORM_LZ4_PACKAGE: [u8; 8] = [0xc1, 0x83, 0x2a, 0x9e, 0x78, 0x03, 0x29, 0x00];
const UE3_DNBC_CACHE: [u8; 12] = [
    b'B', b'M', b'S', b'G', 0xd7, 0x02, 0x00, 0x00, 0x4e, 0x00, 0x00, 0x00,
];

fn is_ue3_lz4_package(d: &[u8]) -> bool {
    starts(d, &UE3_LZ4_PACKAGE) || starts(d, &UE3_BULLETSTORM_LZ4_PACKAGE)
}

pub fn ue3_chunk_start(d: &[u8]) -> Option<usize> {
    if starts(d, &UE3_WRAPPED) {
        Some(0)
    } else {
        find(d, &UE3_TAG, 4)
    }
}

fn lz4_block_exact(blk: &[u8], raw: usize) -> Result<Vec<u8>, String> {
    if raw > crate::inflate::MAX_DECODED {
        return Err(crate::inflate::cap_error(crate::inflate::MAX_DECODED));
    }
    if (raw as u128) > 255u128 * (blk.len() as u128) {
        return Err(format!(
            "LZ4BlockError: impossible length {raw:#x} for {:#x} stored bytes",
            blk.len()
        ));
    }
    let mut out = vec![0u8; raw];
    match lz4_flex::block::decompress_into(blk, &mut out) {
        Ok(n) => {
            out.truncate(n);
            Ok(out)
        }
        Err(e) => Err(format!("LZ4BlockError: {e}")),
    }
}

/// `ue3_body(d, label)`: an Unreal Engine 3 package with its compressed chunks decoded (zlib/LZ4 blocks here; the others are Oodle: the game's own decoder).
pub fn ue3_body(
    d: &[u8],
    label: &str,
    oodle: Option<&dyn crate::oodle::OodleDecoder>,
) -> Res<Vec<u8>> {
    ue3_body_capped(d, label, oodle, inflate::MAX_DECODED)
}

fn ue3_body_capped(
    d: &[u8],
    label: &str,
    oodle: Option<&dyn crate::oodle::OodleDecoder>,
    cap: usize,
) -> Res<Vec<u8>> {
    let i0 = match ue3_chunk_start(d) {
        Some(i) => i,
        None => return Ok(d.to_vec()),
    };
    let mut use_lz4 = is_ue3_lz4_package(d);
    let mut out: Vec<u8> = d[..i0].to_vec();
    let mut i = i0;
    while i < d.len() {
        if !eq_at(d, i, &UE3_TAG) || i + 16 > d.len() {
            // Borderlands: Game of the Year Edition pads cooked packages to a 32 KiB boundary after the last chunk (02614c26)
            if d[i..].iter().all(|&b| b == 0) {
                break;
            }
            red!(
                "{label}: no compressed chunk at {i:#x} (the chunks do not run to the end of the package)"
            );
        }
        let wide = eq_at(d, i + 4, &[0, 0, 0, 0]);
        let word = if wide { 8 } else { 4 };
        let rd = |o: usize| -> Res<u64> {
            Ok(if wide {
                u64le(d, o)?
            } else {
                u32le(d, o)? as u64
            })
        };
        field_ok(d, i + word, 3 * word, &format!("{label} chunk at {i:#x}"))?;
        let (bs, cs, us) = (rd(i + word)?, rd(i + 2 * word)?, rd(i + 3 * word)?);
        if bs == 0 {
            red!("{label}: chunk at {i:#x} has block size 0");
        }
        let nb = us.div_ceil(bs);
        let table = i + 4 * word;
        let tlen = (2 * word as u128) * nb as u128;
        if table as u128 + tlen > d.len() as u128 {
            red!(
                "{label} chunk at {i:#x} block table: {tlen:#x} bytes at {table:#x} lie outside the {:#x} bytes there are",
                d.len()
            );
        }
        let nb = nb as usize;
        let mut o = table + 2 * word * nb;
        let (start, mut raw) = (o, 0u64);
        for k in 0..nb {
            let (c, u) = (rd(table + 2 * word * k)?, rd(table + 2 * word * k + word)?);
            if c == 0 || u != bs.min(us - raw) {
                red!("{label}: chunk at {i:#x} block {k} has inconsistent sizes");
            }
            if o as u128 + c as u128 > d.len() as u128 {
                red!(
                    "{label} chunk at {i:#x} block {k}: {c:#x} bytes at {o:#x} lie outside the {:#x} bytes there are",
                    d.len()
                );
            }
            if (out.len() as u128).saturating_add(u as u128) > cap as u128 {
                red!(
                    "{label}: chunk at {i:#x} block {k}: {}",
                    inflate::cap_error(cap)
                );
            }
            let blk = &d[o..o + c as usize];
            let decoded: std::borrow::Cow<'_, [u8]> = if c == u {
                std::borrow::Cow::Borrowed(blk)
            } else if use_lz4 {
                std::borrow::Cow::Owned(lz4_block_exact(blk, u as usize).map_err(Failure::Red)?)
            } else if zlib_header(blk) {
                std::borrow::Cow::Owned(inflate::zlib_decompress(blk).map_err(zerr)?)
            } else if i == 0 && k == 0 && u <= 0x20000 {
                if let Ok(cand) = lz4_block_exact(blk, u as usize)
                    && is_ue3_lz4_package(&cand)
                {
                    std::borrow::Cow::Owned(cand)
                } else if let Some(dec) = oodle {
                    std::borrow::Cow::Owned(dec.decode(blk, u as usize, false).map_err(|e| {
                        Failure::Red(format!("{label} chunk at {i:#x} block {k} Oodle: {e}"))
                    })?)
                } else {
                    unsupported!(
                        "Oodle block in an Unreal Engine 3 package ({label} chunk at {i:#x} block {k}: the game's own decoder in the Mac host)"
                    );
                }
            } else if let Some(dec) = oodle {
                std::borrow::Cow::Owned(dec.decode(blk, u as usize, false).map_err(|e| {
                    Failure::Red(format!("{label} chunk at {i:#x} block {k} Oodle: {e}"))
                })?)
            } else {
                unsupported!(
                    "Oodle block in an Unreal Engine 3 package ({label} chunk at {i:#x} block {k}: the game's own decoder in the Mac host)"
                );
            };
            if decoded.len() as u64 != u {
                red!(
                    "{label}: chunk at {i:#x} block {k} decoded to {} bytes, expected {u}",
                    decoded.len()
                );
            }
            if i == 0 && k == 0 {
                use_lz4 = is_ue3_lz4_package(&decoded);
            }
            if out.len().saturating_add(decoded.len()) > cap {
                red!(
                    "{label}: chunk at {i:#x} block {k}: {}",
                    inflate::cap_error(cap)
                );
            }
            out.extend_from_slice(&decoded);
            o += c as usize;
            raw += u;
        }
        if (o - start) as u64 != cs || raw != us {
            red!("{label}: chunk at {i:#x} totals differ from its header");
        }
        i = o;
    }
    Ok(out)
}

/// `ue3_dnbc_shaders(d, label)`: UE3 727/78 (BioShock Infinite) size-prefixed LZ4 blocks holding `DNBC\x01` NVN records.
pub fn ue3_dnbc_shaders(d: &[u8], label: &str) -> Res<Vec<Shader>> {
    let mut out = Vec::new();
    let mut end = 0usize;
    for m in find_all(d, b"DNBC") {
        if m == 0 {
            continue;
        }
        let at = m - 1;
        if !(0x40..=0xef).contains(&d[at]) || at < 8.max(end) {
            continue;
        }
        let raw = u32le(d, at - 8)? as usize;
        let stored = u32le(d, at - 4)? as usize;
        if !(0 < stored && stored <= raw && raw <= 0x100000 && at + stored <= d.len()) {
            continue;
        }
        let Ok(body) = lz4_block_exact(&d[at..at + stored], raw) else {
            continue;
        };
        if body.len() != raw || !starts(&body, b"DNBC\x01\0\0\0") {
            continue;
        }
        let mut pos = 0usize;
        while pos < body.len() {
            let wh = format!("{label}#UE3@{at:x}+{pos:x}");
            if !eq_at(&body, pos, b"DNBC\x01\0\0\0") {
                red!("{wh}: expected a DNBC v1 header");
            }
            field_ok(&body, pos + 8, 24, &wh)?;
            let nk = u32le(&body, pos + 8)? as usize;
            let code_off = u32le(&body, pos + 12)? as usize;
            let nc = u32le(&body, pos + 16)? as usize;
            let ctl_off = u32le(&body, pos + 20)? as usize;
            let nr = u32le(&body, pos + 24)? as usize;
            let ref_off = u32le(&body, pos + 28)? as usize;
            if code_off != 0 || ctl_off != nk || ref_off != ctl_off + nc {
                red!("{wh}: inconsistent DNBC shader ranges");
            }
            let start = pos + 32;
            let code = span(&body, start + code_off, nk, &wh)?;
            let ctl = span(&body, start + ctl_off, nc, &wh)?;
            span(&body, start + ref_off, nr, &wh)?;
            let stage = glslc_stage(ctl, code)?;
            let why = match stage {
                Some(st) => check(st, ctl, code)?,
                None => Some("unknown NVN stage"),
            };
            if let Some(w) = why {
                red!("{wh}: {w}");
            }
            out.push(Shader::new(wh, stage.unwrap(), ctl, code));
            pos = start + ref_off + nr;
        }
        end = at + stored;
    }
    Ok(out)
}

/// `ue3_shaders(d, label)`: shader records of an Unreal Engine 3 game's shader caches; 811091e7: Mortal Kombat 11's control-first records `{u32 control size, u32 code size, u32 0,
/// u32 control size}`, the control (with the compiler's text after it), the code area
pub fn ue3_shaders(d: &[u8], label: &str) -> Res<Vec<Shader>> {
    if starts(d, &UE3_DNBC_CACHE) || starts(d, &UE3_LZ4_PACKAGE) {
        return ue3_dnbc_shaders(d, label);
    }
    let mut out = Vec::new();
    let st_name = |st: Option<St>| st.map(|s| s.short()).unwrap_or("None");
    for c in find_all(d, &CTL_MAGIC) {
        if c + 0x708 > d.len() {
            continue;
        }
        if c >= 16 {
            let (nc, nk, zero, repeat) = (
                u32le(d, c - 16)? as usize,
                u32le(d, c - 12)? as usize,
                u32le(d, c - 8)?,
                u32le(d, c - 4)? as usize,
            );
            let (own, ncode) = (u32le(d, c + 0x20)? as usize, u32le(d, c + 0x704)? as usize);
            let a = c + nc;
            if zero == 0
                && nc == repeat
                && (0x760..=nc).contains(&own)
                && nk == ncode
                && nk > 0
                && a + nk <= d.len()
            {
                let (ctl, code) = (&d[c..a], &d[a..a + nk]);
                let st = glslc_stage(ctl, code)?;
                let why = match st {
                    Some(s) => check(s, ctl, code)?,
                    None => Some("no stage in the code area header"),
                };
                if let Some(w) = why {
                    red!("{label}: shader record at {c:#x} ({}): {w}", st_name(st));
                }
                out.push(Shader::new(
                    format!("{label}#UE3@{c:x}"),
                    st.unwrap(),
                    ctl,
                    code,
                ));
                continue;
            }
        }
        let n = u32le(d, c + 0x704)? as usize;
        if n > c {
            continue;
        }
        // Two length-prefixed arrays (Bulletstorm: Duke of Switch Edition):
        // `{u32 code_len, code[code_len], u32 ctl_len, ctl[ctl_len]}`
        let two_array = if c >= 8 + n {
            let a = c - 4 - n;
            let lc = u32le(d, c - 4)? as usize;
            let own = u32le(d, c + 0x20)? as usize;
            if u32le(d, a - 4)? as usize == n
                && (eq_at(d, a, &GFX_MAGIC) || eq_at(d, a, &CS_MAGIC))
                && (0x760..=lc).contains(&own)
                && lc <= 0x10000
                && c + lc <= d.len()
            {
                Some((a, lc))
            } else {
                None
            }
        } else {
            None
        };
        let (a, code_end, nctl) = if let Some((a, lc)) = two_array {
            (a, c - 4, lc)
        } else {
            let a = c - n;
            if a < 12 || !(eq_at(d, a, &GFX_MAGIC) || eq_at(d, a, &CS_MAGIC)) {
                continue;
            }
            let mut nctl = None;
            for k in [4usize, 8] {
                if a >= k + 4 {
                    let (ln, lc) = (u32le(d, a - k - 4)? as usize, u32le(d, a - k)? as usize);
                    if ln == n && (0x760..=0x1000).contains(&lc) {
                        nctl = Some(lc);
                        break;
                    }
                }
            }
            let Some(x) = nctl.filter(|&x| c + x <= d.len()) else {
                continue;
            };
            (a, c, x)
        };
        let (ctl, code) = (&d[c..c + nctl], &d[a..code_end]);
        let st = if sl(code, 0, 4) == CS_MAGIC {
            Some(St::Cs)
        } else {
            sph_stage(code)
        };
        let why = match st {
            Some(s) => check(s, ctl, code)?,
            None => Some("no stage in the code area header"),
        };
        if let Some(w) = why {
            red!("{label}: shader record at {c:#x} ({}): {w}", st_name(st));
        }
        out.push(Shader::new(
            format!("{label}#UE3@{c:x}"),
            st.unwrap(),
            ctl,
            code,
        ));
    }
    if !contains(d, &CTL_MAGIC) {
        out.extend(ue3_compact_shaders(d, label)?);
    }
    Ok(out)
}

pub const UE3_COMPACT_CTL_LEN: usize = 0x880;
pub const UE3_COMPACT_HDR_LEN: usize = 0x30;

fn put32(b: &mut [u8], at: usize, vs: &[u32]) {
    for (i, v) in vs.iter().enumerate() {
        b[at + 4 * i..at + 4 * i + 4].copy_from_slice(&v.to_le_bytes());
    }
}

/// `_ue3_compact_template()`: the fixed NVN control-section template UE3's compact shader loader builds (Batman: Arkham Asylum 1.0.1 main+0xcc6194) before it writes the per-shader fields
fn ue3_compact_template() -> Vec<u8> {
    let mut ctl = vec![0u8; UE3_COMPACT_CTL_LEN];
    ctl[..4].copy_from_slice(&CTL_MAGIC);
    put32(&mut ctl, 0x04, &[1, 0x10, 0x120, 0xb, 0x878]);
    put32(&mut ctl, 0x20, &[UE3_COMPACT_CTL_LEN as u32]);
    ctl[0x6f0..0x6f8].copy_from_slice(&(UE3_COMPACT_CTL_LEN as u64).to_le_bytes());
    put32(&mut ctl, 0x708, &[UE3_COMPACT_HDR_LEN as u32]);
    put32(&mut ctl, 0x790, &[0x2a0035]);
    ctl[0x7c8..0x7d0].copy_from_slice(&(UE3_COMPACT_CTL_LEN as u64).to_le_bytes());
    put32(&mut ctl, 0x7e8, &[UE3_COMPACT_CTL_LEN as u32]);
    put32(&mut ctl, 0x7f4, &[0x0c]);
    ctl
}

/// `ue3_compact_build(region, meta)`: expand a versioned UE3 record (v1 Arkham Asylum, v2 Arkham City) into NVN control + code.
pub fn ue3_compact_build(region: &[u8], meta: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    if meta.len() < 16 {
        return None;
    }
    let a256 = |n: usize| (n + 0xff) & !0xff;
    let mut m = [0u8; 0x50];
    let k = meta.len().min(0x50);
    m[..k].copy_from_slice(&meta[..k]);
    let w = |o: usize| u32::from_le_bytes([m[o], m[o + 1], m[o + 2], m[o + 3]]);
    let (version, csz, ksz, x0) = (w(0x00), w(0x04), w(0x08), w(0x0c));
    if version != 1 && version != 2 {
        return None;
    }
    let mut ctl = ue3_compact_template();
    ctl[0x70c..0x714].copy_from_slice(&m[0x0c..0x14]);
    let (f724, mod_header, gsz, x1, f794, flags) = if version == 1 {
        ctl[0x7d0..0x7e8].copy_from_slice(&m[0x28..0x40]);
        (
            w(0x18),
            UE3_COMPACT_HDR_LEN as u32,
            w(0x1c),
            w(0x20),
            w(0x24),
            0x14usize,
        )
    } else {
        let mh = w(0x28);
        let gsz = w(0x2c);
        if gsz != 0 && !(UE3_COMPACT_HDR_LEN as u32..0x100).contains(&mh) {
            return None;
        }
        ctl[0x71c..0x720].copy_from_slice(&m[0x14..0x18]);
        ctl[0x72c..0x734].copy_from_slice(&m[0x20..0x28]);
        ctl[0x7d0..0x7e8].copy_from_slice(&m[0x38..0x50]);
        ctl[0x828] = m[0x1b];
        (w(0x1c), mh, gsz, w(0x30), w(0x34), 0x18usize)
    };
    let (cu, ku, gu) = (csz as usize, ksz as usize, gsz as usize);
    if cu < 0x50
        || (gu != 0 && gu < 0x50)
        || cu.checked_add(ku).and_then(|s| s.checked_add(gu)) != Some(region.len())
    {
        return None;
    }
    let c1_off = a256(cu);
    if c1_off != a256(UE3_COMPACT_HDR_LEN + cu) {
        return None;
    }
    let data_end = c1_off + a256(ku);
    let (mod1_off, code_total) = if gu != 0 {
        let mo = data_end + mod_header as usize;
        put32(&mut ctl, 0x748, &[mod_header, csz, x0, mo as u32, gsz, x1]);
        (mo, a256(mo + gu))
    } else {
        (0, data_end)
    };
    put32(
        &mut ctl,
        0x6f8,
        &[csz, ksz, c1_off as u32, code_total as u32],
    );
    put32(
        &mut ctl,
        0x714,
        &[m[flags] as u32, if m[flags + 1] != 0 { 0x10000 } else { 0 }],
    );
    put32(&mut ctl, 0x724, &[f724]);
    put32(&mut ctl, 0x734, &[m[flags + 2] as u32]);
    put32(&mut ctl, 0x794, &[f794]);
    let mut code = vec![0u8; code_total];
    code[..4].copy_from_slice(&GFX_MAGIC);
    code[UE3_COMPACT_HDR_LEN..UE3_COMPACT_HDR_LEN + cu].copy_from_slice(&region[..cu]);
    code[c1_off..c1_off + ku].copy_from_slice(&region[cu..cu + ku]);
    if gu != 0 {
        code[mod1_off..mod1_off + gu].copy_from_slice(&region[cu + ku..]);
    }
    Some((ctl, code))
}

/// `ue3_compact_shaders(d, label)` (2b67b381 + 100a5f2): compact Unreal Engine 3 shader records (v1 & v2).
pub fn ue3_compact_shaders(d: &[u8], label: &str) -> Res<Vec<Shader>> {
    let (mut out, mut end, n) = (Vec::new(), 0usize, d.len());
    let mut q = 6;
    while q < n {
        let hit = (0x41..=0x65).contains(&d[q]) && d[q - 6..q].iter().all(|&b| b == 0);
        q += 1;
        if !hit {
            continue;
        }
        let Some(p) = (q - 1).checked_sub(12) else {
            continue;
        };
        if p < end {
            continue;
        }
        let (cl, ml) = (u32le(d, p)? as usize, u32le(d, p + 4)? as usize);
        let mo = p + 12 + cl;
        if !((0x50..=0x100000).contains(&cl) && (0x20..UE3_COMPACT_CTL_LEN).contains(&ml))
            || mo + ml > n
        {
            continue;
        }
        let Some((ctl, code)) = ue3_compact_build(&d[p + 12..mo], &d[mo..mo + ml]) else {
            continue;
        };
        let Some(st) = sph_stage(&code) else {
            continue;
        };
        if check(st, &ctl, &code)?.is_some() {
            continue;
        }
        let mod1_off = u32le(&ctl, 0x754)? as usize;
        if mod1_off != 0
            && (st != St::Vs
                || sph_stage(sl(&code, mod1_off - UE3_COMPACT_HDR_LEN, mod1_off + 4))
                    != Some(St::Vs))
        {
            continue;
        }
        out.push(Shader::new(format!("{label}#UE3@{p:x}"), st, &ctl, &code));
        end = mo + ml;
    }
    Ok(out)
}

/// `ue3_package(head, ext='')`: an Unreal package's tag with a positive Unreal Engine 3 file version after it, or wrapped `.xxx`/`.upk`.
pub fn ue3_package_ext(head: &[u8], ext: &str) -> bool {
    if matches!(ext.to_ascii_lowercase().as_str(), ".xxx" | ".upk") && starts(head, &UE3_WRAPPED) {
        return true;
    }
    starts(head, &UE3_TAG) && head.len() >= 6 && {
        let v = u16::from_le_bytes([head[4], head[5]]);
        0 < v && v < 0x8000
    }
}

/// `ue3_shared_buffers(d, label)` (ba15f55d, XCOM 2): the UniShaderBuffer export: after its UObject fields and one word, three length-prefixed byte arrays (control, code, reflection)
pub fn ue3_shared_buffers<'a>(d: &'a [u8], label: &str) -> Res<(&'a [u8], &'a [u8])> {
    field_ok(d, 8, 4, label)?;
    let export = u32le(d, 8)? as usize;
    if export < 12 || !contains(sl(d, 0, export), b"\x10\0\0\0UniShaderBuffer\0") {
        red!("{label}: no UniShaderBuffer export");
    }
    let mut at = export + 0x30;
    let mut arrays: Vec<&[u8]> = Vec::with_capacity(3);
    for name in ["control", "code", "reflection"] {
        field_ok(d, at, 4, &format!("{label}: {name} array size"))?;
        let size = u32le(d, at)? as usize;
        at += 4;
        arrays.push(span(d, at, size, &format!("{label}: {name} array"))?);
        at += size;
    }
    if at != d.len() {
        red!("{label}: UniShaderBuffer arrays do not fill the export");
    }
    Ok((arrays[0], arrays[1]))
}

/// `ue3_shared_shaders(d, label, controls, codes)`: the UNIS v1 cache records, which name the shared NVN buffers by offset
pub fn ue3_shared_shaders(
    d: &[u8],
    label: &str,
    controls: &[u8],
    codes: &[u8],
) -> Res<Vec<Shader>> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for off in find_all(d, b"UNIS\x01\0\0\0") {
        if off < 4 || off + 0x20 > d.len() {
            continue;
        }
        let w = |k: usize| u32le(d, off - 4 + 4 * k).map(|v| v as usize);
        let (size, nk, k, nc, c, nr, r) = (w(0)?, w(3)?, w(4)?, w(5)?, w(6)?, w(7)?, w(8)?);
        if size != 0x20 + r + nr
            || off + size > d.len()
            || k & 0xff != 0
            || c & 7 != 0
            || nk < 0x34
            || nc < 0x760
        {
            continue;
        }
        if !seen.insert((k, nk, c, nc)) {
            continue;
        }
        let wh = format!("{label}#UE3@{off:x}");
        let ctl = span(controls, c, nc, &wh)?;
        let code = span(codes, k, nk, &wh)?;
        let st = glslc_stage(ctl, code)?;
        let why = match st {
            Some(s) => check(s, ctl, code)?,
            None => Some("no shader stage in the referenced sections"),
        };
        if let Some(why) = why {
            red!("{wh}: {why}");
        }
        out.push(Shader::new(wh, st.unwrap(), ctl, code));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_python() {
        assert_eq!(b64decode(b"aGVsbG8gd29ybGQ=").unwrap(), b"hello world");
        assert_eq!(b64decode(b"aGk=").unwrap(), b"hi");
        assert_eq!(b64decode(b"aGk").unwrap_err(), "Incorrect padding");
        assert!(b64decode(b"a").is_err());
        assert_eq!(b64decode(b"AAEC/w==").unwrap(), [0, 1, 2, 255]);
    }

    #[test]
    fn yaz0_literals_and_a_back_reference() {
        // 'abc' as literals, then a copy of 3 bytes from distance 3, then a literal
        let mut s = b"Yaz0".to_vec();
        s.extend_from_slice(&7u32.to_be_bytes());
        s.extend_from_slice(&[0; 8]);
        s.push(0b1110_1000); // literal, literal, literal, reference, literal
        s.extend_from_slice(b"abc");
        s.extend_from_slice(&[0x10, 0x02]); // length (1 + 2) = 3, distance 2 + 1 = 3
        s.push(b'z');
        assert_eq!(yaz0(&s, "t").unwrap(), b"abcabcz");
        s.truncate(s.len() - 1);
        assert!(yaz0(&s, "t").is_err());
    }

    #[test]
    fn yaz0_rejects_declared_size_over_cap() {
        let mut s = b"Yaz0".to_vec();
        s.extend_from_slice(&((inflate::MAX_DECODED as u32) + 1).to_be_bytes());
        s.extend_from_slice(&[0; 8]);
        let err = yaz0(&s, "bomb.szs").unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains(&inflate::cap_error(inflate::MAX_DECODED)),
            "unexpected error: {msg}"
        );
    }

    #[test]
    fn zlib_streams_follow_pythons_eof_and_unused_data() {
        let z = {
            use std::io::Write;
            let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            e.write_all(&[7u8; 1000]).unwrap();
            e.finish().unwrap()
        };
        let r = inflate::run(&z, Wrap::Zlib, None).unwrap();
        assert!(r.eof && r.out.len() == 1000 && r.used == z.len());
        let mut t = z.clone();
        t.extend_from_slice(b"junk");
        let r = inflate::run(&t, Wrap::Zlib, None).unwrap();
        assert!(r.eof && r.used == z.len());
        assert!(inflate::zlib_decompress(&z[..z.len() - 5]).is_err());
        let r = inflate::run(&z[..z.len() - 5], Wrap::Zlib, None).unwrap();
        assert!(!r.eof);
        assert_eq!(
            inflate::run(&z, Wrap::Zlib, Some(11)).unwrap().out.len(),
            11
        );
    }

    #[test]
    fn an_empty_sarc_member_may_sit_past_the_end_but_a_real_one_may_not() {
        // two members without names: 8 bytes, then one at the aligned offset 0x40 of 8 bytes of data
        let sarc = |s1: u32, e1: u32| {
            let mut d = b"SARC\x14\0\xff\xfe".to_vec();
            let doff = 0x14 + 12 + 32 + 8;
            for v in [doff + 8, doff, 0x100] {
                d.extend_from_slice(&u32::to_le_bytes(v));
            }
            d.extend_from_slice(b"SFAT\x0c\0\x02\0\x65\0\0\0");
            for v in [1, 0, 0, 8, 2, 0, s1, e1] {
                d.extend_from_slice(&u32::to_le_bytes(v));
            }
            d.extend_from_slice(b"SFNT\x08\0\0\0");
            d.extend_from_slice(b"contents");
            d
        };
        let d = sarc(0x40, 0x40);
        let m = sarc_members(&d, "t").unwrap();
        assert_eq!(m.len(), 2);
        assert_eq!((m[0].1, m[1].1), (&b"contents"[..], &b""[..]));
        for (s, e) in [(0x40, 0x41), (0, 9), (4, 2)] {
            assert!(sarc_members(&sarc(s, e), "t").is_err());
        }
    }

    #[test]
    fn idrk_data_and_if_shader_enforce_bounds_and_cumulative_cap() {
        use crate::source::{MemSource, Source};
        use flate2::{Compression, write::ZlibEncoder};
        use std::io::Write;

        let zenc = |plain: &[u8]| {
            let mut e = ZlibEncoder::new(Vec::new(), Compression::fast());
            e.write_all(plain).unwrap();
            e.finish().unwrap()
        };

        // 1. Truncated `new` header (b - a < 10) must not advance past b or read out of range.
        let short_new = [0x10u8, 0x00, 0, 0, 0, 0];
        assert!(
            idrk_data(&MemSource(&short_new), 0, 6, 0x400000, None)
                .unwrap()
                .is_empty()
        );
        assert!(
            idrk_data_if_shader(&MemSource(&short_new), 0, 6, 0x400000)
                .unwrap()
                .is_none()
        );

        // 2. cs > b - a is rejected in both idrk_data and idrk_data_if_shader.
        let mut oob = 100u32.to_le_bytes().to_vec();
        oob.extend_from_slice(&[0u8; 8]);
        assert!(idrk_data(&MemSource(&oob), 0, 12, 0x100000, None).is_err());
        assert!(idrk_data_if_shader(&MemSource(&oob), 0, 12, 0x100000).is_err());

        // 3. cs > MAX_DECODED is rejected before src.read even when b - a is large.
        struct HugeSrc(Vec<u8>, u64);
        impl Source for HugeSrc {
            fn len(&self) -> u64 {
                self.1
            }
            fn read_at(&self, off: u64, buf: &mut [u8]) -> std::io::Result<usize> {
                assert!(buf.len() <= 16, "must not allocate huge read");
                let s = (off as usize).min(self.0.len());
                let n = buf.len().min(self.0.len() - s);
                buf[..n].copy_from_slice(&self.0[s..s + n]);
                Ok(n)
            }
        }
        let too_big = inflate::MAX_DECODED as u32 + 1;
        let huge = HugeSrc(too_big.to_le_bytes().to_vec(), 2 << 30);
        let want_cap = inflate::cap_error(inflate::MAX_DECODED);
        let e1 = idrk_data(&huge, 0, 2 << 30, 0x100000, None)
            .unwrap_err()
            .to_string();
        let e2 = idrk_data_if_shader(&huge, 0, 2 << 30, 0x100000)
            .unwrap_err()
            .to_string();
        assert!(
            e1.contains(&want_cap) && e2.contains(&want_cap),
            "{e1} / {e2}"
        );

        // 4. Cumulative cap across chunks (zlib and lz4b).
        let c1 = zenc(b"_S2G0123456789abcdef");
        let c2 = zenc(&[b'Z'; 20]);
        let mut zbuf = Vec::new();
        for c in [&c1, &c2] {
            zbuf.extend_from_slice(&(c.len() as u32).to_le_bytes());
            zbuf.extend_from_slice(c);
        }
        assert_eq!(
            idrk_data_capped(&MemSource(&zbuf), 0, zbuf.len() as u64, 0x100000, None, 40)
                .unwrap()
                .len(),
            40
        );
        assert!(
            idrk_data_capped(&MemSource(&zbuf), 0, zbuf.len() as u64, 0x100000, None, 32)
                .unwrap_err()
                .to_string()
                .contains(&inflate::cap_error(32))
        );
        assert!(
            idrk_data_if_shader_capped(&MemSource(&zbuf), 0, zbuf.len() as u64, 0x100000, 32)
                .unwrap_err()
                .to_string()
                .contains(&inflate::cap_error(32))
        );

        let b1 = lz4_flex::block::compress(b"_S2G0123456789abcdef");
        let b2 = lz4_flex::block::compress(&[b'L'; 20]);
        let mut lbuf = Vec::new();
        for b in [&b1, &b2] {
            lbuf.extend_from_slice(&(b.len() as u16).to_le_bytes());
            lbuf.extend_from_slice(&[0u8; 8]);
            lbuf.extend_from_slice(b);
        }
        assert_eq!(
            idrk_data_if_shader_capped(&MemSource(&lbuf), 0, lbuf.len() as u64, 0x500000, 40)
                .unwrap()
                .unwrap()
                .len(),
            40
        );
        assert!(
            idrk_data_if_shader_capped(&MemSource(&lbuf), 0, lbuf.len() as u64, 0x500000, 32)
                .unwrap_err()
                .to_string()
                .contains(&inflate::cap_error(32))
        );
    }

    #[test]
    fn chunked_decoders_enforce_cumulative_cap_and_kt_gz_bounds() {
        use flate2::{Compression, write::ZlibEncoder};
        use std::io::Write;

        let zenc = |plain: &[u8]| {
            let mut e = ZlibEncoder::new(Vec::new(), Compression::fast());
            e.write_all(plain).unwrap();
            e.finish().unwrap()
        };

        // 1. shadercache_nx cumulative cap across blocks
        let z1 = zenc(&[1u8; 32]);
        let z2 = zenc(&[2u8; 32]);
        let mut sc = Vec::new();
        sc.extend_from_slice(&13u32.to_le_bytes());
        sc.extend_from_slice(&2u32.to_le_bytes());
        for z in [&z1, &z2] {
            sc.extend_from_slice(&(z.len() as u32).to_le_bytes());
            sc.extend_from_slice(z);
        }
        let err = shadercache_nx_capped(&sc, "sc", false, 48)
            .unwrap_err()
            .to_string();
        assert!(err.contains(&inflate::cap_error(48)), "{err}");

        // 2. kt_gz bounds (s < 4, ln > s - 4) and cumulative cap
        let make_kt_gz = |cs: u32, tot: u32, chunks: &[(&[u8], usize)]| {
            let n = chunks.len() as u32;
            let mut d = Vec::new();
            d.extend_from_slice(&cs.to_le_bytes());
            d.extend_from_slice(&n.to_le_bytes());
            d.extend_from_slice(&tot.to_le_bytes());
            for &(_, s) in chunks {
                d.extend_from_slice(&(s as u32).to_le_bytes());
            }
            let pad = (0x80 - (d.len() % 0x80)) % 0x80;
            d.resize(d.len() + pad, 0);
            for &(payload, s) in chunks {
                let start = d.len();
                d.extend_from_slice(payload);
                let end = start + s;
                if d.len() < end {
                    d.resize(end, 0);
                }
                let next = (end + 0x7f) & !0x7f;
                if d.len() < next {
                    d.resize(next, 0);
                }
            }
            d
        };
        let zsmall = zenc(&[0x55u8; 64]);
        let mut good_chunk = (zsmall.len() as u32).to_le_bytes().to_vec();
        good_chunk.extend_from_slice(&zsmall);
        // s < 4 must be rejected even though valid bytes follow in padding
        let bad_s_lt_4 = make_kt_gz(0x10000, 64, &[(&good_chunk, 2)]);
        assert!(kt_gz(&bad_s_lt_4).is_none());
        // ln > s - 4 must be rejected even though the full zlib stream sits right after s
        let bad_ln = make_kt_gz(0x10000, 64, &[(&good_chunk, 8)]);
        assert!(kt_gz(&bad_ln).is_none());
        // Two valid compressed chunks enforce cumulative cap
        let good_two = make_kt_gz(
            0x10000,
            0x10001,
            &[
                (&good_chunk, good_chunk.len()),
                (&good_chunk, good_chunk.len()),
            ],
        );
        assert_eq!(kt_gz_capped(&good_two, 128).unwrap().len(), 128);
        assert!(kt_gz_capped(&good_two, 100).is_none());

        // 3. gust_gz cumulative cap
        let mut gg = Vec::new();
        for z in [&z1, &z2] {
            gg.extend_from_slice(&(z.len() as u32).to_le_bytes());
            gg.extend_from_slice(z);
        }
        gg.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(gust_gz_capped(&gg, 64).unwrap().len(), 64);
        assert!(gust_gz_capped(&gg, 48).is_none());

        // 4. ue3_body cumulative cap
        let mut ue3 = vec![0u8; 4];
        ue3.extend_from_slice(&UE3_TAG);
        ue3.extend_from_slice(&32u32.to_le_bytes()); // bs
        ue3.extend_from_slice(&((z1.len() + z2.len()) as u32).to_le_bytes()); // cs
        ue3.extend_from_slice(&64u32.to_le_bytes()); // us
        ue3.extend_from_slice(&(z1.len() as u32).to_le_bytes());
        ue3.extend_from_slice(&32u32.to_le_bytes());
        ue3.extend_from_slice(&(z2.len() as u32).to_le_bytes());
        ue3.extend_from_slice(&32u32.to_le_bytes());
        ue3.extend_from_slice(&z1);
        ue3.extend_from_slice(&z2);
        assert_eq!(ue3_body_capped(&ue3, "u.upk", None, 68).unwrap().len(), 68);
        let err = ue3_body_capped(&ue3, "u.upk", None, 48)
            .unwrap_err()
            .to_string();
        assert!(err.contains(&inflate::cap_error(48)), "{err}");
    }

    #[test]
    fn ipk_v5_reads_both_name_first_and_directory_first_fxb_entries() {
        use crate::ctl::{GLSLC_MAGIC, KeyRules};
        use crate::source::MemSource;
        use crate::split::FileIndex;
        use crate::unity::Trees;
        use crate::zstd::Ruzstd;
        use flate2::{Compression, write::ZlibEncoder};
        use std::io::Write;

        let deflate_zlib = |plain: &[u8]| {
            let mut e = ZlibEncoder::new(Vec::new(), Compression::fast());
            e.write_all(plain).unwrap();
            e.finish().unwrap()
        };

        // Minimal synthetic GLSLC output (VS + PS) recognized by `glslc_shaders` (`glslc_layout`:
        // +0x44 total size, +0x4c section count, first section header at +0x90, stride 0x90;
        // GPU code section header: +0x00 ssz, +0x04 soff, +0x08 typ=0, +0x30 co, +0x34 ko, +0x38 kn, +0x3c cn).
        let (vs_ctl, vs_code) = crate::bethesda::testkit::shader(10, crate::ctl::St::Vs, 0x100);
        let (ps_ctl, ps_code) = crate::bethesda::testkit::shader(20, crate::ctl::St::Ps, 0x100);
        let first = 0x90usize;
        let stride = 0x90usize;
        let sec0_off = first + 2 * stride;
        let sec0_len = vs_ctl.len() + vs_code.len();
        let sec1_off = sec0_off + sec0_len;
        let sec1_len = ps_ctl.len() + ps_code.len();
        let total_len = sec1_off + sec1_len;
        let mut glslc = vec![0u8; total_len];
        glslc[0..4].copy_from_slice(&GLSLC_MAGIC);
        glslc[0x44..0x48].copy_from_slice(&(total_len as u32).to_le_bytes());
        glslc[0x4c..0x50].copy_from_slice(&2u32.to_le_bytes());
        for (idx, (off, ctl, code)) in
            [(sec0_off, &vs_ctl, &vs_code), (sec1_off, &ps_ctl, &ps_code)]
                .into_iter()
                .enumerate()
        {
            let sh = first + idx * stride;
            let ssz = (ctl.len() + code.len()) as u32;
            glslc[sh..sh + 4].copy_from_slice(&ssz.to_le_bytes());
            glslc[sh + 4..sh + 8].copy_from_slice(&(off as u32).to_le_bytes());
            glslc[sh + 8..sh + 12].copy_from_slice(&0u32.to_le_bytes()); // GPU code
            glslc[sh + 0x30..sh + 0x34].copy_from_slice(&0u32.to_le_bytes()); // co
            glslc[sh + 0x34..sh + 0x38].copy_from_slice(&(ctl.len() as u32).to_le_bytes()); // ko
            glslc[sh + 0x38..sh + 0x3c].copy_from_slice(&(code.len() as u32).to_le_bytes()); // kn
            glslc[sh + 0x3c..sh + 0x40].copy_from_slice(&(ctl.len() as u32).to_le_bytes()); // cn
            glslc[off..off + ctl.len()].copy_from_slice(ctl);
            glslc[off + ctl.len()..off + ctl.len() + code.len()].copy_from_slice(code);
        }

        let make_ipk_v5 = |entries: &[(&str, &str, &[u8])], dir_first: bool| -> Vec<u8> {
            let mut table = Vec::new();
            let mut data = Vec::new();
            for &(dir, fname, body) in entries {
                let packed = deflate_zlib(body);
                table.extend_from_slice(&1u32.to_be_bytes());
                table.extend_from_slice(&(body.len() as u32).to_be_bytes());
                table.extend_from_slice(&(packed.len() as u32).to_be_bytes());
                table.extend_from_slice(&0u64.to_be_bytes());
                table.extend_from_slice(&(data.len() as u64).to_be_bytes());
                let (s1, s2) = if dir_first {
                    (dir, fname)
                } else {
                    (fname, dir)
                };
                table.extend_from_slice(&(s1.len() as u32).to_be_bytes());
                table.extend_from_slice(s1.as_bytes());
                table.extend_from_slice(&(s2.len() as u32).to_be_bytes());
                table.extend_from_slice(s2.as_bytes());
                table.extend_from_slice(&0u64.to_be_bytes());
                data.extend_from_slice(&packed);
            }
            let base = 0x30u32 + table.len() as u32;
            let mut out = Vec::new();
            out.extend_from_slice(&[0x50, 0xec, 0x12, 0xba]); // magic
            out.extend_from_slice(&5u32.to_be_bytes()); // version 5
            out.extend_from_slice(&9u32.to_be_bytes()); // platform
            out.extend_from_slice(&base.to_be_bytes());
            out.extend_from_slice(&(entries.len() as u32).to_be_bytes());
            out.resize(0x30, 0);
            out.extend_from_slice(&table);
            out.extend_from_slice(&data);
            out
        };

        let rules = KeyRules::default();
        let zstd = Ruzstd;
        let trees = Trees::new();
        let dicts = HashMap::new();
        let files = FileIndex::empty();
        let log = |_: &str| {};
        let cx = Ctx {
            rules: &rules,
            zstd: &zstd,
            common: None,
            borrowed: &trees,
            zdicts: &dicts,
            log: &log,
            files: &files,
            oodle: None,
            bahs_var: std::cell::RefCell::new(HashMap::new()),
            target_nvn2: None,
        };
        for dir_first in [false, true] {
            for (dir, fname, want_path) in [
                (
                    "enginedata/shaders/compiled/nx/",
                    "renderpct.fx.fxb",
                    "enginedata/shaders/compiled/nx/renderpct.fx.fxb",
                ),
                ("nx", "font.fxb", "nx/font.fxb"),
                ("", "nx/font.fxb", "nx/font.fxb"),
            ] {
                let ipk = make_ipk_v5(
                    &[
                        (dir, fname, &glslc),
                        ("enginedata/shaders_dev/compiled/nx/", "dev.fx.fxb", &glslc),
                    ],
                    dir_first,
                );
                let mut found = Vec::new();
                ipk_shaders(&cx, &MemSource(&ipk), "bundle_nn.ipk", &mut found).unwrap();
                assert_eq!(
                    found.len(),
                    2,
                    "dir_first={dir_first} dir={dir:?} fname={fname:?}"
                );
                assert!(
                    found
                        .iter()
                        .all(|s| s.label.starts_with(&format!("/bundle_nn.ipk/{want_path}#")))
                );
            }
        }
    }
}
