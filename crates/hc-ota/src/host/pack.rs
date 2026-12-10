//! `IBHOST02`: le conteneur d'un pack moteur (`.ibhost`). Little-endian.
//!
//! ```text
//! 0x00   8  magie "IBHOST02"
//! 0x08   4  version de format = 1
//! 0x0C   4  flags = 0
//! 0x10   8  total_size (longueur du fichier)
//! 0x18   4  manifest_len
//! 0x1C   4  manifest_crc32
//! 0x20   8  host_len (octets de la dylib)
//! 0x28   4  header_crc32 (CRC32 des 40 premiers octets)
//! 0x2C   4  réservé = 0
//! 0x30  32  la clé publique Ed25519 de l'ÉDITEUR du pack
//! 0x50  64  signature Ed25519 de `domaine || clé de l'éditeur || manifeste`
//! 0x90  …   manifeste JSON
//!       …   la dylib (host_len octets), jusqu'à la fin du fichier
//! ```
//!
//! Le pack **porte la clé de son éditeur**, et la signature la couvre (avec le manifeste): changer un seul bit de la clé invalide la
//! signature. Ce que la signature établit est donc « ce pack vient du détenteur de cette clé », jamais « cette clé est digne de confiance »:
//! cela relève de la liste des éditeurs de confiance de l'utilisateur ([`super::trust`]), consultée après cette vérification, par
//! l'empreinte de la clé. Un pack sans clé (l'ancien `IBHOST01`) est refusé en le nommant.
//!
//! Même discipline que `IBOTA001` (signature détachée du manifeste, JSON jamais lu avant la signature) avec **un autre domaine de
//! signature**: une signature de pack de profils n'est pas valable ici, et réciproquement (un pack de profils est du texte; un pack
//! moteur est du code natif).
//!
//! [`verify_bytes`] est la seule porte d'entrée d'un pack non fiable. Ordre: structure → CRC d'en-tête → CRC du manifeste →
//! **signature, par la clé que le pack porte** → désérialisation → règles du manifeste → taille et SHA-256 de la dylib. Rien n'est
//! écrit nulle part.

use std::path::Path;

use crate::ed25519;
use crate::error::{Error, Result};
use crate::hex::hex_lower;
use crate::install::write_atomic;
use crate::manifest::sha256;

use super::manifest::{HostManifest, MAX_HOST_BYTES};

pub const MAGIC: [u8; 8] = *b"IBHOST02";
/// Le format précédent: pas de clé d'éditeur dans le pack. Refusé, par son nom.
pub const LEGACY_MAGIC: [u8; 8] = *b"IBHOST01";
pub const VERSION: u32 = 1;
pub const HEADER: usize = 144;
pub const MAX_MANIFEST: u32 = 1 << 20;
/// Le domaine signé: distinct de `IBOTA001 manifest v1\n`.
pub const SIG_DOMAIN: &[u8] = b"IBHOST02 manifest v1\n";

const TOTAL_OFF: usize = 16;
const MANIFEST_LEN_OFF: usize = 24;
const MANIFEST_CRC_OFF: usize = 28;
const HOST_LEN_OFF: usize = 32;
const HEADER_CRC_OFF: usize = 40;
const KEY_OFF: usize = 48;
const SIG_OFF: usize = 80;

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
fn u64_at(b: &[u8], o: usize) -> u64 {
    let mut v = [0u8; 8];
    v.copy_from_slice(&b[o..o + 8]);
    u64::from_le_bytes(v)
}

/// Ce que la signature couvre: le domaine, la clé de l'éditeur, le manifeste.
fn payload(publisher: &[u8; 32], manifest: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(SIG_DOMAIN.len() + 32 + manifest.len());
    v.extend_from_slice(SIG_DOMAIN);
    v.extend_from_slice(publisher);
    v.extend_from_slice(manifest);
    v
}

/// Un pack dont tout a été vérifié: la clé de son éditeur (qui a bien signé, **pas** forcément de confiance), le manifeste authentifié et
/// les octets de la dylib (ceux dont le SHA-256 est celui du manifeste).
#[derive(Debug, Clone)]
pub struct VerifiedHostPack {
    pub publisher: [u8; 32],
    pub manifest: HostManifest,
    pub host: Vec<u8>,
}

