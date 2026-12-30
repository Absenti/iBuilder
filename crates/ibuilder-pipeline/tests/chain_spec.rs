//! The whole chain, end to end, on the stand-in stage workers: order of stages, what each leaves on disk, the cache on the second run, the restart before stage 3, failure semantics, the boot decision.

mod common;

use common::*;
use ibuilder_pipeline::adapters::*;
use ibuilder_pipeline::chain::*;
use ibuilder_pipeline::env::Env;
use ibuilder_pipeline::mock::*;
use ibuilder_pipeline::state::RESTART_RC;
use std::fs;
use std::sync::Arc;
use std::sync::atomic::Ordering;

const TID: &str = "0100DFA027504000";

struct Chain {
    fx: Fx,
    rw: Arc<MockRewriter>,
    boot: Arc<MockBoot>,
    shaders: Arc<MockShaders>,
}

fn chain_fixture(extra_cfg: &str) -> Chain {
    let mut fx = Fx::new();
    let docs = fx.docs().to_path_buf();
    for m in ["main", "subsdk0", "sdk"] {
        write(docs.join("extract/ExeFS").join(m), format!("NSO:{m}"));
    }
    write(docs.join("extract/RomFS.img"), "rom");
    write(docs.join("extract/control.nacp"), "nacp");
    write(docs.join("extract/icon.jpg"), "JPEG");
    write(docs.join("host-prebuilt.dylib"), "HOST");
    let cfg = format!(
        "extract_out={0}/extract\nexe_dir={0}/extract/ExeFS\nmodules=main subsdk0 sdk\npatched_dir={0}/extract/rewrite\nhost_dylib={0}/host-prebuilt.dylib\nframework_out={0}/DmGameProbe.framework/DmGameProbe\nprofile={0}/profile.tsv\nromfs={0}/extract/RomFS.img\nboot_seconds=0\napp_build=B1\nshader_chain=cc0f2129e1de\ngame=Grizzy.nsp\nshader_free_gib=0\n{1}\n",
        docs.display(),
        extra_cfg
    );
    write(docs.join("gameapp.config"), &cfg);
    let rw = Arc::new(MockRewriter::default());
    let boot = Arc::new(MockBoot::default());
    let shaders = Arc::new(MockShaders {
        shaders: 5,
        ..Default::default()
    });
    fx.ctx.adapters = Adapters {
        nup: None,
        nsp: None,
        dump: None,
        profile: Arc::new(MockProfile::new(TID, "main subsdk0 sdk")),
        rewriter: rw.clone(),
        shaders: Some(shaders.clone()),
        tools: Some(mock_tools()),
        assembler: Arc::new(MockAssembler),
        signer: Arc::new(MockSigner { rc: 0 }),
        boot: Some(boot.clone()),
        launcher: Some(Arc::new(MockLauncher)),
        mods: None,
        oodle: None,
    };
    fx.ctx.boot_enabled = true;
    let p = fx.p("gameapp.config");
    load_config(&mut fx.ctx, Some(&p));
    write(fx.p("gameapp.running"), "marker");
    Chain {
        fx,
        rw,
        boot,
        shaders,
    }
}

#[test]
fn a_full_chain_writes_every_stages_output_and_records_the_build() {
    let mut c = chain_fixture("");
    let rep = run_chain(&mut c.fx.ctx);
    assert_eq!(rep.rc, RC_OK, "{:?}", c.fx.log.lines());
    assert!(rep.all_ok(), "{:?}", rep.status);
    assert_eq!(
        rep.status.keys().cloned().collect::<Vec<_>>(),
        ["assemble", "profile", "rewrite", "shaders"]
    );
    let docs = c.fx.docs().to_path_buf();
    // stage 0: the profile, the game's icon, the modules from the profile
    assert!(docs.join("profile.tsv").is_file());
    assert_eq!(
        fs::read_to_string(docs.join(format!("games/{TID}/icon.jpg"))).unwrap(),
        "JPEG"
    );
    // the end of a successful build: the library finds the game by its source file name
    assert_eq!(
        fs::read_to_string(docs.join(format!("games/{TID}/source.txt"))).unwrap(),
        "Grizzy.nsp"
    );
    // stage 2: the three modules, in order, main on threads from the memory/thermal decision
    let calls = c.rw.calls.lock().unwrap().clone();
    assert_eq!(
        calls.iter().map(|(m, _)| m.as_str()).collect::<Vec<_>>(),
        ["main", "subsdk0", "sdk"]
    );
    assert_eq!(calls[1].1, 1, "only the big module is worth threads");
    assert!(docs.join("extract/rewrite/main/main.patched.bin").is_file());
    // launcher.json for the settings sheet
    assert!(docs.join(format!("games/{TID}/launcher.json")).is_file());
    // stage 3: the library
    assert!(
        docs.join(format!("shaders/{TID}/b-cc0f2129e1de.img"))
            .is_file()
    );
    assert_eq!(c.shaders.splits.load(Ordering::SeqCst), 1);
    assert!(!docs.join(format!("shaders/{TID}.work")).exists());
    // stage 4: flat/ (hard links), the framework, its Info.plist, the signature, the stamp
    for m in ["main", "subsdk0", "sdk"] {
        for s in [".patched.bin", ".fixups.tsv", ".gates.tsv"] {
            assert!(
                docs.join("extract/flat").join(format!("{m}{s}")).is_file(),
                "flat/{m}{s}"
            );
        }
    }
    let fw = fs::read(docs.join("DmGameProbe.framework/DmGameProbe")).unwrap();
    assert!(fw.starts_with(b"MOCK-FRAMEWORK\n") && fw.ends_with(b"MOCK-SIGNATURE\n"));
    assert!(docs.join("DmGameProbe.framework/Info.plist").is_file());
    let stamp = ibuilder_pipeline::markers::read_framework_stamp(&c.fx.ctx);
    assert_eq!(
        (stamp.get("app_build"), stamp.get("game")),
        (Some("B1"), Some("Grizzy.nsp"))
    );
    // extract/ExeFS is dropped once the framework and the shaders are there
    assert!(!docs.join("extract/ExeFS").exists());
    // pipeline.boot for stage 5
    let pb = fs::read_to_string(docs.join("pipeline.boot")).unwrap();
    assert!(pb.starts_with(&format!(
        "{}/DmGameProbe.framework/DmGameProbe\n",
        docs.display()
    )));
    // the player starts the game: the chain did not, and the marker is cleared
    assert_eq!(c.boot.requests.lock().unwrap().len(), 0);
    assert!(!docs.join("gameapp.running").exists());
    assert!(c.fx.log.contains("stage 5 not started"));
    // the stage line the UI reads: the last step was the signature (4/5)
    assert_eq!(
        fs::read_to_string(docs.join("gameapp.stage"))
            .unwrap()
            .trim(),
        "stage 4/5: signing the framework in-process (zsign, no codesign)"
    );
    // the timings row, one line in the log, memory lines around the heavy steps
    let rows = fs::read_to_string(docs.join("build_times.tsv")).unwrap();
    assert_eq!(rows.lines().count(), 2);
    assert!(rows.lines().nth(1).unwrap().ends_with("\tok"));
    assert!(
        c.fx.log.contains("build times:")
            && c.fx.log.contains("[mem:before-rewrite]")
            && c.fx.log.contains("[mem:after-sign]")
            && c.fx.log.contains("[mem:chain-end]")
    );
    assert!(c.fx.log.contains("process spawns: none"));
    // every stage boundary hands the allocator's free pages back before the next stage starts (docs/chain/MEMORY-RUST.md): the profile's, the rewrite's, the split's, the build's
    let lines = c.fx.log.lines();
    let at = |tag: &str| {
        lines
            .iter()
            .position(|l| l.contains(&format!("[mem:{tag}] release:")))
    };
    let order: Vec<Option<usize>> = [
        "before-rewrite",
        "after-rewrite-main",
        "before-shaders",
        "after-split",
        "after-build",
        "after-sign",
    ]
    .iter()
    .map(|t| at(t))
    .collect();
    assert!(
        order.iter().all(|o| o.is_some()),
        "a release line is missing: {order:?}"
    );
    assert!(
        order.windows(2).all(|w| w[0] < w[1]),
        "the boundaries are not in stage order: {order:?}"
    );
}

