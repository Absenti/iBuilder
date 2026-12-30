//! Cornfox & Bros.' VFS2 archives (Oceanhorn: Monster of Uncharted Seas, `data.vfs`): `vfs2_shaders` of `shader_split.py` (nxnative ba82ccb9, PR #2906), read by its magic in
//! `scan_file_in` and `scan_blob`.
//!
//! `VFS2`, u32 directory count + 20-byte directory records `{hash, idx, parent, first_sub, first_file}`, u32 file count + 24-byte file records `{hash, idx, flags, dir_idx, offset,
//! stored_size}`, u32 name table offset (0: none), then the data (at its start + offset). The name table: u32 file count + length-prefixed UTF-8 file names, u32 directory count +
//! directory names. A file's mode (`flags & 7`): 0 raw, 1 bitwise-NOT, 2 u32 inflated length + a zlib stream. Every entry's bounds and encoding are checked; the entries that open with
//! a GLSLC magic are decoded and read as GLSLC outputs.

use crate::bytes::{field_in, i32le, u32le};
use crate::ctl::GLSLC_MAGIC;
use crate::error::{Failure, Res};
use crate::glslc::glslc_shaders;
use crate::inflate::{Wrap, run_as_zlib};
use crate::red;
use crate::scan_types::Shader;
use crate::source::{Source, Window};
use std::collections::{HashMap, HashSet};

pub const MAGIC: &[u8] = b"VFS2";
/// a single GLSLC output's upper bound
const VFS2_MAX: usize = 16 << 20;

fn inverted(b: &[u8]) -> Vec<u8> {
    b.iter().map(|&x| !x).collect()
}

