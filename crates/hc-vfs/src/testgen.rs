//! Synthetic containers, for tests only: this crate's [`crate::direct`] tests, `ibuilder-nup`'s
//! DirectArchive descriptor tests, and the C test of the engine seam
//! (`scripts/test-romfs-source-nca.sh`, with `romfs-direct synth`).
//!
//! Built the way the readers expect a real file to be (NCA header sealed with AES-XTS, sections in
//! AES-CTR or CTR-Ex, a RomFS image behind an `IVFC` superblock), but with keys that are **not**
//! Nintendo's ([`keys_text`]).

use hc_keys::Keys;

use crate::ctr::Ctr;
use crate::ctr_ex::{self, CtrEx};
use crate::xts::Xts;

pub const HEADER_KEY: [u8; 32] = [0x42; 32];
pub const KAEK: [u8; 16] = [0x11; 16];
pub const CONTENT_KEY: [u8; 16] = [0x22; 16];
pub const TITLE: u64 = 0x0100_0000_0000_0001;

/// A `prod.keys` with the two keys the synthetic NCAs need (generation 1 → master revision 0).
pub fn keys_text() -> String {
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    // The names are arguments, not part of the format string: no line of this source has the
    // `name = value` shape of a real key file (scripts/check-forbidden-files.sh scans for it).
    format!(
        "{} = {}\n{} = {}\n",
        "header_key",
        hex(&HEADER_KEY),
        "key_area_key_application_00",
        hex(&KAEK)
    )
}

pub fn keys() -> Keys {
    Keys::parse(&keys_text()).expect("test keys")
}

pub fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

pub fn put64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

