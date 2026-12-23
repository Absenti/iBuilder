//! Snowdrop v43+ WEST `.sdftoc` / `.mcache` shader extractor (*Star Wars Outlaws* SW2):
//! port of `snowdrop_objects`, `snowdrop_sdf_toc`, `snowdrop_sdf_jobs`, and `snowdrop_sdf_shaders`
//! from `dm/gfx/tools/shader_split.py`.
//!
//! A Snowdrop v43+ WEST `.sdftoc` file ends with a zlib-compressed radix tree followed by a 0x30-byte
//! footer (`massive\0` ... `ubisoft\0`). Walking the radix tree yields `.mcache` entries grouped by
//! package ID, pointing into sibling `BERG` `.sdfdata` slices (`sdf-<tag>-<pkg>.sdfdata`). Each
//! `.mcache` entry is either stored (`ctype == 0`) or Oodle-compressed (`ctype == 2`, either whole or
//! in 64 KiB blocks). Decoded `.mcache` payloads starting with `SNOWDROP_NVN2` (`0xdabc02ef`) carry a
//! 20-byte header `{magic, _, _, raw_len, stored_len}` followed by zlib-compressed NVN2 shader objects;
//! other payloads fall back to [`crate::archive::snowdrop_shaders`] (`wrapped = false`).

use crate::bytes::{find_all, u16le, u32le};
use crate::ctl::{CTL_MAGIC, NVN2_KEY_CTL, check, glslc_stage, nvn2_ctl, nvn2_stage};
use crate::error::{Failure, Res, SplitError};
use crate::inflate::zlib_decompress;
use crate::red;
use crate::scan::{FileRef, finish};
use crate::scan_types::{Ctx, FileResult, Shader};
use crate::source::Source;
use crate::unity::Trees;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Snowdrop v43+ `.sdftoc` header magic (`WEST`).
pub const SNOWDROP_TOC: &[u8; 4] = b"WEST";

/// Snowdrop v43+ NVN2 `.mcache` record magic (`0xdabc02ef`, little-endian `\xef\x02\xbc\xda`).
pub const SNOWDROP_NVN2: &[u8; 4] = b"\xef\x02\xbc\xda";

const SNOWDROP_V43: u32 = 0x2b;
const SNOWDROP_BLOCK: usize = 0x10000;

/// One `.mcache` entry parsed from a Snowdrop v43+ WEST `.sdftoc` radix tree.
/// Field order matches the Python tuple `(off, rsize, csize, ctype, blks, name)` so `sort()` is identical.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SdfEntry {
    pub off: u64,
    pub rsize: u64,
    pub csize: u64,
    pub ctype: u8,
    pub blks: Vec<u16>,
    pub name: String,
}

/// One planned job: all `.mcache` entries residing in a single sibling `BERG` `.sdfdata` package slice.
#[derive(Clone)]
pub struct SnowdropJob {
    pub file: FileRef,
    pub items: Vec<SdfEntry>,
}

impl SnowdropJob {
    pub fn identity(&self) -> Vec<String> {
        std::iter::once(format!(
            "snowdrop-sdf:{}:{}:{}",
            self.file.root,
            self.file.rel,
            self.file.loc.len()
        ))
        .chain(self.items.iter().map(|e| {
            let blks: String = e
                .blks
                .iter()
                .map(|b| format!("{b:04x}"))
                .collect::<Vec<_>>()
                .join(",");
            format!(
                "{:x}:{:x}:{:x}:{}:{}:[{}]:{}",
                e.off,
                e.rsize,
                e.csize,
                e.ctype,
                e.blks.len(),
                blks,
                e.name
            )
        }))
        .collect()
    }
}

pub type SnowdropPlan = (Vec<SnowdropJob>, HashSet<(usize, String)>);

/// `snowdrop_objects(raw, where)`: the shader objects of one decoded Snowdrop cache record.
/// Each GLSLC (NVN1) or NVN2 control section sits immediately before its code area.
pub fn snowdrop_objects(raw: &[u8], wh: &str) -> Res<Vec<Shader>> {
    let mut out = Vec::new();
    for c in find_all(raw, &CTL_MAGIC) {
        if c + NVN2_KEY_CTL <= raw.len() && nvn2_ctl(&raw[c..c + NVN2_KEY_CTL]) {
            let nc = u32le(raw, c + 0x30)? as usize;
            let nk = u32le(raw, c + 0x44)? as usize;
            let Some(end) = c.checked_add(nc).and_then(|v| v.checked_add(nk)) else {
                continue;
            };
            if nc < NVN2_KEY_CTL || nc & 3 != 0 || nk == 0 || end > raw.len() {
                continue;
            }
            let (ctl, code) = (&raw[c..c + nc], &raw[c + nc..end]);
            if let Some(st) = nvn2_stage(ctl, code)
                && check(st, ctl, code)?.is_none()
            {
                out.push(Shader::new(format!("{wh}:{c:#x}"), st, ctl, code));
            }
            continue;
        }
        if c + 0x708 > raw.len() {
            continue;
        }
        let nc = u32le(raw, c + 0x20)? as usize;
        let nk = u32le(raw, c + 0x704)? as usize;
        let Some(end) = c.checked_add(nc).and_then(|v| v.checked_add(nk)) else {
            continue;
        };
        if nc < 0x760 || nc & 3 != 0 || nk < 0x34 || end > raw.len() {
            continue;
        }
        let (ctl, code) = (&raw[c..c + nc], &raw[c + nc..end]);
        if let Some(st) = glslc_stage(ctl, code)?
            && check(st, ctl, code)?.is_none()
        {
            out.push(Shader::new(format!("{wh}:{c:#x}"), st, ctl, code));
        }
    }
    Ok(out)
}

