//! Le manifeste signé: ce que le pack *dit* contenir, et les seules règles qui décident si un
//! chemin peut être écrit sur le disque.
//!
//! Le manifeste est du JSON, sérialisé de façon déterministe (ordre des champs du `struct`,
//! `profiles` dans l'ordre de l'index) pour que deux packs des mêmes octets et de la même clé
//! soient identiques à l'octet près. Il est signé **tel quel**: [`crate::verify`] vérifie la
//! signature sur les octets bruts avant de désérialiser, donc un JSON hostile n'est jamais
//! interprété avant d'être authentifié.
//!
//! # Forme
//!
//! ```json
//! {
//!   "format": "ibota/1",
//!   "title": "Grizzy and the Lemmings - Crazy Party",
//!   "version": 3,
//!   "profiles": [
//!     { "path": "0100DFA027504000/game.tsv", "title_id": "0100DFA027504000",
//!       "version": 3, "display_version": "1.0.0", "size": 4123,
//!       "sha256": "…64 hex…" }
//!   ]
//! }
//! ```
//!
//! `version` est la révision du pack (elle sert aussi de révision de profil); `display_version`
//! est la version lisible du `game.tsv` (`build v3 1.0.0 …`), conservée pour l'affichage.
//!
//! # Chemins
//!
//! Un profil ne peut être que `<TitleID>/game.tsv`, `TitleID` = 16 chiffres hexadécimaux
//! majuscules — la disposition de `Documents/games/<TitleID>/game.tsv` que l'app attend. Tout
//! le reste (`..`, chemin absolu, `\`, NUL, sous-dossier en plus, autre nom de fichier) est
//! refusé par [`Manifest::validate`], et [`crate::install`] la rappelle avant d'écrire.

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::hex::{hex_lower, unhex32};

/// La seule valeur de `format` que ce build écrit et lit.
pub const FORMAT: &str = "ibota/1";
/// Nom de fichier d'un profil, imposé par le format.
pub const PROFILE_FILE: &str = "game.tsv";
/// Taille maximale d'un `game.tsv` (un profil est du texte de quelques dizaines de Kio).
pub const MAX_PROFILE_BYTES: u64 = 8 << 20;
/// Nombre maximal de profils dans un pack.
pub const MAX_PROFILES: usize = 1024;

/// Un profil du pack: son chemin relatif, son identité, sa révision et l'empreinte de ses octets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileEntry {
    /// Toujours `<TitleID>/game.tsv`.
    pub path: String,
    /// Le `TitleID` du `game.tsv`, égal au premier composant de `path`.
    pub title_id: String,
    /// Révision (`build vN`) du profil.
    pub version: u32,
    /// Version lisible (`build vN 1.0.0 …`), pour l'affichage seulement.
    pub display_version: String,
    /// Taille des octets du profil.
    pub size: u64,
    /// SHA-256 des octets du profil, 64 caractères hexadécimaux minuscules.
    pub sha256: String,
    /// Les octets vérifiés; rempli par [`crate::verify`], jamais sérialisé (`size`/`sha256`
    /// font foi sur le disque).
    #[serde(skip)]
    pub bytes: Vec<u8>,
}

impl ProfileEntry {
    /// Construit une entrée à partir des octets d'un `game.tsv` déjà lu.
    pub fn from_bytes(path: impl Into<String>, meta: &ProfileMeta, bytes: Vec<u8>) -> Self {
        Self {
            path: path.into(),
            title_id: meta.title_id.clone(),
            version: meta.version,
            display_version: meta.display_version.clone(),
            size: bytes.len() as u64,
            sha256: hex_lower(&sha256(&bytes)),
            bytes,
        }
    }

    /// Le `TitleID` du chemin, si le chemin est de la forme acceptée.
    pub fn path_title_id(&self) -> Option<&str> {
        let (id, file) = split_profile_path(&self.path)?;
        (file == PROFILE_FILE).then_some(id)
    }
}

/// Le manifeste complet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// `"ibota/1"`.
    pub format: String,
    /// Nom lisible de l'ensemble (jeu ou lot).
    pub title: String,
    /// Révision du pack, >= 1.
    pub version: u32,
    /// Au moins un profil, dans l'ordre de l'index et des blobs.
    pub profiles: Vec<ProfileEntry>,
}

