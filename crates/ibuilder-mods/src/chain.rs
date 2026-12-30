//! The build chain's hooks (stage 2): what the enabled mods' exefs patches do to each module, the patched copy the rewrite reads, and the note of what a
//! rewrite saw.

use crate::error::{ModsError, Result};
use crate::nso::{nso_build_id, patch_nso};
use crate::patch::{Patch, bid_matches, exefs_patches};
use crate::pyfmt::{self, os_error};
use crate::store::{exefs_signature, game_dir};
use crate::{APPLIED_NAME, BUILD_IDS_NAME, MODS_REF_DIR, NSO_HEADER, PATCHED_DIR};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Maximum number of saved `main` NSO reference images kept in `games/<tid>/mods-ref/` (current + previous build only).
const MAX_MODS_REFS: usize = 2;

/// True when the game has at least one stored mod or cheat file (`mods/<mod>/`, `cheats/*.txt`, or `cheats-run/*.txt`).
/// Unmodded games skip saving `main` NSO copies in `mods-ref/` to avoid wasting storage.
pub(crate) fn game_has_mods_or_cheats(gdir: &Path) -> bool {
    let mods_root = gdir.join("mods");
    if let Ok(rd) = fs::read_dir(&mods_root) {
        for e in rd.filter_map(|e| e.ok()) {
            let Ok(name) = e.file_name().into_string() else {
                continue;
            };
            if !name.starts_with('.') && mods_root.join(&name).is_dir() {
                return true;
            }
        }
    }
    for sub in ["cheats", crate::CHEATS_DIR] {
        let dir = gdir.join(sub);
        if let Ok(rd) = fs::read_dir(&dir) {
            for e in rd.filter_map(|e| e.ok()) {
                let Ok(name) = e.file_name().into_string() else {
                    continue;
                };
                if !name.starts_with('.')
                    && name.to_ascii_lowercase().ends_with(".txt")
                    && dir.join(&name).is_file()
                {
                    return true;
                }
            }
        }
    }
    false
}

/// A module name from the configuration (`modules`) is joined to the ExeFS folder and to `mods-exefs/`: only a plain file name is (not empty, not
/// `.` or `..`, no `/`, `\` or NUL), so a hand-edited configuration cannot make the chain read or write outside them. The Python joins it as it is.
pub fn is_module_name(m: &str) -> bool {
    !m.is_empty() && m != "." && m != ".." && !m.contains(['/', '\\', '\0'])
}

/// The log of the Python functions (`log=print`): one line per call.
pub type Log<'a> = &'a mut dyn FnMut(&str);

/// What `plan` found for one module: the digest of the patches that name it (the rewrite cache key's input) and those patches.
#[derive(Debug, Clone)]
pub struct PlanEntry {
    pub digest: String,
    pub patches: Vec<Patch>,
}

/// `{module: (digest, [Patch])}` for the modules some patch names by build id, in the order of the module list.
#[derive(Debug, Clone, Default)]
pub struct ModPlan {
    pub modules: Vec<(String, PlanEntry)>,
}

impl ModPlan {
    pub fn get(&self, module: &str) -> Option<&PlanEntry> {
        self.modules
            .iter()
            .find(|(m, _)| m == module)
            .map(|(_, e)| e)
    }
    pub fn is_empty(&self) -> bool {
        self.modules.is_empty()
    }
}

/// `(name, build id)` of every NSO of an ExeFS folder, by name.
fn module_ids(exe_dir: &Path) -> Vec<(String, Vec<u8>)> {
    let Ok(rd) = fs::read_dir(exe_dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    let mut out = Vec::new();
    for n in names {
        let Ok(f) = fs::File::open(exe_dir.join(&n)) else {
            continue;
        };
        let mut head = Vec::new();
        if f.take(NSO_HEADER as u64).read_to_end(&mut head).is_err() {
            continue;
        }
        if let Some(bid) = nso_build_id(&head) {
            out.push((n, bid.to_vec()));
        }
    }
    out
}

/// The NSOs of a collection's other programs, extracted beside `exe_dir` (`program/<n>/ExeFS`), as `(program/<n>/<module>, build id)`.
fn program_module_ids(exe_dir: &Path) -> Vec<(String, Vec<u8>)> {
    let Some(rd) = exe_dir
        .parent()
        .and_then(|d| fs::read_dir(d.join("program")).ok())
    else {
        return Vec::new();
    };
    let mut programs: Vec<(u32, PathBuf)> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| Some((e.file_name().to_str()?.parse().ok()?, e.path())))
        .collect();
    programs.sort();
    programs
        .into_iter()
        .flat_map(|(i, dir)| {
            module_ids(&dir.join("ExeFS"))
                .into_iter()
                .map(move |(n, bid)| (format!("program/{i}/{n}"), bid))
        })
        .collect()
}