/// Extract NVN2 shader objects from a single `SNOWDROP_NVN2` (`0xdabc02ef`) `.mcache` payload.
pub fn mcache_shaders(raw: &[u8], wh: &str) -> Res<Vec<Shader>> {
    if raw.len() < 20 || &raw[..4] != SNOWDROP_NVN2 {
        red!("{wh}: truncated Snowdrop cache header");
    }
    let nraw = u32le(raw, 12)? as usize;
    let nstored = u32le(raw, 16)? as usize;
    let Some(end) = 20usize.checked_add(nstored) else {
        red!("{wh}: stored bytes out of bounds");
    };
    if nstored == 0 || end > raw.len() {
        red!("{wh}: stored bytes out of bounds");
    }
    let body = zlib_decompress(&raw[20..end])
        .map_err(|e| Failure::Red(format!("{wh}: corrupt Snowdrop cache stream: {e}")))?;
    if body.len() != nraw {
        red!("{wh}: expected {nraw} raw bytes, got {}", body.len());
    }
    snowdrop_objects(&body, wh)
}

fn read_le_var(data: &[u8], pos: usize, len: usize, label: &str) -> Res<u64> {
    if len == 0 {
        return Ok(0);
    }
    if len > 8 || pos.checked_add(len).is_none_or(|e| e > data.len()) {
        red!("{label}: truncated Snowdrop WEST TOC entry");
    }
    let mut buf = [0u8; 8];
    buf[..len].copy_from_slice(&data[pos..pos + len]);
    Ok(u64::from_le_bytes(buf))
}

fn push_latin1(dst: &mut String, bytes: &[u8]) {
    dst.reserve(bytes.len());
    for &b in bytes {
        dst.push(char::from(b));
    }
}

