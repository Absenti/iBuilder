//! `ab-check` — la porte de sortie du protocole A/B du §8.
//!
//! ```text
//! ab-check --selftest
//! ab-check --memless-ab <dossier> [--log <fichier>]
//! ab-check <B> <A1> <A2> --passes-b N --saved-bytes N --passes-a1 N [--size WxH]
//! ```
//!
//! `--memless-ab` lit ce que le moteur écrit (`engine-patches/0544`, `DM_NVN_MEMLESS_AB=<N>`) : la
//! dernière passe complète de `<dossier>/log.txt` (ou `--log`), ses PNG `ab_shot_<frame>.png`
//! (B, A1, A2) et ses chiffres de couverture (`memless_passes` / `saved_bytes` de B,
//! `memless_passes` de A1) — rien à convertir ni à recopier à la main.
//!
//! Code de sortie : 0 si `VALIDATED`, 1 sinon (échec, inconclusion, non exercé), 2 sur une erreur
//! d'usage ou de lecture — le 2 existe pour qu'un script ne confonde jamais « le rendu est faux »
//! avec « le fichier est illisible ».

use hc_validate::gates::{Coverage, evaluate};
use hc_validate::image::Image;
use hc_validate::{memless_log, png, selftest};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(code) => ExitCode::from(code),
        Err(msg) => {
            eprintln!("ab-check: {msg}");
            ExitCode::from(2)
        }
    }
}

fn run(args: Vec<String>) -> Result<u8, String> {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        usage();
        return Ok(0);
    }
    if args.iter().any(|a| a == "--selftest") {
        return Ok(selftest_run());
    }
    if let Some(i) = args.iter().position(|a| a == "--memless-ab") {
        let dir = args.get(i + 1).ok_or("--memless-ab attend un dossier")?;
        let log = match args.iter().position(|a| a == "--log") {
            Some(j) => PathBuf::from(args.get(j + 1).ok_or("--log attend un fichier")?),
            None => Path::new(dir).join("log.txt"),
        };
        return memless_ab(Path::new(dir), &log);
    }
    let opts = Options::parse(&args)?;
    let img = |p: &Path| load(p, opts.size);
    let b = img(&opts.b)?;
    let a1 = img(&opts.a1)?;
    let a2 = img(&opts.a2)?;
    let report = evaluate(&b, &a1, &a2, opts.coverage).map_err(|e| e.to_string())?;
    print!("{}", report.render());
    Ok(report.exit_code() as u8)
}

/// `--memless-ab` : la dernière passe complète du journal, ses trois PNG, sa couverture.
fn memless_ab(dir: &Path, log: &Path) -> Result<u8, String> {
    let text = std::fs::read_to_string(log).map_err(|e| format!("{}: {e}", log.display()))?;
    let run =
        memless_log::last_complete_run(&text).map_err(|e| format!("{}: {e}", log.display()))?;
    println!(
        "passe {} ({}) : B = frame {}, A1 = {}, A2 = {}, A3 = {}",
        run.id,
        log.display(),
        run.b.frame,
        run.a1.frame,
        run.a2.frame,
        run.a3.frame
    );
    for s in [&run.b, &run.a1, &run.a2, &run.a3] {
        println!(
            "  {:<2} {:<20} memless_passes={:<4} depth={:<3} stencil={:<3} depth_scope={:<3} saved_bytes={:<10} demotions={} rt_sig={} crop={} gpu_ms={} gpu_ts={}",
            s.role,
            s.shot,
            s.memless_passes,
            na(s.memless_depth_passes),
            na(s.memless_stencil_passes),
            na(s.depth_scope_passes),
            s.saved_bytes,
            s.demotions,
            s.rt_sig,
            s.crop,
            s.gpu_ms
                .map(|g| format!("{g:.3}"))
                .unwrap_or_else(|| "na".into()),
            s.gpu_ts
        );
    }
    if run.twins_premade.is_some() || run.twins_late.is_some() {
        println!(
            "  jumeaux privés (0547) : {} faits avant B (déjà dans l'ensemble de résidence), {} faits à A1{}",
            na(run.twins_premade),
            na(run.twins_late),
            if run.twins_late.unwrap_or(0) > 0 {
                " : un commit de résidence a eu lieu pendant le test"
            } else {
                ""
            }
        );
    }
    let sig = run.b.rt_sig == run.a1.rt_sig && run.a1.rt_sig == run.a2.rt_sig;
    println!(
        "  rt_sig : {} (B, A1, A2 {} ; ligne done : rt_sig_same={})",
        if sig { "identique" } else { "DIFFÉRENT" },
        if sig {
            "ont dessiné les mêmes passes"
        } else {
            "n'ont pas dessiné les mêmes passes : la comparaison porte sur deux scènes"
        },
        if run.rt_sig_same { "yes" } else { "no" }
    );
    if run.b.demotions != run.a1.demotions {
        println!(
            "  rétrogradations entre B et A1 : {} -> {} (une cible est redevenue privée pendant la capture)",
            run.b.demotions, run.a1.demotions
        );
    }
    let img = |s: &memless_log::Shot| load(&dir.join(&s.shot), None);
    let (b, a1, a2) = (img(&run.b)?, img(&run.a1)?, img(&run.a2)?);
    let coverage = Coverage::new(
        u32::try_from(run.b.memless_passes).unwrap_or(u32::MAX),
        run.b.saved_bytes,
        u32::try_from(run.a1.memless_passes).unwrap_or(u32::MAX),
    )
    .with_planes(
        run.b.memless_depth_passes.map(to_u32),
        run.b.memless_stencil_passes.map(to_u32),
        run.b.depth_scope_passes.map(to_u32),
    );
    let report = evaluate(&b, &a1, &a2, coverage).map_err(|e| e.to_string())?;
    print!("{}", report.render());
    Ok(report.exit_code() as u8)
}

