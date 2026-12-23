//! `ibuilder_host_*` through the C ABI: the card's JSON, the resolved path, the install with the app's signer callback (here ad hoc, through
//! `ibuilder-sign`, on the real host dylib of `dist/host/`), the launch-time verdict, the refusals while a run is on.
//!
//! No key is pinned: the app passes the list of trusted publishers (JSON, Keychain on the app side) to every call, and NULL means nobody is
//! trusted. The extern install with an unknown publisher must refuse (and the question is `ibuilder_host_assess`); the accepted path is
//! exercised through `install_with_trust`, which is the same code with the list already parsed.

use hc_ota::host::manifest::{AbiInfo, AppRange, EngineInfo, FORMAT, HOST_FILE, HostFile};
use hc_ota::host::{AppContract, HostManifest, Platform, inspect, pack};
use hc_ota::{hex::hex_lower, sha256};
use ibuilder_ffi::host::{E_HOST, E_HOST_UNTRUSTED, HostApp, c_signer, install_with_trust};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs;
use std::path::{Path, PathBuf};

use ibuilder_ffi::host::{
    ibuilder_host_activate, ibuilder_host_assess, ibuilder_host_delete, ibuilder_host_framework_id,
    ibuilder_host_install, ibuilder_host_pin, ibuilder_host_reconcile, ibuilder_host_resolve,
    ibuilder_host_set_max_kept, ibuilder_host_state, ibuilder_host_trust_add,
    ibuilder_host_trust_list, ibuilder_host_trust_remove,
};

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "ffi-host-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&d).unwrap();
    d
}

fn c(s: &str) -> CString {
    CString::new(s).unwrap()
}

fn text(f: impl Fn(*mut c_char, c_int) -> c_int) -> (c_int, String) {
    let mut buf = vec![0 as c_char; 64 * 1024];
    let rc = f(buf.as_mut_ptr(), buf.len() as c_int);
    (
        rc,
        unsafe { CStr::from_ptr(buf.as_ptr()) }
            .to_string_lossy()
            .into_owned(),
    )
}

/// `gameapp_sign`'s contract (`ibuilder_sign_fn`), implemented with the Rust ad hoc signer.
unsafe extern "C" fn adhoc_sign(
    _u: *mut c_void,
    dir: *const c_char,
    exe: *const c_char,
    mode: *mut c_char,
    mode_cap: c_int,
    _id: *mut c_char,
    _idc: c_int,
    err: *mut c_char,
    err_cap: c_int,
) -> c_int {
    let (d, e) = unsafe {
        (
            CStr::from_ptr(dir).to_string_lossy().into_owned(),
            CStr::from_ptr(exe).to_string_lossy().into_owned(),
        )
    };
    match ibuilder_sign::sign_file(&Path::new(&d).join(&e), Some("dev.ibuilder.app.host")) {
        Ok(_) => {
            let m = b"adhoc(test)\0";
            unsafe {
                std::ptr::copy_nonoverlapping(
                    m.as_ptr(),
                    mode as *mut u8,
                    m.len().min(mode_cap as usize),
                )
            };
            0
        }
        Err(x) => {
            let s = format!("{x}\0");
            unsafe {
                std::ptr::copy_nonoverlapping(
                    s.as_ptr(),
                    err as *mut u8,
                    s.len().min(err_cap as usize),
                )
            };
            20
        }
    }
}

/// A certificate-less install: the shim answers 12.
unsafe extern "C" fn no_cert_sign(
    _u: *mut c_void,
    _d: *const c_char,
    _e: *const c_char,
    _m: *mut c_char,
    _mc: c_int,
    _i: *mut c_char,
    _ic: c_int,
    _er: *mut c_char,
    _ec: c_int,
) -> c_int {
    12
}

struct App {
    chain: CString,
    raw: HostApp,
}
impl App {
    fn new(chain: &str, build: u64) -> Box<App> {
        let chain = c(chain);
        let raw = HostApp {
            struct_size: std::mem::size_of::<HostApp>() as u32,
            platform: 0,
            build,
            chain: chain.as_ptr(),
        };
        Box::new(App { chain, raw })
    }
    fn p(&self) -> *const HostApp {
        let _ = &self.chain;
        &self.raw
    }
}

