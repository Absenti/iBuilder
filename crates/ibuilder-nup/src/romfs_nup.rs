//! DirectArchive for a `.nup` that stores some of its files compressed.
//!
//! A file stored as a zstd frame or as LZ4B blocks has no raw extent for [`crate::romfs_src`] (`DMSRC001`), and the whole game was copied for a few of them.
//! Such an image is read by the app through the seam an NCA's RomFS already uses ([`crate::romfs_nca`]): the host only looks at the magic `DMSRC002`.
//!
//! * a raw file: a `pread` of the asked bytes;
//! * an LZ4B file: the blocks under the asked bytes (at most 64 KB each), the last ones kept;
//! * a zstd file: decoded whole at its first read, its SHA-256 checked, and kept. Only when all of them together are small ([`MAX_ZSTD`]): the rest is packed
//!   as before.
//!
//! # The sidecar (`<image>.src`, little-endian)
//!
//! ```text
//! 0x00 "DMSRC002"  0x08 u32 header length 0x60  0x0C u32 flags 0x10 (which `romfs_nca` refuses: "written by a newer build")
//! 0x10 [32] SHA-256 of the container's TOC (every name, size, place and hash)
//! 0x30 u32 segments  0x34 u32 path bytes  0x38 zeros
//! 0x60 the container's path, relative to Documents
//! then segments: { u64 image offset, u64 length, u32 file of the container, u32 0 }, sorted
//! ```

use crate::error::{Error, Result, bail};
use crate::nup::{LZ4B, Lz4bShape, Nup, ZSTD};
use crate::romfs_nca::{SRC2_HEAD, SRC2_MAGIC};
use crate::romfs_src::{MAX_PATH, relative_to, resolve_stored_path};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The sidecar's flags: all of them, and the one `romfs_nca` does not know
pub const FLAG_NUP: u32 = 0x10;
const SEG: usize = 24;
/// The zstd files of an image, decoded and together: they stay in memory while the game runs, until a memory warning
pub const MAX_ZSTD: u64 = 16 << 20;
/// LZ4B blocks kept (at most 64 KB each)
const KEPT_BLOCKS: usize = 64;

/// One file of the image: where it is there, and which file of the container it is
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segment {
    pub img_off: u64,
    pub len: u64,
    pub file: u32,
}

/// The LZ4B files among `files` (the container's files an image lists), each well formed; an error when the image cannot be read in place.
pub(crate) fn check(n: &Nup, files: impl Iterator<Item = u32>) -> Result<HashMap<u32, Lz4bShape>> {
    let (mut lz4b, mut zstd) = (HashMap::new(), 0u64);
    for i in files {
        match n.file_extent(i as usize).2 {
            0 => {}
            LZ4B => drop(lz4b.insert(i, n.lz4b_shape(i as usize)?)),
            _ => zstd = zstd.saturating_add(n.file_size(i as usize)),
        }
    }
    if zstd > MAX_ZSTD {
        bail!(
            "{:.1} MB of files are stored as zstd frames in the container; packing the data as before",
            zstd as f64 / 1e6
        );
    }
    Ok(lz4b)
}

