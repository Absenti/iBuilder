//! The rewriter's state and driver: the top-level program of `patch_nso.py` as `rewrite()`.
//!
//! Python's module-level globals live in [`Rw`]; the phases keep the order of the Python source (the order matters:
//! the image is read after earlier phases changed it, stats and log lines come out in that order).

use crate::detect::{
    fps_target, game_quality, monolith, monolith_region, re_engine_region, snowdrop, ue_cvar,
    ue_fixed_rate, ue_malloc, ue_region, ue_ring, unity_bucket, unity_fps,
};
use crate::matching::{self, Outcome, hex, unhex};
use crate::patches;
use crate::{Fail, Res, hx};
use ibuilder_a64::asm::{self, NOP};
use ibuilder_a64::bits::rd32;
use ibuilder_a64::cs::Ins;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

pub const KEY_K18: u32 = 0;
pub const KEY_KTLS: u32 = 1;
pub const KEY_KTLR: u32 = 2;
pub const KEY_KGATE: u32 = 3;

pub const OBS_UE_MALLOC: i64 = 21;
pub const OBS_REGION_ASK: i64 = 22;
pub const OBS_REGION_GOT: i64 = 23;
pub const OBS_REGION_FREE: i64 = 24;
pub const OBS_STDALLOC_INIT: i64 = 25;
pub const OBS_UE_REGION: i64 = 26;
pub const OBS_SNOWDROP_POOLS: i64 = 27;
pub const OBS_SNOWDROP_PAGES: i64 = 28;
pub const OBS_MONOLITH_REGION: i64 = 29;
pub const OBS_RE_ENGINE_REGION: i64 = 30;

/// Switches of the Python driver (environment variables there)
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// `DM_REWRITE_J`: the worker count the CALLER builds its rayon pool with (0 = all cores). `rewrite` does not read it: it runs
    /// on the rayon pool it is called in (`pool.install`), and that pool's size selects the 1-worker or the parallel paths
    pub workers: usize,
    /// `DM_PATCH_FRONT`: size of the patch area in front of the base (only set by the re-run)
    pub patch_front: Option<u64>,
    /// `DM_GAME`: the selected game profile (base game title ID or a path)
    pub game: Option<String>,
    /// the engine's `dm/games` folder (for `game.tsv`), and `DM_GAMES_DIR`
    pub games_dirs: Vec<PathBuf>,
    /// `DM_SPIN_LIST`: print every spin wait found
    pub spin_list: bool,
    /// the engine's `dm/tools` folder: only to write `build_src.sha256` (hashes of the Python sources)
    pub py_tools: Option<PathBuf>,
    /// leave out the 16 KB relayout (`layout`, nxnative mod_layout.py): only for comparisons with a Python oracle made before it (the pinned engine's `patch_nso.py`)
    /// on synthetic modules whose data shares the code's 16 KB page; the real modules of the games seen so far are not moved anyway. Default: the relayout runs
    pub no_relayout: bool,
    /// opt-in Apple Silicon optimizations (e.g. ARMv8.0 LL/SC -> ARMv8.1 LSE atomic promotion).
    /// Default false so standard outputs remain byte-identical to the Python oracle.
    pub apple_silicon_turbo: bool,
    /// opt-in widescreen aspect ratio target (e.g. `16.0 / 10.0`, `21.0 / 9.0`) to patch
    /// code-referenced `16:9` / `9:16` constants in `main`.
    pub target_aspect: Option<f64>,
    /// Original unpatched NSO file when an ExeFS mod (IPS / `.pchtxt`) patched the input module:
    /// used to classify inline mod data in `.text` (`exefs_mod::data_ranges_from_diff`) so the rewriter leaves it intact.
    pub exefs_orig: Option<PathBuf>,
    /// Precomputed inline-data ranges in `.text` from ExeFS mods (`EXEFS_DATA_RANGES`).
    pub exefs_data_ranges: Vec<(i64, i64)>,
    /// Optional Atmosphère cheat file (`.txt`) to bake into `main` as NZCV-preserving trampolines.
    pub cheat_file: Option<PathBuf>,
    /// Optional directory of Atmosphère cheat files (`<build_id_16>.txt`) to resolve for `main`.
    pub cheat_dir: Option<PathBuf>,
}

/// `(offset, original bytes hex, new bytes hex, reason)` of a cut applied to the image
#[derive(Debug, Clone)]
pub struct CutRow {
    pub off: i64,
    pub old: String,
    pub new: String,
    pub why: String,
}

/// `(offset, observation number, original word hex, reason)` of an observation gate
#[derive(Debug, Clone)]
pub struct ObsRow {
    pub off: i64,
    pub number: i64,
    pub word: String,
    pub why: String,
}

#[derive(Debug, Clone)]
pub struct Gate {
    pub ret: i64,
    pub kind: &'static str,
    pub arg: i64,
    pub orig: i64,
}

/// What the linear scan found at a word (`kinds` of the Python)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Svc(u32),
    TpidrR,
    TpidrW,
    TpidrroR,
    Cntpct(u32),
    Cntvct(u32),
    Ctr(u32),
    SpAlign(u32),
    X18,
}

impl Kind {
    pub fn name(&self) -> &'static str {
        match self {
            Kind::Svc(_) => "svc",
            Kind::TpidrR => "tpidr_r",
            Kind::TpidrW => "tpidr_w",
            Kind::TpidrroR => "tpidrro_r",
            Kind::Cntpct(_) => "cntpct",
            Kind::Cntvct(_) => "cntvct",
            Kind::Ctr(_) => "ctr",
            Kind::SpAlign(_) => "sp_align",
            Kind::X18 => "x18",
        }
    }
}

/// The module image with a record of what was changed in the text: Python keeps `ORIG_TEXT`, a full copy; here only
/// the original word of each changed text word is kept.
pub struct Img {
    pub b: Vec<u8>,
    text_end: usize,
    orig: HashMap<usize, u32>,
}

impl Img {
    pub fn new(b: Vec<u8>, text_end: usize) -> Img {
        Img {
            b,
            text_end,
            orig: HashMap::new(),
        }
    }
    /// `Img::new` of an image whose text was already changed (the relayout's adrp / adr / literal words): `pre` is the text before, `ORIG_TEXT`
    pub fn with_orig_text(b: Vec<u8>, text_end: usize, pre: Option<&[u8]>) -> Img {
        let mut img = Img::new(b, text_end);
        if let Some(pre) = pre {
            let mut a = 0;
            while a + 4 <= text_end.min(pre.len()) {
                let was = rd32(pre, a);
                if was != rd32(&img.b, a) {
                    img.orig.insert(a, was);
                }
                a += 4;
            }
        }
        img
    }
    #[inline]
    pub fn w(&self, off: i64) -> u32 {
        rd32(&self.b, off as usize)
    }
    /// the word `ORIG_TEXT` holds (the text before any cut or site)
    pub fn orig_word(&self, off: i64) -> u32 {
        self.orig
            .get(&(off as usize))
            .copied()
            .unwrap_or_else(|| self.w(off))
    }
    /// `f` reads the image as the file has it: the changed text words are put back while it runs
    pub fn with_orig<R>(&mut self, f: impl FnOnce(&[u8]) -> R) -> R {
        self.swap_orig();
        let r = f(&self.b);
        self.swap_orig();
        r
    }
    fn swap_orig(&mut self) {
        for (&a, w) in &mut self.orig {
            let now = rd32(&self.b, a);
            self.b[a..a + 4].copy_from_slice(&w.to_le_bytes());
            *w = now;
        }
    }
    fn log(&mut self, off: usize) {
        let a = off & !3;
        if a + 4 <= self.text_end && !self.orig.contains_key(&a) {
            let v = rd32(&self.b, a);
            self.orig.insert(a, v);
        }
    }
    pub fn set(&mut self, off: i64, w: u32) {
        let o = off as usize;
        self.log(o);
        self.b[o..o + 4].copy_from_slice(&w.to_le_bytes());
    }
    pub fn set_bytes(&mut self, off: i64, bytes: &[u8]) {
        let o = off as usize;
        let mut a = o & !3;
        while a < o + bytes.len() {
            self.log(a);
            a += 4;
        }
        self.b[o..o + bytes.len()].copy_from_slice(bytes);
    }
    /// text words whose current value differs from the original: (offset, original, current), ascending
    pub fn changed(&self) -> Vec<(usize, u32, u32)> {
        let mut v: Vec<(usize, u32, u32)> = self
            .orig
            .iter()
            .map(|(&a, &o)| (a, o, rd32(&self.b, a)))
            .filter(|&(_, o, c)| o != c)
            .collect();
        v.sort();
        v
    }
}