impl Manifest {
    pub fn new(title: impl Into<String>, version: u32, profiles: Vec<ProfileEntry>) -> Self {
        Self {
            format: FORMAT.to_string(),
            title: title.into(),
            version,
            profiles,
        }
    }

    /// Refuse tout ce qui n'est pas exactement la forme du format. Appelée par [`crate::verify`]
    /// **après** la vérification de signature et par [`crate::install`] avant toute écriture.
    pub fn validate(&self) -> Result<()> {
        if self.format != FORMAT {
            return Err(Error::bad(format!(
                "manifeste: format {:?}, attendu {FORMAT:?}",
                self.format
            )));
        }
        let title = self.title.trim();
        if title.is_empty() || self.title.chars().count() > 200 {
            return Err(Error::bad(format!(
                "manifeste: titre vide ou trop long ({:?})",
                self.title
            )));
        }
        if self.title.chars().any(|c| c.is_control()) {
            return Err(Error::bad("manifeste: caractère de contrôle dans le titre"));
        }
        if self.version == 0 {
            return Err(Error::bad(
                "manifeste: version 0 (la révision commence à 1)",
            ));
        }
        if self.profiles.is_empty() || self.profiles.len() > MAX_PROFILES {
            return Err(Error::bad(format!(
                "manifeste: {} profils (attendu 1..={MAX_PROFILES})",
                self.profiles.len()
            )));
        }
        let mut seen = std::collections::HashSet::new();
        for p in &self.profiles {
            let (id, file) =
                split_profile_path(&p.path).ok_or_else(|| Error::UnsafePath(p.path.clone()))?;
            if file != PROFILE_FILE {
                return Err(Error::UnsafePath(p.path.clone()));
            }
            if !is_title_id(id) {
                return Err(Error::UnsafePath(p.path.clone()));
            }
            if p.title_id != id {
                return Err(Error::bad(format!(
                    "manifeste: profil {:?} annonce title_id {:?}",
                    p.path, p.title_id
                )));
            }
            if p.version == 0 {
                return Err(Error::bad(format!(
                    "manifeste: profil {:?} version 0",
                    p.path
                )));
            }
            if p.size == 0 || p.size > MAX_PROFILE_BYTES {
                return Err(Error::bad(format!(
                    "manifeste: profil {:?} taille {} hors de 1..={MAX_PROFILE_BYTES}",
                    p.path, p.size
                )));
            }
            if unhex32(&p.sha256).is_none() {
                return Err(Error::bad(format!(
                    "manifeste: profil {:?} sha256 non hexadécimal",
                    p.path
                )));
            }
            // APFS est insensible à la casse par défaut: deux chemins qui ne diffèrent que par la
            // casse écriraient le même fichier.
            if !seen.insert(p.path.to_ascii_lowercase()) {
                return Err(Error::DuplicatePath(p.path.clone()));
            }
        }
        Ok(())
    }

    /// Confronte les octets chargés (`bytes`) à la taille et au SHA-256 que le manifeste
    /// affirme. [`crate::verify`] l'appelle après avoir rempli les blobs, [`crate::install`]
    /// avant la moindre écriture: un `Manifest` construit à la main ne contourne pas
    /// l'empreinte.
    pub fn check_loaded_bytes(&self) -> Result<()> {
        for p in &self.profiles {
            if p.bytes.len() as u64 != p.size {
                return Err(Error::Size {
                    path: p.path.clone(),
                    expected: p.size,
                    found: p.bytes.len() as u64,
                });
            }
            if hex_lower(&sha256(&p.bytes)) != p.sha256 {
                return Err(Error::Hash {
                    path: p.path.clone(),
                    expected: p.sha256.clone(),
                    found: hex_lower(&sha256(&p.bytes)),
                });
            }
        }
        Ok(())
    }

    /// Le profil d'un `TitleID`, s'il est dans ce pack.
    pub fn profile(&self, title_id: &str) -> Option<&ProfileEntry> {
        self.profiles.iter().find(|p| p.title_id == title_id)
    }

