//! `ibuilder_host_*`: the engine host's over-the-air update (docs/HOST-OTA.md). Additive: nothing here changes an existing entry point.
//!
//! The logic is `hc_ota::host` (pack format, compatibility gate, slots, history, the crash-marker state machine); this file is the C seam:
//!
//! Who may provide an engine is the USER's choice (trust on first use, like SSH): a pack carries its publisher's Ed25519 key, the app keeps the list of trusted publishers in the Keychain and
//! passes it, as JSON, to every call that needs it (`trusted`; NULL or unreadable means nobody is trusted: fail closed). This library persists no key and pins none.
//!
//! * `ibuilder_host_assess`: what a pack is, without writing anything: authentic, compatible, and whose publisher (trusted or not): the data of the question "Faire confiance à cet éditeur ?";
//! * `ibuilder_host_trust_list` / `_trust_add` / `_trust_remove`: the trusted-publishers JSON, validated and edited here (fingerprints are computed here, never in Swift);
//! * `ibuilder_host_state`: the whole card as JSON (active host, every kept version with its status and why it is or is not usable, the disk used, the last rollback, the history log);
//! * `ibuilder_host_resolve`: the host a build must graft the game onto (`host_dylib=` of the config), re-checked at every call, falling back by itself when the active one no longer fits;
//! * `ibuilder_host_framework_id`: the framework identity with the active host folded in (a different host means built games are re-assembled, never re-translated);
//! * `ibuilder_host_install` / `_activate` / `_pin` / `_delete` / `_set_max_kept`: refused while a build or a game runs;
//! * `ibuilder_host_reconcile`: at launch, with the verdict of `ibuilder_classify_previous_run_exit`, judges the previous boot (confirm, count, roll back).
//!
//! The signer is the app's (`gameapp_sign`: zsign and the Keychain `.p12`): this library never sees a certificate.
use crate::{E_BAD_ARG, E_PANIC, SignCFn, c_string, cstr, fill, guard, set_error};
use hc_ota::host::{
    AppContract, HostError, HostSigner, InstallRequest, Platform, Store, TrustList, framework_id,
};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// A host operation was refused or failed; the reason, in French, is in the caller's buffer and in `ibuilder_last_error()`.
pub const E_HOST: c_int = -8;
/// The publisher of the pack (or of the host to activate) is not trusted: the user must be asked first (`ibuilder_host_assess`), or trust it again. Nothing was written.
pub const E_HOST_UNTRUSTED: c_int = -9;

#[repr(C)]
pub struct HostApp {
    pub struct_size: u32,
    /// 0 iOS device, 1 simulator
    pub platform: u32,
    /// `CFBundleVersion` as an integer (`yyyymmddhhmm`)
    pub build: u64,
    /// the shader chain this app's stage 3 produces (`shader_chain` of `HyperBuild.plist`)
    pub chain: *const c_char,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// # Safety
/// `app` is NULL or points at a `HostApp` whose `chain` is NULL or NUL-terminated.
unsafe fn contract(app: *const HostApp) -> Option<AppContract> {
    if app.is_null() {
        return None;
    }
    // SAFETY: `struct_size` is read before forming `&HostApp` so an undersized caller struct never causes UB.
    let sz = unsafe { std::ptr::addr_of!((*app).struct_size).read() } as usize;
    if sz < std::mem::size_of::<HostApp>() {
        return None;
    }
    // SAFETY: `struct_size` >= `size_of::<HostApp>()` verified above.
    let a = unsafe { &*app };
    // SAFETY: NUL-terminated by contract.
    let chain = unsafe { cstr(a.chain) }.unwrap_or_default();
    let mut c = AppContract::new(
        chain,
        a.build,
        if a.platform == 1 {
            Platform::Simulator
        } else {
            Platform::Ios
        },
    );
    c.abi = crate::ABI_VERSION;
    Some(c)
}

/// A game running in THIS process holds the host (the guest runs in the app); one quit in-process tore it down and holds nothing (the new engine is used from the next launch of
/// the app). A build in this process is the app's `ChainRunner.running`, which also disables the buttons. The run marker file (`gameapp.running`) is checked by the store itself.
fn busy() -> Option<&'static str> {
    if ibuilder_pipeline::sys::boot::game_in_process() {
        Some("une partie est en cours dans cette app : quitte-la d'abord")
    } else {
        None
    }
}

