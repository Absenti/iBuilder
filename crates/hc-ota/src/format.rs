//! `IBOTA001`: le conteneur binaire d'un pack de profils. Tout est en little-endian.
//!
//! ```text
//! 0x00   8   magie "IBOTA001"
//! 0x08   4   version de format = 1
//! 0x0C   4   flags = 0
//! 0x10   8   total_size (longueur du fichier)
//! 0x18   4   manifest_len
//! 0x1C   4   manifest_crc32
//! 0x20   4   profile_count
//! 0x24   4   index_len
//! 0x28   4   header_crc32 (CRC32 des 40 premiers octets)
//! 0x2C   4   reserved = 0
//! 0x30  64   signature Ed25519 (domaine || manifeste), détachée du manifeste
//! 0x70  ...  manifeste JSON
//!       ...  index: profile_count × { u16 path_len, chemin UTF-8,
//!                                     u64 offset absolu, u64 size,
//!                                     u8[32] sha256, u32 crc32, u32 reserved }
//!       ...  données des blobs, contiguës, dans l'ordre de l'index
//! ```
//!
//! Le manifeste porte les empreintes qui font foi; l'index les **répète** et `verify` exige
//! l'égalité des deux, plus la contiguïté exacte des blobs (aucun trou, aucun octet après le
//! dernier blob). Un pack dont l'index et le manifeste divergent est refusé même si la
//! signature est valide — c'est le cas d'un assembleur bricolé ou d'un octet changé dans
//! l'index.
//!
//! Ordre de [`verify_bytes`], qui est la seule porte d'entrée d'un pack non fiable:
//! structure → CRC d'en-tête → CRC du manifeste → **signature** → désérialisation → règles du
//! manifeste → cohérence index/manifeste → SHA-256 et CRC de chaque blob. Le JSON n'est donc
//! jamais interprété avant d'être authentifié.

use std::path::Path;

use crate::error::{Error, Result};
use crate::hex::hex_lower;
use crate::manifest::{MAX_PROFILE_BYTES, MAX_PROFILES, Manifest, PROFILE_FILE, sha256};
use crate::sign::{SIG_DOMAIN, verify_signature};

/// La magie du format.
pub const MAGIC: [u8; 8] = *b"IBOTA001";
/// La version de format que ce build écrit et lit.
pub const VERSION: u32 = 1;
/// Taille de l'en-tête fixe (manifeste à l'offset 112).
pub const HEADER: usize = 112;
/// Limite du manifeste JSON.
pub const MAX_MANIFEST: u32 = 16 << 20;
/// Limite volontaire du fichier (les profils sont du texte ; 64 Mio protège contre l'OOM avant vérification de signature).
pub const MAX_BYTES: u64 = 64 << 20;

const FLAGS_OFF: usize = 12;
const TOTAL_OFF: usize = 16;
const MANIFEST_LEN_OFF: usize = 24;
const MANIFEST_CRC_OFF: usize = 28;
const COUNT_OFF: usize = 32;
const INDEX_LEN_OFF: usize = 36;
const HEADER_CRC_OFF: usize = 40;
const RESERVED_OFF: usize = 44;
const SIG_OFF: usize = 48;
const SIG_LEN: usize = 64;
/// `path_len` (2) + offset (8) + size (8) + sha256 (32) + crc32 (4) + réservé (4).
const ENTRY_TAIL: usize = 56;

