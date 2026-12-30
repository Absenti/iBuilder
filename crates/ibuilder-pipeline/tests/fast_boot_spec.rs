//! Fast-boot partial packs (`fast_boot_shaders`, off by default): the build writes a PARTIAL library first and the next build completes it.
//!
//! * `pack.txt` says `partial 1` because the build SAID it kept a subset (its `fast_boot.tsv`), not because one map file is smaller than another;
//! * the next build of that game does not find "a library of its chain: nothing to build": it completes the pack, with fast boot off, and says so;
//! * fast boot keeps the translation cache and the split (as `shader_cache_keep=1` does), which the completion reads;
//! * what shaped the library (`shader_minify`, the image's shared ranges) is recorded in `pack.txt`;
//! * a build that refuses to start for lack of space takes nothing away.

mod common;

use common::*;
use ibuilder_pipeline::adapters::*;
use ibuilder_pipeline::shaders::*;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const STID: &str = "0100BBBB00000000";
const CHAIN: &str = "cc0f2129e1de";

/// the pipeline's switches are process-wide cells: the tests of this file run one at a time
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// A backend whose `build` writes a library and, when `partial`, the marker a fast-boot build leaves; it records the fast-boot state the build ran under
#[derive(Default)]
struct Stub {
    builds: AtomicUsize,
    partial: bool,
    /// the build refuses for lack of space, as `ibuilder_shaderbuild::build` does
    no_space: bool,
    /// `(fast boot mode, complete_partial, cache kept)` seen by each build
    seen: Mutex<Vec<(u8, bool, bool)>>,
}

impl ShaderBackend for Stub {
    fn split_version(&self) -> String {
        "stubsplit".into()
    }
    fn split(
        &self,
        req: &SplitRequest<'_>,
        _log: &dyn ibuilder_pipeline::log::Log,
    ) -> ibuilder_pipeline::Result<SplitResult> {
        fs::create_dir_all(req.pkg_dir)?;
        fs::create_dir_all(req.tables_dir)?;
        fs::write(req.pkg_dir.join("ps_a.bin"), b"x")?;
        fs::write(req.tables_dir.join("shader_map.tsv"), rows(100))?;
        for t in ["shader_facts.tsv", "shader_pairs.tsv", "pso_pairs.tsv"] {
            fs::write(req.tables_dir.join(t), "#\n")?;
        }
        Ok(SplitResult {
            shaders: 100,
            jobs_reused: 0,
            jobs_ran: 1,
        })
    }
    fn build(
        &self,
        req: &BuildRequest<'_>,
        _p: &mut dyn FnMut(&str),
    ) -> ibuilder_pipeline::Result<PathBuf> {
        self.builds.fetch_add(1, Ordering::SeqCst);
        if self.no_space {
            return Err(ibuilder_pipeline::PipelineError::failed(format!(
                "{NO_SPACE} 30.1 GB free, the shaders of this game need about 40.0 GB"
            )));
        }
        self.seen.lock().unwrap().push((
            ibuilder_pipeline::shaderpack::fast_boot_mode(),
            ibuilder_pipeline::shaderpack::complete_partial(),
            ibuilder_pipeline::shaderpack::cache_keep(),
        ));
        let built = req.out_dir.join("_work/profile").join(req.game_id);
        fs::create_dir_all(&built)?;
        if self.partial {
            // a subset of the map: what `ibuilder_shaderbuild::build` leaves when fast boot selected one
            fs::write(built.join("shader_map.tsv"), rows(40))?;
            fs::write(
                built.join(FAST_BOOT_MARKER),
                "mode\tSeenAndCore\nbuilt\t40\ntotal\t100\n",
            )?;
        }
        let img = req.out_dir.join(format!("b-{}.img", req.chain));
        fs::write(
            &img,
            library_image(ibuilder_pipeline::shaderpack::lib_pack()),
        )?;
        Ok(img)
    }
    fn live_translate(
        &self,
        _r: &LiveRequest<'_>,
        _l: &dyn ibuilder_pipeline::log::Log,
    ) -> ibuilder_pipeline::Result<LiveResult> {
        Ok(LiveResult::default())
    }
}

