//! Chemins venus d'ailleurs (un nom de mod dans un zip, un `sha` lu dans `state.json`, un id de jeu) : deux règles
//! partagées, pour que chaque crate ne réécrive pas la sienne.
//!
//! Pas de « nettoyeur » générique : un nom qui sort du dossier est refusé, jamais réparé (un `../x` réparé en `x` écrirait
//! ou effacerait autre chose que ce que l'appelant croit).

use std::fs;
use std::io;
use std::path::{Component, Path};

/// `s` est exactement un composant de chemin ordinaire : non vide, ni `.` ni `..`, sans `/` ni octet nul. C'est ce qu'il
/// faut à un nom joint à un dossier (`dir.join(s)` reste un enfant direct de `dir`).
pub fn single_normal_component(s: &str) -> bool {
    !s.is_empty() && !s.contains(['/', '\0']) && s != "." && s != ".."
}

/// `fs::remove_dir_all(p)`, seulement si `p` est **strictement sous** `root` une fois les liens symboliques résolus.
///
/// - `root` et le dossier parent de `p` sont canonicalisés ; un échec (absent, illisible) est rendu tel quel, sans repli sur
///   le chemin non canonicalisé.
/// - Refus (`InvalidInput`, rien n'est effacé) : `p` qui finit par `..` ou n'a pas de nom, `p` égal à `root`, ou un parent
///   qui sort de `root` (un `..`, un lien symbolique vers ailleurs au milieu du chemin).
/// - Un `p` qui est lui-même un lien symbolique : seul le lien est retiré, pas sa cible (`remove_dir_all` ne suit pas le
///   dernier lien).
///
/// Ne protège pas d'un dossier remplacé entre la vérification et l'effacement : les dossiers concernés sont ceux de
/// l'app, pas ceux d'un autre processus.
pub fn remove_dir_all_under(root: &Path, p: &Path) -> io::Result<()> {
    let refuse = |why: &str| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "effacement refusé de {} ({why}) : hors de {}",
                p.display(),
                root.display()
            ),
        )
    };
    let root_c = fs::canonicalize(root)?;
    let Some(Component::Normal(name)) = p.components().next_back() else {
        return Err(refuse("pas de nom final"));
    };
    let parent = match p.parent() {
        Some(x) if !x.as_os_str().is_empty() => x,
        _ => Path::new("."),
    };
    let target = fs::canonicalize(parent)?.join(name);
    if target == root_c {
        return Err(refuse("c'est le dossier lui-même"));
    }
    if !target.starts_with(&root_c) {
        return Err(refuse("chemin qui en sort"));
    }
    fs::remove_dir_all(&target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct Dir(PathBuf);
    impl Dir {
        fn new(name: &str) -> Dir {
            let d =
                std::env::temp_dir().join(format!("hc-core-path-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).unwrap();
            Dir(d)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_single_normal_component_is_one_plain_name() {
        for ok in ["a", "Mod 1", "é", ".hidden", "a\\b", "..a", "a.."] {
            assert!(single_normal_component(ok), "{ok:?}");
        }
        for bad in ["", ".", "..", "a/b", "/a", "a/", "../a", "a\0b"] {
            assert!(!single_normal_component(bad), "{bad:?}");
        }
    }

    #[test]
    fn removes_a_child_and_refuses_the_root_dot_dot_and_a_missing_root() {
        let d = Dir::new("child");
        let root = d.0.join("root");
        fs::create_dir_all(root.join("a/b")).unwrap();
        fs::write(root.join("a/b/f"), b"x").unwrap();
        remove_dir_all_under(&root, &root.join("a")).unwrap();
        assert!(!root.join("a").exists() && root.is_dir());

        // the root itself, by its name or through `x/..`
        fs::create_dir_all(root.join("x")).unwrap();
        for p in [root.clone(), root.join("x/.."), root.join("..")] {
            let e = remove_dir_all_under(&root, &p).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::InvalidInput, "{}", p.display());
        }
        assert!(root.join("x").is_dir());

        // a sibling of the root, reached with `..`
        fs::create_dir_all(d.0.join("sibling")).unwrap();
        let e = remove_dir_all_under(&root, &root.join("../sibling")).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
        assert!(d.0.join("sibling").is_dir());

        // a root that cannot be canonicalized: an error, never a fallback to the raw path
        let gone = d.0.join("gone");
        assert!(remove_dir_all_under(&gone, &gone.join("a")).is_err());
        // nothing to remove: NotFound, as from fs::remove_dir_all
        let e = remove_dir_all_under(&root, &root.join("nope")).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_out_of_the_root_is_never_followed() {
        let d = Dir::new("link");
        let root = d.0.join("root");
        let outside = d.0.join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(outside.join("keep")).unwrap();
        fs::write(outside.join("keep/f"), b"x").unwrap();

        // a link in the middle of the path: refused, the outside is intact
        std::os::unix::fs::symlink(&outside, root.join("mid")).unwrap();
        let e = remove_dir_all_under(&root, &root.join("mid/keep")).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
        assert!(outside.join("keep/f").is_file());

        // the link itself is the target: only the link goes
        remove_dir_all_under(&root, &root.join("mid")).unwrap();
        assert!(fs::symlink_metadata(root.join("mid")).is_err());
        assert!(outside.join("keep/f").is_file());

        // a root reached through a link (as /var -> /private/var on macOS) works
        let alias = d.0.join("alias");
        std::os::unix::fs::symlink(&root, &alias).unwrap();
        fs::create_dir_all(root.join("c")).unwrap();
        remove_dir_all_under(&alias, &root.join("c")).unwrap();
        assert!(!root.join("c").exists());
    }
}
