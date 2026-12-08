//! Newer start-time tables for bundled games, and the list of compatible games (docs/UPSTREAM-PROFILES.md): `ibuilder-profile`'s `refresh` behind three entry points.
//!
//! * [`ibuilder_upstream_refresh`] one pass (the index, then each listed game that is due, then titles), through the caller's `ibuilder_fetch_fn`; the result is JSON
//!   (`PassReport::to_json`). The caller decides WHEN it may run: not during a build or a game, not on a metered or Low Data connection.
//! * [`ibuilder_upstream_status`]  what the last passes left (the index's commit, the last comparison, the games with newer tables), local files only.
//! * [`ibuilder_games_list`]       every game the engine knows to the app (the bundle's, the upstream cache's, the last index's), local files only.
//!
//! All three use the buf/cap protocol (the length the whole text needs); but a pass is NOT repeatable, so `ibuilder_upstream_refresh` must be called ONCE with a buffer big enough (64 KiB is
//! plenty): when the answer does not fit, its `log` and then its `games` are emptied so that what is returned is still valid JSON.
use super::{CallbackFetcher, E_BAD_ARG, E_PANIC, UserPtr, cstr, fill, guard};
use ibuilder_profile::refresh::{PassOptions, games_list, run_pass, status_json};
use ibuilder_profile::upstream::{Fetcher, Upstream, known_keys};
use std::os::raw::{c_char, c_int, c_void};
use std::path::Path;
use std::sync::Arc;

/// A player's request: ask even when a day has not passed.
pub const REFRESH_FORCE: u32 = 0x1;
/// Only the index and the titles; no game's tables.
pub const REFRESH_INDEX_ONLY: u32 = 0x2;

/// `ibuilder_fetch_fn` as the header declares it.
type FetchFn = Option<
    unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        *const c_char,
        i64,
        *const c_char,
        *mut c_char,
        c_int,
    ) -> c_int,
>;

/// # Safety
/// The strings are NUL-terminated (`title_ids`, `own_chain` may be NULL); `fetch` is a valid callback when not NULL; `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_upstream_refresh(
    documents_dir: *const c_char,
    bundle_dir: *const c_char,
    title_ids: *const c_char,
    own_chain: *const c_char,
    flags: u32,
    max_games: c_int,
    max_titles: c_int,
    fetch: FetchFn,
    fetch_user: *mut c_void,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(docs), Some(bundle)) =
            (unsafe { cstr(documents_dir) }, unsafe { cstr(bundle_dir) })
        else {
            return E_BAD_ARG;
        };
        if cap < 0 || (buf.is_null() && cap > 0) {
            return E_BAD_ARG;
        }
        // SAFETY: NUL-terminated or NULL by contract.
        let ids = unsafe { cstr(title_ids) }.unwrap_or_default();
        let chain = unsafe { cstr(own_chain) }.unwrap_or_default();
        let ids: Vec<String> = ids
            .split(['\n', ','])
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let fetcher: Option<Arc<dyn Fetcher>> = fetch.map(|f| {
            Arc::new(CallbackFetcher {
                f,
                user: UserPtr(fetch_user),
            }) as Arc<dyn Fetcher>
        });
        let docs = Path::new(&docs);
        let games = Path::new(&bundle).join("dm").join("games");
        let up = Upstream::new(docs.join(ibuilder_profile::upstream::CACHE_DIR), fetcher);
        let known = known_keys(&games);
        let o = PassOptions {
            force: flags & REFRESH_FORCE != 0,
            index_only: flags & REFRESH_INDEX_ONLY != 0,
            max_games: if max_games > 0 {
                max_games as usize
            } else {
                ibuilder_profile::refresh::DEFAULT_MAX_GAMES
            },
            max_titles: max_titles.max(0) as usize,
            own_chain: chain,
            now: ibuilder_profile::upstream::now_unix(),
        };
        let mut log: Vec<String> = Vec::new();
        let rep = run_pass(&up, &ids, &games, &known, &o, &mut |l| {
            log.push(l.to_string())
        });
        let mut j = rep.to_json();
        j["log"] = serde_json::json!(log);
        let text = fit(j, cap);
        // SAFETY: `buf` is valid for `cap` bytes by contract.
        unsafe { fill(buf, cap, &text) }
    })
}

/// `j` as text that fits `cap` bytes when it can: a pass is not repeatable (it asks the network), so the caller cannot size the buffer with a first call as the other
/// entry points allow. What does not fit is dropped whole, the log first and then the per-game rows, so the answer is valid JSON that says what the pass did.
fn fit(mut j: serde_json::Value, cap: c_int) -> String {
    let mut text = j.to_string();
    for drop in ["log", "games"] {
        if cap <= 0 || text.len() < cap as usize {
            break;
        }
        j[drop] = serde_json::json!([]);
        text = j.to_string();
    }
    text
}

