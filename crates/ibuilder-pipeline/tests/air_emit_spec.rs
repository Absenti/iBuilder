//! AIR (`.metallib`) or `.metal`: one decision per library, carried explicitly.
//!
//! * stage 3 asks `shaderpack::air_emit_wanted` (per-game `settings.tsv` `air_emit` > `IBUILDER_AIR_EMIT` > the app's `shader_air_emit` > `AIR_EMIT_DEFAULT`),
//!   hands the answer to the backend and records it in pack.txt (`air_emit 1`): the matrix below compares the three for every combination of the sources;
//! * a live translation (`learn_shaders`, also `relearn_shaders`) follows the pack it extends (`pack_air_emit`), never the settings of now nor an earlier
//!   build's choice.

mod common;

use common::*;
use ibuilder_pipeline::adapters::*;
use ibuilder_pipeline::env::Env;
use ibuilder_pipeline::shaderpack::{AIR_EMIT_DEFAULT, air_emit_wanted, parse_air_emit};
use ibuilder_pipeline::shaders::*;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const STID: &str = "0100CCCC00000000";
const CHAIN: &str = "cc0f2129e1de";

/// the pipeline's other switches are process-wide cells: the tests of this file run one at a time
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// A backend that records the `air_emit` each build and each live translation was asked for
#[derive(Default)]
struct Recorder {
    builds: Mutex<Vec<bool>>,
    /// the shaders the last build was told to keep as text
    kept: Mutex<Vec<String>>,
    /// the shaders whose Metal text was asked for, one entry a call
    texts: Mutex<Vec<String>>,
    lives: Mutex<Vec<bool>>,
    /// the shaders of both, as they were taken
    order: Mutex<Vec<String>>,
    /// keys this translator refuses
    refuse: Mutex<Vec<String>>,
    /// the reason given for a refusal (None: "refused")
    why: Mutex<Option<String>>,
    /// the AIR compiler it says it has
    fp: Mutex<Option<String>>,
    /// held by a test: a live translation, once noted, waits for it
    hold: Mutex<()>,
    /// the shader map its split writes (None: ten rows)
    map: Mutex<Option<String>>,
    /// the shader chain it says it translates for (None: it does not say)
    chain: Mutex<Option<String>>,
}

/// A process with this much memory left.
struct Left(u64);
impl ibuilder_pipeline::memory::MemSource for Left {
    fn mem(&self) -> ibuilder_pipeline::memory::MemInfo {
        ibuilder_pipeline::memory::MemInfo {
            available: self.0,
            ..Default::default()
        }
    }
}

impl ShaderBackend for Recorder {
    fn shader_chain(&self) -> Option<String> {
        self.chain.lock().unwrap().clone()
    }
    fn air_compiler_fp(&self) -> Option<String> {
        self.fp.lock().unwrap().clone()
    }
    fn split_version(&self) -> String {
        "recsplit".into()
    }
    fn split(
        &self,
        req: &SplitRequest<'_>,
        _log: &dyn ibuilder_pipeline::log::Log,
    ) -> ibuilder_pipeline::Result<SplitResult> {
        fs::create_dir_all(req.pkg_dir)?;
        fs::create_dir_all(req.tables_dir)?;
        fs::write(req.pkg_dir.join("ps_a.bin"), b"x")?;
        let map = self.map.lock().unwrap().clone();
        fs::write(
            req.tables_dir.join("shader_map.tsv"),
            map.unwrap_or_else(|| rows(10)),
        )?;
        for t in ["shader_facts.tsv", "shader_pairs.tsv", "pso_pairs.tsv"] {
            fs::write(req.tables_dir.join(t), "#\n")?;
        }
        Ok(SplitResult {
            shaders: 10,
            jobs_reused: 0,
            jobs_ran: 1,
        })
    }
    fn build(
        &self,
        req: &BuildRequest<'_>,
        _p: &mut dyn FnMut(&str),
    ) -> ibuilder_pipeline::Result<PathBuf> {
        self.builds.lock().unwrap().push(req.air_emit);
        *self.kept.lock().unwrap() = req.air_refused.iter().cloned().collect();
        fs::create_dir_all(req.out_dir.join("_work/profile").join(req.game_id))?;
        let img = req.out_dir.join(format!("b-{}.img", req.chain));
        fs::write(&img, b"image")?;
        Ok(img)
    }
    fn live_translate(
        &self,
        req: &LiveRequest<'_>,
        _l: &dyn ibuilder_pipeline::log::Log,
    ) -> ibuilder_pipeline::Result<LiveResult> {
        let taken = req.entries.iter().map(|e| e.key.clone());
        self.order.lock().unwrap().extend(taken);
        match req.refused {
            None => self.lives.lock().unwrap().push(req.air_emit),
            Some(learned) => {
                assert!(
                    learned.is_dir(),
                    "the reflections of learned shaders are there"
                );
                let keys: Vec<&str> = req.entries.iter().map(|e| e.key.as_str()).collect();
                self.texts.lock().unwrap().push(keys.join(" "));
            }
        }
        drop(self.hold.lock().unwrap());
        // C-1.6: the shaders of this call are named on disk while it runs, in case one ends the process
        let marked = fs::read_to_string(req.work.with_file_name("translating.txt")).unwrap();
        assert_eq!(
            marked.lines().collect::<Vec<_>>(),
            req.entries.iter().map(|e| &e.key).collect::<Vec<_>>()
        );
        let mut r = LiveResult::default();
        for e in req.entries {
            if self.refuse.lock().unwrap().contains(&e.key) {
                let why = self.why.lock().unwrap().clone();
                r.bad.insert(e.key.clone(), why.unwrap_or("refused".into()));
                continue;
            }
            r.ok.insert(e.key.clone(), "vs".into());
            if req.refused.is_some() {
                r.files
                    .insert(format!("{}_b.metal", e.key), b"text".to_vec());
                continue;
            }
            r.files.insert(format!("{}_b.json", e.key), e.code.clone());
        }
        Ok(r)
    }
}

