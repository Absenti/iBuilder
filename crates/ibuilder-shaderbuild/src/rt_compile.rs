//! Offline compilation of one universal NVN2 ray-tracing library (`dmsh_rt_compile.py` of nxnative `9f59267e`).
//!
//! Package records and metadata define the inputs. No engine filenames, shader variations,
//! image-format answer table or native private shader-group flags are used.

use crate::pyjson::{Opts, dumps};
use crate::records::hex;
use crate::rt_build::{BuiltJob, RtRecord};
use ibuilder_shader::finish::abi;
use ibuilder_shader::finish::reflect;
use ibuilder_shader::tools::ShaderTools;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

pub const KEY: &str = "rt_library";
pub const INDEX: &str = "rt_library_b_index.json";
pub const LOCAL: [i64; 3] = [8, 4, 1];
pub const CROSS_ARGS: &[&str] = &[
    "--msl",
    "--msl-version",
    "40000",
    "--msl-argument-buffers",
    "--msl-texture-buffer-native",
    "--msl-pad-fragment-output",
];

fn sha256_hex(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

fn is_lower_hex(s: &str) -> bool {
    s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// `package_record(key, record)`: read the explicit BTCDBTCD lengths, preserving the complete code area.
pub fn package_record(key: &str, record: &[u8]) -> Result<RtRecord, String> {
    if key.len() != 16
        || !is_lower_hex(key)
        || record.len() < 0x38
        || &record[..8] != b"BTCDBTCD"
        || hex(&record[8..16]) != key
    {
        return Err(format!("{key}: invalid RT package record header/key"));
    }
    let control_size = u32::from_le_bytes(record[0x28..0x2c].try_into().unwrap()) as usize;
    let code_size = u32::from_le_bytes(record[0x2c..0x30].try_into().unwrap()) as usize;
    let expected_len = 0x38usize
        .checked_add(code_size)
        .and_then(|n| n.checked_add(control_size));
    if expected_len != Some(record.len()) {
        return Err(format!(
            "{key}: RT package record lengths disagree with its extent"
        ));
    }
    let code = &record[0x38..0x38 + code_size];
    let control = &record[0x38 + code_size..];
    let mut h = Sha256::new();
    h.update(&control[..control.len().min(0x30)]);
    h.update([0u8; 4]);
    if control.len() > 0x34 {
        h.update(&control[0x34..control.len().min(0x48)]);
    }
    h.update(code);
    let digest = hex(&h.finalize());
    if &digest[..16] != key {
        return Err(format!("{key}: RT package record content key disagrees"));
    }
    let key_u64 = u64::from_str_radix(key, 16)
        .map_err(|_| format!("{key}: invalid RT package record header/key"))?;
    Ok(RtRecord {
        key: key_u64,
        control: control.to_vec(),
        code: code.to_vec(),
    })
}

/// Stable short library key for one RTCore build when a game ships multiple builds.
pub fn library_key(fingerprint: &[u8; 16]) -> String {
    format!("{KEY}_{}", &sha256_hex(fingerprint)[..10])
}

/// Whether `key` is `rt_library` or `rt_library_<10 hex>`.
pub fn is_rt_key(key: &str) -> bool {
    if key == KEY {
        return true;
    }
    matches!(
        key.strip_prefix("rt_library_"),
        Some(rest) if rest.len() == 10 && is_lower_hex(rest)
    )
}

/// Map each built RT module key to the library name holding its RTCore build.
pub fn index_document(plans: &[(String, BuiltJob)], chain: &str) -> Value {
    let mut sorted: Vec<&(String, BuiltJob)> = plans.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut libraries: BTreeMap<String, Value> = BTreeMap::new();
    for (key, plan) in sorted {
        let lib_name = format!("{key}_b");
        for module in &plan.modules {
            libraries.insert(
                format!("{:016x}", module.key),
                Value::String(lib_name.clone()),
            );
        }
    }
    let mut libs_obj = Map::new();
    for (k, v) in libraries {
        libs_obj.insert(k, v);
    }
    json!({
        "version": 1,
        "chain": chain,
        "libraries": Value::Object(libs_obj),
    })
}

/// Code + translation options fingerprint for RT libraries: includes `key::CODE_FP`, the finisher
/// fingerprint, `xlate` debug/reduced flags, and the `chain` id written into `<key>_b.json`.
pub fn rt_code_fingerprint(finisher_fp: &str, debug: bool, reduced: bool, chain: &str) -> String {
    format!(
        "{}\0finish={finisher_fp}\0xlate=debug={debug} reduced={reduced}\0chain={chain}",
        crate::key::CODE_FP
    )
}

/// `cache_digest`: the universal product changes when any module or compilation input does.
pub fn cache_digest(
    plan: &BuiltJob,
    tools_fp: &str,
    code_fp: &str,
    profile_rows: &[u8],
    key: &str,
) -> String {
    let mut h = Sha256::new();
    if key != KEY {
        h.update(b"rt-library-key\0");
        h.update(key.as_bytes());
        h.update([0u8]);
    }
    h.update(b"rt-library-v1\0");
    h.update(dumps(&plan.manifest(), &Opts::COMPACT_SORTED).as_bytes());
    h.update(b"\0tools\0");
    h.update(tools_fp.as_bytes());
    h.update(b"\0code\0");
    h.update(code_fp.as_bytes());
    h.update(b"\0profile\0");
    h.update(profile_rows);
    hex(&h.finalize())
}

/// `translator_job`: the single compute-stage translator job carrying `rt = plan.rt()`.
pub fn translator_job(
    plan: &BuiltJob,
    code_path: &str,
    debug: bool,
    reduced: bool,
    key: &str,
) -> Value {
    json!({
        "key": key,
        "stage": "cs",
        "arch": "sm86",
        "code": code_path,
        "local": LOCAL,
        "tex": {},
        "img": {},
        "attr": {},
        "fout": {},
        "c1": "",
        "debug": debug,
        "reduced": reduced,
        "rt": plan.rt(),
    })
}

/// Parse `r'cp_i\w*?_cb(\d+)_([0-9A-F]+)(?:_|$)'` at the start of `name`.
fn parse_rt_image_name(name: &str) -> Option<(u32, u64)> {
    let rest = name.strip_prefix("cp_i")?;
    let bytes = rest.as_bytes();
    let mut idx = 0usize;
    let cb_pos = loop {
        if rest[idx..].starts_with("_cb") {
            break idx;
        }
        if idx >= bytes.len() || !is_word_byte(bytes[idx]) {
            return None;
        }
        idx += 1;
    };
    let after_cb = &rest[cb_pos + 3..];
    let digits_len = after_cb.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits_len == 0 {
        return None;
    }
    let bank = after_cb[..digits_len].parse::<u32>().ok()?;
    let after_bank = after_cb[digits_len..].strip_prefix('_')?;
    let hex_len = after_bank
        .bytes()
        .take_while(|b| matches!(b, b'0'..=b'9' | b'A'..=b'F'))
        .count();
    if hex_len == 0 {
        return None;
    }
    let tail = &after_bank[hex_len..];
    if !tail.is_empty() && !tail.starts_with('_') {
        return None;
    }
    let handle = u64::from_str_radix(&after_bank[..hex_len], 16).ok()?;
    Some((bank, handle))
}

fn image_slot(name: &str, descriptor_offset: u64, key: &str) -> Result<i64, String> {
    let Some((bank, handle)) = parse_rt_image_name(name) else {
        return Err(format!(
            "{key}: unsupported RT image handle resource {name}"
        ));
    };
    if bank != 3 {
        return Err(format!(
            "{key}: unsupported RT image handle resource {name}"
        ));
    }
    if handle > 0xffff_ffff || (handle >> 28) > 3 {
        return Err(format!(
            "{key}: unsupported RT image handle encoding {name}"
        ));
    }
    let mut words = vec![handle & 0x3fff];
    if !matches!(handle >> 28, 0 | 3) {
        words.push((handle >> 14) & 0x3fff);
    }
    let base = descriptor_offset as i64 + abi::RT_DESCRIPTOR_HANDLES + abi::C2_IMG;
    let mut slots = BTreeSet::new();
    for word in words {
        let off = (word as i64) * 4 - base;
        if (0..abi::RT_IMAGE_SLOTS * abi::C2_ROW).contains(&off) && off % abi::C2_ROW == 0 {
            slots.insert(off / abi::C2_ROW);
        }
    }
    if slots.len() != 1 {
        return Err(format!(
            "{key}: RT image handle {name} does not name one image slot"
        ));
    }
    Ok(*slots.iter().next().unwrap())
}

fn manual_rt_kind(name: &str) -> Option<&'static str> {
    match name {
        "rt_scene" => Some(abi::KIND_RT_SCENE),
        "rt_dispatch" => Some(abi::KIND_RT_PARAMETERS),
        "rt_errors" => Some(abi::KIND_RT_ERRORS),
        "rt_instance_sbt" => Some(abi::KIND_RT_INSTANCE_SBT),
        "cp_c0" => Some(abi::KIND_RT_BANK0),
        "cp_c3" => Some(abi::KIND_RT_BANK3),
        _ => None,
    }
}

fn j_to_value(j: ibuilder_shader::finish::pyjson::J) -> Value {
    use ibuilder_shader::finish::pyjson::J;
    match j {
        J::Null => Value::Null,
        J::Bool(b) => Value::Bool(b),
        J::Int(n) => Value::from(n),
        J::Str(s) => Value::String(s),
        J::Arr(a) => Value::Array(a.into_iter().map(j_to_value).collect()),
        J::Obj(m) => {
            let mut map = Map::with_capacity(m.len());
            for (k, v) in m {
                map.insert(k, j_to_value(v));
            }
            Value::Object(map)
        }
    }
}

/// `bindings`: reuse normal pools/raw-map reflection, with explicit RT bank/image kinds.
pub fn bindings(
    msl: &str,
    resources: &Value,
    descriptor_offset: u64,
    key: &str,
) -> Result<Vec<Value>, String> {
    let reflected = reflect::reflect(key, "cs", msl, resources)?;
    let mut out = Vec::with_capacity(reflected.len());
    for raw in reflected {
        let mut binding = match j_to_value(raw) {
            Value::Object(m) => m,
            _ => continue,
        };
        let name = binding
            .get("msl_name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if let Some(kind) = manual_rt_kind(&name) {
            let ty = binding.get("msl_type").cloned().unwrap_or(Value::Null);
            let arg_id = binding.get("arg_id").cloned().unwrap_or(Value::Null);
            binding.clear();
            binding.insert("msl_name".into(), Value::String(name.clone()));
            binding.insert("msl_type".into(), ty);
            binding.insert("arg_id".into(), arg_id);
            binding.insert("kind".into(), Value::String(kind.to_string()));
        } else if name.starts_with("cp_i") {
            let slot = image_slot(&name, descriptor_offset, key)?;
            binding.insert("kind".into(), Value::String(abi::KIND_IMG.to_string()));
            binding.insert("reg".into(), Value::from(slot));
            binding.remove("off");
            binding.remove("tbx");
        }
        let kind = binding.get("kind").and_then(Value::as_str).unwrap_or("");
        if kind == abi::KIND_UNKNOWN {
            return Err(format!("{key}: unrecognized RT resource {name}"));
        }
        if matches!(
            kind,
            abi::KIND_CBUF
                | abi::KIND_IMG_UBO
                | abi::KIND_IMG_PUSH
                | abi::KIND_DRVCB
                | abi::KIND_TEX_UBO
                | abi::KIND_SAMP_UBO
                | abi::KIND_TBUF_UBO
                | abi::KIND_SBUF_UBO
                | abi::KIND_SBUF_PUSH
                | abi::KIND_UBO_PTR
        ) {
            return Err(format!(
                "{key}: unsupported ordinary bank resource in RT library: {name}"
            ));
        }
        if matches!(binding.get("reg"), Some(Value::Null)) {
            return Err(format!("{key}: RT resource has no decoded slot: {name}"));
        }
        out.push(Value::Object(binding));
    }
    Ok(out)
}

/// Find `\bkernel\s+\S+\s+(\w+)\s*\(` in translated MSL.
fn find_kernel_entry(source: &str) -> Option<String> {
    let bytes = source.as_bytes();
    let mut pos = 0usize;
    while let Some(rel) = source[pos..].find("kernel") {
        let start = pos + rel;
        let end = start + "kernel".len();
        let before_ok = start == 0 || !is_word_byte(bytes[start - 1]);
        let after_ok = end < bytes.len() && bytes[end].is_ascii_whitespace();
        if before_ok && after_ok {
            let mut i = end;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let ret_start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i > ret_start {
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                let name_start = i;
                while i < bytes.len() && is_word_byte(bytes[i]) {
                    i += 1;
                }
                if i > name_start {
                    let name = &source[name_start..i];
                    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    if i < bytes.len() && bytes[i] == b'(' {
                        return Some(name.to_string());
                    }
                }
            }
        }
        pos = end;
    }
    None
}

/// `reflection`: join verified compiler runtime layout with the immutable input catalog.
pub fn reflection(
    plan: &BuiltJob,
    source: &str,
    resources: &Value,
    chain: &str,
    key: &str,
) -> Result<Value, String> {
    let Some(runtime) = resources.get("rt").and_then(Value::as_object) else {
        return Err(format!(
            "{key}: translator did not emit RT runtime metadata"
        ));
    };
    let plan_rt = plan.rt();
    let expected: [(&str, Value); 12] = [
        ("version", json!(1)),
        ("scene_binding", json!(1)),
        ("parameters_binding", json!(2)),
        ("errors_binding", json!(3)),
        ("instance_sbt_binding", json!(4)),
        ("core_offset", plan_rt["core_offset"].clone()),
        ("descriptor_offset", plan_rt["descriptor_offset"].clone()),
        ("image_class_base", json!(abi::RT_IMAGE_CLASSES)),
        ("membership_base", json!(abi::RT_MEMBERSHIP)),
        ("local_bytes", json!(plan.local_memory_bytes)),
        ("local_bias", json!(abi::RT_LOCAL_BIAS)),
        ("entries", plan_rt["entries"].clone()),
    ];
    for (name, value) in expected {
        if runtime.get(name) != Some(&value) {
            return Err(format!(
                "{key}: translator RT {name} disagrees with the link plan/ABI"
            ));
        }
    }
    let max_id = plan
        .modules
        .iter()
        .flat_map(|m| m.entries.iter())
        .map(|e| e.id as i64)
        .max()
        .unwrap_or(0);
    let words = (abi::RT_MEMBERSHIP + max_id / 32 + 1 + 3) & !3;
    if runtime.get("parameter_words") != Some(&json!(words)) {
        return Err(format!(
            "{key}: translator RT parameter extent disagrees with entry IDs"
        ));
    }
    let Some(dependencies) = runtime.get("as_slots_by_module").and_then(Value::as_object) else {
        return Err(format!(
            "{key}: translator RT module AS dependencies are missing/inconsistent"
        ));
    };
    let expected_addrs: HashSet<String> =
        plan.modules.iter().map(|m| m.address.to_string()).collect();
    let got_addrs: HashSet<String> = dependencies.keys().cloned().collect();
    if got_addrs != expected_addrs {
        return Err(format!(
            "{key}: translator RT module AS dependencies are missing/inconsistent"
        ));
    }
    let mut module_as_slots = Map::new();
    for module in &plan.modules {
        let Some(slots_arr) = dependencies
            .get(&module.address.to_string())
            .and_then(Value::as_array)
        else {
            return Err(format!(
                "{key}: translator RT module AS slot list is invalid"
            ));
        };
        let mut parsed: Vec<i64> = Vec::with_capacity(slots_arr.len());
        for v in slots_arr {
            // JSON integers only (not booleans or floats)
            let Some(n) = v.as_i64() else {
                return Err(format!(
                    "{key}: translator RT module AS slot list is invalid"
                ));
            };
            if !(0..32).contains(&n) {
                return Err(format!(
                    "{key}: translator RT module AS slot list is invalid"
                ));
            }
            parsed.push(n);
        }
        let mut sorted_unique = parsed.clone();
        sorted_unique.sort_unstable();
        sorted_unique.dedup();
        if parsed != sorted_unique {
            return Err(format!(
                "{key}: translator RT module AS slot list is invalid"
            ));
        }
        module_as_slots.insert(
            format!("{:016x}", module.key),
            Value::Array(parsed.into_iter().map(Value::from).collect()),
        );
    }
    let Some(entry) = find_kernel_entry(source) else {
        return Err(format!("{key}: translated MSL has no kernel entry"));
    };
    let notes: Vec<Value> = resources
        .get("notes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if notes.iter().any(|n| {
        n.as_str()
            .is_some_and(|s| s.starts_with("translator: Failed to find handle source"))
    }) {
        return Err(format!(
            "{key}: translator removed a native resource access"
        ));
    }
    let mut rt_obj = runtime.clone();
    rt_obj.insert("catalog".into(), plan.manifest());
    rt_obj.insert("module_as_slots".into(), Value::Object(module_as_slots));
    rt_obj.insert(
        "module_entries".into(),
        crate::rt_build::module_entries_json(plan),
    );
    let b = bindings(source, resources, plan.descriptor_offset(), key)?;
    Ok(json!({
        "key": format!("{key}_b"),
        "route": "B",
        "chain": chain,
        "dm_ctl": key,
        "source": "all stage8 modules",
        "stage": "rt",
        "entry": entry,
        "msl_entry_kind": "kernel",
        "threadgroup_size": LOCAL,
        "bindings": b,
        "rt": Value::Object(rt_obj),
        "notes": notes,
        "drv_reads": {},
        "drv_unfillable": [],
        "c1": "",
        "vertex_inputs": [],
        "raster": {},
    }))
}

