//! Predictors against the operations they predict (AGENTS.md: « Alignement complet des contrats »).
//!
//! Each property draws a random on-disk state per seed ([`ibuilder_pipeline::testutil::prop_check`]: deterministic, `IBUILDER_PROP_SEED=<n>` replays one,
//! `IBUILDER_PROP_CASES=<n>` runs a longer soak), runs the PREDICTOR on it, checks that it left the state as it found it, then runs the REAL operation on the
//! same state and compares. The states vary every condition the real operation looks at.
//!
//! * `profile::pso_nowait_default` (+ `shaderpack::predicted_seed_lines`) against the boot's own steps (`set_shader_pack` → `top_up_pack` →
//!   `refresh_pack_tables`, `set_shader_map`, `set_game_env` → `set_pso_nowait`): the `DM_PSO_NOWAIT` the boot sets, and the seed list the host then reads;
//! * the same predictor before a stage 3 BUILD makes the pack, against the build then the boot;
//! * `shaderpack::library_state` against `install_shader_packs` + `set_shader_pack`;
//! * `shaders::shaders_will_build` against stage 3 (`do_shaders`: does it translate), and the fixed point: after a build, it predicts no build.

mod common;

use common::*;
use ibuilder_pipeline::adapters::*;
use ibuilder_pipeline::config::Config;
use ibuilder_pipeline::env::Env;
use ibuilder_pipeline::profile::{PSO_NOWAIT_BIG_LIST_LINES, pso_nowait_default, seed_list_lines};
use ibuilder_pipeline::seedlist::{SEED_GZ, SEED_TSV, seed_in};
use ibuilder_pipeline::shaderpack::{
    LibraryState, REFRESH_STAMP, TOP_UP_MAX_BYTES, library_state, predicted_seed_lines,
    set_shader_map, set_shader_pack,
};
use ibuilder_pipeline::testutil::{Rng, prop_check, tree_listing};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const TID: &str = "0100ABCD00C0F000";
const CHAIN: &str = "c0ffee123456";

/// the shader map's keys (column 4): a seed row names one of these, or a key the library lacks
fn map_key(i: u64) -> String {
    format!("{:016x}", 0xa11c_e000_0000_0000u64 + i)
}
const MAP_KEYS: u64 = 40;

fn shader_map(rows: u64) -> String {
    let mut s = "package\tindex\tstage\tdm_ctl_sha16\tsource\n".to_string();
    for i in 0..rows {
        s.push_str(&format!("main\t{i}\tvs\t{}\tx\n", map_key(i)));
    }
    s
}

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

/// A seed list: `data` rows (S / C rows naming `known` of the map's keys, the rest keys the library lacks) and `g` mesh rows, with comments and blank lines that do not count.
fn seed_text(rng: &mut Rng, data: u64, known: u64, g: u64, tag: u64) -> String {
    let mut s = String::from("# pipeline prewarm seed list\n");
    let known = known.min(data);
    for i in 0..data {
        let key = if i < known {
            map_key(rng.below(MAP_KEYS))
        } else {
            format!("{:016x}", 0xdead_0000_0000_0000u64 + tag * 1_000_000 + i)
        };
        let kind = if rng.chance(1, 8) { "C" } else { "S" };
        s.push_str(&format!("{kind}\t{key}_b\t{i}\n"));
        if rng.chance(1, 400) {
            s.push_str("\n# a comment\n");
        }
    }
    for i in 0..g {
        s.push_str(&format!("G\t{}\t{}\t{tag}\n", map_key(i), map_key(i + 1)));
    }
    s
}

/// The sizes a seed list is drawn with: around the draw-wait threshold, small, empty
fn draw_data_lines(rng: &mut Rng) -> u64 {
    let t = PSO_NOWAIT_BIG_LIST_LINES;
    *rng.pick(&[0, 3, 40, t - 4, t - 1, t, t + 1, t + 3, t + 200])
}

/// A seed list file in one of its forms. Returns the bytes written (None: nothing written).
fn put_seed(rng: &mut Rng, path: &Path, gz: bool, tag: u64) -> Vec<u8> {
    let data = draw_data_lines(rng);
    let known = *rng.pick(&[0, 1, 5, 30, data]);
    let g = *rng.pick(&[0, 0, 1, 3]);
    let text = seed_text(rng, data, known, g, tag);
    let mut bytes = if gz {
        gzip(text.as_bytes())
    } else {
        text.into_bytes()
    };
    match rng.below(40) {
        // a damaged gzip stream (the host reads no list)
        0 if gz => {
            let n = bytes.len();
            bytes.truncate(n.saturating_sub(7).max(3));
        }
        // a gzip stream under the plain name (the host inflates by magic)
        1 if !gz => bytes = gzip(&bytes),
        _ => {}
    }
    write(path, &bytes);
    bytes
}

/// A file bigger than a top-up copies (sparse: nothing is written)
fn put_oversized(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let f = fs::File::create(path).unwrap();
    f.set_len(TOP_UP_MAX_BYTES + 1).unwrap();
}

fn hex40(rng: &mut Rng) -> String {
    (0..5)
        .map(|_| format!("{:08x}", rng.next_u64() as u32))
        .collect()
}

