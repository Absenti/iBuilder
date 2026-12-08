//! Anti-`0xdead10cc`: libérer les descripteurs hérités avant une suspension longue.
//!
//! # Le crash que ce module évite
//!
//! `0xdead10cc` est le code que le noyau iOS écrit dans le rapport de crash quand il tue une app
//! suspendue qui tenait encore un verrou ou un descripteur sur un conteneur **partagé** (le dossier
//! `Documents/` de l'app, un groupe d'apps, le conteneur d'un document). Le scénario classique: la
//! chaîne laisse ouvert un fichier de `Documents/` (journal, `pipeline.stages.log`, un blob en
//! cours), l'utilisateur met l'app en arrière-plan, SpringBoard suspend le processus, le démon qui
//! veut accéder au conteneur trouve le verrou tenu par un processus gelé — et le tue.
//!
//! # Deux primitives, deux moments
//!
//! * [`release_all_fds`] — **avant une suspension suivie d'un réveil** (le cas iOS normal). Chaque
//!   descripteur > 2 est redirigé vers `/dev/null` par `dup2`: la description de fichier d'origine
//!   est fermée (verrou rendu) mais le numéro de descripteur reste valide et possédé par son
//!   `File`. L'app peut donc se réveiller, continuer, et laisser tomber ses `File` sans incident.
//! * [`close_all_fds`] — **fermeture dure**, quand le processus va disparaître (`exit`, fin d'un
//!   run en tâche de fond, tests). C'est la demande littérale du blueprint §4.1.
//!
//! # Pourquoi cette distinction (mesurée, pas théorique)
//!
//! `std` protège la propriété des descripteurs: fermer le fd d'un `std::fs::File` encore vivant
//! puis le laisser tomber **aborte** le processus —
//! `fatal runtime error: IO Safety violation: owned file descriptor already closed`. Sur iOS, cet
//! abort est un crash, exactement ce qu'on cherche à éviter. `release_all_fds` ne ferme donc pas
//! le numéro, il ferme la *description*: le verrou part, le `File` reste cohérent. `close_all_fds`
//! reste disponible pour les cas où plus rien ne sera dropé après (sortie de process), et le
//! contrat ci-dessous dit quoi faire des `File` déjà construits.
//!
//! # Contrat (à respecter par l'appelant)
//!
//! 1. **Quand**: juste avant de rendre la main au système pour une suspension longue
//!    (`applicationDidEnterBackground`, fin d'une `beginBackgroundTask`), après le dernier
//!    checkpoint. Jamais au milieu d'une écriture.
//! 2. **Quiescence**: aucun autre thread ne doit utiliser un descripteur pendant l'appel. Les deux
//!    fonctions touchent *tout* fd > 2, y compris ceux d'un autre thread: l'appelant arrête ses
//!    workers et attend leur jointure.
//! 3. **Après `release_all_fds`**: les écritures des `File` existants vont dans `/dev/null`
//!    (silencieuses, sans erreur): l'app rouvre ce dont elle a besoin au réveil.
//! 4. **Après `close_all_fds`**: ne plus utiliser **ni laisser tomber** un `File` construit avant
//!    l'appel — `std` aborterait. En pratique: réserver cette variante à la sortie du processus,
//!    ou `std::mem::forget` les poignées connues avant.
//! 5. **Diagnostic**: `dry_run = true` ne touche à rien et rend la liste des fds ouverts — à
//!    journaliser avant l'action réelle pour savoir ce qui fuyait.
//!
//! # `unsafe`
//!
//! `std` n'offre aucun moyen **sûr** de fermer ou rediriger un descripteur brut qu'on ne possède
//! pas (`close`, `dup2` et `FromRawFd` sont `unsafe`). Le crate garde `#![deny(unsafe_code)]`
//! partout et isole ces appels dans le module privé [`crate::sys`], chacun avec sa justification
//! `SAFETY`. Tout ce module-ci est sûr.

use std::fmt;
use std::fs;
use std::io;

/// Les descripteurs 0, 1, 2 (entrée, sortie, erreur) ne sont jamais touchés: le journal du run et
/// les rapports de crash passent par eux.
pub const KEEP_MAX: i32 = 2;

/// Là où le noyau expose les descripteurs ouverts (`fdescfs` sur macOS/iOS, `procfs` sur Linux).
pub const FD_DIR: &str = "/dev/fd";

