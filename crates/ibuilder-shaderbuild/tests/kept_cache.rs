//! A cache that is kept (`BuildOptions::cache_keep`, the pipeline's `shader_cache_keep=1`) and the order of the work (`BuildOptions::priority`): neither changes the library's bytes. A synthetic game,
//! no engine: the finisher writes files that depend on the shader's code, so a hit that served other bytes would show.
mod synth;
use ibuilder_shader::tools::ShaderTools;
use ibuilder_shaderbuild::cache::MAGIC_PACKED;
use ibuilder_shaderbuild::finish::{Finished, Finisher};
use ibuilder_shaderbuild::{BuildEnv, BuildOptions, BuildReport, build};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use synth::{CHAIN, key_of, scratch, tools};

struct Coded {
    fp: &'static str,
    calls: AtomicUsize,
}

impl Finisher for Coded {
    fn fingerprint(&self) -> String {
        self.fp.into()
    }
    fn finish(
        &self,
        key: &str,
        work: &Path,
        _job: &mut Value,
        c1: &[u8],
        _tools: &dyn ShaderTools,
        _paired: &dyn Fn(&str) -> Option<BTreeSet<u32>>,
    ) -> Finished {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let code = fs::read(work.join(format!("{key}.bin"))).expect("the shader's code file");
        // a body that packs well and is not tiny, so the packed entry is smaller than the plain one
        let mut metal = format!("// shader {key}\n").into_bytes();
        for i in 0..200 {
            metal.extend(format!("float _{i} = in.m_{}.x; // {}\n", i % 7, code.len()).bytes());
        }
        metal.extend(&code);
        metal.extend(format!("\n// c1 {}\n", c1.len()).bytes());
        Finished {
            status: "ok".into(),
            detail: String::new(),
            refl: None,
            outputs: vec![
                (format!("{key}_b.metal"), metal),
                (
                    format!("{key}_b.json"),
                    format!("{{\"n\": {}}}\n", code.len()).into_bytes(),
                ),
            ],
            ps_locs: BTreeSet::new(),
            log: Vec::new(),
            final_spv: None,
        }
    }
}

fn record(key: &str) -> Vec<u8> {
    let mut r = b"BTCDBTCD".to_vec();
    r.extend((0..8).map(|i| u8::from_str_radix(&key[2 * i..2 * i + 2], 16).unwrap()));
    r.extend([0u8; 0x28]);
    r.extend(format!("code of {key} ").repeat(6).bytes());
    let mut ctl = vec![0u8; 0x800];
    ctl[..4].copy_from_slice(&[0x34, 0x12, 0x76, 0x98]);
    r.extend(ctl);
    r
}

/// `n` shaders; `seen`: the indices `shader_seen.tsv` names, `manifest`: those an `S` row of `pso_manifest.tsv` names
fn write_game(root: &Path, n: usize, seen: &[usize], manifest: &[usize]) {
    let g = root.join("profile").join("G");
    fs::create_dir_all(&g).unwrap();
    fs::create_dir_all(root.join("pkg")).unwrap();
    fs::write(g.join("game.tsv"), "title_id\tG\n").unwrap();
    let mut bin = Vec::new();
    for i in 0..n {
        bin.extend(record(&key_of(i)));
    }
    fs::write(root.join("pkg").join("ps_main.bin"), bin).unwrap();
    fs::write(g.join("shader_map.tsv"), synth::map_text(n)).unwrap();
    for t in ["shader_facts.tsv", "shader_pairs.tsv", "pso_pairs.tsv"] {
        fs::write(g.join(t), "").unwrap();
    }
    if !seen.is_empty() {
        let t: String = seen.iter().map(|i| format!("{}\n", key_of(*i))).collect();
        fs::write(g.join("shader_seen.tsv"), format!("# seen\n{t}")).unwrap();
    }
    if !manifest.is_empty() {
        let t: String = manifest
            .iter()
            .map(|i| format!("S\t{}\tps\n", key_of(*i)))
            .collect();
        fs::write(g.join("pso_manifest.tsv"), format!("# seed\n{t}")).unwrap();
    }
}