/// A git blob SHA-1 as the refresh records it (only its form is checked here)
fn blob_of(bytes: &[u8]) -> String {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    h.update(bytes);
    h.finalize()
        .iter()
        .take(20)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// What a drawn state holds, for the failure message
#[derive(Default, Debug)]
struct Drawn(Vec<String>);
impl Drawn {
    fn note(&mut self, s: impl Into<String>) {
        self.0.push(s.into());
    }
}

struct World {
    fx: Fx,
    pack: PathBuf,
    drawn: Drawn,
}

/// The game's table sources (derived, bundle, the list the app downloaded, upstream cache), each with or without its game.tsv and seed lists, and the bundle's index of the lists
/// it no longer carries, with the game's mesh pairs or without
fn draw_sources(rng: &mut Rng, fx: &Fx, drawn: &mut Drawn) {
    let docs = fx.ctx.docs.clone();
    let bundle = fx.ctx.bundle.clone();
    if rng.coin() {
        let mut index = String::from("# lists\nfile\tx.bin\t1\taa\n");
        for i in 0..*rng.pick(&[0, 1, 3]) {
            index.push_str(&format!("G\t{TID}\t{}\t{}\n", map_key(i), map_key(i + 1)));
        }
        write(bundle.join("dm/games/pso_lists.tsv"), index);
        drawn.note("an index of the lists");
    }
    let dirs = [
        ("derived", docs.derived_dir(TID)),
        ("bundle", bundle.join("dm/games").join(TID)),
        ("downloaded", docs.root().join("seed-lists").join(TID)),
        ("cache", docs.profiles_cache().join(TID)),
    ];
    for (i, (label, d)) in dirs.iter().enumerate() {
        if rng.chance(1, 4) {
            continue;
        }
        fs::create_dir_all(d).unwrap();
        if *label != "downloaded" && rng.chance(3, 4) {
            write(d.join("game.tsv"), format!("title_id\t{TID}\n"));
        }
        for (name, gz) in [(SEED_GZ, true), (SEED_TSV, false)] {
            match rng.below(10) {
                0..=4 => {}
                5 if rng.chance(1, 4) => {
                    put_oversized(&d.join(name));
                    drawn.note(format!("{label}/{name}: oversized"));
                }
                _ => {
                    put_seed(rng, &d.join(name), gz, 10 + i as u64);
                    drawn.note(format!(
                        "{label}/{name}: {:?} lines",
                        seed_list_lines(&d.join(name)).ok()
                    ));
                }
            }
        }
    }
}

/// The start-time lists of a collection's other programs (`merge_program_lists`): named by a `programs` row, of any size, damaged, or named and absent
fn draw_programs(rng: &mut Rng, fx: &Fx, drawn: &mut Drawn) {
    if !rng.chance(1, 3) {
        return;
    }
    let ids = [
        format!("{}1", &TID[..15]),
        format!("04{}2", &TID[2..15]),
        "not-an-id".to_string(),
    ];
    let row = format!("programs\t1={} 2={} x={}\n", ids[0], ids[1], ids[2]);
    let games = fx.ctx.bundle.join("dm/games");
    let table = games.join(TID).join("game.tsv");
    let own = fs::read_to_string(&table).unwrap_or(format!("title_id\t{TID}\n"));
    write(&table, own + &row);
    for (i, id) in ids[..2].iter().enumerate() {
        for (name, gz) in [(SEED_GZ, true), (SEED_TSV, false)] {
            if rng.coin() {
                // in the app, or downloaded
                let lists = fx.ctx.docs.root().join("seed-lists");
                let at = if rng.coin() { &games } else { &lists }.join(id).join(name);
                put_seed(rng, &at, gz, 30 + i as u64);
                drawn.note(format!(
                    "program {id}/{name}: {:?} lines",
                    seed_list_lines(&at).ok()
                ));
            }
        }
    }
}

/// `Documents/profiles-refresh/<id>/`: a record valid or not, refreshed seed lists, and the pack's stamp current or stale
fn draw_refresh(rng: &mut Rng, fx: &Fx, pack: &Path, drawn: &mut Drawn) {
    if rng.chance(1, 3) {
        return;
    }
    let rdir = fx.ctx.docs.profiles_refresh().join(TID);
    fs::create_dir_all(&rdir).unwrap();
    let commit = hex40(rng);
    let tree = hex40(rng);
    let mut files = String::new();
    for (name, gz) in [(SEED_GZ, true), (SEED_TSV, false)] {
        if rng.chance(1, 3) {
            continue;
        }
        let bytes = if rng.chance(1, 25) {
            put_oversized(&rdir.join(name));
            drawn.note(format!("refresh/{name}: oversized"));
            vec![0u8; 0]
        } else {
            let b = put_seed(rng, &rdir.join(name), gz, 20 + gz as u64);
            drawn.note(format!(
                "refresh/{name}: {:?} lines",
                seed_list_lines(&rdir.join(name)).ok()
            ));
            b
        };
        let size = fs::metadata(rdir.join(name)).unwrap().len();
        let blob = blob_of(&bytes);
        // the record's size is the file's, or not (a download cut short)
        let rec_size = if rng.chance(1, 12) { size + 1 } else { size };
        files.push_str(&format!("file\t{name}\t{rec_size}\t{blob}\n"));
        // the pack's stamp: this blob already applied, another blob, or none
        if pack.is_dir() {
            match rng.below(4) {
                0 => append_stamp(
                    pack,
                    name,
                    &blob,
                    &commit,
                    rng.pick(&["applied", "same", "kept"]),
                ),
                1 => append_stamp(pack, name, &hex40(rng), &commit, "applied"),
                _ => {}
            }
        }
    }
    let id = if rng.chance(1, 15) {
        "0100000000000000"
    } else {
        TID
    };
    let commit_row = if rng.chance(1, 15) {
        "abc".to_string()
    } else {
        commit.clone()
    };
    write(
        rdir.join("refresh.txt"),
        format!(
            "# refreshed\nid\t{id}\ncommit\t{commit_row}\ntree\t{tree}\nchecked_unix\t1\nchanged_unix\t1\n{files}"
        ),
    );
}

fn append_stamp(pack: &Path, name: &str, blob: &str, commit: &str, status: &str) {
    let p = pack.join(REFRESH_STAMP);
    let mut t = fs::read_to_string(&p).unwrap_or_default();
    t.push_str(&format!("{name}\t{blob}\t{commit}\t{status}\n"));
    write(p, t);
}

/// Where the packs are: the app's own `Documents/shaders`, a cache profile under it, or an exported game's bundle folder
fn draw_packs_root(rng: &mut Rng, fx: &mut Fx, drawn: &mut Drawn) {
    let root = match rng.below(5) {
        0 => fx.ctx.docs.shaders().join("classic_v1"),
        1 => fx.p("Bundle.app/ExportedGame/shaders"),
        _ => fx.ctx.docs.shaders(),
    };
    drawn.note(format!(
        "packs: {}",
        root.strip_prefix(fx.docs()).unwrap_or(&root).display()
    ));
    fx.ctx.shader_packs = root;
}

/// The pack folder's own files: its map (rows, header only), its library, its seed lists (either form, a folder in the place of one)
fn draw_pack(rng: &mut Rng, pack: &Path, ready: bool, drawn: &mut Drawn) {
    fs::create_dir_all(pack).unwrap();
    if ready {
        write(pack.join("shader_map.tsv"), shader_map(MAP_KEYS));
        write(pack.join(format!("b-{CHAIN}.img")), "IMG");
    } else if rng.coin() {
        write(pack.join("shader_map.tsv"), shader_map(0));
    }
    for (name, gz) in [(SEED_GZ, true), (SEED_TSV, false)] {
        match rng.below(10) {
            0..=4 => {}
            5 if rng.chance(1, 3) => {
                fs::create_dir_all(pack.join(name)).unwrap();
                drawn.note(format!("pack/{name}: a folder"));
            }
            _ => {
                put_seed(rng, &pack.join(name), gz, 1 + gz as u64);
                drawn.note(format!(
                    "pack/{name}: {:?} lines",
                    seed_list_lines(&pack.join(name)).ok()
                ));
            }
        }
    }
}

fn draw_config(rng: &mut Rng, fx: &mut Fx, drawn: &mut Drawn) {
    let nowait = *rng.pick(&[
        "",
        "",
        "",
        "pso_nowait=0\n",
        "pso_nowait=1\n",
        "pso_nowait= 1 \n",
        "pso_nowait=2\n",
        "pso_nowait=\n",
    ]);
    if !nowait.is_empty() {
        drawn.note(nowait.trim());
    }
    let profile = fx.p("profile.tsv");
    write(&profile, format!("title_id\t{TID}\n"));
    fx.ctx.cfg = Config::parse(&format!(
        "profile={}\ndiag_host=0\nshader_chain={CHAIN}\n{nowait}",
        profile.display()
    ));
}

fn world(rng: &mut Rng, pack_state: PackState) -> World {
    let mut fx = Fx::new();
    let mut drawn = Drawn::default();
    fx.ctx.bundle = fx.p("Bundle.app");
    fs::create_dir_all(&fx.ctx.bundle).unwrap();
    draw_config(rng, &mut fx, &mut drawn);
    draw_packs_root(rng, &mut fx, &mut drawn);
    let pack = fx.ctx.shader_packs.join(TID);
    match pack_state {
        PackState::Ready => draw_pack(rng, &pack, true, &mut drawn),
        PackState::NotBuilt => {
            if rng.coin() {
                draw_pack(rng, &pack, false, &mut drawn)
            }
        }
    }
    draw_sources(rng, &fx, &mut drawn);
    draw_programs(rng, &fx, &mut drawn);
    draw_refresh(rng, &fx, &pack, &mut drawn);
    World { fx, pack, drawn }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PackState {
    Ready,
    NotBuilt,
}

/// The seed list the host reads at the boot (`warm_paths`): beside the shader map the environment names
fn host_seed(fx: &Fx) -> Option<PathBuf> {
    let map = fx.env.get("DM_NVN_SHMAP").filter(|s| !s.is_empty())?;
    Some(seed_in(Path::new(&map).parent()?))
}

fn lines_of(p: Option<&Path>) -> Option<u64> {
    p.and_then(|p| seed_list_lines(p).ok())
}

/// The boot's own steps, in `prepare_boot`'s order, up to the draw-wait switch: what the host is given
fn boot_steps(fx: &Fx) -> (&'static str, Option<u64>) {
    set_shader_pack(&fx.ctx);
    set_shader_map(&fx.ctx);
    ibuilder_pipeline::profile::set_game_env(&fx.ctx);
    let nowait = match fx.env.get("DM_PSO_NOWAIT").as_deref() {
        Some("0") => "0",
        // not set: the host's own policy, which is "1"
        None => "1",
        Some(other) => panic!("set_pso_nowait set DM_PSO_NOWAIT={other}"),
    };
    (nowait, lines_of(host_seed(fx).as_deref()))
}

fn predict(fx: &Fx) -> (&'static str, Option<u64>) {
    let before = tree_listing(fx.docs());
    let nowait = pso_nowait_default(&fx.ctx, TID);
    let lines = predicted_seed_lines(&fx.ctx, TID);
    assert!(
        tree_listing(fx.docs()) == before,
        "the predictor changed the state it predicts from"
    );
    (nowait, lines)
}

/// For a pack that is installed (a map with rows: what the boot finds after a build or an import), the sheet's default is the boot's choice, and the seed list it
/// counted is the one the host reads.
#[test]
fn pso_nowait_default_is_what_the_boot_sets_for_an_installed_pack() {
    prop_check("pso_nowait/installed", 300, |rng, _seed| {
        let w = world(rng, PackState::Ready);
        let (p_nowait, p_lines) = predict(&w.fx);
        let (o_nowait, o_lines) = boot_steps(&w.fx);
        let _ = &w.pack;
        if (p_nowait, p_lines) != (o_nowait, o_lines) {
            return Err(format!(
                "predicted DM_PSO_NOWAIT={p_nowait} from {p_lines:?} seed lines, the boot set {o_nowait} and the host reads {o_lines:?} lines; state: {:?}",
                w.drawn.0
            ));
        }
        Ok(())
    });
}

// ---- before the pack exists: the chain writes the settings sheet after stage 2, stage 3 then builds the pack ----------------------------------

/// A shader backend that splits 40 shaders and builds a library: what stage 3 needs to make a pack, nothing translated
#[derive(Default)]
struct FakeShaders {
    builds: Mutex<u32>,
    splits: Mutex<u32>,
    /// the AIR compiler's fingerprint (`None`: the backend has none)
    air_fp: Option<String>,
    /// the GL / Vulkan layer library version (`-`: no layers)
    layers: Option<String>,
}

impl ShaderBackend for FakeShaders {
    fn split_version(&self) -> String {
        "fakesplit".into()
    }
    fn air_compiler_fp(&self) -> Option<String> {
        self.air_fp.clone()
    }
    fn layer_version(&self) -> String {
        self.layers.clone().unwrap_or_else(|| "-".into())
    }
    fn split(
        &self,
        req: &SplitRequest<'_>,
        _log: &dyn ibuilder_pipeline::log::Log,
    ) -> ibuilder_pipeline::Result<SplitResult> {
        *self.splits.lock().unwrap() += 1;
        fs::create_dir_all(req.pkg_dir)?;
        fs::create_dir_all(req.tables_dir)?;
        fs::write(req.pkg_dir.join("ps_a.bin"), b"x")?;
        fs::write(req.tables_dir.join("shader_map.tsv"), shader_map(MAP_KEYS))?;
        for t in ["shader_facts.tsv", "shader_pairs.tsv", "pso_pairs.tsv"] {
            fs::write(req.tables_dir.join(t), "#\n")?;
        }
        Ok(SplitResult {
            shaders: MAP_KEYS as usize,
            jobs_reused: 0,
            jobs_ran: 1,
        })
    }
    fn build(
        &self,
        req: &BuildRequest<'_>,
        _p: &mut dyn FnMut(&str),
    ) -> ibuilder_pipeline::Result<PathBuf> {
        *self.builds.lock().unwrap() += 1;
        fs::create_dir_all(req.out_dir.join("_work/profile").join(req.game_id))?;
        let img = req.out_dir.join(format!("b-{}.img", req.chain));
        fs::write(&img, b"image")?;
        Ok(img)
    }
    fn live_translate(
        &self,
        _req: &LiveRequest<'_>,
        _l: &dyn ibuilder_pipeline::log::Log,
    ) -> ibuilder_pipeline::Result<LiveResult> {
        Ok(LiveResult::default())
    }
}

fn wire_build(fx: &mut Fx) -> Arc<FakeShaders> {
    write(fx.p("extract/RomFS.img"), "rom");
    write(fx.p("extract/ExeFS/main"), "main");
    let romfs = fx.p("extract/RomFS.img").to_string_lossy().into_owned();
    let exe = fx.p("extract/ExeFS").to_string_lossy().into_owned();
    fx.set_cfg("romfs", &romfs);
    fx.set_cfg("exe_dir", &exe);
    fx.set_cfg("shader_free_gib", "0");
    fx.set_cfg("shader_tables", "0");
    fx.ctx.adapters.tools = Some(ibuilder_pipeline::mock::mock_tools());
    let s = Arc::new(FakeShaders::default());
    fx.ctx.adapters.shaders = Some(s.clone());
    s
}

/// A state whose pack stage 3 has not built yet (the app's own packs: an exported game builds nothing), with what the build needs. `None`: an exported game's.
fn world_before_build(rng: &mut Rng) -> Option<World> {
    let mut w = world(rng, PackState::NotBuilt);
    if !ibuilder_pipeline::shaderpack::packs_are_the_apps(&w.fx.ctx) {
        return None; // an exported game builds nothing: covered by the installed-pack property (with a pack) or never booted (without)
    }
    // stage 3 needs a profile table: the derived folder's game.tsv, or the bundle's
    if ibuilder_pipeline::profile::table_dir(&w.fx.ctx, TID).is_none() {
        write(
            w.fx.ctx.docs.derived_dir(TID).join("game.tsv"),
            format!("title_id\t{TID}\n"),
        );
        w.drawn.note("derived/game.tsv added for the build");
    }
    Some(w)
}

fn build(w: &mut World) -> Result<(), String> {
    let _shaders = wire_build(&mut w.fx);
    match ibuilder_pipeline::shaders::build_shaders(&mut w.fx.ctx) {
        Ok(Some(_)) => Ok(()),
        other => Err(format!(
            "the build made no pack ({other:?}); state: {:?}",
            w.drawn.0
        )),
    }
}

/// The settings sheet is written after stage 2 (`chain::RewriteStage`), when the app's own pack may not be built yet: with no refreshed table waiting, the default it predicts then
/// is what the boot sets once stage 3 has built the pack (the build copies the game's table folder beside the library, the boot tops it up). With one waiting, the refresh weighs it
/// against the shader keys of the map the SPLIT makes, which nothing knows before the split: that case is the next property's.
#[test]
fn pso_nowait_default_before_the_build_is_what_the_boot_sets_after_it() {
    let _one = BUILD_ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    prop_check("pso_nowait/before-build", 120, |rng, _seed| {
        let Some(mut w) = world_before_build(rng) else {
            return Ok(());
        };
        let _ = fs::remove_dir_all(w.fx.ctx.docs.profiles_refresh());
        let (p_nowait, p_lines) = predict(&w.fx);
        build(&mut w)?;
        let (o_nowait, o_lines) = boot_steps(&w.fx);
        if (p_nowait, p_lines) != (o_nowait, o_lines) {
            return Err(format!(
                "predicted DM_PSO_NOWAIT={p_nowait} from {p_lines:?} seed lines before the build, the boot after it set {o_nowait} and the host reads {o_lines:?} lines; state: {:?}",
                w.drawn.0
            ));
        }
        Ok(())
    });
}

/// The chain's own sequence, refreshed tables included: the sheet written after stage 2, stage 3 builds the pack and brings the sheet's draw-wait default up to date
/// (`settings::sync_launcher_pso_nowait`, as `chain::ShadersStage` does), then the boot: the sheet says what the boot sets.
#[test]
fn the_sheet_after_stage_3_says_what_the_boot_sets() {
    let _one = BUILD_ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    prop_check("pso_nowait/after-stage-3", 120, |rng, _seed| {
        let Some(mut w) = world_before_build(rng) else {
            return Ok(());
        };
        let (p_nowait, _) = predict(&w.fx);
        let sheet = w.fx.ctx.docs.game_dir(TID).join("launcher.json");
        write(
            &sheet,
            format!(
                "{{\"catalogue\": \"x\", \"settings\": [{{\"env\": \"DM_FPS_TARGET\", \"default\": \"30\"}}, {{\"env\": \"DM_PSO_NOWAIT\", \"default\": \"{p_nowait}\"}}]}}"
            ),
        );
        build(&mut w)?;
        ibuilder_pipeline::settings::sync_launcher_pso_nowait(&w.fx.ctx, TID);
        let doc: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&sheet).unwrap()).unwrap();
        let shown = doc["settings"][1]["default"]
            .as_str()
            .unwrap_or("?")
            .to_string();
        if doc["settings"][0]["default"] != "30" {
            return Err(format!("another row of the sheet changed: {doc}"));
        }
        let (o_nowait, o_lines) = boot_steps(&w.fx);
        if shown != o_nowait {
            return Err(format!(
                "the sheet says DM_PSO_NOWAIT={shown} after stage 3 (predicted {p_nowait} before it), the boot set {o_nowait} (the host reads {o_lines:?} lines); state: {:?}",
                w.drawn.0
            ));
        }
        Ok(())
    });
}

