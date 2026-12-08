//! Verifies that zero-disk in-memory shader translation + SPIRV-Cross (`FnTools::with_mem`)
//! produces a byte-identical `b-<chain>.img` to the file-based path while creating zero `group_*`
//! directories under `_work/tmp`.
mod synth;

use ibuilder_shader::tools::{MemXlateItem, MemXlateResult, ShaderTools, ToolRun};
use ibuilder_shaderbuild::finish::{Finished, Finisher, MemShaderInput, Partners};
use ibuilder_shaderbuild::tools::FnTools;
use ibuilder_shaderbuild::{BuildEnv, BuildOptions, build};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

struct ParityFinisher;

impl Finisher for ParityFinisher {
    fn fingerprint(&self) -> String {
        "parity-finisher-1".into()
    }

    fn finish(
        &self,
        key: &str,
        work: &Path,
        _job: &mut Value,
        _c1: &[u8],
        tools: &dyn ShaderTools,
        _paired_locs: &dyn Fn(&str) -> Option<BTreeSet<u32>>,
    ) -> Finished {
        let _spv = fs::read(work.join(format!("{key}.spv"))).unwrap();
        let res = fs::read(work.join(format!("{key}.res.json"))).unwrap();
        let r = tools.spirv_cross(&[
            "--msl".into(),
            work.join(format!("{key}.spv"))
                .to_string_lossy()
                .into_owned(),
        ]);
        let msl = format!(
            "// {key} res={}\n{}",
            String::from_utf8_lossy(&res),
            r.stdout
        );
        Finished {
            status: "ok".into(),
            detail: String::new(),
            refl: Some(serde_json::json!({"key": key})),
            outputs: vec![(format!("{key}_b.metal"), msl.into_bytes())],
            ps_locs: BTreeSet::new(),
            log: vec![],
            final_spv: None,
        }
    }

    fn finish_with_mem(
        &self,
        key: &str,
        _work: &Path,
        _job: &mut Value,
        _c1: &[u8],
        tools: &dyn ShaderTools,
        _partners: &dyn Partners,
        mem: MemShaderInput<'_>,
    ) -> Finished {
        let r = tools
            .spirv_cross_mem(mem.spv, &["--msl".into()])
            .expect("in-memory spirv_cross_mem");
        let msl = format!(
            "// {key} res={}\n{}",
            String::from_utf8_lossy(mem.res_json),
            r.stdout
        );
        Finished {
            status: "ok".into(),
            detail: String::new(),
            refl: Some(serde_json::json!({"key": key})),
            outputs: vec![(format!("{key}_b.metal"), msl.into_bytes())],
            ps_locs: BTreeSet::new(),
            log: vec![],
            final_spv: None,
        }
    }
}

#[test]
fn in_memory_build_is_byte_identical_and_writes_no_group_dirs() {
    let root = synth::scratch("in-memory-parity");
    let game = "0100000000000001";
    synth::write_game(&root, game, 12);

    let disk_tools = synth::tools(0);
    let mem_xlate_calls = Arc::new(AtomicUsize::new(0));
    let mem_spvc_calls = Arc::new(AtomicUsize::new(0));
    let xc = mem_xlate_calls.clone();
    let sc = mem_spvc_calls.clone();

    let mem_tools = FnTools::new(
        Arc::new(|_: &[String]| panic!("file-based xlate must not be called in memory mode")),
        Arc::new(|a: &[String]| {
            if a == ["--version"] {
                ToolRun {
                    rc: 0,
                    stdout: "stand-in 1\n".into(),
                    stderr: String::new(),
                }
            } else {
                panic!("file-based spirv_cross must not be called in memory mode: {a:?}");
            }
        }),
    )
    .with_mem(
        Some(Arc::new(move |jobs_json: &str, codes: &[(&str, &[u8])]| {
            xc.fetch_add(1, Ordering::Relaxed);
            let jobs: Value = serde_json::from_str(jobs_json).unwrap();
            let code_map: HashMap<&str, &[u8]> = codes.iter().copied().collect();
            let mut items = HashMap::new();
            for j in jobs.as_array().unwrap() {
                let k = j["key"].as_str().unwrap();
                assert!(code_map.contains_key(k), "missing code for {k}");
                items.insert(
                    k.to_string(),
                    MemXlateItem {
                        spv: b"spv".to_vec(),
                        reader_spv: None,
                        res_json: b"{}".to_vec(),
                    },
                );
            }
            Some(MemXlateResult {
                items,
                stderr: String::new(),
                rc: 0,
            })
        })),
        Some(Arc::new(move |_spv: &[u8], _argv: &[String]| {
            sc.fetch_add(1, Ordering::Relaxed);
            Some(ToolRun::ok())
        })),
    );

    let finisher = ParityFinisher;
    let out_disk = root.join("out-disk");
    let out_mem = root.join("out-mem");
    let mut o_disk = BuildOptions::new(
        &root.join("pkg"),
        &root.join("profile"),
        game,
        &out_disk,
        synth::CHAIN,
        &root.join("cas-disk"),
    );
    o_disk.jobs = 2;
    o_disk.tables = false;
    o_disk.pulling = false;
    o_disk.tool_memo = false;

    let mut o_mem = BuildOptions::new(
        &root.join("pkg"),
        &root.join("profile"),
        game,
        &out_mem,
        synth::CHAIN,
        &root.join("cas-mem"),
    );
    o_mem.jobs = 2;
    o_mem.tables = false;
    o_mem.pulling = false;
    o_mem.tool_memo = false;
    o_mem.keep_work = true;

    let r_disk = build(
        &o_disk,
        &BuildEnv {
            tools: &disk_tools,
            finisher: &finisher,
            log: &|_| {},
            cancel: None,
        },
    )
    .expect("disk build");

    let r_mem = build(
        &o_mem,
        &BuildEnv {
            tools: &mem_tools,
            finisher: &finisher,
            log: &|_| {},
            cancel: None,
        },
    )
    .expect("mem build");

    assert_eq!(r_disk.ok, 12);
    assert_eq!(r_mem.ok, 12);
    assert!(mem_xlate_calls.load(Ordering::Relaxed) >= 1);
    assert!(mem_spvc_calls.load(Ordering::Relaxed) >= 1);

    let img_disk = fs::read(&r_disk.image).unwrap();
    let img_mem = fs::read(&r_mem.image).unwrap();
    assert_eq!(
        img_disk, img_mem,
        "in-memory build image must be byte-identical to disk build"
    );

    let tmp_dir = out_mem.join("_work").join("tmp");
    let group_entries: Vec<_> = fs::read_dir(&tmp_dir)
        .map(|rd| rd.flatten().collect())
        .unwrap_or_default();
    assert!(
        group_entries.is_empty(),
        "expected zero group_* entries under _work/tmp, found {}",
        group_entries.len()
    );

    let _ = fs::remove_dir_all(&root);
}