fn u16_at(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn u64_at(b: &[u8], off: usize) -> u64 {
    let mut v = [0u8; 8];
    v.copy_from_slice(&b[off..off + 8]);
    u64::from_le_bytes(v)
}

fn put_u32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

fn put_u64(b: &mut [u8], off: usize, v: u64) {
    b[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

/// Les champs d'en-tête vérifiés.
#[derive(Debug)]
pub struct Header {
    pub total: u64,
    pub manifest_len: u32,
    pub manifest_crc: u32,
    pub count: u32,
    pub index_len: u32,
}

/// Valide l'en-tête seul (magie, version, CRC, tailles). Utilisé par `verify` et par l'outil qui
/// affiche la signature détachée d'un pack.
pub fn read_header(bytes: &[u8]) -> Result<Header> {
    if bytes.len() < HEADER {
        return Err(Error::Truncated {
            what: "pack: en-tête".to_string(),
            need: HEADER as u64,
            have: bytes.len() as u64,
        });
    }
    let mut magic = [0u8; 8];
    magic.copy_from_slice(&bytes[..8]);
    if magic != MAGIC {
        return Err(Error::Magic { found: magic });
    }
    let version = u32_at(bytes, 8);
    if version != VERSION {
        return Err(Error::Version {
            what: "pack".to_string(),
            version,
            supported: VERSION,
        });
    }
    if u32_at(bytes, FLAGS_OFF) != 0 {
        return Err(Error::bad("pack: flags inconnus (champ doit être nul)"));
    }
    let stored = u32_at(bytes, HEADER_CRC_OFF);
    let computed = hc_core::crc32(&bytes[..HEADER_CRC_OFF]);
    if stored != computed {
        return Err(Error::Checksum {
            what: "pack: en-tête".to_string(),
            expected: computed,
            stored,
        });
    }
    if u32_at(bytes, RESERVED_OFF) != 0 {
        return Err(Error::bad("pack: champ réservé de l'en-tête non nul"));
    }
    let total = u64_at(bytes, TOTAL_OFF);
    if total > bytes.len() as u64 {
        return Err(Error::Truncated {
            what: "pack: taille annoncée".to_string(),
            need: total,
            have: bytes.len() as u64,
        });
    }
    if total < bytes.len() as u64 {
        return Err(Error::bad(format!(
            "pack: {} octets après la fin annoncée ({total})",
            bytes.len() as u64 - total
        )));
    }
    if total > MAX_BYTES {
        return Err(Error::TooLarge { bytes: total });
    }
    let manifest_len = u32_at(bytes, MANIFEST_LEN_OFF);
    if manifest_len == 0 || manifest_len > MAX_MANIFEST {
        return Err(Error::bad(format!(
            "pack: manifest_len {manifest_len} hors de 1..={MAX_MANIFEST}"
        )));
    }
    let count = u32_at(bytes, COUNT_OFF);
    if count as usize > MAX_PROFILES {
        return Err(Error::bad(format!(
            "pack: {count} profils, refusé (max {MAX_PROFILES})"
        )));
    }
    let index_len = u32_at(bytes, INDEX_LEN_OFF);
    let structural = HEADER as u64 + manifest_len as u64 + index_len as u64;
    if structural > total {
        return Err(Error::Truncated {
            what: "pack: en-tête + manifeste + index".to_string(),
            need: structural,
            have: total,
        });
    }
    Ok(Header {
        total,
        manifest_len,
        manifest_crc: u32_at(bytes, MANIFEST_CRC_OFF),
        count,
        index_len,
    })
}

/// La signature détachée telle que stockée à l'offset 0x30 (64 octets, zéros = absente).
pub fn embedded_signature(bytes: &[u8]) -> Result<[u8; 64]> {
    read_header(bytes)?;
    let mut sig = [0u8; 64];
    sig.copy_from_slice(&bytes[SIG_OFF..SIG_OFF + SIG_LEN]);
    if sig.iter().all(|&b| b == 0) {
        return Err(Error::sig("absente du pack (64 zéros)"));
    }
    Ok(sig)
}

/// Les octets du manifeste, après contrôle du CRC. Ne vérifie **pas** la signature: réservé au
/// diagnostic, [`verify_bytes`] est la vérification complète.
pub fn manifest_slice(bytes: &[u8]) -> Result<&[u8]> {
    let h = read_header(bytes)?;
    let start = HEADER;
    let end = start + h.manifest_len as usize;
    let manifest = &bytes[start..end];
    let computed = hc_core::crc32(manifest);
    if computed != h.manifest_crc {
        return Err(Error::Checksum {
            what: "pack: manifeste".to_string(),
            expected: computed,
            stored: h.manifest_crc,
        });
    }
    Ok(manifest)
}

/// Construit les octets d'un pack. `manifest` doit déjà être signé (`sig` porte sur ses octets
/// sérialisés), mais cette fonction **ne valide ni les chemins ni le manifeste**: c'est un
/// assembleur de bas niveau, [`verify_bytes`] est la porte d'entrée. Elle exige en revanche que
/// chaque blob corresponde au SHA-256 du manifeste et prend la taille réelle du blob pour
/// l'index, jamais une taille affirmée.
pub fn assemble(manifest: &Manifest, blobs: &[Vec<u8>], sig: &[u8; 64]) -> Result<Vec<u8>> {
    if manifest.profiles.len() != blobs.len() {
        return Err(Error::bad(format!(
            "assemblage: {} profils mais {} blobs",
            manifest.profiles.len(),
            blobs.len()
        )));
    }
    for (entry, blob) in manifest.profiles.iter().zip(blobs) {
        if blob.len() as u64 > MAX_PROFILE_BYTES {
            return Err(Error::TooLarge {
                bytes: blob.len() as u64,
            });
        }
        let digest = sha256(blob);
        if hex_lower(&digest) != entry.sha256 {
            return Err(Error::Hash {
                path: entry.path.clone(),
                expected: entry.sha256.clone(),
                found: hex_lower(&digest),
            });
        }
    }
    let manifest_bytes = manifest.to_json()?;
    if manifest_bytes.len() > MAX_MANIFEST as usize {
        return Err(Error::bad(format!(
            "assemblage: manifeste de {} octets (> {MAX_MANIFEST})",
            manifest_bytes.len()
        )));
    }
    let index_len: usize = manifest.profiles.iter().try_fold(0usize, |acc, p| {
        (p.path.len() <= u16::MAX as usize)
            .then(|| acc + 2 + p.path.len() + ENTRY_TAIL)
            .ok_or_else(|| Error::UnsafePath(p.path.clone()))
    })?;
    let data_start = HEADER + manifest_bytes.len() + index_len;
    let data_len: u64 = blobs.iter().map(|b| b.len() as u64).sum();
    let total = data_start as u64 + data_len;
    if total > MAX_BYTES {
        return Err(Error::TooLarge { bytes: total });
    }

    let mut out = vec![0u8; data_start];
    out[..8].copy_from_slice(&MAGIC);
    put_u32(&mut out, 8, VERSION);
    put_u32(&mut out, FLAGS_OFF, 0);
    put_u64(&mut out, TOTAL_OFF, total);
    put_u32(&mut out, MANIFEST_LEN_OFF, manifest_bytes.len() as u32);
    put_u32(&mut out, MANIFEST_CRC_OFF, hc_core::crc32(&manifest_bytes));
    put_u32(&mut out, COUNT_OFF, blobs.len() as u32);
    put_u32(&mut out, INDEX_LEN_OFF, index_len as u32);
    out[SIG_OFF..SIG_OFF + SIG_LEN].copy_from_slice(sig);
    out[HEADER..HEADER + manifest_bytes.len()].copy_from_slice(&manifest_bytes);
    let header_crc = hc_core::crc32(&out[..HEADER_CRC_OFF]);
    put_u32(&mut out, HEADER_CRC_OFF, header_crc);

    let mut at = HEADER + manifest_bytes.len();
    let mut pos = data_start as u64;
    for (entry, blob) in manifest.profiles.iter().zip(blobs) {
        out[at..at + 2].copy_from_slice(&(entry.path.len() as u16).to_le_bytes());
        at += 2;
        out[at..at + entry.path.len()].copy_from_slice(entry.path.as_bytes());
        at += entry.path.len();
        put_u64(&mut out, at, pos);
        put_u64(&mut out, at + 8, blob.len() as u64);
        out[at + 16..at + 48].copy_from_slice(&sha256(blob));
        put_u32(&mut out, at + 48, hc_core::crc32(blob));
        at += ENTRY_TAIL;
        pos += blob.len() as u64;
    }
    debug_assert_eq!(at, data_start);

    for blob in blobs {
        out.extend_from_slice(blob);
    }
    debug_assert_eq!(out.len() as u64, total);
    Ok(out)
}

/// Une entrée d'index, avant confrontation au manifeste.
struct IndexEntry<'a> {
    path: &'a str,
    offset: u64,
    size: u64,
    sha256: [u8; 32],
    crc: u32,
}

fn parse_index(bytes: &[u8], count: u32) -> Result<Vec<IndexEntry<'_>>> {
    let mut out = Vec::with_capacity(count as usize);
    let mut at = 0usize;
    for i in 0..count as usize {
        if at + 2 + ENTRY_TAIL > bytes.len() {
            return Err(Error::Truncated {
                what: format!("pack: index (entrée #{i})"),
                need: (at + 2 + ENTRY_TAIL) as u64,
                have: bytes.len() as u64,
            });
        }
        let name_len = u16_at(bytes, at) as usize;
        at += 2;
        if name_len == 0 || at + name_len + ENTRY_TAIL > bytes.len() {
            return Err(Error::Truncated {
                what: format!("pack: index (nom de l'entrée #{i})"),
                need: (at + name_len + ENTRY_TAIL) as u64,
                have: bytes.len() as u64,
            });
        }
        let path = std::str::from_utf8(&bytes[at..at + name_len])
            .map_err(|_| Error::bad(format!("pack: chemin de l'entrée #{i} non UTF-8")))?;
        at += name_len;
        let offset = u64_at(bytes, at);
        let size = u64_at(bytes, at + 8);
        let mut sha = [0u8; 32];
        sha.copy_from_slice(&bytes[at + 16..at + 48]);
        let crc = u32_at(bytes, at + 48);
        if u32_at(bytes, at + 52) != 0 {
            return Err(Error::bad(format!(
                "pack: entrée #{i} ({path:?}) champ réservé non nul"
            )));
        }
        at += ENTRY_TAIL;
        out.push(IndexEntry {
            path,
            offset,
            size,
            sha256: sha,
            crc,
        });
    }
    if at != bytes.len() {
        return Err(Error::bad(format!(
            "pack: index de {} octets, {at} consommés",
            bytes.len()
        )));
    }
    Ok(out)
}

/// Vérifie un pack en mémoire et rend le manifeste avec les octets de chaque profil.
pub fn verify_bytes(bytes: &[u8], pubkey: &[u8; 32]) -> Result<Manifest> {
    let header = read_header(bytes)?;
    let sig = embedded_signature(bytes)?;
    let manifest_bytes = manifest_slice(bytes)?;

    // La signature d'abord: le JSON n'est désérialisé qu'une fois authentifié.
    verify_signature(pubkey, manifest_bytes, &sig)?;

    let mut manifest = Manifest::from_json(manifest_bytes)?;
    if header.count as usize != manifest.profiles.len() {
        return Err(Error::ManifestMismatch(format!(
            "en-tête annonce {} profils, manifeste {}",
            header.count,
            manifest.profiles.len()
        )));
    }
    let index_start = HEADER + header.manifest_len as usize;
    let index_end = index_start + header.index_len as usize;
    let entries = parse_index(&bytes[index_start..index_end], header.count)?;
    let data_start = index_end as u64;
    let mut pos = data_start;
    for (i, (entry, indexed)) in manifest.profiles.iter_mut().zip(&entries).enumerate() {
        if entry.path != indexed.path {
            return Err(Error::ManifestMismatch(format!(
                "profil #{i}: index {:?}, manifeste {:?}",
                indexed.path, entry.path
            )));
        }
        if entry.size != indexed.size {
            return Err(Error::ManifestMismatch(format!(
                "profil {:?}: index {} octets, manifeste {}",
                entry.path, indexed.size, entry.size
            )));
        }
        if crate::hex::unhex32(&entry.sha256) != Some(indexed.sha256) {
            return Err(Error::ManifestMismatch(format!(
                "profil {:?}: SHA-256 de l'index différent du manifeste",
                entry.path
            )));
        }
        if indexed.offset != pos {
            return Err(Error::ManifestMismatch(format!(
                "profil {:?}: offset {:#x}, attendu {pos:#x} (blobs contigus)",
                entry.path, indexed.offset
            )));
        }
        if indexed.size == 0 || indexed.size > MAX_PROFILE_BYTES {
            return Err(Error::bad(format!(
                "profil {:?}: taille d'index {} hors de 1..={MAX_PROFILE_BYTES}",
                entry.path, indexed.size
            )));
        }
        let end = indexed
            .offset
            .checked_add(indexed.size)
            .filter(|end| *end <= header.total)
            .ok_or_else(|| {
                Error::bad(format!(
                    "profil {:?}: hors du fichier (offset {:#x}, taille {})",
                    entry.path, indexed.offset, indexed.size
                ))
            })?;
        let blob = &bytes[indexed.offset as usize..end as usize];
        let digest = sha256(blob);
        if digest != indexed.sha256 {
            return Err(Error::Hash {
                path: entry.path.clone(),
                expected: hex_lower(&indexed.sha256),
                found: hex_lower(&digest),
            });
        }
        let crc = hc_core::crc32(blob);
        if crc != indexed.crc {
            return Err(Error::Checksum {
                what: format!("pack: blob {:?}", entry.path),
                expected: crc,
                stored: indexed.crc,
            });
        }
        entry.bytes = blob.to_vec();
        pos = end;
    }
    if pos != header.total {
        return Err(Error::bad(format!(
            "pack: {} octets entre le dernier blob et la fin annoncée",
            header.total - pos
        )));
    }
    // Les tailles affirmées viennent d'être comparées aux octets réellement lus.
    manifest.check_loaded_bytes()?;
    Ok(manifest)
}

/// Vérifie un pack sur disque. La lecture est complète en mémoire: il n'y a pas de fenêtre
/// entre la vérification et l'installation des mêmes octets.
pub fn verify(pack: &Path, pubkey: &[u8; 32]) -> Result<Manifest> {
    let meta = std::fs::metadata(pack)
        .map_err(|e| Error::io(format!("métadonnées de {}", pack.display()), e))?;
    if meta.len() > MAX_BYTES {
        return Err(Error::TooLarge { bytes: meta.len() });
    }
    let bytes =
        std::fs::read(pack).map_err(|e| Error::io(format!("lecture de {}", pack.display()), e))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(Error::TooLarge {
            bytes: bytes.len() as u64,
        });
    }
    verify_bytes(&bytes, pubkey)
}

/// Le chemin validé d'un profil, pour l'installation (`<TitleID>/game.tsv`).
pub(crate) fn install_relative_path(entry_path: &str) -> Result<std::path::PathBuf> {
    let mut parts = entry_path.split('/');
    let (Some(id), Some(file), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(Error::UnsafePath(entry_path.to_string()));
    };
    if file != PROFILE_FILE || !crate::manifest::is_title_id(id) {
        return Err(Error::UnsafePath(entry_path.to_string()));
    }
    Ok(std::path::Path::new(id).join(PROFILE_FILE))
}

/// Le domaine signé, exposé pour les tests et l'outil de vérification.
pub fn signed_payload(manifest_bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(SIG_DOMAIN.len() + manifest_bytes.len());
    out.extend_from_slice(SIG_DOMAIN);
    out.extend_from_slice(manifest_bytes);
    out
}
