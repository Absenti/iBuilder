//! The two experimental `.metal` passes of Réglages › Expérimental: FP16 relaxation of the pixel shaders (`BuildOptions::fp16_relax`, `shader_fp16_relax`) and the structural
//! deduplication (`BuildOptions::struct_dedup`, `shader_struct_dedup`). A synthetic game, no engine: the finisher writes sources whose shape the test chooses.
mod synth;
use ibuilder_shader::tools::ShaderTools;
use ibuilder_shaderbuild::finish::{Finished, Finisher};
use ibuilder_shaderbuild::{BuildEnv, BuildOptions, BuildReport, build};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::Mutex;
use synth::{CHAIN, key_of, scratch, tools};

/// shader `i`: the same fragment shader for every even `i`, its SPIRV-Cross temporaries numbered from `100 * i` (so the texts differ); an odd `i` computes something else.
/// `comment_on`: the index whose source carries one more comment (structurally different, never merged). `bound_apart`: the index whose reflection binds something else (never merged).
/// Every reflection starts with the names of its shader, as `ibuilder_shader::finish` writes them: no two are the same file.
struct Shaped {
    comment_on: Option<usize>,
    bound_apart: Option<usize>,
}

fn index_of(key: &str) -> usize {
    (0..64)
        .find(|i| key_of(*i) == key)
        .expect("a synthetic key")
}

impl Finisher for Shaped {
    fn fingerprint(&self) -> String {
        "shaped".into()
    }
    fn finish(
        &self,
        key: &str,
        _work: &Path,
        _job: &mut Value,
        _c1: &[u8],
        _tools: &dyn ShaderTools,
        _paired: &dyn Fn(&str) -> Option<BTreeSet<u32>>,
    ) -> Finished {
        let i = index_of(key);
        let t = 100 * i;
        let scale = if i.is_multiple_of(2) { "0.5" } else { "0.25" };
        let extra = if self.comment_on == Some(i) {
            "// dm: note\n"
        } else {
            ""
        };
        let metal = format!(
            "#include <metal_stdlib>\nusing namespace metal;\n{extra}fragment float4 main0() {{\n    float4 albedo = float4(0.8, 0.4, 0.2, 1.0);\n    float4 _{t} = float4(albedo) * {scale};\n    return _{t};\n}}\n"
        );
        let paired = i.is_multiple_of(3).then(|| key_of(i + 1));
        let slot = if self.bound_apart == Some(i) { 4 } else { 3 };
        let refl = serde_json::json!({
            "key": format!("{key}_b"), "route": "B", "chain": CHAIN, "dm_ctl": key, "source": format!("pkg#{i}"), "pc_paired": paired,
            "stage": "ps", "bindings": [slot],
        });
        Finished {
            status: "ok".into(),
            detail: String::new(),
            refl: None,
            outputs: vec![
                (format!("{key}_b.metal"), metal.into_bytes()),
                (format!("{key}_b.json"), refl.to_string().into_bytes()),
            ],
            ps_locs: BTreeSet::new(),
            log: Vec::new(),
            final_spv: None,
        }
    }
}

fn options(root: &Path, out: &str) -> BuildOptions {
    let mut o = BuildOptions::new(
        &root.join("pkg"),
        &root.join("profile"),
        "G",
        &root.join(out),
        CHAIN,
        &root.join(format!("cas-{out}")),
    );
    o.jobs = 3;
    o.tables = false;
    o.pulling = false;
    o.follow_stop = false;
    o.cache_keep = false;
    o.tool_memo = false;
    o.minify_msl = false;
    o.fp16_fast = false;
    o.fp16_relax = false;
    o.struct_dedup = false;
    o
}

fn run(o: &BuildOptions, fin: &dyn Finisher) -> (BuildReport, Vec<String>) {
    let t = tools(0);
    let lines = Mutex::new(Vec::<String>::new());
    let log = |l: &str| lines.lock().unwrap().push(l.to_string());
    let r = build(
        o,
        &BuildEnv {
            tools: &t,
            finisher: fin,
            log: &log,
            cancel: None,
        },
    )
    .expect("a build");
    (r, lines.into_inner().unwrap())
}

fn count(hay: &[u8], needle: &str) -> usize {
    hay.windows(needle.len())
        .filter(|w| *w == needle.as_bytes())
        .count()
}

#[test]
fn both_passes_are_off_by_default_and_change_nothing() {
    let root = scratch("sdf-off");
    synth::write_game(&root, "G", 8);
    let fin = Shaped {
        comment_on: None,
        bound_apart: None,
    };
    let (r, log) = run(&options(&root, "out"), &fin);
    let img = fs::read(&r.image).unwrap();
    assert_eq!(count(&img, "half4 albedo"), 0);
    assert!(
        !log.iter()
            .any(|l| l.starts_with("fp16 relax") || l.starts_with("struct dedup")),
        "{log:?}"
    );
}

#[test]
fn fp16_relax_rewrites_the_safe_pixel_shader_temporaries() {
    let root = scratch("sdf-fp16");
    synth::write_game(&root, "G", 8);
    let fin = Shaped {
        comment_on: None,
        bound_apart: None,
    };
    let mut o = options(&root, "out");
    o.fp16_relax = true;
    let (r, log) = run(&o, &fin);
    let img = fs::read(&r.image).unwrap();
    assert_eq!(
        count(&img, "half4 albedo = half4(float4(0.8, 0.4, 0.2, 1.0));"),
        8
    );
    assert!(
        log.iter()
            .any(|l| l == "fp16 relax: 8 pixel shader source(s) relaxed"),
        "{log:?}"
    );
}

#[test]
fn struct_dedup_merges_only_structurally_identical_sources() {
    let root = scratch("sdf-dedup");
    let n = 8;
    synth::write_game(&root, "G", n);
    // shader 2 carries a comment, shader 5 binds something else: they stay themselves. Even shaders 0, 4, 6 are one shape (2 merge into the first), odd 1, 3, 7 another (2 merge).
    let fin = Shaped {
        comment_on: Some(2),
        bound_apart: Some(5),
    };
    let mut o = options(&root, "out");
    o.struct_dedup = true;
    let (r, log) = run(&o, &fin);
    assert!(
        log.iter()
            .any(|l| l
                == "struct dedup: 4 .metal source(s) replaced by a structurally identical one"),
        "{log:?}"
    );
    let img = fs::read(&r.image).unwrap();
    assert_eq!(count(&img, "// dm: note"), 1);

    // the same build without the pass: every shader keeps its own temporaries
    let (r0, _) = run(&options(&root, "out0"), &fin);
    let plain = fs::read(&r0.image).unwrap();
    let distinct = |img: &[u8]| {
        (0..n)
            .filter(|i| count(img, &format!("float4 _{} =", 100 * i)) > 0)
            .count()
    };
    assert_eq!(distinct(&plain), n);
    assert_eq!(distinct(&img), n - 4);
}
