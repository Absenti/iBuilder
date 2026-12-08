//! DirectArchive: a RomFS image whose file data is NOT in the image.
//!
//! The image keeps the DMROMFS1 layout (header, data region, index) but its data region is a hole:
//! the bytes stay in the Switch 2 package and a sidecar tells the host where.  A host that knows
//! the format (`DMROMFS2` + `<image>.src`) reads a guest file by translating the image offset into
//! a `pread` on the container; a host that does not refuses the image instead of serving zeros.
//!
//! Why the data region is only a hole: the container stores each file as one raw extent
//! (`FileRec::eoff`/`esz`), so a guest read at image offset `o` is a read at `src_off + (o - img_off)`.
//! Compressed files have no such extent, so an image that would need to decompress anything is
//! refused here and the caller falls back to the full pack.
//!
//! Sidecar layout (little-endian):
//! ```text
//! magic "DMSRC001" (8) | u32 segments | u32 path bytes | path | segments[24 each]
//! segment: u64 image offset, u64 length, u64 container offset   (sorted, non-overlapping)
//! ```
//!
//! # The path is relative to Documents, never absolute
//!
//! On a device the container lives under `/var/mobile/Containers/Data/Application/<uuid>/Documents/…`;
//! writing that absolute path into the sidecar would freeze one install's UUID into a file that is
//! meant to travel with the image, and leaks the sandbox layout.  The sidecar therefore stores the
//! path **relative to Documents** (`romfs/game.nup`), and the reader resolves it against
//! [`documents_root`]: `IBUILDER_DOCS_ROOT` when set (tests, or a host with a different documents
//! directory), else `$HOME/Documents`.  A container outside that root is refused rather than
//! written absolute, and a sidecar that *does* carry an absolute path is refused when read.
use crate::error::{Result, bail};
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::{Component, Path, PathBuf};

pub const SRC_MAGIC: &[u8; 8] = b"DMSRC001";
pub const SRC_HEAD: usize = 16;
pub const SRC_SEG: usize = 24;
/// The magic an image carries when its data lives in the container (`DMROMFS1` is the fully packed one).
pub const IMG_MAGIC_SOURCE: &[u8; 8] = b"DMROMFS2";
/// A container path longer than this is refused: the sidecar is a fixed small file, not a directory.
pub const MAX_PATH: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segment {
    pub img_off: u64,
    pub len: u64,
    pub src_off: u64,
}

/// The Documents root the sidecar's relative path is resolved against: `IBUILDER_DOCS_ROOT` when it
/// is set and non-empty (the Mac tests, or a host that keeps its documents elsewhere), else
/// `$HOME/Documents`.
pub fn documents_root() -> Result<PathBuf> {
    if let Some(root) = std::env::var_os("IBUILDER_DOCS_ROOT")
        && !root.is_empty()
    {
        return Ok(PathBuf::from(root));
    }
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .ok_or_else(|| crate::error::Error::Msg("HOME is not set: no Documents root".into()))?;
    Ok(PathBuf::from(home).join("Documents"))
}

/// `container` as a path relative to `root`.  An absolute path outside `root` is refused — that is
/// the `/var/mobile/Containers/...` case a sidecar must never carry — and so is a relative path that
/// climbs out (`..`).  Symlinks are resolved when the paths exist, so `/var` vs `/private/var` on a
/// Mac does not turn a valid container into a refusal.
pub fn relative_to(root: &Path, container: &Path) -> Result<PathBuf> {
    if container.is_relative() {
        if container.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        }) || container.as_os_str().is_empty()
        {
            bail!(
                "{}: not a path inside Documents (a sidecar stores a documents-relative path)",
                container.display()
            );
        }
        return Ok(container.to_path_buf());
    }
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let full = container
        .canonicalize()
        .unwrap_or_else(|_| container.to_path_buf());
    match full.strip_prefix(&root) {
        Ok(rel) if !rel.as_os_str().is_empty() => Ok(rel.to_path_buf()),
        _ => bail!(
            "{}: outside Documents ({}), a sidecar never stores an absolute container path",
            container.display(),
            root.display()
        ),
    }
}