    /// Les octets du manifeste, tels qu'ils sont signés et stockés.
    pub fn to_json(&self) -> Result<Vec<u8>> {
        serde_json::to_vec(self).map_err(|e| Error::json("manifeste", e))
    }

    /// Relit un manifeste **déjà authentifié**.
    pub fn from_json(bytes: &[u8]) -> Result<Self> {
        let m: Manifest = serde_json::from_slice(bytes).map_err(|e| Error::json("manifeste", e))?;
        m.validate()?;
        Ok(m)
    }
}

/// `<TitleID>/game.tsv` découpé en (TitleID, nom de fichier). `None` si le chemin n'a pas
/// exactement deux composants non vides ou contient un séparateur de retour (`\`), un NUL, un
/// composant `.`/`..` ou commence par `/`.
fn split_profile_path(path: &str) -> Option<(&str, &str)> {
    if path.is_empty() || path.len() > 64 || path.starts_with('/') {
        return None;
    }
    if path.contains('\\') || path.contains('\0') {
        return None;
    }
    let mut parts = path.split('/');
    let id = parts.next()?;
    let file = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    if id.is_empty() || file.is_empty() || id == "." || id == ".." || file == "." || file == ".." {
        return None;
    }
    Some((id, file))
}

/// `true` si `s` est un `TitleID` accepté: 16 chiffres hexadécimaux majuscules.
pub fn is_title_id(s: &str) -> bool {
    s.len() == 16
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b))
}

/// Ce qu'un `game.tsv` dit de lui-même: identité, révision, version lisible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileMeta {
    pub title_id: String,
    pub version: u32,
    pub display_version: String,
    pub name: Option<String>,
}

/// Lit les lignes `clé<TAB>valeurs…` d'un profil (les `#` et les lignes vides sont ignorés).
///
/// Exige `title_id` (16 hex) et lit `build vN <version> [module=…]` pour la révision. Un profil
/// sans ligne `build` a une révision 0: la construction d'un pack le refuse, car sans révision
/// la règle « ne jamais écraser un profil installé plus récent » ne peut pas être tenue.
pub fn read_profile_meta(bytes: &[u8]) -> Result<ProfileMeta> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| Error::bad("profil: octets non UTF-8 (un game.tsv est du texte)"))?;
    let mut title_id: Option<String> = None;
    let mut version = None;
    let mut display = None;
    let mut name = None;
    for line in text.lines() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split('\t');
        let key = fields.next().unwrap_or("");
        match key {
            "title_id" => {
                let v = fields.next().unwrap_or("").trim().to_ascii_uppercase();
                if !is_title_id(&v) {
                    return Err(Error::bad(format!("profil: title_id {v:?} invalide")));
                }
                title_id = Some(v);
            }
            "build" if version.is_none() => {
                let rev = fields.next().unwrap_or("").trim();
                let n = rev
                    .strip_prefix('v')
                    .and_then(|n| n.parse::<u32>().ok())
                    .ok_or_else(|| {
                        Error::bad(format!(
                            "profil: ligne build avec une révision {rev:?} invalide"
                        ))
                    })?;
                version = Some(n);
                display = Some(
                    fields
                        .next()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("0")
                        .to_string(),
                );
            }
            "name" if name.is_none() => {
                let n = line.split_once('\t').map(|(_, v)| v.trim()).unwrap_or("");
                if !n.is_empty() {
                    name = Some(n.to_string());
                }
            }
            _ => {}
        }
    }
    let title_id = title_id.ok_or_else(|| Error::bad("profil: ligne title_id absente"))?;
    Ok(ProfileMeta {
        title_id,
        version: version.unwrap_or(0),
        display_version: display.unwrap_or_else(|| "0".to_string()),
        name,
    })
}

/// La révision `build vN` d'un `game.tsv` déjà installé, sans exiger le reste du profil: un
/// fichier étranger ou tronqué ne doit pas empêcher de constater qu'il est plus récent.
pub fn installed_revision(bytes: &[u8]) -> u32 {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return 0;
    };
    for line in text.lines() {
        let mut fields = line.split('\t');
        if fields.next() == Some("build") {
            if let Some(rev) = fields.next().and_then(|r| r.trim().strip_prefix('v'))
                && let Ok(n) = rev.parse::<u32>()
            {
                return n;
            }
            return 0;
        }
    }
    0
}

