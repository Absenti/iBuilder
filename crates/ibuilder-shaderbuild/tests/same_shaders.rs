//! A shader that is another one under a second key takes that one's files (`share.rs`): the library is the one a build that makes every shader makes, each distinct shader is finished once, and a
//! build that is stopped and one that finds part of the shaders in the cache end the same. A synthetic game: no engine, no game data.
mod synth;

use ibuilder_shader::tools::ShaderTools;
use ibuilder_shaderbuild::finish::{Finished, Finisher, OwnFacts};
use ibuilder_shaderbuild::{BuildEnv, BuildOptions, BuildReport, build};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

const GAME: &str = "0100000000000002";
const N: usize = 90;

/// shader `i`: a pixel shader below 60, else a vertex shader; the code says which program it is, a control byte nobody reads is its own
fn program(i: usize) -> usize {
    if i < 60 { i % 7 } else { 7 + i % 2 }
}
fn stage(i: usize) -> &'static str {
    if i < 60 { "ps" } else { "vs" }
}
/// what is wrong with a program: 5 fails, the files of 6 name their shader
const FAILS: usize = 5;
const NAMES_ITSELF: usize = 6;

fn write_game(root: &Path) {
    let g = root.join("profile").join(GAME);
    fs::create_dir_all(&g).unwrap();
    fs::create_dir_all(root.join("pkg")).unwrap();
    let (mut map, mut pairs) = (String::new(), String::new());
    let (mut ps, mut vs) = (Vec::new(), Vec::new());
    for i in 0..N {
        let key = synth::key_of(i);
        let bin = if stage(i) == "ps" { &mut ps } else { &mut vs };
        bin.extend(b"BTCDBTCD");
        bin.extend((0..8).map(|b| u8::from_str_radix(&key[2 * b..2 * b + 2], 16).unwrap()));
        bin.extend([0u8; 0x28]);
        bin.extend(vec![b'0' + program(i) as u8; 0x70]);
        let mut ctl = vec![0u8; 0x800];
        ctl[..4].copy_from_slice(&[0x34, 0x12, 0x76, 0x98]);
        ctl[0x7f0] = i as u8;
        bin.extend(ctl);
        let st = stage(i);
        map.push_str(&format!("{st}_main.bin\t{i}\t{st}\t{key}\tsource {i}\n"));
        if i >= 70 {
            // the pixel shaders of program 0 read location 0, those of program 1 location 1; the vertex shaders 60..70 have no pair
            pairs.push_str(&format!("{key}\t{}\n", synth::key_of(i % 4 / 2)));
        }
    }
    fs::write(root.join("pkg/ps_main.bin"), ps).unwrap();
    fs::write(root.join("pkg/vs_main.bin"), vs).unwrap();
    fs::write(g.join("game.tsv"), format!("title_id\t{GAME}\n")).unwrap();
    fs::write(g.join("shader_map.tsv"), map).unwrap();
    fs::write(g.join("shader_pairs.tsv"), pairs).unwrap();
    for t in ["shader_facts.tsv", "pso_pairs.tsv"] {
        fs::write(g.join(t), "").unwrap();
    }
}

/// makes files of what it is given (the code, the pairs' locations, `bf_want`) and counts the shaders it makes
struct Fin {
    shares: bool,
    pairs: std::collections::HashMap<String, BTreeSet<String>>,
    bf: String,
    made: Mutex<Vec<String>>,
    /// the build is stopped while this shader (counted from 1) is made
    stop_at: Option<usize>,
    stop: AtomicBool,
}

impl Fin {
    fn new(root: &Path, shares: bool) -> Fin {
        let t =
            fs::read_to_string(root.join("profile").join(GAME).join("shader_pairs.tsv")).unwrap();
        Fin {
            shares,
            pairs: t
                .lines()
                .map(|l| l.split_once('\t').unwrap())
                .map(|(v, p)| (v.to_string(), [p.to_string()].into()))
                .collect(),
            bf: synth::key_of(3),
            made: Mutex::new(Vec::new()),
            stop_at: None,
            stop: AtomicBool::new(false),
        }
    }
    fn head(key: &str) -> String {
        format!("I am {key}\n")
    }
}

