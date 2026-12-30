//! Installation d'un manifeste vérifié dans `games_dir` (`<games_dir>/<TitleID>/game.tsv`; pour l'app, `Documents/profile-packs`,
//! [`crate::trusted::profiles_dir`]).
//!
//! * tout est **validé avant la première écriture**: un refus n'a pas touché au disque, l'installation est tout-ou-rien à l'échelle du pack;
//! * la révision comparée est celle du PACK, signée dans son manifeste et notée à côté du profil ([`ORIGIN_FILE`]), pas le `build vN` d'un `game.tsv`, qui est
//!   la version du jeu. Un profil venu d'un autre pack (un autre titre) est remplacé: leurs révisions ne se comparent pas;
//! * chaque fichier est écrit en temporaire puis renommé;
//! * un profil déjà installé et **identique** est « inchangé », pas réécrit;
//! * `dry_run` construit le même plan et n'écrit rien, pas même un `create_dir_all`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

pub use hc_core::util::{stray_temps, write_atomic};

use crate::error::{Error, Result};
use crate::format::install_relative_path;
use crate::manifest::{MAX_PROFILE_BYTES, Manifest};

/// À côté de chaque `game.tsv` installé: une ligne `pack<TAB>N<TAB>titre` par pack passé par là, avec sa plus haute révision; la première est le pack qui a posé le profil. Celles
/// des autres restent: un autre pack posé entre-temps ne permet pas de revenir à une vieille révision du premier.
pub const ORIGIN_FILE: &str = "pack.txt";

fn origins(dir: &Path) -> Vec<(u32, String)> {
    fs::read_to_string(dir.join(ORIGIN_FILE))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let (version, title) = l.strip_prefix("pack\t")?.split_once('\t')?;
            Some((version.parse().ok()?, title.to_string()))
        })
        .collect()
}

/// Le refus que la révision du pack mérite devant ce qui est installé dans `dir`; `same`: le fichier installé a les mêmes octets.
fn refusal_for(dir: &Path, title: &str, incoming: u32, same: bool) -> Option<Refusal> {
    let known = origins(dir);
    let at = known.iter().position(|(_, t)| t == title)?;
    let existing = known[at].0;
    if existing > incoming {
        Some(Refusal::Higher { existing, incoming })
    } else if existing == incoming && at == 0 && !same {
        Some(Refusal::Same { version: incoming })
    } else {
        None
    }
}

/// Ce que l'installation ferait (ou a fait) d'un profil.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Le fichier n'existe pas encore.
    Create,
    /// Le fichier vient d'une révision inférieure du pack, ou d'ailleurs: il est remplacé.
    Replace,
    /// Le fichier existe avec exactement les mêmes octets: rien à faire.
    Unchanged,
    /// Le fichier vient d'une révision plus récente du pack (ou de la même, au contenu différent): refus.
    Refused,
}

impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Action::Create => "créer",
            Action::Replace => "remplacer",
            Action::Unchanged => "inchangé",
            Action::Refused => "refusé",
        }
    }
}

/// Pourquoi une entrée est refusée, avec de quoi reconstruire l'erreur.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Une révision plus récente du pack est installée.
    Higher { existing: u32, incoming: u32 },
    /// Même révision, contenu différent.
    Same { version: u32 },
}

/// Une ligne du plan / du rapport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanEntry {
    /// Le chemin absolu visé.
    pub path: PathBuf,
    /// Le chemin relatif du manifeste (`<TitleID>/game.tsv`).
    pub profile: String,
    /// Révision du pack.
    pub version: u32,
    /// Taille des octets à écrire.
    pub bytes: u64,
    pub action: Action,
    pub refusal: Option<Refusal>,
}

/// Le résultat d'`install`, en dry-run comme en réel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub dry_run: bool,
    pub games_dir: PathBuf,
    pub entries: Vec<PlanEntry>,
}

impl Report {
    pub fn count(&self, action: Action) -> usize {
        self.entries.iter().filter(|e| e.action == action).count()
    }

    /// Les fichiers réellement écrits (toujours 0 en dry-run).
    pub fn written(&self) -> usize {
        if self.dry_run {
            0
        } else {
            self.count(Action::Create) + self.count(Action::Replace)
        }
    }

    /// Une ligne par profil, dans l'ordre du manifeste.
    pub fn lines(&self) -> Vec<String> {
        self.entries
            .iter()
            .map(|e| {
                let mut s = format!(
                    "{:<10} {}  v{}  {} octets",
                    e.action.as_str(),
                    e.profile,
                    e.version,
                    e.bytes
                );
                match e.refusal {
                    Some(Refusal::Higher { existing, incoming }) => {
                        s.push_str(&format!("  (installé v{existing} > pack v{incoming})"));
                    }
                    Some(Refusal::Same { version }) => {
                        s.push_str(&format!("  (même révision v{version}, contenu différent)"));
                    }
                    None => {}
                }
                s
            })
            .collect()
    }
}

