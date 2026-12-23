//! A game file the app cannot use as it arrived, made usable once, beside it (`ibuilder_import_normalize`):
//!
//! * a `.zip`, `.7z` or `.rar` (multi-volume `.partN.rar` / `.7z.001` / `.zip.001` too): the game files it holds
//!   (`.nsp`, `.xci`, `.nsz`, `.xcz`, `.nup`, and split parts) are extracted, flat, into the archive's folder;
//! * a `.nsz` with solid entries, a `.xcz`, a split dump: [`hc_vfs::repack`].
//!
//! The archives are read by the system's libarchive (`/usr/lib/libarchive.2.dylib`, in iOS and macOS alike), opened with
//! `dlopen` at the first use: no link flag in the app project, and an app without it says so instead of failing to load.
//! libarchive reads zip (Store, Deflate, ZIP64), 7z (LZMA, LZMA2) and RAR 4 / RAR 5; an encrypted member is refused.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicI32, Ordering};

use hc_vfs::repack;

use crate::{E_BAD_ARG, E_CANCELLED, E_IO, E_PANIC, cstr, fill, guard, set_error};

/// The extensions read as archives.
pub const ARCHIVE_EXTS: [&str; 3] = ["zip", "7z", "rar"];
/// What is taken out of an archive (the rest is left in it).
const GAME_EXTS: [&str; 6] = ["nsp", "xci", "nsz", "xcz", "ncz", "nup"];
/// Free space kept beyond an extracted member.
const MARGIN: u64 = 256 << 20;

type Arch = *mut c_void;
type Entry = *mut c_void;

struct Lib {
    read_new: unsafe extern "C" fn() -> Arch,
    support_format_all: unsafe extern "C" fn(Arch) -> c_int,
    support_filter_all: unsafe extern "C" fn(Arch) -> c_int,
    open_filenames: unsafe extern "C" fn(Arch, *const *const c_char, usize) -> c_int,
    next_header: unsafe extern "C" fn(Arch, *mut Entry) -> c_int,
    read_data: unsafe extern "C" fn(Arch, *mut c_void, usize) -> isize,
    data_skip: unsafe extern "C" fn(Arch) -> c_int,
    error_string: unsafe extern "C" fn(Arch) -> *const c_char,
    read_free: unsafe extern "C" fn(Arch) -> c_int,
    entry_pathname: unsafe extern "C" fn(Entry) -> *const c_char,
    entry_size: unsafe extern "C" fn(Entry) -> i64,
    entry_size_is_set: unsafe extern "C" fn(Entry) -> c_int,
    entry_filetype: unsafe extern "C" fn(Entry) -> u16,
    entry_is_encrypted: unsafe extern "C" fn(Entry) -> c_int,
}

// libarchive's status codes
const ARCHIVE_EOF: c_int = 1;
const ARCHIVE_OK: c_int = 0;
const ARCHIVE_WARN: c_int = -20;
const AE_IFREG: u16 = 0o100000;
const AE_IFMT: u16 = 0o170000;

// `sym!` transmutes to the type of the `Lib` field it fills: the annotation is that field's declaration.
#[allow(clippy::missing_transmute_annotations)]
fn lib() -> Result<&'static Lib, String> {
    static LIB: OnceLock<Result<Lib, String>> = OnceLock::new();
    LIB.get_or_init(|| {
        // SAFETY: dlopen/dlsym with NUL-terminated names; each symbol is cast to the signature libarchive's archive.h gives it.
        unsafe {
            let h = [
                "/usr/lib/libarchive.2.dylib",
                "libarchive.2.dylib",
                "libarchive.so.13",
            ]
            .iter()
            .map(|n| CString::new(*n).unwrap())
            .map(|n| libc::dlopen(n.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL))
            .find(|h| !h.is_null())
            .ok_or_else(|| "libarchive introuvable sur cet appareil".to_string())?;
            macro_rules! sym {
                ($name:literal) => {{
                    let n = CString::new($name).unwrap();
                    let p = libc::dlsym(h, n.as_ptr());
                    if p.is_null() {
                        return Err(format!("libarchive : symbole {} absent", $name));
                    }
                    std::mem::transmute::<*mut c_void, _>(p)
                }};
            }
            Ok(Lib {
                read_new: sym!("archive_read_new"),
                support_format_all: sym!("archive_read_support_format_all"),
                support_filter_all: sym!("archive_read_support_filter_all"),
                open_filenames: sym!("archive_read_open_filenames"),
                next_header: sym!("archive_read_next_header"),
                read_data: sym!("archive_read_data"),
                data_skip: sym!("archive_read_data_skip"),
                error_string: sym!("archive_error_string"),
                read_free: sym!("archive_read_free"),
                entry_pathname: sym!("archive_entry_pathname"),
                entry_size: sym!("archive_entry_size"),
                entry_size_is_set: sym!("archive_entry_size_is_set"),
                entry_filetype: sym!("archive_entry_filetype"),
                entry_is_encrypted: sym!("archive_entry_is_encrypted"),
            })
        }
    })
    .as_ref()
    .map_err(|e| e.clone())
}

