//! The containers `vk_shaders.py` opens beside bare SPIR-V, bgfx and `.gro`: REI's UCFB archives (STAR WARS Battlefront Classic Collection), The Forge's `@FSL`
//! shader binaries, Hovercraft's `.dtz` title archives (Nintendo 64 - Nintendo Classics, `dm/tools/hovercraft.py`), each of which gives `(offset of the module, SPIR-V)`, and
//! Pixelbite's CRAB archives (Space Marshals 3's `.bar`), whose modules have names.

use crate::vk::whole_module;
use ibuilder_shadersplit::inflate::{Wrap, run_as_zlib};
use ibuilder_shadersplit::source::Source;
use std::collections::HashSet;
use std::sync::OnceLock;

/// What a `.dtz` may expand to: the Python takes 1 GiB (`decompressobj.decompress(..., 1 << 30)`), which would end the app on a phone. A title archive holds an N64 game
/// (64 MiB at most) and its shaders; past this it gives none, and the game translates them while it runs
const DTZ_CAP: usize = 256 << 20;

/// The head of a CRAB archive: its magic and version 1
pub(crate) const CRAB_HEAD: [u8; 8] = *b"CRAB\x01\0\0\0";
/// The directory of a CRAB archive is read whole: some thousand files take some hundred KB. One past this is no directory (the archives go up to 4 GiB, and a damaged one
/// can say that all of it is)
const CRAB_TOC_CAP: u64 = 16 << 20;

/// `crab_modules(f)`: `(name, SPIR-V)` of the uncompressed `.spv` members of a CRAB archive, from the directory at its end (its other files, a game's assets, are never
/// read). A directory that is cut or runs over gives nothing at all
pub(crate) fn crab_modules(f: &dyn Source) -> std::io::Result<Vec<(String, Vec<u8>)>> {
    let total = f.len();
    if total < 20 || f.read(0, 8)? != CRAB_HEAD {
        return Ok(Vec::new());
    }
    let tail = f.read(total - 8, 8)?;
    if tail.len() != 8 || &tail[4..] != b"CAOE" {
        return Ok(Vec::new());
    }
    let toc_at = u32::from_le_bytes(tail[..4].try_into().unwrap()) as u64;
    if toc_at < 8 || toc_at + 4 > total - 8 {
        return Ok(Vec::new());
    }
    let toc_size = total - 8 - toc_at;
    if toc_size > CRAB_TOC_CAP {
        eprintln!(
            "[glvk] a CRAB archive with a directory of more than {} MiB is left out",
            CRAB_TOC_CAP >> 20
        );
        return Ok(Vec::new());
    }
    let toc = f.read(toc_at, toc_size as usize)?;
    let Some(members) = crab_members(&toc, toc_at) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    // each range once, and never more than the archive holds: names over one another's bytes would else read it many times
    let (mut seen, mut room) = (HashSet::new(), toc_at);
    for (name, at, size) in members {
        if !seen.insert((at, size)) {
            continue;
        }
        let Some(left) = room.checked_sub(size) else {
            break;
        };
        room = left;
        let data = f.read(at, size as usize)?;
        if data.len() as u64 == size && whole_module(&data, 0, data.len()) {
            out.push((name, data));
        }
    }
    Ok(out)
}

/// The `(name, offset, size)` of the members a CRAB directory gives as uncompressed `.spv` files inside the archive's body; `None`: it is not whole
fn crab_members(toc: &[u8], toc_at: u64) -> Option<Vec<(String, u64, u64)>> {
    let u32_at = |a: usize| Some(u32::from_le_bytes(toc.get(a..a + 4)?.try_into().unwrap()));
    let count = u32_at(0)?;
    let mut out = Vec::new();
    let mut pos = 4;
    for _ in 0..count {
        // u32 offset, u32 size, u8 flags (0: stored), u16 name length, the name with its NUL, u32
        let (at, size) = (u32_at(pos)? as u64, u32_at(pos + 4)? as u64);
        let flags = *toc.get(pos + 8)?;
        let name_size =
            u16::from_le_bytes(toc.get(pos + 9..pos + 11)?.try_into().unwrap()) as usize;
        let name = toc.get(pos + 11..pos + 11 + name_size)?;
        pos += 11 + name_size + 4;
        if pos > toc.len() {
            return None;
        }
        let end = name.iter().rposition(|&c| c != 0).map_or(0, |i| i + 1);
        let name = String::from_utf8_lossy(&name[..end]);
        if flags == 0
            && name.to_lowercase().ends_with(".spv")
            // the name goes into the library's table, whose columns and lines a control character would break
            && !name.contains(char::is_control)
            && at >= 8
            && size >= 24
            && size % 4 == 0
            && at + size <= toc_at
        {
            out.push((name.into_owned(), at, size));
        }
    }
    Some(out)
}