fn with_stub(fx: &mut Fx, partial: bool) -> Arc<Stub> {
    let s = Arc::new(Stub {
        partial,
        ..Default::default()
    });
    fx.ctx.adapters.shaders = Some(s.clone());
    s
}

fn pack_txt(fx: &Fx) -> String {
    fs::read_to_string(fx.p(&format!("shaders/{STID}/pack.txt"))).unwrap()
}

/// Alan Wake Remastered built by 0.2.6: 23 shaders found, 444 in the list of what the game draws with, and nothing said it before the black screen.
#[test]
fn a_build_far_below_what_the_game_is_known_to_use_says_so() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    let mut fx = Fx::stage3(STID, CHAIN);
    let list = |fx: &Fx, n: usize| {
        let rows: String = (0..n).map(|i| format!("S\t{i:016x}_b\t0\n")).collect();
        write(
            fx.p(&format!("profile-derived/{STID}/pso_manifest.tsv")),
            rows,
        );
    };
    list(&fx, 201); // the stub finds 100
    with_stub(&mut fx, false);
    build_shaders_on_device(&mut fx.ctx).expect("a library, all the same");
    assert!(pack_txt(&fx).contains("too_few_shaders\t100 201\n"));
    assert!(
        fx.log
            .contains("only 100 shaders found, and the game is known to use at least 201"),
        "{:?}",
        fx.log.lines()
    );
    // a build that finds enough leaves the row out
    fs::remove_dir_all(fx.p(&format!("shaders/{STID}"))).unwrap();
    list(&fx, 200);
    build_shaders_on_device(&mut fx.ctx).expect("a library");
    assert!(!pack_txt(&fx).contains("too_few_shaders"));
}

#[test]
fn a_fast_boot_build_is_partial_by_its_own_word_and_the_next_build_completes_it() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    let mut fx = Fx::stage3(STID, CHAIN);
    write(fx.ctx.docs.app_settings(), "fast_boot_shaders\t1\n");
    // first build: fast boot. The cache is kept although `shader_cache_keep` is off (the completion needs it)
    let first = with_stub(&mut fx, true);
    build_shaders_on_device(&mut fx.ctx).expect("a library");
    assert_eq!(first.seen.lock().unwrap().as_slice(), [(1, false, true)]);
    let t = pack_txt(&fx);
    assert!(
        t.contains("partial\t1\n")
            && t.contains("fast_boot_built\t40\n")
            && t.contains("fast_boot_total\t100\n")
            && t.contains("fast_boot_mode\tSeenAndCore\n"),
        "{t}"
    );
    assert!(
        fx.log
            .contains("the translation cache and the split are kept"),
        "{:?}",
        fx.log.lines()
    );
    assert!(
        fx.p(&format!("shaders/{STID}.work/kept.split")).is_file(),
        "the split is kept for the completion"
    );
    let pack = fx.p(&format!("shaders/{STID}"));
    assert_eq!(
        partial_pack(&pack),
        Some(("40".to_string(), "100".to_string()))
    );

    // that build paused before its framework: the one that goes on takes the partial library as it is, and does not translate the whole game
    let work = fx.p(&format!("shaders/{STID}.work"));
    fs::rename(work.join("kept.split"), work.join("paused.after.library")).unwrap();
    write(work.join("paused.after.library"), "kept\n");
    write(work.join("stopped.by.user"), "pause\n");
    let resumed = with_stub(&mut fx, false);
    build_shaders_on_device(&mut fx.ctx).expect("a library");
    assert_eq!(resumed.builds.load(Ordering::SeqCst), 0);
    assert!(partial_pack(&pack).is_some());
    assert!(work.join("kept.split").is_file() && !work.join("paused.after.library").exists());

    // second build: the pack is partial, so it is not "already built": it completes it, with fast boot off
    fx.log.clear();
    let second = with_stub(&mut fx, false);
    build_shaders_on_device(&mut fx.ctx).expect("a library");
    assert_eq!(
        second.builds.load(Ordering::SeqCst),
        1,
        "{:?}",
        fx.log.lines()
    );
    assert_eq!(
        second.seen.lock().unwrap().as_slice(),
        [(0, true, true)],
        "every shader: fast boot is off while a partial pack is completed"
    );
    assert!(
        fx.log
            .contains("fast-boot PARTIAL library (40 of 100 shaders")
            && fx.log.contains("this build completes it"),
        "{:?}",
        fx.log.lines()
    );
    assert!(!fx.log.contains("already holds a library"));
    assert!(
        !pack_txt(&fx).contains("partial"),
        "complete now: {}",
        pack_txt(&fx)
    );
    assert_eq!(partial_pack(&pack), None);

    // third: complete, so nothing to build
    fx.log.clear();
    let third = with_stub(&mut fx, false);
    build_shaders_on_device(&mut fx.ctx).expect("a library");
    assert_eq!(
        third.builds.load(Ordering::SeqCst),
        0,
        "{:?} {:?}",
        fx.log.lines(),
        fs::read_dir(&pack)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect::<Vec<_>>()
    );
    assert!(
        fx.log.contains("already holds a library"),
        "{:?}",
        fx.log.lines()
    );
}

