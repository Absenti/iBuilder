//! HFS0: the partition table of a `.xci`.  Same shape as PFS0 but with hashes and 0x40-byte entries,
//! and the partitions it names (`update`, `normal`, `secure`) each hold a PFS0 of NCAs.
//!
//! ```text
//! 0x00 "HFS0"  0x04 count  0x08 string-table size  0x0C reserved
//! 0x10 count * { data_offset u64, data_size u64, name_offset u32, hash_size u32, hash [0x20],
//!                ... }
//! ...  string table, then the data region the offsets count from
//! ```
//!
//! Verified on synthetic images only: no `.xci` was available here.  What it does prove is that a
//! partition chain is walked by extents and that a table which runs past its container is refused.

#![deny(unsafe_code)]

use crate::{Error, Pfs0};

pub const MAGIC: [u8; 4] = *b"HFS0";
const HEADER: usize = 0x10;
const ENTRY: usize = 0x40;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Partition {
    pub name: String,
    pub offset: u64,
    pub size: u64,
}

#[derive(Debug, Clone, Default)]
pub struct Hfs0 {
    pub partitions: Vec<Partition>,
    pub data_start: u64,
}

impl Hfs0 {
    pub const MAX_ENTRIES: u32 = 4096;

    pub fn parse(header: &[u8], file_len: u64, base: u64) -> Result<Hfs0, Error> {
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
        let table_len = HEADER + ENTRY * count as usize;
        if header.len() < table_len {
            return Err(Error::TooShort(header.len()));
        }
        let names = header.get(table_len..table_len + names_len).unwrap_or(&[]);
        // `base` (the table's own offset) and the string table's size are the file's words: a start past 2^64 is no start
        let data_start =
            base.checked_add((table_len + names_len) as u64)
                .ok_or(Error::DataOutOfBounds {
                    name: String::from("HFS0"),
                    end: u64::MAX,
                    file_len,
                })?;

        let mut partitions = Vec::with_capacity(count as usize);
        for i in 0..count as usize {
            let at = HEADER + i * ENTRY;
            let data_offset = u64::from_le_bytes(header[at..at + 8].try_into().unwrap());
            let data_size = u64::from_le_bytes(header[at + 8..at + 16].try_into().unwrap());
            let name_offset = u32::from_le_bytes(header[at + 16..at + 20].try_into().unwrap());
            let name = super::name_at(names, name_offset)?;
            // the same rule as a PFS0 entry (`crate::extent`): a sum that wraps is refused, not compared after wrapping
            let Some((offset, end)) = super::extent(data_start, data_offset, data_size) else {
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
            partitions.push(Partition {
                name,
                offset,
                size: data_size,
            });
        }
        Ok(Hfs0 {
            partitions,
            data_start,
        })
    }

    pub fn find(&self, name: &str) -> Option<&Partition> {
        self.partitions.iter().find(|p| p.name == name)
    }
}

/// The first partition table of a `.xci`, read from its `HEAD` header (root offset at 0x130).
/// `HEAD` sits at 0x100 of a standard game-card image, or at 0x1100 when a 0x1000-byte key area
/// precedes the card header (full cart dumps). In the latter case the root partition table offset
/// stored at 0x1130 is relative to the card header at 0x1000, so the returned file offset includes
/// the +0x1000 base shift.
pub const XCI_MAGIC_AT: usize = 0x100;
pub const XCI_ROOT_OFFSET_AT: usize = 0x130;
pub const XCI_KEY_AREA_LEN: usize = 0x1000;
pub const XCI_MAGIC: [u8; 4] = *b"HEAD";

pub fn xci_root_offset(header: &[u8]) -> Option<u64> {
    for base in [0usize, XCI_KEY_AREA_LEN] {
        let magic_at = base + XCI_MAGIC_AT;
        let root_at = base + XCI_ROOT_OFFSET_AT;
        if header.len() >= root_at + 8 && header[magic_at..magic_at + 4] == XCI_MAGIC {
            let rel = u64::from_le_bytes(header[root_at..root_at + 8].try_into().unwrap());
            return rel.checked_add(base as u64);
        }
    }
    None
}

/// The NCAs of a `.xci`: `secure` for a game, `update` for its update — both a PFS0.
pub fn secure_partition_name() -> &'static str {
    "secure"
}

