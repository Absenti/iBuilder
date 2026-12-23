//! `rt_build::make_job` against the shipped engine's `dmsh_rt_build.make_job`: 93 cases recorded by `tools/rt_cases.py` (`tests/fixtures/rt_cases.json`): the engine's own synthetic RTCore modules
//! (its `tests/test_dmsh_rt_build.py` builders), mutations of their control sections, and 60 random ones. Each case is the answer (the manifest, the translator's `rt` job, the SHA-256 and size
//! of the linked code, the local memory, every module's entries) or the exact text of the `InvalidModule` the Python raised.

use ibuilder_shaderbuild::rt_build::{RtRecord, make_job, module_entries_json, parse_module};
use serde_json::Value;

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

fn record(v: &Value) -> RtRecord {
    let key = match &v["key"] {
        Value::Number(n) => n.as_u64().unwrap(),
        Value::String(s) => u64::from_str_radix(s, 16).unwrap(),
        other => panic!("key {other}"),
    };
    RtRecord {
        key,
        control: unhex(v["control"].as_str().unwrap()),
        code: unhex(v["code"].as_str().unwrap()),
    }
}

#[test]
fn make_job_answers_and_refuses_as_the_engine_does() {
    let cases: Vec<Value> = serde_json::from_str(
        &std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/rt_cases.json"
        ))
        .unwrap(),
    )
    .unwrap();
    let (mut ok, mut err) = (0, 0);
    for case in &cases {
        let name = case["name"].as_str().unwrap();
        let result = if let Some(many) = case.get("many") {
            let base = record(&many["record"]);
            make_job((0..many["count"].as_u64().unwrap()).map(|k| RtRecord {
                key: k,
                ..base.clone()
            }))
        } else {
            make_job(case["records"].as_array().unwrap().iter().map(record))
        };
        match (
            result,
            case.get("ok").filter(|v| v.is_object()),
            case.get("error"),
        ) {
            (Ok(job), Some(want), _) => {
                assert_eq!(job.manifest(), want["manifest"], "{name}: manifest");
                assert_eq!(job.rt(), want["rt"], "{name}: rt");
                assert_eq!(
                    job.code.len() as u64,
                    want["code_len"].as_u64().unwrap(),
                    "{name}: code length"
                );
                assert_eq!(
                    job.local_memory_bytes as u64,
                    want["local_memory_bytes"].as_u64().unwrap(),
                    "{name}: local memory"
                );
                assert_eq!(
                    module_entries_json(&job),
                    want["module_entries"],
                    "{name}: module entries"
                );
                ok += 1;
            }
            (Err(e), None, Some(want)) => {
                assert_eq!(e, want.as_str().unwrap(), "{name}: the text of the refusal");
                err += 1;
            }
            (Ok(_), None, Some(want)) => {
                panic!("{name}: the engine refuses ({want}), this answers")
            }
            (Err(e), Some(_), _) => panic!("{name}: the engine answers, this refuses: {e}"),
            (Ok(_), None, None) | (Err(_), None, None) => panic!("{name}: no expectation recorded"),
        }
    }
    assert!(
        ok >= 30 && err >= 30,
        "the fixture should hold both answers and refusals: {ok} / {err}"
    );
    eprintln!("rt_build: {ok} answers and {err} refusals identical to the engine's");
}

#[test]
fn the_parser_of_the_split_and_this_one_agree_on_every_module_of_the_cases() {
    let cases: Vec<Value> = serde_json::from_str(
        &std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/rt_cases.json"
        ))
        .unwrap(),
    )
    .unwrap();
    let mut seen = 0;
    for case in &cases {
        let Some(records) = case.get("records").and_then(|r| r.as_array()) else {
            continue;
        };
        for v in records.iter().take(3) {
            let r = record(v);
            if r.control.len() < 0x68 {
                continue;
            }
            let u = |o: usize| u32::from_le_bytes(r.control[o..o + 4].try_into().unwrap()) as usize;
            let (size, offset) = (u(0x5c), u(0x60));
            if offset > r.control.len() || size > r.control.len() - offset {
                continue;
            }
            let meta = &r.control[offset..offset + size];
            let mine = parse_module(meta, &r.code, None).map(|_| ());
            let theirs = ibuilder_shadersplit::rt::parse_module(meta, &r.code);
            assert_eq!(
                mine, theirs,
                "{}: the two readers of RT metadata disagree",
                case["name"]
            );
            seen += 1;
        }
    }
    assert!(seen > 100, "{seen}");
}