/// The app's signer behind `HostSigner`: `gameapp_sign(user, dir, exe, ...)` signs `<dir>/<exe>` in place.
struct CSigner {
    f: SignCFn,
    user: *mut c_void,
}

fn sign_refusal(rc: c_int, err: &str) -> String {
    match rc {
        10 => "ce bundle n'a pas de profil embarqué (embedded.mobileprovision) : le moteur ne peut pas être signé ici".into(),
        11 => "le profil embarqué est illisible : le moteur ne peut pas être signé".into(),
        12 => "aucun certificat dans le Keychain de cette app : importe ton .p12 (Réglages › Avancé › Certificat). Sans lui un moteur ne peut pas être signé, donc pas installé (iOS refuse de charger un binaire non signé)".into(),
        13 => "l'élément du Keychain ne contient pas de .p12 : réimporte le certificat (Réglages › Avancé › Certificat)".into(),
        14 => "la phrase du .p12 dépasse 511 octets : réimporte le certificat avec une phrase plus courte".into(),
        _ => format!("le signeur a refusé le moteur (code {rc}){}", if err.is_empty() { String::new() } else { format!(" : {err}") }),
    }
}

impl HostSigner for CSigner {
    fn sign(&self, dir: &Path, exe: &str) -> Result<String, String> {
        let (fd, ex) = (c_string(&dir.to_string_lossy()), c_string(exe));
        let (mut mode, mut ident, mut err) =
            ([0 as c_char; 256], [0 as c_char; 256], [0 as c_char; 1024]);
        // SAFETY: the app's sign callback with valid NUL-terminated inputs and writable buffers of the stated sizes.
        let rc = unsafe {
            (self.f)(
                self.user,
                fd.as_ptr(),
                ex.as_ptr(),
                mode.as_mut_ptr(),
                256,
                ident.as_mut_ptr(),
                256,
                err.as_mut_ptr(),
                1024,
            )
        };
        for b in [&mut mode[..], &mut err[..]] {
            if let Some(last) = b.last_mut() {
                *last = 0;
            }
        }
        // SAFETY: the buffers were NUL-terminated just above.
        let s = |b: &[c_char]| {
            unsafe { CStr::from_ptr(b.as_ptr()) }
                .to_string_lossy()
                .into_owned()
        };
        if rc != 0 {
            Err(sign_refusal(rc, &s(&err)))
        } else {
            Ok(s(&mode))
        }
    }
}

/// The app's signer callback as a `HostSigner` (what `ibuilder_host_install` builds from its `sign` argument; public so a test can drive the same code with its own callback).
pub fn c_signer(f: SignCFn, user: *mut c_void) -> Box<dyn HostSigner> {
    Box::new(CSigner { f, user })
}

/// The first 8 **characters** of an engine id or fingerprint, never a slice inside a UTF-8
/// character: the value comes back from `state.json` (`hc_ota::text::head` is the same helper).
fn short_id(s: &str) -> &str {
    hc_ota::text::head(s, 8)
}

fn answer(r: Result<String, HostError>, buf: *mut c_char, cap: c_int) -> c_int {
    match r {
        Ok(text) => {
            // SAFETY: the caller's buffer contract.
            unsafe { fill(buf, cap, &text) };
            0
        }
        Err(e) => {
            let m = e.to_string();
            set_error(m.clone());
            // SAFETY: the caller's buffer contract.
            unsafe { fill(buf, cap, &m) };
            if matches!(e, HostError::Untrusted(_)) {
                E_HOST_UNTRUSTED
            } else {
                E_HOST
            }
        }
    }
}

/// The trusted-publishers JSON of the caller, read fail-closed: NULL, empty or unreadable is an empty list (nobody is trusted).
///
/// # Safety
/// `p` is NULL or NUL-terminated.
unsafe fn trusted(p: *const c_char) -> TrustList {
    // SAFETY: the caller's contract.
    let text = unsafe { cstr(p) };
    TrustList::parse(text.as_deref()).0
}