/// `rewrite`: the shared memory/resource rewrites applicable to native RT functions.
pub fn rewrite(source: &str) -> Result<String, String> {
    let mut s = ibuilder_shader::steps::check_msl(source)
        .map_err(|e| e.to_string())?
        .into_owned();
    s = ibuilder_shader::steps::precise(&s).into_owned();
    s = ibuilder_shader::bit0::bit0_mask(&s).into_owned();
    s = ibuilder_shader::guards::select_guards(&s)
        .map_err(|e| e.to_string())?
        .into_owned();
    s = ibuilder_shader::ampere::mul_extended(&s).into_owned();
    s = ibuilder_shader::ampere::float_add_msl(&s)
        .map_err(|e| e.to_string())?
        .into_owned();
    s = ibuilder_shader::ampere::gather_offsets(&s)
        .map_err(|e| e.to_string())?
        .into_owned();
    s = ibuilder_shader::steps::ldsm_barriers(&s).into_owned();
    s = ibuilder_shader::hmma::hmma_msl(&s)
        .map_err(|e| e.to_string())?
        .into_owned();
    s = ibuilder_shader::ampere::shared_store_msl(&s)
        .map_err(|e| e.to_string())?
        .into_owned();
    s = ibuilder_shader::pool::pool_arrays(&s)
        .map_err(|e| e.to_string())?
        .into_owned();
    s = ibuilder_shader::wide::wide_loads(&s).into_owned();
    s = ibuilder_shader::steps::tg_fence(&s)
        .map_err(|e| e.to_string())?
        .into_owned();
    s = ibuilder_shader::border::border_emu(&s)
        .map_err(|e| e.to_string())?
        .into_owned();
    s = ibuilder_shader::utest::uniform_tests(&s)
        .map_err(|e| e.to_string())?
        .into_owned();
    if s.contains("dmsh_raw_find") {
        s = ibuilder_shader::steps::raw_noinline(&s, "cs").into_owned();
    }
    if s.contains("dmsh_sparse_storage_") {
        s = ibuilder_shader::steps::sparse_storage_inline(&s, "cs").into_owned();
    }
    s = ibuilder_shader::steps::max_threads(&s, Some(&LOCAL)).into_owned();
    Ok(s)
}

