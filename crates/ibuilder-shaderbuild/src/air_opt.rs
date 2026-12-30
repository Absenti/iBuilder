//! The AIR families the Mac they are written on cannot draw: 64-bit atomics on images need an Apple9 GPU, `vertex_value` an Apple10 one. A wrong picture that Metal accepts shows nowhere, so the
//! shaders of a family keep the Metal text (`opt:wide_atomics`, `opt:vertex_value` in `air_fallback.tsv`) until it has been seen right on a device, or the environment asks for it.
//!
//! - 64-bit atomics on images: seen on an iPhone 15 Pro (A17 Pro, iOS 27.2.1, 2026-12-28), and on. 43 rasterizers of Dragon's Dogma 2 and Resident Evil Requiem, some 1,000 pixels written by each: 42
//!   give the picture of their Metal text, and the 43rd differs as that text does from itself once Metal rounds exactly.
//! - `vertex_value`: no device to try it on yet, and off.
//!
//! The defaults are here, not in `ibuilder-air`: that crate's sources are `COMPILER_FP`, and one more change there makes every AIR library again. The choice is in the digest of the family's
//! own shaders alone (`key`), so turning one on makes those again and serves the rest from the cache.
use crate::key::pair_keyed;
use crate::pvmesh::{self, Kind};
use ibuilder_pipeline::env::rust_option;

const VERTEX_VALUE: bool = false;
const WIDE_ATOMICS: bool = true;

/// What a build asks of the AIR emitter
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AirOpt {
    /// `None`: a pixel shader with `vertex_value` becomes an AIR 2.8 library. Else why not
    pub vertex_value: Option<&'static str>,
    /// 64-bit atomics on images (`texture2d<ulong>`)
    pub wide_atomics: bool,
}

/// `IBUILDER_AIR_METAL4` (`1`: for this system, if it takes AIR 2.8; `other`: for another device, whatever this one is; `0`) and `IBUILDER_AIR_WIDE_ATOMICS` (`1`, `0`), else the defaults,
/// and for the atomics the text on a device before Apple9
pub fn wanted() -> AirOpt {
    of(
        rust_option("IBUILDER_AIR_METAL4").as_deref(),
        rust_option("IBUILDER_AIR_WIDE_ATOMICS").as_deref(),
        ibuilder_pipeline::sys::os_version().as_deref(),
        ibuilder_pipeline::sys::machine_model().as_deref(),
    )
}

fn on(v: Option<&str>, default: bool) -> bool {
    match v.map(str::trim) {
        Some("0" | "off" | "no" | "false") => false,
        Some("1" | "on" | "yes" | "true") => true,
        _ => default,
    }
}

fn of(metal4: Option<&str>, wide: Option<&str>, os: Option<&str>, model: Option<&str>) -> AirOpt {
    let other = metal4.is_some_and(|v| v.trim() == "other");
    AirOpt {
        vertex_value: if !other && !on(metal4, VERTEX_VALUE) {
            Some("opt:vertex_value")
        } else if !other && !os.is_some_and(takes_air_2_8) {
            Some("os:vertex_value")
        } else {
            None
        },
        wide_atomics: on(wide, WIDE_ATOMICS && !model.is_some_and(before_apple9)),
    }
}

/// `v`: "26.0", "27.3.1". iOS 26 and macOS 26 are the first to take AIR 2.8; one whose version is not known keeps the text
fn takes_air_2_8(v: &str) -> bool {
    v.split('.')
        .next()
        .and_then(|m| m.parse::<u32>().ok())
        .is_some_and(|m| m >= 26)
}

/// The iPhones and iPads known to come before Apple9 (A17 Pro, M3). Metal has no 64-bit atomic on an image there and refuses the pipeline, made from the text or from a library: the library would
/// only have the engine ask for the text and be refused again (`engine-patches-next/0996`). Any other name, a Mac's included, gets the library: a Mac builds for an iPhone it does not know
fn before_apple9(model: &str) -> bool {
    let numbers = |prefix: &str| -> Option<(u32, u32)> {
        let (a, b) = model.strip_prefix(prefix)?.split_once(',')?;
        Some((a.parse().ok()?, b.parse().ok()?))
    };
    numbers("iPhone").is_some_and(|(a, _)| a < 16)
        || numbers("iPad").is_some_and(|(a, b)| a < 15 || (a == 15 && b >= 7)) // iPad15,7 and 15,8: the A16 one, beside the M3 Airs
}

