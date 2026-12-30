//! Two small seams for the app's Réglages (contract: `ibuilder.h`).
//!
//! Profile packs (`ibuilder_profiles_*`, `hc_ota::trusted`): a `.ibota` carries game profiles and is signed Ed25519. It is trusted against the user's
//! list of publishers (`trusted`, as for the engine host; NULL or unreadable means nobody). The format has no publisher key of its own: a pack is
//! recognised by the key of a trusted publisher that has one, and no other key is tried.
//!
//! JKSV (`ibuilder_jksv_*`): JKSV, the Switch's save manager, backs a save up as a zip (or a plain folder) of the save's files. The import reads one
//! into a new folder; the caller swaps it in, after keeping the current save.
use crate::{E_BAD_ARG, E_IO, E_PANIC, cstr, fill, guard, set_error};
use hc_ota::TrustedError;
use hc_ota::host::{TrustList, fingerprint_short};
use ibuilder_export::zip::{Content, ZipWriter};
use ibuilder_pipeline::packtar::WriteOpts;
use std::ffi::{c_char, c_int};
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

/// A profile pack was refused or could not be read or installed; the reason, in French, is in the caller's buffer and in `ibuilder_last_error()`.
pub const E_PACK: c_int = -12;
/// No publisher the user trusts signed the pack (or nobody is trusted yet). Nothing was written.
pub const E_PACK_UNTRUSTED: c_int = -11;

/// Writes `reason` into `buf`, records it, and returns `code`.
///
/// # Safety
/// `buf` is NULL or valid for `cap` bytes.
unsafe fn refuse(buf: *mut c_char, cap: c_int, code: c_int, reason: String) -> c_int {
    set_error(reason.clone());
    // SAFETY: the caller's contract.
    unsafe { fill(buf, cap, &reason) };
    code
}

fn trust_of(trusted: Option<&str>) -> TrustList {
    TrustList::parse(trusted).0
}

fn verify(pack: &str, trusted: Option<&str>) -> Result<hc_ota::TrustedPack, (c_int, String)> {
    let trust = trust_of(trusted);
    hc_ota::verify_trusted(Path::new(pack), &trust).map_err(|e| {
        let code = if matches!(e, TrustedError::NoTrustedSigner { .. }) {
            E_PACK_UNTRUSTED
        } else {
            E_PACK
        };
        (code, e.to_string())
    })
}

/// What `pack_path` is, and what installing it would do (nothing is written). Returns the length of the JSON the text needs
/// (`{"title","version","publisher_name","publisher","publisher_short","profiles":[{"title_id","version","display_version","size","action","existing"?,"why"?}],"refused","installable"}`;
/// `action` is `create`, `replace`, `unchanged` or `refused`), or `IBUILDER_E_PACK_UNTRUSTED` / `IBUILDER_E_PACK` with the reason in `buf`.
///
/// # Safety
/// Every string is NUL-terminated (`trusted` may be NULL); `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_profiles_assess(
    docs: *const c_char,
    trusted: *const c_char,
    pack_path: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(docs), Some(pack)) = (unsafe { cstr(docs) }, unsafe { cstr(pack_path) }) else {
            return E_BAD_ARG;
        };
        if cap < 0 || (buf.is_null() && cap > 0) {
            return E_BAD_ARG;
        }
        // SAFETY: NULL or NUL-terminated by contract.
        let trusted = unsafe { cstr(trusted) };
        let ok = match verify(&pack, trusted.as_deref()) {
            Ok(ok) => ok,
            // SAFETY: `buf` is valid for `cap` bytes by contract.
            Err((code, why)) => return unsafe { refuse(buf, cap, code, why) },
        };
        let report =
            match hc_ota::install(&ok.manifest, &hc_ota::profiles_dir(Path::new(&docs)), true) {
                Ok(r) => r,
                // SAFETY: as above.
                Err(e) => return unsafe { refuse(buf, cap, E_PACK, e.to_string()) },
            };
        let mut profiles = Vec::new();
        let mut refused = 0;
        for (entry, p) in report.entries.iter().zip(&ok.manifest.profiles) {
            let mut o = serde_json::json!({
                "title_id": p.title_id, "version": p.version, "display_version": p.display_version, "size": p.size,
                "action": match entry.action {
                    hc_ota::Action::Create => "create",
                    hc_ota::Action::Replace => "replace",
                    hc_ota::Action::Unchanged => "unchanged",
                    hc_ota::Action::Refused => "refused",
                },
            });
            if let Some(r) = entry.refusal {
                refused += 1;
                let why = match r {
                    hc_ota::Refusal::Higher { existing, incoming } => {
                        o["existing"] = existing.into();
                        format!(
                            "le profil installé (révision {existing}) est plus récent que celui du pack (révision {incoming})"
                        )
                    }
                    hc_ota::Refusal::Same { version } => format!(
                        "même révision ({version}) que le profil installé, mais au contenu différent"
                    ),
                };
                o["why"] = why.into();
            }
            profiles.push(o);
        }
        let json = serde_json::json!({
            "title": ok.manifest.title, "version": ok.manifest.version,
            "publisher_name": ok.publisher.name, "publisher": ok.publisher.fingerprint, "publisher_short": fingerprint_short(&ok.publisher.fingerprint),
            "profiles": profiles, "refused": refused, "installable": refused == 0,
        })
        .to_string();
        // SAFETY: `buf` is valid for `cap` bytes by contract.
        unsafe { fill(buf, cap, &json) }
    })
}

