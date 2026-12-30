//! Compressed files inside a shader library image (`b-<chain>.img`, `DMROMFS1`: `ibuilder_shader::romfs`).
//!
//! The Metal sources and the reflections of a library are text: LZ4 brings them to about a quarter of their size, and reading one costs the game nothing next
//! to the 450 us Metal needs to open a source. The compiled libraries (`.metallib`) stay as they are: Metal takes their bytes from the file's pages, where a
//! decompressed copy would be memory the game no longer has.
//!
//! A compressed file is a **record** in the image's data: `"DMLZ4\0\0\1"`, the file's size (`u32`, little endian), four zero bytes, one LZ4 block. Its index
//! entry has the flag [`ENTRY_FLAG`] and the size of the record, so one file at a time can be of either kind. An engine that does not know the flag refuses the
//! whole image (`romfs_image_open_slice`: "unknown flag") instead of taking a record for a source.
//!
//! The magic starts no source, reflection or `.metallib`, so the bytes alone say what they are ([`is_record`]).
#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::io::{Error, ErrorKind, Read, Result};

/// The bit of an index entry's `flags` that says its bytes are a record (`IMG_ENT_LZ4` of the engine's `romfs_image.h`; 1 and 2 are that header's own)
pub const ENTRY_FLAG: u8 = 4;
pub const MAGIC: &[u8; 8] = b"DMLZ4\0\0\x01";
/// The record's header
pub const HEAD: usize = 16;
/// The largest file a record may announce: the longest source met is 1.5 MB
pub const MAX_RAW: usize = 64 << 20;
/// A file smaller than this gains less than the 16 bytes an image aligns its files to are worth
const MIN_RAW: usize = 256;

fn bad(what: &str) -> Error {
    Error::new(
        ErrorKind::InvalidData,
        format!("compressed library file: {what}"),
    )
}

/// Whether these bytes, or the first of them, are a record
pub fn is_record(bytes: &[u8]) -> bool {
    bytes.starts_with(MAGIC)
}

/// The flags of the index entry of a file stored as these bytes
pub fn entry_flags(stored: &[u8]) -> u8 {
    if is_record(stored) { ENTRY_FLAG } else { 0 }
}

/// The size of the file a record of `len` bytes that starts with `head` holds: checked against what a file may be and what an LZ4 block of that size can give
pub fn raw_size(head: &[u8], len: u64) -> Result<usize> {
    let Some(h) = head.get(..HEAD).filter(|h| is_record(h)) else {
        return Err(bad("not a record"));
    };
    let raw = u32::from_le_bytes([h[8], h[9], h[10], h[11]]) as usize;
    // a byte of an LZ4 block gives at most 255
    let most = len.saturating_sub(HEAD as u64).saturating_mul(255);
    if h[12..] != [0; 4] || raw == 0 || raw > MAX_RAW || raw as u64 > most {
        return Err(bad("a size that cannot be"));
    }
    Ok(raw)
}

/// The file a record holds
pub fn unpack(record: &[u8]) -> Result<Vec<u8>> {
    let raw = raw_size(record, record.len() as u64)?;
    let mut out = vec![0u8; raw];
    match lz4_flex::block::decompress_into(&record[HEAD..], &mut out) {
        Ok(n) if n == raw => Ok(out),
        Ok(_) => Err(bad("shorter than it says")),
        Err(e) => Err(bad(&e.to_string())),
    }
}

/// A stored file's own bytes: itself, or what its record holds
pub fn plain(stored: Vec<u8>) -> Result<Vec<u8>> {
    if is_record(&stored) {
        unpack(&stored)
    } else {
        Ok(stored)
    }
}

/// Whether a file of this name is worth a record: the text of a library. Not its tables (`.tsv`), which the build and the app read too, nor its compiled libraries
pub fn is_text(name: &str) -> bool {
    name.ends_with(".metal") || name.ends_with(".json")
}

/// The bytes the file `name` is stored as, `pack` saying whether the library compresses its text: the bytes given (a file, or a record copied from an earlier library), a record made of
/// them, or the file a record holds. A record that saves less than an eighth of its file is not made
pub fn stored<'a>(name: &str, bytes: &'a [u8], pack: bool) -> Result<Cow<'a, [u8]>> {
    if is_record(bytes) {
        return Ok(if pack {
            Cow::Borrowed(bytes)
        } else {
            Cow::Owned(unpack(bytes)?)
        });
    }
    if !pack || !is_text(name) || !(MIN_RAW..=MAX_RAW).contains(&bytes.len()) {
        return Ok(Cow::Borrowed(bytes));
    }
    let mut out = vec![0u8; HEAD + lz4_flex::block::get_maximum_output_size(bytes.len())];
    out[..8].copy_from_slice(MAGIC);
    out[8..12].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
    match lz4_flex::block::compress_into(bytes, &mut out[HEAD..]) {
        Ok(n) if HEAD + n <= bytes.len() - bytes.len() / 8 => {
            out.truncate(HEAD + n);
            Ok(Cow::Owned(out))
        }
        _ => Ok(Cow::Borrowed(bytes)),
    }
}

