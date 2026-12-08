//! `seed.ibseed`: le conteneur binaire du « seed » de préparation — un manifeste JSON plus un ou
//! plusieurs blobs (préparation shaders, `pso_manifest`, cache de pipelines), dans un seul fichier
//! vérifiable.
//!
//! # Format (version 1, tout en little-endian)
//!
//! ```text
//! 0x00  8   magie "IBSEED01"
//! 0x08  4   version = 1
//! 0x0C  4   flags = 0
//! 0x10  8   total_size (longueur du fichier, en octets)
//! 0x18  4   manifest_len
//! 0x1C  4   manifest_crc  (CRC32 des octets du manifeste)
//! 0x20  4   blob_count
//! 0x24  4   index_len     (octets de la table d'index)
//! 0x28  4   header_crc    (CRC32 des 40 premiers octets de l'en-tête)
//! 0x2C  4   reserved = 0
//! 0x30  ... manifeste JSON
//!       ... index: blob_count * { u16 name_len, nom UTF-8, u64 offset, u64 size, u32 crc32, u32 reserved }
//!       ... données des blobs, contiguës
//! ```
//!
//! Les `offset` sont absolus dans le fichier. `verify` contrôle: magie, version, CRC d'en-tête,
//! taille réelle == `total_size`, bornes du manifeste et de l'index, noms sûrs et uniques, chaque
//! blob dans la zone de données sans recouvrement, et le CRC32 de chaque blob. `unpack` refait ces
//! contrôles **en écrivant** (le CRC est calculé sur les octets réellement écrits, pas sur ceux de
//! la passe de vérification).
//!
//! Les écritures (`.ibseed`, fichiers dépaquetés, `manifest.json`) sont atomiques.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::crc::{crc32, crc32_begin, crc32_end, crc32_update};
use crate::error::{Error, Result};
use crate::util::{temp_path, write_atomic};

/// La magie, qui porte aussi la version du format.
pub const MAGIC: [u8; 8] = *b"IBSEED01";
/// La version du format que ce build écrit et lit.
pub const VERSION: u32 = 1;
/// Taille de l'en-tête fixe.
pub const HEADER: usize = 48;
/// Limite volontaire: au-delà, un seed n'est plus un seed (et `pack` le construit en mémoire).
pub const MAX_BYTES: u64 = 4 << 30;
/// Limite du manifeste JSON.
pub const MAX_MANIFEST: u32 = 16 << 20;
/// Nom du manifeste écrit par `unpack` à côté des blobs.
pub const MANIFEST_FILE: &str = "manifest.json";

const FLAGS_OFF: usize = 12;
const TOTAL_OFF: usize = 16;
const MANIFEST_LEN_OFF: usize = 24;
const MANIFEST_CRC_OFF: usize = 28;
const COUNT_OFF: usize = 32;
const INDEX_LEN_OFF: usize = 36;
const HEADER_CRC_OFF: usize = 40;
const RESERVED_OFF: usize = 44;
/// `name_len` + les 24 octets qui suivent le nom (offset, size, crc, réservé).
const ENTRY_TAIL: usize = 24;
const CHUNK: usize = 1 << 20;

/// Un blob à empaqueter.
#[derive(Debug, Clone, PartialEq)]
pub struct Blob {
    pub name: String,
    pub data: Vec<u8>,
}

impl Blob {
    pub fn new(name: impl Into<String>, data: impl Into<Vec<u8>>) -> Self {
        Self {
            name: name.into(),
            data: data.into(),
        }
    }
}

/// Une entrée d'index, telle que `verify` la rend.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub name: String,
    pub size: u64,
    pub crc: u32,
    /// Position absolue des données dans le `.ibseed`.
    pub offset: u64,
}

/// Ce que `pack`/`verify`/`unpack` rendent: le manifeste et les entrées vérifiées.
#[derive(Debug, Clone, PartialEq)]
pub struct Seed {
    pub manifest: Value,
    pub entries: Vec<Entry>,
}

impl Seed {
    pub fn total_bytes(&self) -> u64 {
        self.entries.iter().map(|e| e.size).sum()
    }

    pub fn entry(&self, name: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.name == name)
    }
}

struct Header {
    total: u64,
    manifest_len: u32,
    manifest_crc: u32,
    count: u32,
    index_len: u32,
}

fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn u64_at(b: &[u8], off: usize) -> u64 {
    let mut v = [0u8; 8];
    v.copy_from_slice(&b[off..off + 8]);
    u64::from_le_bytes(v)
}

