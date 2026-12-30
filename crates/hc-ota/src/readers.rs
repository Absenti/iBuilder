//! Les lecteurs de formats (`.ibreaders`): ce qui apprend à l'app à trouver les shaders d'un conteneur qu'elle ne connaît pas (`docs/OTA-READERS.md`, le
//! langage est dans `ibuilder-readers`). Un pack est un manifeste JSON signé qui contient le texte des lecteurs. Little-endian:
//!
//! ```text
//! 0x00   8  magie "IBRDRS01"
//! 0x08   4  version de format = 1
//! 0x0C   4  manifest_len (le reste du fichier, exactement)
//! 0x10  32  la clé publique Ed25519 de l'ÉDITEUR du pack
//! 0x30  64  signature Ed25519 de `domaine || clé de l'éditeur || manifeste`
//! 0x70  …   manifeste JSON
//! ```
//!
//! Même discipline et même liste d'éditeurs que le pack moteur ([`crate::host::pack`], [`TrustList`]), avec un domaine signé propre; en plus, chaque lecteur
//! doit se compiler.
//!
//! Installé, un pack est gardé **tel quel**, entier et signé: `Documents/format-readers/<32 premiers hexadécimaux de l'empreinte>.ibreaders`, un par éditeur,
//! avec celui d'avant à côté (`.previous`). [`load`] refait toute la vérification à chaque build: un fichier modifié, ou un éditeur qui n'est plus de
//! confiance, ne sert à rien.

use std::path::{Path, PathBuf};

use ibuilder_readers::Reader;
use serde::{Deserialize, Serialize};

use crate::ed25519;
use crate::error::{Error, Result};
use crate::host::{TrustList, fingerprint};
use crate::install::write_atomic;

pub const MAGIC: [u8; 8] = *b"IBRDRS01";
pub const VERSION: u32 = 1;
pub const HEADER: usize = 112;
/// Le domaine signé: une signature de moteur ou de profils ne vaut rien ici, et réciproquement.
pub const SIG_DOMAIN: &[u8] = b"IBRDRS01 manifest v1\n";
pub const FORMAT: &str = "ibreaders/1";
pub const EXTENSION: &str = "ibreaders";
/// Sous `Documents`
pub const DIR: &str = "format-readers";
const PREVIOUS: &str = "previous";
/// Au plus, pour un pack entier: les textes de quelques centaines de lecteurs
pub const MAX_BYTES: u64 = 8 << 20;
pub const MAX_READERS: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    format: String,
    title: String,
    version: u32,
    /// `AAAA-MM-JJ`, posée par l'éditeur
    created: String,
    /// le texte de chaque lecteur
    readers: Vec<String>,
}

fn plain(what: &str, s: &str, max: usize) -> Result<()> {
    if s.trim().is_empty() || s.chars().count() > max || s.chars().any(char::is_control) {
        return Err(Error::bad(format!(
            "pack de lecteurs : {what} vide, trop long ou avec un caractère de contrôle"
        )));
    }
    Ok(())
}

impl Manifest {
    /// Les règles du manifeste, et les lecteurs compilés
    fn check(&self) -> Result<Vec<Reader>> {
        if self.format != FORMAT {
            return Err(Error::refused(
                "version",
                format!(
                    "pack de lecteurs : format {:?}, attendu {FORMAT:?}. Mets l'app à jour, puis réessaie",
                    self.format
                ),
            ));
        }
        plain("titre", &self.title, 100)?;
        plain("date", &self.created, 40)?;
        if self.version == 0 {
            return Err(Error::bad(
                "pack de lecteurs : version 0 (elle commence à 1)",
            ));
        }
        if self.readers.is_empty() || self.readers.len() > MAX_READERS {
            return Err(Error::bad(format!(
                "pack de lecteurs : {} lecteurs (1 à {MAX_READERS})",
                self.readers.len()
            )));
        }
        let mut out: Vec<Reader> = Vec::with_capacity(self.readers.len());
        for (i, text) in self.readers.iter().enumerate() {
            let r = Reader::parse(text)
                .map_err(|e| Error::bad(format!("lecteur n° {} du pack : {e}", i + 1)))?;
            if out.iter().any(|o| o.name() == r.name()) {
                return Err(Error::bad(format!(
                    "pack de lecteurs : deux lecteurs s'appellent « {} »",
                    r.name()
                )));
            }
            out.push(r);
        }
        Ok(out)
    }
}

/// Un pack dont tout a été vérifié, sauf la confiance dans son éditeur
#[derive(Debug, Clone)]
pub struct ReadersPack {
    /// L'empreinte entière de la clé qui l'a signé
    pub publisher: String,
    pub key: [u8; 32],
    pub title: String,
    pub version: u32,
    pub created: String,
    pub readers: Vec<Reader>,
    bytes: Vec<u8>,
}

fn payload(key: &[u8], manifest: &[u8]) -> Vec<u8> {
    [SIG_DOMAIN, key, manifest].concat()
}

