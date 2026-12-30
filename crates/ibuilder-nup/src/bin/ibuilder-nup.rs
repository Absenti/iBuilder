//! `ibuilder-nup`: the Mac tool over the NUP reader. Subcommands:
//!
//! ```text
//! ibuilder-nup info FILE                       the packages, versions, DLC, sizes, counts
//! ibuilder-nup extract FILE --out DIR [--aoc DIR] [--version N] [--program N] [--threads N] [--exefs-only] [--ruzstd]
//! ibuilder-nup verify FILE [--threads N] [--ruzstd]    every file of the container against its SHA-256, nothing written
//! ibuilder-nup bench-zstd FILE [N]              the C libzstd and ruzstd on the first N zstd files of the container
//! ibuilder-nup formats RomFS.img                the image's .zs files that do not start with a zstd frame (romfs_image.format_mismatches)
//! ```

use ibuilder_nup::{
    Nup, Options, Progress, Ruzstd, ZstdBackend, extract_application, pack_exefs_only, scan,
    verify_container,
};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

fn usage() -> ! {
    eprintln!(
        "usage: ibuilder-nup info FILE | extract FILE --out DIR [--aoc DIR] [--version N] [--program N] [--threads N] [--exefs-only] [--ruzstd] | extract-romfs FILE --out DIR [--version N] [--program N] [--exefs] --prefix P... | verify FILE [--threads N] [--ruzstd] | bench-zstd FILE [N]"
    );
    std::process::exit(2);
}

fn gib(b: u64) -> f64 {
    b as f64 / (1u64 << 30) as f64
}

fn open(path: &Path, ruzstd: bool) -> Nup {
    let n = match Nup::open(path) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("[RED] {e}");
            std::process::exit(1);
        }
    };
    if ruzstd {
        n.with_backend(Arc::new(Ruzstd))
    } else {
        n
    }
}