/// The install with the trusted publishers as a parameter: what the C entry point does after parsing the caller's list.
pub fn install_with_trust(
    docs: &Path,
    app: &AppContract,
    pack: &Path,
    trust: &TrustList,
    signer: &dyn HostSigner,
    activate: bool,
    busy_reason: Option<&str>,
) -> Result<String, HostError> {
    let r = Store::new(docs).install(&InstallRequest {
        pack,
        trust,
        app,
        signer,
        now: now(),
        activate,
        busy: busy_reason,
    })?;
    Ok(format!(
        "moteur {} installé{} : « {} », signé ({}). {}",
        &r.sha[..8],
        if r.activated { " et actif" } else { "" },
        r.title,
        r.sign_mode,
        if r.activated {
            "Il est à l'essai jusqu'à ce qu'une partie se termine normalement ; les jeux construits sont à réassembler (pas à retraduire)."
        } else {
            ""
        }
    ))
}

/// The card as JSON. Returns the length the whole text needs.
///
/// # Safety
/// `docs` is NUL-terminated, `app` points at a `HostApp`, `trusted_json` is NULL or the trusted-publishers JSON (NUL-terminated), `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_host_state(
    docs: *const c_char,
    app: *const HostApp,
    trusted_json: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: the contract above.
        let (Some(d), Some(c)) = (unsafe { cstr(docs) }, unsafe { contract(app) }) else {
            return E_BAD_ARG;
        };
        // SAFETY: the contract above.
        let t = unsafe { trusted(trusted_json) };
        let mut v = match serde_json::to_value(Store::new(Path::new(&d)).view(&c, &t)) {
            Ok(v) => v,
            Err(_) => return E_BAD_ARG,
        };
        v["trusted_count"] = serde_json::Value::from(t.len());
        v["app_chain"] = serde_json::Value::String(c.chain.clone());
        // SAFETY: the buffer contract above.
        unsafe { fill(buf, cap, &v.to_string()) }
    })
}

/// The host a build grafts the game onto: the active OTA host's path, or `bundled_path` (the app's own `host-prebuilt.dylib`) when none is active or the active one no longer fits
/// (`ibuilder_host_state` tells which, and `last_rollback` why): also when its publisher is no longer trusted. Returns the length the path needs.
///
/// # Safety
/// As `ibuilder_host_state`; `bundled_path` is NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_host_resolve(
    docs: *const c_char,
    app: *const HostApp,
    trusted_json: *const c_char,
    bundled_path: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: the contract above.
        let (Some(d), Some(c), Some(b)) =
            (unsafe { cstr(docs) }, unsafe { contract(app) }, unsafe {
                cstr(bundled_path)
            })
        else {
            return E_BAD_ARG;
        };
        // SAFETY: the contract above.
        let t = unsafe { trusted(trusted_json) };
        let r = Store::new(Path::new(&d)).resolve(&c, &t, now());
        let path: PathBuf = r.path.unwrap_or_else(|| PathBuf::from(b));
        // SAFETY: the buffer contract above.
        unsafe { fill(buf, cap, &path.to_string_lossy()) }
    })
}

/// `base_framework_id` (the app's own, `HyperBuild.plist`) with the active host folded in. Cheap: it reads the `active` pointer only (`ibuilder_host_resolve` is what verifies).
///
/// # Safety
/// `docs` and `base_framework_id` are NUL-terminated, `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_host_framework_id(
    docs: *const c_char,
    base_framework_id: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: the contract above.
        let (Some(d), Some(base)) = (unsafe { cstr(docs) }, unsafe { cstr(base_framework_id) })
        else {
            return E_BAD_ARG;
        };
        let active = Store::new(Path::new(&d)).active();
        let id = framework_id(
            &base,
            if active == hc_ota::host::BUNDLED {
                None
            } else {
                Some(&active)
            },
        );
        // SAFETY: the buffer contract above.
        unsafe { fill(buf, cap, &id) }
    })
}

