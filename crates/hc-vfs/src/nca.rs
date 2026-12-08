//! The NCA header: what a `.nsp` entry really is, and the only part readable without a ticket.
//!
//! The 0xC00-byte header is AES-128-XTS encrypted with `header_key`, sector by sector.  Everything
//! here was checked against a real `.nsp`: the sector index is big-endian (with little-endian, the
//! block decrypts to noise), and the fields at 0x200 land where the format documents them — magic,
//! content type, key generation, `kaek` index, size, title id, and the game's title id matching the
//! one in the file name.
//!
//! Not in this file: the ticket (`titlekek`), the key area, section keys, and the RomFS inside.  That
//! is the next layer, and it needs a `.tik` to decrypt the key area.

use std::fmt;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use crate::xts::Xts;

pub const HEADER_LEN: usize = 0xC00;
pub const HEADER_KEY: &str = "header_key";

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    BadMagic([u8; 4]),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "NCA: {e}"),
            Error::BadMagic(m) => write!(f, "NCA: magie {:?}", String::from_utf8_lossy(m)),
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Content {
    Program,
    Meta,
    Control,
    Manual,
    Data,
    PublicData,
    Other(u8),
}

impl Content {
    pub fn from_byte(b: u8) -> Content {
        match b {
            0 => Content::Program,
            1 => Content::Meta,
            2 => Content::Control,
            3 => Content::Manual,
            4 => Content::Data,
            5 => Content::PublicData,
            other => Content::Other(other),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Content::Program => "programme",
            Content::Meta => "meta",
            Content::Control => "control",
            Content::Manual => "manuel",
            Content::Data => "données",
            Content::PublicData => "données publiques",
            Content::Other(_) => "inconnu",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Header {
    pub content: Content,
    /// Key generation (`crypto type`): selects `key_area_key_application_XX`.
    pub generation: u8,
    pub kaek_index: u8,
    pub size: u64,
    pub title_id: u64,
    pub context_id: u64,
    /// The 0xC00 decrypted bytes, kept: the section table lives in there.
    pub raw: Vec<u8>,
}

impl Header {
    /// Reads and decrypts one NCA header at `offset` in `file`.
    pub fn read(file: &mut File, offset: u64, header_key: &[u8; 32]) -> Result<Header, Error> {
        file.seek(SeekFrom::Start(offset))?;
        let mut raw = vec![0u8; HEADER_LEN];
        file.read_exact(&mut raw)?;
        Xts::new(header_key).decrypt(0, &mut raw);
        Header::from_raw(raw)
    }

    /// The same read, positioned: no seek state, so a caller can hold one `&File` and read several
    /// NCAs' headers without coordinating offsets.  A header is always sector 0 of its own NCA.
    pub fn read_at(file: &File, offset: u64, header_key: &[u8; 32]) -> Result<Header, Error> {
        use std::os::unix::fs::FileExt;
        let mut raw = vec![0u8; HEADER_LEN];
        file.read_exact_at(&mut raw, offset)?;
        Xts::new(header_key).decrypt(0, &mut raw);
        Header::from_raw(raw)
    }

    fn from_raw(raw: Vec<u8>) -> Result<Header, Error> {
        let magic: [u8; 4] = raw[0x200..0x204].try_into().unwrap();
        if &magic != b"NCA3" && &magic != b"NCA2" && &magic != b"NCA0" {
            return Err(Error::BadMagic(magic));
        }
        Ok(Header {
            content: Content::from_byte(raw[0x205]),
            generation: raw[0x206],
            kaek_index: raw[0x207],
            size: u64::from_le_bytes(raw[0x208..0x210].try_into().unwrap()),
            title_id: u64::from_le_bytes(raw[0x210..0x218].try_into().unwrap()),
            context_id: u64::from_le_bytes(raw[0x218..0x220].try_into().unwrap()),
            raw,
        })
    }

    pub fn magic(&self) -> &[u8] {
        &self.raw[0x200..0x204]
    }

    pub fn has_rights_id(&self) -> bool {
        self.raw[0x230..0x240].iter().any(|b| *b != 0)
    }

    /// The 16-byte rights id (`0x230`): the name of the ticket (`<32 hex>.tik`) that holds this NCA's title key.  All zero for an NCA whose key area is its own.
    pub fn rights_id(&self) -> [u8; 16] {
        self.raw[0x230..0x240].try_into().expect("16 bytes")
    }

    /// `max(KeyGenerationOld @0x206, KeyGeneration @0x220)`, as LibHac's `GetProperKeyGeneration`.
    pub fn proper_generation(&self) -> u8 {
        self.raw[0x206].max(self.raw[0x220])
    }

    /// The master key revision: the generation for 0, `generation - 1` otherwise.  On the measured
    /// `.nsp` that is 0x16 -> 0x15, exactly the `key_area_key_application_15` of `prod.keys`.
    pub fn master_revision(&self) -> u8 {
        let generation = self.proper_generation();
        if generation == 0 { 0 } else { generation - 1 }
    }

    pub fn kaek_index(&self) -> u8 {
        self.raw[0x207]
    }

    /// The 16 encrypted bytes of one key-area slot (0x300 + 16 * index).
    pub fn encrypted_key(&self, index: usize) -> Option<[u8; 16]> {
        if index >= 4 {
            return None;
        }
        let at = 0x300 + 16 * index;
        self.raw.get(at..at + 16)?.try_into().ok()
    }

    /// The content key of a section: its key-area slot, AES-128-ECB-decrypted with the KAEK of this
    /// NCA's revision.  Slots follow LibHac's `NcaKeyType`: 0/1 = XTS pair, **2 = AES-CTR**, 3 =
    /// AES-CTR-Ex — using slot 0 instead of slot 2 was the bug behind every earlier failure.
    /// A ticket-based NCA (`HasRightsId`) uses its title key; that path returns `None` here.
    pub fn content_key(&self, keys: &hc_keys::Keys, slot: usize) -> Option<[u8; 16]> {
        if self.has_rights_id() {
            return None;
        }
        let kaek = keys.key_area_key_application(self.master_revision()).ok()?;
        let mut block = self.encrypted_key(slot)?;
        ibuilder_shadersplit::aes::Aes128::new(&kaek).decrypt_block(&mut block);
        Some(block)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_types_are_named() {
        assert_eq!(Content::from_byte(0), Content::Program);
        assert_eq!(Content::from_byte(2).label(), "control");
        assert_eq!(Content::from_byte(9), Content::Other(9));
    }

    /// A header is only accepted once the magic lands where the format says it is: this is the check
    /// that caught the sector-index endianness on a real file.
    #[test]
    fn a_wrong_key_is_refused() {
        let mut raw = vec![0u8; HEADER_LEN];
        raw[0x200..0x204].copy_from_slice(b"NCA3");
        let mut tmp = std::env::temp_dir();
        tmp.push(format!("hc-vfs-nca-{}.bin", std::process::id()));
        std::fs::write(&tmp, &raw).unwrap();
        let mut f = File::open(&tmp).unwrap();
        let err = Header::read(&mut f, 0, &[0x55; 32]).unwrap_err();
        assert!(matches!(err, Error::BadMagic(_)), "{err}");
        std::fs::remove_file(&tmp).ok();
    }
}

/// The section table as the format documents it, checked against a real `.nsp`:
///
/// * `0x240`: four `FsEntry` of `{ start_block u32, end_block u32, reserved u64 }`, in 0x200-byte
///   blocks — on the measured programme NCA, section 1 spans blocks 0xe0..0x278e40 and holds the
///   **RomFS**, section 0 spans 0x278e40..0x2a1500 and holds a **PartitionFS**;
/// * `0x400 + i*0x200`: the section's `FsHeader`, whose byte 0x2 is the filesystem type
///   (0 = RomFS, 1 = PartitionFS) and byte 0x4 the encryption (1 = none, 2 = AES-XTS, 3 = AES-CTR).
///
/// What is *not* solved: the key.  A ticket-based NCA has no key area, so the section key should be
/// the ticket's title key (`.tik`, decrypted with `titlekek_XX`); every combination tried so far
/// (32 titlekeks × 4 offsets in the ticket) gives noise where the RomFS should start with `IVFC`.
/// The offsets above are measured; the key is the open question, and it is written here rather than
/// guessed at in code.
pub const FS_ENTRY_AT: usize = 0x240;
pub const FS_HEADER_AT: usize = 0x400;
pub const FS_HEADER_STRIDE: usize = 0x200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Section {
    pub index: usize,
    pub start_block: u32,
    pub end_block: u32,
    pub fs_type: u8,
    pub encryption: u8,
}

/// `FsHeader + 0x4`, named.  Values from switchbrew's NCA page and LibHac's `NcaEncryptionType`:
///
/// ```text
/// 0 Auto   1 None   2 AesXts   3 AesCtr   4 AesCtrEx
/// 5 AesCtrSkipLayerHash   6 AesCtrExSkipLayerHash        [14.0.0+]
/// ```
///
/// The two `SkipLayerHash` kinds (firmware 14.0.0+) leave the hash layers unencrypted and only the
/// data encrypted, which changes which bytes the counter applies to.  This crate has never read
/// one (none in the corpus), so every reader refuses them by name —
/// [`crate::extract::Error::UnsupportedSkipLayerHash`] — instead of decrypting them as plain
/// CTR/CTR-Ex and serving noise for the hash layers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncryptionType {
    Auto,
    None,
    AesXts,
    AesCtr,
    AesCtrEx,
    AesCtrSkipLayerHash,
    AesCtrExSkipLayerHash,
    Unknown(u8),
}

impl EncryptionType {
    pub const AES_CTR_SKIP_LAYER_HASH: u8 = 5;
    pub const AES_CTR_EX_SKIP_LAYER_HASH: u8 = 6;

    pub fn from_byte(b: u8) -> EncryptionType {
        match b {
            0 => EncryptionType::Auto,
            1 => EncryptionType::None,
            2 => EncryptionType::AesXts,
            3 => EncryptionType::AesCtr,
            4 => EncryptionType::AesCtrEx,
            5 => EncryptionType::AesCtrSkipLayerHash,
            6 => EncryptionType::AesCtrExSkipLayerHash,
            other => EncryptionType::Unknown(other),
        }
    }

    pub fn byte(self) -> u8 {
        match self {
            EncryptionType::Auto => 0,
            EncryptionType::None => 1,
            EncryptionType::AesXts => 2,
            EncryptionType::AesCtr => 3,
            EncryptionType::AesCtrEx => 4,
            EncryptionType::AesCtrSkipLayerHash => 5,
            EncryptionType::AesCtrExSkipLayerHash => 6,
            EncryptionType::Unknown(b) => b,
        }
    }

    /// The name the format gives it.
    pub fn name(self) -> &'static str {
        match self {
            EncryptionType::Auto => "Auto",
            EncryptionType::None => "None",
            EncryptionType::AesXts => "AesXts",
            EncryptionType::AesCtr => "AesCtr",
            EncryptionType::AesCtrEx => "AesCtrEx",
            EncryptionType::AesCtrSkipLayerHash => "AesCtrSkipLayerHash",
            EncryptionType::AesCtrExSkipLayerHash => "AesCtrExSkipLayerHash",
            EncryptionType::Unknown(_) => "inconnu",
        }
    }

    /// `AesCtrSkipLayerHash` (5) or `AesCtrExSkipLayerHash` (6): refused everywhere.
    pub fn is_skip_layer_hash(self) -> bool {
        matches!(
            self,
            EncryptionType::AesCtrSkipLayerHash | EncryptionType::AesCtrExSkipLayerHash
        )
    }
}

impl fmt::Display for EncryptionType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (EncryptionType {})", self.name(), self.byte())
    }
}

