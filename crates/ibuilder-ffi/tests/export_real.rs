//! The full image of a real DirectArchive game, through `ibuilder_export_full_image`, and an export that embeds it.
//! Needs a Documents folder the Mac CLI built a `.nsp` game into (DirectArchive: `IBUILDER_ROMFS_SOURCE=1`, the `.nsp` under `games/`),
//! its `prod.keys`, and a packaged app to export from; every one named by an environment variable, else the test prints `SKIP` and passes:
//!
//!   IBUILDER_EXPORT_REAL_DOCS=<Documents>  IBUILDER_EXPORT_REAL_KEYS=<prod.keys>  IBUILDER_EXPORT_REAL_APP=<HyperCore.app>
//!   IBUILDER_EXPORT_REAL_PACK=<shader pack dir>   IBUILDER_EXPORT_REAL_OUT=<scratch dir>
//!   cargo test --release -p ibuilder-ffi --test export_real -- --ignored --nocapture
//!
//! The keys are only ever read by the library; nothing here prints them.
use ibuilder_ffi::export::{
    ExportOptions, ibuilder_export_full_image, ibuilder_export_ipa, ibuilder_export_plan,
};
use std::ffi::{CStr, CString, c_char};
use std::path::PathBuf;

fn env(n: &str) -> Option<String> {
    std::env::var(n).ok().filter(|v| !v.is_empty())
}

fn text(buf: &[c_char]) -> String {
    unsafe { CStr::from_ptr(buf.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

unsafe extern "C" {
    fn ibuilder_direct_set_keys(path: *const c_char) -> i32;
}

#[test]
#[ignore = "needs a real build: see the header of this file"]
fn full_image_of_a_real_game_and_the_export_that_embeds_it() {
    let (Some(docs), Some(keys), Some(app), Some(pack), Some(out)) = (
        env("IBUILDER_EXPORT_REAL_DOCS"),
        env("IBUILDER_EXPORT_REAL_KEYS"),
        env("IBUILDER_EXPORT_REAL_APP"),
        env("IBUILDER_EXPORT_REAL_PACK"),
        env("IBUILDER_EXPORT_REAL_OUT"),
    ) else {
        ibuilder_testkit::skip(
            "export_real: IBUILDER_EXPORT_REAL_{DOCS,KEYS,APP,PACK,OUT} are not all set",
        );
        return;
    };
    let c = |s: &str| CString::new(s).unwrap();
    let (kc, dc) = (c(&keys), c(&docs));
    assert_eq!(unsafe { ibuilder_direct_set_keys(kc.as_ptr()) }, 0, "keys");
    let out = PathBuf::from(out);
    std::fs::create_dir_all(&out).unwrap();
    let image = out.join("RomFS.full.img");
    let ic = c(image.to_str().unwrap());
    let mut buf = vec![0 as c_char; 4096];
    let t0 = std::time::Instant::now();
    let rc = unsafe {
        ibuilder_export_full_image(
            dc.as_ptr(),
            ic.as_ptr(),
            None,
            std::ptr::null_mut(),
            None,
            std::ptr::null_mut(),
            buf.as_mut_ptr(),
            4096,
        )
    };
    assert_eq!(rc, 0, "{}", text(&buf));
    eprintln!(
        "full image: {} ({:.1}s)",
        text(&buf),
        t0.elapsed().as_secs_f64()
    );
    let head = std::fs::read(&image).map(|b| b[..8].to_vec()).unwrap();
    assert_eq!(&head, b"DMROMFS1");
    // same length as the descriptor's image: they list the same files at the same offsets
    let desc_len = std::fs::metadata(PathBuf::from(&docs).join("extract/RomFS.img"))
        .unwrap()
        .len();
    assert_eq!(std::fs::metadata(&image).unwrap().len(), desc_len);

    let mut keep: Vec<CString> = vec![];
    let mut p = |s: &str| -> *const c_char {
        keep.push(c(s));
        keep.last().unwrap().as_ptr()
    };
    let exports = out.join("Exports");
    let o = ExportOptions {
        struct_size: std::mem::size_of::<ExportOptions>() as u32,
        app_bundle: p(&app),
        documents_dir: p(&docs),
        out_dir: p(exports.to_str().unwrap()),
        title_id: p("0100DFA027504000"),
        game_name: p("Grizzy and the Lemmings - Crazy Party"),
        shader_pack: p(&pack),
        full_image: p(image.to_str().unwrap()),
        icon_2x: std::ptr::null(),
        icon_3x: std::ptr::null(),
        flags: 0,
        sign: None,
        sign_user: std::ptr::null_mut(),
        log: None,
        log_user: std::ptr::null_mut(),
        progress: None,
        progress_user: std::ptr::null_mut(),
        free_bytes: -1,
        expected_framework_id: std::ptr::null(),
        host_sha: std::ptr::null(),
        host_label: std::ptr::null(),
    };
    let mut big = vec![0 as c_char; 16384];
    assert!(
        unsafe { ibuilder_export_plan(&o, big.as_mut_ptr(), 16384) } > 0,
        "{}",
        text(&big)
    );
    eprintln!("{}", text(&big));
    let t0 = std::time::Instant::now();
    assert_eq!(
        unsafe { ibuilder_export_ipa(&o, big.as_mut_ptr(), 16384) },
        0,
        "{}",
        text(&big)
    );
    eprintln!("{}\nexport: {:.1}s", text(&big), t0.elapsed().as_secs_f64());
}
