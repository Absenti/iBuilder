//! The data of a DirectArchive image (`DMROMFS2`) for the chain's own readers (the profile's RomFS listing, the shader split, the
//! GL/Vulkan layer), as the host reads it at the boot: **one** reader per image, registered in `ibuilder_shadersplit::image`
//! ([`register`]).
//!
//! * `DMSRC001` (a `.nup`, [`crate::romfs_src`]): a member is a raw extent of the container, read with `pread` ([`NupExtents`]).
//! * `DMSRC002` (an NCA's RomFS, [`crate::romfs_nca`]): a member is a range of the logical RomFS, decoded by [`Mount`] (keys needed).
//! * `DMSRC002` of a `.nup` with compressed files ([`crate::romfs_nup`]): a member is a file of the container, decoded by [`NupFiles`].
//!
//! Never zeros: a read outside the ranges the sidecar maps, a container shorter than its sidecar says, or an image listing a file the
//! sidecar does not cover is an error. With a missing or refused sidecar the image is not registered and its readers refuse it
//! (`ibuilder_shadersplit::image::unregistered`).

use crate::error::{Error, Result, bail};
use crate::romfs_nca::{self, Mount, SRC2_MAGIC};
use crate::romfs_nup::{self, NupFiles};
use crate::romfs_src::{self, SRC_MAGIC, Segment};
pub use hc_keys::Keys;
use ibuilder_shadersplit::source::ReadAt;
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Which sidecar a DirectArchive image has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sidecar {
    /// `DMSRC001`: raw extents of a `.nup`
    Nup,
    /// `DMSRC002` of a `.nup` that stores some files compressed
    NupFiles,
    /// `DMSRC002`: the logical RomFS of an NCA (keys needed)
    Nca,
}

fn magic8(path: &Path) -> io::Result<[u8; 8]> {
    let mut b = [0u8; 8];
    File::open(path)?.read_exact_at(&mut b, 0)?;
    Ok(b)
}

/// `Ok(None)` for an image whose data is in the file (`DMROMFS1`, or anything that is not a DirectArchive image); the kind of
/// its sidecar for a `DMROMFS2` image; an error when that sidecar is missing or is neither format.
pub fn sidecar_of(image: &Path) -> Result<Option<Sidecar>> {
    match magic8(image) {
        Ok(m) if &m == ibuilder_shadersplit::image::MAGIC_SOURCE => {}
        _ => return Ok(None),
    }
    let src = romfs_nca::sidecar_path(image);
    match magic8(&src) {
        Ok(m) if &m == SRC_MAGIC => Ok(Some(Sidecar::Nup)),
        Ok(m) if &m == SRC2_MAGIC && romfs_nup::is_sidecar(&src) => Ok(Some(Sidecar::NupFiles)),
        Ok(m) if &m == SRC2_MAGIC => Ok(Some(Sidecar::Nca)),
        Ok(_) => bail!(
            "{}: the sidecar of the DirectArchive image {} is neither DMSRC001 nor DMSRC002: refused",
            src.display(),
            image.display()
        ),
        Err(e) => bail!(
            "{}: the sidecar of the DirectArchive image {} cannot be read ({e}): refused (its data region is a hole, never read as zeros)",
            src.display(),
            image.display()
        ),
    }
}

/// A `.nup`'s DirectArchive image (`DMSRC001`): every member is one raw extent of the container.
pub struct NupExtents {
    container: PathBuf,
    file: File,
    segments: Vec<Segment>,
}

