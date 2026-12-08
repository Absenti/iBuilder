//! « Lancer avec le moteur d'origine » (`ibuilder_pipeline::previous_engine`): a framework another app built boots with the engine it holds when its library is still there,
//! with nothing rebuilt and the library of ITS chain given to the host; anything the rule refuses is not booted, as before.

mod common;

use common::*;
use ibuilder_pipeline::adapters::*;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const TID: &str = "0100CCCC00000000";
const OLD: &str = "da51882ee408";
const NEW: &str = "e35f77e5041d";

/// A backend that must not be asked to build: it counts.
#[derive(Default)]
struct Counting {
    builds: AtomicUsize,
    splits: AtomicUsize,
}

impl ShaderBackend for Counting {
    fn split_version(&self) -> String {
        "countsplit".into()
    }
    fn split(
        &self,
        _req: &SplitRequest<'_>,
        _log: &dyn ibuilder_pipeline::log::Log,
    ) -> ibuilder_pipeline::Result<SplitResult> {
        self.splits.fetch_add(1, Ordering::SeqCst);
        Err(ibuilder_pipeline::error::PipelineError::failed(
            "no split in this test",
        ))
    }
    fn build(
        &self,
        _req: &BuildRequest<'_>,
        _p: &mut dyn FnMut(&str),
    ) -> ibuilder_pipeline::Result<PathBuf> {
        self.builds.fetch_add(1, Ordering::SeqCst);
        Err(ibuilder_pipeline::error::PipelineError::failed(
            "no build in this test",
        ))
    }
    fn live_translate(
        &self,
        _r: &LiveRequest<'_>,
        _l: &dyn ibuilder_pipeline::log::Log,
    ) -> ibuilder_pipeline::Result<LiveResult> {
        Ok(LiveResult::default())
    }
}

/// A game built by the app of `stamp` (framework, flat, profile, pack of `libs`), booted by an app of framework id F2 and chain NEW.
fn fixture(stamp: &str, libs: &[&str]) -> (Fx, Arc<FakeBoot>, Arc<Counting>) {
    let mut fx = Fx::new();
    fx.profile(&format!("title_id\t{TID}\n"));
    write(
        fx.p(&format!("profile-derived/{TID}/game.tsv")),
        format!("title_id\t{TID}\n"),
    );
    let fw = fx.p("DmGameProbe.framework/DmGameProbe");
    write(&fw, "fw");
    write(fx.p("extract/flat/main"), "flat");
    write(fx.p("gameapp.framework"), stamp);
    let pack = fx.p(&format!("shaders/{TID}"));
    write(pack.join("shader_map.tsv"), rows(3));
    for l in libs {
        write(pack.join(l), "LIBRARY");
    }
    for (k, v) in [
        ("framework_out", fw.to_string_lossy().to_string()),
        ("app_build", "B2".into()),
        ("framework_id", "F2".into()),
        ("shader_chain", NEW.into()),
        ("modules", "main".into()),
    ] {
        fx.set_cfg(k, &v);
    }
    write(fx.p("gameapp.boot-only"), "boot\n");
    let boot = FakeBoot::new(fx.p("gameapp.boot-only"), "ok");
    fx.ctx.adapters.boot = Some(boot.clone());
    let backend = Arc::new(Counting::default());
    fx.ctx.adapters.shaders = Some(backend.clone());
    fx.ctx.adapters.tools = Some(ibuilder_pipeline::mock::mock_tools());
    (fx, boot, backend)
}

fn stamp(extra: &str) -> String {
    format!("app_build=B1\nframework_id=F1\ngame=G.nsp\nbuilt=t\ncontent=\n{extra}")
}

