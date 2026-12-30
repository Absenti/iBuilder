//! Shaders the running game met that its library lacks (`shader_device.live_package` + `_live_translate`, paches/0008): the host hands over each one's control section and code area,
//! this makes a one-shader-package of it in the split's record format and runs a partial build over it with the library's tables.
//!
//! Package S (`ibuilder-shadersplit`) owns `shader_split.py`; `ids` below is the small part of it live translation needs (`skey`, `glslc_stage`, `nvn2_ctl`, the stage names), **copied**
//! here (about 70 lines) because the crate did not exist when this was written; once it does, `ids` should become a re-export of it.
use crate::build::{BuildEnv, BuildOptions, build};
use crate::cache::write_atomic;
use crate::finish::Finisher;
use crate::game::Game;
use crate::pvmesh::locs_in;
use crate::pyjson::{Opts, dumps};
use ibuilder_shader::romfs::Image;
use ibuilder_shader::tools::ShaderTools;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::Path;

/// Synthetic partner key written into the temporary `work/profile/<game>/shader_pairs.tsv` during
/// `live_translate` when the game's library has a `# cover: single-stage` section. It never
/// appears in `shader_map.tsv`, so `build_keys` does not try to build it and `commit` keeps the
/// live vertex shader cacheable; `build()` seeds `locs_map` with `o.live_cover_locs` under this
/// key and hashes those exact locations into the vertex shader's digest.
pub(crate) const LIVE_COVER_KEY: &str = "__live_cover__";

const MAX_COVER_INDEX_BYTES: u64 = 128 << 20;
const MAX_COVER_ENTRY_BYTES: u64 = 16 << 20;
const MAX_COVER_JSON_BYTES: u64 = 2 << 20;
const MAX_COVER_VS_SCAN: usize = 256;

/// Parses the `# cover: single-stage...` section of `shader_pairs.tsv` into `cover_ps -> {cover_vs}`.
/// Games without that section return an empty map.
fn parse_single_stage_cover(pairs_path: &Path) -> BTreeMap<String, BTreeSet<String>> {
    let Ok(text) = std::fs::read_to_string(pairs_path) else {
        return BTreeMap::new();
    };
    let mut ps_to_vs: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut in_cover = false;
    for ln in text.lines() {
        let t = ln.trim();
        if t.is_empty() {
            continue;
        }
        if t.starts_with('#') {
            in_cover = t.starts_with("# cover: single-stage");
            continue;
        }
        if !in_cover {
            continue;
        }
        let mut w = t.split_whitespace();
        if let (Some(v), Some(p), None) = (w.next(), w.next(), w.next()) {
            ps_to_vs
                .entry(p.to_string())
                .or_default()
                .insert(v.to_string());
        }
    }
    ps_to_vs
}

/// Extracts `user(locnN)` fragment input locations from an uncompressed `MTLB` `.metallib`
/// (`METADATA_STRINGS` blob in LLVM bitcode stores them as literal ASCII bytes).
fn metallib_user_locations(bytes: &[u8]) -> BTreeSet<u32> {
    let mut out = BTreeSet::new();
    if !bytes.starts_with(b"MTLB") {
        return out;
    }
    const PAT: &[u8] = b"user(locn";
    for pos in memchr::memmem::find_iter(bytes, PAT) {
        let d0 = pos + PAT.len();
        let mut d1 = d0;
        while d1 < bytes.len() && d1 - d0 < 10 && bytes[d1].is_ascii_digit() {
            d1 += 1;
        }
        if d1 > d0
            && bytes.get(d1) == Some(&b')')
            && let Ok(s) = std::str::from_utf8(&bytes[d0..d1])
            && let Ok(loc) = s.parse::<u32>()
        {
            out.insert(loc);
        }
    }
    out
}

fn le64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