impl Pfs0 {
    /// Reads the PFS0 inside a partition of an already-parsed container.  Kept here so the two
    /// tables (HFS0 then PFS0) read in one place.
    pub fn inside(header: &[u8], file_len: u64) -> Result<Pfs0, Error> {
        Pfs0::parse(header, file_len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(parts: &[(&str, &[u8])]) -> Vec<u8> {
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
            out.extend_from_slice(&[0u8; 0x20]);
            out.extend_from_slice(&[0u8; 0x08]); // entry is 0x40 bytes
            data_offset += body.len() as u64;
            name_offset += name.len() as u32 + 1;
        }
        out.extend_from_slice(&names);
        for (_, body) in parts {
            out.extend_from_slice(body);
        }
        out
    }

    #[test]
    fn reads_the_partition_chain() {
        let image = build(&[("update", &[1, 2]), ("secure", &[3, 4, 5])]);
        let hfs = Hfs0::parse(&image, image.len() as u64, 0).unwrap();
        assert_eq!(hfs.partitions.len(), 2);
        let secure = hfs.find("secure").unwrap();
        assert_eq!(secure.size, 3);
        assert_eq!(
            &image[secure.offset as usize..(secure.offset + secure.size) as usize],
            &[3, 4, 5]
        );
    }

    #[test]
    fn an_xci_header_only_counts_when_it_is_one() {
        let mut head = vec![0u8; 0x200];
        head[0x100..0x104].copy_from_slice(b"HEAD");
        head[0x130..0x138].copy_from_slice(&0x10000u64.to_le_bytes());
        assert_eq!(xci_root_offset(&head), Some(0x10000));
        head[0x100] = b'X';
        assert_eq!(xci_root_offset(&head), None);

        // C2-C-2.41: XCI with a 0x1000-byte key area (HEAD at 0x1100, root offset at 0x1130)
        let mut key_area = vec![0u8; 0x1200];
        key_area[0x1100..0x1104].copy_from_slice(b"HEAD");
        key_area[0x1130..0x1138].copy_from_slice(&0x10000u64.to_le_bytes());
        assert_eq!(xci_root_offset(&key_area), Some(0x11000));
    }

    /// A partition whose offset or size wraps past 2^64 is refused in every build (a release build accepted a partition of 2^64 - 1 bytes), and so is a table
    /// whose own offset leaves no room for its data.
    #[test]
    fn a_partition_that_wraps_past_u64_is_refused() {
        let image = build(&[("secure", &[1, 2, 3])]);
        let at = HEADER; // the first entry: data offset, then data size
        for (offset, size) in [
            (0u64, u64::MAX),
            (u64::MAX - 0x10, 4),
            (u64::MAX, 0),
            (1, u64::MAX - 0x10),
        ] {
            let mut t = image.clone();
            t[at..at + 8].copy_from_slice(&offset.to_le_bytes());
            t[at + 8..at + 16].copy_from_slice(&size.to_le_bytes());
            let r = Hfs0::parse(&t, t.len() as u64, 0);
            assert!(
                matches!(r, Err(Error::DataOutOfBounds { .. })),
                "offset {offset:#x} size {size:#x}: {:?}",
                r.map(|h| h.partitions)
            );
        }
        assert!(matches!(
            Hfs0::parse(&image, u64::MAX, u64::MAX - 4),
            Err(Error::DataOutOfBounds { .. })
        ));
    }

    #[test]
    fn a_partition_past_the_container_is_refused() {
        let image = build(&[("secure", &[1, 2, 3])]);
        assert!(Hfs0::parse(&image, 14, 0).is_err());
    }
}
