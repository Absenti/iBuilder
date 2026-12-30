//! Opt-in MSL minifier and dead-helper eliminator for generated Metal shader sources.
//!
//! Reduces `.metal` source size before packing into `b-*.img` so more shaders fit inside iOS's
//! ~1 GiB Metal compile ring cache without altering shader semantics.
//!
//! What it must not touch: the `// dmsh_metalwa:` line that the Metal-workaround pass writes at the head of a shader it rewrote (the pass reads it to refuse a second rewrite: a library whose
//! source lost it would be rewritten again by the next stage that applies the workarounds), and a helper that a macro reaches by token pasting (`dm_##name`).

/// Minifies Metal Shading Language source code by stripping comments, dead `static inline dm_*`
/// helpers, leading indentation, and redundant whitespace while preserving preprocessor directives,
/// string/char literals, and `vertex_value<...>` declarations.
pub fn minify_msl(src: &str) -> String {
    let stripped = strip_comments(src);
    let dce = strip_unused_dm_helpers(&stripped);
    compact_whitespace(&dce)
}

fn strip_comments(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0usize;
    let mut in_str = false;
    let mut in_char = false;
    while i < b.len() {
        let c = b[i];
        if in_str {
            out.push(c);
            if c == b'\\' && i + 1 < b.len() {
                i += 1;
                out.push(b[i]);
            } else if c == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if in_char {
            out.push(c);
            if c == b'\\' && i + 1 < b.len() {
                i += 1;
                out.push(b[i]);
            } else if c == b'\'' {
                in_char = false;
            }
            i += 1;
            continue;
        }
        if c == b'"' {
            in_str = true;
            out.push(c);
            i += 1;
            continue;
        }
        if c == b'\'' {
            in_char = true;
            out.push(c);
            i += 1;
            continue;
        }
        if c == b'/' && i + 1 < b.len() && b[i + 1] == b'/' {
            // the workaround pass's marker is a comment that means something: it stays, whole
            let keep = b[i..].starts_with(crate::metalwa::MARK.as_bytes());
            if !keep {
                i += 2;
            }
            while i < b.len() && b[i] != b'\n' {
                if keep {
                    out.push(b[i]);
                }
                i += 1;
            }
            continue;
        }
        if c == b'/' && i + 1 < b.len() && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                if b[i] == b'\n' {
                    out.push(b'\n');
                }
                i += 1;
            }
            i = (i + 2).min(b.len());
            out.push(b' ');
            continue;
        }
        out.push(c);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| src.to_string())
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn find_matching_brace(b: &[u8], open_idx: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut i = open_idx;
    let mut in_str = false;
    let mut in_char = false;
    while i < b.len() {
        let c = b[i];
        if in_str {
            if c == b'\\' && i + 1 < b.len() {
                i += 2;
                continue;
            }
            if c == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if in_char {
            if c == b'\\' && i + 1 < b.len() {
                i += 2;
                continue;
            }
            if c == b'\'' {
                in_char = false;
            }
            i += 1;
            continue;
        }
        match c {
            b'"' => in_str = true,
            b'\'' => in_char = true,
            b'{' => depth += 1,
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// The identifier fragments that sit beside a `##` (token pasting): `(left, right)` of each. A macro that pastes `dm_` and a parameter reaches any `dm_*` helper by a name that never appears whole.
fn pasted_fragments(src: &str) -> Vec<(String, String)> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + 1 < b.len() {
        if b[i] == b'#' && b[i + 1] == b'#' {
            let mut l = i;
            while l > 0 && (b[l - 1] == b' ' || b[l - 1] == b'\t') {
                l -= 1;
            }
            let end = l;
            while l > 0 && is_ident_byte(b[l - 1]) {
                l -= 1;
            }
            let mut r = i + 2;
            while r < b.len() && (b[r] == b' ' || b[r] == b'\t') {
                r += 1;
            }
            let start = r;
            while r < b.len() && is_ident_byte(b[r]) {
                r += 1;
            }
            out.push((src[l..end].to_string(), src[start..r].to_string()));
            i += 2;
        } else {
            i += 1;
        }
    }
    out
}

fn scan_idents<'a>(s: &'a str, counts: &mut std::collections::HashMap<&'a str, usize>) {
    let b = s.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        if is_ident_start(b[i]) {
            let start = i;
            i += 1;
            while i < b.len() && is_ident_byte(b[i]) {
                i += 1;
            }
            *counts.entry(&s[start..i]).or_insert(0) += 1;
        } else {
            i += 1;
        }
    }
}

fn is_ident_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_'
}

