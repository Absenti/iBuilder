//! GPU differential fuzzing campaign for the SPIR-V to AIR translator (see `ibuilder_air::difffuzz` and
//! `scripts/air-fuzz.sh`).
//!
//! `air_fuzz [--suite core|argbuf-tex|atomics-subgroups|all] [--start S] [--count N] [--jobs J] [--out DIR]`: runs
//! seeds S..S+N on J threads, writes every failing case (with the culprit operation isolated when it still diverges
//! alone) under DIR, prints a summary, and exits 1 when a case failed (2 when the tools or the Metal device are
//! missing).

#[cfg(target_os = "macos")]
fn main() {
    use ibuilder_air::difffuzz;
    let mut start = 0u64;
    let mut count = 1000u64;
    let mut jobs = std::thread::available_parallelism().map_or(4, |n| n.get());
    let mut out = std::path::PathBuf::from("target/air-fuzz");
    let mut suite = "core".to_string();
    let mut skip_cas = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut val = || args.next().unwrap_or_else(|| panic!("{a} needs a value"));
        match a.as_str() {
            "--suite" => suite = val(),
            "--skip-cas" => skip_cas = true,
            "--start" => start = val().parse().expect("--start"),
            "--count" => count = val().parse().expect("--count"),
            "--jobs" => jobs = val().parse().expect("--jobs"),
            "--out" => out = val().into(),
            "--run-msl" => {
                // --run-msl FILE:SEED:WORDS[:MODE]: runs an MSL kernel on the seed's input, prints thread 0's words.
                let v = val();
                let parts: Vec<&str> = v.split(':').collect();
                let msl = std::fs::read_to_string(parts[0]).expect("msl file");
                let input = difffuzz::random_inputs(parts[1].parse().expect("seed"));
                let words: usize = parts[2].parse().expect("words");
                let mode = match parts.get(3).copied() {
                    Some("safe") => ibuilder_air::MslMathMode::Safe,
                    Some("default") => ibuilder_air::MslMathMode::Default,
                    _ => ibuilder_air::MslMathMode::Relaxed,
                };
                let out = ibuilder_air::oracle_run_compute_words(
                    None,
                    Some(&msl),
                    mode,
                    &input,
                    words * 64,
                    64,
                )
                .expect("run");
                for (i, w) in out[..words].iter().enumerate() {
                    println!("{i}: {w:#x}");
                }
                return;
            }
            "--dump" => {
                // --dump SEED[:THREAD]: every node's values on both sides, for triage.
                let v = val();
                let (seed, th) = v.split_once(':').unwrap_or((&v, "0"));
                print!(
                    "{}",
                    difffuzz::dump(seed.parse().expect("seed"), th.parse().expect("thread"))
                );
                return;
            }
            "-h" | "--help" => {
                println!(
                    "air_fuzz [--suite core|argbuf-tex|atomics-subgroups|all] [--skip-cas] [--start S] [--count N] [--jobs J] [--out DIR]"
                );
                return;
            }
            other => panic!("unknown argument {other}"),
        }
    }
    if let Err(e) = difffuzz::tools_available() {
        eprintln!("air_fuzz: cannot run: {e}");
        std::process::exit(2);
    }
    std::fs::create_dir_all(&out).expect("create output dir");

    let run_suites: Vec<difffuzz::Suite> = match suite.as_str() {
        "all" => vec![difffuzz::Suite::Core, difffuzz::Suite::ArgbufTex, difffuzz::Suite::AtomicsSubgroups],
        other => vec![difffuzz::Suite::parse(other).unwrap_or_else(|| {
            eprintln!("air_fuzz: unknown --suite `{other}` (expected core|argbuf-tex|atomics-subgroups|all)");
            std::process::exit(2);
        })],
    };

    let mut any_failed = false;
    for st in run_suites {
        let t0 = std::time::Instant::now();
        if st == difffuzz::Suite::Core {
            let s = difffuzz::campaign(start..start + count, jobs, Some(&out), true);
            println!(
                "air_fuzz[core]: seeds {start}..{} in {:.1}s: {} cases, {} compared clean, {} failed, {} Metal-only, {} without reference, {} nodes",
                start + count,
                t0.elapsed().as_secs_f64(),
                s.cases,
                s.ok,
                s.failed.len(),
                s.platform.len(),
                s.no_reference,
                s.nodes
            );
            for (k, v) in &s.no_reference_why {
                println!("  no reference ({v} cases): {k}");
            }
            for (k, v) in &s.unsupported {
                println!("  unsupported by the translator ({v} cases): {k}");
            }
            for (k, v) in &s.excluded {
                println!("  excluded divergent lanes ({v}): {k}");
            }
            for (k, v) in &s.reference_defects {
                println!("  reference wrong, ours matches the host model ({v} lanes): {k}");
            }
            for p in &s.platform {
                println!("  METAL (ours == reference != spec) {p}");
            }
            for f in &s.failures {
                println!("  FAIL {f}");
            }
            if !s.failed.is_empty() {
                any_failed = true;
            }
        } else {
            let s = difffuzz::campaign_extended_opts(
                st,
                start..start + count,
                jobs,
                Some(&out),
                true,
                !skip_cas,
            );
            println!(
                "air_fuzz[{}]: seeds {start}..{} in {:.1}s: {} cases, {} compared clean, {} failed, {} unsupported, {} without reference, {} ops",
                st.as_str(),
                start + count,
                t0.elapsed().as_secs_f64(),
                s.cases,
                s.ok,
                s.failed.len(),
                s.unsupported.values().sum::<usize>(),
                s.no_reference,
                s.ops
            );
            for (k, v) in &s.no_reference_why {
                println!("  no reference ({v} cases): {k}");
            }
            for (k, v) in &s.unsupported {
                println!("  unsupported by the translator ({v} cases): {k}");
            }
            for f in &s.failures {
                println!("  FAIL {f}");
            }
            if !s.failed.is_empty() {
                any_failed = true;
            }
        }
    }
    if any_failed {
        println!("failing cases written under {}", out.display());
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("air_fuzz needs macOS (Metal GPU)");
    std::process::exit(2);
}