/// `snowdrop_sdf_toc(path, label)`: parse a Snowdrop v43+ WEST `.sdftoc` radix tree and return
/// the `.mcache` entries grouped by package ID.
pub fn parse_sdf_toc(toc: &[u8], label: &str) -> Res<BTreeMap<u16, Vec<SdfEntry>>> {
    if toc.len() < 0x60 || &toc[..4] != SNOWDROP_TOC {
        return Ok(BTreeMap::new());
    }
    let ver = u32le(toc, 4)?;
    let raw_sz = u32le(toc, 8)? as usize;
    let comp_sz = u32le(toc, 12)? as usize;
    if ver < SNOWDROP_V43 {
        return Ok(BTreeMap::new());
    }
    let start = toc
        .len()
        .checked_sub(comp_sz)
        .and_then(|v| v.checked_sub(0x30));
    let Some(start) = start else {
        red!("{label}: unexpected Snowdrop WEST v{ver} TOC layout");
    };
    if start < 0x60
        || &toc[toc.len() - 0x30..toc.len() - 0x28] != b"massive\0"
        || &toc[toc.len() - 8..] != b"ubisoft\0"
    {
        red!("{label}: unexpected Snowdrop WEST v{ver} TOC layout");
    }
    let data = zlib_decompress(&toc[start..start + comp_sz])
        .map_err(|e| Failure::Red(format!("{label}: corrupt Snowdrop WEST TOC stream: {e}")))?;
    if data.len() != raw_sz {
        red!(
            "{label}: Snowdrop WEST TOC length {} != {raw_sz}",
            data.len()
        );
    }

    let mut by_pkg: BTreeMap<u16, Vec<SdfEntry>> = BTreeMap::new();
    let mut stack: Vec<(usize, String)> = vec![(0, String::new())];
    // Upstream Python walks the radix tree without deduplicating offsets so shared suffix nodes
    // (DAGs) are visited under every prefix. Bound total node visits instead to guard against
    // cyclic malformed TOCs without dropping shared DAG paths.
    let max_visits = data.len().saturating_mul(4).max(65_536);
    let mut visits = 0usize;

    while let Some((pos, prefix)) = stack.pop() {
        if pos >= data.len() {
            continue;
        }
        visits += 1;
        if visits > max_visits {
            red!("{label}: Snowdrop WEST TOC exceeds node visit limit");
        }
        let b = data[pos];
        if b == 0 {
            continue;
        }
        if (1..=0x1f).contains(&b) {
            let n = b as usize;
            let end = pos
                .checked_add(1 + n)
                .filter(|&e| e <= data.len())
                .ok_or_else(|| Failure::Red(format!("{label}: truncated Snowdrop WEST prefix")))?;
            let mut next = prefix;
            push_latin1(&mut next, &data[pos + 1..end]);
            stack.push((end, next));
        } else if (0x41..=0x5a).contains(&b) {
            let v = (b - 0x41) as usize;
            let has_sfx = v > 10;
            let nparts = if has_sfx { v - 11 } else { v };
            let mut p = pos + 1;
            let mut parts: Vec<(u16, u64, u64, u64, u8, Vec<u16>)> = Vec::with_capacity(nparts);
            if nparts > 0 {
                p = p
                    .checked_add(4)
                    .filter(|&q| q < data.len())
                    .ok_or_else(|| {
                        Failure::Red(format!("{label}: truncated Snowdrop WEST leaf header"))
                    })?;
                let dlen = (data[p] & 3) as usize;
                p += 1;
                if dlen != 0 {
                    p = p
                        .checked_add(dlen + 8)
                        .filter(|&q| q <= data.len())
                        .ok_or_else(|| {
                            Failure::Red(format!("{label}: truncated Snowdrop WEST leaf digest"))
                        })?;
                }
                for _ in 0..nparts {
                    if p >= data.len() {
                        red!("{label}: truncated Snowdrop WEST part flags");
                    }
                    let fl = data[p];
                    p += 1;
                    let rlen = ((fl & 3) + 1) as usize;
                    let rsize = read_le_var(&data, p, rlen, label)?;
                    p += rlen;
                    let (ctype, csize) = if fl & 0x20 != 0 {
                        if p + 2 > data.len() {
                            red!("{label}: truncated Snowdrop WEST compression header");
                        }
                        let ctype = data[p];
                        let sb = data[p + 1];
                        p += 2;
                        let cl1 = (sb & 0x0f) as usize;
                        let cl2 = (sb >> 4) as usize;
                        let csize = read_le_var(&data, p, cl1, label)?;
                        p = p
                            .checked_add(cl1 + cl2)
                            .filter(|&q| q <= data.len())
                            .ok_or_else(|| {
                                Failure::Red(format!("{label}: truncated Snowdrop WEST csize"))
                            })?;
                        (ctype, csize)
                    } else {
                        (0u8, rsize)
                    };
                    let streamed = (fl >> 6) & 1 != 0;
                    let olen = ((fl >> 2) & 7) as usize;
                    let off = read_le_var(&data, p, olen, label)?;
                    p += olen;
                    if p + 2 > data.len() {
                        red!("{label}: truncated Snowdrop WEST package ID");
                    }
                    let pkg = u16le(&data, p)?;
                    p += 2;
                    let mut blks = Vec::new();
                    if ctype != 0 && !streamed && rsize > SNOWDROP_BLOCK as u64 {
                        let nb = ((rsize + 0xffff) >> 16) as usize;
                        if nb > 1 {
                            let bytes_needed = nb.checked_mul(2).ok_or_else(|| {
                                Failure::Red(format!("{label}: Snowdrop WEST block count overflow"))
                            })?;
                            if p.checked_add(bytes_needed).is_none_or(|e| e > data.len()) {
                                red!("{label}: truncated Snowdrop WEST block table");
                            }
                            blks.reserve(nb);
                            for i in 0..nb {
                                blks.push(u16le(&data, p + i * 2)?);
                            }
                            p += bytes_needed;
                        }
                    }
                    parts.push((pkg, off, rsize, csize, ctype, blks));
                }
            }
            let mut name = prefix;
            if has_sfx {
                if p >= data.len() {
                    red!("{label}: truncated Snowdrop WEST suffix length");
                }
                let sn = data[p] as usize;
                p += 1;
                if p.checked_add(sn).is_none_or(|e| e > data.len()) {
                    red!("{label}: truncated Snowdrop WEST suffix");
                }
                push_latin1(&mut name, &data[p..p + sn]);
            }
            if name.ends_with(".mcache") {
                for (pkg, off, rsize, csize, ctype, blks) in parts {
                    by_pkg.entry(pkg).or_default().push(SdfEntry {
                        off,
                        rsize,
                        csize,
                        ctype,
                        blks,
                        name: name.clone(),
                    });
                }
            }
        } else {
            if pos + 5 > data.len() {
                red!("{label}: truncated Snowdrop WEST branch node");
            }
            let right = u32le(&data, pos + 1)? as usize;
            stack.push((right, prefix.clone()));
            stack.push((pos + 5, prefix));
        }
    }

    Ok(by_pkg)
}