/// The volume set `path` starts, when it is an archive (its first volume): `x.zip`, `x.7z`, `x.rar`, `x.part1.rar`
/// (with `x.part2.rar`…), `x.7z.001` / `x.zip.001` (with `.002`…).  A later volume (`x.part2.rar`, `x.7z.002`) is `None`:
/// the first one stands for the set.
pub fn archive_volumes(path: &Path) -> Option<Vec<PathBuf>> {
    let name = path.file_name()?.to_str()?;
    let lower = name.to_ascii_lowercase();
    let parent = path.parent()?;
    let numbered = |stem: &str, first: u32, fmt: &dyn Fn(&str, u32) -> String| {
        let mut v = Vec::new();
        for i in first.. {
            // `Game.Part2.RAR` beside `Game.part1.rar`: the iPhone's APFS is case-sensitive
            let Some(p) = repack::find_file_ci(parent, &fmt(stem, i)) else {
                break;
            };
            v.push(p);
        }
        v
    };
    // x.part1.rar / x.part01.rar
    if let Some(base) = lower.strip_suffix(".rar") {
        if let Some((stem, num)) = base.rsplit_once(".part")
            && !num.is_empty()
            && num.bytes().all(|b| b.is_ascii_digit())
        {
            let n: u32 = num.parse().ok()?;
            if n != 1 {
                return None;
            }
            let width = num.len();
            let stem = &name[..stem.len()];
            let v = numbered(stem, 1, &|s, i| format!("{s}.part{i:0width$}.rar"));
            return (!v.is_empty()).then_some(v);
        }
        return Some(vec![path.to_path_buf()]);
    }
    if lower.ends_with(".zip") || lower.ends_with(".7z") {
        return Some(vec![path.to_path_buf()]);
    }
    // x.7z.001 / x.zip.001
    let (base, num) = lower.rsplit_once('.')?;
    if num.len() == 3
        && num.bytes().all(|b| b.is_ascii_digit())
        && (base.ends_with(".7z") || base.ends_with(".zip"))
    {
        if num != "001" {
            return None;
        }
        let stem = &name[..base.len()];
        return Some(numbered(stem, 1, &|s, i| format!("{s}.{i:03}")));
    }
    None
}

/// Whether `name` is a member worth taking out of an archive: a game container or a part of a split one.
fn wanted(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let ext = Path::new(&lower)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    if GAME_EXTS.contains(&ext) {
        return true;
    }
    // .xc0 .xc1 … / .ns0 … / game.xci.00 …
    if (ext.starts_with("xc") || ext.starts_with("ns"))
        && ext.len() > 2
        && ext[2..].bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    ext.len() >= 2
        && ext.bytes().all(|b| b.is_ascii_digit())
        && Path::new(
            Path::new(&lower)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(""),
        )
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| GAME_EXTS.contains(&e))
}