fn fixture() -> (Fx, Arc<Recorder>) {
    let mut fx = Fx::stage3(STID, CHAIN);
    let rec = Arc::new(Recorder::default());
    fx.ctx.adapters.shaders = Some(rec.clone());
    (fx, rec)
}

/// The precedence, written out independently of the code under test: the first source that says yes or no wins
fn reference(game: Option<&str>, env: Option<&str>, app: Option<&str>) -> bool {
    [game, env, app]
        .into_iter()
        .flatten()
        .find_map(|v| match v {
            "1" | "on" | "yes" | "true" | "ON" => Some(true),
            "0" | "off" | "no" | "false" | "Off" => Some(false),
            _ => None,
        })
        .unwrap_or(AIR_EMIT_DEFAULT)
}

#[test]
fn parse_air_emit_accepts_the_usual_spellings_and_skips_the_rest() {
    for on in ["1", "on", "yes", "true", " ON ", "True\n"] {
        assert_eq!(parse_air_emit(on), Some(true), "{on:?}");
    }
    for off in ["0", "off", "no", "false", " Off ", "FALSE"] {
        assert_eq!(parse_air_emit(off), Some(false), "{off:?}");
    }
    for skip in ["", "auto", "2", "maybe"] {
        assert_eq!(parse_air_emit(skip), None, "{skip:?}");
    }
}

#[test]
fn the_predictor_the_build_request_and_pack_txt_agree_for_every_combination_of_sources() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    let game_values = [None, Some("0"), Some("1"), Some("auto")];
    let env_values = [None, Some("0"), Some("1"), Some("ON"), Some("junk")];
    let app_values = [None, Some("0"), Some("1"), Some("Off"), Some("")];
    let mut seen = [0usize; 2];
    for game in game_values {
        for env in env_values {
            for app in app_values {
                let case = format!("game={game:?} env={env:?} app={app:?}");
                let (mut fx, rec) = fixture();
                if let Some(v) = game {
                    write(
                        fx.ctx.docs.game_dir(STID).join("settings.tsv"),
                        format!("# per-game\nair_emit\t{v}\n"),
                    );
                }
                if let Some(v) = env {
                    fx.env.set("IBUILDER_AIR_EMIT", v);
                }
                if let Some(v) = app {
                    write(
                        fx.ctx.docs.app_settings(),
                        format!("shader_air_emit\t{v}\n"),
                    );
                }
                let want = reference(game, env, app);
                assert_eq!(air_emit_wanted(&fx.ctx), want, "predictor, {case}");
                let pack = build_shaders_on_device(&mut fx.ctx)
                    .unwrap_or_else(|| panic!("a library, {case}"));
                assert_eq!(
                    rec.builds.lock().unwrap().as_slice(),
                    [want],
                    "what the build was asked for, {case}"
                );
                let txt = fs::read_to_string(pack.join("pack.txt")).unwrap();
                assert_eq!(
                    txt.contains("air_emit\t1\n"),
                    want,
                    "pack.txt records the build's value, {case}: {txt}"
                );
                assert_eq!(pack_air_emit(&pack), want, "{case}");
                seen[want as usize] += 1;
            }
        }
    }
    // the cases alternate between on and off, so a value left over from the previous build (a process-wide switch) would have shown above
    assert!(seen[0] > 0 && seen[1] > 0, "{seen:?}");
}

#[test]
fn pack_air_emit_reads_the_row_and_defaults_to_metal() {
    let d = ibuilder_pipeline::testutil::TempDir::new("pack-air");
    let pack = d.path().join("pack");
    fs::create_dir_all(&pack).unwrap();
    assert!(!pack_air_emit(&pack), "no pack.txt");
    for (txt, want) in [
        ("made\ton this device\n", false),
        ("made\ton this device\nair_emit\t1\n", true),
        ("made\ton this device\nair_emit\t0\n", false),
        ("made\ton a Mac\nair_emit\ttrue\n", true),
        ("air_emit\tsomething\n", false),
    ] {
        write(pack.join("pack.txt"), txt);
        assert_eq!(pack_air_emit(&pack), want, "{txt:?}");
    }
}

#[test]
fn live_translations_follow_the_packs_air_emit_not_the_settings_of_now() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    let (fx, rec) = fixture();
    let lc = LiveCtx::from_ctx(&fx.ctx).expect("a live context");
    let pack = fx.p(&format!("shaders/{STID}"));
    fs::create_dir_all(&pack).unwrap();
    let entry = |k: &str| LiveEntry {
        key: k.to_string(),
        ctl: vec![1; 4],
        code: vec![2; 4],
    };
    // every (pack row, current setting) pair: the request carries the pack's row whatever the settings say
    let mut n = 0;
    for (row, pack_air) in [
        ("", false),
        ("air_emit\t1\n", true),
        ("air_emit\t0\n", false),
    ] {
        for setting in ["0", "1"] {
            write(
                fx.ctx.docs.app_settings(),
                format!("shader_air_emit\t{setting}\n"),
            );
            fx.env.set("IBUILDER_AIR_EMIT", setting);
            write(
                pack.join("pack.txt"),
                format!("made\ton this device, 2026\n{row}xlate_optimized\t0\n"),
            );
            let key = format!("{n:016x}");
            n += 1;
            let (ok, bad) = learn_shaders(&lc, &[entry(&key)], STID, CHAIN, &pack, &*fx.log)
                .expect("translated");
            assert!(ok.contains_key(&key) && bad.is_empty());
            assert_eq!(
                rec.lives.lock().unwrap().last().copied(),
                Some(pack_air),
                "pack row {row:?}, setting {setting}"
            );
        }
    }
    // relearn_shaders goes through learn_shaders: a chain move translates the learned shaders as the pack of the new chain was built
    write(
        pack.join("pack.txt"),
        "made\ton this device, 2026\nair_emit\t1\n",
    );
    write(fx.ctx.docs.app_settings(), "shader_air_emit\t0\n");
    let before = rec.lives.lock().unwrap().len();
    assert!(relearn_shaders(&lc, STID, "0123456789ab", &pack) > 0);
    let lives = rec.lives.lock().unwrap();
    assert_eq!(lives.len(), before + 1);
    assert_eq!(lives.last().copied(), Some(true));
}

