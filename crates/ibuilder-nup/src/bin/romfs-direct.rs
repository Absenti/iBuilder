//! `romfs-direct`: DirectArchive for `.nsp` / `.xci` / `.nsz` on the Mac — write a descriptor, check
//! it file by file against a full extraction, measure it.
//!
//! ```text
//! romfs-direct write    <docs root> <container> [--update <container>] <prod.keys> <image> [--allow-solid-ncz]
//! romfs-direct manifest <RomFS.img>                       path<TAB>size<TAB>sha256 of every file of a full extraction
//! romfs-direct check    <docs root> <image> <prod.keys> [--manifest <tsv>] [--out <tsv>] [--bench <n random reads>]
//! romfs-direct aoc-list <container> <prod.keys> [--verify] [--app <title id>]   the add-on contents (DLC) of a container; --verify recomputes each IVFC chain
//! romfs-direct write-aoc <docs root> <container> <DLC title id> <prod.keys> <image> [--full]   a DirectArchive descriptor of one DLC's RomFS (--full: the full DMROMFS1 image)
//! romfs-direct synth-aoc <dir>                            a synthetic <dir>/Documents/games/super.xci (programme + three DLC, two ticketed), <dir>/prod.keys, <dir>/specs
//! romfs-direct manifest-dm <image>                        path, size, sha256 of every file of a DMROMFS1 image (written by --full)
//! romfs-direct synth    <dir>                             a synthetic <dir>/Documents/games/synth.nsp, <dir>/prod.keys, <dir>/RomFS.full.img
//! ```
//!
//! Container paths for `write` are relative to `<docs root>` (or absolute inside it); the sidecar
//! stores them relative.  `check` reads every file of the image's index through the mount (the
//! same path the host's `hyper_fs_ops_t` takes), prints the same manifest format, and with
//! `--manifest` compares it line by line: exit 1 on the first difference.  `prod.keys` is read and
//! never printed.
use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use hc_vfs::direct::Config;
use ibuilder_nup::romfs_nca::{self, DescriptorOptions, Mount};
use sha2::{Digest, Sha256};

type R<T> = Result<T, Box<dyn std::error::Error>>;