/// stage 3 reads process-wide switches (`shaderpack::set_*`): the tests that build take turns
static BUILD_ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

// ---- the library's state on the player screen --------------------------------------------------------------------------------------------

/// `library_state` (the player screen: « Ready », « a .shaders.tar is waiting », « missing ») against what the boot does: `install_shader_packs` unpacks a waiting tar and
/// `set_shader_pack` points the host at a library of its chain.
#[test]
fn library_state_is_what_the_boot_finds() {
    prop_check("library_state", 300, |rng, _seed| {
        let mut fx = Fx::new();
        let mut drawn = Drawn::default();
        let profile = fx.p("profile.tsv");
        write(&profile, format!("title_id\t{TID}\n"));
        let chain_row = if rng.chance(1, 4) {
            String::new()
        } else {
            format!("shader_chain={CHAIN}\n")
        };
        fx.ctx.cfg = Config::parse(&format!(
            "profile={}\ndiag_host=0\n{chain_row}",
            profile.display()
        ));
        draw_packs_root(rng, &mut fx, &mut drawn);
        let pack = fx.ctx.shader_packs.join(TID);
        if rng.chance(2, 3) {
            fs::create_dir_all(&pack).unwrap();
            match rng.below(3) {
                0 => write(pack.join("shader_map.tsv"), shader_map(MAP_KEYS)),
                1 => write(pack.join("shader_map.tsv"), shader_map(0)),
                _ => {}
            }
            let lib = rng
                .pick(&[
                    format!("b-{CHAIN}.img"),
                    "b-0123456789ab.img".to_string(),
                    format!("b-{CHAIN}"),
                    String::new(),
                ])
                .clone();
            if !lib.is_empty() {
                write(pack.join(&lib), "IMG");
                drawn.note(format!("pack/{lib}"));
            }
        }
        if rng.chance(1, 3) {
            let name = if rng.coin() {
                format!("{TID}.shaders.tar")
            } else {
                format!("{}.shaders.tar", TID.to_lowercase())
            };
            let chain = if rng.chance(3, 4) {
                CHAIN
            } else {
                "0123456789ab"
            };
            let map = shader_map(MAP_KEYS);
            let lib = format!("b-{chain}.img");
            make_pack(
                &fx.p(&name),
                TID,
                &[("shader_map.tsv", map.as_str()), (lib.as_str(), "IMG")],
            );
            drawn.note(format!("Documents/{name} ({lib})"));
        }
        if fx.ctx.cfg.get("shader_chain").is_none() {
            drawn.note("no shader_chain");
        }
        let before = tree_listing(fx.docs());
        let state = library_state(&fx.ctx, TID);
        if tree_listing(fx.docs()) != before {
            return Err("library_state changed the state".into());
        }
        // the boot's own order: `set_shader_pack` installs a waiting tar first, then points the host at the pack
        let installed = ibuilder_pipeline::shaderpack::install_shader_packs(&fx.ctx);
        let got = set_shader_pack(&fx.ctx);
        let chain = fx.ctx.cfg.get_or("shader_chain", "").to_string();
        let names: Vec<String> = fs::read_dir(&pack)
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        let has_lib = names.iter().any(|n| {
            n.starts_with("b-")
                && (chain.is_empty()
                    || *n == format!("b-{chain}.img")
                    || *n == format!("b-{chain}"))
        });
        let booted = got.is_some() && has_lib;
        let consistent = match state {
            LibraryState::Ready => booted,
            LibraryState::TarWaiting => !installed.is_empty(),
            LibraryState::Missing => installed.is_empty() && !booted,
        };
        if !consistent {
            return Err(format!(
                "library_state {state:?}; the boot installed {installed:?}, set_shader_pack {}, library of the host's chain {has_lib}; state: {:?}",
                if got.is_some() {
                    "used the pack"
                } else {
                    "found none"
                },
                drawn.0
            ));
        }
        Ok(())
    });
}