/// Verifies `pack_path` against `trusted` again, installs it under `<docs>/profile-packs` (all or nothing: a newer profile already installed refuses the whole
/// pack) and records it in `Documents/profile-packs.json`. 0 and the JSON of the record in `buf`, or `IBUILDER_E_PACK_UNTRUSTED` / `IBUILDER_E_PACK` with the
/// reason.
///
/// # Safety
/// Every string is NUL-terminated (`trusted` may be NULL); `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_profiles_install(
    docs: *const c_char,
    trusted: *const c_char,
    pack_path: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(docs), Some(pack)) = (unsafe { cstr(docs) }, unsafe { cstr(pack_path) }) else {
            return E_BAD_ARG;
        };
        if cap < 0 || (buf.is_null() && cap > 0) {
            return E_BAD_ARG;
        }
        // SAFETY: NULL or NUL-terminated by contract.
        let trusted = unsafe { cstr(trusted) };
        let ok = match verify(&pack, trusted.as_deref()) {
            Ok(ok) => ok,
            // SAFETY: `buf` is valid for `cap` bytes by contract.
            Err((code, why)) => return unsafe { refuse(buf, cap, code, why) },
        };
        match hc_ota::install_trusted(Path::new(&docs), &ok, crate::host::now()) {
            Ok(done) => {
                let json = serde_json::to_string(&done.record).unwrap_or_default();
                // SAFETY: as above.
                unsafe { fill(buf, cap, &json) };
                0
            }
            // SAFETY: as above.
            Err(e) => unsafe { refuse(buf, cap, E_PACK, e.to_string()) },
        }
    })
}

/// The installed packs, newest first, as JSON (`{"packs":[{"title","version","publisher_name","publisher","installed","profiles":[...]}]}`). Returns the length the text needs.
///
/// # Safety
/// `docs` is NUL-terminated; `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_profiles_installed(
    docs: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let Some(docs) = (unsafe { cstr(docs) }) else {
            return E_BAD_ARG;
        };
        if cap < 0 || (buf.is_null() && cap > 0) {
            return E_BAD_ARG;
        }
        let json = serde_json::json!({ "packs": hc_ota::registry(Path::new(&docs)) }).to_string();
        // SAFETY: `buf` is valid for `cap` bytes by contract.
        unsafe { fill(buf, cap, &json) }
    })
}

// ---- JKSV ---------------------------------------------------------------------------------------------------------------------------

/// Names JKSV (or a Mac) leaves in a zip that are not part of a save.
fn skipped(rel: &str) -> bool {
    rel.starts_with("__MACOSX/")
        || rel
            .rsplit('/')
            .next()
            .is_some_and(|n| n == ".DS_Store" || n.starts_with("._"))
}

fn files_under(root: &Path) -> io::Result<Vec<(String, PathBuf)>> {
    fn walk(dir: &Path, rel: &str, out: &mut Vec<(String, PathBuf)>) -> io::Result<()> {
        let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<io::Result<_>>()?;
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            let rel = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            let t = e.file_type()?;
            if t.is_symlink() {
                continue; // a save never holds one; never follow one out of the folder
            }
            if t.is_dir() {
                walk(&e.path(), &rel, out)?;
            } else if t.is_file() && !skipped(&rel) {
                out.push((rel, e.path()));
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(root, "", &mut out)?;
    Ok(out)
}

/// A JKSV zip of `save_dir` at `zip_path`: the save's files at the root of the archive, written to `<zip>.part` and renamed. Returns (files, bytes).
pub fn jksv_export(save_dir: &Path, zip_path: &Path) -> io::Result<(u64, u64)> {
    let files = files_under(save_dir).map_err(|e| {
        io::Error::new(e.kind(), format!("la sauvegarde n'a pas pu être lue : {e}"))
    })?;
    if files.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "aucune sauvegarde à exporter : le jeu n'a encore rien enregistré",
        ));
    }
    if let Some(p) = zip_path.parent() {
        fs::create_dir_all(p)?;
    }
    let part = {
        let mut n = zip_path.as_os_str().to_owned();
        n.push(".part");
        PathBuf::from(n)
    };
    let written = (|| -> io::Result<u64> {
        let mut z = ZipWriter::new(BufWriter::with_capacity(1 << 20, File::create(&part)?));
        let mut bytes = 0u64;
        for (rel, path) in &files {
            let mut f = File::open(path)?;
            let meta = f.metadata()?;
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            // single pass for a large save (the CRC patched in place; `BufWriter<File>` seeks)
            z.add_seekable(
                rel,
                0o100644,
                mtime,
                Content::File {
                    reader: &mut f,
                    len: meta.len(),
                },
                &mut |_| {},
            )?;
            bytes += meta.len();
        }
        let mut w = z.finish()?;
        w.flush()?;
        w.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        Ok(bytes)
    })();
    match written {
        Ok(bytes) => {
            fs::rename(&part, zip_path)?;
            Ok((files.len() as u64, bytes))
        }
        Err(e) => {
            let _ = fs::remove_file(&part);
            Err(e)
        }
    }
}

/// Where an archive entry lands under `dest`, or why it must not: a name that leaves the folder (absolute, `..`, a drive, a NUL) is refused, never cleaned up.
fn safe_target(dest: &Path, name: &str) -> io::Result<PathBuf> {
    let bad = |why: &str| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("ce zip nomme un fichier hors de la sauvegarde ({why}) : {name}"),
        )
    };
    if name.contains('\0') {
        return Err(bad("octet nul"));
    }
    let norm = name.replace('\\', "/");
    let mut out = dest.to_path_buf();
    for c in Path::new(&norm).components() {
        match c {
            Component::Normal(p) => out.push(p),
            Component::CurDir => {}
            _ => return Err(bad("chemin absolu ou « .. »")),
        }
    }
    if out == dest {
        return Err(bad("nom vide"));
    }
    Ok(out)
}

/// Sums ZIP member uncompressed sizes without wrapping `u64` (a ZIP64 archive whose entries overflow `u64` must never bypass the 4 GiB cap).
fn jksv_checked_total<I: IntoIterator<Item = u64>>(sizes: I) -> u64 {
    sizes
        .into_iter()
        .try_fold(0u64, |acc, s| acc.checked_add(s))
        .unwrap_or(u64::MAX)
}