fn options(threads: usize) -> Options {
    let t0 = Instant::now();
    let last = Arc::new(Mutex::new((String::new(), 0u64)));
    let mut o = Options {
        threads,
        ..Options::default()
    };
    o.say = Some(Arc::new(|s| println!("{s}")));
    o.progress = Some(Arc::new(move |p: &Progress| {
        let mut l = last.lock().unwrap();
        let now = t0.elapsed().as_secs();
        if l.0 == p.step && now == l.1 && p.done_bytes < p.total_bytes {
            return;
        }
        *l = (p.step.clone(), now);
        let rate = if now > 0 {
            p.done_bytes as f64 / now as f64 / 1e6
        } else {
            0.0
        };
        eprintln!(
            "  [{:>5}s] {}: {:.2}/{:.2} GiB, {}/{} files ({:.0} MB/s)",
            now,
            p.step,
            gib(p.done_bytes),
            gib(p.total_bytes),
            p.done_files,
            p.total_files,
            rate
        );
    }));
    o
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        usage();
    }
    let cmd = args[0].as_str();
    let file = PathBuf::from(&args[1]);
    let mut out: Option<PathBuf> = None;
    let mut aoc: Option<PathBuf> = None;
    let (mut version, mut program, mut threads) = (None::<u32>, None::<u32>, 0usize);
    let (mut exefs_only, mut exefs_too, mut ruzstd) = (false, false, false);
    let mut prefixes: Vec<String> = vec![];
    let mut rest: Vec<String> = vec![];
    let mut i = 2;
    while i < args.len() {
        let a = args[i].as_str();
        let val = |i: &mut usize| -> String {
            *i += 1;
            args.get(*i).cloned().unwrap_or_else(|| usage())
        };
        match a {
            "--out" => out = Some(PathBuf::from(val(&mut i))),
            "--aoc" => aoc = Some(PathBuf::from(val(&mut i))),
            "--version" => version = Some(val(&mut i).parse().unwrap_or_else(|_| usage())),
            "--program" => program = Some(val(&mut i).parse().unwrap_or_else(|_| usage())),
            "--threads" => threads = val(&mut i).parse().unwrap_or_else(|_| usage()),
            "--exefs-only" => exefs_only = true,
            "--exefs" => exefs_too = true,
            "--prefix" => {
                let p = val(&mut i).trim_matches('/').to_string();
                if !p.is_empty() {
                    prefixes.push(p);
                }
            }
            "--ruzstd" => ruzstd = true,
            _ => rest.push(a.to_string()),
        }
        i += 1;
    }
    let t0 = Instant::now();
    let code = match cmd {
        "info" => info(&open(&file, ruzstd)),
        "extract" => {
            let Some(out) = out else { usage() };
            let n = open(&file, ruzstd);
            println!("zstd backend: {}", n.backend_name());
            let opts = options(threads);
            let r = if exefs_only {
                scan(&n, program)
                    .and_then(|sc| {
                        let ver = version.unwrap_or_else(|| {
                            sc.versions.keys().next_back().copied().unwrap_or(0)
                        });
                        let ki = if ver != 0 {
                            sc.versions.get(&ver).copied()
                        } else {
                            sc.base
                        };
                        let Some(ki) = ki else {
                            return Err(ibuilder_nup::Error::Msg(format!("no version {ver}")));
                        };
                        pack_exefs_only(
                            &n,
                            &sc,
                            &n.packages[ki],
                            sc.base.map(|b| &n.packages[b]),
                            &out,
                            &opts,
                        )
                    })
                    .map(|_| println!("ExeFS and control data written to {}", out.display()))
            } else {
                extract_application(
                    &file,
                    &out,
                    aoc.as_ref()
                        .map(|a| {
                            Box::new({
                                let a = a.clone();
                                move |_: &str| a.clone()
                            }) as Box<dyn Fn(&str) -> PathBuf>
                        })
                        .as_deref(),
                    program,
                    version,
                    Some(n),
                    &opts,
                )
                .map(|x| {
                    if let Some(aoc) = aoc.as_deref().filter(|_| !x.dlc.is_empty()) {
                        ibuilder_nup::dlc::prune(aoc, &x.dlc);
                    }
                    println!(
                        "{}: version {} ({}), image {}, {} DLC",
                        x.title_id,
                        x.version,
                        x.package,
                        x.how.as_str(),
                        x.dlc.len()
                    );
                })
            };
            match r {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("[RED] {e}");
                    1
                }
            }
        }
        "verify" => {
            let n = open(&file, ruzstd);
            println!("zstd backend: {}", n.backend_name());
            match verify_container(&n, &options(threads)) {
                Ok((files, bytes)) => {
                    println!(
                        "{files} files, {:.2} GiB: every file matches its size and SHA-256",
                        gib(bytes)
                    );
                    0
                }
                Err(e) => {
                    eprintln!("[RED] {e}");
                    1
                }
            }
        }
        "formats" => match ibuilder_nup::romfs::format_mismatches(&file) {
            Ok((looked, bad)) => {
                println!(
                    "{looked} files whose names promise a format looked at, {} that do not start as promised",
                    bad.len()
                );
                for (p, sz, b) in bad {
                    println!("  {p}: {sz} bytes, first bytes {:02x?}", b);
                }
                0
            }
            Err(e) => {
                eprintln!("[RED] {e}");
                1
            }
        },
        "bench-zstd" => {
            let nmax: usize = rest.first().and_then(|s| s.parse().ok()).unwrap_or(200);
            bench(&open(&file, false), nmax)
        }
        "extract-romfs" => {
            let Some(out) = out else { usage() };
            if prefixes.is_empty() {
                usage();
            }
            extract_romfs(
                &open(&file, ruzstd),
                &out,
                version,
                program,
                exefs_too,
                &prefixes,
            )
        }
        _ => usage(),
    };
    eprintln!("wall {:.1} s", t0.elapsed().as_secs_f64());
    std::process::exit(code);
}

