//! Container reading for the DirectArchive VFS, starting with the one format that needs no key:
//! **PFS0**, the partition inside a `.nsp`.
//!
//! ```text
//! 0x00  "PFS0"
//! 0x04  u32 file count
//! 0x08  u32 string-table size
//! 0x0C  u32 reserved
//! 0x10  file count * { u64 offset, u64 size, u32 name offset, u32 reserved }
//! ...   string table (names, NUL separated), then the file data
//! ```
//!
//! Everything here is positioned reads: a 25 GB `.nsp` is never mapped nor read whole.  The NCA
//! layer (keys, AES-XTS, RomFS) sits above this and is not in this file yet; what is here is the
//! part whose format is public and whose tests can be exact.

#![deny(unsafe_code)]

pub mod container;
pub mod ctr;
pub mod ctr_ex;
pub mod direct;
pub mod dump;
pub mod extract;
pub mod hfs0;
pub mod hierarchical_sha256;
pub mod nca;
pub mod ncz;
pub mod repack;
pub mod romfs;
pub mod sparse;
#[doc(hidden)]
pub mod testgen;
pub mod xts;

use std::fmt;

pub const MAGIC: [u8; 4] = *b"PFS0";
const HEADER: usize = 0x10;
const ENTRY: usize = 0x18;

#[derive(Debug)]
pub enum Error {
    TooShort(usize),
    Magic([u8; 4]),
    CountTooLarge(u32),
    NamesOverflow {
        name_offset: u32,
        table: usize,
    },
    DataOutOfBounds {
        name: String,
        end: u64,
        file_len: u64,
    },
    NotUtf8,
    Io(std::io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::TooShort(n) => write!(f, "PFS0: en-tête tronqué ({n} octets)"),
            Error::Magic(m) => write!(f, "PFS0: magie inattendue {:?}", String::from_utf8_lossy(m)),
            Error::CountTooLarge(n) => write!(f, "PFS0: {n} fichiers, refusé"),
            Error::NamesOverflow { name_offset, table } => {
                write!(f, "PFS0: nom hors de la table ({name_offset} >= {table})")
            }
            Error::DataOutOfBounds {
                name,
                end,
                file_len,
            } => {
                write!(f, "PFS0: {name} dépasse le conteneur ({end} > {file_len})")
            }
            Error::NotUtf8 => write!(f, "PFS0: nom non UTF-8"),
            Error::Io(e) => write!(f, "lecture: {e}"),
        }
    }
}

impl std::error::Error for Error {}

/// One file inside the container, as an extent of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub offset: u64,
    pub size: u64,
}

impl Entry {
    pub fn end(&self) -> u64 {
        self.offset.saturating_add(self.size)
    }
}

/// The partition's table, without its data.
#[derive(Debug, Clone, Default)]
pub struct Pfs0 {
    pub entries: Vec<Entry>,
    /// Where the file data starts (after the string table).
    pub data_start: u64,
}

impl Pfs0 {
    /// A ceiling on the table, so a corrupt count cannot make the app allocate gigabytes.
    pub const MAX_ENTRIES: u32 = 65_536;

    /// `file_len` is the container's own size: an extent that claims more is refused here rather
    /// than handed to a `pread` that would return short.
    pub fn parse(header: &[u8], file_len: u64) -> Result<Pfs0, Error> {
        if header.len() < HEADER {
            return Err(Error::TooShort(header.len()));
        }
        let magic: [u8; 4] = header[0..4].try_into().unwrap();
        if magic != MAGIC {
            return Err(Error::Magic(magic));
        }
        let count = u32::from_le_bytes(header[4..8].try_into().unwrap());
        let names_len = u32::from_le_bytes(header[8..12].try_into().unwrap()) as usize;
        if count > Self::MAX_ENTRIES {
            return Err(Error::CountTooLarge(count));
        }

        let table_len = HEADER
            .checked_add(ENTRY * count as usize)
            .ok_or(Error::TooShort(usize::MAX))?;
        let data_start = table_len
            .checked_add(names_len)
            .ok_or(Error::TooShort(usize::MAX))?;

        // The caller gives us at least the whole table + names in `header`; when it does not, the
        // length check below catches it with a precise message.
        if header.len() < table_len {
            return Err(Error::TooShort(header.len()));
        }
        let names = header.get(table_len..table_len + names_len).unwrap_or(&[]);

        let mut entries = Vec::with_capacity(count as usize);
        for i in 0..count as usize {
            let at = HEADER + i * ENTRY;
            let offset = u64::from_le_bytes(header[at..at + 8].try_into().unwrap());
            let size = u64::from_le_bytes(header[at + 8..at + 16].try_into().unwrap());
            let name_offset = u32::from_le_bytes(header[at + 16..at + 20].try_into().unwrap());
            let name = name_at(names, name_offset)?;
            // `offset` and `size` are the file's words: a sum that wraps past 2^64 is refused, never folded back into the container (in a release build it used to
            // land in the header, or to make a gigantic extent pass the bound below)
            let Some((offset, end)) = extent(data_start as u64, offset, size) else {
                return Err(Error::DataOutOfBounds {
                    name,
                    end: u64::MAX,
                    file_len,
                });
            };
            if end > file_len {
                return Err(Error::DataOutOfBounds {
                    name,
                    end,
                    file_len,
                });
            }
            entries.push(Entry { name, offset, size });
        }
        Ok(Pfs0 {
            entries,
            data_start: data_start as u64,
        })
    }

