//! Seam 1 of `contracts/hyper_abi.h` (`hyper_fs_ops_t`) is declared three times: in the contract,
//! in the host's copy that `engine-patches/0550-romfs-source-nca.patch` adds
//! (`dm/host/hyper_fs_seam.h`), and as `ibuilder_ffi::direct::HyperFsOps`.  This test fails when
//! the three drift apart, then drives the table the way the patched host does, on a synthetic
//! `.nsp` (an LZ4-stored RomFS) and through the C entry points.
use std::ffi::{CString, c_char, c_int, c_void};
use std::path::Path;

use ibuilder_ffi::direct::{HYPER_FS_OPS_FIELDS, HyperFsOps};

const CONTRACT: &str = include_str!("../../../contracts/hyper_abi.h");
const PATCH: &str = include_str!("../../../engine-patches/0550-romfs-source-nca.patch");

/// `typedef struct { ... } hyper_fs_ops_t;` of `text`, whitespace-normalised, comments dropped.
fn typedef(text: &str) -> String {
    let end = text.find("} hyper_fs_ops_t;").expect("hyper_fs_ops_t");
    let start = text[..end]
        .rfind("typedef struct {")
        .expect("typedef struct");
    text[start..end + "} hyper_fs_ops_t;".len()]
        .lines()
        .map(|l| l.split("/*").next().unwrap_or("").trim())
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// `HYPER_OK` .. `HYPER_E_PANIC` as `(name, value)`.
fn codes(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            (w.next() == Some("#define")).then_some(())?;
            let name = w.next()?;
            (name == "HYPER_OK" || name.starts_with("HYPER_E_"))
                .then(|| (name.to_string(), w.next().unwrap_or("").to_string()))
        })
        .collect()
}

/// The new file the patch adds, as its lines (the `+` dropped).
fn patched_seam_header() -> String {
    let at = PATCH
        .find("+++ b/dm/host/hyper_fs_seam.h")
        .expect("0550 adds dm/host/hyper_fs_seam.h");
    PATCH[at..]
        .lines()
        .skip(2) // the +++ line and the @@ hunk header
        .take_while(|l| !l.starts_with("--- "))
        .filter_map(|l| l.strip_prefix('+'))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_contract_the_host_copy_and_the_rust_struct_agree() {
    let host = patched_seam_header();
    assert_eq!(
        typedef(CONTRACT),
        typedef(&host),
        "hyper_fs_ops_t differs between contracts/hyper_abi.h and 0550's dm/host/hyper_fs_seam.h"
    );
    assert_eq!(
        codes(CONTRACT),
        codes(&host),
        "the HYPER_* result codes differ"
    );
    let fields: Vec<String> = typedef(CONTRACT)
        .split(";")
        .filter_map(|f| {
            f.split("(*")
                .nth(1)
                .and_then(|r| r.split(')').next())
                .map(str::to_string)
        })
        .collect();
    assert_eq!(
        fields, HYPER_FS_OPS_FIELDS,
        "the Rust HyperFsOps fields are not the header's, in order"
    );
    assert_eq!(
        std::mem::size_of::<HyperFsOps>(),
        HYPER_FS_OPS_FIELDS.len() * std::mem::size_of::<usize>()
    );
    // the Rust constants are the header's
    let c = codes(CONTRACT);
    for (name, v) in [
        ("HYPER_OK", ibuilder_ffi::direct::HYPER_OK),
        ("HYPER_E_BAD_ARG", ibuilder_ffi::direct::HYPER_E_BAD_ARG),
        ("HYPER_E_IO", ibuilder_ffi::direct::HYPER_E_IO),
        (
            "HYPER_E_UNSUPPORTED",
            ibuilder_ffi::direct::HYPER_E_UNSUPPORTED,
        ),
        ("HYPER_E_PANIC", ibuilder_ffi::direct::HYPER_E_PANIC),
    ] {
        let want = c
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, x)| x.trim_matches(|ch| ch == '(' || ch == ')').to_string());
        assert_eq!(want, Some(v.to_string()), "{name}");
    }
}

fn ops() -> &'static HyperFsOps {
    // SAFETY: ibuilder_hyper_fs_ops returns a pointer to a static HyperFsOps.
    unsafe { &*(ibuilder_ffi::direct::ibuilder_hyper_fs_ops() as *const HyperFsOps) }
}