// ---- will stage 3 translate? ---------------------------------------------------------------------------------------------------------------

/// `shaders_will_build` against stage 3 itself (`do_shaders`) on the same state: whether it translated (the backend was asked to split or to build). The states
/// vary everything the build looks at before it translates: the chain, `shader_build`, `shader_manifest`, a library of this chain or another, its map,
/// `pack.txt`, the `.none` marker, the add-on images, the AIR settings, a GL / Vulkan layer library, the inputs, a waiting `<id>.shaders.tar`, an install a
/// kill cut short.
#[test]
fn shaders_will_build_is_whether_the_build_translates() {
    let _one = BUILD_ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    prop_check("shaders_will_build", 400, |rng, _seed| {
        let mut fx = Fx::new();
        let mut d = Drawn::default();
        let profile = fx.p("profile.tsv");
        write(&profile, format!("title_id\t{TID}\n"));
        let mut cfg = format!(
            "profile={}\ndiag_host=0\nshader_free_gib=0\nshader_tables=0\n",
            profile.display()
        );
        if rng.chance(9, 10) {
            cfg.push_str(&format!("shader_chain={CHAIN}\n"));
        } else {
            d.note("no chain");
        }
        match rng.below(12) {
            0 => {
                cfg.push_str("shader_build=0\n");
                d.note("shader_build=0");
            }
            1 => cfg.push_str("shader_build=1\n"),
            _ => {}
        }
        if rng.chance(1, 15) {
            let m = fx.p("manifest-dir");
            fs::create_dir_all(&m).unwrap();
            cfg.push_str(&format!("shader_manifest={}\n", m.display()));
            d.note("shader_manifest is a folder");
        }
        // the inputs
        if rng.chance(9, 10) {
            write(fx.p("extract/RomFS.img"), "rom");
        } else {
            d.note("no RomFS");
        }
        if rng.chance(9, 10) {
            write(fx.p("extract/ExeFS/main"), "main");
        } else {
            d.note("no main");
        }
        cfg.push_str(&format!(
            "romfs={}\nexe_dir={}\n",
            fx.p("extract/RomFS.img").display(),
            fx.p("extract/ExeFS").display()
        ));
        match rng.below(10) {
            0 => d.note("no profile table"),
            1..=3 => write(
                fx.p(&format!("Bundle.app/dm/games/{TID}/game.tsv")),
                format!("title_id\t{TID}\n"),
            ),
            _ => write(
                fx.ctx.docs.derived_dir(TID).join("game.tsv"),
                format!("title_id\t{TID}\n"),
            ),
        }
        fx.ctx.cfg = Config::parse(&cfg);
        fx.ctx.bundle = fx.p("Bundle.app");
        fs::create_dir_all(&fx.ctx.bundle).unwrap();
        // the add-on images (the DLC signature a library and a marker record)
        let aoc = fx.ctx.docs.game_dir(TID).join("aoc");
        let n_aoc = *rng.pick(&[0, 0, 0, 1, 2]);
        for i in 0..n_aoc {
            write(aoc.join(format!("{i}.img")), vec![0u8; 100 + i as usize]);
        }
        let dlc_now = if n_aoc == 0 {
            "-".to_string()
        } else {
            (0..n_aoc)
                .map(|i| format!("{i}:{}", 100 + i))
                .collect::<Vec<_>>()
                .join(",")
        };
        // the AIR settings
        let air_vals = ["1", "0", "on", "off", "junk"];
        if rng.chance(1, 4) {
            let v = *rng.pick(&air_vals);
            write(
                fx.ctx.docs.game_dir(TID).join("settings.tsv"),
                format!("air_emit\t{v}\n"),
            );
            d.note(format!("game air_emit {v}"));
        }
        if rng.chance(1, 4) {
            let v = *rng.pick(&air_vals);
            fx.env.set("IBUILDER_AIR_EMIT", v);
            d.note(format!("env IBUILDER_AIR_EMIT={v}"));
        }
        if rng.chance(1, 4) {
            let v = *rng.pick(&air_vals);
            write(
                fx.ctx.docs.app_settings(),
                format!("shader_air_emit\t{v}\n"),
            );
            d.note(format!("app shader_air_emit {v}"));
        }
        let air_fp = rng.coin().then(|| "fp-now".to_string());
        let layers = rng.chance(1, 5).then(|| "lv2".to_string());
        // the pack
        let pack = fx.ctx.shader_packs.join(TID);
        if rng.chance(3, 4) {
            fs::create_dir_all(&pack).unwrap();
            let lib = rng
                .pick(&[
                    format!("b-{CHAIN}.img"),
                    format!("b-{CHAIN}.img"),
                    format!("b-{CHAIN}"),
                    "b-0123456789ab.img".to_string(),
                    String::new(),
                ])
                .clone();
            if !lib.is_empty() {
                write(pack.join(&lib), "IMG");
                d.note(format!("pack/{lib}"));
            }
            match rng.below(4) {
                0 => {
                    write(pack.join("shader_map.tsv"), shader_map(0));
                    d.note("map: header only");
                }
                1 => d.note("no map"),
                _ => write(pack.join("shader_map.tsv"), shader_map(MAP_KEYS)),
            }
            if rng.chance(2, 3) {
                let mut t = String::new();
                t.push_str(rng.pick(&[
                    "made\ton this device, 2026\n",
                    "made\ton this device, 2026\n",
                    "made\ton a Mac, 2026\n",
                    "",
                ]));
                t.push_str(rng.pick(&[
                    "split\tfakesplit\n",
                    "split\tfakesplit\n",
                    "split\toldsplit\n",
                    "",
                ]));
                if rng.coin() {
                    t.push_str(&format!(
                        "dlc\t{}\n",
                        if rng.chance(3, 4) {
                            dlc_now.as_str()
                        } else {
                            "0:1"
                        }
                    ));
                }
                t.push_str(rng.pick(&["air_emit\t1\n", "air_emit\t0\n", ""]));
                t.push_str(rng.pick(&["air_emit_fp\tfp-now\n", "air_emit_fp\tfp-old\n", ""]));
                if rng.chance(1, 6) {
                    t.push_str("partial\t1\nfast_boot_built\t3\nfast_boot_total\t40\n");
                }
                if rng.chance(1, 6) {
                    write(pack.join("vk/vk_shaders.tsv"), "x\n");
                    t.push_str(rng.pick(&["layer\tvk lv2\n", "layer\tvk lv1\n"]));
                }
                d.note(format!("pack.txt {t:?}"));
                write(pack.join("pack.txt"), t);
            }
        } else if rng.chance(1, 5) {
            // a kill between the two renames of an install: the pack is `<id>.old` (recover_pack puts it back)
            let old = fx.ctx.shader_packs.join(format!("{TID}.old"));
            write(old.join(format!("b-{CHAIN}.img")), "IMG");
            write(old.join("shader_map.tsv"), shader_map(MAP_KEYS));
            d.note("<id>.old only");
        }
        if rng.chance(1, 6) {
            let mut t = format!(
                "the split found 0 shaders\n{}",
                rng.pick(&[
                    format!("dlc {dlc_now}\n"),
                    "dlc 0:1\n".to_string(),
                    String::new()
                ])
            );
            t.push_str(rng.pick(&["split fakesplit\n", "split oldsplit\n", ""]));
            t.push_str(rng.pick(&["layers lv2\n", ""]));
            d.note(format!(".none {t:?}"));
            write(fx.ctx.shader_packs.join(format!("{TID}.none")), t);
        }
        // imported packs waiting: of this id (any name, any case) or another, a library of this chain or another, a map with rows or not, a `pack.txt` or not, refused or not
        for k in 0..*rng.pick(&[0, 0, 0, 0, 0, 1, 1, 2]) {
            let map = shader_map(*rng.pick(&[MAP_KEYS, MAP_KEYS, 0]));
            let lib = rng
                .pick(&[
                    format!("b-{CHAIN}.img"),
                    format!("b-{CHAIN}.img"),
                    format!("b-{CHAIN}/lib.metallib"),
                    "b-0123456789ab.img".to_string(),
                ])
                .clone();
            let txt = rng
                .pick(&[
                    "",
                    "made\ton a Mac, 2026\n",
                    "made\ton this device, 2026\nsplit\toldsplit\n",
                    "made\ton this device, 2026\nsplit\tfakesplit\npartial\t1\n",
                ])
                .to_string();
            let mut files = vec![("shader_map.tsv", map.as_str()), (lib.as_str(), "IMG")];
            if !txt.is_empty() {
                files.push(("pack.txt", txt.as_str()));
            }
            let lower = TID.to_lowercase();
            let top = *rng.pick(&[TID, TID, lower.as_str(), "0100000000000000", "not-an-id"]);
            let names = [
                format!("{TID}.shaders.tar"),
                format!("import{k}.SHADERS.tar"),
            ];
            let name = rng.pick(&names).as_str();
            let path = fx.p(name);
            if rng.chance(1, 8) {
                make_pack(&path, "", &[("stray.txt", "x")]); // members outside one <id>/ folder: refused
                d.note(format!("{name}: refused"));
            } else {
                make_pack(&path, top, &files);
                d.note(format!(
                    "{name}: {top}/ {lib} map {} pack.txt {txt:?}",
                    map.lines().count()
                ));
            }
        }
        let shaders = Arc::new(FakeShaders {
            air_fp,
            layers,
            ..Default::default()
        });
        fx.ctx.adapters.tools = Some(ibuilder_pipeline::mock::mock_tools());
        fx.ctx.adapters.shaders = Some(shaders.clone());

        let before = tree_listing(fx.docs());
        let will = ibuilder_pipeline::shaders::shaders_will_build(&fx.ctx);
        if tree_listing(fx.docs()) != before {
            return Err(format!(
                "shaders_will_build changed the state; state: {:?}",
                d.0
            ));
        }
        let r = ibuilder_pipeline::shaders::do_shaders(&mut fx.ctx);
        let translated = *shaders.splits.lock().unwrap() + *shaders.builds.lock().unwrap() > 0;
        if will != translated {
            return Err(format!(
                "shaders_will_build {will}, the build {} ({r:?}); state: {:?}",
                if translated {
                    "translated"
                } else {
                    "did not translate"
                },
                d.0
            ));
        }
        // the fixed point: a library the build just made is one it would not make again
        if translated
            && matches!(r, Ok(Some(_)))
            && ibuilder_pipeline::shaders::shaders_will_build(&fx.ctx)
        {
            return Err(format!(
                "after the build, shaders_will_build still says it would build; state: {:?}",
                d.0
            ));
        }
        Ok(())
    });
}