// ---- a library as an app from before the records reads it ----

/// The parts of an index entry (24 bytes: offset u64, size u64, name offset u32, name length u16, type u8, flags u8)
const ENTRY: usize = 24;
const HEADER: usize = 32;
const ALIGN: u64 = 16;
/// 4 million entries and their names: `ibuilder_pipeline::prepare::read_image_index` takes no more
const MAX_INDEX: u64 = 128 << 20;

fn le64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().expect("eight bytes"))
}

/// A library image read as if none of its files were compressed: the image a build without records writes, byte for byte ([`expanded`])
pub struct Expanded {
    file: std::fs::File,
    /// the image's parts still to come, last first: (padding before it, where it lies, its stored size)
    parts: Vec<(u64, u64, u64)>,
    index: Option<Vec<u8>>,
    now: Vec<u8>,
    at: usize,
    len: u64,
}

/// A library image's header, index (entries and names) and count of entries
type Index = ([u8; HEADER], Vec<u8>, usize);

/// The index of a library image that holds a record; None for any other file
fn packed_index(file: &std::fs::File) -> Result<Option<Index>> {
    use std::os::unix::fs::FileExt;
    let size = file.metadata()?.len();
    let mut head = [0u8; HEADER];
    if size < HEADER as u64 {
        return Ok(None);
    }
    file.read_exact_at(&mut head, 0)?;
    if &head[..8] != b"DMROMFS1" {
        return Ok(None);
    }
    let (ioff, isz, n) = (le64(&head, 8), le64(&head, 16), le64(&head, 24));
    if ioff < HEADER as u64
        || isz > MAX_INDEX
        || ioff.checked_add(isz) != Some(size)
        || n.checked_mul(ENTRY as u64).is_none_or(|b| b > isz)
    {
        return Ok(None);
    }
    let mut index = vec![0u8; isz as usize];
    file.read_exact_at(&mut index, ioff)?;
    let n = n as usize;
    let some = index[..n * ENTRY]
        .as_chunks::<ENTRY>()
        .0
        .iter()
        .any(|e| e[23] & ENTRY_FLAG != 0);
    Ok(some.then_some((head, index, n)))
}

/// Whether the file is a library image that holds a record: one an engine from before them cannot read
pub fn holds_records(file: &std::fs::File) -> bool {
    matches!(packed_index(file), Ok(Some(_)))
}

/// `file` as [`Expanded`], or None when it is not a library image that holds a record (it is then read as it lies)
pub fn expanded(file: std::fs::File) -> Result<Option<Expanded>> {
    use std::os::unix::fs::FileExt;
    let Some((mut head, mut index, n)) = packed_index(&file)? else {
        return Ok(None);
    };
    let (ioff, isz) = (le64(&head, 8), le64(&head, 16));
    let entries = &mut index[..n * ENTRY];
    // each stored range once, in the order they lie: (offset, size) -> where it goes and how long it is
    let mut ranges = std::collections::BTreeMap::new();
    for e in entries.as_chunks::<ENTRY>().0.iter().filter(|e| e[22] == 1) {
        let (off, len) = (le64(e, 0), le64(e, 8));
        if off < HEADER as u64 || off.checked_add(len).is_none_or(|end| end > ioff) {
            return Err(bad("a file outside the image"));
        }
        let mut raw = len;
        if e[23] & ENTRY_FLAG != 0 {
            let mut h = [0u8; HEAD];
            if len < HEAD as u64 {
                return Err(bad("not a record"));
            }
            file.read_exact_at(&mut h, off)?;
            raw = raw_size(&h, len)? as u64;
        }
        ranges.insert((off, len), (0u64, raw));
    }
    let mut end = HEADER as u64;
    let mut parts = Vec::with_capacity(ranges.len());
    for (&(off, len), to) in &mut ranges {
        let at = end.next_multiple_of(ALIGN);
        parts.push((at - end, off, len));
        to.0 = at;
        end = at + to.1;
    }
    parts.reverse();
    for e in entries.as_chunks_mut::<ENTRY>().0 {
        if e[22] == 1 {
            let (at, raw) = ranges[&(le64(e, 0), le64(e, 8))];
            e[..8].copy_from_slice(&at.to_le_bytes());
            e[8..16].copy_from_slice(&raw.to_le_bytes());
            e[23] &= !ENTRY_FLAG;
        }
    }
    let at = end.next_multiple_of(ALIGN);
    head[8..16].copy_from_slice(&at.to_le_bytes());
    let mut tail = vec![0u8; (at - end) as usize];
    tail.append(&mut index);
    Ok(Some(Expanded {
        file,
        parts,
        index: Some(tail),
        now: head.to_vec(),
        at: 0,
        len: at + isz,
    }))
}

