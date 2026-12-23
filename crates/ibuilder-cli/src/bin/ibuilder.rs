//! `ibuilder`: run the chain (profile -> rewrite -> [shaders] -> assemble -> sign) on an already extracted game.

use ibuilder_cli::{CliArgs, adapters::wired, exit_code, format_report, report_tsv, run_with};
#[allow(unused_imports)] // Path: the curl fetcher (feature profile)
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// Big blocks (128 KiB and up) are mapped and unmapped, so a stage's buffers leave the footprint when it ends (docs/chain/MEMORY-RUST.md); the rest is the system allocator.
#[cfg(not(any(feature = "memprofile", feature = "system-alloc")))]
#[global_allocator]
static GLOBAL: ibuilder_alloc::BigBlocks = ibuilder_alloc::BigBlocks;

/// `--features memprofile`: the same big-block rule, counted and sampled (`ibuilder_alloc::prof`), and a report at the end
#[cfg(feature = "memprofile")]
#[global_allocator]
static GLOBAL: ibuilder_alloc::prof::Prof = ibuilder_alloc::prof::Prof;

const USAGE: &str = "usage: ibuilder (--exefs <ExeFS dir> | --nup <game.nup> | --nsp <game.nsp|game.xci>) --out <dir> [options]

  --exefs DIR       the game's ExeFS (main, sdk, subsdk0, ...): read only
  --nup FILE        a Switch 2 game in a .nup container (read only) instead of --exefs: stage 1 reads it into <out>/extract (ExeFS, RomFS.img written straight from the container,
                    control.nacp, icon.jpg; its DLC into <out>/games/<title id>/aoc), every file checked against its SHA-256, then the rest of the chain runs
  --nsp FILE        a .nsp or .xci game (read only) instead of --exefs: stage 1 detects the container (a .nsz/.xcz is refused with its reason) and reads the program NCA into
                    <out>/extract -- ExeFS/, RomFS.img, control.nacp, icon.jpg, the same layout a .nup read leaves -- by extents (never whole in memory), then the rest runs.
                    The container is detected, so a .xci is given the same way
  --keys FILE       the prod.keys the console keys come from for --nsp     [default: $IBUILDER_PROD_KEYS, else ~/.switch/prod.keys]
  --update FILE     an update to superpose on --nsp (another .nsp, or the same .xci again for a SuperXCI): the RomFS is the merged one, the ExeFS the update's
  --title ID        the application to build when --nsp holds several (a collection's SuperNSP: one base CNMT per game), 16 hex digits: its own base
                    programme, merged with its own update when the container (or --update) holds it -- never another title's. Without it such a container
                    builds its largest application and logs the others; `ibuilder titles FILE` lists them
  --dlc FILE        a DLC for --nsp, --nup or --dump (repeatable): a .nsp of one DLC, or the SuperXCI that holds them all (the same file again). Paired with the game by title id (a file of
                    another game is refused by name); each becomes <out>/games/<title id>/aoc/<index>.img, which the host's add-on content service reads
                    With IBUILDER_ROMFS_SOURCE set, --nsp writes extract/RomFS.img as a DirectArchive descriptor (DMROMFS2 + RomFS.img.src, the data stays in the container,
                    which must be under the Documents root: IBUILDER_DOCS_ROOT, else ~/Documents); any refusal extracts the image in full, with the reason in the log
  --out DIR         output folder, laid out like the app's Documents: extract/rewrite/<module>/, extract/flat/, DmGameProbe.framework/DmGameProbe, profile.tsv, logs
  --bundle DIR      the engine folder holding dm/games/<title id>/game.tsv (registered games) and dm/host (provisional profiles)   [default: --out]
  --host FILE       the prebuilt host dylib the assembler grafts the game onto (host-prebuilt.dylib)
  --romfs FILE      RomFS.img / romfs_manifest.tsv / folder        [default: <exefs>/../RomFS.img]  (--shaders reads the real RomFS.img)
  --control FILE    control.nacp                                    [default: <exefs>/../control.nacp]
  --modules LIST    modules to rewrite, e.g. \"main subsdk0 sdk\"      [default: the profile's]
  --threads N       rewrite threads for the big module               [default: min(4, cores), less when memory or heat ask]
  --app-build ID    the id stamped on the framework                  [default: cli]
  --identifier ID   the CodeDirectory identifier of the signature    [default: dev.ibuilder.app]
  --shaders         also run stage 3 (shaders: the split of the RomFS and main, then the library the host takes), between the rewrite and the assembly.
                    Needs --shader-chain and --engine, and a build with --features shader-host-tools (the engine's tools run as child processes: Mac only)
  --shader-chain ID the host's shader chain: the library is b-<ID>.img (the app build's shader_chain)       [required with --shaders]
  --engine DIR      the engine folder holding dm/gfx/tools/dmsh_xlate_bin/dmsh_xlate and dm/gfx/tools/spirv_cross_bin/spirv-cross (run, never written)   [required with --shaders]
  --shader-jobs N   stage 3 threads                                  [default: min(6, cores); 1 after an interrupted build, fewer when memory or heat ask]
  --set KEY=VALUE   one more row of the chain's config (repeatable), e.g. shader_cache_gib=4, shader_free_gib=4, shader_pull=1, shader_tables=0
  --upstream-profiles [REF]
                    a game no table of --bundle knows: ask the engine's repository (github.com/seedds/nxnative, dm/games/<title id>) for its profile at REF
                    [default: main, resolved to one commit], cache it in <out>/profiles-cache/<title id> and render it like a registered one. Only the title
                    ID's path is sent; /usr/bin/curl does the HTTPS (no token, ~/.curlrc ignored). Without the flag only an existing cache is used
  --mock            stand-in stage workers (no game data needed; build with --features mock-stages)
  --report FILE     write the per-step wall/memory table as TSV
  -v                print every pipeline log line to stderr
  --version, -h

       ibuilder titles FILE [--keys FILE]
                    the applications a .nsp / .xci holds (one per base CNMT): title id, name, update version, programmes, and the one built without --title
       ibuilder air-census FILE|DIR...
                    why shaders stay .metal across games: packs' air_fallback.tsv and pipeline.stages.log files (a folder is searched),
                    each reason with its count, the games it holds back and one shader key to reproduce it with
       ibuilder replay-decisions FILE...
                    a device's decisions journal (Documents/gameapp.decisions.tsv, its .1 first): each launch decision taken again from the facts
                    it recorded; exit 1 when this code would decide one of them otherwise

exit codes: 0 every stage ok, 1 a stage failed (stage 3 with no library included; the chain still ran to the end), 2 usage, 75 ended to be run again (memory before stage 3),
            130 cancelled, 131 paused";

fn parse() -> Result<CliArgs, String> {
    parse_from(std::env::args().skip(1))
}

fn parse_from(args: impl IntoIterator<Item = String>) -> Result<CliArgs, String> {
    let mut a = CliArgs::default();
    let mut it = args.into_iter().peekable();
    let need = |name: &str, it: &mut dyn Iterator<Item = String>| {
        it.next().ok_or_else(|| format!("{name} needs a value"))
    };
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--exefs" => a.exefs = need("--exefs", &mut it)?.into(),
            "--out" => a.out = need("--out", &mut it)?.into(),
            "--nup" => a.nup = Some(PathBuf::from(need("--nup", &mut it)?)),
            "--program" => {
                a.nup_program = Some(
                    need("--program", &mut it)?
                        .parse()
                        .map_err(|_| "--program needs a program index integer".to_string())?,
                )
            }
            "--package" => {
                let raw = need("--package", &mut it)?;
                let trimmed = raw.trim();
                let v = if trimmed.eq_ignore_ascii_case("base") {
                    0
                } else {
                    trimmed
                        .strip_prefix('v')
                        .or_else(|| trimmed.strip_prefix('V'))
                        .unwrap_or(trimmed)
                        .parse::<u32>()
                        .map_err(|_| {
                            "--package needs 'base', 'v<N>', or a version integer".to_string()
                        })?
                };
                a.nup_version = Some(v);
            }
            "--nsp" => a.nsp = Some(PathBuf::from(need("--nsp", &mut it)?)),
            "--dump" => a.dump = Some(PathBuf::from(need("--dump", &mut it)?)),
            "--dump-version" => {
                let v = need("--dump-version", &mut it)?;
                a.dump_version = Some(
                    v.parse::<u32>()
                        .map_err(|_| format!("--dump-version {v}: expected a decimal integer"))?,
                );
            }
            "--keys" => a.keys = Some(PathBuf::from(need("--keys", &mut it)?)),
            "--update" => a.update = Some(PathBuf::from(need("--update", &mut it)?)),
            "--title" => {
                let v = need("--title", &mut it)?;
                a.title = Some(parse_title(&v)?);
            }
            "--dlc" => a.dlc.push(PathBuf::from(need("--dlc", &mut it)?)),
            "--aoc-dir" => a.aoc_dir = Some(PathBuf::from(need("--aoc-dir", &mut it)?)),
            "--allow-damaged" => a.allow_damaged = true,
            "--bundle" => a.bundle = Some(PathBuf::from(need("--bundle", &mut it)?)),
            "--host" => a.host = Some(PathBuf::from(need("--host", &mut it)?)),
            "--romfs" => a.romfs = Some(PathBuf::from(need("--romfs", &mut it)?)),
            "--control" => a.control = Some(PathBuf::from(need("--control", &mut it)?)),
            "--modules" => a.modules = Some(need("--modules", &mut it)?),
            "--threads" => {
                a.threads = Some(
                    need("--threads", &mut it)?
                        .parse()
                        .map_err(|_| "--threads needs a number".to_string())?,
                )
            }
            "--app-build" => a.app_build = need("--app-build", &mut it)?,
            "--identifier" => a.identifier = need("--identifier", &mut it)?,
            "--report" => a.report = Some(PathBuf::from(need("--report", &mut it)?)),
            "--shaders" => a.shaders = true,
            "--shader-chain" => a.shader_chain = Some(need("--shader-chain", &mut it)?),
            "--engine" => a.engine = Some(PathBuf::from(need("--engine", &mut it)?)),
            "--shader-jobs" => {
                a.shader_jobs = Some(
                    need("--shader-jobs", &mut it)?
                        .parse()
                        .map_err(|_| "--shader-jobs needs a number".to_string())?,
                )
            }
            "--set" => {
                let kv = need("--set", &mut it)?;
                let (k, v) = kv
                    .split_once('=')
                    .filter(|(k, _)| !k.is_empty())
                    .ok_or_else(|| format!("--set needs KEY=VALUE, got {kv}"))?;
                a.set.push((k.to_string(), v.to_string()));
            }
            "--mock" => a.mock = true,
            "--upstream-profiles" => {
                // an optional value: the next argument when it is not another option
                let r = match it.peek() {
                    Some(n) if !n.starts_with('-') => it.next().unwrap(),
                    _ => "main".to_string(),
                };
                a.upstream_ref = Some(r);
            }
            "-v" | "--verbose" => a.verbose = true,
            "--version" => {
                println!(
                    "ibuilder {} (stage workers: {})",
                    env!("CARGO_PKG_VERSION"),
                    wired().join(", ")
                );
                std::process::exit(0);
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if (a.exefs.as_os_str().is_empty() && a.nup.is_none() && a.nsp.is_none() && a.dump.is_none())
        || a.out.as_os_str().is_empty()
    {
        return Err(
            "--exefs (or --nup, or --nsp with --keys, or --dump) and --out are required".into(),
        );
    }
    Ok(a)
}

/// `--title`: 16 hex digits (an optional `0x`), not zero.
fn parse_title(v: &str) -> Result<u64, String> {
    let h = v.trim().trim_start_matches("0x").trim_start_matches("0X");
    match u64::from_str_radix(h, 16) {
        Ok(t) if t != 0 && h.len() <= 16 => Ok(t),
        _ => Err(format!(
            "--title needs a title id in hex (e.g. 010047F01AA10000), got {v}"
        )),
    }
}

fn main() -> ExitCode {
    // `ibuilder titles FILE [--keys FILE]`: the applications a container holds, one per base CNMT
    if std::env::args().nth(1).as_deref() == Some("titles") {
        let rest: Vec<String> = std::env::args().skip(2).collect();
        let mut file = None;
        let mut keys = None;
        let mut it = rest.into_iter();
        while let Some(x) = it.next() {
            match x.as_str() {
                "--keys" => keys = it.next().map(PathBuf::from),
                _ if file.is_none() => file = Some(PathBuf::from(x)),
                _ => {
                    eprintln!("usage: ibuilder titles <game.nsp|game.xci> [--keys prod.keys]");
                    return ExitCode::from(2);
                }
            }
        }
        let Some(file) = file else {
            eprintln!("usage: ibuilder titles <game.nsp|game.xci> [--keys prod.keys]");
            return ExitCode::from(2);
        };
        return match ibuilder_cli::adapters::list_titles(&file, keys.as_deref()) {
            Ok(text) => {
                print!("{text}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("ibuilder titles: {e}");
                ExitCode::from(1)
            }
        };
    }
    // `ibuilder air-census FILE|DIR...`: why shaders stay .metal across games (packs' air_fallback.tsv, stages logs), ranked
    if std::env::args().nth(1).as_deref() == Some("air-census") {
        let paths: Vec<std::path::PathBuf> = std::env::args().skip(2).map(Into::into).collect();
        if paths.is_empty() {
            eprintln!(
                "usage: ibuilder air-census <air_fallback.tsv | pipeline.stages.log | folder>..."
            );
            return ExitCode::from(2);
        }
        let mut sources = Vec::new();
        for f in ibuilder_cli::air_census::collect_files(&paths) {
            match std::fs::read(&f) {
                Ok(b) => sources.push(ibuilder_cli::air_census::Source {
                    label: f.display().to_string(),
                    text: String::from_utf8_lossy(&b).into_owned(),
                }),
                Err(e) => eprintln!("ibuilder: {}: {e}", f.display()),
            }
        }
        if sources.is_empty() {
            eprintln!("ibuilder air-census: no air_fallback.tsv or stages log found");
            return ExitCode::from(2);
        }
        let (c, games) = ibuilder_cli::air_census::census(&sources);
        print!("{}", ibuilder_cli::air_census::report(&c, &games));
        return ExitCode::SUCCESS;
    }
    // `ibuilder replay-decisions FILE...`: a device's decisions journal, its launch decisions taken again by this code
    if std::env::args().nth(1).as_deref() == Some("replay-decisions") {
        let files: Vec<String> = std::env::args().skip(2).collect();
        if files.is_empty() {
            eprintln!(
                "usage: ibuilder replay-decisions gameapp.decisions.tsv.1 gameapp.decisions.tsv"
            );
            return ExitCode::from(2);
        }
        let mut texts = Vec::with_capacity(files.len());
        for f in &files {
            match std::fs::read_to_string(f) {
                Ok(t) => texts.push(t),
                Err(e) => {
                    eprintln!("ibuilder: {f}: {e}");
                    return ExitCode::from(2);
                }
            }
        }
        let text = ibuilder_cli::join_journal_files(&texts);
        let (report, differ) = ibuilder_cli::replay_decisions_report(&text);
        print!("{report}");
        return ExitCode::from(if differ > 0 { 1 } else { 0 });
    }
    let args = match parse() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("ibuilder: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    #[cfg(feature = "memprofile")]
    ibuilder_alloc::prof::set_big_threshold(ibuilder_alloc::BIG_BLOCK);
    #[cfg(feature = "memprofile")]
    let prof_run = ibuilder_alloc::prof::Run::start();
    #[cfg(feature = "profile")]
    let fetcher: Option<std::sync::Arc<dyn ibuilder_profile::upstream::Fetcher>> = args
        .upstream_ref
        .as_ref()
        .map(|_| std::sync::Arc::new(Curl) as _);
    #[cfg(not(feature = "profile"))]
    let fetcher = None;
    let outcome = run_with(&args, fetcher);
    #[cfg(feature = "memprofile")]
    print!("\n{}", prof_run.finish(30, 8, true));
    match outcome {
        Ok(r) => {
            print!("{}", format_report(&r));
            if let Some(p) = &args.report
                && let Err(e) = std::fs::write(p, report_tsv(&r))
            {
                eprintln!("ibuilder: {}: {e}", p.display());
            }
            ExitCode::from(exit_code(&r.chain))
        }
        Err(e) => {
            eprintln!("ibuilder: {e}");
            ExitCode::from(2)
        }
    }
}

/// `--upstream-profiles`: one HTTPS GET through `/usr/bin/curl` (the Mac's own TLS; this binary only, never the app, which fetches with
/// URLSession through the FFI). `-q` first: no `~/.curlrc` (it could add a header or a token); no `-n`: no `~/.netrc`; https only, redirects
/// included; the body is written to `out` whatever the status, which is the result.
#[cfg(feature = "profile")]
struct Curl;

#[cfg(feature = "profile")]
impl ibuilder_profile::upstream::Fetcher for Curl {
    fn get(&self, url: &str, accept: &str, max_bytes: u64, out: &Path) -> Result<u16, String> {
        let o = std::process::Command::new("/usr/bin/curl")
            .args([
                "-q",
                "-sS",
                "-L",
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
            ])
            .args(["--connect-timeout", "15", "--max-time", "120"])
            .args(["--max-filesize", &max_bytes.max(1).to_string()])
            .args([
                "-H",
                &format!("Accept: {accept}"),
                "-A",
                "ibuilder-upstream-profiles",
            ])
            .arg("-o")
            .arg(out)
            .args(["-w", "%{http_code}", "--", url])
            .output()
            .map_err(|e| format!("/usr/bin/curl: {e}"))?;
        if !o.status.success() {
            return Err(format!(
                "curl: {} (exit {})",
                String::from_utf8_lossy(&o.stderr).trim(),
                o.status.code().unwrap_or(-1)
            ));
        }
        String::from_utf8_lossy(&o.stdout)
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|s| *s >= 100)
            .ok_or_else(|| "curl: no HTTP status".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_accepts_dump_with_out() {
        let a = parse_from(
            [
                "--dump",
                "/tmp/game_dump",
                "--dump-version",
                "2",
                "--out",
                "/tmp/out",
            ]
            .into_iter()
            .map(String::from),
        )
        .expect("--dump with --out must be accepted");
        assert_eq!(a.dump.as_deref(), Some(Path::new("/tmp/game_dump")));
        assert_eq!(a.dump_version, Some(2));
        assert_eq!(a.out, Path::new("/tmp/out"));
    }
}
