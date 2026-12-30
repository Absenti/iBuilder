//! `DM_PSO_PREPARE_PERCENT` (engine patch 0412) and `pipeline_prepare_mode` (Rien / Base / Tout, default Base):
//! what the host builds BEFORE the first frame, and `pso_mtl4=auto` falling back to Bases mode on packs with text `*_bp.metal` pulling libraries.
//! These tests run on hand-made seed lists (every machine), plus checks on the engine's own `pso_manifest.tsv` files that skip, loudly, when the engine checkout is not there (`ibuilder_testkit::skip`, docs/CONVENTIONS.md).

mod common;

use common::*;
use ibuilder_pipeline::boot::prepare_boot;
use ibuilder_pipeline::env::Env;
use ibuilder_pipeline::profile::*;
use ibuilder_pipeline::settings::{apply_env_files, apply_game_settings};
use ibuilder_pipeline::shaderpack::pack_has_text_bp;
use std::fs;
use std::path::Path;

const TID: &str = "0400486024DEC000";
const VAR: &str = "DM_PSO_PREPARE_PERCENT";

/// A seed list with `data` data lines (S / R / C rows of the engine's shape) behind a comment header.
fn seed(data: usize) -> String {
    let mut s = String::from("# Prewarm seed list (a hand-made fixture)\n");
    for i in 0..data {
        match i % 3 {
            0 => s.push_str(&format!("S\tk{i:08x}\t{}\n", i % 5)),
            1 => s.push_str(&format!("R\t{i:064x}\n")),
            _ => s.push_str(&format!("C\tc{i:08x}\n")),
        }
    }
    s
}

/// A game on the phone as `prepare_boot` leaves it when it reaches `set_game_env`: the profile names the title, the shader map is the pack's (`DM_NVN_SHMAP`), and the pack holds a seed list of
/// `seed_lines` data lines (`None`: no `pso_manifest.tsv` at all).
fn game(seed_lines: Option<usize>) -> Fx {
    let mut fx = Fx::new();
    fx.profile(&format!("title_id\t{TID}\n"));
    let pack = fx.p(&format!("shaders/{TID}"));
    fx.env.set(
        "DM_NVN_SHMAP",
        &pack.join("shader_map.tsv").to_string_lossy(),
    );
    if let Some(n) = seed_lines {
        write(pack.join("pso_manifest.tsv"), seed(n));
    }
    fx
}

fn pack_manifest(fx: &Fx) -> std::path::PathBuf {
    fx.p(&format!("shaders/{TID}/pso_manifest.tsv"))
}

// ---- the count -----------------------------------------------------------------------------------------------------------------------------

#[test]
fn the_count_is_the_hosts_own_data_lines() {
    // nvn_mtl.m warm_parse: `l.length && ![l hasPrefix:@"#"]` over the text split at "\n"
    let fx = Fx::new();
    let p = fx.p("list.tsv");
    let cases: &[(&[u8], u64)] = &[
        (b"", 0),
        (b"\n", 0),
        (b"\n\n\n", 0),
        (b"a", 1),
        (b"a\n", 1),
        (b"a\nb", 2),
        (b"#only a comment\n", 0),
        (b"# h\n\nS\tk\t1\n\n#c\nR\tabc\nC\tdef", 3),
        (b"a\r\nb\r\n", 2),
        (b"S\t\xff\xfe\t1\n#\xff\n\xc0\n", 2),
        (b"a\n#b\n#c\nd\n\n\ne\n", 3),
    ];
    for (bytes, want) in cases {
        write(&p, bytes);
        assert_eq!(
            seed_list_lines(&p).unwrap(),
            *want,
            "{:?}",
            String::from_utf8_lossy(bytes)
        );
    }
}

#[test]
fn the_count_streams_across_buffer_edges_and_very_long_lines() {
    // the reader keeps a 32 KiB buffer: lines that end exactly on its edge, straddle it, and are longer than it must count as the naive split does
    let fx = Fx::new();
    let p = fx.p("big.tsv");
    let mut text = String::new();
    let mut state = 0x2545_f491_4f6c_dd1du64;
    let mut next = || {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (state >> 33) as usize
    };
    for _ in 0..4000 {
        match next() % 10 {
            0 => {}                                                        // an empty line
            1 => text.push_str(&format!("#{}", "c".repeat(next() % 200))), // a comment
            _ => text.push_str(&format!("S{}", "x".repeat(next() % 120))), // a data line
        }
        text.push('\n');
    }
    text.push_str(&format!("S{}\n", "y".repeat(100_000))); // longer than the buffer
    text.push_str(&format!("#{}\n", "z".repeat(70_000))); // a comment longer than the buffer
    text.push_str(&"\n".repeat(40_000)); // blank lines across several buffers
    text.push_str("S-the last line has no newline");
    write(&p, &text);
    assert!(text.len() > 5 * 32 * 1024);
    let naive = text
        .split('\n')
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .count() as u64;
    assert_eq!(seed_list_lines(&p).unwrap(), naive);
}