#[test]
fn a_second_run_takes_the_rewrite_from_the_cache_and_finds_the_library() {
    let mut c = chain_fixture("");
    run_chain(&mut c.fx.ctx);
    // the app writes the extraction again at every run (ExeFS was dropped): put it back
    for m in ["main", "subsdk0", "sdk"] {
        write(c.fx.p("extract/ExeFS").join(m), format!("NSO:{m}"));
    }
    c.fx.log.clear();
    let before = c.rw.calls.lock().unwrap().len();
    let mut ctx = ibuilder_pipeline::Ctx::builder(c.fx.docs())
        .env(c.fx.env.clone())
        .log(c.fx.log.clone())
        .mem(c.fx.mem.clone())
        .adapters(c.fx.ctx.adapters.clone())
        .boot_enabled(true)
        .build();
    let p = c.fx.p("gameapp.config");
    load_config(&mut ctx, Some(&p));
    let rep = run_chain(&mut ctx);
    assert!(rep.all_ok(), "{:?}", c.fx.log.lines());
    assert_eq!(
        c.rw.calls.lock().unwrap().len(),
        before,
        "no module rewritten again: the cache key (module bytes, app build, profile tables) matches"
    );
    assert_eq!(
        c.fx.log
            .lines()
            .iter()
            .filter(|l| l.contains("rewrite taken from the cache"))
            .count(),
        3
    );
    assert_eq!(
        c.shaders.splits.load(Ordering::SeqCst),
        1,
        "the library of this chain is already there: stage 3 builds nothing"
    );
    assert!(
        c.fx.log
            .contains("already holds a library of chain cc0f2129e1de")
    );
    // the output is byte-identical to the first run's
    let first = fs::read(c.fx.p("extract/rewrite/main/main.patched.bin")).unwrap();
    assert_eq!(first, b"PATCHED:NSO:main");
    assert_eq!(
        fs::read_to_string(c.fx.p("build_times.tsv"))
            .unwrap()
            .lines()
            .count(),
        3,
        "one row a build"
    );
}

#[test]
fn the_chain_ends_on_purpose_before_stage_3_when_memory_is_short() {
    // first run: build the library cache of the rewrite, then a device with a 3364 MiB ceiling and 600 MiB left after the rewrite
    let mut c = chain_fixture("game=Grizzy.nsp\n");
    c.fx.mem.set_available(3364 * MIB);
    c.fx.ctx.timing.launch_available = 3364 * MIB;
    // the mock rewriter "runs" in this process; the restart needs the rewrite in the cache, which do_rewrite fills; memory left is read after it
    c.fx.mem.set_available(600 * MIB);
    // the chain reads the launch ceiling at its start: make it the phone's
    struct Launch(Arc<ibuilder_pipeline::memory::FakeMem>);
    impl ibuilder_pipeline::memory::MemSource for Launch {
        fn mem(&self) -> ibuilder_pipeline::memory::MemInfo {
            self.0.mem()
        }
    }
    let _ = Launch(c.fx.mem.clone());
    // run chain_start with a 3364 MiB ceiling by setting it, then lower it after stage 2 through the rewriter
    struct Squeeze {
        inner: Arc<MockRewriter>,
        mem: Arc<ibuilder_pipeline::memory::FakeMem>,
    }
    impl Rewriter for Squeeze {
        fn rewrite(
            &self,
            req: &RewriteRequest<'_>,
            v: &ibuilder_pipeline::View<'_>,
        ) -> ibuilder_pipeline::Result<()> {
            self.inner.rewrite(req, v)?;
            self.mem.set_available(600 * MIB); // what is left once the rewrite has run
            Ok(())
        }
    }
    c.fx.mem.set_available(3364 * MIB);
    c.fx.ctx.adapters.rewriter = Arc::new(Squeeze {
        inner: c.rw.clone(),
        mem: c.fx.mem.clone(),
    });
    let rep = run_chain(&mut c.fx.ctx);
    assert_eq!(rep.rc, RESTART_RC, "{:?}", c.fx.log.lines());
    let req = ibuilder_pipeline::timings::read_kv(&c.fx.p("gameapp.continue"));
    assert_eq!(
        (
            req.get("game").map(String::as_str),
            req.get("stage").map(String::as_str)
        ),
        (Some("Grizzy.nsp"), Some("3"))
    );
    assert_eq!(
        c.shaders.splits.load(Ordering::SeqCst),
        0,
        "stage 3 did not run in this process"
    );
    assert!(rep.result.starts_with("paused"));
    assert!(
        !c.fx.p("build_times.tsv").exists() && c.fx.p("gameapp.timing.partial").is_file(),
        "a paused build keeps its partial, not a row"
    );
    let partial = fs::read_to_string(c.fx.p("gameapp.timing.partial")).unwrap();
    assert!(
        partial.contains("rewrite_s=") && partial.contains("resumed=0"),
        "{partial}"
    );
}

#[test]
fn a_failed_rewrite_stops_the_chain_and_a_failed_assembly_does_not() {
    let mut c = chain_fixture("");
    c.fx.ctx.adapters.rewriter = Arc::new(Unwired("ibuilder-rewrite"));
    let rep = run_chain(&mut c.fx.ctx);
    assert_eq!(rep.rc, RC_FAILED);
    assert!(
        c.fx.log.contains("stage 2 FAILED")
            && c.fx.log.contains(
                "the chain stops: a framework assembled from a failed rewrite would not run"
            )
    );
    assert!(!c.fx.p("DmGameProbe.framework").exists());
    assert!(
        c.fx.p("build_times.tsv").is_file(),
        "a failed build is recorded too"
    );
    assert!(
        fs::read_to_string(c.fx.p("build_times.tsv"))
            .unwrap()
            .trim_end()
            .ends_with("\tfailed")
    );

    // the signer refuses (rc 12: no certificate in the Keychain): stage 4 fails; the chain says which, and returns 5 (it returned 0, as Python did, and the app said "Built: ready to play.")
    let mut c = chain_fixture("");
    c.fx.ctx.adapters.signer = Arc::new(MockSigner { rc: 12 });
    let rep = run_chain(&mut c.fx.ctx);
    assert_eq!(rep.rc, RC_NO_FRAMEWORK, "{:?}", c.fx.log.lines());
    assert!(
        c.fx.log.contains(
            "stage 5 NOT STARTED: [RED] the game could not be assembled or signed (stage 4: "
        ),
        "{:?}",
        c.fx.log.lines()
    );
    assert_eq!(
        c.boot.requests.lock().unwrap().len(),
        0,
        "nothing is booted"
    );
    assert!(
        !c.fx.p("gameapp.boot-only").exists() && !c.fx.p("gameapp.running").exists(),
        "no request; the run ended by itself"
    );
    assert_eq!(
        rep.status.get("assemble").map(String::as_str),
        Some("failed")
    );
    assert_eq!(rep.result, "failed (assemble)");
    assert!(
        c.fx.log.contains(
            "stage 4b sign FAILED (rc=12): no signing certificate in THIS app's Keychain"
        )
    );
    assert!(!rep.all_ok());
    assert!(
        !c.fx.p("gameapp.framework").exists(),
        "a framework that was not signed is not one to boot again"
    );
    assert!(
        c.fx.p("extract/ExeFS").exists(),
        "ExeFS stays when the build did not finish"
    );
}

#[test]
fn a_failed_shader_stage_does_not_stop_the_chain_but_is_reported_as_a_failure() {
    // G2-06-1: a failed stage 3 skips assembling/signing an unplayable framework, clears running(), and returns RC_NO_SHADER_LIBRARY
    let mut c = chain_fixture("");
    c.fx.ctx.boot_enabled = true;
    write(c.fx.ctx.docs.running(), "running\n");
    c.fx.ctx.adapters.shaders = Some(Arc::new(MockShaders {
        shaders: 5,
        fail_build: true,
        ..Default::default()
    }));
    let rep = run_chain(&mut c.fx.ctx);
    assert_eq!(
        rep.rc, RC_NO_SHADER_LIBRARY,
        "the chain ran, but the game has no library: not 0 (review r4 §4.1: the app decides on the code)"
    );
    assert!(
        rep.status["shaders"].starts_with("failed (no library: ")
            && rep.status["shaders"].contains("mock translation failure"),
        "{:?}",
        rep.status
    );
    assert_eq!(
        rep.status["assemble"], "none (no shader library)",
        "a failed stage 3 must skip stage 4 assembly"
    );
    assert_eq!(rep.result, "failed (shaders)");
    assert!(
        !rep.all_ok(),
        "a build with no library is not a successful one"
    );
    let row = fs::read_to_string(c.fx.p("build_times.tsv")).unwrap();
    assert!(
        row.lines().nth(1).unwrap().ends_with("\tfailed (shaders)"),
        "{row}"
    );
    assert!(
        c.fx.p("extract/ExeFS").exists(),
        "ExeFS is kept when the shaders are not there (the boot builds them from it)"
    );
    assert!(
        !c.fx.p("DmGameProbe.framework/DmGameProbe").exists()
            && !c.fx.p("gameapp.framework").exists(),
        "stage 4 must not assemble or stamp a framework without a shader library"
    );
    assert!(
        !c.fx.ctx.docs.running().exists(),
        "running() marker must be cleared even when stage 4 is skipped"
    );
}