fn read_at(f: &mut File, off: u64, len: usize) -> Result<Vec<u8>> {
    f.seek(SeekFrom::Start(off))
        .map_err(|e| Error::io("seed: seek", e))?;
    let mut buf = vec![0u8; len];
    f.read_exact(&mut buf)
        .map_err(|e| Error::io(format!("seed: lecture de {len} octets en {off:#x}"), e))?;
    Ok(buf)
}

fn read_header(f: &mut File, file_len: u64) -> Result<Header> {
    if file_len < HEADER as u64 {
        return Err(Error::Truncated {
            what: "seed: en-tête".to_string(),
            need: HEADER as u64,
            have: file_len,
        });
    }
    let buf = read_at(f, 0, HEADER)?;
    let mut magic = [0u8; 8];
    magic.copy_from_slice(&buf[..8]);
    if magic != MAGIC {
        return Err(Error::Magic { found: magic });
    }
    let version = u32_at(&buf, 8);
    if version != VERSION {
        return Err(Error::Version {
            what: "seed".to_string(),
            version,
            supported: VERSION,
        });
    }
    let stored_crc = u32_at(&buf, HEADER_CRC_OFF);
    let computed = crc32(&buf[..HEADER_CRC_OFF]);
    if stored_crc != computed {
        return Err(Error::Checksum {
            what: "seed: en-tête".to_string(),
            expected: computed,
            stored: stored_crc,
        });
    }
    if u32_at(&buf, RESERVED_OFF) != 0 {
        return Err(Error::bad("seed: champ réservé de l'en-tête non nul"));
    }
    if u32_at(&buf, FLAGS_OFF) != 0 {
        return Err(Error::bad("seed: flags inconnus"));
    }
    let total = u64_at(&buf, TOTAL_OFF);
    if total > file_len {
        return Err(Error::Truncated {
            what: "seed: taille annoncée".to_string(),
            need: total,
            have: file_len,
        });
    }
    if total < file_len {
        return Err(Error::bad(format!(
            "seed: {} octets de trop après les données (total annoncé {total})",
            file_len - total
        )));
    }
    let manifest_len = u32_at(&buf, MANIFEST_LEN_OFF);
    if manifest_len == 0 || manifest_len > MAX_MANIFEST {
        return Err(Error::bad(format!(
            "seed: manifest_len {manifest_len} hors de 1..={MAX_MANIFEST}"
        )));
    }
    let count = u32_at(&buf, COUNT_OFF);
    if count > 4096 {
        return Err(Error::bad(format!(
            "seed: {count} blobs, refusé (max 4096)"
        )));
    }
    let index_len = u32_at(&buf, INDEX_LEN_OFF);
    let structural = HEADER as u64 + manifest_len as u64 + index_len as u64;
    if structural > total {
        return Err(Error::Truncated {
            what: "seed: en-tête + manifeste + index".to_string(),
            need: structural,
            have: total,
        });
    }
    Ok(Header {
        total,
        manifest_len,
        manifest_crc: u32_at(&buf, MANIFEST_CRC_OFF),
        count,
        index_len,
    })
}

/// `true` si `name` est un nom de fichier simple, sûr à écrire dans un dossier de destination.
fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name != "."
        && name != ".."
        && name != MANIFEST_FILE
        && !name.starts_with('.')
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
}

fn check_names(names: &[String]) -> Result<()> {
    let mut seen = HashSet::new();
    for name in names {
        if !safe_name(name) {
            return Err(Error::UnsafeName(format!("seed: nom refusé {name:?}")));
        }
        // APFS est insensible à la casse par défaut: deux noms qui ne diffèrent que par la casse
        // s'écraseraient au dépaquetage.
        if !seen.insert(name.to_lowercase()) {
            return Err(Error::DuplicateName(format!(
                "seed: nom en double {name:?}"
            )));
        }
    }
    Ok(())
}

