//! Les éditeurs de confiance: qui a le droit de fournir du code natif à cette app.
//!
//! Un pack moteur (`IBHOST02`) **porte la clé publique de son éditeur** dans son en-tête, signée avec le manifeste. La
//! signature prouve que le pack vient bien du détenteur de cette clé; elle ne dit pas que cette clé mérite confiance. Cela, c'est
//! la décision de l'utilisateur, prise à la première rencontre (comme SSH: « trust on first use »): il voit l'empreinte, donne un nom
//! à l'éditeur, et la liste des éditeurs de confiance garde la décision. L'app est libre (code ouvert) : n'importe qui peut avoir sa
//! clé et signer ce qu'il veut; personne n'est imposé.
//!
//! La liste vit **dans le Keychain de l'app** (côté Swift) et est passée à cette bibliothèque à chaque appel: ce crate ne la
//! persiste pas, ne la lit nulle part, et **sans liste (ou avec une liste illisible) personne n'est de confiance**: l'installation est
//! refusée et les moteurs déjà installés ne peuvent pas être activés (le moteur intégré, lui, reste toujours possible).
//!
//! L'identité d'un éditeur est son **empreinte**: `ed25519:` + le SHA-256 de la clé publique (64 hexadécimaux). L'écran en montre une
//! forme courte (`ed25519:a1b2c3d4…e5f60718`) dans les listes et la forme entière à la question de confiance, par groupes de 8.
//! Une entrée peut ne porter que l'empreinte (ajout « à l'avance » par empreinte entière, sans la clé) ou la clé elle-même.

use serde::{Deserialize, Serialize};

use crate::ed25519::is_valid_public_key;
use crate::hex::{hex_lower, unhex32};
use crate::manifest::sha256;

pub const LIST_FORMAT: &str = "ibpublishers/1";
const PREFIX: &str = "ed25519:";
pub const MAX_PUBLISHERS: usize = 64;
const MAX_NAME: usize = 60;

/// L'empreinte entière d'une clé publique: `ed25519:` + SHA-256 (64 hexadécimaux minuscules).
pub fn fingerprint(pubkey: &[u8; 32]) -> String {
    format!("{PREFIX}{}", hex_lower(&sha256(pubkey)))
}

/// `ed25519:a1b2c3d4…e5f60718`: le début et la fin, pour les listes. Jamais utilisée pour comparer.
pub fn fingerprint_short(fp: &str) -> String {
    let h = fp.strip_prefix(PREFIX).unwrap_or(fp);
    if h.chars().count() < 20 {
        return fp.to_string();
    }
    format!(
        "{PREFIX}{}…{}",
        crate::text::head(h, 8),
        crate::text::tail(h, 8)
    )
}

/// L'empreinte entière, par groupes de 8 hexadécimaux (pour la lire à voix haute ou la comparer à l'œil).
pub fn fingerprint_groups(fp: &str) -> String {
    let h = fp.strip_prefix(PREFIX).unwrap_or(fp);
    let groups: Vec<&str> = h
        .char_indices()
        .step_by(8)
        .map(|(i, _)| crate::text::head(&h[i..], 8))
        .collect();
    format!("{PREFIX}{}", groups.join(" "))
}

/// Normalise une empreinte entière saisie (`ed25519:` + 64 hexadécimaux; espaces et casse tolérés). `None` sinon (une empreinte tronquée
/// n'est **pas** acceptée: elle ne désigne pas une clé).
pub fn parse_fingerprint(s: &str) -> Option<String> {
    let t: String = s.split_whitespace().collect();
    let h = t
        .get(..PREFIX.len())
        .filter(|p| p.eq_ignore_ascii_case(PREFIX))
        .map(|_| &t[PREFIX.len()..])?;
    unhex32(h)?;
    Some(format!("{PREFIX}{}", h.to_ascii_lowercase()))
}

/// Un éditeur de confiance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Publisher {
    /// Le nom que l'utilisateur lui a donné.
    pub name: String,
    /// L'empreinte entière (`ed25519:` + 64 hexadécimaux): c'est elle qui décide.
    pub fingerprint: String,
    /// La clé publique en hexadécimal, ou vide si l'éditeur a été ajouté par son empreinte seule.
    #[serde(default)]
    pub key: String,
    /// La date d'ajout (secondes Unix).
    #[serde(default)]
    pub added: u64,
}

impl Publisher {
    /// Cohérence interne: nom valable, empreinte entière et normalisée, et si la clé est là, c'est bien celle de l'empreinte.
    fn sound(&self) -> bool {
        if name_problem(&self.name).is_some() {
            return false;
        }
        if parse_fingerprint(&self.fingerprint).as_deref() != Some(self.fingerprint.as_str()) {
            return false;
        }
        if self.key.is_empty() {
            return true;
        }
        matches!(unhex32(&self.key), Some(k) if fingerprint(&k) == self.fingerprint)
    }
}

