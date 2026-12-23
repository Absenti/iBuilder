//! Un journal de décisions borné : « pourquoi cette partie, ce moteur, cet arrêt ? ».
//!
//! Une ligne par décision, en TSV : `<unix>\t<kind>\t<clé>=<valeur>\t…`, dans
//! `Documents/gameapp.decisions.tsv` — à côté des journaux que l'app montre déjà.
//!
//! Borné par construction, parce qu'il vit sur un iPhone et que rien ne garantit qu'on reviendra le
//! lire : [`MAX_BYTES`] par fichier et **une seule** rotation (`<nom>.1`), donc au plus 512 Kio sur
//! le disque quel que soit le nombre de lancements. Une ligne est bornée aussi : [`MAX_FIELDS`]
//! champs, [`MAX_FIELD_CHARS`] caractères par valeur, coupés sur une frontière de caractère (jamais
//! au milieu d'un `é`, jamais un octet nu).
//!
//! C'est un journal de diagnostic, pas une donnée : `record` ne fait pas de `fsync` (une dernière
//! ligne perdue dans un plantage est acceptable) et **ne doit jamais faire échouer l'appelant** — un
//! disque plein ou un dossier en lecture seule ne peut pas empêcher un lancement. Les appelants
//! ignorent donc le `Result` ; il existe pour les tests.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::text::head;

/// Nom du fichier, à la racine de `Documents`.
pub const FILE_NAME: &str = "gameapp.decisions.tsv";
/// Taille maximale d'un fichier avant rotation.
pub const MAX_BYTES: u64 = 256 * 1024;
/// Nombre maximal de champs `clé=valeur` gardés par ligne.
pub const MAX_FIELDS: usize = 8;
/// Longueur maximale d'une valeur, en caractères.
pub const MAX_FIELD_CHARS: usize = 120;
const MAX_KIND_CHARS: usize = 24;
const MAX_KEY_CHARS: usize = 24;

/// Une décision : quand, quoi, et les faits qui l'expliquent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    /// Secondes Unix.
    pub at: i64,
    pub kind: String,
    pub fields: Vec<(String, String)>,
}

fn clean(s: &str, max_chars: usize) -> String {
    let flat: String = s
        .chars()
        .map(|c| {
            if c == '\t' || c == '\n' || c == '\r' {
                ' '
            } else {
                c
            }
        })
        .collect();
    head(&flat, max_chars).trim().to_string()
}

impl Decision {
    /// Une ligne complète, terminée par `\n`.
    pub fn render(&self) -> String {
        let mut out = String::with_capacity(96);
        out.push_str(&self.at.to_string());
        out.push('\t');
        out.push_str(&clean(&self.kind, MAX_KIND_CHARS));
        for (k, v) in self.fields.iter().take(MAX_FIELDS) {
            out.push('\t');
            out.push_str(&clean(k, MAX_KEY_CHARS));
            out.push('=');
            out.push_str(&clean(v, MAX_FIELD_CHARS));
        }
        out.push('\n');
        out
    }

    /// Relit une ligne ; `None` pour une ligne vide ou illisible (un fichier tronqué ne doit pas
    /// casser la lecture du reste).
    pub fn parse(line: &str) -> Option<Decision> {
        let mut parts = line.trim_end_matches('\n').split('\t');
        let at: i64 = parts.next()?.trim().parse().ok()?;
        let kind = parts.next()?.to_string();
        if kind.is_empty() {
            return None;
        }
        let mut fields = Vec::new();
        for p in parts {
            if let Some((k, v)) = p.split_once('=') {
                fields.push((k.to_string(), v.to_string()));
            }
        }
        Some(Decision { at, kind, fields })
    }
}

/// `Documents/gameapp.decisions.tsv`.
pub fn path_in(docs: &Path) -> PathBuf {
    docs.join(FILE_NAME)
}

/// La génération précédente, `Documents/gameapp.decisions.tsv.1`.
pub fn backup_in(docs: &Path) -> PathBuf {
    docs.join(format!("{FILE_NAME}.1"))
}

static CONTEXT: std::sync::Mutex<Option<(String, String)>> = std::sync::Mutex::new(None);

/// La version de l'app et le modèle de l'appareil (« 1.0 (12) », « iPhone17,1 »), donnés une fois par l'app au lancement : les lignes
/// qui en ont besoin (`launch`) les portent, pour qu'un journal partagé dise d'où il vient.
pub fn set_context(app: &str, device: &str) {
    if let Ok(mut c) = CONTEXT.lock() {
        *c = Some((app.to_string(), device.to_string()));
    }
}

/// Ce que [`set_context`] a reçu ; `None` avant (le CLI, les tests).
pub fn context() -> Option<(String, String)> {
    CONTEXT.lock().ok().and_then(|c| c.clone())
}