/// Les octets d'un pack signé par `seed`
pub fn assemble(
    title: &str,
    version: u32,
    created: &str,
    readers: Vec<String>,
    seed: &[u8; 32],
) -> Result<Vec<u8>> {
    let m = Manifest {
        format: FORMAT.into(),
        title: title.into(),
        version,
        created: created.into(),
        readers,
    };
    m.check()?;
    let json = serde_json::to_vec(&m).map_err(|e| Error::json("pack de lecteurs", e))?;
    let key = ed25519::public_key(seed);
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.extend_from_slice(&(json.len() as u32).to_le_bytes());
    out.extend_from_slice(&key);
    out.extend_from_slice(&ed25519::sign(seed, &payload(&key, &json)));
    out.extend_from_slice(&json);
    if out.len() as u64 > MAX_BYTES {
        return Err(too_big(out.len() as u64));
    }
    Ok(out)
}

fn too_big(n: u64) -> Error {
    Error::refused(
        "big",
        format!("pack de lecteurs : {n} octets, {MAX_BYTES} au plus"),
    )
}

/// La seule porte d'entrée d'un pack non fiable. Rien n'est écrit.
pub fn verify_bytes(bytes: &[u8]) -> Result<ReadersPack> {
    if bytes.len() as u64 > MAX_BYTES {
        return Err(too_big(bytes.len() as u64));
    }
    if bytes.get(..8) != Some(&MAGIC) {
        return Err(Error::refused(
            "other",
            "ce fichier n'est pas un pack de lecteurs de formats (.ibreaders)",
        ));
    }
    let Some((head, json)) = bytes.split_at_checked(HEADER) else {
        return Err(Error::Truncated {
            what: "pack de lecteurs".into(),
            need: HEADER as u64,
            have: bytes.len() as u64,
        });
    };
    let word = |o: usize| u32::from_le_bytes([head[o], head[o + 1], head[o + 2], head[o + 3]]);
    if word(8) != VERSION {
        return Err(Error::Version {
            what: "pack de lecteurs".into(),
            version: word(8),
            supported: VERSION,
        });
    }
    if word(12) as usize != json.len() {
        return Err(Error::Truncated {
            what: "pack de lecteurs".into(),
            need: HEADER as u64 + u64::from(word(12)),
            have: bytes.len() as u64,
        });
    }
    let (mut key, mut sig) = ([0u8; 32], [0u8; 64]);
    key.copy_from_slice(&head[16..48]);
    sig.copy_from_slice(&head[48..112]);
    // la signature, par la clé du pack, avant toute lecture du JSON
    ed25519::verify(&key, &payload(&key, json), &sig).map_err(|_| {
        Error::sig("elle ne correspond pas à la clé que ce pack de lecteurs porte (pack abîmé ou falsifié)")
    })?;
    let m: Manifest =
        serde_json::from_slice(json).map_err(|e| Error::json("pack de lecteurs", e))?;
    let readers = m.check()?;
    Ok(ReadersPack {
        publisher: fingerprint(&key),
        key,
        title: m.title,
        version: m.version,
        created: m.created,
        readers,
        bytes: bytes.to_vec(),
    })
}

pub fn verify(path: &Path) -> Result<ReadersPack> {
    use std::io::Read;
    let err = |e| Error::io(format!("lecture de {}", path.display()), e);
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(err)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(err)?;
    verify_bytes(&bytes)
}

/// Le fichier du pack d'un éditeur; `None` si l'empreinte n'en est pas une (elle vient de l'app)
fn file(docs: &Path, publisher: &str) -> Result<PathBuf> {
    let fp = crate::host::parse_fingerprint(publisher)
        .ok_or_else(|| Error::bad("empreinte d'éditeur invalide"))?;
    let hex = fp.rsplit(':').next().unwrap_or_default();
    Ok(docs
        .join(DIR)
        .join(format!("{}.{EXTENSION}", crate::text::head(hex, 32))))
}

fn previous(file: &Path) -> PathBuf {
    file.with_extension(PREVIOUS)
}

/// Un pack installé, entier et bien signé, qu'il soit encore de confiance ou non
#[derive(Debug, Clone)]
pub struct Installed {
    pub pack: ReadersPack,
    /// La version gardée à côté, s'il y en a une
    pub previous: Option<u32>,
}

/// Les packs installés, dans un ordre stable, et pourquoi un fichier du dossier n'en est pas un
pub fn installed(docs: &Path) -> (Vec<Installed>, Vec<(String, Error)>) {
    let (mut packs, mut refused) = (Vec::new(), Vec::new());
    let mut files: Vec<PathBuf> = std::fs::read_dir(docs.join(DIR))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == EXTENSION))
        .collect();
    files.sort();
    for p in files {
        let name = p
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        match verify(&p) {
            // le nom du fichier dit l'éditeur: un pack posé sous un autre nom serait lu deux fois
            Ok(pack) if file(docs, &pack.publisher).ok().as_ref() == Some(&p) => {
                let before = verify(&previous(&p)).ok();
                packs.push(Installed {
                    previous: before
                        .filter(|b| b.publisher == pack.publisher)
                        .map(|b| b.version),
                    pack,
                });
            }
            Ok(_) => refused.push((name, Error::bad("ce n'est pas le nom de son éditeur"))),
            Err(e) => refused.push((name, e)),
        }
    }
    (packs, refused)
}

