//! Where the bytes of a file come from: a range of a file on disk (a loose file, or a member of a `DMROMFS1` image) read with `pread`, a range of a
//! DirectArchive image whose data stays in the game's container (a [`ReadAt`] over the image's sidecar, `crate::image`), or a slice in memory.
//!
//! The Python reads every file whole (`f.read()`, 1.8 GB resident for Grizzy's 2.5 GB RomFS); a Rust reader asks for what it needs. A 380 MB `.resS` full of
//! texture data is only *searched* (in 1 MiB chunks) and read whole only when a container magic is in it; a Unity serialized file is read through its metadata
//! and the objects it wants. No memory map: the crate forbids `unsafe`, and a map is one.

use std::fs::File;
use std::io;
use std::sync::Arc;

pub trait Source: Send + Sync {
    fn len(&self) -> u64;
    /// like `pread`: fills as much of `buf` as there is at `off` and returns how many bytes
    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize>;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// `d[off:off+n]`, clamped to the data
    fn read(&self, off: u64, n: usize) -> io::Result<Vec<u8>> {
        let len = self.len();
        if off >= len {
            return Ok(Vec::new());
        }
        let n = n.min((len - off) as usize);
        let mut v = vec![0u8; n];
        let mut got = 0;
        while got < n {
            let k = self.read_at(off + got as u64, &mut v[got..])?;
            if k == 0 {
                v.truncate(got);
                break;
            }
            got += k;
        }
        Ok(v)
    }

    fn read_all(&self) -> io::Result<Vec<u8>> {
        self.read(0, self.len() as usize)
    }
}

/// Many small reads one after another (a name table): 64 KiB at a time are kept, so that memory does not follow the size of what holds them
pub struct Window<'a> {
    src: &'a dyn Source,
    at: u64,
    buf: Vec<u8>,
}

impl<'a> Window<'a> {
    pub fn new(src: &'a dyn Source) -> Window<'a> {
        Window {
            src,
            at: 0,
            buf: Vec::new(),
        }
    }

    /// `d[at:at+n]`, clamped to the data
    pub fn get(&mut self, at: u64, n: usize) -> io::Result<&[u8]> {
        let held = self.at + self.buf.len() as u64;
        if at < self.at || at.saturating_add(n as u64) > held {
            self.buf = self.src.read(at, n.max(64 << 10))?;
            self.at = at;
        }
        let a = (at - self.at) as usize;
        Ok(crate::bytes::sl(&self.buf, a, a.saturating_add(n)))
    }
}

pub struct MemSource<'a>(pub &'a [u8]);

impl Source for MemSource<'_> {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize> {
        let off = (off as usize).min(self.0.len());
        let n = buf.len().min(self.0.len() - off);
        buf[..n].copy_from_slice(&self.0[off..off + n]);
        Ok(n)
    }
}

/// `pread` over the bytes of an image: a file on disk, or the data of a DirectArchive image (`DMROMFS2`) served out of the game's container through its
/// sidecar (`ibuilder-nup`'s `image_data`: a `pread` on a `.nup`'s raw extents for `DMSRC001`, the decoded RomFS of an NCA for `DMSRC002`).
///
/// Like `pread`, a read may be short; a read that would land in a range the implementation cannot serve is an error, never zeros (a DirectArchive image's data
/// region is a hole: reading it as a file would give zeros for every byte of the game).
pub trait ReadAt: Send + Sync {
    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize>;
}

impl ReadAt for File {
    #[cfg(unix)]
    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize> {
        use std::os::unix::fs::FileExt;
        loop {
            match FileExt::read_at(self, buf, off) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                r => return r,
            }
        }
    }
    #[cfg(not(unix))]
    fn read_at(&self, _off: u64, _buf: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "pread needs a unix target",
        ))
    }
}

/// A byte range of an open file or of an image's data (the whole file, or one member of an image)
#[derive(Clone)]
pub struct FileSource {
    data: Arc<dyn ReadAt>,
    base: u64,
    len: u64,
}

