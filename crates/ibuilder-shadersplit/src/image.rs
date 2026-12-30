//! The game's files: a `DMROMFS1` image (`dm/tools/romfs.py`'s `Image`, every check of it) or a folder (`os.walk`).
//!
//! A `DMROMFS1` image: header `<8sQQQ` (magic, index offset, index size, entry count); the index is `count` 24-byte entries `<QQIHBB` (a file: data offset, length; a
//! directory: first child, child count; then the name's offset in the name pool that follows the entries, its length, the type 0 / 1 and a damage flag) in breadth-first
//! order with the children of a directory sorted by name. An image written by the Metal source-mode build carries an `DMMSLTR1` trailer behind the base image, which is checked here as `romfs.py` does.
//!
//! # DirectArchive images (`DMROMFS2`)
//!
//! The same layout with the magic `DMROMFS2`: the header and the index are in the file, the data region is a **hole** (a sparse file) and the game's bytes
//! stay in its container, described by `<image>.src` (`docs/DIRECT-ARCHIVE.md`: `DMSRC001` for a `.nup`, `DMSRC002` for an NCA's RomFS). This crate does
//! not read sidecars (`ibuilder-nup` does, and it sits above this crate): the process that runs the chain opens the sidecar once and registers the image's
//! data here ([`register_image_data`]); from then on every reader of the image -- the split, the reader record, the GL/Vulkan layer (`ibuilder-glvk`), the
//! profile's RomFS listing (`ibuilder-profile`) -- gets its members through that [`ReadAt`] instead of `pread` on the image file. A `DMROMFS2` image nobody
//! registered is **refused by name** ([`ImageFile::open`]): its hole would read as zeros.

use crate::source::{FileSource, ReadAt};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const MAGIC: &[u8; 8] = b"DMROMFS1";
/// A DirectArchive image: the DMROMFS1 layout, its data region a hole, the data read through `<image>.src` ([`register_image_data`])
pub const MAGIC_SOURCE: &[u8; 8] = b"DMROMFS2";
const HEAD: usize = 32;
const ENT: usize = 24;
const FOOTER: usize = 64;
const MSL_MAGIC: &[u8; 8] = b"DMMSLTR1";
const MSL_ALIGN: u64 = 16384;
const MSL_FOOTER_ALIGN: u64 = 8;
const I64_MAX: u64 = (1 << 63) - 1;

fn magic_of(path: &Path) -> Option<[u8; 8]> {
    use std::io::Read;
    let mut b = [0u8; 8];
    File::open(path)
        .and_then(|mut f| f.read_exact(&mut b))
        .ok()?;
    Some(b)
}

/// `romfs.is_image(path)`: a RomFS image, its data in the file (`DMROMFS1`) or in the game's container (`DMROMFS2`, a DirectArchive image: a tree like
/// the other, never "a file that is not an image")
pub fn is_image(path: &Path) -> bool {
    matches!(magic_of(path), Some(m) if &m == MAGIC || &m == MAGIC_SOURCE)
}

/// A DirectArchive image (`DMROMFS2`): its members are read through the data registered for it ([`register_image_data`])
pub fn is_source_image(path: &Path) -> bool {
    matches!(magic_of(path), Some(m) if &m == MAGIC_SOURCE)
}

// ---- the data of DirectArchive images -------------------------------------------------------------------------------------------------------------

/// What an image file was when its data was registered: a registration is only good for that file (an image written again -- another game, another
/// version, a full extraction over a descriptor -- is a different file, and the old reader would serve another game's bytes)
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Stamp {
    dev: u64,
    ino: u64,
    len: u64,
    mtime_ns: i128,
}

fn stamp(path: &Path) -> io::Result<Stamp> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path)?;
    Ok(Stamp {
        dev: m.dev(),
        ino: m.ino(),
        len: m.len(),
        mtime_ns: m.mtime() as i128 * 1_000_000_000 + m.mtime_nsec() as i128,
    })
}

struct Registered {
    path: PathBuf,
    stamp: Stamp,
    data: Arc<dyn ReadAt>,
}

/// The images whose data this process can read, by canonical path. A handful at most (the game, a test's images), so a list.
static REGISTERED: Mutex<Vec<Registered>> = Mutex::new(Vec::new());