#[test]
fn partial_comes_from_the_builds_word_not_from_the_size_of_the_maps() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    // a build whose map is smaller than the profile's full one, with no marker (the profile's table is bigger for another reason): not partial
    let mut fx = Fx::stage3(STID, CHAIN);
    let stub = with_stub(&mut fx, false);
    struct Smaller(Arc<Stub>);
    impl ShaderBackend for Smaller {
        fn split_version(&self) -> String {
            self.0.split_version()
        }
        fn split(
            &self,
            r: &SplitRequest<'_>,
            l: &dyn ibuilder_pipeline::log::Log,
        ) -> ibuilder_pipeline::Result<SplitResult> {
            self.0.split(r, l)
        }
        fn build(
            &self,
            req: &BuildRequest<'_>,
            p: &mut dyn FnMut(&str),
        ) -> ibuilder_pipeline::Result<PathBuf> {
            let img = self.0.build(req, p)?;
            fs::write(
                req.out_dir
                    .join("_work/profile")
                    .join(req.game_id)
                    .join("shader_map.tsv"),
                "# a map smaller than the full one\n",
            )?;
            Ok(img)
        }
        fn live_translate(
            &self,
            r: &LiveRequest<'_>,
            l: &dyn ibuilder_pipeline::log::Log,
        ) -> ibuilder_pipeline::Result<LiveResult> {
            self.0.live_translate(r, l)
        }
    }
    fx.ctx.adapters.shaders = Some(Arc::new(Smaller(stub)));
    build_shaders_on_device(&mut fx.ctx).expect("a library");
    assert!(!pack_txt(&fx).contains("partial"), "{}", pack_txt(&fx));
}

#[test]
fn pack_txt_records_the_options_the_library_was_made_with() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    let mut fx = Fx::stage3(STID, CHAIN);
    with_stub(&mut fx, false);
    build_shaders_on_device(&mut fx.ctx).expect("a library");
    let t = pack_txt(&fx);
    for off in ["msl_minify", "partial"] {
        assert!(!t.contains(off), "{off} is off by default: {t}");
    }
    for on in ["single_file_cas\t1\n", "lib_dedup\t1\n"] {
        assert!(t.contains(on), "{on:?} is on by default: {t}");
    }
    assert!(fx.log.lines().iter().all(|l| !l.contains("PARTIAL")));

    let mut fx = Fx::stage3(STID, CHAIN);
    write(
        fx.ctx.docs.app_settings(),
        "shader_minify\t1\nshader_single_file_cas\t0\n",
    );
    fx.set_cfg("shader_dedup", "0");
    with_stub(&mut fx, false);
    build_shaders_on_device(&mut fx.ctx).expect("a library");
    let t = pack_txt(&fx);
    assert!(t.contains("msl_minify\t1\n"), "{t}");
    assert!(
        !t.contains("single_file_cas") && !t.contains("lib_dedup"),
        "{t}"
    );
}