#[test]
fn group_records_partitions_fingerprints_and_isolates_unparsed() {
    let cases: Vec<Value> = serde_json::from_str(
        &std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/rt_cases.json"
        ))
        .unwrap(),
    )
    .unwrap();
    let universal = cases
        .iter()
        .find(|c| c["name"].as_str() == Some("universal"))
        .unwrap();
    let base = record(&universal["records"].as_array().unwrap()[0]);
    let mut alt = base.clone();
    alt.key = base.key.wrapping_add(1);
    // Patch the inner fingerprint (first 16 bytes of inner metadata)
    let meta_off = u32::from_le_bytes(alt.control[0x60..0x64].try_into().unwrap()) as usize;
    let inner_off = meta_off
        + u32::from_le_bytes(
            alt.control[meta_off + 12..meta_off + 16]
                .try_into()
                .unwrap(),
        ) as usize;
    alt.control[inner_off] ^= 0xff;

    let bad = RtRecord {
        key: 0xdeadbeef,
        control: vec![0u8; 16],
        code: vec![0u8; 16],
    };
    let (groups, unparsed) =
        ibuilder_shaderbuild::rt_build::group_records(vec![base.clone(), alt.clone(), bad])
            .unwrap();
    assert_eq!(groups.len(), 2, "two distinct RTCore fingerprints");
    assert_eq!(unparsed.len(), 1);
    assert_eq!(unparsed[0].0, 0xdeadbeef);
}

