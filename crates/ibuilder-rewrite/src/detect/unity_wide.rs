//! A Unity game's real wide picture (« Format large »): Unity's Switch player draws into window textures of a fixed size, 1920 x 1080 in its code, and
//! `Screen.SetResolution` can only ask for less than that. Here that size becomes the one of the shape the player chose: the game then draws the sides, culls for them and places
//! its interface itself. The engine (engine-patches-next/0781 `hle_widescreen.c`) asks it, while it runs, for the shape of the screen it is shown on, 16:9 included, so a television
//! plugged in, or a game that takes the width badly, needs no new build.
//!
//! What the engine needs is found by name in the tables of internal calls: `Screen`'s size and `SetResolution`, the main camera's projection (which says whether the picture
//! really got wider), and the table entry of `Canvas.renderingDisplaySize`. Unity's `CanvasScaler` sizes the interface with that one: given the wide size it would enlarge the
//! interface by the width and push its bottom off the screen (Asterix & Obelix: Mission Babylon lost the second line of its subtitles). A Unity without it is left alone.

use super::{find, word};
use crate::fde::Rel;

/// the widest picture: 21:9 and a little more (2560 x 1080)
const WIDEST: i64 = 2560;

/// The width of a 1080 lines picture of this shape: whole for the passes a game draws at half and quarter size (the engine's `ws_width`)
pub fn width(aspect: f64) -> i64 {
    (((1080.0 * aspect / 4.0).round() as i64) * 4).clamp(1920, WIDEST)
}

/// `(row name, the name Unity gave the call)`
const CALLS: [(&str, &str); 6] = [
    (
        "set_resolution",
        "UnityEngine.Screen::SetResolution_Injected",
    ),
    ("set_resolution_hz", "UnityEngine.Screen::SetResolution"),
    ("get_width", "UnityEngine.Screen::get_width"),
    ("main_camera", "UnityEngine.Camera::get_main"),
    // Unity 6 hands out a handle on the object instead
    (
        "main_camera_handle",
        "UnityEngine.Camera::get_main_Injected",
    ),
    (
        "projection",
        "UnityEngine.Camera::get_projectionMatrix_Injected",
    ),
];
const CANVAS: &str = "UnityEngine.Canvas::get_renderingDisplaySize_Injected";

/// What the widening changes and what the engine reads
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub struct Wide {
    pub width: i64,
    /// `mov wN, #1920` of the window textures' and the screen's sizes, with the word that says `width`
    pub cuts: Vec<(i64, u32)>,
    /// `(row, offset)`: functions, and the table entry of the canvas size
    pub rows: Vec<(String, i64)>,
}

impl Wide {
    /// the lines of the fixups header, after the cuts were made
    pub fn header(&self) -> String {
        let mut s = format!("# WIDE_SCREEN\t{:#x}\n", self.width);
        for (k, v) in &self.rows {
            s.push_str(&format!("# UNITY_W:{k}\t{v:#x}\n"));
        }
        s
    }
}

/// `movz wD, #imm`: (D, imm)
fn movz(w: u32) -> Option<(u32, u32)> {
    (w & 0xFFE0_0000 == 0x5280_0000).then_some((w & 31, (w >> 5) & 0xFFFF))
}

/// The window textures' sizes: `mov w1, #1920` and `mov w2, #1080` a few instructions apart, for one call through a pointer (`nvnTextureBuilderSetSize2D`, which every NVN
/// program calls so). A game's own code calls its functions directly.
fn texture_sizes(img: &[u8], text_end: i64) -> Vec<i64> {
    let mut out = Vec::new();
    let mut a = 0;
    while a + 4 <= text_end {
        if movz(word(img, a)) == Some((1, 1920)) {
            let near = (a - 24).max(0)..(a + 28).min(text_end);
            let call = (a + 4..(a + 32).min(text_end)).step_by(4).find(|&p| {
                word(img, p) & 0xFC00_0000 == 0x9400_0000
                    || word(img, p) & 0xFFFF_FC1F == 0xD63F_0000
            });
            if near
                .step_by(4)
                .any(|p| movz(word(img, p)) == Some((2, 1080)))
                && call.is_some_and(|p| word(img, p) & 0xFC00_0000 != 0x9400_0000)
            {
                out.push(a);
            }
        }
        a += 4;
    }
    out
}

/// The size of the screen as Unity's graphics device tells it: `mov wN, #1920` near `mov wM, #1080`, each stored through a pointer (`str wN, [xP]`) a few instructions later with
/// no call between (a docked and a handheld console take different ways to it, a leaf function gives the largest)
fn screen_sizes(img: &[u8], text_end: i64) -> Vec<i64> {
    let is_call = |w: u32| w & 0xFC00_0000 == 0x9400_0000 || w & 0xFFFF_FC1F == 0xD63F_0000;
    let stored = |a: i64, reg: u32| {
        (a + 4..(a + 24).min(text_end))
            .step_by(4)
            .map(|p| word(img, p))
            .take_while(|&w| !is_call(w))
            .any(|w| w & 0xFFFF_FC00 == 0xB900_0000 && w & 31 == reg)
    };
    (0..text_end - 3)
        .step_by(4)
        .filter(|&a| {
            movz(word(img, a)).is_some_and(|(n, v)| v == 1920 && stored(a, n))
                && ((a - 12).max(0)..(a + 16).min(text_end))
                    .step_by(4)
                    .any(|p| movz(word(img, p)).is_some_and(|(_, v)| v == 1080))
        })
        .collect()
}