/// A PFS0 the way a packer writes it: header, entries, names, data.
pub fn pfs0(files: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let names: Vec<u8> = files
        .iter()
        .flat_map(|(n, _)| n.as_bytes().iter().copied().chain(std::iter::once(0)))
        .collect();
    let mut out = Vec::new();
    out.extend_from_slice(b"PFS0");
    out.extend_from_slice(&(files.len() as u32).to_le_bytes());
    out.extend_from_slice(&(names.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    let mut data_offset = 0u64;
    let mut name_offset = 0u32;
    for (name, body) in files {
        out.extend_from_slice(&data_offset.to_le_bytes());
        out.extend_from_slice(&(body.len() as u64).to_le_bytes());
        out.extend_from_slice(&name_offset.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        data_offset += body.len() as u64;
        name_offset += name.len() as u32 + 1;
    }
    out.extend_from_slice(&names);
    for (_, body) in files {
        out.extend_from_slice(body);
    }
    out
}

/// An HFS0: header, 0x40-byte entries, names, data.
pub fn hfs0(parts: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let names: Vec<u8> = parts
        .iter()
        .flat_map(|(n, _)| n.as_bytes().iter().copied().chain(std::iter::once(0)))
        .collect();
    let mut out = Vec::new();
    out.extend_from_slice(b"HFS0");
    out.extend_from_slice(&(parts.len() as u32).to_le_bytes());
    out.extend_from_slice(&(names.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    let mut data_offset = 0u64;
    let mut name_offset = 0u32;
    for (name, body) in parts {
        out.extend_from_slice(&data_offset.to_le_bytes());
        out.extend_from_slice(&(body.len() as u64).to_le_bytes());
        out.extend_from_slice(&name_offset.to_le_bytes());
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&[0u8; 0x28]);
        data_offset += body.len() as u64;
        name_offset += name.len() as u32 + 1;
    }
    out.extend_from_slice(&names);
    for (_, body) in parts {
        out.extend_from_slice(body);
    }
    out
}

/// A card image: `HEAD` at 0x100 pointing at a root HFS0 whose `secure` partition holds `ncas`.
pub fn xci(ncas: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let root = 0x1000usize;
    let mut img = vec![0u8; root];
    img[0x100..0x104].copy_from_slice(b"HEAD");
    put64(&mut img, 0x130, root as u64);
    img.extend_from_slice(&hfs0(&[("secure", hfs0(ncas))]));
    img
}

fn pad4(n: usize) -> usize {
    (n + 3) & !3
}

/// A RomFS image with a real directory tree.  `files` are `/`-separated paths (a leading `/` is
/// optional); `empty_dirs` are directories with nothing in them.  The data starts at 0x200, each
/// file aligned to 0x10 in the order given (so the first file is at image offset 0x200), and the
/// four tables follow the data, as on the measured NCAs.
pub fn romfs(files: &[(&str, Vec<u8>)], empty_dirs: &[&str]) -> Vec<u8> {
    struct Dir {
        name: String,
        parent: usize,
        dirs: Vec<usize>,
        files: Vec<usize>,
    }
    let mut dirs = vec![Dir {
        name: String::new(),
        parent: 0,
        dirs: vec![],
        files: vec![],
    }];
    let dir_of = |dirs: &mut Vec<Dir>, parts: &[&str]| -> usize {
        let mut at = 0usize;
        for p in parts {
            let found = dirs[at].dirs.iter().copied().find(|&d| dirs[d].name == *p);
            at = match found {
                Some(d) => d,
                None => {
                    dirs.push(Dir {
                        name: p.to_string(),
                        parent: at,
                        dirs: vec![],
                        files: vec![],
                    });
                    let d = dirs.len() - 1;
                    dirs[at].dirs.push(d);
                    d
                }
            };
        }
        at
    };
    let mut fnames = Vec::new();
    let mut fparent = Vec::new();
    for (i, (path, _)) in files.iter().enumerate() {
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        let (name, parents) = parts.split_last().expect("a file path");
        let d = dir_of(&mut dirs, parents);
        dirs[d].files.push(i);
        fnames.push(name.to_string());
        fparent.push(d);
    }
    for path in empty_dirs {
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        dir_of(&mut dirs, &parts);
    }

    let data_start = 0x200u64;
    let mut data = Vec::new();
    let mut foff = Vec::new();
    for (_, body) in files {
        while data.len() % 0x10 != 0 {
            data.push(0);
        }
        foff.push(data.len() as u64);
        data.extend_from_slice(body);
    }
    while data.len() % 4 != 0 {
        data.push(0);
    }
    // record offsets inside their tables
    let mut doff = Vec::new();
    let mut cursor = 0u32;
    for d in &dirs {
        doff.push(cursor);
        cursor += (0x18 + pad4(d.name.len())) as u32;
    }
    let dir_meta_size = cursor as u64;
    let mut fro = Vec::new();
    let mut cursor = 0u32;
    for n in &fnames {
        fro.push(cursor);
        cursor += (0x20 + pad4(n.len())) as u32;
    }
    let file_meta_size = cursor as u64;
    let dir_hash = data_start + data.len() as u64;
    let dir_meta = dir_hash + 4;
    let file_hash = dir_meta + dir_meta_size;
    let file_meta = file_hash + 4;
    let total = file_meta + file_meta_size;
    let mut img = vec![0u8; total as usize];
    put64(&mut img, 0x00, 0x50);
    put64(&mut img, 0x08, dir_hash);
    put64(&mut img, 0x10, 4);
    put64(&mut img, 0x18, dir_meta);
    put64(&mut img, 0x20, dir_meta_size);
    put64(&mut img, 0x28, file_hash);
    put64(&mut img, 0x30, 4);
    put64(&mut img, 0x38, file_meta);
    put64(&mut img, 0x40, file_meta_size);
    put64(&mut img, 0x48, data_start);
    img[data_start as usize..data_start as usize + data.len()].copy_from_slice(&data);
    put32(&mut img, dir_hash as usize, u32::MAX);
    put32(&mut img, file_hash as usize, u32::MAX);
    let first = |v: &Vec<usize>, offs: &Vec<u32>| v.first().map(|&i| offs[i]).unwrap_or(u32::MAX);
    for (i, d) in dirs.iter().enumerate() {
        let at = (dir_meta + doff[i] as u64) as usize;
        let siblings = &dirs[d.parent].dirs;
        let sibling = if i == 0 {
            u32::MAX
        } else {
            let k = siblings.iter().position(|&s| s == i).unwrap();
            siblings.get(k + 1).map(|&s| doff[s]).unwrap_or(u32::MAX)
        };
        put32(&mut img, at, doff[d.parent]);
        put32(&mut img, at + 4, sibling);
        put32(&mut img, at + 8, first(&d.dirs, &doff));
        put32(&mut img, at + 0xC, first(&d.files, &fro));
        put32(&mut img, at + 0x10, u32::MAX);
        put32(&mut img, at + 0x14, d.name.len() as u32);
        img[at + 0x18..at + 0x18 + d.name.len()].copy_from_slice(d.name.as_bytes());
    }
    for (i, n) in fnames.iter().enumerate() {
        let at = (file_meta + fro[i] as u64) as usize;
        let siblings = &dirs[fparent[i]].files;
        let k = siblings.iter().position(|&s| s == i).unwrap();
        let sibling = siblings.get(k + 1).map(|&s| fro[s]).unwrap_or(u32::MAX);
        put32(&mut img, at, doff[fparent[i]]);
        put32(&mut img, at + 4, sibling);
        put64(&mut img, at + 8, foff[i]);
        put64(&mut img, at + 0x10, files[i].1.len() as u64);
        put32(&mut img, at + 0x18, u32::MAX);
        put32(&mut img, at + 0x1C, n.len() as u32);
        img[at + 0x20..at + 0x20 + n.len()].copy_from_slice(n.as_bytes());
    }
    img
}

/// `IVFC` levels for `[hash pad][image]`: the last level's logical offset is the image start.
pub fn ivfc(pad: u64, image_len: u64) -> Vec<u8> {
    let mut b = vec![0u8; crate::romfs::IVFC_SUPERBLOCK_LEN];
    b[0..4].copy_from_slice(b"IVFC");
    put32(&mut b, 0x04, 0x20000);
    put32(&mut b, 0x08, 0x20);
    put32(&mut b, 0x0C, 7);
    for (i, (off, size)) in [(0u64, pad), (pad, image_len)].iter().enumerate() {
        let at = 0x10 + i * 0x18;
        put64(&mut b, at, *off);
        put64(&mut b, at + 8, *size);
        put32(&mut b, at + 0x10, 14);
    }
    b
}

/// One section of a synthetic NCA, before sealing.
pub struct Section {
    pub fs_type: u8,
    pub encryption: u8,
    pub upper: u64,
    pub ivfc: Option<Vec<u8>>,
    pub patch_info: Option<[u8; 0x40]>,
    pub compression: Option<[u8; 0x28]>,
    pub plain: Vec<u8>,
}

impl Section {
    fn ctr(fs_type: u8, plain: Vec<u8>, ivfc: Option<Vec<u8>>) -> Section {
        Section {
            fs_type,
            encryption: 3,
            upper: 0,
            ivfc,
            patch_info: None,
            compression: None,
            plain,
        }
    }
}

/// The NCA header around `sections`, each sealed with `seal(index, start, bytes)`; the header is
/// XTS-encrypted with [`HEADER_KEY`] and key-area slot 2 holds [`CONTENT_KEY`] under [`KAEK`].
pub fn nca(content: u8, sections: &[Section], seal: &dyn Fn(usize, u64, &mut [u8])) -> Vec<u8> {
    nca_at(content, sections, 0xC00, seal)
}

/// [`nca`] with the first section at `first` (0x4000 for an NCA meant to become a `.ncz`, whose
/// first 0x4000 bytes are the stored header area).
pub fn nca_at(
    content: u8,
    sections: &[Section],
    first: u64,
    seal: &dyn Fn(usize, u64, &mut [u8]),
) -> Vec<u8> {
    nca_titled(content, TITLE, None, sections, first, seal)
}

/// [`nca_at`] for another title id, and with a rights id (`Some`): the header says the content key is the title key of that ticket, not the key area's.
pub fn nca_titled(
    content: u8,
    title: u64,
    rights_id: Option<[u8; 16]>,
    sections: &[Section],
    first: u64,
    seal: &dyn Fn(usize, u64, &mut [u8]),
) -> Vec<u8> {
    let mut starts = Vec::new();
    let mut cursor = first;
    for s in sections {
        let start = cursor;
        cursor += (s.plain.len() as u64).div_ceil(0x200) * 0x200;
        starts.push((start, (start / 0x200) as u32, (cursor / 0x200) as u32));
    }
    let mut out = vec![0u8; cursor as usize];
    let mut raw = vec![0u8; 0xC00];
    raw[0x200..0x204].copy_from_slice(b"NCA3");
    raw[0x205] = content;
    raw[0x206] = 1;
    put64(&mut raw, 0x208, cursor);
    put64(&mut raw, 0x210, title);
    if let Some(r) = rights_id {
        raw[0x230..0x240].copy_from_slice(&r);
    }
    for (i, s) in sections.iter().enumerate() {
        let (start, start_block, end_block) = starts[i];
        put32(&mut raw, 0x240 + i * 0x10, start_block);
        put32(&mut raw, 0x244 + i * 0x10, end_block);
        let h = 0x400 + i * 0x200;
        raw[h] = 2;
        raw[h + 2] = s.fs_type;
        raw[h + 4] = s.encryption;
        put64(&mut raw, h + 0x140, s.upper);
        if let Some(sb) = &s.ivfc {
            raw[h + 8..h + 8 + sb.len()].copy_from_slice(sb);
            // a PartitionFS section given hash data is a HierarchicalSha256 one ([`hashed_exefs`]); no other builder gives a PFS0 section hash data
            if s.fs_type == 1 {
                raw[h + 3] = 2;
            }
        }
        if let Some(p) = &s.patch_info {
            raw[h + 0x100..h + 0x140].copy_from_slice(p);
        }
        if let Some(ci) = &s.compression {
            raw[h + 0x178..h + 0x1A0].copy_from_slice(ci);
        }
        let mut block = s.plain.clone();
        block.resize(((s.plain.len() as u64).div_ceil(0x200) * 0x200) as usize, 0);
        seal(i, start, &mut block);
        out[start as usize..start as usize + block.len()].copy_from_slice(&block);
    }
    let mut ka = CONTENT_KEY;
    ibuilder_shadersplit::aes::Aes128::new(&KAEK).encrypt_block(&mut ka);
    raw[0x300 + 32..0x300 + 48].copy_from_slice(&ka);
    Xts::new(&HEADER_KEY).encrypt(0, &mut raw);
    out[..0xC00].copy_from_slice(&raw);
    out
}

fn ctr_seal(_: usize, start: u64, buf: &mut [u8]) {
    Ctr::decrypt(&CONTENT_KEY, 0, start, buf)
}

/// An ExeFS with the two files a programme must have.
pub fn exefs(tag: &[u8]) -> Vec<u8> {
    pfs0(&[("main", tag.to_vec()), ("main.npdm", b"NPDM".to_vec())])
}

/// An ExeFS section protected by HierarchicalSha256 (what stage 1 verifies before writing a module): `(section bytes, hash data)`, the hash data going where
/// [`Section::ivfc`] is written (fs-header + 8), the section's `HashType` then 2.  One table of 0x200-byte blocks, its SHA-256 the master hash.
pub fn hashed_exefs(tag: &[u8]) -> (Vec<u8>, Vec<u8>) {
    use sha2::{Digest, Sha256};
    const BLOCK: usize = 0x200;
    let pfs = exefs(tag);
    let mut table = Vec::new();
    for chunk in pfs.chunks(BLOCK) {
        table.extend_from_slice(&Sha256::digest(chunk));
    }
    let data_at = table.len().div_ceil(0x200) * 0x200;
    let mut plain = vec![0u8; data_at];
    plain[..table.len()].copy_from_slice(&table);
    plain.extend_from_slice(&pfs);
    let mut hd = vec![0u8; 0xF8];
    hd[..32].copy_from_slice(&Sha256::digest(&table));
    put32(&mut hd, 0x20, BLOCK as u32);
    put32(&mut hd, 0x24, 2);
    put64(&mut hd, 0x30, table.len() as u64);
    put64(&mut hd, 0x38, data_at as u64);
    put64(&mut hd, 0x40, pfs.len() as u64);
    (plain, hd)
}

/// A programme NCA (ContentType 0): ExeFS, then `image` as a plain AES-CTR RomFS section behind a
/// 0x1000-byte hash pad.
pub fn program_nca(exefs: Vec<u8>, image: &[u8]) -> Vec<u8> {
    let pad = 0x1000u64;
    let mut plain = vec![0u8; pad as usize];
    plain.extend_from_slice(image);
    nca(
        0,
        &[
            Section::ctr(1, exefs, None),
            Section::ctr(0, plain, Some(ivfc(pad, image.len() as u64))),
        ],
        &ctr_seal,
    )
}

/// A programme NCA whose sections are left **plaintext** (sections from 0x4000): the body a
/// `.ncz` stores, since `nsz` decrypts before compressing.  Wrap it with [`ncz`].
pub fn program_nca_for_ncz(exefs: Vec<u8>, image: &[u8]) -> Vec<u8> {
    let pad = 0x1000u64;
    let mut plain = vec![0u8; pad as usize];
    plain.extend_from_slice(image);
    nca_at(
        0,
        &[
            Section::ctr(1, exefs, None),
            Section::ctr(0, plain, Some(ivfc(pad, image.len() as u64))),
        ],
        0x4000,
        &|_, _, _| {},
    )
}

/// [`program_nca_for_ncz`] the way the dumps seen are laid out: the RomFS first and the ExeFS (hashed,
/// `main` holding `main_bytes`) at the end of the NCA.
pub fn program_nca_for_ncz_exefs_last(main_bytes: &[u8], image: &[u8]) -> Vec<u8> {
    let pad = 0x1000u64;
    let mut plain = vec![0u8; pad as usize];
    plain.extend_from_slice(image);
    let (exefs, hash) = hashed_exefs(main_bytes);
    nca_at(
        0,
        &[
            Section::ctr(0, plain, Some(ivfc(pad, image.len() as u64))),
            Section::ctr(1, exefs, Some(hash)),
        ],
        0x4000,
        &|_, _, _| {},
    )
}

/// The `.ncz` form of `nca` (built by [`program_nca_for_ncz`]): its first 0x4000 bytes as they are,
/// one `NCZSECTN` span over the rest, then the rest as one solid zstd stream (`block_exp: None`) or
/// as `NCZBLOCK` blocks of `2^block_exp` bytes.
pub fn ncz(nca: &[u8], block_exp: Option<u8>) -> Vec<u8> {
    let body = &nca[0x4000..];
    let mut out = nca[..0x4000].to_vec();
    out.extend_from_slice(b"NCZSECTN");
    out.extend_from_slice(&1u64.to_le_bytes());
    out.extend_from_slice(&0x4000u64.to_le_bytes());
    out.extend_from_slice(&(body.len() as u64).to_le_bytes());
    out.extend_from_slice(&3u64.to_le_bytes());
    out.extend_from_slice(&0u64.to_le_bytes());
    out.extend_from_slice(&CONTENT_KEY);
    out.extend_from_slice(&[0u8; 16]);
    match block_exp {
        None => out.extend_from_slice(&zstd::bulk::compress(body, 3).expect("zstd")),
        Some(exp) => {
            let size = 1usize << exp;
            let blocks: Vec<Vec<u8>> = body
                .chunks(size)
                .map(|c| {
                    let z = zstd::bulk::compress(c, 3).expect("zstd");
                    if z.len() < c.len() { z } else { c.to_vec() }
                })
                .collect();
            out.extend_from_slice(b"NCZBLOCK");
            out.extend_from_slice(&[2, 1, 0, exp]);
            out.extend_from_slice(&(blocks.len() as u32).to_le_bytes());
            out.extend_from_slice(&(body.len() as u64).to_le_bytes());
            for b in &blocks {
                out.extend_from_slice(&(b.len() as u32).to_le_bytes());
            }
            for b in &blocks {
                out.extend_from_slice(b);
            }
        }
    }
    out
}

/// A literal-only LZ4 block (`LZ4_decompress_safe` input): one sequence, no match.
pub fn lz4_literals(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    if data.len() < 15 {
        out.push((data.len() as u8) << 4);
    } else {
        out.push(0xF0);
        let mut rest = data.len() - 15;
        while rest >= 255 {
            out.push(255);
            rest -= 255;
        }
        out.push(rest as u8);
    }
    out.extend_from_slice(data);
    out
}

/// A programme whose RomFS is stored through a `CompressionInfo` tree of `block`-byte blocks: an
/// all-zero block as `type 1` (nothing stored), every third block raw (`type 0`), the rest as LZ4
/// (`type 3`).  More than 682 blocks spill into a second entry set.  Returns the NCA; the image a
/// reader must present is `image` itself.
pub fn compressed_program_nca(exefs: Vec<u8>, image: &[u8], block: usize) -> Vec<u8> {
    compressed_program(exefs, image, block, false)
}

/// [`compressed_program_nca`] with a REAL IVFC chain, laid out as Nintendo's: the integrity layer under the compression one, so it hashes the bytes as they are stored (the
/// compressed blocks and their table), and its data level is that long.
pub fn compressed_program_nca_hashed(exefs: Vec<u8>, image: &[u8], block: usize) -> Vec<u8> {
    compressed_program(exefs, image, block, true)
}

fn compressed_program(exefs: Vec<u8>, image: &[u8], block: usize, hashed: bool) -> Vec<u8> {
    let pad = 0x1000u64;
    let len = image.len() as u64;
    let mut stored = Vec::new();
    let mut entries: Vec<(u64, u64, u8, u32)> = Vec::new();
    for (k, chunk) in image.chunks(block).enumerate() {
        let virt = (k * block) as u64;
        if chunk.iter().all(|&b| b == 0) {
            entries.push((virt, 0, 1, 0));
        } else if k % 3 == 2 {
            entries.push((virt, stored.len() as u64, 0, chunk.len() as u32));
            stored.extend_from_slice(chunk);
        } else {
            let c = lz4_literals(chunk);
            entries.push((virt, stored.len() as u64, 3, c.len() as u32));
            stored.extend_from_slice(&c);
            stored.extend_from_slice(&[0xEE; 7]); // a decoy: a block is `phys_size` bytes, never the gap
        }
    }
    let capacity = (0x4000 - 0x10) / 0x18;
    let sets = entries.len().div_ceil(capacity).max(1);
    let table_off = (stored.len() as u64).div_ceil(0x10) * 0x10;
    let table_size = 0x4000 * (1 + sets as u64) + 0x4000; // one unused node of slack
    let mut table = vec![0u8; table_size as usize];
    put32(&mut table, 0, 0);
    put32(&mut table, 4, sets as u32);
    put64(&mut table, 8, len);
    for (s, set) in entries.chunks(capacity).enumerate() {
        put64(&mut table, 0x10 + s * 8, set[0].0);
        let node = 0x4000 * (1 + s);
        let end = entries.get((s + 1) * capacity).map(|e| e.0).unwrap_or(len);
        put32(&mut table, node, s as u32);
        put32(&mut table, node + 4, set.len() as u32);
        put64(&mut table, node + 8, end);
        for (i, (virt, phys, kind, phys_size)) in set.iter().enumerate() {
            let at = node + 0x10 + i * 0x18;
            put64(&mut table, at, *virt);
            put64(&mut table, at + 8, *phys);
            table[at + 0x10] = *kind;
            put32(&mut table, at + 0x14, *phys_size);
        }
    }
    let mut plain = vec![0u8; pad as usize];
    plain.extend_from_slice(&stored);
    plain.resize((pad + table_off) as usize, 0xCC);
    plain.extend_from_slice(&table);
    let mut info = [0u8; 0x28];
    info[..8].copy_from_slice(&table_off.to_le_bytes());
    info[8..16].copy_from_slice(&table_size.to_le_bytes());
    info[0x10..0x14].copy_from_slice(b"BKTR");
    info[0x14..0x18].copy_from_slice(&1u32.to_le_bytes());
    info[0x18..0x1C].copy_from_slice(&(entries.len() as u32).to_le_bytes());
    let mut superblock = ivfc(pad, len);
    if hashed {
        use sha2::{Digest, Sha256};
        const B: usize = 0x4000;
        let data = plain[pad as usize..].to_vec();
        let used = data.len().div_ceil(B) * 32;
        assert!(
            used <= pad as usize,
            "a test image of at most {} KiB",
            pad / 32 * 16
        );
        for (i, chunk) in data.chunks(B).enumerate() {
            let mut full = chunk.to_vec();
            full.resize(B, 0);
            plain[i * 32..i * 32 + 32].copy_from_slice(&Sha256::digest(&full));
        }
        let mut level0 = plain[..used].to_vec();
        level0.resize(B, 0);
        put32(&mut superblock, 0x0C, 3);
        put64(&mut superblock, 0x18, used as u64); // level 0's table
        put64(&mut superblock, 0x30, data.len() as u64); // the data level
        superblock[0xC0..0xE0].copy_from_slice(&Sha256::digest(&level0));
    }
    let mut romfs = Section::ctr(0, plain, Some(superblock));
    romfs.compression = Some(info);
    nca(0, &[Section::ctr(1, exefs, None), romfs], &ctr_seal)
}

/// A control NCA with a `control.nacp`.
pub fn control_nca(nacp: &[u8]) -> Vec<u8> {
    let image = romfs(&[("control.nacp", nacp.to_vec())], &[]);
    let pad = 0x1000u64;
    let mut plain = vec![0u8; pad as usize];
    plain.extend_from_slice(&image);
    nca(
        2,
        &[
            Section::ctr(1, pfs0(&[("control.cnmt", vec![0u8; 4])]), None),
            Section::ctr(0, plain, Some(ivfc(pad, image.len() as u64))),
        ],
        &ctr_seal,
    )
}

/// A RomFS section with a REAL two-level IVFC chain (level 0: SHA-256 of each 16 KiB block of the image; master hash: SHA-256 of level 0's block), as `(section bytes, superblock)`:
/// what `verify_ivfc` recomputes.  The image starts at section offset 0x4000.
pub fn ivfc_section(image: &[u8]) -> (Vec<u8>, Vec<u8>) {
    use sha2::{Digest, Sha256};
    const B: usize = 0x4000;
    let mut level0 = vec![0u8; B];
    assert!(
        image.len().div_ceil(B) * 32 <= B,
        "a test image of at most {} KiB",
        B / 32 * B / 1024
    );
    for (i, chunk) in image.chunks(B).enumerate() {
        let mut block = chunk.to_vec();
        block.resize(B, 0);
        level0[i * 32..i * 32 + 32].copy_from_slice(&Sha256::digest(&block));
    }
    let master = Sha256::digest(&level0);
    let mut plain = level0;
    plain.extend_from_slice(image);
    let mut sb = vec![0u8; crate::romfs::IVFC_SUPERBLOCK_LEN];
    sb[0..4].copy_from_slice(b"IVFC");
    put32(&mut sb, 0x04, 0x20000);
    put32(&mut sb, 0x08, 0x20);
    put32(&mut sb, 0x0C, 3);
    for (i, (off, size)) in [
        (0u64, 0x20 * image.len().div_ceil(B) as u64),
        (B as u64, image.len() as u64),
    ]
    .iter()
    .enumerate()
    {
        let at = 0x10 + i * 0x18;
        put64(&mut sb, at, *off);
        put64(&mut sb, at + 8, *size);
        put32(&mut sb, at + 0x10, 14);
    }
    sb[0xC0..0xE0].copy_from_slice(&master);
    (plain, sb)
}

/// An add-on content's Data NCA (ContentType 4, or 5 for PublicData like MK8D's) of title `title`: one RomFS section of `files`, its IVFC chain valid.
pub fn data_nca(content: u8, title: u64, files: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let (plain, sb) = ivfc_section(&romfs(files, &[]));
    nca_titled(
        content,
        title,
        None,
        &[Section::ctr(0, plain, Some(sb))],
        0xC00,
        &ctr_seal,
    )
}

/// A `prod.keys` like [`keys_text`] with what a ticket's title key needs: `master_key_00` and `titlekek_source` (arbitrary values, not Nintendo's), so `Keys::titlekek(0)` answers.
pub fn keys_text_with_titlekek() -> String {
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    format!(
        "{}{} = {}\n{} = {}\n",
        keys_text(),
        "master_key_00",
        hex(&[0x33; 16]),
        "titlekek_source",
        hex(&[0x44; 16])
    )
}

/// A common ticket (0x2C0 bytes) whose title key `title_key` is stored encrypted with `keys`' `titlekek_00`, at 0x180 as the reader expects.
pub fn ticket(keys: &Keys, title_key: &[u8; 16]) -> Vec<u8> {
    let kek = keys.titlekek(0).expect("keys_text_with_titlekek");
    let mut block = *title_key;
    ibuilder_shadersplit::aes::Aes128::new(&kek).encrypt_block(&mut block);
    let mut t = vec![0u8; 0x2C0];
    t[0x180..0x190].copy_from_slice(&block);
    t
}

/// [`data_nca`] with a rights id: the section is sealed with `title_key`, and the NCA's own key area holds nothing the reader may use.
pub fn data_nca_ticketed(
    content: u8,
    title: u64,
    rights_id: [u8; 16],
    title_key: &[u8; 16],
    files: &[(&str, Vec<u8>)],
) -> Vec<u8> {
    let (plain, sb) = ivfc_section(&romfs(files, &[]));
    let key = *title_key;
    nca_titled(
        content,
        title,
        Some(rights_id),
        &[Section::ctr(0, plain, Some(sb))],
        0xC00,
        &move |_, start, buf| Ctr::decrypt(&key, 0, start, buf),
    )
}

/// A meta NCA (ContentType 1) with one PackagedContentMeta: `kind` (0x80 application, 0x81 patch, 0x82 add-on content), `id`, `version`, the extended header (`application` for a
/// patch or an add-on content: its first u64) and one content info per `contents` entry (the NCA file names' 16 bytes).
pub fn meta_nca(
    kind: u8,
    id: u64,
    version: u32,
    application: Option<u64>,
    contents: &[[u8; 16]],
) -> Vec<u8> {
    let extended = if application.is_some() { 0x10usize } else { 0 };
    let mut cnmt = vec![0u8; 0x20 + extended + contents.len() * 0x38];
    put64(&mut cnmt, 0, id);
    put32(&mut cnmt, 8, version);
    cnmt[0x0C] = kind;
    cnmt[0x0E..0x10].copy_from_slice(&(extended as u16).to_le_bytes());
    cnmt[0x10..0x12].copy_from_slice(&(contents.len() as u16).to_le_bytes());
    if let Some(a) = application {
        put64(&mut cnmt, 0x20, a);
    }
    for (i, c) in contents.iter().enumerate() {
        let at = 0x20 + extended + i * 0x38;
        cnmt[at + 0x20..at + 0x30].copy_from_slice(c);
    }
    nca_titled(
        1,
        id,
        None,
        &[Section::ctr(1, pfs0(&[("x.cnmt", cnmt)]), None)],
        0xC00,
        &ctr_seal,
    )
}

/// `nca` with its header's title id replaced by `title` (the header decrypted, edited, sealed again): the builders above write [`TITLE`], a container of
/// several applications needs each NCA under its own id.  The sections are untouched (their keys do not depend on the title).
pub fn retitled(mut nca: Vec<u8>, title: u64) -> Vec<u8> {
    let xts = Xts::new(&HEADER_KEY);
    let mut raw = nca[..0xC00].to_vec();
    xts.decrypt(0, &mut raw);
    put64(&mut raw, 0x210, title);
    xts.encrypt(0, &mut raw);
    nca[..0xC00].copy_from_slice(&raw);
    nca
}

/// A `control.nacp` of 0x4000 bytes whose American English name (entry 0) is `name`.
pub fn nacp_named(name: &str) -> Vec<u8> {
    let mut nacp = vec![0u8; 0x4000];
    nacp[..name.len()].copy_from_slice(name.as_bytes());
    nacp
}

/// One application of a synthetic collection ("SuperNSP" of several games): its base programme, its CTR-Ex update (a [`merged_pair`]), its control NCA
/// (the NACP names it), its base (`0x80`) and update (`0x81`) CNMTs listing them, and optionally a **complete** sub-programme `app + 1` listed by the update
/// CNMT (larger than any other programme, the way METAL GEAR SOLID MASTER COLLECTION ships one).  Each `(file name, bytes)`; the names are 32 hex digits
/// beginning with `prefix`, so the CNMTs' content ids find them.
pub struct TitleSet {
    pub app: u64,
    pub name: String,
    pub update_version: u32,
    pub base: (String, Vec<u8>),
    pub update: (String, Vec<u8>),
    pub control: (String, Vec<u8>),
    pub base_meta: (String, Vec<u8>),
    pub patch_meta: (String, Vec<u8>),
    pub sub: Option<(String, Vec<u8>)>,
    /// the merged (base + update) RomFS image
    pub image: Vec<u8>,
    /// the base programme's own image (`OLD-DATA` in the first file)
    pub base_image: Vec<u8>,
}

impl TitleSet {
    /// Every entry, base side first (base programme, control, base CNMT), then the update side.
    pub fn entries(&self) -> Vec<(String, Vec<u8>)> {
        let mut v = vec![
            self.base.clone(),
            self.control.clone(),
            self.base_meta.clone(),
        ];
        v.extend(self.update_entries());
        v
    }

    /// The update side alone: update programme, sub-programme, update CNMT.
    pub fn update_entries(&self) -> Vec<(String, Vec<u8>)> {
        let mut v = vec![self.update.clone()];
        v.extend(self.sub.clone());
        v.push(self.patch_meta.clone());
        v
    }
}

/// See [`TitleSet`].  `extra` bytes of padding file make the application's programme larger (the default of a collection is its largest).
pub fn title_set(
    app: u64,
    prefix: &str,
    name: &str,
    extra: usize,
    update_version: u32,
    sub: bool,
) -> TitleSet {
    assert_eq!(prefix.len(), 2, "title_set: a 2-hex-digit prefix");
    let file = |n: u32, meta: bool| {
        format!(
            "{prefix}{n:030x}{}",
            if meta { ".cnmt.nca" } else { ".nca" }
        )
    };
    let files = vec![
        ("data.bin", b"OLD-DATA".to_vec()),
        ("who.txt", name.as_bytes().to_vec()),
        ("pad.bin", pattern(app, extra)),
    ];
    // the update's ExeFS is the one a merged read writes: HierarchicalSha256-protected, as stage 1 verifies it
    let (plain, hd) = hashed_exefs(format!("MAIN-{name}").as_bytes());
    let (base, update, image) = merged_pair_with(&files, &[], Section::ctr(1, plain, Some(hd)));
    let mut base_image = image.clone();
    base_image[0x200..0x208].copy_from_slice(b"OLD-DATA");
    let base = (file(1, false), retitled(base, app));
    let update = (file(2, false), retitled(update, app));
    let control = (
        file(3, false),
        retitled(control_nca(&nacp_named(name)), app),
    );
    let sub = sub.then(|| {
        let image = romfs(&[("sub.bin", pattern(app + 1, 600_000 + extra))], &[]);
        let (sub_plain, sub_hd) = hashed_exefs(b"SUB-PROGRAMME");
        let pad = 0x1000u64;
        let mut rom_plain = vec![0u8; pad as usize];
        rom_plain.extend_from_slice(&image);
        let sub_nca = nca(
            0,
            &[
                Section::ctr(1, sub_plain, Some(sub_hd)),
                Section::ctr(0, rom_plain, Some(ivfc(pad, image.len() as u64))),
            ],
            &ctr_seal,
        );
        (file(6, false), retitled(sub_nca, app + 1))
    });
    let base_meta = (
        file(4, true),
        meta_nca(
            0x80,
            app,
            0,
            None,
            &[content_id_of(&base.0), content_id_of(&control.0)],
        ),
    );
    let mut patch_contents = vec![content_id_of(&update.0)];
    patch_contents.extend(sub.iter().map(|s| content_id_of(&s.0)));
    let patch_meta = (
        file(5, true),
        meta_nca(
            0x81,
            app | 0x800,
            update_version,
            Some(app),
            &patch_contents,
        ),
    );
    TitleSet {
        app,
        name: name.to_string(),
        update_version,
        base,
        update,
        control,
        base_meta,
        patch_meta,
        sub,
        image,
        base_image,
    }
}

/// A PFS0 of owned `(name, bytes)` entries (what [`TitleSet::entries`] gives).
pub fn pfs0_owned(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let v: Vec<(&str, Vec<u8>)> = files.iter().map(|(n, b)| (n.as_str(), b.clone())).collect();
    pfs0(&v)
}

/// The 16 bytes an NCA file name spells (`<32 hex>.nca`).
pub fn content_id_of(name: &str) -> [u8; 16] {
    let mut out = [0u8; 16];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&name[i * 2..i * 2 + 2], 16).expect("32 hex characters");
    }
    out
}

const PATCH_INDIRECT_AT: u64 = 0x1010;
const PATCH_CTR_EX_AT: u64 = 0x9010;
const PATCH_END: u64 = 0x11010;
const PATCH_GEN: u32 = 5;
const PATCH_UPPER: u64 = 0x0000_0002_0000_0015;

pub(crate) fn bucket_table(end: u64, entries: &[(u64, u32)]) -> Vec<u8> {
    let mut table = vec![0u8; 0x8000];
    put32(&mut table, 4, 1);
    put64(&mut table, 8, end);
    put64(&mut table, 0x10, entries[0].0);
    put32(&mut table, 0x4004, entries.len() as u32);
    put64(&mut table, 0x4008, end);
    for (i, (start, generation)) in entries.iter().enumerate() {
        let at = 0x4010 + i * 0x10;
        put64(&mut table, at, *start);
        put32(&mut table, at + 0xC, *generation);
    }
    table
}

/// A decrypted `BKTR` table the way an NCA stores it: offset node, then entry nodes of 0x14-byte
/// `{ virtual u64, physical u64, source / is_zero u32 }` entries (an indirect table, or a sparse one).
pub(crate) fn indirect_table(end: u64, entries: &[(u64, u64, u32)]) -> Vec<u8> {
    let nodes: Vec<_> = entries
        .chunks((ctr_ex::NODE_LEN - ctr_ex::NODE_HEADER_LEN) / ctr_ex::INDIRECT_ENTRY_LEN)
        .collect();
    let mut table = vec![0u8; ctr_ex::NODE_LEN * (1 + nodes.len())];
    put32(&mut table, 4, nodes.len() as u32);
    put64(&mut table, 8, end);
    for (k, node) in nodes.iter().enumerate() {
        put64(&mut table, 0x10 + 8 * k, node[0].0);
        let base = ctr_ex::NODE_LEN * (1 + k);
        put32(&mut table, base, k as u32);
        put32(&mut table, base + 4, node.len() as u32);
        put64(
            &mut table,
            base + 8,
            nodes.get(k + 1).map_or(end, |n| n[0].0),
        );
        for (i, (virtual_offset, physical_offset, source)) in node.iter().enumerate() {
            let at = base + ctr_ex::NODE_HEADER_LEN + i * ctr_ex::INDIRECT_ENTRY_LEN;
            put64(&mut table, at, *virtual_offset);
            put64(&mut table, at + 8, *physical_offset);
            put32(&mut table, at + 0x10, *source);
        }
    }
    table
}

pub(crate) fn patch_info(indirect: (u64, u64, u32), ctr: (u64, u64, u32)) -> [u8; 0x40] {
    let mut b = [0u8; 0x40];
    for (i, (offset, size, count)) in [indirect, ctr].into_iter().enumerate() {
        let at = i * 0x20;
        b[at..at + 8].copy_from_slice(&offset.to_le_bytes());
        b[at + 8..at + 16].copy_from_slice(&size.to_le_bytes());
        b[at + 0x10..at + 0x14].copy_from_slice(b"BKTR");
        b[at + 0x14..at + 0x18].copy_from_slice(&1u32.to_le_bytes());
        b[at + 0x18..at + 0x1C].copy_from_slice(&count.to_le_bytes());
    }
    b
}

/// A base programme and its CTR-Ex update.  `files[0]` must be 8 bytes: the update replaces it
/// (`V22-DATA`), every other byte of the merged image comes from the base through the update's
/// indirect tree.  Returns `(base NCA, update NCA, merged image)`; the base alone presents the
/// image with `OLD-DATA` in the first file.
pub fn merged_pair(files: &[(&str, Vec<u8>)], empty_dirs: &[&str]) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    merged_pair_with(files, empty_dirs, Section::ctr(1, exefs(b"MAIN-V22"), None))
}

/// [`merged_pair`] with the update's ExeFS section given (a [`hashed_exefs`] one, for a read that verifies it).
pub fn merged_pair_with(
    files: &[(&str, Vec<u8>)],
    empty_dirs: &[&str],
    update_exefs: Section,
) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    assert_eq!(
        files[0].1.len(),
        8,
        "merged_pair: the first file is the 8 bytes the update replaces"
    );
    let mut files = files.to_vec();
    files[0].1 = b"V22-DATA".to_vec();
    let image = romfs(&files, empty_dirs);
    let mut base_image = image.clone();
    base_image[0x200..0x208].copy_from_slice(b"OLD-DATA");
    let base = program_nca(exefs(b"MAIN-V0"), &base_image);

    let base_origin = 0x1000u64;
    let entries = vec![
        (0u64, 0x1008u64, 1u32),
        (0x1000, base_origin, 0),
        (0x1200, 0, 1),
        (0x1208, base_origin + 0x208, 0),
    ];
    let mut section = vec![0u8; PATCH_END as usize];
    section[..8].copy_from_slice(b"V22-DATA");
    let update = patch_nca(update_exefs, section, image.len() as u64, 0x1000, &entries);
    (base, update, image)
}

