//! Bethesda's Creation Engine on Switch (Skyrim, 2b67b381): `fxp_shaders` and `bsa_shaders` of `shader_split.py`, and its `BSA\0` version 105 branch of `scan_file_in`.
//!
//! A BSA v105 archive stores directory offsets biased by the size of the filename table; only its `.fxp` members are read (meshes, textures and audio need no scan), raw or one LZ4
//! frame after a u32 decoded length. An `.fxp` pack is groups of one compute count, or vertex and pixel counts, each followed by its stage's records in order: a marker, a body length,
//! stage metadata (0x28 bytes in all for vertex, 0x50 pixel, 0x30 compute), then a body {u32 control offset 16, u32 control length, u32 code offset, u32 code length, control, code}.
//! Also [`lz4_frame`]: `lz4.frame.LZ4FrameDecompressor().decompress(data, max_length)` with its `eof` and `unused_data`, which the PPKG reader shares.

use crate::bytes::*;
use crate::ctl::{St, check, glslc_stage, nvn2_ctl};
use crate::error::{Failure, Res};
use crate::red;
use crate::scan_types::Shader;
use crate::source::Source;

/// `BSA105`: `BSA\0` version 105
pub const BSA105: &[u8; 8] = b"BSA\0i\0\0\0";
pub const FXP_RECORD: u32 = 0x1122_3344;

fn io(e: std::io::Error) -> Failure {
    Failure::Red(format!("OSError: {e}"))
}

/// What one `LZ4FrameDecompressor().decompress(data, max_length)` call leaves
#[derive(Debug, Default)]
pub struct Lz4Frame {
    pub out: Vec<u8>,
    /// `.eof`: the frame's end mark (and content checksum) were read
    pub eof: bool,
    /// the frame's length when `eof`: the rest of the data is `.unused_data`
    pub used: usize,
}

/// The end of the LZ4 frame at the start of `d` from its header and block sizes, without decoding: `Ok(None)` when the data ends inside it
fn lz4_frame_end(d: &[u8]) -> Result<Option<usize>, &'static str> {
    if d.len() < 4 {
        return Ok(None);
    }
    if d[..4] != [0x04, 0x22, 0x4d, 0x18] {
        return Err("ERROR_frameType_unknown");
    }
    if d.len() < 7 {
        return Ok(None);
    }
    let flg = d[4];
    let hlen = 7 + if flg & 8 != 0 { 8 } else { 0 } + if flg & 1 != 0 { 4 } else { 0 };
    let block_sum = if flg & 0x10 != 0 { 4 } else { 0 };
    let mut p = hlen;
    loop {
        let Some(b) = d.get(p..p + 4) else {
            return Ok(None);
        };
        let n = u32::from_le_bytes(b.try_into().unwrap());
        p += 4;
        if n == 0 {
            p += if flg & 4 != 0 { 4 } else { 0 };
            return Ok(if p <= d.len() { Some(p) } else { None });
        }
        p += (n & 0x7fff_ffff) as usize + block_sum;
        if p > d.len() {
            return Ok(None);
        }
    }
}

/// The `LZ4F_decompress` error code python-lz4 names for a frame lz4_flex refuses
fn lz4f_code(e: &std::io::Error) -> &'static str {
    use lz4_flex::frame::Error as E;
    match e.get_ref().and_then(|x| x.downcast_ref::<E>()) {
        Some(E::WrongMagicNumber) | Some(E::SkippableFrame(_)) => "ERROR_frameType_unknown",
        Some(E::UnsupportedVersion(_)) => "ERROR_headerVersion_wrong",
        Some(E::ReservedBitsSet) => "ERROR_reservedFlag_set",
        Some(E::UnsupportedBlocksize(_)) | Some(E::BlockTooBig) => "ERROR_maxBlockSize_invalid",
        Some(E::HeaderChecksumError) => "ERROR_headerChecksum_invalid",
        Some(E::BlockChecksumError) => "ERROR_blockChecksum_invalid",
        Some(E::ContentChecksumError) => "ERROR_contentChecksum_invalid",
        Some(E::ContentLengthError { .. }) => "ERROR_frameSize_wrong",
        Some(E::DecompressionError(_)) => "ERROR_decompressionFailed",
        _ => "ERROR_GENERIC",
    }
}