/// The entry of `name`'s function in the table of internal calls that lists it: pointers to the names, then as many pointers to the functions
fn table_entry(
    img: &[u8],
    rel: &Rel,
    text_end: i64,
    ro_off: i64,
    data_off: i64,
    name: &str,
) -> Option<i64> {
    let mut pat = vec![0u8];
    pat.extend(name.as_bytes());
    pat.push(0);
    let s = find(img, &pat, ro_off, data_off)? as i64 + 1;
    let at = rel.iter().find(|&(_, v)| v == s)?.0;
    let is_name = |k: i64| {
        rel.get(k).is_some_and(|v| {
            ro_off <= v
                && v < data_off
                && find(img, b"\0", v, v + 256).is_some_and(|e| {
                    img[v as usize..e].windows(2).any(|w| w == b"::")
                        && img[v as usize..e].is_ascii()
                })
        })
    };
    let (mut start, mut end) = (at, at);
    while is_name(start - 8) {
        start -= 8;
    }
    while is_name(end) {
        end += 8;
    }
    let is_function = |k: i64| rel.get(k).is_some_and(|v| 0 < v && v < text_end);
    ((end..2 * end - start).step_by(8).all(is_function)).then_some(end + at - start)
}

/// What a Unity main needs for the wide picture, or why it cannot have it. `calls`: the internal calls `unity_fps` read.
pub fn find_wide(
    img: &[u8],
    rel: &Rel,
    calls: &[(String, i64)],
    text_end: i64,
    ro_off: i64,
    data_off: i64,
    aspect: f64,
) -> Result<Wide, String> {
    let mut rows: Vec<(String, i64)> = CALLS
        .iter()
        .filter_map(|(key, name)| {
            let f = calls.iter().find(|(k, _)| k == name)?;
            Some((key.to_string(), f.1))
        })
        .collect();
    let has = |rows: &[(String, i64)], k: &str| rows.iter().any(|(r, _)| r == k);
    if !has(&rows, "get_width")
        || !(has(&rows, "set_resolution") || has(&rows, "set_resolution_hz"))
    {
        return Err("Screen.SetResolution not found by name".into());
    }
    if !(has(&rows, "main_camera") || has(&rows, "main_camera_handle")) || !has(&rows, "projection")
    {
        return Err("the camera's projection not found by name".into());
    }
    let Some(slot) = table_entry(img, rel, text_end, ro_off, data_off, CANVAS) else {
        return Err("this Unity sizes its interface in a way that cannot follow a wide picture (no Canvas.renderingDisplaySize)".into());
    };
    rows.push(("canvas_size_entry".into(), slot));
    // each group in one place: more of them, or spread over the program, are not the engine's two sizes
    let near = |v: &[i64], most: usize, span: i64| {
        v.first()
            .zip(v.last())
            .is_some_and(|(a, b)| v.len() <= most && b - a < span)
    };
    let (textures, screen) = (texture_sizes(img, text_end), screen_sizes(img, text_end));
    if !near(&textures, 6, 0x2000) || !near(&screen, 6, 0x400) {
        return Err(format!(
            "the window's size is not recognised ({} and {} places)",
            textures.len(),
            screen.len()
        ));
    }
    let width = width(aspect);
    let cuts = textures
        .into_iter()
        .chain(screen)
        .map(|a| (a, word(img, a) & !(0xFFFF << 5) | (width as u32) << 5))
        .collect();
    Ok(Wide { width, cuts, rows })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RO: i64 = 0x8000;
    const DATA: i64 = 0x1_0000;
    const SIZE_1920: u32 = 0x5280_F001; // mov w1, #1920
    const SIZE_1080: u32 = 0x5280_8702; // mov w2, #1080
    const LDR: u32 = 0xF940_02E8; // ldr x8, [x23]
    const BLR: u32 = 0xD63F_0100; // blr x8
    const BL: u32 = 0x9400_0100;

    fn put(img: &mut [u8], at: i64, w: u32) {
        img[at as usize..at as usize + 4].copy_from_slice(&w.to_le_bytes());
    }
    fn calls() -> Vec<(String, i64)> {
        [
            "Screen::SetResolution_Injected",
            "Screen::get_width",
            "Camera::get_main_Injected",
            "Camera::get_projectionMatrix_Injected",
        ]
        .iter()
        .enumerate()
        .map(|(i, n)| (format!("UnityEngine.{n}"), 0x100 * (i as i64 + 1)))
        .collect()
    }
    /// two calls that size the window textures, a table of three names and their three functions
    fn unity() -> (Vec<u8>, Rel) {
        let mut img = vec![0u8; DATA as usize + 0x1000];
        for at in [0x2000, 0x2100] {
            put(&mut img, at, SIZE_1080);
            put(&mut img, at + 8, SIZE_1920);
            put(&mut img, at + 12, LDR);
            put(&mut img, at + 16, BLR);
        }
        // the leaf that gives the screen's size: mov w8, #1920; str w8, [x1]; mov w8, #1080; str w8, [x2]
        for (i, w) in [
            0x5280_F008,
            0xB900_0028,
            0x5280_8708,
            0xB900_0048,
            0xD65F_03C0,
        ]
        .into_iter()
        .enumerate()
        {
            put(&mut img, 0x1000 + 4 * i as i64, w);
        }
        let mut rel = Rel::default();
        for (i, n) in [
            "UnityEngine.CanvasGroup::get_alpha_Injected",
            CANVAS,
            "UnityEngine.Canvas::get_worldCamera",
        ]
        .iter()
        .enumerate()
        {
            let s = RO + 0x100 * (i as i64 + 1);
            img[s as usize..s as usize + n.len()].copy_from_slice(n.as_bytes());
            rel.insert(DATA + 0x40 + 8 * i as i64, s);
            rel.insert(DATA + 0x58 + 8 * i as i64, 0x3000 + 0x10 * i as i64);
        }
        (img, rel)
    }

    #[test]
    fn the_window_textures_and_the_canvas_entry() {
        let (img, rel) = unity();
        let w = find_wide(&img, &rel, &calls(), RO, RO, DATA, 2.1678).unwrap();
        // mov w1, #2340 and mov w8, #2340
        assert_eq!(
            w.cuts,
            vec![
                (0x2008, 0x5281_2481),
                (0x2108, 0x5281_2481),
                (0x1000, 0x5281_2488)
            ]
        );
        assert_eq!(
            (
                width(16.0 / 9.0),
                width(1.6),
                width(2556.0 / 1179.0),
                width(21.0 / 9.0),
                width(3.6)
            ),
            (1920, 1920, 2340, 2520, 2560)
        );
        let head = w.header();
        assert!(head.starts_with("# WIDE_SCREEN\t0x924\n"), "{head}");
        assert!(
            head.contains(&format!(
                "# UNITY_W:canvas_size_entry\t{:#x}\n",
                DATA + 0x60
            )),
            "{head}"
        );
        assert!(head.contains("# UNITY_W:set_resolution\t0x100\n") && !head.contains("_hz"));
        assert!(
            head.lines()
                .all(|l| l.split('\t').next().unwrap().len() <= 2 + 47)
        ); // the engine reads a key with %47s
    }

    #[test]
    fn a_game_s_own_1920_by_1080_is_left_alone() {
        let (mut img, rel) = unity();
        // new RenderTexture(1920, 1080): a direct call
        put(&mut img, 0x4000, SIZE_1920);
        put(&mut img, 0x4004, SIZE_1080);
        put(&mut img, 0x4008, BL);
        assert_eq!(
            find_wide(&img, &rel, &calls(), RO, RO, DATA, 2.1678)
                .unwrap()
                .cuts
                .len(),
            3
        );
        // a third place far from the two others: which one is the window's?
        put(&mut img, 0x4008, BLR);
        assert!(find_wide(&img, &rel, &calls(), 0x7000, RO, DATA, 2.1678).is_ok());
        put(&mut img, 0x7000, SIZE_1920);
        put(&mut img, 0x7004, SIZE_1080);
        put(&mut img, 0x7008, BLR);
        assert!(
            find_wide(&img, &rel, &calls(), RO, RO, DATA, 2.1678)
                .unwrap_err()
                .contains("4 and 1 places")
        );
    }

    #[test]
    fn without_what_the_engine_needs_nothing_changes() {
        let (img, rel) = unity();
        assert!(find_wide(&img, &rel, &calls()[1..], RO, RO, DATA, 2.1678).is_err());
        assert!(find_wide(&img, &rel, &calls()[..2], RO, RO, DATA, 2.1678).is_err());
        assert!(
            find_wide(&img, &Rel::default(), &calls(), RO, RO, DATA, 2.1678)
                .unwrap_err()
                .contains("interface")
        );
        assert!(find_wide(&vec![0u8; img.len()], &rel, &calls(), RO, RO, DATA, 2.1678).is_err());
        // no size of the screen
        let mut blind = img.clone();
        put(&mut blind, 0x1000, 0xD503_201F);
        assert!(find_wide(&blind, &rel, &calls(), RO, RO, DATA, 2.1678).is_err());
        // a table whose functions are not all there
        let mut short = Rel::default();
        rel.iter()
            .filter(|&(k, _)| k != DATA + 0x68)
            .for_each(|(k, v)| short.insert(k, v));
        assert!(find_wide(&img, &short, &calls(), RO, RO, DATA, 2.1678).is_err());
    }
}