#[test]
fn learned_shaders_of_the_other_translator_mode_are_dropped_and_translated_again() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    let (fx, rec) = fixture();
    let lc = LiveCtx::from_ctx(&fx.ctx).expect("a live context");
    let pack = fx.p(&format!("shaders/{STID}"));
    fs::create_dir_all(&pack).unwrap();
    let entry = |k: &str| LiveEntry {
        key: k.to_string(),
        ctl: vec![1; 4],
        code: vec![2; 4],
    };
    // learned in play under a .metal library
    write(
        pack.join("pack.txt"),
        "made\ton this device, 2026\nair_emit\t0\n",
    );
    let keys = ["00000000000000a1", "00000000000000a2"];
    for k in keys {
        learn_shaders(&lc, &[entry(k)], STID, CHAIN, &pack, &*fx.log).expect("translated");
    }
    let dest = learned_dir(&fx.ctx.docs, STID, CHAIN);
    assert_eq!(
        learned_air_emit(&dest),
        Some(false),
        "the folder records its mode"
    );
    assert_eq!(learned_keys(&fx.ctx.docs, STID, CHAIN).len(), 2);

    // same mode: nothing is dropped, nothing translated again
    let before = rec.lives.lock().unwrap().len();
    assert_eq!(relearn_shaders(&lc, STID, CHAIN, &pack), 0);
    assert_eq!(rec.lives.lock().unwrap().len(), before);

    // the library is rebuilt as AIR: the .metal outputs go and every shader learned in play is translated again, as AIR
    write(
        pack.join("pack.txt"),
        "made\ton this device, 2026\nair_emit\t1\n",
    );
    assert_eq!(relearn_shaders(&lc, STID, CHAIN, &pack), 2);
    assert_eq!(
        learned_air_emit(&dest),
        Some(true),
        "the folder now records AIR"
    );
    assert_eq!(learned_keys(&fx.ctx.docs, STID, CHAIN).len(), 2);
    assert_eq!(rec.lives.lock().unwrap().last().copied(), Some(true));

    // a folder made before the mode was recorded is kept and takes the pack's mode
    fs::remove_file(dest.join(LEARNED_AIR_EMIT)).unwrap();
    let before = rec.lives.lock().unwrap().len();
    assert_eq!(relearn_shaders(&lc, STID, CHAIN, &pack), 0);
    assert_eq!(rec.lives.lock().unwrap().len(), before);

    // AIR outputs of an unknown or older AIR compiler are translated again, once
    for fp in ["air-1", "air-2"] {
        *rec.fp.lock().unwrap() = Some(fp.to_string());
        assert_eq!(relearn_shaders(&lc, STID, CHAIN, &pack), 2, "{fp}");
        assert_eq!(relearn_shaders(&lc, STID, CHAIN, &pack), 0, "{fp}");
    }
    // a .metal library does not depend on it
    write(
        pack.join("pack.txt"),
        "made\ton this device, 2026\nair_emit\t0\n",
    );
    assert_eq!(relearn_shaders(&lc, STID, CHAIN, &pack), 2);
    *rec.fp.lock().unwrap() = Some("air-3".into());
    assert_eq!(relearn_shaders(&lc, STID, CHAIN, &pack), 0);
}

/// A shader refused in play is tried again before a boot only by another app build or another library, and in play whenever the game asks for it.
#[test]
fn a_refused_shader_is_not_translated_again_before_every_boot() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    let (mut fx, rec) = fixture();
    fx.set_cfg("app_build", "B1");
    let lc = LiveCtx::from_ctx(&fx.ctx).expect("a live context");
    let pack = fx.p(&format!("shaders/{STID}"));
    fs::create_dir_all(&pack).unwrap();
    write(pack.join("pack.txt"), "made\ton this device\n");
    let entry = |k: &str| LiveEntry {
        key: k.to_string(),
        ctl: vec![1; 4],
        code: vec![2; 4],
    };
    let k = "00000000000000b1";
    let lives = || rec.lives.lock().unwrap().len();
    *rec.refuse.lock().unwrap() = vec![k.to_string()];
    let (_, bad) = learn_shaders(&lc, &[entry(k)], STID, CHAIN, &pack, &*fx.log).unwrap();
    assert!(bad.contains_key(k));
    let n = lives();
    assert_eq!(relearn_shaders(&lc, STID, CHAIN, &pack), 0);
    assert_eq!(lives(), n, "same app, same library: not tried again");

    // another library of the game: tried once
    write(pack.join("pack.txt"), "made\ton this device again\n");
    relearn_shaders(&lc, STID, CHAIN, &pack);
    relearn_shaders(&lc, STID, CHAIN, &pack);
    assert_eq!(lives(), n + 1);

    // an app update: tried again, and a translator that takes it keeps it
    fx.set_cfg("app_build", "B2");
    let lc = LiveCtx::from_ctx(&fx.ctx).expect("a live context");
    relearn_shaders(&lc, STID, CHAIN, &pack);
    assert_eq!(lives(), n + 2);
    rec.refuse.lock().unwrap().clear();
    assert_eq!(relearn_shaders(&lc, STID, CHAIN, &pack), 0);
    let (ok, _) = learn_shaders(&lc, &[entry(k)], STID, CHAIN, &pack, &*fx.log).unwrap();
    assert!(ok.contains_key(k), "the game asking for it is always heard");
    assert!(learned_keys(&fx.ctx.docs, STID, CHAIN).contains_key(k));

    // no app build known: tried every time, as before
    fx.set_cfg("app_build", "");
    let lc = LiveCtx::from_ctx(&fx.ctx).expect("a live context");
    *rec.refuse.lock().unwrap() = vec!["00000000000000b2".to_string()];
    learn_shaders(
        &lc,
        &[entry("00000000000000b2")],
        STID,
        CHAIN,
        &pack,
        &*fx.log,
    )
    .unwrap();
    let n = lives();
    relearn_shaders(&lc, STID, CHAIN, &pack);
    assert_eq!(lives(), n + 1);
}

