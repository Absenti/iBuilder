//! A collection (several programs in one application): each program is rewritten under its own title, has RomFS defaults and offline pages of its own, and the boot
//! takes those of the program that starts. A game of one program keeps its rewrite key, its split signature and its boot environment.

use ibuilder_pipeline::adapters::{
    Adapters, BuildRequest, LayerRequest, LayerResult, LiveRequest, LiveResult, RewriteRequest,
    Rewriter, RomfsFile, RomfsRead, ShaderBackend, SplitRequest, SplitResult,
};
use ibuilder_pipeline::boot::prepare_boot;
use ibuilder_pipeline::config::Config;
use ibuilder_pipeline::ctx::{Ctx, View};
use ibuilder_pipeline::env::{Env, MapEnv};
use ibuilder_pipeline::log::{Log, MemLog};
use ibuilder_pipeline::mock::{MockShaders, mock_tools};
use ibuilder_pipeline::rewrite::{
    apple_silicon_turbo, do_rewrite, rewrite_key, rewrite_key_with, widescreen_aspect,
};
use ibuilder_pipeline::shaderpack::single_file_cas_wanted;
use ibuilder_pipeline::shaders::{
    build_shaders, shader_work_signature, shaders_will_build, siblings_fingerprint,
};
use ibuilder_pipeline::testutil::{TempDir, write};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const LAUNCHER: &str = "0100AAAA00000000";
const GAME: &str = "0100AAAA00000001";
const OTHER: &str = "0100AAAA00000002";

struct Mem(Vec<u8>);
impl RomfsRead for Mem {
    fn read_at(&self, off: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        let s = self.0.get(off as usize..).unwrap_or(&[]);
        let n = s.len().min(buf.len());
        buf[..n].copy_from_slice(&s[..n]);
        Ok(n)
    }
}

type Seen = Arc<Mutex<Vec<(String, Option<String>)>>>;

/// Copies the module, and keeps which title it was asked to rewrite it for.
struct Recorder(Seen);
impl Rewriter for Recorder {
    fn rewrite(&self, req: &RewriteRequest<'_>, _v: &View<'_>) -> ibuilder_pipeline::Result<()> {
        self.0
            .lock()
            .unwrap()
            .push((req.module.to_string(), req.title_id.map(str::to_string)));
        let out = |ext: &str| req.out_dir.join(format!("{}.{ext}", req.module));
        fs::write(out("patched.bin"), fs::read(req.src).unwrap()).unwrap();
        fs::write(out("fixups.tsv"), "# TEXT_END\t0x4000\n").unwrap();
        fs::write(out("gates.tsv"), "").unwrap();
        Ok(())
    }
    fn romfs_files(
        &self,
        _romfs: &Path,
        _v: &View<'_>,
    ) -> ibuilder_pipeline::Result<Option<Vec<RomfsFile>>> {
        let ini = b"FPS = 30\n".to_vec();
        Ok(Some(vec![RomfsFile {
            path: "config/x.ini".into(),
            len: ini.len() as u64,
            data: Arc::new(Mem(ini)),
        }]))
    }
}

struct Game {
    d: TempDir,
}

impl Game {
    fn docs(&self) -> PathBuf {
        self.d.join("Documents")
    }
    fn extract(&self) -> PathBuf {
        self.docs().join("extract")
    }
    fn table(&self, tid: &str) -> PathBuf {
        self.d.join("app/dm/games").join(tid)
    }

