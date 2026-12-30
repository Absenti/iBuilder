//! Phase 0 audit tool for the on-device `.metallib` (AIR) compiler project (`docs/PLAN-ONDEVICE-AIR-COMPILER.md`).
//!
//! Analyzes both SPIR-V binary modules (`.spv`) and translated Metal Shading Language sources
//! (`.metal` files or `DMROMFS1` `b-<chain>.img` packs) without any external dependencies, producing
//! opcode/feature frequencies, size percentiles, >1 MiB compiler-risk outliers, and estimated
//! coverage across the planned AIR compiler tiers.

use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::os::unix::fs::FileExt;
use std::path::Path;

const SPIRV_MAGIC: u32 = 0x0723_0203;
const DMROMFS1_MAGIC: &[u8; 8] = b"DMROMFS1";

/// Planned AIR compiler implementation tier for a shader.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum EligibilityTier {
    /// Phase 2: Vertex/Fragment using 32-bit types, basic textures, and direct/arg-buffer bindings.
    Tier1CoreGraphics,
    /// Phase 3: Vertex/Fragment using fp16, int8/16/64, matrices, function calls, spec constants, or subgroups.
    Tier2SwitchGraphics,
    /// Phase 4: Compute kernels (`GLCompute` / `kernel`) including `threadgroup` memory and atomics.
    Tier3Compute,
    /// Remains on `.metal` fallback (Geometry, Tessellation, Mesh/Task, fp64, or unsupported model).
    FallbackMetal,
}

impl EligibilityTier {
    pub fn label(self) -> &'static str {
        match self {
            Self::Tier1CoreGraphics => "Phase 2 (Core Graphics)",
            Self::Tier2SwitchGraphics => "Phase 3 (Switch Graphics)",
            Self::Tier3Compute => "Phase 4 (Compute)",
            Self::FallbackMetal => "Fallback (.metal)",
        }
    }
}

/// Per-shader audit result for a SPIR-V binary module.
#[derive(Debug, Clone)]
pub struct SpvShaderReport {
    pub name: String,
    pub bytes: usize,
    pub execution_models: Vec<String>,
    pub entry_point_count: usize,
    pub opcodes: BTreeMap<u16, u64>,
    pub glsl_ext_ops: BTreeMap<u32, u64>,
    pub features: SpvFeatures,
    pub tier: EligibilityTier,
}

/// SPIR-V features relevant to AIR lowering.
#[derive(Debug, Clone, Default)]
pub struct SpvFeatures {
    pub fp16: bool,
    pub fp64: bool,
    pub int8: bool,
    pub int16: bool,
    pub int64: bool,
    pub matrices: bool,
    pub storage_image: bool,
    pub image_write: bool,
    pub image_fetch: bool,
    pub spec_constants: bool,
    pub function_calls: bool,
    pub workgroup_mem: bool,
    pub atomics: bool,
    pub subgroups: bool,
    pub descriptor_arrays: bool,
    pub barycentrics: bool,
}

/// Per-shader audit result for an MSL source (`.metal`).
#[derive(Debug, Clone)]
pub struct MslShaderReport {
    pub name: String,
    pub stage: String,
    pub bytes: usize,
    pub lines: usize,
    pub features: MslFeatures,
    pub tier: EligibilityTier,
}

/// MSL / `nxnative` post-rewrite features observed in `.metal` sources.
#[derive(Debug, Clone, Default)]
pub struct MslFeatures {
    pub function_constant: bool,
    pub dm_body_main0: bool,
    pub main0_z: bool,
    pub main0_u: bool,
    pub main0_f: bool,
    pub main0_a: bool,
    pub main0_l: bool,
    pub vertex_value: bool,
    pub half_types: bool,
    pub int16_or_8: bool,
    pub int64_types: bool,
    pub spv_unsafe_array: bool,
    pub spv_descriptor_set_buffer: bool,
    pub threadgroup_mem: bool,
    pub discard_fragment: bool,
    pub simd_groups: bool,
    pub atomics: bool,
    pub metalwa: bool,
    pub storage_write: bool,
    pub matrices: bool,
}

/// Aggregated audit summary across all scanned SPIR-V and MSL inputs.
#[derive(Debug, Clone, Default)]
pub struct AuditSummary {
    pub spv_reports: Vec<SpvShaderReport>,
    pub msl_reports: Vec<MslShaderReport>,
    pub errors: Vec<String>,
}