fn real_host() -> Option<PathBuf> {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../dist/host/host-prebuilt-loadable-ios.dylib");
    std::env::var_os("IBUILDER_REAL_HOST")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .or_else(|| p.is_file().then_some(p))
}

/// The list of trusted publishers with this key under the name "Moi".
fn trust_of(pubkey: &[u8; 32]) -> hc_ota::host::TrustList {
    let mut t = hc_ota::host::TrustList::empty();
    t.add("Moi", &hex_lower(pubkey), 1).unwrap();
    t
}

fn throwaway() -> ([u8; 32], [u8; 32]) {
    let mut s = [0u8; 32];
    for (i, b) in s.iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(53).wrapping_add(17);
    }
    (s, hc_ota::public_key(&s))
}

/// A pack of the real host, `pad` extra zero bytes after its last segment (another sha256, same Mach-O), claiming what it really exports.
fn make_pack(
    dir: &Path,
    name: &str,
    host: &[u8],
    pad: usize,
    seed: &[u8; 32],
    contract: &AppContract,
) -> (PathBuf, String) {
    let mut bytes = host.to_vec();
    bytes.extend(std::iter::repeat_n(0u8, pad));
    let img = inspect(&bytes).unwrap();
    let symbols: Vec<String> = contract
        .required
        .iter()
        .filter(|r| img.exports.contains(*r))
        .cloned()
        .collect();
    let m = HostManifest {
        format: FORMAT.into(),
        title: format!("Moteur {name}"),
        version: 1 + pad as u32,
        created: "2026-11-29".into(),
        platform: "ios".into(),
        engine: EngineInfo {
            base: "nxnative a3663659".into(),
            series: "essai".into(),
            label: name.into(),
        },
        host: HostFile {
            file: HOST_FILE.into(),
            size: bytes.len() as u64,
            sha256: hex_lower(&sha256(&bytes)),
        },
        chain: img.chain.clone().unwrap(),
        abi: AbiInfo {
            app_abi: 1,
            hyper_abi: 1,
            symbols,
        },
        app: AppRange {
            min_build: 0,
            max_build: 0,
        },
    };
    let p = dir.join(format!("{name}.ibhost"));
    pack::write_pack(&p, &m, &bytes, seed).unwrap();
    (p, m.host.sha256.clone())
}