    /// Made up: a launcher and, in a collection, two programs. The launcher and the first program have RomFS defaults and offline pages, the second neither.
    fn new(tag: &str, collection: bool) -> Game {
        let g = Game {
            d: TempDir::new(tag),
        };
        write(
            g.table(LAUNCHER).join("game.tsv"),
            format!("title_id\t{LAUNCHER}\nmodules\tmain\n"),
        );
        write(g.table(LAUNCHER).join("romfs_defaults/launcher.txt"), "L");
        write(
            g.docs().join("profile.tsv"),
            format!("title_id\t{LAUNCHER}\nmodules\tmain\n"),
        );
        write(g.extract().join("ExeFS/main"), "NSO0-LAUNCHER");
        write(g.extract().join("RomFS.img"), "ROMFS0");
        write(g.extract().join("html/html0/html-document/a.html"), "0");
        if collection {
            write(
                g.table(GAME).join("game.tsv"),
                format!("title_id\t{GAME}\nmodules\tmain\n"),
            );
            write(
                g.table(GAME).join("ini_defaults.tsv"),
                "config/x.ini\nFPS\t30\t60\n",
            );
            write(
                g.table(OTHER).join("game.tsv"),
                format!("title_id\t{OTHER}\nmodules\tmain\n"),
            );
            write(
                g.extract().join("programs.txt"),
                format!("0\t{LAUNCHER}\n1\t{GAME}\n2\t{OTHER}\n"),
            );
            let mut rows = String::from("0\tDM_EMBED_TAG=p0\n");
            for (n, tid) in [(1, GAME), (2, OTHER)] {
                let dir = g.extract().join(format!("program/{n}"));
                write(dir.join("ExeFS/main"), format!("NSO0-PROGRAM-{n}"));
                write(dir.join("RomFS.img"), format!("ROMFS{n}"));
                let flat = g.extract().join(format!("flat_multi/p{n}"));
                write(flat.join("main.patched.bin"), "B");
                rows.push_str(&format!(
                    "{n}\targ={}\tDM_ROMFS={}\tDM_PROFILE={}\n",
                    flat.display(),
                    dir.join("RomFS.img").display(),
                    g.table(tid).join("game.tsv").display()
                ));
            }
            write(
                g.extract()
                    .join("program/1/html/html0/html-document/a.html"),
                "1",
            );
            write(g.extract().join("programs.tsv"), rows);
        }
        g
    }

    fn ctx(&self, seen: &Seen) -> (Ctx, Arc<MapEnv>) {
        let mut cfg = Config::new();
        for (k, v) in [
            ("exe_dir", self.extract().join("ExeFS")),
            ("extract_out", self.extract()),
            ("romfs", self.extract().join("RomFS.img")),
            ("profile", self.docs().join("profile.tsv")),
        ] {
            cfg.set(k, v.to_string_lossy());
        }
        cfg.set("modules", "main");
        cfg.set("app_build", "B1");
        let mut adapters = Adapters::unwired();
        adapters.rewriter = Arc::new(Recorder(seen.clone()));
        let env = Arc::new(MapEnv::new());
        let ctx = Ctx::builder(self.docs())
            .bundle(self.d.join("app"))
            .config(cfg)
            .env(env.clone())
            .adapters(adapters)
            .build();
        (ctx, env)
    }

    /// The environment the boot of program `n` gets, the game's own folder written `.`
    fn boot(&self, n: i32) -> std::collections::BTreeMap<String, String> {
        let (ctx, env) = self.ctx(&Seen::default());
        if n > 0 {
            write(self.docs().join("program.bin"), n.to_le_bytes());
        }
        prepare_boot(&ctx);
        let root = self.d.path().to_string_lossy().into_owned();
        env.snapshot()
            .into_iter()
            .map(|(k, v)| (k, v.replace(&root, ".")))
            .collect()
    }
}

#[test]
fn each_program_is_rewritten_under_its_own_title() {
    let g = Game::new("collection-rewrite", true);
    let seen = Seen::default();
    let build = || {
        seen.lock().unwrap().clear();
        let (mut ctx, _) = g.ctx(&seen);
        do_rewrite(&mut ctx).unwrap();
        ctx.rewrite_ran.clone()
    };
    assert_eq!(build(), ["main", "p1/main", "p2/main"]);
    let main = |t: Option<&str>| ("main".to_string(), t.map(str::to_string));
    assert_eq!(
        *seen.lock().unwrap(),
        [main(None), main(Some(GAME)), main(Some(OTHER))]
    );
    assert_eq!(
        build(),
        Vec::<String>::new(),
        "all of them come from the cache"
    );
    // a program's tables are in its own key, the launcher's in the launcher's only
    write(g.table(GAME).join("stubs.tsv"), "x\n");
    assert_eq!(build(), ["p1/main"]);
    write(g.table(LAUNCHER).join("stubs.tsv"), "x\n");
    assert_eq!(build(), ["main"]);
}

#[test]
fn the_boot_takes_the_defaults_and_the_pages_of_the_program_that_starts() {
    let g = Game::new("collection-boot", true);
    let (mut ctx, _) = g.ctx(&Seen::default());
    do_rewrite(&mut ctx).unwrap();
    let own = g.extract().join("program/1/romfs-defaults/config/x.ini");
    assert_eq!(fs::read_to_string(own).unwrap(), "FPS = 60\n");

    let program = |n: i32| {
        let env = g.boot(n);
        let get = |k: &str| env.get(k).cloned().unwrap_or_default();
        assert_eq!(get("DM_PROGRAM"), n.to_string());
        (get("DM_ROMFS_OVERLAY"), get("DM_HTML"))
    };
    let at = |p: &str| format!("./Documents/extract/{p}");
    assert_eq!(program(0), (at("romfs-defaults"), at("html")));
    assert_eq!(
        program(1),
        (at("program/1/romfs-defaults"), at("program/1/html"))
    );
    // no defaults and no pages of its own: not the launcher's files, the pages as before
    assert_eq!(program(2), (String::new(), at("html")));
}