fn read_image_entry(file: &File, off: u64, size: u64, max_bytes: u64) -> Option<Vec<u8>> {
    if size > max_bytes {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    file.read_exact_at(&mut buf, off).ok()?;
    Some(buf)
}

/// Every file of the DMROMFS1 image `f` (name, offset, size), from its index alone; false when it is no such image or a damaged one (what was walked before the damage is not to be used)
fn walk_image(f: &File, each: &mut dyn FnMut(&str, u64, u64)) -> bool {
    let Ok(len) = f.metadata().map(|m| m.len()) else {
        return false;
    };
    let mut head = [0u8; 32];
    if f.read_exact_at(&mut head, 0).is_err() || &head[..8] != b"DMROMFS1" {
        return false;
    }
    let (ioff, isz, n) = (le64(&head, 8), le64(&head, 16), le64(&head, 24));
    if ioff < 32
        || !(1..=4_000_000).contains(&n)
        || isz > MAX_COVER_INDEX_BYTES
        || ioff as u128 + isz as u128 > len as u128
        || (n as u128) * 24 > isz as u128
    {
        return false;
    }
    let mut index = vec![0u8; isz as usize];
    if f.read_exact_at(&mut index, ioff).is_err() {
        return false;
    }
    let pool = n as usize * 24;
    let (first, count) = (le64(&index, 0), le64(&index, 8));
    if first as u128 + count as u128 > n as u128 {
        return false;
    }
    for i in first..first + count {
        let e = i as usize * 24;
        if index[e + 22] != 1 {
            continue;
        }
        let (a, b) = (le64(&index, e), le64(&index, e + 8));
        let name_at = u32::from_le_bytes(index[e + 16..e + 20].try_into().unwrap()) as usize;
        let name_len = u16::from_le_bytes(index[e + 20..e + 22].try_into().unwrap()) as usize;
        let Some(name_end) = pool
            .checked_add(name_at)
            .and_then(|s| s.checked_add(name_len))
        else {
            return false;
        };
        if name_end > index.len() || a as u128 + b as u128 > len as u128 {
            return false;
        }
        if let Ok(name) = std::str::from_utf8(&index[pool + name_at..name_end]) {
            each(name, a, b);
        }
    }
    true
}

/// The attributes the library of a game draws per vertex on a GPU before Apple10 (`pvmesh`): what its pixel shaders with a `_bpv` library read, and what its vertex shaders with a `_bm` library
/// pass (second set). From `tables_dir/b-<chain>.img`'s index and at most [`MAX_COVER_VS_SCAN`] reflections of each, spread over the library. Both empty for a library with none
fn library_pv_locs(tables_dir: &Path, chain: &str) -> (BTreeSet<u32>, BTreeSet<u32>) {
    let none = || (BTreeSet::new(), BTreeSet::new());
    let Ok(f) = File::open(tables_dir.join(format!("b-{chain}.img"))) else {
        return none();
    };
    // an image's files are in name order: `<key>_b.json` comes before `<key>_bm.metal` and `<key>_bpv.metal`
    let mut json: (String, u64, u64) = (String::new(), 0, 0);
    let mut ps: Vec<(u64, u64)> = Vec::new();
    let mut vs: Vec<(u64, u64)> = Vec::new();
    let whole = walk_image(&f, &mut |name, a, b| {
        if let Some(k) = name.strip_suffix("_b.json") {
            json = (k.to_string(), a, b);
        } else if ["_bpv.metal", "_bpv.metallib"]
            .iter()
            .any(|s| name.strip_suffix(s) == Some(json.0.as_str()))
        {
            ps.push((json.1, json.2));
        } else if ["_bm.metal", "_bm.metallib"]
            .iter()
            .any(|s| name.strip_suffix(s) == Some(json.0.as_str()))
        {
            vs.push((json.1, json.2));
        }
    });
    if !whole {
        return none();
    }
    let read = |of: &[(u64, u64)], path: &[&str]| -> BTreeSet<u32> {
        let n = of.len().min(MAX_COVER_VS_SCAN);
        (0..n)
            .filter_map(|i| {
                let (off, size) = of[i * of.len() / n];
                let raw = read_image_entry(&f, off, size, MAX_COVER_JSON_BYTES)?;
                Some(locs_in(&ibuilder_libpack::plain(raw).ok()?, path))
            })
            .flatten()
            .collect()
    };
    (read(&ps, &["per_vertex"]), read(&vs, &["pvm", "locs"]))
}

/// Reads the `user(locnN)` padding set for a single-stage game's live vertex shaders directly
/// from `tables_dir/b-<chain>.img`'s DMROMFS1 index (never loading the full image into memory).
/// Order per cover pixel shader:
/// 1. `<ps>_b.metal` (source packs / AIR fallback), decompressed via `ibuilder_libpack::plain`.
/// 2. `<ps>_b.metallib` (AIR packs), scanning `METADATA_STRINGS` for `user(locnN)`.
/// 3. Fallback when `<ps>` is absent or yields nothing: union of `"vs_pad"` from up to
///    [`MAX_COVER_VS_SCAN`] cover `<vs>_b.json` entries (offset-sorted, strided if larger).
///
/// Returns an empty set on games without `# cover: single-stage` or any missing/corrupt pack.
fn single_stage_cover_locs(tables_dir: &Path, pairs_path: &Path, chain: &str) -> BTreeSet<u32> {
    let ps_to_vs = parse_single_stage_cover(pairs_path);
    if ps_to_vs.is_empty() {
        return BTreeSet::new();
    }
    let img_path = tables_dir.join(format!("b-{chain}.img"));
    let Ok(f) = File::open(&img_path) else {
        return BTreeSet::new();
    };
    let all_cover_vs: HashSet<&str> = ps_to_vs
        .values()
        .flat_map(|vs| vs.iter().map(String::as_str))
        .collect();
    let mut ps_metal: HashMap<String, (u64, u64)> = HashMap::new();
    let mut ps_metallib: HashMap<String, (u64, u64)> = HashMap::new();
    let mut vs_json: HashMap<String, (u64, u64)> = HashMap::new();

    let whole = walk_image(&f, &mut |name, a, b| {
        if let Some(k) = name.strip_suffix("_b.metal") {
            if ps_to_vs.contains_key(k) {
                ps_metal.insert(k.to_string(), (a, b));
            }
        } else if let Some(k) = name.strip_suffix("_b.metallib") {
            if ps_to_vs.contains_key(k) {
                ps_metallib.insert(k.to_string(), (a, b));
            }
        } else if let Some(k) = name.strip_suffix("_b.json")
            && all_cover_vs.contains(k)
        {
            vs_json.insert(k.to_string(), (a, b));
        }
    });
    if !whole {
        return BTreeSet::new();
    }

    let mut locs = BTreeSet::new();
    let mut fallback_vs: BTreeSet<&str> = BTreeSet::new();
    for (ps, vs_set) in &ps_to_vs {
        if let Some(&(off, size)) = ps_metal.get(ps)
            && let Some(raw) = read_image_entry(&f, off, size, MAX_COVER_ENTRY_BYTES)
            && let Ok(plain) = ibuilder_libpack::plain(raw)
        {
            let msl = String::from_utf8_lossy(&plain);
            let found = ibuilder_shader::vs::user_locations(&msl);
            if !found.is_empty() {
                locs.extend(found);
                continue;
            }
        }
        if let Some(&(off, size)) = ps_metallib.get(ps)
            && let Some(raw) = read_image_entry(&f, off, size, MAX_COVER_ENTRY_BYTES)
        {
            let found = metallib_user_locations(&raw);
            if !found.is_empty() {
                locs.extend(found);
                continue;
            }
        }
        fallback_vs.extend(vs_set.iter().map(String::as_str));
    }

    if !fallback_vs.is_empty() {
        let mut ranges: Vec<(u64, u64)> = fallback_vs
            .into_iter()
            .filter_map(|vs| vs_json.get(vs).copied())
            .collect();
        ranges.sort_unstable_by_key(|&(off, _)| off);
        let sample: Vec<(u64, u64)> = if ranges.len() > MAX_COVER_VS_SCAN {
            (0..MAX_COVER_VS_SCAN)
                .map(|i| ranges[i * ranges.len() / MAX_COVER_VS_SCAN])
                .collect()
        } else {
            ranges
        };
        for (off, size) in sample {
            let Some(raw) = read_image_entry(&f, off, size, MAX_COVER_JSON_BYTES) else {
                continue;
            };
            let Ok(plain) = ibuilder_libpack::plain(raw) else {
                continue;
            };
            let Ok(v) = serde_json::from_slice::<serde_json::Value>(&plain) else {
                continue;
            };
            if let Some(arr) = v.get("vs_pad").and_then(|x| x.as_array()) {
                for item in arr {
                    if let Some(loc) = item.as_u64().and_then(|n| u32::try_from(n).ok()) {
                        locs.insert(loc);
                    }
                }
            }
        }
    }

    locs
}

/// the parts of `shader_split.py` the live path calls
pub mod ids {
    use sha2::{Digest, Sha256};

    pub const CTL_MAGIC: [u8; 4] = [0x34, 0x12, 0x76, 0x98];
    pub const GFX_MAGIC: [u8; 4] = [0x78, 0x56, 0x34, 0x12];
    pub const CS_MAGIC: [u8; 4] = [0x79, 0x56, 0x34, 0x12];
    pub const NVN2_KEY_CTL: usize = 0x48;

    /// `STAGE_NAME`: the stage names of the map's third column
    pub fn stage_name(st: &str) -> Option<&'static str> {
        Some(match st {
            "vs" => "vertex",
            "hs" => "hull",
            "ds" => "domain",
            "gs" => "geometry",
            "ps" => "pixel",
            "cs" => "compute",
            "ts" => "task",
            "ms" => "mesh",
            "rt" => "raytracing",
            _ => return None,
        })
    }

    fn u32_at(b: &[u8], o: usize) -> Option<u32> {
        b.get(o..o + 4)
            .map(|s| u32::from_le_bytes(s.try_into().unwrap()))
    }

    /// `nvn2_ctl`: an NVN2 control section: the magic and version 0xc9 at +4
    pub fn nvn2_ctl(ctl: &[u8]) -> bool {
        ctl.len() >= NVN2_KEY_CTL && ctl[..4] == CTL_MAGIC && ctl[4..8] == [0xc9, 0, 0, 0]
    }

    /// `ctl_len`: the control bytes the key hashes
    pub fn ctl_len(ctl: &[u8]) -> usize {
        if nvn2_ctl(ctl) {
            return NVN2_KEY_CTL;
        }
        let n = u32_at(ctl, 0x20).unwrap_or(0) as usize;
        if (0x760..0x880).contains(&n) {
            n
        } else {
            0x880
        }
    }

    /// `key_ctl` with the profile's `shader_key_skip` range (`(offset, length)`) as zeros
    pub fn key_ctl(ctl: &[u8], skip: (usize, usize)) -> Vec<u8> {
        let c = &ctl[..ctl_len(ctl).min(ctl.len())];
        if nvn2_ctl(ctl) {
            let mut v = c.to_vec();
            v[0x30..0x34].fill(0);
            return v;
        }
        let (o, l) = skip;
        if l != 0 && o + l <= c.len() {
            let mut v = c.to_vec();
            v[o..o + l].fill(0);
            v
        } else {
            c.to_vec()
        }
    }

    /// `skey(ctl, code)`: the shader's key (16 hex of the sha256 over the key control bytes and the code)
    pub fn skey(ctl: &[u8], code: &[u8], skip: (usize, usize)) -> String {
        let mut h = Sha256::new();
        h.update(key_ctl(ctl, skip));
        h.update(code);
        h.finalize()
            .iter()
            .take(8)
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// `sph_stage`: a graphics code area's stage from its SPH word 0
    pub fn sph_stage(code: &[u8]) -> Option<&'static str> {
        let w = u32_at(code, 0x30)?;
        if (w >> 10) & 0xf == 0 && w & 0x1f == 1 {
            return Some("vs");
        }
        match (w >> 10) & 0xf {
            1 => Some("vs"),
            2 => Some("hs"),
            3 => Some("ds"),
            4 => Some("gs"),
            5 => Some("ps"),
            _ => None,
        }
    }

    /// `nvn2_stage`: compute, task, mesh and ray tracing by the control section's stage byte (+0x56: 5, 6, 7, 8), else the SPH at the code area's start
    pub fn nvn2_stage(ctl: &[u8], code: &[u8]) -> Option<&'static str> {
        if ctl.len() > 0x56 && matches!(ctl[0x56], 5..=8) {
            return Some(match ctl[0x56] {
                5 => "cs",
                6 => "ts",
                7 => "ms",
                _ => "rt",
            });
        }
        if code.len() >= 4 {
            let mut v = vec![0u8; 0x30];
            v.extend_from_slice(&code[..4]);
            sph_stage(&v)
        } else {
            None
        }
    }

    /// `glslc_stage`: a GLSLC output's stage, from its code area's header, or compute when the code has no header and the control's thread group (+0x748) is filled
    pub fn glslc_stage(ctl: &[u8], code: &[u8]) -> Option<&'static str> {
        if nvn2_ctl(ctl) {
            return nvn2_stage(ctl, code);
        }
        let head: &[u8] = &code[..code.len().min(4)];
        let headerless_cs = head != CS_MAGIC
            && head != GFX_MAGIC
            && ctl.len() >= 0x754
            && (0..3).all(|i| u32_at(ctl, 0x748 + 4 * i).unwrap_or(0) != 0);
        if head == CS_MAGIC || headerless_cs {
            Some("cs")
        } else if head == GFX_MAGIC && code.len() >= 0x34 {
            sph_stage(code)
        } else {
            None
        }
    }
}