/// Construit les octets d'un pack (le manifeste doit déjà décrire `host`). La clé de l'éditeur est celle de `seed`.
pub fn assemble(manifest: &HostManifest, host: &[u8], seed: &[u8; 32]) -> Result<Vec<u8>> {
    manifest.validate()?;
    if manifest.host.size != host.len() as u64 {
        return Err(Error::Size {
            path: manifest.host.file.clone(),
            expected: manifest.host.size,
            found: host.len() as u64,
        });
    }
    let found = hex_lower(&sha256(host));
    if found != manifest.host.sha256 {
        return Err(Error::Hash {
            path: manifest.host.file.clone(),
            expected: manifest.host.sha256.clone(),
            found,
        });
    }
    let mjson = manifest.to_json()?;
    if mjson.len() as u64 > MAX_MANIFEST as u64 {
        return Err(Error::bad("manifeste moteur trop grand"));
    }
    let publisher = ed25519::public_key(seed);
    let sig = ed25519::sign(seed, &payload(&publisher, &mjson));
    let total = HEADER as u64 + mjson.len() as u64 + host.len() as u64;
    let mut out = vec![0u8; HEADER];
    out[..8].copy_from_slice(&MAGIC);
    out[8..12].copy_from_slice(&VERSION.to_le_bytes());
    out[TOTAL_OFF..TOTAL_OFF + 8].copy_from_slice(&total.to_le_bytes());
    out[MANIFEST_LEN_OFF..MANIFEST_LEN_OFF + 4]
        .copy_from_slice(&(mjson.len() as u32).to_le_bytes());
    out[MANIFEST_CRC_OFF..MANIFEST_CRC_OFF + 4]
        .copy_from_slice(&hc_core::crc32(&mjson).to_le_bytes());
    out[HOST_LEN_OFF..HOST_LEN_OFF + 8].copy_from_slice(&(host.len() as u64).to_le_bytes());
    let crc = hc_core::crc32(&out[..HEADER_CRC_OFF]);
    out[HEADER_CRC_OFF..HEADER_CRC_OFF + 4].copy_from_slice(&crc.to_le_bytes());
    out[KEY_OFF..KEY_OFF + 32].copy_from_slice(&publisher);
    out[SIG_OFF..SIG_OFF + 64].copy_from_slice(&sig);
    out.extend_from_slice(&mjson);
    out.extend_from_slice(host);
    Ok(out)
}

/// Écrit `<path>` (et la signature détachée `<path>.sig`), atomiquement.
pub fn write_pack(
    path: &Path,
    manifest: &HostManifest,
    host: &[u8],
    seed: &[u8; 32],
) -> Result<u64> {
    let bytes = assemble(manifest, host, seed)?;
    write_atomic(path, &bytes)?;
    let mut sig_name = path.as_os_str().to_owned();
    sig_name.push(".sig");
    write_atomic(Path::new(&sig_name), &bytes[SIG_OFF..SIG_OFF + 64])?;
    Ok(bytes.len() as u64)
}

struct ParsedHeader {
    mlen: u32,
    hlen: u64,
    mstored: u32,
    publisher: [u8; 32],
    sig: [u8; 64],
}

fn parse_header(header: &[u8], file_len: u64) -> Result<ParsedHeader> {
    if header.len() < HEADER {
        return Err(Error::Truncated {
            what: "pack moteur: en-tête".into(),
            need: HEADER as u64,
            have: header.len() as u64,
        });
    }
    let mut magic = [0u8; 8];
    magic.copy_from_slice(&header[..8]);
    if magic == LEGACY_MAGIC {
        return Err(Error::bad(
            "pack moteur au format IBHOST01 (sans clé d'éditeur) : refusé. Ce format n'est plus accepté ; l'éditeur doit refaire le pack avec `hc-ota-host pack` (IBHOST02, qui porte sa clé)",
        ));
    }
    if magic != MAGIC {
        return Err(Error::bad(format!(
            "pack moteur: magie {:?}, attendu \"IBHOST02\"",
            String::from_utf8_lossy(&magic)
        )));
    }
    let version = u32_at(header, 8);
    if version != VERSION {
        return Err(Error::Version {
            what: "pack moteur".into(),
            version,
            supported: VERSION,
        });
    }
    if u32_at(header, 12) != 0 || u32_at(header, 44) != 0 {
        return Err(Error::bad("pack moteur: champ réservé non nul"));
    }
    let stored = u32_at(header, HEADER_CRC_OFF);
    let computed = hc_core::crc32(&header[..HEADER_CRC_OFF]);
    if stored != computed {
        return Err(Error::Checksum {
            what: "pack moteur: en-tête".into(),
            expected: computed,
            stored,
        });
    }
    let total = u64_at(header, TOTAL_OFF);
    if total != file_len {
        return Err(Error::bad(format!(
            "pack moteur: {file_len} octets, l'en-tête en annonce {total}",
        )));
    }
    let mlen = u32_at(header, MANIFEST_LEN_OFF);
    if mlen == 0 || mlen > MAX_MANIFEST {
        return Err(Error::bad(format!(
            "pack moteur: manifest_len {mlen} hors de 1..={MAX_MANIFEST}"
        )));
    }
    let hlen = u64_at(header, HOST_LEN_OFF);
    if hlen == 0 || hlen > MAX_HOST_BYTES {
        return Err(Error::bad(format!(
            "pack moteur: host_len {hlen} hors de 1..={MAX_HOST_BYTES}"
        )));
    }
    if HEADER as u64 + mlen as u64 + hlen != total {
        return Err(Error::bad(
            "pack moteur: en-tête + manifeste + dylib ne font pas la taille du fichier",
        ));
    }
    let mstored = u32_at(header, MANIFEST_CRC_OFF);
    let mut publisher = [0u8; 32];
    publisher.copy_from_slice(&header[KEY_OFF..KEY_OFF + 32]);
    if publisher.iter().all(|&b| b == 0) {
        return Err(Error::bad(
            "pack moteur sans clé d'éditeur (32 zéros) : refusé",
        ));
    }
    let mut sig = [0u8; 64];
    sig.copy_from_slice(&header[SIG_OFF..SIG_OFF + 64]);
    if sig.iter().all(|&b| b == 0) {
        return Err(Error::sig("absente du pack (64 zéros)"));
    }
    Ok(ParsedHeader {
        mlen,
        hlen,
        mstored,
        publisher,
        sig,
    })
}