    pub fn find(&self, name: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.name == name)
    }

    /// The NCAs, which is what the layer above reads.
    pub fn ncas(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|e| e.name.ends_with(".nca"))
    }

    pub fn total(&self) -> u64 {
        self.entries.iter().map(|e| e.size).sum()
    }
}

/// `(base + offset, base + offset + size)` of an extent a table describes, or `None` when either sum wraps past `u64::MAX`.  The one rule of the PFS0 and HFS0
/// tables: an extent is checked against its container only once both of its ends are real numbers.
pub(crate) fn extent(base: u64, offset: u64, size: u64) -> Option<(u64, u64)> {
    let start = base.checked_add(offset)?;
    Some((start, start.checked_add(size)?))
}

pub(crate) fn name_at(names: &[u8], offset: u32) -> Result<String, Error> {
    let start = offset as usize;
    if start >= names.len() {
        return Err(Error::NamesOverflow {
            name_offset: offset,
            table: names.len(),
        });
    }
    let rest = &names[start..];
    let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
    String::from_utf8(rest[..end].to_vec()).map_err(|_| Error::NotUtf8)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a PFS0 the way a packer does: header, entries, names, then data.
    fn build(files: &[(&str, &[u8])]) -> Vec<u8> {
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

    #[test]
    fn reads_the_table_and_the_extents() {
        let image = build(&[("a.nca", &[1, 2, 3, 4]), ("b.nca", &[5, 6])]);
        let pfs = Pfs0::parse(&image, image.len() as u64).unwrap();
        assert_eq!(pfs.entries.len(), 2);
        assert_eq!(pfs.entries[0].name, "a.nca");
        assert_eq!(pfs.entries[0].size, 4);
        assert_eq!(pfs.entries[1].name, "b.nca");
        assert_eq!(pfs.total(), 6);
        // The extents really point at the data that follows the table.
        let a = pfs.find("a.nca").unwrap();
        assert_eq!(&image[a.offset as usize..a.end() as usize], &[1, 2, 3, 4]);
        let b = pfs.find("b.nca").unwrap();
        assert_eq!(&image[b.offset as usize..b.end() as usize], &[5, 6]);
    }

    #[test]
    fn refuses_a_bad_magic() {
        let mut image = build(&[("a.nca", &[0])]);
        image[0] = b'X';
        assert!(matches!(
            Pfs0::parse(&image, image.len() as u64),
            Err(Error::Magic(_))
        ));
    }

    #[test]
    fn refuses_an_extent_past_the_container() {
        let image = build(&[("a.nca", &[1, 2, 3])]);
        // Claim the container is shorter than the data it holds.
        let err = Pfs0::parse(&image, 8).unwrap_err();
        assert!(matches!(err, Error::DataOutOfBounds { .. }), "{err}");
    }

    #[test]
    fn refuses_an_absurd_count_without_allocating() {
        let mut image = build(&[("a.nca", &[1])]);
        image[4..8].copy_from_slice(&9_000_000u32.to_le_bytes());
        assert!(matches!(
            Pfs0::parse(&image, image.len() as u64),
            Err(Error::CountTooLarge(_))
        ));
    }

    #[test]
    fn refuses_a_truncated_table() {
        let image = build(&[("a.nca", &[1])]);
        assert!(matches!(
            Pfs0::parse(&image[..12], image.len() as u64),
            Err(Error::TooShort(12))
        ));
    }

    /// An entry whose offset or size wraps past 2^64 is refused, in every build (a release build used to fold it back into the container: offset 25, or an
    /// extent of 2^64 - 1 bytes that passed the bound).
    #[test]
    fn refuses_an_extent_that_wraps_past_u64() {
        let image = build(&[("a.nca", &[1, 2, 3])]);
        let at = HEADER; // the first entry: offset, then size
        for (offset, size) in [
            (u64::MAX - 0x10, 4u64),
            (0, u64::MAX),
            (u64::MAX, 0),
            (1, u64::MAX - 0x10),
        ] {
            let mut t = image.clone();
            t[at..at + 8].copy_from_slice(&offset.to_le_bytes());
            t[at + 8..at + 16].copy_from_slice(&size.to_le_bytes());
            let r = Pfs0::parse(&t, t.len() as u64);
            assert!(
                matches!(r, Err(Error::DataOutOfBounds { .. })),
                "offset {offset:#x} size {size:#x}: {:?}",
                r.map(|p| p.entries)
            );
        }
    }

    #[test]
    fn lists_only_the_ncas() {
        let image = build(&[("a.nca", &[1]), ("a.cnmt.xml", &[2]), ("b.nca", &[3])]);
        let pfs = Pfs0::parse(&image, image.len() as u64).unwrap();
        let names: Vec<&str> = pfs.ncas().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["a.nca", "b.nca"]);
    }
}
