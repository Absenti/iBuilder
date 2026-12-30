//! DirectArchive for `.nsp` / `.xci`: seam 1 of `contracts/hyper_abi.h` (`hyper_fs_ops_t`), bound
//! over `ibuilder_nup::romfs_nca::Mount` (which decodes through `hc_vfs::direct`).
//!
//! The patched host (`engine-patches/0550-romfs-source-nca.patch`) mounts a DMROMFS2 image whose
//! sidecar is `DMSRC002` by calling `romfs_open(NULL, "<image>.src", &size)`, then serves every
//! guest read of it with `romfs_read_safe_bounce(handle, image offset, guest buffer, len)`.
//!
//! * the keys (`ibuilder_direct_set_keys`) stay in this process's Rust heap: never logged, never
//!   written to a sidecar, never handed to the engine;
//! * a guest buffer is never given to a system call: every read is decoded into a 64 KiB bounce
//!   buffer of the reading thread, then copied (a page the graphics layer protects again meanwhile
//!   faults into the host's write tracker, which claims it);
//! * a failure is a negative `HYPER_E_*` code, with its reason on stderr under `[DirectArchive]`;
//!   nothing panics across the boundary.
use crate::{E_BAD_ARG, E_IO, E_PANIC, fill, guard, set_error};
use hc_keys::Keys;
use ibuilder_nup::romfs_nca::{self, DescriptorOptions, Mount};
use ibuilder_nup::romfs_nup::{self, NupFiles};
use std::cell::RefCell;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// `contracts/hyper_abi.h`'s result codes (seam 1 answers with these, not `IBUILDER_E_*`).
pub const HYPER_OK: c_int = 0;
pub const HYPER_E_BAD_ARG: c_int = -1;
pub const HYPER_E_IO: c_int = -3;
pub const HYPER_E_UNSUPPORTED: c_int = -4;
pub const HYPER_E_PANIC: c_int = -99;

/// `hyper_fs_ops_t`, field for field (`tests/hyper_fs_seam.rs` checks the order against the header).
#[repr(C)]
pub struct HyperFsOps {
    pub romfs_open: Option<unsafe extern "C" fn(*const c_char, *const c_char, *mut u64) -> c_int>,
    pub romfs_read_safe_bounce:
        Option<unsafe extern "C" fn(c_int, u64, *mut c_void, usize) -> isize>,
    pub ro_load_aot_nro_dylib: Option<unsafe extern "C" fn(*const u8, *mut *mut c_void) -> bool>,
    pub romfs_close: Option<unsafe extern "C" fn(c_int)>,
}

/// The field names of [`HyperFsOps`], in order, for the parity test with the header.
pub const HYPER_FS_OPS_FIELDS: [&str; 4] = [
    "romfs_open",
    "romfs_read_safe_bounce",
    "ro_load_aot_nro_dylib",
    "romfs_close",
];

static OPS: HyperFsOps = HyperFsOps {
    romfs_open: Some(romfs_open),
    romfs_read_safe_bounce: Some(romfs_read_safe_bounce),
    ro_load_aot_nro_dylib: Some(ro_load_aot_nro_dylib),
    romfs_close: Some(romfs_close),
};

/// What a handle reads: the RomFS of an NCA (its cache at most that many blocks), or the files of a `.nup` that stores some compressed
#[derive(Clone)]
enum MountEntry {
    Nca(Arc<Mount>, usize),
    Nup(Arc<NupFiles>),
}

impl MountEntry {
    fn read_image_at(&self, off: u64, buf: &mut [u8]) -> ibuilder_nup::Result<usize> {
        match self {
            MountEntry::Nca(m, _) => m.read_image_at(off, buf),
            MountEntry::Nup(m) => m.read_image_at(off, buf),
        }
    }
}

static KEYS: Mutex<Option<Arc<Keys>>> = Mutex::new(None);
/// Open mounts; a handle is its slot + 1 (0 and negatives are never handles).
static MOUNTS: Mutex<Vec<Option<MountEntry>>> = Mutex::new(Vec::new());
const BOUNCE: usize = 64 << 10;