fn info(n: &Nup) -> i32 {
    println!(
        "{}: {} bytes, {} packages, {} folders, {} files, toc sha {}",
        n.label,
        n.fsize,
        n.packages.len(),
        n.dir_count(),
        n.file_count(),
        n.toc_sha
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    for k in &n.packages {
        println!(
            "  package {}: {} title {:016X} version {} kind {} flags {} root {} exefs {:#x} romfs {:#x} meta {} B",
            k.index,
            k.name,
            k.title_id,
            k.version,
            k.kind,
            k.flags,
            k.root,
            k.exefs,
            k.romfs,
            k.meta_size
        );
        if let Ok(m) = n.meta(k) {
            let list: Vec<String> = m
                .iter()
                .map(|(t, d)| format!("{t:#x}:{}B", d.len()))
                .collect();
            println!("    meta records: {}", list.join(" "));
        }
        println!(
            "    tree: {:.2} GiB; romfs: {:.2} GiB",
            gib(n.tree_bytes(k.root)),
            if k.romfs != ibuilder_nup::NO_DIR {
                gib(n.tree_bytes(k.romfs))
            } else {
                0.0
            }
        );
        if k.exefs != ibuilder_nup::NO_DIR {
            for c in n.children(k.exefs) {
                if !c.is_dir {
                    let (eo, es, codec) = n.file_extent(c.index);
                    println!(
                        "    exefs/{} {} B (stored {} B at {:#x}, codec {})",
                        String::from_utf8_lossy(c.name),
                        n.file_size(c.index),
                        es,
                        eo,
                        codec
                    );
                }
            }
        }
    }
    // files, bytes, stored bytes, by codec
    let mut by = [[0u64; 3]; 3];
    for i in 0..n.file_count() {
        let (_, stored, codec) = n.file_extent(i);
        let c = &mut by[codec as usize];
        *c = [c[0] + 1, c[1] + n.file_size(i), c[2] + stored];
    }
    let [raw, zstd, lz4b] = by;
    let packed = |c: [u64; 3], name: &str| {
        format!(
            "{} {name} ({:.2} GiB stored as {:.2} GiB)",
            c[0],
            gib(c[1]),
            gib(c[2])
        )
    };
    println!(
        "files: {} raw ({:.2} GiB), {}, {}",
        raw[0],
        gib(raw[1]),
        packed(zstd, "zstd"),
        packed(lz4b, "LZ4B")
    );
    match scan(n, None) {
        Ok(sc) => println!(
            "scan: program {:016X} of application {:016X}, base {}, versions {:?}, {} DLC, aoc base {:016X}, siblings {}",
            sc.program_id,
            sc.application,
            sc.base.is_some(),
            sc.versions.keys().collect::<Vec<_>>(),
            sc.dlc.len(),
            sc.aoc_base,
            sc.siblings.len()
        ),
        Err(e) => println!("scan: {e}"),
    }
    0
}

fn bench(n: &Nup, nmax: usize) -> i32 {
    use std::sync::atomic::AtomicBool;
    // the zstd files of the container by decreasing size, the first nmax
    let mut zs: Vec<usize> = (0..n.file_count())
        .filter(|&i| n.file_extent(i).2 == 1 && n.file_size(i) > 0)
        .collect();
    zs.sort_by_key(|&i| std::cmp::Reverse(n.file_size(i)));
    zs.truncate(nmax);
    let bytes: u64 = zs.iter().map(|&i| n.file_size(i)).sum();
    let stored: u64 = zs.iter().map(|&i| n.file_extent(i).1).sum();
    println!(
        "{} zstd files, {:.2} GiB uncompressed ({:.2} GiB stored)",
        zs.len(),
        gib(bytes),
        gib(stored)
    );
    let no = AtomicBool::new(false);
    for (name, rz) in [("libzstd (C)", false), ("ruzstd (pure Rust)", true)] {
        let backend: Arc<dyn ZstdBackend> = if rz {
            Arc::new(Ruzstd)
        } else {
            ibuilder_nup::default_backend()
        };
        let m = Nup::open(&n.path).unwrap().with_backend(backend);
        let t = Instant::now();
        for &i in &zs {
            if let Err(e) = m.copy(i, &mut |_| Ok(()), &no) {
                eprintln!("{name}: {e}");
                return 1;
            }
        }
        let s = t.elapsed().as_secs_f64();
        println!(
            "{name}: {:.2} s, {:.0} MB/s of output (decode + SHA-256, 1 thread)",
            s,
            bytes as f64 / s / 1e6
        );
    }
    0
}

fn extract_romfs(
    n: &Nup,
    out: &Path,
    version: Option<u32>,
    program: Option<u32>,
    exefs_too: bool,
    prefixes: &[String],
) -> i32 {
    use std::sync::atomic::AtomicBool;

    let sc = match scan(n, program) {
        Ok(sc) => sc,
        Err(e) => {
            eprintln!("[RED] scan: {e}");
            return 1;
        }
    };
    let ver = version.unwrap_or_else(|| sc.versions.keys().next_back().copied().unwrap_or(0));
    let ki = if ver != 0 {
        sc.versions.get(&ver).copied()
    } else {
        sc.base
    };
    let Some(ki) = ki else {
        eprintln!("[RED] no version {ver}");
        return 1;
    };

    if exefs_too {
        let exefs_dir = out.join("exefs");
        if let Err(e) =
            ibuilder_nup::extract::exefs(n, &n.packages[ki], &exefs_dir, &Options::default())
        {
            eprintln!("[RED] exefs: {e}");
            return 1;
        }
        println!("exefs written to {}", exefs_dir.display());
    }

    let romfs_dir = out.join("romfs");
    let cancel = AtomicBool::new(false);
    let mut files = 0usize;
    let mut bytes = 0u64;

    let mut pkg_indices = Vec::new();
    if let Some(bi) = sc.base
        && bi != ki
    {
        pkg_indices.push(bi);
    }
    pkg_indices.push(ki);

    for pi in pkg_indices {
        let root = n.packages[pi].romfs;
        if root == ibuilder_nup::NO_DIR {
            continue;
        }
        if let Err(e) = walk_romfs_prefix(
            n, root, "", &romfs_dir, prefixes, &cancel, &mut files, &mut bytes,
        ) {
            eprintln!("[RED] extract-romfs: {e}");
            return 1;
        }
    }

    println!(
        "extract-romfs: {files} files, {:.1} MiB written to {}",
        bytes as f64 / (1024.0 * 1024.0),
        romfs_dir.display()
    );
    0
}

#[allow(clippy::too_many_arguments)]
fn walk_romfs_prefix(
    n: &Nup,
    dir: u32,
    rel_dir: &str,
    out_root: &Path,
    prefixes: &[String],
    cancel: &std::sync::atomic::AtomicBool,
    files: &mut usize,
    bytes: &mut u64,
) -> std::result::Result<(), String> {
    use std::io::Write as _;

    for c in n.children(dir) {
        let name = String::from_utf8_lossy(c.name);
        let rel = if rel_dir.is_empty() {
            name.into_owned()
        } else {
            format!("{rel_dir}/{name}")
        };
        if c.is_dir {
            let want_dir = prefixes.iter().any(|p| {
                rel == *p || rel.starts_with(&format!("{p}/")) || p.starts_with(&format!("{rel}/"))
            });
            if want_dir {
                walk_romfs_prefix(
                    n,
                    c.index as u32,
                    &rel,
                    out_root,
                    prefixes,
                    cancel,
                    files,
                    bytes,
                )?;
            }
        } else {
            let want_file = prefixes
                .iter()
                .any(|p| rel == *p || rel.starts_with(&format!("{p}/")));
            if want_file {
                let dst = out_root.join(&rel);
                if let Some(parent) = dst.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| format!("{}: {e}", parent.display()))?;
                }
                let mut f =
                    std::fs::File::create(&dst).map_err(|e| format!("{}: {e}", dst.display()))?;
                n.copy(c.index, &mut |chunk| f.write_all(chunk), cancel)
                    .map_err(|e| format!("{}: {e}", dst.display()))?;
                *files += 1;
                *bytes += n.file_size(c.index);
            }
        }
    }
    Ok(())
}