/// The whole plain image of a library that holds a record, in memory (gigabytes: for the tools of a Mac); None when `file` is read as it lies ([`expanded`])
pub fn plain_image(file: &std::fs::File) -> Result<Option<Vec<u8>>> {
    let Some(mut x) = expanded(file.try_clone()?)? else {
        return Ok(None);
    };
    let mut image = Vec::with_capacity(x.size() as usize);
    x.read_to_end(&mut image)?;
    Ok(Some(image))
}

impl Expanded {
    /// The size of the whole image
    pub fn size(&self) -> u64 {
        self.len
    }
}

impl Read for Expanded {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        use std::os::unix::fs::FileExt;
        while self.at == self.now.len() {
            self.at = 0;
            if let Some((pad, off, len)) = self.parts.pop() {
                let mut stored = vec![0u8; len as usize];
                self.file.read_exact_at(&mut stored, off)?;
                self.now = vec![0u8; pad as usize];
                self.now.append(&mut plain(stored)?);
            } else if let Some(index) = self.index.take() {
                self.now = index;
            } else {
                self.now = Vec::new();
                return Ok(0);
            }
        }
        let n = buf.len().min(self.now.len() - self.at);
        buf[..n].copy_from_slice(&self.now[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(n: usize) -> Vec<u8> {
        (0..n)
            .flat_map(|i| {
                format!(
                    "float4 v{} = in.a{} * {}.0;\n",
                    i % 97,
                    i % 13,
                    i * i % 1000
                )
                .into_bytes()
            })
            .collect()
    }

    #[test]
    fn a_text_file_becomes_a_record_and_comes_back() {
        let t = text(2000);
        let r = stored("k_bd.metal", &t, true).unwrap();
        assert!(is_record(&r) && r.len() < t.len() / 2, "{}", r.len());
        assert_eq!(entry_flags(&r), ENTRY_FLAG);
        assert_eq!(unpack(&r).unwrap(), t);
        assert_eq!(plain(r.to_vec()).unwrap(), t);
        // copied as it lies into the next library, or taken out of its record when that one is not compressed
        assert_eq!(*stored("k_bd.metal", &r, true).unwrap(), *r);
        assert_eq!(*stored("k_bd.metal", &r, false).unwrap(), *t);
    }

    /// The record the engine's test reads too (`dm/gfx/tests/t_lib_pack.m`): what this crate writes is what it opens
    #[test]
    fn the_record_of_the_engines_test() {
        let t = "fragment float4 main0() { return 1.0; }\n".repeat(20);
        let r = stored("k_b.metal", t.as_bytes(), true).unwrap();
        let hex: String = r.iter().map(|b| format!("{b:02x}")).collect();
        let want = "444d4c5a340000012003000000000000ff19667261676d656e7420666c6f617434206d61696e30\
                    2829207b2072657475726e20312e303b207d0a2800ffffe1602e303b207d0a";
        assert_eq!(hex, want);
    }

    #[test]
    fn what_gains_nothing_stays_as_it_is() {
        let t = text(2000);
        for (name, bytes, pack) in [
            ("k_b.metallib", &t[..], true),
            ("cb_extent.tsv", &t[..], true),
            ("k_b.json", &t[..100], true),
            ("k_b.json", &t[..], false),
        ] {
            let s = stored(name, bytes, pack).unwrap();
            assert!(matches!(s, Cow::Borrowed(b) if b == bytes), "{name}");
            assert_eq!(entry_flags(&s), 0);
        }
        // bytes without repetition
        let mut x = 1u32;
        let noise: Vec<u8> = (0..5000)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x >> 24) as u8
            })
            .collect();
        assert!(!is_record(&stored("k_b.json", &noise, true).unwrap()));
    }

    /// A damaged record is an error with its reason: never a panic, never other bytes of the right size taken for the file, never more memory than a file may take
    #[test]
    fn a_damaged_record_is_refused() {
        let t = text(500);
        let good = stored("k_b.json", &t, true).unwrap().into_owned();
        for cut in [0, 7, 8, 15, 16, 17, good.len() / 2, good.len() - 1] {
            assert!(unpack(&good[..cut]).is_err(), "cut at {cut}");
        }
        for size in [
            0,
            1,
            t.len() as u32 - 1,
            t.len() as u32 + 1,
            64 << 20,
            u32::MAX,
        ] {
            let mut b = good.clone();
            b[8..12].copy_from_slice(&size.to_le_bytes());
            assert!(unpack(&b).is_err(), "size {size}");
        }
        for at in 0..good.len() {
            for bit in [1u8, 0x10, 0x80] {
                let mut b = good.clone();
                b[at] ^= bit;
                if let Ok(v) = unpack(&b) {
                    assert_eq!(v.len(), t.len(), "byte {at}");
                }
            }
        }
    }
}