impl AirOpt {
    /// The digest of a shader whose cache entry holds a library the options decide: another one for each family that is on
    pub fn key(self, digest: String, kind: Kind, rec: &[u8]) -> String {
        let mut words = Vec::new();
        if self.vertex_value.is_none() && kind == Kind::PerVertexPixel {
            words.push("air_2_8".to_string());
        }
        if self.wide_atomics && pvmesh::wide_atomics(rec) {
            words.push("air_wide_atomics".to_string());
        }
        if words.is_empty() {
            digest
        } else {
            pair_keyed(&digest, &words)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pvmesh::tests::record;

    /// Per-vertex inputs wait until they are asked for; 64-bit atomics, seen right on a phone, are on unless they are refused
    #[test]
    fn the_defaults_and_what_the_environment_asks_for() {
        let default = of(None, None, Some("27.3"), None);
        assert_eq!(default.vertex_value, Some("opt:vertex_value"));
        assert!(default.wide_atomics);
        assert_eq!(of(Some("1"), None, Some("26.0"), None).vertex_value, None);
        for os in [Some("18.6.2"), Some("16.0"), Some(""), Some("x"), None] {
            assert_eq!(
                of(Some("1"), None, os, None).vertex_value,
                Some("os:vertex_value"),
                "{os:?}"
            );
            assert_eq!(of(Some("other"), None, os, None).vertex_value, None);
        }
        assert!(!of(None, Some("0"), None, None).wide_atomics);
        assert_eq!(of(Some("0"), Some("1"), Some("26.0"), None), default);
    }

    /// A GPU before Apple9 refuses 64-bit atomics on images whatever they are made from: nothing changes there
    #[test]
    fn a_device_before_apple9_keeps_the_text_of_the_atomics() {
        let wide = |wide, model| of(None, wide, None, Some(model)).wide_atomics;
        for old in [
            "iPhone12,1",
            "iPhone15,2",
            "iPhone15,5",
            "iPad13,18",
            "iPad14,11",
            "iPad15,7",
            "iPad15,8",
        ] {
            assert!(!wide(None, old), "{old}");
            assert!(wide(Some("1"), old), "{old}");
        }
        for new in [
            "iPhone16,1",
            "iPhone16,2",
            "iPhone17,3",
            "iPhone18,1",
            "iPad15,3",
            "iPad15,6",
            "iPad16,1",
            "iPad17,1",
            "arm64",
            "MacBookPro18,3",
            "",
        ] {
            assert!(wide(None, new), "{new}");
        }
    }

    /// The cache tells the two cases apart for the family's own shaders, and no other digest moves
    #[test]
    fn an_option_changes_the_digest_of_its_own_shaders() {
        let (off, vv, wide) = (
            of(None, Some("0"), None, None),
            of(Some("other"), Some("0"), None, None),
            of(None, None, None, None),
        );
        let pixel = record(5, &[0x3ad], true);
        let mut image = record(5, &[0x593], true);
        let at = 0x38 + 0x80;
        image[at + 9] = 2 << 1; // U64
        let plain = record(5, &[0x593], true); // U32
        let key = |o: AirOpt, r: &[u8]| o.key("d".into(), pvmesh::kind_of(r), r);
        assert_eq!(key(off, &pixel), "d");
        assert_ne!(key(vv, &pixel), "d");
        assert_eq!(key(wide, &pixel), "d");
        assert_eq!(key(off, &image), "d");
        assert_eq!(key(vv, &image), "d");
        assert_ne!(key(wide, &image), "d");
        assert_ne!(key(wide, &image), key(vv, &pixel));
        for o in [off, vv, wide] {
            assert_eq!(key(o, &plain), "d");
        }
    }
}
