//! Shader packs and the shader map the engine's host reads at the boot, and what stage 3 needs to know about a library already on disk.
//!
//! A pack (`tools/make_shader_pack.sh` on a Mac) is the game's Switch shaders translated to Metal for THIS app's host (`b-<chain>.img`) and the profile tables
//! the host reads beside the shader map. It is imported as `Documents/<id>.shaders.tar` and unpacked into `Documents/shaders/<id>/`; stage 3 builds the same
//! folder on the device.

use crate::ctx::Ctx;
use crate::seedstore::BuildList;
use crate::tsv::{map_has_rows, map_rows, profile_title_id};
use crate::util::{
    folder_bytes, gib_text, is_dir, is_file, list_names, mtime_secs, read_text, rmtree,
    write_atomic,
};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

pub const SHADER_PACK_SUFFIX: &str = ".shaders.tar";

/// The header-only placeholder `set_shader_map` writes when nothing was derived: an empty map is not an error for the engine (prefetch skips what it has no
/// stage for, and prog_get reports each such shader `[RED] shader <key> is not in the shader map` and skips its draw), a missing file is (DECISIONS trap 23).
pub const SHADER_MAP_HEADER: &str = "# kind: evidence  provisional profile: filled by the shader split (a Vulkan game's SPIR-V shaders go through the Vulkan layer and leave it empty)\npackage\tindex\tstage\tdm_ctl_sha16\tsource\n";

/// The config's `shader_packs=` is where this run's libraries are: `Documents/shaders/<cache profile>`, writable (an app's IPA export clones or unpacks its
/// library there too). Only the legacy bundle layout (`<bundle>/ExportedGame/shaders/<id>`) is read-only: nothing is built or added there.
pub fn use_config_paths(ctx: &mut Ctx) {
    if let Some(packs) = ctx.cfg.get_nonempty("shader_packs") {
        let packs = PathBuf::from(packs);
        if packs != ctx.shader_packs {
            ctx.shader_packs = packs;
            ctx.log(&format!(
                "shader packs: {} ({})",
                ctx.shader_packs.display(),
                if packs_are_the_apps(ctx) {
                    "the app's own, a cache profile under Documents/shaders"
                } else {
                    "an exported game: its library is in its bundle"
                }
            ));
        }
    }
}

/// The packs folder is the app's own, writable one: `Documents/shaders` itself or a cache profile under it (`Documents/shaders/classic_v1`); an exported game's
/// bundle folder is not, and nothing is written there.
///
/// `Path::starts_with` does not resolve `..`, so a path with a `..` component is never accepted. On Apple platforms `/var` and `/tmp` are symlinks into
/// `/private`, and Swift (`FileManager`) and Obj-C (`realpath`) can disagree on the prefix for the same container.
fn normalize_apple_private(p: &Path) -> PathBuf {
    #[cfg(target_vendor = "apple")]
    {
        if let Ok(rest) = p.strip_prefix("/private") {
            let first = rest
                .components()
                .next()
                .and_then(|c| c.as_os_str().to_str());
            if matches!(first, Some("var" | "tmp")) {
                return Path::new("/").join(rest);
            }
        }
    }
    p.to_path_buf()
}

pub fn packs_are_the_apps(ctx: &Ctx) -> bool {
    let packs = normalize_apple_private(&ctx.shader_packs);
    let shaders = normalize_apple_private(&ctx.docs.shaders());
    packs.starts_with(&shaders)
        && !ctx
            .shader_packs
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
}

/// What a game's shader library is, for the player screen: there (a library of this host's chain and its shader map in `ctx.shader_packs/<id>`), waiting
/// as a `<id>.shaders.tar` in Documents (the person put it there; [`install_shader_packs`] unpacks it), or missing: an export « sans les shaders » that was not given its pack.
/// Looks only; writes nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryState {
    Ready,
    TarWaiting,
    Missing,
}

/// [`LibraryState`] of `tid` under `ctx.shader_packs`. With `shader_chain=` in the config the library must be of that chain: a host refuses another one. As at
/// the boot, [`install_shader_packs`] comes first: a waiting `<id>.shaders.tar` replaces the pack, so it is « TarWaiting » even beside a ready pack.
pub fn library_state(ctx: &Ctx, tid: &str) -> LibraryState {
    let tid = tid.to_uppercase();
    let tar = format!("{tid}{SHADER_PACK_SUFFIX}");
    let pack = ctx.shader_packs.join(&tid);
    // (one the install sets aside, made for another engine while the right library is there, or apple10_only on pre-Apple10, changes nothing)
    if packs_are_the_apps(ctx)
        && list_names(ctx.docs.root()).iter().any(|n| {
            n.eq_ignore_ascii_case(&tar)
                && replaces_the_only_library(ctx, &ctx.docs.join(n), &pack).is_none()
                && !(pv_fallback_wanted(ctx) && tar_pack_is_apple10_only(&ctx.docs.join(n)))
        })
    {
        return LibraryState::TarWaiting;
    }
    let chain = ctx.cfg.get_or("shader_chain", "").to_string();
    let has_library = list_names(&pack).iter().any(|n| {
        n.starts_with("b-")
            && (chain.is_empty() || *n == format!("b-{chain}.img") || *n == format!("b-{chain}"))
    });
    if (has_library && map_has_rows(&pack.join("shader_map.tsv")))
        || crate::layers::layer_of(&pack).is_some()
    {
        return LibraryState::Ready;
    }
    LibraryState::Missing
}

/// The library of a built game when it has some, and none of this app's shader chain: an engine put into that game refuses it, and with no ExeFS left it cannot be made again at the boot.
pub fn library_of_another_chain(ctx: &Ctx, tid: &str) -> Option<String> {
    let chain = ctx.cfg.get_nonempty("shader_chain")?;
    let pack = ctx.shader_packs.join(tid.to_uppercase());
    if crate::layers::layer_of(&pack).is_some() {
        return None;
    }
    let own = format!("b-{chain}");
    let mut libraries: Vec<String> = list_names(&pack)
        .into_iter()
        .filter(|n| n.starts_with("b-") && !n.ends_with(".part"))
        .collect();
    if libraries.iter().any(|n| n.trim_end_matches(".img") == own) {
        return None;
    }
    libraries.sort();
    libraries.into_iter().next()
}

/// `_derived_shader_maps`: every `Documents/profile-derived/<id>/shader_map.tsv`, THIS game's first, then the most recently written.
pub fn derived_shader_maps(ctx: &Ctx, profile: Option<&Path>) -> Vec<PathBuf> {
    let root = ctx.docs.profile_derived();
    if !is_dir(&root) {
        return vec![];
    }
    let mut found: Vec<PathBuf> = list_names(&root)
        .into_iter()
        .map(|d| root.join(d).join("shader_map.tsv"))
        .filter(|p| is_file(p))
        .collect();
    let tid = profile.and_then(profile_title_id);
    found.sort_by(|a, b| {
        let key = |p: &PathBuf| {
            let dir = p
                .parent()
                .and_then(|d| d.file_name())
                .map(|n| n.to_string_lossy().to_uppercase())
                .unwrap_or_default();
            (Some(dir) != tid, mtime_secs(p))
        };
        let (ka, kb) = (key(a), key(b));
        ka.0.cmp(&kb.0)
            .then(kb.1.partial_cmp(&ka.1).unwrap_or(std::cmp::Ordering::Equal))
    });
    found
}

/// The map [`set_shader_map`] chooses when the environment names none that exists: the derived folders (this game's first), then the file beside profile.tsv,
/// then Documents itself; the first one WITH ROWS, else the first that exists. Looks only: the prediction of the boot ([`predicted_seed_lines`]) asks it too.
pub fn shader_map_choice(ctx: &Ctx) -> Option<PathBuf> {
    let prof = ctx.cfg.get_nonempty("profile").map(PathBuf::from);
    let mut cands = derived_shader_maps(ctx, prof.as_deref());
    if let Some(p) = &prof {
        cands.push(p.parent().unwrap_or(Path::new("")).join("shader_map.tsv"));
    }
    cands.push(ctx.docs.shader_map());
    let mut seen = Vec::new();
    cands.retain(|c| {
        if seen.contains(c) {
            false
        } else {
            seen.push(c.clone());
            true
        }
    });
    let existing: Vec<&PathBuf> = cands.iter().filter(|p| is_file(p)).collect();
    existing
        .iter()
        .find(|p| map_has_rows(p))
        .or(existing.first())
        .map(|p| (*p).clone())
}

/// Points the engine at the shader map [`shader_map_choice`] names, and says which file that was. Nothing at all: a header-only map is written, because
/// a missing file kills the boot and an empty one only costs a RED line per unpaired shader.
pub fn set_shader_map(ctx: &Ctx) -> PathBuf {
    if let Some(have) = ctx.env.get("DM_NVN_SHMAP").filter(|s| !s.is_empty())
        && is_file(Path::new(&have))
    {
        ctx.log(&format!(
            "shader map: DM_NVN_SHMAP was already set to {have} ({} rows)",
            map_rows(Path::new(&have))
        ));
        return PathBuf::from(have);
    }
    let path = match shader_map_choice(ctx) {
        None => {
            let p = ctx.docs.shader_map();
            if let Err(e) = write_atomic(&p, SHADER_MAP_HEADER.as_bytes()) {
                ctx.log(&format!("shader map: could not write {}: {e}", p.display()));
            }
            ctx.log(&format!(
                "shader map: none was derived, wrote an empty one at {} -- every shader the game uses will be reported [RED] and its draw skipped (dm/gfx/tools/shader_split.py fills it on the Mac)",
                p.display()
            ));
            p
        }
        Some(p) => {
            ctx.log(&format!("shader map: {} ({} rows) -- the engine default (<exe>/../games/<id>/) does not exist on a device", p.display(), map_rows(&p)));
            p
        }
    };
    ctx.env.set("DM_NVN_SHMAP", &path.to_string_lossy());
    path
}

// ---- packs ---------------------------------------------------------------------------------------------------------------------------

struct Member {
    name: String,
    is_dir: bool,
    is_file: bool,
}

const MAX_PACK_MEMBERS: usize = 250_000;
/// What an install leaves free on the disk.
const INSTALL_MARGIN: u64 = 256 << 20;

fn safe_rel_path(rel: &str) -> Option<PathBuf> {
    if rel.is_empty() || rel.starts_with('/') || rel.contains('\\') || rel.contains('\0') {
        return None;
    }
    let mut out = PathBuf::new();
    for seg in rel.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return None;
        }
        out.push(seg);
    }
    Some(out)
}

fn list_members(path: &Path) -> io::Result<Vec<Member>> {
    let file = fs::File::open(path)?;
    let len = file.metadata()?.len();
    let mut ar = tar::Archive::new(file);
    let mut out = Vec::new();
    // from header to header by seeking: a pack of 10 GB is not read to be listed
    for e in ar.entries_with_seek()? {
        if out.len() >= MAX_PACK_MEMBERS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "shader pack has too many members",
            ));
        }
        let e = e?;
        let t = e.header().entry_type();
        crate::packtar::check_inside(e.raw_file_position(), e.header().entry_size()?, len)?;
        if t.is_pax_global_extensions()
            || t.is_pax_local_extensions()
            || t.is_gnu_longname()
            || t.is_gnu_longlink()
        {
            continue;
        }
        let mut name = String::from_utf8_lossy(&e.path_bytes()).into_owned();
        let is_dir = t.is_dir();
        if is_dir {
            name = name.trim_end_matches('/').to_string();
        }
        out.push(Member {
            name,
            is_dir,
            is_file: crate::packtar::is_file_entry(t),
        });
    }
    Ok(out)
}

/// The `.shaders.tar` files `install_shader_packs` goes through, in its order (later ones of the same id replace earlier ones).
fn waiting_pack_tars(ctx: &Ctx) -> Vec<String> {
    list_names(ctx.docs.root())
        .into_iter()
        .filter(|n| n.to_lowercase().ends_with(SHADER_PACK_SUFFIX))
        .collect()
}

fn io_error_is_corrupt(e: &io::Error) -> bool {
    // Any OS-level error (ENOSPC, EACCES, EROFS, EIO, ENOENT, ...) is environmental/transient,
    // even when wrapped by the `tar` crate's `TarError` (whose `kind()` is `Other`).
    if e.raw_os_error().is_some() {
        return false;
    }
    if matches!(
        e.kind(),
        io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
    ) {
        return true;
    }
    let mut cur: Option<&(dyn std::error::Error + 'static)> = e.get_ref().map(|r| r as _);
    while let Some(err) = cur {
        if let Some(ioe) = err.downcast_ref::<io::Error>() {
            if ioe.raw_os_error().is_some() {
                return false;
            }
            if matches!(
                ioe.kind(),
                io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
            ) {
                return true;
            }
        }
        cur = err.source();
    }
    // `tar` 0.4 reports format/truncation errors (bad checksum, truncated block, size overflow,
    // non-numeric header field) as `ErrorKind::Other` with no OS error in the chain.
    e.kind() == io::ErrorKind::Other
}

fn quarantine_pack_tar(ctx: &Ctx, name: &str, path: &Path, reason: &str) {
    let mut bad_name = path.as_os_str().to_owned();
    bad_name.push(".bad");
    let bad_path = PathBuf::from(bad_name);
    let _ = fs::remove_file(&bad_path);
    if fs::rename(path, &bad_path).is_ok() {
        ctx.log(&format!(
            "shader pack {name} could not be installed: {reason} (renamed to {name}.bad)"
        ));
    } else {
        ctx.log(&format!(
            "shader pack {name} could not be installed: {reason}"
        ));
    }
}

/// Why a waiting pack must not take the place of `dest`: it was made by another version of the app (its `b-<chain>.img` are of other chains), and `dest` holds the library this app's engine
/// reads. Installed, the game would have no shaders: to be built again, and in an exported app, which cannot build, not playable at all.
fn replaces_the_only_library(ctx: &Ctx, path: &Path, dest: &Path) -> Option<String> {
    replaces_library_of(ctx.cfg.get_nonempty("shader_chain")?, path, dest)
}

/// The same for the shader chain `chain`: asked by the app when a pack is imported, so that it says it at once instead of announcing a pack the next launch sets aside.
pub fn replaces_library_of(chain: &str, path: &Path, dest: &Path) -> Option<String> {
    let own = format!("b-{chain}.img");
    if !dest.join(&own).is_file() {
        return None;
    }
    let images: Vec<String> = list_members(path)
        .ok()?
        .iter()
        .filter_map(|m| m.name.split('/').nth(1))
        .filter(|n| n.starts_with("b-") && n.ends_with(".img"))
        .map(String::from)
        .collect();
    (!images.is_empty() && !images.contains(&own)).then(|| {
        format!(
            "it holds {} only, made by another version of the app, and the library in place is the one this engine reads ({own})",
            images.join(", ")
        )
    })
}

/// The title id a waiting pack's members all sit under, or why the install refuses the whole pack (`corrupt == true` when the archive itself is corrupt or truncated and should be quarantined; `false` on a layout refusal or transient I/O error).
fn pack_tar_id(name: &str, path: &Path) -> Result<String, (String, bool)> {
    let members = list_members(path).map_err(|e| {
        let corrupt = io_error_is_corrupt(&e);
        (
            format!("shader pack {name} could not be installed: {e}"),
            corrupt,
        )
    })?;
    let mut tops: Vec<String> = members
        .iter()
        .map(|m| m.name.split('/').next().unwrap_or("").to_string())
        .collect();
    tops.sort();
    tops.dedup();
    let bad: Vec<&str> = members
        .iter()
        .filter(|m| {
            m.name.starts_with('/')
                || m.name.contains('\\')
                || m.name.contains('\0')
                || m.name
                    .split('/')
                    .any(|c| c.is_empty() || c == "." || c == "..")
                || !(m.is_file || m.is_dir)
        })
        .map(|m| m.name.as_str())
        .collect();
    if tops.len() != 1 || !bad.is_empty() {
        let what = if bad.is_empty() {
            tops.join(", ").chars().take(120).collect::<String>()
        } else {
            bad.iter().take(3).copied().collect::<Vec<_>>().join(", ")
        };
        return Err((
            format!(
                "shader pack {name} refused: its members must all sit in one <id>/ folder ({what})"
            ),
            false,
        ));
    }
    let tid = tops[0].to_uppercase();
    if !(tid.len() == 16
        && tid
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'A'..=b'F').contains(&c)))
    {
        return Err((
            format!(
                "shader pack {name} refused: its folder '{tid}' is not a title id (make it with tools/make_shader_pack.sh)"
            ),
            false,
        ));
    }
    Ok(tid)
}