// ---- the divergences the properties found, each as its smallest state (regressions) -----------------------------------------------------------------------------

/// The app's own packs, a ready pack of the chain: the state the pso regressions start from
fn ready_app_pack() -> World {
    let mut fx = Fx::new();
    fx.ctx.bundle = fx.p("Bundle.app");
    fs::create_dir_all(&fx.ctx.bundle).unwrap();
    let profile = fx.p("profile.tsv");
    write(&profile, format!("title_id\t{TID}\n"));
    fx.ctx.cfg = Config::parse(&format!(
        "profile={}\ndiag_host=0\nshader_chain={CHAIN}\n",
        profile.display()
    ));
    fx.ctx.shader_packs = fx.ctx.docs.shaders();
    let pack = fx.ctx.shader_packs.join(TID);
    write(pack.join("shader_map.tsv"), shader_map(MAP_KEYS));
    write(pack.join(format!("b-{CHAIN}.img")), "IMG");
    World {
        fx,
        pack,
        drawn: Drawn::default(),
    }
}

fn big_list(tag: u64) -> String {
    seed_text(&mut Rng::new(tag), PSO_NOWAIT_BIG_LIST_LINES + 5, 0, 0, tag)
}

/// The first source that has a seed list is the one the top-up takes: when it is over the size cap it is skipped, and the next source's list is NOT taken instead
/// (the predictor filtered the sources by the cap and counted the bundle's list).
#[test]
fn regression_an_oversized_first_source_is_not_replaced_by_the_next() {
    let w = ready_app_pack();
    put_oversized(&w.fx.ctx.docs.derived_dir(TID).join(SEED_TSV));
    write(
        w.fx.ctx.bundle.join("dm/games").join(TID).join(SEED_TSV),
        big_list(1),
    );
    let predicted = predict(&w.fx);
    let booted = boot_steps(&w.fx);
    assert_eq!(booted.1, None, "the boot reads no list");
    assert_eq!(predicted, booted);
}