fn canonical(image: &Path) -> PathBuf {
    image.canonicalize().unwrap_or_else(|_| image.to_path_buf())
}

/// Registers the data of the DirectArchive image `image` (its sidecar opened by the caller): every reader of this crate (and of the crates that read a
/// RomFS through it) then reads the image's members through `data`, at their image offsets. The registration is tied to the image file as it is now
/// (device, inode, length, modification time): an image written again needs a new one. A registration of the same path replaces the previous one.
pub fn register_image_data(image: &Path, data: Arc<dyn ReadAt>) -> io::Result<()> {
    let st = stamp(image)?;
    let path = canonical(image);
    let mut r = REGISTERED.lock().unwrap_or_else(|p| p.into_inner());
    r.retain(|x| x.path != path);
    r.push(Registered {
        path,
        stamp: st,
        data,
    });
    Ok(())
}

/// The data registered for `image`, when the registration is for this very file (`None` when there is none, or the image was written again since)
pub fn image_data(image: &Path) -> Option<Arc<dyn ReadAt>> {
    let st = stamp(image).ok()?;
    let path = canonical(image);
    let r = REGISTERED.lock().unwrap_or_else(|p| p.into_inner());
    r.iter()
        .find(|x| x.path == path && x.stamp == st)
        .map(|x| x.data.clone())
}

/// Drops the registration of `image` (its reader, and the container it holds open, go with the last member still reading through it). True if there was one.
pub fn forget_image_data(image: &Path) -> bool {
    let path = canonical(image);
    let mut r = REGISTERED.lock().unwrap_or_else(|p| p.into_inner());
    let n = r.len();
    r.retain(|x| x.path != path);
    r.len() != n
}

/// [`forget_image_data`] for every image (the game's, its other programs', its DLC's), once the chain is over; how many there were.
pub fn clear_image_data() -> usize {
    std::mem::take(&mut *REGISTERED.lock().unwrap_or_else(|p| p.into_inner())).len()
}

/// The refusal of a DirectArchive image whose data nobody registered (or registered for an earlier file at that path)
pub fn unregistered(path: &Path) -> String {
    format!(
        "{}: a DirectArchive image (DMROMFS2: header and index only, the data region a hole; the game's bytes stay in its container, read through {}.src) and no reader of that sidecar is registered in this process for this file: refused, a hole is never read as zeros",
        path.display(),
        path.display()
    )
}

fn u64at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}
fn u32at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

pub struct ImageFile {
    pub path: PathBuf,
    file: Arc<File>,
    /// where the members' bytes are read: the file itself (`DMROMFS1`), or the registered data of a DirectArchive image (`DMROMFS2`)
    data: Arc<dyn ReadAt>,
    index: Vec<u8>,
    count: usize,
    pool: usize,
}

impl ImageFile {
    pub fn open(path: &Path) -> Result<ImageFile, String> {
        let bad = || format!("invalid RomFS image header: {}", path.display());
        let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let file_size = file
            .metadata()
            .map_err(|e| format!("{}: {e}", path.display()))?
            .len();
        let file = Arc::new(file);
        let mut me = ImageFile {
            path: path.to_path_buf(),
            file: file.clone(),
            data: file,
            index: Vec::new(),
            count: 0,
            pool: 0,
        };
        let head = me.read_exact_at(0, HEAD).ok_or_else(bad)?;
        let (off, size, count) = (u64at(&head, 8), u64at(&head, 16), u64at(&head, 24));
        let source = &head[..8] == MAGIC_SOURCE;
        if (&head[..8] != MAGIC && !source) || !(0 < count && count <= 0xffff_ffff) {
            return Err(bad());
        }
        me.check_bounds_and_trailer(file_size, off, size)?;
        if count > size / ENT as u64 {
            return Err(bad());
        }
        me.index = me
            .read_exact_at(off, size as usize)
            .ok_or_else(|| format!("incomplete RomFS image: {}", path.display()))?;
        me.count = count as usize;
        me.pool = me.count * ENT;
        let size = size as usize;
        let mut next_child = 1usize;
        for k in 0..me.count {
            let (a, b, no, nl, t, flags) = me.entry(k);
            if no as usize + nl as usize > size - me.pool
                || t > 1
                || flags > t
                || (k == 0 && (t != 0 || nl != 0))
            {
                return Err(format!("invalid RomFS image entry {k}: {}", path.display()));
            }
            let name = me.name(k);
            if k != 0
                && (nl == 0
                    || nl > 0x300
                    || name.contains(&0)
                    || name.contains(&b'/')
                    || name == b"."
                    || name == b"..")
            {
                return Err(format!("invalid RomFS image name: {}", path.display()));
            }
            if t != 0 {
                if a < HEAD as u64 || a > off || b > off - a {
                    return Err(format!(
                        "invalid RomFS image file range: {}",
                        path.display()
                    ));
                }
            } else {
                if a != next_child as u64
                    || a <= k as u64
                    || a > me.count as u64
                    || b > me.count as u64 - a
                {
                    return Err(format!("invalid RomFS image tree: {}", path.display()));
                }
                next_child += b as usize;
            }
        }
        if next_child != me.count {
            return Err(format!(
                "unreachable RomFS image entries: {}",
                path.display()
            ));
        }
        if source {
            me.data = image_data(path).ok_or_else(|| unregistered(path))?;
        }
        for k in 0..me.count {
            let (a, b, _, _, t, _) = me.entry(k);
            if t == 0 && (a + 1..a + b).any(|j| me.name(j as usize - 1) >= me.name(j as usize)) {
                return Err(format!(
                    "unsorted or duplicate RomFS image names: {}",
                    path.display()
                ));
            }
        }
        Ok(me)
    }