/// A game started without a translator (every session that did not follow a build) refuses nothing: its shaders are kept and translated before its next start (DOA's menu text, 2026-12-21).
#[test]
fn a_shader_met_without_a_translator_is_translated_before_the_next_boot() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    let (mut fx, rec) = fixture();
    fx.set_cfg("app_build", "B1");
    let lc = LiveCtx::from_ctx(&fx.ctx).expect("a live context");
    let pack = fx.p(&format!("shaders/{STID}"));
    fs::create_dir_all(&pack).unwrap();
    write(pack.join("pack.txt"), "made\ton this device\n");
    let k = "00000000000000c1";
    *rec.refuse.lock().unwrap() = vec![k.to_string()];
    *rec.why.lock().unwrap() = Some("the build refused it (translation failed: no spv (translator rc 127: not started while a game runs))".into());
    let entry = LiveEntry {
        key: k.to_string(),
        ctl: vec![1; 4],
        code: vec![2; 4],
    };
    learn_shaders(&lc, &[entry], STID, CHAIN, &pack, &*fx.log).unwrap();
    rec.refuse.lock().unwrap().clear();
    assert_eq!(relearn_shaders(&lc, STID, CHAIN, &pack), 1);
    assert!(learned_keys(&fx.ctx.docs, STID, CHAIN).contains_key(k));
}

#[test]
fn the_process_environment_is_heard_when_the_run_has_none() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    let (fx, _rec) = fixture();
    // SAFETY: the tests of this file run one at a time (ONE_AT_A_TIME) and nothing else of this binary reads the variable concurrently
    unsafe { std::env::set_var("IBUILDER_AIR_EMIT", "0") };
    let heard = air_emit_wanted(&fx.ctx);
    fx.env.set("IBUILDER_AIR_EMIT", "1");
    let run_wins = air_emit_wanted(&fx.ctx);
    unsafe { std::env::remove_var("IBUILDER_AIR_EMIT") };
    assert!(
        !heard,
        "the Mac CLI's process variable is heard (its run env is empty)"
    );
    assert!(run_wins, "the run's own environment comes first");
}

/// C-1.6: a shader whose translation ended the app is not translated again before every boot; of several, each is tried alone, so the next end names the one.
#[test]
fn a_shader_that_ended_the_app_does_not_do_it_before_every_boot() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    for air in [false, true] {
        one_shader_ended_the_app(air);
    }
}

/// `air`: a library of `.metallib` (the default on iOS), whose learned folder is dropped when it does not say the compiler that made it.
fn one_shader_ended_the_app(air: bool) {
    let (mut fx, rec) = fixture();
    *rec.fp.lock().unwrap() = Some("fp1".into());
    fx.set_cfg("app_build", "B1");
    let lc = LiveCtx::from_ctx(&fx.ctx).expect("a live context");
    let pack = fx.p(&format!("shaders/{STID}"));
    fs::create_dir_all(&pack).unwrap();
    write(
        pack.join("pack.txt"),
        if air {
            "made\ton this device\nair_emit\t1\nair_emit_fp\tfp1\n"
        } else {
            "made\ton this device\n"
        },
    );
    let raw = learned_raw(&fx.ctx.docs, STID);
    let marker = raw.with_file_name("translating.txt");
    let (a, b, c) = ("00000000000000d1", "00000000000000d2", "00000000000000d3");
    for k in [a, b, c] {
        write(raw.join(format!("{k}.ctl")), "ctl");
        write(raw.join(format!("{k}.code")), "code");
    }
    let lives = || rec.lives.lock().unwrap().len();
    // the process ended while `a` alone was translated
    write(&marker, format!("{a}\n"));
    assert_eq!(relearn_shaders(&lc, STID, CHAIN, &pack), 2);
    let have = learned_keys(&fx.ctx.docs, STID, CHAIN);
    assert!(!have.contains_key(a) && have.contains_key(b) && have.contains_key(c));
    assert!(!marker.exists());
    let n = lives();
    assert_eq!(relearn_shaders(&lc, STID, CHAIN, &pack), 0);
    assert_eq!(lives(), n, "the start after that one skips it too");
    // the only shader of the game: nothing else was learned since, the folder holds just the list
    for k in [b, c] {
        fs::remove_file(raw.join(format!("{k}.ctl"))).unwrap();
        fs::remove_file(raw.join(format!("{k}.code"))).unwrap();
    }
    fs::remove_dir_all(learned_dir(&fx.ctx.docs, STID, CHAIN)).unwrap();
    write(&marker, format!("{a}\n"));
    for start in 0..3 {
        assert_eq!(relearn_shaders(&lc, STID, CHAIN, &pack), 0);
        assert_eq!(lives(), n, "air {air}, start {start}");
    }
    for k in [b, c] {
        write(raw.join(format!("{k}.ctl")), "ctl");
        write(raw.join(format!("{k}.code")), "code");
    }
    // the game asking for it is still heard
    let entry = LiveEntry {
        key: a.to_string(),
        ctl: vec![1; 4],
        code: vec![2; 4],
    };
    let (ok, _) = learn_shaders(&lc, &[entry], STID, CHAIN, &pack, &*fx.log).unwrap();
    assert!(ok.contains_key(a) && !marker.exists());

    // it ended while two were translated together: one call each
    fs::remove_dir_all(learned_dir(&fx.ctx.docs, STID, CHAIN)).unwrap();
    write(&marker, format!("{a}\n{b}\n"));
    let n = lives();
    assert_eq!(relearn_shaders(&lc, STID, CHAIN, &pack), 3);
    assert_eq!(lives(), n + 3, "c, then a, then b");
}

