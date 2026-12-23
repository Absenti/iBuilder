//! A UnityFS bundle read block by block. `unityfs.bundle_files` unpacks the whole bundle in memory; Ori and the Blind Forest's `data.unity3d` unpacks to more than
//! [`MAX_DECODED`] and was left out for that (a black screen).
//!
//! Each file of the bundle is a [`Source`]: a read unpacks the blocks it covers. What is held: the last blocks used ([`RECENT_MAX`]), and each block that is LZMA or over
//! [`SMALL`], unpacked once for the life of the bundle, since reading a piece of it again would unpack all of it again: in memory up to [`KEPT_MAX`] in all, then in a
//! temporary file. A stored block is read where it is.
//!
//! A bundle whose block list says no more than [`MAX_DECODED`] gives exactly what `bundle_files` gives, refusals included: every block is unpacked once when it is opened, and the
//! places of the files follow from the sizes the blocks really have (`tests::a_bundle_reads_as_when_it_was_unpacked_whole`). Over it, a damaged block is an error only where it is read.

use crate::bytes::*;
use crate::error::{Failure, Res};
use crate::inflate::{MAX_DECODED, cap_error};
use crate::red;
use crate::source::Source;
use crate::unity::{self, bundle_header, cstr, decomp};
use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::sync::{Arc, Mutex};

/// A compressed block up to this size is unpacked again when it comes back (Unity's LZ4 and LZ4HC blocks hold 128 KiB)
const SMALL: usize = 1 << 20;
/// The small blocks held, in bytes and in number
const RECENT_MAX: usize = 16 << 20;
const RECENT_BLOCKS: usize = 256;
/// The other blocks held in memory
const KEPT_MAX: usize = 64 << 20;
/// The most the temporary file may take: a damaged list must not fill the phone (one block says at most 4 GiB)
const SPILL_MAX: u64 = 8 << 30;
/// Blocks read one after another are asked of the file this much at a time
const AHEAD: usize = 1 << 20;
/// The most a bundle's block list may take, stored or unpacked (10 bytes for 128 KiB: a bundle of 800 GiB)
const INFO_MAX: usize = 64 << 20;

fn ioerr(e: io::Error) -> Failure {
    Failure::Red(format!("OSError: {e}"))
}

struct Block {
    /// where its bytes are in the unpacked bundle, and how many
    at: u64,
    len: u64,
    /// the size the block list says
    size: usize,
    /// where it is stored in the file
    off: u64,
    stored: usize,
    kind: u32,
}

/// A bundle's block list and file list
struct Layout {
    blocks: Vec<Block>,
    /// (offset, size, name)
    nodes: Vec<(i64, i64, String)>,
}

impl Layout {
    fn read(src: &dyn Source) -> Res<Layout> {
        let len = src.len();
        let head = src.read(0, 64 << 10).map_err(ioerr)?;
        let Some((_, _, csz, usz, flags, p)) = bundle_header(&head) else {
            red!("ValueError: not UnityFS");
        };
        let mut p = p as u64;
        let at = if flags & 0x80 != 0 {
            len.saturating_sub(csz as u64)
        } else {
            let at = p;
            p += csz as u64;
            at
        };
        if (csz as u64).min(len.saturating_sub(at)) > INFO_MAX as u64 || usz > INFO_MAX {
            red!("ValueError: UnityFS block list of {csz} bytes, {usz} unpacked");
        }
        let info = decomp(&src.read(at, csz).map_err(ioerr)?, usz, flags & 0x3f)?;
        let mut q = 16usize;
        let nb = i32be(&info, q)?.max(0) as usize;
        q += 4;
        if nb > info.len().saturating_sub(q) / 10 {
            red!("ValueError: UnityFS block count {nb} exceeds block info size");
        }
        if flags & 0x200 != 0 {
            p = (p + 15) & !15; // BlockInfoNeedPaddingAtStart
        }
        let mut blocks = Vec::with_capacity(nb);
        for _ in 0..nb {
            let (size, stored) = (u32be(&info, q)? as usize, u32be(&info, q + 4)? as usize);
            blocks.push(Block {
                at: 0,
                len: size as u64,
                size,
                off: p,
                stored,
                kind: (u16be(&info, q + 8)? & 0x3f) as u32,
            });
            q += 10;
            p += stored as u64;
        }
        let nn = i32be(&info, q)?.max(0) as usize;
        q += 4;
        if nn > info.len().saturating_sub(q) / 21 {
            red!("ValueError: UnityFS node count {nn} exceeds block info size");
        }
        let mut nodes = Vec::with_capacity(nn);
        for _ in 0..nn {
            let (off, size, _flags) = (
                i64be(&info, q)?,
                i64be(&info, q + 8)?,
                u32be(&info, q + 16)?,
            );
            let (name, end) = cstr(&info, q + 20)?;
            q = end;
            nodes.push((off, size, name));
        }
        Ok(Layout { blocks, nodes })
    }
}