#[test]
fn a_backend_of_another_chain_than_the_hosts_builds_nothing_and_says_so() {
    // the backend stamps its libraries with the chain it implements: for a host of another chain stage 3 stops by name, before the split (a library of the one chain stamped
    // with the other would be accepted by the host and read wrong)
    let mut c = chain_fixture("");
    let shaders = Arc::new(MockShaders {
        shaders: 5,
        chain: Some("ce42b3f44d72".into()),
        ..Default::default()
    });
    c.fx.ctx.adapters.shaders = Some(shaders.clone());
    let host = c.fx.ctx.cfg.get_or("shader_chain", "").to_string();
    assert!(
        !host.is_empty() && host != "ce42b3f44d72",
        "the fixture's host chain: {host}"
    );
    let rep = run_chain(&mut c.fx.ctx);
    assert_eq!(rep.rc, RC_NO_SHADER_LIBRARY);
    assert!(
        rep.status["shaders"].contains("builds shader chain ce42b3f44d72, the host expects"),
        "{:?}",
        rep.status
    );
    assert_eq!(
        shaders.splits.load(Ordering::SeqCst),
        0,
        "stopped before the split"
    );
    assert_eq!(shaders.builds.load(Ordering::SeqCst), 0);
}

#[test]
fn too_little_free_space_for_the_shaders_is_a_failure_not_none() {
    // review r3 §3.1: one of the five real failures of stage 3 (disk, no backend, split, translation, pack install)
    let mut c = chain_fixture("shader_free_gib=1000000\n");
    let rep = run_chain(&mut c.fx.ctx);
    assert_eq!(rep.rc, RC_NO_SHADER_LIBRARY);
    assert!(
        rep.status["shaders"].starts_with("failed (no library: ")
            && rep.status["shaders"].contains("free"),
        "{:?}",
        rep.status
    );
    assert!(!rep.all_ok());
    assert_eq!(rep.result, "failed (shaders)");
}

/// A backend whose build reports an image that is not there: the pack cannot be installed.
struct LostImage(MockShaders);
impl ShaderBackend for LostImage {
    fn split_version(&self) -> String {
        self.0.split_version()
    }
    fn split(
        &self,
        req: &SplitRequest<'_>,
        log: &dyn ibuilder_pipeline::log::Log,
    ) -> ibuilder_pipeline::error::Result<SplitResult> {
        self.0.split(req, log)
    }
    fn build(
        &self,
        req: &BuildRequest<'_>,
        progress: &mut dyn FnMut(&str),
    ) -> ibuilder_pipeline::error::Result<std::path::PathBuf> {
        let img = self.0.build(req, progress)?;
        fs::remove_file(&img)?;
        Ok(img)
    }
    fn live_translate(
        &self,
        req: &LiveRequest<'_>,
        log: &dyn ibuilder_pipeline::log::Log,
    ) -> ibuilder_pipeline::error::Result<LiveResult> {
        self.0.live_translate(req, log)
    }
}

#[test]
fn a_pack_that_cannot_be_installed_is_a_failure_and_leaves_no_part_folder() {
    // review r3 §3.1 + §4.6: the install fails; the old pack is still there, no `<id>.part` is left, and the run says it failed
    let mut c = chain_fixture("");
    let pack = c.fx.p(&format!("shaders/{TID}"));
    write(pack.join("b-cc0f2129e1de.img"), "OLD-LIBRARY");
    write(
        pack.join("shader_map.tsv"),
        "package\tindex\tstage\tdm_ctl_sha16\tsource\n",
    ); // no rows: built again
    c.fx.ctx.adapters.shaders = Some(Arc::new(LostImage(MockShaders {
        shaders: 5,
        ..Default::default()
    })));
    let rep = run_chain(&mut c.fx.ctx);
    assert_eq!(rep.rc, RC_NO_SHADER_LIBRARY);
    assert!(
        rep.status["shaders"].starts_with("failed (no library: ")
            && rep.status["shaders"].contains("could not be installed"),
        "{:?}",
        rep.status
    );
    assert!(!rep.all_ok());
    assert!(
        !c.fx.p(&format!("shaders/{TID}.part")).exists(),
        "the half-made pack is removed"
    );
    assert_eq!(
        fs::read_to_string(pack.join("b-cc0f2129e1de.img")).unwrap(),
        "OLD-LIBRARY",
        "the old pack is untouched"
    );
}

/// The mock backend, recording the cuts of a cache left on the drive; `lose`: the build's image is not there, so the pack cannot be installed.
struct Cuts {
    mock: MockShaders,
    lose: bool,
    cuts: std::sync::Mutex<Vec<std::path::PathBuf>>,
}
impl ShaderBackend for Cuts {
    fn split_version(&self) -> String {
        self.mock.split_version()
    }
    fn split(
        &self,
        req: &SplitRequest<'_>,
        log: &dyn ibuilder_pipeline::log::Log,
    ) -> ibuilder_pipeline::error::Result<SplitResult> {
        self.mock.split(req, log)
    }
    fn build(
        &self,
        req: &BuildRequest<'_>,
        progress: &mut dyn FnMut(&str),
    ) -> ibuilder_pipeline::error::Result<std::path::PathBuf> {
        let img = self.mock.build(req, progress)?;
        if self.lose {
            fs::remove_file(&img)?;
        }
        Ok(img)
    }
    fn compact_left_cache(&self, cas: &std::path::Path, _chain: &str) {
        self.cuts.lock().unwrap().push(cas.to_path_buf());
    }
    fn live_translate(
        &self,
        req: &LiveRequest<'_>,
        log: &dyn ibuilder_pipeline::log::Log,
    ) -> ibuilder_pipeline::error::Result<LiveResult> {
        self.mock.live_translate(req, log)
    }
}

#[test]
fn a_cache_that_stays_after_a_build_that_did_not_cut_it_is_cut_then() {
    // (cfg, the pack is lost, another game's build is paused, cuts asked for)
    for (cfg, lose, paused, want) in [
        ("", false, false, 0),                     // removed: never cut
        ("", true, false, 1),                      // the install fails: the cache stays
        ("", false, true, 1),                      // kept for the other paused build
        ("shader_cache_keep=1\n", true, false, 0), // a kept cache is cut by the build itself
    ] {
        let mut c = chain_fixture(cfg);
        if paused {
            write(c.fx.p("shaders/0100AAAA00000000.work/resume.json"), "{}");
        }
        let b = Arc::new(Cuts {
            mock: MockShaders {
                shaders: 5,
                ..Default::default()
            },
            lose,
            cuts: Default::default(),
        });
        c.fx.ctx.adapters.shaders = Some(b.clone());
        let rep = run_chain(&mut c.fx.ctx);
        assert_eq!(rep.rc == RC_OK, !lose, "{:?}", rep.status);
        let cuts = b.cuts.lock().unwrap();
        assert_eq!(cuts.len(), want, "{cfg:?} lose={lose} paused={paused}");
    }
}

#[test]
fn a_game_whose_split_finds_no_shader_is_none_and_the_run_is_ok() {
    // `none (...)` is kept for the honest case: the split read the game and found nothing to translate
    let mut c = chain_fixture("");
    c.fx.ctx.adapters.shaders = Some(Arc::new(MockShaders {
        shaders: 0,
        ..Default::default()
    }));
    let rep = run_chain(&mut c.fx.ctx);
    assert_eq!(rep.rc, RC_OK);
    assert!(
        rep.status["shaders"].starts_with("none ("),
        "{:?}",
        rep.status
    );
    assert!(rep.all_ok(), "{:?}", rep.status);
    assert_eq!(rep.result, "ok");
}

#[test]
fn a_boot_only_launch_boots_without_rerunning_stages() {
    let mut c = chain_fixture("boot_seconds=45\n");
    let rep = run_chain(&mut c.fx.ctx);
    assert!(rep.all_ok(), "{:?}", c.fx.log.lines());
    assert_eq!(c.boot.requests.lock().unwrap().len(), 0);
    assert!(!c.fx.p("gameapp.running").exists());
    // the NEXT launch (`gameapp.boot-only`) boots it without running a stage of the chain
    let calls = c.rw.calls.lock().unwrap().len();
    write(c.fx.p("gameapp.boot-only"), "boot\n");
    write(c.fx.p("gameapp.running"), "marker\nbootonly=1\n");
    let mut ctx = ibuilder_pipeline::Ctx::builder(c.fx.docs())
        .env(c.fx.env.clone())
        .log(c.fx.log.clone())
        .mem(c.fx.mem.clone())
        .adapters(c.fx.ctx.adapters.clone())
        .boot_enabled(true)
        .build();
    let p = c.fx.p("gameapp.config");
    load_config(&mut ctx, Some(&p));
    let rep2 = run_chain(&mut ctx);
    assert_eq!(rep2.rc, 0, "{:?}", c.fx.log.lines());
    assert_eq!(
        c.rw.calls.lock().unwrap().len(),
        calls,
        "boot-only runs no stage"
    );
    assert_eq!(c.boot.requests.lock().unwrap().len(), 1);
    let r = c.boot.requests.lock().unwrap()[0].clone();
    assert!(
        r.ends_with(&format!(
            "|main subsdk0 sdk|{}|45",
            c.fx.p("profile.tsv").display()
        )),
        "{r}"
    );
    assert!(
        c.fx.log
            .contains("the boot came back: interrupted-run marker cleared")
    );
    assert!(!c.fx.p("gameapp.running").exists());
    assert_eq!(
        fs::read_to_string(c.fx.p("gameapp.stage")).unwrap().trim(),
        format!("stage 5/5: {}", ibuilder_pipeline::boot::BOOT_STAGE_TEXT)
    );
    assert!(
        c.fx.env.get("DM_SAVE").is_some(),
        "the save folder the engine aborts without"
    );
    assert!(
        !c.fx.p("gameapp.boot-only").exists(),
        "consumed when the boot came back"
    );
    assert_eq!(
        fs::read_to_string(c.fx.p("build_times.tsv"))
            .unwrap()
            .lines()
            .count(),
        2,
        "a boot-only launch records no row"
    );
}

