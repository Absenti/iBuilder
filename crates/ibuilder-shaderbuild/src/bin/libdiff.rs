//! `libdiff --manifest <img> <out.tsv> [--ignore-first-line NAME]...`: writes one line per file of the image (`name`, `size`, `sha256`; for a name given with `--ignore-first-line` the digest is of
//! what follows its first line, whose time stamp differs between two builds of the same library) and prints the sha256 of that listing: two images with the same listing hash hold the
//! same files byte for byte (but for those time stamps), without the two images having to be on the drive at once (they are 11 GB each).
//!
//! `libdiff <a.img> <b.img> [--ignore-first-line NAME]...`: compares two shader library images file by file (names, sizes, bytes). For the tables (`c1_full.tsv`, `cb_extent.tsv`) whose
//! first line carries a time stamp, `--ignore-first-line <name>` compares everything after it and the line up to the stamp. Exit 0 identical, 1 different.
use ibuilder_shader::romfs::Image;

/// A file of the image, out of its record when it is stored compressed
fn file_of<'a>(img: &Image<'a>, f: &ibuilder_shader::romfs::FileRef) -> std::borrow::Cow<'a, [u8]> {
    ibuilder_libpack::stored(&f.name, img.bytes(f), false)
        .unwrap_or_else(|e| panic!("{}: {e}", f.name))
}

fn manifest(args: &[String]) {
    use sha2::{Digest, Sha256};
    use std::io::Write;
    if args.len() < 3 {
        eprintln!("usage: libdiff --manifest <img> <out.tsv> [--ignore-first-line NAME]...");
        std::process::exit(2);
    }
    let ign: Vec<&str> = args
        .windows(2)
        .filter(|w| w[0] == "--ignore-first-line")
        .map(|w| w[1].as_str())
        .collect();
    let f = std::fs::File::open(&args[1]).unwrap_or_else(|e| panic!("{}: {e}", args[1]));
    // SAFETY: read-only map of a finished image that nothing writes meanwhile
    let m = unsafe { memmap2::Mmap::map(&f) }.unwrap();
    let img = Image::open(&m[..]).unwrap();
    let mut names: Vec<&ibuilder_shader::romfs::FileRef> = img.files.iter().collect();
    names.sort_by(|a, b| a.name.cmp(&b.name));
    let mut out = std::io::BufWriter::new(std::fs::File::create(&args[2]).unwrap());
    let mut all = Sha256::new();
    for fl in names {
        let plain = file_of(&img, fl);
        let mut b = &plain[..];
        if ign.contains(&fl.name.as_str()) {
            let nl = b
                .iter()
                .position(|c| *c == b'\n')
                .map_or(b.len(), |i| i + 1);
            b = &b[nl..];
        }
        let line = format!(
            "{}\t{}\t{}\n",
            fl.name,
            b.len(),
            ibuilder_shaderbuild::key::hex_of(&Sha256::digest(b))
        );
        out.write_all(line.as_bytes()).unwrap();
        all.update(line.as_bytes());
    }
    out.flush().unwrap();
    println!(
        "{} files, listing sha256 {}",
        img.files.len(),
        ibuilder_shaderbuild::key::hex_of(&all.finalize())
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--manifest") {
        manifest(&args);
        return;
    }
    if args.len() < 2 {
        eprintln!("usage: libdiff <a.img> <b.img> [--ignore-first-line NAME]...");
        std::process::exit(2);
    }
    let ign: Vec<&str> = args
        .windows(2)
        .filter(|w| w[0] == "--ignore-first-line")
        .map(|w| w[1].as_str())
        .collect();
    let map = |p: &str| {
        let f = std::fs::File::open(p).unwrap_or_else(|e| panic!("{p}: {e}"));
        // SAFETY: read-only map of a finished image that nothing writes meanwhile
        unsafe { memmap2::Mmap::map(&f) }.unwrap()
    };
    let (ma, mb) = (map(&args[0]), map(&args[1]));
    let (a, b) = (Image::open(&ma[..]).unwrap(), Image::open(&mb[..]).unwrap());
    let (mut same, mut diff, mut only_a, mut only_b, mut lenient) =
        (0usize, 0usize, 0usize, 0usize, 0usize);
    let mut shown = 0;
    for fa in &a.files {
        match b.find(&fa.name) {
            None => {
                only_a += 1;
                if shown < 10 {
                    eprintln!("only in A: {}", fa.name);
                    shown += 1;
                }
            }
            Some(fb) => {
                let (x, y) = (file_of(&a, fa), file_of(&b, fb));
                if x == y {
                    same += 1;
                } else if ign.contains(&fa.name.as_str()) {
                    // equal after the first line, and the first lines equal but for the time stamp
                    let (xl, yl) = (
                        x.iter().position(|c| *c == b'\n'),
                        y.iter().position(|c| *c == b'\n'),
                    );
                    match (xl, yl) {
                        (Some(i), Some(j))
                            if x[i..] == y[j..]
                                && x[..i].rsplitn(2, |c| *c == b' ').nth(1)
                                    == y[..j].rsplitn(2, |c| *c == b' ').nth(1) =>
                        {
                            lenient += 1
                        }
                        _ => {
                            diff += 1;
                            eprintln!("differs: {}", fa.name);
                        }
                    }
                } else {
                    diff += 1;
                    if shown < 10 {
                        eprintln!("differs: {} ({} vs {} bytes)", fa.name, x.len(), y.len());
                        shown += 1;
                    }
                }
            }
        }
    }
    for fb in &b.files {
        if a.find(&fb.name).is_none() {
            only_b += 1;
            if shown < 10 {
                eprintln!("only in B: {}", fb.name);
                shown += 1;
            }
        }
    }
    println!(
        "files A {} B {}: identical {same}, identical but for the time stamp line {lenient}, different {diff}, only in A {only_a}, only in B {only_b}",
        a.files.len(),
        b.files.len()
    );
    std::process::exit(if diff + only_a + only_b == 0 { 0 } else { 1 });
}