/// Unpacks the members of a pack `pack_tar_id` accepted into `tmp` (made afresh), with the install's limits (members, bytes, entry types, paths under `<id>/`).
/// `skeleton`: the files of the libraries (`b-*`) are made empty (their sizes still count against the limit): enough for the predictors that judge a pack by
/// its small tables.
fn unpack_pack_tar(path: &Path, tid: &str, tmp: &Path, skeleton: bool) -> io::Result<()> {
    rmtree(tmp);
    fs::create_dir_all(tmp)?;
    let file = fs::File::open(path)?;
    // a pack is a plain tar: the tar's own size bounds the unpacking (a fixed 16 GiB cap refused real packs of ~32 GB, issue #36) and still refuses headers
    // that claim more than the file holds. A packed member (crate::packtar) says its own size, which it must keep to; the install has checked that the disk has
    // room for all of them.
    let max_bytes = file.metadata()?.len();
    let mut ar = tar::Archive::new(file);
    let mut extracted_members = 0usize;
    let mut extracted_bytes = 0u64;
    for e in ar.entries_with_seek()? {
        extracted_members += 1;
        if extracted_members > MAX_PACK_MEMBERS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "shader pack exceeded maximum member count",
            ));
        }
        let mut e = e?;
        let t = e.header().entry_type();
        if t.is_pax_global_extensions()
            || t.is_pax_local_extensions()
            || t.is_gnu_longname()
            || t.is_gnu_longlink()
        {
            continue;
        }
        if !(t.is_dir() || crate::packtar::is_file_entry(t)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "shader pack contains unsupported entry type",
            ));
        }
        let raw_name = String::from_utf8_lossy(&e.path_bytes()).into_owned();
        let full = if t.is_dir() {
            raw_name.trim_end_matches('/').to_string()
        } else {
            raw_name
        };
        if full.eq_ignore_ascii_case(tid) && t.is_dir() {
            continue;
        }
        let Some((head, rel_str)) = full.split_once('/') else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "shader pack entry outside <id>/",
            ));
        };
        if !head.eq_ignore_ascii_case(tid) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "shader pack entry has wrong <id>/ prefix",
            ));
        }
        let Some(rel) = safe_rel_path(rel_str) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "shader pack entry has unsafe relative path",
            ));
        };
        let target = tmp.join(&rel);
        if t.is_dir() {
            fs::create_dir_all(&target)?;
            continue;
        }
        if let Some(p) = target.parent() {
            fs::create_dir_all(p)?;
        }
        let stored = e.header().entry_size()?;
        let remaining = max_bytes.saturating_sub(extracted_bytes);
        if stored > remaining {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "shader pack entry '{rel_str}' claims {stored} bytes (exceeds remaining {remaining} bytes)"
                ),
            ));
        }
        crate::packtar::check_inside(e.raw_file_position(), stored, max_bytes)?;
        extracted_bytes += stored;
        let mut out = fs::File::create(&target)?;
        if skeleton && rel_str.starts_with("b-") {
            continue;
        }
        let (expected, head) = crate::packtar::entry_size(&mut e)?;
        let n = crate::packtar::copy_entry(&mut e, expected, head, &mut out)?;
        if n != expected {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("shader pack entry '{rel_str}' truncated ({n} of {expected} bytes)"),
            ));
        }
    }
    Ok(())
}

/// `install_shader_packs`: unpack every `Documents/<id>.shaders.tar` the user imported into `Documents/shaders/<id>/`, then remove the .tar. Members must stay
/// inside one `<id>/` folder; anything else refuses the whole pack (nothing is deleted on a refusal). Returns the ids installed.
pub fn install_shader_packs(ctx: &Ctx) -> Vec<String> {
    install_shader_packs_for_build(ctx, false)
}

/// Like [`install_shader_packs`], but during a build (`stage_over_other_chain`), a pack that would replace another chain's library is staged into `<tid>.work/staged` with `kept.split`
/// so the previous engine's library stays intact until [`crate::shaders::commit_library`] installs it after stage 4.
pub(crate) fn install_shader_packs_for_build(
    ctx: &Ctx,
    stage_over_other_chain: bool,
) -> Vec<String> {
    let mut done = Vec::new();
    if !packs_are_the_apps(ctx) {
        return done;
    }
    if ctx
        .cfg
        .get_or(crate::previous_engine::PREVIOUS_ENGINE_CFG, "0")
        == "1"
    {
        // a boot with the framework's own engine (`boot::boot_only`): a waiting pack is for a rebuild under this app's chain, and installing it would replace the only library that
        // engine reads (review of 16f4fa1, bug 4); it waits in Documents for that rebuild
        if !waiting_pack_tars(ctx).is_empty() {
            ctx.log("shader packs waiting in Documents are not installed by a boot with the game's own engine (one would replace that engine's library): the next build installs them");
        }
        return done;
    }
    for name in waiting_pack_tars(ctx) {
        let path = ctx.docs.join(&name);
        let tid = match pack_tar_id(&name, &path) {
            Ok(tid) => tid,
            Err((why, true)) => {
                quarantine_pack_tar(ctx, &name, &path, &why);
                continue;
            }
            Err((why, false)) => {
                ctx.log(&why);
                continue;
            }
        };
        let dest = ctx.shader_packs.join(&tid);
        if pv_fallback_wanted(ctx) && tar_pack_is_apple10_only(&path) {
            quarantine_pack_tar(
                ctx,
                &name,
                &path,
                "it is marked apple10_only (missing _bpv/_bm fallback libraries) and this device is pre-Apple10",
            );
            continue;
        }
        if let Some(why) = replaces_the_only_library(ctx, &path, &dest) {
            quarantine_pack_tar(ctx, &name, &path, &why);
            continue;
        }
        let stage_it = stage_over_other_chain
            && library_of_another_chain(ctx, &tid).is_some()
            && crate::layers::layer_of(&dest).is_none();
        let mut tmp_name = dest.as_os_str().to_owned();
        tmp_name.push(".part");
        let tmp = PathBuf::from(tmp_name);
        // `Err((e, true))`: the archive itself is refused (corrupt, truncated, or not a pack: `InvalidData` / `UnexpectedEof`); `false`: a passing or environmental failure
        // (disk full, permission, read-only fs, transient I/O) that leaves the archive as it is for the next try.
        let result = (|| -> Result<Option<PathBuf>, (io::Error, bool)> {
            // the pack in place stays until the new one is whole: room for all of it, or nothing is written (this runs before every boot, and it filled the disk each time)
            let need = crate::packtar::unpacked_size(&path)
                .map_err(|e| {
                    let corrupt = io_error_is_corrupt(&e);
                    (e, corrupt)
                })?
                .saturating_add(INSTALL_MARGIN);
            let free = crate::sys::free_bytes(ctx.docs.root());
            if free >= 0 && (free as u64) < need {
                return Err((
                    io::Error::new(
                        io::ErrorKind::StorageFull,
                        format!(
                            "place insuffisante : il faut {} et il reste {}",
                            gib_text(need as f64),
                            gib_text(free as f64)
                        ),
                    ),
                    false,
                ));
            }
            unpack_pack_tar(&path, &tid, &tmp, false).map_err(|e| {
                let corrupt = io_error_is_corrupt(&e);
                (e, corrupt)
            })?;
            if stage_it {
                let staged = crate::shaders::stage_pack_for_build(ctx, &tid, &tmp)
                    .map_err(|e| (e, false))?;
                Ok(Some(staged))
            } else {
                crate::shaders::install_pack(&tmp, &dest).map_err(|e| (e, false))?; // the old pack stays until the new one is in its place (review r3 §4.6, r4 §4.1)
                Ok(None)
            }
        })();
        match result {
            Ok(staged) => {
                // installed: the .tar is only a leftover now, a failed removal does not undo the install
                if let Err(e) = fs::remove_file(&path) {
                    ctx.log(&format!(
                        "shader pack {name}: the .tar could not be removed: {e}"
                    ));
                }
                if staged.is_some() {
                    ctx.log(&format!(
                        "shader pack {name} staged into Documents/shaders/{tid}.work/staged (waiting for stage 4; existing library kept)"
                    ));
                } else {
                    ctx.log(&format!("shader pack {name} installed into Documents/shaders/{tid} (the .tar was removed: the folder is the pack now)"));
                }
                done.push(tid);
            }
            Err((e, false)) => {
                rmtree(&tmp);
                ctx.log(&format!(
                    "shader pack {name} could not be installed: {e} (kept for the next try)"
                ));
            }
            Err((e, true)) => {
                rmtree(&tmp); // a half-extracted `.part` is of no use to anyone and takes the room of the next try
                // Quarantine the corrupt/refused archive so the app does not treat it as an installed pack
                // and every subsequent build does not fail on it again.
                quarantine_pack_tar(ctx, &name, &path, &e.to_string());
            }
        }
    }
    done
}

/// A folder outside the app's data, removed when dropped.
pub struct ScratchDir(PathBuf);

impl ScratchDir {
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        rmtree(&self.0);
    }
}