/// Reads a JKSV backup (a `.zip`, or a folder of the save's files) into the new folder `dest` (it must not exist or be empty). Returns (files, bytes).
pub fn jksv_import(source: &Path, dest: &Path) -> io::Result<(u64, u64)> {
    if dest.exists() && fs::read_dir(dest)?.next().is_some() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "le dossier de réception n'est pas vide",
        ));
    }
    fs::create_dir_all(dest)?;
    let done = (|| -> io::Result<(u64, u64)> {
        let (mut files, mut bytes) = (0u64, 0u64);
        if source.is_dir() {
            for (rel, path) in files_under(source)? {
                let to = safe_target(dest, &rel)?;
                if let Some(p) = to.parent() {
                    fs::create_dir_all(p)?;
                }
                bytes += fs::copy(&path, &to)?;
                files += 1;
            }
        } else {
            let mut zip = ibuilder_mods::zip::Zip::open(source)?;
            let total = jksv_checked_total(zip.members.iter().map(|m| m.size));
            if total > 4 << 30 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "ce zip est bien trop gros pour une sauvegarde (plus de 4 Gio)",
                ));
            }
            for i in 0..zip.members.len() {
                let name = zip.members[i].name.replace('\\', "/");
                if name.ends_with('/') || skipped(&name) {
                    continue;
                }
                if name.contains('\u{fffd}') {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "ce zip a un nom de fichier illisible (il n'est pas en UTF-8), utilise un dossier : {name}"
                        ),
                    ));
                }
                let to = safe_target(dest, &name)?;
                if let Some(p) = to.parent() {
                    fs::create_dir_all(p)?;
                }
                let mut out = BufWriter::new(File::create(&to)?);
                bytes += zip.extract(i, &mut out)?;
                out.flush()?;
                files += 1;
            }
        }
        if files == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ce zip ne contient aucune sauvegarde",
            ));
        }
        Ok((files, bytes))
    })();
    if done.is_err() {
        let _ = fs::remove_dir_all(dest);
    }
    done
}

/// JKSV export: the files of `save_dir` as a zip at `zip_path`. 0 and `files=N bytes=M` in `buf`, or `IBUILDER_E_IO` with the reason (also in `ibuilder_last_error()`).
///
/// # Safety
/// Every string is NUL-terminated; `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_jksv_export(
    save_dir: *const c_char,
    zip_path: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(save), Some(zip)) = (unsafe { cstr(save_dir) }, unsafe { cstr(zip_path) }) else {
            return E_BAD_ARG;
        };
        if cap < 0 || (buf.is_null() && cap > 0) {
            return E_BAD_ARG;
        }
        match jksv_export(Path::new(&save), Path::new(&zip)) {
            Ok((files, bytes)) => {
                // SAFETY: `buf` is valid for `cap` bytes by contract.
                unsafe { fill(buf, cap, &format!("files={files} bytes={bytes}")) };
                0
            }
            // SAFETY: as above.
            Err(e) => unsafe { refuse(buf, cap, E_IO, format!("export JKSV : {e}")) },
        }
    })
}

/// JKSV import: a JKSV zip or folder (`source`) read into the new folder `dest_dir`. 0 and `files=N bytes=M` in `buf`, or `IBUILDER_E_IO` with the reason; on failure `dest_dir` is removed.
///
/// # Safety
/// Every string is NUL-terminated; `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_jksv_import(
    source: *const c_char,
    dest_dir: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(src), Some(dest)) = (unsafe { cstr(source) }, unsafe { cstr(dest_dir) }) else {
            return E_BAD_ARG;
        };
        if cap < 0 || (buf.is_null() && cap > 0) {
            return E_BAD_ARG;
        }
        match jksv_import(Path::new(&src), Path::new(&dest)) {
            Ok((files, bytes)) => {
                // SAFETY: `buf` is valid for `cap` bytes by contract.
                unsafe { fill(buf, cap, &format!("files={files} bytes={bytes}")) };
                0
            }
            // SAFETY: as above.
            Err(e) => unsafe { refuse(buf, cap, E_IO, format!("import JKSV : {e}")) },
        }
    })
}

/// A pack every version of the app reads, written without telling anyone: what the NAS sync sends.
const PLAIN: WriteOpts<'static> = WriteOpts {
    compress: false,
    cancelled: &|| false,
    progress: &|_, _| {},
};

fn shader_pack_export(
    docs: &Path,
    title_id: &str,
    profile: &str,
    out_tar: &Path,
    opts: &WriteOpts<'_>,
) -> io::Result<()> {
    let tid = title_id.trim().to_uppercase();
    if tid.len() != 16 || !tid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "identifiant de titre invalide",
        ));
    }
    // the cache profile is one folder name of Documents/shaders: a separator, `..` or an absolute path would take the files of anywhere else into the archive
    if profile.contains(['/', '\\', '\0']) || profile == ".." || profile == "." {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "profil de cache invalide",
        ));
    }
    let shaders_root = docs.join("shaders");
    let candidate_profile = (!profile.is_empty()).then(|| shaders_root.join(profile).join(&tid));
    let candidate_root = shaders_root.join(&tid);
    let src_dir = candidate_profile
        .filter(|p| p.is_dir())
        .or_else(|| candidate_root.is_dir().then_some(candidate_root))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("aucun pack de shaders pour {tid}"),
            )
        })?;
    let has_pack_content = src_dir.join("shader_map.tsv").is_file()
        || fs::read_dir(&src_dir)?.flatten().any(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with("b-") && n.ends_with(".img")
        })
        // a game drawn through the host's GL / Vulkan layer: its pack is `vk/` or `gl/` with their table, no `b-*.img`
        || ibuilder_pipeline::layers::layer_of(&src_dir).is_some();
    if !has_pack_content {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("le dossier {tid} ne contient pas encore de bibliothèque de shaders"),
        ));
    }

    ibuilder_pipeline::packtar::write_pack(&src_dir, &tid, out_tar, opts)
}