/// Le plan d'installation, sans écrire.
fn plan(manifest: &Manifest, games_dir: &Path) -> Result<Vec<PlanEntry>> {
    let mut entries = Vec::with_capacity(manifest.profiles.len());
    for profile in &manifest.profiles {
        let rel = install_relative_path(&profile.path)?;
        let dest = games_dir.join(&rel);
        let incoming = manifest.version;
        let existing = match fs::metadata(&dest) {
            Ok(md) => {
                if md.len() > MAX_PROFILE_BYTES {
                    return Err(Error::bad(format!(
                        "profil installé {} trop volumineux ({} > {MAX_PROFILE_BYTES} octets)",
                        dest.display(),
                        md.len()
                    )));
                }
                Some(fs::read(&dest).map_err(|e| {
                    Error::io(format!("lecture du profil installé {}", dest.display()), e)
                })?)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                return Err(Error::io(
                    format!("lecture du profil installé {}", dest.display()),
                    e,
                ));
            }
        };
        // la révision d'abord: une ancienne aux octets identiques serait sinon « inchangée », et le registre reviendrait à elle
        let same = existing.as_ref().is_some_and(|old| *old == profile.bytes);
        let refusal = refusal_for(
            dest.parent().unwrap_or(games_dir),
            &manifest.title,
            incoming,
            same || existing.is_none(),
        );
        let action = match existing {
            _ if refusal.is_some() => Action::Refused,
            None => Action::Create,
            Some(_) if same => Action::Unchanged,
            Some(_) => Action::Replace,
        };
        entries.push(PlanEntry {
            path: dest,
            profile: profile.path.clone(),
            version: incoming,
            bytes: profile.bytes.len() as u64,
            action,
            refusal,
        });
    }
    Ok(entries)
}

fn refusal_error(entry: &PlanEntry) -> Error {
    match entry.refusal {
        Some(Refusal::Higher { existing, incoming }) => Error::VersionConflict {
            path: entry.profile.clone(),
            existing,
            incoming,
        },
        Some(Refusal::Same { version }) => Error::SameVersionConflict {
            path: entry.profile.clone(),
            version,
        },
        None => Error::bad("refus sans cause"),
    }
}

/// Installe (ou, si `dry_run`, décrit) les profils d'un manifeste **vérifié** sous `games_dir`.
///
/// `dry_run` ne crée ni dossier ni fichier. Hors dry-run, un refus de version annule tout le pack
/// avant la première écriture et rend l'erreur correspondante ([`Error::VersionConflict`],
/// [`Error::SameVersionConflict`]). Chaque profil est ensuite écrit atomiquement (une erreur E/S en
/// cours de boucle peut laisser les profils précédents déjà posés ; une nouvelle tentative converge).
pub fn install(manifest: &Manifest, games_dir: &Path, dry_run: bool) -> Result<Report> {
    manifest.validate()?;
    manifest.check_loaded_bytes()?;
    let entries = plan(manifest, games_dir)?;

    let refused: Vec<&PlanEntry> = entries
        .iter()
        .filter(|e| e.action == Action::Refused)
        .collect();
    if !dry_run && !refused.is_empty() {
        return Err(refusal_error(refused[0]));
    }

    if !dry_run {
        let by_path: HashMap<&str, &[u8]> = manifest
            .profiles
            .iter()
            .map(|p| (p.path.as_str(), p.bytes.as_slice()))
            .collect();
        for entry in &entries {
            if entry.action == Action::Create || entry.action == Action::Replace {
                let data = by_path
                    .get(entry.profile.as_str())
                    .ok_or_else(|| Error::bad("profil sans octets chargés"))?;
                write_atomic(&entry.path, data)?;
            }
            // après le profil: coupée entre les deux, l'installation refaite trouve les mêmes octets (« inchangé ») et n'a plus que la note à poser
            let dir = entry.path.parent().unwrap_or(games_dir);
            let was = origins(dir);
            let mut now = was.clone();
            now.retain(|(_, t)| *t != manifest.title);
            // des octets identiques posés par un autre pack restent les siens
            let owner = entry.action != Action::Unchanged
                || was.first().is_none_or(|(_, t)| *t == manifest.title);
            now.insert(
                if owner { 0 } else { now.len() },
                (manifest.version, manifest.title.clone()),
            );
            if now != was {
                let note: String = now
                    .iter()
                    .map(|(v, t)| format!("pack\t{v}\t{t}\n"))
                    .collect();
                write_atomic(&dir.join(ORIGIN_FILE), note.as_bytes())?;
            }
        }
    }

    Ok(Report {
        dry_run,
        games_dir: games_dir.to_path_buf(),
        entries,
    })
}