#[test]
fn a_path_that_is_not_a_readable_file_is_an_error_never_a_panic() {
    let fx = Fx::new();
    assert_eq!(
        seed_list_lines(&fx.p("no/such/list.tsv"))
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::NotFound
    );
    fs::create_dir_all(fx.p("a-folder")).unwrap();
    assert!(seed_list_lines(&fx.p("a-folder")).is_err());
}

// ---- the choice -------------------------------------------------------------------------------------------------------------------------------

const HEAD: &str = "DM_PSO_PREBUILD_HEAD";
const PREPARE: &str = "DM_PSO_PREPARE";

fn set_app_prepare_mode(fx: &Fx, mode: &str) {
    write(
        fx.p("gameapp.settings.tsv"),
        format!("{PIPELINE_PREPARE_MODE_KEY}\t{mode}\n"),
    );
}

/// Builds a valid DMROMFS1 library image (root dir at entry 0, files at entries 1..=len).
fn make_dmromfs1(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut data = vec![0u8; 32];
    let mut ents = Vec::new();
    let mut pool = Vec::new();
    for (n, b) in files {
        let off = data.len() as u64;
        data.extend_from_slice(b);
        while !data.len().is_multiple_of(16) {
            data.push(0);
        }
        ents.push((off, b.len() as u64, pool.len() as u32, n.len() as u16));
        pool.extend_from_slice(n.as_bytes());
    }
    let count = files.len() as u64 + 1;
    let mut index = Vec::new();
    index.extend_from_slice(&1u64.to_le_bytes());
    index.extend_from_slice(&(count - 1).to_le_bytes());
    index.extend_from_slice(&[0u8; 8]);
    for (off, sz, nat, nlen) in ents {
        index.extend_from_slice(&off.to_le_bytes());
        index.extend_from_slice(&sz.to_le_bytes());
        index.extend_from_slice(&nat.to_le_bytes());
        index.extend_from_slice(&nlen.to_le_bytes());
        index.push(1); // regular file
        index.push(0);
    }
    index.extend_from_slice(&pool);
    let ioff = data.len() as u64;
    let mut out = data;
    out[..8].copy_from_slice(b"DMROMFS1");
    out[8..16].copy_from_slice(&ioff.to_le_bytes());
    out[16..24].copy_from_slice(&(index.len() as u64).to_le_bytes());
    out[24..32].copy_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&index);
    out
}

#[test]
fn by_default_base_prepares_the_head_of_the_lists_and_no_pairs_before_frame_0() {
    let cases: &[(Option<usize>, Option<&str>)] = &[
        (None, None),
        (Some(0), None),
        (Some(500), None),
        (Some(1_231), Some("41")),
        (Some(1_516), Some("33")),
        (Some(19_109), Some("3")),
        (Some(25_163), Some("2")),
        (Some(29_015), Some("2")),
    ];
    for (n, want_pct) in cases {
        let fx = game(*n);
        set_game_env(&fx.ctx);
        assert_eq!(
            fx.env.get(PREPARE),
            None,
            "{n:?}: Base does not disable prepare"
        );
        assert_eq!(
            fx.env.get(VAR).as_deref(),
            *want_pct,
            "{n:?}: Base sets head percent (~500 lines) when list > 500"
        );
        assert_eq!(
            fx.env.get(HEAD).as_deref(),
            Some("0"),
            "{n:?}: Base skips shader pairs before frame 0"
        );
        assert_eq!(fx.env.get("DM_PSO_PREPARE_TAIL"), None);
    }
}

#[test]
fn pipeline_prepare_mode_all_prepares_every_line_and_every_pair_when_hybrids_are_active() {
    for n in [None, Some(0usize), Some(500), Some(1516), Some(25_163)] {
        let fx = game(n);
        set_app_prepare_mode(&fx, "all");
        set_game_env(&fx.ctx);
        assert_eq!(
            fx.env.get(VAR),
            None,
            "{n:?}: nothing set, the host's default (100: every line) stays"
        );
        assert_eq!(fx.env.get(HEAD).as_deref(), Some("all"), "{n:?}");
        assert_eq!(fx.env.get("DM_PSO_PREPARE_TAIL"), None);
        assert!(
            fx.log
                .any(|l| l.contains(VAR) && l.contains("pipeline_prepare_mode=all")),
            "{:?}",
            fx.log.lines()
        );
        assert!(
            fx.log
                .any(|l| l.contains("DM_PSO_PREBUILD_HEAD=all (pipeline_prepare_mode=all")),
            "{:?}",
            fx.log.lines()
        );
    }
}