/// Reads and audits a single SPIR-V binary module.
pub fn audit_spv_bytes(name: &str, data: &[u8]) -> Result<SpvShaderReport, String> {
    if data.len() < 20 || !data.len().is_multiple_of(4) {
        return Err(format!(
            "{name}: invalid SPIR-V byte length ({})",
            data.len()
        ));
    }
    let words: Vec<u32> = data
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    if words[0] != SPIRV_MAGIC {
        return Err(format!(
            "{name}: invalid SPIR-V magic 0x{:08x} (expected 0x{SPIRV_MAGIC:08x})",
            words[0]
        ));
    }

    let mut execution_models = Vec::new();
    let mut opcodes: BTreeMap<u16, u64> = BTreeMap::new();
    let mut glsl_ext_ops: BTreeMap<u32, u64> = BTreeMap::new();
    let mut glsl_ext_ids: HashSet<u32> = HashSet::new();
    let mut features = SpvFeatures::default();

    let mut i = 5usize;
    while i < words.len() {
        let head = words[i];
        let wc = (head >> 16) as usize;
        let op = (head & 0xffff) as u16;
        if wc == 0 || i + wc > words.len() {
            return Err(format!("{name}: truncated SPIR-V instruction at word {i}"));
        }
        let ins = &words[i..i + wc];
        *opcodes.entry(op).or_insert(0) += 1;

        match op {
            // OpExtInstImport (11): result_id, name_str...
            11 if ins.len() >= 3 => {
                if decode_spv_string(&ins[2..]) == "GLSL.std.450" {
                    glsl_ext_ids.insert(ins[1]);
                }
            }
            // OpExtInst (12): result_type, result_id, set, instruction, ...
            12 if ins.len() >= 5 => {
                if glsl_ext_ids.contains(&ins[3]) {
                    *glsl_ext_ops.entry(ins[4]).or_insert(0) += 1;
                }
            }
            // OpEntryPoint (15): exec_model, entry_id, name...
            15 if ins.len() >= 4 => {
                execution_models.push(exec_model_name(ins[1]).to_string());
            }
            // OpCapability (17): capability
            17 if ins.len() >= 2 => {
                if ins[1] == 5302 {
                    features.descriptor_arrays = true;
                }
            }
            // OpTypeInt (21): id, width, signedness
            21 if ins.len() >= 3 => match ins[2] {
                8 => features.int8 = true,
                16 => features.int16 = true,
                64 => features.int64 = true,
                _ => {}
            },
            // OpTypeFloat (22): id, width
            22 if ins.len() >= 3 => match ins[2] {
                16 => features.fp16 = true,
                64 => features.fp64 = true,
                _ => {}
            },
            // OpTypeMatrix (24)
            24 => features.matrices = true,
            // OpTypeImage (25): id, sampled_type, dim, depth, arrayed, ms, sampled, ...
            25 if ins.len() >= 8 => {
                if ins[7] == 2 {
                    features.storage_image = true;
                }
            }
            // OpTypeRuntimeArray (29)
            29 => features.descriptor_arrays = true,
            // Spec constants (48..=52)
            48..=52 => features.spec_constants = true,
            // OpFunctionCall (57)
            57 => features.function_calls = true,
            // OpVariable (59): type, id, storage_class
            59 if ins.len() >= 4 => {
                if ins[3] == 4 {
                    features.workgroup_mem = true;
                }
            }
            // OpDecorate (71): target, decoration, ...
            71 if ins.len() >= 4 => {
                // BuiltIn (11): BaryCoordKHR (5286) / BaryCoordNoPerspKHR (5287)
                if ins[2] == 11 && (ins[3] == 5286 || ins[3] == 5287) {
                    features.barycentrics = true;
                }
            }
            // OpImageFetch (95)
            95 => features.image_fetch = true,
            // OpImageWrite (99)
            99 => features.image_write = true,
            // Atomics (227..=244) and OpAtomicFAddEXT (6035)
            227..=244 | 6035 => features.atomics = true,
            // GroupNonUniform / Group ops (333..=366)
            333..=366 => features.subgroups = true,
            _ => {}
        }

        i += wc;
    }

    let entry_point_count = execution_models.len();
    let tier = classify_spv(&execution_models, &features);

    Ok(SpvShaderReport {
        name: name.to_string(),
        bytes: data.len(),
        execution_models,
        entry_point_count,
        opcodes,
        glsl_ext_ops,
        features,
        tier,
    })
}

fn classify_spv(models: &[String], f: &SpvFeatures) -> EligibilityTier {
    if models.is_empty() || f.fp64 {
        return EligibilityTier::FallbackMetal;
    }
    let has_unsupported_stage = models
        .iter()
        .any(|m| !matches!(m.as_str(), "Vertex" | "Fragment" | "GLCompute"));
    if has_unsupported_stage {
        return EligibilityTier::FallbackMetal;
    }
    if models.iter().any(|m| m == "GLCompute") {
        return EligibilityTier::Tier3Compute;
    }
    let needs_tier2 = f.fp16
        || f.int8
        || f.int16
        || f.int64
        || f.matrices
        || f.storage_image
        || f.image_write
        || f.image_fetch
        || f.spec_constants
        || f.function_calls
        || f.subgroups
        || f.descriptor_arrays
        || f.barycentrics
        || models.len() > 1;
    if needs_tier2 {
        EligibilityTier::Tier2SwitchGraphics
    } else {
        EligibilityTier::Tier1CoreGraphics
    }
}