fn parent_dir(rel: &str) -> &str {
    rel.rsplit_once('/').map_or("", |(d, _)| d)
}

fn base_name(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

/// Match `^sdf-[^-]+-(\d+)` on a `.sdfdata` file basename and return its package ID.
fn parse_sdf_pkg_id(base: &str) -> Option<u16> {
    let rest = base.strip_prefix("sdf-")?;
    let (tag, after_dash) = rest.split_once('-')?;
    if tag.is_empty() {
        return None;
    }
    let digit_len = after_dash
        .bytes()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if digit_len == 0 {
        return None;
    }
    after_dash[..digit_len].parse::<u16>().ok()
}

/// `snowdrop_sdf_jobs(files, heads)`: plan jobs for Snowdrop v43+ WEST `.sdftoc` archives
/// (*Star Wars Outlaws*), taking the `.sdftoc` and sibling `BERG` `.sdfdata` slices out of plain scan.
pub fn plan(files: &[FileRef]) -> Result<SnowdropPlan, SplitError> {
    let mut jobs = Vec::new();
    let mut taken: HashSet<(usize, String)> = HashSet::new();
    let mut by_dir: HashMap<(usize, &str), Vec<&FileRef>> = HashMap::new();
    for f in files {
        by_dir
            .entry((f.root, parent_dir(&f.rel)))
            .or_default()
            .push(f);
    }

    for f in files {
        if !f.rel.ends_with(".sdftoc") {
            continue;
        }
        let Ok(src) = f.loc.open() else {
            continue;
        };
        let Ok(head) = src.read(0, 8) else {
            continue;
        };
        if head.len() < 8
            || &head[..4] != SNOWDROP_TOC
            || u32::from_le_bytes(head[4..8].try_into().unwrap()) < SNOWDROP_V43
        {
            continue;
        }
        let toc_bytes = src.read_all().map_err(|e| SplitError::Io(e.to_string()))?;
        let label = format!("/{}", f.rel);
        let by_pkg = parse_sdf_toc(&toc_bytes, &label).map_err(|e| match e {
            Failure::Red(m) => SplitError::Red(m),
            Failure::Unsupported(m) => SplitError::Unsupported(m),
            Failure::NoTree(m) => SplitError::Red(m),
        })?;
        if by_pkg.is_empty() {
            continue;
        }
        taken.insert((f.root, f.rel.clone()));
        let mut pkg_files: HashMap<u16, &FileRef> = HashMap::new();
        if let Some(siblings) = by_dir.get(&(f.root, parent_dir(&f.rel))) {
            for s in siblings {
                if !s.rel.ends_with(".sdfdata") {
                    continue;
                }
                let Ok(ssrc) = s.loc.open() else {
                    continue;
                };
                let Ok(shead) = ssrc.read(0, 4) else {
                    continue;
                };
                if shead.as_slice() != b"BERG" {
                    continue;
                }
                taken.insert((s.root, s.rel.clone()));
                if let Some(pkg) = parse_sdf_pkg_id(base_name(&s.rel)) {
                    pkg_files.insert(pkg, *s);
                }
            }
        }
        for (pkg, mut items) in by_pkg {
            let Some(&sf) = pkg_files.get(&pkg) else {
                return Err(SplitError::Red(format!(
                    "/{}: missing Snowdrop SDF package {pkg} for .mcache shaders",
                    f.rel
                )));
            };
            items.sort();
            jobs.push(SnowdropJob {
                file: sf.clone(),
                items,
            });
        }
    }

    Ok((jobs, taken))
}

/// `snowdrop_sdf_shaders`: extract shaders from indexed Snowdrop v43 `.mcache` entries
/// (stored or Oodle-compressed) in a sibling `.sdfdata` slice.
pub fn extract_shaders(
    cx: &Ctx<'_>,
    src: &dyn Source,
    rel: &str,
    items: &[SdfEntry],
) -> Res<Vec<Shader>> {
    let mut found = Vec::new();
    let io = |e: std::io::Error| Failure::Red(format!("OSError: {e}"));

    for item in items {
        let wh = format!("/{rel}#SNOWDROP@{}", item.name);
        let rsize = usize::try_from(item.rsize)
            .map_err(|_| Failure::Red(format!("{wh}: decoded size overflow")))?;
        if rsize > crate::inflate::MAX_DECODED {
            red!(
                "{wh}: {}",
                crate::inflate::cap_error(crate::inflate::MAX_DECODED)
            );
        }
        let raw = match item.ctype {
            0 => src.read(item.off, rsize).map_err(io)?,
            2 => {
                let Some(dec) = cx.oodle else {
                    return Err(Failure::Unsupported(format!(
                        "{wh}: Oodle decompression required for Snowdrop SDF"
                    )));
                };
                if !item.blks.is_empty() {
                    let mut parts = Vec::with_capacity(rsize.min(1 << 20));
                    let mut pos = item.off;
                    let mut done = 0usize;
                    for &bsz in &item.blks {
                        let want = SNOWDROP_BLOCK.min(rsize.saturating_sub(done));
                        if bsz == 0 {
                            let chunk = src.read(pos, want).map_err(io)?;
                            pos = pos.saturating_add(chunk.len() as u64);
                            parts.extend_from_slice(&chunk);
                        } else {
                            let comp = src.read(pos, bsz as usize).map_err(io)?;
                            pos = pos.saturating_add(comp.len() as u64);
                            let block = dec.decode(&comp, want, false).map_err(|e| {
                                Failure::Red(format!("{wh}: Oodle decode failed: {e}"))
                            })?;
                            parts.extend_from_slice(&block);
                        }
                        done += want;
                    }
                    parts
                } else {
                    let csize = usize::try_from(item.csize)
                        .map_err(|_| Failure::Red(format!("{wh}: compressed size overflow")))?;
                    let comp = src.read(item.off, csize).map_err(io)?;
                    dec.decode(&comp, rsize, false)
                        .map_err(|e| Failure::Red(format!("{wh}: Oodle decode failed: {e}")))?
                }
            }
            other => {
                red!("{wh}: unsupported Snowdrop SDF compression type {other}");
            }
        };

        if raw.len() != rsize {
            red!("{wh}: decoded {} bytes, expected {rsize}", raw.len());
        }
        if raw.len() >= 4 && &raw[..4] == SNOWDROP_NVN2 {
            found.extend(mcache_shaders(&raw, &wh)?);
        } else {
            found.extend(crate::archive::snowdrop_shaders(cx, &raw, &wh, false)?);
        }
    }

    Ok(found)
}

/// Run one [`SnowdropJob`] and return its [`FileResult`] (matching `scan_special` semantics).
pub fn scan(cx: &Ctx<'_>, job: &SnowdropJob) -> Result<FileResult, String> {
    let r = (|| -> Res<FileResult> {
        let src = job
            .file
            .loc
            .open()
            .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
        let found = extract_shaders(cx, &src, &job.file.rel, &job.items)?;
        finish(cx, &job.file.rel, found, std::iter::empty(), Trees::new())
    })();
    match r {
        Ok(res) => Ok(res),
        Err(Failure::Unsupported(m)) => Err(m),
        Err(e) => {
            let rel = job.file.rel.clone();
            let msg = e.to_string();
            let why = if msg
                .trim_start_matches('/')
                .starts_with(rel.trim_start_matches('/'))
            {
                msg
            } else {
                format!("{rel}: {msg}")
            };
            cx.print(&format!("[RED] {why} (its shaders are left out)"));
            Ok(FileResult {
                rel,
                uniq: vec![],
                pairs: vec![],
                extra: crate::scan_types::Extra::Unreadable { why, count: 1 },
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctl::{CTL_MAGIC, GFX_MAGIC, St};
    use crate::image::Loc;
    use crate::oodle::OodleDecoder;
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write;
    use std::path::PathBuf;

    struct TestDir(PathBuf);
    impl TestDir {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "ibuilder-snowdrop-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn zlib_compress(d: &[u8]) -> Vec<u8> {
        let mut e = ZlibEncoder::new(Vec::new(), Compression::default());
        e.write_all(d).unwrap();
        e.finish().unwrap()
    }

    fn nvn2_shader(stage: St) -> (Vec<u8>, Vec<u8>) {
        let mut ctl = vec![0u8; 0x80];
        let mut code = vec![0u8; 0x100];
        let ctl_len = ctl.len() as u32;
        let code_len = code.len() as u32;
        ctl[..4].copy_from_slice(&CTL_MAGIC);
        ctl[0x04..0x08].copy_from_slice(&0xc9u32.to_le_bytes());
        ctl[0x30..0x34].copy_from_slice(&ctl_len.to_le_bytes());
        ctl[0x44..0x48].copy_from_slice(&code_len.to_le_bytes());
        match stage {
            St::Cs => ctl[0x56] = 5,
            _ => {
                let idx: u32 = match stage {
                    St::Vs => 1,
                    St::Hs => 2,
                    St::Ds => 3,
                    St::Gs => 4,
                    St::Ps => 5,
                    _ => unreachable!(),
                };
                code[0x00..0x04].copy_from_slice(&((idx << 10) | 1).to_le_bytes());
                if stage == St::Ps {
                    code[0x18..0x1c].copy_from_slice(&1u32.to_le_bytes());
                }
            }
        }
        (ctl, code)
    }

    fn nvn1_shader(stage: St) -> (Vec<u8>, Vec<u8>) {
        let mut ctl = vec![0u8; 0x880];
        let mut code = vec![0u8; 0x100];
        let ctl_len = ctl.len() as u32;
        let code_len = code.len() as u32;
        ctl[..4].copy_from_slice(&CTL_MAGIC);
        ctl[0x20..0x24].copy_from_slice(&ctl_len.to_le_bytes());
        ctl[0x704..0x708].copy_from_slice(&code_len.to_le_bytes());
        code[..4].copy_from_slice(&GFX_MAGIC);
        let idx: u32 = match stage {
            St::Vs => 1,
            St::Ps => 5,
            _ => 1,
        };
        code[0x30..0x34].copy_from_slice(&((idx << 10) | 1).to_le_bytes());
        if stage == St::Ps {
            code[0x48..0x4c].copy_from_slice(&1u32.to_le_bytes());
        }
        (ctl, code)
    }

    fn nvn2_mcache(stage: St) -> Vec<u8> {
        let (ctl, code) = nvn2_shader(stage);
        let mut body = b"meta".to_vec();
        body.extend_from_slice(&ctl);
        body.extend_from_slice(&code);
        let packed = zlib_compress(&body);
        let mut out = SNOWDROP_NVN2.to_vec();
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&(packed.len() as u32).to_le_bytes());
        out.extend_from_slice(&packed);
        out
    }

    fn build_leaf_stored(pkg: u16, off: u8, rsize: u16, sfx: &str) -> Vec<u8> {
        let fl = 1u8 | (1u8 << 2); // 2-byte rsize, 1-byte offset, uncompressed
        let mut out = vec![0x41 + 11 + 1];
        out.extend_from_slice(&[0u8; 4]);
        out.push(0); // dlen = 0
        out.push(fl);
        out.extend_from_slice(&rsize.to_le_bytes());
        out.push(off);
        out.extend_from_slice(&pkg.to_le_bytes());
        out.push(sfx.len() as u8);
        out.extend_from_slice(sfx.as_bytes());
        out
    }

    fn build_toc(tree: &[u8], version: u32) -> Vec<u8> {
        let z_tree = zlib_compress(tree);
        let mut toc = SNOWDROP_TOC.to_vec();
        toc.extend_from_slice(&version.to_le_bytes());
        toc.extend_from_slice(&(tree.len() as u32).to_le_bytes());
        toc.extend_from_slice(&(z_tree.len() as u32).to_le_bytes());
        toc.resize(0x60, 0);
        toc.extend_from_slice(&z_tree);
        toc.extend_from_slice(b"massive\0");
        toc.extend_from_slice(&[0u8; 0x20]);
        toc.extend_from_slice(b"ubisoft\0");
        toc
    }

    struct MockOodle;
    impl OodleDecoder for MockOodle {
        fn decode(&self, comp: &[u8], raw_len: usize, _legacy: bool) -> Result<Vec<u8>, String> {
            // Simple XOR-0x55 reversible mock codec
            if comp.len() != raw_len {
                return Err(format!("mock oodle len {} != {raw_len}", comp.len()));
            }
            Ok(comp.iter().map(|b| b ^ 0x55).collect())
        }
    }

    #[test]
    fn west_v43_sdftoc_and_nvn2_mcache_end_to_end() {
        let vs_raw = nvn2_mcache(St::Vs);
        let ps_raw = nvn2_mcache(St::Ps);
        let mut sdfdata = b"BERG".to_vec();
        sdfdata.extend_from_slice(&43u32.to_le_bytes());
        sdfdata.resize(64, 0);
        let off_vs = sdfdata.len() as u8;
        sdfdata.extend_from_slice(&vs_raw);
        let off_ps = sdfdata.len() as u8;
        sdfdata.extend_from_slice(&ps_raw);

        let prefix = b"helix/shadercache/nvn2/";
        let left = build_leaf_stored(1, off_vs, vs_raw.len() as u16, "a.mcache");
        let right = build_leaf_stored(1, off_ps, ps_raw.len() as u16, "b.mcache");
        let branch_off = 1 + prefix.len();
        let right_off = (branch_off + 5 + left.len()) as u32;
        let mut tree = vec![prefix.len() as u8];
        tree.extend_from_slice(prefix);
        tree.push(0x80);
        tree.extend_from_slice(&right_off.to_le_bytes());
        tree.extend_from_slice(&left);
        tree.extend_from_slice(&right);
        let toc = build_toc(&tree, 43);

        let dir = TestDir::new("snowdrop-v43");
        let toc_p = dir.path().join("sdf.sdftoc");
        let dat_p = dir.path().join("sdf-A-0001.sdfdata");
        std::fs::write(&toc_p, &toc).unwrap();
        std::fs::write(&dat_p, &sdfdata).unwrap();

        let files = vec![
            FileRef {
                root: 0,
                rel: "helix/sdf.sdftoc".into(),
                loc: Loc::Path(toc_p.clone(), toc.len() as u64),
            },
            FileRef {
                root: 0,
                rel: "helix/sdf-A-0001.sdfdata".into(),
                loc: Loc::Path(dat_p.clone(), sdfdata.len() as u64),
            },
        ];

        let (jobs, taken) = plan(&files).unwrap();
        assert_eq!(jobs.len(), 1);
        assert!(taken.contains(&(0, "helix/sdf.sdftoc".into())));
        assert!(taken.contains(&(0, "helix/sdf-A-0001.sdfdata".into())));
        assert_eq!(jobs[0].items.len(), 2);
        assert_eq!(jobs[0].items[0].name, "helix/shadercache/nvn2/a.mcache");
        assert_eq!(jobs[0].items[1].name, "helix/shadercache/nvn2/b.mcache");

        let rules = crate::ctl::KeyRules::default();
        let zstd = crate::zstd::Ruzstd;
        let trees = crate::unity::Trees::new();
        let dicts = std::collections::HashMap::new();
        let findex = crate::split::FileIndex::empty();
        let log = |_: &str| {};
        let cx = Ctx {
            rules: &rules,
            zstd: &zstd,
            common: None,
            borrowed: &trees,
            zdicts: &dicts,
            log: &log,
            files: &findex,
            oodle: None,
            bahs_var: Default::default(),
            target_nvn2: None,
        };
        let src = jobs[0].file.loc.open().unwrap();
        let found = extract_shaders(&cx, &src, &jobs[0].file.rel, &jobs[0].items).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].st, St::Vs);
        assert_eq!(found[1].st, St::Ps);
        assert!(found.iter().all(|s| s.label.contains("#SNOWDROP@")));
    }

    #[test]
    fn west_v43_oodle_compressed_mcache() {
        let cs_raw = nvn2_mcache(St::Cs);
        let oodle_comp: Vec<u8> = cs_raw.iter().map(|b| b ^ 0x55).collect();
        let mut sdfdata = b"BERG".to_vec();
        sdfdata.extend_from_slice(&43u32.to_le_bytes());
        sdfdata.resize(64, 0);
        let off = sdfdata.len() as u64;
        sdfdata.extend_from_slice(&oodle_comp);

        let item = SdfEntry {
            off,
            rsize: cs_raw.len() as u64,
            csize: oodle_comp.len() as u64,
            ctype: 2,
            blks: vec![],
            name: "helix/shadercache/nvn2/cs.mcache".into(),
        };
        let src = crate::source::MemSource(&sdfdata);

        let rules = crate::ctl::KeyRules::default();
        let zstd = crate::zstd::Ruzstd;
        let trees = crate::unity::Trees::new();
        let dicts = std::collections::HashMap::new();
        let findex = crate::split::FileIndex::empty();
        let log = |_: &str| {};

        // Without Oodle decoder: returns Unsupported mentioning Oodle
        let cx_none = Ctx {
            rules: &rules,
            zstd: &zstd,
            common: None,
            borrowed: &trees,
            zdicts: &dicts,
            log: &log,
            files: &findex,
            oodle: None,
            bahs_var: Default::default(),
            target_nvn2: None,
        };
        let err = extract_shaders(
            &cx_none,
            &src,
            "helix/sdf-A-0001.sdfdata",
            std::slice::from_ref(&item),
        )
        .unwrap_err();
        assert!(matches!(err, Failure::Unsupported(ref m) if m.contains("Oodle")));

        // With Oodle decoder: extracts the NVN2 compute shader
        let mock = MockOodle;
        let cx = Ctx {
            rules: &rules,
            zstd: &zstd,
            common: None,
            borrowed: &trees,
            zdicts: &dicts,
            log: &log,
            files: &findex,
            oodle: Some(&mock),
            bahs_var: Default::default(),
            target_nvn2: None,
        };
        let found = extract_shaders(&cx, &src, "helix/sdf-A-0001.sdfdata", &[item]).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].st, St::Cs);
    }

    #[test]
    fn snowdrop_objects_supports_both_nvn1_and_nvn2() {
        let (ctl1, code1) = nvn1_shader(St::Vs);
        let (ctl2, code2) = nvn2_shader(St::Ps);
        let mut raw = b"hdr".to_vec();
        raw.extend_from_slice(&ctl1);
        raw.extend_from_slice(&code1);
        raw.extend_from_slice(b"pad");
        raw.extend_from_slice(&ctl2);
        raw.extend_from_slice(&code2);
        let got = snowdrop_objects(&raw, "/mixed#SNOWDROP@0x0").unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].st, St::Vs);
        assert_eq!(got[1].st, St::Ps);
    }

    #[test]
    fn toc_rejects_bad_footer_and_missing_package() {
        let bad = build_toc(&[0], 43);
        let mut corrupted = bad.clone();
        let len = corrupted.len();
        corrupted[len - 1] = b'X';
        let err = parse_sdf_toc(&corrupted, "/bad.sdftoc").unwrap_err();
        assert!(
            err.to_string()
                .contains("unexpected Snowdrop WEST v43 TOC layout")
        );

        // Older version (< 43) is ignored (returns empty map)
        let old = build_toc(&[0], 22);
        assert!(parse_sdf_toc(&old, "/old.sdftoc").unwrap().is_empty());

        // Missing sibling package file returns Red error
        let leaf = build_leaf_stored(7, 64, 16, "a.mcache");
        let toc = build_toc(&leaf, 43);
        let dir = TestDir::new("snowdrop-missing-pkg");
        let toc_p = dir.path().join("sdf.sdftoc");
        std::fs::write(&toc_p, &toc).unwrap();
        let files = vec![FileRef {
            root: 0,
            rel: "helix/sdf.sdftoc".into(),
            loc: Loc::Path(toc_p, toc.len() as u64),
        }];
        let err = plan(&files).err().unwrap();
        assert!(
            err.to_string()
                .contains("missing Snowdrop SDF package 7 for .mcache shaders")
        );
    }

    /// Minimal valid zstd frame with one raw (uncompressed) block containing `payload` verbatim.
    fn raw_zstd_frame(payload: &[u8]) -> Vec<u8> {
        assert!(payload.len() < (1 << 21));
        let mut f = vec![0x28, 0xb5, 0x2f, 0xfd]; // ZSTD_MAGIC
        // Frame_Header_Descriptor: Single_Segment_Flag=1 (0x20), FCS_Field_Size=2 (0x40 => 2 bytes, +256)
        // Simpler: Single_Segment_Flag=0, Window_Descriptor=0x00, no FCS (FHD=0x00)
        f.push(0x00); // FHD
        f.push(0x00); // Window_Descriptor
        // Block_Header (3 bytes LE): Last_Block=1, Block_Type=0 (Raw), Block_Size=payload.len()
        let bh = ((payload.len() as u32) << 3) | 1;
        f.extend_from_slice(&bh.to_le_bytes()[..3]);
        f.extend_from_slice(payload);
        f
    }

    #[test]
    fn snowdrop_shaders_handles_nvn2_in_single_pass_and_zstd_windows() {
        let (ctl_nvn1, code_nvn1) = nvn1_shader(St::Vs);
        let rec_nvn2 = nvn2_mcache(St::Ps);
        // Build a c5 (zlib) record for NVN1
        let mut raw_nvn1 = b"hdr".to_vec();
        raw_nvn1.extend_from_slice(&ctl_nvn1);
        raw_nvn1.extend_from_slice(&code_nvn1);
        let z_nvn1 = zlib_compress(&raw_nvn1);
        let mut rec_c5 = vec![0xc5, 0x00, 0xcd, 0xab];
        rec_c5.extend_from_slice(&[0u8; 8]);
        rec_c5.extend_from_slice(&(raw_nvn1.len() as u32).to_le_bytes());
        rec_c5.extend_from_slice(&(z_nvn1.len() as u32).to_le_bytes());
        rec_c5.extend_from_slice(&z_nvn1);

        // Wrap an NVN2 record in a raw zstd chunk so its literal `ef 02 bc da` sits inside the chunk window
        let wrapped_nvn2 = raw_zstd_frame(&rec_nvn2);

        let mut berg = b"BERG\x2b\0\0\0".to_vec();
        berg.extend_from_slice(&rec_nvn2);
        berg.extend_from_slice(&rec_c5);
        berg.extend_from_slice(&wrapped_nvn2);

        let rules = crate::ctl::KeyRules::default();
        let zstd = crate::zstd::Ruzstd;
        let trees = crate::unity::Trees::new();
        let dicts = std::collections::HashMap::new();
        let findex = crate::split::FileIndex::empty();
        let log = |_: &str| {};
        let cx = Ctx {
            rules: &rules,
            zstd: &zstd,
            common: None,
            borrowed: &trees,
            zdicts: &dicts,
            log: &log,
            files: &findex,
            oodle: None,
            bahs_var: Default::default(),
            target_nvn2: None,
        };

        let found = crate::archive::snowdrop_shaders(&cx, &berg, "/test.sdfdata", true).unwrap();
        // Order: bare NVN2 (Ps), bare c5 (Vs), then zstd-wrapped NVN2 (Ps) — NOT scanned twice!
        assert_eq!(
            found.len(),
            3,
            "got {:?}",
            found.iter().map(|s| &s.label).collect::<Vec<_>>()
        );
        assert_eq!(found[0].st, St::Ps);
        assert!(found[0].label.starts_with("/test.sdfdata#SNOWDROP@"));
        assert_eq!(found[1].st, St::Vs);
        assert!(found[1].label.starts_with("/test.sdfdata#SNOWDROP@"));
        assert_eq!(found[2].st, St::Ps);
        assert!(found[2].label.contains("#SDFZSTD@"));
    }
}