pub struct LiveEntry {
    pub key: String,
    pub ctl: Vec<u8>,
    pub code: Vec<u8>,
}

#[derive(Default, Debug)]
pub struct LiveOut {
    /// key -> the stage it was translated for (`vertex`, `pixel`, ...)
    pub ok: BTreeMap<String, String>,
    /// key -> why it was refused
    pub bad: BTreeMap<String, String>,
    /// the files the host reads, by name (`<key>_b.json`, `<key>_b.metal`, a cut unit's others)
    pub files: BTreeMap<String, Vec<u8>>,
}

/// Builds the finisher for the folder holding `<game>/game.tsv` (the live build's merged profile): its shader map holds the live rows
pub type FinisherFactory<'a> = &'a dyn Fn(&Path, &str) -> Result<Box<dyn Finisher + 'a>, String>;

type StrMap = BTreeMap<String, String>;

/// `live_package`: the package and the table rows of the shaders the host met. Each is checked as the split checks what it reads: its key is the host's (`skey` over the profile's key rules),
/// its stage is known (`glslc_stage`), the record cannot be cut wrongly. Writes `<pkg>/<st>_live.bin`, `<tables>/live_map.tsv` and `live_facts.tsv`.
pub fn live_package(
    entries: &[LiveEntry],
    game: &Game,
    pkg_dir: &Path,
    tables_dir: &Path,
) -> Result<(StrMap, StrMap), String> {
    std::fs::create_dir_all(pkg_dir).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(tables_dir).map_err(|e| e.to_string())?;
    let skip = game.key_skip();
    let mut ok = BTreeMap::new();
    let mut bad = BTreeMap::new();
    let mut recs: BTreeMap<String, Vec<Vec<u8>>> = BTreeMap::new();
    let mut rows: Vec<(String, usize, String, String)> = Vec::new();
    let mut facts: BTreeMap<String, serde_json::Value> = BTreeMap::new();
    for LiveEntry { key, ctl, code } in entries {
        let one = || -> Result<(&'static str, Vec<u8>, Option<serde_json::Value>), String> {
            let min_ctl = if ids::nvn2_ctl(ctl) {
                ids::NVN2_KEY_CTL
            } else {
                0x80
            };
            if ctl.len() < min_ctl || code.len() < 0x10 {
                return Err(format!(
                    "control section of {} bytes, code area of {}",
                    ctl.len(),
                    code.len()
                ));
            }
            let sk = ids::skey(ctl, code, skip);
            if &sk != key {
                return Err(format!("its bytes give key {sk}, not this one"));
            }
            let st = ids::glslc_stage(ctl, code)
                .ok_or_else(|| "stage not recognised (None)".to_string())?;
            let kb = crate::records::unhex(key)
                .filter(|b| b.len() == 8)
                .ok_or_else(|| format!("non-hexadecimal number found in fromhex() arg: {key:?}"))?;
            let mut rec = Vec::with_capacity(0x38 + code.len() + ctl.len());
            rec.extend_from_slice(b"BTCDBTCD");
            rec.extend_from_slice(&kb);
            rec.extend_from_slice(&[0u8; 0x28]);
            rec[0x28..0x2c].copy_from_slice(&(ctl.len() as u32).to_le_bytes());
            rec[0x2c..0x30].copy_from_slice(&(code.len() as u32).to_le_bytes());
            rec.extend_from_slice(code);
            rec.extend_from_slice(ctl);
            if memchr::memmem::find(&rec[0x38..], &ids::CTL_MAGIC).map(|i| i + 0x38)
                != Some(0x38 + code.len())
            {
                return Err("the control magic appears in the code area".into());
            }
            if memchr::memmem::find_iter(&rec, b"BTCDBTCD").count() != 1 {
                return Err("the record separator appears inside the record".into());
            }
            let mut fact = None;
            if st == "cs" {
                let at = if ids::nvn2_ctl(ctl) {
                    (0x58usize, 0x64usize)
                } else {
                    (0x748, 0x754)
                };
                let u = |o: usize| {
                    ctl.get(o..o + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap())).ok_or_else(|| format!("unpack_from requires a buffer of at least {} bytes (actual buffer size is {})", o + 4, ctl.len()))
                };
                let (x, y, z) = (u(at.0)?, u(at.0 + 4)?, u(at.0 + 8)?);
                let sh = u(at.1)?;
                if (x as u128) * (y as u128) * (z as u128) == 0 {
                    return Err("compute shader with a thread group of 0".into());
                }
                fact = Some(json!({"local": [x, y, z], "shared": (sh as u64).div_ceil(16) * 16}));
            }
            Ok((st, rec, fact))
        };
        match one() {
            Err(e) => {
                bad.insert(key.clone(), e);
            }
            Ok((st, rec, fact)) => {
                if let Some(f) = fact {
                    facts.insert(key.clone(), f);
                }
                let name = format!("{st}_live.bin");
                let v = recs.entry(name.clone()).or_default();
                v.push(rec);
                rows.push((
                    name,
                    v.len() - 1,
                    ids::stage_name(st).unwrap().to_string(),
                    key.clone(),
                ));
                ok.insert(key.clone(), ids::stage_name(st).unwrap().to_string());
            }
        }
    }
    for (name, rr) in &recs {
        write_atomic(&pkg_dir.join(name), &rr.concat()).map_err(|e| e.to_string())?;
    }
    let mut map = String::new();
    for (n, i, s, k) in &rows {
        map.push_str(&format!("{n}\t{i}\t{s}\t{k}\tlive\n"));
    }
    write_atomic(&tables_dir.join("live_map.tsv"), map.as_bytes()).map_err(|e| e.to_string())?;
    let mut ft = String::new();
    for (k, f) in &facts {
        ft.push_str(&format!("{k}\t{}\n", dumps(f, &Opts::COMPACT_SORTED)));
    }
    write_atomic(&tables_dir.join("live_facts.tsv"), ft.as_bytes()).map_err(|e| e.to_string())?;
    Ok((ok, bad))
}