/// Audits an MSL `.metal` source string.
pub fn audit_msl_text(name: &str, src: &str) -> MslShaderReport {
    let stage = if src.contains("kernel ") {
        "compute"
    } else if src.contains("fragment ") {
        "fragment"
    } else if src.contains("vertex ") {
        "vertex"
    } else {
        "unknown"
    }
    .to_string();

    let features = MslFeatures {
        function_constant: src.contains("function_constant"),
        dm_body_main0: src.contains("dm_body_main0("),
        main0_z: src.contains("main0_z("),
        main0_u: src.contains("main0_u("),
        main0_f: src.contains("main0_f("),
        main0_a: src.contains("main0_a("),
        main0_l: src.contains("main0_l("),
        vertex_value: src.contains("vertex_value<"),
        half_types: contains_any_word(src, &["half", "half2", "half3", "half4"]),
        int16_or_8: contains_any_word(src, &["short", "ushort", "char", "uchar"]),
        int64_types: contains_any_word(src, &["long", "ulong"]),
        spv_unsafe_array: src.contains("spvUnsafeArray"),
        spv_descriptor_set_buffer: src.contains("spvDescriptorSetBuffer"),
        threadgroup_mem: src.contains("threadgroup "),
        discard_fragment: src.contains("discard_fragment("),
        simd_groups: src.contains("simd_"),
        atomics: src.contains("atomic_"),
        metalwa: src.contains("// dmsh_metalwa:"),
        storage_write: src.contains(".write("),
        matrices: contains_any_word(
            src,
            &["float2x2", "float3x3", "float4x4", "float3x4", "float4x3"],
        ),
    };

    let tier = classify_msl(&stage, &features);

    MslShaderReport {
        name: name.to_string(),
        stage,
        bytes: src.len(),
        lines: src.lines().count(),
        features,
        tier,
    }
}

fn classify_msl(stage: &str, f: &MslFeatures) -> EligibilityTier {
    match stage {
        "compute" => EligibilityTier::Tier3Compute,
        "vertex" | "fragment" => {
            if f.vertex_value {
                return EligibilityTier::FallbackMetal;
            }
            let needs_tier2 = f.half_types
                || f.int16_or_8
                || f.int64_types
                || f.matrices
                || f.storage_write
                || f.simd_groups
                || f.dm_body_main0
                || f.main0_z
                || f.main0_u
                || f.main0_f
                || f.main0_a
                || f.main0_l
                || f.function_constant
                || f.metalwa;
            if needs_tier2 {
                EligibilityTier::Tier2SwitchGraphics
            } else {
                EligibilityTier::Tier1CoreGraphics
            }
        }
        _ => EligibilityTier::FallbackMetal,
    }
}

fn contains_any_word(haystack: &str, needles: &[&str]) -> bool {
    let b = haystack.as_bytes();
    for needle in needles {
        let nb = needle.as_bytes();
        let mut from = 0usize;
        while let Some(rel) = haystack[from..].find(needle) {
            let idx = from + rel;
            let left_ok = idx == 0 || !is_ident(b[idx - 1]);
            let right_idx = idx + nb.len();
            let right_ok = right_idx >= b.len() || !is_ident(b[right_idx]);
            if left_ok && right_ok {
                return true;
            }
            from = idx + nb.len();
        }
    }
    false
}

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// Reads all `.metal` entries from a `DMROMFS1` archive (`b-<chain>.img`).
pub fn read_dmromfs1_metal_entries(path: &Path) -> Result<Vec<(String, String)>, String> {
    let f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let len = f
        .metadata()
        .map_err(|e| format!("{}: {e}", path.display()))?
        .len();
    if len < 32 {
        return Err(format!("{}: file too small for DMROMFS1", path.display()));
    }
    let mut head = [0u8; 32];
    f.read_exact_at(&mut head, 0)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if &head[..8] != DMROMFS1_MAGIC {
        return Err(format!("{}: not a DMROMFS1 archive", path.display()));
    }
    let ioff = u64::from_le_bytes(head[8..16].try_into().unwrap());
    let isz = u64::from_le_bytes(head[16..24].try_into().unwrap());
    let n = u64::from_le_bytes(head[24..32].try_into().unwrap());
    const MAX_INDEX: u64 = 128 << 20;
    if ioff < 32
        || !(1..=4_000_000).contains(&n)
        || isz > MAX_INDEX
        || ioff as u128 + isz as u128 > len as u128
        || (n as u128) * 24 > isz as u128
    {
        return Err(format!(
            "{}: invalid DMROMFS1 header bounds",
            path.display()
        ));
    }

    let mut index = vec![0u8; isz as usize];
    f.read_exact_at(&mut index, ioff)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let pool = n as usize * 24;
    let first = u64::from_le_bytes(index[0..8].try_into().unwrap());
    let count = u64::from_le_bytes(index[8..16].try_into().unwrap());
    if first as u128 + count as u128 > n as u128 {
        return Err(format!("{}: invalid root span", path.display()));
    }

    let mut out = Vec::new();
    for i in first..first + count {
        let e = i as usize * 24;
        let off = u64::from_le_bytes(index[e..e + 8].try_into().unwrap());
        let sz = u64::from_le_bytes(index[e + 8..e + 16].try_into().unwrap());
        let name_at = u32::from_le_bytes(index[e + 16..e + 20].try_into().unwrap()) as usize;
        let name_len = u16::from_le_bytes(index[e + 20..e + 22].try_into().unwrap()) as usize;
        if index[e + 22] != 1 {
            continue;
        }
        if pool + name_at + name_len > index.len()
            || off as u128 + sz as u128 > len as u128
            || sz > (64 << 20)
        {
            return Err(format!("{}: corrupt entry {i}", path.display()));
        }
        let name =
            String::from_utf8_lossy(&index[pool + name_at..pool + name_at + name_len]).into_owned();
        if !name.ends_with(".metal") {
            continue;
        }
        let mut buf = vec![0u8; sz as usize];
        f.read_exact_at(&mut buf, off)
            .map_err(|err| format!("{}: {err}", path.display()))?;
        let buf =
            ibuilder_libpack::plain(buf).map_err(|err| format!("{}: {err}", path.display()))?;
        out.push((name, String::from_utf8_lossy(&buf).into_owned()));
    }
    Ok(out)
}