    fn read_exact_at(&self, off: u64, n: usize) -> Option<Vec<u8>> {
        let mut v = vec![0u8; n];
        use crate::source::Source;
        let src = FileSource::new(self.file.clone(), 0, u64::MAX / 2);
        let got = src.read_at(off, &mut v).ok()?;
        // read_at may be short: loop
        let mut got = got;
        while got < n {
            let k = src.read_at(off + got as u64, &mut v[got..]).ok()?;
            if k == 0 {
                return None;
            }
            got += k;
        }
        Some(v)
    }

    /// `_check_bounds_and_trailer`
    fn check_bounds_and_trailer(&self, file_size: u64, ioff: u64, isz: u64) -> Result<(), String> {
        let p = self.path.display();
        if file_size > I64_MAX || ioff < HEAD as u64 || ioff > file_size || isz > file_size - ioff {
            return Err(format!("invalid RomFS image header: {p}"));
        }
        let base_end = ioff + isz;
        if file_size == base_end {
            return Ok(());
        }
        let trailer = || format!("incomplete or invalid RomFS trailer: {p}");
        if file_size - base_end < FOOTER as u64 {
            return Err(trailer());
        }
        let footer_off = file_size - FOOTER as u64;
        let raw = self.read_exact_at(footer_off, FOOTER).ok_or_else(trailer)?;
        // <8sIBBHQQQ24s
        let (t_magic, ver, gfx_api, _flags, chain_len) = (
            &raw[..8],
            u32at(&raw, 8),
            raw[12],
            raw[13],
            u16::from_le_bytes([raw[14], raw[15]]),
        );
        let (base_sz, msl_off, msl_sz) = (u64at(&raw, 16), u64at(&raw, 24), u64at(&raw, 32));
        let chain_raw = &raw[40..64];
        if t_magic != MSL_MAGIC
            || ver != 1
            || !(1..=3).contains(&gfx_api)
            || base_sz != base_end
            || base_end > u64::MAX - (MSL_ALIGN - 1)
            || msl_off != ((base_end + (MSL_ALIGN - 1)) & !(MSL_ALIGN - 1))
            || msl_sz < HEAD as u64
            || msl_off > footer_off
            || msl_sz > footer_off - msl_off
        {
            return Err(trailer());
        }
        let raw_end = msl_off + msl_sz;
        let cl = chain_len as usize;
        if raw_end > u64::MAX - (MSL_FOOTER_ALIGN - 1)
            || ((raw_end + (MSL_FOOTER_ALIGN - 1)) & !(MSL_FOOTER_ALIGN - 1)) != footer_off
            || cl > 24
            || chain_raw[..cl].contains(&0)
            || chain_raw[cl..].iter().any(|&b| b != 0)
        {
            return Err(trailer());
        }
        Ok(())
    }