/// A folder named like the seed list in the pack: the top-up never replaces it, so the host reads no list (the predictor counted the source's)
#[test]
fn regression_a_folder_in_the_place_of_the_seed_blocks_the_copy() {
    let w = ready_app_pack();
    fs::create_dir_all(w.pack.join(SEED_TSV)).unwrap();
    write(
        w.fx.ctx.bundle.join("dm/games").join(TID).join(SEED_TSV),
        big_list(2),
    );
    let predicted = predict(&w.fx);
    let booted = boot_steps(&w.fx);
    assert_eq!(booted.1, None);
    assert_eq!(predicted, booted);
}

/// An exported game's packs are never topped up: the sources' lists never reach it (the predictor counted them)
#[test]
fn regression_an_exported_games_pack_takes_no_source_list() {
    let mut w = ready_app_pack();
    let root = w.fx.p("Bundle.app/ExportedGame/shaders");
    ibuilder_pipeline::testutil::copy_tree(&w.pack, &root.join(TID)).unwrap();
    w.fx.ctx.shader_packs = root;
    write(w.fx.ctx.docs.derived_dir(TID).join(SEED_TSV), big_list(3));
    let predicted = predict(&w.fx);
    let booted = boot_steps(&w.fx);
    assert_eq!(booted.1, None);
    assert_eq!(predicted, booted);
}