impl Section {
    /// The section's `EncryptionType`, named.
    pub fn encryption_type(&self) -> EncryptionType {
        EncryptionType::from_byte(self.encryption)
    }

    pub fn is_romfs(&self) -> bool {
        self.fs_type == 0
    }

    pub fn is_partition_fs(&self) -> bool {
        self.fs_type == 1
    }

    /// The section's `UpperCounter` (fs header 0x140): the high 8 bytes of the CTR block.
    pub fn upper_counter(&self, header: &Header) -> u64 {
        let at = FS_HEADER_AT + self.index * FS_HEADER_STRIDE + 0x140;
        u64::from_le_bytes(header.raw[at..at + 8].try_into().unwrap())
    }

    /// Where the section starts, in bytes — **S**, the position the CTR counter counts from.
    ///
    /// For a section with `SparseInfo.generation == 0` this is also its physical position in the
    /// NCA.  For a **sparse** section it is not: the blocks describe the section's *virtual* extent,
    /// which may run past the end of the file (measured on Last Stop, section 0: `S = 0x154870000`
    /// for an NCA of `0xbebcc000` bytes).  The physical base of a sparse section is
    /// `SparseInfo.physical_offset` (`FsHeader + 0x168`); see `crate::sparse`.
    pub fn offset(&self) -> u64 {
        self.start_block as u64 * 0x200
    }

