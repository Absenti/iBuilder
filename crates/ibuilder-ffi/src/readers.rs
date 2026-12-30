//! Format readers (`ibuilder_readers_*`, docs/OTA-READERS.md): signed packs of small programs that find a game's shaders in a container this app does not know.
//! `hc_ota::readers` does the work, with the engine's trusted publishers (`trusted`; NULL or unreadable means nobody). A build uses the readers of the
//! publishers its config names (`format_readers`), and verifies the packs again.
use crate::{
    E_BAD_ARG, E_PANIC, cstr, fill, guard, packs::E_PACK, packs::E_PACK_UNTRUSTED, set_error,
};
use hc_ota::hex::hex_lower;
use hc_ota::host::{TrustList, fingerprint_groups, fingerprint_short};
use hc_ota::readers::{self, Plan, ReadersPack};
use serde_json::{Value, json};
use std::ffi::{c_char, c_int};
use std::path::Path;

/// What the app shows of a pack: the fields of the trust question are `ibuilder_host_assess`'s
fn described(p: &ReadersPack, trust: &TrustList) -> Value {
    let known = trust.find(&p.publisher);
    let list: Vec<Value> = p
        .readers
        .iter()
        .map(|r| json!({ "name": r.name(), "revision": r.revision(), "title": r.title() }))
        .collect();
    json!({
        "title": p.title, "version": p.version, "created": p.created, "readers": list,
        "publisher": p.publisher, "publisher_short": fingerprint_short(&p.publisher), "publisher_groups": fingerprint_groups(&p.publisher), "publisher_key": hex_lower(&p.key),
        "trusted": known.is_some(), "trusted_name": known.map_or("", |k| &k.name),
        "others_trusted": trust.publishers().iter().filter(|k| k.fingerprint != p.publisher).count(),
        "lookalike": known.is_none().then(|| trust.lookalike(&p.publisher)).flatten().map_or("", |k| &k.name),
    })
}

/// Runs `f` on the arguments as strings and answers with its text, or the code and the reason of its refusal.
///
/// # Safety
/// `args` are NULL or NUL-terminated; `buf` is NULL or valid for `cap` bytes.
unsafe fn answer<const N: usize>(
    args: [*const c_char; N],
    buf: *mut c_char,
    cap: c_int,
    f: impl FnOnce([&str; N]) -> Result<String, (c_int, String)>,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: the caller's contract.
        let args = args.map(|a| unsafe { cstr(a) });
        if args.iter().any(Option::is_none) || cap < 0 || (buf.is_null() && cap > 0) {
            return E_BAD_ARG;
        }
        let (code, said) = match f(args.each_ref().map(|a| a.as_deref().unwrap_or_default())) {
            Ok(said) => (None, said),
            Err((code, why)) => {
                set_error(
                    why.split_once('\n')
                        .map_or(why.as_str(), |w| w.1)
                        .to_string(),
                );
                (Some(code), why)
            }
        };
        // SAFETY: the caller's contract.
        let n = unsafe { fill(buf, cap, &said) };
        code.unwrap_or(n)
    })
}

/// The refusal: its kind on the first line (`hc_ota::Error::kind`, which the app says in the player's language), then the reason in French
fn refused(e: hc_ota::Error) -> (c_int, String) {
    (E_PACK, format!("{}\n{e}", e.kind()))
}

/// The trust list, NULL included: nobody
///
/// # Safety
/// `trusted` is NULL or NUL-terminated.
unsafe fn trust(trusted: *const c_char) -> TrustList {
    // SAFETY: the caller's contract.
    TrustList::parse(unsafe { cstr(trusted) }.as_deref()).0
}

/// What the pack at `pack_path` is and what installing it would do, nothing written. Returns the length the JSON needs (`ibuilder.h`), or `IBUILDER_E_PACK` with the reason in `buf`.
/// A publisher the player does not trust is no refusal here: `trusted` is false, the app asks.
///
/// # Safety
/// Every string is NUL-terminated (`trusted` may be NULL); `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_readers_assess(
    docs: *const c_char,
    trusted: *const c_char,
    pack_path: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    // SAFETY: the contract above.
    unsafe {
        let trust = trust(trusted);
        answer([docs, pack_path], buf, cap, |[docs, pack]| {
            let p = readers::verify(Path::new(pack)).map_err(refused)?;
            let mut v = described(&p, &trust);
            match readers::plan(Path::new(docs), &p).map_err(refused)? {
                Plan::Create => {}
                Plan::Replace(old) => v["replaces"] = old.into(),
                Plan::Unchanged => v["replaces"] = p.version.into(),
            }
            Ok(v.to_string())
        })
    }
}

/// Verifies the pack again and installs it, at once; the version it replaces is kept beside it. Returns what `ibuilder_readers_assess` does, or `IBUILDER_E_PACK_UNTRUSTED` /
/// `IBUILDER_E_PACK` with the reason in `buf`: nothing was written. Refused by the app while a build or a game runs.
///
/// # Safety
/// Every string is NUL-terminated (`trusted` may be NULL); `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_readers_install(
    docs: *const c_char,
    trusted: *const c_char,
    pack_path: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    // SAFETY: the contract above.
    unsafe {
        let trust = trust(trusted);
        answer([docs, pack_path], buf, cap, |[docs, pack]| {
            let p = readers::verify(Path::new(pack)).map_err(refused)?;
            readers::install(Path::new(docs), &p, &trust).map_err(|e| {
                if trust.trusts(&p.publisher) {
                    refused(e)
                } else {
                    (E_PACK_UNTRUSTED, e.to_string())
                }
            })?;
            Ok(described(&p, &trust).to_string())
        })
    }
}

/// The installed packs, verified again, as JSON (`ibuilder.h`). Returns the length the text needs.
///
/// # Safety
/// Every string is NUL-terminated (`trusted` may be NULL); `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_readers_installed(
    docs: *const c_char,
    trusted: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    // SAFETY: the contract above.
    unsafe {
        let trust = trust(trusted);
        answer([docs], buf, cap, |[docs]| {
            let (packs, refused) = readers::installed(Path::new(docs));
            let packs: Vec<Value> = packs
                .iter()
                .map(|i| {
                    let mut v = described(&i.pack, &trust);
                    v["previous"] = json!(i.previous);
                    v
                })
                .collect();
            let refused: Vec<Value> = refused
                .iter()
                .map(|(file, e)| json!({ "file": file, "kind": e.kind(), "why": e.to_string() }))
                .collect();
            Ok(json!({ "packs": packs, "refused": refused }).to_string())
        })
    }
}

/// Removes the pack of the publisher whose full fingerprint is `publisher`, or, when `previous` is not 0, puts the version before it back (the two change places). Returns 0 or more, or
/// `IBUILDER_E_PACK` with the reason in `buf`.
///
/// # Safety
/// Every string is NUL-terminated; `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_readers_remove(
    docs: *const c_char,
    publisher: *const c_char,
    previous: c_int,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    // SAFETY: the contract above.
    unsafe {
        answer([docs, publisher], buf, cap, |[docs, publisher]| {
            let docs = Path::new(docs);
            if previous == 0 {
                readers::remove(docs, publisher)
            } else {
                readers::revert(docs, publisher).map(|_| ())
            }
            .map_err(refused)?;
            Ok(String::new())
        })
    }
}