/// Export a built game's shader pack (`<TID>/...`) to `out_tar_path` atomically.
///
/// # Safety
/// Every pointer is a valid NUL-terminated UTF-8 string; `err` is NULL or valid for `err_cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_shader_pack_export(
    documents_dir: *const c_char,
    title_id: *const c_char,
    cache_profile: *const c_char,
    out_tar_path: *const c_char,
    err: *mut c_char,
    err_cap: c_int,
) -> c_int {
    // SAFETY: the caller's contract, passed on.
    unsafe {
        pack_export_c(
            documents_dir,
            title_id,
            cache_profile,
            out_tar_path,
            err,
            err_cap,
            &PLAIN,
        )
    }
}

/// `ibuilder_shader_pack_export` for a person who waits: the pack's big files are compressed (`packtar`), `progress` (NULL, or two `int64`: bytes read, bytes
/// in all) is kept up to date, and setting `*cancel` (NULL, or an `int`) to 1 stops it inside a file: `IBUILDER_E_CANCELLED`, no file left. A second export of
/// the same archive while the first runs is refused.
///
/// # Safety
/// As `ibuilder_shader_pack_export`; `cancel` and `progress` as above, valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_shader_pack_share(
    documents_dir: *const c_char,
    title_id: *const c_char,
    cache_profile: *const c_char,
    out_tar_path: *const c_char,
    cancel: *mut c_int,
    progress: *mut i64,
    err: *mut c_char,
    err_cap: c_int,
) -> c_int {
    use std::sync::atomic::{AtomicI32, AtomicI64, Ordering};
    // SAFETY: NULL, or valid and aligned for the call by contract; only read and written atomically here.
    let cancelled =
        || !cancel.is_null() && unsafe { AtomicI32::from_ptr(cancel) }.load(Ordering::Relaxed) != 0;
    let tell = |done: u64, total: u64| {
        if !progress.is_null() {
            // SAFETY: as above, two `int64`.
            unsafe {
                AtomicI64::from_ptr(progress.add(1)).store(total as i64, Ordering::Relaxed);
                AtomicI64::from_ptr(progress).store(done as i64, Ordering::Relaxed);
            }
        }
    };
    // SAFETY: the caller's contract, passed on.
    unsafe {
        pack_export_c(
            documents_dir,
            title_id,
            cache_profile,
            out_tar_path,
            err,
            err_cap,
            &WriteOpts {
                compress: true,
                cancelled: &cancelled,
                progress: &tell,
            },
        )
    }
}

/// The room the shader pack at `tar_path` takes once unpacked (a packed one is far smaller than that), read from its headers; `IBUILDER_E_IO` when it is not a whole pack.
///
/// # Safety
/// `tar_path` is a NUL-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_shader_pack_unpacked_size(tar_path: *const c_char) -> i64 {
    guard(E_PANIC as i64, || {
        // SAFETY: NUL-terminated by contract.
        let Some(p) = (unsafe { cstr(tar_path) }) else {
            return E_BAD_ARG as i64;
        };
        match ibuilder_pipeline::packtar::unpacked_size(Path::new(&p)) {
            Ok(n) => i64::try_from(n).unwrap_or(i64::MAX),
            Err(e) => {
                set_error(format!("shader pack : {e}"));
                E_IO as i64
            }
        }
    })
}

/// Whether installing the pack `tar_path` over the game's pack folder `pack_dir` is refused, for this app's `shader_chain`: 1 when it was made by another version of the app and the library in
/// place is the one this app's engine reads (the reason is `ibuilder_last_error`'s), 0 when it can be installed, `IBUILDER_E_BAD_ARG` for a NULL.
///
/// # Safety
/// The strings are NULL or NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_shader_pack_refused(
    tar_path: *const c_char,
    pack_dir: *const c_char,
    shader_chain: *const c_char,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: the contract above.
        let (Some(tar), Some(dir), Some(chain)) =
            (unsafe { (cstr(tar_path), cstr(pack_dir), cstr(shader_chain)) })
        else {
            return E_BAD_ARG;
        };
        if chain.is_empty() {
            return 0;
        }
        match ibuilder_pipeline::shaderpack::replaces_library_of(
            &chain,
            Path::new(&tar),
            Path::new(&dir),
        ) {
            Some(why) => {
                set_error(format!("shader pack : {why}"));
                1
            }
            None => 0,
        }
    })
}

/// # Safety
/// As `ibuilder_shader_pack_export`.
unsafe fn pack_export_c(
    documents_dir: *const c_char,
    title_id: *const c_char,
    cache_profile: *const c_char,
    out_tar_path: *const c_char,
    err: *mut c_char,
    err_cap: c_int,
    opts: &WriteOpts<'_>,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(docs), Some(tid), Some(out)) = (
            unsafe { cstr(documents_dir) },
            unsafe { cstr(title_id) },
            unsafe { cstr(out_tar_path) },
        ) else {
            return E_BAD_ARG;
        };
        // SAFETY: optional NUL-terminated profile dir.
        let prof = unsafe { cstr(cache_profile) }.unwrap_or_default();
        if err_cap < 0 || (err.is_null() && err_cap > 0) {
            return E_BAD_ARG;
        }
        match shader_pack_export(Path::new(&docs), &tid, &prof, Path::new(&out), opts) {
            Ok(()) => {
                // SAFETY: `err` is valid for `err_cap` bytes.
                unsafe { fill(err, err_cap, "") };
                0
            }
            // SAFETY: `err` is valid for `err_cap` bytes.
            Err(e) if e.kind() == io::ErrorKind::Interrupted => unsafe {
                refuse(err, err_cap, crate::E_CANCELLED, e.to_string())
            },
            // SAFETY: as above.
            Err(e) => unsafe { refuse(err, err_cap, E_IO, format!("export shader pack : {e}")) },
        }
    })
}

/// The pipeline context the player's pack calls need: Documents, the cache profile folder as `shader_packs`, the host's shader chain.
fn pack_ctx(
    docs: &Path,
    profile: &str,
    chain: &str,
) -> Result<
    (
        ibuilder_pipeline::ctx::Ctx,
        std::sync::Arc<ibuilder_pipeline::log::MemLog>,
    ),
    String,