fn name_problem(name: &str) -> Option<&'static str> {
    let t = name.trim();
    if t.is_empty() {
        Some("donne un nom à cet éditeur")
    } else if t.chars().count() > MAX_NAME {
        Some("le nom de l'éditeur est trop long (60 caractères au plus)")
    } else if t.chars().any(|c| c.is_control()) {
        Some("le nom de l'éditeur contient un caractère de contrôle")
    } else {
        None
    }
}

#[derive(Serialize, Deserialize)]
struct ListFile {
    format: String,
    publishers: Vec<Publisher>,
}

/// La liste des éditeurs de confiance.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrustList {
    publishers: Vec<Publisher>,
}

impl TrustList {
    /// Personne n'est de confiance.
    pub fn empty() -> TrustList {
        TrustList::default()
    }

    /// Lit la liste telle que l'app la garde. **Échoue fermé**: du texte absent, vide ou illisible donne une liste vide, une entrée
    /// incohérente (nom invalide, empreinte qui n'est pas celle de la clé, doublon) est écartée. Retourne aussi combien l'ont été.
    pub fn parse(json: Option<&str>) -> (TrustList, usize) {
        let Some(text) = json.map(str::trim).filter(|t| !t.is_empty()) else {
            return (TrustList::empty(), 0);
        };
        let Ok(file) = serde_json::from_str::<ListFile>(text) else {
            return (TrustList::empty(), 0);
        };
        if file.format != LIST_FORMAT {
            return (TrustList::empty(), 0);
        }
        let total = file.publishers.len();
        let mut out = TrustList::empty();
        for p in file.publishers.into_iter().take(MAX_PUBLISHERS) {
            if p.sound() && out.find(&p.fingerprint).is_none() {
                out.publishers.push(Publisher {
                    name: p.name.trim().to_string(),
                    ..p
                });
            }
        }
        let dropped = total - out.publishers.len();
        (out, dropped)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(&ListFile {
            format: LIST_FORMAT.into(),
            publishers: self.publishers.clone(),
        })
        .unwrap_or_default()
    }

    pub fn publishers(&self) -> &[Publisher] {
        &self.publishers
    }

    pub fn len(&self) -> usize {
        self.publishers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.publishers.is_empty()
    }

    /// L'éditeur d'empreinte entière `fp`, s'il est de confiance.
    pub fn find(&self, fp: &str) -> Option<&Publisher> {
        self.publishers.iter().find(|p| p.fingerprint == fp)
    }

    pub fn trusts(&self, fp: &str) -> bool {
        self.find(fp).is_some()
    }

    /// Un éditeur de confiance dont l'empreinte **ressemble** à `fp` (même début ou même fin de huit hexadécimaux) sans lui être
    /// égale: le piège classique d'une clé générée pour ressembler à une autre quand on ne compare que les extrémités.
    pub fn lookalike(&self, fp: &str) -> Option<&Publisher> {
        let h = fp.strip_prefix(PREFIX)?;
        if h.chars().count() < 16 {
            return None;
        }
        self.publishers.iter().find(|p| {
            p.fingerprint != fp
                && p.fingerprint.strip_prefix(PREFIX).is_some_and(|o| {
                    o.len() == h.len()
                        && (crate::text::head(o, 8) == crate::text::head(h, 8)
                            || crate::text::tail(o, 8) == crate::text::tail(h, 8))
                })
        })
    }

    /// Ajoute un éditeur de confiance. `key_or_fingerprint`: la clé publique (64 hexadécimaux) ou l'empreinte entière
    /// (`ed25519:` + 64 hexadécimaux). Retourne l'éditeur ajouté, ou la raison, en français.
    pub fn add(
        &mut self,
        name: &str,
        key_or_fingerprint: &str,
        now: u64,
    ) -> Result<Publisher, String> {
        if let Some(why) = name_problem(name) {
            return Err(why.to_string());
        }
        if self.publishers.len() >= MAX_PUBLISHERS {
            return Err(format!(
                "{MAX_PUBLISHERS} éditeurs au plus : retires-en un avant d'en ajouter"
            ));
        }
        let t: String = key_or_fingerprint.split_whitespace().collect();
        let (fp, key) = if t.to_ascii_lowercase().starts_with(PREFIX) {
            let fp = parse_fingerprint(&t).ok_or_else(|| {
                "empreinte refusée : il faut l'empreinte entière (« ed25519: » puis 64 hexadécimaux), pas une forme abrégée — `hc-ota-host fingerprint <clé>` l'affiche".to_string()
            })?;
            (fp, String::new())
        } else {
            let k = unhex32(&t)
                .ok_or_else(|| "ni une clé publique (64 hexadécimaux) ni une empreinte entière (« ed25519: » puis 64 hexadécimaux)".to_string())?;
            if !is_valid_public_key(&k) {
                return Err("ce n'est pas une clé publique Ed25519 valable (point invalide ou d'ordre faible)".into());
            }
            (fingerprint(&k), hex_lower(&k))
        };
        if let Some(p) = self.find(&fp) {
            return Err(format!(
                "cet éditeur est déjà de confiance, sous le nom « {} »",
                p.name
            ));
        }
        let p = Publisher {
            name: name.trim().to_string(),
            fingerprint: fp,
            key,
            added: now,
        };
        self.publishers.push(p.clone());
        Ok(p)
    }