fn usage() -> ! {
    eprintln!(
        "usage:\n  romfs-direct write <docs root> <container> [--update <container>] <prod.keys> <image> [--allow-solid-ncz]\n  \
         romfs-direct manifest <RomFS.img>\n  romfs-direct check <docs root> <image> <prod.keys> [--manifest <tsv>] [--out <tsv>] [--bench <n>]\n  \
         romfs-direct synth <dir>"
    );
    std::process::exit(2)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn keys(path: &Path) -> R<hc_keys::Keys> {
    Ok(hc_keys::Keys::parse(&std::fs::read_to_string(path)?)?)
}

/// The mount's configuration: the default, or `DIRECT_BLOCK_KIB` / `DIRECT_WORKERS` /
/// `DIRECT_CACHE_BLOCKS` for measurements.
fn cfg() -> Config {
    let env = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<usize>().ok());
    let d = Config::default();
    Config {
        block: env("DIRECT_BLOCK_KIB").map(|k| k << 10).unwrap_or(d.block),
        workers: env("DIRECT_WORKERS").unwrap_or(d.workers),
        cache_blocks: env("DIRECT_CACHE_BLOCKS").unwrap_or(d.cache_blocks),
        readahead: env("DIRECT_READAHEAD").unwrap_or(d.readahead),
        ..d
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.first().map(String::as_str) {
        Some("write") => write(&args[1..]),
        Some("manifest") => manifest(&args[1..]),
        Some("check") => check(&args[1..]),
        Some("synth") => synth(&args[1..]),
        Some("synth-aoc") => synth_aoc(&args[1..]),
        Some("aoc-list") => aoc_list(&args[1..]),
        Some("write-aoc") => write_aoc(&args[1..]),
        Some("manifest-dm") => manifest_dm(&args[1..]),
        _ => usage(),
    };
    if let Err(e) = r {
        eprintln!("romfs-direct: {e}");
        std::process::exit(1);
    }
}

fn write(a: &[String]) -> R<()> {
    let mut pos = Vec::new();
    let mut update = None;
    let mut allow = false;
    let mut it = a.iter();
    while let Some(x) = it.next() {
        match x.as_str() {
            "--update" => update = Some(PathBuf::from(it.next().unwrap_or_else(|| usage()))),
            "--allow-solid-ncz" => allow = true,
            _ => pos.push(x.clone()),
        }
    }
    let [root, container, keys_path, image] = pos.as_slice() else {
        usage()
    };
    let keys = keys(Path::new(keys_path))?;
    let say = |l: &str| println!("{l}");
    let t = Instant::now();
    let r = romfs_nca::write_descriptor(
        Path::new(root),
        Path::new(container),
        update.as_deref(),
        &keys,
        Path::new(image),
        &DescriptorOptions {
            allow_solid_ncz: allow,
            say: Some(&say),
            title: None,
        },
    )?;
    println!(
        "descriptor written in {:.3} s: {} ({})\n  image   {} bytes apparent, {} bytes allocated\n  sidecar {} bytes\n  RomFS   {} bytes left in the container, {} files, {} directories",
        t.elapsed().as_secs_f64(),
        r.image.display(),
        r.identity,
        r.image_len,
        r.image_allocated,
        r.sidecar_len,
        r.identity.len,
        r.files,
        r.dirs
    );
    Ok(())
}

/// Every file of a Nintendo RomFS image (a full extraction's `RomFS.img`): path, size, SHA-256.
fn manifest(a: &[String]) -> R<()> {
    let [img] = a else { usage() };
    let f = std::fs::File::open(img)?;
    let mut head = vec![0u8; hc_vfs::romfs::HEADER_LEN];
    f.read_exact_at(&mut head, 0)?;
    let h = hc_vfs::romfs::Header::parse(&head)?;
    let (from, to) = h.tables();
    let mut window = vec![0u8; (to - from) as usize];
    f.read_exact_at(&mut window, from)?;
    let romfs = hc_vfs::romfs::RomFs::from_tables(&h, &window, from)?;
    let t = Instant::now();
    let mut total = 0u64;
    let mut buf = vec![0u8; 1 << 20];
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    for e in &romfs.entries {
        let mut s = Sha256::new();
        let mut done = 0u64;
        while done < e.size {
            let n = ((e.size - done) as usize).min(buf.len());
            f.read_exact_at(&mut buf[..n], e.offset + done)?;
            s.update(&buf[..n]);
            done += n as u64;
        }
        total += e.size;
        writeln!(out, "{}\t{}\t{}", e.path, e.size, hex(&s.finalize()))?;
    }
    out.flush()?;
    eprintln!(
        "manifest: {} files, {} bytes, {:.1} s ({:.0} MB/s) from {img}",
        romfs.entries.len(),
        total,
        t.elapsed().as_secs_f64(),
        total as f64 / 1e6 / t.elapsed().as_secs_f64()
    );
    Ok(())
}

fn check(a: &[String]) -> R<()> {
    let mut pos = Vec::new();
    let (mut want, mut out_path, mut bench) = (None, None, 0usize);
    let mut it = a.iter();
    while let Some(x) = it.next() {
        match x.as_str() {
            "--manifest" => want = Some(it.next().unwrap_or_else(|| usage()).clone()),
            "--out" => out_path = Some(it.next().unwrap_or_else(|| usage()).clone()),
            "--bench" => bench = it.next().unwrap_or_else(|| usage()).parse()?,
            _ => pos.push(x.clone()),
        }
    }
    let [root, image, keys_path] = pos.as_slice() else {
        usage()
    };
    let keys = Arc::new(keys(Path::new(keys_path))?);
    let image = Path::new(image);
    let sidecar = romfs_nca::sidecar_path(image);
    let t = Instant::now();
    let mount = Mount::open(Path::new(root), &sidecar, keys.clone(), cfg())?;
    let open_s = t.elapsed().as_secs_f64();
    let index = romfs_nca::image_index(image)?;
    let mut files: Vec<(String, u64, u64)> = index
        .into_iter()
        .filter(|e| !e.1)
        .map(|e| (e.0, e.2, e.3))
        .collect();
    // in image order: what a sequential pass costs; the manifest is printed sorted by path
    files.sort_by_key(|f| f.1);
    eprintln!(
        "check: mounted {} in {open_s:.3} s ({} workers): {}, {} files",
        sidecar.display(),
        mount.romfs().workers(),
        mount.romfs().identity(),
        files.len()
    );
    let t = Instant::now();
    let mut lines = BTreeMap::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut total = 0u64;
    for (path, a, size) in &files {
        let mut s = Sha256::new();
        let mut done = 0u64;
        while done < *size {
            let n = ((size - done) as usize).min(buf.len());
            let got = mount.read_image_at(a + done, &mut buf[..n])?;
            if got != n {
                return Err(format!("{path}: {got} bytes read at +{done}, {n} wanted").into());
            }
            s.update(&buf[..n]);
            done += n as u64;
        }
        total += size;
        lines.insert(
            path.clone(),
            format!("{path}\t{size}\t{}", hex(&s.finalize())),
        );
    }
    let seq = t.elapsed().as_secs_f64();
    let st = mount.romfs().stats();
    eprintln!(
        "check: every file read through the mount: {} bytes in {seq:.1} s = {:.0} MB/s sequential (1 MiB reads; {} blocks decoded, {} hits, {} misses, {} read ahead)",
        total,
        total as f64 / 1e6 / seq,
        st.decoded_blocks,
        st.hits,
        st.misses,
        st.readahead_blocks
    );
    let text: String = lines.values().map(|l| format!("{l}\n")).collect();
    match &out_path {
        Some(p) => std::fs::write(p, &text)?,
        None => print!("{text}"),
    }
    if let Some(w) = &want {
        let want_text = std::fs::read_to_string(w)?;
        let wl: Vec<&str> = want_text.lines().collect();
        let gl: Vec<&str> = text.lines().collect();
        if wl.len() != gl.len() {
            return Err(
                format!("{} files in {w}, {} through the mount", wl.len(), gl.len()).into(),
            );
        }
        for (x, y) in wl.iter().zip(&gl) {
            if x != y {
                return Err(format!("differs:\n  extraction {x}\n  direct     {y}").into());
            }
        }
        eprintln!("check: {} files, SHA-256 identical to {w}", gl.len());
    }
    if bench > 0 {
        drop(mount);
        random_bench(Path::new(root), &sidecar, keys, &files, bench)?;
    }
    Ok(())
}

/// Random 64 KiB reads inside file data, on a cold mount: one thread, then four.
fn random_bench(
    root: &Path,
    sidecar: &Path,
    keys: Arc<hc_keys::Keys>,
    files: &[(String, u64, u64)],
    n: usize,
) -> R<()> {
    let big: Vec<&(String, u64, u64)> = files.iter().filter(|f| f.2 >= 64 << 10).collect();
    if big.is_empty() {
        return Ok(());
    }
    let weights: u64 = big.iter().map(|f| f.2 - (64 << 10) + 1).sum();
    let offsets: Vec<u64> = {
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let mut r = x % weights;
                for f in &big {
                    let span = f.2 - (64 << 10) + 1;
                    if r < span {
                        return f.1 + r;
                    }
                    r -= span;
                }
                big[0].1
            })
            .collect()
    };
    for threads in [1usize, 4] {
        let mount = Mount::open(root, sidecar, keys.clone(), cfg())?;
        let t = Instant::now();
        let lat = std::sync::Mutex::new(Vec::with_capacity(n));
        std::thread::scope(|s| {
            for k in 0..threads {
                let (mount, offsets, lat) = (&mount, &offsets, &lat);
                s.spawn(move || {
                    let mut buf = vec![0u8; 64 << 10];
                    for off in offsets.iter().skip(k).step_by(threads) {
                        let t0 = Instant::now();
                        mount.read_image_at(*off, &mut buf).expect("random read");
                        lat.lock().unwrap().push(t0.elapsed().as_secs_f64() * 1e3);
                    }
                });
            }
        });
        let el = t.elapsed().as_secs_f64();
        let mut l = lat.into_inner().unwrap();
        l.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let st = mount.romfs().stats();
        eprintln!(
            "bench: {n} random 64 KiB reads, {threads} thread(s), cold cache: {el:.2} s = {:.1} MB/s, {:.0} reads/s, latency p50 {:.2} ms p99 {:.2} ms ({} blocks decoded)",
            (n as f64 * 65536.0) / 1e6 / el,
            n as f64 / el,
            l[l.len() / 2],
            l[l.len() * 99 / 100],
            st.decoded_blocks
        );
    }
    Ok(())
}