> {
    if profile.contains(['/', '\\', '\0']) || profile == ".." || profile == "." {
        return Err("profil de cache invalide".into());
    }
    let log = ibuilder_pipeline::log::MemLog::new();
    let mut ctx = ibuilder_pipeline::ctx::Ctx::builder(docs)
        .log(log.clone())
        .build();
    ctx.shader_packs = if profile.is_empty() {
        docs.join("shaders")
    } else {
        docs.join("shaders").join(profile)
    };
    ctx.cfg.set("shader_chain", chain);
    Ok((ctx, log))
}

/// What a game's shader library is in this app's Documents, nothing written: `ready`, `tar` (a `<id>.shaders.tar` waits for `ibuilder_shader_pack_install`) or
/// `missing` (contract: `ibuilder.h`). Returns 0 and the word in `buf`.
///
/// # Safety
/// Every string is NUL-terminated (`cache_profile` and `shader_chain` may be NULL); `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_shader_pack_state(
    documents_dir: *const c_char,
    title_id: *const c_char,
    cache_profile: *const c_char,
    shader_chain: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(docs), Some(tid)) = (unsafe { cstr(documents_dir) }, unsafe { cstr(title_id) })
        else {
            return E_BAD_ARG;
        };
        // SAFETY: optional NUL-terminated strings.
        let (prof, chain) = unsafe {
            (
                cstr(cache_profile).unwrap_or_default(),
                cstr(shader_chain).unwrap_or_default(),
            )
        };
        if cap < 0 || (buf.is_null() && cap > 0) {
            return E_BAD_ARG;
        }
        let tid = tid.trim().to_uppercase();
        if tid.len() != 16 || !tid.bytes().all(|b| b.is_ascii_hexdigit()) {
            // SAFETY: `buf` is valid for `cap` bytes.
            return unsafe { refuse(buf, cap, E_BAD_ARG, "identifiant de titre invalide".into()) };
        }
        match pack_ctx(Path::new(&docs), &prof, &chain) {
            Ok((ctx, _)) => {
                use ibuilder_pipeline::shaderpack::{LibraryState, library_state};
                let word = match library_state(&ctx, &tid) {
                    LibraryState::Ready => "ready",
                    LibraryState::TarWaiting => "tar",
                    LibraryState::Missing => "missing",
                };
                // SAFETY: `buf` is valid for `cap` bytes.
                unsafe { fill(buf, cap, word) };
                0
            }
            // SAFETY: `buf` is valid for `cap` bytes.
            Err(e) => unsafe { refuse(buf, cap, E_BAD_ARG, e) },
        }
    })
}

/// Unpacks the `<id>.shaders.tar` waiting in Documents into `Documents/shaders/<cache_profile>/<id>` (the same `install_shader_packs` the boot runs). Slow for
/// a big library (11 GB for Ocarina of Time): call it off the main thread. Returns 0 when the library is there afterwards, else `IBUILDER_E_IO` with the
/// reasons in `err`, the tar left in place.
///
/// # Safety
/// Every string is NUL-terminated (`cache_profile` and `shader_chain` may be NULL); `err` is NULL or valid for `err_cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_shader_pack_install(
    documents_dir: *const c_char,
    title_id: *const c_char,
    cache_profile: *const c_char,
    shader_chain: *const c_char,
    err: *mut c_char,
    err_cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(docs), Some(tid)) = (unsafe { cstr(documents_dir) }, unsafe { cstr(title_id) })
        else {
            return E_BAD_ARG;
        };
        // SAFETY: optional NUL-terminated strings.
        let (prof, chain) = unsafe {
            (
                cstr(cache_profile).unwrap_or_default(),
                cstr(shader_chain).unwrap_or_default(),
            )
        };
        if err_cap < 0 || (err.is_null() && err_cap > 0) {
            return E_BAD_ARG;
        }
        let tid = tid.trim().to_uppercase();
        if tid.len() != 16 || !tid.bytes().all(|b| b.is_ascii_hexdigit()) {
            // SAFETY: `err` is valid for `err_cap` bytes.
            return unsafe {
                refuse(
                    err,
                    err_cap,
                    E_BAD_ARG,
                    "identifiant de titre invalide".into(),
                )
            };
        }
        let (ctx, log) = match pack_ctx(Path::new(&docs), &prof, &chain) {
            Ok(c) => c,
            // SAFETY: `err` is valid for `err_cap` bytes.
            Err(e) => return unsafe { refuse(err, err_cap, E_BAD_ARG, e) },
        };
        use ibuilder_pipeline::shaderpack::{LibraryState, install_shader_packs, library_state};
        let had_tar = library_state(&ctx, &tid) == LibraryState::TarWaiting;
        install_shader_packs(&ctx);
        if library_state(&ctx, &tid) == LibraryState::Ready {
            // SAFETY: `err` is valid for `err_cap` bytes.
            unsafe { fill(err, err_cap, "") };
            return 0;
        }
        let why = log
            .lines()
            .into_iter()
            .rev()
            .find(|l| l.starts_with("shader pack") && !l.contains(" installed into "))
            .unwrap_or_else(|| {
                if had_tar {
                    "le pack n'a pas de bibliothèque de la chaîne de cette app".to_string()
                } else {
                    format!("aucun fichier {tid}.shaders.tar dans les Documents de cette app")
                }
            });
        // SAFETY: `err` is valid for `err_cap` bytes.
        unsafe {
            refuse(
                err,
                err_cap,
                E_IO,
                format!("installation du pack de shaders : {why}"),
            )
        }
    })
}

/// The AIR compiler fingerprint this library links, `""` when it has no stage 3 (built without `real-stages`).
fn linked_air_compiler_fp() -> &'static str {
    #[cfg(feature = "real-stages")]
    {
        ibuilder_cli::air_compiler_fp().unwrap_or("")
    }
    #[cfg(not(feature = "real-stages"))]
    {
        ""
    }
}