fn build(manifest: &Value, blobs: &[Blob]) -> Result<Vec<u8>> {
    if !manifest.is_object() {
        return Err(Error::bad("seed: le manifeste doit être un objet JSON"));
    }
    let names: Vec<String> = blobs.iter().map(|b| b.name.clone()).collect();
    check_names(&names)?;
    let manifest_bytes = serde_json::to_vec(manifest).map_err(|e| Error::json("manifeste", e))?;
    if manifest_bytes.len() > MAX_MANIFEST as usize {
        return Err(Error::bad(format!(
            "seed: manifeste de {} octets (> {MAX_MANIFEST})",
            manifest_bytes.len()
        )));
    }

    let index_len = blobs
        .iter()
        .map(|b| 2 + b.name.len() + ENTRY_TAIL)
        .sum::<usize>();
    let data_start = HEADER + manifest_bytes.len() + index_len;
    let total = data_start as u64 + blobs.iter().map(|b| b.data.len() as u64).sum::<u64>();
    if total > MAX_BYTES {
        return Err(Error::TooLarge { bytes: total });
    }

    // l'en-tête et le manifeste
    let mut out = vec![0u8; data_start];
    out[..8].copy_from_slice(&MAGIC);
    out[8..12].copy_from_slice(&VERSION.to_le_bytes());
    out[TOTAL_OFF..TOTAL_OFF + 8].copy_from_slice(&total.to_le_bytes());
    out[MANIFEST_LEN_OFF..MANIFEST_LEN_OFF + 4]
        .copy_from_slice(&(manifest_bytes.len() as u32).to_le_bytes());
    out[MANIFEST_CRC_OFF..MANIFEST_CRC_OFF + 4]
        .copy_from_slice(&crc32(&manifest_bytes).to_le_bytes());
    out[COUNT_OFF..COUNT_OFF + 4].copy_from_slice(&(blobs.len() as u32).to_le_bytes());
    out[INDEX_LEN_OFF..INDEX_LEN_OFF + 4].copy_from_slice(&(index_len as u32).to_le_bytes());
    out[HEADER..HEADER + manifest_bytes.len()].copy_from_slice(&manifest_bytes);
    let header_crc = crc32(&out[..HEADER_CRC_OFF]);
    out[HEADER_CRC_OFF..HEADER_CRC_OFF + 4].copy_from_slice(&header_crc.to_le_bytes());

    // l'index, avec des offsets absolus
    let mut at = HEADER + manifest_bytes.len();
    let mut pos = data_start as u64;
    for b in blobs {
        out[at..at + 2].copy_from_slice(&(b.name.len() as u16).to_le_bytes());
        at += 2;
        out[at..at + b.name.len()].copy_from_slice(b.name.as_bytes());
        at += b.name.len();
        out[at..at + 8].copy_from_slice(&pos.to_le_bytes());
        out[at + 8..at + 16].copy_from_slice(&(b.data.len() as u64).to_le_bytes());
        out[at + 16..at + 20].copy_from_slice(&crc32(&b.data).to_le_bytes());
        at += ENTRY_TAIL;
        pos += b.data.len() as u64;
    }
    debug_assert_eq!(at, data_start);

    for b in blobs {
        out.extend_from_slice(&b.data);
    }
    debug_assert_eq!(out.len() as u64, total);
    Ok(out)
}

fn parse_index(bytes: &[u8], count: u32) -> Result<Vec<Entry>> {
    let mut entries = Vec::with_capacity(count as usize);
    let mut at = 0usize;
    for i in 0..count {
        if at + 2 + ENTRY_TAIL > bytes.len() {
            return Err(Error::Truncated {
                what: "seed: index".to_string(),
                need: at as u64 + 2 + ENTRY_TAIL as u64,
                have: bytes.len() as u64,
            });
        }
        let name_len = u16::from_le_bytes([bytes[at], bytes[at + 1]]) as usize;
        at += 2;
        if at + name_len + ENTRY_TAIL > bytes.len() {
            return Err(Error::Truncated {
                what: "seed: index".to_string(),
                need: at as u64 + name_len as u64 + ENTRY_TAIL as u64,
                have: bytes.len() as u64,
            });
        }
        let name = std::str::from_utf8(&bytes[at..at + name_len])
            .map_err(|_| Error::bad(format!("seed: nom de blob #{i} non UTF-8")))?
            .to_string();
        at += name_len;
        let offset = u64_at(bytes, at);
        let size = u64_at(bytes, at + 8);
        let crc = u32_at(bytes, at + 16);
        if u32_at(bytes, at + 20) != 0 {
            return Err(Error::bad(format!(
                "seed: entrée {name:?} réservée non nulle"
            )));
        }
        at += ENTRY_TAIL;
        entries.push(Entry {
            name,
            size,
            crc,
            offset,
        });
    }
    if at != bytes.len() {
        return Err(Error::bad(format!(
            "seed: index de {} octets, {at} consommés",
            bytes.len()
        )));
    }
    Ok(entries)
}

/// Lit, vérifie et rend le seed; l'erreur dit précisément quelle vérification a échoué.
pub fn verify(path: &Path) -> Result<Seed> {
    open_verified(path).map(|(_, seed)| seed)
}