/// Ajoute une décision. Tourne le fichier quand il est plein, puis écrit.
///
/// L'appelant ignore l'erreur : voir la note du module.
pub fn record(docs: &Path, at: i64, kind: &str, fields: &[(&str, &str)]) -> std::io::Result<()> {
    let decision = Decision {
        at,
        kind: kind.to_string(),
        fields: fields
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    };
    let line = decision.render();
    let path = path_in(docs);
    let len = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    if len > 0 && len + line.len() as u64 > MAX_BYTES {
        let backup = backup_in(docs);
        let _ = fs::remove_file(&backup);
        // Pas de repli si le renommage échoue : écrire quand même ferait un fichier sans borne.
        fs::rename(&path, &backup)?;
    }
    let mut f = OpenOptions::new().create(true).append(true).open(&path)?;
    f.write_all(line.as_bytes())
}

/// Les décisions enregistrées, de la plus ancienne à la plus récente (`<nom>.1` puis le fichier
/// courant). Sert au diagnostic et aux tests.
pub fn read(docs: &Path) -> Vec<Decision> {
    let mut out = Vec::new();
    for p in [backup_in(docs), path_in(docs)] {
        let Ok(text) = fs::read_to_string(&p) else {
            continue;
        };
        out.extend(text.lines().filter_map(Decision::parse));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = ibuilder_testkit::temp_dir()
            .join(format!("hc-decisions-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_line_is_one_tab_separated_record_with_a_reason() {
        let d = Decision {
            at: 1_700_000_000,
            kind: "launch".into(),
            fields: vec![
                ("action".into(), "nothing".into()),
                ("why".into(), "previous run was interrupted".into()),
            ],
        };
        let line = d.render();
        assert_eq!(line.matches('\t').count(), 3);
        assert!(line.ends_with('\n'));
        assert_eq!(Decision::parse(&line), Some(d));
    }

    #[test]
    fn values_with_tabs_newlines_or_long_text_are_cut_safely() {
        let wide = "é".repeat(MAX_FIELD_CHARS + 50);
        let d = Decision {
            at: 1,
            kind: "exit".into(),
            fields: vec![("cause".into(), format!("a\tb\nc{wide}"))],
        };
        let line = d.render();
        // Un seul champ, donc un seul `=` et aucun `\t` dans la valeur.
        assert_eq!(line.matches('=').count(), 1);
        assert_eq!(line.matches('\t').count(), 2);
        let back = Decision::parse(&line).unwrap();
        assert_eq!(back.fields[0].0, "cause");
        assert!(back.fields[0].1.chars().count() <= MAX_FIELD_CHARS);
        assert!(!back.fields[0].1.contains('\t'));
        assert!(!back.fields[0].1.contains('\n'));
    }

    #[test]
    fn more_than_max_fields_are_dropped_instead_of_unbounded_lines() {
        let d = Decision {
            at: 1,
            kind: "launch".into(),
            fields: (0..MAX_FIELDS * 2)
                .map(|i| (format!("k{i}"), "v".to_string()))
                .collect(),
        };
        // `<at>` + kind, then one tab per kept field.
        assert_eq!(d.render().matches('\t').count(), 1 + MAX_FIELDS);
    }

    #[test]
    fn the_journal_rotates_once_and_never_exceeds_its_cap() {
        let docs = scratch("rotate");
        let value = "x".repeat(MAX_FIELD_CHARS);
        // ~230 octets par ligne : de quoi tourner plusieurs fois.
        for i in 0..4_000 {
            record(
                &docs,
                i,
                "launch",
                &[("action", "run"), ("why", &value), ("game", "Some Game")],
            )
            .unwrap();
        }
        let cur = fs::metadata(path_in(&docs)).unwrap().len();
        let prev = fs::metadata(backup_in(&docs)).map(|m| m.len()).unwrap_or(0);
        assert!(cur <= MAX_BYTES, "current file {} > cap {}", cur, MAX_BYTES);
        assert!(
            prev <= MAX_BYTES,
            "previous file {} > cap {}",
            prev,
            MAX_BYTES
        );
        assert!(
            cur + prev <= 2 * MAX_BYTES,
            "two files {} > 2x cap",
            cur + prev
        );
        // Le journal reste lisible et se termine par la dernière décision écrite.
        let all = read(&docs);
        assert!(!all.is_empty());
        assert_eq!(all.last().unwrap().at, 3_999);
    }

    #[test]
    fn read_returns_the_oldest_lines_first_across_the_rotation() {
        let docs = scratch("order");
        let value = "y".repeat(MAX_FIELD_CHARS);
        for i in 0..2_000 {
            record(&docs, i, "launch", &[("why", &value)]).unwrap();
        }
        let all = read(&docs);
        assert!(all.len() > 10);
        let ats: Vec<i64> = all.iter().map(|d| d.at).collect();
        let mut sorted = ats.clone();
        sorted.sort_unstable();
        assert_eq!(ats, sorted, "the journal reads oldest first");
    }

    #[test]
    fn a_journal_that_cannot_be_written_returns_an_error_instead_of_panicking() {
        let missing = std::env::temp_dir().join("hc-decisions-does-not-exist-xyz");
        let _ = fs::remove_dir_all(&missing);
        assert!(record(&missing, 1, "launch", &[("why", "x")]).is_err());
        assert!(read(&missing).is_empty());
    }
}
