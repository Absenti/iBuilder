//! Les appels système que `std` ne peut pas faire sans `unsafe`: `close(2)`, `dup2(2)` et
//! `fcntl(F_GETFD)` sur un descripteur brut.
//!
//! `std::os::fd` sait *transférer* la propriété d'un descripteur (`FromRawFd`, `unsafe`) mais pas
//! le fermer quand on n'en est pas propriétaire — exactement notre cas: les descripteurs listés par
//! `/dev/fd` appartiennent au processus, pas à une valeur Rust. Le crate garde
//! `#![deny(unsafe_code)]` et n'autorise l'`unsafe` qu'ici, sur ces trois fonctions, chacune avec sa
//! justification.

use std::ffi::CStr;
use std::io;

/// `fcntl(fd, F_GETFD)`: le descripteur est-il encore ouvert?
///
/// `F_GETFD` ne lit qu'un mot d'état et ne prend aucun pointeur; il échoue avec `EBADF` si le
/// descripteur est fermé, et avec autre chose (par exemple `EINVAL`) pour un descripteur valide
/// qu'il ne sait pas interroger — d'où le test sur `EBADF` plutôt que sur `== -1`.
pub fn is_open(fd: i32) -> bool {
    // SAFETY: `fcntl` avec `F_GETFD` n'écrit dans aucune mémoire de l'appelant et ne consomme pas
    // `fd`; le seul argument est un entier. Un `fd` invalide rend -1 et positionne errno.
    let rc = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    rc != -1 || io::Error::last_os_error().raw_os_error() != Some(libc::EBADF)
}

/// `close(2)` sur un descripteur brut.
pub fn close_fd(fd: i32) -> io::Result<()> {
    // SAFETY: `fd` vient de `/dev/fd` et vaut > 2 (jamais les stdio); la fermeture d'un
    // descripteur du processus est précisément ce que demande l'appelant, qui a quiescé ses
    // threads (voir le contrat de `dead10cc`). Aucune valeur Rust ne possède ce descripteur.
    let rc = unsafe { libc::close(fd) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// `dup2(open("/dev/null"), fd)`: ferme la description de fichier que `fd` désignait — donc le
/// verrou sur le conteneur partagé — et laisse `fd` ouvert sur `/dev/null`.
///
/// C'est la variante compatible avec les `File` de `std`: le descripteur reste valide et possédé
/// par son `File`, donc un `drop` ultérieur n'aborte pas le processus (`IO safety violation`).
pub fn redirect_to_null(fd: i32) -> io::Result<()> {
    const NULL: &CStr = c"/dev/null";
    // SAFETY: `NULL` est une chaîne C statique terminée par NUL, `O_RDWR` ne touche à rien. Le
    // descripteur rendu est immédiatement refermé ci-dessous.
    let null = unsafe { libc::open(NULL.as_ptr(), libc::O_RDWR) };
    if null < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `dup2` prend deux entiers; `null` est un descripteur ouvert, `fd` un descripteur
    // existant du processus. `dup2` ferme `fd` puis y installe une copie de `null`.
    let rc = unsafe { libc::dup2(null, fd) };
    let err = io::Error::last_os_error();
    // SAFETY: `null` vient de `open` ci-dessus et n'est possédé par aucune valeur Rust.
    let _ = unsafe { libc::close(null) };
    if rc < 0 { Err(err) } else { Ok(()) }
}