/// `z = lz4.frame.LZ4FrameDecompressor(); z.decompress(d, max_length=max_length)`: one frame, at most `max_length` bytes. A frame the decoder refuses is the error text python-lz4's
/// `RuntimeError` carries (`LZ4F_decompress failed with code: ERROR_...`; the code is lz4_flex's reason in LZ4F's words, which may name a different check than LZ4F would first make)
pub fn lz4_frame(d: &[u8], max_length: usize) -> Result<Lz4Frame, String> {
    use std::io::Read;
    if max_length > crate::inflate::MAX_DECODED {
        return Err(crate::inflate::cap_error(crate::inflate::MAX_DECODED));
    }
    let fail = |code: &str| format!("LZ4F_decompress failed with code: {code}");
    let end = lz4_frame_end(d).map_err(fail)?;
    let mut out = Vec::new();
    let r = lz4_flex::frame::FrameDecoder::new(&d[..end.unwrap_or(d.len())])
        .take((max_length as u64).saturating_add(1))
        .read_to_end(&mut out);
    match r {
        Ok(_) => {}
        // the data ends inside the frame: no error, `eof` stays False
        Err(e) if end.is_none() && e.kind() == std::io::ErrorKind::UnexpectedEof => {}
        Err(e) => return Err(fail(lz4f_code(&e))),
    }
    if out.len() > max_length || end.is_none() {
        out.truncate(max_length);
        return Ok(Lz4Frame {
            out,
            eof: false,
            used: d.len(),
        });
    }
    Ok(Lz4Frame {
        out,
        eof: true,
        used: end.unwrap(),
    })
}

/// Python's `f'{n:#x}'` of a signed number
fn pyhex(n: i64) -> String {
    if n < 0 {
        format!("-{:#x}", -n)
    } else {
        format!("{n:#x}")
    }
}

/// `span(d, at, n, where)` with signed bounds (the Python's ints)
fn span_i<'a>(d: &'a [u8], a: i64, n: i64, wh: &str) -> Res<&'a [u8]> {
    if a >= 0 && n >= 0 && n <= d.len() as i64 - a {
        return Ok(&d[a as usize..(a + n) as usize]);
    }
    red!(
        "{wh}: {} bytes at {} lie outside the {:#x} bytes there are",
        pyhex(n),
        pyhex(a),
        d.len()
    )
}

/// `fxp_shaders(d, label)`
pub fn fxp_shaders(d: &[u8], label: &str) -> Res<Vec<Shader>> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at < d.len() {
        field_ok(d, at, 8, label)?;
        let (count, next_word) = (u32le(d, at)?, u32le(d, at + 4)?);
        let stages: Vec<(St, u32, usize)> = if next_word == FXP_RECORD {
            at += 4;
            vec![(St::Cs, count, 0x30)]
        } else {
            at += 8;
            vec![(St::Vs, count, 0x28), (St::Ps, next_word, 0x50)]
        };
        for (stage, count, header) in stages {
            for _ in 0..count {
                let wh = format!("{label}#FXP@{at:#x}");
                field_ok(d, at, 8, &wh)?;
                let (magic, length) = (u32le(d, at)?, u32le(d, at + 4)? as usize);
                if magic != FXP_RECORD {
                    red!("{wh}: invalid shader record marker");
                }
                let body = span(d, at + header, length, &wh)?;
                field_ok(body, 0, 16, &wh)?;
                let (co, cn, ko, kn) = (
                    u32le(body, 0)? as usize,
                    u32le(body, 4)? as usize,
                    u32le(body, 8)? as usize,
                    u32le(body, 12)? as usize,
                );
                if co != 16 || ko != co + cn || kn == 0 || ko + kn != body.len() {
                    red!("{wh}: inconsistent control and code ranges");
                }
                let (ctl, code) = (&body[co..ko], &body[ko..]);
                let nvn2 = nvn2_ctl(ctl);
                if !nvn2 && cn < 0x760 {
                    red!("{wh}: NVN1 control section is too short");
                }
                let length_at = if nvn2 { 0x30 } else { 0x20 };
                field_ok(ctl, length_at, 4, &wh)?;
                if u32le(ctl, length_at)? as usize != cn || glslc_stage(ctl, code)? != Some(stage) {
                    red!("{wh}: control length or stage disagrees with the record");
                }
                if let Some(why) = check(stage, ctl, code)? {
                    red!("{wh}: {why}");
                }
                out.push(Shader::new(wh, stage, ctl, code));
                at += header + length;
            }
        }
    }
    if out.is_empty() {
        red!("{label}: no shader records");
    }
    Ok(out)
}