/// `Documents/games/<id>/build_ids.txt`: `<module>\t<build id hex>` of the NSOs in ExeFS, then those of a collection's other programs (`program/<n>/<module>`),
/// which the importer reads to keep only what matches this game (ExeFS is removed after a build). When the game has mods or cheats, also saves the raw `main`
/// NSO to `mods-ref/<bid16>.bin` (the current and previous build only), so cheat relocation across game updates can read both `main` images. A file name that
/// is not ASCII is a `UnicodeEncodeError` in Python, which propagates.
pub fn record_build_ids(exe_dir: &Path, path: &Path, log: Log) -> Result<()> {
    let own = module_ids(exe_dir);
    if own.is_empty() {
        return Ok(());
    }
    let main_bid16 = own
        .iter()
        .find(|(n, bid)| n == "main" && bid[..8].iter().any(|&b| b != 0))
        .map(|(_, bid)| pyfmt::hex_upper(&bid[..8]));
    // the program's own first: the first `main` row is the one read as the game's
    let rows: Vec<String> = own
        .into_iter()
        .chain(program_module_ids(exe_dir))
        .map(|(n, bid)| format!("{n}\t{}", pyfmt::hex_upper(&bid)))
        .collect();
    let text = rows.join("\n") + "\n";
    if !text.is_ascii() {
        return Err(ModsError::unhandled(
            "UnicodeEncodeError",
            "'ascii' codec can't encode characters in a build id row",
        ));
    }
    if let Err(e) = hc_core::util::write_atomic(path, text.as_bytes()) {
        log(&format!("mods: build ids not recorded ({e})"));
        return Ok(());
    }
    if let Some(bid16) = main_bid16 {
        let gdir = match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        if game_has_mods_or_cheats(gdir) {
            save_main_ref(&exe_dir.join("main"), &gdir.join(MODS_REF_DIR), &bid16, log);
        }
    }
    Ok(())
}

/// Save the raw `main` NSO to `ref_dir/<bid16>.bin` atomically (unique temp + fsync + rename), skipping when already present and non-empty,
/// and prune older `.bin` files in `ref_dir` to keep at most `MAX_MODS_REFS` build IDs (by mtime, always preserving `<bid16>.bin`).
fn save_main_ref(main_path: &Path, ref_dir: &Path, bid16: &str, log: Log) {
    let keep_name = format!("{bid16}.bin");
    let dst = ref_dir.join(&keep_name);
    let already_present = fs::metadata(&dst).is_ok_and(|md| md.is_file() && md.len() > 0);
    if !already_present {
        let copy_res = (|| -> io::Result<()> {
            fs::create_dir_all(ref_dir)?;
            let tmp = hc_core::util::temp_path(&dst);
            let written = (|| -> io::Result<()> {
                let mut src = fs::File::open(main_path)?;
                let mut out = fs::File::create(&tmp)?;
                io::copy(&mut src, &mut out)?;
                out.sync_all()?;
                Ok(())
            })();
            if let Err(e) = written {
                let _ = fs::remove_file(&tmp);
                return Err(e);
            }
            if let Err(e) = fs::rename(&tmp, &dst) {
                let _ = fs::remove_file(&tmp);
                return Err(e);
            }
            if let Ok(dir) = fs::File::open(ref_dir) {
                let _ = dir.sync_all();
            }
            Ok(())
        })();
        if let Err(e) = copy_res {
            log(&format!("mods: main reference not saved ({e})"));
            return;
        }
    }
    prune_main_refs(ref_dir, &keep_name, MAX_MODS_REFS);
}