impl AuditSummary {
    /// Audits a file (`.spv`, `.metal`, or `b-*.img`) or recursively walks a directory.
    pub fn scan_path(&mut self, path: &Path) {
        if path.is_dir() {
            let mut entries: Vec<_> = match fs::read_dir(path) {
                Ok(rd) => rd.flatten().map(|e| e.path()).collect(),
                Err(e) => {
                    self.errors.push(format!("{}: {e}", path.display()));
                    return;
                }
            };
            entries.sort();
            for p in entries {
                self.scan_path(&p);
            }
            return;
        }

        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let name = path.display().to_string();

        match ext.as_str() {
            "spv" => match fs::read(path) {
                Ok(bytes) => match audit_spv_bytes(&name, &bytes) {
                    Ok(rep) => self.spv_reports.push(rep),
                    Err(e) => self.errors.push(e),
                },
                Err(e) => self.errors.push(format!("{name}: {e}")),
            },
            "metal" => match fs::read_to_string(path) {
                Ok(src) => self.msl_reports.push(audit_msl_text(&name, &src)),
                Err(e) => self.errors.push(format!("{name}: {e}")),
            },
            "img" => match read_dmromfs1_metal_entries(path) {
                Ok(items) => {
                    for (entry_name, src) in items {
                        self.msl_reports.push(audit_msl_text(&entry_name, &src));
                    }
                }
                Err(e) => self.errors.push(e),
            },
            _ => {}
        }
    }

    pub fn format_markdown(&self, top_n: usize) -> String {
        let mut out = String::new();
        out.push_str("# Phase 0 — Audit AIR (`air_audit`)\n\n");
        out.push_str(&format!(
            "- **Modules SPIR-V (`.spv`) :** {}\n- **Sources Metal (`.metal`) :** {}\n- **Erreurs de lecture :** {}\n\n",
            self.spv_reports.len(),
            self.msl_reports.len(),
            self.errors.len()
        ));

        if !self.spv_reports.is_empty() {
            out.push_str(&self.format_spv_section(top_n));
        }
        if !self.msl_reports.is_empty() {
            out.push_str(&self.format_msl_section(top_n));
        }
        if !self.errors.is_empty() {
            out.push_str("## Erreurs\n");
            for e in self.errors.iter().take(20) {
                out.push_str(&format!("- `{e}`\n"));
            }
        }
        out
    }

