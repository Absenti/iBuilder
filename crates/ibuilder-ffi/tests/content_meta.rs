//! `ibuilder_content_meta` through the C ABI: what a `.nsp` / `.xci` says it is (application, patch, add-on content), for the library's import list.  Synthetic containers sealed
//! with test keys (`hc_vfs::testgen`, never Nintendo's).  One test function: the keys are a process-wide setting (`ibuilder_direct_set_keys`), so "before" and "after" run in order.

use hc_vfs::testgen as g;
use ibuilder_ffi::direct::{ibuilder_content_meta, ibuilder_direct_set_keys};
use ibuilder_ffi::{E_BAD_ARG, E_IO};
use std::ffi::{CString, c_char, c_int};
use std::path::{Path, PathBuf};

const APP: u64 = 0x0100_0000_0000_6000;

fn tmp() -> PathBuf {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let d = std::env::temp_dir().join(format!("ibuilder-ffi-meta-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn call(path: &Path, cap: usize) -> (c_int, String) {
    let p = CString::new(path.to_str().unwrap()).unwrap();
    let mut buf = vec![0 as c_char; cap.max(1)];
    let rc = unsafe {
        ibuilder_content_meta(
            p.as_ptr(),
            if cap == 0 {
                std::ptr::null_mut()
            } else {
                buf.as_mut_ptr()
            },
            cap as c_int,
        )
    };
    let text = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    (rc, if cap == 0 { String::new() } else { text })
}

#[test]
fn the_metas_of_a_container_through_the_c_abi() {
    let d = tmp();
    // an update and a DLC in one file, named without any [0100…] id
    let nsp = g::pfs0(&[
        (
            "cc000000000000000000000000000001.cnmt.nca",
            g::meta_nca(0x81, APP | 0x800, 0x30000, Some(APP), &[]),
        ),
        (
            "cc000000000000000000000000000002.cnmt.nca",
            g::meta_nca(0x82, APP + 0x1002, 0x10000, Some(APP), &[]),
        ),
    ]);
    let file = d.join("Update and DLC.nsp");
    std::fs::write(&file, nsp).unwrap();

    // NULL container
    let mut b = [0 as c_char; 16];
    assert_eq!(
        unsafe { ibuilder_content_meta(std::ptr::null(), b.as_mut_ptr(), 16) },
        E_BAD_ARG
    );

    // no keys loaded yet: a plain failure, with the reason
    let (rc, why) = call(&file, 512);
    assert_eq!(rc, E_IO);
    assert!(why.contains("prod.keys"), "{why}");

    let keys = d.join("prod.keys");
    std::fs::write(&keys, g::keys_text()).unwrap();
    let k = CString::new(keys.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { ibuilder_direct_set_keys(k.as_ptr()) }, 0);

    let want = format!(
        "{:016X}\tpatch\t{}\t{APP:016X}\tmeta\n{:016X}\taddon\t{}\t{APP:016X}\tmeta\n",
        APP | 0x800,
        0x30000,
        APP + 0x1002,
        0x10000
    );
    let (rc, text) = call(&file, 1024);
    assert_eq!(rc as usize, want.len());
    assert_eq!(text, want);
    // length only, then a buffer too small: the length the whole text needs, the text cut
    assert_eq!(call(&file, 0).0 as usize, want.len());
    let (rc, cut) = call(&file, 10);
    assert_eq!(rc as usize, want.len());
    assert_eq!(cut, want[..9]);

    // a collection of two applications (B's metas first in the file): the application stage 1 builds by default (A, the larger) is listed first, so the app's
    // `PackageMetaLogic.primary` names the game the build gives; the other lines keep the container's order
    let (a_id, b_id) = (0x0100_0000_000A_0000u64, 0x0100_0000_000B_0000u64);
    let a = g::title_set(a_id, "a0", "Game A", 300_000, 0x50000, false);
    let b = g::title_set(b_id, "b0", "Game B", 1_000, 0x30000, false);
    let mut entries = b.entries();
    entries.extend(a.entries());
    let coll = d.join("Collection.nsp");
    std::fs::write(&coll, g::pfs0_owned(&entries)).unwrap();
    let (rc, text) = call(&coll, 4096);
    assert!(rc > 0, "{text}");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 4, "{text}");
    assert!(
        lines[0].starts_with(&format!("{a_id:016X}\tapplication\t")),
        "{text}"
    );
    assert!(
        lines[1].starts_with(&format!("{b_id:016X}\tapplication\t")),
        "{text}"
    );
    assert!(
        lines[2].starts_with(&format!("{:016X}\tpatch\t", b_id | 0x800)),
        "{text}"
    );
    assert!(
        lines[3].starts_with(&format!("{:016X}\tpatch\t", a_id | 0x800)),
        "{text}"
    );

    // not a container
    let junk = d.join("junk.nsp");
    std::fs::write(&junk, vec![0u8; 4096]).unwrap();
    assert_eq!(call(&junk, 512).0, E_IO);

    std::fs::remove_dir_all(&d).unwrap();
}