/// The image's shared ranges are on by default now: a library made without them holds the same files, and is not built again for them. The `shader_dedup 0` row older apps wrote with the minify
/// switch turns nothing off.
#[test]
fn a_library_without_shared_ranges_is_not_built_again() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    let mut fx = Fx::stage3(STID, CHAIN);
    fx.set_cfg("shader_dedup", "0");
    with_stub(&mut fx, false);
    build_shaders_on_device(&mut fx.ctx).expect("a library");
    assert!(!pack_txt(&fx).contains("lib_dedup"));
    write(fx.ctx.docs.app_settings(), "shader_dedup\t0\n");
    fx.set_cfg("shader_dedup", "");
    assert!(ibuilder_pipeline::shaderpack::lib_dedup_wanted(&fx.ctx));
    relaunch();
    assert!(!shaders_will_build(&fx.ctx));
    let again = with_stub(&mut fx, false);
    build_shaders_on_device(&mut fx.ctx).expect("the library that is there");
    assert_eq!(again.builds.load(Ordering::SeqCst), 0);
}

/// The text of the library is compressed only for an engine that reads it (the app's `shader_lib_pack` row): a plain library is kept, a compressed one is written plain again, once, when an
/// older engine is put back
#[test]
fn a_compressed_library_is_built_again_only_for_an_engine_that_cannot_read_it() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    // what the run's config says of it ("": no row), whether that run builds, whether the library is then a compressed one
    for rows in [
        &[("", 1, false), ("1", 0, false), ("0", 0, false)][..],
        &[
            ("1", 1, true),
            ("1", 0, true),
            ("0", 1, false),
            ("0", 0, false),
        ],
    ] {
        let mut fx = Fx::stage3(STID, CHAIN);
        for (cfg, builds, packed) in rows {
            if !cfg.is_empty() {
                fx.set_cfg("shader_lib_pack", cfg);
            }
            relaunch();
            assert_eq!(shaders_will_build(&fx.ctx), *builds == 1, "{cfg:?}");
            let stub = with_stub(&mut fx, false);
            build_shaders_on_device(&mut fx.ctx).expect("a library");
            assert_eq!(stub.builds.load(Ordering::SeqCst), *builds, "{cfg:?}");
            assert_eq!(pack_txt(&fx).contains("lib_pack\t1\n"), *packed, "{cfg:?}");
        }
    }
}

