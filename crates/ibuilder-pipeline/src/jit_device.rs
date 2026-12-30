//! The iPhone's own nn::jit image, made from what one run of the game there captured. No Mac, no second run.
//!
//! On the device the engine runs the game's JIT plugin itself and interprets what it writes (`a64_interp.h`), unless an image holds the same code: the CPU then
//! runs the image's signed copy. The outputs are the plugin's own, so an image needs nothing but the code, and one capture of it (unlike [`super::build`]).
//!
//! A capture folder of the device (`jit/capture/play-…/`) holds DMJ5 files without outputs, and `base`: which image that run had (offsets of the code memory
//! below its size are the image's) and the modules it was made with. [`merge`] adds what an image lacks after what is there: an image only ever grows, and
//! names every image it grew from (`jit.tsv`, `image` rows), so a folder made with any of those still fits. The folder is removed once its code is in the
//! image.
//!
//! The engine decides whether to capture: only when the interpreter takes a noticeable part of a core (`DM_JIT_IMAGE_LOAD`).

use super::*;
use crate::util::write_atomic;

/// The device's capture folders: `play-new` (a run without an image) and `play-<image>` ([`folder_name`]).
pub const PREFIX: &str = "play-";
/// What the engine writes first into a capture folder of the device; a folder without it is a Mac run's.
pub const BASE: &str = "base";
/// The part of the code memory an image's layout reserves, at least: address space beside the game's own block, of which LiveContainer has little. The game asks for more (Super Mario 64:
/// 384 MB, of which it fills 14), and what the image lacks goes after the image.
pub const SPAN: u64 = 64 << 20;
/// No image comes near this: it is a section of the app. What a capture or `jit.tsv` states past it is damage, refused before it is summed or allocated.
const MOST: u64 = 2 << 30;

/// A request's row in `jit.tsv`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    off: u64,
    size: u64,
    /// the row as it is written
    text: String,
}

/// An image, without its outputs (`jit.out`, which stays as it is: only an image made on a Mac has any).
#[derive(Clone, Debug)]
pub struct Image {
    rx: u64,
    ro: u64,
    span: u64,
    mods: Vec<(String, (u64, u64, u64))>,
    img: Vec<u8>,
    rows: Vec<Row>,
    /// the images this one grew from, itself last: size and name
    pub grew: Vec<(u64, String)>,
    /// the profile's rows (`keydata`, `outcode`), as text
    words: Vec<String>,
}

fn hex(s: &str) -> Option<u64> {
    u64::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok()
}

