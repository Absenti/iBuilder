//! Le protocole §8, exécuté sur des images déterministes.
//!
//! Les cinq cas exigés sont écrits **une fois ici**, avec leurs valeurs exactes : le `--selftest`
//! du binaire les rejoue pour l'affichage, mais c'est ce fichier qui fait foi. Deux tests
//! supplémentaires vérifient ce que le protocole doit *refuser* de faire : nommer une tuile quand
//! la corruption est en réalité globale, et rougir quand la scène bouge.

use hc_validate::gates::{
    Coverage, Failure, Inconclusive, Report, Thresholds, Verdict, evaluate, evaluate_with, scan,
};
use hc_validate::image::{Image, ImageError};
use hc_validate::metrics::compare;
use hc_validate::selftest::{CLUSTER, CLUSTER_WINDOW, H, W};
use hc_validate::synth;

fn ok_coverage() -> Coverage {
    Coverage::new(3, 1_048_576, 0)
}

fn scene() -> Image {
    synth::scene(W, H).expect("scène 320x240")
}

// ── Les métriques, sur des valeurs calculées à la main ────────────────────────────────────────

#[test]
fn metrics_are_exact_on_a_hand_computed_pair() {
    // 2 pixels, 6 échantillons.
    //   pixel 0 : (0,0,0) contre (10,0,0)   → diffs 10,0,0
    //   pixel 1 : (10,200,5) contre (10,250,5) → diffs 0,50,0
    let a = Image::from_rgb8(2, 1, &[0, 0, 0, 10, 200, 5]).unwrap();
    let b = Image::from_rgb8(2, 1, &[10, 0, 0, 10, 250, 5]).unwrap();
    let d = compare(&a, &b).unwrap();
    let m = d.metrics;

    assert_eq!(m.pixels, 2);
    assert_eq!(m.samples, 6);
    assert_eq!(m.abs_sum, 60, "10 + 50");
    assert_eq!(m.sq_sum, 100 + 2500);
    assert_eq!(m.mae(), 10.0, "60 / 6");
    assert!(
        (m.mse() - 2600.0 / 6.0).abs() < 1e-12,
        "MSE sans arrondi intermédiaire"
    );
    let expected_psnr = 10.0 * (255.0f64 * 255.0 / (2600.0 / 6.0)).log10();
    assert!((m.psnr() - expected_psnr).abs() < 1e-12);
    assert_eq!(m.outliers_8, 2, "delta 10 et delta 50");
    assert_eq!(m.outliers_32, 1, "seul delta 50 dépasse 32");
    assert_eq!(m.rate_8(), 1.0, "2 pixels sur 2");
    assert_eq!(m.rate_32(), 0.5);
    assert_eq!(m.max_delta, 50);

    // delta est le maximum des canaux, pas leur somme.
    assert_eq!(d.delta.at(0, 0), 10);
    assert_eq!(d.delta.at(1, 0), 50);
}

#[test]
fn identity_gives_infinite_psnr_and_zero_rate() {
    let a = scene();
    let m = compare(&a, &a).unwrap().metrics;
    assert_eq!(m.sq_sum, 0);
    assert!(
        m.psnr().is_infinite(),
        "MSE == 0 ⇒ +inf, pas un plancher arbitraire"
    );
    assert_eq!(m.rate_8(), 0.0);
    assert!(m.is_identical());
}

#[test]
fn a_single_level_of_noise_is_not_hidden_by_rounding() {
    // Un seul échantillon à +1 sur 3 millions : MAE = 1/N, qui doit rester > 0.
    let a = Image::from_rgb8(1000, 1000, &vec![7u8; 3_000_000]).unwrap();
    let mut raw = a.rgb.clone();
    raw[0] = 8;
    let b = Image::from_rgb8(1000, 1000, &raw).unwrap();
    let m = compare(&a, &b).unwrap().metrics;
    assert!(m.mae() > 0.0);
    assert_eq!(m.abs_sum, 1);
    assert_eq!(m.max_delta, 1);
}

// ── Les constructeurs d'image ─────────────────────────────────────────────────────────────────