thread_local! {
    static BOUNCE_BUF: RefCell<Vec<u8>> = RefCell::new(vec![0u8; BOUNCE]);
}

fn say(line: &str) {
    eprintln!("[DirectArchive] {line}");
}

pub(crate) fn keys() -> Option<Arc<Keys>> {
    KEYS.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

fn mount(handle: c_int) -> Option<MountEntry> {
    let k = usize::try_from(handle).ok()?.checked_sub(1)?;
    MOUNTS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(k)
        .and_then(Clone::clone)
}

/// # Safety
/// `p` is NULL or NUL-terminated.
unsafe fn text(p: *const c_char) -> Option<String> {
    if p.is_null() {
        return None;
    }
    // SAFETY: NUL-terminated by the caller's contract.
    Some(unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
}

/// `hyper_fs_ops_t.romfs_open`: `rel_path` is a `DMSRC002` sidecar, relative to the Documents root
/// or absolute (the host passes `"<image>.src"` as it found it); `title_id`, when not NULL, is the
/// 16-hex title the caller expects.  Returns a handle >= 1 and the end of the mapped image in
/// `*out_size`, or a negative `HYPER_E_*`.
unsafe extern "C" fn romfs_open(
    title_id: *const c_char,
    rel_path: *const c_char,
    out_size: *mut u64,
) -> c_int {
    guard(HYPER_E_PANIC, || {
        // SAFETY: the seam's contract (NUL-terminated or NULL).
        let (Some(path), title) = (unsafe { text(rel_path) }, unsafe { text(title_id) }) else {
            say("romfs_open: NULL path");
            return HYPER_E_BAD_ARG;
        };
        let root = match ibuilder_nup::romfs_src::documents_root() {
            Ok(r) => r,
            Err(e) => {
                say(&format!("romfs_open {path}: {e}"));
                return HYPER_E_IO;
            }
        };
        let sidecar = if Path::new(&path).is_absolute() {
            PathBuf::from(&path)
        } else {
            root.join(&path)
        };
        if romfs_nup::is_sidecar(&sidecar) {
            // a .nup: no key, and no title in its description
            return match NupFiles::open(&root, &sidecar) {
                Ok(m) => {
                    let end = m.image_end();
                    say(&format!(
                        "mounted {} ({} files of {}, some of them compressed)",
                        sidecar.display(),
                        m.files(),
                        m.container().display()
                    ));
                    // SAFETY: writable or NULL by the seam's contract.
                    unsafe { keep(MountEntry::Nup(Arc::new(m)), end, out_size) }
                }
                Err(e) => {
                    say(&format!("romfs_open: {e}"));
                    HYPER_E_IO
                }
            };
        }
        let Some(keys) = keys() else {
            say(&format!(
                "romfs_open {path}: no prod.keys loaded (ibuilder_direct_set_keys): an NCA RomFS cannot be read"
            ));
            return HYPER_E_UNSUPPORTED;
        };
        // an add-on content (DLC) is small and mounted several times (the game asks its cache size, mounts it, unmounts it): two decoding threads, a small cache
        let cfg = match romfs_nca::read_sidecar(&sidecar) {
            Ok(sc) if sc.flags & romfs_nca::FLAG_AOC != 0 => hc_vfs::direct::Config {
                workers: 2,
                cache_blocks: 16,
                ..hc_vfs::direct::Config::default()
            },
            _ => hc_vfs::direct::Config::default(),
        };
        let max_cache_blocks = cfg.cache_blocks;
        let m = match Mount::open(&root, &sidecar, keys, cfg) {
            Ok(m) => m,
            Err(e) => {
                say(&format!("romfs_open: {e}"));
                return HYPER_E_IO;
            }
        };
        if let Some(t) = title.filter(|t| !t.is_empty())
            && u64::from_str_radix(&t, 16).ok() != Some(m.sidecar().title_id)
        {
            say(&format!(
                "romfs_open {path}: title {t} asked, the descriptor is {:016X}",
                m.sidecar().title_id
            ));
            return HYPER_E_BAD_ARG;
        }
        let end = m.image_end();
        say(&format!(
            "mounted {} ({}, {} decoding threads)",
            sidecar.display(),
            m.romfs().identity(),
            m.romfs().workers()
        ));
        // SAFETY: writable or NULL by the seam's contract.
        unsafe {
            keep(
                MountEntry::Nca(Arc::new(m), max_cache_blocks),
                end,
                out_size,
            )
        }
    })
}

/// Files `entry` among the open mounts: its handle, and `end` in `*out_size`.
///
/// # Safety
/// `out_size` is NULL or writable.
unsafe fn keep(entry: MountEntry, end: u64, out_size: *mut u64) -> c_int {
    let mut mounts = MOUNTS.lock().unwrap_or_else(|p| p.into_inner());
    let slot = match mounts.iter().position(Option::is_none) {
        Some(k) => {
            mounts[k] = Some(entry);
            k
        }
        None => {
            mounts.push(Some(entry));
            mounts.len() - 1
        }
    };
    if !out_size.is_null() {
        // SAFETY: the contract above.
        unsafe { *out_size = end };
    }
    (slot + 1) as c_int
}

/// `hyper_fs_ops_t.romfs_read_safe_bounce`: `len` bytes at image offset `offset` into `guest_buf`.
/// Returns the bytes copied, or a negative `HYPER_E_*`. Fewer only at the end of the mapped image or, in a `.nup` read in place, at the end of the file
/// `offset` is in: nothing there belongs to no file, so the caller asks for the next one by its own offset.
unsafe extern "C" fn romfs_read_safe_bounce(
    handle: c_int,
    offset: u64,
    guest_buf: *mut c_void,
    len: usize,
) -> isize {
    guard(HYPER_E_PANIC as isize, || {
        if guest_buf.is_null() && len > 0 {
            return HYPER_E_BAD_ARG as isize;
        }
        let Some(m) = mount(handle) else {
            return HYPER_E_BAD_ARG as isize;
        };
        static READ_TICKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if let MountEntry::Nca(m, max_cache_blocks) = &m
            && (READ_TICKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) & 0xFF) == 0
        {
            let avail = ibuilder_pipeline::sys::mem::available_bytes();
            if avail > 0 {
                let romfs = m.romfs();
                let cap =
                    hc_vfs::direct::adaptive_cache_blocks(avail, romfs.block_bytes() as usize)
                        .min(*max_cache_blocks);
                romfs.set_cache_cap(cap);
            }
        }
        BOUNCE_BUF.with(|b| {
            let mut bounce = b.borrow_mut();
            let mut done = 0usize;
            while done < len {
                let n = (len - done).min(BOUNCE);
                let Some(pos) = offset.checked_add(done as u64) else {
                    say("read offset overflow");
                    return HYPER_E_BAD_ARG as isize;
                };
                let got = match m.read_image_at(pos, &mut bounce[..n]) {
                    Ok(g) => g,
                    Err(e) => {
                        say(&format!("read 0x{pos:x}+0x{n:x}: {e}"));
                        return HYPER_E_IO as isize;
                    }
                };
                // SAFETY: `guest_buf` is valid for `len` bytes (the seam's contract) and `got <= n`
                // bytes land at `done..done + got`; the source is this thread's own buffer.
                // Guest memory stays a raw pointer and no lock of the mount is held here: the copy may
                // fault on a page the graphics layer protected again, and the store runs again
                // (contracts/tests/t_direct_wp.c).
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        bounce.as_ptr(),
                        (guest_buf as *mut u8).add(done),
                        got,
                    )
                };
                done += got;
                if got < n {
                    break;
                }
            }
            done as isize
        })
    })
}

