use std::env;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// Vendored Khronos grammar (SPIRV-Headers, see `spirv-grammar/LICENSE`). Every SPIR-V number the translator and its
/// tests use (opcodes, GLSL.std.450 instructions, enumerants, operand layouts) is generated from these files, so no
/// number is ever typed by hand.
const CORE_GRAMMAR: &str = "spirv-grammar/spirv.core.grammar.json";
const GLSL_GRAMMAR: &str = "spirv-grammar/extinst.glsl.std.450.grammar.json";

/// Operand kinds emitted as C++ enums, with the prefix their enumerants get (`SC_Input`, `BI_Position`, ...).
const ENUM_KINDS: &[(&str, &str, &str)] = &[
    // (grammar kind, C++ enum type, enumerant prefix)
    ("StorageClass", "SpvStorageClass", "SC_"),
    ("Decoration", "SpvDecoration", "Dec_"),
    ("BuiltIn", "SpvBuiltIn", "BI_"),
    ("ExecutionModel", "SpvExecutionModel", "EM_"),
    ("ExecutionMode", "SpvExecutionMode", "EMode_"),
    ("Dim", "SpvDim", "Dim_"),
    ("Scope", "SpvScope", "Scope_"),
    ("GroupOperation", "SpvGroupOperation", "GroupOp_"),
    ("Capability", "SpvCapability", "Cap_"),
    ("ImageOperands", "SpvImageOperandsMask", "ImgOp_"),
    ("MemorySemantics", "SpvMemorySemanticsMask", "MemSem_"),
    ("ImageFormat", "SpvImageFormat", "ImgFmt_"),
    ("AddressingModel", "SpvAddressingModel", "AM_"),
    ("MemoryModel", "SpvMemoryModel", "MM_"),
];

fn main() {
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    generate_grammar_tables(&out_dir);

    let mut cpp = cc::Build::new();
    cpp.cpp(true)
        .std("c++17")
        .flag("-fvisibility=hidden")
        // No assert() may abort the app: the translator reports malformed input by throwing (airbc::check), which the
        // FFI entry points turn into an error and the build into a `.metal` fallback.
        .define("NDEBUG", None)
        .include("vendor")
        .include("vendor/spirv2air")
        .include("src")
        .include(&out_dir)
        .file("vendor/spirv2air/airbc.cpp")
        .file("vendor/spirv2air/metallib.cpp")
        .file("vendor/spirv2air/mem2reg.cpp")
        .file("vendor/spirv2air/cleanup.cpp")
        .file("vendor/spirv2air/cse.cpp")
        .file("vendor/spirv2air/instsimplify.cpp")
        .file("vendor/spirv2air/simplifycfg.cpp")
        .file("src/ffi_bridge.cpp")
        .file("src/spv_to_air.cpp")
        .warnings(false);
    cpp.compile("ibuilder_air_cpp");

    if target_os == "macos" {
        let mut mm = cc::Build::new();
        mm.cpp(true)
            .flag("-ObjC++")
            .flag("-fobjc-arc")
            .flag("-std=c++17")
            .file("src/gpu_oracle.mm")
            .file("src/gpu_compare.mm")
            .warnings(false);
        mm.compile("ibuilder_air_oracle");

        println!("cargo:rustc-link-lib=framework=Metal");
        println!("cargo:rustc-link-lib=framework=Foundation");
    }

    let mut fp: u64 = 0xcbf2_9ce4_8422_2325;
    for f in [
        "vendor/spirv2air/airbc.h",
        "vendor/spirv2air/airbc.cpp",
        "vendor/spirv2air/metallib.h",
        "vendor/spirv2air/metallib.cpp",
        "vendor/spirv2air/mem2reg.h",
        "vendor/spirv2air/mem2reg.cpp",
        "vendor/spirv2air/cleanup.h",
        "vendor/spirv2air/cleanup.cpp",
        "vendor/spirv2air/cse.h",
        "vendor/spirv2air/cse.cpp",
        "vendor/spirv2air/instsimplify.h",
        "vendor/spirv2air/instsimplify.cpp",
        "vendor/spirv2air/simplifycfg.h",
        "vendor/spirv2air/simplifycfg.cpp",
        "vendor/spirv2air/budget.h",
        "src/ffi_bridge.cpp",
        "src/spv_to_air.h",
        "src/spv_to_air.cpp",
        "src/lib.rs",
        "src/tess.rs",
        "build.rs",
        CORE_GRAMMAR,
        GLSL_GRAMMAR,
    ] {
        println!("cargo:rerun-if-changed={f}");
        if let Ok(bytes) = std::fs::read(f) {
            for b in bytes {
                fp ^= u64::from(b);
                fp = fp.wrapping_mul(0x0100_0000_01b3);
            }
        }
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-env=IBUILDER_AIR_COMPILER_FP={fp:016x}");
}

// ---- Grammar code generation ---------------------------------------------------------------------------------------

fn load_json(path: &str) -> Value {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {path}: {e}"))
}

/// An enumerant / opcode value: the grammar writes plain integers or `"0x..."` strings (bit enums).
fn json_u32(v: &Value) -> u32 {
    match v {
        Value::Number(n) => {
            u32::try_from(n.as_u64().expect("grammar value")).expect("grammar value fits u32")
        }
        Value::String(s) => {
            let s = s.trim();
            if let Some(hex) = s.strip_prefix("0x") {
                u32::from_str_radix(hex, 16).expect("grammar hex value")
            } else {
                s.parse().expect("grammar value")
            }
        }
        _ => panic!("unexpected grammar value {v}"),
    }
}

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("grammar entry without {key}: {v}"))
}