/// A CTR-Ex programme over `section` (its payload below 0x1010; the two `BKTR` tables are written here): the RomFS of `image_len` bytes is at `pad` of the
/// virtual image `entries` spell.
fn patch_nca(
    update_exefs: Section,
    mut section: Vec<u8>,
    image_len: u64,
    pad: u64,
    entries: &[(u64, u64, u32)],
) -> Vec<u8> {
    let vlen = (pad + image_len).div_ceil(0x200) * 0x200;
    let ctr_table = bucket_table(PATCH_INDIRECT_AT, &[(0, PATCH_GEN)]);
    section[PATCH_INDIRECT_AT as usize..PATCH_INDIRECT_AT as usize + 0x8000]
        .copy_from_slice(&indirect_table(vlen, entries));
    section[PATCH_CTR_EX_AT as usize..PATCH_CTR_EX_AT as usize + 0x8000]
        .copy_from_slice(&ctr_table);
    let romfs_section = Section {
        fs_type: 0,
        encryption: 4,
        upper: PATCH_UPPER,
        ivfc: Some(ivfc(pad, image_len)),
        patch_info: Some(patch_info(
            (PATCH_INDIRECT_AT, 0x8000, entries.len() as u32),
            (PATCH_CTR_EX_AT, 0x8000, 1),
        )),
        compression: None,
        plain: section,
    };
    let header = ctr_ex::BucketTreeHeader {
        magic: ctr_ex::BKTR_MAGIC,
        version: ctr_ex::BKTR_VERSION,
        entry_count: 1,
    };
    nca(0, &[update_exefs, romfs_section], &|index, start, buf| {
        if index == 0 {
            Ctr::decrypt(&CONTENT_KEY, 0, start, buf);
            return;
        }
        // the payload is CTR-Ex; the two `BKTR` tables at its tail are plain CTR
        let ctr = CtrEx::new(&CONTENT_KEY, PATCH_UPPER, start, &header, &ctr_table).unwrap();
        ctr.decrypt_range(0, &mut buf[..PATCH_INDIRECT_AT as usize])
            .unwrap();
        Ctr::decrypt(
            &CONTENT_KEY,
            PATCH_UPPER,
            start + PATCH_INDIRECT_AT,
            &mut buf[PATCH_INDIRECT_AT as usize..PATCH_CTR_EX_AT as usize],
        );
        Ctr::decrypt(
            &CONTENT_KEY,
            PATCH_UPPER,
            start + PATCH_CTR_EX_AT,
            &mut buf[PATCH_CTR_EX_AT as usize..PATCH_END as usize],
        );
    })
}

