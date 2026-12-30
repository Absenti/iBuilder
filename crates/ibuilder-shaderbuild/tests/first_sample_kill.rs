//! `shader_first_sample_kill` (`first_sample.rs`) through a whole build: the row changes what the finisher is given, for the game that has it alone, and an earlier cache goes on serving a
//! game without it. A synthetic game, no engine.
mod synth;
use ibuilder_shader::tools::{ShaderTools, ToolRun};
use ibuilder_shaderbuild::finish::{Finished, Finisher};
use ibuilder_shaderbuild::tools::FnTools;
use ibuilder_shaderbuild::{BuildEnv, BuildOptions, BuildReport, build};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::Mutex;
use std::sync::{Arc, atomic::AtomicUsize, atomic::Ordering};
use synth::{CHAIN, key_of, scratch, write_game};

const KILL: u32 = 1 << 16 | 252;

/// A pixel shader that discards when bit 0 of the coverage mask is clear, under the forced early depth test
fn covered_shader() -> Vec<u8> {
    let i = |op: u32, a: &[u32]| {
        let mut v = vec![(a.len() as u32 + 1) << 16 | op];
        v.extend_from_slice(a);
        v
    };
    [
        vec![0x0723_0203, 0x0001_0500, 0, 100, 0],
        i(16, &[1, 9]),          // OpExecutionMode EarlyFragmentTests
        i(71, &[2, 11, 20]),     // the mask: BuiltIn SampleMask
        i(43, &[10, 20, 0]),     // 0
        i(43, &[10, 21, 1]),     // 1
        i(59, &[14, 2, 1]),      // OpVariable Input
        i(248, &[59]),           // OpLabel
        i(65, &[16, 70, 2, 20]), // the mask's word 0
        i(61, &[10, 71, 70]),
        i(199, &[10, 72, 71, 21]), // & 1
        i(170, &[13, 73, 72, 20]), // == 0
        i(247, &[60, 0]),
        i(250, &[73, 61, 60]),
        i(248, &[61]),
        vec![KILL],
        i(248, &[60]),
        i(253, &[]),
    ]
    .concat()
    .iter()
    .flat_map(|x| x.to_le_bytes())
    .collect()
}

fn translator() -> FnTools {
    let xlate = |argv: &[String]| -> ToolRun {
        let jobs: Value = serde_json::from_str(&fs::read_to_string(&argv[0]).unwrap()).unwrap();
        for j in jobs.as_array().unwrap() {
            let k = j["key"].as_str().unwrap();
            let p = Path::new(&argv[1]);
            // the last shader has no discard at all
            let spv = if k == key_of(3) {
                b"spv!".to_vec()
            } else {
                covered_shader()
            };
            fs::write(p.join(format!("{k}.spv")), spv).unwrap();
            fs::write(p.join(format!("{k}.res.json")), b"{}").unwrap();
        }
        ToolRun::ok()
    };
    FnTools::new(Arc::new(xlate), Arc::new(|_: &[String]| ToolRun::ok()))
}

/// Writes what it was given: the shader's SPIR-V, as text
#[derive(Default)]
struct Given {
    calls: AtomicUsize,
}

impl Finisher for Given {
    fn fingerprint(&self) -> String {
        "given".into()
    }
    fn finish(
        &self,
        key: &str,
        work: &Path,
        _job: &mut Value,
        _c1: &[u8],
        _tools: &dyn ShaderTools,
        _paired: &dyn Fn(&str) -> Option<BTreeSet<u32>>,
    ) -> Finished {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let spv = fs::read(work.join(format!("{key}.spv"))).unwrap();
        let kills = spv
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|w| u32::from_le_bytes(**w) == KILL)
            .count();
        Finished {
            status: "ok".into(),
            outputs: vec![
                (
                    format!("{key}_b.metal"),
                    format!("// {} bytes, {kills} discard\n", spv.len()).into_bytes(),
                ),
                (format!("{key}_b.json"), b"{}\n".to_vec()),
            ],
            ..Finished::default()
        }
    }
}

/// One build of the game with this `game.tsv` row, on the shared cache: the report, the finisher's calls, the log, the library's bytes
fn run(root: &Path, row: &str, out: &str) -> (BuildReport, usize, String, Vec<u8>) {
    fs::write(
        root.join("profile/G/game.tsv"),
        format!("title_id\tG\n{row}"),
    )
    .unwrap();
    let mut o = BuildOptions::new(
        &root.join("pkg"),
        &root.join("profile"),
        "G",
        &root.join(out),
        CHAIN,
        &root.join("cas"),
    );
    o.jobs = 2;
    o.tables = false;
    o.pulling = false;
    o.follow_stop = false;
    o.cache_keep = false;
    o.tool_memo = false;
    o.air_emit = false;
    let (fin, lines) = (Given::default(), Mutex::new(String::new()));
    let log = |l: &str| {
        let mut s = lines.lock().unwrap();
        s.push_str(l);
        s.push('\n');
    };
    let r = build(
        &o,
        &BuildEnv {
            tools: &translator(),
            finisher: &fin,
            log: &log,
            cancel: None,
        },
    )
    .unwrap();
    let image = fs::read(root.join(out).join(format!("b-{CHAIN}.img"))).unwrap();
    (
        r,
        fin.calls.load(Ordering::SeqCst),
        lines.into_inner().unwrap(),
        image,
    )
}

#[test]
fn the_games_row_drops_the_discard_and_a_game_without_it_keeps_its_cache() {
    let root = scratch("first-sample");
    write_game(&root, "G", 4);
    let has = |img: &[u8], t: &str| memchr::memmem::find_iter(img, t.as_bytes()).count();
    let len = covered_shader().len();
    let (kept, gone) = (
        format!("// {len} bytes, 1 discard"),
        format!("// {} bytes, 0 discard", len + 4),
    );

    let (r, calls, log, plain) = run(&root, "", "a");
    assert!(r.failed.is_empty() && calls > 0, "{:?}", r.failed);
    assert_eq!((has(&plain, &kept), has(&plain, &gone)), (3, 0));
    assert!(!log.contains("first-sample discard"), "{log}");

    // the row: another shader for the three that have the discard, nothing served from the cache of before
    let (r, calls, log, dropped) = run(&root, "shader_first_sample_kill\tdrop\n", "b");
    assert!(r.failed.is_empty() && calls > 0);
    assert_eq!((has(&dropped, &kept), has(&dropped, &gone)), (0, 3));
    assert!(
        log.contains("first-sample discard (shader_first_sample_kill drop): gone from"),
        "{log}"
    );

    // without it again: every shader from the first build's cache, the same files
    let (_, calls, _, again) = run(&root, "", "c");
    assert_eq!(calls, 0, "a game without the row is not translated again");
    assert_eq!((has(&again, &kept), has(&again, &gone)), (3, 0));

    // a value that is neither says so, and changes nothing a player sees
    let (_, _, log, odd) = run(&root, "shader_first_sample_kill\tyes\n", "d");
    assert!(log.contains("takes keep or drop"), "{log}");
    assert_eq!((has(&odd, &kept), has(&odd, &gone)), (3, 0));
    let _ = fs::remove_dir_all(&root);
}