    fn format_spv_section(&self, top_n: usize) -> String {
        let mut s = String::new();
        let total = self.spv_reports.len();
        let mut tiers: BTreeMap<EligibilityTier, usize> = BTreeMap::new();
        let mut op_totals: BTreeMap<u16, u64> = BTreeMap::new();
        let mut feat_counts: BTreeMap<&'static str, usize> = BTreeMap::new();

        for r in &self.spv_reports {
            *tiers.entry(r.tier).or_insert(0) += 1;
            for (&op, &cnt) in &r.opcodes {
                *op_totals.entry(op).or_insert(0) += cnt;
            }
            let pairs: [(&str, bool); 16] = [
                ("fp16", r.features.fp16),
                ("fp64", r.features.fp64),
                ("int8", r.features.int8),
                ("int16", r.features.int16),
                ("int64", r.features.int64),
                ("matrices", r.features.matrices),
                ("storage_image", r.features.storage_image),
                ("image_write", r.features.image_write),
                ("image_fetch", r.features.image_fetch),
                ("spec_constants", r.features.spec_constants),
                ("function_calls", r.features.function_calls),
                ("workgroup_mem", r.features.workgroup_mem),
                ("atomics", r.features.atomics),
                ("subgroups", r.features.subgroups),
                ("descriptor_arrays", r.features.descriptor_arrays),
                ("barycentrics", r.features.barycentrics),
            ];
            for (k, on) in pairs {
                if on {
                    *feat_counts.entry(k).or_insert(0) += 1;
                }
            }
        }

        s.push_str("## SPIR-V — Couverture par palier\n\n");
        for tier in [
            EligibilityTier::Tier1CoreGraphics,
            EligibilityTier::Tier2SwitchGraphics,
            EligibilityTier::Tier3Compute,
            EligibilityTier::FallbackMetal,
        ] {
            let n = tiers.get(&tier).copied().unwrap_or(0);
            s.push_str(&format!(
                "- **{} :** {} / {} ({:.1}%)\n",
                tier.label(),
                n,
                total,
                pct(n, total)
            ));
        }
        s.push('\n');

        s.push_str("## SPIR-V — Fonctionnalités détectées\n\n");
        let mut feat_vec: Vec<_> = feat_counts.into_iter().collect();
        feat_vec.sort_by_key(|e| std::cmp::Reverse(e.1));
        for (k, n) in feat_vec {
            s.push_str(&format!("- `{k}` : {n} ({:.1}%)\n", pct(n, total)));
        }
        s.push('\n');

        s.push_str(&format!("## SPIR-V — Top {top_n} opcodes\n\n"));
        let mut ops: Vec<_> = op_totals.into_iter().collect();
        ops.sort_by_key(|e| std::cmp::Reverse(e.1));
        for (op, cnt) in ops.into_iter().take(top_n) {
            s.push_str(&format!("- `{}` ({op}) : {cnt}\n", spv_opcode_name(op)));
        }
        s.push('\n');
        s
    }

    fn format_msl_section(&self, top_n: usize) -> String {
        let mut s = String::new();
        let total = self.msl_reports.len();
        let mut sizes: Vec<usize> = self.msl_reports.iter().map(|r| r.bytes).collect();
        sizes.sort_unstable();
        let total_bytes: usize = sizes.iter().sum();
        let p50 = percentile(&sizes, 50);
        let p90 = percentile(&sizes, 90);
        let p99 = percentile(&sizes, 99);
        let max_sz = sizes.last().copied().unwrap_or(0);
        let over_1m = sizes.iter().filter(|&&b| b >= (1 << 20)).count();

        let mut tiers: BTreeMap<EligibilityTier, (usize, usize)> = BTreeMap::new();
        let mut stages: BTreeMap<&str, usize> = BTreeMap::new();
        let mut feat_counts: HashMap<&'static str, usize> = HashMap::new();

        for r in &self.msl_reports {
            let entry = tiers.entry(r.tier).or_insert((0, 0));
            entry.0 += 1;
            entry.1 += r.bytes;
            *stages.entry(r.stage.as_str()).or_insert(0) += 1;
            let pairs: [(&str, bool); 20] = [
                ("function_constant", r.features.function_constant),
                ("dm_body_main0", r.features.dm_body_main0),
                ("main0_z", r.features.main0_z),
                ("main0_u", r.features.main0_u),
                ("main0_f", r.features.main0_f),
                ("main0_a", r.features.main0_a),
                ("main0_l", r.features.main0_l),
                ("vertex_value<", r.features.vertex_value),
                ("half", r.features.half_types),
                ("int8/int16", r.features.int16_or_8),
                ("int64", r.features.int64_types),
                ("spvUnsafeArray", r.features.spv_unsafe_array),
                (
                    "spvDescriptorSetBuffer",
                    r.features.spv_descriptor_set_buffer,
                ),
                ("threadgroup", r.features.threadgroup_mem),
                ("discard_fragment", r.features.discard_fragment),
                ("simd_groups", r.features.simd_groups),
                ("atomics", r.features.atomics),
                ("metalwa", r.features.metalwa),
                ("storage_write", r.features.storage_write),
                ("matrices", r.features.matrices),
            ];
            for (k, on) in pairs {
                if on {
                    *feat_counts.entry(k).or_insert(0) += 1;
                }
            }
        }

        s.push_str("## Metal (`.metal`) — Tailles et risques XPC\n\n");
        s.push_str(&format!(
            "- **Total :** {:.2} Mio ({total} fichiers) | **p50 :** {:.1} Ko | **p90 :** {:.1} Ko | **p99 :** {:.1} Ko | **max :** {:.1} Ko\n",
            total_bytes as f64 / (1024.0 * 1024.0),
            p50 as f64 / 1024.0,
            p90 as f64 / 1024.0,
            p99 as f64 / 1024.0,
            max_sz as f64 / 1024.0
        ));
        s.push_str(&format!(
            "- **Shaders >= 1 Mio (risque OOM/XPC `MTLCompilerService`) :** {over_1m}\n"
        ));
        let stage_summary: Vec<String> = stages
            .into_iter()
            .map(|(st, n)| format!("{st}={n}"))
            .collect();
        s.push_str(&format!("- **Étages :** {}\n\n", stage_summary.join(", ")));

        s.push_str("## Metal — Estimation de couverture AIR par palier\n\n");
        for tier in [
            EligibilityTier::Tier1CoreGraphics,
            EligibilityTier::Tier2SwitchGraphics,
            EligibilityTier::Tier3Compute,
            EligibilityTier::FallbackMetal,
        ] {
            let (n, bytes) = tiers.get(&tier).copied().unwrap_or((0, 0));
            s.push_str(&format!(
                "- **{} :** {} / {} ({:.1}%, {:.2} Mio)\n",
                tier.label(),
                n,
                total,
                pct(n, total),
                bytes as f64 / (1024.0 * 1024.0)
            ));
        }
        s.push('\n');

        s.push_str("## Metal — Fréquence des fonctionnalités\n\n");
        let mut fv: Vec<_> = feat_counts.into_iter().collect();
        fv.sort_by_key(|e| std::cmp::Reverse(e.1));
        for (k, n) in fv {
            s.push_str(&format!("- `{k}` : {n} ({:.1}%)\n", pct(n, total)));
        }
        s.push('\n');

        let mut by_size = self.msl_reports.clone();
        by_size.sort_by_key(|r| std::cmp::Reverse(r.bytes));
        s.push_str(&format!("## Metal — Top {top_n} plus gros shaders\n\n"));
        for r in by_size.into_iter().take(top_n) {
            let risk = if r.bytes >= (1 << 20) {
                " [>=1 Mio]"
            } else {
                ""
            };
            s.push_str(&format!(
                "- `{}` ({}, {:.1} Ko, {} lignes){risk}\n",
                r.name,
                r.stage,
                r.bytes as f64 / 1024.0,
                r.lines
            ));
        }
        s.push('\n');
        s
    }

