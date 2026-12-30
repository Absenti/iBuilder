//! G-1.14 (b): the DirectArchive mounts the host opened through seam 1 (`romfs_open`) are closed by nothing once the host is torn down by an in-process quit (or its boot is
//! over): their decoder threads, block cache and `.nsp` / `.xci` descriptors stayed until the app was closed. `direct::clear_mounts` forgets them all (the quit and the chain
//! call it); a handle the host kept then reads nothing. Own test binary: it sets `IBUILDER_DOCS_ROOT` and the process-wide mount table.
use std::ffi::{CString, c_void};

use ibuilder_ffi::direct::{HYPER_E_BAD_ARG, HyperFsOps, clear_mounts};

fn ops() -> &'static HyperFsOps {
    // SAFETY: ibuilder_hyper_fs_ops returns a pointer to a static HyperFsOps.
    unsafe { &*(ibuilder_ffi::direct::ibuilder_hyper_fs_ops() as *const HyperFsOps) }
}

#[test]
fn the_mounts_a_spent_host_left_open_are_closed() {
    use hc_vfs::testgen as g;
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("ffi-clear-mounts-{}-{n}", std::process::id()));
    std::fs::create_dir_all(root.join("games")).unwrap();
    let (files, empty) = g::sample_files();
    let image = g::romfs(&files, &empty);
    std::fs::write(
        root.join("games/game.nsp"),
        g::pfs0(&[(
            "prog.nca",
            g::compressed_program_nca(g::exefs(b"MAIN"), &image, 0x1000),
        )]),
    )
    .unwrap();
    std::fs::write(root.join("prod.keys"), g::keys_text()).unwrap();
    // SAFETY: the one test of this binary; set before any thread reads it.
    unsafe { std::env::set_var("IBUILDER_DOCS_ROOT", &root) };
    let c = |s: &str| CString::new(s).unwrap();
    let keys = c(&root.join("prod.keys").to_string_lossy());
    // SAFETY: NUL-terminated path.
    assert_eq!(
        unsafe { ibuilder_ffi::direct::ibuilder_direct_set_keys(keys.as_ptr()) },
        0
    );
    let mut msg = vec![0 as std::ffi::c_char; 1024];
    // SAFETY: NUL-terminated strings, `msg` valid for 1024 bytes.
    let rc = unsafe {
        ibuilder_ffi::direct::ibuilder_direct_write(
            c("games/game.nsp").as_ptr(),
            std::ptr::null(),
            c("extract/RomFS.img").as_ptr(),
            msg.as_mut_ptr(),
            1024,
        )
    };
    assert_eq!(rc, 0);

    let o = ops();
    let (open, read) = (o.romfs_open.unwrap(), o.romfs_read_safe_bounce.unwrap());
    let mut size = 0u64;
    // SAFETY: the seam's contract: NUL-terminated sidecar path, a writable size.
    let (h1, h2) = unsafe {
        (
            open(
                std::ptr::null(),
                c("extract/RomFS.img.src").as_ptr(),
                &mut size,
            ),
            open(
                std::ptr::null(),
                c("extract/RomFS.img.src").as_ptr(),
                &mut size,
            ),
        )
    };
    assert!(h1 >= 1 && h2 >= 1 && h1 != h2, "{h1} {h2}");
    let mut buf = vec![0u8; 4];
    // SAFETY: `buf` is writable for 4 bytes.
    assert_eq!(
        unsafe { read(h1, 32, buf.as_mut_ptr() as *mut c_void, 4) },
        4
    );

    // the host is gone and closes nothing: the quit forgets both mounts
    assert_eq!(clear_mounts(), 2);
    // SAFETY: as above.
    assert_eq!(
        unsafe { read(h1, 32, buf.as_mut_ptr() as *mut c_void, 4) },
        HYPER_E_BAD_ARG as isize,
        "a handle of a cleared mount reads nothing"
    );
    assert_eq!(clear_mounts(), 0, "nothing left open");

    // a chain that is over holds the container open no more either: deleted, it frees its space at once
    let img_path = root.join("extract/RomFS.img");
    let keys_loaded = std::sync::Arc::new(hc_keys::Keys::parse(&g::keys_text()).unwrap());
    let registered =
        ibuilder_nup::image_data::register_in(&root, &img_path, &|| Ok(keys_loaded.clone()))
            .unwrap();
    assert!(
        registered.is_some(),
        "RomFS.img should register its DirectArchive reader"
    );
    let docs_c = c(&root.to_string_lossy());
    let bundle_c = c(&root.to_string_lossy());
    let opts = ibuilder_ffi::IbuilderOptions {
        struct_size: std::mem::size_of::<ibuilder_ffi::IbuilderOptions>() as u32,
        documents_dir: docs_c.as_ptr(),
        bundle_dir: bundle_c.as_ptr(),
        log: None,
        log_user: std::ptr::null_mut(),
        progress: None,
        progress_user: std::ptr::null_mut(),
        sign: None,
        sign_user: std::ptr::null_mut(),
        xlate: None,
        spirv_cross: None,
        live_notify: None,
        live_notify_user: std::ptr::null_mut(),
        flags: 0,
        sign_adhoc: None,
        glslang: None,
        fetch: None,
        fetch_user: std::ptr::null_mut(),
    };
    let mut create_err = 0;
    // SAFETY: opts points to valid NUL-terminated paths for the duration of ibuilder_create.
    let handle = unsafe { ibuilder_ffi::ibuilder_create(&opts, &mut create_err) };
    assert!(
        !handle.is_null() && create_err == 0,
        "ibuilder_create failed: {create_err}"
    );
    // SAFETY: handle is live; NULL config_path uses the default Documents/gameapp.config (missing -> chain returns cleanly).
    let _rc = unsafe { ibuilder_ffi::ibuilder_run_chain(handle, std::ptr::null()) };
    // SAFETY: handle is destroyed once.
    unsafe { ibuilder_ffi::ibuilder_destroy(handle) };
    assert_eq!(
        ibuilder_nup::image_data::clear_image_data(),
        0,
        "ibuilder_run_chain must release all DirectArchive chain readers before returning"
    );
    std::fs::remove_dir_all(&root).ok();
}