/// The patched host's sequence, on a synthetic container: write the descriptor through the C ABI,
/// open the sidecar, read every file of the RomFS through the bounce, close; and the refusals.
#[test]
fn the_seam_serves_a_synthetic_nsp_like_its_extraction() {
    use hc_vfs::testgen as g;
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("ffi-seam-{}-{n}", std::process::id()));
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
    // SAFETY: the one test of this binary that touches the environment; set before any thread reads it.
    unsafe { std::env::set_var("IBUILDER_DOCS_ROOT", &root) };
    let c = |s: &str| CString::new(s).unwrap();
    let o = ops();
    let (open, read, close) = (
        o.romfs_open.unwrap(),
        o.romfs_read_safe_bounce.unwrap(),
        o.romfs_close.unwrap(),
    );

    // no keys yet: the writer and the seam both refuse, by name
    let mut msg = vec![0 as c_char; 1024];
    let rc = unsafe {
        ibuilder_ffi::direct::ibuilder_direct_write(
            c("games/game.nsp").as_ptr(),
            std::ptr::null(),
            c("extract/RomFS.img").as_ptr(),
            msg.as_mut_ptr(),
            1024,
        )
    };
    assert_eq!(rc, ibuilder_ffi::E_IO);
    let text = unsafe { std::ffi::CStr::from_ptr(msg.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    assert!(text.contains("prod.keys"), "{text}");

    assert_eq!(
        unsafe {
            ibuilder_ffi::direct::ibuilder_direct_set_keys(
                c(&root.join("prod.keys").to_string_lossy()).as_ptr(),
            )
        },
        0
    );
    let rc = unsafe {
        ibuilder_ffi::direct::ibuilder_direct_write(
            c("games/game.nsp").as_ptr(),
            std::ptr::null(),
            c("extract/RomFS.img").as_ptr(),
            msg.as_mut_ptr(),
            1024,
        )
    };
    let text = unsafe { std::ffi::CStr::from_ptr(msg.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    assert_eq!(rc, 0, "{text}");
    assert!(text.contains("8 files"), "{text}");

    // the host's open: relative sidecar path, the mapped end, a handle
    let mut size = 0u64;
    let h: c_int = unsafe {
        open(
            std::ptr::null(),
            c("extract/RomFS.img.src").as_ptr(),
            &mut size,
        )
    };
    assert!(h >= 1, "{h}");
    assert_eq!(size, 32 + image.len() as u64);
    // a wrong title is refused; the right one accepted
    assert_eq!(
        unsafe {
            open(
                c("0100000000000002").as_ptr(),
                c("extract/RomFS.img.src").as_ptr(),
                &mut size,
            )
        },
        ibuilder_ffi::direct::HYPER_E_BAD_ARG
    );
    let h2 = unsafe {
        open(
            c("0100000000000001").as_ptr(),
            c("extract/RomFS.img.src").as_ptr(),
            &mut size,
        )
    };
    assert!(h2 >= 1 && h2 != h);
    unsafe { close(h2) };

    // every file, at its image offset (32 + its logical offset), in reads larger than the bounce
    let oracle = hc_vfs::romfs::RomFs::parse(&image).unwrap();
    for e in &oracle.entries {
        let mut got = vec![0u8; e.size as usize];
        let r = unsafe { read(h, 32 + e.offset, got.as_mut_ptr() as *mut c_void, got.len()) };
        assert_eq!(r, e.size as isize, "{}", e.path);
        assert!(
            got[..] == image[e.offset as usize..(e.offset + e.size) as usize],
            "{}",
            e.path
        );
    }
    // a read across the end of the mapped range is short, not an error; one outside it is an error
    let mut tail = vec![0u8; 100];
    let r = unsafe { read(h, size - 10, tail.as_mut_ptr() as *mut c_void, 100) };
    assert_eq!(r, 10);
    assert_eq!(
        unsafe { read(h, 0, tail.as_mut_ptr() as *mut c_void, 4) },
        ibuilder_ffi::direct::HYPER_E_IO as isize
    );
    unsafe { close(h) };
    assert_eq!(
        unsafe { read(h, 32, tail.as_mut_ptr() as *mut c_void, 4) },
        ibuilder_ffi::direct::HYPER_E_BAD_ARG as isize,
        "a closed handle"
    );
    // a sidecar that is not there
    assert_eq!(
        unsafe { open(std::ptr::null(), c("extract/none.src").as_ptr(), &mut size) },
        ibuilder_ffi::direct::HYPER_E_IO
    );
    let mut out: *mut c_void = std::ptr::dangling_mut::<c_void>();
    assert!(!unsafe { (o.ro_load_aot_nro_dylib.unwrap())([0u8; 32].as_ptr(), &mut out) });
    assert!(out.is_null());
    assert!(Path::new(&root.join("extract/RomFS.img")).exists());
    std::fs::remove_dir_all(&root).ok();
}