    /// `(a, b, name offset, name length, type, flags)` of entry k
    fn entry(&self, k: usize) -> (u64, u64, u32, u16, u8, u8) {
        let o = k * ENT;
        let x = &self.index;
        (
            u64at(x, o),
            u64at(x, o + 8),
            u32at(x, o + 16),
            u16::from_le_bytes([x[o + 20], x[o + 21]]),
            x[o + 22],
            x[o + 23],
        )
    }

    fn name(&self, k: usize) -> &[u8] {
        let (_, _, no, nl, _, _) = self.entry(k);
        let s = self.pool + no as usize;
        &self.index[s..s + nl as usize]
    }

    /// Every file of the image, `(path below the root, offset in the image file, length)`, sorted by path
    pub fn files(self: &Arc<Self>) -> Vec<Entry> {
        let mut out = Vec::new();
        let mut stack: Vec<(usize, String)> = vec![(0, String::new())];
        while let Some((k, prefix)) = stack.pop() {
            let (a, b, _, _, t, _) = self.entry(k);
            if t != 0 {
                continue;
            }
            for j in a as usize..(a + b) as usize {
                let nm = String::from_utf8_lossy(self.name(j)).into_owned();
                let rel = if prefix.is_empty() {
                    nm
                } else {
                    format!("{prefix}/{nm}")
                };
                let (fa, fb, _, _, ft, _) = self.entry(j);
                if ft != 0 {
                    out.push(Entry {
                        rel,
                        loc: Loc::Image {
                            file: self.data.clone(),
                            off: fa,
                            len: fb,
                        },
                    });
                } else {
                    stack.push((j, rel));
                }
            }
        }
        out.sort_by(|x, y| x.rel.as_bytes().cmp(y.rel.as_bytes()));
        out
    }
}

/// Where a file's bytes are
#[derive(Clone)]
pub enum Loc {
    /// a member of an image: `[off, off + len)` of the image file, or of the registered data of a DirectArchive image
    Image {
        file: Arc<dyn ReadAt>,
        off: u64,
        len: u64,
    },
    Path(PathBuf, u64),
}

impl Loc {
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn len(&self) -> u64 {
        match self {
            Loc::Image { len, .. } => *len,
            Loc::Path(_, n) => *n,
        }
    }
    pub fn open(&self) -> io::Result<FileSource> {
        match self {
            Loc::Image { file, off, len } => Ok(FileSource::over(file.clone(), *off, *len)),
            Loc::Path(p, _) => FileSource::open(p),
        }
    }
}

#[derive(Clone)]
pub struct Entry {
    /// the path below the root (`os.path.relpath(path, romfs)`), `/`-separated
    pub rel: String,
    pub loc: Loc,
}

/// `os.walk` over a folder: every file (not through symlinked folders), sorted by path
pub fn walk_dir(root: &Path) -> io::Result<Vec<Entry>> {
    let mut out = Vec::new();
    let mut stack: Vec<(PathBuf, String)> = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        for e in std::fs::read_dir(&dir)? {
            let e = e?;
            let nm = e.file_name().to_string_lossy().into_owned();
            let rel = if prefix.is_empty() {
                nm
            } else {
                format!("{prefix}/{nm}")
            };
            let ft = e.file_type()?;
            if ft.is_dir() {
                stack.push((e.path(), rel));
            } else {
                // a symlink to a file counts as a file (os.walk lists it in `files`); one to a folder is a `dirs` entry that is not followed
                let md = std::fs::metadata(e.path());
                match md {
                    Ok(m) if m.is_dir() => {}
                    Ok(m) => out.push(Entry {
                        rel,
                        loc: Loc::Path(e.path(), m.len()),
                    }),
                    Err(_) => out.push(Entry {
                        rel,
                        loc: Loc::Path(e.path(), 0),
                    }),
                }
            }
        }
    }
    out.sort_by(|x, y| x.rel.as_bytes().cmp(y.rel.as_bytes()));
    Ok(out)
}

