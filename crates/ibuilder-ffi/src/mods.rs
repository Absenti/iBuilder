//! Mods and cheats, for the game sheet: `ibuilder-mods`' app side (list, switch, delete, import a .zip or a folder; contract: `ibuilder.h`). Nothing here
//! applies a mod: stage 2 applies the exefs patches, each boot the RomFS files and cheats, both reading the store these calls write (`Documents/games/<title
//! id>/mods/<mod>/...` and `mods.tsv`).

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

fn format_file_conflicts(list: &[ibuilder_mods::FileConflict]) -> String {
    let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
    let mut text = String::new();
    for c in list {
        text.push_str(&format!(
            "{}\t{}\t{}\t{}\n",
            clean(&c.winner),
            clean(&c.loser),
            c.count,
            clean(&c.sample)
        ));
    }
    text
}

/// Returns TSV lines `winner TAB loser TAB count TAB sample LF` for overlapping `romfs/` and `aoc/` files
/// across enabled mods (first enabled mod wins). Uses the usual buf/cap protocol.
///
/// # Safety
/// `docs` and `title_id` are NUL-terminated; `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_mods_file_conflicts(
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
        match ibuilder_mods::file_conflicts(Path::new(&docs), &tid) {
            Ok(list) => {
                let text = format_file_conflicts(&list);
                // SAFETY: `buf` is valid for `cap` bytes by contract.
                unsafe { fill(buf, cap, &text) }
            }
            Err(e) => {
                set_error(format!("mods : {e}"));
                E_IO
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::{CStr, CString};

    #[test]
    fn format_file_conflicts_emits_tsv_and_cleans_whitespace() {
        let list = vec![
            ibuilder_mods::FileConflict {
                winner: "30fps".into(),
                loser: "60fps\tmod".into(),
                count: 3,
                sample: "romfs/a\nb\rc.bin".into(),
            },
            ibuilder_mods::FileConflict {
                winner: "alpha".into(),
                loser: "beta".into(),
                count: 1,
                sample: "aoc/1/x.dat".into(),
            },
        ];
        assert_eq!(
            format_file_conflicts(&list),
            "30fps\t60fps mod\t3\tromfs/a b c.bin\nalpha\tbeta\t1\taoc/1/x.dat\n"
        );
        assert_eq!(format_file_conflicts(&[]), "");
    }

    #[test]
    fn ffi_file_conflicts_validates_args_and_uses_buf_cap() {
        let docs = CString::new("/nonexistent-ibnx-b8-docs").unwrap();
        let tid = CString::new("0100000000000001").unwrap();
        let bad_tid = CString::new("bad").unwrap();
        let mut buf = [0u8; 64];

        // SAFETY: valid C strings and buffer pointers.
        unsafe {
            assert_eq!(
                ibuilder_mods_file_conflicts(
                    std::ptr::null(),
                    tid.as_ptr(),
                    buf.as_mut_ptr().cast(),
                    buf.len() as c_int,
                ),
                E_BAD_ARG
            );
            assert_eq!(
                ibuilder_mods_file_conflicts(
                    docs.as_ptr(),
                    bad_tid.as_ptr(),
                    buf.as_mut_ptr().cast(),
                    buf.len() as c_int,
                ),
                E_BAD_ARG
            );
            assert_eq!(
                ibuilder_mods_file_conflicts(docs.as_ptr(), tid.as_ptr(), std::ptr::null_mut(), 4,),
                E_BAD_ARG
            );
            assert_eq!(
                ibuilder_mods_file_conflicts(
                    docs.as_ptr(),
                    tid.as_ptr(),
                    buf.as_mut_ptr().cast(),
                    -1
                ),
                E_BAD_ARG
            );
            let n = ibuilder_mods_file_conflicts(
                docs.as_ptr(),
                tid.as_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len() as c_int,
            );
            assert_eq!(n, 0);
            assert_eq!(CStr::from_ptr(buf.as_ptr().cast()).to_str().unwrap(), "");
        }
    }
}
