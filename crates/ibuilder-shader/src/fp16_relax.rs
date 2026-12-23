//! #24 — Opt-in FP16 (`half`) precision relaxation for Apple Silicon fragment shaders.
//!
//! Strictly opt-in (`ENABLED_BY_DEFAULT = false`, controlled by `DM_SHADER_FP16=1`).
//! On Apple Silicon GPUs, `half` (FP16) ALU runs up to 2x faster than `float` and uses half the
//! register file, improving threadgroup occupancy on heavy Switch fragment shaders.
//! To avoid visual artifacts (banding, shadow acne, bit-packing corruption), shaders that write
//! depth, use atomics, or perform `as_type` float/int bit-casts are left untouched.

/// Always opt-in until validated per game with the visual diff bench.
pub const ENABLED_BY_DEFAULT: bool = false;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fp16Options {
    pub enabled: bool,
    /// When true, skips shaders that use `dfdx`/`dfdy` screen-space derivatives.
    pub skip_derivatives: bool,
}

impl Default for Fp16Options {
    fn default() -> Self {
        Self {
            enabled: ENABLED_BY_DEFAULT,
            skip_derivatives: true,
        }
    }
}

impl Fp16Options {
    /// Reads `DM_SHADER_FP16=1` from the environment (strictly opt-in, default OFF).
    pub fn from_env() -> Self {
        let enabled = std::env::var("DM_SHADER_FP16")
            .map(|v| v == "1")
            .unwrap_or(ENABLED_BY_DEFAULT);
        Self {
            enabled,
            skip_derivatives: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelaxReport {
    pub msl: String,
    pub applied: bool,
    pub relaxed_lines: usize,
    pub skip_reason: Option<&'static str>,
}

fn line_has_fragment_kw(line: &str) -> bool {
    let code = match line.find("//") {
        Some(pos) => &line[..pos],
        None => line,
    };
    let bytes = code.as_bytes();
    let mut from = 0;
    while let Some(rel) = code[from..].find("fragment") {
        let start = from + rel;
        let end = start + "fragment".len();
        let before_ok =
            start == 0 || !(bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_');
        let after_ok = end < bytes.len() && bytes[end].is_ascii_whitespace();
        if before_ok && after_ok {
            return true;
        }
        from = start + 1;
    }
    false
}

/// Returns `Err(reason)` when a shader is unsafe to relax to FP16.
pub fn check_safe_fragment(msl: &str, opts: Fp16Options) -> Result<(), &'static str> {
    if !opts.enabled {
        return Err("disabled");
    }
    if !msl.lines().any(line_has_fragment_kw) {
        return Err("not_fragment");
    }
    if msl.contains("[[depth(") {
        return Err("writes_depth");
    }
    if msl.contains("atomic_") {
        return Err("uses_atomics");
    }
    if msl.contains("as_type<uint") || msl.contains("as_type<int") || msl.contains("as_type<float")
    {
        return Err("uses_bitcast");
    }
    if opts.skip_derivatives && (msl.contains("dfdx(") || msl.contains("dfdy(")) {
        return Err("uses_derivatives");
    }
    Ok(())
}

/// Returns true if a local variable declaration line is a safe color/lighting temporary to relax.
fn is_safe_local_float_decl(line: &str) -> bool {
    let t = line.trim_start();
    let starts_float =
        t.starts_with("float4 ") || t.starts_with("float3 ") || t.starts_with("float2 ");
    if !starts_float {
        return false;
    }
    // Never touch function signatures, struct fields, buffer/texture pointers, or position/depth vars.
    let lower = t.to_ascii_lowercase();
    for forbidden in [
        "[[",
        "device ",
        "constant ",
        "threadgroup ",
        "pos",
        "depth",
        "coord",
        "clip",
        "proj",
        "world",
        "ndc",
        "matrix",
        "inv",
        "z_",
        "_z",
        "main0",
        "(",
    ] {
        // Allow `float4(...)` constructor on the RHS, only block `(` before `=`.
        if forbidden == "(" {
            if let Some(eq) = t.find('=') {
                if t[..eq].contains('(') {
                    return false;
                }
            } else {
                return false;
            }
        } else if lower.contains(forbidden) {
            return false;
        }
    }
    // Must be a simple `floatN name = expr;` local statement.
    t.contains('=') && t.trim_end().ends_with(';')
}

/// Extracts the identifier name from a simple `floatN name = expr;` declaration.
fn decl_var_name(trimmed: &str) -> Option<(&'static str, &'static str, &str)> {
    let (float_ty, half_ty, rest) = if let Some(r) = trimmed.strip_prefix("float4 ") {
        ("float4", "half4", r)
    } else if let Some(r) = trimmed.strip_prefix("float3 ") {
        ("float3", "half3", r)
    } else {
        let r = trimmed.strip_prefix("float2 ")?;
        ("float2", "half2", r)
    };
    let eq = rest.find('=')?;
    let name = rest[..eq].trim();
    if !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        Some((float_ty, half_ty, name))
    } else {
        None
    }
}

/// Checks that every occurrence of `var` in `subsequent_lines` is explicitly wrapped in
/// `floatN(var)` or `halfN(var)` (or is an unused temporary), so changing `var`'s storage type
/// from `floatN` to `halfN` never causes MSL overload ambiguity with `float` functions/literals.
fn all_subsequent_uses_explicitly_cast(
    subsequent_lines: &[&str],
    var: &str,
    float_ty: &str,
    half_ty: &str,
) -> bool {
    let f_cast = format!("{float_ty}({var})");
    let h_cast = format!("{half_ty}({var})");
    for line in subsequent_lines {
        let mut rest = *line;
        while let Some(pos) = rest.find(var) {
            let before_ok = pos == 0
                || !rest.as_bytes()[pos - 1].is_ascii_alphanumeric()
                    && rest.as_bytes()[pos - 1] != b'_';
            let after_idx = pos + var.len();
            let after_ok = after_idx == rest.len()
                || !rest.as_bytes()[after_idx].is_ascii_alphanumeric()
                    && rest.as_bytes()[after_idx] != b'_';
            if before_ok && after_ok {
                let prefix = &rest[..pos];
                let suffix = &rest[after_idx..];
                let is_f = prefix.ends_with(&format!("{float_ty}(")) && suffix.starts_with(')');
                let is_h = prefix.ends_with(&format!("{half_ty}(")) && suffix.starts_with(')');
                if !is_f && !is_h && !rest.contains(&f_cast) && !rest.contains(&h_cast) {
                    return false;
                }
                if !is_f && !is_h {
                    return false;
                }
            }
            rest = &rest[after_idx..];
        }
    }
    true
}

/// Relaxes safe local `float4`/`float3`/`float2` temporaries in a fragment shader to `half4`/`half3`/`half2`.
/// Only relaxes locals whose subsequent uses are explicitly cast (`floatN(x)` / `halfN(x)`) so the
/// resulting MSL always compiles cleanly with `metal -c`.
/// When disabled or unsafe, returns the input MSL byte-for-byte unchanged.
pub fn relax_fragment_msl(msl: &str, opts: Fp16Options) -> RelaxReport {
    if let Err(reason) = check_safe_fragment(msl, opts) {
        return RelaxReport {
            msl: msl.to_string(),
            applied: false,
            relaxed_lines: 0,
            skip_reason: Some(reason),
        };
    }

    let lines: Vec<&str> = msl.split_inclusive('\n').collect();
    let mut out = String::with_capacity(msl.len());
    let mut relaxed_lines = 0usize;
    let mut in_body = false;

    for (idx, line) in lines.iter().enumerate() {
        if line_has_fragment_kw(line) {
            in_body = true;
        }
        let trimmed = line.trim_start();
        if in_body
            && is_safe_local_float_decl(line)
            && let Some((float_ty, half_ty, var_name)) = decl_var_name(trimmed)
            && all_subsequent_uses_explicitly_cast(&lines[idx + 1..], var_name, float_ty, half_ty)
        {
            let trimmed_start = line.len() - trimmed.len();
            let indent = &line[..trimmed_start];
            let rest = trimmed.strip_prefix(float_ty).unwrap_or(trimmed);
            let replaced = format!("{indent}{half_ty}{rest}");
            // Cast RHS to the half vector type to avoid implicit float->half narrowing warnings.
            let final_line = if let Some(eq) = replaced.find(" = ") {
                let lhs = &replaced[..eq + 3];
                let rhs = replaced[eq + 3..]
                    .trim_end()
                    .trim_end_matches(';')
                    .trim_end();
                let suffix = if replaced.ends_with("\r\n") {
                    ";\r\n"
                } else if replaced.ends_with('\n') {
                    ";\n"
                } else {
                    ";"
                };
                format!("{lhs}{half_ty}({rhs}){suffix}")
            } else {
                replaced
            };
            out.push_str(&final_line);
            relaxed_lines += 1;
        } else {
            out.push_str(line);
        }
    }

    RelaxReport {
        msl: out,
        applied: relaxed_lines > 0,
        relaxed_lines,
        skip_reason: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_by_default_and_skips_unsafe_shaders() {
        let ps = "fragment float4 main0() {\n    float4 color = float4(1.0);\n    return float4(color);\n}\n";
        let def = relax_fragment_msl(ps, Fp16Options::default());
        assert!(!def.applied);
        assert_eq!(def.skip_reason, Some("disabled"));
        assert_eq!(def.msl, ps);

        let depth_ps =
            "fragment Out main0() { float d [[depth(any)]]; float4 color = float4(1.0); }\n";
        let on = Fp16Options {
            enabled: true,
            skip_derivatives: true,
        };
        let r = relax_fragment_msl(depth_ps, on);
        assert!(!r.applied);
        assert_eq!(r.skip_reason, Some("writes_depth"));

        let vs = "vertex float4 main0() {\n    float4 color = float4(1.0);\n    return color;\n}\n";
        let rv = relax_fragment_msl(vs, on);
        assert!(!rv.applied);
        assert_eq!(rv.skip_reason, Some("not_fragment"));
    }

    #[test]
    fn relaxes_safe_color_temps_and_preserves_positions() {
        let ps = "\
fragment float4 main0() {\n\
    float4 world_pos = float4(0.0);\n\
    float4 albedo = float4(0.8, 0.4, 0.2, 1.0);\n\
    float3 light = float3(1.0, 1.0, 1.0);\n\
    return float4(albedo) + world_pos;\n\
}\n";
        let on = Fp16Options {
            enabled: true,
            skip_derivatives: true,
        };
        let r = relax_fragment_msl(ps, on);
        assert!(r.applied);
        assert_eq!(r.relaxed_lines, 2);
        assert!(r.msl.contains("float4 world_pos = float4(0.0);"));
        assert!(
            r.msl
                .contains("half4 albedo = half4(float4(0.8, 0.4, 0.2, 1.0));")
        );
        assert!(
            r.msl
                .contains("half3 light = half3(float3(1.0, 1.0, 1.0));")
        );
    }
}
