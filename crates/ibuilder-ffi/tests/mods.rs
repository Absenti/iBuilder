//! The mods door of the game sheet (`ibuilder_mods_*`): import a folder, list it, switch a cheat, say that a rebuild is needed, delete, and the refusals.

use std::ffi::{CStr, CString};
use std::fs;
use std::os::raw::c_char;

use ibuilder_ffi::mods::*;

fn c(s: &str) -> CString {
    CString::new(s).unwrap()
}

fn text(buf: &[c_char]) -> String {
    unsafe { CStr::from_ptr(buf.as_ptr()) }
        .to_str()
        .unwrap()
        .to_string()
}

#[test]
fn mods_through_the_ffi() {
    let root = std::env::temp_dir().join(format!("ibuilder-ffi-mods-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let docs = root.join("Documents");
    let src = root.join("Fun Pack");
    let tid = "0100abcdef012000";
    fs::create_dir_all(src.join("atmosphere/contents/0100ABCDEF012000/cheats")).unwrap();
    fs::create_dir_all(src.join("atmosphere/contents/0100ABCDEF012000/exefs")).unwrap();
    fs::write(
        src.join("atmosphere/contents/0100ABCDEF012000/cheats/0102030405060708.txt"),
        "[Infinite Health]\n04000000 01234560 000003E7\n",
    )
    .unwrap();
    fs::write(
        src.join("atmosphere/contents/0100ABCDEF012000/exefs/fps.pchtxt"),
        "@nsobid-0102030405060708090A0B0C0D0E0F10\n// 60 FPS\n@enabled\n00000200 1F2003D5\n",
    )
    .unwrap();
    let (d, t) = (c(docs.to_str().unwrap()), c(tid));

    let mut report = vec![0 as c_char; 2048];
    let rc = unsafe {
        ibuilder_mods_import(
            d.as_ptr(),
            t.as_ptr(),
            c(src.to_str().unwrap()).as_ptr(),
            report.as_mut_ptr(),
            report.len() as i32,
        )
    };
    assert_eq!(rc, 0, "{}", text(&report));
    assert_eq!(text(&report), "mod\tFun Pack\nkept\t2\n");

    let mut buf = vec![0 as c_char; 4096];
    let need =
        unsafe { ibuilder_mods_list(d.as_ptr(), t.as_ptr(), buf.as_mut_ptr(), buf.len() as i32) };
    let list = text(&buf);
    assert_eq!(need as usize, list.len());
    assert!(list.starts_with("mod\tFun Pack\t1\t0\t1\t1\t"), "{list}");
    assert!(
        list.contains("patch\tFun Pack\t60 FPS\t1\n")
            && list.contains("cheat\tFun Pack\tInfinite Health\t0\n"),
        "{list}"
    );
    // a too small buffer is cut and the needed length returned
    let mut tiny = vec![0 as c_char; 8];
    assert_eq!(
        unsafe { ibuilder_mods_list(d.as_ptr(), t.as_ptr(), tiny.as_mut_ptr(), 8) },
        need
    );

    assert_eq!(
        unsafe { ibuilder_mods_rebuild_needed(d.as_ptr(), t.as_ptr()) },
        1,
        "an enabled code patch that no build applied"
    );
    let (k, m, n) = (c("cheat"), c("Fun Pack"), c("Infinite Health"));
    assert_eq!(
        unsafe {
            ibuilder_mods_set(
                d.as_ptr(),
                t.as_ptr(),
                k.as_ptr(),
                m.as_ptr(),
                n.as_ptr(),
                1,
            )
        },
        0
    );
    unsafe { ibuilder_mods_list(d.as_ptr(), t.as_ptr(), buf.as_mut_ptr(), buf.len() as i32) };
    assert!(text(&buf).contains("cheat\tFun Pack\tInfinite Health\t1\n"));

    // refusals: a NULL argument, a bad title id, a name that leaves the store, a folder with no mod in it
    assert_eq!(
        unsafe { ibuilder_mods_delete(d.as_ptr(), std::ptr::null(), m.as_ptr()) },
        -1
    );
    assert_eq!(
        unsafe { ibuilder_mods_delete(d.as_ptr(), c("123").as_ptr(), m.as_ptr()) },
        -1
    );
    assert_eq!(
        unsafe { ibuilder_mods_delete(d.as_ptr(), t.as_ptr(), c("../x").as_ptr()) },
        -4
    );
    let empty = root.join("Empty");
    fs::create_dir_all(&empty).unwrap();
    let rc = unsafe {
        ibuilder_mods_import(
            d.as_ptr(),
            t.as_ptr(),
            c(empty.to_str().unwrap()).as_ptr(),
            report.as_mut_ptr(),
            report.len() as i32,
        )
    };
    assert_eq!(rc, -4);
    assert!(text(&report).contains("Rien là-dedans n'est un mod pour ce jeu"));

    assert_eq!(
        unsafe { ibuilder_mods_delete(d.as_ptr(), t.as_ptr(), m.as_ptr()) },
        0
    );
    assert_eq!(
        unsafe { ibuilder_mods_list(d.as_ptr(), t.as_ptr(), buf.as_mut_ptr(), buf.len() as i32) },
        0
    );
    let _ = fs::remove_dir_all(&root);
}