#[test]
fn build_compiles_single_and_multi_fingerprint_rt_libraries_and_caches() {
    use ibuilder_shader::finish::abi;
    use ibuilder_shader::romfs::Image;
    use ibuilder_shader::tools::{ShaderTools, ToolRun};
    use ibuilder_shaderbuild::{BuildEnv, BuildOptions, Finished, Finisher, FnTools, build};
    use sha2::{Digest, Sha256};
    use std::collections::BTreeSet;

    struct DummyFin;
    impl Finisher for DummyFin {
        fn fingerprint(&self) -> String {
            "dummy-rt-fin".into()
        }
        fn finish(
            &self,
            _key: &str,
            _work: &std::path::Path,
            _job: &mut Value,
            _c1: &[u8],
            _tools: &dyn ShaderTools,
            _paired_locs: &dyn Fn(&str) -> Option<BTreeSet<u32>>,
        ) -> Finished {
            unreachable!("no non-RT shaders in this test")
        }
    }

    fn pkg_bytes(control: &[u8], code: &[u8]) -> (String, Vec<u8>) {
        let mut h = Sha256::new();
        h.update(&control[..control.len().min(0x30)]);
        h.update([0u8; 4]);
        if control.len() > 0x34 {
            h.update(&control[0x34..control.len().min(0x48)]);
        }
        h.update(code);
        let digest: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
        let key = digest[..16].to_string();
        let key_bytes: Vec<u8> = (0..8)
            .map(|i| u8::from_str_radix(&key[2 * i..2 * i + 2], 16).unwrap())
            .collect();
        let mut rec = vec![0u8; 0x38];
        rec[..8].copy_from_slice(b"BTCDBTCD");
        rec[8..16].copy_from_slice(&key_bytes);
        rec[0x28..0x2c].copy_from_slice(&(control.len() as u32).to_le_bytes());
        rec[0x2c..0x30].copy_from_slice(&(code.len() as u32).to_le_bytes());
        rec.extend_from_slice(code);
        rec.extend_from_slice(control);
        (key, rec)
    }

    let cases: Vec<Value> = serde_json::from_str(
        &std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/rt_cases.json"
        ))
        .unwrap(),
    )
    .unwrap();
    let universal = cases
        .iter()
        .find(|c| c["name"].as_str() == Some("universal"))
        .unwrap();
    let rec0 = universal["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(record)
        .find(|r| {
            ibuilder_shaderbuild::rt_build::parse_record(&r.control, &r.code)
                .unwrap()
                .entries
                .iter()
                .any(|e| e.kind() == 0)
        })
        .expect("raygen record in universal");
    let mut rec1 = rec0.clone();
    let meta_off = u32::from_le_bytes(rec1.control[0x60..0x64].try_into().unwrap()) as usize;
    let inner_off = meta_off
        + u32::from_le_bytes(
            rec1.control[meta_off + 12..meta_off + 16]
                .try_into()
                .unwrap(),
        ) as usize;
    rec1.control[inner_off] ^= 0xff;
    // Also tweak a byte inside control[0..0x30]? Wait: control[0..0x30] has schema/magic; tweak control[0x10] so the SHA-256 package key differs too!
    rec1.control[0x10] ^= 0x55;

    let (key0, pkg0) = pkg_bytes(&rec0.control, &rec0.code);
    let (key1, pkg1) = pkg_bytes(&rec1.control, &rec1.code);
    assert_ne!(key0, key1);

    let fake_tools = FnTools::new(
        std::sync::Arc::new(|argv: &[String]| {
            let jobs_path = &argv[0];
            let out_dir = std::path::Path::new(&argv[1]);
            let jobs: Vec<Value> =
                serde_json::from_slice(&std::fs::read(jobs_path).unwrap()).unwrap();
            for j in jobs {
                let key = j["key"].as_str().unwrap();
                let rt = &j["rt"];
                let entries = rt["entries"].as_array().unwrap();
                let max_id = entries
                    .iter()
                    .map(|e| e["id"].as_i64().unwrap())
                    .max()
                    .unwrap_or(0);
                let param_words = (abi::RT_MEMBERSHIP + max_id / 32 + 1 + 3) & !3;
                let mut as_map = serde_json::Map::new();
                for m in rt["modules"].as_array().unwrap() {
                    as_map.insert(
                        m["address"].as_u64().unwrap().to_string(),
                        serde_json::json!([0]),
                    );
                }
                let local_bytes = {
                    let rg = entries
                        .iter()
                        .filter(|e| e["kind"].as_u64() == Some(0))
                        .map(|e| e["frame"].as_i64().unwrap())
                        .max()
                        .unwrap_or(0);
                    let cb = entries
                        .iter()
                        .filter(|e| e["kind"].as_u64() != Some(0))
                        .map(|e| e["frame"].as_i64().unwrap())
                        .max()
                        .unwrap_or(0);
                    ((32i64.max(rg + cb)) + 31) & !31
                };
                let res = serde_json::json!({
                    "key": key,
                    "notes": [],
                    "rt": {
                        "version": 1,
                        "scene_binding": 1,
                        "parameters_binding": 2,
                        "errors_binding": 3,
                        "instance_sbt_binding": 4,
                        "core_offset": rt["core_offset"],
                        "descriptor_offset": rt["descriptor_offset"],
                        "image_class_base": abi::RT_IMAGE_CLASSES,
                        "membership_base": abi::RT_MEMBERSHIP,
                        "local_bytes": local_bytes,
                        "local_bias": abi::RT_LOCAL_BIAS,
                        "entries": entries,
                        "parameter_words": param_words,
                        "as_slots_by_module": as_map,
                    }
                });
                std::fs::write(out_dir.join(format!("{key}.spv")), b"SPV").unwrap();
                std::fs::write(
                    out_dir.join(format!("{key}.res.json")),
                    serde_json::to_vec(&res).unwrap(),
                )
                .unwrap();
            }
            ToolRun::ok()
        }),
        std::sync::Arc::new(|argv: &[String]| {
            if argv.first().map(String::as_str) == Some("--version") {
                return ToolRun {
                    rc: 0,
                    stdout: "spirv-cross test".into(),
                    stderr: String::new(),
                };
            }
            let out_idx = argv.iter().position(|a| a == "--output").unwrap() + 1;
            let msl = "#include <metal_stdlib>\nusing namespace metal;\nkernel void main0() {}\n";
            std::fs::write(&argv[out_idx], msl).unwrap();
            ToolRun::ok()
        }),
    );

    let root = std::env::temp_dir().join(format!("ibsb-rt-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let pkg_dir = root.join("pkg");
    let prof_dir = root.join("prof").join("0100000000000001");
    let out_dir = root.join("out");
    let cas_dir = root.join("cas");
    std::fs::create_dir_all(&pkg_dir).unwrap();
    std::fs::create_dir_all(&prof_dir).unwrap();
    std::fs::write(prof_dir.join("game.tsv"), "name\tRTTest\n").unwrap();
    std::fs::write(prof_dir.join("shader_facts.tsv"), "").unwrap();
    std::fs::write(pkg_dir.join("rt_main.bin"), &pkg0).unwrap();
    std::fs::write(
        prof_dir.join("shader_map.tsv"),
        format!("rt_main.bin\t0\traytracing\t{key0}\tsrc\n"),
    )
    .unwrap();

    let make_opts = |chain: &str| {
        let mut o = BuildOptions::new(
            &pkg_dir,
            &prof_dir,
            "0100000000000001",
            &out_dir,
            chain,
            &cas_dir,
        );
        o.jobs = 1;
        o.air_emit = false;
        o
    };
    let opts = make_opts(ibuilder_shaderbuild::SHADER_CHAIN);
    let fin = DummyFin;
    let log = |_: &str| {};
    let env = BuildEnv {
        tools: &fake_tools,
        finisher: &fin,
        log: &log,
        cancel: None,
    };

    // 1. Single-fingerprint RT catalog
    let rep1 = build(&opts, &env).unwrap();
    assert!(rep1.failures.is_empty(), "failures: {:?}", rep1.failures);
    assert_eq!(rep1.rt_modules, 1);
    assert_eq!(rep1.rt_libraries, 1);
    assert_eq!(rep1.ok, 1);
    assert!(rep1.failed.is_empty());
    let img_bytes = std::fs::read(&rep1.image).unwrap();
    let img = Image::open(&img_bytes).unwrap();
    assert!(img.find("rt_library_b.metal").is_some());
    let refl_ref = img
        .find("rt_library_b.json")
        .expect("rt_library_b.json present");
    let refl_doc: Value = serde_json::from_slice(img.bytes(refl_ref)).unwrap();
    let ios_opts = ibuilder_shader::finish::Options::ios_source_mode(false);
    assert_eq!(refl_doc["key"].as_str(), Some("rt_library_b"));
    assert_eq!(refl_doc["route"].as_str(), Some("B"));
    assert_eq!(
        refl_doc["chain"].as_str(),
        Some(ibuilder_shaderbuild::SHADER_CHAIN)
    );
    assert_eq!(refl_doc["stage"].as_str(), Some("rt"));
    assert_eq!(refl_doc["entry"].as_str(), Some("main0"));
    assert_eq!(
        refl_doc["chain_metal"].as_str(),
        Some(ios_opts.chain_metal.as_str())
    );
    assert_eq!(
        refl_doc["chain_compiler"].as_str(),
        Some(ios_opts.chain_compiler.as_str())
    );
    assert!(refl_doc["rt"]["catalog"].is_object());
    assert!(refl_doc["rt"]["module_entries"].is_object());
    assert!(refl_doc["rt"]["module_as_slots"].is_object());
    assert!(img.find("rt_library_b_index.json").is_none());

    // 2. Second build hits cache for rt_library
    let rep2 = build(&opts, &env).unwrap();
    assert_eq!(rep2.rt_libraries, 1);
    assert_eq!(rep2.cache_hit, 1);
    assert_eq!(rep2.cache_miss, 0);
    assert_eq!(rep2.translate_calls, 0);

    // 2b. Options with no effect on RT outputs do NOT invalidate the RT cache (R9-H7)
    let mut opts_noop = make_opts(ibuilder_shaderbuild::SHADER_CHAIN);
    opts_noop.minify_msl = !opts.minify_msl;
    opts_noop.fp16_fast = !opts.fp16_fast;
    opts_noop.lazy_variants = !opts.lazy_variants;
    opts_noop.struct_dedup = !opts.struct_dedup;
    let rep_noop = build(&opts_noop, &env).unwrap();
    assert_eq!(rep_noop.cache_hit, 1);
    assert_eq!(rep_noop.cache_miss, 0);

    // 2c. Translation options that DO affect RT outputs (xlate.debug / xlate.reduced / chain) invalidate the RT cache (R9-H7)
    let mut opts_dbg = make_opts(ibuilder_shaderbuild::SHADER_CHAIN);
    opts_dbg.xlate.debug = !opts.xlate.debug;
    let rep_dbg = build(&opts_dbg, &env).unwrap();
    assert_eq!(rep_dbg.cache_hit, 0);
    assert_eq!(rep_dbg.cache_miss, 1);

    let mut opts_red = make_opts(ibuilder_shaderbuild::SHADER_CHAIN);
    opts_red.xlate.reduced = !opts.xlate.reduced;
    let rep_red = build(&opts_red, &env).unwrap();
    assert_eq!(rep_red.cache_hit, 0);
    assert_eq!(rep_red.cache_miss, 1);

    // CODE_FP and chain must be embedded in the RT code fingerprint
    let fp = ibuilder_shaderbuild::rt_compile::rt_code_fingerprint(
        "fin",
        true,
        true,
        ibuilder_shaderbuild::SHADER_CHAIN,
    );
    assert!(fp.contains(ibuilder_shaderbuild::key::CODE_FP));
    assert_ne!(
        fp,
        ibuilder_shaderbuild::rt_compile::rt_code_fingerprint("fin", true, true, "other-chain")
    );

    // 3. Multi-fingerprint RT catalog produces per-fingerprint libraries + index
    let mut both = pkg0.clone();
    both.extend_from_slice(&pkg1);
    std::fs::write(pkg_dir.join("rt_main.bin"), &both).unwrap();
    std::fs::write(
        prof_dir.join("shader_map.tsv"),
        format!(
            "rt_main.bin\t0\traytracing\t{key0}\tsrc0\nrt_main.bin\t1\traytracing\t{key1}\tsrc1\n"
        ),
    )
    .unwrap();
    let rep3 = build(&opts, &env).unwrap();
    assert_eq!(rep3.rt_modules, 2);
    assert_eq!(rep3.rt_libraries, 2);
    assert_eq!(rep3.ok, 2);
    let img3_bytes = std::fs::read(&rep3.image).unwrap();
    let img3 = Image::open(&img3_bytes).unwrap();
    let idx_ref = img3.find("rt_library_b_index.json").expect("index present");
    let idx_doc: Value = serde_json::from_slice(img3.bytes(idx_ref)).unwrap();
    let libs = idx_doc["libraries"].as_object().unwrap();
    assert_eq!(libs.len(), 2);
    assert!(libs.contains_key(&key0));
    assert!(libs.contains_key(&key1));
    assert_ne!(libs[&key0], libs[&key1]);

    let _ = std::fs::remove_dir_all(&root);
}