/// `bsa_shaders(path, label)`: the `.fxp` members of a BSA v105 archive, read by its folder and file records
pub fn bsa_shaders(src: &dyn Source, label: &str) -> Res<Vec<Shader>> {
    let h = src.read(0, 36).map_err(io)?;
    field_ok(&h, 0, 36, label)?;
    let w = |o: usize| u32le(&h, o).map(|v| v as u64);
    let (index, flags, ndirs, nfiles, dirs_size, names_size) =
        (w(8)?, w(12)?, w(16)?, w(20)?, w(24)?, w(28)?);
    if flags & 3 != 3 {
        // no directory or file names to identify the shader members
        return Ok(vec![]);
    }
    let size = src.len();
    let dirs_end = index + 24 * ndirs;
    let names_at = dirs_end + ndirs + dirs_size + 16 * nfiles;
    if index < 36 || names_at + names_size > size {
        red!("{label}: BSA index outside the archive");
    }
    let index_data = src
        .read(index, (names_at + names_size - index) as usize)
        .map_err(io)?;
    // The declared filename table can include zero padding after its last name.
    let mut parts: Vec<&[u8]> = index_data[(names_at - index) as usize..]
        .splitn(nfiles as usize + 1, |&b| b == 0)
        .collect();
    let padding = parts.pop();
    if parts.len() as u64 != nfiles
        || !parts.iter().all(|n| !n.is_empty())
        || padding.is_none_or(|p| p.iter().any(|&b| b != 0))
    {
        red!("{label}: invalid BSA filename table");
    }
    let names = parts;
    let (dirs_rel, names_rel) = ((dirs_end - index) as i64, (names_at - index) as i64);
    let mut files = 0usize;
    let mut out = Vec::new();
    for dir in index_data[..dirs_rel as usize].as_chunks::<24>().0 {
        let (count, offset) = (u32le(dir, 8)? as usize, u64le(dir, 16)?);
        let folder = offset as i128 - names_size as i128 - index as i128;
        if folder < dirs_rel as i128 || folder >= names_rel as i128 {
            red!("{label}: BSA directory outside the folder table");
        }
        let folder = folder as usize;
        let records = folder + 1 + index_data[folder] as usize;
        if (records + 16 * count) as i64 > names_rel || files + count > nfiles as usize {
            red!("{label}: BSA file records outside the index");
        }
        for (i, name) in names[files..files + count].iter().enumerate() {
            if !name.to_ascii_lowercase().ends_with(b".fxp") {
                continue;
            }
            field_ok(&index_data, records + 16 * i + 8, 8, label)?;
            let (stored, at) = (
                u32le(&index_data, records + 16 * i + 8)? as u64,
                u32le(&index_data, records + 16 * i + 12)? as u64,
            );
            let compressed = (stored & (1 << 30) != 0) != (flags & 4 != 0);
            let stored = stored & ((1 << 30) - 1);
            let wh = format!("{label}/{}", String::from_utf8_lossy(name));
            if at < names_at + names_size
                || !(0 < stored && stored <= size.saturating_sub(at))
                || at > size
            {
                red!("{wh}: BSA member outside the archive");
            }
            let mut body = src.read(at, stored as usize).map_err(io)?;
            if flags & 0x100 != 0 {
                let b0 = body[0] as i64;
                body = span_i(&body, 1 + b0, body.len() as i64 - 1 - b0, &wh)?.to_vec();
            }
            if compressed {
                field_ok(&body, 0, 4, &wh)?;
                let raw = u32le(&body, 0)? as usize;
                let z = lz4_frame(&body[4..], raw + 1)
                    .map_err(|e| Failure::Red(format!("RuntimeError: {e}")))?;
                if z.out.len() != raw || !z.eof || z.used < body.len() - 4 {
                    red!("{wh}: invalid BSA LZ4 member");
                }
                body = z.out;
            }
            out.extend(fxp_shaders(&body, &wh)?);
        }
        files += count;
    }
    if files as u64 != nfiles {
        red!("{label}: BSA folder counts do not match the filename table");
    }
    Ok(out)
}