/// What `install_shader_packs` will put in place as `tid`'s pack at its next run (stage 3 and the boot run it first), for the predictors that judge that pack (no side effect on the app's data):
/// the last waiting tar of that id that the install accepts and can unpack, as a skeleton ([`unpack_pack_tar`]) in a scratch folder. `None` when no install will replace the pack.
pub fn pending_install_view(ctx: &Ctx, tid: &str) -> Option<ScratchDir> {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let tid = tid.to_uppercase();
    let mut view: Option<ScratchDir> = None;
    // the pack in place by then: an interrupted install is put right first (`shaders::recover_interrupted_installs`: `<id>.old` with no `<id>`)
    let mut placed = ctx.shader_packs.join(&tid);
    if !placed.exists() {
        placed = ctx.shader_packs.join(format!("{tid}.old"));
    }
    for name in waiting_pack_tars(ctx) {
        let path = ctx.docs.join(&name);
        if pack_tar_id(&name, &path).ok().as_deref() != Some(tid.as_str()) {
            continue;
        }
        if pv_fallback_wanted(ctx) && tar_pack_is_apple10_only(&path) {
            continue; // set aside, as the install does
        }
        let dest = view.as_ref().map_or(placed.as_path(), |v| v.path());
        if replaces_the_only_library(ctx, &path, dest).is_some() {
            continue; // set aside, the pack in place stays
        }
        let dir = ScratchDir(std::env::temp_dir().join(format!(
            "ibx-pack-view-{}-{}-{tid}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        )));
        if unpack_pack_tar(&path, &tid, dir.path(), true).is_ok() {
            view = Some(dir); // a later tar of the same id replaces this one; a failed one leaves the earlier in place
        }
    }
    view
}

// ---- topping up a pack that already exists ----------------------------------------------------------------------------------------------

/// The registered game's small INPUT tables that ride with its shader pack (the bundle carries them: `scripts/build-app.sh`): `bf_want.tsv` / `dual_want.tsv`
/// (pixel shaders with extra variants), `geo_mesh.tsv` (vertex/geometry pairs that get a mesh library), `shader_facts_manual.tsv` (hand-written facts merged
/// over the split's), and those the host reads BESIDE the shader map: `pso_manifest.tsv`(`.gz`, read first: [`crate::seedlist`]), the pipeline prewarm's seed
/// list; `shader_seen.tsv`, whose shaders the prewarm builds first (`DM_PSO_SEEN_FIRST`); `bc3_keep_rgba8.tsv`, the BC3 textures kept as RGBA8 on a GPU without
/// BC; and `bench.tsv`.
/// The split's own tables (`shader_map`, `shader_pairs`, `pso_pairs`, `shader_facts`, `c1_full`, `cb_extent`) are never in this list: they belong to the
/// library they were made with.
pub const PACK_INPUT_TABLES: [&str; 9] = [
    "bf_want.tsv",
    "dual_want.tsv",
    "geo_mesh.tsv",
    "shader_facts_manual.tsv",
    "pso_manifest.tsv.gz",
    "pso_manifest.tsv",
    "shader_seen.tsv",
    "bench.tsv",
    "bc3_keep_rgba8.tsv",
];

/// A table bigger than this is not copied by a top-up, so a step that runs at every boot stays cheap (the largest `pso_manifest.tsv` known is about 25 MB). The
/// same figure as `ibuilder_profile::upstream::MAX_FILE_BYTES`: a table the refresh takes is a table the pack can take.
pub const TOP_UP_MAX_BYTES: u64 = 64 << 20;

/// Whether the library of a pack built without `name` is missing something the table asks for: a row of a build input, or a `G` row (a mesh pair) of the pipeline record.
fn table_changes_the_build(name: &str, text: &str) -> bool {
    match name {
        // dual_want.tsv no longer changes the build (nxnative 34a7b06, c25a8670: dual-source blending is in every pixel shader's main0_u); an old bundle may still carry one
        "bf_want.tsv" | "geo_mesh.tsv" | "shader_facts_manual.tsv" => text
            .lines()
            .any(|l| !l.trim().is_empty() && !l.starts_with('#')),
        "pso_manifest.tsv" | "pso_manifest.tsv.gz" => text.lines().any(|l| l.starts_with("G\t")),
        _ => false,
    }
}

/// Puts the registered game's small tables ([`PACK_INPUT_TABLES`]) that an installed pack LACKS beside its shader map: an app update can bring a table and
/// never builds the library again. From the game's derived folder, else the bundle's (its seed list: the one downloaded into `Documents/seed-lists/<id>/`),
/// else the upstream profile cache, the first that has the file, as the build itself takes them.
///
/// A file the pack already has is never touched (not even an empty one); each copy is written aside and renamed, so the host never reads half a file; a pack
/// with no map rows, or outside the app's own writable `Documents/shaders`, is left alone; a failure is one log line and the boot goes on. Returns the names it
/// added.
///
/// Then a NEWER copy of a start-time table kept by the upstream refresh replaces the pack's own ([`refresh_pack_tables`]), and the lists of a collection's
/// other programs are added ([`merge_program_lists`]).
///
/// A table that the BUILD reads (`bf_want`, `geo_mesh`, `shader_facts_manual`, the `G` rows of `pso_manifest`) cannot help a library built without it: that is
/// said ([ORANGE]) with the way to build it again.
pub fn top_up_pack(ctx: &Ctx, tid: &str, pack: &Path) -> Vec<String> {
    // an exported game's library is in its bundle, read-only: nothing is written there
    if !packs_are_the_apps(ctx) || !is_dir(pack) {
        return Vec::new();
    }
    if !map_has_rows(&pack.join("shader_map.tsv")) {
        return Vec::new();
    }
    top_up_in(ctx, tid, &mut PackFs::real(pack))
}

/// [`top_up_pack`]'s work on a pack that qualifies, real or dry ([`PackFs`]): the ONE sequence of decisions, so what the boot does and what
/// [`predicted_seed_lines`] says it will do cannot drift apart (AGENTS.md: « Alignement complet des contrats »).
fn top_up_in(ctx: &Ctx, tid: &str, pfs: &mut PackFs<'_>) -> Vec<String> {
    let mut added: Vec<String> = Vec::new();
    let mut build_inputs: Vec<&str> = Vec::new();
    let sources = crate::tsv::game_table_sources(&ctx.docs.profile_derived(), &ctx.bundle, tid);
    for name in PACK_INPUT_TABLES {
        let is_seed = matches!(name, crate::seedlist::SEED_GZ | crate::seedlist::SEED_TSV);
        // empty, or the mesh pairs alone (a build that did not have the game's list yet: `seedstore::for_the_build`)
        let replacing_empty_seed = is_seed && pfs.has_seed() && pfs.own_seed_lines() == Some(0);
        let built_from = if replacing_empty_seed {
            pfs.mesh_rows()
        } else {
            Default::default()
        };
        if is_seed && pfs.has_seed() && !replacing_empty_seed {
            continue; // keep existing non-empty .tsv (for refresh_pack_tables census+merge) or .gz (never pull obsolete .tsv beside it)
        }
        if replacing_empty_seed
            && name == crate::seedlist::SEED_TSV
            && pfs.is_file(crate::seedlist::SEED_GZ)
        {
            continue; // seed_in prefers .gz over .tsv, so don't place .tsv under an empty .gz
        }
        if !replacing_empty_seed && pfs.lstat(name).is_some() {
            continue; // never overwrite: not a file of ours, an earlier top-up's, or the build's own copy
        }
        let Some(src) = sources.iter().map(|d| d.join(name)).find(|p| {
            fs::symlink_metadata(p)
                .map(|m| m.is_file())
                .unwrap_or(false)
        }) else {
            continue;
        };
        if replacing_empty_seed && crate::profile::seed_list_lines(&src).unwrap_or(0) == 0 {
            continue; // keep the existing empty file if the source has no data rows either
        }
        let size = fs::metadata(&src).map(|m| m.len()).unwrap_or(0);
        if size > TOP_UP_MAX_BYTES {
            pfs.say(ctx, &format!("shader pack: {name} of {tid} not added: {size} bytes is more than a top-up copies ({TOP_UP_MAX_BYTES})"));
            continue;
        }
        // the pack is the host's to read at any moment: the name appears whole or not at all, and a file that showed up meanwhile is not replaced
        let how = if replacing_empty_seed {
            Put::new_file(false)
        } else {
            Put::exclusive()
        };
        match pfs.put(name, Planned::Copy(src), how) {
            Ok(()) => {
                if !pfs.dry
                    && table_changes_the_build(
                        name,
                        &crate::seedlist::read_list_text(&pfs.pack.join(name)),
                    )
                    // the library was built from the same mesh pairs: nothing is missing from it
                    && !(replacing_empty_seed && pfs.mesh_rows() == built_from)
                {
                    build_inputs.push(name);
                }
                added.push(name.to_string());
            }
            Err(e) => {
                if e.kind() != io::ErrorKind::AlreadyExists {
                    pfs.say(
                        ctx,
                        &format!("shader pack: {name} of {tid} could not be added: {e}"),
                    );
                }
            }
        }
    }
    refresh_pack_tables(ctx, tid, pfs, &mut added, &mut build_inputs);
    merge_program_lists(ctx, tid, pfs);
    if !added.is_empty() {
        pfs.say(ctx, &format!("shader pack: Documents/shaders/{tid} topped up with its game's tables it lacked: {} (files the pack has were not touched)", added.join(", ")));
    }
    if !build_inputs.is_empty() {
        pfs.say(ctx, &format!(
            "shader pack: [ORANGE] {} (inputs of the shader BUILD) were not in Documents/shaders/{tid} when its library was built, so the variants, mesh libraries or facts they name are missing from it; \
             the tables are beside it now, and only a new build uses them: delete Documents/shaders/{tid} in the Files app and the next build or Play translates the shaders again",
            build_inputs.join(", ")
        ));
    }
    added
}

// ---- newer start-time tables from upstream (docs/UPSTREAM-PROFILES.md "Newer tables for a bundled game") -----------------------------------------

/// `Documents/shaders/<id>/refresh-applied.txt`: which refreshed table each file of the pack was made from, one `name<TAB>blob<TAB>commit<TAB>status` line each
/// (`applied`, `same` as the pack's, `kept` because the new one names fewer of the library's shaders). A blob already in the stamp is not read again. Not a
/// `.tsv`: no stage reads it as a table. The `programs:<name>` lines are [`merge_program_lists`]'s fingerprints.
pub const REFRESH_STAMP: &str = "refresh-applied.txt";

pub(crate) type Stamp = BTreeMap<String, (String, String, String)>;

pub(crate) fn read_stamp(pack: &Path) -> Stamp {
    let mut m = Stamp::new();
    if let Ok(t) = fs::read_to_string(pack.join(REFRESH_STAMP)) {
        for l in t.lines() {
            let c: Vec<&str> = l.split('\t').collect();
            if c.len() == 4 {
                m.insert(
                    c[0].to_string(),
                    (c[1].to_string(), c[2].to_string(), c[3].to_string()),
                );
            }
        }
    }
    m
}

fn write_stamp(pack: &Path, m: &Stamp) {
    let mut s = String::new();
    for (n, (blob, commit, status)) in m {
        s.push_str(&format!("{n}\t{blob}\t{commit}\t{status}\n"));
    }
    let tmp = pack.join(format!(".{REFRESH_STAMP}.part"));
    if fs::write(&tmp, s).is_ok() {
        let _ = fs::rename(&tmp, pack.join(REFRESH_STAMP));
    }
}

/// The two files hold the same bytes (sizes first, then 64 KiB at a time).
fn same_bytes(a: &Path, b: &Path) -> bool {
    let (Ok(ma), Ok(mb)) = (fs::metadata(a), fs::metadata(b)) else {
        return false;
    };
    if ma.len() != mb.len() {
        return false;
    }
    let (Ok(mut fa), Ok(mut fb)) = (fs::File::open(a), fs::File::open(b)) else {
        return false;
    };
    let (mut x, mut y) = (vec![0u8; 64 << 10], vec![0u8; 64 << 10]);
    loop {
        let n = match fa.read(&mut x) {
            Ok(n) => n,
            Err(_) => return false,
        };
        if n == 0 {
            return true;
        }
        if fb.read_exact(&mut y[..n]).is_err() || x[..n] != y[..n] {
            return false;
        }
    }
}

/// The shader keys a library's map holds: column 4 (`dm_ctl_sha16`) of each row of `shader_map.tsv`, which is how a seed row (`S`/`C`: `<16 hex>_<suffix>`) names a shader.
fn shader_map_keys(map: &Path) -> std::collections::HashSet<String> {
    use std::io::BufRead;
    let mut keys = std::collections::HashSet::new();
    let Ok(f) = fs::File::open(map) else {
        return keys;
    };
    let mut r = io::BufReader::with_capacity(64 << 10, f);
    let mut line = Vec::new();
    loop {
        line.clear();
        if !matches!(r.read_until(b'\n', &mut line), Ok(n) if n > 0) {
            return keys;
        }
        let text = String::from_utf8_lossy(&line);
        let l = text.trim_end_matches(['\n', '\r']);
        if l.starts_with('#') || l.starts_with("package") {
            continue;
        }
        if let Some(k) = l.split('\t').nth(3) {
            keys.insert(k.trim().to_ascii_lowercase());
        }
    }
}

/// What a seed list or seen list names, against a library's map.
#[derive(Default)]
struct Census {
    /// shaders named (`S` / `C` rows of a seed list, lines of a seen list)
    shaders: u64,
    /// of those, the ones the library's map holds
    known: u64,
    /// the `G` rows of a seed list (mesh pairs: stage 3's input), verbatim
    g_rows: std::collections::BTreeSet<Vec<u8>>,
}

fn census(path: &Path, name: &str, keys: &std::collections::HashSet<String>) -> io::Result<Census> {
    use std::io::BufRead;
    let mut c = Census::default();
    let stream: Box<dyn io::Read> = if name == crate::seedlist::SEED_GZ {
        crate::seedlist::open_list(path)?
    } else {
        Box::new(fs::File::open(path)?)
    };
    let mut r = io::BufReader::with_capacity(64 << 10, stream);
    let mut line = Vec::new();
    loop {
        line.clear();
        if r.read_until(b'\n', &mut line)? == 0 {
            return Ok(c);
        }
        let l = line.trim_ascii();
        if l == PROGRAMS_MARK.as_bytes() {
            return Ok(c); // the other programs' rows: a refreshed list of this program is weighed against its own
        }
        if l.is_empty() || l[0] == b'#' {
            continue;
        }
        let text = String::from_utf8_lossy(l);
        let key = match name {
            "pso_manifest.tsv" | "pso_manifest.tsv.gz" => {
                let mut f = text.split('\t');
                match f.next() {
                    Some("S") | Some("C") => f.next().map(|k| k.trim().to_string()),
                    Some("G") => {
                        c.g_rows.insert(l.to_vec());
                        None
                    }
                    _ => None,
                }
            }
            "shader_seen.tsv" => text.split('\t').next().map(|k| k.trim().to_string()),
            _ => None,
        };
        if let Some(k) = key {
            c.shaders += 1;
            if k.get(..16)
                .is_some_and(|h| keys.contains(&h.to_ascii_lowercase()))
            {
                c.known += 1;
            }
        }
    }
}

/// `new`'s rows without its `G` rows, then `old`'s `G` rows: the seed rows of the newer manifest and the mesh pairs the library was built from.
fn copy_merged(new: &Path, old: &Path, out: &mut impl io::Write) -> io::Result<()> {
    use io::BufRead;
    let mut line = Vec::new();
    let mut r = io::BufReader::with_capacity(64 << 10, crate::seedlist::open_list(new)?);
    let mut ends_open = false;
    loop {
        line.clear();
        if r.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        if line.starts_with(b"G\t") {
            continue;
        }
        out.write_all(&line)?;
        ends_open = !line.ends_with(b"\n");
    }
    if ends_open {
        out.write_all(b"\n")?;
    }
    let mut r = io::BufReader::with_capacity(64 << 10, crate::seedlist::open_list(old)?);
    loop {
        line.clear();
        if r.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        if line.starts_with(b"G\t") {
            out.write_all(&line)?;
            if !line.ends_with(b"\n") {
                out.write_all(b"\n")?;
            }
        }
    }
    Ok(())
}

/// Writes a list with `rows`, gzipped or plain
fn write_list(
    to: &Path,
    gzip_out: bool,
    rows: impl Fn(&mut dyn io::Write) -> io::Result<()>,
) -> io::Result<()> {
    use io::Write;
    let file = fs::File::create(to)?;
    if gzip_out {
        let mut gz =
            flate2::write::GzEncoder::new(io::BufWriter::new(file), flate2::Compression::default());
        rows(&mut gz)?;
        gz.finish()?.flush()
    } else {
        let mut out = io::BufWriter::new(file);
        rows(&mut out)?;
        out.flush()
    }
}

/// This app's own rows for a game's seed list, in the same format (`app/game-tables/<id>/pso_extra.tsv`): pipelines recorded with a version of the game the engine's list was not made from
/// (The Witcher 3's base game: 105 of the engine's 801 rows name shaders it has). A file of its own, so that a newer list of the engine ([`crate::refresh`]) does not take them away.
pub const SEED_EXTRA: &str = "pso_extra.tsv";

/// The line a merged list has before the rows [`merge_program_lists`] added
const PROGRAMS_MARK: &str = "# the other programs of this collection";

/// `own` (a list as the pack holds it, merged before or not) with the rows of `programs` it lacks after [`PROGRAMS_MARK`]. Their `G` rows (mesh pairs, stage 3's input) are left out:
/// the library was not built from them.
fn with_program_rows(own: &[u8], programs: &[Vec<u8>]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::with_capacity(own.len());
    for line in own.split_inclusive(|b| *b == b'\n') {
        if line.trim_ascii() == PROGRAMS_MARK.as_bytes() {
            break;
        }
        out.extend_from_slice(line);
    }
    if out.last().is_some_and(|b| *b != b'\n') {
        out.push(b'\n');
    }
    let own = out.clone();
    fn lines(list: &[u8]) -> impl Iterator<Item = &[u8]> {
        list.split(|b| *b == b'\n')
            .map(|l| l.strip_suffix(b"\r").unwrap_or(l))
    }
    let mut have: std::collections::HashSet<&[u8]> = lines(&own).collect();
    let mut marked = false;
    for row in programs.iter().flat_map(|p| lines(p)) {
        if row.is_empty() || row[0] == b'#' || row.starts_with(b"G\t") || !have.insert(row) {
            continue;
        }
        if !marked {
            marked = true;
            out.extend_from_slice(PROGRAMS_MARK.as_bytes());
            out.push(b'\n');
        }
        out.extend_from_slice(row);
        out.push(b'\n');
    }
    out
}

/// The start-time lists of a collection's other programs (their own table folders, `<id>` + 1, + 2...) added to the pack's own: every program draws with the
/// one library, and the host reads the one list beside its shader map. The seed list is made when the first program has none; `shader_seen.tsv` is not, or this
/// program's shaders would come last. The game's [`SEED_EXTRA`] rows go into the seed list the same way. Done again only when one of the lists changed
/// (fingerprints). Real or dry as `pfs` is.
fn merge_program_lists(ctx: &Ctx, tid: &str, pfs: &mut PackFs<'_>) {
    use crate::seedlist::{SEED_GZ, SEED_TSV};
    use crate::shaders::file_fingerprint;
    let derived = ctx.docs.profile_derived();
    let tables = |id: &str| crate::tsv::game_table_sources(&derived, &ctx.bundle, id);
    // the profile's `programs` row (« 1=0100670014482001 2=0100670014482002 »; a Switch 2 edition's id is not this one's + 1); the derived table of an earlier app may lack it
    let programs: Vec<Vec<PathBuf>> = tables(tid)
        .iter()
        .filter_map(|d| crate::tsv::Game::load(d).ok())
        .map(|g| g.get_or("programs", ""))
        .find(|row| !row.trim().is_empty())
        .unwrap_or_default()
        .split_whitespace()
        .filter_map(|p| Some(p.split_once('=')?.1.to_uppercase()))
        .filter(|id| id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()) && id != tid)
        .map(|id| tables(&id))
        .collect();
    let extra = tables(tid)
        .iter()
        .map(|d| d.join(SEED_EXTRA))
        .find(|p| is_file(p));
    if programs.is_empty() && extra.is_none() {
        return;
    }
    // a list made here is the plain one: beside a `.gz` the game's own `.tsv`, bundled or refreshed later, is never taken
    let seed = if pfs.is_file(SEED_GZ) {
        SEED_GZ
    } else {
        SEED_TSV
    };
    for (name, forms) in [
        (seed, &[SEED_GZ, SEED_TSV][..]),
        ("shader_seen.tsv", &["shader_seen.tsv"][..]),
    ] {
        let absent = pfs.lstat(name).is_none();
        if absent && name != seed {
            continue;
        }
        let lists: Vec<PathBuf> = extra
            .iter()
            .filter(|_| name == seed)
            .cloned()
            .chain(programs.iter().filter_map(|dirs| {
                dirs.iter()
                    .flat_map(|d| forms.iter().map(|f| d.join(f)))
                    .find(|p| is_file(p))
            }))
            .filter(|p| fs::metadata(p).is_ok_and(|m| m.len() <= TOP_UP_MAX_BYTES))
            .collect();
        if lists.is_empty() {
            continue;
        }
        let key = format!("programs:{name}");
        let read: Vec<String> = lists.iter().map(|p| file_fingerprint(p)).collect();
        let stamp_of = |written: Option<&Path>| {
            let written = written.map(file_fingerprint).unwrap_or_default();
            (read.join(","), written, "merged".to_string())
        };
        if let Some(p) = pfs.path(name)
            && pfs.stamp.get(&key) == Some(&stamp_of(Some(&p)))
        {
            continue;
        }
        let own = match pfs.list_bytes(name) {
            Some(text) => text,
            None if absent => Vec::new(),
            None => continue, // damaged, or not a file of ours: the host cannot read it either
        };
        let rows: Vec<Vec<u8>> = lists
            .iter()
            .filter_map(|p| crate::seedlist::read_list(p))
            .collect();
        let merged = with_program_rows(&own, &rows);
        if merged != own {
            let lines = data_lines(&merged) - data_lines(&with_program_rows(&own, &[]));
            match pfs.put(name, Planned::Bytes(merged), Put::new_file(name == SEED_GZ)) {
                Ok(()) => pfs.say(
                    ctx,
                    &format!(
                        "shader pack: {name} of {tid} holds {lines} rows of {} other list(s) too (this app's own, or the collection's other programs'): they draw with the same library",
                        lists.len()
                    ),
                ),
                Err(e) => {
                    pfs.say(
                        ctx,
                        &format!("shader pack: {name} of {tid} could not take the rows of its other lists: {e}"),
                    );
                    continue;
                }
            }
        }
        let written = pfs.path(name);
        pfs.stamp.insert(key, stamp_of(written.as_deref()));
        if !pfs.dry {
            write_stamp(pfs.pack, &pfs.stamp);
        }
    }
}

/// The data lines of a list, as the host counts them (`seedlist::count_rows`)
fn data_lines(list: &[u8]) -> u64 {
    list.split(|b| *b == b'\n')
        .filter(|l| !l.is_empty() && l[0] != b'#')
        .count() as u64
}

// ---- one pack folder, written or only planned ---------------------------------------------------------------------------------------------

/// A file a dry run would have written into the pack: a copy of `src`, a seed list merged from the newer `new` and the pack's own `old` (its `G` rows: [`copy_merged`]), or a list's
/// text.
#[derive(Clone, Debug)]
enum Planned {
    Copy(PathBuf),
    Merged { new: PathBuf, old: PathBuf },
    Bytes(Vec<u8>),
}

/// How [`PackFs::put`] puts a file in place
#[derive(Clone, Copy)]
struct Put {
    /// a seed list written gzipped (a merge)
    gz: bool,
    /// a file that showed up meanwhile is not replaced (`AlreadyExists`)
    exclusive: bool,
    /// the file it replaces stays as `<name>.prev`
    keep_prev: bool,
}

impl Put {
    fn exclusive() -> Put {
        Put {
            gz: false,
            exclusive: true,
            keep_prev: false,
        }
    }
    fn new_file(gz: bool) -> Put {
        Put {
            gz,
            exclusive: false,
            keep_prev: false,
        }
    }
    fn replacing(gz: bool) -> Put {
        Put {
            gz,
            exclusive: false,
            keep_prev: true,
        }
    }
}

/// A pack folder as [`top_up_in`] sees it. Real: the disk. Dry ([`predicted_seed_lines`]): the disk plus the files the run planned (`over`), nothing written,
/// nothing logged; it reads what the real one reads, so a damaged list fails the same way. `base` is `false` for the pack a BUILD will make: only what `over`
/// says is in it.
struct PackFs<'a> {
    pack: &'a Path,
    dry: bool,
    base: bool,
    over: BTreeMap<String, Planned>,
    /// the stamp the run starts from ([`REFRESH_STAMP`]); a new pack has none
    stamp: Stamp,
}

impl<'a> PackFs<'a> {
    fn real(pack: &'a Path) -> PackFs<'a> {
        PackFs {
            pack,
            dry: false,
            base: true,
            over: BTreeMap::new(),
            stamp: read_stamp(pack),
        }
    }
    fn dry(pack: &'a Path) -> PackFs<'a> {
        PackFs {
            dry: true,
            ..PackFs::real(pack)
        }
    }
    /// The pack a stage 3 build makes: the library, the split's tables, every `.tsv` and the gzipped seed list of the game's table folder
    /// (`profile::table_dir`), in a new folder (no stamp). The split's map is not known before the split: the table folder's own `shader_map.tsv` stands for
    /// it.
    fn built(pack: &'a Path, table_dir: &Path, list: Option<BuildList>) -> PackFs<'a> {
        let mut over = BTreeMap::new();
        for name in list_names(table_dir) {
            let p = table_dir.join(&name);
            if is_file(&p) && (name.ends_with(".tsv") || name == crate::seedlist::SEED_GZ) {
                over.insert(name, Planned::Copy(p));
            }
        }
        // the pipeline record stage 3 takes from outside that folder (shaders.rs, the same `for_the_build`)
        match list {
            Some(BuildList::Whole(p)) => {
                let name = p.file_name().unwrap_or_default().to_string_lossy();
                over.insert(name.into_owned(), Planned::Copy(p));
            }
            Some(BuildList::MeshRows(rows)) => {
                over.insert(
                    crate::seedlist::SEED_TSV.into(),
                    Planned::Bytes(rows.into_bytes()),
                );
            }
            None => {}
        }
        PackFs {
            pack,
            dry: true,
            base: false,
            over,
            stamp: Stamp::new(),
        }
    }
    fn say(&self, ctx: &Ctx, line: &str) {
        if !self.dry {
            ctx.log(line);
        }
    }
    fn disk(&self, name: &str) -> Option<PathBuf> {
        self.base.then(|| self.pack.join(name))
    }
    /// `fs::symlink_metadata` of the pack's file: `None` absent, else whether it is a regular file
    fn lstat(&self, name: &str) -> Option<bool> {
        if self.over.contains_key(name) {
            return Some(true);
        }
        let m = fs::symlink_metadata(self.disk(name)?).ok()?;
        Some(m.is_file())
    }
    /// `fs::metadata(..).is_file()` of the pack's file (a link is followed)
    fn is_file(&self, name: &str) -> bool {
        self.over.contains_key(name) || self.disk(name).is_some_and(|p| is_file(&p))
    }
    /// [`crate::seedlist::has_seed`]
    fn has_seed(&self) -> bool {
        self.is_file(crate::seedlist::SEED_GZ) || self.is_file(crate::seedlist::SEED_TSV)
    }
    /// A file that holds the bytes of the pack's `name` (`None`: absent, or a merge a dry run planned)
    fn path(&self, name: &str) -> Option<PathBuf> {
        match self.over.get(name) {
            Some(Planned::Copy(p)) => Some(p.clone()),
            Some(Planned::Merged { .. } | Planned::Bytes(_)) => None,
            None => self.disk(name).filter(|p| fs::symlink_metadata(p).is_ok()),
        }
    }
    /// The text of the pack's list `name`, inflated (`None`: absent, or damaged)
    fn list_bytes(&self, name: &str) -> Option<Vec<u8>> {
        match self.over.get(name) {
            Some(Planned::Merged { new, old }) => {
                let mut text = Vec::new();
                copy_merged(new, old, &mut text).ok()?;
                Some(text)
            }
            Some(Planned::Bytes(text)) => Some(text.clone()),
            _ => crate::seedlist::read_list(&self.path(name)?),
        }
    }
    /// The shader keys of the pack's map ([`shader_map_keys`])
    fn map_keys(&self) -> std::collections::HashSet<String> {
        self.path("shader_map.tsv")
            .map(|p| shader_map_keys(&p))
            .unwrap_or_default()
    }
    /// Puts `what` in the pack as `name`: written aside (`.<name>.part`) and renamed over, so the host never reads half a file. Dry: the sources are read through as the write would
    /// read them (a damaged list fails here as it would there), and the file is only planned.
    fn put(&mut self, name: &str, what: Planned, how: Put) -> io::Result<()> {
        if self.dry {
            match &what {
                Planned::Copy(src) => {
                    fs::File::open(src)?;
                }
                Planned::Merged { new, old } => {
                    crate::seedlist::count_rows(new)?;
                    crate::seedlist::count_rows(old)?;
                }
                Planned::Bytes(_) => {}
            }
            self.over.insert(name.to_string(), what);
            return Ok(());
        }
        let dest = self.pack.join(name);
        let tmp = self.pack.join(format!(".{name}.part"));
        let r = (|| -> io::Result<()> {
            match &what {
                Planned::Copy(src) => fs::copy(src, &tmp).map(|_| ())?,
                Planned::Merged { new, old } => {
                    write_list(&tmp, how.gz, |mut out| copy_merged(new, old, &mut out))?
                }
                Planned::Bytes(text) => write_list(&tmp, how.gz, |out| out.write_all(text))?,
            }
            if how.exclusive && fs::symlink_metadata(&dest).is_ok() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "appeared meanwhile",
                ));
            }
            if how.keep_prev {
                let prev = self.pack.join(format!("{name}.prev"));
                let _ = fs::remove_file(&prev);
                if fs::hard_link(&dest, &prev).is_err() {
                    fs::copy(&dest, &prev)?;
                }
            }
            fs::rename(&tmp, &dest)
        })();
        if r.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        r
    }
    /// The name of the list the host reads in this pack
    fn seed_name(&self) -> Option<&'static str> {
        [crate::seedlist::SEED_GZ, crate::seedlist::SEED_TSV]
            .into_iter()
            .find(|n| self.is_file(n))
    }
    /// The rows of the seed list a start compiles from, without its mesh pairs nor the rows [`merge_program_lists`] added: a list that holds only those still takes the game's own
    fn own_seed_lines(&self) -> Option<u64> {
        use crate::seedlist::{count_rows, rows_of};
        let name = self.seed_name()?;
        let rows = if self.stamp.contains_key(&format!("programs:{name}")) {
            rows_of(&with_program_rows(&self.list_bytes(name)?, &[]))
        } else {
            // streamed: this runs at every boot, and Ocarina of Time's list is 84 MB inflated
            match self.over.get(name) {
                Some(Planned::Merged { new, .. }) => count_rows(new).ok()?,
                Some(Planned::Bytes(text)) => rows_of(text),
                Some(Planned::Copy(p)) => count_rows(p).ok()?,
                None => count_rows(&self.disk(name)?).ok()?,
            }
        };
        Some(rows.for_the_start())
    }
    /// The mesh pairs (`G` rows) of the pack's seed list: what its library was built from
    fn mesh_rows(&self) -> std::collections::BTreeSet<Vec<u8>> {
        self.seed_name()
            .and_then(|n| self.path(n))
            .and_then(|p| census(&p, crate::seedlist::SEED_GZ, &Default::default()).ok())
            .map(|c| c.g_rows)
            .unwrap_or_default()
    }
    /// The data lines of the seed list the host reads beside this pack's shader map (`seedlist::seed_in`: the `.gz` when it is a file, else the `.tsv`), counted as the host counts
    /// them; a planned merge is counted as [`copy_merged`] writes it: the newer list's rows but its `G` rows, then the pack's own `G` rows. `None`: no list it can read.
    fn seed_lines(&self) -> Option<u64> {
        let name = if self.is_file(crate::seedlist::SEED_GZ) {
            crate::seedlist::SEED_GZ
        } else {
            crate::seedlist::SEED_TSV
        };
        match self.over.get(name) {
            Some(Planned::Merged { new, old }) => {
                let (n, o) = (
                    crate::seedlist::count_rows(new).ok()?,
                    crate::seedlist::count_rows(old).ok()?,
                );
                Some(n.data - n.g + o.g)
            }
            Some(Planned::Bytes(text)) => Some(data_lines(text)),
            Some(Planned::Copy(p)) => crate::profile::seed_list_lines(p).ok(),
            None => crate::profile::seed_list_lines(&self.disk(name)?).ok(),
        }
    }
}