fn prune_main_refs(ref_dir: &Path, keep_name: &str, max_keep: usize) {
    let Ok(rd) = fs::read_dir(ref_dir) else {
        return;
    };
    let mut others: Vec<(SystemTime, String, PathBuf)> = Vec::new();
    let mut keep_present = false;
    for entry in rd.filter_map(|e| e.ok()) {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.starts_with('.') || !name.ends_with(".bin") {
            continue;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_file() {
            continue;
        }
        if name == keep_name {
            keep_present = true;
            continue;
        }
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        others.push((mtime, name, entry.path()));
    }
    let keep_other = max_keep.saturating_sub(usize::from(keep_present));
    if others.len() <= keep_other {
        return;
    }
    // Newest first; deterministic tie-break on filename when filesystem mtimes match.
    others.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    for (_, _, path) in others.into_iter().skip(keep_other) {
        let _ = fs::remove_file(path);
    }
}

/// What the enabled mods' exefs patches do to each module: `{module: (digest, [Patch])}` for the modules some patch names by build id. Only the NSO headers
/// are read: the rewrite cache's key needs it for every module, and the patched copy (`apply_module`) is written only when the key misses. A bad mod is
/// logged (unless `quiet`) and the module is rewritten as dumped. Also records the build ids for the importer.
///
/// Errors: only what the Python lets through: a patch that writes below 0x100 (`struct.error`), a pchtxt address that is not a number after all, a
/// `mods.tsv` that is not UTF-8, an unreadable exefs file.
pub fn plan(
    docs: &Path,
    tid: &str,
    exe_dir: &Path,
    modules: &[String],
    log: Log,
    quiet: bool,
) -> Result<ModPlan> {
    let mut out = ModPlan::default();
    if tid.is_empty() {
        return Ok(out);
    }
    if !quiet {
        record_build_ids(exe_dir, &game_dir(docs, tid).join(BUILD_IDS_NAME), log)?;
    }
    let (patches, skipped) = exefs_patches(docs, tid)?;
    if !quiet {
        for (m, rel, why) in &skipped {
            log(&format!("mods: {m}/exefs/{rel} not used: {why}"));
        }
    }
    let mut matched: BTreeSet<(String, String, String)> = BTreeSet::new();
    for m in modules {
        if !is_module_name(m) {
            if !quiet {
                log(&format!(
                    "mods: module {m:?} is not a file name: not patched"
                ));
            }
            continue;
        }
        let Ok(f) = fs::File::open(exe_dir.join(m)) else {
            continue;
        };
        let mut head = Vec::new();
        if f.take(NSO_HEADER as u64).read_to_end(&mut head).is_err() {
            continue;
        }
        let Some(bid) = nso_build_id(&head) else {
            continue;
        };
        let mine: Vec<&Patch> = patches
            .iter()
            .filter(|p| p.on && bid_matches(&p.bid, bid))
            .collect();
        if mine.is_empty() {
            continue;
        }
        let mut h = Sha256::new();
        for p in &mine {
            h.update(p.digest()?.as_bytes());
            matched.insert((p.mod_name.clone(), p.source.clone(), p.name.clone()));
        }
        let entry = PlanEntry {
            digest: h.finalize().iter().map(|b| format!("{b:02x}")).collect(),
            patches: mine.into_iter().cloned().collect(),
        };
        match out.modules.iter_mut().find(|(n, _)| n == m) {
            Some(slot) => slot.1 = entry,
            None => out.modules.push((m.clone(), entry)),
        }
    }
    if !quiet {
        // patches of different mods writing the same bytes differently: the last applied wins, the other mod is broken in silence
        let mut rows = Vec::new();
        for (m, entry) in &out.modules {
            let refs: Vec<&Patch> = entry.patches.iter().collect();
            let found = crate::conflicts::overlaps(&refs);
            for c in &found {
                log(&format!(
                    "mods: {m}: {} and {} write {} byte(s) differently from 0x{:x}: {} wins (applied last)",
                    c.first, c.second, c.bytes, c.at, c.second_mod
                ));
            }
            rows.extend(crate::conflicts::report_rows(m, &found));
        }
        let report = game_dir(docs, tid).join(crate::CONFLICTS_NAME);
        if rows.is_empty() {
            let _ = fs::remove_file(&report);
        } else {
            let _ = hc_core::util::write_atomic(&report, (rows.join("\n") + "\n").as_bytes());
        }
        // the mods the sheet says are not applied
        let unapplied = unapplied_mods(&patches, &module_ids(exe_dir), exe_dir);
        let report = game_dir(docs, tid).join(crate::UNAPPLIED_NAME);
        if unapplied.is_empty() {
            let _ = fs::remove_file(&report);
        } else {
            let _ = hc_core::util::write_atomic(&report, (unapplied.join("\n") + "\n").as_bytes());
        }
        for p in &patches {
            if p.on && !matched.contains(&(p.mod_name.clone(), p.source.clone(), p.name.clone())) {
                log(&format!(
                    "mods: {}/{} [{}] matches none of this game's modules (another build of the game?): not applied",
                    p.mod_name, p.source, p.name
                ));
            }
        }
    }
    Ok(out)
}

/// The rows of `mods-unapplied.tsv` (`<mod>\t<why>`), for the enabled mods whose code patches will not reach the game.  `other-program`: a patch is for
/// another program of a collection, which the chain does not patch.  `other-build`: none of the mod's patches names a module of this game (a mod may
/// carry one file a version: the one that matches is then enough).
fn unapplied_mods(patches: &[Patch], own: &[(String, Vec<u8>)], exe_dir: &Path) -> Vec<String> {
    if own.is_empty() {
        return Vec::new();
    }
    let programs = program_module_ids(exe_dir);
    let named =
        |p: &Patch, ids: &[(String, Vec<u8>)]| ids.iter().any(|(_, bid)| bid_matches(&p.bid, bid));
    let mods: BTreeSet<&str> = patches.iter().map(|p| p.mod_name.as_str()).collect();
    let mut rows = Vec::new();
    for m in mods {
        let mine = || patches.iter().filter(|p| p.mod_name == m);
        let here = mine().any(|p| named(p, own));
        let why = if mine().any(|p| (p.on || !here) && !named(p, own) && named(p, &programs)) {
            "other-program"
        } else if !here {
            "other-build"
        } else {
            continue;
        };
        rows.push(format!("{m}\t{why}"));
    }
    rows
}

/// `apply_module`: the patched copy of module `m` (`Documents/games/<id>/mods-exefs/<m>`), or `None` when it cannot be made (logged: the module is then
/// rewritten as dumped, and the sheet's rebuild note stays). Not caught, as in Python: an `LZ4BlockError` of a damaged segment, a failure to write the copy.
pub fn apply_module(
    docs: &Path,
    tid: &str,
    exe_dir: &Path,
    m: &str,
    patches: &[Patch],
    log: Log,
) -> Result<Option<PathBuf>> {
    if !is_module_name(m) {
        log(&format!(
            "mods: module {m:?} is not a file name: left as dumped"
        ));
        return Ok(None);
    }
    let src = exe_dir.join(m);
    let patched = fs::read(&src)
        .map_err(|e| ModsError::Os(os_error(&e, &src)))
        .and_then(|data| {
            patch_nso(&data, patches).map(|r| {
                r.map(|p| {
                    (
                        p.data,
                        p.applied.into_iter().cloned().collect::<Vec<Patch>>(),
                        p.notes
                            .into_iter()
                            .map(|(p, n)| (p.clone(), n))
                            .collect::<Vec<_>>(),
                    )
                })
            })
        });
    let (new, applied, notes) = match patched {
        Ok(None) => return Ok(None),
        Ok(Some(t)) => t,
        Err(e) if e.is_mod() || e.is_os() => {
            log(&format!("mods: {m} left as dumped: {e}"));
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    let out_dir = game_dir(docs, tid).join(PATCHED_DIR);
    fs::create_dir_all(&out_dir).map_err(|e| ModsError::Os(os_error(&e, &out_dir)))?;
    let dst = out_dir.join(m);
    // written beside it, then renamed over it: a copy cut short (disk full, the app killed) never stands under the module's name, and a `dst` that is
    // a hard link (a cached tree) is replaced, not written through. The rename replaces an older copy itself: nothing is deleted first.
    let tmp = out_dir.join(format!(".{m}.part"));
    if let Err(e) = fs::write(&tmp, &new) {
        let _ = fs::remove_file(&tmp);
        return Err(ModsError::Os(os_error(&e, &dst)));
    }
    if let Err(e) = fs::rename(&tmp, &dst) {
        let _ = fs::remove_file(&tmp);
        return Err(ModsError::Os(os_error(&e, &dst)));
    }
    log(&format!(
        "mods: {m} patched: {}",
        applied
            .iter()
            .map(|p| p.label())
            .collect::<Vec<_>>()
            .join(", ")
    ));
    for (p, outside) in &notes {
        log(&format!(
            "mods: {}: {outside} write(s) fall outside the module's text/rodata/data (the header, bss or a gap): not made",
            p.label()
        ));
    }
    Ok(Some(dst))
}

pub fn remove_patched(docs: &Path, tid: &str) {
    if !tid.is_empty() {
        let _ = fs::remove_dir_all(game_dir(docs, tid).join(PATCHED_DIR));
    }
}

/// `mark_applied`: after a rewrite, remember what it saw, for the sheet's "Rebuild to apply". The file is opened (emptied) before the signature is computed,
/// as in Python: a failure inside leaves it empty.
pub fn mark_applied(docs: &Path, tid: &str, log: Log) -> Result<()> {
    mark_applied_as(docs, tid, None, log)
}

/// [`mark_applied`] with the signature the caller took before its rewrite read the mods: one changed during the build then still asks for a rebuild.
pub fn mark_applied_as(docs: &Path, tid: &str, seen: Option<&str>, log: Log) -> Result<()> {
    if tid.is_empty() {
        return Ok(());
    }
    let path = game_dir(docs, tid).join(APPLIED_NAME);
    let run = || -> Result<()> {
        let mut f = fs::File::create(&path).map_err(|e| ModsError::Os(os_error(&e, &path)))?;
        let sig = match seen {
            Some(s) => s.to_string(),
            None => exefs_signature(docs, tid)?,
        };
        use std::io::Write;
        f.write_all(sig.as_bytes())
            .map_err(|e| ModsError::Os(os_error(&e, &path)))
    };
    match run() {
        Err(ModsError::Os(e)) => {
            log(&format!("mods: could not write {APPLIED_NAME} ({e})"));
            Ok(())
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    fn make_nso(bid16: &str, text: &[u8]) -> Vec<u8> {
        let mut h = vec![0u8; NSO_HEADER];
        h[..4].copy_from_slice(b"NSO0");
        h[0x10..0x14].copy_from_slice(&(NSO_HEADER as u32).to_le_bytes());
        h[0x14..0x18].copy_from_slice(&0u32.to_le_bytes());
        h[0x18..0x1C].copy_from_slice(&(text.len() as u32).to_le_bytes());
        let end = (text.len() as u32 + 0xFFF) & !0xFFF;
        let fo_end = NSO_HEADER as u32 + text.len() as u32;
        for i in 1..3 {
            h[0x10 + i * 0x10..0x14 + i * 0x10].copy_from_slice(&fo_end.to_le_bytes());
            h[0x14 + i * 0x10..0x18 + i * 0x10].copy_from_slice(&end.to_le_bytes());
        }
        for i in 0..8 {
            h[0x40 + i] = u8::from_str_radix(&bid16[2 * i..2 * i + 2], 16).unwrap();
        }
        h.extend_from_slice(text);
        h
    }

    fn set_mtime(path: &Path, secs: u64) {
        let f = fs::OpenOptions::new().write(true).open(path).unwrap();
        f.set_modified(UNIX_EPOCH + Duration::from_secs(secs))
            .unwrap();
    }

    fn ref_names(ref_dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(ref_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn record_build_ids_skips_mods_ref_without_mods_or_cheats() {
        let root = std::env::temp_dir().join(format!(
            "ibuilder-mods-chain-ref-nomod-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let exe = root.join("ExeFS");
        let gdir = root.join("games/0100ABCDEF012000");
        fs::create_dir_all(&exe).unwrap();
        let main_bid = "1111222233334444";
        fs::write(
            exe.join("main"),
            make_nso(main_bid, &[0x1F, 0x20, 0x03, 0xD5]),
        )
        .unwrap();

        record_build_ids(&exe, &gdir.join(BUILD_IDS_NAME), &mut |_| {}).unwrap();
        assert!(gdir.join(BUILD_IDS_NAME).is_file());
        assert!(
            !gdir.join(MODS_REF_DIR).exists(),
            "games without mods or cheats must not keep main NSO copies in mods-ref"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn record_build_ids_saves_main_ref_and_skips_nonempty_existing() {
        let root = std::env::temp_dir().join(format!(
            "ibuilder-mods-chain-ref-save-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let exe = root.join("ExeFS");
        let gdir = root.join("games/0100ABCDEF012000");
        fs::create_dir_all(&exe).unwrap();
        fs::create_dir_all(gdir.join("mods/fps_pack/cheats")).unwrap();
        let main_bid = "1111222233334444";
        let sub_bid = "9999888877776666";
        let main_bytes = make_nso(main_bid, &[0x1F, 0x20, 0x03, 0xD5]);
        fs::write(exe.join("main"), &main_bytes).unwrap();
        fs::write(exe.join("subsdk0"), make_nso(sub_bid, &[0xAA; 16])).unwrap();

        let mut logs = Vec::new();
        record_build_ids(&exe, &gdir.join(BUILD_IDS_NAME), &mut |l| {
            logs.push(l.to_string())
        })
        .unwrap();
        assert!(logs.is_empty(), "unexpected logs: {logs:?}");

        let ref_dir = gdir.join(MODS_REF_DIR);
        let ref_file = ref_dir.join(format!("{main_bid}.bin"));
        assert_eq!(fs::read(&ref_file).unwrap(), main_bytes);
        assert!(
            !ref_dir.join(format!("{sub_bid}.bin")).exists(),
            "only main should be saved in mods-ref"
        );
        assert!(hc_core::util::stray_temps(&ref_dir, &format!("{main_bid}.bin")).is_empty());

        // Existing non-empty reference is skipped (not rewritten).
        fs::write(&ref_file, b"sentinel").unwrap();
        record_build_ids(&exe, &gdir.join(BUILD_IDS_NAME), &mut |l| {
            logs.push(l.to_string())
        })
        .unwrap();
        assert_eq!(fs::read(&ref_file).unwrap(), b"sentinel");

        // An empty (0-byte) file is replaced with the valid NSO.
        fs::write(&ref_file, b"").unwrap();
        record_build_ids(&exe, &gdir.join(BUILD_IDS_NAME), &mut |l| {
            logs.push(l.to_string())
        })
        .unwrap();
        assert_eq!(fs::read(&ref_file).unwrap(), main_bytes);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn record_build_ids_prunes_mods_ref_to_current_and_previous_and_preserves_current() {
        let root = std::env::temp_dir().join(format!(
            "ibuilder-mods-chain-ref-prune-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let exe = root.join("ExeFS");
        let gdir = root.join("games/0100ABCDEF012000");
        let ref_dir = gdir.join(MODS_REF_DIR);
        fs::create_dir_all(&exe).unwrap();
        fs::create_dir_all(gdir.join("mods/fps_pack/cheats")).unwrap();

        let b1 = "1111111111111111";
        let b2 = "2222222222222222";
        let b3 = "3333333333333333";
        let b4 = "4444444444444444";

        for (bid, mtime) in [(b1, 100), (b2, 200)] {
            fs::write(exe.join("main"), make_nso(bid, &[0x11; 32])).unwrap();
            record_build_ids(&exe, &gdir.join(BUILD_IDS_NAME), &mut |_| {}).unwrap();
            set_mtime(&ref_dir.join(format!("{bid}.bin")), mtime);
        }
        assert_eq!(
            ref_names(&ref_dir),
            vec![format!("{b1}.bin"), format!("{b2}.bin")]
        );

        // Adding a 3rd build prunes the oldest (b1) and keeps only previous + current (b2, b3).
        fs::write(exe.join("main"), make_nso(b3, &[0x33; 32])).unwrap();
        record_build_ids(&exe, &gdir.join(BUILD_IDS_NAME), &mut |_| {}).unwrap();
        set_mtime(&ref_dir.join(format!("{b3}.bin")), 300);
        assert_eq!(
            ref_names(&ref_dir),
            vec![format!("{b2}.bin"), format!("{b3}.bin")]
        );

        // Current build ID is ALWAYS preserved even when its mtime is oldest among existing refs.
        set_mtime(&ref_dir.join(format!("{b2}.bin")), 10);
        fs::write(ref_dir.join(format!("{b4}.bin")), make_nso(b4, &[0x44; 32])).unwrap();
        set_mtime(&ref_dir.join(format!("{b4}.bin")), 500);
        fs::write(exe.join("main"), make_nso(b2, &[0x22; 32])).unwrap();
        record_build_ids(&exe, &gdir.join(BUILD_IDS_NAME), &mut |_| {}).unwrap();
        assert_eq!(
            ref_names(&ref_dir),
            vec![format!("{b2}.bin"), format!("{b4}.bin")],
            "current build {b2} must be preserved and oldest non-current {b3} pruned"
        );

        let _ = fs::remove_dir_all(&root);
    }
}
