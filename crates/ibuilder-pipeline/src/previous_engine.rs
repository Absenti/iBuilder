//! « Lancer avec le moteur d'origine »: a game built by an earlier version of the app is booted as it is, with the engine it was built with, instead of being
//! rebuilt.
//!
//! WHY IT CAN BE.  A built framework CONTAINS the host it was grafted onto (docs/HOST-OTA.md §5), and its files (`extract/flat`, the RomFS image,
//! `profile.tsv`, the shader library of THAT host's chain) were made by the same app: a consistent set. The later app only brings the interface with the host:
//! it does without an optional symbol the host lacks (`HostSurfaceProbe`), and a change of the interface itself is `HYPER_ABI_VERSION`, stamped with the build.
//!
//! WHAT IS CHECKED, here and only here (the shelf and the boot both ask [`verdict`]):
//! * a stamp that names a build (an unstamped framework: nobody can say which engine it holds);
//! * not signed for export only (never booted here, see `boot_only`);
//! * the stamp's `hyper_abi=` (1 when the line is absent) is this app's [`HYPER_ABI_VERSION`];
//! * the library of the framework's own chain is still in the game's pack: the stamp's `shader_chain=`, or for an older stamp the ONE chain the pack holds
//!   (two: refused), and that engine reads it as it is stored (compressed: `shader_lib_pack=1`). A game whose split found no shader (`<id>.none`) or a GL /
//!   Vulkan layer pack needs no chain.
//!
//! THE BOOT.  `boot_only` boots it with the chain set to the framework's own and `shader_build=0` (this app's translator does not make the old chain), and the
//! engine marker names it `previous`, so the OTA engine history does not judge the active engine on it.

use crate::state::parse_framework_stamp;
use crate::tsv::map_has_rows;
use crate::util::{is_dir, is_file, list_names};
use std::path::{Path, PathBuf};

/// `HYPER_ABI_VERSION` of `contracts/hyper_abi.h` (a test reads the header): the interface between the app and the host. Bump both together when a symbol the app calls in the
/// host changes its meaning: every game built before then is rebuilt instead of booted with its own engine.
pub const HYPER_ABI_VERSION: u32 = 1;

/// The value a stamp written before `hyper_abi=` existed stands for: the version was 1 from the first commit until the line was added.
pub const HYPER_ABI_BEFORE_STAMPS: u32 = 1;

/// What the boot marker (`Documents/engine/boot.marker`) names when the framework's own engine runs: not an OTA engine of the history, not the bundled one.
pub const PREVIOUS_ENGINE_MARKER: &str = "previous";
/// The config key `boot::boot_only` sets (for that run only) when it boots a framework with its own engine: nothing in that run may replace the game's library.
pub const PREVIOUS_ENGINE_CFG: &str = "previous_engine";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Bootable with its own engine. `chain`: the chain of its library (empty: the game needs none: no shader, or a GL / Vulkan layer pack).
    Bootable { chain: String },
    /// Not bootable as it is; the reason, in French, for the shelf and the log.
    Refused(String),
}

/// A library file of the pack: `b-<12 hex>` (a folder) or `b-<12 hex>.img`. Its chain.
fn library_chain(name: &str) -> Option<&str> {
    let rest = name.strip_prefix("b-")?;
    let chain = rest.strip_suffix(".img").unwrap_or(rest);
    (chain.len() == 12 && chain.bytes().all(|c| c.is_ascii_hexdigit())).then_some(chain)
}

/// The chains whose library the pack holds, sorted, once each.
pub fn pack_chains(pack: &Path) -> Vec<String> {
    let mut chains: Vec<String> = list_names(pack)
        .iter()
        .filter_map(|n| library_chain(n))
        .map(str::to_string)
        .collect();
    chains.sort();
    chains.dedup();
    chains
}

/// `Documents/shaders/<profile>/<id>.none`: the split found no shader for this game.
fn none_marker(pack: &Path) -> PathBuf {
    let mut s = pack.as_os_str().to_owned();
    s.push(".none");
    PathBuf::from(s)
}