/// `vfs2_shaders(d, label)`, read by ranges as the Python maps the file: the tables, then each entry that opens as a GLSLC output
pub fn vfs2_shaders(src: &dyn Source, label: &str) -> Res<Vec<Shader>> {
    let size = src.len() as usize;
    let len = size as i64;
    let io = |e: std::io::Error| Failure::Red(format!("{label}: {e}"));
    let read = |at: usize, n: usize| -> Res<Vec<u8>> { src.read(at as u64, n).map_err(io) };
    let head = read(0, 16)?;
    if size < 16 || !head.starts_with(MAGIC) {
        red!("{label}: truncated VFS2 header ({size} bytes)");
    }
    let ndir = u32le(&head, 4)? as i64;
    if ndir > (len - 16).div_euclid(20) {
        red!(
            "{label}: VFS2 directory table ({ndir} entries) lies outside the {len:#x} bytes there are"
        );
    }
    let file_count_at = (8 + ndir * 20) as usize;
    field_in(size, file_count_at, 4, &format!("{label} VFS2 file count"))?;
    let nfile = u32le(&read(file_count_at, 4)?, 0)? as i64;
    let file_off = file_count_at + 4;
    if nfile > (len - file_off as i64 - 4).div_euclid(24) {
        red!(
            "{label}: VFS2 file table ({nfile} entries) lies outside the {len:#x} bytes there are"
        );
    }
    let names_off_at = file_off + nfile as usize * 24;
    field_in(
        size,
        names_off_at,
        4,
        &format!("{label} VFS2 name table offset"),
    )?;
    let names_off = u32le(&read(names_off_at, 4)?, 0)? as usize;
    let data_start = names_off_at + 4;
    let data_end = if names_off != 0 { names_off } else { size };
    if names_off != 0 && !(data_start <= names_off && names_off <= size) {
        red!(
            "{label}: VFS2 name table offset {names_off:#x} lies outside [{data_start:#x}, {len:#x}]"
        );
    }
    let ndir = ndir as usize;
    let dirs = read(8, ndir * 20)?;
    let mut parents = Vec::with_capacity(ndir);
    for i in 0..ndir {
        parents.push(i32le(&dirs, i * 20 + 8)? as i64);
    }
    for (i, &p) in parents.iter().enumerate() {
        if p < -1 || p >= ndir as i64 {
            red!("{label}: VFS2 directory {i} has out-of-range parent {p}");
        }
    }
    let mut names: Option<(Vec<String>, Vec<String>)> = None;
    if names_off != 0 {
        let mut table = Window::new(src);
        let mut tpos = names_off;
        let mut list = |count_what: &str,
                        item: &str,
                        want: usize,
                        want_what: &str|
         -> Res<Vec<String>> {
            field_in(size, tpos, 4, &format!("{label} VFS2 {count_what} count"))?;
            let n = u32le(table.get(tpos as u64, 4).map_err(io)?, 0)? as usize;
            tpos += 4;
            if n != want {
                red!(
                    "{label}: VFS2 {count_what} count {n} does not match {want_what} count {want}"
                );
            }
            let mut v = Vec::with_capacity(n.min(1 << 16));
            for i in 0..n {
                field_in(size, tpos, 4, &format!("{label} VFS2 {item} #{i} length"))?;
                let ln = u32le(table.get(tpos as u64, 4).map_err(io)?, 0)? as usize;
                tpos += 4;
                if ln > size - tpos {
                    red!(
                        "{label}: VFS2 {item} #{i} ({ln:#x} bytes at {tpos:#x}) lies outside the {len:#x} bytes there are"
                    );
                }
                v.push(
                    String::from_utf8_lossy(table.get(tpos as u64, ln).map_err(io)?).into_owned(),
                );
                tpos += ln;
            }
            Ok(v)
        };
        let f = list("file name", "file name", nfile as usize, "file")?;
        let dn = list("directory name", "directory name", ndir, "directory")?;
        names = Some((f, dn));
    }
    let mut dir_cache: HashMap<usize, String> = HashMap::new();
    let mut dir_path = |idx: usize, dnames: &[String]| -> Res<String> {
        if let Some(s) = dir_cache.get(&idx) {
            return Ok(s.clone());
        }
        let (mut parts, mut cur, mut seen) = (Vec::new(), idx as i64, HashSet::new());
        while cur >= 0 {
            if !seen.insert(cur) {
                red!("{label}: VFS2 directory parent cycle at {cur}");
            }
            if !dnames[cur as usize].is_empty() {
                parts.push(dnames[cur as usize].clone());
            }
            cur = parents[cur as usize];
        }
        parts.reverse();
        let res = parts.join("/");
        dir_cache.insert(idx, res.clone());
        Ok(res)
    };
    let mut found = Vec::new();
    let data_span = data_end as i64 - data_start as i64;
    let records = read(file_off, nfile as usize * 24)?;
    for i in 0..nfile as usize {
        let r = 24 * i;
        let (flg, dir_idx, off, sz) = (
            u32le(&records, r + 8)?,
            u32le(&records, r + 12)? as usize,
            u32le(&records, r + 16)? as i64,
            u32le(&records, r + 20)? as i64,
        );
        if ndir != 0 && dir_idx >= ndir {
            red!("{label}: VFS2 entry #{i} names directory {dir_idx} of {ndir}");
        }
        let wh = match &names {
            Some((fnames, dnames)) => {
                let dn = if ndir != 0 {
                    dir_path(dir_idx, dnames)?
                } else {
                    String::new()
                };
                if dn.is_empty() {
                    fnames[i].clone()
                } else {
                    format!("{dn}/{}", fnames[i])
                }
            }
            None => format!("#{i}"),
        };
        if off > data_span || sz > data_span - off {
            red!(
                "{label}: VFS2 entry {wh} ({sz:#x} bytes at {off:#x}) lies outside the {data_span:#x}-byte data section"
            );
        }
        let at = data_start + off as usize;
        let sz = sz as usize;
        // what tells whether the entry is a GLSLC output: its first bytes, or the start of its zlib stream
        let peek = read(at, sz.min(4 + 4096))?;
        let body: Vec<u8> = match flg & 7 {
            0 => {
                if sz < 0x48 || peek[..4] != GLSLC_MAGIC {
                    continue;
                }
                read(at, sz)?
            }
            1 => {
                if sz < 0x48 || inverted(&peek[..4]) != GLSLC_MAGIC {
                    continue;
                }
                inverted(&read(at, sz)?)
            }
            2 => {
                if sz < 6 {
                    red!(
                        "{label}: VFS2 compressed entry {wh} is shorter than its 4-byte length and zlib header ({sz} bytes)"
                    );
                }
                let ulen = u32le(&peek, 0)? as usize;
                let head = run_as_zlib(&peek[4..], Wrap::Zlib, Some(4)).map_err(|e| {
                    Failure::Red(format!(
                        "{label}: VFS2 entry {wh} has an invalid zlib stream: {e}"
                    ))
                })?;
                if head.out != GLSLC_MAGIC {
                    continue;
                }
                if !(0x760 < ulen && ulen <= VFS2_MAX) {
                    red!(
                        "{label}: VFS2 shader entry {wh} declares {ulen:#x} inflated bytes (outside (0x760, {VFS2_MAX:#x}])"
                    );
                }
                let z =
                    run_as_zlib(&read(at, sz)?[4..], Wrap::Zlib, Some(ulen + 1)).map_err(|e| {
                        Failure::Red(format!(
                            "{label}: VFS2 shader entry {wh} failed to inflate: {e}"
                        ))
                    })?;
                let trailing = if z.eof { sz - 4 - z.used } else { 0 };
                if !z.eof || trailing != 0 || z.out.len() != ulen {
                    red!(
                        "{label}: VFS2 shader entry {wh} inflated to {} bytes (expected {ulen}, eof={}, trailing={trailing})",
                        z.out.len(),
                        if z.eof { "True" } else { "False" }
                    );
                }
                z.out
            }
            mode => red!(
                "{label}: VFS2 entry {wh} uses unsupported encoding mode {mode} (flags {flg:#x})"
            ),
        };
        found.extend(glslc_shaders(&body, &format!("{label}/{wh}"), true, &[])?);
    }
    Ok(found)
}