/// What the `.ibhost` at `pack_path` is, WITHOUT writing anything: it is authentic (signed by the key it carries), passes the gate for this app and is not already kept. `buf` gets the JSON
/// of `hc_ota::host::Assessment` (publisher fingerprint in three forms and key, `trusted` and the name given to it, how many other publishers are trusted, a lookalike warning, the engine's title / chain /
/// size...). A pack with an unknown publisher is not an error here: the caller asks the user, adds the publisher to its list on a yes, then installs. `IBUILDER_E_HOST` with the reason for a refused pack
/// (bad signature, the old key-less IBHOST01 format, a chain that needs an app update, ...).
///
/// # Safety
/// As `ibuilder_host_state`; `pack_path` is NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_host_assess(
    docs: *const c_char,
    app: *const HostApp,
    trusted_json: *const c_char,
    pack_path: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: the contract above.
        let (Some(d), Some(c), Some(p)) =
            (unsafe { cstr(docs) }, unsafe { contract(app) }, unsafe {
                cstr(pack_path)
            })
        else {
            return E_BAD_ARG;
        };
        // SAFETY: the contract above.
        let t = unsafe { trusted(trusted_json) };
        answer(
            Store::new(Path::new(&d))
                .assess(Path::new(&p), &c, &t)
                .map(|a| serde_json::to_string(&a).unwrap_or_default()),
            buf,
            cap,
        )
    })
}

/// Verify the `.ibhost` at `pack_path`, check it against this app, require its publisher to be in `trusted_json`, sign it with `sign` (the app's `gameapp_sign`) and keep it; `activate` makes it the
/// active host (on trial). 0 and a message in `buf`, or `IBUILDER_E_HOST_UNTRUSTED` (unknown publisher: nothing written, ask first), or `IBUILDER_E_HOST` with the reason (a bad signature, a chain that
/// needs an app update, a missing symbol, no certificate, a build running...).
///
/// # Safety
/// `docs`, `pack_path` NUL-terminated, `app` a `HostApp`, `trusted_json` NULL or NUL-terminated, `sign` the app's signer, `buf` NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_host_install(
    docs: *const c_char,
    app: *const HostApp,
    trusted_json: *const c_char,
    pack_path: *const c_char,
    sign: Option<SignCFn>,
    sign_user: *mut c_void,
    activate: c_int,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: the contract above.
        let (Some(d), Some(c), Some(p)) =
            (unsafe { cstr(docs) }, unsafe { contract(app) }, unsafe {
                cstr(pack_path)
            })
        else {
            return E_BAD_ARG;
        };
        let Some(f) = sign else { return E_BAD_ARG };
        let signer = CSigner { f, user: sign_user };
        // SAFETY: the contract above.
        let t = unsafe { trusted(trusted_json) };
        answer(
            install_with_trust(
                Path::new(&d),
                &c,
                Path::new(&p),
                &t,
                &signer,
                activate != 0,
                busy(),
            ),
            buf,
            cap,
        )
    })
}

/// Make `id` (a sha256 from `ibuilder_host_state`, or `bundled`) the active host: an older version as well as a newer one. Refused while a build or a game runs, and for a version
/// this app can no longer use (the reason is in `buf`), and for a host whose publisher is not (or no longer) trusted (`IBUILDER_E_HOST_UNTRUSTED`); `bundled` always works.
///
/// # Safety
/// As `ibuilder_host_install`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_host_activate(
    docs: *const c_char,
    app: *const HostApp,
    trusted_json: *const c_char,
    id: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: the contract above.
        let (Some(d), Some(c), Some(i)) =
            (unsafe { cstr(docs) }, unsafe { contract(app) }, unsafe {
                cstr(id)
            })
        else {
            return E_BAD_ARG;
        };
        // SAFETY: the contract above.
        let t = unsafe { trusted(trusted_json) };
        answer(
            Store::new(Path::new(&d)).activate(&i, &c, &t, now(), busy()).map(|t| format!("moteur actif : {t}. Les jeux construits avec un autre moteur sont à réassembler.")),
            buf,
            cap,
        )
    })
}