#[test]
fn rgba8_ignores_alpha_exactly() {
    // Deux alphas différents, mêmes canaux : les images doivent être identiques.
    let rgb = [1u8, 2, 3, 4, 5, 6];
    let rgba_a = [1u8, 2, 3, 0, 4, 5, 6, 255];
    let rgba_b = [1u8, 2, 3, 128, 4, 5, 6, 7];
    let a = Image::from_rgba8(2, 1, &rgba_a).unwrap();
    let b = Image::from_rgba8(2, 1, &rgba_b).unwrap();
    assert_eq!(a.rgb, rgb);
    assert_eq!(a, b);
    assert!(compare(&a, &b).unwrap().metrics.is_identical());
}

#[test]
fn constructors_reject_incoherent_buffers() {
    assert_eq!(
        Image::from_rgb8(2, 2, &[0; 11]).unwrap_err(),
        ImageError::LengthMismatch {
            expected: 12,
            got: 11
        }
    );
    assert!(matches!(
        Image::from_rgba8(2, 2, &[0; 12]),
        Err(ImageError::LengthMismatch { .. })
    ));
    assert_eq!(
        Image::new(0, 4, Vec::new()).unwrap_err(),
        ImageError::ZeroDimension { w: 0, h: 4 }
    );
    assert!(matches!(
        compare(
            &Image::from_rgb8(2, 2, &[0; 12]).unwrap(),
            &Image::from_rgb8(3, 2, &[0; 18]).unwrap()
        ),
        Err(ImageError::DimensionMismatch { .. })
    ));
}

#[test]
fn ibraw_roundtrips_and_rejects_bad_input() {
    let img = scene();
    let bytes = img.to_ibraw();
    assert_eq!(Image::from_ibraw(&bytes).unwrap(), img);
    assert!(matches!(
        Image::from_ibraw(b"IBRAW1\n320 240\nshort"),
        Err(ImageError::LengthMismatch { .. })
    ));
    assert!(matches!(
        Image::from_ibraw(b"nope"),
        Err(ImageError::BadMagic { .. })
    ));
}

// ── Cas (a) : B == A1 ─────────────────────────────────────────────────────────────────────────

#[test]
fn case_a_identical_frames_validate() {
    let s = scene();
    let report = evaluate(&s, &s, &s, ok_coverage()).unwrap();
    assert_eq!(report.verdict, Verdict::Validated);
    assert!(report.gates.all());
    assert!(report.ab.psnr().is_infinite());
    assert_eq!(report.exit_code(), 0);
    assert!(report.render().contains("VALIDATED"));
}

// ── Cas (b) : cluster 20x20 → la fenêtre est nommée ──────────────────────────────────────────

#[test]
fn case_b_tile_cluster_is_named_by_its_window() {
    let s = scene();
    let (cx, cy, cw, ch) = CLUSTER;
    let corrupted = synth::invert_rect(&s, cx, cy, cw, ch);
    let report = evaluate(&corrupted, &s, &s, ok_coverage()).unwrap();

    // Les portes globales tombent aussi : le cluster est bien un échec mesurable, pas un caprice
    // du contrôle local.
    assert!(!report.gates.p2_fidelity);
    assert!(!report.gates.p3_global);
    assert!(!report.gates.p4_local);

    let Some(Failure::TileCluster(t)) = (match &report.verdict {
        Verdict::Failed(f) => Some(*f),
        _ => None,
    }) else {
        panic!("attendu Failed(TileCluster), obtenu {:?}", report.verdict);
    };

    assert_eq!(
        (t.tile.wx, t.tile.wy),
        CLUSTER_WINDOW,
        "la fenêtre entièrement couverte par le cluster"
    );
    assert_eq!((t.tile.x, t.tile.y), (cx, cy));
    // 16x16 pixels intégralement dans le carré inversé, contrôle local nul (A1 == A2).
    assert_eq!(t.tile.bad, 256);
    assert_eq!(t.tile.ctrl, 0);
    assert_eq!(
        t.tile.net_bad, 256,
        "aucun pixel du cluster n'est expliqué par la scène"
    );
    assert_eq!(t.limit, 8);
    assert!(
        t.failing_windows > 0 && t.failing_windows < t.windows / 2,
        "l'échec est groupé, pas global"
    );

    // La fenêtre rapportée est bien incluse dans le cluster : le diagnostic pointe le bon endroit.
    assert!(t.tile.x >= cx && t.tile.x + t.tile.w <= cx + cw);
    assert!(t.tile.y >= cy && t.tile.y + t.tile.h <= cy + ch);

    // Et le rapport écrit cette fenêtre en clair.
    let text = report.render();
    assert!(text.contains("FAILED_TILE_CLUSTER"), "{text}");
    assert!(text.contains("wx=14 wy=9"), "{text}");
}