/// `live_translate`: translates shaders the game used in play that its library lacks, with the tables of the game's library (`tables_dir`: `shader_map.tsv` and the others the build reads) and its
/// profile table (`game_table_dir`: `game.tsv`): a partial build of just those keys. `work` is wiped first. `cas` is the shared cache folder, if there is one. `air_emit`: emit AIR as the
/// library being extended was built (its pack.txt `air_emit` row, `ibuilder_pipeline::shaders::pack_air_emit`), never what a process-wide default says.
#[allow(clippy::too_many_arguments)]
pub fn live_translate(
    entries: &[LiveEntry],
    tables_dir: &Path,
    game_table_dir: &Path,
    game_id: &str,
    work: &Path,
    chain: &str,
    tools: &dyn ShaderTools,
    make_finisher: FinisherFactory,
    log: &(dyn Fn(&str) + Sync),
    cas: Option<&Path>,
    air_emit: bool,
) -> Result<LiveOut, String> {
    translate(
        entries,
        tables_dir,
        game_table_dir,
        game_id,
        work,
        chain,
        tools,
        make_finisher,
        log,
        cas,
        air_emit,
        None,
    )
}

/// The reflection the running game uses for `key`: the library's own, else that of a shader learned in play (`learned`: its `b-<chain>/` folder), as the host reads them
fn reflection_in_use(tables_dir: &Path, chain: &str, learned: &Path, key: &str) -> Option<Value> {
    let name = format!("{key}_b.json");
    let mut at = None;
    let img = File::open(tables_dir.join(format!("b-{chain}.img"))).ok();
    let whole = img.as_ref().is_some_and(|f| {
        walk_image(f, &mut |n, off, size| {
            at = at.or((n == name).then_some((off, size)))
        })
    });
    let raw = match (img, at.filter(|_| whole)) {
        (Some(f), Some((off, size))) => read_image_entry(&f, off, size, MAX_COVER_JSON_BYTES)?,
        _ => std::fs::read(tables_dir.join(format!("b-{chain}")).join(&name))
            .or_else(|_| std::fs::read(learned.join(&name)))
            .ok()?,
    };
    serde_json::from_slice(&ibuilder_libpack::plain(raw).ok()?).ok()
}