    pub fn to_json(&self, top_n: usize) -> Value {
        let mut by_size = self.msl_reports.clone();
        by_size.sort_by_key(|r| std::cmp::Reverse(r.bytes));
        let top_msl: Vec<Value> = by_size
            .into_iter()
            .take(top_n)
            .map(|r| {
                json!({
                    "name": r.name,
                    "stage": r.stage,
                    "bytes": r.bytes,
                    "lines": r.lines,
                    "tier": r.tier.label(),
                })
            })
            .collect();

        json!({
            "spv_count": self.spv_reports.len(),
            "msl_count": self.msl_reports.len(),
            "error_count": self.errors.len(),
            "top_msl": top_msl,
            "errors": self.errors,
        })
    }
}

fn pct(part: usize, total: usize) -> f64 {
    if total == 0 {
        0.0
    } else {
        (part as f64) * 100.0 / (total as f64)
    }
}

fn percentile(sorted: &[usize], p: usize) -> usize {
    if sorted.is_empty() {
        return 0;
    }
    let idx = (sorted.len() - 1) * p / 100;
    sorted[idx]
}

fn decode_spv_string(words: &[u32]) -> String {
    let mut bytes = Vec::with_capacity(words.len() * 4);
    for &w in words {
        for b in w.to_le_bytes() {
            if b == 0 {
                return String::from_utf8_lossy(&bytes).into_owned();
            }
            bytes.push(b);
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn exec_model_name(model: u32) -> &'static str {
    match model {
        0 => "Vertex",
        1 => "TessellationControl",
        2 => "TessellationEvaluation",
        3 => "Geometry",
        4 => "Fragment",
        5 => "GLCompute",
        5364 => "TaskEXT",
        5365 => "MeshEXT",
        _ => "Other",
    }
}

/// Human-readable names for the most common SPIR-V opcodes.
pub fn spv_opcode_name(op: u16) -> &'static str {
    match op {
        0 => "OpNop",
        1 => "OpUndef",
        2 => "OpSourceContinued",
        3 => "OpSource",
        5 => "OpName",
        6 => "OpMemberName",
        11 => "OpExtInstImport",
        12 => "OpExtInst",
        14 => "OpMemoryModel",
        15 => "OpEntryPoint",
        16 => "OpExecutionMode",
        17 => "OpCapability",
        19 => "OpTypeVoid",
        20 => "OpTypeBool",
        21 => "OpTypeInt",
        22 => "OpTypeFloat",
        23 => "OpTypeVector",
        24 => "OpTypeMatrix",
        25 => "OpTypeImage",
        26 => "OpTypeSampler",
        27 => "OpTypeSampledImage",
        28 => "OpTypeArray",
        29 => "OpTypeRuntimeArray",
        30 => "OpTypeStruct",
        32 => "OpTypePointer",
        33 => "OpTypeFunction",
        41 => "OpConstantTrue",
        42 => "OpConstantFalse",
        43 => "OpConstant",
        44 => "OpConstantComposite",
        48 => "OpSpecConstantTrue",
        49 => "OpSpecConstantFalse",
        50 => "OpSpecConstant",
        51 => "OpSpecConstantComposite",
        52 => "OpSpecConstantOp",
        54 => "OpFunction",
        55 => "OpFunctionParameter",
        56 => "OpFunctionEnd",
        57 => "OpFunctionCall",
        59 => "OpVariable",
        61 => "OpLoad",
        62 => "OpStore",
        65 => "OpAccessChain",
        71 => "OpDecorate",
        72 => "OpMemberDecorate",
        79 => "OpVectorExtractDynamic",
        80 => "OpVectorInsertDynamic",
        81 => "OpVectorShuffle",
        82 => "OpCompositeConstruct",
        83 => "OpCompositeExtract",
        84 => "OpCompositeInsert",
        87 => "OpImageSampleImplicitLod",
        88 => "OpImageSampleExplicitLod",
        95 => "OpImageFetch",
        99 => "OpImageWrite",
        100 => "OpImage",
        109 => "OpConvertFToU",
        110 => "OpConvertFToS",
        111 => "OpConvertSToF",
        112 => "OpConvertUToF",
        115 => "OpFConvert",
        124 => "OpBitcast",
        128 => "OpSNegate",
        129 => "OpFNegate",
        130 => "OpIAdd",
        131 => "OpFAdd",
        132 => "OpISub",
        133 => "OpFSub",
        134 => "OpIMul",
        135 => "OpFMul",
        138 => "OpFDiv",
        142 => "OpFMod",
        148 => "OpVectorTimesScalar",
        151 => "OpMatrixTimesVector",
        169 => "OpSelect",
        170 => "OpIEqual",
        171 => "OpINotEqual",
        180 => "OpFOrdEqual",
        184 => "OpFOrdLessThan",
        186 => "OpFOrdGreaterThan",
        194 => "OpShiftRightLogical",
        195 => "OpShiftRightArithmetic",
        196 => "OpShiftLeftLogical",
        197 => "OpBitwiseOr",
        198 => "OpBitwiseXor",
        199 => "OpBitwiseAnd",
        207 => "OpDPdx",
        208 => "OpDPdy",
        224 => "OpControlBarrier",
        225 => "OpMemoryBarrier",
        227 => "OpAtomicLoad",
        228 => "OpAtomicStore",
        234 => "OpAtomicIAdd",
        245 => "OpPhi",
        247 => "OpLoopMerge",
        248 => "OpSelectionMerge",
        249 => "OpLabel",
        250 => "OpBranch",
        251 => "OpBranchConditional",
        252 => "OpKill",
        253 => "OpReturn",
        254 => "OpReturnValue",
        _ => "OpUnknown",
    }
}

/// Helper used by tests and `air_audit` binary to read `.spv` bytes from a reader.
pub fn read_all<R: std::io::Read>(mut r: R) -> Result<Vec<u8>, std::io::Error> {
    let mut buf = Vec::new();
    r.read_to_end(&mut buf)?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    fn spv_bytes(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    fn spv_ins(op: u16, operands: &[u32]) -> Vec<u32> {
        let wc = (1 + operands.len()) as u32;
        let mut v = vec![(wc << 16) | (op as u32)];
        v.extend_from_slice(operands);
        v
    }

    #[test]
    fn spv_rejects_bad_magic_and_truncated() {
        assert!(audit_spv_bytes("bad.spv", &[0u8; 20]).is_err());
        let mut short = spv_bytes(&[SPIRV_MAGIC, 0x0001_0000, 0, 1, 0]);
        short.extend_from_slice(&spv_bytes(&[(3 << 16) | 15])); // truncated OpEntryPoint
        assert!(audit_spv_bytes("trunc.spv", &short).is_err());
    }

    #[test]
    fn spv_classifies_tiers_accurately() {
        // Tier 1: Fragment only, 32-bit float
        let mut w1 = vec![SPIRV_MAGIC, 0x0001_0000, 0, 10, 0];
        w1.extend(spv_ins(15, &[4, 1, 0x006e_616d])); // Fragment "man"
        w1.extend(spv_ins(22, &[2, 32])); // float32
        let r1 = audit_spv_bytes("t1.spv", &spv_bytes(&w1)).unwrap();
        assert_eq!(r1.tier, EligibilityTier::Tier1CoreGraphics);
        assert!(!r1.features.fp16);

        // Tier 2: Vertex with fp16 + matrix + spec constant
        let mut w2 = vec![SPIRV_MAGIC, 0x0001_0000, 0, 10, 0];
        w2.extend(spv_ins(15, &[0, 1, 0x006e_616d]));
        w2.extend(spv_ins(22, &[2, 16])); // fp16
        w2.extend(spv_ins(24, &[3, 2, 4])); // mat
        w2.extend(spv_ins(50, &[2, 4, 1])); // OpSpecConstant
        let r2 = audit_spv_bytes("t2.spv", &spv_bytes(&w2)).unwrap();
        assert_eq!(r2.tier, EligibilityTier::Tier2SwitchGraphics);
        assert!(r2.features.fp16 && r2.features.matrices && r2.features.spec_constants);

        // Tier 3: GLCompute with workgroup + atomic
        let mut w3 = vec![SPIRV_MAGIC, 0x0001_0000, 0, 10, 0];
        w3.extend(spv_ins(15, &[5, 1, 0x006e_616d])); // GLCompute
        w3.extend(spv_ins(59, &[2, 3, 4])); // Workgroup variable
        w3.extend(spv_ins(234, &[2, 4, 3, 0, 0, 1])); // OpAtomicIAdd
        let r3 = audit_spv_bytes("t3.spv", &spv_bytes(&w3)).unwrap();
        assert_eq!(r3.tier, EligibilityTier::Tier3Compute);
        assert!(r3.features.workgroup_mem && r3.features.atomics);

        // Fallback: Geometry
        let mut w4 = vec![SPIRV_MAGIC, 0x0001_0000, 0, 10, 0];
        w4.extend(spv_ins(15, &[3, 1, 0x006e_616d])); // Geometry
        let r4 = audit_spv_bytes("t4.spv", &spv_bytes(&w4)).unwrap();
        assert_eq!(r4.tier, EligibilityTier::FallbackMetal);
    }

    #[test]
    fn msl_detects_features_and_summarizes() {
        let src = "// dmsh_metalwa: KK9\nstruct spvDescriptorSetBuffer0 {};\nhalf4 helper() { return half4(1.0h); }\nstatic __attribute__((always_inline)) main0_out dm_body_main0() { return {}; }\nfragment main0_out main0(constant bool fc [[function_constant(0)]]) { discard_fragment(); return {}; }\n";
        let rep = audit_msl_text("a_b.metal", src);
        assert_eq!(rep.stage, "fragment");
        assert_eq!(rep.tier, EligibilityTier::Tier2SwitchGraphics);
        assert!(rep.features.metalwa);
        assert!(rep.features.spv_descriptor_set_buffer);
        assert!(rep.features.half_types);
        assert!(rep.features.dm_body_main0);
        assert!(rep.features.function_constant);
        assert!(rep.features.discard_fragment);

        let mut summary = AuditSummary::default();
        summary.msl_reports.push(rep);
        let md = summary.format_markdown(5);
        assert!(md.contains("Phase 0 — Audit AIR"));
        assert!(md.contains("a_b.metal"));
    }

    #[test]
    fn dmromfs1_round_trip_reads_metal_entries() {
        let dir = std::env::temp_dir().join(format!("air_audit_test_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let img_path = dir.join("test.img");

        let payload = b"fragment float4 main0() { return float4(1.0); }\n";
        let name = b"0001_b.metal";
        let data_offset = 32u64;
        let index_offset = data_offset + payload.len() as u64;

        // 2 entries: entry 0 = root (first=1, count=1), entry 1 = file
        let mut index = Vec::new();
        index.extend_from_slice(&1u64.to_le_bytes()); // first
        index.extend_from_slice(&1u64.to_le_bytes()); // count
        index.extend_from_slice(&0u32.to_le_bytes());
        index.extend_from_slice(&0u16.to_le_bytes());
        index.push(0); // dir
        index.push(0);

        index.extend_from_slice(&data_offset.to_le_bytes());
        index.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        index.extend_from_slice(&0u32.to_le_bytes());
        index.extend_from_slice(&(name.len() as u16).to_le_bytes());
        index.push(1); // file
        index.push(0);
        index.extend_from_slice(name);

        let mut f = File::create(&img_path).unwrap();
        f.write_all(DMROMFS1_MAGIC).unwrap();
        f.write_all(&index_offset.to_le_bytes()).unwrap();
        f.write_all(&(index.len() as u64).to_le_bytes()).unwrap();
        f.write_all(&2u64.to_le_bytes()).unwrap();
        f.write_all(payload).unwrap();
        f.write_all(&index).unwrap();
        drop(f);

        let entries = read_dmromfs1_metal_entries(&img_path).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, "0001_b.metal");
        assert!(entries[0].1.contains("fragment float4 main0()"));

        let _ = fs::remove_dir_all(&dir);
    }
}