#[test]
fn case_b_failure_outranks_the_global_verdict() {
    // Même image, mais on vérifie que le verdict nommé n'est pas un `Fidelity` anonyme : c'est
    // tout l'intérêt de P4 avant P2/P3.
    let s = scene();
    let corrupted = synth::invert_rect(&s, CLUSTER.0, CLUSTER.1, CLUSTER.2, CLUSTER.3);
    let report = evaluate(&corrupted, &s, &s, ok_coverage()).unwrap();
    assert!(!matches!(
        report.verdict,
        Verdict::Failed(Failure::Fidelity(_))
    ));
    assert_eq!(report.exit_code(), 1);
}

// ── Cas (c) : bruit uniforme ±3 ──────────────────────────────────────────────────────────────

#[test]
fn case_c_uniform_noise_fails_on_fidelity_not_on_outliers() {
    let s = scene();
    let noisy = synth::uniform_noise(&s, 3, 0xC0FF_EE01);
    let report = evaluate(&noisy, &s, &s, ok_coverage()).unwrap();

    assert!(report.gates.p0_stability && report.gates.p1_coverage);
    assert!(
        !report.gates.p2_fidelity,
        "PSNR ≈ 42 dB < 48 et MAE ≈ 1.7 > 0.15"
    );
    assert!(
        report.gates.p3_global,
        "delta <= 6 : aucun outlier à 8 niveaux"
    );
    assert!(report.gates.p4_local);

    let psnr = report.ab.psnr();
    assert!((40.5..44.0).contains(&psnr), "PSNR mesuré {psnr}");
    assert!(report.ab.mae() > 1.5, "MAE mesurée {}", report.ab.mae());
    assert_eq!(report.ab.outliers_8, 0);
    assert_eq!(report.ab.outliers_32, 0);
    assert!(report.ab.max_delta <= 6);

    let Verdict::Failed(Failure::Fidelity(f)) = &report.verdict else {
        panic!("attendu Failed(Fidelity), obtenu {:?}", report.verdict);
    };
    assert_eq!(f.psnr_min, 48.0);
    assert_eq!(f.mae_limit, 0.15, "A1 == A2 ⇒ plancher, pas 1.5×0");
}

#[test]
fn case_c_sparse_noise_of_the_same_amplitude_validates() {
    // Même bruit, même amplitude, mais un pixel sur 32 : sous les seuils. La porte n'est donc pas
    // « tout bruit échoue » — c'est la densité qui décide.
    let s = scene();
    let sparse = synth::sparse_noise(&s, 3, 32, 0xC0FF_EE02);
    let report = evaluate(&sparse, &s, &s, ok_coverage()).unwrap();
    assert_eq!(report.verdict, Verdict::Validated, "{}", report.render());
    assert!(report.ab.psnr() > 55.0, "PSNR {}", report.ab.psnr());
    assert!(report.ab.mae() < 0.15);
}

// ── Cas (d) : la scène bouge → refus de conclure ─────────────────────────────────────────────

#[test]
fn case_d_moving_scene_is_inconclusive() {
    let s = scene();
    let moved = synth::translated(&s, 6, 4);
    let report = evaluate(&s, &s, &moved, ok_coverage()).unwrap();

    assert!(!report.gates.p0_stability);
    let Verdict::Inconclusive(Inconclusive::MovingScene(m)) = &report.verdict else {
        panic!(
            "attendu Inconclusive(MovingScene), obtenu {:?}",
            report.verdict
        );
    };
    assert!(m.psnr < 52.0);
    assert!(m.rate_8 > 0.0005);
    assert_eq!(m.psnr_min, 52.0);
    assert_eq!(m.rate_max, 0.0005);
    assert_eq!(report.exit_code(), 1);

    // Et surtout : P0 prime sur tout le reste, même quand B == A1 (ici, identiques).
    assert!(
        report.gates.p2_fidelity,
        "B == A1, mais cela ne rend pas la mesure valide"
    );
    assert!(report.render().contains("INCONCLUSIVE_MOVING_SCENE"));
}