/// A Python dict keyed by address that keeps insertion order
#[derive(Debug, Clone)]
pub struct OrdMap<V> {
    pub items: Vec<(i64, V)>,
    idx: HashMap<i64, usize>,
}
impl<V> Default for OrdMap<V> {
    fn default() -> Self {
        OrdMap {
            items: Vec::new(),
            idx: HashMap::new(),
        }
    }
}
impl<V> OrdMap<V> {
    pub fn insert(&mut self, k: i64, v: V) {
        match self.idx.get(&k) {
            Some(&i) => self.items[i].1 = v,
            None => {
                self.idx.insert(k, self.items.len());
                self.items.push((k, v));
            }
        }
    }
    pub fn get(&self, k: i64) -> Option<&V> {
        self.idx.get(&k).map(|&i| &self.items[i].1)
    }
    pub fn contains(&self, k: i64) -> bool {
        self.idx.contains_key(&k)
    }
    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.items.iter().map(|x| &x.1)
    }
    pub fn len(&self) -> usize {
        self.items.len()
    }
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// Files and log of one rewrite (`<name>.*` of the Python)
pub struct Rewritten {
    pub name: String,
    /// text + ro + data (+ bss and key page unless FAR), as `IMG`
    pub image: Vec<u8>,
    /// the file is `image`, zeros up to `pad_to`, then `patch`
    pub pad_to: usize,
    pub patch: Vec<u8>,
    pub fixups: String,
    pub gates: String,
    pub sites: String,
    pub cuts: String,
    pub changed: String,
    pub obs: String,
    pub match_tsv: Option<String>,
    pub cheat_trampolines: Option<String>,
    pub build_src: Option<String>,
    /// the lines the Python prints, the last being the stats line
    pub log: Vec<String>,
}

impl Rewritten {
    /// the bytes of `<name>.patched.bin`
    pub fn write_patched(&self, w: &mut impl std::io::Write) -> std::io::Result<()> {
        w.write_all(&self.image)?;
        let zeros = vec![0u8; 1 << 16];
        let mut left = self.pad_to - self.image.len();
        while left > 0 {
            let n = left.min(zeros.len());
            w.write_all(&zeros[..n])?;
            left -= n;
        }
        w.write_all(&self.patch)
    }
}

/// The rewriter's global state.
pub struct Rw<'o> {
    pub opts: &'o Options,
    pub name: String,
    pub build_id: String,
    pub text_end: i64,
    pub ro_off: i64,
    pub data_off: i64,
    pub bss: i64,
    /// `DATA_END`: the image as the module has it (after the relayout) plus its bss
    pub data_end: i64,
    pub img: Img,
    // layout
    pub far: bool,
    pub front: i64,
    pub big_text: bool,
    pub two: bool,
    pub back_min: i64,
    pub gap: bool,
    pub split: Option<i64>,
    pub key_page_off: i64,
    pub image_size: i64,
    pub patch_off: i64,
    pub back_off: i64,
    pub file_image_len: i64,
    pub cuts: Vec<CutRow>,
    pub obs: Vec<ObsRow>,
    // emitter
    pub patch_front: Vec<u8>,
    pub patch_back: Vec<u8>,
    pub in_back: bool,
    pub fix: usize,
    pub gates: Vec<Gate>,
    pub stats: Vec<(&'static str, u64)>,
    pub log: Vec<String>,
    // hops
    pub holes: Option<Vec<i64>>,
    pub hops: Vec<(i64, Vec<i64>)>,
    // text structure
    pub starts: Vec<i64>,
    pub data_blocks: Vec<(i64, i64)>,
    pub exefs_data_ranges: Vec<(i64, i64)>,
    pub code_ranges: Vec<(i64, i64)>,
    // analysis results
    pub kinds: Vec<(i64, Kind)>,
    pub done: HashSet<i64>,
    pub windows: Vec<Vec<Ins>>,
    pub split_windows: Vec<(Vec<Ins>, Vec<Ins>)>,
    pub retries: Vec<Vec<(Vec<Ins>, Option<i64>)>>,
    pub jumps: OrdMap<(i64, i64)>,
    pub tabjumps: OrdMap<Vec<i64>>,
    pub tailcalls: HashSet<i64>,
    /// conditional selects with an x18 source that get the stack-free rewrite (`selects` of `patch_nso.py`, engine patch 0409): address -> (what `select_x18` found, the dead temporary)
    pub selects: HashMap<i64, (crate::select::SelectArgs, u32)>,
    pub ordered: HashSet<i64>,
    // detector results (the fixups table)
    pub ue_cvars: Vec<(String, i64)>,
    pub fps_target: Option<(i64, i64)>,
    /// the target frame rate is a float (`FPS_TARGET_F32`: `fps_target.find_float` or `lanoire_clock` found it)
    pub fps_target_f32: bool,
    /// L.A. Noire render-skip flag (`LANOIRE_RENDER_SKIP`)
    pub lanoire_render_skip: Option<i64>,
    /// Level-5 live frame interval byte (`FPS_INTERVAL_U8`)
    pub fps_interval_u8: Option<i64>,
    /// FromSoftware CSFlipper frame-time table `(table_off, count)`
    pub fromsoft_flipper: Option<(i64, i64)>,
    /// Next Level Games 33.333332f ms limiter constant (`NLG_LIMIT_MS`)
    pub nlg_limit_ms: Option<i64>,
    /// Criterion timing `(mode_off, step_ptr, ticks_off)`
    pub criterion_timing: Option<(i64, i64, i64)>,
    /// CryEngine's `sys_MaxFPS` global and Saber's shortest render-thread frame (`CRY_MAXFPS`, `CRY_RENDER_PERIOD`)
    pub cryengine_fps: Option<(i64, Option<i64>)>,
    /// Liquid Engine render-limit immediate loads `(site0, site1)` (`LIQUID_RENDER_PERIOD`)
    pub liquid_sites: Option<(i64, i64)>,
    /// Level-5 startup frame interval `(load_off, interval_va)` (`FPS_STARTUP_INTERVAL`)
    pub level5_startup: Option<(i64, i64)>,
    pub monolith_interval: Option<i64>,
    pub ue_fixed: Option<(i64, i64, u32)>,
    pub unity: unity_fps::UnityFps,
    /// what « Qualité du jeu » may raise (`GAME_QUALITY`, `UE_Q:`, `UNITY_Q:`): read by the engine only when the player turns it on
    pub quality: game_quality::Quality,
    /// « Format large » (`Options::target_aspect`): the header lines of what it changed, none when it is off or found nothing
    pub wide: String,
    pub ue_malloc: Option<ue_malloc::Found>,
    pub ue3_malloc: Option<ue_malloc::Ue3Found>,
    pub ue_region: Option<(i64, u32, Option<i64>)>,
    /// the engine region's reservation bl (`UE_REGION_CALL`): fixups UE_REGION_RET is its return address
    pub ue_region_call: Option<i64>,
    /// Snowdrop's three-pool allocator sites (`OBS_SNOWDROP_POOLS`, `OBS_SNOWDROP_PAGES`)
    pub snowdrop_sites: Option<snowdrop::Sites>,
    /// Monolith's 60 GiB allocator wrapper `(offset, call_count)` (`OBS_MONOLITH_REGION`)
    pub monolith_region: Option<(i64, u32)>,
    /// Switch 2 RE Engine 32 GiB VA + 16 GiB GPU budget sites (`OBS_RE_ENGINE_REGION`)
    pub re_engine_region: Option<re_engine_region::ReEngineSites>,
    // frame step / stubs
    pub fs_state_off: i64,
    pub step_max: i64,
    /// the frame step stubs only read the state page's settings (`ctx.no_step`): fixups NO_FRAME_STEP
    pub no_step: bool,
    pub render_scale: i64,
    pub fs_capabilities: Vec<String>,
    /// the function a MATCH_FRAME_STEP rule matched (`FS_MATCH`)
    pub fs_match: Option<crate::stubs::FsMatch>,
    /// the function a MATCH_STUBS rule matched (`STUB_MATCH`)
    pub stub_matches: Vec<crate::stubs::FsMatch>,
    /// the shared (sdk_patches.py / engine_patches.py) MATCH_STUBS groups that matched (`SHARED_STUB_MATCHES`)
    pub shared_stub_matches: Vec<crate::stubs::FsMatch>,
    pub native_fps_blocked: bool,
    pub match_tsv: Option<String>,
    /// 16 KB writable cheat state page offset (`CHEAT_STATE_OFF`) when cheats are baked into `main`
    pub cheat_state_off: i64,
    /// Serialized `cheat_trampolines.tsv` when cheats were analyzed/baked for `main`
    pub cheat_trampolines: Option<String>,
    /// Resolved cheat file path for `main` (populated in `apply_patches`, baked after `scan::run`)
    pub cheat_path: Option<PathBuf>,
    /// the applied cuts that exist only to fit an iPhone's alias region (`ALIAS_APPLIED`): (offset, old, new), fixups ALIAS_CUT rows
    pub alias_applied: Vec<(i64, String, String)>,
    /// runtime-selectable 60 fps cuts (`FPS_CUTS`): compiled into patch-area trampolines reading `TIMING_PAGE` (`FPS_CUT_MODE`)
    pub fps_cuts: Vec<CutRow>,
    // spin waits: (head, back-edges that enter the copy, instructions) and the text words they cover
    pub spin_sites: Vec<(i64, Vec<i64>, usize)>,
    pub spin_words: Vec<i64>,
}