/// The size the block list says the bundle unpacks to
fn unpacked(blocks: &[Block]) -> u64 {
    blocks.iter().map(|b| b.size as u64).sum()
}

/// The layouts `unity_trees.rs` got after the libraries on the phones were made: Shaders of Unity 2017.1, 2019.2 and 2021.3 (before stageCounts), the ComputeShader of 2018.1
const LATE_TREES: [[u8; 16]; 4] = [
    0x5d6434c04f879e08410f59355c6dfe0a_u128.to_be_bytes(),
    0xba38e7fa8c2561e09fad219bd4b98f3b_u128.to_be_bytes(),
    0xe47d12aaab7beae7d1f2f7c9fa1fba32_u128.to_be_bytes(),
    0xb2324bdca4e0f8f72db4287f5798e319_u128.to_be_bytes(),
];

/// Does this Unity file hold what the reader left out before `record::READERS` had `unity-late`: a bundle that unpacks to more than [`MAX_DECODED`], or shaders of a layout of
/// [`LATE_TREES`]? Only heads and block lists are read (every file of a game is asked). A bundle carries its trees, but for the player's own `data.unity3d`.
pub fn left_out_before(rel: &str, src: &dyn Source) -> bool {
    // the type table comes first in the file
    let late = |f: &dyn Source| {
        let head = f.read(0, 64 << 10).unwrap_or_default();
        unity::is_serialized(sl(&head, 0, 48), f.len())
            && LATE_TREES.iter().any(|h| contains(&head, h))
    };
    let magic = src.read(0, 8).unwrap_or_default();
    if magic != b"UnityFS\0" {
        return late(src);
    }
    // an LZ4 block is at least 1/255 of what it unpacks to
    let big = src.len().saturating_mul(255) > MAX_DECODED as u64
        && Layout::read(src).is_ok_and(|l| unpacked(&l.blocks) > MAX_DECODED as u64);
    big || rel.to_ascii_lowercase().ends_with("data.unity3d")
        && Bundle::open_with(src, 0, KEPT_MAX).is_ok_and(|b| b.files().any(|(_, f)| late(&f)))
}

/// A block unpacked: in memory, or at this offset of the temporary file
#[derive(Clone)]
enum Unpacked {
    Mem(Arc<Vec<u8>>),
    File(u64, usize),
}

impl Unpacked {
    fn len(&self) -> usize {
        match self {
            Unpacked::Mem(b) => b.len(),
            Unpacked::File(_, n) => *n,
        }
    }
}

#[derive(Default)]
struct State {
    /// the small blocks, the last used at the back
    recent: VecDeque<(usize, Arc<Vec<u8>>)>,
    recent_len: usize,
    /// the others, by index
    kept: HashMap<usize, Unpacked>,
    kept_len: usize,
    spill: Option<File>,
    spill_len: u64,
    /// stored bytes read ahead, where they start, and where the last block read ended
    ahead: Vec<u8>,
    ahead_at: u64,
    next: u64,
}