impl Finisher for Fin {
    fn fingerprint(&self) -> String {
        "same-shaders-1".into()
    }
    fn own_facts(&self, key: &str) -> Option<OwnFacts<'_>> {
        self.shares.then(|| OwnFacts {
            pairs: self.pairs.get(key),
            bf_want: *key == self.bf,
        })
    }
    fn relabel_reflection(&self, json: &[u8], from: &str, to: &str) -> Option<Vec<u8>> {
        let rest = json.strip_prefix(Fin::head(from).as_bytes())?;
        Some([Fin::head(to).as_bytes(), rest].concat())
    }
    fn finish(
        &self,
        key: &str,
        work: &Path,
        _job: &mut Value,
        _c1: &[u8],
        _tools: &dyn ShaderTools,
        paired: &dyn Fn(&str) -> Option<BTreeSet<u32>>,
    ) -> Finished {
        {
            let mut made = self.made.lock().unwrap();
            made.push(key.to_string());
            if Some(made.len()) == self.stop_at {
                self.stop.store(true, Ordering::SeqCst);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(3));
        let code = fs::read(work.join(format!("{key}.bin"))).unwrap();
        let program = usize::from(code[code.len() - 1] - b'0');
        if program == FAILS {
            return Finished::failed("MSL failed", "no");
        }
        let locs: Vec<_> = self
            .pairs
            .get(key)
            .map(|ps| ps.iter().map(|p| paired(p)).collect())
            .unwrap_or_default();
        let who = if program == NAMES_ITSELF { key } else { "" };
        let mut outputs = vec![
            (
                format!("{key}_b.metal"),
                format!("program {program} {locs:?} {who}").into_bytes(),
            ),
            (
                format!("{key}_b.json"),
                format!("{}program {program}", Fin::head(key)).into_bytes(),
            ),
        ];
        if *key == self.bf {
            outputs.push((format!("{key}_bf.metal"), b"fetch".to_vec()));
        }
        Finished {
            status: "ok".into(),
            outputs,
            ps_locs: [program as u32].into(),
            ..Finished::default()
        }
    }
}

fn run(root: &Path, out: &str, jobs: usize, fin: &Fin) -> Result<BuildReport, String> {
    let mut o = BuildOptions::new(
        &root.join("pkg"),
        &root.join("profile"),
        GAME,
        &root.join(out),
        synth::CHAIN,
        &root.join(out).join("cas"),
    );
    o.jobs = jobs;
    o.follow_stop = false;
    o.air_emit = false;
    let tools = synth::tools(0);
    build(
        &o,
        &BuildEnv {
            tools: &tools,
            finisher: fin,
            log: &|_| {},
            cancel: Some(&fin.stop),
        },
    )
}

#[test]
fn each_distinct_shader_is_made_once_and_the_library_is_the_same() {
    let root = synth::scratch("same-shaders");
    write_game(&root);
    let alone = Fin::new(&root, false);
    let want = run(&root, "alone", 4, &alone).unwrap();
    assert_eq!(alone.made.lock().unwrap().len(), N);
    let image = fs::read(&want.image).unwrap();
    // of the pixel shaders: 5 programs once, program 3 once more for bf_want, the failing one and the one that names itself for each of their shaders (8 each);
    // of the vertex shaders: 2 programs, without a pair, with location 0 and with location 1, of which the pairs only give one location to each program
    let programs = |p: usize| (0..60).filter(|i| program(*i) == p).count();
    let vertex: BTreeSet<_> = (60..N)
        .map(|i| (program(i), (i >= 70).then_some(i % 4 / 2)))
        .collect();
    let distinct = 5 + 1 + programs(FAILS) + programs(NAMES_ITSELF) + vertex.len();
    for jobs in [1, 4, 8] {
        let fin = Fin::new(&root, true);
        let out = format!("shared{jobs}");
        let got = run(&root, &out, jobs, &fin).unwrap();
        assert_eq!((got.ok, &got.failed), (want.ok, &want.failed));
        assert!(fs::read(&got.image).unwrap() == image, "{jobs} jobs");
        assert_eq!(fin.made.lock().unwrap().len(), distinct, "{jobs} jobs");
    }
    // stopped on the way, then finished: what the cache has is not made again, nor is a shader it has under another key
    let mut first = Fin::new(&root, true);
    first.stop_at = Some(9);
    let e = run(&root, "stopped", 2, &first).unwrap_err();
    assert_eq!(e, "cancelled");
    let made = first.made.lock().unwrap().len();
    assert!(made < distinct, "{made}");
    let second = Fin::new(&root, true);
    let got = run(&root, "stopped", 4, &second).unwrap();
    assert!(fs::read(&got.image).unwrap() == image);
    assert!(got.cache_hit > 0);
    let again = second.made.lock().unwrap().len();
    assert!(again <= distinct, "{again}");
    let hits: BTreeSet<String> = first.made.lock().unwrap().iter().cloned().collect();
    // the programs of the first build (3 has two forms) are not made under any key by the second
    let of = |k: &String| Some(program(index(k))).filter(|p| *p < FAILS && *p != 3);
    let had: BTreeSet<usize> = hits.iter().filter_map(of).collect();
    assert!(!had.is_empty());
    let now: BTreeSet<usize> = second.made.lock().unwrap().iter().filter_map(of).collect();
    assert!(had.is_disjoint(&now), "{had:?} {now:?}");
    let _ = fs::remove_dir_all(&root);
}

fn index(key: &str) -> usize {
    (0..N).find(|i| synth::key_of(*i) == key).unwrap()
}