/// A compressed library goes to another device as the plain one, its `pack.txt` untouched: the row says the size it has there, and an engine from before the compression put back on that
/// device finds nothing to do again.
#[test]
fn a_library_that_travelled_says_its_plain_size_and_is_not_built_again() {
    use ibuilder_pipeline::packtar::{WriteOpts, write_pack};
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    let mut a = Fx::stage3(STID, CHAIN);
    a.set_cfg("shader_lib_pack", "1");
    relaunch();
    with_stub(&mut a, false);
    let pack = build_shaders_on_device(&mut a.ctx).expect("a library");
    let img = format!("b-{CHAIN}.img");
    let size = |p: PathBuf| fs::metadata(p).unwrap().len();
    let plain = library_image(false).len() as u64;
    assert!(size(pack.join(&img)) < plain);
    let txt = pack_txt(&a);
    assert!(
        txt.contains(&format!("\nlib_plain_bytes\t{plain}\n")),
        "{txt}"
    );

    let mut b = Fx::stage3(STID, CHAIN);
    let opts = WriteOpts {
        compress: true,
        cancelled: &|| false,
        progress: &|_, _| {},
    };
    write_pack(&pack, STID, &b.p(&format!("{STID}.shaders.tar")), &opts).unwrap();
    // the same game files as on the first device: `pack.txt` holds their fingerprints
    for f in ["extract/RomFS.img", "extract/ExeFS/main"] {
        let when = fs::metadata(a.p(f)).unwrap().modified().unwrap();
        let file = fs::File::options().write(true).open(b.p(f)).unwrap();
        file.set_modified(when).unwrap();
    }
    b.set_cfg("shader_lib_pack", "0");
    relaunch();
    assert!(!shaders_will_build(&b.ctx));
    let stub = with_stub(&mut b, false);
    let there = build_shaders_on_device(&mut b.ctx).expect("the library that came");
    assert_eq!(stub.builds.load(Ordering::SeqCst), 0, "{:?}", b.log.lines());
    assert_eq!((pack_txt(&b), size(there.join(&img))), (txt, plain));
    // a plain library has no such row
    fs::remove_dir_all(&there).unwrap();
    build_shaders_on_device(&mut b.ctx).expect("a library");
    assert!(!pack_txt(&b).contains("lib_p"), "{}", pack_txt(&b));
}

/// Plants vs. Zombies (engine-patches-next/0771): its profile got `shader_first_sample_kill drop`. A library made on this device without it is made again, once; no other row does that,
/// and neither does it for a library made elsewhere.
#[test]
fn the_row_that_drops_the_first_sample_discard_makes_a_library_again_once() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    let table = |fx: &Fx, rows: &str| {
        write(
            fx.p(&format!("profile-derived/{STID}/game.tsv")),
            format!("title_id\t{STID}\n{rows}"),
        );
    };
    let mut fx = Fx::stage3(STID, CHAIN);
    let run = |fx: &mut Fx, builds: usize, what: &str| {
        relaunch();
        assert_eq!(shaders_will_build(&fx.ctx), builds == 1, "{what}");
        let stub = with_stub(fx, false);
        build_shaders_on_device(&mut fx.ctx).expect("a library");
        assert_eq!(stub.builds.load(Ordering::SeqCst), builds, "{what}");
    };
    run(&mut fx, 1, "the library of 0.2.7");
    table(&fx, "nvn_other\t1\nshader_note\tx\n");
    run(&mut fx, 0, "another row of the profile");
    table(&fx, "shader_first_sample_kill\tkeep\n");
    run(&mut fx, 0, "the default, written");
    table(&fx, "shader_first_sample_kill\tdrop\n");
    run(&mut fx, 1, "the new row");
    assert!(
        fx.log
            .contains("shader_first_sample_kill changed (keep -> drop)")
    );
    run(&mut fx, 0, "made with it");
    table(&fx, "");
    let txt = pack_txt(&fx).replace("made\ton this device", "made\ton a Mac");
    write(fx.p(&format!("shaders/{STID}/pack.txt")), txt);
    run(&mut fx, 0, "a library made on a Mac");
}