/// Ce que l'installation d'un pack ferait
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
    Create,
    /// il remplace cette version
    Replace(u32),
    /// les mêmes octets sont déjà là
    Unchanged,
}

/// Deux éditeurs ne donnent pas un lecteur du même nom: lequel sert dépendrait de l'ordre
fn unique(pack: &ReadersPack, packs: &[Installed]) -> Result<()> {
    for i in packs.iter().map(|i| &i.pack) {
        if i.publisher == pack.publisher {
            continue;
        }
        if let Some(r) = (i.readers.iter()).find(|r| {
            let name = r.name();
            pack.readers.iter().any(|p| p.name() == name)
        }) {
            return Err(Error::refused(
                "name",
                format!(
                    "le lecteur « {} » est déjà fourni par « {} », d'un autre éditeur : supprime d'abord ce pack",
                    r.name(),
                    i.title
                ),
            ));
        }
    }
    Ok(())
}

/// Ce que l'installation ferait, ou pourquoi elle est refusée. Ne regarde pas la confiance.
pub fn plan(docs: &Path, pack: &ReadersPack) -> Result<Plan> {
    let packs = installed(docs).0;
    unique(pack, &packs)?;
    let mut out = Plan::Create;
    for i in packs {
        let i = i.pack;
        if i.publisher != pack.publisher {
            continue;
        } else if i.bytes == pack.bytes {
            out = Plan::Unchanged;
        } else if i.version >= pack.version {
            return Err(Error::refused(
                "older",
                format!(
                    "la version {} de ces lecteurs est déjà installée, ce pack est la version {} : supprime d'abord celle qui est là si tu veux vraiment ce pack",
                    i.version, pack.version
                ),
            ));
        } else {
            out = Plan::Replace(i.version);
        }
    }
    Ok(out)
}

/// Installe un pack vérifié: ses octets, ceux qui viennent d'être vérifiés, d'un coup. Refusé si son éditeur n'est pas de confiance.
pub fn install(docs: &Path, pack: &ReadersPack, trust: &TrustList) -> Result<Plan> {
    if !trust.trusts(&pack.publisher) {
        return Err(Error::sig("l'éditeur de ce pack n'est pas de confiance"));
    }
    let plan = plan(docs, pack)?;
    if plan == Plan::Unchanged {
        return Ok(plan);
    }
    let file = file(docs, &pack.publisher)?;
    if matches!(plan, Plan::Replace(_)) {
        let old = verify(&file)?;
        write_atomic(&previous(&file), &old.bytes)?;
    }
    write_atomic(&file, &pack.bytes)?;
    Ok(plan)
}

/// Remet le pack d'avant, et garde celui-ci à sa place. Retourne la version remise.
pub fn revert(docs: &Path, publisher: &str) -> Result<u32> {
    let file = file(docs, publisher)?;
    let (now, before) = (verify(&file)?, verify(&previous(&file))?);
    if before.publisher != now.publisher {
        return Err(Error::bad("le pack d'avant est d'un autre éditeur"));
    }
    // un lecteur qu'il donnait et que sa suite ne donne plus peut venir d'un autre éditeur depuis
    unique(&before, &installed(docs).0)?;
    // une coupure entre les deux laisse deux fois l'ancien: rien de cassé
    write_atomic(&file, &before.bytes)?;
    write_atomic(&previous(&file), &now.bytes)?;
    Ok(before.version)
}

/// Supprime le pack d'un éditeur, et celui d'avant
pub fn remove(docs: &Path, publisher: &str) -> Result<()> {
    let file = file(docs, publisher)?;
    for p in [previous(&file), file] {
        match std::fs::remove_file(&p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(Error::io(format!("suppression de {}", p.display()), e));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Les lecteurs qu'un build peut utiliser: ceux des packs installés, bien signés, d'un éditeur de `trusted` (des empreintes entières). Et pourquoi un pack ne sert pas.
pub fn load(docs: &Path, trusted: &[&str]) -> (Vec<Reader>, Vec<String>) {
    let (packs, refused) = installed(docs);
    let mut notes: Vec<String> = refused
        .iter()
        .map(|(name, e)| format!("{name} : {e}"))
        .collect();
    let mut readers = Vec::new();
    for p in packs {
        if trusted.contains(&p.pack.publisher.as_str()) {
            readers.extend(p.pack.readers);
        } else {
            notes.push(format!(
                "« {} » : son éditeur n'est pas (ou plus) de confiance",
                p.pack.title
            ));
        }
    }
    (readers, notes)
}