#[test]
fn the_card_the_resolved_host_and_the_refusals_through_the_c_abi() {
    let d = tmp("abi");
    let docs = c(d.to_str().unwrap());
    let app = App::new("6c53446391cc", 202_611_291_200);
    // nothing installed: bundled is active and the only entry, no key is pinned
    let (n, json) =
        text(|b, k| unsafe { ibuilder_host_state(docs.as_ptr(), app.p(), std::ptr::null(), b, k) });
    assert_eq!(n as usize, json.len());
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(v["active"], "bundled");
    assert_eq!(v["trusted_count"], 0);
    assert_eq!(v["app_chain"], "6c53446391cc");
    assert_eq!(v["max_kept"], 3);
    assert_eq!(v["entries"].as_array().unwrap().len(), 1);
    assert_eq!(v["entries"][0]["id"], "bundled");
    // the host a build uses is the bundled one
    let bundled = c("/App.app/host-prebuilt.dylib");
    let (_, path) = text(|b, k| unsafe {
        ibuilder_host_resolve(
            docs.as_ptr(),
            app.p(),
            std::ptr::null(),
            bundled.as_ptr(),
            b,
            k,
        )
    });
    assert_eq!(path, "/App.app/host-prebuilt.dylib");
    // the framework identity is the app's own
    let base = c("0123456789abcdef");
    let (_, id) =
        text(|b, k| unsafe { ibuilder_host_framework_id(docs.as_ptr(), base.as_ptr(), b, k) });
    assert_eq!(id, "0123456789abcdef");
    // an install is refused with the reason (nobody is trusted: the pack does not even exist here, so it is the file that is refused first)
    let pack = c(d.join("x.ibhost").to_str().unwrap());
    let (rc, msg) = text(|b, k| unsafe {
        ibuilder_host_install(
            docs.as_ptr(),
            app.p(),
            std::ptr::null(),
            pack.as_ptr(),
            Some(no_cert_sign),
            std::ptr::null_mut(),
            1,
            b,
            k,
        )
    });
    assert_eq!(rc, E_HOST);
    assert!(!msg.is_empty(), "{msg}");
    // switching to what is not there, deleting the bundled host, pinning it: refused, in words
    let nope = c(&"a".repeat(64));
    let (rc, msg) = text(|b, k| unsafe {
        ibuilder_host_activate(
            docs.as_ptr(),
            app.p(),
            std::ptr::null(),
            nope.as_ptr(),
            b,
            k,
        )
    });
    assert_eq!((rc, msg.contains("aucun moteur")), (E_HOST, true), "{msg}");
    let bundled_id = c("bundled");
    let (rc, msg) =
        text(|b, k| unsafe { ibuilder_host_delete(docs.as_ptr(), bundled_id.as_ptr(), b, k) });
    assert_eq!(
        (rc, msg.contains("repli permanent")),
        (E_HOST, true),
        "{msg}"
    );
    assert_eq!(
        unsafe { ibuilder_host_pin(docs.as_ptr(), bundled_id.as_ptr(), 1) },
        E_HOST
    );
    // N
    assert_eq!(unsafe { ibuilder_host_set_max_kept(docs.as_ptr(), 5) }, 5);
    assert_eq!(
        unsafe { ibuilder_host_set_max_kept(docs.as_ptr(), 500) },
        10
    );
    // nothing to judge at launch
    let (rc, _) = text(|b, k| unsafe {
        ibuilder_host_reconcile(docs.as_ptr(), app.p(), std::ptr::null(), 4, b, k)
    });
    assert_eq!(rc, 0);
    // a NULL or short-struct contract is a bad argument, not a crash
    assert_eq!(
        unsafe {
            ibuilder_host_state(
                docs.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null_mut(),
                0,
            )
        },
        -1
    );
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn a_real_host_installs_signs_resolves_confirms_and_rolls_back_through_the_c_abi() {
    let Some(host_path) = real_host() else {
        eprintln!("dist/host absent: skipped");
        return;
    };
    let host = fs::read(host_path).unwrap();
    // the app's chain is the one this dylib carries (a local host is rebuilt on whatever chain the engine is at)
    let img = inspect(&host).unwrap();
    let chain = img.chain.clone().expect("the host's shader chain");
    let d = tmp("real");
    let docs_s = d.join("Documents");
    fs::create_dir_all(&docs_s).unwrap();
    let docs = c(docs_s.to_str().unwrap());
    let (seed, pubkey) = throwaway();
    let trust = trust_of(&pubkey);
    let tj = c(&trust.to_json());
    let app = App::new(&chain, 202_611_291_200);
    let mut contract = AppContract::new(&chain, 202_611_291_200, Platform::Ios);
    contract.abi = ibuilder_ffi::ABI_VERSION;
    // an older host without dm_romfs_set_fs_ops is accepted here only for apps that do not resolve it: keep what this dylib really has
    contract.required.retain(|r| img.exports.contains(r));
    let signer = c_signer(adhoc_sign, std::ptr::null_mut());
    let (a_pack, a) = make_pack(&d, "A", &host, 0, &seed, &contract);
    let (b_pack, b) = make_pack(&d, "B", &host, 16, &seed, &contract);
    // the app is given the contract of what this dylib exports: use a HostApp whose required list is the library's default; if the dylib lacks a symbol the install says so
    let msg = install_with_trust(&docs_s, &contract, &a_pack, &trust, &*signer, true, None);
    let msg = match msg {
        Ok(m) => m,
        Err(e) => panic!("{e}"),
    };
    assert!(
        msg.contains("installé et actif") && msg.contains("à l'essai"),
        "{msg}"
    );
    // the extern state sees it, pending and active
    let (_, json) =
        text(|buf, k| unsafe { ibuilder_host_state(docs.as_ptr(), app.p(), tj.as_ptr(), buf, k) });
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(v["active"], a.as_str());
    let e = &v["entries"][0];
    assert_eq!(
        (e["id"].as_str(), e["status"].as_str(), e["chain"].as_str()),
        (Some(a.as_str()), Some("active"), Some(chain.as_str()))
    );
    // resolve: the contract of the C app lists every symbol the shipped app needs; with a dylib that lacks some, the active host no longer fits and the call falls back by itself
    let bundled = c("/App.app/host-prebuilt.dylib");
    let missing = AppContract::new(&chain, 1, Platform::Ios)
        .required
        .iter()
        .any(|r| !img.exports.contains(r));
    let (_, path) = text(|buf, k| unsafe {
        ibuilder_host_resolve(
            docs.as_ptr(),
            app.p(),
            tj.as_ptr(),
            bundled.as_ptr(),
            buf,
            k,
        )
    });
    if missing {
        assert_eq!(
            path, "/App.app/host-prebuilt.dylib",
            "an older dylib: the active host does not fit this app and the launch went back to the bundled one"
        );
        let (_, json) = text(|buf, k| unsafe {
            ibuilder_host_state(docs.as_ptr(), app.p(), tj.as_ptr(), buf, k)
        });
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["last_rollback"]["kind"], "incompatible");
        assert!(
            v["last_rollback"]["reason"]
                .as_str()
                .unwrap()
                .contains("dm_romfs_set_fs_ops")
        );
        // the rest of this scenario needs a host the app can use
        let _ = fs::remove_dir_all(&d);
        return;
    }
    assert!(path.ends_with(&format!("hosts/{a}/host.dylib")), "{path}");
    let (_, fw) = text(|buf, k| unsafe {
        ibuilder_host_framework_id(docs.as_ptr(), c("0123456789abcdef").as_ptr(), buf, k)
    });
    assert_eq!(fw.len(), 16);
    assert_ne!(
        fw, "0123456789abcdef",
        "a different host changes the framework identity"
    );
    let signed = fs::read(&path).unwrap();
    assert!(
        ibuilder_sign::verify_file(Path::new(&path))
            .unwrap()
            .matches
    );
    assert!(signed.len() > host.len());
    // a clean game with A, judged at the next launch through the real marker the boot writes: confirmed
    ibuilder_pipeline::sys::boot::host_marker_begin(&docs_s);
    let (rc, m) = text(|buf, k| unsafe {
        ibuilder_host_reconcile(docs.as_ptr(), app.p(), tj.as_ptr(), 1, buf, k)
    });
    assert_eq!(rc, 2, "{m}");
    // B is installed and active, on trial; two abnormal ends in a row: rolled back to A
    install_with_trust(&docs_s, &contract, &b_pack, &trust, &*signer, true, None).unwrap();
    for (i, expect) in [(0, 0), (1, 1)] {
        ibuilder_pipeline::sys::boot::host_marker_begin(&docs_s);
        let (rc, m) = text(|buf, k| unsafe {
            ibuilder_host_reconcile(docs.as_ptr(), app.p(), tj.as_ptr(), 4, buf, k)
        });
        assert_eq!(rc, expect, "launch {i}: {m}");
        if rc == 1 {
            assert!(
                m.contains("écarté automatiquement") && m.contains(&a[..8]),
                "{m}"
            );
        }
    }
    let (_, path) = text(|buf, k| unsafe {
        ibuilder_host_resolve(
            docs.as_ptr(),
            app.p(),
            tj.as_ptr(),
            bundled.as_ptr(),
            buf,
            k,
        )
    });
    assert!(path.contains(&a), "back on A: {path}");
    // a run is on (the app's marker): no switch, no delete, with the reason
    fs::write(docs_s.join("gameapp.running"), "x").unwrap();
    let bid = c(&b);
    let (rc, m) = text(|buf, k| unsafe {
        ibuilder_host_activate(docs.as_ptr(), app.p(), tj.as_ptr(), bid.as_ptr(), buf, k)
    });
    assert_eq!(rc, E_HOST);
    assert!(m.contains("en cours"), "{m}");
    let (rc, _) =
        text(|buf, k| unsafe { ibuilder_host_delete(docs.as_ptr(), bid.as_ptr(), buf, k) });
    assert_eq!(rc, E_HOST);
    fs::remove_file(docs_s.join("gameapp.running")).unwrap();
    // idle again: the user can try B again, pin A, delete B
    let (rc, m) = text(|buf, k| unsafe {
        ibuilder_host_activate(docs.as_ptr(), app.p(), tj.as_ptr(), bid.as_ptr(), buf, k)
    });
    assert_eq!(rc, 0, "{m}");
    let aid = c(&a);
    assert_eq!(
        unsafe { ibuilder_host_pin(docs.as_ptr(), aid.as_ptr(), 1) },
        0
    );
    let (rc, m) = text(|buf, k| unsafe {
        ibuilder_host_activate(docs.as_ptr(), app.p(), tj.as_ptr(), aid.as_ptr(), buf, k)
    });
    assert_eq!(rc, 0, "{m}");
    let (rc, m) =
        text(|buf, k| unsafe { ibuilder_host_delete(docs.as_ptr(), bid.as_ptr(), buf, k) });
    assert_eq!(rc, 0, "{m}");
    // no certificate: the install of a new pack through the C callback is refused with the French message (here A is already kept: that comes first)
    let pack = c(a_pack.to_str().unwrap());
    let (rc, _) = text(|buf, k| unsafe {
        ibuilder_host_install(
            docs.as_ptr(),
            app.p(),
            tj.as_ptr(),
            pack.as_ptr(),
            Some(no_cert_sign),
            std::ptr::null_mut(),
            1,
            buf,
            k,
        )
    });
    assert_eq!(rc, E_HOST);
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn without_a_certificate_the_c_signer_refusal_reads_in_french() {
    let Some(host_path) = real_host() else { return };
    let host = fs::read(host_path).unwrap();
    let d = tmp("nocert");
    let (seed, pubkey) = throwaway();
    let img = inspect(&host).unwrap();
    let chain = img.chain.clone().expect("the host's shader chain");
    let mut contract = AppContract::new(&chain, 202_611_291_200, Platform::Ios);
    contract.abi = ibuilder_ffi::ABI_VERSION;
    contract.required.retain(|r| img.exports.contains(r));
    let (p, _) = make_pack(&d, "A", &host, 0, &seed, &contract);
    let signer = c_signer(no_cert_sign, std::ptr::null_mut());
    let r = install_with_trust(&d, &contract, &p, &trust_of(&pubkey), &*signer, true, None);
    let e = r.unwrap_err().to_string();
    assert!(
        e.contains("importe ton .p12") && e.contains("Réglages"),
        "{e}"
    );
    assert!(!d.join("engine/active").exists());
    let _ = fs::remove_dir_all(&d);
}

// ---- trusted publishers through the C ABI, on synthetic Mach-O hosts (the real dylib of dist/host may predate the symbols the app resolves) -----------------------------------------------

fn uleb2(v: usize) -> [u8; 2] {
    [0x80 | (v & 0x7f) as u8, (v >> 7) as u8]
}

/// A minimal arm64 `MH_DYLIB`: build version (platform), a flat exports trie, the shader chain, `salt` for another sha256.
fn synth_dylib(symbols: &[String], chain: &str, salt: u32) -> Vec<u8> {
    let mut labels: Vec<Vec<u8>> = symbols
        .iter()
        .map(|s| format!("_{s}\0").into_bytes())
        .collect();
    labels.sort();
    let root_len = 1 + 1 + labels.iter().map(|l| l.len() + 2).sum::<usize>();
    let mut trie = vec![0u8, labels.len() as u8];
    for (i, l) in labels.iter().enumerate() {
        trie.extend_from_slice(l);
        trie.extend_from_slice(&uleb2(root_len + 4 * i));
    }
    for _ in &labels {
        trie.extend_from_slice(&[2, 0, 0, 0]);
    }
    let cmds_len = 24 + 16;
    let trie_off = 32 + cmds_len;
    let mut b = Vec::new();
    for v in [0xfeed_facfu32, 0x0100_000c, 0, 6, 2, cmds_len as u32, 0, 0] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    for v in [0x32u32, 24, 2, 0x001a_0000, 0x001b_0200, 0] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    for v in [0x8000_0033u32, 16, trie_off as u32, trie.len() as u32] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    b.extend_from_slice(&trie);
    b.extend_from_slice(b"\0\0\0\0");
    b.extend_from_slice(chain.as_bytes());
    b.extend_from_slice(b"\0");
    b.extend_from_slice(&salt.to_le_bytes());
    b.extend_from_slice(&[0xAB; 256]);
    b
}

/// `gameapp_sign`'s contract with a stand-in signature: eight bytes appended (the same sha256-changing effect as a real one).
unsafe extern "C" fn fake_sign(
    _u: *mut c_void,
    dir: *const c_char,
    exe: *const c_char,
    mode: *mut c_char,
    mode_cap: c_int,
    _id: *mut c_char,
    _idc: c_int,
    _err: *mut c_char,
    _ec: c_int,
) -> c_int {
    let p = unsafe {
        Path::new(&CStr::from_ptr(dir).to_string_lossy().into_owned())
            .join(CStr::from_ptr(exe).to_string_lossy().into_owned())
    };
    let mut b = fs::read(&p).unwrap();
    b.extend_from_slice(b"SIGNED!!");
    fs::write(&p, b).unwrap();
    let m = b"fake(test)\0";
    unsafe {
        std::ptr::copy_nonoverlapping(m.as_ptr(), mode as *mut u8, m.len().min(mode_cap as usize))
    };
    0
}

fn synth_pack(
    dir: &Path,
    name: &str,
    seed: &[u8; 32],
    salt: u32,
    chain: &str,
) -> (PathBuf, String) {
    let contract = AppContract::new(chain, 0, Platform::Ios);
    let bytes = synth_dylib(&contract.required, chain, salt);
    let m = HostManifest {
        format: FORMAT.into(),
        title: format!("Moteur {name}"),
        version: 1 + salt,
        created: "2026-11-29".into(),
        platform: "ios".into(),
        engine: EngineInfo {
            base: "nxnative".into(),
            series: "essai".into(),
            label: name.into(),
        },
        host: HostFile {
            file: HOST_FILE.into(),
            size: bytes.len() as u64,
            sha256: hex_lower(&sha256(&bytes)),
        },
        chain: chain.into(),
        abi: AbiInfo {
            app_abi: ibuilder_ffi::ABI_VERSION,
            hyper_abi: contract.hyper_abi,
            symbols: contract.required.clone(),
        },
        app: AppRange {
            min_build: 0,
            max_build: 0,
        },
    };
    let p = dir.join(format!("{name}.ibhost"));
    pack::write_pack(&p, &m, &bytes, seed).unwrap();
    (p, m.host.sha256.clone())
}

fn json_of(rc_text: (c_int, String)) -> serde_json::Value {
    assert!(rc_text.0 >= 0, "{}", rc_text.1);
    serde_json::from_str(&rc_text.1).unwrap_or_else(|e| panic!("{e}: {}", rc_text.1))
}

#[test]
fn trusted_publishers_through_the_c_abi_ask_trust_remove_and_fail_closed() {
    let d = tmp("trust");
    let docs_s = d.join("Documents");
    fs::create_dir_all(&docs_s).unwrap();
    let docs = c(docs_s.to_str().unwrap());
    let chain = "aaaaaaaaaaaa";
    let app = App::new(chain, 202_611_291_200);
    let (seed_a, key_a) = throwaway();
    let seed_b = [7u8; 32];
    let key_b = hc_ota::public_key(&seed_b);
    let (pa, sha_a) = synth_pack(&d, "A", &seed_a, 1, chain);
    let (pb, sha_b) = synth_pack(&d, "B", &seed_b, 2, chain);
    let (pa_c, pb_c) = (c(pa.to_str().unwrap()), c(pb.to_str().unwrap()));
    let null = std::ptr::null();

    // nobody is trusted (NULL list): the question's data, nothing written
    let a = json_of(text(|b, k| unsafe {
        ibuilder_host_assess(docs.as_ptr(), app.p(), null, pa_c.as_ptr(), b, k)
    }));
    assert_eq!(a["trusted"], false);
    assert_eq!(a["publisher"], hc_ota::host::fingerprint(&key_a).as_str());
    assert_eq!(a["publisher_key"], hex_lower(&key_a).as_str());
    assert_eq!(
        (
            a["sha"].as_str(),
            a["chain"].as_str(),
            a["others_trusted"].as_u64()
        ),
        (Some(sha_a.as_str()), Some(chain), Some(0))
    );
    assert!(!docs_s.join("engine").exists(), "assessing writes nothing");
    // the extern install refuses an unknown publisher with its own code, and writes nothing
    let (rc, m) = text(|b, k| unsafe {
        ibuilder_host_install(
            docs.as_ptr(),
            app.p(),
            null,
            pa_c.as_ptr(),
            Some(fake_sign),
            std::ptr::null_mut(),
            1,
            b,
            k,
        )
    });
    assert_eq!(rc, E_HOST_UNTRUSTED, "{m}");
    assert!(m.contains("éditeur inconnu"), "{m}");
    assert!(!docs_s.join("engine").exists());

    // "yes": the app adds the publisher (name chosen by the user) with the key the assessment gave, then installs
    let name = c("Mon CI");
    let key = c(a["publisher_key"].as_str().unwrap());
    let (rc, list1) =
        text(|b, k| unsafe { ibuilder_host_trust_add(null, name.as_ptr(), key.as_ptr(), b, k) });
    assert_eq!(rc, 0, "{list1}");
    let list1_c = c(&list1);
    let (_, normalized) = text(|b, k| unsafe { ibuilder_host_trust_list(list1_c.as_ptr(), b, k) });
    assert_eq!(
        normalized, list1,
        "what the app stores is what the library reads"
    );
    let (rc, again) = text(|b, k| unsafe {
        ibuilder_host_trust_add(
            list1_c.as_ptr(),
            c("Encore").as_ptr(),
            c(&hc_ota::host::fingerprint(&key_a)).as_ptr(),
            b,
            k,
        )
    });
    assert_eq!(rc, E_HOST);
    assert!(again.contains("déjà de confiance"), "{again}");
    let (rc, m) = text(|b, k| unsafe {
        ibuilder_host_install(
            docs.as_ptr(),
            app.p(),
            list1_c.as_ptr(),
            pa_c.as_ptr(),
            Some(fake_sign),
            std::ptr::null_mut(),
            1,
            b,
            k,
        )
    });
    assert_eq!(rc, 0, "{m}");
    assert!(m.contains("installé et actif"), "{m}");
    let v = json_of(text(|b, k| unsafe {
        ibuilder_host_state(docs.as_ptr(), app.p(), list1_c.as_ptr(), b, k)
    }));
    assert_eq!(
        (v["trusted_count"].as_u64(), v["active"].as_str()),
        (Some(1), Some(sha_a.as_str()))
    );
    assert_eq!(
        (
            v["entries"][0]["publisher_name"].as_str(),
            v["entries"][0]["publisher_trusted"].as_bool()
        ),
        (Some("Mon CI"), Some(true))
    );
    // known publisher: assessed as trusted, with its name
    let a2 = json_of(text(|b, k| unsafe {
        ibuilder_host_assess(
            docs.as_ptr(),
            app.p(),
            list1_c.as_ptr(),
            pb_c.as_ptr(),
            b,
            k,
        )
    }));
    assert_eq!(
        (a2["trusted"].as_bool(), a2["others_trusted"].as_u64()),
        (Some(false), Some(1)),
        "B is another publisher: asked again, with the warning data"
    );

    // a second publisher: add B, install B (active, on trial)
    let key_b_c = c(a2["publisher_key"].as_str().unwrap());
    assert_eq!(a2["publisher_key"], hex_lower(&key_b).as_str());
    let (rc, list2) = text(|b, k| unsafe {
        ibuilder_host_trust_add(list1_c.as_ptr(), c("Moi").as_ptr(), key_b_c.as_ptr(), b, k)
    });
    assert_eq!(rc, 0, "{list2}");
    let list2_c = c(&list2);
    let (rc, m) = text(|b, k| unsafe {
        ibuilder_host_install(
            docs.as_ptr(),
            app.p(),
            list2_c.as_ptr(),
            pb_c.as_ptr(),
            Some(fake_sign),
            std::ptr::null_mut(),
            1,
            b,
            k,
        )
    });
    assert_eq!(rc, 0, "{m}");

    // the user removes B: its host stays listed, cannot be activated, and the active one is dropped at the next resolve
    let fp_b = c(&hc_ota::host::fingerprint(&key_b));
    let (rc, list3) =
        text(|b, k| unsafe { ibuilder_host_trust_remove(list2_c.as_ptr(), fp_b.as_ptr(), b, k) });
    assert_eq!(rc, 0, "{list3}");
    assert_eq!(list3, list1, "back to the one-publisher list");
    let list3_c = c(&list3);
    let (rc, m) =
        text(|b, k| unsafe { ibuilder_host_trust_remove(list3_c.as_ptr(), fp_b.as_ptr(), b, k) });
    assert_eq!(
        (rc, m.contains("n'est pas dans la liste")),
        (E_HOST, true),
        "{m}"
    );
    let v = json_of(text(|b, k| unsafe {
        ibuilder_host_state(docs.as_ptr(), app.p(), list3_c.as_ptr(), b, k)
    }));
    let eb = v["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == sha_b.as_str())
        .expect("still listed");
    assert_eq!(
        (eb["publisher_trusted"].as_bool(), eb["usable"].as_bool()),
        (Some(false), Some(false))
    );
    assert!(
        eb["disabled_reason"]
            .as_str()
            .unwrap()
            .contains("de confiance")
    );
    let id_b = c(&sha_b);
    let bundled = c("/App.app/host-prebuilt.dylib");
    let (_, path) = text(|b, k| unsafe {
        ibuilder_host_resolve(
            docs.as_ptr(),
            app.p(),
            list3_c.as_ptr(),
            bundled.as_ptr(),
            b,
            k,
        )
    });
    assert_eq!(
        path, "/App.app/host-prebuilt.dylib",
        "A is still on trial (never confirmed), B is untrusted: the bundled host"
    );
    let v = json_of(text(|b, k| unsafe {
        ibuilder_host_state(docs.as_ptr(), app.p(), list3_c.as_ptr(), b, k)
    }));
    assert_eq!(v["last_rollback"]["kind"], "untrusted");
    // it was the active one: once dropped, it cannot be activated again while its publisher is untrusted
    let (rc, m) = text(|b, k| unsafe {
        ibuilder_host_activate(
            docs.as_ptr(),
            app.p(),
            list3_c.as_ptr(),
            id_b.as_ptr(),
            b,
            k,
        )
    });
    assert_eq!(rc, E_HOST_UNTRUSTED, "{m}");
    // a corrupt or missing list is fail-closed: nobody is trusted, the bundled host always works
    let (rc, m) = text(|b, k| unsafe {
        ibuilder_host_activate(
            docs.as_ptr(),
            app.p(),
            c("{pas du json").as_ptr(),
            c(&sha_a).as_ptr(),
            b,
            k,
        )
    });
    assert_eq!(rc, E_HOST_UNTRUSTED, "{m}");
    let v = json_of(text(|b, k| unsafe {
        ibuilder_host_state(docs.as_ptr(), app.p(), null, b, k)
    }));
    assert_eq!(
        v["active"], "bundled",
        "the bundled host is what is left, and it needs no trust"
    );
    assert!(
        v["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["bundled"] == false)
            .all(|e| e["usable"] == false),
        "nobody trusted: no OTA host is usable"
    );
    let (_, n) = text(|b, k| unsafe { ibuilder_host_trust_list(c("{pas du json").as_ptr(), b, k) });
    assert_eq!(n, r#"{"format":"ibpublishers/1","publishers":[]}"#);
    // trusted again: B can be activated
    let (rc, m) = text(|b, k| unsafe {
        ibuilder_host_activate(
            docs.as_ptr(),
            app.p(),
            list2_c.as_ptr(),
            id_b.as_ptr(),
            b,
            k,
        )
    });
    assert_eq!(rc, 0, "{m}");
    // a bad key or name is refused with the reason
    let (rc, m) = text(|b, k| unsafe {
        ibuilder_host_trust_add(null, c("X").as_ptr(), c("pas une clé").as_ptr(), b, k)
    });
    assert_eq!(
        (rc, m.contains("ni une clé publique")),
        (E_HOST, true),
        "{m}"
    );
    let (rc, m) = text(|b, k| unsafe {
        ibuilder_host_trust_add(null, c("   ").as_ptr(), key.as_ptr(), b, k)
    });
    assert_eq!((rc, m.contains("nom")), (E_HOST, true), "{m}");
    let _ = fs::remove_dir_all(&d);
}
