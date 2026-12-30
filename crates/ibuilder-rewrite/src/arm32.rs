//! Safe Rust wrapper around the compiled `arm32_xlate.c` translator + pure-Rust Thumb interworking.
//!
//! Produces the exact 4 files per module that upstream `scripts/build_ipa_from_nsp.py` expects from
//! `arm32_thumb.py` + `arm32_xlate`:
//! - `<out_prefix>.bin` (decompressed ELF32 guest image)
//! - `<out_prefix>.tr.bin` (16 KiB-padded translated AArch64 code)
//! - `<out_prefix>.tr.idx` (`ARM32_TR_MAGIC` header + dense ARM table + sorted Thumb table)
//! - `<out_prefix>.fixups.tsv` (`# ARCH\t32`, `# BUILD_ID`, `# TEXT_END`, ..., `# FALLBACK_COUNT`)

use crate::{Fail, Res, arm32_thumb};
use std::ffi::{CStr, CString, c_char, c_int};
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

unsafe extern "C" {
    fn ib_arm32_xlate_nso(
        nso: *const u8,
        fsz: usize,
        out_prefix: *const c_char,
        thumb_recs: *const u8,
        thumb_len: usize,
        out_tr_size: *mut u32,
        out_image_size: *mut u32,
        out_lowered: *mut u32,
        out_fb: *mut u32,
        out_level5_site: *mut u32,
        err_buf: *mut c_char,
        err_cap: usize,
    ) -> c_int;

    fn ib_arm32_xlate_raw(
        text: *const u8,
        text_size: u32,
        tr_path: *const c_char,
        idx_path: *const c_char,
        thumb_recs: *const u8,
        thumb_len: usize,
        out_tr_size: *mut u32,
        out_lowered: *mut u32,
        out_fb: *mut u32,
    ) -> c_int;
}

/// Serializes access to the C wrapper's static Thumb record buffer.
static XLATE_LOCK: Mutex<()> = Mutex::new(());

/// Added to `main`'s fixups header: « Format large » widens nothing in 32-bit code. The 64-bit rewriter writes the same row when it finds nothing to change; without it the app takes the
/// build for one of an older version and keeps the 16:9 picture stretched to the shape the player chose (Ni no Kuni and every other 32-bit game).
pub const NOTHING_WIDENED: &str = "# ASPECT_SITES\t0x0\n";

/// Summary statistics returned by [`translate_nso`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arm32Report {
    pub text_size: u32,
    pub tr_size: u32,
    pub image_size: u32,
    pub lowered: u32,
    pub fallback: u32,
    pub level5_site: Option<u32>,
    pub thumb_records: usize,
}

impl Arm32Report {
    pub fn log_line(&self, module: &str) -> String {
        let total = self.lowered + self.fallback;
        let pct = if total > 0 {
            100.0 * (self.lowered as f64) / (total as f64)
        } else {
            100.0
        };
        let mut s = format!(
            "arm32_xlate: {module} (text={:#x} -> tr={:#x}, image={:#x}, lowered={}, fallback={} [{pct:.2}%], thumb_recs={})",
            self.text_size,
            self.tr_size,
            self.image_size,
            self.lowered,
            self.fallback,
            self.thumb_records
        );
        if let Some(site) = self.level5_site {
            s.push_str(&format!("; Level-5 interval at +{site:#x}"));
        }
        s
    }
}

/// Materialize an uncompressed NSO0 buffer from `nso_bytes` and its already-decompressed
/// `parsed.image` when the input uses ZBIC/zstd compression (flag bit 7), which the C
/// translator's embedded LZ4-only decompressor does not decode.
fn unpack_zbic_nso(nso_bytes: &[u8], parsed: &ibuilder_nso::Module) -> Res<Vec<u8>> {
    let mut out = Vec::with_capacity(0x100 + parsed.image.len());
    out.extend_from_slice(&nso_bytes[..0x100]);
    let flags = u32::from_le_bytes(out[0x0C..0x10].try_into().unwrap());
    let new_flags = flags & !((1u32 << 0) | (1u32 << 1) | (1u32 << 2) | (1u32 << 7));
    out[0x0C..0x10].copy_from_slice(&new_flags.to_le_bytes());
    for i in 0..3 {
        let mo = u32::from_le_bytes(out[0x14 + i * 0x10..0x18 + i * 0x10].try_into().unwrap());
        let sz = u32::from_le_bytes(out[0x18 + i * 0x10..0x1C + i * 0x10].try_into().unwrap());
        let fo = 0x100u32
            .checked_add(mo)
            .ok_or_else(|| Fail::new("arm32_xlate: ZBIC segment offset overflow"))?;
        out[0x10 + i * 0x10..0x14 + i * 0x10].copy_from_slice(&fo.to_le_bytes());
        out[0x60 + i * 4..0x64 + i * 4].copy_from_slice(&sz.to_le_bytes());
    }
    out.extend_from_slice(&parsed.image);
    Ok(out)
}