#[test]
fn a_game_of_one_program_keeps_its_keys_and_its_boot_environment() {
    let g = Game::new("collection-single", false);
    let seen = Seen::default();
    let (mut ctx, _) = g.ctx(&seen);
    do_rewrite(&mut ctx).unwrap();
    assert_eq!(*seen.lock().unwrap(), [("main".to_string(), None)]);
    assert!(!g.extract().join("program").exists());

    // the values the same files gave before collections were treated apart
    let main = g.extract().join("ExeFS/main");
    let key = rewrite_key_with(&ctx, &main, "", false).unwrap().unwrap();
    assert_eq!(
        key,
        "3d7873c796a8a0669c20826ec801e706810581b3b5c24b92d67060bec46bea71"
    );
    let romfs = g.extract().join("RomFS.img");
    assert_eq!(siblings_fingerprint(&romfs), "-");
    let sig = shader_work_signature("rs1", LAUNCHER, "c", &[], &romfs, &main, None);
    assert_eq!(sig, "0f1a697446755255652bb7dd");

    let mut env = g.boot(0);
    env.remove("DM_MEMSTAT"); // a file named by the time and the process
    let text: String = env.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
    assert_eq!(
        text,
        "\
DM_ALBUM_DIR=./Documents/album
DM_BOOTPROF=1
DM_EVENTS=./Documents/gameapp.events.ndjson
DM_FD_LOG=120
DM_GLSLC_CAPTURE=./Documents/games/0100AAAA00000000/glslc_capture
DM_HITCH_DUMP=2000:20
DM_HTML=./Documents/extract/html
DM_MEMSTAT_WALK=60
DM_NVN_SHMAP=./Documents/shader_map.tsv
DM_PSO_NOWAIT=0
DM_PSO_PREBUILD_HEAD=0
DM_PSO_WAITLOG=1
DM_RESTART_OUT=./Documents/games/0100AAAA00000000/restart_param.bin
DM_ROMFS_OVERLAY=./Documents/extract/romfs-defaults
DM_SAVE=./Documents/games/0100AAAA00000000/save
DM_SDCARD=./Documents/sdmc
DM_SLOWFRAME=1
DM_SYSTEM_DIR=./Documents/system
DM_TEMP=./Documents/games/0100AAAA00000000/temp
"
    );
}

/// The mock backend with a GL / Vulkan layer: a `main` that says `VULKAN` draws with Vulkan (one module, its key from the text), one that says `BROKEN` cannot be read.
struct Layered(MockShaders);
impl ShaderBackend for Layered {
    fn split_version(&self) -> String {
        self.0.split_version()
    }
    fn split(
        &self,
        req: &SplitRequest<'_>,
        log: &dyn Log,
    ) -> ibuilder_pipeline::Result<SplitResult> {
        self.0.split(req, log)
    }
    fn build(
        &self,
        req: &BuildRequest<'_>,
        progress: &mut dyn FnMut(&str),
    ) -> ibuilder_pipeline::Result<PathBuf> {
        self.0.build(req, progress)
    }
    fn live_translate(
        &self,
        req: &LiveRequest<'_>,
        log: &dyn Log,
    ) -> ibuilder_pipeline::Result<LiveResult> {
        self.0.live_translate(req, log)
    }
    fn layer_version(&self) -> String {
        "lv".into()
    }
    fn build_layer(
        &self,
        req: &LayerRequest<'_>,
        _log: &dyn Log,
    ) -> ibuilder_pipeline::Result<Option<LayerResult>> {
        let main = fs::read_to_string(req.main_nso).unwrap();
        if main.contains("BROKEN") {
            return Err(ibuilder_pipeline::PipelineError::failed("cannot be read"));
        }
        if !main.contains("VULKAN") {
            return Ok(None);
        }
        let key = main.trim_start_matches("NSO0-VULKAN-");
        let mut table = format!("# Vulkan shaders\n{key}\tfrag\t\t{key}.spv\n");
        // and what was captured while the game ran
        let captured = req.vk_capture.map_or(0, |d| {
            fs::read_dir(d)
                .unwrap()
                .flatten()
                .map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    table.push_str(&format!("{}\tfrag\t\t{name}\n", name.replace(".spv", "")));
                })
                .count()
        });
        write(req.out_dir.join("vk/vk_shaders.tsv"), table);
        write(req.out_dir.join(format!("vk/msl/{key}.metal")), key);
        Ok(Some(LayerResult {
            api: "vk".into(),
            shaders: 1 + captured,
            lines: Vec::new(),
            air: 0,
        }))
    }
}