/// The files of a root given as an image or a folder (`romfs.os.walk`)
pub fn walk_root(root: &Path) -> Result<Vec<Entry>, String> {
    if is_image(root) {
        let img = Arc::new(ImageFile::open(root)?);
        Ok(img.files())
    } else {
        walk_dir(root).map_err(|e| format!("{}: {e}", root.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Source;

    /// A one-file image (`/x`, 4 bytes at image offset 32) with `magic`; its data region holds `data` (zeros for a DirectArchive image: the hole).
    fn tiny(path: &Path, magic: &[u8; 8], data: &[u8; 4]) {
        let mut idx = Vec::new();
        for (a, b, nl, t) in [(1u64, 1u64, 0u16, 0u8), (32, 4, 1, 1)] {
            idx.extend_from_slice(&a.to_le_bytes());
            idx.extend_from_slice(&b.to_le_bytes());
            idx.extend_from_slice(&0u32.to_le_bytes());
            idx.extend_from_slice(&nl.to_le_bytes());
            idx.extend_from_slice(&[t, 0]);
        }
        idx.push(b'x');
        let mut img = Vec::new();
        img.extend_from_slice(magic);
        img.extend_from_slice(&36u64.to_le_bytes());
        img.extend_from_slice(&(idx.len() as u64).to_le_bytes());
        img.extend_from_slice(&2u64.to_le_bytes());
        img.extend_from_slice(data);
        img.extend_from_slice(&idx);
        std::fs::write(path, img).unwrap();
    }

    /// What a sidecar reader would serve: image offset 32.. is "GAME"; anything else is refused (never zeros).
    struct Game;
    impl ReadAt for Game {
        fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize> {
            let data = b"GAME";
            if !(32..36).contains(&off) {
                return Err(io::Error::other(format!("{off:#x} is in no segment")));
            }
            let s = &data[(off - 32) as usize..];
            let n = s.len().min(buf.len());
            buf[..n].copy_from_slice(&s[..n]);
            Ok(n)
        }
    }

    fn read_x(root: &Path) -> Result<Vec<u8>, String> {
        let files = walk_root(root)?;
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].rel, "x");
        files[0]
            .loc
            .open()
            .map_err(|e| e.to_string())?
            .read_all()
            .map_err(|e| e.to_string())
    }

    /// A DirectArchive image is a tree (never "a file that is not an image"), refused by name until its data is registered, read through the registered
    /// reader once it is, and refused again when the image file is written anew (the registration was for the earlier file). A DMROMFS1 image reads its own data.
    #[test]
    fn a_directarchive_image_reads_through_its_registered_data_and_never_its_hole() {
        let d = std::env::temp_dir().join(format!("shadersplit-dmromfs2-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let full = d.join("full.img");
        tiny(&full, MAGIC, b"FULL");
        assert!(is_image(&full) && !is_source_image(&full));
        assert_eq!(read_x(&full).unwrap(), b"FULL");

        let img = d.join("RomFS.img");
        tiny(&img, MAGIC_SOURCE, &[0; 4]);
        assert!(is_image(&img) && is_source_image(&img));
        let err = read_x(&img).unwrap_err();
        assert!(
            err.contains("DirectArchive") && err.contains("never read as zeros"),
            "{err}"
        );

        register_image_data(&img, Arc::new(Game)).unwrap();
        assert_eq!(read_x(&img).unwrap(), b"GAME", "the hole is never read");

        // written again (another build of the descriptor): the old reader is not this file's
        tiny(&img, MAGIC_SOURCE, &[0; 4]);
        let f = std::fs::OpenOptions::new().write(true).open(&img).unwrap();
        f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5))
            .unwrap();
        drop(f);
        assert!(image_data(&img).is_none());
        assert!(read_x(&img).unwrap_err().contains("no reader"));
        register_image_data(&img, Arc::new(Game)).unwrap();
        assert_eq!(read_x(&img).unwrap(), b"GAME");
        assert!(forget_image_data(&img));
        assert!(read_x(&img).is_err());

        let dlc = d.join("dlc0.img");
        tiny(&dlc, MAGIC_SOURCE, &[0; 4]);
        register_image_data(&img, Arc::new(Game)).unwrap();
        register_image_data(&dlc, Arc::new(Game)).unwrap();
        assert_eq!(clear_image_data(), 2);
        assert_eq!(clear_image_data(), 0);
        assert!(image_data(&img).is_none() && image_data(&dlc).is_none());
        assert!(read_x(&img).is_err() && read_x(&dlc).is_err());
        std::fs::remove_dir_all(&d).ok();
    }
}