#[test]
fn a_cancelled_run_stops_between_modules() {
    let mut c = chain_fixture("");
    c.fx.ctx.cancel.store(true, Ordering::SeqCst);
    let rep = run_chain(&mut c.fx.ctx);
    assert_eq!(rep.rc, RC_CANCELLED, "{:?}", c.fx.log.lines());
    assert!(c.rw.calls.lock().unwrap().is_empty());
}

#[test]
fn no_extract_out_is_result_2() {
    let mut fx = Fx::new();
    fx.cfg("profile=/x");
    let rep = run_chain(&mut fx.ctx);
    assert_eq!(rep.rc, RC_NO_EXTRACT_OUT);
    assert!(
        fx.log
            .contains("no extract_out in the config: nothing to do")
    );
}

#[test]
fn a_continued_build_adds_to_the_killed_ones_timings() {
    let mut c = chain_fixture("");
    write(
        c.fx.p("gameapp.timing.partial"),
        "game=0100DFA027504000\ndump=Grizzy.nsp\nresumed=0\nrewrite_s=120.0\nprofile_s=0.5\n",
    );
    write(
        c.fx.p("gameapp.continue.run"),
        "game=Grizzy.nsp\nstage=3\nwhy=killed\n",
    );
    write(
        c.fx.p("gameapp.killed"),
        "game=Grizzy.nsp\nstage=stage 3/5: x\nmem=[mem:x]\n",
    );
    let rep = run_chain(&mut c.fx.ctx);
    assert!(rep.all_ok());
    assert!(
        c.fx.log
            .contains("the previous build of Grizzy.nsp was ended by iOS")
            && c.fx
                .log
                .contains("this build continues one that stopped at stage 3 (killed)")
    );
    // the killed run's partial carries the title id as `game=` and the dump as `dump=`: matched by the dump (the Python app compared the title id with the dump's name and never merged)
    let row = fs::read_to_string(c.fx.p("build_times.tsv")).unwrap();
    let cols: Vec<&str> = row.lines().nth(1).unwrap().split('\t').collect();
    assert_eq!(cols[6], "1", "resumed counts the runs: {cols:?}");
    assert!(
        cols[9].parse::<f64>().unwrap() >= 120.0,
        "the earlier run's rewrite seconds are in the row: {cols:?}"
    );
}

/// A boot-only launch (another game is played while this build waits) builds nothing, so it leaves the note the waiting build is continued with.
#[test]
fn a_boot_only_launch_leaves_the_continue_note() {
    let mut c = chain_fixture("");
    let note = "game=Grizzy.nsp\nstage=3\nwhy=memory between the rewrite and the shaders\n";
    for name in ["gameapp.continue", "gameapp.continue.run"] {
        write(c.fx.p(name), note);
    }
    write(c.fx.p("gameapp.boot-only"), "boot the framework\n");
    run_chain(&mut c.fx.ctx);
    assert!(c.fx.log.contains("stage 5 only"), "{:?}", c.fx.log.lines());
    for name in ["gameapp.continue", "gameapp.continue.run"] {
        assert_eq!(fs::read_to_string(c.fx.p(name)).unwrap(), note, "{name}");
    }
}

/// A Switch 2 reader that counts its calls and always fails: the test proves it was or was not asked.
#[derive(Default)]
struct CountingNup {
    calls: std::sync::atomic::AtomicUsize,
}
impl NupReader for CountingNup {
    fn extract_nup(
        &self,
        _v: &ibuilder_pipeline::ctx::View<'_>,
    ) -> ibuilder_pipeline::error::Result<String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(ibuilder_pipeline::error::PipelineError::Failed(
            "the reader was asked".into(),
        ))
    }
}

#[test]
fn an_empty_nup_with_its_extraction_on_disk_is_built_without_reading_it() {
    // "Optimize storage" (app patch 0073) leaves an empty file of the game's name once it is extracted; ExeFS is kept, so a rebuild works from the extraction
    let mut c = chain_fixture("");
    let nup = c.fx.p("Ocarina [0400486024DEC000][v131072].nup");
    write(&nup, "");
    // the extraction is this game's (nx_extract's RomFS.img.id)
    write(
        c.fx.p("extract/RomFS.img.id"),
        r#"{"title": "0400486024DEC000"}"#,
    );
    c.fx.set_cfg("nup", &nup.to_string_lossy());
    let reader = Arc::new(CountingNup::default());
    c.fx.ctx.adapters.nup = Some(reader.clone());
    let rep = run_chain(&mut c.fx.ctx);
    assert_eq!(rep.rc, RC_OK, "{:?}", c.fx.log.lines());
    assert_eq!(
        reader.calls.load(Ordering::SeqCst),
        0,
        "the package is not read"
    );
    assert!(
        c.fx.log
            .any(|l| l.contains("is an empty placeholder")
                && l.contains("built from them, not read")),
        "{:?}",
        c.fx.log.lines()
    );
    // without the extraction the reader is asked (and its failure stops the chain, as for any unreadable package)
    let mut c = chain_fixture("");
    fs::remove_file(c.fx.p("extract/RomFS.img")).unwrap();
    write(&nup, "");
    c.fx.set_cfg("nup", &nup.to_string_lossy());
    let reader = Arc::new(CountingNup::default());
    c.fx.ctx.adapters.nup = Some(reader.clone());
    let rep = run_chain(&mut c.fx.ctx);
    assert_ne!(rep.rc, RC_OK);
    assert_eq!(reader.calls.load(Ordering::SeqCst), 1);
    // a package with content is read as before, extraction or not
    let mut c = chain_fixture("");
    write(&nup, "NUP");
    c.fx.set_cfg("nup", &nup.to_string_lossy());
    let reader = Arc::new(CountingNup::default());
    c.fx.ctx.adapters.nup = Some(reader.clone());
    run_chain(&mut c.fx.ctx);
    assert_eq!(reader.calls.load(Ordering::SeqCst), 1);
}

/// C-1.4: an emptied file of game A whose `extract/` holds game B (a build of B stopped before it dropped ExeFS) is not built from it: B would be built and recorded under A's
/// file. A file whose name says nothing is matched through the `source.txt` its own build left; a missing file is an error, not a placeholder.
#[test]
fn an_empty_nup_is_built_from_the_extraction_only_when_it_is_that_games() {
    // extract/ holds another game
    let mut c = chain_fixture("");
    let nup = c.fx.p("Ocarina [0400486024DEC000][v131072].nup");
    write(&nup, "");
    write(
        c.fx.p("extract/RomFS.img.id"),
        r#"{"title": "0100DFA027504000"}"#,
    );
    c.fx.set_cfg("nup", &nup.to_string_lossy());
    let reader = Arc::new(CountingNup::default());
    c.fx.ctx.adapters.nup = Some(reader.clone());
    let rep = run_chain(&mut c.fx.ctx);
    assert_eq!(rep.rc, RC_FAILED, "{:?}", c.fx.log.lines());
    assert_eq!(reader.calls.load(Ordering::SeqCst), 0);
    assert!(
        c.fx.log.any(|l| l.contains("stage 1 nup FAILED")
            && l.contains("0100DFA027504000")
            && l.contains("not the one of")),
        "{:?}",
        c.fx.log.lines()
    );
    assert!(
        !c.fx.p(&format!("games/{TID}/source.txt")).exists(),
        "nothing is recorded under the wrong game"
    );
    // no title in the name: the game whose build read this file says so (games/<id>/source.txt); another file's name does not match
    for (source, ok) in [("My Game.nup", true), ("Other.nup", false)] {
        let mut c = chain_fixture("");
        let nup = c.fx.p("My Game.nup");
        write(&nup, "");
        write(
            c.fx.p("extract/RomFS.img.id"),
            r#"{"title": "0x0400486024DEC000"}"#,
        );
        write(c.fx.p("games/0400486024DEC000/source.txt"), source);
        c.fx.set_cfg("nup", &nup.to_string_lossy());
        c.fx.ctx.adapters.nup = Some(Arc::new(CountingNup::default()));
        let rep = run_chain(&mut c.fx.ctx);
        assert_eq!(rep.rc == RC_OK, ok, "{source}: {:?}", c.fx.log.lines());
    }
    // a missing file with an extraction on disk: an error, the reader is not asked and nothing is built
    let mut c = chain_fixture("");
    write(
        c.fx.p("extract/RomFS.img.id"),
        r#"{"title": "0400486024DEC000"}"#,
    );
    let gone = c.fx.p("Ocarina [0400486024DEC000][v131072].nup");
    c.fx.set_cfg("nup", &gone.to_string_lossy());
    let reader = Arc::new(CountingNup::default());
    c.fx.ctx.adapters.nup = Some(reader.clone());
    let rep = run_chain(&mut c.fx.ctx);
    assert_eq!(rep.rc, RC_FAILED, "{:?}", c.fx.log.lines());
    assert_eq!(reader.calls.load(Ordering::SeqCst), 0);
    assert!(
        c.fx.log
            .any(|l| l.contains("stage 1 nup FAILED") && l.contains("is not there")),
        "{:?}",
        c.fx.log.lines()
    );
}