fn sha_hex(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl Image {
    /// The image in `dir`; `None` when there is none, or one [`image_problem`] refuses.
    pub fn read(dir: &Path) -> Option<Image> {
        if image_problem(dir).is_some() {
            return None;
        }
        let text = read_text(&dir.join("jit.tsv")).ok()?;
        let (rx, ro, size) = tsv_layout(&text)?;
        let mut img = fs::read(dir.join("jit.img")).ok()?;
        img.resize(usize::try_from(size).ok()?, 0);
        let mut m = Image {
            rx,
            ro,
            span: rx,
            mods: Vec::new(),
            img,
            rows: Vec::new(),
            grew: Vec::new(),
            words: Vec::new(),
        };
        for l in text.lines() {
            let c: Vec<&str> = l.split('\t').collect();
            match c[..] {
                ["span", v] => m.span = hex(v)?,
                ["image", v, id] => m.grew.push((hex(v)?, id.to_string())),
                ["mod", n, o, s, p] => m.mods.push((n.to_string(), (hex(o)?, hex(s)?, hex(p)?))),
                ["keydata" | "outcode", ..] => m.words.push(l.to_string()),
                ["req", _, _, o, s, ..] => m.rows.push(Row {
                    off: hex(o)?,
                    size: hex(s)?,
                    text: l.to_string(),
                }),
                _ => {}
            }
        }
        if m.grew.is_empty() {
            // the script's, or an older build's: named as the engine names it, by its bytes
            m.grew.push((size, sha_hex(&m.img)));
        }
        Some(m)
    }

    fn text(&self) -> String {
        let mut t = format!(
            "# nn::jit image\nlayout\t{:#x}\t{:#x}\t{:#x}\nspan\t{:#x}\n",
            self.rx,
            self.ro,
            self.img.len(),
            self.span
        );
        for (size, id) in &self.grew {
            t.push_str(&format!("image\t{size:#x}\t{id}\n"));
        }
        for w in &self.words {
            t.push_str(w);
            t.push('\n');
        }
        for (name, (off, size, pre)) in &self.mods {
            t.push_str(&format!("mod\t{name}\t{off:#x}\t{size:#x}\t{pre:#x}\n"));
        }
        for r in &self.rows {
            t.push_str(&r.text);
            t.push('\n');
        }
        t
    }

    /// `jit.img` and `jit.tsv` (last: it says how much of the other is the image, which only grows, so a write cut short leaves the image that was there). `jit.out` is made when missing.
    pub fn write(&self, dir: &Path) -> Result<(), String> {
        let err = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
        fs::create_dir_all(dir).map_err(|e| err(dir, e))?;
        let out = dir.join("jit.out");
        if !is_file(&out) {
            write_atomic(&out, b"").map_err(|e| err(&out, e))?;
        }
        for (n, data) in [
            ("jit.img", &self.img[..]),
            ("jit.tsv", self.text().as_bytes()),
        ] {
            let p = dir.join(n);
            write_atomic(&p, data).map_err(|e| err(&p, e))?;
        }
        Ok(())
    }

    fn free(&self, off: u64, n: u64) -> bool {
        self.rows.iter().all(|r| {
            off.checked_add(n).is_some_and(|end| end <= r.off)
                || r.off.checked_add(r.size).is_some_and(|end| end <= off)
        })
    }
}

/// The capture folder of a run with the image whose `jit.tsv` is `tsv` (`None`: without one).
pub fn folder_name(tsv: Option<&str>) -> String {
    match tsv {
        Some(t) => format!("{PREFIX}{}", &sha_hex(t.as_bytes())[..12]),
        None => format!("{PREFIX}new"),
    }
}

/// `base` of a capture folder: the size and name of the image that run had (size 0: none).
fn base_of(dir: &Path) -> Option<(u64, String)> {
    let t = read_text(&dir.join(BASE)).ok()?;
    let mut c = t.lines().next()?.split('\t');
    (c.next()? == "base").then_some(())?;
    Some((hex(c.next()?)?, c.next()?.to_string()))
}

/// Is this capture folder the device's?
pub fn is_device_run(dir: &Path) -> bool {
    is_file(&dir.join(BASE))
}

/// The code of `c` as an image holds it at `to`: what [`super::build`] makes of it. `place`: where the image has a code memory offset of that run, outside this piece.
fn canonical(
    c: &Capture,
    to: u64,
    mods: &[(String, (u64, u64, u64))],
    place: &dyn Fn(u64) -> Option<u64>,
) -> Result<Vec<u8>, String> {
    let (at, len) = (c.o0.0, c.code.len() as u64);
    let rx = |off: u64| -> Result<i128, String> {
        if (at..at + len).contains(&off) {
            return Ok(i128::from(off - at) + i128::from(to));
        }
        place(off)
            .map(i128::from)
            .ok_or_else(|| format!("code offset {off:#x} lies in no captured piece"))
    };
    let mut w = words(&c.code);
    let mut done = HashSet::new();
    for (p, rd, v) in seqs(&c.code) {
        done.extend(p / 4..p / 4 + 4);
        let Some((name, off)) = region_of(&c.regs, v) else {
            continue;
        };
        let t = if name == "jit_rx" {
            rx(u64::try_from(off).map_err(|_| "a negative code offset".to_string())?)?
        } else if let Some((_, (o, _, _))) = mods.iter().find(|(n, _)| n == name) {
            i128::from(*o) + off
        } else {
            return Err(format!(
                "an address into {name}, which the image's layout does not hold"
            ));
        };
        w[p / 4..p / 4 + 4].copy_from_slice(&adrp_add(rd, i128::from(to) + p as i128, t)?);
    }
    for (i, slot) in w.iter_mut().enumerate() {
        if done.contains(&i) {
            continue;
        }
        let here = i128::from(at) + 4 * i as i128;
        match branch_target(*slot, here) {
            None => {}
            Some((Branch::Lit, _)) => {
                return Err(format!(
                    "a literal / adr form at +{:#x}, which an image does not move",
                    4 * i
                ));
            }
            Some((_, t)) if i128::from(at) <= t && t < i128::from(at + len) => {}
            Some((kind, t)) => {
                let t = rx(u64::try_from(t).map_err(|_| "a branch out of the code memory")?)?;
                *slot = set_branch(*slot, kind, t - (i128::from(to) + 4 * i as i128))?;
            }
        }
    }
    Ok(pack(&w))
}

/// A capture whose numbers cannot be real ones: its code offset and length do not add up, or a module of it is larger than any.
fn damaged(c: &Capture) -> bool {
    c.o0.0.checked_add(c.o0.1).is_none()
        || c.regs
            .iter()
            .any(|(n, r)| !n.starts_with("jit_") && (r.size > MOST || r.pre > MOST))
}

/// What a merge did.
#[derive(Debug)]
pub struct Merged {
    pub image: Image,
    /// pieces added, and pieces the image held already
    pub added: usize,
    pub known: usize,
    pub red: Vec<String>,
}

/// The image `image` (none: a new one) with the code of the capture folder `run` that it lacks. `span`: the code memory a new image's layout reserves (`None`: [`SPAN`], or four times the
/// code). `Err`: the folder does not fit the image (made with another image, or other modules).
pub fn merge(
    image: Option<Image>,
    run: &Path,
    masks: &BTreeMap<u32, [u8; 32]>,
    ocs: &BTreeMap<u32, (u64, u64, u64)>,
    span: Option<u64>,
) -> Result<Merged, String> {
    let what = run.display();
    let (base, base_id) = base_of(run).ok_or_else(|| format!("{what}: no {BASE} file"))?;
    let mut names = list_names(run);
    names.retain(|n| n.ends_with(".jit"));
    names.sort(); // <command>-<offset>-…: in the order of the code memory
    let mut caps = Vec::new();
    let mut red = Vec::new();
    for n in &names {
        match read_capture(&run.join(n)) {
            Ok(c) if damaged(&c) => red.push(format!(
                "[RED] {what}/{n}: offsets or module sizes no code memory holds (damaged file)"
            )),
            Ok(c) => caps.push(c),
            Err(e) => red.push(e),
        }
    }
    let first = caps.first().ok_or_else(|| match red.first() {
        Some(why) => why.clone(),
        None => format!("{what}: no capture"),
    })?;
    let reg = |c: &Capture, n: &str| {
        c.reg(n)
            .ok_or_else(|| format!("{what}: a capture has no {n} region"))
    };
    let rx = reg(first, "jit_rx")?.size;
    // no sum of a capture [`damaged`] let through overflows
    let total: u64 = caps.iter().map(|c| c.o0.0 + c.o0.1).max().unwrap_or(0);
    let modules = |c: &Capture| -> Vec<(String, u64, u64)> {
        c.regs
            .iter()
            .filter(|(n, _)| !n.starts_with("jit_"))
            .map(|(n, r)| (n.clone(), r.size, r.pre))
            .collect()
    };
    let mut m = match image {
        Some(m) => {
            if base > 0 && !m.grew.contains(&(base, base_id.clone())) {
                return Err(format!(
                    "{what}: made with the image {base_id}, which this one did not grow from"
                ));
            }
            m
        }
        None if base > 0 => return Err(format!("{what}: made with an image that is gone")),
        None => {
            let span = span
                .unwrap_or_else(|| SPAN.max(align(total.saturating_mul(4).min(MOST), PAGE)))
                .min(rx)
                .min(MOST);
            let mut cur = align(span, PAGE);
            let mut mods = Vec::new();
            for (n, size, pre) in modules(first) {
                let off = align(cur + pre, PAGE);
                mods.push((n, (off, size, pre)));
                cur = off + size;
            }
            Image {
                rx,
                ro: reg(first, "jit_ro")?.size,
                span,
                mods,
                img: Vec::new(),
                rows: Vec::new(),
                grew: Vec::new(),
                words: Vec::new(),
            }
        }
    };
    m.words = masks
        .iter()
        .map(|(c, k)| {
            let h: String = k.iter().map(|b| format!("{b:02x}")).collect();
            format!("keydata\t{c}\t{h}")
        })
        .chain(
            ocs.iter()
                .map(|(c, (e, n, z))| format!("outcode\t{c}\t{e:#x}\t{n:#x}\t{z:#x}")),
        )
        .collect();
    let want: Vec<(String, u64, u64)> = m
        .mods
        .iter()
        .map(|(n, (_, s, p))| (n.clone(), *s, *p))
        .collect();
    let before = m.rows.len();
    let mut known = 0;
    // where this run's code memory offsets lie in the image: its own pieces, and below `base` the image itself
    let mut placed: Vec<(u64, u64, u64)> = Vec::new();
    for c in &caps {
        let (at, n) = c.o0;
        let id = format!("{what}: command {}'s code at {at:#x}", c.cmd);
        if modules(c) != want {
            red.push(format!("{id}: made with other modules than the image"));
            continue;
        }
        let place = |off: u64| -> Option<u64> {
            if off < base {
                return Some(off);
            }
            let mut at = placed
                .iter()
                .filter(|&&(a, n, _)| (a..a + n).contains(&off))
                .map(|&(a, _, i)| i + (off - a));
            let first = at.next()?;
            at.all(|o| o == first).then_some(first) // two runs put different pieces there: not told apart
        };
        let form = |to: u64| canonical(c, to, &m.mods, &place);
        let have = m.rows.iter().filter(|r| r.size == n).find(|r| {
            let p = usize::try_from(r.off).unwrap_or(usize::MAX);
            form(r.off).is_ok_and(|w| m.img.get(p..p.saturating_add(w.len())) == Some(&w[..]))
        });
        if let Some(r) = have {
            placed.push((at, n, r.off));
            known += 1;
            continue;
        }
        // its own place when the image has nothing there, else after everything
        let last = m.rows.iter().map(|r| r.off.saturating_add(r.size)).max();
        let end = align(last.unwrap_or(0).min(MOST), 64);
        let to = if m.free(at, n) { at } else { end };
        if to.checked_add(n).is_none_or(|end| end > m.span.min(MOST)) {
            red.push(format!(
                "{id}: no room left in the {:#x} bytes the image's layout reserves",
                m.span
            ));
            continue;
        }
        let w = match form(to) {
            Ok(w) => w,
            Err(e) => {
                red.push(format!("{id}: {e}"));
                continue;
            }
        };
        let stop = (to + n) as usize;
        if m.img.len() < stop {
            m.img.resize(stop, 0);
        }
        m.img[to as usize..stop].copy_from_slice(&w);
        m.rows.push(Row {
            off: to,
            size: n,
            text: format!(
                "req\t{}\t{}\t{to:#x}\t{n:#x}\t{:#x}\t{:#x}\t{}\t0x0\t0x0\t-",
                rekey(c, masks),
                c.cmd,
                c.o1.0,
                c.o1.1,
                c.ret
            ),
        });
        placed.push((at, n, to));
    }
    let added = m.rows.len() - before;
    if added > 0 {
        let size = align(m.img.len() as u64, PAGE);
        m.img.resize(size as usize, 0);
        let mut h = Sha256::new();
        for (_, id) in &m.grew {
            h.update(id);
        }
        h.update(&m.img);
        let id = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
        m.grew.push((size, id));
    }
    Ok(Merged {
        image: m,
        added,
        known,
        red,
    })
}

/// The device's capture folders in `<jit>/capture/`, the one without an image first, then by age.
fn device_runs(jit_dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<(u64, f64, PathBuf)> = capture_runs(jit_dir)
        .into_iter()
        .filter(|d| is_device_run(d))
        .map(|d| {
            let size = base_of(&d).map_or(0, |b| b.0);
            (size.min(1), crate::util::mtime_secs(&d.join(BASE)), d)
        })
        .collect();
    v.sort_by(|a, b| (a.0, a.1).partial_cmp(&(b.0, b.1)).unwrap());
    v.into_iter().map(|x| x.2).collect()
}

/// Every capture folder of the device merged into the image of `jit_dir`, or into a new one; a folder that is in the image is removed, as is one no image can take any more. A folder made
/// without an image by modules the image was not made with (the game was rewritten since) starts a new image. Returns what to log.
pub fn merge_runs(jit_dir: &Path, key_data: &[String], out_code: &[String]) -> Vec<String> {
    let runs = device_runs(jit_dir);
    if runs.is_empty() {
        return Vec::new();
    }
    let (masks, ocs) = match key_masks(key_data).and_then(|m| Ok((m, out_codes(out_code)?))) {
        Ok(x) => x,
        Err(e) => return vec![format!("nn::jit: [RED] {e}")],
    };
    let mut log = Vec::new();
    let mut image = Image::read(jit_dir);
    for run in runs {
        let name = run
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let whole = base_of(&run).is_some_and(|b| b.0 == 0);
        let mut done = merge(image.clone(), &run, &masks, &ocs, None);
        let stale = |m: &Merged| m.added + m.known == 0;
        if whole && image.is_some() && done.as_ref().is_ok_and(stale) {
            done = merge(None, &run, &masks, &ocs, None);
        }
        match done {
            Ok(m) => {
                log.extend(m.red.iter().map(|l| format!("nn::jit: [RED] {l}")));
                if m.added > 0 {
                    if let Err(e) = m.image.write(jit_dir) {
                        log.push(format!("nn::jit: [RED] the image is not written: {e}"));
                        return log; // the captures stay
                    }
                    log.push(format!(
                        "nn::jit: image of {:.1} MB, {} pieces: {} added from {name}, {} there already",
                        m.image.img.len() as f64 / 1_048_576.0,
                        m.image.rows.len(),
                        m.added,
                        m.known
                    ));
                    image = Some(m.image);
                }
            }
            Err(e) => log.push(format!("nn::jit: {e}: dropped")),
        }
        crate::util::rmtree(&run);
    }
    log
}

/// Did a run on this device leave code for the next image (the engine captures only when an image is worth making)? What the app asks before it starts the program: then a build that only
/// assembles comes first.
pub fn waiting(jit_dir: &Path) -> bool {
    capture_runs(jit_dir).iter().any(|d| is_device_run(d))
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::tests::{
        MAIN, RET, RO, RX, Tmp, b, decode_adrp_add, mov64, none, record, session_in, two_u32,
        u32_at,
    };
    use super::*;

    type Regs = [(&'static str, u64, u64); 4];

    fn regs(main: u64, rx: u64) -> Regs {
        [
            ("main", main, MAIN),
            ("jit_rx", rx, RX),
            ("jit_ro", 0x70_0000_0000, RO),
            ("jit_tmem", 0x71_0000_0000, 0x4000),
        ]
    }

    /// A device run without an image: the boot code at 0 and a block met in play at `at`, no outputs.
    pub(in crate::jit) fn whole_run(
        root: &Path,
        name: &str,
        main: u64,
        rx: u64,
        at: u64,
    ) -> PathBuf {
        let d = root.join(name);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join(BASE), "base\t0\t-\nmod\tmain\t0x8000\t0\n").unwrap();
        let r = regs(main, rx);
        let mut boot = mov64(16, main + 0x1234);
        boot.extend([0xd61f_0200, RET, RET, RET]);
        record(&d, 1, 0, &boot, b"", &r, b"", "1-00000000-aa");
        let mut w = mov64(17, rx + 0x10);
        w.extend([b(-(at as i64) - 16), b(8), RET, RET]);
        record(
            &d,
            4,
            at,
            &w,
            b"",
            &r,
            &two_u32(0x8000_1000, 1),
            "4-00000100-bb",
        );
        d
    }

    /// One capture made on the device gives the code image that two runs on a Mac give, byte for byte, when its layout reserves as much.
    #[test]
    fn one_device_run_makes_the_image_of_two_mac_runs() {
        let t = Tmp::new("device-same");
        let mac = |n: &str, m: u64, rx: u64| session_in(&t.0, n, m, rx, 0x8000_1000);
        let runs = [
            mac("a", 0x10_0000_0000, 0x20_0000_0000),
            mac("b", 0x10_0400_0000, 0x20_0800_0000),
        ];
        let out = t.0.join("img");
        let (m, o) = none();
        build(&runs, Some(&out), &m, &o).unwrap();
        let run = whole_run(&t.0, "play-new", 0x10_0c00_0000, 0x20_3000_0000, 0x100);
        let d = merge(None, &run, &m, &o, Some(RX)).unwrap();
        assert_eq!((d.added, d.known, d.red.len()), (2, 0, 0), "{:?}", d.red);
        assert_eq!(d.image.img, fs::read(out.join("jit.img")).unwrap());
        // and merged into that image it adds nothing
        let mac = Image::read(&out).unwrap();
        assert_eq!(mac.grew, [(0x4000, sha_hex(&mac.img))]);
        let d = merge(Some(mac), &run, &m, &o, None).unwrap();
        assert_eq!((d.added, d.known), (0, 2), "{:?}", d.red);
        assert_eq!(d.image.grew.len(), 1);
    }

    /// The way of an iPhone: no image; an image of the first run; a run with it that met a new block, whose code refers to the image's; the folders go, and the image keeps its names.
    #[test]
    fn an_image_grows_from_run_to_run() {
        let t = Tmp::new("device-grow");
        let jit = t.0.join("jit");
        let caps = jit.join(CAPTURE_DIR);
        whole_run(&caps, "play-new", 0x10_0000_0000, 0x20_0000_0000, 0x100);
        assert!(waiting(&jit));
        let words = ["4:0-7".to_string()];
        let log = refresh_from_captures(&jit, &words, &[]);
        assert!(log.iter().any(|l| l.contains("2 added")), "{log:?}");
        assert!(!waiting(&jit), "the folder is in the image");
        assert!(image_problem(&jit).is_none());
        let tsv = read_text(&jit.join("jit.tsv")).unwrap();
        assert!(
            tsv.contains("\nspan\t0x100000\n"),
            "never more than the game asks for: {tsv}"
        );
        assert!(tsv.contains("\nkeydata\t4\tffffffffffffffff0000"), "{tsv}");
        let first = Image::read(&jit).unwrap();
        assert_eq!(first.grew.len(), 1);
        let name = folder_name(Some(&tsv));
        assert!(name.starts_with(PREFIX) && name != folder_name(None));

        // the next run: the block is after the image, calls into the boot code and to itself, and is met beside one the image holds
        let d = caps.join(&name);
        fs::create_dir_all(&d).unwrap();
        let (size, id) = first.grew[0].clone();
        fs::write(d.join(BASE), format!("base\t{size:#x}\t{id}\n")).unwrap();
        let (main, rx, at) = (0x33_0000_0000, 0x44_0000_0000, 0x4040u64);
        let r = regs(main, rx);
        let mut w = mov64(3, rx + 0x10);
        w.extend(mov64(4, rx + at + 8));
        w.extend(mov64(5, main + 0x40));
        w.extend([b(-(at as i64) - 48), RET]);
        record(
            &d,
            4,
            at,
            &w,
            b"",
            &r,
            &two_u32(0x8000_5000, 1),
            "4-00004040-cc",
        );
        let log = refresh_from_captures(&jit, &words, &[]);
        assert!(log.iter().any(|l| l.contains("1 added")), "{log:?}");
        let img = fs::read(jit.join("jit.img")).unwrap();
        assert_eq!(&img[..0x4000], &first.img[..], "what was there stays there");
        let p = at as usize;
        assert_eq!(decode_adrp_add(&img, p), 0x10);
        assert_eq!(decode_adrp_add(&img, p + 16), i128::from(at) + 8);
        assert_eq!(decode_adrp_add(&img, p + 32), i128::from(RX) + 0x40);
        let back = u32_at(&img, p + 48);
        assert_eq!(back, b(-(at as i64) - 48), "the branch to the boot code");
        let now = Image::read(&jit).unwrap();
        assert_eq!(now.grew[0], first.grew[0]);
        assert_eq!(now.grew.len(), 2);

        // a folder of the first image still fits; one of an unknown image does not
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join(BASE), format!("base\t{size:#x}\t{id}\n")).unwrap();
        record(
            &d,
            4,
            at,
            &w,
            b"",
            &r,
            &two_u32(0x8000_5000, 1),
            "4-00004040-cc",
        );
        let (m, o) = none();
        let again = merge(Some(now.clone()), &d, &m, &o, None).unwrap();
        assert_eq!((again.added, again.known), (0, 1), "{:?}", again.red);
        fs::write(d.join(BASE), "base\t0x4000\tffff\n").unwrap();
        assert!(merge(Some(now), &d, &m, &o, None).is_err());
        let log = refresh_from_captures(&jit, &words, &[]);
        assert!(log.iter().any(|l| l.contains("dropped")), "{log:?}");
        assert!(!waiting(&jit));
    }

    /// A damaged capture or `jit.tsv` with a number near 2^64: that piece is refused with a line, nothing overflows (the app has no unwinding: it would end at every build).
    #[test]
    fn numbers_that_would_overflow_refuse_their_piece() {
        let t = Tmp::new("device-overflow");
        let (m, o) = none();
        let run = whole_run(&t.0, "play-new", 0x10_0000_0000, 0x20_0000_0000, 0x100);
        // the second capture's code offset (o0.0, at byte 148 of the file)
        let path = run.join("4-00000100-bb.jit");
        let good = fs::read(&path).unwrap();
        for at in [u64::MAX - 8, 1 << 63] {
            let mut bad = good.clone();
            assert_eq!(bad[148..156], 0x100u64.to_le_bytes());
            bad[148..156].copy_from_slice(&at.to_le_bytes());
            fs::write(&path, bad).unwrap();
            let d = merge(None, &run, &m, &o, None).unwrap();
            assert_eq!((d.added, d.red.len()), (1, 1), "{at:#x}: {:?}", d.red);
        }
        // a row of the image whose end is past 2^64, and one that starts there
        fs::write(&path, &good).unwrap();
        let image = merge(None, &run, &m, &o, Some(RX)).unwrap().image;
        for (off, size) in [(0x40, u64::MAX - 8), (u64::MAX - 8, 0x40)] {
            let mut bad = image.clone();
            bad.rows = vec![Row {
                off,
                size,
                text: String::new(),
            }];
            let d = merge(Some(bad.clone()), &run, &m, &o, None).unwrap();
            assert_eq!(d.added + d.red.len(), 2, "{off:#x}: {:?}", d.red);
            // a row of the same size as a piece is compared with it
            bad.rows[0].size = 16;
            let d = merge(Some(bad), &run, &m, &o, None).unwrap();
            assert_eq!(d.added + d.known + d.red.len(), 2, "{off:#x}: {:?}", d.red);
        }
        // a first capture that is refused alone: the folder is refused with its line
        fs::remove_file(run.join("1-00000000-aa.jit")).unwrap();
        let mut bad = good.clone();
        bad[148..156].copy_from_slice(&u64::MAX.to_le_bytes());
        fs::write(&path, bad).unwrap();
        let e = merge(None, &run, &m, &o, None).unwrap_err();
        assert!(e.starts_with("[RED]"), "{e}");
    }

    /// The game was rewritten since the image was made: a run without an image starts a new one, and a piece that refers to code nobody captured is left out.
    #[test]
    fn other_modules_start_a_new_image() {
        let t = Tmp::new("device-new");
        let jit = t.0.join("jit");
        let caps = jit.join(CAPTURE_DIR);
        whole_run(&caps, "play-new", 0x10_0000_0000, 0x20_0000_0000, 0x100);
        refresh_from_captures(&jit, &[], &[]);
        let d = caps.join("play-new");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join(BASE), "base\t0\t-\n").unwrap();
        let mut r = regs(0x10_0000_0000, 0x20_0000_0000);
        r[0].2 = 2 * MAIN;
        let boot = [mov64(16, 0x10_0000_9000), vec![RET]].concat();
        record(&d, 1, 0, &boot, b"", &r, b"", "1-00000000-aa");
        let lost = [mov64(16, 0x20_0000_8000), vec![RET]].concat();
        record(&d, 4, 0x200, &lost, b"", &r, b"", "4-00000200-bb");
        let log = refresh_from_captures(&jit, &[], &[]);
        assert!(
            log.iter().any(|l| l.contains("no captured piece")),
            "{log:?}"
        );
        let i = Image::read(&jit).unwrap();
        assert_eq!((i.rows.len(), i.grew.len()), (1, 1));
        assert_eq!(i.mods[0].1.1, 2 * MAIN);
        assert_eq!(decode_adrp_add(&i.img, 0), i128::from(RX) + 0x9000);
    }

    /// `IBNX_JIT_DIR=<a jit folder> cargo test … real_captures -- --ignored --nocapture`: the merge on a real capture (code of a game: never in the repository).
    /// `IBNX_JIT_PROFILE=<game.tsv>` for the profile's words, `IBNX_JIT_SPAN=<bytes>` for another layout.
    #[test]
    #[ignore = "needs a capture"]
    fn real_captures() {
        let dir = PathBuf::from(std::env::var("IBNX_JIT_DIR").unwrap());
        let text = read_text(Path::new(&std::env::var("IBNX_JIT_PROFILE").unwrap())).unwrap();
        let row = |k: &str| -> Vec<String> {
            let r = text
                .lines()
                .find_map(|l| l.strip_prefix(k)?.strip_prefix('\t'));
            r.unwrap_or("")
                .split_whitespace()
                .map(str::to_string)
                .collect()
        };
        if let Ok(v) = std::env::var("IBNX_JIT_SPAN") {
            // the layout of an image made on a Mac, which reserves all the game asks for: to compare the two byte for byte
            let (m, o) = (
                key_masks(&row("jit_key_data")).unwrap(),
                out_codes(&row("jit_out_code")).unwrap(),
            );
            for run in device_runs(&dir) {
                let r = merge(Image::read(&dir), &run, &m, &o, hex(&v)).unwrap();
                r.image.write(&dir).unwrap();
            }
        }
        let t0 = std::time::Instant::now();
        for l in refresh_from_captures(&dir, &row("jit_key_data"), &row("jit_out_code")) {
            println!("{l}");
        }
        println!("{:.2} s", t0.elapsed().as_secs_f64());
        assert!(image_problem(&dir).is_none());
    }
}