impl FileSource {
    pub fn new(file: Arc<File>, base: u64, len: u64) -> FileSource {
        FileSource {
            data: file,
            base,
            len,
        }
    }
    /// `[base, base + len)` of `data` (a member of an image whose bytes are not in its file)
    pub fn over(data: Arc<dyn ReadAt>, base: u64, len: u64) -> FileSource {
        FileSource { data, base, len }
    }
    pub fn open(path: &std::path::Path) -> io::Result<FileSource> {
        let f = File::open(path)?;
        let len = f.metadata()?.len();
        Ok(FileSource {
            data: Arc::new(f),
            base: 0,
            len,
        })
    }
}

impl Source for FileSource {
    fn len(&self) -> u64 {
        self.len
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize> {
        if off >= self.len {
            return Ok(0);
        }
        let n = buf.len().min((self.len - off) as usize);
        self.data.read_at(self.base + off, &mut buf[..n])
    }
}

/// The window a search reads at a time: 1 MiB (the searches are memory-bandwidth bound; a bigger window only makes every thread that searches hold more, 6 x 4 MiB before)
const SEARCH_CHUNK: usize = 1 << 20;

/// Which of `needles` occur in the source, searched in chunks of 1 MiB (with the overlap a needle needs) so that a huge file costs no memory.
/// Returns one flag per needle (it stops early once every needle was seen).
pub fn contains_each(src: &dyn Source, needles: &[&[u8]]) -> io::Result<Vec<bool>> {
    contains_each_if(src, needles, &mut |_, _| Ok(true))
}

/// [`contains_each`] where a place only counts when `ok(needle, offset)` says so: a signature of four bytes turns up by chance about once in 4 GiB of compressed or encrypted data
pub fn contains_each_if(
    src: &dyn Source,
    needles: &[&[u8]],
    ok: &mut dyn FnMut(usize, u64) -> io::Result<bool>,
) -> io::Result<Vec<bool>> {
    const CHUNK: usize = SEARCH_CHUNK;
    let mut seen = vec![false; needles.len()];
    let maxn = needles.iter().map(|n| n.len()).max().unwrap_or(1);
    let finders: Vec<memchr::memmem::Finder<'_>> =
        needles.iter().map(memchr::memmem::Finder::new).collect();
    let len = src.len();
    let mut buf = vec![0u8; CHUNK + maxn];
    let mut off = 0u64;
    while off < len {
        let want = ((len - off) as usize).min(CHUNK + maxn - 1);
        let mut got = 0;
        while got < want {
            let k = src.read_at(off + got as u64, &mut buf[got..want])?;
            if k == 0 {
                break;
            }
            got += k;
        }
        let w = &buf[..got];
        for (i, f) in finders.iter().enumerate() {
            if seen[i] {
                continue;
            }
            for p in f.find_iter(w) {
                if ok(i, off + p as u64)? {
                    seen[i] = true;
                    break;
                }
            }
        }
        if seen.iter().all(|&s| s) || got < want {
            break;
        }
        off += CHUNK as u64;
    }
    Ok(seen)
}

/// Whether `needle` starts in `[from, to)`, in chunks of 1 MiB
pub fn contains_between(src: &dyn Source, needle: &[u8], from: u64, to: u64) -> io::Result<bool> {
    let finder = memchr::memmem::Finder::new(needle);
    let mut off = from;
    while off < to {
        let step = (to - off).min(SEARCH_CHUNK as u64);
        let w = src.read(off, step as usize + needle.len() - 1)?;
        if finder.find(&w).is_some() {
            return Ok(true);
        }
        off += step;
    }
    Ok(false)
}

/// `d.find(needle, from)` over a source, in chunks of 1 MiB with the overlap a needle needs
pub fn find_from(src: &dyn Source, needle: &[u8], from: u64) -> io::Result<Option<u64>> {
    const CHUNK: usize = SEARCH_CHUNK;
    let len = src.len();
    let mut off = from;
    let finder = memchr::memmem::Finder::new(needle);
    let mut buf = vec![0u8; CHUNK + needle.len()];
    while off < len {
        let want = ((len - off) as usize).min(CHUNK + needle.len() - 1);
        let mut got = 0;
        while got < want {
            let k = src.read_at(off + got as u64, &mut buf[got..want])?;
            if k == 0 {
                break;
            }
            got += k;
        }
        if let Some(p) = finder.find(&buf[..got]) {
            return Ok(Some(off + p as u64));
        }
        if got < want || off + CHUNK as u64 >= len {
            break;
        }
        off += CHUNK as u64;
    }
    Ok(None)
}