/// Beside a game that leaves little memory (LiveContainer) shaders are translated one after the other, and each is the game's as soon as it is there; with memory to spare, all in one go.
/// An app that has no translator at all (an exported game) does not try them again at every start.
#[test]
fn little_memory_means_one_translation_at_a_time() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    for (left, calls) in [(400u64 << 20, 3), (2u64 << 30, 1)] {
        let (mut fx, rec) = fixture();
        *rec.fp.lock().unwrap() = Some("fp1".into());
        fx.set_cfg("app_build", "B1");
        fx.ctx.mem = Arc::new(Left(left));
        let pack = fx.p(&format!("shaders/{STID}"));
        write(
            pack.join("pack.txt"),
            "made\ton this device\nair_emit\t1\nair_emit_fp\tfp1\n",
        );
        write(pack.join("shader_map.tsv"), rows(1));
        fx.ctx.env.set("DM_LIVE_SHADERS", "skip"); // the game goes on meanwhile
        let mut live = LiveShaders::start(&fx.ctx);
        let q = fx.ctx.live.clone();
        let lives = || rec.lives.lock().unwrap().len();
        let wait_for = |done: &dyn Fn() -> bool| {
            let t0 = std::time::Instant::now();
            while !done() {
                assert!(t0.elapsed().as_secs() < 30);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        // the first one keeps the thread busy, so the next three come as one batch
        let hold = rec.hold.lock().unwrap();
        let ask = |k: &str| q.handler(k, &[1; 4], &[2; 4]);
        assert_eq!(ask("00000000000000f0"), (0, None));
        wait_for(&|| lives() == 1);
        let rest = ["00000000000000f1", "00000000000000f2", "00000000000000f3"];
        assert!(rest.iter().all(|k| ask(k) == (0, None)));
        drop(hold);
        wait_for(&|| rest.iter().all(|k| ask(k) == (2, Some("vs".into()))));
        assert_eq!(lives(), 1 + calls, "{} MB left", left >> 20);
        live.stop();
    }
}

/// C2-G-1.4, « Lancer avec le moteur d'origine »: the library is of that engine's chain, which this app does not translate for. What was learned for it is served and never cleaned, the
/// game does not stand still for a missing shader, and its bytes wait for a build for this app's engine.
#[test]
fn a_game_with_its_own_engine_keeps_what_it_learned_and_only_captures() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    let (mut fx, rec) = fixture();
    *rec.chain.lock().unwrap() = Some("ffffffffffff".into());
    *rec.fp.lock().unwrap() = Some("this app's AIR compiler".into());
    let pack = fx.p(&format!("shaders/{STID}"));
    write(
        pack.join("pack.txt"),
        "made\ton this device\nair_emit\t1\nair_emit_fp\told\n",
    );
    write(pack.join("shader_map.tsv"), rows(1));
    let dest = learned_dir(&fx.ctx.docs, STID, CHAIN);
    write(dest.join("air_emit.txt"), "1\n");
    write(dest.join("air_emit_fp.txt"), "old");
    write(dest.join("0000000000000001_b.metallib"), "LEARNED");
    write(
        dest.join("learned_map.tsv"),
        "learned\t0\tvs\t0000000000000001\tin play\n",
    );
    let raw = learned_raw(&fx.ctx.docs, STID);
    write(raw.join("0000000000000002.ctl"), "c"); // refused in an earlier session: `relearn_shaders` would translate it
    write(raw.join("0000000000000002.code"), "d");
    let before = ibuilder_pipeline::testutil::tree_listing(&dest);
    fx.set_cfg("app_build", "B1");
    let mut live = LiveShaders::start(&fx.ctx);
    assert_eq!(
        fx.env.get("DM_MSL_LEARNED").as_deref(),
        Some(dest.to_string_lossy().as_ref())
    );
    let q = fx.ctx.live.clone();
    let k = "00000000000000f0";
    let t0 = std::time::Instant::now();
    assert_eq!(q.handler(k, &[1; 4], &[2; 4]), (0, None), "no pause");
    while q.handler(k, &[1; 4], &[2; 4]) != (-1, None) {
        assert!(t0.elapsed().as_secs() < 30);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(raw.join(format!("{k}.code")).is_file() && raw.join(format!("{k}.ctl")).is_file());
    live.stop();
    assert!(
        rec.lives.lock().unwrap().is_empty(),
        "nothing is translated"
    );
    assert_eq!(ibuilder_pipeline::testutil::tree_listing(&dest), before);
    assert_eq!(
        q.effective_mode(),
        2,
        "the next boot pauses as the player set it"
    );
    assert!(
        !fx.log.contains("is translated while the game runs")
            && !fx.log.contains("[RED]")
            && fx.log.contains("this session met 1 shader(s)"),
        "{:?}",
        fx.log.lines()
    );
}

#[test]
fn an_exported_game_does_not_ask_for_a_translator_at_every_start() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    let (mut fx, rec) = fixture();
    *rec.fp.lock().unwrap() = Some("fp1".into());
    fx.set_cfg("app_build", "B1");
    let pack = fx.p(&format!("shaders/{STID}"));
    write(
        pack.join("pack.txt"),
        "made\ton this device\nair_emit\t1\nair_emit_fp\tfp1\n",
    );
    write(pack.join("shader_map.tsv"), rows(1));
    let lc = LiveCtx::from_ctx(&fx.ctx).unwrap();
    let k = "00000000000000d1";
    *rec.refuse.lock().unwrap() = vec![k.to_string()];
    let entry = LiveEntry {
        key: k.to_string(),
        ctl: vec![1; 4],
        code: vec![2; 4],
    };
    let lives = || rec.lives.lock().unwrap().len();
    for (why, again) in [
        (
            "no spv (translator rc 127: no room for the translator beside this game)",
            1,
        ),
        (
            "no spv (translator rc 127: the translator is not registered (the managed side did not start it))",
            0,
        ),
    ] {
        *rec.why.lock().unwrap() = Some(why.into());
        let (_, bad) = learn_shaders(
            &lc,
            std::slice::from_ref(&entry),
            STID,
            CHAIN,
            &pack,
            &*fx.log,
        )
        .unwrap();
        assert!(bad.contains_key(k));
        let n = lives();
        relearn_shaders(&lc, STID, CHAIN, &pack);
        assert_eq!(lives(), n + again, "{why}");
    }
}

