//! The pipeline prewarm seed list beside a shader map, as the host finds and reads it (nvn_mtl.m `pso_manifest_seed_path` / `pso_manifest_read`):
//! `pso_manifest.tsv.gz` when the folder has one, else `pso_manifest.tsv`; a file that starts with the gzip magic (`1f 8b`) is inflated (multi-member streams
//! too), anything else is plain text. Every reader of the seed goes through here, never through the plain name alone.
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

pub const SEED_TSV: &str = "pso_manifest.tsv";
pub const SEED_GZ: &str = "pso_manifest.tsv.gz";

/// What an inflated list may grow to (Ocarina of Time's 25,163-line list is about 25 MB unpacked): a damaged or hostile file costs a bounded read, never the phone's memory.
pub const MAX_INFLATED_BYTES: u64 = 256 << 20;

/// The seed list the host reads in `dir`: the `.gz` when it is a file there, else the plain `.tsv` (which may not exist).
pub fn seed_in(dir: &Path) -> PathBuf {
    let gz = dir.join(SEED_GZ);
    if fs::metadata(&gz).map(|m| m.is_file()).unwrap_or(false) {
        gz
    } else {
        dir.join(SEED_TSV)
    }
}

/// The folder holds a seed list in either form.
pub fn has_seed(dir: &Path) -> bool {
    [SEED_GZ, SEED_TSV].iter().any(|n| {
        fs::metadata(dir.join(n))
            .map(|m| m.is_file())
            .unwrap_or(false)
    })
}

fn is_gzip(head: &[u8]) -> bool {
    head.len() >= 2 && head[0] == 0x1f && head[1] == 0x8b
}

/// A list's bytes as a stream: inflated when the file is gzip, as they are otherwise, at most [`MAX_INFLATED_BYTES`] either way.
pub fn open_list(path: &Path) -> io::Result<Box<dyn Read>> {
    let mut f = fs::File::open(path)?;
    let mut head = [0u8; 2];
    let mut got = 0;
    while got < 2 {
        match f.read(&mut head[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    let raw = io::Cursor::new(head[..got].to_vec()).chain(f);
    Ok(if is_gzip(&head[..got]) {
        Box::new(flate2::read::MultiGzDecoder::new(raw).take(MAX_INFLATED_BYTES))
    } else {
        Box::new(raw.take(MAX_INFLATED_BYTES))
    })
}

/// How many different shaders a list names: the keys (`<16 hex>_<suffix>`) of its `S` and `C` rows, and the vertex and pixel ones of its `R` rows, whose hex is the engine's `pso_skey` and begins
/// with those two names, 24 bytes each. What a player's or the Mac's sessions really drew with, so a floor of what the game has. 0 for a list that cannot be read.
pub fn shaders_named(path: &Path) -> usize {
    fn key(b: &[u8]) -> Option<u64> {
        u64::from_str_radix(std::str::from_utf8(b.get(..16)?).ok()?, 16).ok()
    }
    let mut keys = std::collections::HashSet::new();
    for line in read_list(path).unwrap_or_default().split(|b| *b == b'\n') {
        let mut f = line.split(|b| *b == b'\t');
        match (f.next(), f.next()) {
            (Some(b"S" | b"C"), Some(k)) => keys.extend(key(k)),
            (Some(b"R"), Some(hex)) => {
                for at in [0, 48] {
                    let name: Option<Vec<u8>> = hex.get(at..at + 32).and_then(|h| {
                        h.chunks(2)
                            .map(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok())
                            .collect()
                    });
                    keys.extend(name.as_deref().and_then(key));
                }
            }
            _ => {}
        }
    }
    keys.len()
}

/// Whether a build that found `found` shaders misses most of a game whose list names `known` ones: fewer than half of those (Alan Wake Remastered with 0.2.6:
/// 23 found, 444 known, a black screen). Not the share of the known ones that is there: another version of a game renames its shaders and has them all.
pub fn too_few(found: usize, known: usize) -> bool {
    found > 0 && known >= 50 && found * 2 < known
}

/// A whole list's bytes (inflated when gzip). `None` for a file that is absent or cannot be read, and for a damaged gzip stream (truncated, trailing bytes that are not a
/// gzip member): the host rejects those too (`pso_manifest_read` returns nil), so the list counts as absent rather than half read.
pub fn read_list(path: &Path) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    open_list(path).ok()?.read_to_end(&mut out).ok()?;
    Some(out)
}

/// What a list holds, counted the way the host counts it (nvn_mtl.m `warm_parse`): `data` lines (a line is what ends in `\n` or the file's last piece; it counts unless it
/// is empty or starts with `#`), and of those the `g` mesh rows (`G<TAB>...`, stage 3's input, which `shaderpack::refresh_pack_tables` keeps from the pack's own copy).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rows {
    pub data: u64,
    pub g: u64,
}

impl Rows {
    /// The rows a start compiles something from: a list of `G` rows alone (what a build leaves in the pack when the game's list was not downloaded yet) has none.
    pub fn for_the_start(&self) -> u64 {
        self.data.saturating_sub(self.g)
    }
}

/// [`count_rows`] of a list's inflated text.
pub fn rows_of(text: &[u8]) -> Rows {
    let mut r = Rows::default();
    for l in text
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty() && l[0] != b'#')
    {
        r.data += 1;
        r.g += u64::from(l.starts_with(b"G\t"));
    }
    r
}