/// Puts the newer copy of a start-time table (`crate::refresh::REFRESHABLE`, in `Documents/profiles-refresh/<id>/`) in the place of the pack's own. Called by
/// [`top_up_pack`], so never in the middle of a game.
///
/// Safe by construction:
/// * only those names, only what the refresh recorded (size checked), only once per blob (the stamp);
/// * the replacement is written aside and renamed over the old file, first linked as `<name>.prev`;
/// * the `G` rows of a seed list (mesh libraries) are kept from the pack's own copy, so the manifest never says more than the library was built from; upstream
///   `G` rows that differ are said ([ORANGE]);
/// * a newer list that names FEWER of this library's shaders is not applied (`kept`): upstream's shader chain or the game version may differ;
/// * the shaders a newer table names that the library lacks are counted and said: the host skips such a row.
///
/// A table the pack lacks is added from the refresh. Real or dry as `pfs` is ([`PackFs`]).
fn refresh_pack_tables(
    ctx: &Ctx,
    tid: &str,
    pfs: &mut PackFs<'_>,
    added: &mut Vec<String>,
    build_inputs: &mut Vec<&'static str>,
) {
    let rroot = crate::refresh::profiles_refresh_beside(&ctx.docs.profile_derived());
    let mut stamp = pfs.stamp.clone();
    let before = stamp.clone();
    let mut keys: Option<std::collections::HashSet<String>> = None;
    let orange_g = |name: &str| {
        format!(
            "shader pack: [ORANGE] upstream's {name} for {tid} has `G` rows (mesh libraries) that differ from the ones this library was built from: its seed rows were taken, its `G` rows were not; \
             only an app build whose engine tables hold them, then a new build of the shaders, uses them"
        )
    };
    for name in crate::refresh::REFRESHABLE {
        let Some((src, rec, commit)) = crate::refresh::refreshed_table(&rroot, tid, name) else {
            continue;
        };
        if stamp.get(name).is_some_and(|s| s.0 == rec.blob) {
            continue;
        }
        if rec.size > TOP_UP_MAX_BYTES {
            continue;
        }
        let short = crate::util::head(&commit, 12);
        // the host reads the gzipped seed list before the plain one (crate::seedlist): a refreshed pso_manifest.tsv beside a pack's pso_manifest.tsv.gz would never be read.
        // Do not stamp "kept" here: if the .gz is removed later, the refreshed .tsv should still be eligible.
        if name == crate::seedlist::SEED_TSV && pfs.is_file(crate::seedlist::SEED_GZ) {
            continue;
        }
        let is_seed = matches!(name, crate::seedlist::SEED_TSV | crate::seedlist::SEED_GZ);
        let absent = match pfs.lstat(name) {
            None => true,
            Some(true) => false,
            Some(false) => continue, // not a file of ours
        };
        let not_applied = |new: u64, old: u64| {
            format!(
                "shader pack: {name} of {tid} from seedds/nxnative@{short} not applied: it names {new} of this library's shaders, the one the pack has names {old} (another game version or shader chain): the pack's own is kept"
            )
        };
        if absent {
            // If upgrading a pack from plain pso_manifest.tsv to pso_manifest.tsv.gz, compare against the old .tsv
            // and carry its `G` rows into the new .gz so mesh libraries and shader coverage are not lost.
            // If `old_tsv` is corrupt (`census` fails), fall through to copy the refreshed `.gz` instead of retrying forever.
            if name == crate::seedlist::SEED_GZ && pfs.is_file(crate::seedlist::SEED_TSV) {
                let keys = keys.get_or_insert_with(|| pfs.map_keys());
                if let Some(old_tsv) = pfs.path(crate::seedlist::SEED_TSV)
                    && let (Ok(old), Ok(new)) = (
                        census(&old_tsv, crate::seedlist::SEED_TSV, keys),
                        census(&src, name, keys),
                    )
                {
                    if new.known < old.known {
                        pfs.say(ctx, &not_applied(new.known, old.known));
                        stamp.insert(name.into(), (rec.blob, commit.clone(), "kept".into()));
                        continue;
                    }
                    let g_differs = new.g_rows != old.g_rows;
                    let merged = Planned::Merged {
                        new: src.clone(),
                        old: old_tsv,
                    };
                    if pfs.put(name, merged, Put::new_file(true)).is_ok() {
                        added.push(name.to_string());
                        if g_differs {
                            pfs.say(ctx, &orange_g(name));
                        }
                        stamp.insert(name.into(), (rec.blob, commit.clone(), "applied".into()));
                    }
                    continue;
                }
            }
            if pfs
                .put(name, Planned::Copy(src), Put::new_file(false))
                .is_ok()
            {
                if !pfs.dry
                    && table_changes_the_build(
                        name,
                        &crate::seedlist::read_list_text(&pfs.pack.join(name)),
                    )
                {
                    build_inputs.push(name);
                }
                added.push(name.to_string());
                stamp.insert(name.into(), (rec.blob, commit.clone(), "applied".into()));
            }
            continue;
        }
        let Some(dest) = pfs.path(name) else {
            continue; // a merge this run planned: never the case (each name is looked at once)
        };
        if same_bytes(&src, &dest) {
            stamp.insert(name.into(), (rec.blob, commit.clone(), "same".into()));
            continue;
        }
        // what the two name, against the library's own map
        let keys = keys.get_or_insert_with(|| pfs.map_keys());
        let (old, new) = match (census(&dest, name, keys), census(&src, name, keys)) {
            (Ok(o), Ok(n)) => (o, n),
            _ => continue,
        };
        if new.known < old.known {
            pfs.say(ctx, &not_applied(new.known, old.known));
            stamp.insert(name.into(), (rec.blob, commit.clone(), "kept".into()));
            continue;
        }
        let g_differs = is_seed && new.g_rows != old.g_rows;
        // the new file's own G rows are never taken (the library was built from the pack's)
        let what = if is_seed {
            Planned::Merged {
                new: src,
                old: dest,
            }
        } else {
            Planned::Copy(src)
        };
        match pfs.put(name, what, Put::replacing(name == crate::seedlist::SEED_GZ)) {
            Ok(()) => {
                let unknown = new.shaders - new.known;
                let named = if new.shaders > 0 {
                    format!(
                        "; it names {} shaders, {unknown} of them not in this library's shader map (another game version or shader chain: the host skips them)",
                        new.shaders
                    )
                } else {
                    String::new()
                };
                pfs.say(ctx, &format!(
                    "shader pack: {name} of {tid} replaced by the newer one from seedds/nxnative@{short} (the previous file is {name}.prev){named}"
                ));
                if g_differs {
                    pfs.say(ctx, &orange_g(name));
                }
                added.retain(|n| n != name);
                stamp.insert(name.into(), (rec.blob, commit.clone(), "applied".into()));
            }
            Err(e) => {
                pfs.say(ctx, &format!(
                    "shader pack: {name} of {tid} could not be replaced by the refreshed one: {e}"
                ));
            }
        }
    }
    if stamp != before && !pfs.dry {
        write_stamp(pfs.pack, &stamp);
    }
    pfs.stamp = stamp;
}

/// The seed list the app downloaded since this pack was made, put beside its shader map now and not at the next boot: « Préparer les shaders » orders its work by the pack's own.
/// The rule is the top-up's (an existing list is only replaced when it has nothing a start compiles from). Says whether it did.
pub fn place_downloaded_list(docs: &Path, pack: &Path, tid: &str) -> bool {
    let list = docs
        .join(crate::seedstore::SEED_LISTS)
        .join(tid)
        .join(crate::seedlist::SEED_GZ);
    if !is_file(&list) || !map_has_rows(&pack.join("shader_map.tsv")) {
        return false;
    }
    let mut pfs = PackFs::real(pack);
    if pfs.has_seed() && pfs.own_seed_lines() != Some(0) {
        return false;
    }
    crate::seedlist::count_rows(&list).is_ok_and(|r| r.for_the_start() > 0)
        && pfs
            .put(
                crate::seedlist::SEED_GZ,
                Planned::Copy(list),
                Put::new_file(false),
            )
            .is_ok()
}

// ---- what the next boot reads: the prediction -----------------------------------------------------------------------------------------

/// The data lines of the seed list the host will read at the next boot of `tid` (`None`: none it can read), predicted WITHOUT writing anything, by running the
/// boot's own steps dry: [`set_shader_pack`] (with [`top_up_in`] on a dry [`PackFs`]), [`set_shader_map`], then `profile::set_pso_nowait`'s list. A pack that
/// has no map with rows yet is predicted as stage 3 will build it before the boot ([`PackFs::built`]), then topped up.
pub fn predicted_seed_lines(ctx: &Ctx, tid: &str) -> Option<u64> {
    if let Some(r) = crate::profile::pso_manifest_override(ctx) {
        return r
            .ok()
            .and_then(|p| crate::profile::seed_list_lines(&p).ok());
    }
    let pack = ctx.shader_packs.join(tid);
    let smap = pack.join("shader_map.tsv");
    let apps = packs_are_the_apps(ctx);
    let mut model: Option<PackFs<'_>> = None;
    if map_has_rows(&smap) {
        let mut pfs = PackFs::dry(&pack);
        if apps && is_dir(&pack) {
            top_up_in(ctx, tid, &mut pfs);
        }
        model = Some(pfs);
    } else if apps
        && crate::layers::layer_of(&pack).is_none()
        && !ctx.cfg.get_or("shader_chain", "").is_empty()
        && ctx.cfg.get_or("shader_build", "1") != "0"
        && let Some(table) = crate::profile::table_dir(ctx, tid)
    {
        let list = crate::seedstore::for_the_build(ctx, tid, &table);
        let mut pfs = PackFs::built(&pack, &table, list);
        top_up_in(ctx, tid, &mut pfs);
        model = Some(pfs);
    }
    // set_shader_pack points the host at the pack's map unless the environment already names one; set_shader_map keeps a named map that is a file, else chooses
    let named = ctx
        .env
        .get("DM_NVN_SHMAP")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let map = match (&model, named) {
        (Some(_), None) => smap.clone(),
        (Some(_), Some(n)) if n == smap => smap.clone(),
        (_, Some(n)) if is_file(&n) => n,
        _ => shader_map_choice(ctx).unwrap_or_else(|| ctx.docs.shader_map()),
    };
    match &model {
        Some(pfs) if map == smap => pfs.seed_lines(),
        _ => crate::profile::seed_list_lines(&crate::seedlist::seed_in(
            map.parent().unwrap_or(Path::new("")),
        ))
        .ok(),
    }
}