/// A refreshed list replaces the pack's, the mesh rows (`G`) excepted: the pack's own are kept. The host reads the MERGED list (the predictor counted the refreshed file):
/// here 9,999 rows of the refresh plus the pack's 3 mesh rows cross the big-list threshold that the refreshed file alone does not.
#[test]
fn regression_the_refresh_is_counted_merged() {
    let w = ready_app_pack();
    let mut rng = Rng::new(4);
    write(w.pack.join(SEED_TSV), seed_text(&mut rng, 3, 0, 3, 4));
    let fresh = seed_text(
        &mut rng,
        PSO_NOWAIT_BIG_LIST_LINES - 1,
        PSO_NOWAIT_BIG_LIST_LINES - 1,
        0,
        5,
    );
    let rdir = w.fx.ctx.docs.profiles_refresh().join(TID);
    write(rdir.join(SEED_TSV), &fresh);
    let (commit, tree) = (hex40(&mut rng), hex40(&mut rng));
    write(
        rdir.join("refresh.txt"),
        format!(
            "id\t{TID}\ncommit\t{commit}\ntree\t{tree}\nchecked_unix\t1\nchanged_unix\t1\nfile\t{SEED_TSV}\t{}\t{}\n",
            fresh.len(),
            blob_of(fresh.as_bytes())
        ),
    );
    let predicted = predict(&w.fx);
    let booted = boot_steps(&w.fx);
    assert_eq!(
        booted.1,
        Some(PSO_NOWAIT_BIG_LIST_LINES + 2),
        "the refreshed rows and the pack's mesh rows"
    );
    assert_eq!(predicted, booted);
}

