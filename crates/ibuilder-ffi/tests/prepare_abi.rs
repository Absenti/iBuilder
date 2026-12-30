//! `ibuilder_prepare_*` through the C ABI: the plan, a run with the app's compile callback, the controls, the refusals. One test function: the run is process-wide (one at a time), like the app's.

use ibuilder_ffi::prepare::*;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

static CALLS: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn compile(
    _user: *mut c_void,
    name: *const c_char,
    text: *const c_void,
    len: u64,
    flags: u32,
    ms: *mut f64,
    err: *mut c_char,
    err_cap: c_int,
) -> c_int {
    CALLS.fetch_add(1, Ordering::SeqCst);
    let name = unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned();
    let body = unsafe { std::slice::from_raw_parts(text as *const u8, len as usize) };
    assert_eq!(flags & 1, 1, "compiled for size");
    if body.starts_with(b"// bad") {
        let m = b"ne compile pas\0";
        unsafe {
            std::ptr::copy_nonoverlapping(m.as_ptr(), err as *mut u8, m.len().min(err_cap as usize))
        };
        return 7;
    }
    if body.starts_with(b"// svc") {
        // the compiler service died on this one (return value 3)
        let m = b"connexion interrompue\0";
        unsafe {
            std::ptr::copy_nonoverlapping(m.as_ptr(), err as *mut u8, m.len().min(err_cap as usize))
        };
        return 3;
    }
    std::thread::sleep(Duration::from_millis(4));
    unsafe { *ms = if name.starts_with("00") { 120.0 } else { 3.0 } };
    0
}

fn c(s: &str) -> CString {
    CString::new(s).unwrap()
}

fn text(f: unsafe extern "C" fn(*mut c_char, c_int) -> c_int) -> serde_json::Value {
    let mut buf = vec![0 as c_char; 16384];
    let n = unsafe { f(buf.as_mut_ptr(), buf.len() as c_int) };
    assert!(n > 0 && (n as usize) < buf.len());
    serde_json::from_str(&unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy()).unwrap()
}

fn pack(root: &Path, n: usize) -> PathBuf {
    let lib = root.join("shaders/0100AAAA00000000/b-ce42b3f44d72");
    std::fs::create_dir_all(&lib).unwrap();
    // a built game has its folder: the core prepares nothing for a game deleted from the library
    std::fs::create_dir_all(root.join("games/0100AAAA00000000")).unwrap();
    for i in 0..n {
        std::fs::write(lib.join(format!("{i:04}_b.metal")), format!("kernel {i}")).unwrap();
        std::fs::write(lib.join(format!("{i:04}_b.json")), "{}").unwrap();
    }
    std::fs::write(lib.join("9999_b.metal"), "// bad").unwrap();
    root.to_path_buf()
}