#[test]
fn a_game_of_an_earlier_engine_boots_with_its_own_engine_and_its_own_library() {
    for st in [
        stamp(&format!("shader_chain={OLD}\nhyper_abi=1\n")),
        // a stamp written before the engine lines: the one chain of its pack
        stamp(""),
    ] {
        let (mut fx, boot, backend) = fixture(&st, &[&format!("b-{OLD}.img")]);
        let rc = ibuilder_pipeline::boot::boot_only(&mut fx.ctx);
        assert_eq!(rc, 0, "{:?}", fx.log.lines());
        assert_eq!(boot.calls(), 1, "{:?}", fx.log.lines());
        assert_eq!(
            backend.builds.load(Ordering::SeqCst),
            0,
            "nothing is rebuilt"
        );
        assert_eq!(backend.splits.load(Ordering::SeqCst), 0, "nothing is split");
        assert!(
            fx.log.contains("booted with ITS OWN engine"),
            "{:?}",
            fx.log.lines()
        );
        assert!(
            fx.log.contains(&format!("its library of chain {OLD}")),
            "{:?}",
            fx.log.lines()
        );
        // the host is pointed at the game's own pack, and nothing says the pack is of the wrong chain
        let seen = boot.seen();
        assert_eq!(
            seen.msl.as_deref(),
            Some(fx.p(&format!("shaders/{TID}")).to_string_lossy().as_ref())
        );
        assert!(
            !fx.log.contains("the host will refuse it"),
            "{:?}",
            fx.log.lines()
        );
        assert!(
            fx.p(&format!("shaders/{TID}/b-{OLD}.img")).is_file(),
            "the library is kept"
        );
    }
}

#[test]
fn what_the_rule_refuses_is_not_booted() {
    let cases: Vec<(String, Vec<String>, &str)> = vec![
        // its library went: a rebuild under this app's chain replaced it
        (
            stamp(&format!("shader_chain={OLD}\n")),
            vec![format!("b-{NEW}.img")],
            OLD,
        ),
        // the interface between the app and the host moved on
        (
            stamp(&format!("shader_chain={OLD}\nhyper_abi=2\n")),
            vec![format!("b-{OLD}.img")],
            "interface",
        ),
        // an older stamp whose pack holds two chains: which one the host reads cannot be told
        (
            stamp(""),
            vec![format!("b-{OLD}.img"), format!("b-{NEW}.img")],
            "plusieurs versions",
        ),
        // an unstamped framework
        (
            "game=G.nsp\n".to_string(),
            vec![format!("b-{OLD}.img")],
            "suivi des versions",
        ),
    ];
    for (st, libs, why) in cases {
        let libs: Vec<&str> = libs.iter().map(String::as_str).collect();
        let (mut fx, boot, backend) = fixture(&st, &libs);
        let rc = ibuilder_pipeline::boot::boot_only(&mut fx.ctx);
        assert_eq!(rc, 3, "{st}: {:?}", fx.log.lines());
        assert_eq!(boot.calls(), 0, "{st}");
        assert_eq!(backend.builds.load(Ordering::SeqCst), 0, "{st}");
        assert!(
            fx.log.contains("cannot be booted with its own engine"),
            "{:?}",
            fx.log.lines()
        );
        assert!(fx.log.contains(why), "{why}: {:?}", fx.log.lines());
        assert!(
            !fx.p("gameapp.boot-only").exists(),
            "the request is consumed: a build has to come first"
        );
    }
}

#[test]
fn a_framework_of_this_app_boots_as_before() {
    let st = "app_build=B2\nframework_id=F2\ngame=G.nsp\nbuilt=t\ncontent=\n";
    let (mut fx, boot, _backend) = fixture(st, &[&format!("b-{NEW}.img")]);
    let rc = ibuilder_pipeline::boot::boot_only(&mut fx.ctx);
    assert_eq!(rc, 0, "{:?}", fx.log.lines());
    assert_eq!(boot.calls(), 1);
    assert!(!fx.log.contains("ITS OWN engine"), "{:?}", fx.log.lines());
}

#[test]
fn a_build_stamps_the_chain_and_the_interface() {
    let text = ibuilder_pipeline::markers::engine_stamp_lines(OLD, 1);
    assert_eq!(text, format!("shader_chain={OLD}\nhyper_abi=1\n"));
    assert_eq!(
        ibuilder_pipeline::markers::engine_stamp_lines("", 1),
        "hyper_abi=1\n"
    );
    let full = stamp(&text);
    let s = ibuilder_pipeline::state::parse_framework_stamp(Some(&full)).unwrap();
    assert_eq!(s.shader_chain.as_deref(), Some(OLD));
    assert_eq!(s.hyper_abi, Some(1));
}