    /// Retire un éditeur. `true` s'il y était.
    pub fn remove(&mut self, fp: &str) -> bool {
        let n = self.publishers.len();
        self.publishers.retain(|p| p.fingerprint != fp);
        self.publishers.len() != n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: u8) -> [u8; 32] {
        let mut s = [0u8; 32];
        for (i, b) in s.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(29).wrapping_add(n);
        }
        crate::public_key(&s)
    }

    #[test]
    fn fingerprint_forms() {
        let k = key(1);
        let fp = fingerprint(&k);
        assert!(fp.starts_with("ed25519:") && fp.len() == 8 + 64);
        assert_eq!(
            parse_fingerprint(&fp.to_uppercase().replace("ED25519:", "ed25519:")),
            Some(fp.clone())
        );
        assert!(
            parse_fingerprint(&fingerprint_short(&fp)).is_none(),
            "an abbreviated fingerprint is never a key"
        );
        assert_eq!(
            parse_fingerprint(&fingerprint_groups(&fp)),
            Some(fp.clone())
        );
        assert!(fingerprint_short(&fp).contains('…'));
    }

    #[test]
    fn add_by_key_by_fingerprint_and_refusals() {
        let mut l = TrustList::empty();
        let k = key(1);
        let p = l.add("  Moi  ", &hex_lower(&k), 7).unwrap();
        assert_eq!((p.name.as_str(), p.key.len(), p.added), ("Moi", 64, 7));
        assert!(
            l.add("Encore", &fingerprint(&k), 8)
                .unwrap_err()
                .contains("déjà de confiance")
        );
        let k2 = key(2);
        let p2 = l.add("CI", &fingerprint(&k2), 9).unwrap();
        assert!(p2.key.is_empty() && l.trusts(&p2.fingerprint));
        assert!(l.add("", &hex_lower(&key(3)), 1).is_err());
        assert!(l.add("x", "abcd", 1).is_err());
        assert!(
            l.add("x", &fingerprint_short(&fingerprint(&key(3))), 1)
                .unwrap_err()
                .contains("entière")
        );
        assert!(
            l.add("x", &"00".repeat(32), 1).is_err(),
            "the identity point is a weak key"
        );
        assert!(l.remove(&p.fingerprint) && !l.remove(&p.fingerprint));
        assert_eq!(l.len(), 1);
    }

    #[test]
    fn parse_fails_closed_and_drops_incoherent_entries() {
        assert!(TrustList::parse(None).0.is_empty());
        assert!(TrustList::parse(Some("")).0.is_empty());
        assert!(TrustList::parse(Some("{not json")).0.is_empty());
        assert!(
            TrustList::parse(Some(r#"{"format":"autre","publishers":[]}"#))
                .0
                .is_empty()
        );
        let mut l = TrustList::empty();
        l.add("A", &hex_lower(&key(1)), 1).unwrap();
        let (back, dropped) = TrustList::parse(Some(&l.to_json()));
        assert_eq!((back.clone(), dropped), (l.clone(), 0));
        // a key that is not the one of the fingerprint
        let forged = l
            .to_json()
            .replace(&l.publishers()[0].key, &hex_lower(&key(2)));
        let (g, dropped) = TrustList::parse(Some(&forged));
        assert!(g.is_empty());
        assert_eq!(dropped, 1);
    }

    #[test]
    fn lookalikes_are_spotted() {
        let mut l = TrustList::empty();
        let a = fingerprint(&key(1));
        l.add("A", &a, 1).unwrap();
        let b = format!("{}{}", &a[..16], "0".repeat(56));
        assert_eq!(l.lookalike(&b).map(|p| p.name.as_str()), Some("A"));
        assert!(l.lookalike(&a).is_none());
        assert!(l.lookalike(&fingerprint(&key(5))).is_none());
    }

    /// An entry of `state.json` is a file of `Documents`: its `publisher` may hold anything. The
    /// display must not slice inside a character (it used to panic, and the whole engine screen
    /// went with it).
    #[test]
    fn a_publisher_that_is_not_ascii_never_panics_the_display() {
        let h = format!("{}{}{}", "a".repeat(7), "é".repeat(28), "a".repeat(7));
        let fp = format!("{PREFIX}{h}");
        assert!(fingerprint_short(&fp).starts_with(PREFIX));
        assert!(fingerprint_groups(&fp).starts_with(PREFIX));
        let mut l = TrustList::empty();
        l.add("A", &hex_lower(&key(1)), 1).unwrap();
        assert!(l.lookalike(&fp).is_none());
        // shorter than 20 characters: handed back as it came
        assert_eq!(fingerprint_short("é"), "é");
    }
}