#[test]
fn a_chosen_pair_head_or_a_chosen_short_share_is_not_overridden() {
    // a DM_PSO_PREBUILD_HEAD already there (env.txt) wins in both Base and All
    for mode in ["base", "all"] {
        let fx = game(Some(14_753));
        set_app_prepare_mode(&fx, mode);
        write(fx.p("env.txt"), "DM_PSO_PREBUILD_HEAD=8\n");
        apply_env_files(&fx.ctx);
        set_game_env(&fx.ctx);
        assert_eq!(fx.env.get(HEAD).as_deref(), Some("8"), "mode={mode}");
    }
    // a share of the lists under 100 asked for a short start: the pairs keep the host's own rule
    let fx = game(Some(14_753));
    fx.env.set(VAR, "5");
    set_game_env(&fx.ctx);
    assert_eq!(fx.env.get(HEAD), None);
    let mut fx = game(Some(14_753));
    fx.set_cfg("pso_prepare_percent", "30");
    set_game_env(&fx.ctx);
    assert_eq!(fx.env.get(HEAD), None);
    // 100 in config builds all lists + all pairs when hybrids are active
    let mut fx = game(Some(14_753));
    fx.set_cfg("pso_prepare_percent", "100");
    set_game_env(&fx.ctx);
    assert_eq!(fx.env.get(HEAD).as_deref(), Some("all"));
}

#[test]
fn the_head_is_about_500_lines_whatever_the_length_of_the_list() {
    // the share: ceil(500 * 100 / lines), within 1..=99
    assert_eq!(pso_head_percent(500), None);
    assert_eq!(pso_head_percent(501), Some(99));
    assert_eq!(pso_head_percent(1000), Some(50));
    assert_eq!(pso_head_percent(1516), Some(33)); // Mario Kart 8 Deluxe's list: about 500 lines
    assert_eq!(pso_head_percent(5405), Some(10)); // Nintendo Switch Sports Resort
    assert_eq!(pso_head_percent(14_753), Some(4)); // Ocarina of Time, the engine's list
    assert_eq!(pso_head_percent(25_163), Some(2)); // Ocarina of Time, the pack built on the phone (device log 2026-11-20)
    assert_eq!(pso_head_percent(50_000), Some(1));
    assert_eq!(
        pso_head_percent(10_000_000),
        Some(1),
        "never under 1%: the host's knob cannot say less"
    );
    // the head the host takes is about 500 lines (it rounds per task; here one line = one task)
    for lines in [501u64, 777, 1516, 5405, 14_753, 25_163, 49_999] {
        let p = pso_head_percent(lines).unwrap() as u64;
        let head = (lines * p).div_ceil(100);
        // one percent step is lines / 100 lines: the head is within one step of 500
        let step = lines.div_ceil(100);
        assert!(
            (500 - step..=500 + step).contains(&head),
            "{lines} lines at {p}%: head {head}"
        );
    }
}

#[test]
fn comments_and_blank_lines_are_not_counted() {
    let fx = game(None);
    write(
        pack_manifest(&fx),
        format!(
            "{}{}",
            seed(500),
            "# a\n# b\n# c\n# d\n# e\n# f\n# g\n# h\n# i\n\n\n\n\n\n\n"
        ),
    );
    assert_eq!(seed_list_lines(&pack_manifest(&fx)).unwrap(), 500);
}

#[test]
fn a_value_already_in_the_environment_wins() {
    for have in ["100", "80", "50", "1"] {
        let fx = game(Some(14_753));
        fx.env.set(VAR, have);
        set_game_env(&fx.ctx);
        assert_eq!(
            fx.env.get(VAR).as_deref(),
            Some(have),
            "a harness / settings value is not replaced"
        );
        assert!(
            fx.log.any(|l| l.contains(VAR)
                && l.contains("left alone")
                && l.contains(&format!("already {have}"))),
            "{:?}",
            fx.log.lines()
        );
    }
    // an empty value is no choice (`if os.environ.get(...)`, as DM_PSO_NOWAIT and DM_FONT_DIR)
    let fx = game(Some(14_753));
    fx.env.set(VAR, "");
    set_game_env(&fx.ctx);
    assert_eq!(
        fx.env.get(VAR).as_deref(),
        Some("4"),
        "Base default applies when VAR is empty"
    );
    assert_eq!(fx.env.get(HEAD).as_deref(), Some("0"));
}

#[test]
fn an_env_txt_line_wins() {
    // the real path: the boot reads env.txt (apply_env_files) before set_game_env
    let fx = game(Some(14_753));
    write(
        fx.p(&format!("games/{TID}/env.txt")),
        "# the default, said\nDM_PSO_PREPARE_PERCENT=100\n",
    );
    assert_eq!(
        apply_env_files(&fx.ctx).get(VAR).map(String::as_str),
        Some("100")
    );
    set_game_env(&fx.ctx);
    assert_eq!(
        fx.env.get(VAR).as_deref(),
        Some("100"),
        "the host reads 100 = all before the first frame"
    );
    assert!(fx.log.contains("left alone"));
    // and an env.txt line with another share is taken as is
    let fx = game(Some(1516));
    write(fx.p("env.txt"), "DM_PSO_PREPARE_PERCENT=25\n");
    apply_env_files(&fx.ctx);
    set_game_env(&fx.ctx);
    assert_eq!(fx.env.get(VAR).as_deref(), Some("25"));
}