fn verify_manifest(hdr: &ParsedHeader, mbytes: &[u8]) -> Result<HostManifest> {
    let mcrc = hc_core::crc32(mbytes);
    if mcrc != hdr.mstored {
        return Err(Error::Checksum {
            what: "pack moteur: manifeste".into(),
            expected: mcrc,
            stored: hdr.mstored,
        });
    }
    // la signature, par la clé du pack, avant toute lecture du JSON
    ed25519::verify(&hdr.publisher, &payload(&hdr.publisher, mbytes), &hdr.sig)
        .map_err(|_| Error::sig("la signature du pack ne correspond pas à la clé d'éditeur qu'il porte (pack altéré ou clé falsifiée)"))?;
    let manifest = HostManifest::from_json(mbytes)?;
    manifest.validate()?;
    Ok(manifest)
}

fn verify_host_slice(manifest: &HostManifest, host: &[u8]) -> Result<()> {
    if host.len() as u64 != manifest.host.size {
        return Err(Error::Size {
            path: manifest.host.file.clone(),
            expected: manifest.host.size,
            found: host.len() as u64,
        });
    }
    let found = hex_lower(&sha256(host));
    if found != manifest.host.sha256 {
        return Err(Error::Hash {
            path: manifest.host.file.clone(),
            expected: manifest.host.sha256.clone(),
            found,
        });
    }
    Ok(())
}

/// La vérification complète d'un pack non fiable: la signature est vérifiée avec la clé que le pack porte. Qu'elle soit **de confiance**
/// est une autre question (`trust`): cette fonction n'en sait rien.
pub fn verify_bytes(bytes: &[u8]) -> Result<VerifiedHostPack> {
    let hdr = parse_header(bytes, bytes.len() as u64)?;
    let mstart = HEADER;
    let mend = mstart + hdr.mlen as usize;
    let manifest = verify_manifest(&hdr, &bytes[mstart..mend])?;
    let host = &bytes[mend..];
    verify_host_slice(&manifest, host)?;
    Ok(VerifiedHostPack {
        publisher: hdr.publisher,
        manifest,
        host: host.to_vec(),
    })
}

/// Lit un fichier `.ibhost` (borné) et le vérifie sans dupliquer la charge utile en mémoire.
pub fn verify(path: &Path) -> Result<VerifiedHostPack> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)
        .map_err(|e| Error::io(format!("lecture de {}", path.display()), e))?;
    let meta = file
        .metadata()
        .map_err(|e| Error::io(format!("lecture de {}", path.display()), e))?;
    let limit = HEADER as u64 + MAX_MANIFEST as u64 + MAX_HOST_BYTES;
    if meta.len() > limit {
        return Err(Error::TooLarge { bytes: meta.len() });
    }
    if meta.len() < HEADER as u64 {
        return Err(Error::Truncated {
            what: "pack moteur: en-tête".into(),
            need: HEADER as u64,
            have: meta.len(),
        });
    }
    let mut header = [0u8; HEADER];
    file.read_exact(&mut header)
        .map_err(|e| Error::io(format!("lecture de {}", path.display()), e))?;
    let hdr = parse_header(&header, meta.len())?;
    let mut mbytes = vec![0u8; hdr.mlen as usize];
    file.read_exact(&mut mbytes)
        .map_err(|e| Error::io(format!("lecture de {}", path.display()), e))?;
    let manifest = verify_manifest(&hdr, &mbytes)?;
    drop(mbytes);
    if hdr.hlen != manifest.host.size {
        return Err(Error::Size {
            path: manifest.host.file.clone(),
            expected: manifest.host.size,
            found: hdr.hlen,
        });
    }
    let mut host = vec![0u8; hdr.hlen as usize];
    file.read_exact(&mut host)
        .map_err(|e| Error::io(format!("lecture de {}", path.display()), e))?;
    verify_host_slice(&manifest, &host)?;
    Ok(VerifiedHostPack {
        publisher: hdr.publisher,
        manifest,
        host,
    })
}