/// DEAD OR ALIVE in LiveContainer (2026-12-22): the translator was refused while the game ran, and the refusal was final for the session: menus without texts until a rebuild. Now the shader
/// waits: the game goes on, and it is drawn as soon as the translator is there.
#[test]
fn a_shader_waits_for_a_translator_that_opens_late() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    let (mut fx, rec) = fixture();
    *rec.fp.lock().unwrap() = Some("fp1".into());
    fx.set_cfg("app_build", "B1");
    let pack = fx.p(&format!("shaders/{STID}"));
    write(
        pack.join("pack.txt"),
        "made\ton this device\nair_emit\t1\nair_emit_fp\tfp1\n",
    );
    write(pack.join("shader_map.tsv"), rows(1));
    let dest = learned_dir(&fx.ctx.docs, STID, CHAIN);
    fs::create_dir_all(&dest).unwrap(); // as every version before made it at each start: nothing in it
    let absent = "the build refused it (translation failed: no spv (translator rc 127: no room for the translator beside this game))";
    let (a, b, c) = ("00000000000000e1", "00000000000000e2", "00000000000000e3");
    *rec.refuse.lock().unwrap() = vec![a.to_string(), c.to_string()];
    *rec.why.lock().unwrap() = Some(absent.into());
    let ready = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let r = ready.clone();
    let asked_again = move || r.load(std::sync::atomic::Ordering::SeqCst);

    let mut live = LiveShaders::start(&fx.ctx);
    let q = fx.ctx.live.clone();
    q.set_ready(Arc::new(move || {
        ready.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }));
    assert_eq!(
        q.handler(a, &[1; 4], &[2; 4]),
        (0, None),
        "not yet: a refusal is final for the host"
    );
    assert_eq!(asked_again(), 0);
    rec.refuse.lock().unwrap().retain(|k| k != a); // the translator is there
    let lives = || rec.lives.lock().unwrap().len();
    assert_eq!(
        (q.handler(b, &[1; 4], &[2; 4]), lives()),
        ((0, None), 1),
        "a new shader waits with it: the game does not stand still for each"
    );
    assert!(
        learned_raw(&fx.ctx.docs, STID)
            .join(format!("{b}.code"))
            .is_file(),
        "its bytes are kept for the next start all the same"
    );
    let t0 = std::time::Instant::now();
    while asked_again() < 2 && t0.elapsed().as_secs() < 30 {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(lives(), 2, "both in one go");
    for k in [a, b] {
        assert_eq!(q.handler(k, &[1; 4], &[2; 4]), (2, Some("vs".into())));
    }
    // one no translator will ever come for (an exported game has none registered)
    *rec.why.lock().unwrap() = Some(
        "translation failed: no spv (translator rc 127: the translator is not registered (the managed side did not start it))".into(),
    );
    assert_eq!(q.handler(c, &[1; 4], &[2; 4]).0, -1);
    live.stop();
    let have = learned_keys(&fx.ctx.docs, STID, CHAIN);
    assert!(have.contains_key(a) && have.contains_key(b) && !have.contains_key(c));
    let log = fx.log.text();
    assert!(
        !log.contains("made by another AIR compiler"),
        "an empty folder is not another compiler's work: {log}"
    );
    assert!(log.contains("live shaders: 1 wait for the translator"));
}

