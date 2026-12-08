//! Safe Rust wrapper around the public-domain LZHAM decompressor (`dm/third_party/lzham` + `lzham_api.cpp`).

pub const FLAG_COMPUTE_ADLER32: u32 = 2;
pub const FLAG_READ_ZLIB_STREAM: u32 = 4;
pub const DEFAULT_FLAGS: u32 = FLAG_COMPUTE_ADLER32 | FLAG_READ_ZLIB_STREAM;

const STATUS_SUCCESS: i32 = 3;
const MAX_OUT_LEN: usize = 1 << 30; // 1 GiB safety cap

unsafe extern "C" {
    fn dm_lzham_decompress(
        src: *const u8,
        src_len: usize,
        dst: *mut u8,
        dst_len: *mut usize,
        dict_size_log2: u32,
        flags: u32,
    ) -> i32;
}

fn status_name(rc: i32) -> String {
    match rc {
        0 => "NOT_FINISHED".into(),
        1 => "HAS_MORE_OUTPUT".into(),
        2 => "NEEDS_MORE_INPUT".into(),
        3 => "SUCCESS".into(),
        4 => "FAILED_INITIALIZING".into(),
        5 => "FAILED_DEST_BUF_TOO_SMALL".into(),
        6 => "FAILED_EXPECTED_MORE_RAW_BYTES".into(),
        7 => "FAILED_BAD_CODE".into(),
        8 => "FAILED_ADLER32".into(),
        9 => "FAILED_BAD_RAW_BLOCK".into(),
        10 => "FAILED_BAD_COMP_BLOCK_SYNC_CHECK".into(),
        11 => "FAILED_BAD_ZLIB_HEADER".into(),
        12 => "FAILED_NEED_SEED_BYTES".into(),
        13 => "FAILED_BAD_SEED_BYTES".into(),
        14 => "FAILED_BAD_SYNC_BLOCK".into(),
        15 => "INVALID_PARAMETER".into(),
        _ => format!("STATUS_{rc}"),
    }
}

/// Decompress one LZHAM stream into an exact `out_len`-byte buffer, matching `dm/gfx/tools/lzham.py::decompress`.
pub fn decompress(
    src: &[u8],
    out_len: usize,
    dict_size_log2: u32,
    flags: u32,
) -> Result<Vec<u8>, String> {
    if !(15..=29).contains(&dict_size_log2) {
        return Err(format!("LZHAM invalid dict_size_log2 {dict_size_log2}"));
    }
    if out_len > MAX_OUT_LEN {
        return Err(format!("LZHAM invalid decoded size {out_len}"));
    }
    let mut dst = vec![0u8; out_len];
    let mut actual_len = out_len;
    let src_ptr = if src.is_empty() {
        std::ptr::null()
    } else {
        src.as_ptr()
    };
    let dst_ptr = if dst.is_empty() {
        std::ptr::null_mut()
    } else {
        dst.as_mut_ptr()
    };
    // SAFETY: `src` is valid for `src.len()` bytes (or null if empty), `dst` is valid for `out_len` bytes (or null if 0),
    // and `actual_len` is a valid stack `usize`. `dm_lzham_decompress` handles null+0 cleanly.
    let rc = unsafe {
        dm_lzham_decompress(
            src_ptr,
            src.len(),
            dst_ptr,
            &mut actual_len,
            dict_size_log2,
            flags,
        )
    };
    if rc != STATUS_SUCCESS {
        return Err(format!(
            "LZHAM decompression failed ({}, status {rc})",
            status_name(rc)
        ));
    }
    if actual_len != out_len {
        return Err(format!(
            "LZHAM decoded {actual_len:#x} bytes, expected {out_len:#x}"
        ));
    }
    Ok(dst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_bad_dict_and_corrupt_streams() {
        assert!(
            decompress(&[], 0, 14, DEFAULT_FLAGS)
                .unwrap_err()
                .contains("dict_size_log2")
        );
        assert!(
            decompress(&[], 0, 30, DEFAULT_FLAGS)
                .unwrap_err()
                .contains("dict_size_log2")
        );
        // 0-byte output with valid empty zlib-wrapped or raw stream fails cleanly
        let err = decompress(&[0x78, 0x9c, 0x00], 16, 15, DEFAULT_FLAGS).unwrap_err();
        assert!(err.contains("LZHAM decompression failed"), "got: {err}");
    }
}