/// Pin (`on` = 1) or unpin a kept version: a pinned one is never removed automatically.
///
/// # Safety
/// `docs`, `id` NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_host_pin(
    docs: *const c_char,
    id: *const c_char,
    on: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: the contract above.
        let (Some(d), Some(i)) = (unsafe { cstr(docs) }, unsafe { cstr(id) }) else {
            return E_BAD_ARG;
        };
        match Store::new(Path::new(&d)).pin(&i, on != 0, now()) {
            Ok(()) => 0,
            Err(e) => {
                set_error(e.to_string());
                E_HOST
            }
        }
    })
}

/// Delete a kept version (never the active one, never the bundled one). Refused while a build or a game runs. 0 and the freed size in `buf`, or `IBUILDER_E_HOST`.
///
/// # Safety
/// `docs`, `id` NUL-terminated, `buf` NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_host_delete(
    docs: *const c_char,
    id: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: the contract above.
        let (Some(d), Some(i)) = (unsafe { cstr(docs) }, unsafe { cstr(id) }) else {
            return E_BAD_ARG;
        };
        answer(
            Store::new(Path::new(&d))
                .delete(&i, now(), busy())
                .map(|n| format!("{} Mo libérés", n / 1_000_000)),
            buf,
            cap,
        )
    })
}

/// The number of OTA hosts kept (1..=10, default 3). Returns the value in force.
///
/// # Safety
/// `docs` is NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_host_set_max_kept(docs: *const c_char, n: c_int) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: the contract above.
        let Some(d) = (unsafe { cstr(docs) }) else {
            return E_BAD_ARG;
        };
        match Store::new(Path::new(&d)).set_max_kept(n.max(0) as u32, now()) {
            Ok(v) => v as c_int,
            Err(e) => {
                set_error(e.to_string());
                E_HOST
            }
        }
    })
}

/// At launch: judge the boot the previous launch started, from `Documents/engine/boot.marker` and `previous_code` (`ibuilder_classify_previous_run_exit`, 0..=5; -1 when
/// there is no verdict). Returns 0 (nothing to say), 1 (the active host was rolled back automatically: `buf` says why and to what) or 2 (the active host is now confirmed).
///
/// # Safety
/// As `ibuilder_host_state`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_host_reconcile(
    docs: *const c_char,
    app: *const HostApp,
    trusted_json: *const c_char,
    previous_code: c_int,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: the contract above.
        let (Some(d), Some(c)) = (unsafe { cstr(docs) }, unsafe { contract(app) }) else {
            return E_BAD_ARG;
        };
        // SAFETY: the contract above.
        let t = unsafe { trusted(trusted_json) };
        let r = Store::new(Path::new(&d)).reconcile(previous_code, &c, &t, now());
        if let Some(rb) = r.rollback {
            let to = if rb.to == hc_ota::host::BUNDLED {
                "le moteur intégré".to_string()
            } else {
                format!("le moteur confirmé {}", short_id(&rb.to))
            };
            // SAFETY: the buffer contract above.
            unsafe {
                fill(
                    buf,
                    cap,
                    &format!(
                        "Le moteur {} a été écarté automatiquement : {}. Retour à {to}.",
                        short_id(&rb.from),
                        rb.reason
                    ),
                )
            };
            return 1;
        }
        if let Some(s) = r.confirmed {
            // SAFETY: the buffer contract above.
            unsafe {
                fill(
                    buf,
                    cap,
                    &format!("Le moteur {} est confirmé.", short_id(&s)),
                )
            };
            return 2;
        }
        // SAFETY: the buffer contract above.
        unsafe { fill(buf, cap, "") };
        0
    })
}

// ---- the list of trusted publishers (kept by the app in the Keychain; edited here so that fingerprints are computed in one place) ----------------------------------------------------

/// The list `list_json` as this library reads it (fail closed): only coherent entries (a valid name, a full `ed25519:` fingerprint, a key that really is the one of the fingerprint), no duplicates.
/// `buf` gets the normalized JSON, which is what the app shows; returns the length the text needs.
///
/// # Safety
/// `list_json` is NULL or NUL-terminated, `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_host_trust_list(
    list_json: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: the contract above.
        let t = unsafe { trusted(list_json) };
        // SAFETY: the buffer contract above.
        unsafe { fill(buf, cap, &t.to_json()) }
    })
}