#[test]
fn the_config_key_100_leaves_it_alone_and_another_share_is_set() {
    // 100: the host's default, whatever the list
    let mut fx = game(Some(14_753));
    fx.set_cfg("pso_prepare_percent", "100");
    set_game_env(&fx.ctx);
    assert_eq!(fx.env.get(VAR), None);
    assert!(
        fx.log.any(|l| l.contains(VAR)
            && l.contains("left alone")
            && l.contains("pso_prepare_percent=100")),
        "{:?}",
        fx.log.lines()
    );
    // 30: set, with a large list, a short one and none at all (the config is an explicit choice: no count is needed)
    for seed_lines in [Some(14_753), Some(1516), None] {
        let mut fx = game(seed_lines);
        fx.set_cfg("pso_prepare_percent", "30");
        set_game_env(&fx.ctx);
        assert_eq!(fx.env.get(VAR).as_deref(), Some("30"), "{seed_lines:?}");
        assert!(fx.log.contains("game env: DM_PSO_PREPARE_PERCENT=30 (pso_prepare_percent=30 in the config: only the first 30% of the prewarm lists is built before the first frame, the rest in the background)"), "{:?}", fx.log.lines());
    }
    // the config key and 1..=99 bounds
    for n in ["1", "99", " 75 "] {
        let mut fx = game(Some(100));
        fx.set_cfg("pso_prepare_percent", n);
        set_game_env(&fx.ctx);
        assert_eq!(fx.env.get(VAR).as_deref(), Some(n.trim()));
    }
    // an env.txt / harness value still beats the config key
    let mut fx = game(Some(14_753));
    fx.set_cfg("pso_prepare_percent", "30");
    fx.env.set(VAR, "60");
    set_game_env(&fx.ctx);
    assert_eq!(fx.env.get(VAR).as_deref(), Some("60"));
}

#[test]
fn a_config_value_that_is_not_a_share_is_said_and_ignored() {
    for bad in ["abc", "0", "101", "-5", "50.5", "50%", "1e2"] {
        let mut fx = game(Some(14_753));
        fx.set_cfg("pso_prepare_percent", bad);
        set_game_env(&fx.ctx);
        assert_eq!(
            fx.env.get(VAR).as_deref(),
            Some("4"),
            "`{bad}`: falls through to Base default (4%)"
        );
        assert_eq!(fx.env.get(HEAD).as_deref(), Some("0"), "`{bad}`");
        assert!(
            fx.log
                .any(|l| l.contains("pso_prepare_percent=") && l.contains("ignored")),
            "{bad}: {:?}",
            fx.log.lines()
        );
    }
}

// the list the host reads still decides the pipeline wait (`DM_PSO_NOWAIT`): these two counted it through the lists' share before
#[test]
fn the_list_counted_is_the_one_the_host_reads_beside_its_shader_map() {
    // nvn_mtl.m warm_paths: pso_manifest.tsv beside g_shmap_path (DM_NVN_SHMAP): without a pack the map is the derived one
    let fx = game(Some(14_753));
    write(
        fx.p(&format!("profile-derived/{TID}/pso_manifest.tsv")),
        seed(100),
    );
    fx.env.set(
        "DM_NVN_SHMAP",
        &fx.p(&format!("profile-derived/{TID}/shader_map.tsv"))
            .to_string_lossy(),
    );
    set_game_env(&fx.ctx);
    assert_eq!(fx.env.get("DM_PSO_NOWAIT").as_deref(), Some("0"));
    // no DM_NVN_SHMAP yet: the game's pack folder
    let fx = game(Some(14_753));
    fx.env.remove("DM_NVN_SHMAP");
    set_game_env(&fx.ctx);
    assert_eq!(fx.env.get("DM_PSO_NOWAIT"), None);
}

#[test]
fn dm_pso_manifest_names_the_list_the_host_reads() {
    let fx = game(Some(14_753));
    fx.env.set("DM_PSO_MANIFEST", "off");
    set_game_env(&fx.ctx);
    assert_eq!(fx.env.get("DM_PSO_NOWAIT").as_deref(), Some("0"));
    let fx = game(Some(400));
    write(fx.p("harness-list.tsv"), seed(12_000));
    fx.env.set(
        "DM_PSO_MANIFEST",
        &fx.p("harness-list.tsv").to_string_lossy(),
    );
    set_game_env(&fx.ctx);
    assert_eq!(fx.env.get("DM_PSO_NOWAIT"), None);
}