/// What a reflection says of its shader beside how it is drawn: where it comes from, and its side libraries, which stay the library's own when the text has none (a live translation makes no
/// pulling library)
const REFL_ASIDE: [&str; 8] = [
    "source",
    "pc_paired",
    "notes",
    "pull",
    "vin",
    "bias_depth",
    "pvm",
    "per_vertex",
];

/// The first thing `text`'s reflection says otherwise than the one the game goes on using: its buffers would then be filled for another shader
fn reflection_differs(used: &Value, text: &Value) -> Option<String> {
    let (Some(a), Some(b)) = (used.as_object(), text.as_object()) else {
        return Some("no reflection".into());
    };
    a.keys()
        .chain(b.keys())
        .filter(|k| !REFL_ASIDE.contains(&k.as_str()))
        .find(|k| a.get(*k) != b.get(*k))
        .cloned()
}

/// The Metal text of shaders the library (or the learned shaders) holds as a converted `.metallib` that Metal refused on this device: `<key>_b.metal` and its sides, for the learned folder. From
/// the bytes the running game gives, as [`live_translate`]. The game keeps the reflection it has, so the text must agree with it: a vertex shader gets the outputs its library was padded with (its
/// paired pixel shaders are not here), and a text whose reflection says otherwise is refused. One shader at a time: they are few, and each has its own padding.
#[allow(clippy::too_many_arguments)]
pub fn live_text(
    entries: &[LiveEntry],
    tables_dir: &Path,
    game_table_dir: &Path,
    game_id: &str,
    work: &Path,
    chain: &str,
    tools: &dyn ShaderTools,
    make_finisher: FinisherFactory,
    log: &(dyn Fn(&str) + Sync),
    cas: Option<&Path>,
    learned: &Path,
) -> Result<LiveOut, String> {
    let mut out = LiveOut::default();
    for e in entries {
        let Some(used) = reflection_in_use(tables_dir, chain, learned, &e.key) else {
            out.bad
                .insert(e.key.clone(), "its library has no reflection".into());
            continue;
        };
        let pads = used
            .get("vs_pad")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_u64().and_then(|n| u32::try_from(n).ok()))
            .collect();
        let one = translate(
            std::slice::from_ref(e),
            tables_dir,
            game_table_dir,
            game_id,
            work,
            chain,
            tools,
            make_finisher,
            log,
            cas,
            false,
            Some(pads),
        )?;
        out.bad.extend(one.bad);
        for (k, stage) in one.ok {
            let made: Value = one
                .files
                .get(&format!("{k}_b.json"))
                .and_then(|j| serde_json::from_slice(j).ok())
                .unwrap_or_default();
            let why = if !one.files.contains_key(&format!("{k}_b.metal")) {
                Some("the build gave no text for it".to_string())
            } else {
                reflection_differs(&used, &made)
                    .map(|field| format!("its text is not of its library's reflection ({field})"))
            };
            match why {
                Some(why) => drop(out.bad.insert(k, why)),
                None => drop(out.ok.insert(k, stage)),
            }
        }
        out.files.extend(one.files.into_iter().filter(|(n, _)| {
            n.ends_with(".metal") && out.ok.keys().any(|k| n.starts_with(k.as_str()))
        }));
    }
    Ok(out)
}