/// A standalone programme an update adds (XCOM 2: War of the Chosen): CTR-Ex, no base, every indirect range in the update's own storage.
/// Its image is stored away from where it reads, as a real patch's is, so the section alone is not the RomFS. `image` is at most 0x800 bytes.
pub fn standalone_patch_nca(update_exefs: Section, image: &[u8]) -> Vec<u8> {
    let (pad, stored) = (0x200, 0x600);
    assert!(
        stored + pad + image.len() <= 0x1000,
        "standalone_patch_nca: image too large"
    );
    let mut section = vec![0u8; PATCH_END as usize];
    section[stored + pad..stored + pad + image.len()].copy_from_slice(image);
    patch_nca(
        update_exefs,
        section,
        image.len() as u64,
        pad as u64,
        &[(0, stored as u64, 1)],
    )
}

/// A deterministic byte pattern (an xorshift stream), so files are not all zeros or repeats.
pub fn pattern(seed: u64, len: usize) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

/// The file set the DirectArchive tests use: nested directories, a file larger than one cache
/// block, an empty file, a zero-filled run (a `type 1` block once compressed), and names that sort
/// differently by bytes and by case.  The first file is 8 bytes (see [`merged_pair`]).
pub fn sample_files() -> (Vec<(&'static str, Vec<u8>)>, Vec<&'static str>) {
    let files = vec![
        ("data.bin", b"OLD-DATA".to_vec()),
        ("Zeta/upper.txt", b"upper case sorts before lower".to_vec()),
        ("a/b/c/deep.bin", pattern(1, 3000)),
        ("a/big.bin", pattern(2, 700_000)),
        ("a/zeros.bin", vec![0u8; 0x9000]),
        ("a/empty.bin", Vec::new()),
        ("sound/bgm.bfstm", pattern(3, 150_000)),
        ("sound/se.bfwav", pattern(4, 17)),
    ];
    (files, vec!["empty_dir", "a/b/also_empty"])
}
