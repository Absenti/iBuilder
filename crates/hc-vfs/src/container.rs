//! What a file is, before any key: a `.nsp` (PFS0 of NCAs), a `.xci` (HFS0 partitions), a `.ncz`
//! (one compressed NCA), or a `.nsz`/`.xcz` (a PFS0 whose compressed entries are `.ncz`).
//!
//! A compressed container is now **read**, not just recognised: [`crate::ncz`] presents each `.ncz`
//! entry as the NCA it encodes, and [`crate::extract`] walks it like any other entry.  The only
//! thing detection has to say is which entries are compressed.

#![deny(unsafe_code)]

use std::fs::File;
use std::os::unix::fs::FileExt;

use crate::{Error, Pfs0, hfs0};

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// `.nsp`: a PFS0 whose entries are `.nca` and `.tik`.
    Nsp,
    /// `.xci`: a `HEAD` header and a root HFS0.
    Xci {
        root: u64,
    },
    /// `.nsz` / `.xcz`: a PFS0 whose entries include `.ncz` blocks (the rest are plain NCAs).
    Nsz {
        entries: usize,
        ncz: usize,
    },
    /// A bare `.ncz`: one compressed NCA, the NCA's own header at its start.
    Ncz,
    Unknown,
}

/// The file extensions of the containers this crate reads: `.nsp`, `.nsz`, `.xci`, `.xcz`, and a
/// bare `.ncz`.  Detection itself goes by magic ([`detect`]), not by name; this is for a caller that
/// filters a picker or a folder walk.
pub const EXTENSIONS: [&str; 5] = ["nsp", "nsz", "xci", "xcz", "ncz"];

/// Whether `path`'s extension (any case) is one of [`EXTENSIONS`] — `.xcz` included.
pub fn has_container_extension(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.iter().any(|k| k.eq_ignore_ascii_case(e)))
}

/// Reads the first bytes of `file` (from offset 0, whatever its cursor) and says what it holds.
/// `file_len` is the container's size.
pub fn detect(file: &mut File, file_len: u64) -> Result<Kind, Error> {
    // Enough for a PFS0 of a few entries and for the `NCZSECTN` magic a bare `.ncz` keeps at 0x4000.
    let mut head = read_head(file, 0x4010)?;
    // A PFS0 whose table and names do not fit (a multi-DLC `.nsp` past ~250 entries): read the
    // whole of it, bounded so a corrupt count cannot make this allocate much.
    let has_pfs0_magic = head.len() >= crate::HEADER && head[0..4] == crate::MAGIC;
    if has_pfs0_magic {
        let count = u32::from_le_bytes(head[4..8].try_into().unwrap()) as u64;
        let names_len = u32::from_le_bytes(head[8..12].try_into().unwrap()) as u64;
        let need = crate::HEADER as u64 + crate::ENTRY as u64 * count + names_len;
        if need > head.len() as u64
            && count <= Pfs0::MAX_ENTRIES as u64
            && need <= MAX_PFS0_HEAD
            && need <= file_len
        {
            head = read_head(file, need as usize)?;
        }
    }
    if head.len() >= 0x4008 && &head[0x4000..0x4008] == b"NCZSECTN" {
        return Ok(Kind::Ncz);
    }
    if let Some(root) = hfs0::xci_root_offset(&head) {
        return Ok(Kind::Xci { root });
    }
    match Pfs0::parse(&head, file_len) {
        Ok(pfs) => {
            let ncz = pfs
                .entries
                .iter()
                .filter(|e| e.name.ends_with(".ncz"))
                .count();
            if ncz > 0 {
                Ok(Kind::Nsz {
                    entries: pfs.entries.len(),
                    ncz,
                })
            } else {
                Ok(Kind::Nsp)
            }
        }
        Err(e) if has_pfs0_magic => Err(e),
        Err(_) => Ok(Kind::Unknown),
    }
}

/// The largest PFS0 table and name block [`detect`] reads in full.
const MAX_PFS0_HEAD: u64 = 16 << 20;