#[test]
fn the_boot_sequence_sets_it_after_env_txt_and_the_shader_pack() {
    // prepare_boot: env.txt, the profile, the pack, then set_game_env: an env.txt line still wins
    let build = |env_txt: Option<&str>| {
        let fx = game(None);
        let pack = fx.p(&format!("shaders/{TID}"));
        write(pack.join("shader_map.tsv"), rows(3));
        write(pack.join("b-19d183a2b462.img"), "library");
        write(pack.join("pso_manifest.tsv"), seed(14_753));
        fx.env.remove("DM_NVN_SHMAP"); // the boot sets it itself, from the pack
        if let Some(t) = env_txt {
            write(fx.p(&format!("games/{TID}/env.txt")), t);
        }
        prepare_boot(&fx.ctx);
        fx
    };
    let fx = build(None);
    assert_eq!(
        fx.env.get("DM_NVN_SHMAP"),
        Some(
            fx.p(&format!("shaders/{TID}/shader_map.tsv"))
                .to_string_lossy()
                .into_owned()
        )
    );
    assert_eq!(
        fx.env.get(VAR).as_deref(),
        Some("4"),
        "{:?}",
        fx.log.lines()
    );
    // the boot also applies the settings' Profile: Ocarina of Time starts at Memory saver, whose background pass is the gentle one of `prewarm=low` (settings::PRESET_MEMORY_VALUES)
    assert_eq!(fx.env.get("DM_PSO_PREPARE_TAIL").as_deref(), Some("1"));
    // Memory saver builds no pair (DM_PSO_PREBUILD=0), so DM_PSO_PREBUILD_HEAD is left unset
    assert_eq!(fx.env.get("DM_PSO_PREBUILD").as_deref(), Some("0"));
    assert_eq!(fx.env.get(HEAD), None);
    let fx = build(Some(
        "DM_PSO_PREPARE_PERCENT=100\nDM_PSO_PREPARE_THREADS=12\n",
    ));
    assert_eq!(
        fx.env.get(VAR).as_deref(),
        Some("100"),
        "{:?}",
        fx.log.lines()
    );
    assert_eq!(
        fx.env.get("DM_PSO_PREPARE_THREADS").as_deref(),
        Some("12"),
        "an env.txt thread count reaches the host untouched"
    );
}

// ---- the game's env.txt starting point (app/profiles) ------------------------------------------------------------------------------------------------

/// The Ocarina of Time env.txt documents the three switches as COMMENTED examples: loaded as the app loads it, it adds no active line, the app's default stays (everything), and the documented
/// `DM_PSO_PREPARE_PERCENT=100` line, uncommented, says it.
#[test]
fn the_ocarina_env_txt_documents_the_switches_without_activating_any() {
    let src =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../app/profiles/0400486024DEC000.env.txt");
    if !ibuilder_testkit::have(&src) {
        return;
    }
    let text = fs::read_to_string(&src).unwrap();
    for name in [
        "DM_PSO_PREPARE_PERCENT",
        "DM_PSO_PREPARE_TAIL",
        "DM_PSO_PREPARE_THREADS",
    ] {
        assert!(
            text.contains(&format!("# {name}=")),
            "{name} has a commented example in the file"
        );
    }
    let fx = game(Some(14_753));
    write(fx.p(&format!("games/{TID}/env.txt")), &text);
    let got = apply_env_files(&fx.ctx);
    assert_eq!(
        got.keys().map(String::as_str).collect::<Vec<_>>(),
        ["DM_FPS_TARGET", "DM_OPMODE", "DM_SHOW_FPS", "DM_UPSCALER"],
        "only the lines that were active before the block"
    );
    set_game_env(&fx.ctx);
    assert_eq!(
        fx.env.get(VAR).as_deref(),
        Some("4"),
        "the app's Base default (4% for 14,753 lines), with the file as shipped"
    );
    assert_eq!(fx.env.get(HEAD).as_deref(), Some("0"));
    assert_eq!(fx.env.get("DM_PSO_PREPARE_TAIL"), None);
    assert_eq!(fx.env.get("DM_PSO_PREPARE_THREADS"), None);
    // the line the file tells the player to uncomment
    let restored = text.replace(
        "\n# DM_PSO_PREPARE_PERCENT=100\n",
        "\nDM_PSO_PREPARE_PERCENT=100\n",
    );
    assert_ne!(restored, text, "the documented line is there to uncomment");
    let fx = game(Some(14_753));
    write(fx.p(&format!("games/{TID}/env.txt")), &restored);
    apply_env_files(&fx.ctx);
    set_game_env(&fx.ctx);
    assert_eq!(
        fx.env.get(VAR).as_deref(),
        Some("100"),
        "uncommented, it says the default"
    );
}

// ---- the engine's own lists (read-only fixtures) -------------------------------------------------------------------------------------------------

fn engine_list(tid: &str) -> String {
    format!(
        "{}/engine/dm/games/{tid}/pso_manifest.tsv",
        ibuilder_testkit::FIXTURES
    )
}

/// The engine's lists: each is longer than 500 lines, so each has a boot head of about 500 lines. The files are read in place; nothing is copied.
#[test]
#[ignore = "needs the reference game of IBUILDER_FIXTURES"]
fn the_engines_own_lists_fall_on_the_right_sides_of_the_threshold() {
    let (ocarina, sports, mk8d) = (
        engine_list(TID),
        engine_list("04008E001F098000"),
        engine_list("0100152000022000"),
    );
    if !ibuilder_testkit::have(&ocarina)
        || !ibuilder_testkit::have(&sports)
        || !ibuilder_testkit::have(&mk8d)
    {
        return;
    }
    let count = |p: &str| seed_list_lines(Path::new(p)).unwrap();
    let (n_oot, n_sports, n_mk) = (count(&ocarina), count(&sports), count(&mk8d));
    eprintln!(
        "engine lists: Ocarina of Time {n_oot} data lines, Nintendo Switch Sports Resort {n_sports}, Mario Kart 8 Deluxe {n_mk}"
    );
    assert_eq!(
        (n_oot, n_sports, n_mk),
        (14_748, 5_405, 1_516),
        "the lists the engine ships at the pinned revision"
    );
    assert_eq!(
        (
            pso_head_percent(n_oot),
            pso_head_percent(n_sports),
            pso_head_percent(n_mk)
        ),
        (Some(4), Some(10), Some(33))
    );
}

