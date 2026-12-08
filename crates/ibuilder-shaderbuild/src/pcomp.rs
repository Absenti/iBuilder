//! Opt-in Pass-as-Compute (`dmsh_pcomp`) eligibility checker and MSL composer.
//!
//! Fuses a fullscreen single-triangle/quad vertex+fragment pass into an 8x8 compute kernel
//! (preserving `SHADER_CHAIN` unchanged when not opted in), using explicit 2x2 quad thread
//! swizzling and `quad_shuffle_xor` with parity sign correction for `dfdx`/`dfdy`/`fwidth`.

use std::collections::BTreeSet;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IneligibleReason {
    VertexUsesStageIn,
    VertexMissingVertexId,
    FragmentUsesDiscard,
    FragmentMultipleColorOutputs,
    FragmentWritesDepth,
    FragmentUsesMsaaTexture,
    FragmentUsesAtomics,
    FragmentUsesReadWriteTexture,
    FragmentUsesUnsupportedBuiltin,
    UnsupportedReturnType,
    MissingFragmentEntry,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PassInfo {
    pub uses_derivatives: bool,
    pub fs_entry: String,
}

/// Replace MSL `//...`, `/*...*/`, and `"..."` with spaces (preserving newlines) so token scans
/// never match inside comments or string literals.
fn mask_comments_and_strings(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            out.extend_from_slice(b"  ");
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                out.push(b' ');
                i += 1;
            }
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            out.extend_from_slice(b"  ");
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                out.push(if bytes[i] == b'\n' { b'\n' } else { b' ' });
                i += 1;
            }
            if i + 1 < bytes.len() {
                out.extend_from_slice(b"  ");
                i += 2;
            }
        } else if bytes[i] == b'"' {
            out.push(b' ');
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    out.extend_from_slice(b"  ");
                    i += 2;
                    continue;
                }
                let c = bytes[i];
                out.push(if c == b'\n' { b'\n' } else { b' ' });
                i += 1;
                if c == b'"' {
                    break;
                }
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| src.to_string())
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn contains_ident(masked: &str, ident: &str) -> bool {
    let bytes = masked.as_bytes();
    let mut start = 0;
    while let Some(pos) = masked[start..].find(ident) {
        let abs = start + pos;
        let left_ok = abs == 0 || !is_ident_char(bytes[abs - 1]);
        let right = abs + ident.len();
        let right_ok = right >= bytes.len() || !is_ident_char(bytes[right]);
        if left_ok && right_ok {
            return true;
        }
        start = abs + ident.len();
    }
    false
}

fn find_keyword_token(masked: &str, kw: &str) -> Option<usize> {
    let bytes = masked.as_bytes();
    let mut start = 0;
    while let Some(pos) = masked[start..].find(kw) {
        let abs = start + pos;
        let left_ok = abs == 0 || !is_ident_char(bytes[abs - 1]);
        let right = abs + kw.len();
        let right_ok = right >= bytes.len() || !is_ident_char(bytes[right]);
        if left_ok && right_ok {
            return Some(abs);
        }
        start = abs + kw.len();
    }
    None
}

fn has_mrt_color_attr(masked: &str) -> bool {
    let bytes = masked.as_bytes();
    let mut start = 0;
    while let Some(pos) = masked[start..].find("color(") {
        let abs = start + pos;
        let left_ok = abs == 0 || !is_ident_char(bytes[abs - 1]);
        if left_ok {
            let after = &masked[abs + "color(".len()..];
            if let Some(close) = after.find(')') {
                let num = after[..close].trim();
                if let Ok(n) = num.parse::<u32>()
                    && n > 0
                {
                    return true;
                }
            }
        }
        start = abs + "color(".len();
    }
    false
}