/// Writes the sidecar of an image of `n` whose files are `segments`.
pub fn write_sidecar(root: &Path, path: &Path, n: &Nup, segments: &[Segment]) -> Result<()> {
    let rel = relative_to(root, &n.path)?;
    let rel = rel.to_string_lossy();
    if rel.is_empty() || rel.len() > MAX_PATH {
        bail!(
            "{}: the container path does not fit the sidecar",
            n.path.display()
        );
    }
    let mut out = Vec::with_capacity(SRC2_HEAD + rel.len() + segments.len() * SEG);
    out.extend_from_slice(SRC2_MAGIC);
    out.extend_from_slice(&(SRC2_HEAD as u32).to_le_bytes());
    out.extend_from_slice(&FLAG_NUP.to_le_bytes());
    out.extend_from_slice(&n.toc_sha);
    out.extend_from_slice(&(segments.len() as u32).to_le_bytes());
    out.extend_from_slice(&(rel.len() as u32).to_le_bytes());
    out.resize(SRC2_HEAD, 0);
    out.extend_from_slice(rel.as_bytes());
    for s in segments {
        out.extend_from_slice(&s.img_off.to_le_bytes());
        out.extend_from_slice(&s.len.to_le_bytes());
        out.extend_from_slice(&s.file.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
    }
    decode(&out)?; // what the mount refuses is not written
    hc_core::util::write_atomic(path, &out).map_err(|e| Error::Msg(e.to_string()))
}

struct Sidecar {
    toc_sha: [u8; 32],
    container: String,
    segments: Vec<Segment>,
}

fn decode(raw: &[u8]) -> Result<Sidecar> {
    let u32at = |at: usize| u32::from_le_bytes(raw[at..at + 4].try_into().unwrap());
    let u64at = |at: usize| u64::from_le_bytes(raw[at..at + 8].try_into().unwrap());
    if !is_nup_sidecar(raw) || raw.len() < SRC2_HEAD || u32at(8) as usize != SRC2_HEAD {
        bail!("not the sidecar of a .nup read in place");
    }
    let (n, plen) = (u32at(0x30) as usize, u32at(0x34) as usize);
    if SRC2_HEAD as u128 + plen as u128 + n as u128 * SEG as u128 != raw.len() as u128 {
        bail!(
            "{n} segments and a {plen}-byte path do not make {} bytes",
            raw.len()
        );
    }
    if plen == 0 || plen > MAX_PATH {
        bail!("the container path is {plen} bytes");
    }
    let at = SRC2_HEAD + plen;
    if raw[0x38..SRC2_HEAD].iter().any(|b| *b != 0) || (0..n).any(|k| u32at(at + k * SEG + 20) != 0)
    {
        bail!("written by a newer build (a reserved field is set)");
    }
    let container = std::str::from_utf8(&raw[SRC2_HEAD..at])
        .map_err(|_| Error::Msg("the container path is not UTF-8".into()))?;
    let (mut segments, mut end) = (Vec::with_capacity(n), 0u64);
    for r in (0..n).map(|k| at + k * SEG) {
        let s = Segment {
            img_off: u64at(r),
            len: u64at(r + 8),
            file: u32at(r + 16),
        };
        if s.img_off < end || s.img_off.checked_add(s.len).is_none() {
            bail!("the files overlap at image offset {:#x}", s.img_off);
        }
        end = s.img_off + s.len;
        segments.push(s);
    }
    Ok(Sidecar {
        toc_sha: raw[0x10..0x30].try_into().unwrap(),
        container: container.to_string(),
        segments,
    })
}

fn is_nup_sidecar(raw: &[u8]) -> bool {
    raw.len() >= 16 && &raw[..8] == SRC2_MAGIC && raw[12..16] == FLAG_NUP.to_le_bytes()
}

/// Whether the file at `sidecar` is one of these (`DMSRC002` with [`FLAG_NUP`]).
pub fn is_sidecar(sidecar: &Path) -> bool {
    use std::os::unix::fs::FileExt;
    let mut b = [0u8; 16];
    std::fs::File::open(sidecar)
        .and_then(|f| f.read_exact_at(&mut b, 0))
        .is_ok()
        && is_nup_sidecar(&b)
}

fn read(root: &Path, sidecar: &Path) -> Result<(PathBuf, Sidecar)> {
    let say = |e: String| Error::Msg(format!("{}: {e}", sidecar.display()));
    let raw = std::fs::read(sidecar).map_err(|e| say(e.to_string()))?;
    let sc = decode(&raw).map_err(|e| say(e.to_string()))?;
    let container = resolve_stored_path(root, sidecar, &sc.container)?;
    Ok((PathBuf::from(container), sc))
}

/// The container a sidecar names: resolved against `root`, and as it is stored (relative to Documents).
pub fn container_of(root: &Path, sidecar: &Path) -> Result<(PathBuf, String)> {
    let (container, sc) = read(root, sidecar)?;
    Ok((container, sc.container))
}

/// Whether the `.nup` at the place `sidecar` names is the one its image was written for: this format records the container's identity; a `DMSRC001` one records where
/// each file is stored raw, which another package does not repeat. An error says why not.
pub fn fits(root: &Path, sidecar: &Path) -> Result<()> {
    if is_sidecar(sidecar) {
        return NupFiles::open(root, sidecar).map(drop);
    }
    let (container, segments) = crate::romfs_src::read_sidecar_within(root, sidecar)?;
    let n = Nup::open(Path::new(&container))?;
    let raw: std::collections::HashSet<(u64, u64)> = (0..n.file_count())
        .filter(|i| n.file_extent(*i).2 == 0)
        .map(|i| (n.file_extent(i).0, n.file_size(i)))
        .collect();
    match (segments.iter()).find(|s| s.len != 0 && !raw.contains(&(s.src_off, s.len))) {
        Some(s) => bail!(
            "{container}: no file of {} bytes at {:#x}: not the container {} was written for",
            s.len,
            s.src_off,
            sidecar.display()
        ),
        None => Ok(()),
    }
}

type Block = ((u32, u64), Arc<Vec<u8>>);

/// The files of an image, read out of their `.nup`.
pub struct NupFiles {
    nup: Nup,
    segments: Vec<Segment>,
    lz4b: HashMap<u32, Lz4bShape>,
    blocks: Mutex<VecDeque<Block>>,
    whole: Mutex<HashMap<u32, Arc<Vec<u8>>>>,
}

impl NupFiles {
    /// Opens `sidecar` and its container, which must be the very one it was written for.
    pub fn open(root: &Path, sidecar: &Path) -> Result<NupFiles> {
        let (container, sc) = read(root, sidecar)?;
        let nup = Nup::open(&container)?;
        if nup.toc_sha != sc.toc_sha {
            bail!(
                "{}: not the container {} was written for (another file at that path?): refused",
                container.display(),
                sidecar.display()
            );
        }
        if let Some(s) = (sc.segments.iter()).find(|s| {
            s.file as usize >= nup.file_count() || nup.file_size(s.file as usize) != s.len
        }) {
            bail!(
                "{}: image {:#x}+{:#x} is not file {} of the container: refused",
                sidecar.display(),
                s.img_off,
                s.len,
                s.file
            );
        }
        let lz4b = check(&nup, sc.segments.iter().map(|s| s.file))?;
        Ok(NupFiles {
            nup,
            lz4b,
            segments: sc.segments,
            blocks: Mutex::default(),
            whole: Mutex::default(),
        })
    }

    pub fn container(&self) -> &Path {
        &self.nup.path
    }

    pub fn files(&self) -> usize {
        self.segments.len()
    }

    /// The end of the image's data: no file reaches past it.
    pub fn image_end(&self) -> u64 {
        self.segments.last().map_or(0, |s| s.img_off + s.len)
    }

    /// Whether `[off, off + len)` of the image is in one file.
    pub fn covers(&self, off: u64, len: u64) -> bool {
        len == 0
            || self
                .segment(off)
                .is_some_and(|s| len <= s.len - (off - s.img_off))
    }

    fn segment(&self, off: u64) -> Option<Segment> {
        let k = self.segments.partition_point(|s| s.img_off <= off);
        // a file of no bytes may start where the next one does
        let s = self.segments[..k].iter().rev().find(|s| s.len != 0)?;
        (off < s.img_off + s.len).then_some(*s)
    }

    /// Fills `buf` from image offset `off`, to the end of the file there at most. An offset in no file is an error, never zeros.
    pub fn read_image_at(&self, off: u64, buf: &mut [u8]) -> Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let Some(s) = self.segment(off) else {
            bail!(
                "image offset {off:#x} is in no file of {}",
                self.container().display()
            );
        };
        let at = off - s.img_off;
        let want = (s.len - at).min(buf.len() as u64) as usize;
        let buf = &mut buf[..want];
        let (eoff, _, codec) = self.nup.file_extent(s.file as usize);
        match codec {
            0 => self.nup.raw(buf, eoff + at)?,
            ZSTD => buf.copy_from_slice(&self.whole(s.file)?[at as usize..][..want]),
            _ => {
                let mut done = 0;
                while done < want {
                    let (block, from) = self.block(s.file, at + done as u64)?;
                    let k = (block.len() - from).min(want - done);
                    buf[done..done + k].copy_from_slice(&block[from..from + k]);
                    done += k;
                }
            }
        }
        Ok(want)
    }

    fn whole(&self, file: u32) -> Result<Arc<Vec<u8>>> {
        // decoded under the lock: two readers of one file wait for one decode, and there are few of them, small
        let mut whole = self.whole.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(v) = whole.get(&file) {
            return Ok(v.clone());
        }
        let v = Arc::new(self.nup.read(file as usize)?);
        whole.insert(file, v.clone());
        Ok(v)
    }

    /// The LZ4B block of `file` that holds its byte `at`, and where in it that byte is.
    fn block(&self, file: u32, at: u64) -> Result<(Arc<Vec<u8>>, usize)> {
        let shape = &self.lz4b[&file];
        let (key, from) = ((file, at / shape.block), (at % shape.block) as usize);
        {
            let mut kept = self.blocks.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(i) = kept.iter().position(|b| b.0 == key) {
                let b = kept.remove(i).unwrap();
                kept.push_front(b.clone());
                return Ok((b.1, from));
            }
        }
        let data = Arc::new(self.nup.lz4b_block(file as usize, shape, key.1)?);
        let mut kept = self.blocks.lock().unwrap_or_else(|p| p.into_inner());
        kept.retain(|b| b.0 != key); // another reader may have decoded it meanwhile
        kept.push_front((key, data.clone()));
        kept.truncate(KEPT_BLOCKS);
        Ok((data, from))
    }

    /// Lets go of all but `keep` blocks and of the zstd files, decoded again when they are next read (a memory warning); returns the bytes freed.
    pub fn trim(&self, keep: usize) -> u64 {
        // one is being decoded right now: they stay this time, the caller may be the main thread
        let whole = self.whole.try_lock().map(|mut w| std::mem::take(&mut *w));
        let freed: u64 = whole.map_or(0, |w| w.values().map(|v| v.len() as u64).sum());
        let mut kept = self.blocks.lock().unwrap_or_else(|p| p.into_inner());
        let from = keep.min(kept.len());
        freed + kept.drain(from..).map(|b| b.1.len() as u64).sum::<u64>()
    }
}