/// Stage 3 of the application with `nvn` shaders from the split
fn shaders(g: &Game, nvn: usize) -> (Ctx, Arc<MemLog>) {
    let (mut ctx, _) = g.ctx(&Seen::default());
    let log = MemLog::new();
    ctx.log = log.clone();
    ctx.cfg.set("shader_chain", "c");
    ctx.cfg.set("shader_free_gib", "0");
    ctx.adapters.tools = Some(mock_tools());
    ctx.adapters.shaders = Some(Arc::new(Layered(MockShaders {
        shaders: nvn,
        ..Default::default()
    })));
    build_shaders(&mut ctx).unwrap();
    (ctx, log)
}

fn program_main(g: &Game, n: u8, text: &str) {
    write(g.extract().join(format!("program/{n}/ExeFS/main")), text);
}

fn rows(pack: &Path) -> Vec<String> {
    let t = fs::read_to_string(pack.join("vk/vk_shaders.tsv")).unwrap();
    t.lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| l.split('\t').next().unwrap().to_string())
        .collect()
}

#[test]
fn a_collection_s_vulkan_programs_take_their_libraries_beside_the_nvn_one() {
    let g = Game::new("collection-layers", true);
    program_main(&g, 1, "NSO0-VULKAN-one");
    program_main(&g, 2, "NSO0-VULKAN-two");
    let (ctx, log) = shaders(&g, 3);
    let pack = ctx.shader_packs.join(LAUNCHER);
    let txt = fs::read_to_string(pack.join("pack.txt")).unwrap();
    assert!(pack.join("b-c.img").is_file(), "{:?}", log.lines());
    assert_eq!(rows(&pack), ["one", "two"], "{:?}", log.lines());
    assert!(pack.join("vk/msl/one.metal").is_file() && pack.join("vk/msl/two.metal").is_file());
    assert!(txt.contains("\nlayers\tlv\n"), "{txt}");
    assert!(txt.contains("\nsiblings_fp\t2p:"), "{txt}");
    assert!(!shaders_will_build(&ctx));

    // what a program captured while it ran goes into the next build's library
    write(
        g.docs().join(format!("games/{GAME}/vk_capture/seen.spv")),
        "SPIRV",
    );
    assert!(shaders_will_build(&ctx));
    let (ctx, log) = shaders(&g, 3);
    let got = rows(&ctx.shader_packs.join(LAUNCHER));
    assert_eq!(got, ["one", "seen", "two"], "{:?}", log.lines());
    assert!(!shaders_will_build(&ctx));

    // a library split before the programs were read (their count and RomFS only) is made again
    let file = ctx.shader_packs.join(LAUNCHER).join("pack.txt");
    let txt = fs::read_to_string(&file).unwrap();
    let old: String = txt
        .lines()
        .map(|l| {
            if l.starts_with("siblings_fp\t") {
                "siblings_fp\t2:0123456789abcdef\n".to_string()
            } else {
                format!("{l}\n")
            }
        })
        .collect();
    write(&file, old);
    assert!(shaders_will_build(&ctx));
}

#[test]
fn a_program_whose_library_cannot_be_made_does_not_stop_the_build() {
    let g = Game::new("collection-layers-broken", true);
    program_main(&g, 1, "NSO0-BROKEN");
    program_main(&g, 2, "NSO0-VULKAN-two");
    let (ctx, log) = shaders(&g, 3);
    let pack = ctx.shader_packs.join(LAUNCHER);
    assert!(pack.join("b-c.img").is_file());
    assert_eq!(rows(&pack), ["two"]);
    assert!(
        log.lines()
            .iter()
            .any(|l| l.contains("[RED]") && l.contains(GAME)),
        "{:?}",
        log.lines()
    );
}

#[test]
fn a_collection_without_nvn_shaders_gets_the_layer_libraries_of_its_programs() {
    let g = Game::new("collection-layers-only", true);
    program_main(&g, 1, "NSO0-VULKAN-one");
    let (ctx, log) = shaders(&g, 0);
    let pack = ctx.shader_packs.join(LAUNCHER);
    let txt = fs::read_to_string(pack.join("pack.txt")).unwrap();
    assert!(txt.contains("\nlayer\tvk lv\n"), "{txt} {:?}", log.lines());
    assert_eq!(rows(&pack), ["one"]);
    assert!(!shaders_will_build(&ctx));

    // none could be made: the game has no shader library, and the next build tries again
    let g = Game::new("collection-layers-none", true);
    program_main(&g, 1, "NSO0-BROKEN");
    let (ctx, _) = shaders(&g, 0);
    let marker = fs::read_to_string(ctx.shader_packs.join(format!("{LAUNCHER}.none"))).unwrap();
    assert!(!marker.contains("layers "), "{marker}");
    assert!(shaders_will_build(&ctx));
}