/// A pack stage 3 has not built yet: the build replaces the folder with a fresh one holding the table folder's lists, so a list left in the old folder is not what the
/// boot reads (the predictor counted it)
#[test]
fn regression_before_the_build_the_old_folders_list_does_not_count() {
    let _one = BUILD_ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let mut w = ready_app_pack();
    fs::remove_file(w.pack.join(format!("b-{CHAIN}.img"))).unwrap();
    write(w.pack.join("shader_map.tsv"), shader_map(0));
    write(w.pack.join(SEED_TSV), big_list(6));
    write(
        w.fx.ctx.docs.derived_dir(TID).join("game.tsv"),
        format!("title_id\t{TID}\n"),
    );
    let predicted = predict(&w.fx);
    build(&mut w).unwrap();
    let booted = boot_steps(&w.fx);
    assert_eq!(booted.1, None);
    assert_eq!(predicted, booted);
}

/// A waiting tar is installed before the boot looks at the pack: « Ready » for the pack in place was wrong when the tar replaces it. One made for another engine does not replace the right
/// library (`shaderpack::replaces_the_only_library`): the pack in place is what the boot finds
#[test]
fn regression_a_waiting_tar_beside_a_ready_pack_is_what_the_player_sees() {
    let w = ready_app_pack();
    let map = shader_map(MAP_KEYS);
    let ours = format!("b-{CHAIN}.img");
    for (image, state) in [
        (ours.as_str(), LibraryState::TarWaiting),
        ("b-0123456789ab.img", LibraryState::Ready),
    ] {
        make_pack(
            &w.fx.p(&format!("{TID}.shaders.tar")),
            TID,
            &[("shader_map.tsv", map.as_str()), (image, "IMG")],
        );
        assert_eq!(library_state(&w.fx.ctx, TID), state, "{image}");
    }
}

/// The stage 3 state a memory restart is decided on: the game, its inputs and a backend that counts what it is asked
fn stage3_world() -> (Fx, Arc<FakeShaders>) {
    let mut fx = Fx::new();
    let profile = fx.p("profile.tsv");
    write(&profile, format!("title_id\t{TID}\n"));
    fx.ctx.cfg = Config::parse(&format!(
        "profile={}\ndiag_host=0\nshader_chain={CHAIN}\n",
        profile.display()
    ));
    write(
        fx.ctx.docs.derived_dir(TID).join("game.tsv"),
        format!("title_id\t{TID}\n"),
    );
    let s = wire_build(&mut fx);
    (fx, s)
}

fn translated(s: &FakeShaders) -> bool {
    *s.splits.lock().unwrap() + *s.builds.lock().unwrap() > 0
}

/// `<id>.old` and no `<id>` (a kill between an install's two renames): stage 3 puts it back first and has nothing to build (the predictor saw no pack and said build)
#[test]
fn regression_a_pack_cut_short_in_its_install_is_put_back_not_rebuilt() {
    let _one = BUILD_ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let (mut fx, s) = stage3_world();
    let old = fx.ctx.shader_packs.join(format!("{TID}.old"));
    write(old.join(format!("b-{CHAIN}.img")), "IMG");
    write(old.join("shader_map.tsv"), shader_map(MAP_KEYS));
    assert!(!ibuilder_pipeline::shaders::shaders_will_build(&fx.ctx));
    ibuilder_pipeline::shaders::do_shaders(&mut fx.ctx).unwrap();
    assert!(!translated(&s));
}

/// A waiting tar is installed first: stage 3 builds iff the pack it installs lacks this chain's library (the predictor judged the pack in place)
#[test]
fn regression_a_waiting_tar_decides_whether_stage_3_builds() {
    let _one = BUILD_ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    for (lib, builds) in [
        (format!("b-{CHAIN}.img"), false),
        ("b-0123456789ab.img".to_string(), true),
    ] {
        let (mut fx, s) = stage3_world();
        let map = shader_map(MAP_KEYS);
        make_pack(
            &fx.p("import.shaders.tar"),
            TID,
            &[("shader_map.tsv", map.as_str()), (lib.as_str(), "IMG")],
        );
        // no pack in place: with a library of this chain, only the tar keeps stage 3 from building
        let before = tree_listing(fx.docs());
        assert_eq!(
            ibuilder_pipeline::shaders::shaders_will_build(&fx.ctx),
            builds,
            "{lib}"
        );
        assert!(
            tree_listing(fx.docs()) == before,
            "the predictor changed the state"
        );
        ibuilder_pipeline::shaders::do_shaders(&mut fx.ctx).unwrap();
        assert_eq!(translated(&s), builds, "{lib}");
    }
}

/// A GL / Vulkan layer library built with the AIR compiler while it is now off: the build sets the whole pack aside (`stale_air_emit`, as for a split or DLC change) and makes
/// it again (the predictor's layer branch skipped the AIR check and said nothing to build). Found by the 2,000-seed soak (seed 948).
#[test]
fn regression_a_layer_pack_stale_for_air_is_rebuilt() {
    let _one = BUILD_ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let (mut fx, _) = stage3_world();
    let s = Arc::new(FakeShaders {
        layers: Some("lv2".into()),
        ..Default::default()
    });
    fx.ctx.adapters.shaders = Some(s.clone());
    fx.env.set("IBUILDER_AIR_EMIT", "off");
    let pack = fx.ctx.shader_packs.join(TID);
    write(pack.join("vk/vk_shaders.tsv"), "x\n");
    write(
        pack.join("pack.txt"),
        "made\ton this device, 2026\nsplit\tfakesplit\nair_emit\t1\nlayer\tvk lv2\n",
    );
    assert!(ibuilder_pipeline::shaders::shaders_will_build(&fx.ctx));
    ibuilder_pipeline::shaders::do_shaders(&mut fx.ctx).unwrap();
    assert!(translated(&s));
}
