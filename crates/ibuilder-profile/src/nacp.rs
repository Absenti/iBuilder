//! `dm/tools/nacp.py`: the game name and display version out of `control.nacp`.
//!
//! Title decoding and raw-deflate inflation live in [`hc_core::nacp`], shared with
//! `ibuilder-pipeline` and `hc-vfs`.
use std::path::Path;

pub use hc_core::nacp::{inflate_raw, titles_from_bytes, titles_from_path as titles};

/// `name(path)`: the first non-empty title (0 = American English); a missing file or no sensible name -> "".
pub fn name(path: &Path) -> std::io::Result<String> {
    Ok(titles(path)?
        .into_iter()
        .find(|n| n.as_deref() != Some(""))
        .flatten()
        .unwrap_or_default())
}

/// `version(path)`: the display version (0x10 bytes at 0x3060), cut to what iOS accepts as a bundle version (up to
/// three dot-separated integers); a missing file or no leading number -> "".
pub fn version(path: &Path) -> std::io::Result<String> {
    if !path.is_file() {
        return Ok(String::new());
    }
    let b = std::fs::read(path)?;
    let s = b.get(0x3060..0x3070.min(b.len())).unwrap_or(&[]);
    // re.match(rb'\d+(\.\d+){0,2}', s)
    let digits = |from: usize| s[from..].iter().take_while(|c| c.is_ascii_digit()).count();
    let mut end = digits(0);
    if end == 0 {
        return Ok(String::new());
    }
    for _ in 0..2 {
        if s.get(end) == Some(&b'.') {
            let d = digits(end + 1);
            if d > 0 {
                end += 1 + d;
                continue;
            }
        }
        break;
    }
    Ok(String::from_utf8_lossy(&s[..end]).into_owned())
}