/// A synthetic container for the C test: plain-CTR `.nsp` with nested and empty directories.
fn synth(a: &[String]) -> R<()> {
    let [dir] = a else { usage() };
    let dir = Path::new(dir);
    use hc_vfs::testgen as g;
    std::fs::create_dir_all(dir.join("Documents/games"))?;
    let (files, empty) = g::sample_files();
    let image = g::romfs(&files, &empty);
    std::fs::write(
        dir.join("Documents/games/synth.nsp"),
        g::pfs0(&[
            (
                "prog.nca",
                g::compressed_program_nca(g::exefs(b"MAIN"), &image, 0x4000),
            ),
            ("ctrl.nca", g::control_nca(b"NACP")),
        ]),
    )?;
    std::fs::write(dir.join("prod.keys"), g::keys_text())?;
    std::fs::write(dir.join("RomFS.full.img"), &image)?;
    println!(
        "synth: {} (LZ4 RomFS, {} files), prod.keys, RomFS.full.img",
        dir.join("Documents/games/synth.nsp").display(),
        files.len()
    );
    Ok(())
}

fn title(s: &str) -> R<u64> {
    Ok(u64::from_str_radix(s.trim_start_matches("0x"), 16)?)
}

/// The add-on contents (DLC) a container holds.
fn aoc_list(a: &[String]) -> R<()> {
    use hc_vfs::extract::{self, Opened, Options};
    let mut pos = Vec::new();
    let (mut verify, mut app, mut log) = (false, None, false);
    let mut it = a.iter();
    while let Some(x) = it.next() {
        match x.as_str() {
            "--verify" => verify = true,
            "--log" => log = true,
            "--app" => app = Some(title(it.next().unwrap_or_else(|| usage()))?),
            _ => pos.push(x.clone()),
        }
    }
    let [container, keys_path] = pos.as_slice() else {
        usage()
    };
    let keys = keys(Path::new(keys_path))?;
    let say = |l: &str| eprintln!("{l}");
    let quiet = if log {
        Options::with_say(&say)
    } else {
        Options::default()
    };
    let t = Instant::now();
    let c = Opened::open(Path::new(container), &keys, &quiet)
        .map_err(|e| format!("{container}: {e}"))?;
    let list = extract::add_on_content(&c, &keys, &quiet).map_err(|e| e.to_string())?;
    println!(
        "{} ({}): {} add-on contents, listed in {:.2} s",
        container,
        c.kind(),
        list.len(),
        t.elapsed().as_secs_f64()
    );
    for d in &list {
        if app.is_some_and(|x| x != d.application) {
            continue;
        }
        println!(
            "{:016X}  app {:016X}{}  v{}  nca {} ({} bytes{})  ticket {}  romfs {}",
            d.title_id,
            d.application,
            if d.application_from_meta {
                ""
            } else {
                " (guessed)"
            },
            d.version
                .map(|v| format!("{}.{}.{}", v >> 16, (v >> 8) & 0xFF, v & 0xFF))
                .unwrap_or_else(|| "-".into()),
            d.nca,
            d.nca_bytes,
            if d.rights_id { ", rights id" } else { "" },
            match (d.rights_id, d.ticket) {
                (false, _) => "not needed",
                (true, true) => "found",
                (true, false) => "MISSING",
            },
            match (&d.romfs, &d.romfs_error) {
                (Some(n), _) => format!("{n} bytes{}", if d.compressed { " (LZ4)" } else { "" }),
                (_, Some(e)) => format!("UNREADABLE: {e}"),
                _ => "-".into(),
            }
        );
        if verify {
            let t = Instant::now();
            match extract::verify_aoc_ivfc(&c, &keys, &quiet, d.title_id) {
                Ok(r) => println!(
                    "          IVFC: {} levels, {} blocks, {} data bytes, master {} == fs-header ({:.1} s)",
                    r.levels,
                    r.blocks,
                    r.data_len,
                    hex(&r.master),
                    t.elapsed().as_secs_f64()
                ),
                Err(e) => println!("          IVFC: FAILED: {e}"),
            }
        }
    }
    Ok(())
}