    /// The section's declared length: for a sparse section, its **virtual** size, not the bytes the
    /// NCA actually stores.
    pub fn size(&self) -> u64 {
        (self.end_block.saturating_sub(self.start_block)) as u64 * 0x200
    }
}

impl Header {
    /// The four section entries, as stored in the decrypted header.
    pub fn sections(&self) -> Vec<Section> {
        (0..4)
            .map(|i| {
                let e = FS_ENTRY_AT + i * 0x10;
                let h = FS_HEADER_AT + i * FS_HEADER_STRIDE;
                Section {
                    index: i,
                    start_block: u32::from_le_bytes(self.raw[e..e + 4].try_into().unwrap()),
                    end_block: u32::from_le_bytes(self.raw[e + 4..e + 8].try_into().unwrap()),
                    fs_type: self.raw[h + 2],
                    encryption: self.raw[h + 4],
                }
            })
            .collect()
    }

    /// The RomFS section, which is what a game's files live in.
    pub fn romfs_section(&self) -> Option<Section> {
        self.sections()
            .into_iter()
            .find(|s| s.is_romfs() && s.start_block != 0)
    }
}

#[cfg(test)]
mod section_tests {
    use super::*;

    fn header_with(sections: &[(u32, u32, u8, u8)]) -> Header {
        let mut raw = vec![0u8; HEADER_LEN];
        for (i, (start, end, fs_type, enc)) in sections.iter().enumerate() {
            let e = FS_ENTRY_AT + i * 0x10;
            raw[e..e + 4].copy_from_slice(&start.to_le_bytes());
            raw[e + 4..e + 8].copy_from_slice(&end.to_le_bytes());
            let h = FS_HEADER_AT + i * FS_HEADER_STRIDE;
            raw[h + 2] = *fs_type;
            raw[h + 4] = *enc;
        }
        Header {
            content: Content::Program,
            generation: 2,
            kaek_index: 0,
            size: 0,
            title_id: 0,
            context_id: 0,
            raw,
        }
    }