fn free_bytes(dir: &Path) -> Option<u64> {
    let c = CString::new(dir.as_os_str().as_encoded_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: a NUL-terminated path and a zeroed struct statvfs fills.
    (unsafe { libc::statvfs(c.as_ptr(), &mut s) } == 0)
        .then(|| (s.f_bavail as u64).saturating_mul(s.f_frsize as u64))
}

/// A name not taken yet in `dir`: `name`, else `name (2)`…
fn free_name(dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    if !p.exists() {
        return p;
    }
    let (stem, ext) = split_stem_suffix(name);
    (2..)
        .map(|i| dir.join(format!("{stem} ({i}){ext}")))
        .find(|p| !p.exists())
        .unwrap()
}

/// `name` cut where ` (n)` goes: before a split/volume suffix kept whole (`Game.nsp.00`, `Game.7z.001`,
/// `Game.part2.rar`), else before the last extension; no extension gives an empty suffix (same rule as
/// `GamesFolder.splitStemAndSuffix`).
fn split_stem_suffix(name: &str) -> (&str, &str) {
    let Some(dot) = name.rfind('.') else {
        return (name, "");
    };
    let (stem, ext) = (&name[..dot], name[dot + 1..].to_ascii_lowercase());
    if let Some(dot2) = stem.rfind('.') {
        let prev = stem[dot2 + 1..].to_ascii_lowercase();
        let numeric = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        let split =
            ["nsp", "xci", "nsz", "xcz", "7z", "zip"].contains(&prev.as_str()) && numeric(&ext);
        let rar = ext == "rar" && prev.len() > 4 && prev.starts_with("part") && numeric(&prev[4..]);
        if split || rar {
            return (&name[..dot2], &name[dot2..]);
        }
    }
    (stem, &name[dot..])
}

struct Reader<'a> {
    l: &'a Lib,
    a: Arch,
}

impl Drop for Reader<'_> {
    fn drop(&mut self) {
        // SAFETY: `a` came from archive_read_new and is freed once.
        unsafe { (self.l.read_free)(self.a) };
    }
}

impl Reader<'_> {
    fn err(&self, what: &str) -> String {
        // SAFETY: the handle is live; the string is libarchive's own, copied at once.
        let p = unsafe { (self.l.error_string)(self.a) };
        let why = if p.is_null() {
            "erreur inconnue".into()
        } else {
            unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
        };
        format!("{what} : {why}")
    }
}