/// The texts come after what the game stands still for, one at a time, and stop at their room: a system that refused every library would write a second one there.
#[test]
fn texts_wait_behind_missing_shaders_and_have_a_room() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    let (fx, rec) = fixture();
    let pack = fx.p(&format!("shaders/{STID}"));
    write(
        pack.join("pack.txt"),
        "made\ton this device\nair_emit\t1\nair_emit_fp\tfp1\n",
    );
    write(pack.join("shader_map.tsv"), rows(1));
    fx.ctx.env.set("DM_LIVE_SHADERS", "skip");
    let mut live = LiveShaders::start(&fx.ctx);
    let q = fx.ctx.live.clone();
    let key = |i: usize| format!("{i:016x}");
    let hold = rec.hold.lock().unwrap();
    q.handler_text(&key(1), &[1; 4], &[2; 4]);
    wait_for("the first text under way", &|| {
        rec.texts.lock().unwrap().len() == 1
    });
    q.handler_text(&key(2), &[1; 4], &[2; 4]);
    q.handler_text(&key(3), &[1; 4], &[2; 4]);
    q.handler(&key(9), &[1; 4], &[2; 4]); // the library lacks this one
    drop(hold);
    let answered = |i: usize| q.handler_text(&key(i), &[1; 4], &[2; 4]).0 == 2;
    wait_for("all of them", &|| answered(2) && answered(3));
    let order = rec.order.lock().unwrap().clone();
    assert_eq!(order[..2], [key(1), key(9)], "{order:?}");
    assert_eq!(order.len(), 4, "one at a time: {order:?}");

    // their room is taken: no more, and the shader is not held against for it
    let big = learned_dir(&fx.ctx.docs, STID, CHAIN).join("0000000000000001_bx.metal");
    fs::File::create(&big).unwrap().set_len(256 << 20).unwrap();
    q.handler_text(&key(4), &[1; 4], &[2; 4]);
    wait_for("the answer", &|| {
        q.handler_text(&key(4), &[1; 4], &[2; 4]) == (-1, None)
    });
    assert!(fx.log.contains("take all their room"));
    live.stop();
    fs::remove_file(big).unwrap();
    let lc = LiveCtx::from_ctx(&fx.ctx).unwrap();
    let e = LiveEntry {
        key: key(4),
        ctl: vec![1; 4],
        code: vec![2; 4],
    };
    assert_eq!(
        learn_text(&lc, &e, STID, CHAIN, &pack, &*fx.log),
        Ok("vs".into())
    );
}

fn wait_for(what: &str, done: &dyn Fn() -> bool) {
    let t0 = std::time::Instant::now();
    while !done() {
        assert!(t0.elapsed().as_secs() < 30, "{what}");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Metal refused converted libraries in play: the host's list is the one of the AIR compiler that made them, the texts asked for are laid for the host and kept, and none of it is taken for a
/// shader the library lacks. One that cannot be translated is not tried at every start.
#[test]
fn the_text_of_a_refused_library_is_made_in_play_and_kept() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    let (mut fx, rec) = fixture();
    *rec.fp.lock().unwrap() = Some("fp1".into());
    fx.set_cfg("app_build", "B1");
    let pack = fx.p(&format!("shaders/{STID}"));
    write(
        pack.join("pack.txt"),
        "made\ton this device\nair_emit\t1\nair_emit_fp\tfp1\n",
    );
    write(pack.join("shader_map.tsv"), rows(1));
    let list = air_refused_path(&fx.ctx.docs, STID, "fp1");
    let old = air_refused_path(&fx.ctx.docs, STID, "fp0");
    write(&list, "00000000000000a1\n");
    write(&old, "00000000000000a1\n00000000000000a2\n");
    let (a, b) = ("00000000000000a1", "00000000000000a2");
    let learned = learned_dir(&fx.ctx.docs, STID, CHAIN);
    let text = |k: &str| learned.join(format!("{k}_b.metal"));
    let texts = || rec.texts.lock().unwrap().clone();

    let mut live = LiveShaders::start(&fx.ctx);
    assert_eq!(
        fx.env.get("DM_NVN_AIR_REFUSED").as_deref(),
        Some(list.to_string_lossy().as_ref())
    );
    assert!(
        list.is_file() && !old.is_file(),
        "another compiler's list goes"
    );
    let q = fx.ctx.live.clone();
    *rec.refuse.lock().unwrap() = vec![b.to_string()];
    let ask = |k: &str| q.handler_text(k, &[1; 4], &[2; 4]);
    assert_eq!(ask(a), (0, None), "never waited for");
    wait_for("its text", &|| ask(a) == (2, Some("vs".into())));
    assert_eq!(fs::read(text(a)).unwrap(), b"text");
    ask(b);
    wait_for("the refusal", &|| ask(b) == (-1, None));
    assert_eq!(texts(), [a, b], "each once");
    assert!(rec.lives.lock().unwrap().is_empty());
    live.stop();
    assert!(
        !learned_raw(&fx.ctx.docs, STID).exists()
            && learned_keys(&fx.ctx.docs, STID, CHAIN).is_empty(),
        "the library has these shaders: nothing to translate again before a start"
    );

    // the next start: the text is still there, and the one no translator took is not tried again by the same app
    fx.ctx.live = ibuilder_pipeline::live::LiveQueue::new(fx.ctx.env.clone());
    let mut live = LiveShaders::start(&fx.ctx);
    let q = fx.ctx.live.clone();
    assert!(text(a).is_file());
    q.handler_text(b, &[1; 4], &[2; 4]);
    wait_for("the same refusal", &|| {
        q.handler_text(b, &[1; 4], &[2; 4]) == (-1, None)
    });
    assert_eq!(texts().len(), 2);
    live.stop();

    // the app ended while it made one: that one is not tried again either
    let c = "00000000000000a3";
    write(list.with_file_name("translating.txt"), format!("{c}\n"));
    fx.ctx.live = ibuilder_pipeline::live::LiveQueue::new(fx.ctx.env.clone());
    let mut live = LiveShaders::start(&fx.ctx);
    let q = fx.ctx.live.clone();
    q.handler_text(c, &[1; 4], &[2; 4]);
    wait_for("no text of what ended the app", &|| {
        q.handler_text(c, &[1; 4], &[2; 4]) == (-1, None)
    });
    assert_eq!(texts().len(), 2);
    live.stop();

    // a library of Metal text has nothing converted in it, a later AIR compiler starts with a list of its own
    for (rows_, want) in [
        ("made\ton this device\n", None),
        (
            "made\ton this device\nair_emit\t1\nair_emit_fp\tfp2\n",
            Some("fp2"),
        ),
    ] {
        write(&list, format!("{a}\n"));
        write(pack.join("pack.txt"), rows_);
        fx.ctx.live = ibuilder_pipeline::live::LiveQueue::new(fx.ctx.env.clone());
        let mut live = LiveShaders::start(&fx.ctx);
        live.stop();
        let want = want.map(|fp| air_refused_path(&fx.ctx.docs, STID, fp));
        assert_eq!(
            fx.env.get("DM_NVN_AIR_REFUSED"),
            want.map(|p| p.to_string_lossy().into_owned())
        );
        assert!(!list.exists());
    }
}

/// « Graphismes manquants : Désactivé », and an app without a translator: the texts already there still serve the host, and nothing else changes: nothing is translated, no thread is started, the
/// shaders learned in play stay unmapped. A library that does not say which AIR compiler made it has no list.
#[test]
fn texts_already_made_serve_a_game_that_translates_nothing() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    for translator in [true, false] {
        for (rows_, fp) in [
            (
                "made\ton this device\nair_emit\t1\nair_emit_fp\tfp1\n",
                Some("fp1"),
            ),
            ("made\ton a Mac\nair_emit\t1\n", None),
            ("made\ton this device\n", None),
        ] {
            let (mut fx, rec) = fixture();
            *rec.fp.lock().unwrap() = Some("fp1".into());
            let pack = fx.p(&format!("shaders/{STID}"));
            write(pack.join("pack.txt"), rows_);
            write(pack.join("shader_map.tsv"), rows(1));
            let raw = learned_raw(&fx.ctx.docs, STID);
            write(raw.join("0000000000000002.ctl"), "c"); // `relearn_shaders` would translate it
            write(raw.join("0000000000000002.code"), "d");
            if translator {
                fx.ctx.env.set("DM_LIVE_SHADERS", "off");
            } else {
                fx.ctx.adapters.shaders = None;
            }
            let mut live = LiveShaders::start(&fx.ctx);
            live.stop();
            let case = format!("translator {translator}, {rows_:?}");
            let env = |k: &str| fx.env.get(k);
            assert_eq!(
                env("DM_MSL_LEARNED"),
                Some(
                    learned_dir(&fx.ctx.docs, STID, CHAIN)
                        .to_string_lossy()
                        .into_owned()
                ),
                "{case}"
            );
            let list = fp.map(|fp| air_refused_path(&fx.ctx.docs, STID, fp));
            assert_eq!(
                env("DM_NVN_AIR_REFUSED"),
                list.map(|p| p.to_string_lossy().into_owned()),
                "{case}"
            );
            assert_eq!(env("DM_NVN_SHMAP_LEARNED"), None, "{case}");
            assert_eq!(env("GAMEAPP_LIVE_THREAD"), None, "{case}");
            assert!(rec.lives.lock().unwrap().is_empty(), "{case}");
        }
    }
    // no library: nothing to serve
    let (fx, _) = fixture();
    LiveShaders::start(&fx.ctx).stop();
    assert_eq!(fx.env.get("DM_MSL_LEARNED"), None);
}