impl NupExtents {
    /// Opens the sidecar of `image` (its container resolved against the Documents root `root`) and checks that the container holds
    /// every extent it names.
    pub fn open(root: &Path, image: &Path) -> Result<NupExtents> {
        let src = romfs_nca::sidecar_path(image);
        let (container, segments) = romfs_src::read_sidecar_within(root, &src)
            .map_err(|e| Error::Msg(format!("{}: {e}", src.display())))?;
        let container = PathBuf::from(container);
        let file = File::open(&container).map_err(|e| {
            Error::Msg(format!(
                "{}: the container of {} cannot be opened: {e}",
                container.display(),
                src.display()
            ))
        })?;
        let have = file.metadata()?.len();
        if let Some(s) = segments
            .iter()
            .find(|s| s.src_off.checked_add(s.len).is_none_or(|e| e > have))
        {
            bail!(
                "{}: the sidecar {} maps image {:#x}+{:#x} to container {:#x}, past its {have} bytes (another file at that path?): refused",
                container.display(),
                src.display(),
                s.img_off,
                s.len,
                s.src_off
            );
        }
        Ok(NupExtents {
            container,
            file,
            segments,
        })
    }

    pub fn container(&self) -> &Path {
        &self.container
    }

    /// Whether `[off, off + len)` of the image lies in one segment (a member of the image is one extent)
    pub fn covers(&self, off: u64, len: u64) -> bool {
        len == 0 || romfs_src::translate(&self.segments, off, len).is_some()
    }
}

impl ReadAt for NupExtents {
    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize> {
        let mut done = 0usize;
        while done < buf.len() {
            let at = off + done as u64;
            let k = self.segments.partition_point(|s| s.img_off <= at);
            let s = match k.checked_sub(1).map(|i| self.segments[i]) {
                Some(s) if at < s.img_off + s.len => s,
                // the end of a member: the caller reads what is there (a member never spans two segments)
                _ if done > 0 => break,
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "DirectArchive: image offset {at:#x} is in no extent of {}'s sidecar: refused (never zeros)",
                            self.container.display()
                        ),
                    ));
                }
            };
            let rel = at - s.img_off;
            let take = ((s.len - rel) as usize).min(buf.len() - done);
            let n = loop {
                match FileExt::read_at(&self.file, &mut buf[done..done + take], s.src_off + rel) {
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    r => break r?,
                }
            };
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!(
                        "DirectArchive: {} ends inside the extent of image offset {at:#x}",
                        self.container.display()
                    ),
                ));
            }
            done += n;
            if n < take {
                break;
            }
        }
        Ok(done)
    }
}

/// An NCA's DirectArchive image (`DMSRC002`), through its mount.
pub struct NcaMount(pub Mount);

impl ReadAt for NcaMount {
    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.0
            .read_image_at(off, buf)
            .map_err(|e| io::Error::other(format!("DirectArchive: {e}")))
    }
}

impl ReadAt for NupFiles {
    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.read_image_at(off, buf)
            .map_err(|e| io::Error::other(format!("DirectArchive: {e}")))
    }
}

/// The data of the DirectArchive image `image`, opened and checked (every file of the image's index is served by the sidecar), and
/// a line saying what it is. `keys` is asked only for a `DMSRC002` sidecar. `Ok(None)` when the image holds its own data. Paths in
/// the sidecar are resolved against [`romfs_src::documents_root`], as the host does.
pub fn open(
    image: &Path,
    keys: &dyn Fn() -> Result<Arc<Keys>>,
) -> Result<Option<(Arc<dyn ReadAt>, String)>> {
    open_in(&romfs_src::documents_root()?, image, keys)
}