/// A bundle open for reading: see the module's text
pub struct Bundle<'a> {
    src: &'a dyn Source,
    blocks: Vec<Block>,
    /// (name, start, end) in the unpacked bundle
    nodes: Vec<(String, u64, u64)>,
    kept_max: usize,
    state: Mutex<State>,
}

impl<'a> Bundle<'a> {
    pub fn open(src: &'a dyn Source) -> Res<Bundle<'a>> {
        Bundle::open_with(src, MAX_DECODED as u64, KEPT_MAX)
    }

    /// `whole_max`: up to this size every block is unpacked once first; `kept_max`: [`KEPT_MAX`]
    fn open_with(src: &'a dyn Source, whole_max: u64, kept_max: usize) -> Res<Bundle<'a>> {
        let Layout { blocks, nodes } = Layout::read(src)?;
        let whole = unpacked(&blocks) <= whole_max;
        let mut b = Bundle {
            src,
            state: Mutex::new(State {
                next: blocks.first().map_or(0, |b| b.off),
                ..State::default()
            }),
            blocks,
            nodes: Vec::new(),
            kept_max,
        };
        let mut at = 0u64;
        for i in 0..b.blocks.len() {
            let len = if b.blocks[i].kind == 0 {
                // what is stored, whatever size the list says
                (b.blocks[i].stored as u64).min(src.len().saturating_sub(b.blocks[i].off))
            } else if whole {
                let mut st = b.state.lock().unwrap();
                b.unpack(&mut st, i)?.len() as u64
            } else {
                b.blocks[i].size as u64
            };
            (b.blocks[i].at, b.blocks[i].len) = (at, len);
            at += len;
        }
        b.nodes = nodes
            .into_iter()
            .map(|(off, size, name)| {
                let start = (off.max(0) as u64).min(at);
                let end = (off.saturating_add(size).max(0) as u64).min(at).max(start);
                (name, start, end)
            })
            .collect();
        Ok(b)
    }

    /// The bundle's files, in its order
    pub fn files(&self) -> impl Iterator<Item = (&str, BundleFile<'_>)> {
        self.nodes.iter().map(|(name, start, end)| {
            let file = BundleFile {
                bundle: self,
                start: *start,
                len: end - start,
            };
            (name.as_str(), file)
        })
    }

    fn unpack(&self, st: &mut State, i: usize) -> Res<Unpacked> {
        if let Some(k) = st.kept.get(&i) {
            return Ok(k.clone());
        }
        if let Some(p) = st.recent.iter().position(|(j, _)| *j == i) {
            let hit = st.recent.remove(p).unwrap();
            let bytes = hit.1.clone();
            st.recent.push_back(hit);
            return Ok(Unpacked::Mem(bytes));
        }
        let b = &self.blocks[i];
        if (b.kind == 1 || b.size > SMALL) && st.spill_len + b.size as u64 > SPILL_MAX {
            red!(
                "UnityFS: blocks of more than {SPILL_MAX} bytes in all, past what the temporary file may take"
            );
        }
        if b.kind == 1 && st.kept_len.saturating_add(b.size) > self.kept_max {
            // straight to the temporary file: only the dictionary (64 MiB at most) is in memory
            let mut raw = BufReader::with_capacity(
                AHEAD,
                Stored {
                    src: self.src,
                    off: b.off,
                    left: b.stored as u64,
                },
            );
            let (mut file, at) = st.spill()?;
            let mut out = BufWriter::with_capacity(AHEAD, &mut file);
            unity::lzma(&mut raw, b.size, &mut out)?;
            out.flush().map_err(ioerr)?;
            drop(out);
            let n = file.stream_position().map_err(ioerr)? - at;
            return Ok(st.keep(i, Unpacked::File(at, n as usize)));
        }
        // what `decomp` refuses is refused before its bytes are read: a damaged list may say 4 GiB of them
        if b.size > MAX_DECODED {
            red!("{}", cap_error(MAX_DECODED));
        }
        if !matches!(b.kind, 1..=3) {
            red!("UnityFS: unknown compression {}", b.kind);
        }
        let small = b.kind != 1 && b.size <= SMALL;
        let out = if small {
            decomp(st.stored(self.src, b)?, b.size, b.kind)?
        } else {
            let raw = self.src.read(b.off, b.stored_max()).map_err(ioerr)?;
            decomp(&raw, b.size, b.kind)?
        };
        if small {
            let out = Arc::new(out);
            st.recent_len += out.len();
            st.recent.push_back((i, out.clone()));
            while st.recent_len > RECENT_MAX || st.recent.len() > RECENT_BLOCKS {
                st.recent_len -= st.recent.pop_front().map_or(0, |(_, old)| old.len());
            }
            return Ok(Unpacked::Mem(out));
        }
        if st.kept_len.saturating_add(out.len()) <= self.kept_max {
            st.kept_len += out.len();
            return Ok(st.keep(i, Unpacked::Mem(Arc::new(out))));
        }
        let (mut file, at) = st.spill()?;
        file.write_all(&out).map_err(ioerr)?;
        Ok(st.keep(i, Unpacked::File(at, out.len())))
    }

    /// Fills `buf` from `at` of the unpacked bundle; how many bytes there were
    fn read_at(&self, at: u64, buf: &mut [u8]) -> io::Result<usize> {
        let mut got = 0;
        let mut i = self.blocks.partition_point(|b| b.at + b.len <= at);
        while got < buf.len()
            && let Some(b) = self.blocks.get(i)
        {
            let from = at + got as u64 - b.at;
            let n = (buf.len() - got).min((b.len - from) as usize);
            i += 1;
            if n == 0 {
                continue; // an empty block
            }
            let to = &mut buf[got..got + n];
            if b.kind == 0 {
                read_full(&mut |off, to| self.src.read_at(off, to), b.off + from, to)?;
            } else {
                let mut st = self.state.lock().unwrap();
                let bytes = self
                    .unpack(&mut st, i - 1)
                    .map_err(|e| io::Error::other(e.to_string()))?;
                if bytes.len() as u64 != b.len {
                    return Err(io::Error::other(format!(
                        "UnityFS block {} unpacks to {} bytes, the block list says {}",
                        i - 1,
                        bytes.len(),
                        b.len
                    )));
                }
                match bytes {
                    Unpacked::Mem(b) => to.copy_from_slice(&b[from as usize..from as usize + n]),
                    Unpacked::File(at, _) => {
                        let file = st.spill.as_ref().unwrap();
                        read_full(
                            &mut |off, to| crate::source::ReadAt::read_at(file, off, to),
                            at + from,
                            to,
                        )?;
                    }
                }
            }
            got += n;
        }
        Ok(got)
    }
}

impl Block {
    /// The stored bytes worth reading: LZ4 and LZMA never store much more than they unpack to, whatever the list of a damaged bundle says
    fn stored_max(&self) -> usize {
        self.stored.min(2 * self.size + (64 << 10))
    }
}

impl State {
    /// A small block's stored bytes, read ahead when the blocks come one after another
    fn stored(&mut self, src: &dyn Source, b: &Block) -> Res<&[u8]> {
        let n = b.stored_max();
        let end = b.off + n as u64;
        if b.off < self.ahead_at || end > self.ahead_at + self.ahead.len() as u64 {
            let want = if b.off == self.next { n.max(AHEAD) } else { n };
            self.ahead = src.read(b.off, want).map_err(ioerr)?;
            self.ahead_at = b.off;
        }
        self.next = b.off + b.stored as u64;
        let from = (b.off - self.ahead_at) as usize;
        Ok(at(&self.ahead, from, n))
    }

    fn keep(&mut self, i: usize, block: Unpacked) -> Unpacked {
        if let Unpacked::File(_, n) = block {
            self.spill_len += n as u64;
        }
        self.kept.insert(i, block.clone());
        block
    }

    /// The temporary file, made at the first use, at the place where a block may be written. It has no name: it goes with its handle, whatever ends the app
    fn spill(&mut self) -> Res<(File, u64)> {
        if self.spill.is_none() {
            use std::sync::atomic::{AtomicU64, Ordering};
            static N: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "ibuilder-unity-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let file = File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&path)
                .map_err(ioerr)?;
            std::fs::remove_file(&path).map_err(ioerr)?;
            self.spill = Some(file);
        }
        let mut file = self.spill.as_ref().unwrap().try_clone().map_err(ioerr)?;
        file.seek(SeekFrom::Start(self.spill_len)).map_err(ioerr)?;
        Ok((file, self.spill_len))
    }
}

/// Fills `to` from `off`, or an error: the block list says these bytes are there
fn read_full(
    read: &mut dyn FnMut(u64, &mut [u8]) -> io::Result<usize>,
    off: u64,
    to: &mut [u8],
) -> io::Result<()> {
    let mut got = 0;
    while got < to.len() {
        match read(off + got as u64, &mut to[got..])? {
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            n => got += n,
        }
    }
    Ok(())
}

/// The stored bytes of a block as a stream
struct Stored<'a> {
    src: &'a dyn Source,
    off: u64,
    left: u64,
}

impl Read for Stored<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = (buf.len() as u64).min(self.left) as usize;
        let n = self.src.read_at(self.off, &mut buf[..n])?;
        self.off += n as u64;
        self.left -= n as u64;
        Ok(n)
    }
}