/// The next build keeps those shaders as text, says so in the pack, and the texts made in play go once the library has them. The list of another AIR compiler says nothing of this one's libraries.
#[test]
fn a_build_keeps_the_shaders_metal_refused_as_text() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    let (mut fx, rec) = fixture();
    *rec.fp.lock().unwrap() = Some("fp1".into());
    write(fx.ctx.docs.app_settings(), "shader_air_emit\t1\n");
    let mine: Vec<String> = (1..=10).map(|i| format!("{i:015x}c")).collect();
    let map: String = mine.iter().map(|k| format!("p\t0\tv\t{k}\ts\n")).collect();
    *rec.map.lock().unwrap() = Some(map);
    let (k, other) = (mine[3].as_str(), "00000000000000ff");
    write(
        air_refused_path(&fx.ctx.docs, STID, "fp0"),
        format!("{}\n", mine[4]),
    );
    // a line cut short by a full disk is no key; the shader of another library of this game is told to the build, and not said to be in this pack
    write(
        air_refused_path(&fx.ctx.docs, STID, "fp1"),
        format!("{}\n0123\n{other}\n", k.to_uppercase()),
    );
    let pack = build_shaders_on_device(&mut fx.ctx).expect("a library");
    let mut told = [k, other];
    told.sort();
    assert_eq!(*rec.kept.lock().unwrap(), told);
    assert_eq!(
        fs::read_to_string(pack.join(AIR_REFUSED_KEPT)).unwrap(),
        format!("{k}\n")
    );
    assert!(
        fx.log
            .contains("2 shader(s) whose converted library Metal refused")
    );

    let learned = learned_dir(&fx.ctx.docs, STID, CHAIN);
    write(learned.join("air_emit.txt"), "1\n");
    write(learned.join("air_emit_fp.txt"), "fp1");
    for n in [
        format!("{k}_b.metal"),
        format!("{k}_bx.metal"),
        format!("{other}_b.metal"),
    ] {
        write(learned.join(n), "text");
    }
    let mut live = LiveShaders::start(&fx.ctx);
    live.stop();
    assert!(!learned.join(format!("{k}_b.metal")).exists());
    assert!(!learned.join(format!("{k}_bx.metal")).exists());
    assert!(learned.join(format!("{other}_b.metal")).is_file());

    // .metal wanted: every shader is text, and nothing is said of a refusal
    write(fx.ctx.docs.app_settings(), "shader_air_emit\t0\n");
    let pack = build_shaders_on_device(&mut fx.ctx).expect("a library");
    assert!(rec.kept.lock().unwrap().is_empty() && !pack.join(AIR_REFUSED_KEPT).exists());
}