/// [`open`] with an explicit Documents root.
pub fn open_in(
    root: &Path,
    image: &Path,
    keys: &dyn Fn() -> Result<Arc<Keys>>,
) -> Result<Option<(Arc<dyn ReadAt>, String)>> {
    let Some(kind) = sidecar_of(image)? else {
        return Ok(None);
    };
    let index = romfs_nca::image_index(image)?;
    let files = index.iter().filter(|(_, dir, ..)| !dir).count();
    let all_covered = |covers: &dyn Fn(u64, u64) -> bool| match index
        .iter()
        .find(|(_, dir, a, b)| !dir && !covers(*a, *b))
    {
        Some((p, _, a, b)) => bail!(
            "{}: {p} (image {a:#x}+{b:#x}) is in no extent of its sidecar: refused",
            image.display()
        ),
        None => Ok(()),
    };
    match kind {
        Sidecar::NupFiles => {
            let x = NupFiles::open(root, &romfs_nca::sidecar_path(image))?;
            all_covered(&|a, b| x.covers(a, b))?;
            let what = format!(
                "DMSRC002, {files} files read in place from {}, some of them compressed",
                x.container().display()
            );
            Ok(Some((Arc::new(x), what)))
        }
        Sidecar::Nup => {
            let x = NupExtents::open(root, image)?;
            all_covered(&|a, b| x.covers(a, b))?;
            let what = format!(
                "DMSRC001, {files} files read in place from {}",
                x.container().display()
            );
            Ok(Some((Arc::new(x), what)))
        }
        Sidecar::Nca => {
            let m = Mount::open(
                root,
                &romfs_nca::sidecar_path(image),
                keys()?,
                hc_vfs::direct::Config::default(),
            )?;
            let end = m.image_end();
            let start = m.sidecar().segments.first().map(|s| s.img_off).unwrap_or(0);
            if let Some((p, _, a, b)) = index
                .iter()
                .find(|(_, dir, a, b)| !dir && *b > 0 && (*a < start || a.saturating_add(*b) > end))
            {
                bail!(
                    "{}: {p} (image {a:#x}+{b:#x}) is outside the range its sidecar maps ({start:#x}..{end:#x}): refused",
                    image.display()
                );
            }
            let what = format!(
                "DMSRC002, {files} files decoded from {} ({} threads)",
                m.romfs().identity(),
                m.romfs().workers()
            );
            Ok(Some((Arc::new(NcaMount(m)), what)))
        }
    }
}

/// Makes the DirectArchive image `image` readable by every reader of the chain: its data opened ([`open`]) and registered in
/// `ibuilder_shadersplit::image` for this very file.  `Ok(None)`: nothing to do (a full image, or already registered for this file);
/// `Ok(Some(line))`: registered now, `line` says what.  An error leaves the image unregistered, so its readers refuse it by name.
pub fn register(image: &Path, keys: &dyn Fn() -> Result<Arc<Keys>>) -> Result<Option<String>> {
    if !ibuilder_shadersplit::image::is_source_image(image) {
        return Ok(None);
    }
    register_in(&romfs_src::documents_root()?, image, keys)
}

/// [`register`] with an explicit Documents root.
pub fn register_in(
    root: &Path,
    image: &Path,
    keys: &dyn Fn() -> Result<Arc<Keys>>,
) -> Result<Option<String>> {
    if ibuilder_shadersplit::image::is_source_image(image)
        && ibuilder_shadersplit::image::image_data(image).is_some()
    {
        return Ok(None);
    }
    let Some((data, what)) = open_in(root, image, keys)? else {
        return Ok(None);
    };
    ibuilder_shadersplit::image::register_image_data(image, data)
        .map_err(|e| Error::Msg(format!("{}: {e}", image.display())))?;
    Ok(Some(what))
}