/// Synthetic inputs shared by the 2b67b381 reader tests (bethesda, ppkg, pak2, renderdragon, redengine): the readers' results are compared with the ones `shader_split.py` (2b67b381) gave
/// for the same bytes, as a digest of {label, stage, control, code} rows or the red line. `SPLIT153_DUMP=<dir>` writes each input there (how the Python's results were taken).
#[cfg(test)]
pub(crate) mod testkit {
    use crate::ctl::*;
    use crate::error::Res;
    use crate::scan_types::Shader;
    use sha2::{Digest, Sha256};

    pub fn lcg(seed: u64, n: usize) -> Vec<u8> {
        let mut x = seed;
        (0..n)
            .map(|_| {
                x = x
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (x >> 57) as u8 // < 0x80: no control or GLSLC magic by chance
            })
            .collect()
    }

    pub fn put32(d: &mut [u8], o: usize, v: u32) {
        d[o..o + 4].copy_from_slice(&v.to_le_bytes());
    }

    /// a Maxwell control section (0x880 bytes) + code area (headed) of stage `st` (vs, ps or cs)
    pub fn shader(seed: u64, st: St, ncode: usize) -> (Vec<u8>, Vec<u8>) {
        let mut ctl = lcg(seed, 0x880);
        let mut code = lcg(seed + 1, ncode);
        ctl[..4].copy_from_slice(&CTL_MAGIC);
        put32(&mut ctl, 0x20, 0x880);
        put32(&mut ctl, 0x704, ncode as u32);
        if st == St::Cs {
            code[..4].copy_from_slice(&CS_MAGIC);
        } else {
            code[..4].copy_from_slice(&GFX_MAGIC);
            put32(
                &mut code,
                0x30,
                if st == St::Vs { 0x461 } else { 1 | (5 << 10) },
            );
        }
        (ctl, code)
    }

    /// an NVN2 control section of `nc` bytes (its own length at +0x30, the code's at +0x44, stage byte +0x56) + code area of `nk` bytes
    pub fn nvn2(seed: u64, st: St, nc: usize, nk: usize) -> (Vec<u8>, Vec<u8>) {
        let mut ctl = lcg(seed, nc);
        let mut code = lcg(seed + 1, nk);
        ctl[..4].copy_from_slice(&CTL_MAGIC);
        ctl[4..8].copy_from_slice(&[0xc9, 0, 0, 0]);
        put32(&mut ctl, 0x30, nc as u32);
        put32(&mut ctl, 0x44, nk as u32);
        ctl[0x56] = if st == St::Cs { 5 } else { 0 };
        if st != St::Cs {
            put32(
                &mut code,
                0,
                if st == St::Vs { 0x461 } else { 1 | (5 << 10) },
            );
        }
        (ctl, code)
    }