/// Whether a `DMROMFS1` shader library image holds at least one text pulling library (`*_bp.metal`).
/// Reads ONLY the 32-byte header and contiguous index once, with early exit on the first matching
/// filename (no per-entry syscalls, no per-entry allocations), so even a 28,000-shader image takes < 1 ms.
fn dmromfs1_has_text_bp(img: &Path) -> bool {
    use std::io::{Seek, SeekFrom};
    const MAX_IMAGE_INDEX_BYTES: u64 = 128 << 20;
    const SUFFIX: &[u8] = b"_bp.metal";
    let Ok(mut f) = fs::File::open(img) else {
        return false;
    };
    let Ok(len) = f.metadata().map(|m| m.len()) else {
        return false;
    };
    let mut head = [0u8; 32];
    if f.read_exact(&mut head).is_err() || &head[..8] != b"DMROMFS1" {
        return false;
    }
    let le64 = |b: &[u8], at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
    let (ioff, isz, n) = (le64(&head, 8), le64(&head, 16), le64(&head, 24));
    if ioff < 32
        || !(1..=4_000_000).contains(&n)
        || isz > MAX_IMAGE_INDEX_BYTES
        || ioff as u128 + isz as u128 > len as u128
        || (n as u128) * 24 > isz as u128
    {
        return false;
    }
    if f.seek(SeekFrom::Start(ioff)).is_err() {
        return false;
    }
    let mut index = vec![0u8; isz as usize];
    if f.read_exact(&mut index).is_err() {
        return false;
    }
    let pool = n as usize * 24;
    let (first, count) = (le64(&index, 0), le64(&index, 8));
    if first as u128 + count as u128 > n as u128 {
        return false;
    }
    for i in first..first + count {
        let e = i as usize * 24;
        if index[e + 22] != 1 {
            continue;
        }
        let name_at = u32::from_le_bytes(index[e + 16..e + 20].try_into().unwrap()) as usize;
        let name_len = u16::from_le_bytes(index[e + 20..e + 22].try_into().unwrap()) as usize;
        if pool + name_at + name_len > index.len() || name_len < SUFFIX.len() {
            continue;
        }
        let tail = &index[pool + name_at + name_len - SUFFIX.len()..pool + name_at + name_len];
        if tail.eq_ignore_ascii_case(SUFFIX) {
            return true;
        }
    }
    false
}

/// Whether a directory directly holds at least one regular `*_bp.metal` file (early exit on first match).
fn dir_has_text_bp(dir: &Path) -> bool {
    let Ok(rd) = fs::read_dir(dir) else {
        return false;
    };
    for entry in rd.flatten() {
        let name = entry.file_name();
        let bytes = name.as_encoded_bytes();
        if bytes.len() >= 9
            && bytes[bytes.len() - 9..].eq_ignore_ascii_case(b"_bp.metal")
            && entry.file_type().is_ok_and(|t| t.is_file())
        {
            return true;
        }
    }
    false
}

/// Whether the shader pack at `pack` (for `chain`, or any `b-*` library when `chain` is empty)
/// contains at least one pulling library in Metal source text (`*_bp.metal`).
/// A single `_bp.metal` in a mixed pack is enough to return `true`; a pack whose `_bp` libraries
/// are compiled `.metallib` (or absent) returns `false`.
pub fn pack_has_text_bp(pack: &Path, chain: &str) -> bool {
    if !is_dir(pack) {
        return false;
    }
    if !chain.is_empty() {
        let img = pack.join(format!("b-{chain}.img"));
        if is_file(&img) && dmromfs1_has_text_bp(&img) {
            return true;
        }
        let dir = pack.join(format!("b-{chain}"));
        if is_dir(&dir) && dir_has_text_bp(&dir) {
            return true;
        }
        return dir_has_text_bp(pack);
    }
    for name in list_names(pack) {
        if name.starts_with("b-") && name.ends_with(".img") {
            let p = pack.join(&name);
            if is_file(&p) && dmromfs1_has_text_bp(&p) {
                return true;
            }
        } else if name.starts_with("b-") && !name.ends_with(".part") {
            let p = pack.join(&name);
            if is_dir(&p) && dir_has_text_bp(&p) {
                return true;
            }
        }
    }
    dir_has_text_bp(pack)
}

/// The installed pack of the game being booted: its shader map, and its library folder as DM_MSL_DIR, where the host looks for `b-<chain>.img`. Says whether
/// the pack's chain is the host's (`shader_chain=`): a host only accepts its own. The pack is topped up first ([`top_up_pack`]). Returns the pack folder, or
/// `None`.
pub fn set_shader_pack(ctx: &Ctx) -> Option<PathBuf> {
    install_shader_packs(ctx);
    let tid = ctx.title_id()?;
    let pack = ctx.shader_packs.join(&tid);
    let smap = pack.join("shader_map.tsv");
    if !map_has_rows(&smap)
        && let Some(api) = crate::layers::layer_of(&pack)
    {
        // GL / Vulkan (crate::layers): the host's layer finds <DM_MSL_DIR>/<api>/<api>_shaders.tsv and the MSL beside it
        if !ctx.env.truthy("DM_MSL_DIR") {
            ctx.env.set("DM_MSL_DIR", &pack.to_string_lossy());
        }
        ctx.log(&format!(
            "shader pack: Documents/shaders/{tid} holds the game's {api} layer library (DM_MSL_DIR)"
        ));
        return Some(pack);
    }
    if !map_has_rows(&smap) {
        ctx.log(&format!(
            "shader pack: none for {tid} -- the game runs without its shaders and draws nothing; stage 3 translates them on this device (or import {tid}{SHADER_PACK_SUFFIX} made on a Mac)"
        ));
        return None;
    }
    top_up_pack(ctx, &tid, &pack); // an installed pack lacks the game's tables the bundle gained since it was built (the prewarm seed list: pso_manifest.tsv)
    let mut chains: Vec<String> = list_names(&pack)
        .into_iter()
        .filter(|n| n.starts_with("b-"))
        .map(|n| n[2..].split('.').next().unwrap_or("").to_string())
        .collect();
    chains.sort();
    let want = ctx.cfg.get_or("shader_chain", "").to_string();
    if !want.is_empty() && !chains.contains(&want) {
        ctx.log(&format!(
            "shader pack: [RED] Documents/shaders/{tid} carries chain {}, this app's host is {want}: the host will refuse it -- make the pack again with the engine this app was built from",
            if chains.is_empty() { "none".to_string() } else { chains.join(", ") }
        ));
    }
    if !ctx.env.truthy("DM_NVN_SHMAP") {
        ctx.env.set("DM_NVN_SHMAP", &smap.to_string_lossy());
    }
    if !ctx.env.truthy("DM_MSL_DIR") {
        ctx.env.set("DM_MSL_DIR", &pack.to_string_lossy());
    }
    let shown = match pack.strip_prefix(ctx.docs.root()) {
        Ok(rel) if packs_are_the_apps(ctx) => format!("Documents/{}", rel.display()),
        _ => pack.display().to_string(),
    };
    let lib = if chains.is_empty() {
        "MISSING".to_string()
    } else {
        chains
            .iter()
            .map(|c| format!("b-{c}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let host = if want.is_empty() {
        ""
    } else if chains.contains(&want) {
        " (the host's chain)"
    } else {
        ""
    };
    ctx.log(&format!(
        "shader pack: {shown}, {} shaders, library {lib}{host}",
        map_rows(&smap)
    ));
    Some(pack)
}

// ---- the translation cache and the DLC set -------------------------------------------------------------------------------------------

/// The suffix of the Rust build's translation cache: `cas-<chain>.dmsb`, a FOLDER of one immutable file per finished shader (`ibuilder_shaderbuild::cache::Store`: the
/// cli crate has a test that the two crates still spell it the same). The engine's own cache, `cas-<chain>.db` (SQLite, written by the Python build), is another format
/// this build cannot read.
pub const SHADER_CACHE_SUFFIX: &str = ".dmsb";

/// `cas-<chain>.dmsb`: the name of the chain's cache inside `Documents/shadercache`.
pub fn shader_cache_name(chain: &str) -> String {
    format!("cas-{chain}{SHADER_CACHE_SUFFIX}")
}

/// Why `name` (an entry of the cache folder that is not this chain's cache) is dropped, or `None` when it is not ours to drop (it does not start with `cas`).
fn stale_cache_reason(name: &str, chain: &str) -> Option<&'static str> {
    if !name.starts_with("cas") || name == shader_cache_name(chain) {
        return None;
    }
    // this chain's single-file cache (`ibuilder_shaderbuild::packcas`: `cas-<chain>.pack`, its index `.idx`, a compaction's `.pack.tmp`) is the cache, not a stale one; nor is the app's list
    // of what it took from the NAS into it (`applied-deltas.txt`, ShaderPackSync.swift): without it every delta is downloaded again
    if let Some(rest) = name.strip_prefix(&format!("cas-{chain}."))
        && matches!(rest, "pack" | "idx" | "pack.tmp" | "applied-deltas.txt")
    {
        return None;
    }
    // `cas-<chain>.db`, `.db-wal`, `.db-shm`: the engine's SQLite store (the Python build's), whatever its chain: this build's cache is a folder and cannot read it
    let rest = name.strip_prefix("cas-").unwrap_or(name);
    Some(if rest.contains(".db") {
        "the engine's SQLite cache: this build keeps its translations in cas-<chain>.dmsb and cannot read it"
    } else {
        "another chain version: none of its entries can match"
    })
}

// ---- the kept translation cache --------------------------------------------------------------------------------------------------------
//
// `shader_cache_keep=1` keeps `Documents/shadercache/cas-<chain>.dmsb` after a finished build, for the next build on the same chain. A kept cache is PACKED
// (zstd frames: 10.4 GB come to ~1.5 GB), bounded by `shader_cache_gib` (4 when kept, 2 otherwise; `prune_lru`), and holds the tool memo too
// (`shader_tool_memo`, off by default: the translator's and SPIRV-Cross's answers, which survive a change of the finishing code). The switches reach the build
// through these process-wide cells: `BuildRequest` is a struct its callers build by hand.

static CACHE_KEEP: AtomicBool = AtomicBool::new(false);
static TOOL_MEMO: AtomicBool = AtomicBool::new(false);
static FAST_BOOT_MODE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
static MSL_MINIFY: AtomicBool = AtomicBool::new(false);
static LIB_DEDUP: AtomicBool = AtomicBool::new(false);
static LIB_PACK: AtomicBool = AtomicBool::new(false);
/// stage 3's build checks the free space once it knows what it has to translate (off outside it: a live translation writes a few shaders)
static SPACE_GATE: AtomicBool = AtomicBool::new(false);
static SINGLE_FILE_CAS: AtomicBool = AtomicBool::new(false);
static LAZY_VARIANTS: AtomicBool = AtomicBool::new(false);
static PIPELINED_PREP: AtomicBool = AtomicBool::new(false);
static FP16_FAST: AtomicBool = AtomicBool::new(false);
/// the app's « FP16 des pixel shaders (expérimental) » (`shader_fp16_relax`): safe fragment temporaries of the `.metal` outputs become `half` (`ibuilder_shader::fp16_relax`)
static FP16_RELAX: AtomicBool = AtomicBool::new(false);
/// the app's « Fusion des shaders identiques (expérimental) » (`shader_struct_dedup`): a `.metal` output structurally identical to one already built takes its bytes (`ibuilder_shader::specialize`)
static STRUCT_DEDUP: AtomicBool = AtomicBool::new(false);
/// this build completes a fast-boot PARTIAL pack (`pack.txt` `partial 1`): every shader is built, whatever the fast-boot setting says (`complete_partial`)
static COMPLETE_PARTIAL: AtomicBool = AtomicBool::new(false);

type LivePrepHook = std::sync::Arc<dyn Fn(&str, &str, &[u8]) + Send + Sync>;
static LIVE_PREP_HOOK: std::sync::RwLock<Option<LivePrepHook>> = std::sync::RwLock::new(None);

pub fn set_live_prep_hook(hook: Option<LivePrepHook>) {
    if let Ok(mut g) = LIVE_PREP_HOOK.write() {
        *g = hook;
    }
}

pub fn live_prep_notify(game_id: &str, lib_name: &str, msl: &[u8]) {
    if !pipelined_prep() {
        return;
    }
    if let Ok(g) = LIVE_PREP_HOOK.read()
        && let Some(h) = g.as_ref()
    {
        h(game_id, lib_name, msl);
    }
}

pub fn set_complete_partial(on: bool) {
    COMPLETE_PARTIAL.store(on, Ordering::Relaxed);
}
pub fn complete_partial() -> bool {
    COMPLETE_PARTIAL.load(Ordering::Relaxed)
}
/// the single-file cache's bound in bytes (`shader_cache_gib`; the build compacts the pack past it)
static PACK_LIMIT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(4 << 30);

pub fn set_pack_limit(bytes: u64) {
    PACK_LIMIT.store(bytes, Ordering::Relaxed);
}
pub fn pack_limit() -> u64 {
    PACK_LIMIT.load(Ordering::Relaxed)
}

pub fn set_fast_boot_mode(mode: u8) {
    FAST_BOOT_MODE.store(mode, Ordering::Relaxed);
}
pub fn fast_boot_mode() -> u8 {
    FAST_BOOT_MODE.load(Ordering::Relaxed)
}
pub fn set_msl_minify(on: bool) {
    MSL_MINIFY.store(on, Ordering::Relaxed);
}
pub fn msl_minify() -> bool {
    MSL_MINIFY.load(Ordering::Relaxed)
}
pub fn set_lib_dedup(on: bool) {
    LIB_DEDUP.store(on, Ordering::Relaxed);
}
pub fn lib_dedup() -> bool {
    LIB_DEDUP.load(Ordering::Relaxed)
}
pub fn set_lib_pack(on: bool) {
    LIB_PACK.store(on, Ordering::Relaxed);
}
pub fn lib_pack() -> bool {
    LIB_PACK.load(Ordering::Relaxed)
}
pub fn set_space_gate(on: bool) {
    SPACE_GATE.store(on, Ordering::Relaxed);
}
pub fn space_gate() -> bool {
    SPACE_GATE.load(Ordering::Relaxed)
}
pub fn set_single_file_cas(on: bool) {
    SINGLE_FILE_CAS.store(on, Ordering::Relaxed);
}
pub fn single_file_cas() -> bool {
    SINGLE_FILE_CAS.load(Ordering::Relaxed)
}
/// What a build does when nothing says whether to emit AIR (`.metallib`): no per-game `air_emit` row, no `IBUILDER_AIR_EMIT`, no `shader_air_emit` app setting.
/// The ONE default of `air_emit_wanted` and `ibuilder_shaderbuild::default_air_emit`. There is deliberately no process-wide switch: a live translation never
/// inherits another game's setting.
pub const AIR_EMIT_DEFAULT: bool = true;

/// A yes/no value of the AIR switch (`1`/`on`/`yes`/`true`, `0`/`off`/`no`/`false`, any case, trimmed); None for anything else (empty, a typo): the next source decides
pub fn parse_air_emit(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "yes" | "true" => Some(true),
        "0" | "off" | "no" | "false" => Some(false),
        _ => None,
    }
}
pub fn set_lazy_variants(on: bool) {
    LAZY_VARIANTS.store(on, Ordering::Relaxed);
}
pub fn lazy_variants() -> bool {
    LAZY_VARIANTS.load(Ordering::Relaxed)
}
pub fn set_pipelined_prep(on: bool) {
    PIPELINED_PREP.store(on, Ordering::Relaxed);
}
pub fn pipelined_prep() -> bool {
    PIPELINED_PREP.load(Ordering::Relaxed)
}
pub fn set_fp16_fast(on: bool) {
    FP16_FAST.store(on, Ordering::Relaxed);
}
pub fn fp16_fast() -> bool {
    FP16_FAST.load(Ordering::Relaxed)
}
pub fn set_fp16_relax(on: bool) {
    FP16_RELAX.store(on, Ordering::Relaxed);
}
pub fn fp16_relax() -> bool {
    FP16_RELAX.load(Ordering::Relaxed)
}
pub fn set_struct_dedup(on: bool) {
    STRUCT_DEDUP.store(on, Ordering::Relaxed);
}
pub fn struct_dedup() -> bool {
    STRUCT_DEDUP.load(Ordering::Relaxed)
}

fn app_bool_setting(ctx: &Ctx, key: &str) -> bool {
    matches!(
        crate::shaders::app_setting(ctx, key)
            .unwrap_or_default()
            .trim()
            .to_lowercase()
            .as_str(),
        "1" | "on" | "yes" | "true"
    )
}