// ── Cas (e) : la couverture ne prouve rien → NotExercised ────────────────────────────────────

#[test]
fn case_e_any_missing_coverage_condition_is_not_exercised() {
    let s = scene();
    let cases = [
        (
            Coverage::new(0, 1_048_576, 0),
            "memoryless_passes_in_B >= 1",
        ),
        (Coverage::new(3, 0, 0), "saved_bytes_in_B > 0"),
        (
            Coverage::new(3, 1_048_576, 2),
            "memoryless_passes_in_A1 == 0",
        ),
    ];
    for (coverage, expected_gap) in cases {
        let report = evaluate(&s, &s, &s, coverage).unwrap();
        let Verdict::NotExercised(n) = &report.verdict else {
            panic!(
                "attendu NotExercised pour {coverage:?}, obtenu {:?}",
                report.verdict
            );
        };
        assert_eq!(n.gaps, vec![expected_gap]);
        assert_eq!(n.coverage, coverage);
        assert!(!report.gates.p1_coverage);
        // L'image est parfaite : c'est bien la couverture, et elle seule, qui bloque.
        assert!(report.gates.p2_fidelity && report.gates.p3_global && report.gates.p4_local);
        assert_eq!(report.exit_code(), 1);
        assert!(report.render().contains(expected_gap));
    }
}

// ── Ce que les portes doivent refuser ────────────────────────────────────────────────────────

#[test]
fn a_global_corruption_is_not_reported_as_a_tile_cluster() {
    // Une bande inversée de 200x240 couvre 62 % de la largeur : P4 échoue partout, mais ce n'est
    // pas un amas. Nommer une tuile serait un mauvais diagnostic.
    let s = scene();
    let band = synth::invert_rect(&s, 0, 0, 200, H);
    let report = evaluate(&band, &s, &s, ok_coverage()).unwrap();
    assert!(!report.gates.p4_local);
    assert!(
        report.tiles.failing * 2 >= report.tiles.windows,
        "l'échec est majoritaire"
    );
    assert!(!report.tiles.localized());
    assert!(
        !matches!(report.verdict, Verdict::Failed(Failure::TileCluster(_))),
        "obtenu {:?}",
        report.verdict
    );
    assert!(matches!(
        report.verdict,
        Verdict::Failed(Failure::Fidelity(_))
    ));
}

#[test]
fn isolated_outliers_fail_p3_alone() {
    // 20 pixels isolés à 33 niveaux, espacés de plus d'une fenêtre : PSNR ≈ 53 dB et MAE ≈ 0.009
    // passent P2, mais rate_8 = 2.6e-4 > 1e-4 et outliers_32 = 20 > 4 font tomber P3.
    let s = scene();
    let positions: Vec<(u32, u32)> = (0..20)
        .map(|i| (20 + 48 * (i % 5) as u32, 20 + 40 * (i / 5) as u32))
        .collect();
    let dotted = synth::bump(&s, &positions, 33);
    let report = evaluate(&dotted, &s, &s, ok_coverage()).unwrap();

    assert_eq!(report.ab.outliers_32, 20);
    assert!(report.ab.psnr() >= 48.0, "PSNR {}", report.ab.psnr());
    assert!(report.ab.mae() <= 0.15);
    assert!(report.gates.p2_fidelity);
    assert!(!report.gates.p3_global);
    assert!(
        report.gates.p4_local,
        "un pixel par fenêtre ne fait pas un amas"
    );
    let Verdict::Failed(Failure::GlobalDrift(g)) = &report.verdict else {
        panic!("attendu Failed(GlobalDrift), obtenu {:?}", report.verdict);
    };
    assert_eq!(g.outliers_32, 20);
    assert_eq!(g.outliers_limit, 4);
    assert!(g.rate_8 > g.rate_limit);
}

#[test]
fn local_control_suppresses_a_region_that_already_moves() {
    // A1↔A2 et A1↔B diffèrent exactement de la même zone : c'est la scène qui bouge là, pas B qui
    // invente. Le contrôle 3x3 doit ramener net_bad à 0 partout.
    let s = scene();
    let a2 = synth::invert_rect(&s, 48, 40, 64, 48);
    let ab = compare(&s, &a2).unwrap();
    let stability = compare(&s, &a2).unwrap();
    let tiles = scan(&ab.delta, &stability.delta, &Thresholds::SPEC).unwrap();
    assert_eq!(tiles.failing, 0);
    assert_eq!(tiles.worst.unwrap().net_bad, 0);
    assert!(
        tiles.tiles.iter().any(|t| t.bad > 8),
        "le balayage voit bien la zone"
    );
    assert!(
        tiles.tiles.iter().all(|t| t.ctrl >= t.bad),
        "contrôle >= défaut observé"
    );
}