/// `pads`: the outputs a vertex shader is padded with; None: what the library's single-stage cover asks for
#[allow(clippy::too_many_arguments)]
fn translate(
    entries: &[LiveEntry],
    tables_dir: &Path,
    game_table_dir: &Path,
    game_id: &str,
    work: &Path,
    chain: &str,
    tools: &dyn ShaderTools,
    make_finisher: FinisherFactory,
    log: &(dyn Fn(&str) + Sync),
    cas: Option<&Path>,
    air_emit: bool,
    pads: Option<BTreeSet<u32>>,
) -> Result<LiveOut, String> {
    // as build(): this stage translates for the chain it implements only (the library the play reads is of the host's chain)
    if let Some(why) = ibuilder_shader::chain_mismatch(chain) {
        log(&why);
        return Err(why);
    }
    let _ = std::fs::remove_dir_all(work);
    let (pkg, tab, prof) = (work.join("pkg"), work.join("tables"), work.join("profile"));
    let gdir = prof.join(game_id);
    std::fs::create_dir_all(&gdir).map_err(|e| e.to_string())?;
    // the library's tables over the profile's own (as build_shaders_on_device lays a build's profile out)
    for d in [game_table_dir, tables_dir] {
        let rd = std::fs::read_dir(d).map_err(|e| format!("{}: {e}", d.display()))?;
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if e.path().is_file() && (n.ends_with(".tsv") || n == "game.tsv") {
                std::fs::copy(e.path(), gdir.join(&n)).map_err(|e| format!("{n}: {e}"))?;
            }
        }
    }
    let game = Game::load(&gdir)?;
    let (ok, bad) = live_package(entries, &game, &pkg, &tab)?;
    let mut out = LiveOut {
        ok,
        bad,
        files: BTreeMap::new(),
    };
    if out.ok.is_empty() {
        return Ok(out);
    }
    // the live rows replace any of the same keys (they name packages this build does not have)
    let smap = gdir.join("shader_map.tsv");
    let keep: Vec<String> = match std::fs::read_to_string(&smap) {
        Ok(t) => t
            .split_inclusive('\n')
            .filter(|ln| !{
                let c: Vec<&str> = ln.split('\t').collect();
                c.len() > 3 && out.ok.contains_key(c[3])
            })
            .map(str::to_string)
            .collect(),
        Err(_) => Vec::new(),
    };
    let mut text = keep.concat();
    text.push_str(&std::fs::read_to_string(tab.join("live_map.tsv")).map_err(|e| e.to_string())?);
    write_atomic(&smap, text.as_bytes()).map_err(|e| e.to_string())?;
    let has_live_vs = out.ok.values().any(|st| st == "vertex");
    let cover_locs = match pads {
        Some(p) if has_live_vs => p,
        None if has_live_vs => {
            single_stage_cover_locs(tables_dir, &gdir.join("shader_pairs.tsv"), chain)
        }
        _ => BTreeSet::new(),
    };
    for n in ["shader_pairs.tsv", "pso_pairs.tsv"] {
        // a pair names its partner's record, which is in no package here (the split's are gone on the phone)
        let p = gdir.join(n);
        let own = std::fs::read_to_string(&p).ok();
        if let Some(t) =
            own.or((n == "shader_pairs.tsv" && !cover_locs.is_empty()).then(String::new))
        {
            let mut kept: String = t
                .split_inclusive('\n')
                .filter(|ln| ln.starts_with('#') || !out.ok.keys().any(|k| ln.contains(k.as_str())))
                .collect();
            if n == "shader_pairs.tsv" && !cover_locs.is_empty() {
                if !kept.is_empty() && !kept.ends_with('\n') {
                    kept.push('\n');
                }
                for (k, st) in &out.ok {
                    if st == "vertex" {
                        kept.push_str(&format!("{k}\t{LIVE_COVER_KEY}\n"));
                    }
                }
            }
            write_atomic(&p, kept.as_bytes()).map_err(|e| e.to_string())?;
        }
    }
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(gdir.join("shader_facts.tsv"))
            .map_err(|e| e.to_string())?;
        f.write_all(&std::fs::read(tab.join("live_facts.tsv")).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    }
    let finisher = make_finisher(&prof, game_id)?;
    let own_cas;
    let cas_dir = match cas {
        Some(c) => c,
        None => {
            own_cas = work.join("out").join("cas");
            std::fs::create_dir_all(&own_cas).map_err(|e| e.to_string())?;
            &own_cas
        }
    };
    let mut o = BuildOptions::new(&pkg, &prof, game_id, &work.join("out"), chain, cas_dir);
    o.keys = Some(out.ok.keys().cloned().collect());
    o.jobs = out.ok.len().clamp(1, 4);
    o.tables = false;
    o.pulling = false;
    o.air_emit = air_emit;
    o.lib_pack = false; // read back below, then kept as loose files
    o.pack_limit_bytes = 0; // a few shaders: they never cut the cache a paused build goes on from (the next build bounds it)
    o.follow_stop = false; // the game is running: a Pause or Cancel of the chain that came late (after its last check) is not for the shaders the game is waiting on
    o.live_cover_locs = cover_locs;
    // Per-vertex attributes (LDTRAM, NVN2 only) on a GPU before Apple10: a vertex or mesh shader learned in play gets the mesh library the ones of its game's library have
    let nvn2 = |stage: &str| {
        entries.iter().any(|e| {
            ids::nvn2_ctl(&e.ctl) && out.ok.get(&e.key).is_some_and(|s| s.as_str() == stage)
        })
    };
    let (pv_read, pv_passed) = if o.pv_fallback && (nvn2("vertex") || nvn2("mesh") || nvn2("pixel"))
    {
        library_pv_locs(tables_dir, chain)
    } else {
        (BTreeSet::new(), BTreeSet::new())
    };
    if nvn2("vertex") || nvn2("mesh") {
        o.live_pv_locs = pv_read.union(&pv_passed).copied().collect();
    }
    let env = BuildEnv {
        tools,
        finisher: &*finisher,
        log,
        cancel: None,
    };
    let rep = build(&o, &env)?;
    let bytes = std::fs::read(&rep.image).map_err(|e| format!("{}: {e}", rep.image.display()))?;
    let img = Image::open(&bytes)?;
    for f in &img.files {
        if out.ok.keys().any(|k| f.name.starts_with(k.as_str())) {
            out.files.insert(f.name.clone(), img.bytes(f).to_vec());
        }
    }
    // a pixel shader learned in play with attributes no vertex shader of the library passes: it is drawn as before, wrong, and the log says what to do
    for k in out.ok.keys() {
        let Some(json) = out.files.get(&format!("{k}_b.json")).filter(|_| {
            ["metal", "metallib"]
                .iter()
                .any(|x| out.files.contains_key(&format!("{k}_bpv.{x}")))
        }) else {
            continue;
        };
        let plain = ibuilder_libpack::plain(json.clone()).unwrap_or_default();
        let lost: Vec<String> = locs_in(&plain, &["per_vertex"])
            .iter()
            .filter(|l| !pv_passed.contains(l))
            .map(u32::to_string)
            .collect();
        if !lost.is_empty() {
            log(&format!(
                "[RED] {k}: this pixel shader reads attribute {} as the triangle's vertices hold it, which no vertex shader of this library passes to a GPU before Apple10: its picture is wrong with them until the game's shaders are built again",
                lost.join(", ")
            ));
        }
    }
    let gone: Vec<String> = out
        .ok
        .keys()
        .filter(|k| !out.files.contains_key(&format!("{k}_b.json")))
        .cloned()
        .collect();
    for k in gone {
        out.bad.insert(k.clone(), no_library_reason(&k, &rep));
        out.ok.remove(&k);
    }
    let _ = Sha256::new();
    Ok(out)
}

/// Why the partial build of a live translation left `key` out of its library: the build's own failure (status and detail, as its log says it) when it
/// recorded one, else what it built. The device log showed only "the build wrote no library for it" (DOA, 0.0 s, three keys), with nothing to act on.
fn no_library_reason(key: &str, rep: &crate::build::BuildReport) -> String {
    const MAX: usize = 400;
    match rep.failures.iter().find(|f| f.key == key) {
        Some(f) => {
            let detail = f.detail.trim();
            let mut why = if detail.is_empty() {
                format!("the build refused it ({})", f.status)
            } else {
                format!("the build refused it ({}: {detail})", f.status)
            };
            if why.len() > MAX {
                let mut cut = MAX;
                while !why.is_char_boundary(cut) {
                    cut -= 1;
                }
                why.truncate(cut);
                why.push_str("...)");
            }
            why
        }
        None => format!(
            "the build wrote no library for it (built {} of {} shader(s), {} file(s), no failure recorded for this key)",
            rep.ok, rep.shaders, rep.files
        ),
    }
}

