//! Écriture atomique: un temporaire unique dans le MÊME dossier, `sync_all`, puis `rename`.
//!
//! Le nom fixe (`x.tmp`) est un piège déjà payé ailleurs dans le dépôt: deux écrivains le
//! partagent et l'un renomme le fichier de l'autre. Le suffixe porte donc le pid et un compteur
//! du processus, et le temporaire est retiré si quoi que ce soit échoue avant le `rename`.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::{Error, Result};

static SEQ: AtomicU64 = AtomicU64::new(0);

/// Secondes depuis l'époque Unix (0 si l'horloge est avant).
pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Le nom du temporaire d'une écriture atomique vers `path`: même dossier (le `rename` reste dans
/// le même système de fichiers), nom unique par processus, préfixé d'un point pour ne pas
/// apparaître dans un listing ordinaire.
pub fn temp_path(path: &Path) -> PathBuf {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "sans-nom".into());
    parent.join(format!(
        ".{name}.tmp.{}.{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Écrit `data` dans `path` de façon atomique: soit l'ancien contenu, soit le nouveau, jamais un
/// fichier à moitié écrit (le consommateur peut lire en parallèle).
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent)
        .map_err(|e| Error::io(format!("création de {}", parent.display()), e))?;

    let tmp = temp_path(path);

    let written = (|| -> std::io::Result<()> {
        let mut f = File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(Error::io(format!("écriture de {}", tmp.display()), e));
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(Error::io(format!("rename vers {}", path.display()), e));
    }
    // Le rename est durable une fois le dossier synchronisé; l'échec n'invalide pas l'écriture
    // (certains systèmes de fichiers refusent fsync sur un dossier), il est donc ignoré.
    if let Ok(dir) = File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// Les temporaires `.<nom>.tmp.*` d'un dossier — seulement pour les tests et le diagnostic.
pub fn stray_temps(dir: &Path, name: &str) -> Vec<PathBuf> {
    let prefix = format!(".{name}.tmp.");
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.starts_with(&prefix) {
                out.push(e.path());
            }
        }
    }
    out
}

/// The volume's "available capacity for important usage" (what iPhone Settings shows: free space PLUS purgeable space iOS clears on demand), through CoreFoundation
/// (`kCFURLVolumeAvailableCapacityForImportantUsageKey`). `None` when it cannot be read or is not positive: callers fall back to `statvfs`.
#[cfg(target_vendor = "apple")]
#[allow(unsafe_code)]
pub fn free_bytes_important(path: &Path) -> Option<i64> {
    use std::ffi::c_void;
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFURLVolumeAvailableCapacityForImportantUsageKey: *const c_void;
        fn CFURLCreateFromFileSystemRepresentation(
            alloc: *const c_void,
            buf: *const u8,
            len: isize,
            is_dir: u8,
        ) -> *const c_void;
        fn CFURLCopyResourcePropertyForKey(
            url: *const c_void,
            key: *const c_void,
            value: *mut *const c_void,
            err: *mut *const c_void,
        ) -> u8;
        fn CFNumberGetValue(n: *const c_void, kind: isize, out: *mut c_void) -> u8;
        fn CFRelease(o: *const c_void);
    }
    const SINT64: isize = 4; // kCFNumberSInt64Type
    let bytes = path.as_os_str().as_encoded_bytes();
    if bytes.is_empty() {
        return None;
    }
    // SAFETY: every CF object created here is released once; `bytes` outlives the call; out-pointers are valid locals; a CFNumber is read with its own type.
    unsafe {
        let url = CFURLCreateFromFileSystemRepresentation(
            std::ptr::null(),
            bytes.as_ptr(),
            bytes.len() as isize,
            0,
        );
        if url.is_null() {
            return None;
        }
        let mut value: *const c_void = std::ptr::null();
        let mut err: *const c_void = std::ptr::null();
        let ok = CFURLCopyResourcePropertyForKey(
            url,
            kCFURLVolumeAvailableCapacityForImportantUsageKey,
            &mut value,
            &mut err,
        );
        let mut out: i64 = 0;
        let got = ok != 0
            && !value.is_null()
            && CFNumberGetValue(value, SINT64, &mut out as *mut i64 as *mut c_void) != 0;
        if !value.is_null() {
            CFRelease(value);
        }
        if !err.is_null() {
            CFRelease(err);
        }
        CFRelease(url);
        (got && out > 0).then_some(out)
    }
}

#[cfg(not(target_vendor = "apple"))]
pub fn free_bytes_important(_: &Path) -> Option<i64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_replaces_and_leaves_no_temp() {
        let dir = std::env::temp_dir().join(format!("hc-core-util-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let p = dir.join("sous").join("f.txt");
        write_atomic(&p, b"un").unwrap();
        write_atomic(&p, b"deux").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"deux");
        assert!(stray_temps(p.parent().unwrap(), "f.txt").is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