    /// The numbers below are the ones read from the measured programme NCA.
    #[test]
    fn finds_the_romfs_section() {
        let h = header_with(&[
            (0x278e40, 0x2a1500, 1, 3),
            (0xe0, 0x278e40, 0, 3),
            (0x20, 0xe0, 1, 1),
            (0, 0, 0, 0),
        ]);
        let romfs = h.romfs_section().expect("romfs");
        assert_eq!(romfs.index, 1);
        assert_eq!(romfs.offset(), 0xe0 * 0x200);
        assert!(romfs.is_romfs());
        assert!(!romfs.is_partition_fs());
        assert_eq!(h.sections()[2].encryption, 1);
    }

    /// The `EncryptionType` byte, named; only 5 and 6 (FW 14.0.0+) are the skip-layer-hash kinds.
    #[test]
    fn encryption_types_are_named_and_skip_layer_hash_is_flagged() {
        let h = header_with(&[(0x20, 0x40, 1, 5), (0x40, 0x60, 0, 6)]);
        assert_eq!(
            h.sections()[0].encryption_type(),
            EncryptionType::AesCtrSkipLayerHash
        );
        assert_eq!(
            h.sections()[1].encryption_type(),
            EncryptionType::AesCtrExSkipLayerHash
        );
        for b in 0..=8u8 {
            let t = EncryptionType::from_byte(b);
            assert_eq!(t.byte(), b);
            assert_eq!(t.is_skip_layer_hash(), b == 5 || b == 6, "{t}");
        }
        assert_eq!(EncryptionType::from_byte(4).name(), "AesCtrEx");
        assert_eq!(EncryptionType::from_byte(9), EncryptionType::Unknown(9));
        assert_eq!(
            EncryptionType::AesCtrExSkipLayerHash.to_string(),
            "AesCtrExSkipLayerHash (EncryptionType 6)"
        );
    }
}