/// Ce que l'opération a fait (ou aurait fait, en `dry_run`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CloseReport {
    /// `true`: rien n'a été touché, `found` est la photographie.
    pub dry_run: bool,
    /// Les descripteurs > 2 ouverts au moment du balayage.
    pub found: Vec<i32>,
    /// Ceux que `close(2)` a acceptés.
    pub closed: Vec<i32>,
    /// Ceux que `dup2(/dev/null)` a redirigés.
    pub released: Vec<i32>,
    /// Ceux que l'appel a refusés (autre chose que `EBADF`), avec le message du système.
    pub failed: Vec<(i32, String)>,
}

impl CloseReport {
    /// `true` si aucun descripteur > 2 n'était ouvert.
    pub fn is_clean(&self) -> bool {
        self.found.is_empty()
    }
}

impl fmt::Display for CloseReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.dry_run {
            return write!(
                f,
                "dry-run: {} fd ouverts {:?}",
                self.found.len(),
                self.found
            );
        }
        write!(
            f,
            "{} fermés, {} redirigés, {} échecs, {} trouvés",
            self.closed.len(),
            self.released.len(),
            self.failed.len(),
            self.found.len()
        )
    }
}

/// Les descripteurs > 2 actuellement ouverts, triés.
///
/// Le balayage ouvre lui-même `/dev/fd` (donc un descripteur, qui apparaîtrait dans la liste): la
/// liste est filtrée **après** la fermeture du dossier de lecture, par `fcntl(F_GETFD)` — un
/// descripteur refermé entre-temps disparaît, un descripteur d'un autre thread reste.
pub fn open_fds() -> io::Result<Vec<i32>> {
    let mut fds = Vec::new();
    for entry in fs::read_dir(FD_DIR)
        .map_err(|e| io::Error::new(e.kind(), format!("balayage de {FD_DIR}: {e}")))?
    {
        let entry = entry?;
        if let Some(fd) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<i32>().ok())
            .filter(|fd| *fd > KEEP_MAX)
        {
            fds.push(fd);
        }
    }
    fds.sort_unstable();
    fds.dedup();
    fds.retain(|&fd| crate::sys::is_open(fd));
    Ok(fds)
}

/// Redirige chaque descripteur > 2 vers `/dev/null` (voir le contrat du module).
///
/// C'est la variante à appeler avant une suspension iOS: le verrou sur le conteneur partagé est
/// rendu, et les `File` encore vivants restent valides (leurs écritures sont perdues, ce qui est
/// voulu quand l'app est suspendue).
pub fn release_all_fds(dry_run: bool) -> io::Result<CloseReport> {
    let found = open_fds()?;
    let mut report = CloseReport {
        dry_run,
        found: found.clone(),
        ..CloseReport::default()
    };
    if dry_run {
        return Ok(report);
    }
    for fd in found {
        match crate::sys::redirect_to_null(fd) {
            Ok(()) => report.released.push(fd),
            // déjà fermé par un autre thread entre le balayage et l'appel: rien à faire
            Err(e) if e.raw_os_error() == Some(libc::EBADF) => {}
            Err(e) => report.failed.push((fd, e.to_string())),
        }
    }
    Ok(report)
}

/// Ferme tous les descripteurs > 2, ou seulement les liste si `dry_run`.
///
/// Rend un [`CloseReport`]; une erreur n'est rendue que si `/dev/fd` est illisible (plateforme
/// sans `fdescfs`). Les échecs individuels sont dans le rapport, pas dans l'erreur: fermer ce
/// qu'on peut vaut mieux que s'arrêter au premier `EBADF`.
///
/// Attention au point 4 du contrat: après un `close_all_fds(false)`, laisser tomber un `File`
/// construit avant l'appel aborte le processus (`IO safety violation`). Pour une suspension suivie
/// d'un réveil, utiliser [`release_all_fds`].
pub fn close_all_fds(dry_run: bool) -> io::Result<CloseReport> {
    let found = open_fds()?;
    let mut report = CloseReport {
        dry_run,
        found: found.clone(),
        ..CloseReport::default()
    };
    if dry_run {
        return Ok(report);
    }
    for fd in found {
        match crate::sys::close_fd(fd) {
            Ok(()) => report.closed.push(fd),
            Err(e) if e.raw_os_error() == Some(libc::EBADF) => {}
            Err(e) => report.failed.push((fd, e.to_string())),
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keep_max_is_stdio() {
        assert_eq!(KEEP_MAX, 2);
        assert!(open_fds().is_ok());
        assert!(open_fds().unwrap().iter().all(|&fd| fd > 2));
    }
}
