//! #19 — Structural shader deduplication and Metal `[[function_constant(N)]]` specialization.
//!
//! Normalizes temporary SSA identifiers and whitespace to detect structurally identical shaders
//! across state permutations, and injects Metal function constant declarations so minor state
//! toggles (alpha-test, channel swizzle, blend mode) can share one compiled shader binary.

use sha2::{Digest, Sha256};
use std::collections::HashMap;

/// One Metal specialization constant to inject into MSL source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecializationConst {
    pub id: u32,
    pub msl_type: String,
    pub name: String,
}

impl SpecializationConst {
    pub fn new(id: u32, msl_type: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id,
            msl_type: msl_type.into(),
            name: name.into(),
        }
    }

    pub fn declaration(&self) -> String {
        format!(
            "constant {} {} [[function_constant({})]];",
            self.msl_type, self.name, self.id
        )
    }
}

/// Strips `//` and `/* ... */` comments, collapses whitespace, and renames SPIRV-Cross numeric
/// temporaries (`_123`) in order of first appearance (`_t0`, `_t1`, ...) so two shaders that
/// differ only by temporary numbering or formatting produce the exact same canonical text.
pub fn canonicalize_msl(src: &str) -> String {
    canonicalize(&strip_comments(src))
}

/// [`canonicalize_msl`] that KEEPS the comments (their whitespace collapsed, their `_<digits>` renamed with the code's): two shaders
/// differing by a comment never share a key, so a comment a reader depends on is never lost when one takes the other's bytes.
pub fn canonicalize_msl_keep_comments(src: &str) -> String {
    canonicalize(src)
}

fn canonicalize(stripped: &str) -> String {
    let mut out = String::with_capacity(stripped.len());
    let mut temps: HashMap<String, usize> = HashMap::new();
    let bytes = stripped.as_bytes();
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
            out.push_str(&stripped[start..i]);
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
            out.push_str(&stripped[start..i]);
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
                out.push_str(&stripped[start..i]);
            } else {
                let tok = &stripped[start..i];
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

/// Returns a 16-hex-character structural fingerprint of `msl` for deduplication.
pub fn canonical_hash(msl: &str) -> String {
    let canon = canonicalize_msl(msl);
    let digest = Sha256::digest(canon.as_bytes());
    digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// The key under which two `.metal` sources are interchangeable: the full SHA-256 of [`canonicalize_msl_keep_comments`].
/// Same key: the two sources differ only by whitespace and by a consistent renaming of SPIRV-Cross's `_<digits>` identifiers.
pub fn structural_key(msl: &str) -> String {
    let digest = Sha256::digest(canonicalize_msl_keep_comments(msl).as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Injects `[[function_constant(id)]]` declarations right after `using namespace metal;`
/// (or at the top if absent), skipping any constant name already declared in `msl`.
pub fn inject_function_constants(msl: &str, consts: &[SpecializationConst]) -> String {
    let mut block = String::new();
    for c in consts {
        let marker = format!("[[function_constant({})]]", c.id);
        if msl.contains(&marker) || contains_word(msl, &c.name) {
            continue;
        }
        block.push_str(&c.declaration());
        block.push('\n');
    }
    if block.is_empty() {
        return msl.to_string();
    }
    if let Some(pos) = msl.find("using namespace metal;") {
        let insert_at = msl[pos..]
            .find('\n')
            .map(|off| pos + off + 1)
            .unwrap_or(msl.len());
        let mut out = String::with_capacity(msl.len() + block.len() + 1);
        out.push_str(&msl[..insert_at]);
        out.push_str(&block);
        out.push_str(&msl[insert_at..]);
        out
    } else {
        format!("{block}{msl}")
    }
}

fn contains_word(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let mut from = 0;
    while let Some(rel) = haystack[from..].find(needle) {
        let start = from + rel;
        let end = start + needle.len();
        let before_ok =
            start == 0 || !(bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_');
        let after_ok =
            end == bytes.len() || !(bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_');
        if before_ok && after_ok {
            return true;
        }
        from = start + 1;
    }
    false
}

fn strip_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let b = src.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'"' || b[i] == b'\'' {
            let quote = b[i];
            out.push(b[i] as char);
            i += 1;
            while i < b.len() {
                let c = b[i];
                out.push(c as char);
                i += 1;
                if c == b'\\' && i < b.len() {
                    out.push(b[i] as char);
                    i += 1;
                } else if c == quote {
                    break;
                }
            }
            continue;
        }
        if i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'/' {
            i += 2;
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(b.len());
            out.push(' ');
            continue;
        }
        out.push(b[i] as char);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_hash_matches_renumbered_temporaries() {
        let a = "using namespace metal;\n// variant A\nfloat4 _42 = float4(1.0);\nfloat4 _99 = _42 * 0.5;\n";
        let b = "using namespace metal;\n/* variant B */ float4 _10 = float4(1.0); float4 _20 = _10 * 0.5;";
        assert_eq!(canonical_hash(a), canonical_hash(b));
    }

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

    #[test]
    fn inject_function_constants_is_idempotent() {
        let msl = "#include <metal_stdlib>\nusing namespace metal;\nfragment float4 main0() { return float4(1.0); }\n";
        let specs = [
            SpecializationConst::new(220, "bool", "dm_alpha_test"),
            SpecializationConst::new(221, "uint", "dm_swizzle_mask"),
        ];
        let once = inject_function_constants(msl, &specs);
        assert!(once.contains("constant bool dm_alpha_test [[function_constant(220)]];"));
        assert!(once.contains("constant uint dm_swizzle_mask [[function_constant(221)]];"));
        let twice = inject_function_constants(&once, &specs);
        assert_eq!(once, twice);
    }
}