fn is_valid_gl_stage(stage: &str) -> bool {
    matches!(stage, "vs" | "ps" | "cs" | "gs" | "tcs" | "tes")
}

fn is_safe_chain_id(chain: &str) -> bool {
    !chain.is_empty()
        && chain.len() <= 64
        && chain
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// #15 — Persists a live-captured OpenGL shader (GLSL source or SPIR-V bytes) into the game's
/// live shader pack folder so subsequent sessions reuse it instead of re-translating on the fly.
/// Key includes `chain` so translation-chain upgrades automatically invalidate old entries.
/// Returns the deterministic `gl_<16hex>` key and whether it was newly written (`true`) or already present.
pub fn live_gl_persist(
    pack_dir: &Path,
    chain: &str,
    stage: &str,
    source_or_spirv: &[u8],
    translated_msl: &[u8],
) -> Result<(String, bool), String> {
    if !is_safe_chain_id(chain) {
        return Err(format!("live_gl_persist: invalid chain id '{chain}'"));
    }
    if !is_valid_gl_stage(stage) {
        return Err(format!("live_gl_persist: invalid stage '{stage}'"));
    }
    if source_or_spirv.is_empty() || translated_msl.is_empty() {
        return Err("live_gl_persist: empty input or translated MSL".into());
    }
    let mut h = Sha256::new();
    h.update(b"GL_LIVE_V2\0");
    h.update(chain.as_bytes());
    h.update(b"\0");
    h.update(stage.as_bytes());
    h.update(b"\0");
    h.update(source_or_spirv);
    let key: String = format!(
        "gl_{}",
        h.finalize()
            .iter()
            .take(8)
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    let gl_dir = pack_dir.join("live_gl");
    std::fs::create_dir_all(&gl_dir).map_err(|e| e.to_string())?;
    let msl_path = gl_dir.join(format!("{key}.{stage}.metal"));
    if msl_path.exists() {
        return Ok((key, false));
    }
    write_atomic(&msl_path, translated_msl).map_err(|e| e.to_string())?;
    let idx = gl_dir.join("live_gl_index.tsv");
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&idx)
            .map_err(|e| e.to_string())?;
        writeln!(f, "{key}\t{chain}\t{stage}\t{}", translated_msl.len())
            .map_err(|e| e.to_string())?;
    }
    Ok((key, true))
}

#[cfg(test)]
mod live_gl_tests {
    use super::*;

    #[test]
    fn no_library_reason_names_the_build_failure() {
        let mut rep = crate::build::BuildReport {
            ok: 0,
            shaders: 1,
            ..Default::default()
        };
        assert!(no_library_reason("aa", &rep).contains("no failure recorded"));
        rep.failures.push(crate::build::ShaderResult {
            key: "aa".into(),
            status: "xlate".into(),
            detail: "x".repeat(1000),
        });
        let why = no_library_reason("aa", &rep);
        assert!(why.starts_with("the build refused it (xlate: xxx"));
        assert!(why.len() <= 404 && why.ends_with("...)"));
    }