fn check_tool_run(
    tool: &str,
    r: &ibuilder_shader::tools::ToolRun,
    key: &str,
) -> Result<(), String> {
    if r.rc == 0 {
        return Ok(());
    }
    let raw = if !r.stderr.trim().is_empty() {
        r.stderr.trim()
    } else {
        r.stdout.trim()
    };
    let tail: String = raw
        .chars()
        .rev()
        .take(2000)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    Err(format!("{key}: {tool} failed ({}): {tail}", r.rc))
}

/// Add `chain_metal` and `chain_compiler` to an RT reflection JSON object, matching
/// upstream `dmsh_rt_compile.py:236` (`with_compiler(target, refl)`) and ordinary shader reflections.
pub fn with_compiler(mut refl: Value) -> Value {
    let opts = ibuilder_shader::finish::Options::ios_source_mode(false);
    if let Some(obj) = refl.as_object_mut() {
        obj.insert("chain_metal".into(), Value::String(opts.chain_metal));
        obj.insert("chain_compiler".into(), Value::String(opts.chain_compiler));
    }
    refl
}

/// Build one universal RT library in source mode (`<key>_b.metal` + `<key>_b.json`) using `tools`.
pub fn build_library(
    plan: &BuiltJob,
    work: &Path,
    tools: &dyn ShaderTools,
    chain: &str,
    debug: bool,
    reduced: bool,
    key: &str,
) -> Result<(String, Value), String> {
    let root = work.join(key);
    std::fs::create_dir_all(&root).map_err(|e| format!("{key}: create {}: {e}", root.display()))?;
    let code_path = root.join("linked.code");
    std::fs::write(&code_path, &plan.code)
        .map_err(|e| format!("{key}: write {}: {e}", code_path.display()))?;
    let job_path = root.join("jobs.json");
    let job_json = serde_json::to_string(&vec![translator_job(
        plan,
        &code_path.to_string_lossy(),
        debug,
        reduced,
        key,
    )])
    .map_err(|e| format!("{key}: serialize job: {e}"))?;
    std::fs::write(&job_path, job_json)
        .map_err(|e| format!("{key}: write {}: {e}", job_path.display()))?;

    let xlate_res = tools.xlate(&[
        job_path.to_string_lossy().into_owned(),
        root.to_string_lossy().into_owned(),
    ]);
    check_tool_run("dmsh_xlate", &xlate_res, key)?;

    let spirv_path = root.join(format!("{key}.spv"));
    let metal_path = root.join(format!("{key}.metal"));
    let mut cross_argv: Vec<String> = CROSS_ARGS.iter().map(|s| (*s).to_string()).collect();
    cross_argv.push(spirv_path.to_string_lossy().into_owned());
    cross_argv.push("--output".to_string());
    cross_argv.push(metal_path.to_string_lossy().into_owned());
    let cross_res = tools.spirv_cross(&cross_argv);
    check_tool_run("spirv-cross", &cross_res, key)?;

    let raw_msl = std::fs::read_to_string(&metal_path)
        .map_err(|e| format!("{key}: read {}: {e}", metal_path.display()))?;
    let source = rewrite(&raw_msl)?;
    let res_path = root.join(format!("{key}.res.json"));
    let resources: Value = serde_json::from_slice(
        &std::fs::read(&res_path)
            .map_err(|e| format!("{key}: read {}: {e}", res_path.display()))?,
    )
    .map_err(|e| format!("{key}: parse {}: {e}", res_path.display()))?;
    let refl = with_compiler(reflection(plan, &source, &resources, chain, key)?);
    Ok((source, refl))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_pkg_record(control: &[u8], code: &[u8]) -> (String, Vec<u8>) {
        let mut h = Sha256::new();
        h.update(&control[..control.len().min(0x30)]);
        h.update([0u8; 4]);
        if control.len() > 0x34 {
            h.update(&control[0x34..control.len().min(0x48)]);
        }
        h.update(code);
        let key_hex = hex(&h.finalize())[..16].to_string();
        let key_bytes = crate::records::unhex(&key_hex).unwrap();
        let mut rec = vec![0u8; 0x38];
        rec[..8].copy_from_slice(b"BTCDBTCD");
        rec[8..16].copy_from_slice(&key_bytes);
        rec[0x28..0x2c].copy_from_slice(&(control.len() as u32).to_le_bytes());
        rec[0x2c..0x30].copy_from_slice(&(code.len() as u32).to_le_bytes());
        rec.extend_from_slice(code);
        rec.extend_from_slice(control);
        (key_hex, rec)
    }

    #[test]
    fn package_record_validates_and_extracts() {
        let control = vec![0x11u8; 0x80];
        let code = vec![0x22u8; 0x40];
        let (key, rec) = make_pkg_record(&control, &code);
        let parsed = package_record(&key, &rec).unwrap();
        assert_eq!(parsed.key, u64::from_str_radix(&key, 16).unwrap());
        assert_eq!(parsed.control, control);
        assert_eq!(parsed.code, code);

        // Corrupted code byte must fail content key check
        let mut bad = rec.clone();
        bad[0x38] ^= 0xff;
        assert!(
            package_record(&key, &bad)
                .unwrap_err()
                .contains("content key")
        );

        // Truncated record fails length check
        assert!(
            package_record(&key, &rec[..rec.len() - 1])
                .unwrap_err()
                .contains("lengths disagree")
        );
    }

    #[test]
    fn library_key_and_is_rt_key() {
        let fp = [0x42u8; 16];
        let lk = library_key(&fp);
        assert!(lk.starts_with("rt_library_"));
        assert_eq!(lk.len(), "rt_library_".len() + 10);
        assert!(is_rt_key(KEY));
        assert!(is_rt_key(&lk));
        assert!(!is_rt_key("rt_library_short"));
        assert!(!is_rt_key("0123456789abcdef"));
    }

    #[test]
    fn parse_image_slot_decodes_bank3_handle() {
        let desc_off = 0x200u64;
        // slot 3 => byte offset = desc_off + RT_DESCRIPTOR_HANDLES + C2_IMG + 3 * C2_ROW
        let byte_off = desc_off as i64 + abi::RT_DESCRIPTOR_HANDLES + abi::C2_IMG + 3 * abi::C2_ROW;
        let word = (byte_off / 4) as u64;
        let name = format!("cp_i2d_cb3_{word:X}_0");
        assert_eq!(image_slot(&name, desc_off, KEY).unwrap(), 3);
        assert!(image_slot("cp_i2d_cb2_100_0", desc_off, KEY).is_err());
    }

    #[test]
    fn find_kernel_entry_extracts_name() {
        let src =
            "static inline void helper() {}\nkernel void main0(device uint* a [[buffer(0)]]) {}\n";
        assert_eq!(find_kernel_entry(src).as_deref(), Some("main0"));
        assert_eq!(find_kernel_entry("fragment float4 ps() {}"), None);
    }
}