/// The build that would complete a partial library refuses for lack of space: the partial one stays playable, the split stays, and the next run with room completes it
#[test]
fn a_build_refused_for_lack_of_space_keeps_the_partial_library_and_the_split() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    let mut fx = Fx::stage3(STID, CHAIN);
    write(fx.ctx.docs.app_settings(), "fast_boot_shaders\t1\n");
    with_stub(&mut fx, true);
    build_shaders_on_device(&mut fx.ctx).expect("a library");
    assert!(
        fx.log
            .contains("(40 of 100 shaders, the next build completes it"),
        "{:?}",
        fx.log.lines()
    );
    let pack = fx.p(&format!("shaders/{STID}"));
    let work = fx.p(&format!("shaders/{STID}.work"));
    let before = pack_txt(&fx);
    fx.ctx.adapters.shaders = Some(Arc::new(Stub {
        no_space: true,
        ..Default::default()
    }));
    for _ in 0..2 {
        fx.log.clear();
        let e = build_shaders(&mut fx.ctx).unwrap_err().to_string();
        assert!(
            e.contains("30.1 GB free") && e.contains("about 40.0 GB"),
            "{e}"
        );
        assert!(
            fx.log.contains("[RED] not enough free space")
                && !fx.log.contains("the translation failed"),
            "{:?}",
            fx.log.lines()
        );
        assert_eq!(pack_txt(&fx), before);
        assert!(pack.join(format!("b-{CHAIN}.img")).is_file());
        assert!(work.join("split.ok").is_file() && work.join("pkg/ps_a.bin").is_file());
        assert!(
            work.join("kept.split").is_file() && !work.join("stopped.by.user").exists(),
            "not a paused build"
        );
        assert!(!work.join("out").exists());
    }
    let done = with_stub(&mut fx, false);
    build_shaders_on_device(&mut fx.ctx).expect("a library");
    assert_eq!(done.builds.load(Ordering::SeqCst), 1);
    assert_eq!(partial_pack(&pack), None);
    assert!(!ibuilder_pipeline::shaderpack::space_gate());
}

#[test]
fn a_partial_pack_is_left_alone_where_nothing_can_complete_it() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    let mut fx = Fx::stage3(STID, CHAIN);
    write(fx.ctx.docs.app_settings(), "fast_boot_shaders\t1\n");
    with_stub(&mut fx, true);
    build_shaders_on_device(&mut fx.ctx).expect("a library");
    // shader_build=0: this device does not build; the partial library is what there is, and no build is tried
    fx.set_cfg("shader_build", "0");
    fx.log.clear();
    let again = with_stub(&mut fx, false);
    build_shaders_on_device(&mut fx.ctx).expect("the library that is there");
    assert_eq!(again.builds.load(Ordering::SeqCst), 0);
    assert!(
        fx.log.contains("already holds a library"),
        "{:?}",
        fx.log.lines()
    );
}

