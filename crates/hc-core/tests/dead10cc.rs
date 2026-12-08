//! Anti-`0xdead10cc`, tests réels: le `dry_run` voit le descripteur ouvert par le test, la
//! redirection le libère sans casser le `File`, et la fermeture dure le ferme vraiment.
//!
//! Un seul `#[test]` dans ce fichier: ces opérations touchent tout le processus, et libtest
//! exécute les tests d'un même binaire en parallèle. Ce binaire-ci est donc dédié.

mod common;

use std::fs::File;
use std::io::Read;
use std::os::fd::{AsRawFd, IntoRawFd};

use hc_core::dead10cc::{FD_DIR, KEEP_MAX, close_all_fds, open_fds, release_all_fds};

use common::TestDir;

#[test]
fn dry_run_lists_then_release_and_close_act() {
    // /dev/fd doit exister (fdescfs sur macOS, procfs sur Linux)
    assert!(
        std::path::Path::new(FD_DIR).is_dir(),
        "{FD_DIR} absent: pas de descripteurs à balayer"
    );

    let dir = TestDir::new("fds");
    let path = dir.write("garde-ouvert.bin", b"contenu");
    let file = File::open(&path).unwrap();
    let fd = file.as_raw_fd();
    assert!(fd > KEEP_MAX, "fd {fd} devrait être > {KEEP_MAX}");

    // ---- 1. dry_run: le descripteur du test est listé, rien n'est touché ------------------
    let dry = close_all_fds(true).unwrap();
    assert!(dry.dry_run);
    assert!(dry.found.contains(&fd), "fd {fd} absent de {:?}", dry.found);
    assert!(dry.closed.is_empty() && dry.released.is_empty() && dry.failed.is_empty());
    assert!(
        dry.found.iter().all(|&f| f > KEEP_MAX),
        "stdio dans {:?}",
        dry.found
    );

    // le fichier est toujours lisible: aucune fermeture n'a eu lieu
    let mut probe: &File = &file;
    let mut one = [0u8; 1];
    assert_eq!(probe.read(&mut one).unwrap(), 1);
    assert_eq!(one, [b'c']);
    assert!(open_fds().unwrap().contains(&fd));

    // ---- 2. release (suspension iOS): le fd reste possédé, la description est rendue ------
    let released = release_all_fds(false).unwrap();
    assert!(!released.dry_run);
    assert!(
        released.released.contains(&fd) || released.failed.iter().any(|(f, _)| *f == fd),
        "fd {fd} ni redirigé ni en échec: {released:?}"
    );
    assert!(released.closed.is_empty());
    assert!(released.found.iter().all(|&f| f > KEEP_MAX));

    // `/dev/null` est en lecture: EOF immédiat, et surtout aucun abort au drop du File
    let mut after: &File = &file;
    let mut buf = [0u8; 8];
    assert_eq!(
        after.read(&mut buf).unwrap(),
        0,
        "fd pas redirigé vers /dev/null"
    );
    drop(file);

    // ---- 3. close (sortie de process): le descripteur disparaît ---------------------------
    let path2 = dir.write("a-fermer.bin", b"x");
    // into_raw_fd: le test simule une poignée non possédée par std (sinon std aborte au drop)
    let raw = File::open(&path2).unwrap().into_raw_fd();
    assert!(open_fds().unwrap().contains(&raw));

    let closed = close_all_fds(false).unwrap();
    assert!(!closed.dry_run);
    assert!(
        closed.closed.contains(&raw) || closed.failed.iter().any(|(f, _)| *f == raw),
        "fd {raw} ni fermé ni en échec: {closed:?}"
    );
    assert!(
        !open_fds().unwrap().contains(&raw),
        "fd {raw} encore ouvert"
    );
    assert!(closed.found.iter().all(|&f| f > KEEP_MAX));
}