fn parse_fragment_header(masked: &str) -> Option<(usize, String, String, usize, usize)> {
    let frag_idx = find_keyword_token(masked, "fragment")?;
    let after_frag = &masked[frag_idx..];
    let open_paren_rel = after_frag.find('(')?;
    let sig = after_frag["fragment".len()..open_paren_rel].trim();
    let mut parts = sig.split_whitespace();
    let ret_type = parts.next()?.to_string();
    let fs_entry = parts.next_back()?.to_string();

    let mut depth = 0usize;
    let mut close_paren_rel = None;
    for (idx, ch) in after_frag[open_paren_rel..].char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    close_paren_rel = Some(open_paren_rel + idx);
                    break;
                }
            }
            _ => {}
        }
    }
    let close_paren_rel = close_paren_rel?;
    let open_brace_rel = after_frag[close_paren_rel..]
        .find('{')
        .map(|i| close_paren_rel + i)?;

    // Match the closing '}' of the fragment function body.
    let mut bdepth = 0usize;
    let mut close_brace_rel = None;
    for (idx, ch) in after_frag[open_brace_rel..].char_indices() {
        match ch {
            '{' => bdepth += 1,
            '}' => {
                bdepth -= 1;
                if bdepth == 0 {
                    close_brace_rel = Some(open_brace_rel + idx);
                    break;
                }
            }
            _ => {}
        }
    }
    let close_brace_rel = close_brace_rel?;
    Some((
        frag_idx,
        ret_type,
        fs_entry,
        frag_idx + open_paren_rel,
        frag_idx + close_brace_rel,
    ))
}

pub fn check_eligibility(vs_msl: &str, fs_msl: &str) -> Result<PassInfo, IneligibleReason> {
    let vs = mask_comments_and_strings(vs_msl);
    let fs = mask_comments_and_strings(fs_msl);

    if vs.contains("stage_in") {
        return Err(IneligibleReason::VertexUsesStageIn);
    }
    if !vs.contains("vertex_id") {
        return Err(IneligibleReason::VertexMissingVertexId);
    }
    if contains_ident(&fs, "discard_fragment") {
        return Err(IneligibleReason::FragmentUsesDiscard);
    }
    if has_mrt_color_attr(&fs) {
        return Err(IneligibleReason::FragmentMultipleColorOutputs);
    }
    if fs.contains("depth(") {
        return Err(IneligibleReason::FragmentWritesDepth);
    }
    if contains_ident(&fs, "texture2d_ms") {
        return Err(IneligibleReason::FragmentUsesMsaaTexture);
    }
    if fs.contains("atomic_") {
        return Err(IneligibleReason::FragmentUsesAtomics);
    }
    if fs.contains("access::read_write") || fs.contains("access::write") {
        return Err(IneligibleReason::FragmentUsesReadWriteTexture);
    }
    for unsupported in [
        "front_facing",
        "sample_id",
        "sample_mask",
        "point_coord",
        "barycentric_coord",
    ] {
        if contains_ident(&fs, unsupported) {
            return Err(IneligibleReason::FragmentUsesUnsupportedBuiltin);
        }
    }

    let Some((_, ret_type, fs_entry, _, _)) = parse_fragment_header(&fs) else {
        return Err(IneligibleReason::MissingFragmentEntry);
    };
    if ret_type != "float4" && ret_type != "half4" {
        return Err(IneligibleReason::UnsupportedReturnType);
    }

    let uses_derivatives =
        contains_ident(&fs, "dfdx") || contains_ident(&fs, "dfdy") || contains_ident(&fs, "fwidth");
    Ok(PassInfo {
        uses_derivatives,
        fs_entry,
    })
}