#[test]
fn boot_only_boots_playable_packs_without_exefs_across_partial_and_stale_variants() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    #[derive(Clone, Copy)]
    enum Case {
        Partial,
        StaleAir,
        StaleDlc,
        StaleSplit,
    }
    for case in [
        Case::Partial,
        Case::StaleAir,
        Case::StaleDlc,
        Case::StaleSplit,
    ] {
        let mut fx = Fx::stage3(STID, CHAIN);
        write(fx.ctx.docs.app_settings(), "fast_boot_shaders\t1\n");
        let stub = with_stub(&mut fx, matches!(case, Case::Partial));
        build_shaders_on_device(&mut fx.ctx).expect("initial library");
        // Simulate keep_exefs=0 after build: ExeFS/main is removed, framework + flat remain.
        fs::remove_dir_all(fx.p("extract/ExeFS")).unwrap();
        let fw = fx.p("DmGameProbe.framework/DmGameProbe");
        write(&fw, "fw");
        write(fx.p("extract/flat/main"), "flat");
        fx.set_cfg("framework_out", &fw.to_string_lossy());
        write(fx.p("gameapp.boot-only"), "boot\n");
        let boot = FakeBoot::new(fx.p("gameapp.boot-only"), "ok");
        fx.ctx.adapters.boot = Some(boot.clone());

        let pack = fx.p(&format!("shaders/{STID}"));
        match case {
            Case::Partial => {
                // `will_build_shaders` still knows a full build would complete it if ExeFS were present,
                // while `boot_only` must boot directly from the partial library.
                assert!(partial_pack(&pack).is_some());
            }
            Case::StaleAir => {
                // Pack built without AIR, now user toggled AIR on.
                write(fx.ctx.docs.app_settings(), "shader_air_emit\t1\n");
            }
            Case::StaleDlc => {
                // Pack recorded DLC "-", now DLC is different in pack.txt.
                let txt_path = pack.join("pack.txt");
                let t = fs::read_to_string(&txt_path)
                    .unwrap()
                    .replace("dlc\t-\n", "dlc\tdeadbeef\n");
                write(&txt_path, t);
            }
            Case::StaleSplit => {
                // Pack was built by an older split version.
                let txt_path = pack.join("pack.txt");
                let t = fs::read_to_string(&txt_path)
                    .unwrap()
                    .replace("split\tstubsplit\n", "split\toldsplit\n");
                write(&txt_path, t);
            }
        }
        fx.log.clear();
        let rc = ibuilder_pipeline::boot::boot_only(&mut fx.ctx);
        assert_eq!(rc, 0, "boot_only failed: {:?}", fx.log.lines());
        assert_eq!(boot.calls(), 1, "guest must boot");
        assert_eq!(
            stub.builds.load(Ordering::SeqCst),
            1,
            "no rebuild attempted"
        );
        assert!(
            pack.join(format!("b-{CHAIN}.img")).is_file(),
            "pack preserved"
        );
    }

    // Without any library and without ExeFS/main, boot_only still refuses with RC_NO_SHADER_LIBRARY.
    let mut fx = Fx::stage3(STID, CHAIN);
    fs::remove_dir_all(fx.p("extract/ExeFS")).unwrap();
    let fw = fx.p("DmGameProbe.framework/DmGameProbe");
    write(&fw, "fw");
    write(fx.p("extract/flat/main"), "flat");
    fx.set_cfg("framework_out", &fw.to_string_lossy());
    write(fx.p("gameapp.boot-only"), "boot\n");
    let boot = FakeBoot::new(fx.p("gameapp.boot-only"), "ok");
    fx.ctx.adapters.boot = Some(boot.clone());
    let rc = ibuilder_pipeline::boot::boot_only(&mut fx.ctx);
    assert_eq!(rc, ibuilder_pipeline::chain::RC_NO_SHADER_LIBRARY);
    assert_eq!(boot.calls(), 0);
}

#[test]
fn will_build_shaders_predicts_completion_for_partial_pack_when_inputs_exist() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    let mut fx = Fx::stage3(STID, CHAIN);
    write(fx.ctx.docs.app_settings(), "fast_boot_shaders\t1\n");
    with_stub(&mut fx, true);
    build_shaders_on_device(&mut fx.ctx).expect("partial");
    assert!(
        shaders_will_build(&fx.ctx),
        "partial pack with inputs will rebuild to complete"
    );
    with_stub(&mut fx, false);
    build_shaders_on_device(&mut fx.ctx).expect("complete");
    assert!(
        !shaders_will_build(&fx.ctx),
        "completed pack will not rebuild"
    );
}

#[test]
fn ios_seen_shaders_profile_flag_enables_fast_boot_unless_explicitly_off() {
    let mut fx = Fx::stage3(STID, CHAIN);
    assert_eq!(ibuilder_pipeline::shaderpack::fast_boot_wanted(&fx.ctx), 0);
    fx.set_cfg("ios_seen_shaders", "1");
    assert_eq!(
        ibuilder_pipeline::shaderpack::fast_boot_wanted(&fx.ctx),
        1,
        "profile ios_seen_shaders=1 enables seen-shaders fast boot by default"
    );
    write(fx.ctx.docs.app_settings(), "fast_boot_shaders\toff\n");
    assert_eq!(
        ibuilder_pipeline::shaderpack::fast_boot_wanted(&fx.ctx),
        0,
        "explicit app setting fast_boot_shaders=off overrides profile default"
    );
}

/// What an app relaunch leaves of the process-wide switches: all off, until a build reads the settings again
fn relaunch() {
    use ibuilder_pipeline::shaderpack::*;
    set_msl_minify(false);
    set_lib_dedup(false);
    set_lib_pack(false);
    set_fp16_relax(false);
    set_struct_dedup(false);
    ibuilder_pipeline::sys::qos::set_xlate_optimized(false);
}