/// One DLC's descriptor (DirectArchive) or full image.
fn write_aoc(a: &[String]) -> R<()> {
    let mut pos = Vec::new();
    let mut full = false;
    for x in a {
        match x.as_str() {
            "--full" => full = true,
            _ => pos.push(x.clone()),
        }
    }
    let [root, container, tid, keys_path, image] = pos.as_slice() else {
        usage()
    };
    let tid = title(tid)?;
    let keys = keys(Path::new(keys_path))?;
    let say = |l: &str| println!("{l}");
    let t = Instant::now();
    if full {
        let r = romfs_nca::write_aoc_image(
            &Path::new(root).join(container),
            tid,
            Arc::new(keys),
            Path::new(image),
            &romfs_nca::ImageOptions {
                say: Some(&say),
                ..Default::default()
            },
        )?;
        println!(
            "full image written in {:.1} s: {} ({}), {} bytes, {} files",
            t.elapsed().as_secs_f64(),
            r.image.display(),
            r.identity,
            r.image_len,
            r.files
        );
    } else {
        let r = romfs_nca::write_aoc_descriptor(
            Path::new(root),
            Path::new(container),
            tid,
            &keys,
            Path::new(image),
            &DescriptorOptions {
                allow_solid_ncz: false,
                say: Some(&say),
                title: None,
            },
        )?;
        println!(
            "descriptor written in {:.3} s: {} ({})\n  image   {} bytes apparent, {} bytes allocated\n  sidecar {} bytes\n  RomFS   {} bytes left in the container, {} files, {} directories",
            t.elapsed().as_secs_f64(),
            r.image.display(),
            r.identity,
            r.image_len,
            r.image_allocated,
            r.sidecar_len,
            r.identity.len,
            r.files,
            r.dirs
        );
    }
    Ok(())
}