/// The text of `ibuilder_shader_pack_sync_key`: `air_fp TAB <fingerprint or empty> LF air_emit TAB <0|1> LF apple10_only TAB <0|1> LF`.
fn sync_key_text(ctx: &ibuilder_pipeline::ctx::Ctx, tid: &str, fp: &str) -> String {
    let air = ibuilder_pipeline::shaderpack::air_emit_wanted_for(ctx, Some(tid));
    let apple10_only = !ibuilder_pipeline::shaderpack::pv_fallback_wanted(ctx);
    format!(
        "air_fp\t{fp}\nair_emit\t{}\napple10_only\t{}\n",
        air as u8, apple10_only as u8
    )
}

/// What makes a game's shader pack this app's, beyond its title, chain and cache profile: the AIR compiler fingerprint (`air_fp`, empty without stage 3: the
/// app then shares nothing) and whether stage 3 would build the library as AIR (`air_emit`, its own `air_emit_wanted`). The app's NAS sync keys its folders on
/// both. Writes nothing.
///
/// # Safety
/// Every string is NUL-terminated; `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_shader_pack_sync_key(
    documents_dir: *const c_char,
    title_id: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(docs), Some(tid)) = (unsafe { cstr(documents_dir) }, unsafe { cstr(title_id) })
        else {
            return E_BAD_ARG;
        };
        if cap < 0 || (buf.is_null() && cap > 0) {
            return E_BAD_ARG;
        }
        let tid = tid.trim().to_uppercase();
        if tid.len() != 16 || !tid.bytes().all(|b| b.is_ascii_hexdigit()) {
            // SAFETY: `buf` is valid for `cap` bytes.
            return unsafe { refuse(buf, cap, E_BAD_ARG, "identifiant de titre invalide".into()) };
        }
        match pack_ctx(Path::new(&docs), "", "") {
            // SAFETY: `buf` is valid for `cap` bytes.
            Ok((ctx, _)) => unsafe {
                fill(
                    buf,
                    cap,
                    &sync_key_text(&ctx, &tid, linked_air_compiler_fp()),
                )
            },
            // SAFETY: `buf` is valid for `cap` bytes.
            Err(e) => unsafe { refuse(buf, cap, E_BAD_ARG, e) },
        }
    })
}

/// `ibuilder_dump_inspect`: inspects an unpacked console dump or Switch 2 KaiDump folder
/// (`base/`, `updates/<ver>/`, `dlc/`, flat `exefs/`+`romfs/`, or `game_switch1/`+`game_switch2/`)
/// and writes `key=value\n` lines (`title_id`, `updates`, `dlc_count`, `kaidump`) into `buf`.
/// Returns the length needed (>= 0) on success, or `E_BAD_ARG` / `E_IO` if not a valid dump.
///
/// # Safety
/// `dump_dir` is a NUL-terminated UTF-8 path; `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_dump_inspect(
    dump_dir: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let Some(dir) = (unsafe { cstr(dump_dir) }) else {
            return E_BAD_ARG;
        };
        if cap < 0 || (buf.is_null() && cap > 0) {
            return E_BAD_ARG;
        }
        #[cfg(feature = "real-stages")]
        {
            match ibuilder_cli::adapters::inspect_dump(Path::new(&dir)) {
                // SAFETY: `buf` is valid for `cap` bytes.
                Ok(text) => unsafe { fill(buf, cap, &text) },
                // SAFETY: `buf` is valid for `cap` bytes.
                Err(e) => unsafe { refuse(buf, cap, E_IO, e) },
            }
        }
        #[cfg(not(feature = "real-stages"))]
        {
            let _ = dir;
            // SAFETY: `buf` is valid for `cap` bytes.
            unsafe {
                refuse(
                    buf,
                    cap,
                    E_IO,
                    "unpacked dump reader is not enabled in this build".into(),
                )
            }
        }
    })
}

#[cfg(test)]
mod shader_pack_sync_key_tests {
    use super::*;
    use std::ffi::CString;

    fn key(docs: &Path, tid: &str) -> (c_int, String) {
        let (d, t) = (
            CString::new(docs.to_str().unwrap()).unwrap(),
            CString::new(tid).unwrap(),
        );
        let mut buf = vec![0 as c_char; 256];
        // SAFETY: NUL-terminated strings, a buffer of 256 bytes.
        let rc =
            unsafe { ibuilder_shader_pack_sync_key(d.as_ptr(), t.as_ptr(), buf.as_mut_ptr(), 256) };
        // SAFETY: `fill` NUL-terminates inside the buffer.
        let text = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        (rc, text)
    }