/// SHA-256, la seule empreinte du format.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(data).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, bytes: &[u8]) -> ProfileEntry {
        let meta = if bytes.is_empty() {
            ProfileMeta {
                title_id: "0100AAAAAAAAAAAA".into(),
                version: 1,
                display_version: "1.0".into(),
                name: None,
            }
        } else {
            read_profile_meta(bytes).unwrap()
        };
        ProfileEntry::from_bytes(path, &meta, bytes.to_vec())
    }

    #[test]
    fn paths_that_escape_are_refused() {
        for bad in [
            "../x",
            "..",
            "./game.tsv",
            "/etc/game.tsv",
            "0100AAAAAAAAAAAA/../x",
            "0100AAAAAAAAAAAA/game.tsv/..",
            "0100AAAAAAAAAAAA\\game.tsv",
            "0100AAAAAAAAAAAA/game.tsv\0",
            "0100AAAAAAAAAAAA/other.tsv",
            "0100AAAAAAAAAAAA",
            "0100aaaaaaaaaaaa/game.tsv",
            "0100AAAAAAAAAAAA//game.tsv",
            "",
        ] {
            let m = Manifest::new(
                "t",
                1,
                vec![ProfileEntry {
                    path: bad.into(),
                    title_id: "0100AAAAAAAAAAAA".into(),
                    version: 1,
                    display_version: "1".into(),
                    size: 1,
                    sha256: hex_lower(&sha256(b"x")),
                    bytes: b"x".to_vec(),
                }],
            );
            match m.validate() {
                Err(Error::UnsafePath(p)) => assert_eq!(p, bad),
                other => panic!("{bad:?} devrait être refusé, obtenu {other:?}"),
            }
        }
    }

    #[test]
    fn duplicate_paths_are_refused_case_insensitively() {
        let tsv = b"title_id\t0100AAAAAAAAAAAA\nbuild\tv1\t1.0\n";
        let mut a = entry("0100AAAAAAAAAAAA/game.tsv", tsv);
        let b = entry("0100AAAAAAAAAAAA/game.tsv", tsv);
        a.path = "0100AAAAAAAAAAAA/game.tsv".into();
        let m = Manifest::new("t", 1, vec![a, b]);
        assert!(matches!(m.validate(), Err(Error::DuplicatePath(_))));
    }

    #[test]
    fn profile_meta_reads_build_row() {
        let tsv = b"# commentaire\ntitle_id\t0100DFA027504000\nname\tGrizzy\nbuild\tv3\t1.0.0\tmain=0ee9\n";
        let m = read_profile_meta(tsv).unwrap();
        assert_eq!(m.title_id, "0100DFA027504000");
        assert_eq!(m.version, 3);
        assert_eq!(m.display_version, "1.0.0");
        assert_eq!(m.name.as_deref(), Some("Grizzy"));
        assert_eq!(installed_revision(tsv), 3);
    }

    #[test]
    fn profile_meta_requires_title_id() {
        assert!(read_profile_meta(b"build\tv1\t1.0\n").is_err());
        assert!(read_profile_meta(b"title_id\tXYZ\n").is_err());
        assert!(read_profile_meta(b"\xff\xfe").is_err());
        assert_eq!(installed_revision(b"pas de build\n"), 0);
    }

    #[test]
    fn json_roundtrip_and_unknown_fields() {
        let e = entry(
            "0100AAAAAAAAAAAA/game.tsv",
            b"title_id\t0100AAAAAAAAAAAA\nbuild\tv2\t2.0\n",
        );
        let m = Manifest::new("titre", 2, vec![e]);
        let json = m.to_json().unwrap();
        let back = Manifest::from_json(&json).unwrap();
        assert_eq!(back.title, "titre");
        assert_eq!(back.profiles[0].path, "0100AAAAAAAAAAAA/game.tsv");
        assert_eq!(back.profiles[0].version, 2);
        // un champ que le format ne connaît pas est refusé, pas ignoré
        let mut v: serde_json::Value = serde_json::from_slice(&json).unwrap();
        v["extra"] = serde_json::json!(1);
        assert!(Manifest::from_json(&serde_json::to_vec(&v).unwrap()).is_err());
    }
}
