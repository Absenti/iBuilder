//! The quality settings a Switch release turned down, found by their names (no build ID): Unreal's console variables and the function that caches them, Unity's
//! `QualitySettings` setters and the getter of its render pipeline's settings object. Rows of main's fixups header (`UE_Q:<name>`, `UE_Q_SINK`, `UNITY_Q:<name>`),
//! which the engine reads only when the player raises « Qualité du jeu » (`DM_GAME_QUALITY`, engine-patches-next/0780 `hle_gamequality.c`); the module's code and data
//! are left as they are.
//!
//! `ue_cvar::find_name` reads the whole text once for every name; here every name shares one pass.

use super::ue_cvar::registered_at;
use super::{find, word};
use ibuilder_a64::bits::{add_imm, adrp_page, branch_target, is_adrp};
use std::collections::{BTreeMap, BTreeSet};

/// The variables the engine may raise beside those of `ue_cvar::NAMES` (engine: `game_quality.h`, `GQ_UE`). At most 31 bytes each (`UE_Q:` + the name is read with `%47s`).
pub const UE_NAMES: [&str; 4] = [
    "r.StaticMeshLODDistanceScale",
    "r.Shadow.MaxCSMResolution",
    "r.PostProcessAAQuality",
    "r.DefaultFeature.AntiAliasing",
];
/// Variables `ScalabilityCVarsSinkCallback` looks up by name: the function that refers to most of them is the one.
const SINK_NAMES: [&str; 7] = [
    "r.ViewDistanceScale",
    "r.MaxAnisotropy",
    "r.Shadow.MaxResolution",
    "r.Shadow.MaxCSMResolution",
    "r.DetailMode",
    "r.MaterialQualityLevel",
    "r.SkeletalMeshLODBias",
];
/// how many of them must meet in one function, and how long that function may be (its cold blocks hold the look-ups)
const SINK_MIN: usize = 4;
const SINK_SPAN: i64 = 0x2000;

/// Unity's internal calls: the name written in the header, and the names Unity gave the call from version to version (Unity 6 adds `_Injected`), the first one found counts
pub const UNITY_CALLS: [(&str, &[&str]); 3] = [
    ("get_lodBias", &["UnityEngine.QualitySettings::get_lodBias"]),
    ("set_lodBias", &["UnityEngine.QualitySettings::set_lodBias"]),
    (
        "render_pipeline",
        &[
            "UnityEngine.Rendering.GraphicsSettings::get_INTERNAL_currentRenderPipeline_Injected",
            "UnityEngine.Rendering.GraphicsSettings::get_INTERNAL_currentRenderPipeline",
            "UnityEngine.Rendering.GraphicsSettings::get_currentRenderPipeline",
            "UnityEngine.Rendering.GraphicsSettings::get_INTERNAL_defaultRenderPipeline",
            "UnityEngine.Rendering.GraphicsSettings::get_INTERNAL_renderPipelineAsset",
        ],
    ),
];

/// What a module offers: `(row key, offset in the module)`, in a fixed order
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub struct Quality {
    pub rows: Vec<(String, i64)>,
}

impl Quality {
    /// The `# KEY<TAB>value` lines of the fixups header: nothing for a module where nothing was found
    pub fn header(&self) -> String {
        if self.rows.is_empty() {
            return String::new();
        }
        let mut s = format!("# GAME_QUALITY\t{}\n", self.rows.len());
        for (k, v) in &self.rows {
            s.push_str(&format!("# {k}\t{v:#x}\n"));
        }
        s
    }
}

/// A rewrite's fixups or log without this module's lines: what the engine's Python rewriter, which has no such detector, writes (the oracle tests compare with it)
#[doc(hidden)]
pub fn python_form(text: &str) -> String {
    text.split_inclusive('\n')
        .filter(|l| {
            ![
                "# GAME_QUALITY\t",
                "# UE_Q:",
                "# UE_Q_SINK\t",
                "# UNITY_Q:",
                "main: game quality settings: ",
            ]
            .iter()
            .any(|p| l.starts_with(p))
        })
        .collect()
}