/// Extracts the game members of the archive whose volumes are `volumes` into `dest` (flat: a member keeps its file
/// name only).  Each is written to `<name>.part` and renamed once whole.  `progress(done, total)` returns `false` to
/// cancel.  On cancel or error every member written so far is removed again.  Returns the files written.
pub fn unpack(
    volumes: &[PathBuf],
    dest: &Path,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<Vec<PathBuf>, String> {
    let l = lib()?;
    let total: u64 = volumes
        .iter()
        .filter_map(|v| fs::metadata(v).ok())
        .map(|m| m.len())
        .sum();
    let names: Vec<CString> = volumes
        .iter()
        .map(|v| {
            CString::new(v.as_os_str().as_encoded_bytes())
                .map_err(|_| "nom de fichier invalide".to_string())
        })
        .collect::<Result<_, _>>()?;
    let mut ptrs: Vec<*const c_char> = names.iter().map(|c| c.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    // SAFETY: libarchive's documented sequence: new, enable readers, open, then headers and data; freed by Reader's drop.
    let r = Reader {
        l,
        a: unsafe { (l.read_new)() },
    };
    if r.a.is_null() {
        return Err("libarchive : archive_read_new a échoué".into());
    }
    unsafe {
        (l.support_format_all)(r.a);
        (l.support_filter_all)(r.a);
        if (l.open_filenames)(r.a, ptrs.as_ptr(), 1 << 20) != ARCHIVE_OK {
            return Err(r.err("ouverture de l'archive"));
        }
    }
    let mut made: Vec<PathBuf> = Vec::new();
    let cleanup_made = |made: &[PathBuf]| {
        for p in made {
            let _ = fs::remove_file(p);
        }
    };
    // Stage every member as `.part` until the entire archive finishes cleanly, then rename them
    // all at the end (C2-C-2.14: a SIGKILL partway through a multi-file archive must not leave
    // earlier members already renamed, which would create `… (2).nsp` duplicates on retry).
    let mut staged: Vec<(PathBuf, PathBuf)> = Vec::new();
    let cleanup_staged = |items: &[(PathBuf, PathBuf)]| {
        for (part, _) in items {
            let _ = fs::remove_file(part);
        }
    };
    let mut buf = vec![0u8; 4 << 20];
    let mut done = 0u64;
    loop {
        let mut e: Entry = std::ptr::null_mut();
        // SAFETY: live handle; `e` is owned by libarchive until the next header.
        let rc = unsafe { (l.next_header)(r.a, &mut e) };
        if rc == ARCHIVE_EOF {
            break;
        }
        if rc != ARCHIVE_OK && rc != ARCHIVE_WARN {
            cleanup_staged(&staged);
            return Err(r.err("lecture de l'archive"));
        }
        let path = unsafe { (l.entry_pathname)(e) };
        let path = if path.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(path) }
                .to_string_lossy()
                .into_owned()
        };
        let file = path.rsplit(['/', '\\']).next().unwrap_or("").to_string();
        let regular = unsafe { (l.entry_filetype)(e) } & AE_IFMT == AE_IFREG;
        if !regular || file.is_empty() || file.starts_with("._") || !wanted(&file) {
            unsafe { (l.data_skip)(r.a) };
            continue;
        }
        if unsafe { (l.entry_is_encrypted)(e) } > 0 {
            cleanup_staged(&staged);
            return Err(format!(
                "{file} : membre chiffré (mot de passe), non pris en charge"
            ));
        }
        let expected_size = if unsafe { (l.entry_size_is_set)(e) } != 0 {
            let size = unsafe { (l.entry_size)(e) }.max(0) as u64;
            if let Some(free) = free_bytes(dest)
                && size + MARGIN > free
            {
                cleanup_staged(&staged);
                return Err(format!(
                    "{file} : {} Go nécessaires, {} Go libres",
                    (size + MARGIN).div_ceil(1 << 30),
                    free >> 30
                ));
            }
            Some(size)
        } else {
            None
        };
        let out = {
            let mut candidate = free_name(dest, &file);
            if staged.iter().any(|(_, o)| o == &candidate) {
                let (stem, ext) = split_stem_suffix(&file);
                if let Some(p) = (2..)
                    .map(|n| dest.join(format!("{stem} ({n}){ext}")))
                    .find(|p| !p.exists() && !staged.iter().any(|(_, o)| o == p))
                {
                    candidate = p;
                }
            }
            candidate
        };
        let mut part_name = out.as_os_str().to_owned();
        part_name.push(".part");
        let part = PathBuf::from(part_name);
        let mut f = match OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&part)
        {
            Ok(f) => f,
            Err(e) => {
                cleanup_staged(&staged);
                return Err(format!("{file} : {e}"));
            }
        };
        let fail = |msg: String, items: &[(PathBuf, PathBuf)]| {
            let _ = fs::remove_file(&part);
            cleanup_staged(items);
            msg
        };
        let mut written: u64 = 0;
        loop {
            // SAFETY: `buf` is valid for its length; libarchive writes at most that many bytes.
            let n = unsafe { (l.read_data)(r.a, buf.as_mut_ptr() as *mut c_void, buf.len()) };
            if n == 0 {
                break;
            }
            if n < 0 {
                return Err(fail(r.err(&file), &staged));
            }
            if let Err(e) = f.write_all(&buf[..n as usize]) {
                return Err(fail(format!("{file} : {e}"), &staged));
            }
            written += n as u64;
            // the compressed side is what `total` measures: a member's share of it is unknown, the bar moves by output
            done = (done + n as u64).min(total.max(1));
            if !progress(done, total.max(1)) {
                drop(f);
                return Err(fail(CANCELLED.into(), &staged));
            }
        }
        if let Err(msg) = check_entry_size(&file, expected_size, written) {
            drop(f);
            return Err(fail(msg, &staged));
        }
        if let Err(e) = f.sync_all() {
            return Err(fail(format!("{file} : {e}"), &staged));
        }
        drop(f);
        staged.push((part, out));
    }
    if staged.is_empty() {
        return Err("aucun jeu (.nsp, .xci, .nsz, .xcz, .nup) dans cette archive".into());
    }
    for (idx, (part, out)) in staged.iter().enumerate() {
        if let Err(e) = fs::rename(part, out) {
            cleanup_staged(&staged[idx..]);
            cleanup_made(&made);
            return Err(format!(
                "{} : {e}",
                out.file_name().unwrap_or_default().to_string_lossy()
            ));
        }
        made.push(out.clone());
    }
    Ok(made)
}

const CANCELLED: &str = "annulé";

/// Refuses a truncated archive entry when libarchive knows its expected size (e.g. a multi-volume RAR missing its
/// trailing volume, where `archive_read_data` returns `0` before the member finishes).
fn check_entry_size(file: &str, expected: Option<u64>, written: u64) -> Result<(), String> {
    if let Some(exp) = expected
        && written != exp
    {
        return Err(format!(
            "{file} : archive incomplète ({written} octets extraits sur {exp}, volume manquant ou fichier tronqué)"
        ));
    }
    Ok(())
}