/// `ucfb_modules(f)`: the vertex and fragment modules of a UCFB archive, read chunk by chunk (its other assets are seeked past: a level file is large)
pub(crate) fn ucfb_modules(f: &dyn Source) -> std::io::Result<Vec<(u64, Vec<u8>)>> {
    let mut out = Vec::new();
    let mut pending = vec![(0u64, f.len())];
    while let Some((mut start, end)) = pending.pop() {
        // `ucfb_chunks`: the tag and payload bounds of each word-aligned chunk
        while start + 8 <= end {
            let h = f.read(start, 8)?;
            if h.len() != 8 {
                break;
            }
            let size = u32::from_le_bytes(h[4..].try_into().unwrap()) as u64;
            let (payload, limit) = (start + 8, start + 8 + size);
            if limit > end {
                break;
            }
            match &h[..4] {
                b"ucfb" | b"BIN_" | b"SHDR" | b"PIPE" | b"VSP_" | b"PSP_" => {
                    pending.push((payload, limit))
                }
                b"VS__" | b"PS__" if size >= 28 => {
                    let h = f.read(payload, 8)?;
                    if h.len() == 8 {
                        let n = u32::from_le_bytes(h[..4].try_into().unwrap()) as u64;
                        if n == size - 4 && h[4..] == 0x0723_0203u32.to_le_bytes() {
                            let data = f.read(payload + 4, n as usize)?;
                            if data.len() as u64 == n && whole_module(&data, 0, data.len()) {
                                out.push((payload + 4, data));
                            }
                        }
                    }
                }
                _ => {}
            }
            start = (limit + 3) & !3;
        }
    }
    Ok(out)
}

/// `fsl_modules(data)`: the SPIR-V derivatives of a The Forge `@FSL` shader binary (its header is 36 bytes from 1.54, 12 in 1.53)
pub(crate) fn fsl_modules(data: &[u8]) -> Vec<(u64, Vec<u8>)> {
    if data.len() < 36 || !data.starts_with(b"@FSL") {
        return Vec::new();
    }
    let count = u32::from_le_bytes(data[4..8].try_into().unwrap()) as u64;
    if count == 0 {
        return Vec::new();
    }
    let len = data.len() as u64;
    let u64_at = |at: u64| {
        let a = at as usize;
        u64::from_le_bytes(data[a..a + 8].try_into().unwrap())
    };
    for header in [36u64, 12] {
        let table_end = header + 24 * count;
        if table_end > len {
            continue;
        }
        // (offset, size) of each derivative: in order, past the table and inside the file
        let entries: Vec<(u64, u64)> = (0..count)
            .map(|i| header + 24 * i)
            .map(|at| (u64_at(at + 8), u64_at(at + 16)))
            .collect();
        let mut pos = table_end;
        let bad = entries.iter().any(|&(offset, size)| {
            if offset < pos {
                return true;
            }
            pos = offset.saturating_add(size);
            pos > len
        });
        if bad {
            continue;
        }
        let modules: Vec<(u64, Vec<u8>)> = entries
            .iter()
            .filter(|&&(o, n)| whole_module(data, o as usize, (o + n) as usize))
            .map(|&(o, n)| (o, data[o as usize..(o + n) as usize].to_vec()))
            .collect();
        if !modules.is_empty() {
            return modules;
        }
    }
    Vec::new()
}