impl<'o> Rw<'o> {
    pub fn stat(&mut self, k: &'static str) {
        match self.stats.iter_mut().find(|(n, _)| *n == k) {
            Some(e) => e.1 += 1,
            None => self.stats.push((k, 1)),
        }
    }
    pub fn say(&mut self, s: impl Into<String>) {
        self.log.push(s.into());
    }
    /// `use_area(a)`: emit what follows into the patch area that reaches the code at offset a
    pub fn use_area(&mut self, a: i64) {
        self.in_back = self.two && a >= self.split.unwrap();
    }
    pub fn patch_base(&self) -> i64 {
        if self.in_back {
            self.back_off
        } else {
            self.patch_off
        }
    }
    pub fn patch_len(&self) -> usize {
        if self.in_back {
            self.patch_back.len()
        } else {
            self.patch_front.len()
        }
    }
    pub fn here(&self) -> i64 {
        self.patch_base() + self.patch_len() as i64
    }
    pub fn emit(&mut self, w: u32) {
        let p = if self.in_back {
            &mut self.patch_back
        } else {
            &mut self.patch_front
        };
        p.extend_from_slice(&w.to_le_bytes());
    }
    pub fn kind_at(&self, a: i64) -> Option<Kind> {
        self.kinds
            .binary_search_by_key(&a, |k| k.0)
            .ok()
            .map(|i| self.kinds[i].1)
    }
    pub fn in_window(&self, off: i64) -> bool {
        self.windows
            .iter()
            .any(|w| w[0].address <= off && off < w.last().unwrap().address + 4)
            || self.split_windows.iter().any(|(s1, s2)| {
                (s1[0].address <= off && off < s1.last().unwrap().address + 4)
                    || (s2[0].address <= off && off < s2.last().unwrap().address + 4)
            })
    }

    // ---- hops: branches beyond a b's reach ----
    const REACH: i64 = (1 << 27) - 4;

    fn hop_holes(&self) -> Vec<i64> {
        // the padding words that may hold a hop, in address order (the text as the file has it)
        let mut out = Vec::new();
        for &s in &self.starts {
            if s < 8 || s & 15 != 0 {
                continue;
            }
            #[allow(clippy::manual_isolate_lowest_one)]
            // `s & -s` mirrors the Python source; same bits as isolate_lowest_one
            let align = s & -s;
            let mut k = s;
            while k - 4 >= 0 && matches!(self.img.orig_word(k - 4), 0 | 0xD503201F) {
                k -= 4;
            }
            if k == s || s - k >= align || k < 4 {
                continue;
            }
            let p = self.img.orig_word(k - 4);
            if !(p & 0xFC000000 == 0x14000000
                || matches!(p & 0xFFFFFC1F, 0xD61F0000 | 0xD65F0000)
                || p & 0xFFE0001F == 0xD4200000)
            {
                continue;
            }
            if self.data_blocks.iter().any(|&(a, b)| a < s && k < b) {
                continue;
            }
            out.extend((k..s).step_by(4));
        }
        out
    }

    /// Split the sites in the branch gap (`SPLIT..BACK_MIN`) between `patch_front` and `patch_back`
    /// in proportion to the hop padding words each side can reach (`patch_nso.py` `if GAP:`).
    pub(crate) fn balance_gap_split(&mut self) {
        if !self.gap {
            return;
        }
        let Some(split) = self.split else {
            return;
        };
        let holes = self.hop_holes();
        let front_holes = holes.partition_point(|&x| x <= self.patch_off + Self::REACH);
        let back_holes = holes.len() - holes.partition_point(|&x| x < self.back_min - 0x100000);
        let mut gap_sites: Vec<i64> = self
            .windows
            .iter()
            .map(|w| w[0].address)
            .chain(self.retries.iter().map(|p| p[0].0[0].address))
            .chain(
                self.kinds
                    .iter()
                    .filter(|(a, _)| !self.done.contains(a))
                    .map(|&(a, _)| a),
            )
            .filter(|&a| split <= a && a < self.back_min)
            .collect();
        gap_sites.sort_unstable();
        if !gap_sites.is_empty() && front_holes > 0 {
            let total = front_holes + back_holes;
            let toward_front =
                ((gap_sites.len() as u128 * front_holes as u128) / total as u128) as usize;
            let new_split = if toward_front < gap_sites.len() {
                gap_sites[toward_front]
            } else {
                self.back_min
            };
            self.split = Some(new_split);
            self.say(format!(
                "{}: {} sites in the branch gap, split at {} ({} front and {} back padding words)",
                self.name,
                gap_sites.len(),
                hx(new_split),
                front_holes,
                back_holes
            ));
        }
        self.holes = Some(holes);
    }

    /// `reach_via(frm, to)`: `to` when a b at `frm` reaches it, else a hop that does (and that reaches `to`)
    pub fn reach_via(&mut self, frm: i64, to: i64) -> Res<i64> {
        const REACH: i64 = Rw::REACH;
        if -REACH - 4 <= to - frm && to - frm <= REACH {
            return Ok(to);
        }
        if let Some((_, hs)) = self.hops.iter().find(|(t, _)| *t == to) {
            for &h in hs {
                if (h - frm).abs() <= REACH {
                    return Ok(h);
                }
            }
        }
        if self.holes.is_none() {
            self.holes = Some(self.hop_holes());
        }
        let (lo, hi) = (frm.max(to) - REACH, frm.min(to) + REACH);
        let holes = self.holes.as_mut().unwrap();
        let i = holes.partition_point(|&x| x < lo);
        if !(i < holes.len() && holes[i] <= hi) {
            return Err(Fail::new(format!(
                "no padding word for a hop from {} to {} (between {} and {})",
                hx(frm),
                hx(to),
                hx(lo),
                hx(hi)
            )));
        }
        let h = holes.remove(i);
        if self.img.w(h) != self.img.orig_word(h) {
            return Err(Fail::new(format!(
                "hop {h:#x} was written by something else"
            )));
        }
        let w = asm::b(h, to)?;
        self.img.set(h, w);
        match self.hops.iter_mut().find(|(t, _)| *t == to) {
            Some((_, v)) => v.push(h),
            None => self.hops.push((to, vec![h])),
        }
        self.stat("hop");
        Ok(h)
    }

    /// `BX(frm, to)`: a `b` from frm to `to`, through a hop when it does not reach
    pub fn bx(&mut self, frm: i64, to: i64) -> Res<u32> {
        let t = self.reach_via(frm, to)?;
        Ok(asm::b(frm, t)?)
    }

    pub fn put_branch(&mut self, at: i64, to: i64) -> Res<()> {
        let w = self.bx(at, to)?;
        self.img.set(at, w);
        Ok(())
    }

    // ---- emission helpers ----
    pub fn emit_key_addr(&mut self, reg: u32, kind: u32) -> Res<()> {
        self.fix += 1;
        let w = asm::adrp(reg, self.here(), self.key_page_off)?;
        self.emit(w);
        self.emit(asm::ldrx(reg, reg, kind));
        Ok(())
    }
    pub fn emit_slot_addr(&mut self, base: u32, key_reg: u32, kind: u32) -> Res<()> {
        self.emit_key_addr(key_reg, kind)?;
        self.emit(asm::addr(base, base, key_reg));
        Ok(())
    }
    /// `emit(BX(here(), to))`
    pub fn emit_bx(&mut self, to: i64) -> Res<()> {
        let w = self.bx(self.here(), to)?;
        self.emit(w);
        Ok(())
    }
    pub fn emit_gate_call(&mut self) -> Res<()> {
        self.emit(asm::mrs_tpidrro(30));
        self.emit_slot_addr(30, 29, KEY_KGATE)?;
        self.emit(asm::ldrx(30, 30, 0));
        self.emit(asm::ldrx(29, 31, 0));
        Ok(())
    }
}