fn open_verified(path: &Path) -> Result<(File, Seed)> {
    let mut f =
        File::open(path).map_err(|e| Error::io(format!("ouverture de {}", path.display()), e))?;
    let file_len = f
        .metadata()
        .map_err(|e| Error::io("seed: metadata", e))?
        .len();
    let h = read_header(&mut f, file_len)?;

    let manifest_bytes = read_at(&mut f, HEADER as u64, h.manifest_len as usize)?;
    let computed = crc32(&manifest_bytes);
    if computed != h.manifest_crc {
        return Err(Error::Checksum {
            what: "seed: manifeste".to_string(),
            expected: computed,
            stored: h.manifest_crc,
        });
    }
    let manifest: Value =
        serde_json::from_slice(&manifest_bytes).map_err(|e| Error::json("seed: manifeste", e))?;
    if !manifest.is_object() {
        return Err(Error::bad("seed: le manifeste n'est pas un objet JSON"));
    }

    let index_off = HEADER as u64 + h.manifest_len as u64;
    let index_bytes = read_at(&mut f, index_off, h.index_len as usize)?;
    let entries = parse_index(&index_bytes, h.count)?;
    let names: Vec<String> = entries.iter().map(|e| e.name.clone()).collect();
    check_names(&names)?;

    let data_start = index_off + h.index_len as u64;
    let mut spans: Vec<(u64, u64)> = entries.iter().map(|e| (e.offset, e.size)).collect();
    for (name, &(offset, size)) in names.iter().zip(&spans) {
        if offset < data_start || offset.checked_add(size).is_none_or(|end| end > h.total) {
            return Err(Error::bad(format!(
                "seed: {name:?} hors de la zone de données (offset {offset:#x}, taille {size}, total {:#x})",
                h.total
            )));
        }
    }
    spans.sort_unstable();
    for pair in spans.windows(2) {
        if pair[0].0 + pair[0].1 > pair[1].0 {
            return Err(Error::bad("seed: blobs qui se recouvrent"));
        }
    }
    for e in &entries {
        let crc = blob_crc(&mut f, e)?;
        if crc != e.crc {
            return Err(Error::Checksum {
                what: format!("seed: blob {:?}", e.name),
                expected: crc,
                stored: e.crc,
            });
        }
    }
    Ok((f, Seed { manifest, entries }))
}

fn blob_crc(f: &mut File, e: &Entry) -> Result<u32> {
    f.seek(SeekFrom::Start(e.offset))
        .map_err(|e| Error::io("seed: seek du blob", e))?;
    let mut crc = crc32_begin();
    let mut left = e.size;
    let mut buf = vec![0u8; CHUNK.min(e.size.max(1) as usize)];
    while left > 0 {
        let want = CHUNK.min(left as usize);
        let n = f
            .read(&mut buf[..want])
            .map_err(|err| Error::io(format!("seed: lecture du blob {:?}", e.name), err))?;
        if n == 0 {
            return Err(Error::Truncated {
                what: "seed: blob".to_string(),
                need: e.size,
                have: e.size - left,
            });
        }
        crc = crc32_update(crc, &buf[..n]);
        left -= n as u64;
    }
    Ok(crc32_end(crc))
}

/// Empaquette `manifest` + `blobs` dans `out` (atomique) et rend le seed vérifié.
pub fn pack_with_manifest(manifest: &Value, blobs: &[Blob], out: &Path) -> Result<Seed> {
    let bytes = build(manifest, blobs)?;
    write_atomic(out, &bytes)?;
    verify(out)
}

/// Empaquette les fichiers de `paths` (nom = nom de fichier) sous un manifeste engendré:
/// `{"format":"ibseed","version":1,"created":<secondes Unix>,"entries":[{"name","size","crc32"}]}`.
pub fn pack<P: AsRef<Path>>(paths: &[P], out: &Path) -> Result<Seed> {
    let mut blobs = Vec::with_capacity(paths.len());
    for p in paths {
        let p = p.as_ref();
        let data = fs::read(p).map_err(|e| Error::io(format!("lecture de {}", p.display()), e))?;
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| Error::UnsafeName(format!("seed: {} n'a pas de nom", p.display())))?;
        blobs.push(Blob::new(name, data));
    }
    let manifest = auto_manifest(&blobs)?;
    pack_with_manifest(&manifest, &blobs, out)
}