/// Why a framework built for the app/host interface `abi` cannot run in an app whose interface is `app_hyper_abi` (`u32::MAX`: a value that is not a number), or `None`.
pub fn abi_refusal(abi: u32, app_hyper_abi: u32) -> Option<String> {
    (abi != app_hyper_abi).then(|| {
        format!(
            "l'interface entre l'app et le moteur a changé (version {} → {app_hyper_abi}) : son moteur ne peut plus tourner dans cette app",
            if abi == u32::MAX {
                "inconnue".to_string()
            } else {
                abi.to_string()
            }
        )
    })
}

/// Can the framework stamped `stamp` (the text of `gameapp.framework`; `None`: no stamp) be booted with its own engine, with `pack` (`Documents/shaders/<profile>/<id>`) its
/// game's shader pack, by an app whose interface is `app_hyper_abi`?
pub fn verdict(stamp: Option<&str>, pack: &Path, app_hyper_abi: u32) -> Verdict {
    let Some(s) = parse_framework_stamp(stamp) else {
        return Verdict::Refused(
            "construit avant le suivi des versions : on ne sait pas quel moteur il contient".into(),
        );
    };
    if s.export_only {
        return Verdict::Refused(
            "signé pour l'export seulement : il ne se lance pas dans iBuilder".into(),
        );
    }
    if let Some(why) = abi_refusal(
        s.hyper_abi.unwrap_or(HYPER_ABI_BEFORE_STAMPS),
        app_hyper_abi,
    ) {
        return Verdict::Refused(why);
    }
    let chains = pack_chains(pack);
    let has_map = map_has_rows(&pack.join("shader_map.tsv"));
    let chain = match s.shader_chain {
        Some(c) => c,
        None => match chains.as_slice() {
            [one] if has_map => one.clone(),
            [_, _, ..] => {
                return Verdict::Refused(format!(
                    "sa bibliothèque de shaders a plusieurs versions ({}) : celle de son moteur ne peut pas être reconnue",
                    chains.join(", ")
                ));
            }
            _ => String::new(),
        },
    };
    if !chain.is_empty() && has_map && chains.contains(&chain) {
        // a build of a later app that ended before the framework, on a drive too full to keep both libraries (`shaders::stage_library`)
        if !s.reads_packed_library
            && std::fs::File::open(pack.join(format!("b-{chain}.img")))
                .is_ok_and(|f| ibuilder_libpack::holds_records(&f))
        {
            return Verdict::Refused(
                "ses shaders ont été refaits compressés, et son moteur ne sait pas les lire : il faut le reconstruire"
                    .into(),
            );
        }
        return Verdict::Bootable { chain };
    }
    // A GL / Vulkan layer library is chain-free: the stamp names the app's chain all the same (every build writes it), and no `b-<chain>.img` is there to find.
    if crate::layers::layer_of(pack).is_some() {
        return Verdict::Bootable {
            chain: String::new(),
        };
    }
    if chain.is_empty() {
        // no chain to look for: a game whose split found no shader; anything else has lost its library
        if is_file(&none_marker(pack)) {
            return Verdict::Bootable { chain };
        }
        return Verdict::Refused(
            "sa bibliothèque de shaders n'est plus là : il faut le reconstruire".into(),
        );
    }
    if !is_dir(pack) && is_file(&none_marker(pack)) {
        return Verdict::Bootable { chain };
    }
    Verdict::Refused(format!(
        "la bibliothèque de shaders de son moteur (chaîne {chain}) n'est plus là : il faut le reconstruire"
    ))
}