#[test]
fn a_seed_list_over_10000_lines_leaves_the_pipeline_wait_to_the_host_unless_a_wait_was_chosen() {
    // Ocarina of Time: 25,163 seed lines, a 2% head, and draws that waited without a bound froze frames for up to 161 s
    let big = game(Some(25_163));
    set_game_env(&big.ctx);
    assert_eq!(
        big.env.get("DM_PSO_NOWAIT"),
        None,
        "the host's own policy: wait at most 50 ms a frame, then skip the draw"
    );
    assert!(
        big.log
            .any(|l| l.contains("DM_PSO_NOWAIT left to the host") && l.contains("25163 lines")),
        "{:?}",
        big.log.lines()
    );
    // at the limit and below it a draw still waits (Mario Kart 8 Deluxe: a race drew only its HUD while its libraries compiled)
    for n in [1_516usize, 10_000] {
        let fx = game(Some(n));
        set_game_env(&fx.ctx);
        assert_eq!(
            fx.env.get("DM_PSO_NOWAIT").as_deref(),
            Some("0"),
            "{n} lines: the draw waits"
        );
    }
    // an explicit wait is kept whatever the list
    let mut cfg = game(Some(25_163));
    cfg.ctx.cfg.set("pso_nowait", "0");
    set_game_env(&cfg.ctx);
    assert_eq!(
        cfg.env.get("DM_PSO_NOWAIT").as_deref(),
        Some("0"),
        "pso_nowait=0 in the config"
    );
    let env0 = game(Some(25_163));
    env0.env.set("DM_PSO_NOWAIT", "0");
    set_game_env(&env0.ctx);
    assert_eq!(
        env0.env.get("DM_PSO_NOWAIT").as_deref(),
        Some("0"),
        "an env.txt 0"
    );
    // and a 1 chosen by the player stays
    let env1 = game(Some(1_516));
    env1.env.set("DM_PSO_NOWAIT", "1");
    set_game_env(&env1.ctx);
    assert_eq!(env1.env.get("DM_PSO_NOWAIT").as_deref(), Some("1"));
}

// ---- Partie A (Auto = Bases on text _bp.metal) & Partie B (pipeline_prepare_mode: none / base / all) ----

#[test]
fn pack_has_text_bp_detects_img_dir_mixed_and_chain_filtering() {
    let fx = Fx::new();
    let pack = fx.p("pack-test");

    // Empty / non-existent pack -> false
    assert!(!pack_has_text_bp(&pack, "chainA"));

    // DMROMFS1 .img with only .metallib (including _bp.metallib) -> false
    let metallib_only = make_dmromfs1(&[
        ("1111_b.metallib", b"MTLB"),
        ("1111_bp.metallib", b"MTLB"),
        ("2222_b.metal", b"vertex void v() {}"),
    ]);
    write(pack.join("b-chainA.img"), &metallib_only);
    assert!(!pack_has_text_bp(&pack, "chainA"));
    assert!(!pack_has_text_bp(&pack, ""));

    // Mixed DMROMFS1 .img with even ONE _bp.metal alongside _bp.metallib -> true
    let mixed = make_dmromfs1(&[
        ("1111_bp.metallib", b"MTLB"),
        ("2222_bp.metal", b"vertex void v() {}"),
    ]);
    write(pack.join("b-chainB.img"), &mixed);
    assert!(pack_has_text_bp(&pack, "chainB"));
    assert!(
        !pack_has_text_bp(&pack, "chainA"),
        "chainA ignores stale chainB .img"
    );
    assert!(pack_has_text_bp(&pack, ""), "empty chain scans all b-*.img");

    // Unpacked b-<chain>/ folder with _bp.metal -> true; without -> false
    let dir_pack = fx.p("pack-dir");
    write(dir_pack.join("b-chainC/3333_bp.metallib"), b"MTLB");
    assert!(!pack_has_text_bp(&dir_pack, "chainC"));
    write(
        dir_pack.join("b-chainC/4444_bp.metal"),
        b"vertex void v() {}",
    );
    assert!(pack_has_text_bp(&dir_pack, "chainC"));
}