/// `hyper_fs_ops_t.ro_load_aot_nro_dylib`: resolves `<bundle>/Frameworks/nro_<sha256>.dylib`
/// (the signed bundle only, never Documents) and `dlopen`s it if present.
unsafe extern "C" fn ro_load_aot_nro_dylib(sha256: *const u8, out: *mut *mut c_void) -> bool {
    guard(false, || {
        if !out.is_null() {
            // SAFETY: writable by the seam's contract.
            unsafe { *out = std::ptr::null_mut() };
        }
        if sha256.is_null() {
            return false;
        }
        let mut digest = [0u8; 32];
        // SAFETY: `sha256` points to 32 readable bytes by contract.
        unsafe { std::ptr::copy_nonoverlapping(sha256, digest.as_mut_ptr(), 32) };
        match crate::nro_aot::load(&digest) {
            Some(handle) => {
                if !out.is_null() {
                    // SAFETY: writable by the seam's contract.
                    unsafe { *out = handle };
                }
                true
            }
            None => false,
        }
    })
}

/// Registers the bundle directory used by `ro_load_aot_nro_dylib`. `documents_dir` is still
/// required (ABI) but no longer searched: Documents is writable through the Files app, so a dylib
/// there would be code injection; only `<bundle_dir>/Frameworks` (signed) is.
///
/// # Safety
/// `documents_dir` and `bundle_dir` must be NUL-terminated or NULL.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_direct_set_nro_dirs(
    documents_dir: *const c_char,
    bundle_dir: *const c_char,
) -> c_int {
    guard(HYPER_E_PANIC, || {
        // SAFETY: NUL-terminated or NULL by contract.
        let (Some(_docs), bundle) = (unsafe { text(documents_dir) }, unsafe { text(bundle_dir) })
        else {
            return HYPER_E_BAD_ARG;
        };
        crate::nro_aot::set_bundle_dir(bundle.as_deref().map(Path::new));
        HYPER_OK
    })
}