/// # Safety
/// `documents_dir` is NUL-terminated; `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_upstream_status(
    documents_dir: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let Some(docs) = (unsafe { cstr(documents_dir) }) else {
            return E_BAD_ARG;
        };
        if cap < 0 || (buf.is_null() && cap > 0) {
            return E_BAD_ARG;
        }
        let text = status_json(Path::new(&docs)).to_string();
        // SAFETY: `buf` is valid for `cap` bytes by contract.
        unsafe { fill(buf, cap, &text) }
    })
}

/// # Safety
/// The strings are NUL-terminated; `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_games_list(
    documents_dir: *const c_char,
    bundle_dir: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(docs), Some(bundle)) =
            (unsafe { cstr(documents_dir) }, unsafe { cstr(bundle_dir) })
        else {
            return E_BAD_ARG;
        };
        if cap < 0 || (buf.is_null() && cap > 0) {
            return E_BAD_ARG;
        }
        let games = Path::new(&bundle).join("dm").join("games");
        let text = games_list(Path::new(&docs), &games).to_json().to_string();
        // SAFETY: `buf` is valid for `cap` bytes by contract.
        unsafe { fill(buf, cap, &text) }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    fn call(f: impl Fn(*mut c_char, c_int) -> c_int) -> String {
        let n = f(std::ptr::null_mut(), 0);
        assert!(n >= 0, "{n}");
        let mut v = vec![0 as c_char; n as usize + 1];
        assert_eq!(f(v.as_mut_ptr(), v.len() as c_int), n);
        // SAFETY: filled and NUL-terminated by `fill`.
        unsafe { std::ffi::CStr::from_ptr(v.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn the_three_entry_points_answer_from_local_files_and_ask_nothing_without_a_fetch() {
        let d = std::env::temp_dir().join(format!("ibuilder-ffi-upstream-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let g = d.join("app/dm/games/0100AAAA00000000");
        std::fs::create_dir_all(&g).unwrap();
        std::fs::write(g.join("game.tsv"), "# A game.\nname\tA Game\n").unwrap();
        let (docs, app) = (
            CString::new(d.to_string_lossy().as_bytes()).unwrap(),
            CString::new(d.join("app").to_string_lossy().as_bytes()).unwrap(),
        );
        // SAFETY: NUL-terminated strings that outlive the calls; buffers sized by the protocol.
        let list = call(|b, c| unsafe { ibuilder_games_list(docs.as_ptr(), app.as_ptr(), b, c) });
        let j: serde_json::Value = serde_json::from_str(&list).unwrap();
        assert_eq!(j["games"][0]["title"], "A Game");
        assert_eq!(j["games"][0]["bundled"], true);
        // SAFETY: as above.
        let st = call(|b, c| unsafe { ibuilder_upstream_status(docs.as_ptr(), b, c) });
        assert!(
            serde_json::from_str::<serde_json::Value>(&st).unwrap()["index"].is_null(),
            "{st}"
        );
        let ids = CString::new("0100AAAA00000000").unwrap();
        // SAFETY: as above; a NULL fetch is the "off" case.
        let r = call(|b, c| unsafe {
            ibuilder_upstream_refresh(
                docs.as_ptr(),
                app.as_ptr(),
                ids.as_ptr(),
                std::ptr::null(),
                0,
                0,
                0,
                None,
                std::ptr::null_mut(),
                b,
                c,
            )
        });
        let j: serde_json::Value = serde_json::from_str(&r).unwrap();
        assert!(j["error"].as_str().unwrap().starts_with("off"), "{r}");
        assert!(!d.join("profiles-refresh").exists());
        // a NULL path is a bad argument
        // SAFETY: NULL is the documented bad argument.
        let rc =
            unsafe { ibuilder_games_list(std::ptr::null(), app.as_ptr(), std::ptr::null_mut(), 0) };
        assert_eq!(rc, E_BAD_ARG);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_pass_answer_too_big_for_the_buffer_loses_its_log_then_its_games_never_its_json() {
        let log: Vec<String> = (0..50)
            .map(|i| format!("refresh: line {i} {}", "x".repeat(80)))
            .collect();
        let games: Vec<serde_json::Value> = (0..30)
            .map(|i| serde_json::json!({"id": format!("0100AAAA0000{i:04}"), "status": "unchanged", "detail": "the tables are the bundle's"}))
            .collect();
        let j = serde_json::json!({"commit": "c", "error": null, "games": games, "log": log});
        let whole = j.to_string();
        assert_eq!(fit(j.clone(), whole.len() as c_int + 1), whole);
        let no_log = fit(j.clone(), 3500);
        let v: serde_json::Value = serde_json::from_str(&no_log).unwrap();
        assert_eq!(v["log"].as_array().unwrap().len(), 0);
        assert_eq!(v["games"].as_array().unwrap().len(), 30);
        let neither = fit(j, 200);
        let v: serde_json::Value = serde_json::from_str(&neither).unwrap();
        assert_eq!(v["games"].as_array().unwrap().len(), 0);
        assert_eq!(v["commit"], "c");
    }
}