pub fn fast_boot_wanted(ctx: &Ctx) -> u8 {
    let raw = crate::shaders::app_setting(ctx, "fast_boot_shaders")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if !raw.is_empty() {
        return match raw.as_str() {
            "1" | "seen" | "fast" => 1,
            "2" | "no_effects" | "noeffects" => 2,
            _ => 0,
        };
    }
    if ctx.cfg.get_or("ios_seen_shaders", "").trim() == "1" {
        return 1;
    }
    0
}
/// `pack.txt` row and build marker written when an Apple10 build (`pv_fallback = false`) contains at least one LDTRAM `per_vertex` pixel shader without `_bpv.metal` or `_bpv.metallib`.
pub const APPLE10_ONLY_ROW: &str = "apple10_only";
pub const APPLE10_ONLY_MARKER: &str = "apple10_only.tsv";

/// Whether `model` is known to be Apple10 or later (A19 / M5), where native `vertex_value<T>` works without `_bpv`/`_bm`.
pub fn reads_per_vertex(model: &str) -> bool {
    let numbers = |prefix: &str| -> Option<(u32, u32)> {
        let (a, b) = model.strip_prefix(prefix)?.split_once(',')?;
        Some((a.parse().ok()?, b.parse().ok()?))
    };
    numbers("iPhone").is_some_and(|(a, _)| a >= 18)
        || numbers("iPad").is_some_and(|(a, b)| a == 17 && (1..=4).contains(&b))
}

fn env_txt_option(docs: &crate::layout::Docs, name: &str) -> Option<String> {
    let text = read_text(&docs.env_txt()).ok()?;
    let mut found = None;
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        if k.trim() == name {
            found = Some(v.trim().to_string());
        }
    }
    found
}

/// Whether this device requires the `_bpv`/`_bm` fallback libraries for LDTRAM pixel shaders.
pub fn pv_fallback_wanted(ctx: &Ctx) -> bool {
    let raw = crate::env::run_option(&*ctx.env, "IBUILDER_PV_FALLBACK")
        .filter(|s| !s.trim().is_empty())
        .or_else(|| env_txt_option(&ctx.docs, "IBUILDER_PV_FALLBACK"));
    match raw.as_deref().map(str::trim) {
        Some(v)
            if matches!(
                v.to_ascii_lowercase().as_str(),
                "0" | "off" | "no" | "false"
            ) =>
        {
            false
        }
        Some(v) if matches!(v.to_ascii_lowercase().as_str(), "1" | "on" | "yes" | "true") => true,
        _ => !crate::sys::machine_model().is_some_and(|m| reads_per_vertex(&m)),
    }
}

fn tar_pack_is_apple10_only(path: &Path) -> bool {
    fs::File::open(path).is_ok_and(tar_is_apple10_only)
}

/// Sought through, never read: `pack.txt` comes after the image (gigabytes), by name order.
fn tar_is_apple10_only<R: Read + io::Seek>(r: R) -> bool {
    let mut ar = tar::Archive::new(r);
    let Ok(entries) = ar.entries_with_seek() else {
        return false;
    };
    for e in entries.flatten() {
        let Ok(name) = e.path() else { continue };
        let parts: Vec<&str> = name
            .to_str()
            .map(|s| s.split('/').collect())
            .unwrap_or_default();
        if parts.len() == 2 && parts[1] == "pack.txt" && e.size() <= 64 * 1024 {
            let mut text = String::new();
            if e.take(64 * 1024).read_to_string(&mut text).is_ok() {
                return text.lines().any(|l| l.trim() == "apple10_only\t1");
            }
            return false;
        }
    }
    false
}

pub fn msl_minify_wanted(ctx: &Ctx) -> bool {
    app_bool_setting(ctx, "shader_minify")
}
/// Identical files of the library share one range of the image: on, unless the run's config says `shader_dedup=0`. No shader changes, only the image's size (five libraries: 14 to 83 % less).
/// The app's `shader_dedup` row is not read: older versions wrote it with the minify switch (0 when that went off), so it never said what the player wanted of this.
pub fn lib_dedup_wanted(ctx: &Ctx) -> bool {
    ctx.cfg.get_or("shader_dedup", "1").trim() != "0"
}
/// Whether the text of the library (Metal sources, reflections) is to be stored compressed (`ibuilder_libpack`): `DM_SHADER_LIB_PACK`, else the run's config, where the app writes
/// `shader_lib_pack` from what the engine of the build reads (`dm_lib_pack_version`). `None`: nobody says, so a new library is plain and one that is there is kept.
pub fn lib_pack_asked(ctx: &Ctx) -> Option<bool> {
    let env = std::env::var("DM_SHADER_LIB_PACK").ok();
    let env = env.filter(|v| !v.trim().is_empty());
    let raw = env.or_else(|| ctx.cfg.get("shader_lib_pack").map(String::from));
    raw.map(|v| v.trim() != "0")
}
/// Whether the shader library in this folder (`DM_MSL_DIR`) holds compressed files: an engine without `dm_lib_pack_version` (engine-patches-next/0790) reads nothing of it
pub fn library_is_packed(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|rd| {
        rd.flatten().any(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.starts_with("b-")
                && name.ends_with(".img")
                && fs::File::open(e.path()).is_ok_and(|f| ibuilder_libpack::holds_records(&f))
        })
    })
}
/// FP16 relaxation of the pixel shaders: the app's `shader_fp16_relax` (Réglages › Expérimental), or a developer's `DM_SHADER_FP16=1`. Off by default.
pub fn fp16_relax_wanted(ctx: &Ctx) -> bool {
    app_bool_setting(ctx, "shader_fp16_relax") || experimental_env("DM_SHADER_FP16")
}
/// Structural deduplication of the `.metal` outputs: the app's `shader_struct_dedup` (Réglages › Expérimental). Off by default: nothing to gain on the five
/// games measured (2026-12-23), whose equal sources are equal bytes, which the library keeps once anyway.
pub fn struct_dedup_wanted(ctx: &Ctx) -> bool {
    app_bool_setting(ctx, "shader_struct_dedup")
}
/// The translator without its DebugMode: the app's « Traducteur optimisé (expérimental) » (`xlate_optimized`, Réglages). Off by default.
pub fn xlate_optimized_wanted(ctx: &Ctx) -> bool {
    app_bool_setting(ctx, "xlate_optimized")
}
/// The byte by byte search of the files no reader opens, forced on every game: the app's « Recherche générique de shaders (expérimental) » (`shader_carve`), else a
/// developer's `IBUILDER_SHADER_CARVE`. The split gets it as `SplitRequest::carve`; its default, the search only when a format is not recognized, counts as off.
pub fn shader_carve_wanted(ctx: &Ctx) -> bool {
    crate::shaders::app_setting(ctx, "shader_carve")
        .filter(|v| !v.is_empty())
        .or_else(|| crate::env::rust_option("IBUILDER_SHADER_CARVE"))
        .is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "on" | "yes" | "true"
            )
        })
}
/// OpenGL shaders kept from one session to the next: the app's « Shaders OpenGL gardés d'une session à l'autre (expérimental) » (`shader_gl_capture`). Off by
/// default. On, every boot of a game with an NVN or GL layer pack captures the GLSL it compiles (`DM_GL_CAPTURE`) and the next boot translates it (crate::glcapture).
pub fn gl_capture_wanted(ctx: &Ctx) -> bool {
    app_bool_setting(ctx, "shader_gl_capture")
}
pub fn single_file_cas_wanted(ctx: &Ctx) -> bool {
    let raw = crate::env::run_option(&*ctx.env, "IBUILDER_SINGLE_FILE_CAS")
        .filter(|s| !s.trim().is_empty())
        .or_else(|| crate::shaders::app_setting(ctx, "shader_single_file_cas"))
        .unwrap_or_else(|| "1".to_string());
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "on" | "yes" | "true"
    )
}
/// Whether stage 3 builds this game's library as AIR (`.metallib`). First that says yes or no: the game's `settings.tsv` `air_emit` row, the run's `IBUILDER_AIR_EMIT`
/// (`ctx.env`), the app's `shader_air_emit`; otherwise `AIR_EMIT_DEFAULT`. A value that is neither yes nor no is skipped (the next source decides).
pub fn air_emit_wanted(ctx: &Ctx) -> bool {
    air_emit_wanted_for(ctx, ctx.title_id().as_deref())
}
/// [`air_emit_wanted`] for a title the caller names instead of the run's profile (the app's shader-pack sync asks it before any build config exists, through
/// `ibuilder_shader_pack_sync_key`): the same sources in the same order, so what the sync matches and what stage 3 builds cannot drift apart.
pub fn air_emit_wanted_for(ctx: &Ctx, tid: Option<&str>) -> bool {
    if let Some(tid) = tid
        && let Ok(text) = crate::util::read_text(&ctx.docs.game_dir(tid).join("settings.tsv"))
    {
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = trimmed.split_once('\t')
                && k.trim() == "air_emit"
                && let Some(on) = parse_air_emit(v)
            {
                return on;
            }
        }
    }
    // the run's environment first (the app's), then the process's / typed BuildConfig: the Mac CLI runs with an empty `MapEnv`, and `IBUILDER_AIR_EMIT=0 ibuilder ...`
    // must still be heard (as `ibuilder_shaderbuild::default_air_emit` hears it)
    if let Some(on) = ctx
        .env
        .get("IBUILDER_AIR_EMIT")
        .and_then(|raw| parse_air_emit(&raw))
        .or_else(|| {
            crate::env::rust_option("IBUILDER_AIR_EMIT").and_then(|raw| parse_air_emit(&raw))
        })
    {
        return on;
    }
    crate::shaders::app_setting(ctx, "shader_air_emit")
        .and_then(|raw| parse_air_emit(&raw))
        .unwrap_or(AIR_EMIT_DEFAULT)
}
/// Lazy side-variants are NOT a setting. They leave out a pixel shader's `_bx` / `_bf` libraries AND the reflection that names them, which the engine reads to
/// draw an alpha-tested or logic-op pixel shader: a pack built so draws wrong, and nothing builds the variants later. The app's `shader_lazy_variants` row is
/// ignored; only a developer's `IBUILDER_UNSAFE_LAZY_VARIANTS=1` turns it on.
pub fn lazy_variants_wanted(_ctx: &Ctx) -> bool {
    experimental_env("IBUILDER_UNSAFE_LAZY_VARIANTS")
}
pub fn pipelined_prep_wanted(ctx: &Ctx) -> bool {
    app_bool_setting(ctx, "pipelined_metal_prep")
}
/// The pixel shaders' `fast::` rewrite is NOT a setting either: the engine already compiles every library with `mathMode = Relaxed` (engine-patches-next/0535),
/// so it measured nothing, and a `fast::` call is not invariant. The app's `shader_fp16_fast` row is ignored; only a developer's
/// `IBUILDER_EXPERIMENTAL_FP16_FAST=1` turns it on.
pub fn fp16_fast_wanted(_ctx: &Ctx) -> bool {
    experimental_env("IBUILDER_EXPERIMENTAL_FP16_FAST")
}

/// A developer's switch of the environment, `1` only.
fn experimental_env(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| v.trim() == "1")
}

/// This run's builds keep their translation cache (`shader_cache_keep=1`): their entries are written packed and touched when they hit
pub fn set_cache_keep(on: bool) {
    CACHE_KEEP.store(on, Ordering::Relaxed);
}
pub fn cache_keep() -> bool {
    CACHE_KEEP.load(Ordering::Relaxed)
}
/// This run's builds keep the translator's and SPIRV-Cross's answers too (`shader_tool_memo`)
pub fn set_tool_memo(on: bool) {
    TOOL_MEMO.store(on, Ordering::Relaxed);
}
pub fn tool_memo() -> bool {
    TOOL_MEMO.load(Ordering::Relaxed)
}

/// `shader_cache_keep=1` in the run's config, or the app setting of the same name (Réglages › Build ›
/// « Garder le cache de traduction »); the config wins when it says either way.
pub fn cache_keep_wanted(ctx: &Ctx) -> bool {
    match ctx.cfg.get_or("shader_cache_keep", "").trim() {
        "1" => return true,
        "0" => return false,
        _ => {}
    }
    matches!(
        crate::shaders::app_setting(ctx, "shader_cache_keep")
            .unwrap_or_default()
            .to_lowercase()
            .as_str(),
        "1" | "on" | "yes" | "true"
    )
}

/// The cache is kept after the build: `shader_cache_keep` says so, OR a fast-boot partial build is wanted (`fast_boot_shaders`). Its design needs it: the partial library is built first and
/// the next build completes it from the cache and the kept split, which a cache wiped after the first build would make a full build from nothing.
pub fn cache_keep_effective(ctx: &Ctx) -> bool {
    cache_keep_wanted(ctx) || fast_boot_wanted(ctx) != 0
}

/// `shader_tool_memo`: `1`/`0`; unset defaults to `false` so zero-disk in-memory translation stays active even when `shader_cache_keep` is enabled.
pub fn tool_memo_wanted(ctx: &Ctx) -> bool {
    ctx.cfg.get_or("shader_tool_memo", "").trim() == "1"
}

/// The cache's limit in bytes: `shader_cache_gib`, else 4 GiB for a kept cache and 2 GiB for one that goes after the build
pub fn cache_limit_bytes(ctx: &Ctx) -> u64 {
    let dflt = if cache_keep_effective(ctx) { 4.0 } else { 2.0 };
    let gib = ctx
        .cfg
        .get_or("shader_cache_gib", "")
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|g| g.is_finite() && *g >= 0.0)
        .unwrap_or(dflt);
    (gib * (1u64 << 30) as f64) as u64
}

/// What [`prune_lru`] saw and did
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PruneStats {
    /// files of the folder and what they take on the drive before
    pub files: usize,
    pub bytes: u64,
    /// files removed (the least recently used first) and what they took
    pub removed_files: usize,
    pub removed_bytes: u64,
}

fn walk_files(dir: &Path, out: &mut Vec<(std::time::SystemTime, u64, PathBuf)>) {
    use std::os::unix::fs::MetadataExt;
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let Ok(t) = e.file_type() else { continue };
        let path = e.path();
        if t.is_dir() {
            walk_files(&path, out);
        } else if t.is_file() && !e.file_name().to_string_lossy().contains(".tmp-") {
            let Ok(m) = e.metadata() else { continue };
            // what the file takes on the drive (512-byte blocks, as `du` counts): the limit is about the drive, and a cache of 40,000 small files is mostly rounding
            let disk = m.blocks().saturating_mul(512).max(m.len());
            out.push((m.modified().unwrap_or(std::time::UNIX_EPOCH), disk, path));
        }
    }
}

/// Brings the folder `root` (a chain's cache: entries and the tool memo) under `limit` bytes on the drive by removing the files modified longest ago (a build
/// that keeps its cache touches an entry when it hits it). Files being written (`.tmp-` names) are left alone, and a file that cannot be removed is skipped.
pub fn prune_lru(root: &Path, limit: u64) -> PruneStats {
    let mut all = Vec::new();
    walk_files(root, &mut all);
    let mut st = PruneStats {
        files: all.len(),
        bytes: all.iter().map(|a| a.1).sum(),
        ..PruneStats::default()
    };
    if st.bytes <= limit {
        return st;
    }
    all.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
    let mut have = st.bytes;
    for (_, n, path) in all {
        if have <= limit {
            break;
        }
        // Protect single-file PackCas archives (`cas-<chain>.pack`, `.idx`, `.pack.tmp`) from per-file LRU pruning, and the app's list of what it took from the NAS into one
        // (`stale_cache_reason` says why).
        let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if [".pack", ".idx", ".pack.tmp", ".applied-deltas.txt"]
            .iter()
            .any(|e| fname.ends_with(e))
        {
            continue;
        }
        if fs::remove_file(&path).is_ok() {
            have = have.saturating_sub(n);
            st.removed_files += 1;
            st.removed_bytes += n;
        }
    }
    st
}

/// Empty marker left in `Documents/shadercache/` after a disk-full failure so the next build of this game preserves an over-limit cache instead of wiping it.
pub fn failed_marker_path(cache_dir: &Path, tid: &str) -> PathBuf {
    cache_dir.join(format!("failed-{tid}"))
}