/// Writes `<image>.src` for `segments`, all of them inside `container`, with the container named
/// **relative to [`documents_root`]**.
pub fn write_sidecar(path: &Path, container: &Path, segments: &[Segment]) -> Result<()> {
    let root = documents_root()?;
    write_sidecar_within(&root, path, container, segments)
}

/// [`write_sidecar`] with an explicit Documents root (the tests use this: `std::env::set_var` is
/// unsafe in edition 2024 and the crate forbids `unsafe`).
pub fn write_sidecar_within(
    root: &Path,
    path: &Path,
    container: &Path,
    segments: &[Segment],
) -> Result<()> {
    let relative = relative_to(root, container)?;
    let mut out =
        Vec::with_capacity(SRC_HEAD + relative.as_os_str().len() + segments.len() * SRC_SEG);
    let c = relative.to_string_lossy();
    let bytes = c.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_PATH {
        bail!(
            "{}: the container path does not fit the sidecar",
            container.display()
        );
    }
    out.extend_from_slice(SRC_MAGIC);
    out.extend_from_slice(&(segments.len() as u32).to_le_bytes());
    out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(bytes);
    let mut prev_end = 0u64;
    for s in segments {
        if s.img_off < prev_end {
            bail!(
                "segments overlap or are unsorted at image offset {:#x}",
                s.img_off
            );
        }
        prev_end = s.img_off + s.len;
        out.extend_from_slice(&s.img_off.to_le_bytes());
        out.extend_from_slice(&s.len.to_le_bytes());
        out.extend_from_slice(&s.src_off.to_le_bytes());
    }
    hc_core::util::write_atomic(path, &out)
        .map_err(|e| crate::error::Error::Msg(e.to_string()))?;
    Ok(())
}

/// Reads a sidecar back: the container path, resolved against [`documents_root`], and its segments.
/// Every field is checked against the file's own length and against its neighbours before it is
/// used, and an absolute path in the sidecar is refused (the format is documents-relative).
pub fn read_sidecar(path: &Path) -> Result<(String, Vec<Segment>)> {
    let root = documents_root()?;
    read_sidecar_within(&root, path)
}

/// [`read_sidecar`] with an explicit Documents root.
pub fn read_sidecar_within(root: &Path, path: &Path) -> Result<(String, Vec<Segment>)> {
    let f = File::open(path)?;
    let len = f.metadata()?.len();
    if len < SRC_HEAD as u64 {
        bail!("{}: too short for a sidecar", path.display());
    }
    let mut h = [0u8; SRC_HEAD];
    f.read_exact_at(&mut h, 0)?;
    if &h[..8] != SRC_MAGIC {
        bail!("{}: not a DirectArchive sidecar", path.display());
    }
    let n = u32::from_le_bytes(h[8..12].try_into().unwrap()) as usize;
    let plen = u32::from_le_bytes(h[12..16].try_into().unwrap()) as usize;
    if plen == 0 || plen > MAX_PATH {
        bail!("{}: the container path is {plen} bytes", path.display());
    }
    let need = SRC_HEAD as u64 + plen as u64 + (n as u64) * SRC_SEG as u64;
    if need > len {
        bail!(
            "{}: {n} segments and a {plen}-byte path need {need} bytes, the file has {len}",
            path.display()
        );
    }
    let mut rest = vec![0u8; plen + n * SRC_SEG];
    f.read_exact_at(&mut rest, SRC_HEAD as u64)?;
    let stored = String::from_utf8(rest[..plen].to_vec()).map_err(|_| {
        crate::error::Error::Msg(format!(
            "{}: the container path is not UTF-8",
            path.display()
        ))
    })?;
    let container = resolve_stored_path(root, path, &stored)?;
    let mut segs = Vec::with_capacity(n);
    let mut prev_end = 0u64;
    for k in 0..n {
        let r = &rest[plen + k * SRC_SEG..plen + (k + 1) * SRC_SEG];
        let s = Segment {
            img_off: u64::from_le_bytes(r[..8].try_into().unwrap()),
            len: u64::from_le_bytes(r[8..16].try_into().unwrap()),
            src_off: u64::from_le_bytes(r[16..24].try_into().unwrap()),
        };
        if s.img_off < prev_end {
            bail!("{}: segment {k} overlaps the previous one", path.display());
        }
        let Some(img_end) = s.img_off.checked_add(s.len) else {
            bail!("{}: segment {k} image range overflows", path.display());
        };
        if s.src_off.checked_add(s.len).is_none() {
            bail!("{}: segment {k} source range overflows", path.display());
        }
        prev_end = img_end;
        segs.push(s);
    }
    Ok((container, segs))
}