/// Full matrix required by mkw3 CONSIGNE:
/// pso_mtl4 (auto, bases, full, off) x pipeline_prepare_mode (none, base, all) x _bp (text, metallib, mixed, none).
#[test]
fn full_matrix_pso_mtl4_x_prepare_mode_x_bp_kind() {
    #[derive(Clone, Copy, Debug)]
    enum BpKind {
        Text,
        Metallib,
        Mixed,
        None,
    }
    let mtl4_modes = ["auto", "bases", "full", "off"];
    let prep_modes = ["none", "base", "all"];
    let bp_kinds = [BpKind::Text, BpKind::Metallib, BpKind::Mixed, BpKind::None];

    for mtl4 in mtl4_modes {
        for prep in prep_modes {
            for bp in bp_kinds {
                let mut fx = game(Some(19_109)); // MKW list size -> Base = 3%
                fx.set_cfg("shader_chain", "testchain");
                let pack = fx.p(&format!("shaders/{TID}"));
                fx.env.set("DM_MSL_DIR", &pack.to_string_lossy());
                match bp {
                    BpKind::Text => {
                        write(
                            pack.join("b-testchain.img"),
                            make_dmromfs1(&[("aaaa_bp.metal", b"msl")]),
                        );
                    }
                    BpKind::Metallib => {
                        write(
                            pack.join("b-testchain.img"),
                            make_dmromfs1(&[("aaaa_bp.metallib", b"MTLB")]),
                        );
                    }
                    BpKind::Mixed => {
                        write(
                            pack.join("b-testchain.img"),
                            make_dmromfs1(&[
                                ("aaaa_bp.metallib", b"MTLB"),
                                ("bbbb_bp.metal", b"msl"),
                            ]),
                        );
                    }
                    BpKind::None => {
                        write(
                            pack.join("b-testchain.img"),
                            make_dmromfs1(&[("aaaa_b.metallib", b"MTLB")]),
                        );
                    }
                }
                set_app_prepare_mode(&fx, prep);
                if mtl4 != "auto" {
                    write(
                        fx.p(&format!("games/{TID}/settings.tsv")),
                        format!("pso_mtl4\t{mtl4}\n"),
                    );
                }
                apply_game_settings(&fx.ctx);
                set_game_env(&fx.ctx);

                let has_text_bp = matches!(bp, BpKind::Text | BpKind::Mixed);
                let auto_bases = mtl4 == "auto" && has_text_bp;
                let hybrids_on = match mtl4 {
                    "auto" => !has_text_bp,
                    "bases" | "off" => false,
                    "full" => true,
                    _ => unreachable!(),
                };

                let label = format!("mtl4={mtl4} prep={prep} bp={bp:?}");
                // Check Metal 4 / hybrid / prebuild vars
                match mtl4 {
                    "auto" if auto_bases => {
                        assert_eq!(fx.env.get("DM_PSO_MTL4").as_deref(), Some("1"), "{label}");
                        assert_eq!(fx.env.get("DM_PSO_HYBRID").as_deref(), Some("0"), "{label}");
                        assert_eq!(
                            fx.env.get("DM_PSO_PREBUILD").as_deref(),
                            Some("0"),
                            "{label}"
                        );
                        assert!(
                            fx.log
                                .any(|l| l.contains("pso_mtl4=auto with text _bp.metal")),
                            "{label}: {:?}",
                            fx.log.lines()
                        );
                    }
                    "auto" => {
                        assert_eq!(fx.env.get("DM_PSO_MTL4"), None, "{label}");
                        assert_eq!(fx.env.get("DM_PSO_HYBRID"), None, "{label}");
                        assert_eq!(fx.env.get("DM_PSO_PREBUILD"), None, "{label}");
                    }
                    "bases" => {
                        assert_eq!(fx.env.get("DM_PSO_MTL4").as_deref(), Some("1"), "{label}");
                        assert_eq!(fx.env.get("DM_PSO_HYBRID").as_deref(), Some("0"), "{label}");
                        assert_eq!(
                            fx.env.get("DM_PSO_PREBUILD").as_deref(),
                            Some("0"),
                            "{label}"
                        );
                    }
                    "full" => {
                        assert_eq!(fx.env.get("DM_PSO_MTL4").as_deref(), Some("1"), "{label}");
                        assert_eq!(fx.env.get("DM_PSO_HYBRID").as_deref(), Some("1"), "{label}");
                        assert_eq!(
                            fx.env.get("DM_PSO_PREBUILD").as_deref(),
                            Some("1"),
                            "{label}"
                        );
                    }
                    "off" => {
                        assert_eq!(fx.env.get("DM_PSO_MTL4").as_deref(), Some("0"), "{label}");
                        assert_eq!(fx.env.get("DM_PSO_HYBRID"), None, "{label}");
                        assert_eq!(fx.env.get("DM_PSO_PREBUILD"), None, "{label}");
                    }
                    _ => unreachable!(),
                }

                // Check prepare vars
                match prep {
                    "none" => {
                        assert_eq!(fx.env.get(PREPARE).as_deref(), Some("0"), "{label}");
                        assert_eq!(fx.env.get(VAR), None, "{label}");
                        assert_eq!(fx.env.get(HEAD), None, "{label}");
                    }
                    "base" => {
                        assert_eq!(fx.env.get(PREPARE), None, "{label}");
                        assert_eq!(fx.env.get(VAR).as_deref(), Some("3"), "{label}");
                        assert_eq!(
                            fx.env.get(HEAD).as_deref(),
                            if hybrids_on { Some("0") } else { None },
                            "{label}: Base never builds pairs before frame 0"
                        );
                    }
                    "all" => {
                        assert_eq!(fx.env.get(PREPARE), None, "{label}");
                        assert_eq!(fx.env.get(VAR), None, "{label}");
                        assert_eq!(
                            fx.env.get(HEAD).as_deref(),
                            if hybrids_on { Some("all") } else { None },
                            "{label}: All builds pairs ONLY when hybrids are active"
                        );
                    }
                    _ => unreachable!(),
                }
            }
        }
    }
}