#[test]
fn tile_grid_covers_unaligned_dimensions() {
    let img = synth::scene(101, 61).unwrap();
    let d = compare(&img, &img).unwrap();
    let tiles = scan(&d.delta, &d.delta, &Thresholds::SPEC).unwrap();
    // Origines x : 0,8,…,80 puis 85 (101-16) ; y : 0,8,…,40 puis 45.
    let xs: Vec<u32> = tiles.tiles.iter().map(|t| t.x).collect();
    let ys: Vec<u32> = tiles.tiles.iter().map(|t| t.y).collect();
    assert!(xs.contains(&85) && xs.contains(&0));
    assert!(ys.contains(&45) && ys.contains(&0));
    assert_eq!(tiles.nx, 12);
    assert_eq!(tiles.ny, 7);
    assert!(
        tiles
            .tiles
            .iter()
            .all(|t| t.x + t.w <= 101 && t.y + t.h <= 61)
    );
    assert!(tiles.tiles.iter().all(|t| t.w == 16 && t.h == 16));
}

#[test]
fn thresholds_are_the_spec_values() {
    let t = Thresholds::SPEC;
    assert_eq!(t.p0_min_psnr, 52.0);
    assert_eq!(t.p0_max_rate_8, 0.0005);
    assert_eq!(t.p2_min_psnr, 48.0);
    assert_eq!(t.p2_mae_floor, 0.15);
    assert_eq!(t.p2_mae_factor, 1.5);
    assert_eq!(t.p3_rate_floor, 0.0001);
    assert_eq!(t.p3_rate_factor, 2.0);
    assert_eq!(t.p3_outliers_floor, 4);
    assert_eq!(t.p3_outliers_factor, 2);
    assert_eq!(t.p4_window, 16);
    assert_eq!(t.p4_stride, 8);
    assert_eq!(t.p4_delta, 8);
    assert_eq!(t.p4_max_net_bad, 8);
}

#[test]
fn a_tighter_threshold_changes_the_verdict() {
    // La porte n'est pas un décor : durcir P2 sur une image à 57 dB doit la faire tomber.
    let s = scene();
    let sparse = synth::sparse_noise(&s, 3, 32, 0xC0FF_EE02);
    let strict = Thresholds {
        p2_min_psnr: 60.0,
        ..Thresholds::SPEC
    };
    let report = evaluate_with(&sparse, &s, &s, ok_coverage(), strict).unwrap();
    assert!(matches!(
        report.verdict,
        Verdict::Failed(Failure::Fidelity(_))
    ));
    assert_eq!(report.verdict.exit_code(), 1);
}

// ── Le selftest et le rapport ────────────────────────────────────────────────────────────────

#[test]
fn selftest_scenarios_hold_their_expectations() {
    let cases = hc_validate::selftest::cases().unwrap();
    let required: Vec<&str> = cases.iter().filter(|c| c.required).map(|c| c.id).collect();
    assert_eq!(
        required,
        ["a", "b", "c", "d", "e"],
        "les cinq cas exigés doivent être présents"
    );
    for case in &cases {
        assert!(
            case.holds(),
            "cas {} « {} » : {:?}",
            case.id,
            case.title,
            case.report.verdict
        );
    }
    assert_eq!(cases.len(), 8, "5 exigés + 3 supplémentaires");
}

#[test]
fn report_always_carries_its_numbers() {
    let s = scene();
    let report: Report = evaluate(&s, &s, &s, ok_coverage()).unwrap();
    let text = report.render();
    for needle in [
        "stabilité",
        "fidélité",
        "rate_8=",
        "outliers_32=",
        "P0=ok",
        "P4=ok",
        "fenêtres 16x16 au pas de 8",
        "VERDICT",
    ] {
        assert!(text.contains(needle), "`{needle}` manque dans:\n{text}");
    }
    assert!(text.to_lowercase().contains("validated"));
}