/// The translation cache every game's stage 3 shares (trap 51): `Documents/shadercache/cas-<chain>.dmsb`, a content-addressed FOLDER keyed by a digest of
/// everything a translation reads, so a shader seen in an earlier build is restored. Everything else that starts with `cas` goes first: another chain's cache
/// can never hit. Over the limit (`shader_cache_gib`, default 2) the cache starts again, unless `resuming`: an interrupted build's finished shaders are in it.
/// `None` when `shader_cache=0` (the cache stays in the work folder).
pub fn shader_cache_folder(ctx: &Ctx, chain: &str, resuming: bool) -> Option<PathBuf> {
    if ctx.cfg.get_or("shader_cache", "1") == "0" {
        ctx.log("shader cache: off (shader_cache=0)");
        return None;
    }
    let dir = ctx.docs.shader_cache();
    if let Err(e) = fs::create_dir_all(&dir) {
        ctx.log(&format!("shader cache: [RED] {} cannot be made ({e}): this build keeps its cache in its work folder", dir.display()));
        return None;
    }
    let own_tid = ctx.title_id().unwrap_or_default();
    let resuming =
        resuming || (!own_tid.is_empty() && failed_marker_path(&dir, &own_tid).is_file());
    let other_paused = crate::shaders::other_paused_work_exists(&ctx.shader_packs, &own_tid);
    for name in list_names(&dir) {
        let Some(why) = stale_cache_reason(&name, chain) else {
            continue;
        };
        if other_paused {
            ctx.log(&format!(
                "shader cache: {name} kept for another paused build ({why})"
            ));
            continue;
        }
        let path = dir.join(&name);
        // `remove_file` cannot remove a folder (and `remove_dir_all` follows no link: a symlink is a file here)
        let removed = if fs::symlink_metadata(&path)
            .map(|m| m.is_dir())
            .unwrap_or(false)
        {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        match removed {
            Ok(()) => ctx.log(&format!("shader cache: {name} removed ({why})")),
            Err(e) => ctx.log(&format!("shader cache: {name} could not be removed: {e}")),
        }
    }
    let limit = cache_limit_bytes(ctx) as f64;
    let have = folder_bytes(&dir);
    if have as f64 > limit && cache_keep_effective(ctx) && !resuming && !other_paused {
        // a kept cache that outgrew its limit loses its least recently used entries, not all of them
        let st = prune_lru(&dir, limit as u64);
        ctx.log(&format!(
            "shader cache: {} was over the {} limit, the least recently used entries went ({} files, {} removed)",
            gib_text(have as f64),
            gib_text(limit),
            st.removed_files,
            gib_text(st.removed_bytes as f64)
        ));
    } else if have as f64 > limit && (resuming || other_paused) {
        ctx.log(&format!(
            "shader cache: {} is over the {} limit, kept for now: {}",
            gib_text(have as f64),
            gib_text(limit),
            if resuming {
                "this build resumes an interrupted one that left its shaders in it"
            } else {
                "another paused build still needs its shaders in it"
            }
        ));
    } else if have as f64 > limit {
        rmtree(&dir);
        let _ = fs::create_dir_all(&dir);
        ctx.log(&format!(
            "shader cache: {} was over the {} limit, started again",
            gib_text(have as f64),
            gib_text(limit)
        ));
    } else {
        ctx.log(&format!(
            "shader cache: {} ({}, limit {}): shaders already translated for any game are restored",
            dir.display(),
            gib_text(have as f64),
            gib_text(limit)
        ));
    }
    Some(dir)
}

/// `aoc_images`: the game's add-on content images, `Documents/games/<id>/aoc/<index>.img`, in index order (2 before 10): what the boot names as DM_AOC_DIR, and
/// what stage 3 reads beside the game's RomFS.
pub fn aoc_images(ctx: &Ctx, tid: &str) -> Vec<PathBuf> {
    let aoc = ctx.docs.game_dir(tid).join("aoc");
    let mut names: Vec<String> = list_names(&aoc)
        .into_iter()
        .filter(|n| n.ends_with(".img") && !n.starts_with('.'))
        .collect();
    names.sort_by_key(|n| {
        let stem = &n[..n.len() - 4];
        if !stem.is_empty() && stem.bytes().all(|c| c.is_ascii_digit()) {
            (
                0u8,
                stem.parse::<u128>().unwrap_or(u128::MAX),
                String::new(),
            )
        } else {
            (1u8, 0, n.clone())
        }
    });
    names.into_iter().map(|n| aoc.join(n)).collect()
}

/// `dlc_signature`: the DLC set a shader library was split with: `index:size` of each image ('-' for none). A DLC added, removed or replaced by another version
/// changes it, so the library is split again with it.
pub fn dlc_signature(images: &[PathBuf]) -> String {
    let sig: Vec<String> = images
        .iter()
        .filter_map(|p| {
            let size = fs::metadata(p).ok()?.len();
            let base = p.file_name()?.to_string_lossy().into_owned();
            Some(format!("{}:{size}", &base[..base.len().saturating_sub(4)]))
        })
        .collect();
    if sig.is_empty() {
        "-".to_string()
    } else {
        sig.join(",")
    }
}

/// `stale_dlc`: `(had, want)` when a library built ON THIS DEVICE was split with another DLC set than the one installed now (a library from before the field counts
/// as split with none), else `None`. An imported pack is never second-guessed.
pub fn stale_dlc(pack: &Path, want: &str) -> Option<(String, String)> {
    let rows = crate::shaders::pack_rows(&read_text(&pack.join("pack.txt")).ok()?);
    if !rows
        .get("made")
        .map(|m| m.starts_with("on this device"))
        .unwrap_or(false)
    {
        return None;
    }
    let have = rows
        .get("dlc")
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| "-".to_string());
    if have != want {
        Some((have, want.to_string()))
    } else {
        None
    }
}

#[cfg(test)]
mod stale_cache_tests {
    use super::*;

    #[test]
    fn the_single_file_cache_of_this_chain_is_not_stale() {
        let c = "ce42b3f44d72";
        for ext in ["pack", "idx", "pack.tmp", "applied-deltas.txt"] {
            assert_eq!(
                stale_cache_reason(&format!("cas-{c}.{ext}"), c),
                None,
                "{ext}"
            );
            assert!(
                stale_cache_reason(&format!("cas-other.{ext}"), c).is_some(),
                "{ext}"
            );
        }
        assert_eq!(stale_cache_reason(&shader_cache_name(c), c), None);
        assert!(stale_cache_reason(&format!("cas-{c}.db"), c).is_some());
        assert!(stale_cache_reason(&shader_cache_name("other"), c).is_some());
    }

    #[test]
    fn packs_are_the_apps_own_only_under_documents_shaders_without_dotdot() {
        let docs = std::env::temp_dir().join("ibx-packs-app");
        let mut ctx = Ctx::builder(&docs).build();
        assert!(packs_are_the_apps(&ctx), "Documents/shaders itself");
        ctx.shader_packs = ctx.docs.shaders().join("classic_v1");
        assert!(packs_are_the_apps(&ctx), "a cache profile under it");
        ctx.shader_packs = ctx.docs.shaders().join("..").join("Elsewhere");
        assert!(!packs_are_the_apps(&ctx), "`..` leaves the folder");
        ctx.shader_packs = ctx.docs.shaders().join("classic_v1/../../Elsewhere");
        assert!(!packs_are_the_apps(&ctx));
        ctx.shader_packs = PathBuf::from("/B/ExportedGame/shaders");
        assert!(!packs_are_the_apps(&ctx), "an exported bundle");

        #[cfg(target_vendor = "apple")]
        {
            let mut ctx_apple =
                Ctx::builder("/private/var/mobile/Containers/Data/Application/UUID/Documents")
                    .build();
            ctx_apple.shader_packs = PathBuf::from(
                "/var/mobile/Containers/Data/Application/UUID/Documents/shaders/classic_v1",
            );
            assert!(
                packs_are_the_apps(&ctx_apple),
                "/var vs /private/var on iOS must still be recognized as the app's own"
            );
            ctx_apple.shader_packs = PathBuf::from(
                "/var/mobile/Containers/Data/Application/UUID/Documents/shaders/../other",
            );
            assert!(!packs_are_the_apps(&ctx_apple), "`..` still rejected");
        }
    }