fn names_with_aliases(v: &Value, key: &str) -> Vec<String> {
    let mut names = vec![str_of(v, key).to_string()];
    if let Some(Value::Array(a)) = v.get("aliases") {
        names.extend(a.iter().filter_map(Value::as_str).map(str::to_string));
    }
    names
}

fn operands(v: &Value) -> &[Value] {
    v.get("operands")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// Fewest words an operand list can occupy: optional (`?`) and variadic (`*`) operands may be absent, a pair kind
/// takes two words, and everything else (ids, enumerants, literals, strings) at least one.
fn min_operand_words(ops: &[Value], kinds: &Value) -> u32 {
    ops.iter()
        .filter(|o| o.get("quantifier").is_none())
        .map(|o| {
            let kind = str_of(o, "kind");
            let category = kinds
                .as_array()
                .and_then(|ks| ks.iter().find(|k| str_of(k, "kind") == kind))
                .map_or("", |k| str_of(k, "category"));
            if category == "Composite" { 2 } else { 1 }
        })
        .sum()
}

fn cpp_ident(prefix: &str, name: &str) -> String {
    format!("{prefix}{name}")
}

fn generate_grammar_tables(out_dir: &Path) {
    let core = load_json(CORE_GRAMMAR);
    let glsl = load_json(GLSL_GRAMMAR);
    let kinds = &core["operand_kinds"];
    let instructions = core["instructions"].as_array().expect("instructions");
    let glsl_insts = glsl["instructions"].as_array().expect("glsl instructions");

    let mut h = String::new();
    let mut rs = String::new();
    let version = format!(
        "SPIR-V {}.{} revision {}, GLSL.std.450 version {} revision {}",
        core["major_version"],
        core["minor_version"],
        core["revision"],
        glsl["version"],
        glsl["revision"]
    );
    writeln!(h, "// Generated by crates/ibuilder-air/build.rs from the vendored Khronos grammar ({version}).").unwrap();
    writeln!(
        h,
        "// Do not edit: every SPIR-V number the translator uses comes from here."
    )
    .unwrap();
    h.push_str("#pragma once\n#include <cstdint>\n\nnamespace spv_grammar {\n\n");
    writeln!(rs, "// Generated by crates/ibuilder-air/build.rs from the vendored Khronos grammar ({version}).").unwrap();

    // Opcodes (aliases included: they name the same number).
    h.push_str("enum SpvOp : uint16_t {\n");
    rs.push_str("/// Every SPIR-V instruction name (aliases included) and its opcode.\npub const OPCODES: &[(&str, u16)] = &[\n");
    let mut rs_ops = String::new();
    let mut seen = std::collections::BTreeMap::<u32, u32>::new();
    let mut typed = std::collections::BTreeSet::<u32>::new();
    for ins in instructions {
        let opcode = json_u32(&ins["opcode"]);
        if operands(ins)
            .first()
            .is_some_and(|o| str_of(o, "kind") == "IdResultType")
        {
            typed.insert(opcode);
        }
        assert!(
            opcode <= u32::from(u16::MAX),
            "opcode {opcode} does not fit 16 bits"
        );
        let min = 1 + min_operand_words(operands(ins), kinds);
        if let Some(prev) = seen.insert(opcode, min) {
            assert_eq!(
                prev, min,
                "opcode {opcode} listed twice with different layouts"
            );
        }
        for name in names_with_aliases(ins, "opname") {
            writeln!(h, "  {name} = {opcode},").unwrap();
            writeln!(rs, "    (\"{name}\", {opcode}),").unwrap();
            writeln!(rs_ops, "    pub const {name}: u16 = {opcode};").unwrap();
        }
    }
    h.push_str("};\n\n");
    rs.push_str("];\n\n");
    writeln!(rs, "/// SPIR-V opcodes by name.\n#[allow(non_upper_case_globals, dead_code)]\npub mod op {{\n{rs_ops}}}\n").unwrap();

    h.push_str(
        "// The fewest words (opcode word included) the grammar allows for each instruction: the parser checks it once where\n\
         // instructions are decoded, so a handler may read its fixed operands without checking the count. Unknown\n\
         // opcodes return 1.\n\
         constexpr uint16_t spv_min_word_count(uint16_t op) {\n  switch (op) {\n",
    );
    rs.push_str("/// Fewest words (opcode word included) of each instruction, from the grammar.\npub const MIN_WORDS: &[(u16, u16)] = &[\n");
    for (opcode, min) in &seen {
        writeln!(h, "    case {opcode}: return {min};").unwrap();
        writeln!(rs, "    ({opcode}, {min}),").unwrap();
    }
    h.push_str("    default: return 1;\n  }\n}\n\n");
    rs.push_str("];\n\n");

    h.push_str(
        "// Whether the instruction's first operand is a Result Type (word 1), its Result <id> then being word 2.\n\
         constexpr bool spv_has_result_type(uint16_t op) {\n  switch (op) {\n",
    );
    for opcode in &typed {
        writeln!(h, "    case {opcode}:").unwrap();
    }
    h.push_str("      return true;\n    default: return false;\n  }\n}\n\n");
    rs.push_str("/// Opcodes whose word 1 is a Result Type (word 2 then the Result <id>), from the grammar.\npub const HAS_RESULT_TYPE: &[u16] = &[\n");
    for opcode in &typed {
        writeln!(rs, "    {opcode},").unwrap();
    }
    rs.push_str("];\n\n");

    // Operand-kind enums.
    for &(kind, cpp_ty, prefix) in ENUM_KINDS {
        let k = kinds
            .as_array()
            .unwrap()
            .iter()
            .find(|k| str_of(k, "kind") == kind)
            .unwrap_or_else(|| panic!("grammar has no operand kind {kind}"));
        let bit = str_of(k, "category") == "BitEnum";
        writeln!(h, "enum {cpp_ty} : uint32_t {{").unwrap();
        let mut rs_kind = String::new();
        let mut params = Vec::new();
        for e in k["enumerants"].as_array().expect("enumerants") {
            let value = json_u32(&e["value"]);
            let nparams = e
                .get("parameters")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            params.push((value, nparams));
            for name in names_with_aliases(e, "enumerant") {
                let id = cpp_ident(prefix, &name);
                if bit {
                    writeln!(h, "  {id} = 0x{value:x}u,").unwrap();
                } else {
                    writeln!(h, "  {id} = {value},").unwrap();
                }
                writeln!(
                    rs_kind,
                    "        pub const {}: u32 = {value};",
                    rs_ident(&name)
                )
                .unwrap();
            }
        }
        h.push_str("};\n\n");
        writeln!(
            rs,
            "/// `{kind}` enumerants.\n#[allow(non_upper_case_globals, dead_code)]\npub mod {} {{\n{rs_kind}}}\n",
            rs_mod_name(kind)
        )
        .unwrap();
        if kind == "ImageOperands" {
            // Operand words each image-operand bit brings, in bit order (the spec's operand order).
            let mut known = 0u32;
            h.push_str(
                "// Words of operands each single ImageOperands bit adds after the mask (0 for a bit the grammar does not know;\n\
                 // see kSpvImageOperandsKnownMask).\n\
                 constexpr unsigned spv_image_operand_words(uint32_t bit) {\n  switch (bit) {\n",
            );
            for (value, n) in params {
                if value != 0 && value.is_power_of_two() {
                    known |= value;
                    writeln!(h, "    case 0x{value:x}u: return {n};").unwrap();
                }
            }
            h.push_str("    default: return 0;\n  }\n}\n");
            writeln!(
                h,
                "constexpr uint32_t kSpvImageOperandsKnownMask = 0x{known:x}u;\n"
            )
            .unwrap();
        }
    }

    // GLSL.std.450.
    h.push_str("enum GLSLstd450 : uint32_t {\n");
    let mut rs_glsl = String::new();
    let mut glsl_max = 0;
    for ins in glsl_insts {
        let opcode = json_u32(&ins["opcode"]);
        glsl_max = glsl_max.max(opcode);
        for name in names_with_aliases(ins, "opname") {
            writeln!(h, "  GLSLstd450{name} = {opcode},").unwrap();
            writeln!(rs_glsl, "    pub const {name}: u32 = {opcode};").unwrap();
        }
    }
    writeln!(h, "  GLSLstd450Count = {}\n}};\n", glsl_max + 1).unwrap();
    writeln!(rs, "/// GLSL.std.450 extended instructions by name.\n#[allow(non_upper_case_globals, dead_code)]\npub mod glsl {{\n{rs_glsl}}}\n").unwrap();
    rs.push_str("/// Every GLSL.std.450 instruction name and number.\npub const GLSL_STD_450: &[(&str, u32)] = &[\n");
    h.push_str("// GLSL.std.450 instruction name (\"?\" when unknown), for error messages.\nconstexpr const char *glsl_std_450_name(uint32_t op) {\n  switch (op) {\n");
    for ins in glsl_insts {
        let opcode = json_u32(&ins["opcode"]);
        let name = str_of(ins, "opname");
        writeln!(h, "    case {opcode}: return \"{name}\";").unwrap();
        writeln!(rs, "    (\"{name}\", {opcode}),").unwrap();
    }
    h.push_str("    default: return \"?\";\n  }\n}\n\n");
    rs.push_str("];\n");
    h.push_str(
        "// Operands of a GLSL.std.450 instruction (after the set id and instruction number), or -1 when unknown. The\n\
         // extended set has no optional operands, so a well-formed OpExtInst has exactly 5 + this many words.\n\
         constexpr int glsl_std_450_operand_count(uint32_t op) {\n  switch (op) {\n",
    );
    for ins in glsl_insts {
        let opcode = json_u32(&ins["opcode"]);
        let ops = operands(ins);
        assert!(
            ops.iter().all(|o| o.get("quantifier").is_none()),
            "GLSL.std.450 operand with a quantifier"
        );
        writeln!(h, "    case {opcode}: return {};", ops.len()).unwrap();
    }
    h.push_str("    default: return -1;\n  }\n}\n\n} // namespace spv_grammar\n");

    std::fs::write(out_dir.join("spirv_grammar.gen.h"), h).expect("write spirv_grammar.gen.h");
    std::fs::write(out_dir.join("spirv_grammar.rs"), rs).expect("write spirv_grammar.rs");
}

fn rs_ident(name: &str) -> String {
    if name.starts_with(|c: char| c.is_ascii_digit()) {
        format!("_{name}")
    } else {
        name.to_string()
    }
}

fn rs_mod_name(kind: &str) -> String {
    let mut s = String::new();
    for (i, c) in kind.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                s.push('_');
            }
            s.push(c.to_ascii_lowercase());
        } else {
            s.push(c);
        }
    }
    s
}