/// `hyper_fs_ops_t.romfs_close`: forgets the handle; the mount's threads stop once the last read
/// that holds it returns.
unsafe extern "C" fn romfs_close(handle: c_int) {
    guard((), || {
        let Some(k) = usize::try_from(handle).ok().and_then(|h| h.checked_sub(1)) else {
            return;
        };
        let gone = MOUNTS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get_mut(k)
            .and_then(Option::take);
        drop(gone);
    })
}

/// The add-on contents (DLC) a `.nsp` / `.xci` / `.nsz` holds (contract: `ibuilder.h`): `title_id TAB application TAB version TAB romfs_bytes TAB status LF`
/// each. Headers, metas and the first block of each RomFS are read, never the data.
///
/// # Safety
/// `container` NUL-terminated or NULL; `buf` NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_dlc_inspect(
    container: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: the contract above.
        let Some(c) = (unsafe { text(container) }) else {
            set_error("ibuilder_dlc_inspect: NULL container");
            return E_BAD_ARG;
        };
        let fail = |m: String| {
            set_error(format!("ibuilder_dlc_inspect: {m}"));
            // SAFETY: the caller's buffer contract.
            unsafe { fill(buf, cap, &m) };
            E_IO
        };
        let Some(keys) = keys() else {
            return fail("no prod.keys loaded (ibuilder_direct_set_keys)".into());
        };
        match ibuilder_nup::dlc::inspect(Path::new(&c), &keys, None) {
            Ok(found) => {
                let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
                let mut out = String::new();
                for a in &found.add_ons {
                    let version = a
                        .version
                        .map(|v| format!("{}.{}.{}", v >> 16, (v >> 8) & 0xFF, v & 0xFF))
                        .unwrap_or_else(|| "-".into());
                    let status = match &a.romfs_error {
                        None => "ok".to_string(),
                        Some(e) if a.rights_id && !a.ticket => {
                            format!("no ticket for its rights id in this file ({})", clean(e))
                        }
                        Some(e) => clean(e),
                    };
                    out.push_str(&format!(
                        "{:016X}\t{:016X}\t{version}\t{}\t{status}\n",
                        a.title_id,
                        a.application,
                        a.romfs.unwrap_or(0)
                    ));
                }
                // SAFETY: the caller's buffer contract.
                unsafe { fill(buf, cap, &out) }
            }
            Err(e) => fail(e.to_string()),
        }
    })
}