fn options(root: &Path, out: &str, cas: &Path) -> BuildOptions {
    let mut o = BuildOptions::new(
        &root.join("pkg"),
        &root.join("profile"),
        "G",
        &root.join(out),
        CHAIN,
        cas,
    );
    o.jobs = 3;
    o.tables = false;
    o.pulling = false;
    o.follow_stop = false;
    // the process-wide switches of the pipeline are other tests' (and off): everything these tests turn on, they turn on here
    o.cache_keep = false;
    o.tool_memo = false;
    o.priority = true;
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

fn entries(cas: &Path) -> Vec<PathBuf> {
    let root = cas.join(format!("cas-{CHAIN}.dmsb"));
    let mut v = Vec::new();
    for d in fs::read_dir(root).unwrap().flatten() {
        if d.file_type().unwrap().is_dir() && d.file_name().len() == 2 {
            for f in fs::read_dir(d.path()).unwrap().flatten() {
                v.push(f.path());
            }
        }
    }
    v.sort();
    v
}

#[test]
fn a_kept_cache_serves_the_next_build_the_same_library() {
    let root = scratch("kept-a");
    let n = 30;
    write_game(&root, n, &[], &[]);
    let cas = root.join("cas");
    let fin = |fp| Coded {
        fp,
        calls: AtomicUsize::new(0),
    };

    // the reference: a build with no kept cache (and none before it)
    let plain = fin("fp");
    let (r0, _) = run(&options(&root, "out0", &root.join("cas0")), &plain);
    let want = fs::read(&r0.image).unwrap();
    assert_eq!(plain.calls.load(Ordering::SeqCst), n);

    // cold with a kept cache: the same library; the entries end up packed, and smaller than the plain ones
    let mut o = options(&root, "out1", &cas);
    o.cache_keep = true;
    let cold = fin("fp");
    let (r1, log1) = run(&o, &cold);
    assert_eq!(fs::read(&r1.image).unwrap(), want);
    assert_eq!(cold.calls.load(Ordering::SeqCst), n);
    let es = entries(&cas);
    assert_eq!(es.len(), n);
    assert!(
        es.iter()
            .all(|e| fs::read(e).unwrap().starts_with(MAGIC_PACKED)),
        "every entry is packed once the build is over"
    );
    assert!(
        log1.iter()
            .any(|l| l.contains(&format!("{n} entries packed"))),
        "{log1:?}"
    );

    // warm: every shader is a hit, the finisher is not called, the library is the same, the cache is not rewritten
    let before: Vec<Vec<u8>> = es.iter().map(|e| fs::read(e).unwrap()).collect();
    let mut o = options(&root, "out2", &cas);
    o.cache_keep = true;
    let warm = fin("fp");
    let (r2, _) = run(&o, &warm);
    assert_eq!((r2.cache_hit, r2.cache_miss), (n, 0));
    assert_eq!(warm.calls.load(Ordering::SeqCst), 0);
    assert_eq!(fs::read(&r2.image).unwrap(), want);
    assert_eq!(
        es.iter().map(|e| fs::read(e).unwrap()).collect::<Vec<_>>(),
        before
    );

    // a build that does not keep reads the packed cache as well
    let reader = fin("fp");
    let (r3, _) = run(&options(&root, "out3", &cas), &reader);
    assert_eq!(r3.cache_hit, n);
    assert_eq!(fs::read(&r3.image).unwrap(), want);

    // a damaged packed entry is a miss for that shader alone: it is made again (and the entry written again), the library is the same
    let mut bad = before[4].clone();
    let k = bad.len() - 9;
    bad[k] ^= 0x55;
    fs::write(&es[4], &bad).unwrap();
    let mut o = options(&root, "out4", &cas);
    o.cache_keep = true;
    let heal = fin("fp");
    let (r4, _) = run(&o, &heal);
    assert_eq!((r4.cache_hit, r4.cache_miss), (n - 1, 1));
    assert_eq!(fs::read(&r4.image).unwrap(), want);
    assert_eq!(
        fs::read(&es[4]).unwrap(),
        before[4],
        "written again, packed, the same bytes"
    );

    // the library's digests table names every shader: the next rebuild can take them from this image
    let table =
        fs::read_to_string(root.join("out4").join(format!("b-{CHAIN}.img.digests"))).unwrap();
    assert_eq!(table.lines().count(), n + 1);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_games_own_shaders_first_changes_no_byte() {
    let root = scratch("kept-b");
    let n = 40;
    // shaders 30..34 are seen, 10..20 are in the manifest, the rest are named by nothing
    write_game(
        &root,
        n,
        &[30, 31, 32, 33, 34],
        &(10..20).collect::<Vec<_>>(),
    );
    let fin = || Coded {
        fp: "fp",
        calls: AtomicUsize::new(0),
    };
    // one worker: the order the shaders are finished in is the order they are taken in
    let mut o = options(&root, "out-p", &root.join("cas-p"));
    o.jobs = 1;
    o.priority = true;
    let (rp, log) = run(&o, &fin());
    assert!(
        log.iter().any(|l| l.contains("shader order: 5 of 40 shaders to translate are in shader_seen.tsv, 10 more in pso_manifest.tsv, 25 the rest")),
        "{log:?}"
    );
    assert!(
        log.iter()
            .any(|l| l.contains("shader_seen.tsv are all finished: 5 of 40")),
        "{log:?}"
    );
    assert!(
        log.iter()
            .any(|l| l.contains("pso_manifest.tsv are all finished: 15 of 40")),
        "{log:?}"
    );
    let mut o = options(&root, "out-n", &root.join("cas-n"));
    o.jobs = 1;
    o.priority = false;
    let (rn, log) = run(&o, &fin());
    assert!(!log.iter().any(|l| l.contains("shader order")), "{log:?}");
    assert_eq!(fs::read(&rp.image).unwrap(), fs::read(&rn.image).unwrap());
    let _ = fs::remove_dir_all(&root);
}

struct MixedAir {
    fp: &'static str,
}

impl Finisher for MixedAir {
    fn fingerprint(&self) -> String {
        self.fp.into()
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
        let idx = u64::from_str_radix(key, 16).unwrap_or(0);
        let outputs = if idx.is_multiple_of(2) {
            vec![
                (format!("{key}_b.metallib"), b"MTLBfake".to_vec()),
                (format!("{key}_bx.metallib"), b"MTLBbx".to_vec()),
                (format!("{key}_b.json"), b"{}\n".to_vec()),
            ]
        } else {
            vec![
                (format!("{key}_b.metal"), b"// fallback\n".to_vec()),
                (format!("{key}_b.json"), b"{}\n".to_vec()),
            ]
        };
        Finished {
            status: "ok".into(),
            detail: String::new(),
            refl: None,
            outputs,
            ps_locs: BTreeSet::new(),
            log: Vec::new(),
            final_spv: None,
        }
    }
}

#[test]
fn air_counts_include_cas_cache_hits_on_resumed_build() {
    let root = scratch("kept-air");
    let cas = root.join("cas");
    let fin = MixedAir { fp: "mixed-air" };

    // Build 1: 8 shaders (4 .metallib, 4 .metal fallback), all misses, cached in CAS
    write_game(&root, 8, &[], &[]);
    let mut o1 = options(&root, "out1", &cas);
    o1.air_emit = true;
    o1.cache_keep = true;
    let (r1, log1) = run(&o1, &fin);
    assert_eq!((r1.cache_hit, r1.cache_miss), (0, 8));
    assert_eq!((r1.air_emitted, r1.air_fallback), (4, 4));
    assert_eq!(r1.air_emitted + r1.air_fallback, r1.shaders);
    assert!(
        log1.iter()
            .any(|l| l.contains("air emit: 4 .metallib") && l.contains("4 .metal fallback")),
        "{log1:?}"
    );

    // Build 2: 100% cache hit -> air_emitted + air_fallback must still match shaders (not 0 + 0)
    let mut o2 = options(&root, "out2", &cas);
    o2.air_emit = true;
    o2.cache_keep = true;
    let (r2, log2) = run(&o2, &fin);
    assert_eq!((r2.cache_hit, r2.cache_miss), (8, 0));
    assert_eq!((r2.air_emitted, r2.air_fallback), (4, 4));
    assert_eq!(r2.air_emitted + r2.air_fallback, r2.shaders);
    assert!(
        log2.iter()
            .any(|l| l.contains("air emit: 4 .metallib") && l.contains("4 .metal fallback")),
        "{log2:?}"
    );

    // Build 3: resumed/grown build (8 cache hits + 2 new misses: 1 .metallib + 1 .metal) -> 5 + 5 == 10
    write_game(&root, 10, &[], &[]);
    let mut o3 = options(&root, "out3", &cas);
    o3.air_emit = true;
    o3.cache_keep = true;
    let (r3, log3) = run(&o3, &fin);
    assert_eq!((r3.cache_hit, r3.cache_miss), (8, 2));
    assert_eq!((r3.air_emitted, r3.air_fallback), (5, 5));
    assert_eq!(r3.air_emitted + r3.air_fallback, r3.shaders);
    assert!(
        log3.iter()
            .any(|l| l.contains("air emit: 5 .metallib") && l.contains("5 .metal fallback")),
        "{log3:?}"
    );

    let _ = fs::remove_dir_all(&root);
}

/// The free space is asked once the build knows what it has to translate: a build that cannot fit stops there, with what it needs and what there is, and one that fits is not touched
#[test]
fn a_build_that_cannot_fit_is_refused_before_the_first_translation() {
    let root = scratch("space");
    let n = 300;
    write_game(&root, n, &[], &[]);
    let fin = Coded {
        fp: "fp",
        calls: AtomicUsize::new(0),
    };
    let try_build = |o: &BuildOptions| {
        build(
            o,
            &BuildEnv {
                tools: &tools(0),
                finisher: &fin,
                log: &|_: &str| {},
                cancel: None,
            },
        )
    };
    let mut o = options(&root, "out", &root.join("cas"));
    o.free_space = Some(|_| 1 << 20);
    let e = try_build(&o).unwrap_err();
    assert!(
        e.starts_with(ibuilder_pipeline::shaders::NO_SPACE) && e.contains("GB free"),
        "{e}"
    );
    assert_eq!(fin.calls.load(Ordering::SeqCst), 0);
    assert!(!root.join("out/_work/stage").exists() && !root.join("out/_work/tmp").exists());
    // free space that cannot be read stops nothing
    o.free_space = Some(|_| -1);
    let (r, _) = run(&o, &fin);
    assert_eq!(r.ok, n);
    // everything is in the cache: only the library is left to write, and the build does not guess
    o.free_space = Some(|_| 1);
    let (r, _) = run(&o, &fin);
    assert_eq!((r.ok, r.cache_miss), (n, 0));
    fs::remove_dir_all(&root).unwrap();
}

/// A cache that is not kept writes its records raw. When the drive has no room for that, they are compressed and the build goes on, instead of being refused
#[test]
fn a_build_short_of_space_compresses_its_records_instead_of_being_refused() {
    static FREE: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    let root = scratch("tight");
    let n = 300;
    write_game(&root, n, &[], &[]);
    let fin = Coded {
        fp: "fp",
        calls: AtomicUsize::new(0),
    };
    // between what the build needs at least with compressed records and with raw ones (`space_need`: 7 times the split's bytes, 0.17 of it for the library)
    let split = fs::metadata(root.join("pkg").join("ps_main.bin"))
        .unwrap()
        .len();
    FREE.store(6 * split as i64, Ordering::SeqCst);
    let options_in = |out: &str, cas: &str, single: bool| {
        let mut o = options(&root, out, &root.join(cas));
        o.single_file_cas = single;
        o.cache_keep = false;
        o.dedup_extents = true;
        o
    };
    // the folder cache cannot compress: refused, as the single-file one was
    let mut o = options_in("folder", "cas0", false);
    o.free_space = Some(|_| FREE.load(Ordering::SeqCst));
    let e = build(
        &o,
        &BuildEnv {
            tools: &tools(0),
            finisher: &fin,
            log: &|_: &str| {},
            cancel: None,
        },
    )
    .unwrap_err();
    assert!(e.starts_with(ibuilder_pipeline::shaders::NO_SPACE), "{e}");

    let version = |cas: &str| {
        let pack = fs::read(root.join(cas).join(format!("cas-{CHAIN}.pack"))).unwrap();
        u32::from_le_bytes(pack[8..12].try_into().unwrap())
    };
    let mut o = options_in("tight", "cas1", true);
    o.free_space = Some(|_| FREE.load(Ordering::SeqCst));
    let (tight, log) = run(&o, &fin);
    assert_eq!((tight.ok, tight.cache_miss), (n, n));
    assert!(
        log.iter().any(|l| l.contains("its entries are compressed")),
        "{log:?}"
    );
    assert_eq!(version("cas1"), 1, "compressed records");

    // with room, raw records and the same library
    let (roomy, log) = run(&options_in("roomy", "cas2", true), &fin);
    assert!(
        !log.iter().any(|l| l.contains("its entries are compressed")),
        "{log:?}"
    );
    assert_eq!(version("cas2"), 2, "raw records");
    assert_eq!(
        fs::read(&tight.image).unwrap(),
        fs::read(&roomy.image).unwrap()
    );
    fs::remove_dir_all(&root).unwrap();
}

/// Room seen at the start can be gone, or have been judged too well: the build asks again as it goes, and compresses the records still to write when they no longer fit
#[test]
fn a_build_that_outgrows_its_room_compresses_the_records_left_to_write() {
    static ASKED: AtomicUsize = AtomicUsize::new(0);
    let root = scratch("outgrow");
    let n = 600;
    write_game(&root, n, &[], &[]);
    let fin = Coded {
        fp: "fp",
        calls: AtomicUsize::new(0),
    };
    let options_in = |out: &str, cas: &str| {
        let mut o = options(&root, out, &root.join(cas));
        o.single_file_cas = true;
        o.cache_keep = false;
        o.dedup_extents = true;
        o
    };
    // the record versions of a pack, in the order they were appended: 2 raw, 1 compressed
    let versions = |cas: &str| {
        let pack = fs::read(root.join(cas).join(format!("cas-{CHAIN}.pack"))).unwrap();
        let (mut at, mut out) = (0usize, Vec::new());
        while at < pack.len() {
            let digest = u16::from_le_bytes(pack[at + 12..at + 14].try_into().unwrap()) as usize;
            let body = at + 14 + digest;
            out.push(u32::from_le_bytes(
                pack[at + 8..at + 12].try_into().unwrap(),
            ));
            at = body + 8 + u64::from_le_bytes(pack[body..body + 8].try_into().unwrap()) as usize;
        }
        out
    };

    // plenty of room all along: every record raw
    let mut o = options_in("roomy", "cas-roomy");
    o.free_space = Some(|_| 1 << 40);
    let (roomy, _) = run(&o, &fin);
    assert!(versions("cas-roomy").iter().all(|v| *v == 2));
    // and short from the start: every record compressed
    let mut o = options_in("short", "cas-short");
    o.free_space = Some(|_| 6 * 1024 * 1024);
    let (short, _) = run(&o, &fin);
    assert!(versions("cas-short").iter().all(|v| *v == 1));

    // room when it starts, none left later
    let mut o = options_in("outgrow", "cas-mixed");
    o.free_space = Some(|_| {
        if ASKED.fetch_add(1, Ordering::SeqCst) == 0 {
            1 << 40
        } else {
            1 << 20
        }
    });
    let (mixed, log) = run(&o, &fin);
    assert_eq!((mixed.ok, mixed.cache_miss), (n, n));
    let v = versions("cas-mixed");
    assert_eq!((v.len(), v[0], v[n - 1]), (n, 2, 1), "raw, then compressed");
    assert_eq!(
        log.iter()
            .filter(|l| l.contains("still to write are compressed"))
            .count(),
        1,
        "{log:?}"
    );

    // the library holds the same bytes whatever the records were, and a build again takes every shader from the mixed pack
    let library = fs::read(&roomy.image).unwrap();
    assert_eq!(fs::read(&short.image).unwrap(), library);
    assert_eq!(fs::read(&mixed.image).unwrap(), library);
    let (again, _) = run(&options_in("again", "cas-mixed"), &fin);
    assert_eq!((again.cache_hit, again.cache_miss), (n, 0));
    assert_eq!(fs::read(&again.image).unwrap(), library);
    fs::remove_dir_all(&root).unwrap();
}

/// Purgeable space may not come back in time: raw records are chosen on the strict free space. Refusing still goes by the space with the purgeable one in it
#[test]
fn raw_records_are_chosen_on_the_space_free_without_purging() {
    static ASKED: AtomicUsize = AtomicUsize::new(0);
    let root = scratch("strict");
    let n = 600;
    write_game(&root, n, &[], &[]);
    let fin = Coded {
        fp: "fp",
        calls: AtomicUsize::new(0),
    };
    let options_in = |out: &str, cas: &str, single: bool| {
        let mut o = options(&root, out, &root.join(cas));
        o.single_file_cas = single;
        o.cache_keep = false;
        o.dedup_extents = true;
        o.free_space = Some(|_| 1 << 40);
        o
    };
    // the record versions of a pack, in the order they were appended: 2 raw, 1 compressed
    let versions = |cas: &str| {
        let pack = fs::read(root.join(cas).join(format!("cas-{CHAIN}.pack"))).unwrap();
        let (mut at, mut out) = (0usize, Vec::new());
        while at < pack.len() {
            let digest = u16::from_le_bytes(pack[at + 12..at + 14].try_into().unwrap()) as usize;
            let body = at + 14 + digest;
            out.push(u32::from_le_bytes(
                pack[at + 8..at + 12].try_into().unwrap(),
            ));
            at = body + 8 + u64::from_le_bytes(pack[body..body + 8].try_into().unwrap()) as usize;
        }
        out
    };

    // enough without purging: raw, as before
    let mut o = options_in("roomy", "cas-roomy", true);
    o.free_space_strict = Some(|_| 1 << 40);
    let (roomy, _) = run(&o, &fin);
    assert!(versions("cas-roomy").iter().all(|v| *v == 2));

    // much purgeable space, little without it: compressed from the start, not refused
    let mut o = options_in("purgeable", "cas-purgeable", true);
    o.free_space_strict = Some(|_| 1);
    let (short, log) = run(&o, &fin);
    assert_eq!((short.ok, short.cache_miss), (n, n));
    assert!(versions("cas-purgeable").iter().all(|v| *v == 1));
    assert!(
        log.iter()
            .any(|l| l.contains("0.0 GB free is short for this build")),
        "{log:?}"
    );
    // and a cache that cannot compress is not refused either
    let mut o = options_in("folder", "cas-folder", false);
    o.free_space_strict = Some(|_| 1);
    assert_eq!(run(&o, &fin).0.ok, n);

    // the space free without purging runs short while it builds
    let mut o = options_in("outgrow", "cas-mixed", true);
    o.free_space_strict = Some(|_| {
        if ASKED.fetch_add(1, Ordering::SeqCst) == 0 {
            1 << 40
        } else {
            1 << 20
        }
    });
    let (mixed, log) = run(&o, &fin);
    let v = versions("cas-mixed");
    assert_eq!((v.len(), v[0], v[n - 1]), (n, 2, 1), "raw, then compressed");
    assert_eq!(
        log.iter()
            .filter(|l| l.contains("still to write are compressed"))
            .count(),
        1,
        "{log:?}"
    );

    let library = fs::read(&roomy.image).unwrap();
    assert_eq!(fs::read(&short.image).unwrap(), library);
    assert_eq!(fs::read(&mixed.image).unwrap(), library);
    fs::remove_dir_all(&root).unwrap();
}

/// Shared ranges in the image change where the files lie, never what a reader gets, and the next build takes its shaders from such an image as from any other
#[test]
fn a_library_with_shared_ranges_holds_the_same_files_and_serves_the_next_build() {
    use ibuilder_shader::romfs::Image;
    let root = scratch("ranges");
    let n = 40;
    write_game(&root, n, &[], &[]);
    let fin = Coded {
        fp: "fp",
        calls: AtomicUsize::new(0),
    };
    let (plain, _) = run(&options(&root, "plain", &root.join("cas0")), &fin);
    let mut o = options(&root, "shared", &root.join("cas1"));
    o.dedup_extents = true;
    let (shared, _) = run(&o, &fin);
    let files = |p: &Path| {
        let b = fs::read(p).unwrap();
        let i = Image::open(&b).unwrap();
        let v: Vec<(String, Vec<u8>)> = i
            .files
            .iter()
            .map(|f| (f.name.clone(), i.bytes(f).to_vec()))
            .collect();
        v
    };
    assert_eq!(files(&shared.image), files(&plain.image));
    assert!(shared.bytes < plain.bytes, "the reflections are the same");
    // the pipeline's own reader of the index (« Préparer les shaders ») gives the same names, sizes and bytes
    let raw = fs::read(&shared.image).unwrap();
    let read: Vec<(String, Vec<u8>)> = ibuilder_pipeline::prepare::read_image_index(&shared.image)
        .unwrap()
        .into_iter()
        .map(|f| {
            (
                f.name,
                raw[f.offset as usize..(f.offset + f.size) as usize].to_vec(),
            )
        })
        .collect();
    assert_eq!(read, files(&plain.image));
    // the next build, with no cache: every shader comes from the image, and both kinds of image come out as before
    let calls = fin.calls.load(Ordering::SeqCst);
    for (out, dedup, want) in [
        ("next0", false, &plain.image),
        ("next1", true, &shared.image),
    ] {
        let prev = root.join(out).join("prev");
        fs::create_dir_all(&prev).unwrap();
        for ext in ["img", "img.digests"] {
            let name = format!("b-{CHAIN}.{ext}");
            fs::hard_link(root.join("shared").join(&name), prev.join(&name)).unwrap();
        }
        let mut o = options(&root, out, &root.join(format!("cas-{out}")));
        o.dedup_extents = dedup;
        let (r, _) = run(&o, &fin);
        assert_eq!(r.cache_hit, n);
        assert_eq!(fs::read(&r.image).unwrap(), fs::read(want).unwrap());
    }
    assert_eq!(fin.calls.load(Ordering::SeqCst), calls);
    fs::remove_dir_all(&root).unwrap();
}

/// A cache the caller removes right after the build (`BuildOptions::discard_cache`) is not rewritten down to its limit at the end; the caller that keeps it after all cuts it
/// back then, to what the build would have left.
#[test]
fn a_cache_about_to_be_removed_is_not_rewritten_first() {
    let root = scratch("kept-discard");
    write_game(&root, 30, &[], &[]);
    const LIMIT: u64 = 40_000;
    let pack = |cas: &Path| {
        fs::metadata(cas.join(format!("cas-{CHAIN}.pack")))
            .unwrap()
            .len()
    };
    let one = |out: &str, cas: &Path, discard: bool| {
        let mut o = options(&root, out, cas);
        o.single_file_cas = true;
        o.pack_limit_bytes = LIMIT;
        o.discard_cache = discard;
        let fin = Coded {
            fp: "fp",
            calls: AtomicUsize::new(0),
        };
        fs::read(run(&o, &fin).0.image).unwrap()
    };

    let (kept, gone) = (root.join("cas-a"), root.join("cas-b"));
    let want = one("out0", &kept, false);
    assert!(pack(&kept) <= LIMIT, "{}", pack(&kept));
    assert_eq!(one("out1", &gone, true), want, "the same library");
    assert!(pack(&gone) > 2 * LIMIT, "rewritten: {}", pack(&gone));

    ibuilder_shaderbuild::packcas::compact_left_pack(&gone, CHAIN, LIMIT);
    assert!(pack(&gone) <= LIMIT, "{}", pack(&gone));
    // no limit (another paused build's shaders are in it): nothing goes
    let free = root.join("cas-c");
    one("out2", &free, true);
    let all = pack(&free);
    ibuilder_shaderbuild::packcas::compact_left_pack(&free, CHAIN, 0);
    assert_eq!(pack(&free), all);
}