fn split_top_level_params(raw_params: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut paren = 0usize;
    let mut angle = 0usize;
    for ch in raw_params.chars() {
        match ch {
            '(' => {
                paren += 1;
                cur.push(ch);
            }
            ')' => {
                paren = paren.saturating_sub(1);
                cur.push(ch);
            }
            '<' => {
                angle += 1;
                cur.push(ch);
            }
            '>' => {
                angle = angle.saturating_sub(1);
                cur.push(ch);
            }
            ',' if paren == 0 && angle == 0 => {
                let t = cur.trim();
                if !t.is_empty() {
                    out.push(t.to_string());
                }
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }
    let t = cur.trim();
    if !t.is_empty() {
        out.push(t.to_string());
    }
    out
}

fn used_texture_slots(masked_params: &str) -> BTreeSet<u32> {
    let mut used = BTreeSet::new();
    let mut start = 0;
    while let Some(pos) = masked_params[start..].find("texture(") {
        let abs = start + pos + "texture(".len();
        if let Some(close) = masked_params[abs..].find(')')
            && let Ok(n) = masked_params[abs..abs + close].trim().parse::<u32>()
        {
            used.insert(n);
        }
        start = abs;
    }
    used
}

fn pick_free_texture_slot(used: &BTreeSet<u32>) -> u32 {
    for slot in (0..=31).rev() {
        if !used.contains(&slot) {
            return slot;
        }
    }
    31
}

/// Compose an 8x8 compute kernel from an eligible fullscreen fragment shader.
pub fn compose_compute_msl(fs_msl: &str, info: &PassInfo) -> Result<String, IneligibleReason> {
    let masked = mask_comments_and_strings(fs_msl);
    let (frag_idx, _, _, open_paren, close_brace) =
        parse_fragment_header(&masked).ok_or(IneligibleReason::MissingFragmentEntry)?;
    let prefix = &fs_msl[..frag_idx];
    let suffix = &fs_msl[close_brace + 1..];

    let after_open = &masked[open_paren..];
    let mut depth = 0usize;
    let mut close_paren = open_paren;
    for (idx, ch) in after_open.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    close_paren = open_paren + idx;
                    break;
                }
            }
            _ => {}
        }
    }
    let open_brace = masked[close_paren..]
        .find('{')
        .map(|i| close_paren + i)
        .ok_or(IneligibleReason::MissingFragmentEntry)?;

    let raw_params = &fs_msl[open_paren + 1..close_paren];
    let raw_body = &fs_msl[open_brace + 1..close_brace];
    let masked_body = &masked[open_brace + 1..close_brace];

    let mut stage_in_decl: Option<(String, String)> = None; // (Type, name)
    let mut kept_params = Vec::new();
    for pt in split_top_level_params(raw_params) {
        if pt.contains("stage_in") {
            let before_attr = pt.split("[[").next().unwrap_or("").trim();
            let tokens: Vec<&str> = before_attr.split_whitespace().collect();
            if tokens.len() >= 2 {
                stage_in_decl = Some((
                    tokens[tokens.len() - 2].to_string(),
                    tokens[tokens.len() - 1].to_string(),
                ));
            }
        } else if pt.contains("position") && pt.contains("[[") {
            // Standalone [[position]] parameter is synthesized from pcomp_gid if referenced; drop from kernel sig.
        } else {
            kept_params.push(pt);
        }
    }

    let out_slot =
        pick_free_texture_slot(&used_texture_slots(&masked[open_paren + 1..close_paren]));
    kept_params.push(format!(
        "texture2d<float, access::write> pcomp_out [[texture({out_slot})]]"
    ));
    if info.uses_derivatives {
        kept_params.push("uint2 pcomp_tgid [[threadgroup_position_in_grid]]".to_string());
        kept_params.push("uint pcomp_tid [[thread_index_in_threadgroup]]".to_string());
    } else {
        kept_params.push("uint2 pcomp_gid [[thread_position_in_grid]]".to_string());
    }

    let mut out = String::new();
    if !prefix.contains("#include <metal_stdlib>") {
        out.push_str("#include <metal_stdlib>\nusing namespace metal;\n");
    }
    out.push_str(prefix);
    if info.uses_derivatives {
        out.push_str(
            "template <typename T>\n\
             static inline T pcomp_dfdx(T v, uint ql) { T o = quad_shuffle_xor(v, 1); return (ql & 1u) ? (v - o) : (o - v); }\n\
             template <typename T>\n\
             static inline T pcomp_dfdy(T v, uint ql) { T o = quad_shuffle_xor(v, 2); return (ql & 2u) ? (v - o) : (o - v); }\n",
        );
    }

    let mut transformed_body = rewrite_returns_masked(raw_body, masked_body);
    if info.uses_derivatives {
        transformed_body = rewrite_derivative_calls(&transformed_body);
    }

    out.push_str(&format!(
        "kernel void {}_pcomp({}) {{\n",
        info.fs_entry,
        kept_params.join(", ")
    ));
    if info.uses_derivatives {
        out.push_str(
            "    uint pcomp_q = pcomp_tid >> 2u;\n    \
             uint pcomp_ql = pcomp_tid & 3u;\n    \
             uint2 pcomp_gid = pcomp_tgid * 8u + uint2(((pcomp_q & 3u) << 1u) | (pcomp_ql & 1u), ((pcomp_q >> 2u) << 1u) | (pcomp_ql >> 1u));\n    \
             bool pcomp_in_bounds = (pcomp_gid.x < pcomp_out.get_width() && pcomp_gid.y < pcomp_out.get_height());\n",
        );
    } else {
        out.push_str(
            "    if (pcomp_gid.x >= pcomp_out.get_width() || pcomp_gid.y >= pcomp_out.get_height()) return;\n    \
             bool pcomp_in_bounds = true;\n",
        );
    }

    if let Some((ty, name)) = stage_in_decl {
        out.push_str(&format!(
            "    {ty} {name} = {{ float4(float2(pcomp_gid) + 0.5f, 0.0f, 1.0f), (float2(pcomp_gid) + 0.5f) / float2(pcomp_out.get_width(), pcomp_out.get_height()) }};\n"
        ));
    }

    out.push_str(&transformed_body);
    out.push('}');
    out.push_str(suffix);
    Ok(out)
}