#[test]
fn a_pack_built_with_shader_options_is_not_stale_after_a_relaunch() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    for settings in [
        "",
        "shader_minify\t1\n",
        "shader_fp16_relax\t1\nshader_struct_dedup\t1\n",
        "shader_single_file_cas\t0\n",
        "xlate_optimized\t1\nshader_carve\t1\n",
    ] {
        let mut fx = Fx::stage3(STID, CHAIN);
        write(fx.ctx.docs.app_settings(), settings);
        with_stub(&mut fx, false);
        build_shaders_on_device(&mut fx.ctx).expect("a library");
        relaunch();
        assert!(!shaders_will_build(&fx.ctx), "{settings:?}");
        fx.log.clear();
        let again = with_stub(&mut fx, false);
        build_shaders_on_device(&mut fx.ctx).expect("the library that is there");
        assert_eq!(
            again.builds.load(Ordering::SeqCst),
            0,
            "{settings:?}: {:?}",
            fx.log.lines()
        );
    }
}

#[test]
fn a_shader_option_turned_on_or_off_builds_the_pack_again_once() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    for (key, row) in [
        ("shader_minify", "msl_minify"),
        ("shader_fp16_relax", "fp16_relax"),
        ("shader_struct_dedup", "struct_dedup"),
        // C2-C-3.13 and C2-C-3.21: the switch that brings a damaged game back, and the one that looks for the shaders it lacks
        ("xlate_optimized", "xlate_optimized"),
        ("shader_carve", "shader_carve"),
    ] {
        let mut fx = Fx::stage3(STID, CHAIN);
        with_stub(&mut fx, false);
        build_shaders_on_device(&mut fx.ctx).expect("a library");
        for on in [true, false] {
            write(
                fx.ctx.docs.app_settings(),
                format!("{key}\t{}\n", u8::from(on)),
            );
            relaunch();
            assert!(shaders_will_build(&fx.ctx), "{key} {on}");
            fx.log.clear();
            let stub = with_stub(&mut fx, false);
            build_shaders_on_device(&mut fx.ctx).expect("a library");
            assert_eq!(stub.builds.load(Ordering::SeqCst), 1, "{key} {on}");
            assert!(
                fx.log.contains(&format!("{row} changed")),
                "{:?}",
                fx.log.lines()
            );
            assert_eq!(pack_txt(&fx).contains(&format!("{row}\t1\n")), on);
            assert!(!shaders_will_build(&fx.ctx), "{key} {on}: once");
        }
    }
    relaunch();
}

/// A GL / Vulkan layer library does not record these options: turning one on must not set it aside at every run
#[test]
fn a_layer_pack_is_not_stale_for_the_shader_options() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    let mut fx = Fx::stage3(STID, CHAIN);
    write(
        fx.ctx.docs.app_settings(),
        "shader_minify\t1\nshader_fp16_relax\t1\n",
    );
    relaunch();
    let stub = with_stub(&mut fx, false);
    let pack = fx.p(&format!("shaders/{STID}"));
    write(pack.join("vk/vk_shaders.tsv"), "#\n");
    write(
        pack.join("pack.txt"),
        format!(
            "game\t{STID}\nchain\t{CHAIN}\nmade\ton this device, 2026\nsplit\tstubsplit\ndlc\t-\nair_emit\t1\nlayer\tvk {}\n",
            stub.layer_version()
        ),
    );
    assert!(!shaders_will_build(&fx.ctx));
    build_shaders_on_device(&mut fx.ctx).expect("the layer library that is there");
    assert_eq!(stub.builds.load(Ordering::SeqCst), 0);
    assert!(
        fx.log.contains("already holds its vk layer library"),
        "{:?}",
        fx.log.lines()
    );
}