#[test]
fn the_preparation_through_the_c_abi() {
    let root = std::env::temp_dir().join(format!("ibuilder-prepare-abi-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let docs = pack(&root, 12);
    let (d, sr, tid, chain, stamp) = (
        c(docs.to_str().unwrap()),
        c(docs.join("shaders").to_str().unwrap()),
        c("0100AAAA00000000"),
        c("ce42b3f44d72"),
        c("test stamp"),
    );
    unsafe {
        // no compile function yet: refused with a reason
        assert_eq!(
            ibuilder_prepare_start(
                d.as_ptr(),
                sr.as_ptr(),
                tid.as_ptr(),
                chain.as_ptr(),
                stamp.as_ptr(),
                0,
                0,
                2,
                0,
                1
            ),
            E_PREPARE
        );
        assert_eq!(text(ibuilder_prepare_state)["state"], "idle");
        ibuilder_prepare_set_compiler(Some(compile), std::ptr::null_mut());
        // bad arguments
        assert_eq!(
            ibuilder_prepare_start(
                d.as_ptr(),
                sr.as_ptr(),
                c("nope").as_ptr(),
                chain.as_ptr(),
                stamp.as_ptr(),
                0,
                0,
                2,
                0,
                1
            ),
            -1
        );
        // a game with no pack
        assert_eq!(
            ibuilder_prepare_start(
                d.as_ptr(),
                sr.as_ptr(),
                c("0100BBBB00000000").as_ptr(),
                chain.as_ptr(),
                stamp.as_ptr(),
                0,
                0,
                2,
                0,
                1
            ),
            E_PREPARE
        );
        // the plan: 13 libraries (12 + the bad one), nothing prepared yet
        let mut buf = vec![0 as c_char; 4096];
        let n = ibuilder_prepare_plan(
            d.as_ptr(),
            sr.as_ptr(),
            tid.as_ptr(),
            chain.as_ptr(),
            stamp.as_ptr(),
            1,
            buf.as_mut_ptr(),
            4096,
        );
        assert!(n > 0);
        let p: serde_json::Value =
            serde_json::from_str(&CStr::from_ptr(buf.as_ptr()).to_string_lossy()).unwrap();
        assert_eq!(
            (
                p["total"].as_u64(),
                p["prepared"].as_u64(),
                p["groups"]["rest"].as_u64()
            ),
            (Some(13), Some(0), Some(13)),
            "{p}"
        );
        assert!(p["nothing"].is_null());
        // a run
        assert_eq!(
            ibuilder_prepare_start(
                d.as_ptr(),
                sr.as_ptr(),
                tid.as_ptr(),
                chain.as_ptr(),
                stamp.as_ptr(),
                0,
                0,
                2,
                0,
                1
            ),
            0
        );
        assert_eq!(
            ibuilder_prepare_start(
                d.as_ptr(),
                sr.as_ptr(),
                tid.as_ptr(),
                chain.as_ptr(),
                stamp.as_ptr(),
                0,
                0,
                2,
                0,
                1
            ),
            -2,
            "one run at a time"
        );
        assert_eq!(ibuilder_prepare_clear(), -2, "not while it runs");
        ibuilder_prepare_set_workers(3);
        ibuilder_prepare_set_heat(0, 0);
        let t0 = Instant::now();
        let s = loop {
            let s = text(ibuilder_prepare_state);
            if !matches!(s["state"].as_str(), Some("running") | Some("paused")) {
                break s;
            }
            assert!(t0.elapsed() < Duration::from_secs(30), "{s}");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(s["state"], "done", "{s}");
        assert_eq!(
            (
                s["total"].as_u64(),
                s["done"].as_u64(),
                s["compiled"].as_u64(),
                s["failed"].as_u64()
            ),
            (Some(13), Some(13), Some(12), Some(1)),
            "{s}"
        );
        assert_eq!(s["compiler"], "l'app");
        assert!(
            s["log"]
                .as_array()
                .unwrap()
                .iter()
                .any(|l| l.as_str().unwrap().contains("ne compile pas")),
            "{s}"
        );
        assert_eq!(CALLS.load(Ordering::SeqCst), 13);
        // the plan now counts what was prepared (12 rows with ms >= 0)
        let n = ibuilder_prepare_plan(
            d.as_ptr(),
            sr.as_ptr(),
            tid.as_ptr(),
            chain.as_ptr(),
            stamp.as_ptr(),
            1,
            buf.as_mut_ptr(),
            4096,
        );
        assert!(n > 0);
        let p: serde_json::Value =
            serde_json::from_str(&CStr::from_ptr(buf.as_ptr()).to_string_lossy()).unwrap();
        assert_eq!(p["prepared"], 12, "{p}");
        // another stamp: not trusted
        let p2 = {
            ibuilder_prepare_plan(
                d.as_ptr(),
                sr.as_ptr(),
                tid.as_ptr(),
                chain.as_ptr(),
                c("ios 27").as_ptr(),
                1,
                buf.as_mut_ptr(),
                4096,
            );
            serde_json::from_str::<serde_json::Value>(
                &CStr::from_ptr(buf.as_ptr()).to_string_lossy(),
            )
            .unwrap()
        };
        assert_eq!(p2["prepared"], 0);
        // clear, then reset the rows
        assert_eq!(ibuilder_prepare_clear(), 0);
        assert_eq!(text(ibuilder_prepare_state)["state"], "idle");
        assert_eq!(ibuilder_prepare_reset(d.as_ptr(), tid.as_ptr()), 1);
        assert_eq!(ibuilder_prepare_reset(d.as_ptr(), tid.as_ptr()), 0);
        // a run that is cancelled
        assert_eq!(
            ibuilder_prepare_start(
                d.as_ptr(),
                sr.as_ptr(),
                tid.as_ptr(),
                chain.as_ptr(),
                stamp.as_ptr(),
                0,
                0,
                1,
                1,
                1
            ),
            0
        );
        ibuilder_prepare_pause(1);
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(text(ibuilder_prepare_state)["state"], "paused");
        ibuilder_prepare_cancel();
        let t0 = Instant::now();
        loop {
            let s = text(ibuilder_prepare_state);
            if s["state"] == "cancelled" {
                break;
            }
            assert!(t0.elapsed() < Duration::from_secs(10), "{s}");
            ibuilder_prepare_pause(0);
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(ibuilder_prepare_clear(), 0);
        // the « Début du jeu » scope (flags bit 4): this pack has no played or seen list, so it is refused with a reason, and the plan says there is no start
        ibuilder_prepare_reset(d.as_ptr(), tid.as_ptr());
        assert_eq!(
            ibuilder_prepare_start(
                d.as_ptr(),
                sr.as_ptr(),
                tid.as_ptr(),
                chain.as_ptr(),
                stamp.as_ptr(),
                0,
                0,
                1,
                0,
                1 | 16 | 32
            ),
            E_PREPARE
        );
        let n = ibuilder_prepare_plan(
            d.as_ptr(),
            sr.as_ptr(),
            tid.as_ptr(),
            chain.as_ptr(),
            stamp.as_ptr(),
            1,
            buf.as_mut_ptr(),
            4096,
        );
        assert!(n > 0);
        let p: serde_json::Value =
            serde_json::from_str(&CStr::from_ptr(buf.as_ptr()).to_string_lossy()).unwrap();
        assert_eq!(p["start"]["total"], 0, "{p}");
        assert!(p["start"]["done_cap_mib"].is_null(), "{p}");
        // a seen list: the start run compiles only those libraries, and the plan says « début prêt » without a whole-pack marker
        std::fs::write(
            root.join("shaders/0100AAAA00000000/shader_seen.tsv"),
            "# seen\n0000000000000000\n",
        )
        .unwrap();
        std::fs::write(
            root.join("shaders/0100AAAA00000000/b-ce42b3f44d72/0000000000000000_b.metal"),
            "kernel seen",
        )
        .unwrap();
        let before = CALLS.load(Ordering::SeqCst);
        ibuilder_prepare_set_cooling(1);
        assert_eq!(
            ibuilder_prepare_start(
                d.as_ptr(),
                sr.as_ptr(),
                tid.as_ptr(),
                chain.as_ptr(),
                stamp.as_ptr(),
                0,
                0,
                4,
                0,
                1 | 16 | 32
            ),
            0
        );
        let t0 = Instant::now();
        let s = loop {
            let s = text(ibuilder_prepare_state);
            if !matches!(s["state"].as_str(), Some("running") | Some("paused")) {
                break s;
            }
            assert!(t0.elapsed() < Duration::from_secs(30), "{s}");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(s["state"], "done", "{s}");
        assert_eq!(
            (s["total"].as_u64(), s["done"].as_u64()),
            (Some(1), Some(1)),
            "{s}"
        );
        assert_eq!(CALLS.load(Ordering::SeqCst) - before, 1);
        let n = ibuilder_prepare_plan(
            d.as_ptr(),
            sr.as_ptr(),
            tid.as_ptr(),
            chain.as_ptr(),
            stamp.as_ptr(),
            1,
            buf.as_mut_ptr(),
            4096,
        );
        assert!(n > 0);
        let p: serde_json::Value =
            serde_json::from_str(&CStr::from_ptr(buf.as_ptr()).to_string_lossy()).unwrap();
        assert_eq!(
            (
                p["start"]["total"].as_u64(),
                p["start"]["done_cap_mib"].as_u64()
            ),
            (Some(1), Some(0)),
            "{p}"
        );
        assert!(
            p["done_cap_mib"].is_null(),
            "a start run is not a full preparation: {p}"
        );
        assert_eq!(p["total"], 14, "{p}");
        assert_eq!(ibuilder_prepare_clear(), 0);
        // a library on which the app's compile function says the service died (return value 3): marked failed, counted as a death, the run goes on after its pause and finishes
        std::fs::write(
            root.join("shaders/0100AAAA00000000/b-ce42b3f44d72/7777_b.metal"),
            "// svc",
        )
        .unwrap();
        ibuilder_prepare_reset(d.as_ptr(), tid.as_ptr());
        ibuilder_prepare_set_cooling(0);
        assert_eq!(
            ibuilder_prepare_start(
                d.as_ptr(),
                sr.as_ptr(),
                tid.as_ptr(),
                chain.as_ptr(),
                stamp.as_ptr(),
                0,
                0,
                1,
                0,
                1
            ),
            0
        );
        let t0 = Instant::now();
        let s = loop {
            let s = text(ibuilder_prepare_state);
            if !matches!(s["state"].as_str(), Some("running") | Some("paused")) {
                break s;
            }
            assert!(t0.elapsed() < Duration::from_secs(60), "{s}");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(s["state"], "done", "{s}");
        assert_eq!(s["service_deaths"], 1, "{s}");
        assert_eq!(
            s["failed"], 2,
            "the bad source and the one that killed the service: {s}"
        );
        assert_eq!(
            (s["done"].as_u64(), s["total"].as_u64()),
            (Some(15), Some(15)),
            "{s}"
        );
        assert!(
            s["log"]
                .as_array()
                .unwrap()
                .iter()
                .any(|l| l.as_str().unwrap().contains("est mort sur 7777_b.metal")),
            "{s}"
        );
        assert_eq!(
            s["start_end"], 15,
            "the start set ends where the run does: {s}"
        );
        assert_eq!(
            s["start_begin"], 14,
            "it is the seen library, compiled last: {s}"
        );
        assert_eq!(ibuilder_prepare_clear(), 0);
        ibuilder_prepare_set_compiler(None, std::ptr::null_mut());
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_stamp_comes_from_the_core_and_holds_no_app_build() {
    let (os, fw) = (c("26.1"), c("abc123"));
    let mut buf = vec![0 as c_char; 128];
    let n = unsafe { ibuilder_prepare_stamp(os.as_ptr(), fw.as_ptr(), 1, buf.as_mut_ptr(), 128) };
    let got = unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy();
    assert_eq!(got, "iOS 26.1 fw abc123 opts 1");
    assert_eq!(n as usize, got.len());
    assert!(!got.contains("app"), "no app build in the stamp");
    // the live controls are harmless with no run
    ibuilder_prepare_set_heat_pause(1);
    ibuilder_prepare_set_heat_pause(0);
}

#[test]
fn the_boot_head_through_the_c_abi() {
    let root = std::env::temp_dir().join(format!("ibuilder-boot-head-abi-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let docs = pack(&root, 3);
    let shaders = root.join("shaders/0100AAAA00000000");
    std::fs::write(
        shaders.join("pso_manifest.tsv"),
        "S\t0001_b\t0\nS\tabsent_b\t0\n",
    )
    .unwrap();
    let (d, sr, tid, chain) = (
        c(docs.to_str().unwrap()),
        c(docs.join("shaders").to_str().unwrap()),
        c("0100AAAA00000000"),
        c("ce42b3f44d72"),
    );
    let mut buf = vec![0 as c_char; 8192];
    let n = unsafe {
        ibuilder_prepare_boot_head(
            d.as_ptr(),
            sr.as_ptr(),
            tid.as_ptr(),
            chain.as_ptr(),
            buf.as_mut_ptr(),
            8192,
        )
    };
    assert!(n > 0);
    let v: serde_json::Value =
        serde_json::from_str(&unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy()).unwrap();
    assert!(v["nothing"].is_null(), "{v}");
    assert_eq!(
        (v["lines"].as_u64(), v["missing"].as_u64()),
        (Some(2), Some(1)),
        "{v}"
    );
    let items = v["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{v}");
    assert_eq!(items[0]["n"], "0001_b.metal");
    assert!(items[0]["o"].is_null(), "a loose file: the whole of it");
    assert_eq!(items[0]["s"], "kernel 1".len());
    assert!(
        items[0]["p"]
            .as_str()
            .unwrap()
            .ends_with("b-ce42b3f44d72/0001_b.metal")
    );
    // the size of the JSON, a bad title id, a game with no pack
    let need = unsafe {
        ibuilder_prepare_boot_head(
            d.as_ptr(),
            sr.as_ptr(),
            tid.as_ptr(),
            chain.as_ptr(),
            std::ptr::null_mut(),
            0,
        )
    };
    assert_eq!(need, n);
    assert_eq!(
        unsafe {
            ibuilder_prepare_boot_head(
                d.as_ptr(),
                sr.as_ptr(),
                c("nope").as_ptr(),
                chain.as_ptr(),
                buf.as_mut_ptr(),
                8192,
            )
        },
        -1
    );
    let n = unsafe {
        ibuilder_prepare_boot_head(
            d.as_ptr(),
            sr.as_ptr(),
            c("0100BBBB00000000").as_ptr(),
            chain.as_ptr(),
            buf.as_mut_ptr(),
            8192,
        )
    };
    assert!(n > 0);
    let v: serde_json::Value =
        serde_json::from_str(&unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy()).unwrap();
    assert!(
        v["nothing"].is_string() && v["items"].as_array().unwrap().is_empty(),
        "{v}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// A `DMROMFS1` image that holds one file, `stored` (its entry's flags: `flags`).
fn image(name: &str, stored: &[u8], flags: u8) -> Vec<u8> {
    let mut b = b"DMROMFS1".to_vec();
    let index_at = 32 + stored.len() as u64;
    let index_len = 48 + name.len() as u64;
    for v in [index_at, index_len, 2] {
        b.extend(v.to_le_bytes());
    }
    b.extend(stored);
    // the root: its children are entry 1, one of them
    for v in [1u64, 1, 0] {
        b.extend(v.to_le_bytes());
    }
    b.extend(32u64.to_le_bytes());
    b.extend((stored.len() as u64).to_le_bytes());
    b.extend(0u32.to_le_bytes());
    b.extend((name.len() as u16).to_le_bytes());
    b.extend([1, flags]);
    b.extend(name.as_bytes());
    b
}

/// The sources of a compressed library: the boot head gives where the record is and how long it lies there, `ibuilder_prepare_source` the source Metal is to get.
#[test]
fn a_compressed_library_gives_the_boot_head_its_sources() {
    let root = std::env::temp_dir().join(format!("ibuilder-boot-head-z-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let src = "kernel void main0() { }\n".repeat(20);
    // a record: its header, then an LZ4 block of literals alone (token 15, the rest of the length in bytes of 255)
    let mut rec = b"DMLZ4\0\0\x01".to_vec();
    rec.extend((src.len() as u32).to_le_bytes());
    rec.extend([0; 4]);
    rec.push(0xf0);
    let rest = src.len() - 15;
    rec.extend(std::iter::repeat_n(255u8, rest / 255));
    rec.push((rest % 255) as u8);
    rec.extend(src.as_bytes());
    let pack = root.join("shaders/0100AAAA00000000");
    std::fs::create_dir_all(&pack).unwrap();
    std::fs::create_dir_all(root.join("games/0100AAAA00000000")).unwrap();
    let img = pack.join("b-ce42b3f44d72.img");
    std::fs::write(&img, image("0001_b.metal", &rec, 4)).unwrap();
    std::fs::write(pack.join("pso_manifest.tsv"), "S\t0001_b\t0\n").unwrap();
    let mut buf = vec![0 as c_char; 8192];
    let n = unsafe {
        ibuilder_prepare_boot_head(
            c(root.to_str().unwrap()).as_ptr(),
            c(root.join("shaders").to_str().unwrap()).as_ptr(),
            c("0100AAAA00000000").as_ptr(),
            c("ce42b3f44d72").as_ptr(),
            buf.as_mut_ptr(),
            8192,
        )
    };
    assert!(n > 0);
    let v: serde_json::Value =
        serde_json::from_str(&unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy()).unwrap();
    let it = &v["items"][0];
    assert_eq!(
        (it["o"].as_u64(), it["s"].as_u64(), it["z"].as_u64()),
        (Some(32), Some(src.len() as u64), Some(rec.len() as u64)),
        "{v}"
    );
    let stored = &std::fs::read(&img).unwrap()[32..32 + rec.len()];
    let mut out = vec![0u8; src.len()];
    let ask = |b: &[u8], out: &mut [u8]| unsafe {
        ibuilder_prepare_source(b.as_ptr(), b.len(), out.as_mut_ptr(), out.len())
    };
    assert_eq!(ask(stored, &mut out), src.len() as i64);
    assert_eq!(out, src.as_bytes());
    assert_eq!(
        ask(stored, &mut out[..10]),
        -1,
        "no room: nothing is written past it"
    );
    assert!(
        ask(&stored[..stored.len() - 3], &mut vec![0; src.len()]) < 0,
        "a cut record"
    );
    let _ = std::fs::remove_dir_all(&root);
}