#[test]
fn a_placeholder_is_an_empty_file_not_a_missing_one() {
    let fx = Fx::new();
    assert!(!nup_is_placeholder(&fx.p("none.nup")));
    write(fx.p("empty.nup"), "");
    assert!(nup_is_placeholder(&fx.p("empty.nup")));
    write(fx.p("full.nup"), "x");
    assert!(!nup_is_placeholder(&fx.p("full.nup")));
}

// ---- review r4 §4.1: a game with no shader library is not booted, not stamped, and not reported as a success -------------------------------------------

#[test]
fn a_build_with_no_shader_library_is_not_booted_here_nor_handed_to_the_next_launch() {
    let mut c = chain_fixture("boot_seconds=45\n");
    c.fx.ctx.adapters.shaders = Some(Arc::new(MockShaders {
        shaders: 5,
        fail_build: true,
        ..Default::default()
    }));
    let rep = run_chain(&mut c.fx.ctx);
    assert_eq!(rep.rc, RC_NO_SHADER_LIBRARY, "{:?}", c.fx.log.lines());
    assert_eq!(rep.result, "failed (shaders)");
    assert_eq!(
        rep.status["assemble"], "none (no shader library)",
        "G2-06-1: stage 4 is skipped when stage 3 fails"
    );
    assert_eq!(
        c.boot.requests.lock().unwrap().len(),
        0,
        "the guest is not booted"
    );
    assert!(
        !c.fx.p("gameapp.boot-only").exists(),
        "nor handed to the next launch"
    );
    assert!(
        c.fx.log
            .contains("stage 5 NOT STARTED: [RED] the game has no shader library (stage 3: failed (no library: the translation failed: mock translation failure))"),
        "{:?}",
        c.fx.log.lines()
    );
    assert!(
        !c.fx.p("gameapp.running").exists(),
        "the run ended by itself: the interrupted-run marker is cleared"
    );
    assert!(
        !c.fx.p("gameapp.framework").exists(),
        "no stamp: the app reads the game as not built"
    );
    // `none (...)` is not a failure: a game with nothing to build is stamped and boots via boot-only
    let mut c = chain_fixture("boot_seconds=45\nshader_build=0\n");
    let rep = run_chain(&mut c.fx.ctx);
    assert_eq!(rep.rc, RC_OK, "{:?}", rep.status);
    assert!(
        rep.status["shaders"].starts_with("none ("),
        "{:?}",
        rep.status
    );
    assert!(c.fx.p("gameapp.framework").exists());
    write(c.fx.p("gameapp.boot-only"), "boot\n");
    assert_eq!(ibuilder_pipeline::boot::boot_only(&mut c.fx.ctx), 0);
    assert_eq!(c.boot.requests.lock().unwrap().len(), 1);
}

#[test]
fn a_boot_only_launch_whose_shader_library_cannot_be_built_refuses_the_boot() {
    // boot.rs called build_shaders_on_device and booted whatever came back
    let mut c = chain_fixture("keep_exefs=1\n");
    let rep = run_chain(&mut c.fx.ctx);
    assert!(rep.all_ok(), "{:?}", c.fx.log.lines());
    let pack = c.fx.p(&format!("shaders/{TID}"));
    assert!(pack.join("b-cc0f2129e1de.img").is_file());
    // the library goes (removed in Files), and this launch cannot build it (too little free space)
    fs::remove_dir_all(&pack).unwrap();
    let cfg_path = c.fx.p("gameapp.config");
    let cfg = fs::read_to_string(&cfg_path).unwrap();
    write(&cfg_path, format!("{cfg}shader_free_gib=1000000\n"));
    let boot_launch = |c: &Chain| {
        write(
            c.fx.p("gameapp.boot-only"),
            "boot the framework that is already built and signed\n",
        );
        write(c.fx.p("gameapp.running"), "marker\nbootonly=1\n");
        let mut ctx = ibuilder_pipeline::Ctx::builder(c.fx.docs())
            .env(c.fx.env.clone())
            .log(c.fx.log.clone())
            .mem(c.fx.mem.clone())
            .adapters(c.fx.ctx.adapters.clone())
            .boot_enabled(true)
            .build();
        load_config(&mut ctx, Some(&c.fx.p("gameapp.config")));
        run_chain(&mut ctx)
    };
    let rep = boot_launch(&c);
    assert_eq!(rep.rc, RC_NO_SHADER_LIBRARY, "{:?}", c.fx.log.lines());
    assert!(
        rep.status["shaders"].starts_with("failed (no library: ")
            && rep.status["shaders"].contains("free"),
        "{:?}",
        rep.status
    );
    assert_eq!(rep.result, "failed (shaders)");
    assert_eq!(
        c.boot.requests.lock().unwrap().len(),
        0,
        "the guest is not booted"
    );
    assert!(c.fx.log.contains("stage 5 boot-only REFUSED: [RED] the game has no shader library and this launch could not build it"));
    assert!(
        !c.fx.p("gameapp.boot-only").exists(),
        "consumed: a later launch must not start, by itself, a boot that would be refused the same way"
    );
    assert!(
        !c.fx.p("gameapp.running").exists(),
        "the run ended by itself"
    );
    assert!(
        c.fx.p("gameapp.framework").exists(),
        "the framework is still this build's: a later tap tries the library again"
    );
    // the space is there again: the same request builds the library first, then boots
    write(&cfg_path, &cfg);
    let rep = boot_launch(&c);
    assert_eq!(rep.rc, RC_OK, "{:?}", c.fx.log.lines());
    assert_eq!(
        c.boot.requests.lock().unwrap().len(),
        1,
        "booted, with its library"
    );
    assert!(pack.join("b-cc0f2129e1de.img").is_file());
}

#[test]
fn a_pack_install_cut_short_by_a_kill_gets_its_library_back_at_the_next_start() {
    // a kill between install_pack's two renames left `<id>.old` (the previous library) and no `<id>`; the next start deleted the `.old`, the only copy, and built everything again
    let mut c = chain_fixture("");
    let old = c.fx.p(&format!("shaders/{TID}.old"));
    let part = c.fx.p(&format!("shaders/{TID}.part"));
    write(old.join("b-cc0f2129e1de.img"), "OLD-LIBRARY");
    write(
        old.join("shader_map.tsv"),
        "package\tindex\tstage\tdm_ctl_sha16\tsource\npkg0\t0\tvs\t0123456789abcdef\tx\n",
    );
    write(part.join("b-cc0f2129e1de.img"), "HALF-MADE");
    let rep = run_chain(&mut c.fx.ctx);
    assert!(rep.all_ok(), "{:?}", c.fx.log.lines());
    let pack = c.fx.p(&format!("shaders/{TID}"));
    assert_eq!(
        fs::read_to_string(pack.join("b-cc0f2129e1de.img")).unwrap(),
        "OLD-LIBRARY",
        "put back, not built again"
    );
    assert_eq!(
        c.shaders.splits.load(Ordering::SeqCst),
        0,
        "the game's shaders were not read again"
    );
    assert!(
        !old.exists() && !part.exists(),
        "nothing left beside the pack"
    );
    assert!(
        c.fx.log.contains(".old put back as "),
        "{:?}",
        c.fx.log.lines()
    );
    // an `.old` beside a pack in place is the end of an install that finished: it goes, the pack stays
    let mut c = chain_fixture("");
    write(old_of(&c).join("b-cc0f2129e1de.img"), "OLDER");
    let pack = c.fx.p(&format!("shaders/{TID}"));
    write(pack.join("b-cc0f2129e1de.img"), "NEW");
    write(
        pack.join("shader_map.tsv"),
        "package\tindex\tstage\tdm_ctl_sha16\tsource\npkg0\t0\tvs\t0123456789abcdef\tx\n",
    );
    let rep = run_chain(&mut c.fx.ctx);
    assert!(rep.all_ok());
    assert_eq!(
        fs::read_to_string(pack.join("b-cc0f2129e1de.img")).unwrap(),
        "NEW"
    );
    assert!(!old_of(&c).exists());
}

