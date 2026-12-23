//! #12 — Shared pipeline list client (`prewarm-filtered-v2`), DISABLED by default.
//!
//! Prepares, validates, deduplicates and merges `pso_user.tsv` pipeline key lists locally.
//! Contains NO game binaries or shader code (keys only), enforces strict anti-saturation limits,
//! and performs ZERO network uploads (uploading requires both upstream-owner and user opt-in).

use std::collections::BTreeSet;

/// Sharing is strictly opt-in and disabled by default; no upload is ever performed automatically.
pub const ENABLED_BY_DEFAULT: bool = false;

/// Wire format compatible with upstream `prewarm-inbox`.
pub const FORMAT_VERSION: &str = "prewarm-filtered-v2";

/// Hard cap per game so a malformed or hostile list cannot saturate device prewarm.
pub const MAX_ENTRIES_PER_GAME: usize = 20_000;

/// Maximum byte length of a single pipeline key line (render/mesh rows reach ~1046 bytes).
const MAX_LINE_BYTES: usize = 2048;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrewarmPackage {
    pub format: &'static str,
    pub game_id: String,
    pub shader_chain: String,
    pub entries: Vec<String>,
    pub dropped_invalid: usize,
    pub truncated: bool,
}

/// Validates a single pipeline manifest row: printable ASCII tokens only, no path traversal,
/// no control chars, bounded length.
pub fn is_valid_pso_row(line: &str) -> bool {
    let t = line.trim();
    if t.is_empty() || t.starts_with('#') || t.len() > MAX_LINE_BYTES {
        return false;
    }
    if t.contains("..") || t.contains('/') || t.contains('\\') {
        return false;
    }
    t.bytes()
        .all(|b| b == b'\t' || b == b' ' || (0x21..=0x7E).contains(&b))
}

/// Filters, validates and deduplicates a `pso_user.tsv` text into a `prewarm-filtered-v2` package.
pub fn build_package(game_id: &str, shader_chain: &str, raw_tsv: &str) -> PrewarmPackage {
    let mut set = BTreeSet::new();
    let mut dropped_invalid = 0usize;
    for raw_line in raw_tsv.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if !is_valid_pso_row(trimmed) {
            dropped_invalid += 1;
            continue;
        }
        set.insert(trimmed.to_string());
    }
    let truncated = set.len() > MAX_ENTRIES_PER_GAME;
    let entries: Vec<String> = set.into_iter().take(MAX_ENTRIES_PER_GAME).collect();
    PrewarmPackage {
        format: FORMAT_VERSION,
        game_id: game_id.to_ascii_uppercase(),
        shader_chain: shader_chain.to_string(),
        entries,
        dropped_invalid,
        truncated,
    }
}

/// Serializes a validated package into the deterministic `prewarm-filtered-v2` text representation.
pub fn serialize(pkg: &PrewarmPackage) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "# format={}\tgame={}\tchain={}\tcount={}\n",
        pkg.format,
        pkg.game_id,
        pkg.shader_chain,
        pkg.entries.len()
    ));
    for e in &pkg.entries {
        out.push_str(e);
        out.push('\n');
    }
    out
}

/// Merges two validated lists for the same game/chain while preserving the anti-saturation cap.
pub fn merge_lists(a: &[String], b: &[String]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for item in a.iter().chain(b.iter()) {
        if is_valid_pso_row(item) {
            set.insert(item.trim().to_string());
        }
    }
    set.into_iter().take(MAX_ENTRIES_PER_GAME).collect()
}

/// Returns whether automatic upload is enabled (always `false` until both upstream owner and user opt in).
pub fn is_upload_enabled() -> bool {
    ENABLED_BY_DEFAULT
}

/// Prepares a serialized upload payload ONLY when `explicit_opt_in` is true AND `policy_enabled` is true.
pub fn prepare_upload_payload_with_policy(
    game_id: &str,
    shader_chain: &str,
    raw_tsv: &str,
    explicit_opt_in: bool,
    policy_enabled: bool,
) -> Option<String> {
    if !explicit_opt_in || !policy_enabled {
        return None;
    }
    let pkg = build_package(game_id, shader_chain, raw_tsv);
    if pkg.entries.is_empty() {
        return None;
    }
    Some(serialize(&pkg))
}

/// Prepares a serialized upload payload ONLY when `explicit_opt_in` is true AND `is_upload_enabled()`.
/// Always returns `None` while `ENABLED_BY_DEFAULT` is false so no network upload can occur.
pub fn prepare_upload_payload(
    game_id: &str,
    shader_chain: &str,
    raw_tsv: &str,
    explicit_opt_in: bool,
) -> Option<String> {
    prepare_upload_payload_with_policy(
        game_id,
        shader_chain,
        raw_tsv,
        explicit_opt_in,
        is_upload_enabled(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_by_default_and_filters_invalid_rows() {
        let raw = "\
# comment\n\
vs_001\tps_002\tRGBA8\n\
vs_001\tps_002\tRGBA8\n\
../etc/passwd\n\
bad\x07control\n\
vs_003\tps_004\tBGRA8\n";
        // Upload preparation is always gated off while sharing is disabled.
        assert!(prepare_upload_payload("0100abcd00001000", "c154", raw, false).is_none());
        assert!(prepare_upload_payload("0100abcd00001000", "c154", raw, true).is_none());
        let pkg = build_package("0100abcd00001000", "c154", raw);
        assert_eq!(pkg.format, FORMAT_VERSION);
        assert_eq!(pkg.game_id, "0100ABCD00001000");
        assert_eq!(pkg.entries.len(), 2);
        assert_eq!(pkg.dropped_invalid, 2);
        assert!(!pkg.truncated);
        let text = serialize(&pkg);
        assert!(text.starts_with("# format=prewarm-filtered-v2\tgame=0100ABCD00001000"));
    }

    #[test]
    fn merge_deduplicates_and_caps() {
        let a = vec!["k1\tRGBA8".into(), "k2\tRGBA8".into()];
        let b = vec!["k2\tRGBA8".into(), "k3\tRGBA8".into(), "../bad".into()];
        let m = merge_lists(&a, &b);
        assert_eq!(m, vec!["k1\tRGBA8", "k2\tRGBA8", "k3\tRGBA8"]);
    }

    #[test]
    fn accepts_render_and_mesh_pipeline_rows_over_512_bytes() {
        let hex864 = "a".repeat(864);
        let hex1024 = "b".repeat(1024);
        let r_row = format!("R\t{hex864}");
        let m_row = format!("M\t0123456789abcdef_b\t{hex1024}");
        assert!(r_row.len() > 512);
        assert!(m_row.len() > 1024);
        assert!(is_valid_pso_row(&r_row));
        assert!(is_valid_pso_row(&m_row));
        let raw = format!("{r_row}\n{m_row}\n");
        let pkg = build_package("0100abcd00001000", "c154", &raw);
        assert_eq!(pkg.entries.len(), 2);
        assert_eq!(pkg.dropped_invalid, 0);
    }
}