fn pyhex_list(v: &[i64]) -> String {
    v.iter()
        .map(|x| format!("{x:#x}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn align_up(v: i64, a: i64) -> i64 {
    (v + a - 1) & !(a - 1)
}

/// `patch_nso.py <module file> <output dir> <name>` for a module already read into memory. A request for a bigger patch
/// area in front of the module (the Python's re-exec) comes back as `Err(Fail { rerun_front: Some(n), .. })`:
/// call again with `Options::patch_front = Some(n)` (see [`rewrite`], which loops).
pub fn rewrite_once(file: &[u8], file_name: &str, name: &str, opts: &Options) -> Res<Rewritten> {
    let module =
        ibuilder_nso::load(file, file_name).map_err(|e| Fail::new(format!("[RED] {}", e.0)))?;
    // Classify inline data written by ExeFS mods in `.text` before relayout (`exefs_patch.code_words` / `EXEFS_DATA_RANGES`)
    let mut exefs_data_ranges = opts.exefs_data_ranges.clone();
    if let Some(orig_path) = &opts.exefs_orig
        && let Ok(orig_bytes) = std::fs::read(orig_path)
    {
        let orig_name = orig_path.to_string_lossy();
        if let Ok(orig_mod) = ibuilder_nso::load(&orig_bytes, &orig_name) {
            let extra = crate::exefs_mod::data_ranges_from_diff(
                &module.image,
                &orig_mod.image,
                module.text_end() as usize,
            );
            exefs_data_ranges = crate::exefs_mod::merge_data_blocks(exefs_data_ranges, &extra);
        }
    }
    // Horizon maps modules at 4 KB, Apple hosts at 16 KB (W^X / signed __TEXT): writable data that would share the code's 16 KB page moves up by whole 4 KB
    // pages (`layout`, nxnative mod_layout.py). `ORIG_TEXT` is the text as the file has it, before the move: the words it changes count as changed
    let pre_text = (!opts.no_relayout
        && crate::layout::shift_needed(module.text_end() as u64, module.segments[2].0 as u64) != 0)
        .then(|| module.image[..module.text_end() as usize].to_vec());
    let (module, _relayout, relayout_notes) = if opts.no_relayout {
        (module, 0, Vec::new())
    } else {
        crate::layout::relayout_module_with_data_blocks(module, &exefs_data_ranges)
            .map_err(|e| Fail::new(format!("[RED] {name}: {e}")))?
    };
    let bss = module.bss as i64;
    let text_end = module.text_end() as i64;
    let (ro_off, data_off) = (module.segments[1].0 as i64, module.segments[2].0 as i64);
    let image_len = module.image.len() as i64;
    let build_id = hex(&module.build_id[..0x10]);
    // Every jump between the patch area and the code is a B (±128 MB). A patch area appended after the image (with bss)
    // cannot reach the code when it would start beyond 112 MB: it then sits FRONT bytes before the module base.
    let near_patch_off = align_up(align_up(image_len + bss, 0x4000) + 0x4000, 0x10000);
    let far = near_patch_off > 0x7000000;
    let mut front: i64 = 0x2000000;
    let big_text = far && text_end + front > 0x8000000 - 0x10000;
    let two = big_text && text_end > 0x8000000 - 0x10000;
    let (mut back_min, mut gap) = (0i64, false);
    let env_front = opts.patch_front.unwrap_or(0) as i64;
    if two {
        back_min =
            align_up(align_up(image_len + bss, 0x4000) + 0x8000, 0x10000) - 0x8000000 + 0x100000;
        gap = back_min >= 0x8000000 - 0x200000;
        front = if env_front != 0 {
            env_front
        } else if gap {
            0x1000000
        } else {
            0x1000000.min((0x8000000 - 0x100000 - back_min) & !0xFFFF)
        };
    } else if big_text {
        front = if env_front != 0 {
            env_front
        } else {
            (0x8000000 - 0x10000 - text_end) & !0xFFFF
        };
    }
    let split = if two {
        Some(if gap {
            0x8000000 - front - 0x100000
        } else {
            (0x8000000 - front - 0x100000).max(back_min)
        })
    } else {
        None
    };

    let mut image = module.image;
    if !far {
        image.resize(image.len() + bss as usize, 0);
    }
    let (key_page_off, image_size, patch_off, back_off, file_image_len);
    if far {
        file_image_len = align_up(image.len() as i64, 0x4000);
        key_page_off = align_up(image.len() as i64 + bss, 0x4000);
        image_size = key_page_off + 0x4000;
        patch_off = -front;
        back_off = if two {
            align_up(key_page_off + 0x8000, 0x10000)
        } else {
            0
        };
        if two && back_off - 0x8000000 + 0x100000 != back_min {
            return Err(Fail::new("BACK_MIN and BACK_OFF disagree"));
        }
    } else {
        key_page_off = align_up(image.len() as i64, 0x4000);
        image.resize(image.len() + 0x4000, 0);
        patch_off = align_up(image.len() as i64, 0x10000);
        image_size = 0;
        back_off = 0;
        file_image_len = 0;
    }
    let mut rw = Rw {
        opts,
        name: name.to_string(),
        build_id,
        text_end,
        ro_off,
        data_off,
        bss,
        data_end: image_len + bss,
        img: Img::with_orig_text(image, text_end as usize, pre_text.as_deref()),
        far,
        front,
        big_text,
        two,
        back_min,
        gap,
        split,
        key_page_off,
        image_size,
        patch_off,
        back_off,
        file_image_len,
        cuts: Vec::new(),
        obs: Vec::new(),
        patch_front: Vec::new(),
        patch_back: Vec::new(),
        in_back: false,
        fix: 0,
        gates: Vec::new(),
        stats: Vec::new(),
        log: Vec::new(),
        holes: None,
        hops: Vec::new(),
        starts: Vec::new(),
        data_blocks: Vec::new(),
        exefs_data_ranges,
        code_ranges: Vec::new(),
        kinds: Vec::new(),
        done: HashSet::new(),
        windows: Vec::new(),
        split_windows: Vec::new(),
        retries: Vec::new(),
        jumps: OrdMap::default(),
        tabjumps: OrdMap::default(),
        tailcalls: HashSet::new(),
        selects: HashMap::new(),
        ordered: HashSet::new(),
        ue_cvars: Vec::new(),
        fps_target: None,
        fps_target_f32: false,
        lanoire_render_skip: None,
        fps_interval_u8: None,
        fromsoft_flipper: None,
        nlg_limit_ms: None,
        criterion_timing: None,
        cryengine_fps: None,
        liquid_sites: None,
        level5_startup: None,
        monolith_interval: None,
        ue_fixed: None,
        unity: unity_fps::UnityFps::default(),
        quality: Default::default(),
        wide: String::new(),
        ue_malloc: None,
        ue3_malloc: None,
        ue_region: None,
        ue_region_call: None,
        snowdrop_sites: None,
        monolith_region: None,
        re_engine_region: None,
        fs_state_off: 0,
        step_max: 0,
        no_step: false,
        render_scale: 0,
        fs_capabilities: Vec::new(),
        fs_match: None,
        stub_matches: Vec::new(),
        shared_stub_matches: Vec::new(),
        native_fps_blocked: false,
        match_tsv: None,
        cheat_state_off: 0,
        cheat_trampolines: None,
        cheat_path: None,
        alias_applied: Vec::new(),
        fps_cuts: Vec::new(),
        spin_sites: Vec::new(),
        spin_words: Vec::new(),
    };
    if !relayout_notes.is_empty() {
        rw.say(format!("{name}: {}", relayout_notes.join("; ")));
    }
    rw.run()?;
    rw.finish()
}

/// `rewrite_once`, run again with the patch area size it asks for (the driver loop that replaces `os.execve`)
pub fn rewrite(file: &[u8], file_name: &str, name: &str, opts: &Options) -> Res<Rewritten> {
    let mut o = opts.clone();
    let mut log_prefix: Vec<String> = Vec::new();
    for _ in 0..3 {
        match rewrite_once(file, file_name, name, &o) {
            Ok(mut r) => {
                if !log_prefix.is_empty() {
                    log_prefix.append(&mut r.log);
                    r.log = log_prefix;
                }
                return Ok(r);
            }
            Err(Fail {
                rerun_front: Some(n),
                msg,
            }) => {
                // the Python prints this line before it re-executes itself (its earlier output stays in the log)
                log_prefix.push(msg);
                o.patch_front = Some(n);
            }
            Err(e) => return Err(e),
        }
    }
    Err(Fail::new(
        "patch_nso asked to be re-executed more than twice",
    ))
}

impl Rw<'_> {
    /// The phases of `patch_nso.py` up to the output files, in order.
    fn run(&mut self) -> Res<()> {
        let name_is_main = self.name == "main";
        crate::mark("start");
        self.original_cuts()?;
        crate::mark("cuts/match");
        // Key page indices are fixed; the key page content is written by the loader as "actual key number × 8".

        // ---- Unreal console variables, target frame rate, Monolith, Unity FPS (read-only detectors run in parallel) ----
        let n = self.name.clone();
        let (ue_cvar_res, fps_res, mono_res, unity_res, quality_res, malloc_res) = {
            let img_b = &self.img.b;
            let (te, ro, da, de) = (self.text_end, self.ro_off, self.data_off, self.data_end);
            let mut r_cvar = None;
            let mut r_fps = None;
            let mut r_mono = None;
            let mut r_unity = None;
            let mut r_quality = None;
            let mut r_malloc = None;
            rayon::scope(|s| {
                if name_is_main {
                    s.spawn(|_| r_cvar = Some(ue_cvar::find_all(img_b, te, ro, da)));
                    s.spawn(|_| {
                        let (la, la_why) = fps_target::lanoire_clock(img_b, te, da, de);
                        if !la_why.is_empty() {
                            let (g, f, skip) = match la {
                                Some((c, fl, sk)) => (Some(c), Some(fl), Some(sk)),
                                None => (None, None, None),
                            };
                            r_fps = Some((g, f, g.is_some(), la_why, skip));
                        } else {
                            let (mut g, mut f, mut why) = fps_target::find_float(img_b, te, da, de);
                            let f32_flag = g.is_some();
                            if why.is_empty() {
                                (g, f, why) = fps_target::find(img_b, te, ro, da);
                            }
                            r_fps = Some((g, f, f32_flag, why, None));
                        }
                    });
                    s.spawn(|_| r_mono = Some(monolith::find(img_b, te, ro, da)));
                    s.spawn(|_| r_unity = Some(unity_fps::find_fps(img_b, te, ro, da)));
                    s.spawn(|_| r_quality = Some(game_quality::find_unreal(img_b, te, ro, da)));
                }
                s.spawn(|_| r_malloc = Some(ue_malloc::find_malloc(img_b, te, ro, da, de)));
            });
            (r_cvar, r_fps, r_mono, r_unity, r_quality, r_malloc.unwrap())
        };
        if name_is_main {
            let (found, why) = ue_cvar_res.unwrap();
            self.ue_cvars = found;
            if !self.ue_cvars.is_empty() {
                let l: Vec<String> = self
                    .ue_cvars
                    .iter()
                    .map(|(n, o)| format!("{n} at {o:#x}"))
                    .collect();
                self.say(format!(
                    "{n}: Unreal console variables (ue_cvar.py): {}",
                    l.join(", ")
                ));
            }
            for w in why {
                if let Some(r) = w.strip_prefix("[RED] ") {
                    self.say(format!(
                        "[RED] {n}: Unreal console variable {r}: the host cannot write it"
                    ));
                }
            }
            crate::mark("ue_cvar");
            // ---- a target frame rate the game steps by ----
            let (g, f, f32_flag, why, la_skip) = fps_res.unwrap();
            self.fps_target_f32 = f32_flag;
            self.lanoire_render_skip = la_skip;
            if let (Some(g), Some(f)) = (g, f) {
                self.fps_target = Some((g, f));
                self.say(format!("{n}: {why} (fps_target.py)"));
            } else if let Some(r) = why.strip_prefix("[RED] ") {
                self.say(format!("[RED] {n}: {r}: the host cannot write it"));
            }
            let has_fs = crate::stubs::has_frame_step(self);
            if !has_fs
                && self.level5_startup.is_none()
                && let Some(itv) = fps_target::level5_live_interval(
                    &self.img.b,
                    self.text_end,
                    self.ro_off,
                    self.data_off,
                    self.data_end,
                )
            {
                self.fps_interval_u8 = Some(itv);
                self.say(format!(
                    "{n}: Level-5 live frame interval at main+{itv:#x} (fps_target.py)"
                ));
            }
            if !has_fs {
                let (tbl, cnt, f_why) = fps_target::fromsoft_flipper_table(
                    &self.img.b,
                    self.text_end,
                    self.ro_off,
                    self.data_off,
                );
                if let Some(t) = tbl {
                    self.fromsoft_flipper = Some((t, cnt));
                    self.say(format!("{n}: {f_why} (fps_target.py)"));
                } else if let Some(r) = f_why.strip_prefix("[RED] ") {
                    self.say(format!("[RED] {n}: {r}: the host cannot write it"));
                }
            }
            let (nlg, nlg_why) = fps_target::find_nlg_limiter(
                &self.img.b,
                self.text_end,
                self.ro_off,
                self.data_off,
            );
            if let Some(t) = nlg {
                self.nlg_limit_ms = Some(t);
                self.say(format!("{n}: {nlg_why} (fps_target.py)"));
            } else if let Some(r) = nlg_why.strip_prefix("[RED] ") {
                self.say(format!("[RED] {n}: {r}: the host cannot write it"));
            }
            let (crit, crit_why) = self.img.with_orig(|img| {
                fps_target::find_criterion_timing(img, self.text_end, self.data_off, self.data_end)
            });
            if let Some(c) = crit {
                self.criterion_timing = Some(c);
                self.say(format!("{n}: {crit_why} (fps_target.py)"));
            } else if let Some(r) = crit_why.strip_prefix("[RED] ") {
                self.say(format!("[RED] {n}: {r}: the host cannot write it"));
            }
            let (cry, cry_why) = self.img.with_orig(|img| {
                fps_target::find_cryengine_fps(
                    img,
                    self.text_end,
                    self.ro_off,
                    self.data_off,
                    self.data_end,
                )
            });
            if let Some(c) = cry {
                self.cryengine_fps = Some(c);
                self.say(format!("{n}: {cry_why} (fps_target.py)"));
            } else if let Some(r) = cry_why.strip_prefix("[RED] ") {
                self.say(format!("[RED] {n}: {r}: the host cannot write it"));
            }
            crate::mark("fps_target");
            // ---- Monolith's native interval ----
            let (mi, why) = mono_res.unwrap();
            if let Some(o) = mi {
                self.monolith_interval = Some(o);
                self.say(format!("{n}: {why} (monolith_fps.py)"));
            } else if let Some(r) = why.strip_prefix("[RED] ") {
                self.say(format!("[RED] {n}: {r}: the host cannot write it"));
            }
            crate::mark("monolith");
            // ---- Unreal's fixed frame rate ----
            if !self.ue_cvars.is_empty() {
                let (g, f, fl, why) = ue_fixed_rate::find_rate(
                    &self.img.b,
                    self.text_end,
                    self.ro_off,
                    self.data_off,
                );
                if let (Some(g), Some(f), Some(fl)) = (g, f, fl) {
                    self.ue_fixed = Some((g, f, fl));
                    self.say(format!("{n}: {why} (ue_fixed_rate.py)"));
                } else if let Some(r) = why.strip_prefix("[RED] ") {
                    self.say(format!("[RED] {n}: {r}: the host cannot write it"));
                }
            }
            crate::mark("ue_fixed");
            // ---- Unity's frame rate ----
            let (u, why) = unity_res.unwrap();
            if u.any() {
                self.say(format!("{n}: {why} (unity_fps.py)"));
            }
            if why.contains("[RED] ") {
                self.say(format!(
                    "[RED] {n}: {why}: the host cannot write what is not read"
                ));
            }
            self.unity = u;
            // ---- the quality settings the Switch release turned down (« Qualité du jeu ») ----
            self.quality = quality_res.unwrap();
            if self.quality.rows.is_empty() {
                self.quality = std::mem::take(&mut self.unity.quality);
            }
            if !self.quality.rows.is_empty() {
                let l: Vec<String> = self
                    .quality
                    .rows
                    .iter()
                    .map(|(k, v)| format!("{k} at {v:#x}"))
                    .collect();
                self.say(format!("{n}: game quality settings: {}", l.join(", ")));
            }
        }

        crate::mark("unity_fps");
        // ---- Unreal's FMallocBinned3 (any module) ----
        let (found, why) = malloc_res;
        if let Some(mut f) = found {
            f.tls_calls =
                ue_malloc::tls_virtual_calls(&self.img.b, self.text_end, &f.calls, f.slot);
            for &c in &f.calls {
                let old = hex(&self.img.b[c as usize..c as usize + 4]);
                self.cuts.push(CutRow {
                    off: c,
                    old,
                    new: hex(&NOP.to_le_bytes()),
                    why: format!(
                        "{why}: the constructor call → nop, gate OBS_UE_MALLOC on it (ue_malloc.py)"
                    ),
                });
                self.img.set(c, NOP);
            }
            self.say(format!("{n}: {why}"));
            self.ue_malloc = Some(f);
        } else if let Some(r) = why.strip_prefix("[RED] ") {
            self.say(format!("[RED] {n}: {r}: Unreal's own allocator runs"));
        } else {
            let (ue3, ue3_why) = self.img.with_orig(|img| {
                ue_malloc::find_ue3(
                    img,
                    self.text_end,
                    self.ro_off,
                    self.data_off,
                    self.data_end,
                )
            });
            if let Some(u) = ue3 {
                if self.img.w(u.cut_site) != u.cut_insn {
                    self.say(format!(
                        "[RED] {n}: {ue3_why}: rewritten without the allocator cut; Unreal's own allocator runs"
                    ));
                } else {
                    self.say(format!("{n}: {ue3_why}"));
                    self.ue3_malloc = Some(u);
                }
            } else if let Some(r) = ue3_why.strip_prefix("[RED] ") {
                self.say(format!("[RED] {n}: {r}: Unreal's own allocator runs"));
            }
        }

        crate::mark("ue_malloc");
        if name_is_main {
            // ---- Unity's ALLOC_BUCKET BucketAllocator ----
            let (cut, why) =
                unity_bucket::find_cut(&self.img.b, self.text_end, self.ro_off, self.data_off);
            if let Some((off, old, new, cwhy)) = cut {
                self.img.set_bytes(off, &unhex(&new));
                self.cuts.push(CutRow {
                    off,
                    old,
                    new,
                    why: cwhy,
                });
                self.say(format!("{n}: {why}"));
            } else if let Some(r) = why.strip_prefix("[RED] ") {
                self.say(format!("[RED] {n}: {r}: its whole reservation stays"));
            }
            // ---- Snowdrop's three-pool page allocator ----
            let (sites, why) = snowdrop::find_sites(&self.img.b, self.text_end);
            if let Some(s) = sites {
                self.snowdrop_sites = Some(s);
                self.say(format!("{n}: {why}"));
            } else if let Some(r) = why.strip_prefix("[RED] ") {
                self.say(format!(
                    "[RED] {n}: {r}: its 12 GB reservation stays and fails on an iPhone"
                ));
            }
            // ---- Monolith's 60 GB allocator wrapper (Switch 2 / unpatched main) ----
            let (m_off, m_cnt, m_why) =
                monolith_region::find_monolith_region(&self.img.b, self.text_end);
            if let Some(off) = m_off {
                self.monolith_region = Some((off, m_cnt));
                self.say(format!("{n}: {m_why}"));
            } else if let Some(r) = m_why.strip_prefix("[RED] ") {
                self.say(format!(
                    "[RED] {n}: {r}: its 60 GB reservation stays and fails on iOS"
                ));
            }
            // ---- Switch 2 RE Engine virtual allocator (32 GB) and GPU pool budget clamps (16 GB) ----
            let (re_sites, re_why) =
                re_engine_region::find_re_engine_region(&self.img.b, self.text_end);
            if let Some(s) = re_sites {
                self.re_engine_region = Some(s);
                self.say(format!("{n}: {re_why}"));
            } else if let Some(r) = re_why.strip_prefix("[RED] ") {
                self.say(format!(
                    "[RED] {n}: {r}: its 32 GB / 16 GB reservations stay and fail on iOS"
                ));
            }
            // ---- Unreal's engine address region ----
            let (site, reg, x1, call, why) =
                ue_region::find_region(&self.img.b, self.text_end, self.ro_off, self.data_off);
            self.ue_region_call = call;
            if let Some(s) = site {
                self.ue_region = Some((s, reg.unwrap(), x1));
                self.say(format!("{n}: {why}"));
            } else if let Some(r) = why.strip_prefix("[RED] ") {
                self.say(format!(
                    "[RED] {n}: {r}: the engine asks for its whole default region"
                ));
            }
            // ---- Unreal's NVN dynamic buffers ----
            let (load, old, new, why) =
                ue_ring::find_ring(&self.img.b, self.text_end, self.ro_off, self.data_off);
            if let Some(l) = load {
                self.cuts.push(CutRow {
                    off: l,
                    old: hex(&old.to_le_bytes()),
                    new: hex(&new.to_le_bytes()),
                    why: format!("{why} (ue_ring.py)"),
                });
                self.img.set(l, new);
                self.say(format!("{n}: {why}"));
            } else if let Some(r) = why.strip_prefix("[RED] ") {
                self.say(format!("[RED] {n}: {r}: its dynamic buffers keep 3 copies"));
            }
        }

        crate::mark("snowdrop/region/ring");
        self.analyze_and_emit()
    }

    /// Lines 140-190 of the Python: the build's registered cuts, or the function-matched ones, then applying them.
    fn original_cuts(&mut self) -> Res<()> {
        let mut cuts: Vec<CutRow> = Vec::new();
        let registered = patches::cuts_for(&self.build_id);
        // ALIAS_CUTS: those of the build's CUTS that exist only to fit an iPhone's small alias region (and the cuts of matched alias_only rules, below)
        let mut alias_offs: Vec<i64> = patches::alias_cuts_for(&self.build_id).to_vec();
        let mut fps60_offs: Vec<i64> = Vec::new();
        let mut stray: Vec<i64> = alias_offs
            .iter()
            .copied()
            .filter(|o| !registered.unwrap_or(&[]).iter().any(|c| c.off == *o))
            .collect();
        if !stray.is_empty() {
            stray.sort();
            return Err(Fail::new(format!(
                "ALIAS_CUTS of build {} name offsets that are not among its CUTS: [{}]",
                self.build_id,
                stray
                    .iter()
                    .map(|o| o.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        if let Some(c) = registered {
            for x in c {
                cuts.push(CutRow {
                    off: x.off,
                    old: x.old.to_string(),
                    new: x.new.to_string(),
                    why: x.why.to_string(),
                });
            }
        } else {
            let profile = self
                .opts
                .game
                .as_deref()
                .map(|g| {
                    g.trim_end_matches('/')
                        .rsplit('/')
                        .next()
                        .unwrap_or("")
                        .to_string()
                })
                .unwrap_or_default();
            // the repository profile's build rows: the builds of this module the game was brought up on, and what they had cut
            let (mut known, mut own): (Vec<(String, String, usize)>, HashSet<String>) =
                (Vec::new(), HashSet::new());
            if !profile.is_empty()
                && let Some(p) = crate::frame::find_game_tsv_in_repo(self.opts, &profile)
            {
                for row in crate::frame::read_raw_rows(&p) {
                    let c: Vec<String> = row.split('\t').map(|x| x.trim().to_string()).collect();
                    if c[0] == "build" && c.len() > 3 {
                        let bid = c[3..]
                            .iter()
                            .filter_map(|x| x.split_once('='))
                            .filter(|(k, _)| *k == self.name)
                            .map(|(_, v)| v.to_string())
                            .next_back();
                        if let Some(bid) = bid.filter(|b| !b.is_empty()) {
                            own.insert(bid.clone());
                            if bid != self.build_id
                                && let Some(rc) = patches::cuts_for(&bid).filter(|c| !c.is_empty())
                            {
                                known.push((bid, c[2].clone(), rc.len()));
                            }
                        }
                    }
                }
            }
            let (mut outcomes, mut sdk_outcomes): (Vec<Outcome>, Vec<Outcome>) =
                (Vec::new(), Vec::new());
            let mut lines: Vec<String> = Vec::new();
            let sdk_key = patches::sdk_key(&self.name, &self.img.b);
            // one Image for both rule sets: the SDK rules reuse the bodies and fingerprints the profile's rules computed
            let mut shared = matching::LazyImage::new(&self.img.b, self.text_end);
            let r1 = matching::resolve_in(
                &mut shared,
                &patches::profile_match_cuts(&profile, &self.name),
                &mut |l| lines.push(l),
                Some(&mut outcomes),
                true,
                Some(&mut alias_offs),
                Some(&mut fps60_offs),
            )
            .map_err(|e| Fail::new(e.0))?;
            let r2 = matching::resolve_in(
                &mut shared,
                &patches::sdk_match_cuts(sdk_key),
                &mut |l| lines.push(l),
                Some(&mut sdk_outcomes),
                false,
                Some(&mut alias_offs),
                Some(&mut fps60_offs),
            )
            .map_err(|e| Fail::new(e.0))?;
            // iBuilderNX's engine-wide rules: a miss stays silent (the game is not on that engine)
            let (mut extra_lines, mut extra_outcomes): (Vec<String>, Vec<Outcome>) =
                (Vec::new(), Vec::new());
            let r3 = matching::resolve_in(
                &mut shared,
                &patches::extra_sdk_match_cuts(sdk_key),
                &mut |l| extra_lines.push(l),
                Some(&mut extra_outcomes),
                false,
                Some(&mut alias_offs),
                Some(&mut fps60_offs),
            )
            .map_err(|e| Fail::new(e.0))?;
            lines.extend(
                extra_lines
                    .into_iter()
                    .filter(|l| !l.contains(" skipped: ")),
            );
            sdk_outcomes.extend(extra_outcomes.into_iter().filter(|o| o.1.is_some()));
            for l in lines {
                self.say(l);
            }
            for (off, old, new, why) in r1.into_iter().chain(r2).chain(r3) {
                cuts.push(CutRow { off, old, new, why });
            }
            if !own.contains(&self.build_id)
                && (!known.is_empty() || !outcomes.is_empty() || !sdk_outcomes.is_empty())
            {
                let mut t = format!(
                    "# {} {}: not a registered build. registered: build ID, display version, cuts; patch (the game profile's) or sdk (SDK-wide): name, cut offsets or -, implementation or why not\n",
                    self.name, self.build_id
                );
                for (bid, disp, n) in &known {
                    t.push_str(&format!("registered\t{bid}\t{disp}\t{n}\n"));
                }
                for (kind, got) in [("patch", &outcomes), ("sdk", &sdk_outcomes)] {
                    for (name, offs, why) in got.iter() {
                        let o = match offs {
                            Some(o) if !o.is_empty() => pyhex_list(o).replace(", ", ","),
                            _ => "-".to_string(),
                        };
                        t.push_str(&format!("{kind}\t{name}\t{o}\t{why}\n"));
                    }
                }
                self.match_tsv = Some(t);
            }
        }
        if !fps60_offs.is_empty() && self.name != "main" {
            return Err(Fail::new(format!(
                "fps_60 MATCH_CUTS are only supported on main (got {})",
                self.name
            )));
        }
        let mut fps_cuts: Vec<CutRow> = Vec::new();
        let mut static_cuts: Vec<CutRow> = Vec::with_capacity(cuts.len());
        for c in cuts {
            if fps60_offs.contains(&c.off) {
                fps_cuts.push(c);
            } else {
                static_cuts.push(c);
            }
        }
        cuts = static_cuts;
        // the frame step of a main with no FRAME_STEP of its build, placed by the function it patches (MATCH_FRAME_STEP)
        crate::stubs::locate(self)?;
        let has_fs = self.name == "main" && crate::stubs::has_frame_step(self);
        let mut liquid_sites = if self.name == "main" && !has_fs {
            fps_target::liquid_render_limit(&self.img.b, self.text_end)
        } else {
            None
        };
        let mut level5_startup = if self.name == "main" && !has_fs && liquid_sites.is_none() {
            fps_target::level5_startup_interval(
                &self.img.b,
                self.text_end,
                self.ro_off,
                self.data_off,
                self.data_end,
            )
        } else {
            None
        };
        let timing_page = self.key_page_off + 0x4000;
        if liquid_sites.is_some() && timing_page >= (1i64 << 32) {
            self.say(format!(
                "[RED] {}: Liquid Engine render period is out of range; keeping the original wait",
                self.name
            ));
            liquid_sites = None;
        }
        if level5_startup.is_some() && timing_page >= (1i64 << 32) {
            self.say(format!(
                "[RED] {}: Level-5 startup interval is out of range; keeping the original timing",
                self.name
            ));
            level5_startup = None;
        }
        if !fps_cuts.is_empty() && (has_fs || liquid_sites.is_some() || level5_startup.is_some()) {
            self.say(format!(
                "[RED] {}: fps_60 cuts conflict with another timing-page user; keeping the original timing",
                self.name
            ));
            fps_cuts.clear();
        }
        if !fps_cuts.is_empty() && timing_page - self.patch_off.min(0) >= (1i64 << 32) {
            self.say(format!(
                "[RED] {}: fps_60 timing page is out of range; keeping the original timing",
                self.name
            ));
            fps_cuts.clear();
        }
        let has_scratch = crate::stubs::has_scratch(self);
        if has_scratch && timing_page - self.patch_off.min(0) >= (1i64 << 32) {
            return Err(Fail::new(format!(
                "[RED] {}: stub scratch page is out of range",
                self.name
            )));
        }
        self.liquid_sites = liquid_sites;
        self.level5_startup = level5_startup;
        self.fps_cuts = fps_cuts;
        // Keep the timing data on the writable page just after the key page. When that
        // is also the start of the appended patch area, move the executable area up.
        let has_timing = has_fs
            || self.liquid_sites.is_some()
            || self.level5_startup.is_some()
            || !self.fps_cuts.is_empty()
            || has_scratch;
        if has_timing {
            if self.far {
                self.image_size = self.image_size.max(timing_page + 0x4000);
            } else if self.patch_off == timing_page {
                self.patch_off += 0x10000;
            }
        }
        // Offline Atmosphère cheat trampoline baking (`cheat_bake`): reserve a 16 KB writable
        // `cheat_state_page` right after the key/timing page when `main` has bakeable `.text` cheats.
        if self.name == "main"
            && let Some(cpath) = crate::cheat_bake::resolve_cheat_file(
                &self.build_id,
                self.opts.cheat_file.as_deref(),
                self.opts.cheat_dir.as_deref(),
                // `opts.game` is the profile path, not a title id: the cheat folder holds `<build id>.txt` directly
                None,
            )
            && let Ok(entries) = crate::cheat_bake::parse_cheat_file(&cpath)
        {
            let orig_text = self.orig_text_bytes();
            let pre = crate::cheat_bake::build_plan(
                entries,
                &orig_text,
                &self.build_id,
                self.text_end,
                &HashSet::new(),
            );
            if pre.needs_state_page() {
                let cso = self.key_page_off + if has_timing { 0x8000 } else { 0x4000 };
                let can_reserve =
                    !self.two || cso + crate::cheat_bake::CHEAT_STATE_PAGE_SIZE <= self.back_off;
                if can_reserve {
                    self.cheat_state_off = cso;
                    if self.far {
                        self.image_size = self
                            .image_size
                            .max(cso + crate::cheat_bake::CHEAT_STATE_PAGE_SIZE);
                    } else if self.patch_off < cso + crate::cheat_bake::CHEAT_STATE_PAGE_SIZE {
                        self.patch_off =
                            align_up(cso + crate::cheat_bake::CHEAT_STATE_PAGE_SIZE, 0x10000);
                    }
                }
            }
            self.cheat_path = Some(cpath);
        }
        self.alias_applied = cuts
            .iter()
            .filter(|c| alias_offs.contains(&c.off))
            .map(|c| (c.off, c.old.clone(), c.new.clone()))
            .collect();
        if self.alias_applied.len() > 32 {
            return Err(Fail::new(format!(
                "too many ALIAS_CUTS ({} > 32)",
                self.alias_applied.len()
            )));
        }
        for c in &cuts {
            let (ob, nb) = (unhex(&c.old), unhex(&c.new));
            let cur = self.img.b.get(c.off as usize..c.off as usize + ob.len());
            if !(ob.len() == nb.len() && cur == Some(&ob[..])) {
                let got = cur.map(hex).unwrap_or_default();
                return Err(Fail::new(format!(
                    "cut original bytes mismatch {:#x}: {got}",
                    c.off
                )));
            }
            if alias_offs.contains(&c.off)
                && !(ob.len() <= 16 && c.off + ob.len() as i64 <= self.text_end)
            {
                return Err(Fail::new(format!(
                    "ALIAS_CUT at {:#x} exceeds loader bounds",
                    c.off
                )));
            }
            self.img.set_bytes(c.off, &nb);
        }
        self.cuts = cuts;
        Ok(())
    }

    /// everything after the detectors: scans, sites, windows, spin waits (continued in `scan`, `sites`, `spin`)
    fn analyze_and_emit(&mut self) -> Res<()> {
        self.apply_widescreen_aspect();
        crate::scan::run(self)?;
        if self.name == "main" {
            crate::katana_wake::run(self)?;
        }
        self.bake_cheats()?;
        Ok(())
    }

    fn orig_text_bytes(&mut self) -> Vec<u8> {
        let end = self.text_end as usize & !3;
        self.img.with_orig(|img| img[..end].to_vec())
    }

    fn bake_cheats(&mut self) -> Res<()> {
        let Some(cpath) = self.cheat_path.clone() else {
            return Ok(());
        };
        let entries = crate::cheat_bake::parse_cheat_file(&cpath)?;
        let orig_text = self.orig_text_bytes();
        let mut protected: HashSet<i64> = HashSet::new();
        for (off, _, _) in self.img.changed() {
            protected.insert(off as i64);
        }
        for c in &self.cuts {
            let n = (c.old.len() / 2) as i64;
            let mut a = c.off & !3;
            while a < c.off + n {
                protected.insert(a);
                a += 4;
            }
        }
        for o in &self.obs {
            protected.insert(o.off);
        }
        // the rest of patch_nso.py's `_protected`: rewritten sites (`spin_touched`), spin wait
        // copies and hop words, whose original words already live elsewhere
        protected.extend(self.kinds.iter().map(|(off, _)| *off));
        protected.extend(self.done.iter().copied());
        protected.extend(self.spin_words.iter().copied());
        protected.extend(self.hops.iter().flat_map(|(_, hs)| hs.iter().copied()));
        let mut plan = crate::cheat_bake::build_plan(
            entries,
            &orig_text,
            &self.build_id,
            self.text_end,
            &protected,
        );
        if plan.needs_state_page() && self.cheat_state_off != 0 {
            let cso = self.cheat_state_off;
            crate::cheat_bake::emit_trampolines(&mut plan, &orig_text, cso, self)?;
            self.stat("cheat_trampolines");
            if !self.far {
                let need = (cso + crate::cheat_bake::CHEAT_STATE_PAGE_SIZE) as usize;
                if self.img.b.len() < need {
                    self.img.b.resize(need, 0);
                }
            }
        } else if plan.needs_state_page() {
            // the state page could not be reserved: no trampoline was emitted, so no entry is
            // announced as baked (the engine keeps applying these cheats as plain writes)
            self.cheat_state_off = 0;
            self.say(format!(
                "{}: cheat_bake: no room for the cheat state page -- cheats left to the runtime",
                self.name
            ));
            return Ok(());
        } else {
            self.cheat_state_off = 0;
        }
        self.say(format!(
            "{}: cheat_bake: {} baked site(s), {} slot(s), {} skipped",
            self.name,
            plan.baked_sites.len(),
            plan.slots_used,
            plan.skipped.len()
        ));
        self.cheat_trampolines = Some(crate::cheat_bake::format_trampolines_tsv(&plan));
        Ok(())
    }

    /// `Options::target_aspect` (off by default): patch code-referenced `16:9` / `9:16` constants in `main`.
    pub(crate) fn apply_widescreen_aspect(&mut self) {
        let Some(aspect) = self.opts.target_aspect else {
            return;
        };
        if self.name != "main" || !(aspect.is_finite() && aspect > 0.0) {
            return;
        }
        // a Unity game wider than 16:9: its own window textures, not constants of its code; the shape itself is chosen while it runs (`unity_wide`)
        if aspect > 16.0 / 9.0 + 0.01 && self.unity.any() {
            match self.widen_unity(aspect) {
                Ok(()) => return,
                Err(why) => self.say(format!(
                    "[aspect] no wide picture for this Unity game: {why}"
                )),
            }
        }
        let sites = crate::detect::aspect_ratio::detect_aspect_sites(
            &self.img.b,
            self.text_end.max(0) as usize,
        );
        // the app reads the row: with nothing patched the picture stays 16:9, and must not be stretched to the chosen shape
        self.wide = format!("# ASPECT_SITES\t{:#x}\n", sites.len());
        if sites.is_empty() {
            self.say("[aspect] nothing to widen in this game: its picture stays 16:9".to_string());
            return;
        }
        let edits = crate::detect::aspect_ratio::patch_aspect_sites(&sites, aspect);
        for (off, bytes) in edits {
            self.img.set_bytes(off as i64, &bytes);
        }
        self.say(format!(
            "[aspect] patched {} constant site(s) for {:.3}",
            sites.len(),
            aspect
        ));
    }

    fn widen_unity(&mut self, aspect: f64) -> Result<(), String> {
        let (te, ro, da) = (self.text_end, self.ro_off, self.data_off);
        let rel = crate::fde::try_got_values(&self.img.b).map_err(|e| e.to_string())?;
        let calls = unity_fps::internal_calls(&self.img.b, &rel, te, ro, da);
        let wide =
            crate::detect::unity_wide::find_wide(&self.img.b, &rel, &calls, te, ro, da, aspect)?;
        for &(at, w) in &wide.cuts {
            self.img.set(at, w);
        }
        self.say(format!(
            "[aspect] Unity's screen: 1920 -> {} wide ({} places); the engine asks the game for the shape of the screen it is shown on",
            wide.width,
            wide.cuts.len()
        ));
        self.wide = wide.header();
        Ok(())
    }

    /// `Options::apple_silicon_turbo` (off by default): LL/SC loops to LSE atomics (`turbo.rs`).
    /// Called by `scan::run` once the code ranges are known (data blocks in the text are never
    /// touched) and the exclusive accesses are ordered (so `ldxr` / `stxr` loops are promoted
    /// too), before any window, site or spin analysis reads the image. Loops naming x18 are left
    /// to the x18 windows. Every word goes through `Img::set`, so `orig_word` / `changed()` (and
    /// `changed.tsv`) know about it.
    pub(crate) fn apple_silicon_turbo(&mut self) {
        if !self.opts.apple_silicon_turbo {
            return;
        }
        let ranges: Vec<(usize, usize)> = self
            .code_ranges
            .iter()
            .map(|&(s, e)| (s.max(0) as usize, e.max(0) as usize))
            .collect();
        let (edits, rep) = crate::turbo::plan_llsc_to_lse(&self.img.b, &ranges);
        for (off, w) in edits {
            self.img.set(off as i64, w);
        }
        if rep.ldadd_promoted + rep.swp_promoted + rep.bitop_promoted + rep.cas_promoted > 0 {
            self.say(format!(
                "[turbo] promoted {} ldadd + {} swp + {} bit-op + {} cas LL/SC loops to LSE",
                rep.ldadd_promoted, rep.swp_promoted, rep.bitop_promoted, rep.cas_promoted
            ));
        }
    }

    fn finish(self) -> Res<Rewritten> {
        crate::output::finish(self)
    }
}

impl crate::cheat_bake::TrampolineSink for Rw<'_> {
    fn use_area(&mut self, site_off: i64) {
        self.use_area(site_off);
    }
    fn here(&self) -> i64 {
        self.here()
    }
    fn emit(&mut self, word: u32) {
        self.emit(word);
    }
    // through a hop when the trampoline is out of `b` range, as patch_nso.py (`BX`)
    fn bx(&mut self, frm: i64, to: i64) -> Res<u32> {
        Rw::bx(self, frm, to)
    }
    fn put_branch(&mut self, site_off: i64, tramp_start: i64) -> Res<()> {
        Rw::put_branch(self, site_off, tramp_start)
    }
    fn patch_word_at(&mut self, pc: i64, word: u32) {
        let base = self.patch_base();
        let off = (pc - base) as usize;
        let buf = if self.in_back {
            &mut self.patch_back
        } else {
            &mut self.patch_front
        };
        buf[off..off + 4].copy_from_slice(&word.to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_orig_reads_the_file_words_and_keeps_the_changes() {
        let file: Vec<u8> = (0..32).collect();
        let mut img = Img::new(file.clone(), 32);
        img.set(8, NOP);
        assert_eq!(img.with_orig(|b| b.to_vec()), file);
        assert_eq!((img.w(8), img.orig_word(8)), (NOP, 0x0B0A_0908));
    }
}