/// The text of [`ibuilder_content_meta`]: one line per content meta, `title_id TAB kind TAB version TAB application TAB source LF`.
pub fn content_meta_lines(metas: &[hc_vfs::extract::ContentMeta]) -> String {
    use hc_vfs::extract::MetaKind;
    let mut out = String::new();
    for m in metas {
        let kind = match m.kind {
            MetaKind::Application => "application".to_string(),
            MetaKind::Patch => "patch".to_string(),
            MetaKind::AddOnContent => "addon".to_string(),
            MetaKind::Other(b) => format!("{b:#04x}"),
        };
        out.push_str(&format!(
            "{:016X}\t{kind}\t{}\t{:016X}\t{}\n",
            m.title_id,
            m.version,
            m.application,
            if m.application_from_meta {
                "meta"
            } else {
                "convention"
            }
        ));
    }
    out
}

/// The bytes of the NCAs of a `.nsp` / `.xci` / `.nsz` / `.xcz`, decompressed; `*solid_bytes`: those of its solid `.ncz` entries, which a build cannot read in place
/// (contract: `ibuilder.h`).
///
/// # Safety
/// `container` NUL-terminated or NULL; `solid_bytes` NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_nca_bytes(
    container: *const c_char,
    solid_bytes: *mut i64,
) -> i64 {
    guard(E_PANIC as i64, || {
        // SAFETY: the contract above.
        let Some(c) = (unsafe { text(container) }) else {
            set_error("ibuilder_nca_bytes: NULL container");
            return E_BAD_ARG as i64;
        };
        match hc_vfs::extract::nca_bytes(Path::new(&c)) {
            Ok((all, solid)) => {
                if !solid_bytes.is_null() {
                    // SAFETY: writable by contract.
                    unsafe { *solid_bytes = solid.min(i64::MAX as u64) as i64 };
                }
                all.min(i64::MAX as u64) as i64
            }
            Err(e) => {
                set_error(format!("ibuilder_nca_bytes: {c}: {e}"));
                E_IO as i64
            }
        }
    })
}

/// What a `.nsp` / `.xci` / `.nsz` / `.xcz` says it is, from its content metas (contract: `ibuilder.h`): `title_id TAB kind TAB version TAB application TAB
/// source LF` each. A container of several applications lists first the one stage 1 builds when no `nsp_title` is given
/// (`hc_vfs::extract::default_application_id`), so the app's first application meta (`PackageMetaLogic.primary`) is the game the build gives.
///
/// # Safety
/// `container` NUL-terminated or NULL; `buf` NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_content_meta(
    container: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: the contract above.
        let Some(c) = (unsafe { text(container) }) else {
            set_error("ibuilder_content_meta: NULL container");
            return E_BAD_ARG;
        };
        let fail = |m: String| {
            set_error(format!("ibuilder_content_meta: {m}"));
            // SAFETY: the caller's buffer contract.
            unsafe { fill(buf, cap, &m) };
            E_IO
        };
        let Some(keys) = keys() else {
            return fail("no prod.keys loaded (ibuilder_direct_set_keys)".into());
        };
        let quiet = hc_vfs::extract::Options::default();
        match hc_vfs::extract::Opened::open(Path::new(&c), &keys, &quiet) {
            Ok(o) => {
                let mut metas = hc_vfs::extract::content_metas(&o, &keys, &quiet);
                if let Some(d) = hc_vfs::extract::default_application_id(&o, &keys, &quiet) {
                    // stable: only the default application's own meta moves to the front
                    metas.sort_by_key(|m| {
                        !(m.kind == hc_vfs::extract::MetaKind::Application && m.title_id == d)
                    });
                }
                let out = content_meta_lines(&metas);
                // SAFETY: the caller's buffer contract.
                unsafe { fill(buf, cap, &out) }
            }
            Err(e) => fail(format!("{c}: {e}")),
        }
    })
}

/// `ibuilder_hyper_fs_ops()`: the process's `hyper_fs_ops_t` (contracts/hyper_abi.h), for the app to
/// hand to the host's `dm_romfs_set_fs_ops` before the in-process boot.  Static: never freed.
#[unsafe(no_mangle)]
pub extern "C" fn ibuilder_hyper_fs_ops() -> *const c_void {
    &OPS as *const HyperFsOps as *const c_void
}