    #[test]
    fn the_sync_key_follows_the_game_setting_stage_three_reads_and_refuses_a_bad_title() {
        let root = std::env::temp_dir().join(format!("ibffi-synckey-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let tid = "0100ABCDEF012000";
        let game = root.join("games").join(tid);
        fs::create_dir_all(&game).unwrap();
        let fp = linked_air_compiler_fp();
        // no row of the game: the next sources decide, exactly as stage 3's `air_emit_wanted` hears them (asked in lower case, answered for the title)
        let (rc, text) = key(&root, &tid.to_lowercase());
        assert_eq!(rc as usize, text.len());
        let (pctx, _) = pack_ctx(&root, "", "").unwrap();
        let want = ibuilder_pipeline::shaderpack::air_emit_wanted_for(&pctx, Some(tid));
        let apple10 = !ibuilder_pipeline::shaderpack::pv_fallback_wanted(&pctx);
        assert_eq!(
            text,
            format!(
                "air_fp\t{fp}\nair_emit\t{}\napple10_only\t{}\n",
                want as u8, apple10 as u8
            )
        );
        // the game's own row wins (the first yes-or-no one, a comment and an `auto` skipped)
        fs::write(
            game.join("settings.tsv"),
            "# c\nair_emit\tauto\nair_emit\toff\nair_emit\t1\n",
        )
        .unwrap();
        assert_eq!(
            key(&root, tid).1,
            format!(
                "air_fp\t{fp}\nair_emit\t0\napple10_only\t{}\n",
                apple10 as u8
            )
        );
        fs::write(game.join("settings.tsv"), "air_emit\tyes\n").unwrap();
        assert_eq!(
            key(&root, tid).1,
            format!(
                "air_fp\t{fp}\nair_emit\t1\napple10_only\t{}\n",
                apple10 as u8
            )
        );
        // a title id that is not 16 hex digits never reaches a path
        let (rc, text) = key(&root, "../../etc/passwd");
        assert_eq!(rc, E_BAD_ARG);
        assert!(text.contains("identifiant"), "{text}");
        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod shader_pack_export_tests {
    use super::*;
    use ibuilder_pipeline::ctx::CtxBuilder;
    use ibuilder_pipeline::shaderpack::install_shader_packs;
    use std::ffi::CString;

    #[test]
    fn a_layer_pack_exports_and_a_cancelled_export_leaves_no_file() {
        let root = std::env::temp_dir().join(format!("ibffi-spexp-layer-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let tid = "0400486024DEC001";
        let pack = root.join("docs/shaders").join(tid);
        fs::create_dir_all(pack.join("vk")).unwrap();
        fs::write(pack.join("vk/vk_shaders.tsv"), "x\n").unwrap();
        let out = root.join("out.tar");
        // a GL / Vulkan layer pack (no shader_map.tsv, no b-*.img) is a library too
        shader_pack_export(&root.join("docs"), tid, "", &out, &PLAIN).unwrap();
        assert!(out.is_file());
        fs::remove_file(&out).unwrap();
        // « Annuler l'export »: no tar, no .part
        let r = shader_pack_export(
            &root.join("docs"),
            tid,
            "",
            &out,
            &WriteOpts {
                cancelled: &|| true,
                ..PLAIN
            },
        );
        assert_eq!(r.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert!(!out.exists());
        assert!(!root.join("out.tar.part").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn the_export_refuses_a_profile_that_leaves_the_shaders_folder_and_skips_symbolic_links() {
        let root = std::env::temp_dir().join(format!("ibffi-spexp-trav-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let tid = "0400486024DEC000";
        let pack = root.join("docs/shaders").join(tid);
        fs::create_dir_all(&pack).unwrap();
        fs::write(pack.join("shader_map.tsv"), "package\n").unwrap();
        let secret = root.join("secret.txt");
        fs::write(&secret, b"PRIVATE").unwrap();
        std::os::unix::fs::symlink(&secret, pack.join("link.txt")).unwrap();
        let out = root.join("out.tar");
        for bad in ["..", "../x", "/etc", "a/b", "."] {
            let r = shader_pack_export(&root.join("docs"), tid, bad, &out, &PLAIN);
            assert_eq!(r.unwrap_err().kind(), io::ErrorKind::InvalidInput, "{bad}");
            assert!(!out.exists());
        }
        shader_pack_export(&root.join("docs"), tid, "", &out, &PLAIN).unwrap();
        let mut names = Vec::new();
        let mut ar = tar::Archive::new(File::open(&out).unwrap());
        for e in ar.entries().unwrap() {
            names.push(e.unwrap().path().unwrap().to_string_lossy().into_owned());
        }
        assert_eq!(
            names,
            vec![format!("{tid}/shader_map.tsv")],
            "the link is not in it"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn exported_tar_installs_cleanly_via_install_shader_packs() {
        let root = std::env::temp_dir().join(format!("ibffi-spexp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let docs1 = root.join("docs1");
        let docs2 = root.join("docs2");
        let tid = "0400486024DEC000";
        let pack_dir = docs1.join("shaders").join("classic_v1").join(tid);
        fs::create_dir_all(&pack_dir).unwrap();
        fs::write(
            pack_dir.join("shader_map.tsv"),
            "package\tindex\tstage\tdm_ctl_sha16\tsource\n",
        )
        .unwrap();
        fs::write(pack_dir.join("b-ce42b3f44d72.img"), b"DMLIB").unwrap();

        let tar_out = docs2.join(format!("{tid}.shaders.tar"));
        fs::create_dir_all(&docs2).unwrap();
        let c_docs = CString::new(docs1.to_string_lossy().as_ref()).unwrap();
        let c_tid = CString::new(tid).unwrap();
        let c_prof = CString::new("classic_v1").unwrap();
        let c_out = CString::new(tar_out.to_string_lossy().as_ref()).unwrap();
        let mut err = [0 as c_char; 256];
        let rc = unsafe {
            ibuilder_shader_pack_export(
                c_docs.as_ptr(),
                c_tid.as_ptr(),
                c_prof.as_ptr(),
                c_out.as_ptr(),
                err.as_mut_ptr(),
                err.len() as c_int,
            )
        };
        assert_eq!(rc, 0);
        assert!(tar_out.is_file());

        let ctx = CtxBuilder::new(&docs2).bundle(root.join("bundle")).build();
        let installed = install_shader_packs(&ctx);
        assert_eq!(installed, vec![tid.to_string()]);
        assert!(
            docs2
                .join("shaders")
                .join(tid)
                .join("b-ce42b3f44d72.img")
                .is_file()
        );
        let _ = fs::remove_dir_all(&root);
    }

    fn word(rc: c_int, buf: &[c_char]) -> (c_int, String) {
        // SAFETY: the buffer was zeroed and filled by `fill`, NUL-terminated.
        let s = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) };
        (rc, s.to_string_lossy().into_owned())
    }

    /// An export « sans les shaders »: the main app's `<id>.shaders.tar` is put in the player's Documents; `state` says `tar`, `install` unpacks it into the player's
    /// writable `Documents/shaders/<profile>/<id>`, and `state` says `ready` (and `missing` for a library of another chain).
    #[test]
    fn a_player_without_shaders_installs_the_main_apps_tar_into_its_cache_profile() {
        let root = std::env::temp_dir().join(format!("ibffi-spinst-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (docs1, docs2) = (root.join("docs1"), root.join("docs2"));
        let tid = "0100DFA027504000";
        let pack_dir = docs1.join("shaders/classic_v1").join(tid);
        fs::create_dir_all(&pack_dir).unwrap();
        fs::write(
            pack_dir.join("shader_map.tsv"),
            "package\tindex\tstage\tdm_ctl_sha16\tsource\na\t0\tv\tx\ty\n",
        )
        .unwrap();
        fs::write(pack_dir.join("b-ce42b3f44d72.img"), b"DMLIB").unwrap();
        fs::create_dir_all(&docs2).unwrap();
        shader_pack_export(
            &docs1,
            tid,
            "classic_v1",
            &docs2.join(format!("{tid}.shaders.tar")),
            &WriteOpts {
                compress: true,
                ..PLAIN
            },
        )
        .unwrap();

        let c = |s: &str| CString::new(s).unwrap();
        let (cd, ct, cp) = (c(docs2.to_str().unwrap()), c(tid), c("classic_v1"));
        let (chain, other) = (c("ce42b3f44d72"), c("aaaaaaaaaaaa"));
        let state = |chain: &CString| {
            let mut buf = [0 as c_char; 64];
            // SAFETY: valid NUL-terminated strings and a 64-byte buffer.
            let rc = unsafe {
                ibuilder_shader_pack_state(
                    cd.as_ptr(),
                    ct.as_ptr(),
                    cp.as_ptr(),
                    chain.as_ptr(),
                    buf.as_mut_ptr(),
                    64,
                )
            };
            word(rc, &buf)
        };
        let install = |chain: &CString| {
            let mut buf = [0 as c_char; 512];
            // SAFETY: valid NUL-terminated strings and a 512-byte buffer.
            let rc = unsafe {
                ibuilder_shader_pack_install(
                    cd.as_ptr(),
                    ct.as_ptr(),
                    cp.as_ptr(),
                    chain.as_ptr(),
                    buf.as_mut_ptr(),
                    512,
                )
            };
            word(rc, &buf)
        };
        assert_eq!(state(&chain), (0, "tar".to_string()));
        // nothing to install into a library of the wrong chain: the pack is unpacked, but the player says it is not usable and keeps the folder for the right app
        let (rc, why) = install(&other);
        assert_ne!(rc, 0, "{why}");
        assert!(why.contains("installation du pack de shaders"), "{why}");
        // the same tar, the right chain
        let (rc, why) = install(&chain);
        assert_eq!((rc, why.as_str()), (0, ""));
        assert!(
            docs2
                .join("shaders/classic_v1")
                .join(tid)
                .join("b-ce42b3f44d72.img")
                .is_file(),
            "in the player's own cache profile folder, not in Documents/shaders/<id>"
        );
        assert!(!docs2.join(format!("{tid}.shaders.tar")).exists());
        assert_eq!(state(&chain), (0, "ready".to_string()));
        assert_eq!(state(&other).1, "missing");
        // a profile that leaves the shaders folder, and a bad title id, are refused
        let bad = c("../x");
        let mut buf = [0 as c_char; 64];
        // SAFETY: as above.
        let rc = unsafe {
            ibuilder_shader_pack_state(
                cd.as_ptr(),
                ct.as_ptr(),
                bad.as_ptr(),
                chain.as_ptr(),
                buf.as_mut_ptr(),
                64,
            )
        };
        assert_eq!(rc, E_BAD_ARG);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn jksv_import_handles_windows_backslash_directory_and_skipped_entries() {
        let root = std::env::temp_dir().join(format!("ibffi-jksv-win-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let zip_path = root.join("win_save.zip");
        {
            let mut z = ZipWriter::new(BufWriter::new(File::create(&zip_path).unwrap()));
            let mut empty = io::Cursor::new(b"".as_slice());
            z.add(
                "subdir\\",
                0o040755,
                0,
                Content::File {
                    reader: &mut empty,
                    len: 0,
                },
                &mut |_| {},
            )
            .unwrap();
            let mut junk = io::Cursor::new(b"junk".as_slice());
            z.add(
                "__MACOSX\\._save.dat",
                0o100644,
                0,
                Content::File {
                    reader: &mut junk,
                    len: 4,
                },
                &mut |_| {},
            )
            .unwrap();
            let mut ds = io::Cursor::new(b"ds".as_slice());
            z.add(
                "subdir\\.DS_Store",
                0o100644,
                0,
                Content::File {
                    reader: &mut ds,
                    len: 2,
                },
                &mut |_| {},
            )
            .unwrap();
            let mut payload = io::Cursor::new(b"SAVE_OK".as_slice());
            z.add(
                "subdir\\save.dat",
                0o100644,
                0,
                Content::File {
                    reader: &mut payload,
                    len: 7,
                },
                &mut |_| {},
            )
            .unwrap();
            let mut w = z.finish().unwrap();
            w.flush().unwrap();
        }
        let dest = root.join("out");
        let (files, bytes) = jksv_import(&zip_path, &dest).unwrap();
        assert_eq!((files, bytes), (1, 7));
        assert_eq!(fs::read(dest.join("subdir/save.dat")).unwrap(), b"SAVE_OK");
        assert!(!dest.join("__MACOSX").exists());
        assert!(!dest.join("subdir/.DS_Store").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn jksv_checked_total_saturates_on_u64_overflow() {
        assert_eq!(jksv_checked_total([10, 20, 30]), 60);
        assert_eq!(jksv_checked_total([u64::MAX - 5, 10]), u64::MAX);
        assert!(jksv_checked_total([1u64 << 63, 1u64 << 63]) > (4 << 30));
    }

    #[test]
    fn sync_key_text_exposes_apple10_only_line() {
        let root = std::env::temp_dir().join(format!(
            "ibffi-synckey-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let ctx = ibuilder_pipeline::ctx::Ctx::builder(&root).build();
        let key = super::sync_key_text(&ctx, "0100AAAA00000000", "abc");
        assert!(key.contains("apple10_only\t"), "got: {key}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