/// Add a trusted publisher: `name` (given by the user), `key_or_fingerprint` (the 64 hex of its public key, or its full `ed25519:` + 64 hex fingerprint; an abbreviated fingerprint is refused). On success `buf` gets the
/// new list JSON (the app stores it in the Keychain) and 0 is returned; otherwise `IBUILDER_E_HOST` with the reason (already trusted, not a key, bad name...).
///
/// # Safety
/// `list_json` NULL or NUL-terminated, `name` and `key_or_fingerprint` NUL-terminated, `buf` NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_host_trust_add(
    list_json: *const c_char,
    name: *const c_char,
    key_or_fingerprint: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: the contract above.
        let (Some(n), Some(k)) = (unsafe { cstr(name) }, unsafe { cstr(key_or_fingerprint) })
        else {
            return E_BAD_ARG;
        };
        // SAFETY: the contract above.
        let mut t = unsafe { trusted(list_json) };
        answer(
            t.add(&n, &k, now())
                .map(|_| t.to_json())
                .map_err(HostError::Refused),
            buf,
            cap,
        )
    })
}

/// Remove a trusted publisher by its full fingerprint. Hosts already installed from it stay listed, but cannot be activated (and the active one is dropped at the next resolve) until it is trusted again.
/// On success `buf` gets the new list JSON and 0 is returned; `IBUILDER_E_HOST` if it was not in the list.
///
/// # Safety
/// As `ibuilder_host_trust_add`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_host_trust_remove(
    list_json: *const c_char,
    fingerprint: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: the contract above.
        let Some(f) = (unsafe { cstr(fingerprint) }) else {
            return E_BAD_ARG;
        };
        // SAFETY: the contract above.
        let mut t = unsafe { trusted(list_json) };
        let removed = t.remove(f.trim());
        answer(
            if removed {
                Ok(t.to_json())
            } else {
                Err(HostError::Refused(
                    "cet éditeur n'est pas dans la liste".into(),
                ))
            },
            buf,
            cap,
        )
    })
}

/// What the app asks of the engine (`contracts/host-surface.tsv`, built in) against what the dylib at `dylib_path` exports, read from its export trie without loading
/// it: one line per contract symbol, `symbol TAB live(0/1) TAB exported(0/1) TAB note LF`. Exported is not "works" (a symbol can be a stub): the caller says "exported by this
/// engine", nothing more. Returns the length the whole text needs, or `E_HOST` (the file is unreadable or not an arm64 dylib; the reason is in `ibuilder_last_error()`).
///
/// # Safety
/// `dylib_path` is NUL-terminated; `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_host_surface(
    dylib_path: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: the contract above.
        let Some(p) = (unsafe { cstr(dylib_path) }) else {
            return E_BAD_ARG;
        };
        let bytes = match std::fs::read(&p) {
            Ok(b) => b,
            Err(e) => {
                set_error(&format!("moteur illisible ({p}) : {e}"));
                return E_HOST;
            }
        };
        let img = match hc_ota::host::inspect(&bytes) {
            Ok(i) => i,
            Err(e) => {
                set_error(&format!("moteur non reconnu ({p}) : {e}"));
                return E_HOST;
            }
        };
        drop(bytes);
        let text = hc_ota::host::surface::report_tsv(&hc_ota::host::surface::report(&img.exports));
        // SAFETY: the buffer contract above.
        unsafe { fill(buf, cap, &text) }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An id read back from `state.json` is not guaranteed ASCII: `&s[..8]` used to panic inside
    /// the rollback and confirmation messages (`aaaaaaaé` is 9 bytes, byte 8 is inside the 'é').
    #[test]
    fn an_engine_id_that_is_not_ascii_is_never_sliced_inside_a_character() {
        assert_eq!(short_id("aaaaaaaé"), "aaaaaaaé");
        assert_eq!(short_id("0123456789abcdef"), "01234567");
        assert_eq!(short_id("abcdef"), "abcdef");
        let msg = format!("Retour à {}", short_id("aaaaaaaééééééé"));
        assert!(msg.starts_with("Retour à aaaaaaaé"), "{msg}");
    }
}
