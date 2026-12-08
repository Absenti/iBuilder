//! D'un dossier de profils au manifeste: `hc-ota-pack` lit `dir/<TitleID>/game.tsv` (et
//! éventuellement `dir/game.tsv`), pas un format intermédiaire.
//!
//! Le dossier doit être celui de l'app (`Documents/games`): chaque sous-dossier porte le
//! `TitleID` de son `game.tsv`. Un nom de dossier qui ne correspond pas au `title_id` du fichier
//! est refusé plutôt que deviné: il produirait un pack installé au mauvais endroit.

use std::fs;
use std::path::Path;

use crate::error::{Error, Result};
use crate::manifest::{Manifest, PROFILE_FILE, ProfileEntry, read_profile_meta};

/// Construit le manifeste (avec les octets de chaque profil) à partir d'un dossier.
///
/// `title` par défaut: la ligne `name` du premier profil, sinon `"profils OTA"`.
pub fn manifest_from_dir(dir: &Path, title: Option<&str>, version: u32) -> Result<Manifest> {
    if version == 0 {
        return Err(Error::bad("version de pack 0 (la révision commence à 1)"));
    }
    if !dir.is_dir() {
        return Err(Error::bad(format!(
            "{} n'est pas un dossier de profils",
            dir.display()
        )));
    }
    let mut files: Vec<(String, std::path::PathBuf)> = Vec::new();
    let mut subdirs: Vec<std::path::PathBuf> = fs::read_dir(dir)
        .map_err(|e| Error::io(format!("lecture de {}", dir.display()), e))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    subdirs.sort();
    for sub in subdirs {
        let tsv = sub.join(PROFILE_FILE);
        if tsv.is_file() {
            let name = sub
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            files.push((name, tsv));
        }
    }
    let root = dir.join(PROFILE_FILE);
    if root.is_file() {
        files.push((String::new(), root));
    }
    if files.is_empty() {
        return Err(Error::bad(format!(
            "aucun {PROFILE_FILE} dans {} (attendu <TitleID>/{PROFILE_FILE})",
            dir.display()
        )));
    }

    let mut profiles = Vec::with_capacity(files.len());
    let mut first_name: Option<String> = None;
    for (dir_name, path) in files {
        let bytes =
            fs::read(&path).map_err(|e| Error::io(format!("lecture de {}", path.display()), e))?;
        let meta = read_profile_meta(&bytes)?;
        if !dir_name.is_empty() && dir_name.to_ascii_uppercase() != meta.title_id {
            return Err(Error::bad(format!(
                "{}: dossier {dir_name:?} mais title_id {:?} — renommer le dossier",
                path.display(),
                meta.title_id
            )));
        }
        if first_name.is_none() {
            first_name = meta.name.clone();
        }
        let rel = format!("{}/{PROFILE_FILE}", meta.title_id);
        profiles.push(ProfileEntry::from_bytes(rel, &meta, bytes));
    }
    profiles.sort_by(|a, b| a.path.cmp(&b.path));
    let title = title
        .map(str::to_string)
        .or(first_name)
        .unwrap_or_else(|| "profils OTA".to_string());
    let manifest = Manifest::new(title, version, profiles);
    manifest.validate()?;
    manifest.check_loaded_bytes()?;
    Ok(manifest)
}