/// Tous les fichiers d'un dossier (premier niveau), triés par nom: `pack` en fait un seed.
/// Le fichier de sortie est exclu même s'il est écrit dans ce dossier (sinon le seed
/// s'embarquerait lui-même au deuxième passage).
pub fn pack_dir(dir: &Path, out: &Path) -> Result<Seed> {
    let out_abs = std::path::absolute(out).ok();
    let mut paths: Vec<PathBuf> = Vec::new();
    let rd =
        fs::read_dir(dir).map_err(|e| Error::io(format!("lecture de {}", dir.display()), e))?;
    for e in rd {
        let e = e.map_err(|e| Error::io("seed: parcours du dossier", e))?;
        if !e.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        if out_abs.is_some() && std::path::absolute(e.path()).ok() == out_abs {
            continue;
        }
        paths.push(e.path());
    }
    paths.sort();
    pack(&paths, out)
}

fn auto_manifest(blobs: &[Blob]) -> Result<Value> {
    let entries: Vec<Value> = blobs
        .iter()
        .map(|b| {
            json!({
                "name": b.name,
                "size": b.data.len() as u64,
                "crc32": crc32(&b.data),
            })
        })
        .collect();
    Ok(json!({
        "format": "ibseed",
        "version": VERSION,
        "created": crate::util::now_secs(),
        "entries": entries,
    }))
}

/// Dépaquette dans `dir` (créé au besoin): `manifest.json` + un fichier par blob. Chaque blob est
/// écrit dans un temporaire, son CRC vérifié sur les octets écrits, puis renommé — un CRC faux ne
/// laisse aucun fichier partiel.
pub fn unpack(path: &Path, dir: &Path) -> Result<Seed> {
    let (mut f, seed) = open_verified(path)?;
    fs::create_dir_all(dir).map_err(|e| Error::io(format!("création de {}", dir.display()), e))?;

    let mut manifest =
        serde_json::to_vec_pretty(&seed.manifest).map_err(|e| Error::json("seed: manifeste", e))?;
    manifest.push(b'\n');
    write_atomic(&dir.join(MANIFEST_FILE), &manifest)?;

    for e in &seed.entries {
        let dest = dir.join(&e.name);
        let tmp = temp_path(&dest);
        let written = write_blob(&mut f, e, &tmp);
        match written {
            Ok(()) => {
                fs::rename(&tmp, &dest).map_err(|err| {
                    let _ = fs::remove_file(&tmp);
                    Error::io(format!("rename vers {}", dest.display()), err)
                })?;
            }
            Err(err) => {
                let _ = fs::remove_file(&tmp);
                return Err(err);
            }
        }
    }
    Ok(seed)
}

fn write_blob(f: &mut File, e: &Entry, tmp: &Path) -> Result<()> {
    f.seek(SeekFrom::Start(e.offset))
        .map_err(|err| Error::io("seed: seek du blob", err))?;
    let mut out = File::create(tmp)
        .map_err(|err| Error::io(format!("création de {}", tmp.display()), err))?;
    let mut crc = crc32_begin();
    let mut left = e.size;
    let mut buf = vec![0u8; CHUNK.min(e.size.max(1) as usize)];
    while left > 0 {
        let want = CHUNK.min(left as usize);
        let n = f
            .read(&mut buf[..want])
            .map_err(|err| Error::io(format!("seed: lecture du blob {:?}", e.name), err))?;
        if n == 0 {
            return Err(Error::Truncated {
                what: "seed: blob".to_string(),
                need: e.size,
                have: e.size - left,
            });
        }
        out.write_all(&buf[..n])
            .map_err(|err| Error::io(format!("écriture de {}", tmp.display()), err))?;
        crc = crc32_update(crc, &buf[..n]);
        left -= n as u64;
    }
    out.sync_all()
        .map_err(|err| Error::io(format!("sync de {}", tmp.display()), err))?;
    drop(out);
    let crc = crc32_end(crc);
    if crc != e.crc {
        return Err(Error::Checksum {
            what: format!("seed: blob {:?} dépaqueté", e.name),
            expected: crc,
            stored: e.crc,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsafe_names_are_refused() {
        assert!(safe_name("pso_manifest.json"));
        assert!(!safe_name(""));
        assert!(!safe_name(".."));
        assert!(!safe_name("../x"));
        assert!(!safe_name("a/b"));
        assert!(!safe_name("a\\b"));
        assert!(!safe_name(".hidden"));
        assert!(!safe_name(MANIFEST_FILE));
        assert!(check_names(&["A".into(), "a".into()]).is_err());
        assert!(check_names(&["a".into(), "b".into()]).is_ok());
    }
}