/// One file of a bundle
pub struct BundleFile<'a> {
    bundle: &'a Bundle<'a>,
    start: u64,
    len: u64,
}

impl Source for BundleFile<'_> {
    fn len(&self) -> u64 {
        self.len
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize> {
        if off >= self.len || buf.is_empty() {
            return Ok(0);
        }
        let n = (buf.len() as u64).min(self.len - off) as usize;
        self.bundle.read_at(self.start + off, &mut buf[..n])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::MemSource;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Rng(u64);
    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 33) as usize % n.max(1)
        }
        /// bytes that compress some, not all
        fn bytes(&mut self, n: usize) -> Vec<u8> {
            let mut v = Vec::with_capacity(n + 64);
            while v.len() < n {
                let (b, run) = (self.below(256) as u8, 1 + self.below(40));
                match self.below(3) {
                    0 => v.extend(std::iter::repeat_n(b, run)),
                    _ => v.extend((0..run).map(|_| self.below(256) as u8)),
                }
            }
            v.truncate(n);
            v
        }
    }

    fn pack(data: &[u8], kind: u32) -> Vec<u8> {
        match kind {
            0 => data.to_vec(),
            1 => {
                let mut z = Vec::new();
                lzma_rs::lzma_compress(&mut &data[..], &mut z).unwrap();
                [&z[..5], &z[13..]].concat() // Unity leaves the size out
            }
            _ => lz4_flex::block::compress(data),
        }
    }

    struct Shape {
        format: u32,
        /// the block list after the blocks
        list_last: bool,
        list_kind: u32,
        padded: bool,
    }

    fn bundle(shape: &Shape, blocks: &[(Vec<u8>, u32)], nodes: &[(i64, i64)]) -> Vec<u8> {
        let mut info = vec![0u8; 16];
        info.extend((blocks.len() as i32).to_be_bytes());
        let mut body = Vec::new();
        for (data, kind) in blocks {
            let z = pack(data, *kind);
            info.extend((data.len() as u32).to_be_bytes());
            info.extend((z.len() as u32).to_be_bytes());
            info.extend((0x40 | *kind as u16).to_be_bytes());
            body.extend(z);
        }
        info.extend((nodes.len() as i32).to_be_bytes());
        for (i, (off, size)) in nodes.iter().enumerate() {
            info.extend(off.to_be_bytes());
            info.extend(size.to_be_bytes());
            info.extend(4u32.to_be_bytes());
            info.extend(format!("CAB-{i}\0").as_bytes());
        }
        let list = pack(&info, shape.list_kind);
        let mut d = b"UnityFS\0".to_vec();
        d.extend(shape.format.to_be_bytes());
        d.extend(b"5.x.x\x002019.4.1f1\0");
        d.extend(0i64.to_be_bytes());
        d.extend((list.len() as u32).to_be_bytes());
        d.extend((info.len() as u32).to_be_bytes());
        let mut flags = 0x40 | shape.list_kind;
        flags |= (shape.list_last as u32) << 7 | (shape.padded as u32) << 9;
        d.extend(flags.to_be_bytes());
        if shape.format >= 7 {
            d.resize(d.len().next_multiple_of(16), 0);
        }
        if !shape.list_last {
            d.extend(&list);
        }
        if shape.padded {
            d.resize(d.len().next_multiple_of(16), 0);
        }
        d.extend(body);
        if shape.list_last {
            d.extend(&list);
        }
        d
    }

    /// Every file of a bundle, read in pieces of any size
    fn read(b: &Bundle<'_>, rng: &mut Rng) -> io::Result<Vec<(String, Vec<u8>)>> {
        b.files()
            .map(|(name, f)| {
                let mut v = Vec::new();
                while (v.len() as u64) < f.len() {
                    let most = [64, 5000, 400_000][rng.below(3)];
                    let n = 1 + rng.below(most);
                    let piece = f.read(v.len() as u64, n)?;
                    assert!(!piece.is_empty(), "a hole in {name}");
                    v.extend(piece);
                }
                Ok((name.to_string(), v))
            })
            .collect()
    }

    fn any_bundle(rng: &mut Rng, sizes: &[usize]) -> Vec<u8> {
        let kinds = [vec![2, 3], vec![0, 2], vec![1], vec![0, 1, 2, 3]][rng.below(4)].clone();
        let blocks: Vec<(Vec<u8>, u32)> = (0..1 + rng.below(6))
            .map(|_| {
                let n = sizes[rng.below(sizes.len())];
                (rng.bytes(n), kinds[rng.below(kinds.len())])
            })
            .collect();
        let total: usize = blocks.iter().map(|b| b.0.len()).sum();
        let mut nodes = vec![(0, total as i64)];
        for _ in 0..3 {
            nodes.push((
                rng.below(total + 9) as i64,
                rng.below(total * 5 / 4) as i64 - 2,
            ));
        }
        let shape = Shape {
            format: 6 + rng.below(3) as u32,
            list_last: rng.below(3) == 0,
            list_kind: rng.below(4) as u32,
            padded: rng.below(2) == 0,
        };
        bundle(&shape, &blocks, &nodes)
    }

    #[test]
    fn a_bundle_reads_as_when_it_was_unpacked_whole() {
        let mut rng = Rng(23);
        let sizes = [0, 1, 700, 131_072, 131_072, 200_000, SMALL + 77];
        for i in 0..150 {
            let d = any_bundle(&mut rng, &sizes);
            let want = unity::bundle_files(&d).unwrap();
            let src = MemSource(&d);
            // as the split opens it; then as one past the cap; then with everything that is not small in the temporary file
            for (whole_max, kept_max) in [(MAX_DECODED as u64, KEPT_MAX), (0, KEPT_MAX), (0, 0)] {
                let b = Bundle::open_with(&src, whole_max, kept_max).unwrap();
                for _ in 0..2 {
                    assert!(read(&b, &mut rng).unwrap() == want, "bundle {i}");
                }
            }
        }
    }

    #[test]
    fn a_damaged_bundle_gives_what_it_gave_or_is_refused_as_it_was() {
        let mut rng = Rng(42);
        let (mut refused, mut read_anyway) = (0, 0);
        for i in 0..4000 {
            let mut d = any_bundle(&mut rng, &[0, 1, 90, 700, 3000]);
            let head = d.len().min(200);
            for _ in 0..1 + rng.below(3) {
                // the header and the block list more often than the blocks
                let within = if rng.below(3) == 0 { d.len() } else { head };
                let at = rng.below(within);
                d[at] = [0, 1, 0x7f, 0xff, rng.below(256) as u8][rng.below(5)];
            }
            if rng.below(8) == 0 {
                d.truncate(rng.below(d.len()));
            }
            let src = MemSource(&d);
            if Layout::read(&src).is_ok_and(|l| unpacked(&l.blocks) > MAX_DECODED as u64) {
                continue; // the damage makes the list say more than the cap: such a bundle was always refused
            }
            let capped = cap_error(MAX_DECODED);
            match (unity::bundle_files(&d), Bundle::open(&src)) {
                (Ok(want), Ok(b)) => {
                    assert!(read(&b, &mut rng).unwrap() == want, "bundle {i}");
                    read_anyway += 1;
                }
                // the block list itself says it is over 1 GiB: refused by both, in other words
                (Err(a), Err(_)) if a.to_string() == capped => {}
                (Err(a), Err(b)) => {
                    // the decoder's own words (`:` on) may differ: a stored size past any the block can have is not read
                    let kind = |e: &Failure| e.to_string().split(':').next().unwrap().to_string();
                    assert_eq!(kind(&a), kind(&b), "bundle {i}");
                    refused += 1;
                }
                (a, b) => panic!("bundle {i}: {:?} then {:?}", a.err(), b.err()),
            }
        }
        assert!(
            refused > 500 && read_anyway > 500,
            "{refused} {read_anyway}"
        );
    }

    /// A file that counts the bytes asked of it
    struct Counted<'a>(MemSource<'a>, AtomicU64);
    impl Source for Counted<'_> {
        fn len(&self) -> u64 {
            self.0.len()
        }
        fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.0.read_at(off, buf)?;
            self.1.fetch_add(n as u64, Ordering::Relaxed);
            Ok(n)
        }
    }

    #[test]
    fn reading_a_bundle_again_costs_what_is_read_not_the_bundle() {
        let mut rng = Rng(7);
        let shape = Shape {
            format: 7,
            list_last: false,
            list_kind: 2,
            padded: false,
        };
        let noise = |rng: &mut Rng, n: usize| (0..n).map(|_| rng.below(256) as u8).collect();
        // 40 MiB in blocks of 128 KiB, more than is held
        let blocks: Vec<(Vec<u8>, u32)> = (0..320).map(|_| (noise(&mut rng, 131_072), 3)).collect();
        let total = 320 * 131_072i64;
        let d = bundle(&shape, &blocks, &[(0, total)]);
        let src = Counted(MemSource(&d), AtomicU64::new(0));
        let b = Bundle::open_with(&src, 0, KEPT_MAX).unwrap();
        let (_, f) = b.files().next().unwrap();
        let asked = || src.1.swap(0, Ordering::Relaxed);
        asked();
        // from end to end: once each pass, the read-ahead's edges aside
        for _ in 0..2 {
            for at in (0..total as u64).step_by(1 << 20) {
                f.read(at, 1 << 20).unwrap();
            }
            let n = asked();
            assert!(n < d.len() as u64 * 5 / 4, "{n} of {}", d.len());
        }
        // 1,000 objects of 1,000 bytes anywhere: two blocks each at most
        for _ in 0..1000 {
            f.read(rng.below(total as usize) as u64, 1000).unwrap();
        }
        let n = asked();
        assert!(n < 1000 * 131_072 * 6 / 5, "{n}");
        // an LZMA block and a big LZ4 block are unpacked once, wherever they are held
        for (kind, kept) in [(1, KEPT_MAX), (1, 0), (2, KEPT_MAX), (2, 0)] {
            let d = bundle(&shape, &[(rng.bytes(3 << 20), kind)], &[(0, 3 << 20)]);
            let src = Counted(MemSource(&d), AtomicU64::new(0));
            let b = Bundle::open_with(&src, 0, kept).unwrap();
            let (_, f) = b.files().next().unwrap();
            for _ in 0..300 {
                f.read(rng.below(3 << 20) as u64, 5000).unwrap();
            }
            let n = src.1.load(Ordering::Relaxed);
            assert!(n < d.len() as u64 + (128 << 10), "{n} of {}", d.len());
        }
    }

    #[test]
    fn a_block_that_cannot_be_unpacked_is_refused_without_reading_it() {
        let shape = Shape {
            format: 6,
            list_last: false,
            list_kind: 0, // the block list as it is, to change it
            padded: false,
        };
        let data = Rng(5).bytes(3 << 20);
        let d = bundle(&shape, &[(data.clone(), 2)], &[(0, 3 << 20)]);
        let entry = d
            .windows(4)
            .position(|w| w == (3u32 << 20).to_be_bytes())
            .unwrap();
        // 1.25 GiB unpacked; a compression that does not exist
        let mut big = d.clone();
        big[entry..entry + 4].copy_from_slice(&(5u32 << 28).to_be_bytes());
        let mut unknown = d;
        unknown[entry + 9] = 0x44;
        for (d, why) in [
            (big, cap_error(MAX_DECODED)),
            (unknown, "UnityFS: unknown compression 4".to_string()),
        ] {
            let src = Counted(MemSource(&d), AtomicU64::new(0));
            let b = Bundle::open_with(&src, 0, KEPT_MAX).unwrap();
            src.1.store(0, Ordering::Relaxed);
            let (_, f) = b.files().next().unwrap();
            assert_eq!(f.read(0, 100).unwrap_err().to_string(), why);
            assert_eq!(src.1.load(Ordering::Relaxed), 0, "{why}");
        }
    }

    #[test]
    fn nothing_is_read_past_the_end_of_a_file() {
        let shape = Shape {
            format: 7,
            list_last: true,
            list_kind: 2,
            padded: false,
        };
        let blocks = [(vec![1; 500], 2), (vec![2; 500], 0)];
        let d = bundle(&shape, &blocks, &[(0, 300), (300, 400)]);
        let src = MemSource(&d);
        let b = Bundle::open(&src).unwrap();
        for (_, f) in b.files() {
            let mut buf = [9u8; 8];
            for off in [f.len(), f.len() + 1, u64::MAX - 299, u64::MAX] {
                assert_eq!(f.read_at(off, &mut buf).unwrap(), 0, "{off}");
            }
            assert_eq!(f.read_at(0, &mut []).unwrap(), 0);
            assert_eq!(buf, [9; 8]);
            assert_eq!(f.read_at(f.len() - 3, &mut buf).unwrap(), 3);
        }
    }

    #[test]
    fn a_damaged_block_past_the_cap_costs_only_what_reads_it() {
        let mut rng = Rng(3);
        let shape = Shape {
            format: 6,
            list_last: false,
            list_kind: 0,
            padded: false,
        };
        let blocks = [(rng.bytes(5000), 2), (vec![7; 5000], 2)];
        let mut d = bundle(&shape, &blocks, &[(0, 5000), (5000, 5000)]);
        let last = d.len() - 1;
        d.truncate(last);
        let src = MemSource(&d);
        assert!(Bundle::open(&src).is_err());
        let b = Bundle::open_with(&src, 0, KEPT_MAX).unwrap();
        let read: Vec<_> = b.files().map(|(_, f)| f.read_all()).collect();
        assert!(*read[0].as_ref().unwrap() == blocks[0].0);
        assert!(read[1].is_err());
    }
}