fn old_of(c: &Chain) -> std::path::PathBuf {
    c.fx.p(&format!("shaders/{TID}.old"))
}

#[test]
fn the_timings_row_and_the_game_icon_do_not_use_a_fixed_temporary_name() {
    // review r4 §4.1: `build_times.tsv.tmp` and `icon.jpg.tmp` were fixed names shared by every writer; a folder in their place (what no write can go into) now changes nothing
    let mut c = chain_fixture("");
    fs::create_dir_all(c.fx.p("build_times.tsv.tmp")).unwrap();
    fs::create_dir_all(c.fx.p(&format!("games/{TID}/icon.jpg.tmp"))).unwrap();
    let rep = run_chain(&mut c.fx.ctx);
    assert!(rep.all_ok(), "{:?}", c.fx.log.lines());
    assert!(
        !c.fx.log.contains("build times: not recorded"),
        "{:?}",
        c.fx.log.lines()
    );
    assert_eq!(
        fs::read_to_string(c.fx.p("build_times.tsv"))
            .unwrap()
            .lines()
            .count(),
        2
    );
    assert_eq!(
        fs::read_to_string(c.fx.p(&format!("games/{TID}/icon.jpg"))).unwrap(),
        "JPEG"
    );
    let tmp_left = fs::read_dir(c.fx.docs())
        .unwrap()
        .flatten()
        .filter(|e| {
            e.file_name().to_string_lossy().ends_with(".tmp")
                && e.file_name() != "build_times.tsv.tmp"
        })
        .count();
    assert_eq!(tmp_left, 0, "no temporary file left behind");
}

#[test]
fn a_build_that_fails_at_stage_4_and_at_stage_3_returns_no_framework() {
    // G2-06-1: when stage 3 fails, stage 4 is skipped so the run reports RC_NO_SHADER_LIBRARY (4)
    let mut c = chain_fixture("");
    c.fx.ctx.adapters.signer = Arc::new(MockSigner { rc: 12 });
    c.fx.ctx.adapters.shaders = Some(Arc::new(MockShaders {
        shaders: 5,
        fail_build: true,
        ..Default::default()
    }));
    let rep = run_chain(&mut c.fx.ctx);
    assert_eq!(rep.rc, RC_NO_SHADER_LIBRARY, "{:?}", rep.status);
    assert_eq!(rep.result, "failed (shaders)");
    assert_eq!(rep.status["assemble"], "none (no shader library)");
    assert!(rep.status["shaders"].starts_with("failed (no library: "));
    assert!(!rep.all_ok());
    assert!(!c.fx.p("gameapp.framework").exists());
    // the codes are distinct from every other the chain returns
    let codes = [
        RC_OK,
        RC_FAILED,
        RC_NO_EXTRACT_OUT,
        RC_NOTHING_TO_BOOT,
        RC_NO_SHADER_LIBRARY,
        RC_NO_FRAMEWORK,
        RESTART_RC,
        RC_CANCELLED,
        RC_PAUSED,
    ];
    let mut sorted = codes.to_vec();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), codes.len(), "{codes:?}");
}

// ---- export without a .p12: stage 4b signs ad hoc when this install has no identity ------------------------------------------------------------------

#[test]
fn the_ad_hoc_fallback_is_for_no_identity_only() {
    use ibuilder_pipeline::assemble::adhoc_fallback;
    for rc in [10, 12, 13] {
        assert!(adhoc_fallback(rc), "rc {rc}: no identity on this install");
    }
    for rc in [0, 11, 14, 15, 20, 1, -1] {
        assert!(!adhoc_fallback(rc), "rc {rc}: not a missing identity");
    }
}

#[test]
fn no_identity_signs_ad_hoc_stamps_export_only_and_boots_nothing() {
    for rc in [10, 12, 13] {
        let mut c = chain_fixture("boot_seconds=45\n");
        let signer = Arc::new(MockAdhocSigner {
            rc,
            ..Default::default()
        });
        c.fx.ctx.adapters.signer = signer.clone();
        let rep = run_chain(&mut c.fx.ctx);
        assert_eq!(rep.rc, RC_OK, "rc {rc}: {:?}", c.fx.log.lines());
        assert!(rep.all_ok(), "{:?}", rep.status);
        assert_eq!(signer.adhoc_calls.load(Ordering::SeqCst), 1);
        let stamp = fs::read_to_string(c.fx.p("gameapp.framework")).unwrap();
        assert!(stamp.ends_with("\nsignature=adhoc-export\n"), "{stamp}");
        assert!(
            ibuilder_pipeline::state::parse_framework_stamp(Some(&stamp))
                .unwrap()
                .export_only
        );
        let fw = fs::read(c.fx.p("DmGameProbe.framework/DmGameProbe")).unwrap();
        assert!(fw.ends_with(b"MOCK-ADHOC-SIGNATURE\n"));
        assert!(c.fx.log.contains("stage 4b no signing identity here"));
        assert!(c.fx.log.contains("stage 4b sign ad hoc rc=0"));
        assert!(
            c.fx.log
                .contains("stage 5 NOT STARTED: the framework is signed ad hoc for export only"),
            "{:?}",
            c.fx.log.lines()
        );
        assert_eq!(c.boot.requests.lock().unwrap().len(), 0, "never dlopen'd");
        assert!(!c.fx.p("gameapp.running").exists());
    }
}

#[test]
fn a_broken_certificate_still_fails_and_an_identity_signs_as_before() {
    for rc in [11, 14, 20] {
        let mut c = chain_fixture("");
        let signer = Arc::new(MockAdhocSigner {
            rc,
            ..Default::default()
        });
        c.fx.ctx.adapters.signer = signer.clone();
        let rep = run_chain(&mut c.fx.ctx);
        assert_eq!(rep.rc, RC_NO_FRAMEWORK, "rc {rc}");
        assert_eq!(signer.adhoc_calls.load(Ordering::SeqCst), 0);
        assert!(!c.fx.p("gameapp.framework").exists());
    }
    // the ad hoc signature itself refused: the build fails, and says both
    let mut c = chain_fixture("");
    c.fx.ctx.adapters.signer = Arc::new(MockAdhocSigner {
        rc: 12,
        adhoc_rc: 20,
        ..Default::default()
    });
    let rep = run_chain(&mut c.fx.ctx);
    assert_eq!(rep.rc, RC_NO_FRAMEWORK);
    assert!(
        c.fx.log
            .contains("the ad hoc signature (export only) failed too")
    );
    assert!(!c.fx.p("gameapp.framework").exists());
    // with an identity: the ad hoc mode is never called and the stamp has its four lines, as before, then the engine's lines (`previous_engine`: `shader_chain=` when the
    // config names one, `hyper_abi=`)
    let mut c = chain_fixture("");
    let signer = Arc::new(MockAdhocSigner::default());
    c.fx.ctx.adapters.signer = signer.clone();
    let rep = run_chain(&mut c.fx.ctx);
    assert_eq!(rep.rc, RC_OK);
    assert_eq!(signer.adhoc_calls.load(Ordering::SeqCst), 0);
    let stamp = fs::read_to_string(c.fx.p("gameapp.framework")).unwrap();
    let engine_line = |l: &str| l.starts_with("shader_chain=") || l.starts_with("hyper_abi=");
    assert_eq!(
        stamp.lines().filter(|l| !engine_line(l)).count(),
        4,
        "{stamp}"
    );
    assert!(
        stamp.ends_with(&format!(
            "hyper_abi={}\n",
            ibuilder_pipeline::previous_engine::HYPER_ABI_VERSION
        )),
        "{stamp}"
    );
    assert!(!stamp.contains("signature="));
    assert!(!c.fx.log.contains("sign ad hoc"));
    assert_eq!(
        ibuilder_pipeline::markers::framework_stamp_text("B1", "", "G.nsp", "T", "c", false),
        "app_build=B1\ngame=G.nsp\nbuilt=T\ncontent=c\n",
        "the stamp of a signed framework is byte for byte what it was"
    );
    assert_eq!(
        ibuilder_pipeline::markers::framework_stamp_text("B1", "", "G.nsp", "T", "c", true),
        "app_build=B1\ngame=G.nsp\nbuilt=T\ncontent=c\nsignature=adhoc-export\n"
    );
    assert_eq!(
        ibuilder_pipeline::markers::framework_stamp_text("B1", "F1", "G.nsp", "T", "c", true),
        "app_build=B1\nframework_id=F1\ngame=G.nsp\nbuilt=T\ncontent=c\nsignature=adhoc-export\n",
        "the framework id follows the build id"
    );
}