/// Translate a 32-bit Switch NSO (`nso_bytes`) to `<out_dir>/<module>.{bin,tr.bin,tr.idx,fixups.tsv}`.
pub fn translate_nso(nso_bytes: &[u8], out_dir: &Path, module: &str) -> Res<Arm32Report> {
    if nso_bytes.len() < 0x100 || &nso_bytes[..4] != b"NSO0" {
        return Err(Fail::new(format!("arm32_xlate: {module} is not an NSO0")));
    }
    let parsed = ibuilder_nso::load(nso_bytes, module)?;
    let end = (parsed.text_end() as usize).min(parsed.image.len());
    let text = &parsed.image[..end];
    let thumb_buf = arm32_thumb::lower_thumb_records(text)
        .map_err(|e| Fail::new(format!("arm32_thumb ({module}): {e}")))?;

    let flags = u32::from_le_bytes(nso_bytes[0x0C..0x10].try_into().unwrap());
    let unpacked_buf = if (flags & (1u32 << 7)) != 0 {
        Some(unpack_zbic_nso(nso_bytes, &parsed)?)
    } else {
        None
    };
    let nso_for_c: &[u8] = unpacked_buf.as_deref().unwrap_or(nso_bytes);

    let prefix = out_dir.join(module);
    let prefix_c = CString::new(prefix.to_string_lossy().as_bytes())
        .map_err(|_| Fail::new("arm32_xlate: output path contains NUL"))?;

    let mut tr_size = 0u32;
    let mut image_size = 0u32;
    let mut lowered = 0u32;
    let mut fallback = 0u32;
    let mut level5_site = 0u32;
    let mut err_buf = [0 as c_char; 512];

    let rc = {
        let _guard = XLATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            ib_arm32_xlate_nso(
                nso_for_c.as_ptr(),
                nso_for_c.len(),
                prefix_c.as_ptr(),
                if thumb_buf.is_empty() {
                    std::ptr::null()
                } else {
                    thumb_buf.as_ptr()
                },
                thumb_buf.len(),
                &mut tr_size,
                &mut image_size,
                &mut lowered,
                &mut fallback,
                &mut level5_site,
                err_buf.as_mut_ptr(),
                err_buf.len(),
            )
        }
    };
    if rc != 0 {
        let msg = unsafe { CStr::from_ptr(err_buf.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        return Err(Fail::new(format!("arm32_xlate ({module}): {msg}")));
    }
    if module == "main" {
        std::fs::OpenOptions::new()
            .append(true)
            .open(out_dir.join("main.fixups.tsv"))
            .and_then(|mut f| f.write_all(NOTHING_WIDENED.as_bytes()))
            .map_err(|e| Fail::new(format!("arm32_xlate ({module}): fixups.tsv: {e}")))?;
    }

    Ok(Arm32Report {
        text_size: text.len() as u32,
        tr_size,
        image_size,
        lowered,
        fallback,
        level5_site: (level5_site != 0).then_some(level5_site),
        thumb_records: thumb_buf.len() / 16,
    })
}

/// Translate raw `.text` bytes directly (equivalent to `arm32_xlate --raw`), including Thumb records.
pub fn translate_raw(text: &[u8], tr_path: &Path, idx_path: &Path) -> Res<(u32, u32, u32)> {
    let thumb_buf = arm32_thumb::lower_thumb_records(text)
        .map_err(|e| Fail::new(format!("arm32_thumb (--raw): {e}")))?;
    let tr_c = CString::new(tr_path.to_string_lossy().as_bytes())
        .map_err(|_| Fail::new("arm32_xlate: tr_path contains NUL"))?;
    let idx_c = CString::new(idx_path.to_string_lossy().as_bytes())
        .map_err(|_| Fail::new("arm32_xlate: idx_path contains NUL"))?;
    let mut tr_size = 0u32;
    let mut lowered = 0u32;
    let mut fallback = 0u32;
    let rc = {
        let _guard = XLATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            ib_arm32_xlate_raw(
                text.as_ptr(),
                text.len() as u32,
                tr_c.as_ptr(),
                idx_c.as_ptr(),
                if thumb_buf.is_empty() {
                    std::ptr::null()
                } else {
                    thumb_buf.as_ptr()
                },
                thumb_buf.len(),
                &mut tr_size,
                &mut lowered,
                &mut fallback,
            )
        }
    };
    if rc != 0 {
        return Err(Fail::new("arm32_xlate --raw failed"));
    }
    Ok((tr_size, lowered, fallback))
}