#[test]
fn env_txt_and_armed_gpu_precompile_win_without_reenabling_text_bp_pairs() {
    // 1. env.txt DM_PSO_HYBRID=1 beats Auto=Bases on text _bp.metal
    let mut fx = game(Some(19_109));
    fx.set_cfg("shader_chain", "c1");
    let pack = fx.p(&format!("shaders/{TID}"));
    fx.env.set("DM_MSL_DIR", &pack.to_string_lossy());
    write(
        pack.join("b-c1.img"),
        make_dmromfs1(&[("x_bp.metal", b"msl")]),
    );
    write(fx.p(&format!("games/{TID}/env.txt")), "DM_PSO_HYBRID=1\n");
    apply_env_files(&fx.ctx);
    set_game_env(&fx.ctx);
    assert_eq!(fx.env.get("DM_PSO_HYBRID").as_deref(), Some("1"));
    assert_eq!(fx.env.get("DM_PSO_PREBUILD"), None);

    // 2. env.txt DM_PSO_PREPARE=1 beats pipeline_prepare_mode=none
    let fx = game(Some(19_109));
    set_app_prepare_mode(&fx, "none");
    write(fx.p(&format!("games/{TID}/env.txt")), "DM_PSO_PREPARE=1\n");
    apply_env_files(&fx.ctx);
    set_game_env(&fx.ctx);
    assert_eq!(fx.env.get(PREPARE).as_deref(), Some("1"));

    // 3. env.txt DM_PSO_PREPARE=0 beats pipeline_prepare_mode=all
    let fx = game(Some(19_109));
    set_app_prepare_mode(&fx, "all");
    write(fx.p(&format!("games/{TID}/env.txt")), "DM_PSO_PREPARE=0\n");
    apply_env_files(&fx.ctx);
    set_game_env(&fx.ctx);
    assert_eq!(fx.env.get(PREPARE).as_deref(), Some("0"));
    assert_eq!(fx.env.get(HEAD), None);

    // 4. Armed GPU archive precompile (DM_PSO_PREPARE_PERCENT=100, DM_PSO_PREBUILD_HEAD=all):
    //    overrides pipeline_prepare_mode=none for ALL lists, but on text _bp.metal Part A still
    //    forces DM_PSO_HYBRID=0 and DM_PSO_PREBUILD=0 so heavy _bp.metal pairs stay off.
    let mut fx = game(Some(19_109));
    fx.set_cfg("shader_chain", "c1");
    let pack = fx.p(&format!("shaders/{TID}"));
    fx.env.set("DM_MSL_DIR", &pack.to_string_lossy());
    write(
        pack.join("b-c1.img"),
        make_dmromfs1(&[("x_bp.metal", b"msl")]),
    );
    set_app_prepare_mode(&fx, "none");
    fx.env.set(VAR, "100");
    fx.env.set(HEAD, "all");
    set_game_env(&fx.ctx);
    assert_eq!(fx.env.get(PREPARE), None, "armed precompile overrides none");
    assert_eq!(fx.env.get(VAR).as_deref(), Some("100"));
    assert_eq!(fx.env.get("DM_PSO_HYBRID").as_deref(), Some("0"));
    assert_eq!(fx.env.get("DM_PSO_PREBUILD").as_deref(), Some("0"));

    // 5. Armed GPU archive precompile on _bp.metallib keeps pairs active (DM_PSO_PREBUILD unset, HEAD=all)
    let mut fx = game(Some(19_109));
    fx.set_cfg("shader_chain", "c1");
    let pack = fx.p(&format!("shaders/{TID}"));
    fx.env.set("DM_MSL_DIR", &pack.to_string_lossy());
    write(
        pack.join("b-c1.img"),
        make_dmromfs1(&[("x_bp.metallib", b"MTLB")]),
    );
    set_app_prepare_mode(&fx, "none");
    fx.env.set(VAR, "100");
    fx.env.set(HEAD, "all");
    set_game_env(&fx.ctx);
    assert_eq!(fx.env.get(PREPARE), None);
    assert_eq!(fx.env.get(VAR).as_deref(), Some("100"));
    assert_eq!(fx.env.get(HEAD).as_deref(), Some("all"));
    assert_eq!(fx.env.get("DM_PSO_HYBRID"), None);
    assert_eq!(fx.env.get("DM_PSO_PREBUILD"), None);
}