/// Forgets every open mount (the host's `romfs_open` handles): the in-process quit calls it once the host is torn down, and the chain once a boot is over, since nothing of
/// that host will close them. Each mount's decoder threads, block cache and container file descriptors go once the last read that holds it returns. Returns how many were open.
pub fn clear_mounts() -> usize {
    let gone: Vec<MountEntry> = MOUNTS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .drain(..)
        .flatten()
        .collect();
    gone.len()
}

/// Trims all active DirectArchive caches down to `target_blocks` blocks (e.g. on iOS memory
/// warning), returning total bytes freed.
#[unsafe(no_mangle)]
pub extern "C" fn ibuilder_direct_trim_cache(target_blocks: c_int) -> u64 {
    guard(0, || {
        let keep = target_blocks.max(0) as usize;
        let mounts: Vec<MountEntry> = MOUNTS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .flatten()
            .cloned()
            .collect();
        let trim = |m: &MountEntry| match m {
            MountEntry::Nca(m, _) => m.romfs().trim_cache(keep),
            MountEntry::Nup(m) => m.trim(keep),
        };
        mounts.iter().map(trim).sum()
    })
}

/// `ibuilder_direct_set_keys(path)`: loads `prod.keys` for the mounts and descriptors of this
/// process.  0, `IBUILDER_E_BAD_ARG` (NULL), `IBUILDER_E_IO` (unreadable or not a key file; the
/// message names the file, never a key).
///
/// # Safety
/// `path` is NULL or NUL-terminated UTF-8.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_direct_set_keys(path: *const c_char) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let Some(p) = (unsafe { text(path) }) else {
            set_error("ibuilder_direct_set_keys: NULL path");
            return E_BAD_ARG;
        };
        let parsed = std::fs::read_to_string(&p)
            .map_err(|e| e.to_string())
            .and_then(|t| Keys::parse(&t).map_err(|e| e.to_string()));
        match parsed {
            Ok(k) => {
                *KEYS.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(k));
                0
            }
            Err(e) => {
                set_error(format!("ibuilder_direct_set_keys: {p}: {e}"));
                E_IO
            }
        }
    })
}

/// Writes the DMROMFS2 image and its DMSRC002 sidecar for `container` (merged with `update_container`
/// when not NULL; the same path for a SuperXCI). Contract: `ibuilder.h`.
///
/// # Safety
/// Strings NUL-terminated or NULL where allowed; `buf` NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_direct_write(
    container: *const c_char,
    update_container: *const c_char,
    image: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: the contract above.
        let (c, u, img) = unsafe { (text(container), text(update_container), text(image)) };
        let (Some(c), Some(img)) = (c, img) else {
            set_error("ibuilder_direct_write: NULL container or image");
            return E_BAD_ARG;
        };
        let fail = |m: String| {
            set_error(format!("ibuilder_direct_write: {m}"));
            // SAFETY: the caller's buffer contract.
            unsafe { fill(buf, cap, &m) };
            E_IO
        };
        let Some(keys) = keys() else {
            return fail("no prod.keys loaded (ibuilder_direct_set_keys)".into());
        };
        let root = match ibuilder_nup::romfs_src::documents_root() {
            Ok(r) => r,
            Err(e) => return fail(e.to_string()),
        };
        let image = PathBuf::from(&img);
        let image = if image.is_absolute() {
            image
        } else {
            root.join(image)
        };
        match romfs_nca::write_descriptor(
            &root,
            Path::new(&c),
            u.as_deref().map(Path::new),
            &keys,
            &image,
            &DescriptorOptions::default(),
        ) {
            Ok(r) => {
                let line = format!(
                    "{}: {} files, {} directories, {} bytes of RomFS left in the container ({}); image {} bytes ({} allocated), sidecar {} bytes",
                    r.image.display(),
                    r.files,
                    r.dirs,
                    r.identity.len,
                    r.identity,
                    r.image_len,
                    r.image_allocated,
                    r.sidecar_len
                );
                // SAFETY: the caller's buffer contract.
                unsafe { fill(buf, cap, &line) };
                HYPER_OK
            }
            Err(e) => fail(e.to_string()),
        }
    })
}
