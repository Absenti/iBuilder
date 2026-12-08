//! AIR (`.metallib`) or `.metal`: one decision per library, carried explicitly.
//!
//! * stage 3 asks `shaderpack::air_emit_wanted` (per-game `settings.tsv` `air_emit` > `IBUILDER_AIR_EMIT` > the app's `shader_air_emit` > `AIR_EMIT_DEFAULT`), hands the
//!   answer to the backend in `BuildRequest::air_emit` and records the same value in pack.txt (`air_emit 1`): the matrix below compares the predictor with what the build
//!   was actually asked for and with what the pack says, for every combination of the three sources;
//! * a live translation (`learn_shaders`, also `relearn_shaders`) follows the pack it extends (`pack_air_emit`), never the settings of now nor an earlier build's choice.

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
    lives: Mutex<Vec<bool>>,
}

impl ShaderBackend for Recorder {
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
        fs::write(req.tables_dir.join("shader_map.tsv"), rows(10))?;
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
        self.lives.lock().unwrap().push(req.air_emit);
        let mut r = LiveResult::default();
        for e in req.entries {
            r.ok.insert(e.key.clone(), "vs".into());
            r.files.insert(format!("{}_b.json", e.key), e.code.clone());
        }
        Ok(r)
    }
}

fn fixture() -> (Fx, Arc<Recorder>) {
    let mut fx = Fx::new();
    write(
        fx.p(&format!("profile-derived/{STID}/game.tsv")),
        format!("title_id\t{STID}\n"),
    );
    fx.profile(&format!("title_id\t{STID}\n"));
    write(fx.p("extract/RomFS.img"), "rom");
    write(fx.p("extract/ExeFS/main"), "main");
    for (k, v) in [
        ("shader_chain", CHAIN),
        ("shader_free_gib", "0"),
        ("shader_tables", "0"),
    ] {
        fx.set_cfg(k, v);
    }
    fx.set_cfg("romfs", &fx.p("extract/RomFS.img").to_string_lossy());
    fx.set_cfg("exe_dir", &fx.p("extract/ExeFS").to_string_lossy());
    fx.ctx.adapters.tools = Some(ibuilder_pipeline::mock::mock_tools());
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