    #[test]
    fn top_up_pack_replaces_empty_provisional_seed_list_with_official_gz() {
        use flate2::{Compression, write::GzEncoder};
        use std::io::Write;

        let root = std::env::temp_dir().join(format!("hc-empty-seed-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let docs = root.join("docs");
        let bundle = root.join("bundle");
        let tid = "01006CF00CF60000";
        let pack = docs.join("shaders").join(tid);
        fs::create_dir_all(&pack).unwrap();
        fs::write(
            pack.join("shader_map.tsv"),
            "package\tidx\tstage\tdm_ctl_sha16\np\t0\tps\t0000000000000001\n",
        )
        .unwrap();
        // Provisional build left an empty (0 data rows) pso_manifest.tsv
        fs::write(
            pack.join(crate::seedlist::SEED_TSV),
            "# empty provisional\n",
        )
        .unwrap();

        // Official profile now ships a non-empty pso_manifest.tsv.gz
        let gdir = bundle.join("dm").join("games").join(tid);
        fs::create_dir_all(&gdir).unwrap();
        let seed_txt = "S\t0000000000000001_b\t0\nR\t0001\n";
        let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(seed_txt.as_bytes()).unwrap();
        let gz = enc.finish().unwrap();
        fs::write(gdir.join(crate::seedlist::SEED_GZ), &gz).unwrap();

        let ctx = Ctx::builder(&docs).bundle(&bundle).build();
        assert_eq!(predicted_seed_lines(&ctx, tid), Some(2));

        let added = top_up_pack(&ctx, tid, &pack);
        assert_eq!(added, vec![crate::seedlist::SEED_GZ.to_string()]);
        assert!(is_file(&pack.join(crate::seedlist::SEED_GZ)));
        assert_eq!(
            crate::profile::seed_list_lines(&crate::seedlist::seed_in(&pack)).unwrap(),
            2
        );
        // Subsequent call is idempotent (now non-empty)
        assert!(top_up_pack(&ctx, tid, &pack).is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    /// The list the app downloaded takes the place of the bundle's: beside the shader map of a pack that has none, or that a build made with the mesh pairs alone; the pairs being
    /// the ones the library was built from, nothing is said to be missing from it. A list a start compiles from is never replaced.
    #[test]
    fn the_downloaded_list_reaches_a_pack_built_without_it() {
        use crate::seedlist::{SEED_GZ, SEED_TSV};
        use crate::testutil::{TempDir, write};
        let tid = "0100416004C00000";
        let run = |own: Option<&str>, list: &str| {
            let t = TempDir::new("downloaded-list");
            let log = crate::log::MemLog::new();
            let ctx = Ctx::builder(t.join("Documents"))
                .bundle(t.join("app"))
                .log(log.clone())
                .build();
            let pack = ctx.shader_packs.join(tid);
            write(
                pack.join("shader_map.tsv"),
                "package\tidx\tstage\tdm_ctl_sha16\np\t0\tps\t0000000000000001\n",
            );
            if let Some(own) = own {
                write(pack.join(SEED_TSV), own);
            }
            write(t.join("Documents/seed-lists").join(tid).join(SEED_GZ), list);
            let predicted = predicted_seed_lines(&ctx, tid);
            let added = top_up_pack(&ctx, tid, &pack);
            let lines =
                crate::profile::seed_list_lines(&crate::seedlist::seed_in(&pack)).unwrap_or(0);
            assert_eq!(predicted, Some(lines));
            let orange = log.lines().iter().any(|l| l.contains("[ORANGE]"));
            let placed = place_downloaded_list(ctx.docs.root(), &pack, tid);
            assert!(!placed, "there already");
            (added, lines, orange)
        };
        let list = "S\taa_b\t0\nR\t01\nG\tv\tg\n";
        let gz = vec![SEED_GZ.to_string()];
        assert_eq!(run(None, list).1, 3, "a pack with no list");
        assert_eq!(
            run(Some("G\tv\tg\n"), list),
            (gz.clone(), 3, false),
            "built with the same mesh pairs"
        );
        assert_eq!(
            run(Some("G\tv\tother\n"), list),
            (gz.clone(), 3, true),
            "built with other pairs: said"
        );
        assert_eq!(
            run(Some("# empty\n"), list),
            (gz, 3, true),
            "built with none: said, as before"
        );
        assert_eq!(
            run(Some("S\tbb_b\t0\nG\tv\tg\n"), list),
            (vec![], 2, false),
            "its own list stays"
        );
    }

    /// « Préparer les shaders » reads the pack before any boot has topped it up.
    #[test]
    fn a_downloaded_list_is_placed_for_the_preparation() {
        use crate::seedlist::{SEED_GZ, SEED_TSV};
        use crate::testutil::{TempDir, write};
        let t = TempDir::new("placed-list");
        let (docs, tid) = (t.join("Documents"), "0100416004C00000");
        let pack = docs.join("shaders").join(tid);
        let list = docs.join("seed-lists").join(tid).join(SEED_GZ);
        write(&list, "S\taa_b\t0\n");
        assert!(!place_downloaded_list(&docs, &pack, tid), "no pack");
        write(
            pack.join("shader_map.tsv"),
            "package\tidx\np\t0\tps\t0000000000000001\n",
        );
        write(pack.join(SEED_TSV), "G\tv\tg\n");
        assert!(place_downloaded_list(&docs, &pack, tid));
        assert_eq!(fs::read(pack.join(SEED_GZ)).unwrap(), b"S\taa_b\t0\n");
        write(&list, "S\tcc_b\t0\n");
        assert!(
            !place_downloaded_list(&docs, &pack, tid),
            "a list in place stays"
        );
        fs::remove_file(pack.join(SEED_GZ)).unwrap();
        write(&list, [0x1f, 0x8b, 8, 0, 1]);
        assert!(!place_downloaded_list(&docs, &pack, tid), "a damaged list");
    }

    /// ibuilder_profile::upstream: an upstream folder with only `pso_manifest.tsv.gz` (no `game.tsv`) is cached in `Documents/profiles-cache/<id>/` while the
    /// guessed profile (`profile-derived/<id>/`, its empty `pso_manifest.tsv`) stays the game's table: the top-up still brings the list to the pack.
    #[test]
    fn top_up_pack_takes_a_pipeline_list_only_upstream_cache_beside_a_guessed_profile() {
        use flate2::{Compression, write::GzEncoder};
        use std::io::Write;

        let root = std::env::temp_dir().join(format!("hc-seed-only-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let docs = root.join("docs");
        let bundle = root.join("bundle");
        let tid = "0100BBBB00000001";
        let pack = docs.join("shaders").join(tid);
        fs::create_dir_all(&pack).unwrap();
        fs::write(
            pack.join("shader_map.tsv"),
            "package\tidx\tstage\tdm_ctl_sha16\np\t0\tps\t0000000000000001\n",
        )
        .unwrap();
        // the guessed profile and its empty list, copied into the pack by the build
        let derived = docs.join("profile-derived").join(tid);
        fs::create_dir_all(&derived).unwrap();
        fs::write(derived.join("game.tsv"), "# Provisional game profile\n").unwrap();
        fs::write(derived.join(crate::seedlist::SEED_TSV), "# provisional\n").unwrap();
        fs::write(pack.join(crate::seedlist::SEED_TSV), "# provisional\n").unwrap();
        // the upstream cache: a pipeline list and its record, no game.tsv
        let cache = docs.join("profiles-cache").join(tid);
        fs::create_dir_all(&cache).unwrap();
        let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(b"S\t0000000000000001_b\t0\nR\t0001\n")
            .unwrap();
        fs::write(cache.join(crate::seedlist::SEED_GZ), enc.finish().unwrap()).unwrap();

        let ctx = Ctx::builder(&docs).bundle(&bundle).build();
        assert_eq!(
            crate::profile::table_dir(&ctx, tid),
            Some(derived.clone()),
            "the guessed profile stays the game's table"
        );
        assert_eq!(predicted_seed_lines(&ctx, tid), Some(2));
        assert_eq!(
            top_up_pack(&ctx, tid, &pack),
            vec![crate::seedlist::SEED_GZ.to_string()]
        );
        assert_eq!(
            crate::profile::seed_list_lines(&crate::seedlist::seed_in(&pack)).unwrap(),
            2
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// C2-C-3.30: the lists of a collection's other programs are in the shared pack, once, whatever the first program has, and stay there when its own list changes
    #[test]
    fn a_collections_pack_lists_the_shaders_of_every_program() {
        use crate::testutil::write;
        let d = crate::testutil::TempDir::new("programs-lists");
        let mut ctx = Ctx::builder(d.path()).build();
        ctx.bundle = d.join("app");
        let (tid, two, three) = (
            "0100670014482000",
            "0100670014482001",
            "0400670014482002", // a Switch 2 edition: another prefix
        );
        let games = ctx.bundle.join("dm/games");
        write(
            games.join(tid).join("game.tsv"),
            format!("programs\t1={two} 2={three}\n"),
        );
        write(
            games.join(two).join("pso_manifest.tsv"),
            "# head\r\nR\taa\r\nR\tbb\r\nG\tv\tf\r\n",
        );
        write(
            games.join(two).join("shader_seen.tsv"),
            "key\tstage\ns2\tv\n",
        );
        write(games.join(three).join("pso_manifest.tsv"), "R\tbb\nR\tcc");
        let pack = ctx.shader_packs.join(tid);
        write(
            pack.join("shader_map.tsv"),
            "package\tindex\tstage\tdm_ctl_sha16\tsource\np\t0\tv\tabc\ts\n",
        );
        let listed = |name: &str| -> Vec<String> {
            crate::seedlist::read_list_text(&pack.join(name))
                .lines()
                .filter(|l| !l.starts_with('#'))
                .map(str::to_string)
                .collect()
        };
        // the first program has no list at all: the others' make one, a plain one that the game's own takes the place of in either form; `shader_seen.tsv` is an order, and is not made
        top_up_pack(&ctx, tid, &pack);
        assert_eq!(listed("pso_manifest.tsv"), ["R\taa", "R\tbb", "R\tcc"]);
        let plain = games.join(tid).join("pso_manifest.tsv");
        write(&plain, "R\t00\n");
        top_up_pack(&ctx, tid, &pack);
        assert_eq!(
            listed("pso_manifest.tsv"),
            ["R\t00", "R\taa", "R\tbb", "R\tcc"]
        );
        fs::remove_file(&plain).unwrap();
        for f in ["pso_manifest.tsv", REFRESH_STAMP] {
            fs::remove_file(pack.join(f)).unwrap();
        }
        top_up_pack(&ctx, tid, &pack);
        assert!(!pack.join("shader_seen.tsv").exists());
        // an app that carries its own list: it takes the place of that one, and the others' follow it
        let own = "# own\nR\t11\nR\taa\nG\tx\ty";
        crate::testutil::write(games.join(tid).join("pso_manifest.tsv.gz"), own);
        write(
            games.join(tid).join("shader_seen.tsv"),
            "key\tstage\ns1\tv\n",
        );
        top_up_pack(&ctx, tid, &pack);
        let all = ["R\t11", "R\taa", "G\tx\ty", "R\tbb", "R\tcc"];
        assert_eq!(listed("pso_manifest.tsv.gz"), all);
        assert_eq!(listed("shader_seen.tsv"), ["key\tstage", "s1\tv", "s2\tv"]);
        assert_eq!(predicted_seed_lines(&ctx, tid), Some(5), "all of them");
        // nothing changed: nothing is written
        let before = crate::testutil::tree_listing(&pack);
        let modified = || {
            fs::metadata(pack.join("pso_manifest.tsv.gz"))
                .and_then(|m| m.modified())
                .unwrap()
        };
        let at = modified();
        top_up_pack(&ctx, tid, &pack);
        assert_eq!(crate::testutil::tree_listing(&pack), before);
        assert_eq!(modified(), at);
        // a list replaced under it (a refresh): the others' rows are added again
        write(pack.join("pso_manifest.tsv.gz"), "R\t22\n");
        top_up_pack(&ctx, tid, &pack);
        assert_eq!(
            listed("pso_manifest.tsv.gz"),
            ["R\t22", "R\taa", "R\tbb", "R\tcc"]
        );
        // a game that is no collection: untouched
        write(games.join(tid).join("game.tsv"), "name\tx\n");
        write(pack.join("pso_manifest.tsv.gz"), "R\t33\n");
        top_up_pack(&ctx, tid, &pack);
        assert_eq!(listed("pso_manifest.tsv.gz"), ["R\t33"]);
    }

    /// The app's own rows for a game (`pso_extra.tsv`) follow the engine's in the pack, once, and come back when a refresh brings another list
    #[test]
    fn the_apps_own_rows_follow_the_engines_list() {
        use crate::testutil::write;
        let d = crate::testutil::TempDir::new("extra-rows");
        let mut ctx = Ctx::builder(d.path()).build();
        ctx.bundle = d.join("app");
        let tid = "0100A0800E9C4000";
        let game = ctx.bundle.join("dm/games").join(tid);
        write(game.join("game.tsv"), "name\tx\n");
        write(game.join("pso_manifest.tsv.gz"), "R\t11\nR\taa\n");
        write(game.join(SEED_EXTRA), "# recorded here\nR\taa\nR\tbb\n");
        let pack = ctx.shader_packs.join(tid);
        write(
            pack.join("shader_map.tsv"),
            "package\tindex\tstage\tdm_ctl_sha16\tsource\np\t0\tv\tabc\ts\n",
        );
        let listed = || {
            let text = crate::seedlist::read_list_text(&pack.join("pso_manifest.tsv.gz"));
            let rows = text.lines().filter(|l| !l.starts_with('#'));
            rows.map(str::to_string).collect::<Vec<_>>()
        };
        for _ in 0..2 {
            top_up_pack(&ctx, tid, &pack);
            assert_eq!(listed(), ["R\t11", "R\taa", "R\tbb"]);
        }
        assert!(!pack.join(SEED_EXTRA).exists(), "merged, not copied");
        write(pack.join("pso_manifest.tsv.gz"), "R\t22\n");
        top_up_pack(&ctx, tid, &pack);
        assert_eq!(listed(), ["R\t22", "R\taa", "R\tbb"]);
    }

    #[test]
    fn top_up_pack_replaces_empty_seed_tsv_with_non_empty_tsv_but_skips_empty_source() {
        let root = std::env::temp_dir().join(format!("hc-empty-seed-tsv-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let docs = root.join("docs");
        let bundle = root.join("bundle");
        let tid = "01006CF00CF60001";
        let pack = docs.join("shaders").join(tid);
        fs::create_dir_all(&pack).unwrap();
        fs::write(
            pack.join("shader_map.tsv"),
            "package\tidx\tstage\tdm_ctl_sha16\np\t0\tps\t0000000000000001\n",
        )
        .unwrap();
        fs::write(pack.join(crate::seedlist::SEED_TSV), "").unwrap();

        let gdir = bundle.join("dm").join("games").join(tid);
        fs::create_dir_all(&gdir).unwrap();
        fs::write(gdir.join(crate::seedlist::SEED_TSV), "# still empty\n").unwrap();

        let ctx = Ctx::builder(&docs).bundle(&bundle).build();
        assert!(
            top_up_pack(&ctx, tid, &pack).is_empty(),
            "empty source must not replace empty file"
        );

        fs::write(
            gdir.join(crate::seedlist::SEED_TSV),
            "S\t0000000000000001_b\t0\n",
        )
        .unwrap();
        assert_eq!(predicted_seed_lines(&ctx, tid), Some(1));
        let added = top_up_pack(&ctx, tid, &pack);
        assert_eq!(added, vec![crate::seedlist::SEED_TSV.to_string()]);
        assert_eq!(
            fs::read_to_string(pack.join(crate::seedlist::SEED_TSV)).unwrap(),
            "S\t0000000000000001_b\t0\n"
        );

        let _ = fs::remove_dir_all(&root);
    }

    fn pack_with(path: &Path, members: &[(&str, u64, &[u8])]) {
        let mut b = tar::Builder::new(fs::File::create(path).unwrap());
        for (name, size, data) in members {
            let mut h = tar::Header::new_gnu();
            h.set_path(name).unwrap();
            h.set_size(*size);
            h.set_mode(0o644);
            h.set_entry_type(tar::EntryType::Regular);
            h.set_cksum();
            b.append(&h, *data).unwrap();
        }
        b.finish().unwrap();
    }

    #[test]
    fn unpack_pack_tar_is_bounded_by_the_tar_size_not_a_fixed_cap() {
        let root =
            ScratchDir(std::env::temp_dir().join(format!("hc-pack-size-{}", std::process::id())));
        let _ = fs::remove_dir_all(root.path());
        fs::create_dir_all(root.path()).unwrap();
        let tid = "0100AAAAAAAAAAAA";
        let ok = root.path().join("ok.tar");
        pack_with(
            &ok,
            &[
                ("0100AAAAAAAAAAAA/pack.txt", 3, b"abc"),
                ("0100AAAAAAAAAAAA/b-0/lib.bin", 5, b"12345"),
            ],
        );
        let out = root.path().join("out");
        unpack_pack_tar(&ok, tid, &out, false).unwrap();
        assert_eq!(fs::read(out.join("b-0/lib.bin")).unwrap(), b"12345");
        unpack_pack_tar(&ok, tid, &out, true).unwrap();

        // a header that claims more than the whole tar holds (a skeleton counts it without reading it) is refused
        let lie = root.path().join("lie.tar");
        pack_with(&lie, &[("0100AAAAAAAAAAAA/b-0/lib.bin", 1 << 40, b"")]);
        let err = unpack_pack_tar(&lie, tid, &out, true).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn install_shader_packs_refuses_double_slash_and_symlinks() {
        let root = std::env::temp_dir().join(format!("hc-pack-sec-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let docs = root.join("docs");
        fs::create_dir_all(&docs).unwrap();
        let victim = root.join("victim.txt");
        fs::write(&victim, b"SAFE").unwrap();

        let tar_path = docs.join("0100AAAAAAAAAAAA.shaders.tar");
        {
            let f = fs::File::create(&tar_path).unwrap();
            let mut b = tar::Builder::new(f);
            let evil_name = format!("0100AAAAAAAAAAAA/{}", victim.to_string_lossy());
            let mut h = tar::Header::new_gnu();
            let nb = evil_name.as_bytes();
            assert!(nb.len() < 100);
            h.as_mut_bytes()[..nb.len()].copy_from_slice(nb);
            h.set_size(4);
            h.set_mode(0o644);
            h.set_entry_type(tar::EntryType::Regular);
            h.set_cksum();
            b.append(&h, &b"PWN!"[..]).unwrap();
            b.finish().unwrap();
        }
        let ctx = Ctx::builder(&docs).build();
        let done = install_shader_packs(&ctx);
        assert!(done.is_empty());
        assert_eq!(fs::read(&victim).unwrap(), b"SAFE");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pso_nowait_default_matches_top_up_pack_equivalence() {
        use flate2::{Compression, write::GzEncoder};
        use sha2::Digest;
        use std::io::Write;

        let root = std::env::temp_dir().join(format!("hc-seed-eq-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let docs = root.join("docs");
        let bundle = root.join("bundle");
        let tid = "0100BBBBBBBBBBBB";
        let big_count = (crate::profile::PSO_NOWAIT_BIG_LIST_LINES + 10) as usize;
        let hex_sha256 = |bytes: &[u8]| -> String {
            let mut h = sha2::Sha256::new();
            h.update(bytes);
            h.finalize().iter().map(|b| format!("{b:02x}")).collect()
        };

        let make_seed = |n: usize, keys: &[&str]| -> String {
            let mut s = String::new();
            for (i, k) in keys.iter().enumerate() {
                s.push_str(&format!("S\t{k}_b\t{i}\n"));
            }
            for i in keys.len()..n {
                s.push_str(&format!("S\t{:016x}_b\t{i}\n", 0xdead_0000usize + i));
            }
            s
        };
        let gzip_bytes = |text: &str| -> Vec<u8> {
            let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
            enc.write_all(text.as_bytes()).unwrap();
            enc.finish().unwrap()
        };

        // Case 1: pack has small SEED_TSV, refresh has big SEED_GZ with fewer known shaders -> kept (default "0")
        let pack = docs.join("shaders").join(tid);
        fs::create_dir_all(&pack).unwrap();
        let mut smap = String::from("package\tidx\tstage\tdm_ctl_sha16\n");
        for i in 0..5 {
            smap.push_str(&format!("p\t{i}\tps\t000000000000000{i}\n"));
        }
        fs::write(pack.join("shader_map.tsv"), &smap).unwrap();
        let small_tsv = make_seed(
            3,
            &["0000000000000000", "0000000000000001", "0000000000000002"],
        );
        fs::write(pack.join(crate::seedlist::SEED_TSV), &small_tsv).unwrap();

        let mut ctx = Ctx::builder(&docs).bundle(&bundle).build();
        let rdir = crate::refresh::profiles_refresh_beside(&ctx.docs.profile_derived()).join(tid);
        fs::create_dir_all(&rdir).unwrap();
        let big_unknown_gz = gzip_bytes(&make_seed(big_count, &["ffffffffffffffff"]));
        fs::write(rdir.join(crate::seedlist::SEED_GZ), &big_unknown_gz).unwrap();
        // refresh.txt with matching size/blob
        let blob_hex = hex_sha256(&big_unknown_gz);
        let write_refresh_txt = |commit_ch: char, name: &str, size: u64, blob_hex: &str| {
            let commit: String = std::iter::repeat_n(commit_ch, 40).collect();
            let tree = "1".repeat(40);
            let blob = &blob_hex[..40];
            let txt = format!(
                "id\t{tid}\ncommit\t{commit}\ntree\t{tree}\nchecked_unix\t100\nchanged_unix\t100\nfile\t{name}\t{size}\t{blob}\n"
            );
            fs::write(rdir.join("refresh.txt"), txt).unwrap();
        };
        write_refresh_txt(
            'a',
            crate::seedlist::SEED_GZ,
            big_unknown_gz.len() as u64,
            &blob_hex,
        );

        let pred_before = crate::profile::pso_nowait_default(&ctx, tid);
        top_up_pack(&ctx, tid, &pack);
        let actual_after = crate::profile::pso_nowait_default(&ctx, tid);
        assert_eq!(pred_before, "0");
        assert_eq!(pred_before, actual_after);

        // Case 2: refresh has big SEED_GZ with MORE known shaders -> applied (both predict and become "1")
        let big_known_gz = gzip_bytes(&make_seed(
            big_count,
            &[
                "0000000000000000",
                "0000000000000001",
                "0000000000000002",
                "0000000000000003",
            ],
        ));
        fs::write(rdir.join(crate::seedlist::SEED_GZ), &big_known_gz).unwrap();
        let blob_hex2 = hex_sha256(&big_known_gz);
        write_refresh_txt(
            'b',
            crate::seedlist::SEED_GZ,
            big_known_gz.len() as u64,
            &blob_hex2,
        );

        let pred2 = crate::profile::pso_nowait_default(&ctx, tid);
        top_up_pack(&ctx, tid, &pack);
        let actual2 = crate::profile::pso_nowait_default(&ctx, tid);
        assert_eq!(pred2, "1");
        assert_eq!(pred2, actual2);
        assert!(is_file(&pack.join(crate::seedlist::SEED_GZ)));

        // Case 3: SEED_TSV in refresh while SEED_GZ exists -> NOT stamped "kept"
        fs::write(rdir.join(crate::seedlist::SEED_TSV), &small_tsv).unwrap();
        let blob3 = hex_sha256(small_tsv.as_bytes());
        write_refresh_txt(
            'c',
            crate::seedlist::SEED_TSV,
            small_tsv.len() as u64,
            &blob3,
        );
        top_up_pack(&ctx, tid, &pack);
        assert!(!read_stamp(&pack).contains_key(crate::seedlist::SEED_TSV));

        // Case 4: !packs_are_the_apps(ctx) -> refresh ignored
        ctx.shader_packs = root.join("exported").join("shaders");
        fs::create_dir_all(ctx.shader_packs.join(tid)).unwrap();
        fs::write(
            ctx.shader_packs.join(tid).join(crate::seedlist::SEED_TSV),
            &small_tsv,
        )
        .unwrap();
        assert_eq!(crate::profile::pso_nowait_default(&ctx, tid), "0");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn truncated_pack_tar_is_quarantined_to_bad() {
        let root =
            std::env::temp_dir().join(format!("ibuilder-shaderpack-trunc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let docs = root.join("Documents");
        let bundle = root.join("Bundle");
        fs::create_dir_all(&docs).unwrap();
        fs::create_dir_all(&bundle).unwrap();

        let tid = "0100000000010000";
        let tar_path = docs.join(format!("{tid}{SHADER_PACK_SUFFIX}"));
        {
            let mut builder = tar::Builder::new(fs::File::create(&tar_path).unwrap());
            let payload = vec![b'A'; 4096];
            let mut header = tar::Header::new_gnu();
            header.set_size(payload.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, format!("{tid}/shader_map.tsv"), &payload[..])
                .unwrap();
            builder.finish().unwrap();
        }
        // Truncate inside the entry payload (header is 512 bytes, keep only 1024 bytes total).
        fs::OpenOptions::new()
            .write(true)
            .open(&tar_path)
            .unwrap()
            .set_len(1024)
            .unwrap();

        let ctx = Ctx::builder(&docs).bundle(&bundle).build();
        let installed = install_shader_packs(&ctx);
        assert!(installed.is_empty());
        assert!(
            !tar_path.exists(),
            "truncated .shaders.tar must be quarantined"
        );
        let bad_path = docs.join(format!("{tid}{SHADER_PACK_SUFFIX}.bad"));
        assert!(
            bad_path.exists(),
            "truncated .shaders.tar must be renamed to .bad"
        );

        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod apple10_tar_tests {
    use super::*;
    use std::io::Cursor;

    /// A pack archive in name order: the image first, then `pack.txt`.
    fn pack_tar(image: usize) -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        for (name, data) in [
            ("0100ABC000000000/b-x.img", vec![0u8; image]),
            (
                "0100ABC000000000/pack.txt",
                b"made\ton mac\napple10_only\t1\n".to_vec(),
            ),
        ] {
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            b.append_data(&mut h, name, data.as_slice()).unwrap();
        }
        b.into_inner().unwrap()
    }

    struct Counting(Cursor<Vec<u8>>, u64);
    impl Read for Counting {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.0.read(buf)?;
            self.1 += n as u64;
            Ok(n)
        }
    }
    impl io::Seek for Counting {
        fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
            self.0.seek(to)
        }
    }

    #[test]
    fn the_image_is_sought_over_not_read() {
        let mut r = Counting(Cursor::new(pack_tar(4 << 20)), 0);
        assert!(tar_is_apple10_only(&mut r));
        assert!(r.1 < 64 << 10, "{} bytes read", r.1);
    }

    #[test]
    fn no_predictor_judges_an_apple10_only_tar_the_install_refuses() {
        let d = crate::testutil::TempDir::new("apple10-view");
        let ctx = Ctx::builder(d.path()).build();
        crate::testutil::write(ctx.docs.root().join("env.txt"), "IBUILDER_PV_FALLBACK=1\n");
        fs::write(ctx.docs.join("0100ABC000000000.shaders.tar"), pack_tar(64)).unwrap();
        assert!(pending_install_view(&ctx, "0100ABC000000000").is_none());
        crate::testutil::write(ctx.docs.root().join("env.txt"), "IBUILDER_PV_FALLBACK=0\n");
        assert!(pending_install_view(&ctx, "0100ABC000000000").is_some());
    }
}