/// What `path` needs, carried out: the files made (empty: nothing to do) and the sources they replace (every volume, every
/// part, or the split folder itself), which the caller may remove once it accepts the output.
pub fn normalize(
    path: &Path,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<(Vec<PathBuf>, Vec<PathBuf>), String> {
    if path.is_file()
        && let Some(vols) = archive_volumes(path)
    {
        let dest = path.parent().ok_or("dossier inconnu")?;
        return unpack(&vols, dest, progress).map(|made| (made, vols));
    }
    let plan = repack::plan(path).map_err(|e| e.to_string())?;
    let Some(out) = repack::output_path(path, &plan) else {
        return Ok((Vec::new(), Vec::new()));
    };
    if out.exists() {
        return Err(format!("{} existe déjà", out.display()));
    }
    let sources = match &plan {
        repack::Plan::Join { parts, .. } if path.is_file() => parts.clone(),
        _ => vec![path.to_path_buf()],
    };
    // the output is about the size of what it replaces (a joined dump exactly, a re-cut .nsz within a few %)
    let need: u64 = match &plan {
        repack::Plan::Join { parts, .. } => parts
            .iter()
            .filter_map(|p| fs::metadata(p).ok())
            .map(|m| m.len())
            .sum(),
        repack::Plan::PackNcaDir { files, .. } => files
            .iter()
            .filter_map(|p| fs::metadata(p).ok())
            .map(|m| m.len())
            .sum(),
        _ => fs::metadata(path).map(|m| m.len()).unwrap_or(0),
    };
    let dir = out.parent().ok_or("dossier inconnu")?;
    if let Some(free) = free_bytes(dir)
        && free < need + MARGIN
    {
        return Err(format!(
            "espace insuffisant : {} Mo nécessaires, {} Mo libres",
            (need + MARGIN) >> 20,
            free >> 20
        ));
    }
    let mut p = |d: u64, t: u64| progress(d, t);
    match repack::run(path, &plan, &out, &mut p) {
        Ok(_) => Ok((vec![out], sources)),
        Err(repack::Error::Cancelled) => Err(CANCELLED.into()),
        Err(e) => Err(e.to_string()),
    }
}

/// Progress callback of `ibuilder_import_normalize`: `fraction` in 0..1.
pub type ProgressFn = unsafe extern "C" fn(user: *mut c_void, fraction: f64);

/// `ibuilder_import_normalize`: see ibuilder.h.
///
/// # Safety
/// `path` is NUL-terminated; `cancel` is NULL or a 4-byte aligned `int` valid for the call; `progress` NULL or callable
/// with `user`; `buf` NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_import_normalize(
    path: *const c_char,
    cancel: *mut c_int,
    progress: Option<ProgressFn>,
    user: *mut c_void,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let Some(path) = (unsafe { cstr(path) }) else {
            return E_BAD_ARG;
        };
        if cap < 0 || (buf.is_null() && cap > 0) {
            return E_BAD_ARG;
        }
        let user = user as usize;
        let mut last = -1.0f64;
        let mut tick = |done: u64, total: u64| {
            // SAFETY: valid and aligned by contract; written by the caller from another thread.
            if !cancel.is_null()
                && unsafe { AtomicI32::from_ptr(cancel) }.load(Ordering::Relaxed) != 0
            {
                return false;
            }
            if let Some(cb) = progress {
                let f = if total == 0 {
                    0.0
                } else {
                    done as f64 / total as f64
                };
                if f - last >= 0.005 || f >= 1.0 {
                    last = f;
                    // SAFETY: the caller's callback and its own pointer.
                    unsafe { cb(user as *mut c_void, f.clamp(0.0, 1.0)) };
                }
            }
            true
        };
        match normalize(Path::new(&path), &mut tick) {
            Ok((made, sources)) => {
                // one path per line: a name holding a line break would forge a `- <path>` line Swift deletes
                if made
                    .iter()
                    .chain(&sources)
                    .any(|p| p.as_os_str().as_encoded_bytes().contains(&b'\n'))
                {
                    for p in &made {
                        let _ = fs::remove_file(p);
                    }
                    let msg =
                        "nom de fichier avec un retour à la ligne : import refusé".to_string();
                    set_error(format!("import : {msg}"));
                    // SAFETY: `buf` valid for `cap` bytes by contract.
                    unsafe { fill(buf, cap, &msg) };
                    return E_IO;
                }
                let text: String = made
                    .iter()
                    .map(|p| format!("+ {}\n", p.display()))
                    .chain(sources.iter().map(|p| format!("- {}\n", p.display())))
                    .collect();
                if cap <= 0 || text.len() >= cap as usize {
                    for p in &made {
                        let _ = fs::remove_file(p);
                    }
                    let msg = format!(
                        "rapport d'import trop long ({} octets, tampon {cap})",
                        text.len()
                    );
                    set_error(format!("import : {msg}"));
                    // SAFETY: `buf` valid for `cap` bytes by contract.
                    unsafe { fill(buf, cap, &msg) };
                    return E_IO;
                }
                // SAFETY: `buf` valid for `cap` bytes by contract.
                unsafe { fill(buf, cap, &text) };
                made.len() as c_int
            }
            Err(e) if e == CANCELLED => E_CANCELLED,
            Err(e) => {
                set_error(format!("import : {e}"));
                // SAFETY: as above.
                unsafe { fill(buf, cap, &e) };
                E_IO
            }
        }
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn free_name_keeps_volume_suffixes_whole() {
        use super::split_stem_suffix as f;
        assert_eq!(f("Game.nsp.00"), ("Game", ".nsp.00"));
        assert_eq!(f("Game.7z.001"), ("Game", ".7z.001"));
        assert_eq!(f("Game.part2.rar"), ("Game", ".part2.rar"));
        assert_eq!(f("Game.v1.nsp"), ("Game.v1", ".nsp"));
        assert_eq!(f("Game.rar"), ("Game", ".rar"));
        assert_eq!(f("Game"), ("Game", ""));
        let d = std::env::temp_dir().join(format!("free_name_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("Game.nsp.00"), b"x").unwrap();
        assert_eq!(
            super::free_name(&d, "Game.nsp.00"),
            d.join("Game (2).nsp.00")
        );
        std::fs::remove_dir_all(&d).unwrap();
    }

    use super::*;
    use std::process::Command;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ffi-unpack-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn volumes_and_members_are_recognised() {
        let d = tmp("names");
        for n in [
            "a.part1.rar",
            "a.part2.rar",
            "b.7z.001",
            "b.7z.002",
            "c.zip",
            "d.rar",
            "F.part1.rar",
            "F.PART2.RAR",
        ] {
            fs::write(d.join(n), b"x").unwrap();
        }
        assert_eq!(archive_volumes(&d.join("a.part1.rar")).unwrap().len(), 2);
        assert!(archive_volumes(&d.join("a.part2.rar")).is_none());
        assert_eq!(archive_volumes(&d.join("b.7z.001")).unwrap().len(), 2);
        assert!(archive_volumes(&d.join("b.7z.002")).is_none());
        assert_eq!(archive_volumes(&d.join("c.zip")).unwrap().len(), 1);
        assert_eq!(archive_volumes(&d.join("d.rar")).unwrap().len(), 1);
        assert!(archive_volumes(&d.join("e.nsp")).is_none());
        // the later volume in another case is found, under its real name
        let f = archive_volumes(&d.join("F.part1.rar")).unwrap();
        assert_eq!(f.len(), 2);
        assert_eq!(f[1].file_name().unwrap(), "F.PART2.RAR");
        assert!(
            wanted("Game [0100][v0].NSP")
                && wanted("g.xcz")
                && wanted("g.xc0")
                && wanted("g.ns12")
                && wanted("g.xci.00")
        );
        assert!(
            !wanted("readme.txt") && !wanted("cover.jpg") && !wanted("g.nfo") && !wanted("v1.02")
        );
        let _ = fs::remove_dir_all(&d);
    }

    /// zip and 7z written by the Mac's own bsdtar (libarchive), read back through the dlopen'd library; a member that is
    /// not a game is left in the archive, a folder inside it is flattened.
    #[test]
    fn zip_and_7z_members_are_extracted() {
        if lib().is_err() {
            eprintln!("libarchive absent: skipped");
            return;
        }
        let d = tmp("arch");
        let src = d.join("src");
        fs::create_dir_all(src.join("sub")).unwrap();
        let game: Vec<u8> = (0..5_000_000u32).map(|i| (i % 253) as u8).collect();
        fs::write(src.join("sub/Game [0100000000010000][v0].nsp"), &game).unwrap();
        fs::write(src.join("readme.txt"), b"hello").unwrap();
        for (fmt, name) in [("zip", "pack.zip"), ("7zip", "pack.7z")] {
            let ok = Command::new("bsdtar")
                .args(["--format", fmt, "-cf"])
                .arg(d.join(name))
                .arg("-C")
                .arg(&src)
                .args(["sub", "readme.txt"])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if !ok {
                eprintln!("bsdtar --format {fmt} unavailable: skipped");
                continue;
            }
            let out = d.join(format!("out-{fmt}"));
            fs::create_dir_all(&out).unwrap();
            let made = unpack(
                &archive_volumes(&d.join(name)).unwrap(),
                &out,
                &mut |_, _| true,
            )
            .unwrap();
            assert_eq!(made, vec![out.join("Game [0100000000010000][v0].nsp")]);
            assert_eq!(fs::read(&made[0]).unwrap(), game);
            assert!(!out.join("readme.txt").exists());
            // a second extraction does not overwrite: it takes the next free name
            let again = unpack(
                &archive_volumes(&d.join(name)).unwrap(),
                &out,
                &mut |_, _| true,
            )
            .unwrap();
            assert_eq!(again, vec![out.join("Game [0100000000010000][v0] (2).nsp")]);
            // cancel: no part left
            let out2 = d.join(format!("cancel-{fmt}"));
            fs::create_dir_all(&out2).unwrap();
            assert_eq!(
                unpack(
                    &archive_volumes(&d.join(name)).unwrap(),
                    &out2,
                    &mut |_, _| false
                )
                .unwrap_err(),
                CANCELLED
            );
            assert_eq!(fs::read_dir(&out2).unwrap().count(), 0);
        }
        let _ = fs::remove_dir_all(&d);
    }

    /// A split dump goes through the C entry: "+ joined" then "- part" for every part, and the parts are left to the caller.
    #[test]
    fn a_split_dump_is_joined_through_the_c_entry() {
        let d = tmp("split");
        let whole = hc_vfs::testgen::pfs0(&[("a.nca", vec![0xA5u8; 0x5000])]);
        let (a, b) = whole.split_at(whole.len() / 2);
        fs::write(d.join("g.nsp.00"), a).unwrap();
        fs::write(d.join("g.nsp.01"), b).unwrap();
        let path = std::ffi::CString::new(d.join("g.nsp.00").to_str().unwrap()).unwrap();
        let mut buf = vec![0 as c_char; 4096];
        // SAFETY: valid pointers for the call.
        let n = unsafe {
            ibuilder_import_normalize(
                path.as_ptr(),
                std::ptr::null_mut(),
                None,
                std::ptr::null_mut(),
                buf.as_mut_ptr(),
                buf.len() as c_int,
            )
        };
        assert_eq!(n, 1);
        // SAFETY: NUL-terminated by `fill`.
        let text = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], format!("+ {}", d.join("g.nsp").display()));
        assert_eq!(
            &lines[1..],
            [
                format!("- {}", d.join("g.nsp.00").display()),
                format!("- {}", d.join("g.nsp.01").display())
            ]
        );
        assert_eq!(fs::read(d.join("g.nsp")).unwrap(), whole);
        assert!(d.join("g.nsp.01").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn an_archive_without_a_game_is_refused() {
        if lib().is_err() {
            return;
        }
        let d = tmp("nogame");
        fs::write(d.join("readme.txt"), b"hello").unwrap();
        let ok = Command::new("bsdtar")
            .args(["--format", "zip", "-cf"])
            .arg(d.join("x.zip"))
            .arg("-C")
            .arg(&d)
            .arg("readme.txt")
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            let e = normalize(&d.join("x.zip"), &mut |_, _| true).unwrap_err();
            assert!(e.contains("aucun jeu"), "{e}");
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn check_entry_size_refuses_truncated_member() {
        assert!(check_entry_size("game.nsp", Some(102_400), 102_400).is_ok());
        assert!(check_entry_size("game.nsp", None, 80_000).is_ok());
        let err = check_entry_size("game.nsp", Some(102_400), 80_000).unwrap_err();
        assert!(err.contains("80000") && err.contains("102400"), "{err}");
    }
}
