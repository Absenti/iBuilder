//! #19 — Structural shader deduplication.
//!
//! Normalizes temporary SSA identifiers and whitespace to detect structurally identical shaders
//! across state permutations.

use sha2::{Digest, Sha256};
use std::collections::HashMap;

/// Collapses whitespace and renames SPIRV-Cross numeric temporaries (`_123`) in order of first appearance (`_t0`, `_t1`, ...). It KEEPS the
/// comments and the string literals as they are: two shaders differing by a comment never share a key, so a comment a reader depends on is never
/// lost when one takes the other's bytes.
pub fn canonicalize_msl_keep_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut temps: HashMap<String, usize> = HashMap::new();
    let bytes = src.as_bytes();
    let mut i = 0;
    let mut last_was_space = true;

    while i < bytes.len() {
        let b = bytes[i];
        // Preserve string and char literals verbatim without renaming `_<digits>` inside them.
        if b == b'"' || b == b'\'' {
            let quote = b;
            out.push(b as char);
            i += 1;
            while i < bytes.len() {
                let c = bytes[i];
                out.push(c as char);
                i += 1;
                if c == b'\\' && i < bytes.len() {
                    out.push(bytes[i] as char);
                    i += 1;
                } else if c == quote {
                    break;
                }
            }
            last_was_space = false;
            continue;
        }
        // Preserve kept comments verbatim without normalizing `_<digits>` inside them.
        if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'/' {
            let start = i;
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            out.push_str(&src[start..i]);
            last_was_space = false;
            continue;
        }
        if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            out.push_str(&src[start..i]);
            last_was_space = false;
            continue;
        }
        if b.is_ascii_whitespace() {
            if !last_was_space {
                out.push(' ');
                last_was_space = true;
            }
            i += 1;
            continue;
        }
        let prev_is_word = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if !prev_is_word && b == b'_' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit() {
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            // Only rewrite pure `_<digits>` identifiers (not `_123abc`).
            if i < bytes.len() && (bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                out.push_str(&src[start..i]);
            } else {
                let tok = &src[start..i];
                let next_id = temps.len();
                let id = *temps.entry(tok.to_string()).or_insert(next_id);
                out.push_str(&format!("_t{id}"));
            }
            last_was_space = false;
            continue;
        }
        out.push(b as char);
        last_was_space = false;
        i += 1;
    }
    out.trim_end().to_string()
}

/// The key under which two `.metal` sources are interchangeable: the full SHA-256 of [`canonicalize_msl_keep_comments`].
/// Same key: the two sources differ only by whitespace and by a consistent renaming of SPIRV-Cross's `_<digits>` identifiers.
pub fn structural_key(msl: &str) -> String {
    let digest = Sha256::digest(canonicalize_msl_keep_comments(msl).as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structural_key_ignores_renaming_but_not_comments_or_code() {
        let a = "#include <metal_stdlib>\nusing namespace metal;\nfloat4 _42 = float4(1.0);\nfloat4 _99 = _42 * 0.5;\n";
        let b = "#include <metal_stdlib>\nusing namespace metal;\nfloat4 _10 = float4(1.0);\n  float4 _20 = _10 * 0.5;";
        assert_eq!(structural_key(a), structural_key(b));
        let commented = "#include <metal_stdlib>\nusing namespace metal;\n// dm: alpha\nfloat4 _10 = float4(1.0);\nfloat4 _20 = _10 * 0.5;";
        assert_ne!(structural_key(a), structural_key(commented));
        let other = "#include <metal_stdlib>\nusing namespace metal;\nfloat4 _10 = float4(1.0);\nfloat4 _20 = _10 * 0.25;";
        assert_ne!(structural_key(a), structural_key(other));
        // two temporaries swapped are not the same shader
        let swapped = "#include <metal_stdlib>\nusing namespace metal;\nfloat4 _42 = float4(1.0);\nfloat4 _99 = _99 * 0.5;\n";
        assert_ne!(structural_key(a), structural_key(swapped));
    }
}