    #[test]
    fn live_gl_persist_is_deterministic_and_deduplicates() {
        let dir = std::env::temp_dir().join(format!("ibuilder-live-gl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (k1, fresh1) = live_gl_persist(
            &dir,
            "c154",
            "ps",
            b"#version 450\nvoid main(){}",
            b"fragment float4 main0(){return float4(1);}",
        )
        .unwrap();
        assert!(k1.starts_with("gl_"));
        assert!(fresh1);
        let (k2, fresh2) = live_gl_persist(
            &dir,
            "c154",
            "ps",
            b"#version 450\nvoid main(){}",
            b"fragment float4 main0(){return float4(1);}",
        )
        .unwrap();
        assert_eq!(k1, k2);
        assert!(!fresh2);
        // Different chain must produce a different key.
        let (k3, fresh3) = live_gl_persist(
            &dir,
            "c155",
            "ps",
            b"#version 450\nvoid main(){}",
            b"fragment float4 main0(){return float4(1);}",
        )
        .unwrap();
        assert_ne!(k1, k3);
        assert!(fresh3);
        // Path traversal stage and invalid chain rejected.
        assert!(live_gl_persist(&dir, "c154", "../evil", b"a", b"b").is_err());
        assert!(live_gl_persist(&dir, "../evil", "ps", b"a", b"b").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_package_accepts_72_byte_nvn2_control_and_builds_job() {
        let mk_nvn2 = |sph_type: u32| {
            let mut ctl = vec![0u8; ids::NVN2_KEY_CTL];
            ctl[..4].copy_from_slice(&ids::CTL_MAGIC);
            ctl[4..8].copy_from_slice(&0xc9u32.to_le_bytes());
            ctl[0x38..0x3c].copy_from_slice(&0x80u32.to_le_bytes());
            ctl[0x40..0x44].copy_from_slice(&0x80u32.to_le_bytes());
            ctl[0x44..0x48].copy_from_slice(&0x90u32.to_le_bytes());
            let mut code = vec![0u8; 0x90];
            code[..4].copy_from_slice(&((sph_type << 10) | 1).to_le_bytes());
            code[0x80..0x90].fill(0xab);
            let key = ids::skey(&ctl, &code, (0, 0));
            (key, ctl, code)
        };
        let (vkey, vctl, vcode) = mk_nvn2(1);
        let (pkey, pctl, pcode) = mk_nvn2(5);
        let mut nvn1_72 = vctl.clone();
        nvn1_72[4] = 0;

        let dir =
            std::env::temp_dir().join(format!("ibuilder-live-nvn2-72-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let game = Game {
            dir: dir.clone(),
            id: "0400208024DFE000".into(),
            rows: Vec::new(),
        };
        let entries = vec![
            LiveEntry {
                key: vkey.clone(),
                ctl: vctl.clone(),
                code: vcode.clone(),
            },
            LiveEntry {
                key: pkey.clone(),
                ctl: pctl.clone(),
                code: pcode.clone(),
            },
            LiveEntry {
                key: "1111111111111111".into(),
                ctl: vctl[..0x47].to_vec(),
                code: vcode.clone(),
            },
            LiveEntry {
                key: "2222222222222222".into(),
                ctl: nvn1_72,
                code: vcode.clone(),
            },
        ];
        let (pkg, tables) = (dir.join("pkg"), dir.join("tables"));
        let (ok, bad) = live_package(&entries, &game, &pkg, &tables).unwrap();
        assert_eq!(ok.get(&vkey).map(String::as_str), Some("vertex"));
        assert_eq!(ok.get(&pkey).map(String::as_str), Some("pixel"));
        assert_eq!(
            bad.get("1111111111111111").map(String::as_str),
            Some("control section of 71 bytes, code area of 144")
        );
        assert_eq!(
            bad.get("2222222222222222").map(String::as_str),
            Some("control section of 72 bytes, code area of 144")
        );

        // Verify the packaged 72-byte NVN2 records produce valid sm86 jobs via job_for.
        let opts = crate::jobs::XlateOpts::default();
        for (file, key, stage) in [("vs_live.bin", &vkey, "vs"), ("ps_live.bin", &pkey, "ps")] {
            let rec = std::fs::read(pkg.join(file)).unwrap();
            let job = crate::jobs::job_for(key, file, &rec, "/tmp/x.bin", None, &opts).unwrap();
            assert_eq!(job.job["stage"], stage);
            assert_eq!(job.job["arch"], "sm86");
            assert_eq!(job.code.len(), 0x80);
            assert_eq!(job.c1, vec![0xab; 0x10]);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_package_preserves_nvn2_cs_and_ms_local_memory() {
        let exit_inst = [
            0x000000000000794du64.to_le_bytes(),
            0x000fea0003800000u64.to_le_bytes(),
        ]
        .concat();

        // Full NVN2 compute control section (0xe0 bytes, as 0889 passes from the host) with +0x68 = 4752.
        let mut cs_ctl = vec![0u8; 0xe0];
        cs_ctl[0..4].copy_from_slice(&ids::CTL_MAGIC);
        cs_ctl[4..8].copy_from_slice(&0xc9u32.to_le_bytes());
        for off in [0x38usize, 0x40, 0x44] {
            cs_ctl[off..off + 4].copy_from_slice(&(exit_inst.len() as u32).to_le_bytes());
        }
        cs_ctl[0x56] = 5;
        cs_ctl[0x58..0x5c].copy_from_slice(&32u32.to_le_bytes());
        cs_ctl[0x5c..0x60].copy_from_slice(&1u32.to_le_bytes());
        cs_ctl[0x60..0x64].copy_from_slice(&1u32.to_le_bytes());
        cs_ctl[0x64..0x68].copy_from_slice(&64u32.to_le_bytes());
        cs_ctl[0x68..0x6c].copy_from_slice(&4752u32.to_le_bytes());
        let cs_key = ids::skey(&cs_ctl, &exit_inst, (0, 0));

        // Full NVN2 mesh control section + 0x80-byte SPH with words 1..3 -> 9264 B local memory.
        let mut ms_code = vec![0u8; 0x80];
        ms_code[4..8].copy_from_slice(&9200u32.to_le_bytes());
        ms_code[8..12].copy_from_slice(&32u32.to_le_bytes());
        ms_code[12..16].copy_from_slice(&1024u32.to_le_bytes());
        ms_code.extend_from_slice(&exit_inst);
        let mut ms_ctl = vec![0u8; 0xe0];
        ms_ctl[0..4].copy_from_slice(&ids::CTL_MAGIC);
        ms_ctl[4..8].copy_from_slice(&0xc9u32.to_le_bytes());
        for off in [0x38usize, 0x40, 0x44] {
            ms_ctl[off..off + 4].copy_from_slice(&(ms_code.len() as u32).to_le_bytes());
        }
        ms_ctl[0x56] = 7;
        ms_ctl[0x58..0x5a].copy_from_slice(&32u16.to_le_bytes());
        ms_ctl[0x5a..0x5c].copy_from_slice(&0x20u16.to_le_bytes());
        ms_ctl[0x60..0x62].copy_from_slice(&32u16.to_le_bytes());
        ms_ctl[0x62..0x64].copy_from_slice(&32u16.to_le_bytes());
        let ms_key = ids::skey(&ms_ctl, &ms_code, (0, 0));

        let dir =
            std::env::temp_dir().join(format!("ibuilder-live-nvn2-lmem-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let game = Game {
            dir: dir.clone(),
            id: "0400208024DFE000".into(),
            rows: Vec::new(),
        };
        let entries = vec![
            LiveEntry {
                key: cs_key.clone(),
                ctl: cs_ctl,
                code: exit_inst,
            },
            LiveEntry {
                key: ms_key.clone(),
                ctl: ms_ctl,
                code: ms_code,
            },
        ];
        let (pkg, tables) = (dir.join("pkg"), dir.join("tables"));
        let (ok, bad) = live_package(&entries, &game, &pkg, &tables).unwrap();
        assert!(bad.is_empty(), "unexpected bad entries: {bad:?}");
        assert_eq!(ok.get(&cs_key).map(String::as_str), Some("compute"));
        assert_eq!(ok.get(&ms_key).map(String::as_str), Some("mesh"));

        let facts = crate::game::load_facts(&tables.join("live_facts.tsv")).unwrap();
        let opts = crate::jobs::XlateOpts::default();
        let cs_rec = std::fs::read(pkg.join("cs_live.bin")).unwrap();
        let cs_job = crate::jobs::job_for(
            &cs_key,
            "cs_live.bin",
            &cs_rec,
            "/tmp/cs.bin",
            facts.get(&cs_key),
            &opts,
        )
        .unwrap();
        assert_eq!(cs_job.job.get("lmem"), Some(&json!(4752)));
        assert_eq!(cs_job.job.get("local"), Some(&json!([32, 1, 1])));
        assert_eq!(cs_job.job.get("shared"), Some(&json!(64)));

        let ms_rec = std::fs::read(pkg.join("ms_live.bin")).unwrap();
        let ms_job =
            crate::jobs::job_for(&ms_key, "ms_live.bin", &ms_rec, "/tmp/ms.bin", None, &opts)
                .unwrap();
        assert_eq!(ms_job.job.get("lmem"), Some(&json!(9264)));
        assert_eq!(ms_job.job.get("stage"), Some(&json!("cs")));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