/// `read_dtz(path)` + the `.spv` records of `records(data)`: a whole zlib stream, or nothing
pub(crate) fn dtz_modules(file: &[u8]) -> Vec<(u64, Vec<u8>)> {
    let data = match run_as_zlib(file, Wrap::Zlib, Some(DTZ_CAP)) {
        Ok(r) if r.eof && r.used == file.len() => r.out,
        Ok(r) if r.out.len() >= DTZ_CAP => {
            eprintln!(
                "[glvk] a .dtz archive of more than {} MiB unpacked is left out: its shaders are translated while the game runs",
                DTZ_CAP >> 20
            );
            return Vec::new();
        }
        _ => return Vec::new(),
    };
    static RECORD: OnceLock<regex::bytes::Regex> = OnceLock::new();
    let record = RECORD.get_or_init(|| {
        regex::bytes::Regex::new(r"(?-u)\xc7\x71\x16\x3e\x00\x00\xf8\x81").unwrap()
    });
    let u16_at = |a: usize| u16::from_le_bytes([data[a], data[a + 1]]) as usize;
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(m) = record.find_at(&data, pos) {
        let header = m.start();
        let name_start = header + 26;
        if name_start > data.len() {
            break;
        }
        let (name_size, size) = (
            u16_at(header + 20),
            (u16_at(header + 22) << 16) + u16_at(header + 24),
        );
        pos = m.end();
        let start = name_start + name_size;
        let end = start + size;
        if name_size == 0 || end > data.len() {
            continue;
        }
        let name = &data[name_start..start];
        let Some((0, name)) = name.split_last() else {
            continue;
        };
        if name.contains(&0) {
            continue;
        }
        if name.to_ascii_lowercase().ends_with(b".spv") && whole_module(&data, start, end) {
            out.push((start as u64, data[start..end].to_vec()));
        }
        pos = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ibuilder_shadersplit::source::MemSource;

    /// The smallest module `whole_module` takes, told apart by its last word
    fn module(n: u32) -> Vec<u8> {
        crate::spv::bytes(&[0x0723_0203, 0x1_0000, 0, 20, 0, (2 << 16) | 17, n])
    }

    /// A CRAB archive of `(name, bytes, flags)`, and where its directory is
    fn crab(entries: &[(&str, Vec<u8>, u8)]) -> (Vec<u8>, usize) {
        let mut body = CRAB_HEAD.to_vec();
        let mut toc = (entries.len() as u32).to_le_bytes().to_vec();
        for (name, data, flags) in entries {
            toc.extend((body.len() as u32).to_le_bytes());
            toc.extend((data.len() as u32).to_le_bytes());
            toc.push(*flags);
            toc.extend((name.len() as u16 + 1).to_le_bytes());
            toc.extend(name.as_bytes());
            toc.extend([0; 5]);
            body.extend(data);
        }
        let at = body.len();
        body.extend(toc);
        body.extend((at as u32).to_le_bytes());
        body.extend(b"CAOE");
        (body, at)
    }

    fn names(b: &[u8]) -> Vec<String> {
        let found = crab_modules(&MemSource(b)).unwrap();
        found.into_iter().map(|(n, _)| n).collect()
    }

    #[test]
    fn crab_members_by_name() {
        let (b, _) = crab(&[
            ("a.frag.spv", module(1), 0),
            ("tex.pvr", vec![7; 64], 0),
            ("b.vert.SPV", module(2), 0),
            ("packed.spv", module(3), 1),
            ("not-one.spv", vec![9; 32], 0),
            ("odd\nname.spv", module(4), 0),
        ]);
        let found = crab_modules(&MemSource(&b)).unwrap();
        assert_eq!(
            found,
            [
                ("a.frag.spv".to_string(), module(1)),
                ("b.vert.SPV".to_string(), module(2))
            ]
        );
    }

    #[test]
    fn a_damaged_crab_archive_gives_nothing_it_does_not_hold() {
        let (b, toc) = crab(&[("a.spv", module(1), 0), ("b.spv", module(2), 0)]);
        assert_eq!(names(&b).len(), 2);
        // cut anywhere, the directory's address is gone with the end
        for n in 0..b.len() {
            assert!(names(&b[..n]).is_empty(), "{n}");
        }
        // every byte of the directory and of its address, changed
        for i in toc..b.len() {
            for v in [0, 1, 0x7f, 0xff] {
                let mut d = b.clone();
                d[i] = v;
                for (_, data) in crab_modules(&MemSource(&d)).unwrap() {
                    assert!(data == module(1) || data == module(2), "{i} {v:#x}");
                }
            }
        }
        // more entries than the directory holds, and a member that runs into the directory
        let mut d = b.clone();
        d[toc..toc + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(names(&d).is_empty());
        let mut d = b.clone();
        d[toc + 8..toc + 12].copy_from_slice(&(b.len() as u32 & !3).to_le_bytes());
        assert_eq!(names(&d), ["b.spv"]);
    }

    #[test]
    fn a_crab_archive_is_never_read_twice() {
        // counts what is asked of the archive
        struct Counted<'a>(MemSource<'a>, std::sync::atomic::AtomicU64);
        impl Source for Counted<'_> {
            fn len(&self) -> u64 {
                self.0.len()
            }
            fn read_at(&self, off: u64, buf: &mut [u8]) -> std::io::Result<usize> {
                self.1
                    .fetch_add(buf.len() as u64, std::sync::atomic::Ordering::Relaxed);
                self.0.read_at(off, buf)
            }
        }
        // 1000 names over the same 64 KiB, each from another place: 64 MiB if each were read
        let big = vec![7u8; 1 << 16];
        let mut toc = 1000u32.to_le_bytes().to_vec();
        for i in 0..1000u32 {
            toc.extend((8 + 4 * i).to_le_bytes());
            toc.extend(((1u32 << 16) - 4 * i).to_le_bytes());
            toc.push(0);
            toc.extend(5u16.to_le_bytes());
            toc.extend(b"x.spv\0\0\0\0");
        }
        let mut b = CRAB_HEAD.to_vec();
        b.extend(&big);
        let at = b.len() as u32;
        b.extend(&toc);
        b.extend(at.to_le_bytes());
        b.extend(b"CAOE");
        let s = Counted(MemSource(&b), Default::default());
        assert!(crab_modules(&s).unwrap().is_empty());
        let read = s.1.load(std::sync::atomic::Ordering::Relaxed);
        assert!(read <= b.len() as u64 + 16, "{read} bytes of {}", b.len());
    }
}