/// `name` as the module may hold it: UTF-8, UTF-16 or UTF-32, NUL before and after
fn spellings(name: &str) -> [Vec<u8>; 3] {
    [1usize, 2, 4].map(|z| {
        let mut v = Vec::with_capacity((name.len() + 1) * z);
        for b in name.bytes() {
            v.push(b);
            v.extend(std::iter::repeat_n(0u8, z - 1));
        }
        v.extend(std::iter::repeat_n(0u8, z));
        v
    })
}

/// `{address of a name's string: the name}` in `[ro_off, data_off)`
fn strings(
    img: &[u8],
    ro_off: i64,
    data_off: i64,
    names: &BTreeSet<&'static str>,
) -> BTreeMap<i64, &'static str> {
    let mut out = BTreeMap::new();
    for &name in names {
        for (pat, z) in spellings(name).iter().zip([1i64, 2, 4]) {
            let mut at = ro_off;
            while let Some(s) = find(img, pat, at, data_off) {
                let s = s as i64;
                if s % z == 0 {
                    out.insert(s, name);
                }
                at = s + z;
            }
        }
    }
    out
}

/// `(where, name)` of the code's references to the strings: `add xD, xN, #lo` at most five words after the `adrp xN` of its page (as `ue_cvar::find_name`)
fn references(
    img: &[u8],
    text_end: i64,
    at: &BTreeMap<i64, &'static str>,
) -> Vec<(i64, &'static str)> {
    let mut by_lo: BTreeMap<i64, Vec<(i64, &'static str)>> = BTreeMap::new();
    for (&s, &n) in at {
        by_lo.entry(s & 0xFFF).or_default().push((s & !0xFFF, n));
    }
    let mut out = Vec::new();
    let mut j = 0;
    while j + 4 <= text_end {
        if let Some(a) = add_imm(word(img, j))
            && let Some(c) = by_lo.get(&a.2)
        {
            for i in ((j - 20).max(0)..j).step_by(4) {
                let w = word(img, i);
                if is_adrp(w)
                    && w & 31 == a.1
                    && let Some((_, n)) = c.iter().find(|(p, _)| *p == adrp_page(w, i))
                {
                    out.push((j, *n));
                    break;
                }
            }
        }
        j += 4;
    }
    out
}

/// The function of Unreal's scalability cache (`ScalabilityCVarsSinkCallback`: no argument, called when a console variable changed): the one function whose look-ups by name
/// name at least `SINK_MIN` of `SINK_NAMES`. Its start is the last place before them that a direct call reaches. None when two places qualify or no call reaches it: the engine calls
/// what is found here, so another function that starts in between (the call was to the one before) counts as none.
fn sink(img: &[u8], text_end: i64, lookups: &[(i64, &'static str)]) -> Option<i64> {
    let mut best: Option<(i64, i64)> = None;
    let mut i = 0;
    while i < lookups.len() {
        let first = lookups[i].0;
        let mut names = BTreeSet::new();
        let mut last = first;
        let mut k = i;
        while k < lookups.len() && lookups[k].0 - first < SINK_SPAN {
            names.insert(lookups[k].1);
            last = lookups[k].0;
            k += 1;
        }
        if names.len() >= SINK_MIN {
            if best.is_some() {
                return None;
            }
            best = Some((first, last));
            i = k;
        } else {
            i += 1;
        }
    }
    let (first, last) = best?;
    let lo = (last - SINK_SPAN).max(0);
    let mut start = None;
    let mut pc = 0;
    while pc + 4 <= text_end {
        let u = word(img, pc);
        if u & 0xFC00_0000 == 0x9400_0000
            && let Some(t) = branch_target(u, pc)
            && lo <= t
            && t <= first
            && start.is_none_or(|s| s < t)
        {
            start = Some(t);
        }
        pc += 4;
    }
    // it opens a frame: sub sp, sp, #n or stp x29, x30, [sp, #-n]!
    start.filter(|&s| {
        let u = word(img, s);
        (u & 0xFFC0_03FF == 0xD100_03FF || u & 0xFFC0_7FFF == 0xA980_7BFD)
            && !(s + 8..=first)
                .step_by(4)
                .any(|a| ends_function(word(img, a - 4)) && opens_frame(word(img, a)))
    })
}

/// ret, b, br, and the padding between two functions (zero, nop)
fn ends_function(u: u32) -> bool {
    matches!(u, 0xD65F_03C0 | 0 | 0xD503_201F)
        || u & 0xFC00_0000 == 0x1400_0000
        || u & 0xFFFF_FC1F == 0xD61F_0000
}

/// sub sp, sp, #n, or a register or a pair of them stored at [sp, #-n]!
fn opens_frame(u: u32) -> bool {
    u & 0xFFC0_03FF == 0xD100_03FF
        || u & 0x3BC0_03E0 == 0x2980_03E0
        || u & 0x3BE0_0FE0 == 0x3800_0FE0
}

/// Unreal: the variables registered once (`registered_at`), then the cache's function
pub fn find_unreal(img: &[u8], text_end: i64, ro_off: i64, data_off: i64) -> Quality {
    let names: BTreeSet<&'static str> = UE_NAMES.into_iter().chain(SINK_NAMES).collect();
    let at = strings(img, ro_off, data_off, &names);
    if at.is_empty() {
        return Quality::default();
    }
    let mut objects: BTreeMap<&str, BTreeSet<i64>> = BTreeMap::new();
    let mut lookups = Vec::new();
    for (j, n) in references(img, text_end, &at) {
        match registered_at(img, text_end, j) {
            Some(o) => {
                objects.entry(n).or_default().insert(o);
            }
            None => lookups.push((j, n)),
        }
    }
    let mut rows: Vec<(String, i64)> = UE_NAMES
        .iter()
        .filter_map(|n| {
            let o = objects.get(n).filter(|o| o.len() == 1)?;
            Some((format!("UE_Q:{n}"), *o.iter().next()?))
        })
        .collect();
    lookups.retain(|(_, n)| SINK_NAMES.contains(n));
    if !rows.is_empty()
        && let Some(s) = sink(img, text_end, &lookups)
    {
        rows.push(("UE_Q_SINK".into(), s));
    }
    Quality { rows }
}

/// Unity: the rows of the internal calls found, from the table `unity_fps` read
pub fn from_unity(calls: &[(String, i64)]) -> Quality {
    let get = |n: &str| calls.iter().find(|(k, _)| k == n).map(|x| x.1);
    Quality {
        rows: UNITY_CALLS
            .iter()
            .filter_map(|(key, names)| {
                let f = names.iter().find_map(|n| get(n))?;
                Some((format!("UNITY_Q:{key}"), f))
            })
            .collect(),
    }
}

/// every Unity name of `UNITY_CALLS`, for the tables that are searched name by name
pub fn unity_names() -> impl Iterator<Item = &'static str> {
    UNITY_CALLS.iter().flat_map(|(_, n)| n.iter().copied())
}

#[cfg(test)]
mod tests {
    use super::*;

    const RO: i64 = 0x1_0000;
    const DATA: i64 = 0x2_0000;
    const RET: u32 = 0xD65F_03C0;

    fn put(img: &mut [u8], at: i64, w: u32) {
        img[at as usize..at as usize + 4].copy_from_slice(&w.to_le_bytes());
    }
    fn adrp(rd: u32, pc: i64, to: i64) -> u32 {
        let n = ((to >> 12) - (pc >> 12)) as u32 & 0x1F_FFFF;
        0x9000_0000 | (n & 3) << 29 | (n >> 2) << 5 | rd
    }
    fn add(rd: u32, rn: u32, to: i64) -> u32 {
        0x9100_0000 | ((to & 0xFFF) as u32) << 10 | rn << 5 | rd
    }
    /// adrp x1 / add x1: the name into x1; the address of the add
    fn name_ref(img: &mut [u8], at: i64, s: i64) {
        put(img, at, adrp(1, at, s));
        put(img, at + 4, add(1, 1, s));
    }
    /// A static constructor of UE 4.27: the name, the register call (blr x8), the object, its virtual call, the value pointer stored at +0x10
    fn registration(img: &mut [u8], at: i64, s: i64, object: i64) {
        put(img, at, RET);
        name_ref(img, at + 4, s);
        put(img, at + 12, 0xD63F_0100); // blr x8
        put(img, at + 16, adrp(19, at + 16, object));
        put(img, at + 20, add(19, 19, object));
        put(img, at + 24, 0xD63F_0100);
        put(img, at + 28, 0xF900_0A60); // str x0, [x19, #0x10]
        put(img, at + 32, RET);
    }
    fn utf16(img: &mut [u8], at: i64, s: &str) {
        for (i, b) in s.bytes().enumerate() {
            img[at as usize + 2 * i] = b;
        }
    }
    /// an Unreal main: two variables registered, the cache's function at 0x4000 with its look-ups in blocks after its `ret`, reached by a call
    fn unreal(lookups: &[&str]) -> Vec<u8> {
        let mut img = vec![0u8; DATA as usize + 0x1000];
        utf16(&mut img, RO + 0x100, UE_NAMES[0]);
        utf16(&mut img, RO + 0x200, UE_NAMES[1]);
        registration(&mut img, 0x1000, RO + 0x100, DATA + 0x40);
        registration(&mut img, 0x1100, RO + 0x200, DATA + 0x80);
        put(&mut img, 0x3FFC, RET);
        put(&mut img, 0x4000, 0xD104_03FF); // sub sp, sp, #0x100
        put(&mut img, 0x4040, RET);
        for (k, n) in lookups.iter().enumerate() {
            let s = RO + 0x400 + 0x100 * k as i64;
            utf16(&mut img, s, n);
            name_ref(&mut img, 0x4100 + 0x40 * k as i64, s);
            put(&mut img, 0x4108 + 0x40 * k as i64, 0xD63F_0120); // blr x9: FindConsoleVariable, no value pointer stored
            put(&mut img, 0x410C + 0x40 * k as i64, 0x1400_0000 | 0x3FF_FF00); // b back into the hot part
        }
        put(
            &mut img,
            0x8000,
            0x9400_0000 | ((0x4000i64 - 0x8000) / 4) as u32 & 0x3FF_FFFF,
        ); // bl 0x4000
        img
    }

    #[test]
    fn unreal_variables_and_the_function_that_caches_them() {
        let img = unreal(&[
            "r.ViewDistanceScale",
            "r.MaxAnisotropy",
            "r.DetailMode",
            "r.Shadow.MaxResolution",
        ]);
        let q = find_unreal(&img, 0x9000, RO, DATA);
        assert_eq!(
            q.header(),
            format!(
                "# GAME_QUALITY\t3\n# UE_Q:{}\t{:#x}\n# UE_Q:{}\t{:#x}\n# UE_Q_SINK\t0x4000\n",
                UE_NAMES[0],
                DATA + 0x40,
                UE_NAMES[1],
                DATA + 0x80
            )
        );
        // three look-ups are not the cache; nor is a function that no call reaches, or that opens no frame
        let few = unreal(&["r.ViewDistanceScale", "r.MaxAnisotropy", "r.DetailMode"]);
        assert_eq!(find_unreal(&few, 0x9000, RO, DATA).rows.len(), 2);
        for (at, w) in [(0x8000, RET), (0x4000, RET)] {
            let mut odd = img.clone();
            put(&mut odd, at, w);
            assert_eq!(find_unreal(&odd, 0x9000, RO, DATA).rows.len(), 2);
        }
    }

    /// Registered as a callback only, the cache's function has no direct call; the one before it has, and would be called in its place
    #[test]
    fn the_function_before_an_uncalled_cache_is_not_taken_for_it() {
        let names = [
            "r.ViewDistanceScale",
            "r.MaxAnisotropy",
            "r.DetailMode",
            "r.Shadow.MaxResolution",
        ];
        let sink = |img: &[u8]| {
            find_unreal(img, 0x9000, RO, DATA)
                .rows
                .into_iter()
                .find(|(k, _)| k == "UE_Q_SINK")
                .map(|r| r.1)
        };
        // sub sp / stp x29, x30, [sp, #-n]! / stp x28, x27, [sp, #-n]! / str x30, [sp, #-n]! after a ret or padding
        for opening in [0xD104_03FFu32, 0xA9BC_7BFD, 0xA9BA_6FFC, 0xF81F_0FFE] {
            for end in [RET, 0, 0xD503_201F, 0x1400_0010] {
                let mut img = unreal(&names);
                put(&mut img, 0x4000, opening);
                put(&mut img, 0x3FFC, end);
                // the function before it, and the only call of the program
                put(&mut img, 0x3F00, 0xD104_03FF);
                put(
                    &mut img,
                    0x8000,
                    0x9400_0000 | ((0x3F00i64 - 0x8000) / 4) as u32 & 0x3FF_FFFF,
                );
                assert_eq!(sink(&img), None, "{opening:#x} after {end:#x}");
            }
        }
        assert_eq!(sink(&unreal(&names)), Some(0x4000));
    }

    #[test]
    fn a_variable_registered_at_two_objects_is_left_out() {
        let mut img = unreal(&[]);
        registration(&mut img, 0x1200, RO + 0x100, DATA + 0xC0);
        let q = find_unreal(&img, 0x9000, RO, DATA);
        assert_eq!(q.rows, vec![(format!("UE_Q:{}", UE_NAMES[1]), DATA + 0x80)]);
    }

    #[test]
    fn another_engine_writes_nothing() {
        let img = vec![0u8; DATA as usize + 0x1000];
        assert_eq!(find_unreal(&img, 0x9000, RO, DATA).header(), "");
        assert_eq!(from_unity(&[]).header(), "");
        assert_eq!(
            from_unity(&[("UnityEngine.Screen::get_width".into(), 0x10)]).header(),
            ""
        );
    }

    #[test]
    fn unity_calls_by_their_name_in_any_version() {
        let f = |n: &str, a| (format!("UnityEngine.{n}"), a);
        let new = [
            f(
                "Rendering.GraphicsSettings::get_INTERNAL_currentRenderPipeline_Injected",
                0x30,
            ),
            f(
                "Rendering.GraphicsSettings::get_INTERNAL_defaultRenderPipeline",
                0x40,
            ),
            f("QualitySettings::set_lodBias", 0x20),
            f("QualitySettings::get_lodBias", 0x10),
        ];
        assert_eq!(
            from_unity(&new).header(),
            "# GAME_QUALITY\t3\n# UNITY_Q:get_lodBias\t0x10\n# UNITY_Q:set_lodBias\t0x20\n# UNITY_Q:render_pipeline\t0x30\n"
        );
        assert_eq!(
            from_unity(&new[1..2]).rows[0],
            ("UNITY_Q:render_pipeline".into(), 0x40)
        );
    }

    /// the engine reads a row's key with `%47s`
    #[test]
    fn every_key_fits_the_engine_s_reader() {
        for n in UE_NAMES {
            assert!(n.len() <= 31 && format!("UE_Q:{n}").len() <= 47, "{n}");
        }
        for (k, _) in UNITY_CALLS {
            assert!(format!("UNITY_Q:{k}").len() <= 47, "{k}");
        }
    }
}