#[test]
fn a_boot_only_launch_refuses_an_export_only_framework() {
    let mut c = chain_fixture("");
    c.fx.ctx.adapters.signer = Arc::new(MockAdhocSigner {
        rc: 12,
        ..Default::default()
    });
    assert_eq!(run_chain(&mut c.fx.ctx).rc, RC_OK);
    write(c.fx.p("gameapp.boot-only"), "boot the framework\n");
    let mut ctx = ibuilder_pipeline::Ctx::builder(c.fx.docs())
        .env(c.fx.env.clone())
        .log(c.fx.log.clone())
        .mem(c.fx.mem.clone())
        .adapters(c.fx.ctx.adapters.clone())
        .boot_enabled(true)
        .build();
    let p = c.fx.p("gameapp.config");
    load_config(&mut ctx, Some(&p));
    let rep = run_chain(&mut ctx);
    assert_eq!(rep.rc, RC_NOTHING_TO_BOOT, "{:?}", c.fx.log.lines());
    assert_eq!(c.boot.requests.lock().unwrap().len(), 0);
    assert!(
        !c.fx.p("gameapp.boot-only").exists(),
        "the request is consumed: it can never be honoured"
    );
    assert!(c.fx.log.contains("signed ad hoc for export only"));
}

// ---- GPUs without BC textures: every boot decodes them on the CPU --------------------------------------------------------------------------------------

#[test]
fn a_gpu_without_bc_boots_with_tex_bc_cpu_and_a_gpu_with_them_is_unchanged() {
    use ibuilder_pipeline::boot::{BC_CPU_ENV, BC_CPU_LINE, boot_only};
    let boot_after = |c: &mut Chain| {
        assert!(run_chain(&mut c.fx.ctx).all_ok());
        write(c.fx.p("gameapp.boot-only"), "boot\n");
        assert_eq!(boot_only(&mut c.fx.ctx), 0, "{:?}", c.fx.log.lines());
        assert_eq!(c.boot.requests.lock().unwrap().len(), 1);
    };
    let mut with = chain_fixture("boot_seconds=45\n");
    boot_after(&mut with);
    assert_eq!(with.fx.env.get(BC_CPU_ENV), None, "a BC GPU: no switch");
    assert!(!with.fx.log.contains(BC_CPU_LINE));
    let mut without = chain_fixture("boot_seconds=45\n");
    without.fx.ctx.gpu_without_bc = true;
    boot_after(&mut without);
    assert_eq!(without.fx.env.get(BC_CPU_ENV).as_deref(), Some("1"));
    assert_eq!(
        without
            .fx
            .log
            .lines()
            .iter()
            .filter(|l| l.as_str() == BC_CPU_LINE)
            .count(),
        1,
        "one line"
    );
    assert_eq!(
        fs::read(with.fx.p("profile.tsv")).unwrap(),
        fs::read(without.fx.p("profile.tsv")).unwrap(),
        "the profile is the same: the switch is the boot's environment only"
    );
    // a 0 from env.txt (or anything else) cannot stop it: the host would stop at the first BC texture
    let mut forced = chain_fixture("boot_seconds=45\n");
    forced.fx.env.set(BC_CPU_ENV, "0");
    forced.fx.ctx.gpu_without_bc = true;
    boot_after(&mut forced);
    assert_eq!(forced.fx.env.get(BC_CPU_ENV).as_deref(), Some("1"));
}

/// A backend whose split counts every copy of a shader (40) while the build makes the distinct ones, and with a GL / Vulkan layer that answers as told.
struct LayerBackend {
    mock: MockShaders,
    layer: Option<Result<bool, &'static str>>,
    layers: std::sync::atomic::AtomicUsize,
    named: std::sync::Mutex<Option<&'static str>>,
    version: std::sync::Mutex<&'static str>,
    /// a Vulkan game that makes its shaders while it runs: as many as its capture folder holds
    runtime: bool,
}
impl LayerBackend {
    fn new(shaders: usize, layer: Option<Result<bool, &'static str>>) -> Arc<LayerBackend> {
        Arc::new(LayerBackend {
            mock: MockShaders {
                shaders,
                ..Default::default()
            },
            layer,
            layers: Default::default(),
            named: Default::default(),
            version: std::sync::Mutex::new("lv"),
            runtime: false,
        })
    }
}
impl ShaderBackend for LayerBackend {
    fn split_version(&self) -> String {
        self.mock.split_version()
    }
    fn split(
        &self,
        req: &SplitRequest<'_>,
        log: &dyn ibuilder_pipeline::log::Log,
    ) -> ibuilder_pipeline::error::Result<SplitResult> {
        let r = self.mock.split(req, log)?;
        Ok(SplitResult {
            shaders: r.shaders * 8,
            ..r
        })
    }
    fn build(
        &self,
        req: &BuildRequest<'_>,
        progress: &mut dyn FnMut(&str),
    ) -> ibuilder_pipeline::error::Result<std::path::PathBuf> {
        let r = self.mock.build(req, progress);
        progress("compiling RT library: 0/2 shaders");
        r
    }
    fn live_translate(
        &self,
        req: &LiveRequest<'_>,
        log: &dyn ibuilder_pipeline::log::Log,
    ) -> ibuilder_pipeline::error::Result<LiveResult> {
        self.mock.live_translate(req, log)
    }
    fn layer_version(&self) -> String {
        if self.layer.is_some() {
            self.version.lock().unwrap().to_string()
        } else {
            "-".into()
        }
    }
    fn build_layer(
        &self,
        req: &LayerRequest<'_>,
        _log: &dyn ibuilder_pipeline::log::Log,
    ) -> ibuilder_pipeline::error::Result<Option<LayerResult>> {
        self.layers.fetch_add(1, Ordering::SeqCst);
        *self.named.lock().unwrap() = req.named;
        match self.layer {
            Some(Ok(true)) => {
                let n = match req.vk_capture {
                    _ if !self.runtime => 1,
                    Some(d) => fs::read_dir(d)?.count(),
                    None => 0,
                };
                write(
                    req.out_dir.join("vk/vk_shaders.tsv"),
                    format!("# table\n{}", "k\tvert\n".repeat(n)),
                );
                Ok(Some(LayerResult {
                    api: "vk".into(),
                    shaders: n,
                    ..Default::default()
                }))
            }
            Some(Err(why)) => Err(ibuilder_pipeline::error::PipelineError::failed(why)),
            _ => Ok(None),
        }
    }
}

/// C-2.16: pack.txt counts the shaders of the library, not every copy the split met.
#[test]
fn the_pack_says_how_many_shaders_were_built() {
    let mut c = chain_fixture("");
    c.fx.ctx.adapters.shaders = Some(LayerBackend::new(5, None));
    let rep = run_chain(&mut c.fx.ctx);
    assert!(rep.all_ok(), "{:?}", c.fx.log.lines());
    let t = fs::read_to_string(c.fx.p(&format!("shaders/{TID}/pack.txt"))).unwrap();
    assert!(t.contains("\nshaders\t5\n"), "{t}");
}

/// C-5.21: a GL / Vulkan library that could not be made is a failed build, not « nothing to build ».
#[test]
fn a_layer_library_that_fails_is_a_failed_build() {
    let mut c = chain_fixture("");
    c.fx.ctx.adapters.shaders = Some(LayerBackend::new(0, Some(Err("glslang refused"))));
    let rep = run_chain(&mut c.fx.ctx);
    assert_eq!(rep.rc, RC_NO_SHADER_LIBRARY, "{:?}", rep.status);
    assert!(rep.status["shaders"].contains("glslang refused"));
    assert!(!c.fx.p("gameapp.framework").exists(), "not « ready »");
    assert!(
        !c.fx.p(&format!("shaders/{TID}.none")).exists(),
        "the next build tries again"
    );
    // a backend that finds no such shader either: nothing to build, as before
    let mut c = chain_fixture("");
    c.fx.ctx.adapters.shaders = Some(LayerBackend::new(0, Some(Ok(false))));
    assert_eq!(run_chain(&mut c.fx.ctx).rc, RC_OK);
}