/// The absolute path a sidecar's stored path names: resolved against `root` when relative,
/// refused when absolute.
fn resolve_stored_path(root: &Path, sidecar: &Path, stored: &str) -> Result<String> {
    let stored = Path::new(stored);
    if stored.is_absolute() {
        bail!(
            "{}: the sidecar names an absolute container path ({}), refused: it must be relative to {}",
            sidecar.display(),
            stored.display(),
            root.display()
        );
    }
    if stored.components().any(|c| {
        matches!(
            c,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        bail!(
            "{}: the sidecar's container path climbs out of Documents",
            sidecar.display()
        );
    }
    Ok(root.join(stored).to_string_lossy().into_owned())
}

/// The container offset of `[off, off+len)` of the image, when one segment covers it whole.
/// `None` when the window spans two files (the caller then reads each piece) or falls outside.
pub fn translate(segments: &[Segment], off: u64, len: u64) -> Option<u64> {
    let end = off.checked_add(len)?;
    let k = segments.partition_point(|s| s.img_off <= off);
    if k == 0 {
        return None;
    }
    let s = segments[k - 1];
    let s_end = s.img_off.checked_add(s.len)?;
    if off >= s.img_off && end <= s_end {
        s.src_off.checked_add(off - s.img_off)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("hc-src-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    /// A sample container under `root/romfs/`, and the root itself.
    fn under(tag: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!("hc-docs-{tag}-{}", std::process::id()));
        let dir = root.join("romfs");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("game.nup");
        std::fs::write(&p, b"0123456789abcdef").unwrap();
        (root, p)
    }

    #[test]
    fn sidecar_round_trip_and_translate() {
        let (root, bin) = under("rt");
        let src = temp("rt");
        // two files: image [32,36) <- container [0,4); image [36,44) <- container [8,16)
        let segs = [
            Segment {
                img_off: 32,
                len: 4,
                src_off: 0,
            },
            Segment {
                img_off: 36,
                len: 8,
                src_off: 8,
            },
        ];
        write_sidecar_within(&root, &src, &bin, &segs).unwrap();
        let (path, back) = read_sidecar_within(&root, &src).unwrap();
        assert_eq!(path, root.join("romfs/game.nup").to_string_lossy());
        assert_eq!(back, segs.to_vec());
        assert_eq!(translate(&back, 32, 4), Some(0));
        assert_eq!(translate(&back, 36, 8), Some(8));
        assert_eq!(translate(&back, 38, 2), Some(10));
        // a window that starts in the first file and ends in the second is not one pread
        assert_eq!(translate(&back, 34, 4), None);
        assert_eq!(translate(&back, 44, 1), None);
        assert_eq!(translate(&back, 0, 4), None);
        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The sidecar never carries the sandbox's absolute path: it stores what sits under Documents
    /// (`romfs/game.nup`), and the reader puts the root back.
    #[test]
    fn the_sidecar_stores_a_documents_relative_path() {
        let (root, bin) = under("rel");
        let src = temp("rel");
        let segs = [Segment {
            img_off: 0,
            len: 4,
            src_off: 0,
        }];
        write_sidecar_within(&root, &src, &bin, &segs).unwrap();

        let raw = std::fs::read(&src).unwrap();
        let plen = u32::from_le_bytes(raw[12..16].try_into().unwrap()) as usize;
        let stored = std::str::from_utf8(&raw[16..16 + plen]).unwrap();
        assert_eq!(stored, "romfs/game.nup");
        assert!(
            !stored.starts_with('/'),
            "chemin absolu dans le sidecar: {stored}"
        );
        assert!(
            !stored.contains("var/mobile"),
            "le sandbox fuit dans le sidecar: {stored}"
        );

        let (path, _) = read_sidecar_within(&root, &src).unwrap();
        assert_eq!(path, root.join(stored).to_string_lossy());
        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A `/var/mobile/Containers/...` path outside the Documents root is refused — the writer never
    /// falls back to the absolute form, and no sidecar file is left behind.
    #[test]
    fn an_absolute_container_path_is_refused() {
        let (root, _) = under("abs");
        let src = temp("abs");
        let device = Path::new(
            "/var/mobile/Containers/Data/Application/00000000-0000-0000-0000-000000000000/Documents/romfs/game.nup",
        );
        let err = relative_to(&root, device).unwrap_err();
        assert!(
            err.to_string().contains("Documents"),
            "le refus doit nommer Documents: {err}"
        );
        let segs = [Segment {
            img_off: 0,
            len: 4,
            src_off: 0,
        }];
        assert!(write_sidecar_within(&root, &src, device, &segs).is_err());
        assert!(!src.exists(), "aucun sidecar ne doit être écrit");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A sidecar that *does* carry an absolute path (written by an older build) is refused when
    /// read, instead of opening a path the format forbids.
    #[test]
    fn a_sidecar_with_an_absolute_path_is_refused() {
        let root = std::env::temp_dir().join(format!("hc-docs-old-{}", std::process::id()));
        let src = temp("old");
        let stored = b"/var/mobile/Containers/Data/Application/X/Documents/romfs/game.nup";
        let mut raw = Vec::new();
        raw.extend_from_slice(SRC_MAGIC);
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&(stored.len() as u32).to_le_bytes());
        raw.extend_from_slice(stored);
        std::fs::write(&src, &raw).unwrap();
        let err = read_sidecar_within(&root, &src).unwrap_err();
        assert!(err.to_string().contains("absolute"), "{err}");
        let _ = std::fs::remove_file(&src);
    }

    #[test]
    fn refused_when_unsorted_or_truncated() {
        let (root, bin) = under("bad");
        let src = temp("bad");
        let segs = [
            Segment {
                img_off: 40,
                len: 4,
                src_off: 0,
            },
            Segment {
                img_off: 32,
                len: 4,
                src_off: 4,
            },
        ];
        assert!(write_sidecar_within(&root, &src, &bin, &segs).is_err());
        let good = [Segment {
            img_off: 32,
            len: 4,
            src_off: 0,
        }];
        write_sidecar_within(&root, &src, &bin, &good).unwrap();
        let raw = std::fs::read(&src).unwrap();
        std::fs::write(&src, &raw[..raw.len() - 4]).unwrap();
        assert!(read_sidecar_within(&root, &src).is_err());
        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `documents_root` reads the environment the app sets: `IBUILDER_DOCS_ROOT`, else
    /// `$HOME/Documents`.  (No mutation here: `set_var` is unsafe in edition 2024.)
    #[test]
    fn documents_root_is_the_env_override_or_home() {
        let root = documents_root().unwrap();
        if let Some(override_root) = std::env::var_os("IBUILDER_DOCS_ROOT") {
            assert_eq!(root, PathBuf::from(override_root));
        } else {
            assert!(root.ends_with("Documents"), "{}", root.display());
        }
    }

    #[test]
    fn write_sidecar_within_is_atomic_and_leaves_no_temp() {
        let root = temp("atomic");
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("aoc");
        std::fs::create_dir_all(&dir).unwrap();
        let bin = root.join("game.nup");
        std::fs::write(&bin, [0u8; 32]).unwrap();
        let src = dir.join("1.img.src");
        let seg1 = [Segment {
            img_off: 32,
            len: 8,
            src_off: 0,
        }];
        let seg2 = [Segment {
            img_off: 32,
            len: 16,
            src_off: 8,
        }];
        write_sidecar_within(&root, &src, &bin, &seg1).unwrap();
        write_sidecar_within(&root, &src, &bin, &seg2).unwrap();
        let (_, back) = read_sidecar_within(&root, &src).unwrap();
        assert_eq!(back, seg2);
        assert!(hc_core::util::stray_temps(&dir, "1.img.src").is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }
}