/// Where the `template<...>` clauses directly before the declaration at `at` begin (`at` when there is none). The cut of a dead helper takes them too: left behind, they would end up in
/// front of the next declaration and the source would not compile.
fn before_template_clauses(src: &str, at: usize) -> usize {
    let mut start = at;
    loop {
        let head = src[..start].trim_end();
        if !head.ends_with('>') {
            return start;
        }
        // back to the `<` this `>` closes; a `;` or a brace first says it is no parameter list
        let mut depth = 0usize;
        let mut open = None;
        for (i, c) in head.bytes().enumerate().rev() {
            match c {
                b'>' => depth += 1,
                b'<' => {
                    depth -= 1;
                    if depth == 0 {
                        open = Some(i);
                        break;
                    }
                }
                b';' | b'{' | b'}' => break,
                _ => {}
            }
        }
        let Some(before) = open.and_then(|i| head[..i].trim_end().strip_suffix("template")) else {
            return start;
        };
        if before.bytes().next_back().is_some_and(is_ident_byte) {
            return start;
        }
        start = before.len();
    }
}

fn strip_unused_dm_helpers(src: &str) -> String {
    let pasted = pasted_fragments(src);
    let b = src.as_bytes();
    struct Helper<'a> {
        name: &'a str,
        start: usize,
        end: usize,
        reachable_by_paste: bool,
        removed: bool,
    }
    let mut helpers: Vec<Helper<'_>> = Vec::new();
    let mut search_from = 0usize;
    while let Some(rel) = src[search_from..].find("static inline ") {
        let start = search_from + rel;
        let mut sig_start = start + "static inline ".len();
        // Skip leading `__attribute__((...))` / `[[...]]` qualifiers before the return type and function name.
        loop {
            let trimmed = src[sig_start..].trim_start();
            sig_start = src.len() - trimmed.len();
            if let Some(rest) = trimmed.strip_prefix("__attribute__") {
                let after_attr = rest.trim_start();
                if after_attr.starts_with('(') {
                    let open_idx = src.len() - after_attr.len();
                    let mut depth = 0usize;
                    let mut j = open_idx;
                    while j < b.len() {
                        match b[j] {
                            b'(' => depth += 1,
                            b')' => {
                                depth -= 1;
                                if depth == 0 {
                                    j += 1;
                                    break;
                                }
                            }
                            _ => {}
                        }
                        j += 1;
                    }
                    sig_start = j;
                    continue;
                }
            }
            break;
        }
        let Some(delim_rel) = src[sig_start..].find(['(', ';', '=', '{']) else {
            break;
        };
        let paren = sig_start + delim_rel;
        if b[paren] != b'(' {
            search_from = paren + 1;
            continue;
        }
        let sig = src[sig_start..paren].trim_end();
        let name_start = sig
            .char_indices()
            .rfind(|(_, c)| !(c.is_ascii_alphanumeric() || *c == '_'))
            .map_or(0, |(p, c)| p + c.len_utf8());
        let name = &sig[name_start..];
        if !name.starts_with("dm_") {
            search_from = paren + 1;
            continue;
        }
        let Some(brace_rel) = src[paren..].find('{') else {
            search_from = paren + 1;
            continue;
        };
        if src[paren..paren + brace_rel].contains(';') {
            search_from = paren + brace_rel + 1;
            continue;
        }
        let brace = paren + brace_rel;
        let Some(close_brace) = find_matching_brace(b, brace) else {
            break;
        };
        let reachable_by_paste = pasted.iter().any(|(l, r)| {
            (!l.is_empty() && name.starts_with(l.as_str()))
                || (!r.is_empty() && name.ends_with(r.as_str()))
        });
        helpers.push(Helper {
            name,
            start: before_template_clauses(src, start),
            end: close_brace + 1,
            reachable_by_paste,
            removed: false,
        });
        search_from = close_brace + 1;
    }
    if helpers.is_empty() {
        return src.to_string();
    }
    let mut total_counts: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    scan_idents(src, &mut total_counts);
    loop {
        let mut changed = false;
        for h in &mut helpers {
            if h.removed || h.reachable_by_paste {
                continue;
            }
            if total_counts.get(h.name).copied().unwrap_or(0) == 1 {
                h.removed = true;
                changed = true;
                let mut body_counts = std::collections::HashMap::new();
                scan_idents(&src[h.start..h.end], &mut body_counts);
                for (id, n) in body_counts {
                    if let Some(c) = total_counts.get_mut(id) {
                        *c = c.saturating_sub(n);
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    if helpers.iter().all(|h| !h.removed) {
        return src.to_string();
    }
    let mut out = String::with_capacity(src.len());
    let mut pos = 0usize;
    for h in &helpers {
        if h.removed {
            out.push_str(&src[pos..h.start]);
            pos = h.end;
        }
    }
    out.push_str(&src[pos..]);
    out
}

fn compact_whitespace(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut prev_continued = false;
    for raw_line in src.lines() {
        let had_leading_ws = raw_line
            .bytes()
            .next()
            .is_some_and(|c| c == b' ' || c == b'\t');
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            prev_continued = false;
            continue;
        }
        if trimmed.starts_with('#') && !prev_continued {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(trimmed);
            out.push('\n');
            prev_continued = trimmed.ends_with('\\');
            continue;
        }
        if prev_continued && had_leading_ws {
            out.push(' ');
        }
        let collapsed = collapse_horizontal(trimmed);
        out.push_str(&collapsed);
        out.push('\n');
        prev_continued = collapsed.ends_with('\\');
    }
    out
}

fn collapse_horizontal(line: &str) -> String {
    let b = line.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut in_str = false;
    let mut in_char = false;
    let mut prev_space = false;
    let mut i = 0usize;
    while i < b.len() {
        let c = b[i];
        if in_str {
            out.push(c);
            if c == b'\\' && i + 1 < b.len() {
                i += 1;
                out.push(b[i]);
            } else if c == b'"' {
                in_str = false;
            }
            prev_space = false;
            i += 1;
            continue;
        }
        if in_char {
            out.push(c);
            if c == b'\\' && i + 1 < b.len() {
                i += 1;
                out.push(b[i]);
            } else if c == b'\'' {
                in_char = false;
            }
            prev_space = false;
            i += 1;
            continue;
        }
        if c == b'"' {
            in_str = true;
            out.push(c);
            prev_space = false;
            i += 1;
            continue;
        }
        if c == b'\'' {
            in_char = true;
            out.push(c);
            prev_space = false;
            i += 1;
            continue;
        }
        if c == b' ' || c == b'\t' {
            if !prev_space {
                out.push(b' ');
                prev_space = true;
            }
        } else {
            out.push(c);
            prev_space = false;
        }
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| line.to_string())
}

/// Opt-in fragment-shader fast-math promotion: rewrites unqualified scalar/vector math calls
/// (`sin`, `cos`, `exp2`, `log2`, `sqrt`, `rsqrt`, `normalize`, `length`) to `fast::*` Apple GPU
/// SFU intrinsics. Skips shaders marked `precise` or lacking a `fragment ` entry point, and
/// preserves comments, string/char literals, preprocessor directives, member calls (`.length(`),
/// and already-qualified `fast::` / `precise::` calls.
pub fn promote_ps_fast_math(src: &str) -> String {
    // `precise`: the author asked for exact results. `half`: the `fast::` overloads are the float ones, a half argument would not compile (the whole library with it).
    if src.contains("precise") || src.contains("half") || !src.contains("fragment ") {
        return src.to_string();
    }
    const OPS: [&[u8]; 8] = [
        b"sin",
        b"cos",
        b"exp2",
        b"log2",
        b"sqrt",
        b"rsqrt",
        b"normalize",
        b"length",
    ];
    let b = src.as_bytes();
    let mut out = Vec::with_capacity(b.len() + 64);
    let mut i = 0usize;
    let mut in_str = false;
    let mut in_char = false;
    let mut in_line_comment = false;
    let mut in_block_comment = false;
    let mut in_preproc = false;
    let mut at_line_start = true;

    while i < b.len() {
        let c = b[i];
        if in_line_comment {
            out.push(c);
            if c == b'\n' {
                in_line_comment = false;
                at_line_start = true;
            }
            i += 1;
            continue;
        }
        if in_block_comment {
            out.push(c);
            if c == b'*' && i + 1 < b.len() && b[i + 1] == b'/' {
                out.push(b'/');
                i += 2;
                in_block_comment = false;
                continue;
            }
            if c == b'\n' {
                at_line_start = true;
            }
            i += 1;
            continue;
        }
        if in_str {
            out.push(c);
            if c == b'\\' && i + 1 < b.len() {
                i += 1;
                out.push(b[i]);
            } else if c == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if in_char {
            out.push(c);
            if c == b'\\' && i + 1 < b.len() {
                i += 1;
                out.push(b[i]);
            } else if c == b'\'' {
                in_char = false;
            }
            i += 1;
            continue;
        }
        if in_preproc {
            out.push(c);
            if c == b'\n' && (i == 0 || b[i - 1] != b'\\') {
                in_preproc = false;
                at_line_start = true;
            }
            i += 1;
            continue;
        }
        if at_line_start && c == b'#' {
            in_preproc = true;
            at_line_start = false;
            out.push(c);
            i += 1;
            continue;
        }
        if c == b'"' {
            in_str = true;
            at_line_start = false;
            out.push(c);
            i += 1;
            continue;
        }
        if c == b'\'' {
            in_char = true;
            at_line_start = false;
            out.push(c);
            i += 1;
            continue;
        }
        if c == b'/' && i + 1 < b.len() && b[i + 1] == b'/' {
            in_line_comment = true;
            at_line_start = false;
            out.extend_from_slice(b"//");
            i += 2;
            continue;
        }
        if c == b'/' && i + 1 < b.len() && b[i + 1] == b'*' {
            in_block_comment = true;
            at_line_start = false;
            out.extend_from_slice(b"/*");
            i += 2;
            continue;
        }

        if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            let ident = &b[start..i];
            let prev = if start > 0 { Some(b[start - 1]) } else { None };
            let prev_ok = !matches!(prev, Some(b'.') | Some(b':') | Some(b'>'));
            let mut k = i;
            while k < b.len() && (b[k] == b' ' || b[k] == b'\t') {
                k += 1;
            }
            let next_is_paren = k < b.len() && b[k] == b'(';
            if prev_ok && next_is_paren && OPS.contains(&ident) && !is_func_def_ahead(b, k) {
                out.extend_from_slice(b"fast::");
            }
            out.extend_from_slice(ident);
            at_line_start = false;
            continue;
        }

        at_line_start = c == b'\n' || (at_line_start && (c == b' ' || c == b'\t'));
        out.push(c);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| src.to_string())
}

fn is_func_def_ahead(b: &[u8], open_paren: usize) -> bool {
    let mut depth = 0usize;
    let mut i = open_paren;
    while i < b.len() {
        match b[i] {
            b'(' => depth += 1,
            b')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    i += 1;
                    while i < b.len() && b[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    return i < b.len() && b[i] == b'{';
                }
            }
            b';' => return false,
            _ => {}
        }
        i += 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_comments_whitespace_and_unused_helpers_preserving_directives_and_literals() {
        let msl = r#"
#include <metal_stdlib>
#pragma clang diagnostic ignored "-Wunused-variable"
using namespace metal;

// Unused helper generated by template
static inline float4 dm_unused_helper(float4 v) {
    /* block comment inside helper */
    return v * 2.0;
}

static inline float dm_used_helper(float x) {
    return x + 1.0; // inline comment
}

fragment float4 main0(vertex_value<float4> val) {
    const char *tag = "// not a comment /* keep */";
    float    a   =   dm_used_helper(1.0);
    return float4(a, 0.0, 0.0, 1.0);
}
"#;
        let min = minify_msl(msl);
        assert!(min.contains("#include <metal_stdlib>\n"));
        assert!(min.contains("#pragma clang diagnostic ignored \"-Wunused-variable\"\n"));
        assert!(min.contains("vertex_value<float4>"));
        assert!(min.contains("\"// not a comment /* keep */\""));
        assert!(!min.contains("dm_unused_helper"));
        assert!(min.contains("dm_used_helper"));
        assert!(!min.contains("Unused helper"));
        assert!(!min.contains("block comment"));
        assert!(
            min.len() * 100 <= msl.len() * 75,
            "expected >= 25% shrink: {} -> {}",
            msl.len(),
            min.len()
        );
    }

    #[test]
    fn the_workaround_marker_survives_and_other_comments_do_not() {
        let msl = "// dmsh_metalwa: KK9 (marked)\n// an ordinary comment\nfragment float4 main0() { return float4(1.0); } // trailing\n";
        let min = minify_msl(msl);
        assert!(min.starts_with("// dmsh_metalwa: KK9 (marked)\n"), "{min}");
        assert!(
            !min.contains("ordinary") && !min.contains("trailing"),
            "{min}"
        );
        // the pass that reads the marker still refuses a second rewrite of the minified source
        assert!(min.contains(crate::metalwa::MARK));
    }

    #[test]
    fn a_variable_or_declaration_is_not_taken_for_the_next_function() {
        // `dm_k` is a variable (no parenthesis before its `;`): the next function's `(` is not its signature's, and `dm_dead` going must not take `dm_k` with it
        let msl = "static inline constant float dm_k = 1.0;\nstatic inline float dm_dead(float x) { return x * 3.0; }\nstatic inline float dm_live(float x) { return x + dm_k; }\nfragment float4 main0() { return float4(dm_live(1.0)); }\n";
        let min = minify_msl(msl);
        assert!(min.contains("dm_k = 1.0;"), "the variable stays: {min}");
        assert!(min.contains("dm_live"), "{min}");
        assert!(!min.contains("dm_dead"), "the dead helper goes: {min}");
        // a forward declaration of a helper that is defined later is not mistaken either
        let msl = "static inline float dm_fwd(float x);\nstatic inline float dm_fwd(float x) { return x; }\nfragment float4 main0() { return float4(dm_fwd(1.0)); }\n";
        let min = minify_msl(msl);
        assert!(min.contains("dm_fwd(1.0)"), "{min}");
    }

    #[test]
    fn a_helper_reached_by_token_pasting_stays() {
        let msl = "#define CALL(n) dm_##n(1.0)\nstatic inline float dm_pasted(float x) { return x; }\nstatic inline float dm_dead(float x) { return x; }\nfragment float4 main0() { return float4(CALL(pasted)); }\n";
        let min = minify_msl(msl);
        assert!(min.contains("dm_pasted(float x)"), "{min}");
        // `dm_##n` could be any dm_ helper: the dead one stays too (the minifier cannot tell), which is safe
        assert!(min.contains("dm_dead"), "{min}");
        // without a paste the dead helper goes
        let plain = "static inline float dm_dead(float x) { return x; }\nfragment float4 main0() { return float4(1.0); }\n";
        assert!(!minify_msl(plain).contains("dm_dead"));
        // transitive dead helper chain: dm_a only called by unused dm_b
        let chain = "static inline float dm_a(float x) { return x; }\nstatic inline float dm_b(float x) { return dm_a(x); }\nfragment float4 main0() { return float4(1.0); }\n";
        let min_chain = minify_msl(chain);
        assert!(!min_chain.contains("dm_a") && !min_chain.contains("dm_b"));
    }

    #[test]
    fn promote_ps_fast_math_only_rewrites_safe_fragment_calls() {
        let ps = r#"
#include <metal_stdlib>
fragment float4 main0(float3 n) {
    // sin(x) in comment must stay
    const char *s = "cos(x)";
    float3 d = normalize(n);
    float a = fast::sin(d.x) + cos(d.y) + sqrt(d.z) + rsqrt(1.0) + exp2(1.0) + log2(2.0);
    float l = length(d) + obj.length();
    return float4(a, l, 0.0, 1.0);
}
"#;
        let out = promote_ps_fast_math(ps);
        assert!(out.contains("fast::normalize(n)"), "{out}");
        assert!(out.contains("fast::sin(d.x)"), "{out}");
        assert!(!out.contains("fast::fast::sin"), "{out}");
        assert!(out.contains("fast::cos(d.y)"), "{out}");
        assert!(out.contains("fast::sqrt(d.z)"), "{out}");
        assert!(out.contains("fast::rsqrt(1.0)"), "{out}");
        assert!(out.contains("fast::exp2(1.0)"), "{out}");
        assert!(out.contains("fast::log2(2.0)"), "{out}");
        assert!(out.contains("fast::length(d)"), "{out}");
        assert!(out.contains("obj.length()"), "{out}");
        assert!(out.contains("// sin(x) in comment must stay"), "{out}");
        assert!(out.contains("\"cos(x)\""), "{out}");

        let vs = "vertex float4 main0(float3 n) { return float4(normalize(n), 1.0); }\n";
        assert_eq!(promote_ps_fast_math(vs), vs);

        let precise_ps =
            "fragment float4 main0(float x) { precise float y = sin(x); return float4(y); }\n";
        assert_eq!(promote_ps_fast_math(precise_ps), precise_ps);

        let half_ps = "fragment half4 main0(half x) { return half4(sin(x)); }\n";
        assert_eq!(promote_ps_fast_math(half_ps), half_ps);
    }

    /// The pool helpers are templates: a dead one goes with its `template<...>` clause, or the next declaration inherits it and the source does not compile.
    #[test]
    fn a_dead_templated_helper_goes_with_its_template_clause() {
        use crate::templates::{BUFFER_POOL_READ, POOL_MARK, ROW_POOL_READ};
        let buffer_names = [
            "dm_buffer_read(",
            "dm_buffer_write(",
            "dm_buffer_coord(",
            "dm_buffer_width(",
        ];
        let buffer = |body: &str| {
            format!(
                "#include <metal_stdlib>\nusing namespace metal;\nstruct spvPool_t\n{{\n    uint n;\n    uint bias;\n    ulong seen;\n    array<texture_buffer<float, access::read_write>, 1> e;\n}};\n{BUFFER_POOL_READ}kernel void main0(constant spvPool_t* p [[buffer(0)]], device float4* o [[buffer(1)]])\n{{\n{body}\n}}\n"
            )
        };
        let one = buffer("    o[0] = dm_buffer_read(p, 0u, 0u);");
        let none = buffer("    o[0] = float4(0.0);");
        let all = buffer(
            "    dm_buffer_write(p, 0u, o[0], 0u);\n    o[0] = dm_buffer_read(p, 0u, 0u) + float4(float(dm_buffer_coord(p, 0u, 0u) + dm_buffer_width(p, 0u)));",
        );
        for (src, kept) in [(&one, 1usize), (&none, 0), (&all, 4)] {
            let min = minify_msl(src);
            assert_eq!(min.matches("template<").count(), kept, "{min}");
            assert_eq!(
                buffer_names
                    .iter()
                    .filter(|n| min.contains(&format!(" {n}constant P* p")))
                    .count(),
                kept,
                "{min}"
            );
            // what stands before and after the helpers is whole
            assert!(min.contains("e;\n};\n"), "{min}");
            assert!(min.contains("\nkernel void main0("), "{min}");
        }

        let row = |body: &str| {
            format!(
                "#include <metal_stdlib>\nusing namespace metal;\n{POOL_MARK}struct spvRows\n{{\n    uint n;\n    ulong seen;\n    array<texture2d<float>, 1> e;\n}};\nstruct spvBuffers\n{{\n    uint n;\n    uint bias;\n    ulong seen;\n    array<texture_buffer<float>, 1> e;\n}};\nstruct spvPools\n{{\n    constant spvRows* rows;\n    constant spvBuffers* buffers;\n    constant spvBuffers* ubuffers;\n    constant spvBuffers* sbuffers;\n}};\n{ROW_POOL_READ}kernel void main0(constant spvPools* p [[buffer(0)]], device float4* o [[buffer(1)]])\n{{\n{body}\n}}\n"
            )
        };
        let row_used = row("    o[0] = dm_pool_read_1d(p, 0u, uint2(0), 0u);");
        let row_unused = row("    o[0] = float4(0.0);");
        let min = minify_msl(&row_used);
        assert_eq!(min.matches("template<").count(), 2, "{min}"); // the read and the mark it calls
        let min = minify_msl(&row_unused);
        assert_eq!(min.matches("template<").count(), 0, "{min}");
        assert!(
            !min.contains("dm_pool_read_1d") && !min.contains("dm_pool_mark("),
            "{min}"
        );

        // two clauses before one helper, and a `>` that closes no template
        let two = "#include <x>\nstatic inline float dm_dead() { return 0.0; }\ntemplate<typename T>\n template <typename U = vec<float, 2>>\nstatic inline T dm_two(U u) { return T(u.x); }\nfragment float4 main0() { return float4(1.0); }\n";
        assert_eq!(
            minify_msl(two),
            "#include <x>\nfragment float4 main0() { return float4(1.0); }\n"
        );

        // the Metal compiler takes what the minifier writes (Macs with the iOS toolchain only)
        let has_metal = std::process::Command::new("xcrun")
            .args(["--sdk", "iphoneos", "--find", "metal"])
            .output()
            .is_ok_and(|o| o.status.success());
        if !has_metal {
            return;
        }
        for (tag, src) in [
            ("one", &one),
            ("none", &none),
            ("all", &all),
            ("row_used", &row_used),
            ("row_unused", &row_unused),
        ] {
            let base =
                std::env::temp_dir().join(format!("minify_template_{tag}_{}", std::process::id()));
            let (p, air) = (base.with_extension("metal"), base.with_extension("air"));
            std::fs::write(&p, minify_msl(src)).unwrap();
            let res = std::process::Command::new("xcrun")
                .args(["-sdk", "iphoneos", "metal", "-c"])
                .arg(&p)
                .arg("-o")
                .arg(&air)
                .output()
                .unwrap();
            let _ = std::fs::remove_file(&p);
            let _ = std::fs::remove_file(&air);
            assert!(
                res.status.success(),
                "xcrun metal failed for {tag}: {}",
                String::from_utf8_lossy(&res.stderr)
            );
        }
    }

    /// Found by random inputs: a non-ASCII character right before a name.
    #[test]
    fn a_name_after_a_multi_byte_character_is_no_panic() {
        let src = "static inline float é(float x) { return x; }\nstatic inline float édm_a(float x) { return x; }\n";
        let _ = minify_msl(src);
    }
}