fn rewrite_returns_masked(raw_body: &str, masked_body: &str) -> String {
    let bytes = masked_body.as_bytes();
    let mut out = String::with_capacity(raw_body.len() + 64);
    let mut i = 0usize;
    while i < bytes.len() {
        if masked_body[i..].starts_with("return") {
            let left_ok = i == 0 || !is_ident_char(bytes[i - 1]);
            let after = i + "return".len();
            let right_ok =
                after < bytes.len() && (bytes[after].is_ascii_whitespace() || bytes[after] == b'(');
            if left_ok
                && right_ok
                && let Some(semi_rel) = masked_body[after..].find(';')
            {
                let expr = raw_body[after..after + semi_rel].trim();
                out.push_str(&format!(
                    "{{ if (pcomp_in_bounds) pcomp_out.write(float4({expr}), pcomp_gid); return; }}"
                ));
                i = after + semi_rel + 1;
                continue;
            }
        }
        let ch = raw_body[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn rewrite_derivative_calls(src: &str) -> String {
    let masked = mask_comments_and_strings(src);
    let bytes = masked.as_bytes();
    let mut out = String::with_capacity(src.len() + 64);
    let mut i = 0usize;
    while i < bytes.len() {
        let mut handled = false;
        for (tok, helper) in [
            ("dfdx(", "pcomp_dfdx"),
            ("dfdy(", "pcomp_dfdy"),
            ("fwidth(", "fwidth"),
        ] {
            if masked[i..].starts_with(tok) && (i == 0 || !is_ident_char(bytes[i - 1])) {
                let open = i + tok.len() - 1;
                let mut depth = 0usize;
                let mut close = None;
                for (rel, ch) in masked[open..].char_indices() {
                    match ch {
                        '(' => depth += 1,
                        ')' => {
                            depth -= 1;
                            if depth == 0 {
                                close = Some(open + rel);
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(cl) = close {
                    let arg = rewrite_derivative_calls(&src[open + 1..cl]);
                    if helper == "fwidth" {
                        out.push_str(&format!(
                            "(abs(pcomp_dfdx(({arg}), pcomp_ql)) + abs(pcomp_dfdy(({arg}), pcomp_ql)))"
                        ));
                    } else {
                        out.push_str(&format!("{helper}(({arg}), pcomp_ql)"));
                    }
                    i = cl + 1;
                    handled = true;
                    break;
                }
            }
        }
        if !handled {
            let ch = src[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    const FULLSCREEN_VS: &str = r#"
#include <metal_stdlib>
using namespace metal;
struct V { float4 p [[position]]; float2 uv; };
vertex V vs(uint id [[vertex_id]]) {
    float2 uv = float2((id << 1) & 2, id & 2);
    V o; o.p = float4(uv * float2(2, -2) + float2(-1, 1), 0, 1); o.uv = uv; return o;
}
"#;

    #[test]
    fn fuses_eligible_pairs_and_compiles_with_metal() {
        // 1. Plain blit with access::sample + [[texture(31)]] collision + braceless if/else + trailing helper
        let fs_plain = r#"
#include <metal_stdlib>
using namespace metal;
struct V { float4 p [[position]]; float2 uv; };
fragment float4 fs_blit(V in [[stage_in]], texture2d<float, access::sample> t [[texture(31)]], sampler s [[sampler(0)]]) {
    // return inside comment should stay untouched
    if (in.uv.x < 0.5f) return t.sample(s, in.uv); else return float4(0.0f);
}
static inline float4 trailing_helper(float4 x) { return x; }
"#;
        // 2. Quad derivatives + fwidth
        let fs_deriv = r#"
#include <metal_stdlib>
using namespace metal;
struct V { float4 p [[position]]; float2 uv; };
fragment float4 fs_grad(V in [[stage_in]], texture2d<float> t [[texture(0)]], sampler s [[sampler(0)]]) {
    float2 dx = dfdx(in.uv);
    float2 dy = dfdy(in.uv);
    float fw = fwidth(in.uv.x);
    return float4(dx.x, dy.y, fw, 1.0f);
}
"#;
        let info1 = check_eligibility(FULLSCREEN_VS, fs_plain).unwrap();
        assert!(!info1.uses_derivatives);
        let msl1 = compose_compute_msl(fs_plain, &info1).unwrap();
        assert!(msl1.contains("kernel void fs_blit_pcomp("));
        assert!(msl1.contains("[[texture(30)]]")); // avoided [[texture(31)]] collision!
        assert!(msl1.contains("static inline float4 trailing_helper(float4 x) { return x; }"));

        let info2 = check_eligibility(FULLSCREEN_VS, fs_deriv).unwrap();
        assert!(info2.uses_derivatives);
        let msl2 = compose_compute_msl(fs_deriv, &info2).unwrap();
        assert!(msl2.contains("quad_shuffle_xor"));
        assert!(msl2.contains("pcomp_dfdx("));
        assert!(msl2.contains("pcomp_dfdy("));

        if let Ok(out) = Command::new("xcrun")
            .args(["--sdk", "iphoneos", "--find", "metal"])
            .output()
            && out.status.success()
        {
            for (tag, src) in [("plain", &msl1), ("deriv", &msl2)] {
                let p = std::env::temp_dir().join(format!("pcomp_test_{tag}.metal"));
                let air = std::env::temp_dir().join(format!("pcomp_test_{tag}.air"));
                std::fs::write(&p, src).unwrap();
                let res = Command::new("xcrun")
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
    }

    #[test]
    fn rejects_ineligible_passes_matrix() {
        let bad_vs = "vertex float4 vs(float4 p [[stage_in]]) { return p; }";
        let ok_fs = "fragment float4 fs(V in [[stage_in]]) { return float4(1); }";
        assert_eq!(
            check_eligibility(bad_vs, ok_fs),
            Err(IneligibleReason::VertexUsesStageIn)
        );

        let no_vid_vs = "vertex float4 vs() { return float4(0); }";
        assert_eq!(
            check_eligibility(no_vid_vs, ok_fs),
            Err(IneligibleReason::VertexMissingVertexId)
        );

        let cases = [
            (
                "fragment float4 fs() { discard_fragment(); return float4(0); }",
                IneligibleReason::FragmentUsesDiscard,
            ),
            (
                "struct O { float4 a [[color(0)]]; float4 b [[color(3)]]; }; fragment O fs() { return {}; }",
                IneligibleReason::FragmentMultipleColorOutputs,
            ),
            (
                "struct O { float4 a [[color(0)]]; float d [[depth(any)]]; }; fragment O fs() { return {}; }",
                IneligibleReason::FragmentWritesDepth,
            ),
            (
                "fragment float4 fs(texture2d_ms<float> t [[texture(0)]]) { return float4(0); }",
                IneligibleReason::FragmentUsesMsaaTexture,
            ),
            (
                "fragment float4 fs(device atomic_uint *a [[buffer(0)]]) { return float4(0); }",
                IneligibleReason::FragmentUsesAtomics,
            ),
            (
                "fragment float4 fs(texture2d<float, access::read_write> t [[texture(0)]]) { return float4(0); }",
                IneligibleReason::FragmentUsesReadWriteTexture,
            ),
            (
                "fragment float4 fs(bool ff [[front_facing]]) { return float4(0); }",
                IneligibleReason::FragmentUsesUnsupportedBuiltin,
            ),
            (
                "struct S { float4 c [[color(0)]]; }; fragment S fs() { return {}; }",
                IneligibleReason::UnsupportedReturnType,
            ),
        ];
        for (fs, want) in cases {
            assert_eq!(check_eligibility(FULLSCREEN_VS, fs), Err(want));
        }
    }
}