/// A split that stops for an Oodle block the built-in decoder cannot read, until it is told the game's decoder cannot be had. `game_needs_it`: the block is the
/// game's own, so it stops even then.
struct NeedsOodle {
    inner: Layered,
    game_needs_it: bool,
    asked: Arc<Mutex<Vec<bool>>>,
}
impl ShaderBackend for NeedsOodle {
    fn split_version(&self) -> String {
        self.inner.split_version()
    }
    fn split(
        &self,
        req: &SplitRequest<'_>,
        log: &dyn Log,
    ) -> ibuilder_pipeline::Result<SplitResult> {
        self.asked.lock().unwrap().push(req.dlc_shaders_optional);
        if self.game_needs_it || !req.dlc_shaders_optional {
            return Err(ibuilder_pipeline::PipelineError::failed(
                "built-in Oodle decoder could not read 1 block(s)",
            ));
        }
        self.inner.split(req, log)
    }
    fn build(
        &self,
        req: &BuildRequest<'_>,
        progress: &mut dyn FnMut(&str),
    ) -> ibuilder_pipeline::Result<PathBuf> {
        self.inner.build(req, progress)
    }
    fn live_translate(
        &self,
        req: &LiveRequest<'_>,
        log: &dyn Log,
    ) -> ibuilder_pipeline::Result<LiveResult> {
        self.inner.live_translate(req, log)
    }
}

/// No certificate, so no decoder of the game's: a collection is still built when only another program needs it, and fails as before when the game does.
#[test]
fn a_collection_is_built_without_the_game_s_decoder_when_only_a_program_needs_it() {
    for (tag, collection, game_needs_it, built) in [
        ("oodle-program", true, false, true),
        ("oodle-game", true, true, false),
        ("oodle-single", false, false, false),
    ] {
        let g = Game::new(tag, collection);
        let (mut ctx, _) = g.ctx(&Seen::default());
        ctx.cfg.set("shader_chain", "c");
        ctx.cfg.set("shader_free_gib", "0");
        ctx.adapters.tools = Some(mock_tools());
        let asked = Arc::new(Mutex::new(Vec::new()));
        ctx.adapters.shaders = Some(Arc::new(NeedsOodle {
            inner: Layered(MockShaders {
                shaders: 3,
                ..Default::default()
            }),
            game_needs_it,
            asked: asked.clone(),
        }));
        let r = build_shaders(&mut ctx);
        assert_eq!(r.is_ok(), built, "{tag}: {r:?}");
        let want: &[bool] = if collection { &[false, true] } else { &[false] };
        assert_eq!(*asked.lock().unwrap(), want, "{tag}");
    }
}

/// The command line's environment is a map of its own: an option given to the process reaches the rewrite key and the pipeline as it reaches the rewriter. Run in a
/// process of its own, which alone has those variables.
#[test]
fn options_of_the_process_reach_a_run_whose_environment_is_a_map() {
    const CHILD: &str = "IBUILDER_TEST_PROCESS_OPTIONS";
    if std::env::var_os(CHILD).is_none() {
        let name = std::thread::current().name().unwrap().to_string();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--nocapture"])
            .env(CHILD, "1")
            .env("IBUILDER_APPLE_SILICON_TURBO", "1")
            .env("IBUILDER_WIDESCREEN_ASPECT", "21:9")
            .env("IBUILDER_SINGLE_FILE_CAS", "0")
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "{}",
            String::from_utf8_lossy(&child.stdout)
        );
        return;
    }
    let g = Game::new("process-options", false);
    let (ctx, env) = g.ctx(&Seen::default());
    assert!(env.snapshot().is_empty());
    assert!(apple_silicon_turbo(&ctx));
    assert_eq!(widescreen_aspect(&ctx).as_deref(), Some("2.333333"));
    assert!(!single_file_cas_wanted(&ctx));
    let main = g.extract().join("ExeFS/main");
    assert_eq!(
        rewrite_key(&ctx, &main, "").unwrap(),
        rewrite_key_with(&ctx, &main, "", true).unwrap()
    );
    // what the run's own environment says comes first
    env.set("IBUILDER_APPLE_SILICON_TURBO", "0");
    assert!(!apple_silicon_turbo(&ctx));
}