/// [`Rows`] of a list, streamed through a fixed 32 KiB buffer and compared byte by byte (nothing grows with the file, any bytes; a gzip list is counted inflated).
/// `Err` for a list that cannot be opened or read (a damaged gzip stream included).
pub fn count_rows(path: &Path) -> io::Result<Rows> {
    let mut f = open_list(path)?;
    let mut buf = [0u8; 32 * 1024];
    let mut r = Rows::default();
    // 0: the next byte starts a line; 1: the next byte is a line's second; 2: further in
    let mut pos = 0u8;
    let mut first_is_g = false;
    loop {
        let n = match f.read(&mut buf) {
            Ok(0) => return Ok(r),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        for &b in &buf[..n] {
            if b == b'\n' {
                pos = 0;
                continue;
            }
            match pos {
                0 => {
                    pos = 1;
                    if b != b'#' {
                        r.data = r.data.saturating_add(1);
                    }
                    first_is_g = b == b'G';
                }
                1 => {
                    pos = 2;
                    if first_is_g && b == b'\t' {
                        r.g = r.g.saturating_add(1);
                    }
                }
                _ => {}
            }
        }
    }
}

/// [`read_list`] as text (lossy UTF-8), empty when there is no readable list: what the callers that parsed the plain file with `read_text` read.
pub fn read_list_text(path: &Path) -> String {
    read_list(path)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_names_each_shader_once_and_a_build_far_below_is_said_so() {
        let d = ibuilder_testkit::temp_dir().join(format!("ibnx-named-{}.tsv", std::process::id()));
        let hex = |k: &str| {
            let mut b = k.as_bytes().to_vec();
            b.resize(24, 0);
            b.iter().map(|x| format!("{x:02x}")).collect::<String>()
        };
        let (a, b, c) = (
            "fdcb4f248fca34aa_b",
            "366939e8f64746c5_b",
            "00888da4cb103b07_b",
        );
        let text = format!(
            "# x\nS\t{a}\t0\nC\t{c}\nR\t{}{}{}\nR\t{}{}00\nG\t{b}\tzz\nR\tzz\nR\nnonsense\n",
            hex(a),
            hex(b),
            "00".repeat(40),
            hex(b),
            "00".repeat(24), // no pixel shader
        );
        fs::write(&d, text).unwrap();
        assert_eq!(shaders_named(&d), 3);
        let _ = fs::remove_file(&d);
        assert_eq!(shaders_named(Path::new("/nonexistent")), 0);
        assert!(too_few(23, 444), "Alan Wake Remastered built by 0.2.6");
        assert!(!too_few(2273, 444) && !too_few(222, 444));
        assert!(!too_few(16, 49), "a list too short to say anything");
        assert!(
            !too_few(0, 444),
            "no shader at all has a warning of its own"
        );
    }
    use std::io::Write;

    fn gz(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    #[test]
    fn the_gz_wins_and_is_inflated_like_the_host_reads_it() {
        let d = crate::testutil::TempDir::new("seedlist");
        let dir = d.path();
        assert_eq!(seed_in(dir), dir.join(SEED_TSV));
        assert!(!has_seed(dir));
        fs::write(dir.join(SEED_TSV), "S\told_b\t0\n").unwrap();
        assert_eq!(seed_in(dir), dir.join(SEED_TSV));
        assert!(has_seed(dir));
        // two members, as the engine's multi-part lists are
        let mut two = gz(b"S\ta_b\t0\n");
        two.extend(gz(b"C\tb_b\n"));
        fs::write(dir.join(SEED_GZ), &two).unwrap();
        assert_eq!(seed_in(dir), dir.join(SEED_GZ));
        assert_eq!(read_list_text(&seed_in(dir)), "S\ta_b\t0\nC\tb_b\n");
        // plain text under either name is read as it is
        assert_eq!(read_list_text(&dir.join(SEED_TSV)), "S\told_b\t0\n");
    }

    #[test]
    fn a_damaged_gz_is_no_list() {
        let d = crate::testutil::TempDir::new("seedlist-bad");
        let dir = d.path();
        let good = gz(b"S\ta_b\t0\n");
        fs::write(dir.join("trunc.gz"), &good[..good.len() - 6]).unwrap();
        assert!(read_list(&dir.join("trunc.gz")).is_none());
        let mut junk = good.clone();
        junk.extend_from_slice(b"not gzip");
        fs::write(dir.join("junk.gz"), &junk).unwrap();
        assert!(read_list(&dir.join("junk.gz")).is_none());
        assert!(read_list(&dir.join("absent.gz")).is_none());
        fs::write(dir.join("empty"), b"").unwrap();
        assert_eq!(read_list(&dir.join("empty")).unwrap(), b"");
    }
}