fn na(v: Option<u64>) -> String {
    v.map_or_else(|| "n/a".to_string(), |n| n.to_string())
}

fn to_u32(n: u64) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn usage() {
    println!(
        "ab-check — protocole A/B §8 (.memoryless contre .private)\n\
         \n\
         usage:\n  \
         ab-check --selftest\n  \
         ab-check --memless-ab <dossier> [--log <fichier>]\n  \
         ab-check <B> <A1> <A2> --passes-b N --saved-bytes N --passes-a1 N [--size WxH]\n  \
                  [--depth-passes-b N --stencil-passes-b N --depth-scope-passes-b N]\n\
         \n\
         --memless-ab : le dossier où le moteur a écrit (DM_NVN_MEMLESS_AB, engine-patches/0544)\n\
         ab_shot_<frame>.png et log.txt ; la dernière passe complète du journal décide.\n\
         Depuis engine-patches/0547 le journal sépare la profondeur (memless_depth_passes,\n\
         memless_stencil_passes, depth_scope_passes) : si la cible a de la profondeur\n\
         (depth_scope_passes >= 1 dans B), la porte P1 exige memless_depth_passes >= 1 dans B ;\n\
         un journal sans ces champs reste lu comme avant (non exigé).\n\
         \n\
         B   : rendu .memoryless (candidate)\n\
         A1  : premier rendu .private (référence)\n\
         A2  : second rendu .private (preuve que la scène est en pause)\n\
         \n\
         Formats : PNG 8 bits (lu ici, sans dépendance), IBRAW1, ou RGB8 brut avec --size WxH.\n\
         \n\
         Sortie : 0 = VALIDATED, 1 = FAILED/INCONCLUSIVE/NOT_EXERCISED, 2 = erreur d'usage."
    );
}

fn selftest_run() -> u8 {
    let cases = match selftest::cases() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("ab-check --selftest: {e}");
            return 2;
        }
    };
    let mut failures = 0;
    let mut printed_header = (false, false);
    println!(
        "ab-check --selftest — images synthétiques déterministes {}x{}\n",
        selftest::W,
        selftest::H
    );

    for case in &cases {
        let header = if case.required {
            if !printed_header.0 {
                printed_header.0 = true;
                "\n── cas exigés (a → e) ──────────────────────────────────────────────\n"
            } else {
                ""
            }
        } else if !printed_header.1 {
            printed_header.1 = true;
            "\n── cas supplémentaires ─────────────────────────────────────────────\n"
        } else {
            ""
        };
        print!("{header}");
        println!(
            "cas {:<3} {} ({})",
            case.id,
            case.title,
            if case.required { "exigé" } else { "bonus" }
        );
        println!("  attendu : {}", case.note);
        print!("{}", indent(&case.report.render(), "  "));
        let ok = case.holds();
        if !ok {
            failures += 1;
        }
        println!("  attente : {}\n", if ok { "TENUE" } else { "RATÉE" });
    }

    println!(
        "{} cas, {} attente(s) ratée(s) → {}",
        cases.len(),
        failures,
        if failures == 0 {
            "selftest OK"
        } else {
            "selftest ÉCHEC"
        }
    );
    if failures == 0 { 0 } else { 1 }
}