pub use ibuilder_shadersplit::image::clear_image_data;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::romfs::{Entry, HEAD_SIZE, layout};
    use crate::romfs_nca::{DescriptorOptions, ImageOptions, write_descriptor, write_image};
    use hc_vfs::testgen as g;
    use ibuilder_shadersplit::image::walk_root;
    use ibuilder_shadersplit::source::Source;
    use std::collections::BTreeMap;

    fn tmp(tag: &str) -> PathBuf {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let d = std::env::temp_dir().join(format!("nup-imgdata-{}-{tag}-{n}", std::process::id()));
        std::fs::create_dir_all(d.join("games")).unwrap();
        std::fs::create_dir_all(d.join("extract")).unwrap();
        d
    }

    fn no_keys() -> Result<Arc<Keys>> {
        Err(Error::Msg("no keys for this test".into()))
    }

    /// Every file of a RomFS root as the chain's readers see it (the split's walk): path -> bytes.
    fn files_of(root: &Path) -> std::result::Result<BTreeMap<String, Vec<u8>>, String> {
        let mut out = BTreeMap::new();
        for e in walk_root(root)? {
            let bytes = e
                .loc
                .open()
                .map_err(|x| x.to_string())?
                .read_all()
                .map_err(|x| x.to_string())?;
            assert_eq!(bytes.len() as u64, e.loc.len(), "{}: a short read", e.rel);
            out.insert(e.rel, bytes);
        }
        Ok(out)
    }

    /// A `.nup`-style DirectArchive image (`DMSRC001`): two files stored as raw extents of the container, out of order.  Unregistered it is refused by
    /// name; registered, the split's walk reads the container's bytes; a sidecar naming bytes past the container, or a missing sidecar, is refused.
    #[test]
    fn a_dmsrc001_image_reads_the_container_extents() {
        let root = tmp("src1");
        let container = root.join("games/game.nup");
        std::fs::write(&container, b"worldhello, ").unwrap();
        // root dir, then "a.txt" (image 32..39 <- container 5..12), "b.txt" (image 39..44 <- container 0..5)
        let ents = vec![
            Entry {
                name: vec![],
                node: 0,
                is_dir: true,
                a: 1,
                b: 2,
            },
            Entry {
                name: b"a.txt".to_vec(),
                node: 0,
                is_dir: false,
                a: 32,
                b: 7,
            },
            Entry {
                name: b"b.txt".to_vec(),
                node: 1,
                is_dir: false,
                a: 39,
                b: 5,
            },
        ];
        let end = 44u64;
        let (mut head, idx) = layout(&ents, end).unwrap();
        head[..8].copy_from_slice(romfs_src::IMG_MAGIC_SOURCE);
        let image = root.join("extract/RomFS.img");
        let f = File::create(&image).unwrap();
        f.set_len(end + idx.len() as u64).unwrap();
        f.write_all_at(&idx, end).unwrap();
        f.write_all_at(&head, 0).unwrap();
        drop(f);
        let segs = [
            Segment {
                img_off: 32,
                len: 7,
                src_off: 5,
            },
            Segment {
                img_off: 39,
                len: 5,
                src_off: 0,
            },
        ];
        let src = romfs_nca::sidecar_path(&image);

        // no sidecar yet: refused by name, and the readers refuse the image (its hole)
        let err = register_in(&root, &image, &no_keys)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("sidecar") && err.contains("never read as zeros"),
            "{err}"
        );
        let err = files_of(&image).unwrap_err();
        assert!(err.contains("no reader"), "{err}");

        romfs_src::write_sidecar_within(&root, &src, &container, &segs).unwrap();
        let what = register_in(&root, &image, &no_keys)
            .unwrap()
            .expect("registered");
        assert!(
            what.contains("DMSRC001") && what.contains("2 files"),
            "{what}"
        );
        assert_eq!(
            register_in(&root, &image, &no_keys).unwrap(),
            None,
            "registered once"
        );
        let got = files_of(&image).unwrap();
        assert_eq!(got["a.txt"], b"hello, ");
        assert_eq!(got["b.txt"], b"world");
        // a read that starts in no extent is an error, never zeros
        let data = ibuilder_shadersplit::image::image_data(&image).unwrap();
        let mut b = [1u8; 4];
        assert!(data.read_at(0, &mut b).is_err());
        assert!(data.read_at(44, &mut b).is_err());
        assert!(ibuilder_shadersplit::image::forget_image_data(&image));

        // the container shrank under the sidecar
        std::fs::write(&container, b"world").unwrap();
        let err = register_in(&root, &image, &no_keys)
            .unwrap_err()
            .to_string();
        assert!(err.contains("past its 5 bytes"), "{err}");
        std::fs::remove_dir_all(&root).ok();
    }

    /// The full image (`write_image`, DMROMFS1) of an LZ4 `.nsp` and of a merged SuperXCI is the descriptor's index with the logical RomFS in its data
    /// region (the exact bytes the extraction's raw `RomFS.img` held, at +32); the descriptor (`DMSRC002`), once registered, gives the split's walk
    /// the same files with the same bytes as the full image.  The two layouts list every file at the same offset.
    #[test]
    fn a_dmsrc002_descriptor_and_the_full_image_read_the_same_files() {
        let root = tmp("src2");
        let (files, empty) = g::sample_files();
        let plain = g::romfs(&files, &empty);
        std::fs::write(
            root.join("games/lz4.nsp"),
            g::pfs0(&[(
                "prog.nca",
                g::compressed_program_nca(g::exefs(b"MAIN"), &plain, 0x1000),
            )]),
        )
        .unwrap();
        let (base, update, merged) = g::merged_pair(&files, &empty);
        std::fs::write(
            root.join("games/super.xci"),
            g::xci(&[("base.nca", base), ("update.nca", update)]),
        )
        .unwrap();
        let keys = Arc::new(g::keys());
        for (name, game, update, want) in [
            ("lz4", root.join("games/lz4.nsp"), None, &plain),
            (
                "merged",
                root.join("games/super.xci"),
                Some(root.join("games/super.xci")),
                &merged,
            ),
        ] {
            let desc = root.join(format!("extract/{name}-direct.img"));
            let full = root.join(format!("extract/{name}-full.img"));
            write_descriptor(
                &root,
                &game,
                update.as_deref(),
                &keys,
                &desc,
                &DescriptorOptions::default(),
            )
            .unwrap();
            let o = ImageOptions {
                threads: 3,
                ..Default::default()
            };
            let r = write_image(&game, update.as_deref(), keys.clone(), &full, &o).unwrap();
            let (d, f) = (std::fs::read(&desc).unwrap(), std::fs::read(&full).unwrap());
            assert_eq!(d.len(), f.len(), "{name}: same layout");
            assert_eq!(r.image_len, f.len() as u64);
            assert_eq!(&f[..8], b"DMROMFS1");
            assert_eq!(&d[..8], b"DMROMFS2");
            assert_eq!(d[8..32], f[8..32], "{name}: same header past the magic");
            let end = HEAD_SIZE + want.len();
            assert_eq!(
                &f[HEAD_SIZE..end],
                &want[..],
                "{name}: the data region is the logical RomFS"
            );
            assert_eq!(d[end..], f[end..], "{name}: the same index");
            assert!(
                d[HEAD_SIZE..end].iter().all(|&b| b == 0),
                "{name}: the descriptor's data region is a hole"
            );

            let what = register_in(&root, &desc, &|| Ok(keys.clone()))
                .unwrap()
                .expect("registered");
            assert!(what.contains("DMSRC002"), "{what}");
            let (a, b) = (files_of(&desc).unwrap(), files_of(&full).unwrap());
            assert_eq!(a.len(), r.files, "{name}");
            assert_eq!(a, b, "{name}: the descriptor reads the full image's files");
            // nothing to register for a full image
            assert_eq!(register_in(&root, &full, &no_keys).unwrap(), None);
        }
        // a DMSRC002 descriptor needs keys: without them, refused by name
        let desc = root.join("extract/lz4-nokeys.img");
        write_descriptor(
            &root,
            &root.join("games/lz4.nsp"),
            None,
            &keys,
            &desc,
            &DescriptorOptions::default(),
        )
        .unwrap();
        let err = register_in(&root, &desc, &no_keys).unwrap_err().to_string();
        assert!(err.contains("no keys"), "{err}");
        assert!(files_of(&desc).is_err());
        std::fs::remove_dir_all(&root).ok();
    }
}