/// The text `ibuilder_framework_previous_engine` hands the app: `ok <chain>` (`ok` alone: no chain needed) or `no <reason>`.
pub fn verdict_text(v: &Verdict) -> String {
    match v {
        Verdict::Bootable { chain } if chain.is_empty() => "ok".to_string(),
        Verdict::Bootable { chain } => format!("ok {chain}"),
        Verdict::Refused(why) => format!("no {why}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const OLD: &str = "da51882ee408";
    const NEW: &str = "e35f77e5041d";

    fn pack_with(dir: &Path, libs: &[&str], map: bool) -> PathBuf {
        let pack = dir.join("shaders").join("default").join("0100F7E00C70E000");
        fs::create_dir_all(&pack).unwrap();
        for l in libs {
            fs::write(pack.join(l), b"lib").unwrap();
        }
        if map {
            fs::write(pack.join("shader_map.tsv"), "a\tb\n").unwrap();
        }
        pack
    }

    fn tmp(name: &str) -> PathBuf {
        let d =
            ibuilder_testkit::temp_dir().join(format!("ibnx-prev-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_header_and_the_constant_name_the_same_interface_version() {
        let h = fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/hyper_abi.h"),
        )
        .unwrap();
        let line = h
            .lines()
            .find(|l| l.starts_with("#define HYPER_ABI_VERSION"))
            .unwrap();
        let v: u32 = line
            .split_whitespace()
            .nth(2)
            .unwrap()
            .trim_end_matches('u')
            .parse()
            .unwrap();
        assert_eq!(v, HYPER_ABI_VERSION);
    }

    /// A build of 0.2.8 that put its compressed library in place and ended before the framework: the engine of 0.2.7 is still there and finds no shader in it.
    #[test]
    fn a_compressed_library_needs_an_engine_that_reads_it() {
        let d = tmp("packed");
        let pack = pack_with(&d, &[], true);
        let src = "fragment float4 main0() { return 1.0; }\n".repeat(300);
        let rec = ibuilder_libpack::stored("a_b.metal", src.as_bytes(), true).unwrap();
        let put = |file: &[u8]| {
            let img = crate::prepare::tests::make_image(&[("a_b.metal", file)]);
            fs::write(pack.join(format!("b-{NEW}.img")), img).unwrap();
        };
        let stamp = format!("app_build=B1\nframework_id=F1\nshader_chain={NEW}\nhyper_abi=1\n");
        let reads = format!("{stamp}shader_lib_pack=1\n");
        let ok = Verdict::Bootable { chain: NEW.into() };
        put(src.as_bytes());
        assert_eq!(verdict(Some(&stamp), &pack, 1), ok, "a plain one");
        put(&rec);
        assert!(matches!(
            verdict(Some(&stamp), &pack, 1),
            Verdict::Refused(why) if why.contains("reconstruire")
        ));
        assert_eq!(verdict(Some(&reads), &pack, 1), ok);
    }

    #[test]
    fn a_stamped_chain_whose_library_is_kept_boots_with_its_own_engine() {
        let d = tmp("stamped");
        let pack = pack_with(
            &d,
            &[&format!("b-{OLD}.img"), &format!("b-{OLD}.img.digests")],
            true,
        );
        let stamp = format!(
            "app_build=B1\nframework_id=F1\ngame=G\nbuilt=t\ncontent=\nshader_chain={OLD}\nhyper_abi=1\n"
        );
        assert_eq!(
            verdict(Some(&stamp), &pack, 1),
            Verdict::Bootable { chain: OLD.into() }
        );
        // the library went (a rebuild under another chain replaced it): refused, by name
        fs::remove_file(pack.join(format!("b-{OLD}.img"))).unwrap();
        fs::write(pack.join(format!("b-{NEW}.img")), b"lib").unwrap();
        match verdict(Some(&stamp), &pack, 1) {
            Verdict::Refused(why) => assert!(why.contains(OLD), "{why}"),
            v => panic!("{v:?}"),
        }
    }

    #[test]
    fn an_older_stamp_takes_the_one_chain_its_pack_holds_and_refuses_two() {
        let d = tmp("older");
        let pack = pack_with(&d, &[&format!("b-{OLD}.img")], true);
        let stamp = "app_build=B1\nframework_id=F1\ngame=G\nbuilt=t\ncontent=\n";
        assert_eq!(
            verdict(Some(stamp), &pack, 1),
            Verdict::Bootable { chain: OLD.into() }
        );
        fs::write(pack.join(format!("b-{NEW}")), b"lib").unwrap();
        assert!(matches!(
            verdict(Some(stamp), &pack, 1),
            Verdict::Refused(_)
        ));
        // a library with no shader map is no library
        let d2 = tmp("nomap");
        let pack2 = pack_with(&d2, &[&format!("b-{OLD}.img")], false);
        assert!(matches!(
            verdict(Some(stamp), &pack2, 1),
            Verdict::Refused(_)
        ));
    }

    #[test]
    fn the_interface_version_the_export_signature_and_a_missing_stamp_refuse() {
        let d = tmp("refuse");
        let pack = pack_with(&d, &[&format!("b-{OLD}.img")], true);
        let ok = format!("app_build=B1\nframework_id=F1\ngame=G\nshader_chain={OLD}\n");
        // no hyper_abi= line: the version every build had before it was stamped
        assert!(matches!(
            verdict(Some(&ok), &pack, 1),
            Verdict::Bootable { .. }
        ));
        assert!(matches!(verdict(Some(&ok), &pack, 2), Verdict::Refused(_)));
        let v2 = format!("{ok}hyper_abi=2\n");
        assert!(matches!(
            verdict(Some(&v2), &pack, 2),
            Verdict::Bootable { .. }
        ));
        assert!(matches!(verdict(Some(&v2), &pack, 1), Verdict::Refused(_)));
        let junk = format!("{ok}hyper_abi=x\n");
        assert!(matches!(
            verdict(Some(&junk), &pack, 1),
            Verdict::Refused(_)
        ));
        let export = format!("{ok}signature={}\n", crate::assemble::EXPORT_ONLY_SIGNATURE);
        assert!(matches!(
            verdict(Some(&export), &pack, 1),
            Verdict::Refused(_)
        ));
        assert!(matches!(verdict(None, &pack, 1), Verdict::Refused(_)));
        assert!(matches!(
            verdict(Some("game=G\n"), &pack, 1),
            Verdict::Refused(_)
        ));
    }

    #[test]
    fn a_game_without_shaders_or_with_a_layer_pack_needs_no_chain() {
        let d = tmp("nochain");
        let pack = d.join("shaders").join("default").join("0100AAAA00000000");
        fs::create_dir_all(pack.parent().unwrap()).unwrap();
        let stamp = "app_build=B1\nframework_id=F1\ngame=G\n";
        assert!(matches!(
            verdict(Some(stamp), &pack, 1),
            Verdict::Refused(_)
        ));
        fs::write(none_marker(&pack), "no shader\n").unwrap();
        assert_eq!(
            verdict(Some(stamp), &pack, 1),
            Verdict::Bootable {
                chain: String::new()
            }
        );
        // stamped with a chain but the split found no shader: nothing to look for either
        let with_chain = format!("{stamp}shader_chain={OLD}\n");
        assert_eq!(
            verdict(Some(&with_chain), &pack, 1),
            Verdict::Bootable { chain: OLD.into() }
        );
        let d2 = tmp("layer");
        let pack2 = d2.join("p");
        fs::create_dir_all(pack2.join("vk")).unwrap();
        fs::write(pack2.join("vk/vk_shaders.tsv"), "x\n").unwrap();
        assert_eq!(
            verdict(Some(stamp), &pack2, 1),
            Verdict::Bootable {
                chain: String::new()
            }
        );
    }

    #[test]
    fn the_text_the_app_reads() {
        assert_eq!(
            verdict_text(&Verdict::Bootable { chain: OLD.into() }),
            format!("ok {OLD}")
        );
        assert_eq!(
            verdict_text(&Verdict::Bootable {
                chain: String::new()
            }),
            "ok"
        );
        assert_eq!(verdict_text(&Verdict::Refused("x".into())), "no x");
    }

    #[test]
    fn only_library_names_count_as_chains() {
        assert_eq!(library_chain(&format!("b-{OLD}.img")), Some(OLD));
        assert_eq!(library_chain(&format!("b-{OLD}")), Some(OLD));
        assert_eq!(library_chain(&format!("b-{OLD}.img.digests")), None);
        assert_eq!(library_chain("b-zz51882ee408"), None);
        assert_eq!(library_chain("shader_map.tsv"), None);
    }
}