fn indent(text: &str, prefix: &str) -> String {
    text.lines()
        .map(|l| format!("{prefix}{l}\n"))
        .collect::<String>()
}

#[derive(Debug)]
struct Options {
    b: PathBuf,
    a1: PathBuf,
    a2: PathBuf,
    coverage: Coverage,
    size: Option<(u32, u32)>,
}

impl Options {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut positional: Vec<PathBuf> = Vec::new();
        let mut coverage = Coverage::default();
        let mut size = None;
        let mut seen = (false, false, false);
        let mut i = 0;
        while i < args.len() {
            let arg = &args[i];
            match arg.as_str() {
                "--passes-b"
                | "--saved-bytes"
                | "--passes-a1"
                | "--size"
                | "--depth-passes-b"
                | "--stencil-passes-b"
                | "--depth-scope-passes-b" => {
                    let value = args
                        .get(i + 1)
                        .ok_or_else(|| format!("{arg} attend une valeur"))?;
                    match arg.as_str() {
                        "--passes-b" => {
                            coverage.memoryless_passes_in_b = parse_u32(arg, value)?;
                            seen.0 = true;
                        }
                        "--saved-bytes" => {
                            coverage.saved_bytes_in_b = parse_u64(arg, value)?;
                            seen.1 = true;
                        }
                        "--passes-a1" => {
                            coverage.memoryless_passes_in_a1 = parse_u32(arg, value)?;
                            seen.2 = true;
                        }
                        "--depth-passes-b" => {
                            coverage.depth_passes_in_b = Some(parse_u32(arg, value)?)
                        }
                        "--stencil-passes-b" => {
                            coverage.stencil_passes_in_b = Some(parse_u32(arg, value)?)
                        }
                        "--depth-scope-passes-b" => {
                            coverage.depth_scope_passes_in_b = Some(parse_u32(arg, value)?)
                        }
                        _ => size = Some(parse_size(value)?),
                    }
                    i += 2;
                }
                other if other.starts_with("--") => {
                    return Err(format!("option inconnue `{other}` (voir --help)"));
                }
                other => {
                    positional.push(PathBuf::from(other));
                    i += 1;
                }
            }
        }

        if positional.len() != 3 {
            return Err(format!(
                "3 images attendues (B, A1, A2), {} fournie(s) — voir --help",
                positional.len()
            ));
        }
        if !seen.0 || !seen.1 || !seen.2 {
            return Err(
                "les trois chiffres de couverture sont obligatoires : --passes-b, --saved-bytes, --passes-a1"
                    .to_string(),
            );
        }

        Ok(Self {
            b: positional[0].clone(),
            a1: positional[1].clone(),
            a2: positional[2].clone(),
            coverage,
            size,
        })
    }
}

fn parse_u32(flag: &str, value: &str) -> Result<u32, String> {
    value
        .parse()
        .map_err(|_| format!("{flag}: `{value}` n'est pas un entier"))
}

fn parse_u64(flag: &str, value: &str) -> Result<u64, String> {
    value
        .parse()
        .map_err(|_| format!("{flag}: `{value}` n'est pas un entier"))
}

fn parse_size(value: &str) -> Result<(u32, u32), String> {
    let (w, h) = value
        .split_once(['x', 'X'])
        .ok_or_else(|| format!("--size: `{value}` n'est pas de la forme WxH"))?;
    Ok((parse_u32("--size", w)?, parse_u32("--size", h)?))
}

/// Lit un fichier : PNG 8 bits (`hc_validate::png`), `IBRAW1` auto-descriptif, ou RGB8 brut si
/// `--size` est donné.
fn load(path: &Path, size: Option<(u32, u32)>) -> Result<Image, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if png::is_png(&bytes) {
        return png::decode(&bytes).map_err(|e| format!("{}: {e}", path.display()));
    }
    if bytes.starts_with(b"IBRAW1\n") {
        return Image::from_ibraw(&bytes).map_err(|e| format!("{}: {e}", path.display()));
    }
    match size {
        Some((w, h)) => {
            Image::from_rgb8(w, h, &bytes).map_err(|e| format!("{}: {e}", path.display()))
        }
        None => Err(format!(
            "{}: format non reconnu (ni PNG ni IBRAW1) ; pour du RGB8 brut, donner --size WxH",
            path.display()
        )),
    }
}