/// Up to `len` bytes from offset 0 (fewer when the file is shorter).
fn read_head(file: &File, len: usize) -> Result<Vec<u8>, Error> {
    let mut head = vec![0u8; len];
    let mut n = 0usize;
    while n < head.len() {
        match file.read_at(&mut head[n..], n as u64) {
            Ok(0) => break,
            Ok(got) => n += got,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    head.truncate(n);
    Ok(head)
}

impl Kind {
    pub fn label(&self) -> String {
        match self {
            Kind::Nsp => "NSP (PFS0 de NCA)".into(),
            Kind::Xci { root } => format!("XCI (HFS0 racine à 0x{root:x})"),
            Kind::Nsz { entries, ncz } => {
                format!("NSZ/XCZ (PFS0 de {entries} entrées, {ncz} .ncz) — lisible")
            }
            Kind::Ncz => "NCZ (une NCA compressée) — lisible".into(),
            Kind::Unknown => "conteneur non reconnu".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn pfs0(names: &[&str]) -> Vec<u8> {
        let strings: Vec<u8> = names
            .iter()
            .flat_map(|n| n.as_bytes().iter().copied().chain(std::iter::once(0)))
            .collect();
        let mut out = Vec::new();
        out.extend_from_slice(b"PFS0");
        out.extend_from_slice(&(names.len() as u32).to_le_bytes());
        out.extend_from_slice(&(strings.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        let mut name_offset = 0u32;
        for name in names {
            out.extend_from_slice(&0u64.to_le_bytes());
            out.extend_from_slice(&0u64.to_le_bytes());
            out.extend_from_slice(&name_offset.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            name_offset += name.len() as u32 + 1;
        }
        out.extend_from_slice(&strings);
        out
    }

    fn detect_bytes(bytes: &[u8]) -> Kind {
        use std::sync::atomic::{AtomicU64, Ordering};
        // Unique per call: the tests run in parallel, two images can have the same length, and the
        // wall clock can hand out the same nanosecond twice — a counter cannot.
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let mut tmp = std::env::temp_dir();
        let n = SERIAL.fetch_add(1, Ordering::Relaxed);
        tmp.push(format!("hc-vfs-detect-{}-{n}.bin", std::process::id()));
        let mut f = File::create(&tmp).unwrap();
        f.write_all(bytes).unwrap();
        drop(f);
        let mut f = File::open(&tmp).unwrap();
        let len = f.metadata().unwrap().len();
        let kind = detect(&mut f, len).unwrap();
        std::fs::remove_file(&tmp).ok();
        kind
    }

    #[test]
    fn an_nsp_is_recognised() {
        assert_eq!(detect_bytes(&pfs0(&["a.nca", "b.tik"])), Kind::Nsp);
    }

    #[test]
    fn a_compressed_container_is_recognised_and_named() {
        assert_eq!(
            detect_bytes(&pfs0(&["a.ncz", "b.tik"])),
            Kind::Nsz { entries: 2, ncz: 1 }
        );
    }

    #[test]
    fn an_xcz_extension_is_accepted_and_an_xcz_is_an_xci_by_magic() {
        use std::path::Path;
        for name in ["g.nsp", "g.nsz", "g.xci", "g.xcz", "G.XCZ", "g.ncz"] {
            assert!(has_container_extension(Path::new(name)), "{name}");
        }
        assert!(
            !has_container_extension(Path::new("g.zip"))
                && !has_container_extension(Path::new("xcz"))
        );
        // The extension decides nothing: an XCI whose HFS0 holds `.ncz` entries is an `Xci`.
        let xcz = crate::testgen::xci(&[("p.ncz", vec![1, 2, 3])]);
        assert!(matches!(detect_bytes(&xcz), Kind::Xci { root: 0x1000 }));
    }

    #[test]
    fn a_pfs0_table_larger_than_the_first_read_is_read_whole() {
        let names: Vec<String> = (0..1000).map(|i| format!("{i:032x}.ncz")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        assert_eq!(
            detect_bytes(&pfs0(&names)),
            Kind::Nsz {
                entries: 1000,
                ncz: 1000
            }
        );
    }

    #[test]
    fn garbage_is_unknown() {
        assert_eq!(detect_bytes(&[0u8; 64]), Kind::Unknown);
    }

    #[test]
    fn truncated_pfs0_returns_error_not_unknown() {
        let mut raw = pfs0(&["a.nca"]);
        // Claim a 1 MiB payload after the header while the file ends right after the header.
        raw[0x18..0x20].copy_from_slice(&(1u64 << 20).to_le_bytes());
        let mut tmp = std::env::temp_dir();
        tmp.push(format!("hc-vfs-detect-trunc-{}.bin", std::process::id()));
        std::fs::write(&tmp, &raw).unwrap();
        let mut f = File::open(&tmp).unwrap();
        let len = f.metadata().unwrap().len();
        let res = detect(&mut f, len);
        std::fs::remove_file(&tmp).ok();
        assert!(res.is_err(), "truncated PFS0 must return Err, got {res:?}");
    }
}