    /// a GLSLC output of one stage (tests/apf.rs's layout)
    pub fn glslc(seed: u64, st: St) -> Vec<u8> {
        let (ctl, code) = shader(seed, st, 0x100);
        let hdr = 0x120;
        let total = hdr + ctl.len() + code.len();
        let mut d = vec![0u8; total];
        d[..4].copy_from_slice(&GLSLC_MAGIC);
        put32(&mut d, 0x44, total as u32);
        put32(&mut d, 0x4c, 1);
        put32(&mut d, 0x90, (ctl.len() + code.len()) as u32);
        put32(&mut d, 0x94, hdr as u32);
        put32(&mut d, 0x90 + 0x34, ctl.len() as u32);
        put32(&mut d, 0x90 + 0x38, code.len() as u32);
        put32(&mut d, 0x90 + 0x3c, ctl.len() as u32);
        d[hdr..hdr + ctl.len()].copy_from_slice(&ctl);
        d[hdr + ctl.len()..].copy_from_slice(&code);
        d
    }

    /// sha256[:8] of what the Python's oracle (`target/split-port-v153/fork1/oracle.py`) printed for each dumped input: its summary rows or red line
    pub const EXPECT: &[(&str, &str)] = &[
        ("bsa_count.bin", "3c00bc1288b8cc37"),
        ("bsa_default_lz4.bin", "7dd145d3cfcdf809"),
        ("bsa_lz4bad.bin", "523d4defb854b641"),
        ("bsa_named.bin", "dfb59a43508634bf"),
        ("bsa_nonames.bin", "e3b0c44298fc1c14"),
        ("bsa_plain.bin", "02344776eb57af0f"),
        ("fxp_empty.bin", "9d0c775d03934c61"),
        ("fxp_marker.bin", "75bb179da4fe925a"),
        ("fxp_ok.bin", "e9583b55cb7bb605"),
        ("fxp_ranges.bin", "8b0908e4c2270841"),
        ("fxp_short.bin", "27724256ff0821db"),
        ("pak2_fill.bin", "41d6f4f7a8623f19"),
        ("pak2_fit.bin", "24021192236dccca"),
        ("pak2_mode.bin", "e9131ea7c1599f62"),
        ("pak2_ok.bin", "c7653b45ba8a05c4"),
        ("pak2_short.bin", "5420fbbd9726dfaf"),
        ("pak2_version.bin", "888d0f8e7ca262fb"),
        ("pak2_zlib.bin", "e1ab9ab40e10efab"),
        ("pfx_long.bin", "b274cc9f34b038db"),
        ("pfx_nohead.bin", "a2f5b617d46d7e2d"),
        ("pfx_ok.bin", "400428863092c8c8"),
        ("ppkg_codec.bin", "71d5fc1368480e88"),
        ("ppkg_count.bin", "1fbb639196fad57e"),
        ("ppkg_cut.bin", "1388189ed2b02fca"),
        ("ppkg_magic.bin", "b2ef3148e04257e7"),
        ("ppkg_ok.bin", "40875ee00957490b"),
        ("rd_cut.bin", "5dd99d99364f654b"),
        ("rd_io.bin", "109ea1aaabd9fe6a"),
        ("rd_odd.bin", "297bc5d94a97753b"),
        ("rd_ok.bin", "4037255e997e6b15"),
        ("rd_size.bin", "feab8f0eacbf7683"),
        ("rd_tag.bin", "0370206ae1957b0f"),
        ("rdhsm_index.bin", "86a75b3a2c0bc820"),
        ("rdhsm_len.bin", "02cdd69e631bf686"),
        ("rdhsm_ok.bin", "c85564d585664e8e"),
        ("rdhsm_short.bin", "f6417459cbd90fae"),
        ("rdhss_count.bin", "42fefdc0f1d20d9c"),
        ("rdhss_none.bin", "49f0f7da4d4a3604"),
        ("rdhss_ok.bin", "23e5f14e148b6ae6"),
    ];

    /// Compares every (name, summary) with [`EXPECT`] at the end, after every input is dumped
    #[derive(Default)]
    pub struct Check(Vec<String>);
    impl Check {
        pub fn run(
            &mut self,
            name: &str,
            d: &[u8],
            r: impl FnOnce(&[u8]) -> Res<Vec<Shader>>,
        ) -> String {
            dump(name, d);
            let s = summary(r(d));
            let got = crate::bytes::hex(&Sha256::digest(s.as_bytes())[..8]);
            match EXPECT.iter().find(|(n, _)| *n == name) {
                Some((_, want)) if *want == got => {}
                want => self.0.push(format!("{name}: {got} (want {want:?})\n{s}")),
            }
            s
        }
    }
    impl Drop for Check {
        fn drop(&mut self) {
            if !std::thread::panicking() {
                assert!(self.0.is_empty(), "{}", self.0.join("\n"));
            }
        }
    }