/// Every file of a DMROMFS1 image (full, written by `write-aoc --full`): path, size, SHA-256, the line format `check` prints.
fn manifest_dm(a: &[String]) -> R<()> {
    let [img] = a else { usage() };
    let index = romfs_nca::image_index(Path::new(img))?;
    let f = std::fs::File::open(img)?;
    let mut lines = BTreeMap::new();
    let mut buf = vec![0u8; 1 << 20];
    for (path, dir, at, size) in index {
        if dir {
            continue;
        }
        let mut s = Sha256::new();
        let mut done = 0u64;
        while done < size {
            let n = ((size - done) as usize).min(buf.len());
            f.read_exact_at(&mut buf[..n], at + done)?;
            s.update(&buf[..n]);
            done += n as u64;
        }
        lines.insert(
            path.clone(),
            format!("{path}\t{size}\t{}", hex(&s.finalize())),
        );
    }
    for l in lines.values() {
        println!("{l}");
    }
    Ok(())
}

/// A synthetic SuperXCI for the host-level DLC test (`scripts/test-aoc-direct.sh`): the programme, and three add-on contents of its application (indices 1, 2 and 10: one
/// PublicData with no rights id like MK8D's, two Data NCAs each with its own ticket and its own title key), the AddOnContent metas, in one `secure` partition.
/// Writes `<dir>/Documents/games/super.xci`, `<dir>/prod.keys` (test keys), `<dir>/specs` (`<DLC title id>:<index>,...` for the script).
fn synth_aoc(a: &[String]) -> R<()> {
    use hc_vfs::testgen as g;
    let [dir] = a else { usage() };
    let dir = Path::new(dir);
    std::fs::create_dir_all(dir.join("Documents/games"))?;
    let keys_text = g::keys_text_with_titlekek();
    let keys = hc_keys::Keys::parse(&keys_text)?;
    let app = g::TITLE;
    let (files, empty) = g::sample_files();
    let mut parts: Vec<(String, Vec<u8>)> = vec![(
        "prog.nca".into(),
        g::program_nca(g::exefs(b"MAIN"), &g::romfs(&files, &empty)),
    )];
    let mut specs = Vec::new();
    for (k, (index, tag)) in [(1u64, "first"), (2, "second"), (10, "tenth")]
        .into_iter()
        .enumerate()
    {
        let title = app + 0x1000 + index;
        let dlc_files = vec![
            ("contents.dat", g::pattern(40 + index, 1000 * (k + 1) + 17)),
            ("version.txt", format!("{tag}\n").into_bytes()),
            ("data/extra.bin", g::pattern(90 + index, 30_000)),
        ];
        let name = format!("{:016x}{:016x}", title, 0xAD00 + index);
        let meta_name = format!("{:016x}{:016x}", title, 0xAE00 + index);
        let nca = if k == 0 {
            g::data_nca(5, title, &dlc_files)
        } else {
            let mut rid = [0u8; 16];
            rid[..8].copy_from_slice(&title.to_be_bytes());
            rid[15] = 1;
            let key = [0x21 + index as u8; 16];
            parts.push((format!("{}.tik", hex(&rid)), g::ticket(&keys, &key)));
            g::data_nca_ticketed(4, title, rid, &key, &dlc_files)
        };
        parts.push((format!("{name}.nca"), nca));
        parts.push((
            format!("{meta_name}.cnmt.nca"),
            g::meta_nca(
                0x82,
                title,
                0x10000 * (k as u32 + 1),
                Some(app),
                &[g::content_id_of(&name)],
            ),
        ));
        specs.push(format!("{title:016X}:{index}"));
    }
    let refs: Vec<(&str, Vec<u8>)> = parts.iter().map(|(n, b)| (n.as_str(), b.clone())).collect();
    std::fs::write(dir.join("Documents/games/super.xci"), g::xci(&refs))?;
    std::fs::write(dir.join("prod.keys"), keys_text)?;
    std::fs::write(dir.join("specs"), specs.join(","))?;
    println!(
        "synth-aoc: {} (programme + 3 add-on contents: {}), prod.keys, specs",
        dir.join("Documents/games/super.xci").display(),
        specs.join(",")
    );
    Ok(())
}
