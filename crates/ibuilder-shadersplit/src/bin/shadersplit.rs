//! `shadersplit`: the Mac CLI of the split (the Python's `shader_split.py <RomFS> <main> <pkg> <map> <facts> <pairs> <pso_pairs> [dlc]` with the profile folder).
//!
//! ```text
//! shadersplit --romfs RomFS.img --main ExeFS/main --pkg out/pkg --tables out/tables --profile <folder with <title id>/game.tsv> --game <title id>
//!             [--jobs 8] [--memo <folder>] [--dlc a.img,b.img] [--sibling-roms a.img,b.img] [--update-romfs RomFS2 --update-main main2] [--glslc-capture dir] [--nro-dir dir]
//!             [--registered shader_map.tsv] [--record split.record] [--glslc-play captures.json] [--carve | --no-carve] [--readers a.ibr,b.ibr]
//! ```

use ibuilder_shadersplit::{Carve, CarveLimits, NoGate, OodleDecoder, Ruzstd, SplitOptions, split};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Mutex;

struct EnvOodleHost {
    inner: Mutex<(Child, ChildStdin, ChildStdout)>,
}

impl EnvOodleHost {
    fn from_env() -> Option<Self> {
        let host = std::env::var_os("DM_OODLE_HOST")?;
        let mods = std::env::var("DM_OODLE_MODULES").unwrap_or_default();
        let mut cmd = Command::new(host);
        cmd.env("DM_OODLE_SERVE", "1");
        for m in mods.split([' ', ',']).filter(|s| !s.is_empty()) {
            cmd.arg(m);
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd.spawn().ok()?;
        let stdin = child.stdin.take()?;
        let stdout = child.stdout.take()?;
        Some(Self {
            inner: Mutex::new((child, stdin, stdout)),
        })
    }
}

impl Drop for EnvOodleHost {
    fn drop(&mut self) {
        if let Ok(mut g) = self.inner.lock() {
            let _ = g.0.kill();
            let _ = g.0.wait();
        }
    }
}

impl OodleDecoder for EnvOodleHost {
    fn decode(&self, comp: &[u8], raw_len: usize, legacy_lzna: bool) -> Result<Vec<u8>, String> {
        let mut g = self
            .inner
            .lock()
            .map_err(|_| "DM_OODLE_HOST mutex poisoned".to_string())?;
        let hdr_raw = (raw_len as u64) | if legacy_lzna { 1u64 << 63 } else { 0 };
        g.1.write_all(&(comp.len() as u64).to_le_bytes())
            .map_err(|e| e.to_string())?;
        g.1.write_all(&hdr_raw.to_le_bytes())
            .map_err(|e| e.to_string())?;
        g.1.write_all(comp).map_err(|e| e.to_string())?;
        g.1.flush().map_err(|e| e.to_string())?;
        let mut out_hdr = [0u8; 8];
        g.2.read_exact(&mut out_hdr).map_err(|e| e.to_string())?;
        let got = u64::from_le_bytes(out_hdr) as usize;
        if got != raw_len {
            return Err(format!(
                "DM_OODLE_HOST decode failed ({} -> {raw_len}, got {got})",
                comp.len()
            ));
        }
        let mut out = vec![0u8; got];
        if got > 0 {
            g.2.read_exact(&mut out).map_err(|e| e.to_string())?;
        }
        Ok(out)
    }
}

/// The same allocator the `ibuilder` CLI runs with: big blocks go back to the kernel when freed (docs/chain/MEMORY-RUST.md). `--features system-alloc` turns it off, to measure what it saves.
#[cfg(not(feature = "system-alloc"))]
#[global_allocator]
static GLOBAL: ibuilder_alloc::BigBlocks = ibuilder_alloc::BigBlocks;

fn main() {
    let mut a = std::env::args().skip(1);
    let (mut romfs, mut main_nso, mut pkg, mut tables, mut profile, mut game) =
        (None, None, None, None, None, None);
    let (mut jobs, mut memo, mut dlc, mut sibling_roms, mut cap, mut nro) = (
        8usize,
        None::<PathBuf>,
        Vec::<PathBuf>::new(),
        Vec::<PathBuf>::new(),
        None::<PathBuf>,
        None::<PathBuf>,
    );
    let (mut up_romfs, mut up_main) = (Vec::<PathBuf>::new(), Vec::<PathBuf>::new());
    let (mut registered, mut record, mut play) =
        (None::<PathBuf>, None::<PathBuf>, None::<PathBuf>);
    let mut carve = Carve::from_env_or_fallback();
    let mut readers = Vec::new();
    while let Some(k) = a.next() {
        let mut v = || {
            a.next()
                .unwrap_or_else(|| usage(&format!("{k} needs a value")))
        };
        match k.as_str() {
            "--romfs" => romfs = Some(PathBuf::from(v())),
            "--main" => main_nso = Some(PathBuf::from(v())),
            "--pkg" => pkg = Some(PathBuf::from(v())),
            "--tables" => tables = Some(PathBuf::from(v())),
            "--profile" => profile = Some(PathBuf::from(v())),
            "--game" => game = Some(v()),
            "--jobs" => {
                jobs = v()
                    .parse()
                    .unwrap_or_else(|_| usage("--jobs takes a number"))
            }
            "--memo" => memo = Some(PathBuf::from(v())),
            "--dlc" => {
                dlc = v()
                    .split(',')
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .collect()
            }
            "--sibling-roms" => {
                let raw = v();
                let trimmed = raw.trim();
                if trimmed.starts_with('[') {
                    let parsed: Vec<String> = serde_json::from_str(trimmed)
                        .unwrap_or_else(|e| usage(&format!("--sibling-roms invalid JSON: {e}")));
                    sibling_roms.extend(
                        parsed
                            .into_iter()
                            .filter(|s| !s.is_empty())
                            .map(PathBuf::from),
                    );
                } else {
                    sibling_roms.extend(
                        trimmed
                            .split(',')
                            .filter(|s| !s.is_empty())
                            .map(PathBuf::from),
                    );
                }
            }
            "--update-romfs" => up_romfs.push(PathBuf::from(v())),
            "--update-main" => up_main.push(PathBuf::from(v())),
            "--glslc-capture" => cap = Some(PathBuf::from(v())),
            "--nro-dir" => nro = Some(PathBuf::from(v())),
            "--registered" => registered = Some(PathBuf::from(v())),
            "--glslc-play" => play = Some(PathBuf::from(v())),
            "--record" => record = Some(PathBuf::from(v())),
            // the carving fallback (src/carve.rs): shaders found by their bytes in the files no reader got one from; without either flag `IBUILDER_SHADER_CARVE` decides
            "--carve" => carve = Carve::On(CarveLimits::default()),
            "--carve-fallback" => carve = Carve::Fallback(CarveLimits::default()),
            "--no-carve" => carve = Carve::Off,
            // format readers that are data (docs/OTA-READERS.md), from their texts: what the app gets in a signed pack
            "--readers" => {
                for p in v().split(',').filter(|s| !s.is_empty()) {
                    let text =
                        std::fs::read_to_string(p).unwrap_or_else(|e| usage(&format!("{p}: {e}")));
                    match ibuilder_readers::Reader::parse(&text) {
                        Ok(r) => readers.push(r),
                        Err(e) => usage(&format!("{p}: {e}")),
                    }
                }
            }
            _ => usage(&format!("unknown argument {k}")),
        }
    }
    let need =
        |o: Option<PathBuf>, n: &str| o.unwrap_or_else(|| usage(&format!("{n} is required")));
    let (romfs, main_nso, pkg, tables, profile) = (
        need(romfs, "--romfs"),
        need(main_nso, "--main"),
        need(pkg, "--pkg"),
        need(tables, "--tables"),
        need(profile, "--profile"),
    );
    let game = game.unwrap_or_else(|| usage("--game is required"));
    if up_romfs.len() != up_main.len() {
        usage("--update-romfs and --update-main pair one to one");
    }
    let mut o = SplitOptions::single(&romfs, &main_nso, &pkg, &tables, &profile, &game);
    for (r, m) in up_romfs.iter().zip(&up_main) {
        o.versions.push((r, m));
    }
    o.dlc = dlc.iter().map(|p| p.as_path()).collect();
    o.sibling_roms = sibling_roms.iter().map(|p| p.as_path()).collect();
    o.jobs = jobs;
    o.memo_dir = memo.as_deref();
    o.glslc_capture = cap.as_deref();
    o.nro_dir = nro.as_deref();
    o.registered = registered.as_deref();
    o.glslc_play = play.as_deref();
    o.record = record.as_deref();
    o.carve = carve;
    let readers = ibuilder_shadersplit::readers::Readers::new(readers);
    o.readers = Some(&readers).filter(|r| !r.is_empty());
    let oodle_host = EnvOodleHost::from_env();
    o.oodle = oodle_host.as_ref().map(|h| h as &dyn OodleDecoder);
    let t0 = std::time::Instant::now();
    let log = |l: &str| println!("{l}");
    match split(&o, &Ruzstd, &NoGate, &log) {
        Ok(s) => {
            println!(
                "shaders {} wall {:.1} s ({} jobs reused, {} ran, {} unreadable files)",
                s.shaders,
                t0.elapsed().as_secs_f64(),
                s.jobs_reused,
                s.jobs_ran,
                s.unreadable
            );
        }
        Err(e) => {
            eprintln!("[RED] {e}");
            std::process::exit(1);
        }
    }
}

fn usage(why: &str) -> ! {
    eprintln!(
        "shadersplit: {why}\nusage: shadersplit --romfs <RomFS.img|folder> --main <main NSO> --pkg <dir> --tables <dir> --profile <dir> --game <title id> [--jobs N] [--memo dir] [--dlc a,b] [--update-romfs R --update-main M] [--glslc-capture dir] [--nro-dir dir] [--registered shader_map.tsv] [--record split.record] [--glslc-play captures.json] [--carve | --no-carve] [--readers a.ibr,b.ibr]"
    );
    std::process::exit(2);
}