    pub fn dump(name: &str, d: &[u8]) {
        if let Ok(dir) = std::env::var("SPLIT153_DUMP") {
            std::fs::write(format!("{dir}/{name}"), d).unwrap();
        }
    }

    fn h(b: &[u8]) -> String {
        crate::bytes::hex(&Sha256::digest(b)[..8])
    }

    /// `label stage sha(ctl) sha(code)` per shader, or `RED: <why>` (the same text the Python side prints)
    pub fn summary(r: Res<Vec<Shader>>) -> String {
        match r {
            Ok(v) => v
                .iter()
                .map(|s| {
                    format!(
                        "{} {} {} {}\n",
                        s.label,
                        s.st.short(),
                        h(&s.ctl),
                        h(&s.code)
                    )
                })
                .collect(),
            Err(e) => format!("RED: {e}\n"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testkit::*;
    use super::*;
    use crate::source::MemSource;

    fn fxp_record(seed: u64, st: St, header: usize) -> Vec<u8> {
        let (ctl, code) = shader(seed, st, 0x100);
        let mut body = Vec::new();
        for w in [
            16u32,
            ctl.len() as u32,
            16 + ctl.len() as u32,
            code.len() as u32,
        ] {
            body.extend_from_slice(&w.to_le_bytes());
        }
        body.extend_from_slice(&ctl);
        body.extend_from_slice(&code);
        let mut r = vec![0u8; header];
        put32(&mut r, 0, FXP_RECORD);
        put32(&mut r, 4, body.len() as u32);
        r.extend_from_slice(&body);
        r
    }

    fn fxp() -> Vec<u8> {
        let mut d = Vec::new();
        d.extend_from_slice(&2u32.to_le_bytes()); // two vertex records
        d.extend_from_slice(&1u32.to_le_bytes()); // one pixel record
        d.extend(fxp_record(10, St::Vs, 0x28));
        d.extend(fxp_record(20, St::Vs, 0x28));
        d.extend(fxp_record(30, St::Ps, 0x50));
        d.extend_from_slice(&1u32.to_le_bytes()); // one compute record (the marker follows its count)
        d.extend(fxp_record(40, St::Cs, 0x30));
        d
    }

    fn lz4f(d: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut e = lz4_flex::frame::FrameEncoder::new(Vec::new());
        e.write_all(d).unwrap();
        e.finish().unwrap()
    }

    /// a BSA v105 archive of one folder: `members` (name, data, stored compressed); flags 3 | extra
    fn bsa(members: &[(&str, Vec<u8>, bool)], extra: u32) -> Vec<u8> {
        let folder_name = b"shaders\0";
        let names: Vec<u8> = members
            .iter()
            .flat_map(|(n, _, _)| [n.as_bytes(), b"\0"].concat())
            .collect();
        let (index, ndirs, nfiles) = (36usize, 1usize, members.len());
        let dirs_end = index + 24 * ndirs;
        let dirs_size = folder_name.len();
        let names_at = dirs_end + ndirs + dirs_size + 16 * nfiles;
        let mut data_at = names_at + names.len();
        let mut d = vec![0u8; 36];
        d[..8].copy_from_slice(BSA105);
        for (i, w) in [
            index,
            (3 | extra) as usize,
            ndirs,
            nfiles,
            dirs_size,
            names.len(),
            0,
        ]
        .iter()
        .enumerate()
        {
            put32(&mut d, 8 + 4 * i, *w as u32);
        }
        // the directory record: hash, count, offset biased by the filename table
        d.extend_from_slice(&[0x11; 8]);
        d.extend_from_slice(&(nfiles as u32).to_le_bytes());
        d.extend_from_slice(&[0; 4]);
        d.extend_from_slice(&((dirs_end - index + names.len() + index) as u64).to_le_bytes());
        d.push(folder_name.len() as u8);
        d.extend_from_slice(folder_name);
        let mut blobs = Vec::new();
        for (name, raw, comp) in members {
            let mut blob = Vec::new();
            if extra & 0x100 != 0 {
                blob.push(name.len() as u8);
                blob.extend_from_slice(name.as_bytes());
            }
            if *comp {
                blob.extend_from_slice(&(raw.len() as u32).to_le_bytes());
                blob.extend(lz4f(raw));
            } else {
                blob.extend_from_slice(raw);
            }
            d.extend_from_slice(&[0x22; 8]);
            let stored = blob.len() as u32 | if *comp { 1 << 30 } else { 0 };
            d.extend_from_slice(&stored.to_le_bytes());
            d.extend_from_slice(&(data_at as u32).to_le_bytes());
            data_at += blob.len();
            blobs.push(blob);
        }
        d.extend_from_slice(&names);
        assert_eq!(d.len(), names_at + names.len());
        d.extend(blobs.concat());
        d
    }

    #[test]
    fn fxp_records() {
        let mut c = Check::default();
        let d = fxp();
        let s = c.run("fxp_ok.bin", &d, |d| fxp_shaders(d, "/fxp_ok.bin"));
        assert_eq!(s.lines().count(), 4);
        let mut bad = d.clone();
        bad[8] ^= 1;
        c.run("fxp_marker.bin", &bad, |d| {
            fxp_shaders(d, "/fxp_marker.bin")
        });
        let mut bad = d.clone();
        put32(&mut bad, 8 + 0x28 + 4, 0x700); // the first record's control length
        c.run("fxp_ranges.bin", &bad, |d| {
            fxp_shaders(d, "/fxp_ranges.bin")
        });
        c.run("fxp_empty.bin", &[0u8; 8], |d| {
            fxp_shaders(d, "/fxp_empty.bin")
        });
        c.run("fxp_short.bin", &d[..d.len() - 3], |d| {
            fxp_shaders(d, "/fxp_short.bin")
        });
    }

    #[test]
    fn bsa_members() {
        let mut c = Check::default();
        let fx = fxp();
        let members = [
            ("a.fxp", fx.clone(), false),
            ("b.dds", vec![1, 2, 3], false),
            ("C.FXP", fx.clone(), true),
        ];
        let bsa_run =
            |name: &'static str| move |d: &[u8]| bsa_shaders(&MemSource(d), &format!("/{name}"));
        for (name, extra) in [
            ("bsa_plain.bin", 0),
            ("bsa_named.bin", 0x100),
            ("bsa_default_lz4.bin", 4),
        ] {
            c.run(name, &bsa(&members, extra), bsa_run(name));
        }
        let mut d = bsa(&members, 0);
        put32(&mut d, 12, 1); // no names: nothing is read
        assert_eq!(c.run("bsa_nonames.bin", &d, bsa_run("bsa_nonames.bin")), "");
        let mut d = bsa(&members, 0);
        put32(&mut d, 20, 4); // one file more than the names
        c.run("bsa_count.bin", &d, bsa_run("bsa_count.bin"));
        let mut d = bsa(&members, 0);
        let n = d.len();
        d[n - 9] ^= 0xff; // inside C.FXP's LZ4 frame: its content checksum
        c.run("bsa_lz4bad.bin", &d, bsa_run("bsa_lz4bad.bin"));
    }

    #[test]
    fn lz4_frame_tail() {
        let f = lz4f(b"hello hello hello");
        let z = lz4_frame(&f, 100).unwrap();
        assert!(z.eof && z.used == f.len() && z.out == b"hello hello hello");
        let z = lz4_frame(&[f.clone(), vec![9]].concat(), 100).unwrap();
        assert!(z.eof && z.used == f.len());
        let z = lz4_frame(&f[..f.len() - 2], 100).unwrap();
        assert!(!z.eof);
        assert_eq!(
            lz4_frame(b"abcdefgh", 100).unwrap_err(),
            "LZ4F_decompress failed with code: ERROR_frameType_unknown"
        );
    }

    #[test]
    fn fxp_nvn2_and_bsa_padded_names() {
        let fxp_rec = |header: usize, ctl: &[u8], code: &[u8]| -> Vec<u8> {
            let mut body = Vec::new();
            for w in [
                16u32,
                ctl.len() as u32,
                16 + ctl.len() as u32,
                code.len() as u32,
            ] {
                body.extend_from_slice(&w.to_le_bytes());
            }
            body.extend_from_slice(ctl);
            body.extend_from_slice(code);
            let mut r = vec![0u8; header];
            put32(&mut r, 0, FXP_RECORD);
            put32(&mut r, 4, body.len() as u32);
            r.extend_from_slice(&body);
            r
        };
        // Switch 2 NVN2 FXP records (control < 0x760, length at +0x30)
        let (vs_ctl, vs_code) = nvn2(101, St::Vs, 0x100, 0x80);
        let (ps_ctl, ps_code) = nvn2(102, St::Ps, 0x100, 0x80);
        let (cs_ctl, cs_code) = nvn2(103, St::Cs, 0x100, 0x80);
        let mut pack = Vec::new();
        // VS + PS group
        pack.extend_from_slice(&1u32.to_le_bytes());
        pack.extend_from_slice(&1u32.to_le_bytes());
        pack.extend_from_slice(&fxp_rec(0x28, &vs_ctl, &vs_code));
        pack.extend_from_slice(&fxp_rec(0x50, &ps_ctl, &ps_code));
        // CS group
        pack.extend_from_slice(&1u32.to_le_bytes());
        pack.extend_from_slice(&fxp_rec(0x30, &cs_ctl, &cs_code));

        let got = fxp_shaders(&pack, "/nvn2.fxp").unwrap();
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].st, St::Vs);
        assert_eq!(got[1].st, St::Ps);
        assert_eq!(got[2].st, St::Cs);

        // BSA v105 with trailing zero padding in the filename table
        let mut raw_bsa = bsa(&[("a.fxp", pack.clone(), false)], 0);
        let names_size = u32::from_le_bytes(raw_bsa[28..32].try_into().unwrap()) as usize;
        let ndirs = u32::from_le_bytes(raw_bsa[16..20].try_into().unwrap()) as usize;
        let nfiles = u32::from_le_bytes(raw_bsa[20..24].try_into().unwrap()) as usize;
        let dirs_size = u32::from_le_bytes(raw_bsa[24..28].try_into().unwrap()) as usize;
        let index = u32::from_le_bytes(raw_bsa[8..12].try_into().unwrap()) as usize;
        let dirs_end = index + 24 * ndirs;
        let names_at = dirs_end + ndirs + dirs_size + 16 * nfiles;
        let pad = 8usize;
        // Insert 8 trailing NUL bytes at end of filename table and shift dir offset + file data offset
        raw_bsa.splice(names_at + names_size..names_at + names_size, vec![0u8; pad]);
        put32(&mut raw_bsa, 28, (names_size + pad) as u32);
        // Folder offset is biased by names_size; update it by +pad
        let dir_off = u64::from_le_bytes(raw_bsa[index + 16..index + 24].try_into().unwrap());
        raw_bsa[index + 16..index + 24].copy_from_slice(&(dir_off + pad as u64).to_le_bytes());
        // File record data offset is after names table; update it by +pad
        let folder = (dir_off as usize) - names_size;
        let rec_off = folder + 1 + raw_bsa[folder] as usize + 12;
        let f_at = u32::from_le_bytes(raw_bsa[rec_off..rec_off + 4].try_into().unwrap());
        put32(&mut raw_bsa, rec_off, f_at + pad as u32);

        let bsa_got = bsa_shaders(&MemSource(&raw_bsa), "/padded.bsa").unwrap();
        assert_eq!(bsa_got.len(), 3);
    }
}
