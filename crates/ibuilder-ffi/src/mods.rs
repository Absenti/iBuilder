//! Mods and cheats, for the game sheet: `ibuilder-mods`' app side (list, switch, delete, import a .zip or a folder) behind five entry points. Nothing here applies a mod:
//! exefs patches are applied by stage 2 of the chain, RomFS files and cheats at each boot, both reading the store these calls write
//! (`Documents/games/<title id>/mods/<mod>/...` and `mods.tsv`).
//!
//! * [`ibuilder_mods_list`]          `mod TAB name TAB on TAB romfs files TAB code patch files TAB cheat files TAB bytes LF`, each followed by its
//!   `patch TAB mod TAB block TAB on LF` and `cheat TAB mod TAB section TAB on LF` rows. Returns the length the whole text needs.
//! * [`ibuilder_mods_set`]           `kind` is `mod`, `patch` or `cheat`; `name` is the block or section (NULL for a mod).
//! * [`ibuilder_mods_delete`]        the mod's files and its rows of `mods.tsv`.
//! * [`ibuilder_mods_import`]        a .zip file or a folder: 0 and `mod TAB name` / `kept TAB n` / `note TAB text` lines in `report`, or `IBUILDER_E_IO` and the reason.
//! * [`ibuilder_mods_rebuild_needed`] 1 when the enabled mods' code patches differ from what the last build applied (`mods.applied`), else 0.

use std::os::raw::{c_char, c_int};
use std::path::Path;

use super::{E_BAD_ARG, E_IO, E_PANIC, cstr, fill, guard, set_error};

fn valid_tid(t: &str) -> bool {
    t.len() == 16 && t.bytes().all(|b| b.is_ascii_hexdigit())
}

/// # Safety
/// `docs` and `title_id` are NUL-terminated; `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_mods_list(
    docs: *const c_char,
    title_id: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(docs), Some(tid)) = (unsafe { cstr(docs) }, unsafe { cstr(title_id) }) else {
            return E_BAD_ARG;
        };
        if cap < 0 || (buf.is_null() && cap > 0) || !valid_tid(&tid) {
            return E_BAD_ARG;
        }
        let text = ibuilder_mods::manage::list_tsv(Path::new(&docs), &tid);
        // SAFETY: `buf` is valid for `cap` bytes by contract.
        unsafe { fill(buf, cap, &text) }
    })
}

/// # Safety
/// Every string is NUL-terminated (`name` may be NULL).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_mods_set(
    docs: *const c_char,
    title_id: *const c_char,
    kind: *const c_char,
    module: *const c_char,
    name: *const c_char,
    on: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(docs), Some(tid), Some(kind), Some(module)) = (
            unsafe { cstr(docs) },
            unsafe { cstr(title_id) },
            unsafe { cstr(kind) },
            unsafe { cstr(module) },
        ) else {
            return E_BAD_ARG;
        };
        // SAFETY: NULL or NUL-terminated by contract.
        let name = unsafe { cstr(name) };
        if !valid_tid(&tid) {
            return E_BAD_ARG;
        }
        match ibuilder_mods::manage::set(
            Path::new(&docs),
            &tid,
            &kind,
            &module,
            name.as_deref(),
            on != 0,
        ) {
            Ok(()) => 0,
            Err(e) => {
                set_error(format!("mods : {e}"));
                E_IO
            }
        }
    })
}

/// # Safety
/// Every string is NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_mods_delete(
    docs: *const c_char,
    title_id: *const c_char,
    module: *const c_char,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(docs), Some(tid), Some(module)) =
            (unsafe { cstr(docs) }, unsafe { cstr(title_id) }, unsafe {
                cstr(module)
            })
        else {
            return E_BAD_ARG;
        };
        if !valid_tid(&tid) {
            return E_BAD_ARG;
        }
        match ibuilder_mods::manage::delete(Path::new(&docs), &tid, &module) {
            Ok(()) => 0,
            Err(e) => {
                set_error(format!("mods : {e}"));
                E_IO
            }
        }
    })
}

/// # Safety
/// `docs`, `title_id` and `path` are NUL-terminated; `report` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_mods_import(
    docs: *const c_char,
    title_id: *const c_char,
    path: *const c_char,
    report: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(docs), Some(tid), Some(path)) =
            (unsafe { cstr(docs) }, unsafe { cstr(title_id) }, unsafe {
                cstr(path)
            })
        else {
            return E_BAD_ARG;
        };
        if cap < 0 || (report.is_null() && cap > 0) || !valid_tid(&tid) {
            return E_BAD_ARG;
        }
        match ibuilder_mods::manage::import_path(Path::new(&docs), &tid, Path::new(&path)) {
            Ok(r) => {
                let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
                let mut text = String::new();
                for m in &r.mods {
                    text.push_str(&format!("mod\t{}\n", clean(m)));
                }
                text.push_str(&format!("kept\t{}\n", r.kept));
                for n in &r.notes {
                    text.push_str(&format!("note\t{}\n", clean(n)));
                }
                // SAFETY: `report` is valid for `cap` bytes by contract.
                unsafe { fill(report, cap, &text) };
                0
            }
            Err(e) => {
                set_error(format!("mods : {e}"));
                // SAFETY: as above.
                unsafe { fill(report, cap, &e) };
                E_IO
            }
        }
    })
}

/// # Safety
/// `docs` and `title_id` are NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_mods_rebuild_needed(
    docs: *const c_char,
    title_id: *const c_char,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(docs), Some(tid)) = (unsafe { cstr(docs) }, unsafe { cstr(title_id) }) else {
            return E_BAD_ARG;
        };
        if !valid_tid(&tid) {
            return E_BAD_ARG;
        }
        ibuilder_mods::manage::rebuild_needed(Path::new(&docs), &tid) as c_int
    })
}

/// Returns newline-separated uppercase NSO BuildIDs recorded for `title_id` (`build_ids.txt`).
///
/// # Safety
/// `docs` and `title_id` are NUL-terminated; `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_mods_build_ids(
    docs: *const c_char,
    title_id: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(docs), Some(tid)) = (unsafe { cstr(docs) }, unsafe { cstr(title_id) }) else {
            return E_BAD_ARG;
        };
        if cap < 0 || (buf.is_null() && cap > 0) || !valid_tid(&tid) {
            return E_BAD_ARG;
        }
        let ids = ibuilder_mods::manage::build_ids(Path::new(&docs), &tid).join("\n");
        // SAFETY: `buf` is valid for `cap` bytes by contract.
        unsafe { fill(buf, cap, &ids) }
    })
}