/// C2-C-2.12, stages 3 to 4: a rebuild whose framework cannot be made (here: not signed) leaves the game the library its kept framework is played with; the new one waits, serves the next
/// build, which translates nothing, and takes the old one's place with the framework it was made for.
#[test]
fn the_new_library_takes_its_place_with_the_framework() {
    use ibuilder_pipeline::shaders::{ensure_shaders_for_boot, shaders_will_build};
    const NEW: &str = "b-cc0f2129e1de.img";
    // (the library the game has, what the rebuild makes: a library, or « no shader »)
    for (old, shaders) in [(NEW, 5), ("b-19d183a2b462.img", 5), (NEW, 0), ("", 5)] {
        let mut c = chain_fixture("keep_exefs=1\n");
        let pack = c.fx.p(&format!("shaders/{TID}"));
        let staged = c.fx.p(&format!("shaders/{TID}.work/staged"));
        let marker = c.fx.p(&format!("shaders/{TID}.none"));
        if old.is_empty() {
            write(&marker, "the split found 0 shaders\ndlc -\nsplit older\n");
        } else {
            write(pack.join(old), "OLD");
            write(pack.join("shader_map.tsv"), rows(3));
            write(
                pack.join("pack.txt"),
                "made\ton this device\nsplit\tolder\n",
            );
        }
        let mock = Arc::new(MockShaders {
            shaders,
            ..Default::default()
        });
        c.fx.ctx.adapters.shaders = Some(mock.clone());
        c.fx.ctx.adapters.signer = Arc::new(MockSigner { rc: 12 });
        let before = ibuilder_pipeline::testutil::tree_listing(&pack);
        let rep = run_chain(&mut c.fx.ctx);
        assert_eq!(rep.rc, RC_NO_FRAMEWORK, "{:?}", c.fx.log.lines());
        assert_eq!(
            ibuilder_pipeline::testutil::tree_listing(&pack),
            before,
            "{old} {shaders}"
        );
        assert_eq!(marker.exists(), old.is_empty());
        assert!(staged.is_dir());
        if old == NEW {
            // « Jouer » on the kept game meanwhile: its own library, and the other one still waits
            let r = ensure_shaders_for_boot(&mut c.fx.ctx).unwrap();
            assert_eq!(r.as_deref(), Some(pack.as_path()));
            assert!(staged.is_dir());
        }
        // the certificate is there: the build again
        let (splits, builds) = (
            mock.splits.load(Ordering::SeqCst),
            mock.builds.load(Ordering::SeqCst),
        );
        assert_eq!(shaders_will_build(&c.fx.ctx), shaders == 0);
        c.fx.ctx.adapters.signer = Arc::new(MockSigner { rc: 0 });
        write(c.fx.p("gameapp.running"), "marker");
        let rep = run_chain(&mut c.fx.ctx);
        assert_eq!(rep.rc, RC_OK, "{:?}", c.fx.log.lines());
        assert!(c.fx.p("gameapp.framework").is_file());
        assert!(!staged.exists() && !staged.parent().unwrap().exists());
        assert_eq!(mock.builds.load(Ordering::SeqCst), builds);
        if shaders == 0 {
            assert!(marker.is_file() && !pack.exists());
        } else {
            assert_eq!(mock.splits.load(Ordering::SeqCst), splits, "not read again");
            assert!(!marker.exists());
            assert_eq!(
                fs::read_to_string(pack.join(NEW)).unwrap(),
                "MOCK-IMAGE",
                "{old}"
            );
            assert!(old == NEW || old.is_empty() || !pack.join(old).exists());
        }
        assert!(!shaders_will_build(&c.fx.ctx));
    }
}

/// C2-C-1.20: Super Mario Galaxy's files hold no SPIR-V, it makes its shaders while it runs. Its first build succeeds with an empty library, the boot captures (the folder is there, whatever
/// the profile carries), and the next build translates what was captured.
#[test]
fn a_vulkan_game_that_makes_its_shaders_is_built_booted_and_built_again_from_its_captures() {
    use ibuilder_pipeline::shaders::{build_shaders, ensure_shaders_for_boot, shaders_will_build};
    let mut c = chain_fixture("keep_exefs=1\n");
    let mut b = LayerBackend::new(0, Some(Ok(true)));
    Arc::get_mut(&mut b).unwrap().runtime = true;
    c.fx.ctx.adapters.shaders = Some(b.clone());
    let rep = run_chain(&mut c.fx.ctx);
    assert_eq!(rep.rc, RC_OK, "{:?}", c.fx.log.lines());
    assert!(rep.all_ok() && c.fx.p("gameapp.framework").is_file());
    let pack = c.fx.p(&format!("shaders/{TID}"));
    assert_eq!(ibuilder_pipeline::layers::layer_of(&pack), Some("vk"));
    assert!(!c.fx.p(&format!("shaders/{TID}.none")).exists());
    assert_eq!(
        ensure_shaders_for_boot(&mut c.fx.ctx).unwrap().as_deref(),
        Some(pack.as_path())
    );
    ibuilder_pipeline::profile::set_game_env(&c.fx.ctx);
    let captures = c.fx.p(&format!("games/{TID}/vk_capture"));
    assert_eq!(
        c.fx.env.get("DM_VK_CAPTURE").as_deref(),
        Some(captures.to_string_lossy().as_ref())
    );
    let made = b.layers.load(Ordering::SeqCst);
    assert!(!shaders_will_build(&c.fx.ctx), "nothing captured yet");
    write(captures.join("0011223344556677.spv"), "spirv");
    assert!(shaders_will_build(&c.fx.ctx));
    build_shaders(&mut c.fx.ctx).unwrap().expect("a library");
    assert_eq!(b.layers.load(Ordering::SeqCst), made + 1);
    let table = fs::read_to_string(pack.join("vk/vk_shaders.tsv")).unwrap();
    assert_eq!(table.lines().filter(|l| !l.starts_with('#')).count(), 1);
    assert!(!shaders_will_build(&c.fx.ctx));
}

/// C-4.5 and C-5.10: `graphics vulkan` in the profile goes to the layer whatever NVN shaders the game carries, replaces the NVN library an earlier app made, and a collection's
/// layer pack is not made again at the next build.
#[test]
fn a_profile_that_names_vulkan_gets_the_layer_library_once() {
    use ibuilder_pipeline::shaders::{build_shaders, ensure_shaders_for_boot, shaders_will_build};
    let mut c = chain_fixture("");
    let docs = c.fx.docs().to_path_buf();
    let table = docs.join(format!("profile-derived/{TID}/game.tsv"));
    let rows = format!("title_id\t{TID}\nmodules\tmain subsdk0 sdk\n");
    write(&table, &rows);
    c.fx.profile(&format!("title_id\t{TID}\n"));
    write(docs.join("extract/romfs_programs/1.img"), "sibling");
    let b = LayerBackend::new(5, Some(Ok(true)));
    c.fx.ctx.adapters.shaders = Some(b.clone());
    // no `graphics` row: the NVN split, as ever
    build_shaders(&mut c.fx.ctx).unwrap().expect("a library");
    assert_eq!(b.mock.splits.load(Ordering::SeqCst), 1);
    assert!(!shaders_will_build(&c.fx.ctx));

    write(&table, format!("{rows}graphics\tvulkan\n"));
    assert!(shaders_will_build(&c.fx.ctx));
    let pack = build_shaders(&mut c.fx.ctx).unwrap().expect("a library");
    assert_eq!(ibuilder_pipeline::layers::layer_of(&pack), Some("vk"));
    assert!(!pack.join("b-cc0f2129e1de.img").exists());
    assert_eq!(b.mock.splits.load(Ordering::SeqCst), 1, "not split again");

    assert!(!shaders_will_build(&c.fx.ctx), "{:?}", c.fx.log.lines());
    build_shaders(&mut c.fx.ctx).unwrap().expect("still there");
    assert_eq!(b.layers.load(Ordering::SeqCst), 1, "made once");
    assert_eq!(*b.named.lock().unwrap(), Some("vk"), "the layer to make");

    // an app update with other layer sources: the installed game boots (its ExeFS is gone), and a build makes the library again
    *b.version.lock().unwrap() = "lv2";
    let exefs = docs.join("extract/ExeFS");
    fs::rename(&exefs, docs.join("away")).unwrap();
    assert_eq!(
        ensure_shaders_for_boot(&mut c.fx.ctx).unwrap().as_deref(),
        Some(pack.as_path())
    );
    assert_eq!(b.layers.load(Ordering::SeqCst), 1);
    fs::rename(docs.join("away"), &exefs).unwrap();
    assert!(shaders_will_build(&c.fx.ctx));
    build_shaders(&mut c.fx.ctx).unwrap().expect("a library");
    assert_eq!(b.layers.load(Ordering::SeqCst), 2);

    // a corrected profile names the other layer: the library of the first is not the game's
    write(&table, format!("{rows}graphics\tgl\n"));
    assert!(shaders_will_build(&c.fx.ctx));
    build_shaders(&mut c.fx.ctx).unwrap().expect("a library");
    assert_eq!(*b.named.lock().unwrap(), Some("gl"));

    // « no shader », said before the profile named a layer, does not hold any more
    fs::remove_dir_all(&pack).unwrap();
    write(&table, &rows);
    c.fx.ctx.adapters.shaders = Some(LayerBackend::new(0, Some(Ok(false))));
    assert!(build_shaders(&mut c.fx.ctx).unwrap().is_none());
    assert!(!shaders_will_build(&c.fx.ctx));
    write(&table, format!("{rows}graphics\tvulkan\n"));
    c.fx.ctx.adapters.shaders = Some(b.clone());
    assert!(shaders_will_build(&c.fx.ctx));
    assert!(build_shaders(&mut c.fx.ctx).unwrap().is_some());
}
