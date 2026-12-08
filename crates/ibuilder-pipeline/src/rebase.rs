//! Paths that follow the app's containers.
//!
//! iOS gives the app a new data container (`/var/mobile/Containers/Data/Application/<UUID>/`) and a new bundle
//! (`/var/containers/Bundle/Application/<UUID>/<Name>.app`) when the IPA is reinstalled or updated, and moves the contents of the data container along. A file the app wrote earlier with
//! ABSOLUTE paths (`Documents/gameapp.config`: `framework_out`, `profile`, `romfs`, `extract_out`, `exe_dir`, `patched_dir`, `nup`, `shader_manifest`, `shader_packs` ...) then names a container
//! that no longer exists, although every file it names is in the new one (device log: « boot-only: no built framework at '.../CA06A73C-.../Documents/DmGameProbe.framework/DmGameProbe' »).
//!
//! Two different rules, because the two roots are different things:
//! * a path in the DATA container is rebased onto the CURRENT container: the files moved with it;
//! * a path in the BUNDLE (`host_dylib`, an exported game's `framework_out`) is replaced by the CURRENT bundle's: the old bundle is gone, and its files are not data that moved, they are
//!   whatever this install of the app ships.
//!
//! The current roots are derived from the directories the app hands the library (`documents_dir`, `bundle_dir`), never from the stale values. Only the container's own UUID differs between
//! installs: `/var/...` and `/private/var/...` name the same place (iOS reports either), so two paths that differ only by that prefix are the same root and nothing is rewritten.

use crate::config::Config;
use std::path::Path;

const DATA_MARKER: &str = "/Containers/Data/Application/";
const BUNDLE_MARKER: &str = "/Bundle/Application/";
const UUID_LEN: usize = 36;

/// `s[..end]` where `end` is the end of the `<UUID>` that follows `marker` (the part up to and including the UUID), when `s` has one.
fn uuid_end(s: &str, marker: &str) -> Option<usize> {
    let at = s.find(marker)? + marker.len();
    let id = s.get(at..at + UUID_LEN)?;
    let shaped = id.char_indices().all(|(i, c)| match i {
        8 | 13 | 18 | 23 => c == '-',
        _ => c.is_ascii_hexdigit(),
    });
    let end = at + UUID_LEN;
    (shaped && (end == s.len() || s.as_bytes()[end] == b'/')).then_some(end)
}

/// The data container root of `path` (`/var/mobile/Containers/Data/Application/<UUID>`), when it is inside one.
pub fn container_root(path: &str) -> Option<&str> {
    uuid_end(path, DATA_MARKER).map(|e| &path[..e])
}

/// The bundle root of `path` (`/var/containers/Bundle/Application/<UUID>/<Name>.app`), when it is inside one.
pub fn bundle_root(path: &str) -> Option<&str> {
    let e = uuid_end(path, BUNDLE_MARKER)?;
    let rest = path.get(e..)?.strip_prefix('/')?;
    let app = rest.split('/').next().filter(|c| c.ends_with(".app"))?;
    Some(&path[..e + 1 + app.len()])
}

/// `/private/var/x` and `/var/x` are the same place.
fn plain(root: &str) -> &str {
    root.strip_prefix("/private").unwrap_or(root)
}

/// What a rebase did to a value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Moved {
    Data,
    Bundle,
}

/// `value` with its stale data container (or stale bundle) replaced by the current one, when it has one that differs. `value` may hold several paths separated by `|` (`nsp_dlc`).
/// `None` when nothing needs to change.
pub fn rebase_value(
    value: &str,
    data_root: Option<&str>,
    bundle: Option<&str>,
) -> Option<(String, Moved)> {
    let mut moved = None;
    let parts: Vec<String> = value
        .split('|')
        .map(|part| {
            if !part.starts_with('/') {
                return part.to_string();
            }
            if let (Some(now), Some(old)) = (data_root, container_root(part))
                && plain(old) != plain(now)
            {
                moved = Some(Moved::Data);
                return format!("{now}{}", &part[old.len()..]);
            }
            if let (Some(now), Some(old)) = (bundle, bundle_root(part))
                && plain(old) != plain(now)
            {
                moved = Some(Moved::Bundle);
                return format!("{now}{}", &part[old.len()..]);
            }
            part.to_string()
        })
        .collect();
    moved.map(|m| (parts.join("|"), m))
}

/// What [`rebase_config`] changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rebased {
    /// the keys whose value moved to the current data container
    pub data: Vec<String>,
    /// the keys whose value moved to the current bundle
    pub bundle: Vec<String>,
    /// the stale data container root the first moved value named, and the current one
    pub from_data: Option<(String, String)>,
    pub from_bundle: Option<(String, String)>,
}

impl Rebased {
    pub fn is_empty(&self) -> bool {
        self.data.is_empty() && self.bundle.is_empty()
    }

    /// The one log line.
    pub fn line(&self) -> String {
        let mut parts = Vec::new();
        if let Some((from, to)) = &self.from_data {
            parts.push(format!(
                "{} data path(s) rebased onto the current container {to} (were under {from}): {}",
                self.data.len(),
                self.data.join(", ")
            ));
        }
        if let Some((from, to)) = &self.from_bundle {
            parts.push(format!(
                "{} bundle path(s) replaced by the current bundle {to} (were under {from}): {}",
                self.bundle.len(),
                self.bundle.join(", ")
            ));
        }
        format!(
            "config: the app was reinstalled or updated; {}",
            parts.join("; ")
        )
    }
}

/// Rewrite every value of `cfg` that names a stale data container or bundle. `docs` is the current `Documents`, `bundle` the current `.app`; either may be outside any container (a
/// Mac, a test): nothing is then rewritten for that root.
pub fn rebase_config(cfg: &mut Config, docs: &Path, bundle: Option<&Path>) -> Rebased {
    let docs = docs.to_string_lossy();
    let data_root = container_root(&docs).map(str::to_string);
    let bundle = bundle.map(|b| b.to_string_lossy().trim_end_matches('/').to_string());
    // the bundle is only a root when it has the shape of one: a test's folder is not
    let bundle = bundle.filter(|b| bundle_root(b).is_some());
    let mut out = Rebased::default();
    let keys: Vec<(String, String)> = cfg.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    for (k, v) in keys {
        let Some((new, how)) = rebase_value(&v, data_root.as_deref(), bundle.as_deref()) else {
            continue;
        };
        match how {
            Moved::Data => {
                if out.from_data.is_none() {
                    let old = v.split('|').find_map(container_root).unwrap_or_default();
                    out.from_data = Some((old.to_string(), data_root.clone().unwrap_or_default()));
                }
                out.data.push(k.clone());
            }
            Moved::Bundle => {
                if out.from_bundle.is_none() {
                    let old = v.split('|').find_map(bundle_root).unwrap_or_default();
                    out.from_bundle = Some((old.to_string(), bundle.clone().unwrap_or_default()));
                }
                out.bundle.push(k.clone());
            }
        }
        cfg.set(&k, new);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "CA06A73C-1111-4222-8333-444455556666";
    const B: &str = "484391C8-AAAA-4BBB-8CCC-DDDDEEEEFFFF";

    fn config_under(root: &str) -> Config {
        Config::parse(&format!(
            "extract_out={root}/Documents/extract\nexe_dir={root}/Documents/extract/ExeFS\npatched_dir={root}/Documents/extract/rewrite\n\
             framework_out={root}/Documents/DmGameProbe.framework/DmGameProbe\nprofile={root}/Documents/profile.tsv\nromfs={root}/Documents/extract/RomFS.img\n\
             shader_manifest={root}/Documents/shader_manifest\nshader_packs={root}/Documents/shaders/classic_v1\nnup={root}/Documents/games/G.nup\n\
             nsp_dlc={root}/Documents/a.nsp|{root}/Documents/b.nsp\nboot_seconds=0\ngame=G.nup\ncontent=dlc:a.nsp,b.nsp\n"
        ))
    }

    #[test]
    fn a_data_container_is_found_with_or_without_private() {
        let p = format!("/var/mobile/Containers/Data/Application/{A}/Documents/x");
        assert_eq!(
            container_root(&p),
            Some(&*format!("/var/mobile/Containers/Data/Application/{A}"))
        );
        let p = format!("/private/var/mobile/Containers/Data/Application/{A}");
        assert_eq!(container_root(&p), Some(p.as_str()));
        assert_eq!(
            container_root("/var/mobile/Containers/Data/Application/not-a-uuid/Documents"),
            None
        );
        assert_eq!(container_root("/Users/me/Documents/profile.tsv"), None);
        // a UUID followed by more name characters is not a UUID
        assert_eq!(
            container_root(&format!("/var/mobile/Containers/Data/Application/{A}x/D")),
            None
        );
    }

    #[test]
    fn a_bundle_root_ends_at_the_app() {
        let p =
            format!("/var/containers/Bundle/Application/{A}/iBuilderNX.app/host-prebuilt.dylib");
        assert_eq!(
            bundle_root(&p),
            Some(&*format!(
                "/var/containers/Bundle/Application/{A}/iBuilderNX.app"
            ))
        );
        assert_eq!(
            bundle_root(&format!("/var/containers/Bundle/Application/{A}/Other/x")),
            None
        );
    }

    #[test]
    fn a_config_of_container_a_reads_as_container_b_var_and_private_var() {
        for (stale, now) in [
            ("/var/mobile", "/var/mobile"),
            ("/private/var/mobile", "/private/var/mobile"),
            ("/var/mobile", "/private/var/mobile"),
            ("/private/var/mobile", "/var/mobile"),
        ] {
            let a = format!("{stale}/Containers/Data/Application/{A}");
            let b = format!("{now}/Containers/Data/Application/{B}");
            let mut cfg = config_under(&a);
            let docs = format!("{b}/Documents");
            let r = rebase_config(&mut cfg, Path::new(&docs), None);
            assert_eq!(r.data.len(), 10, "{stale} -> {now}: {:?}", r.data);
            assert_eq!(
                cfg.get("framework_out"),
                Some(&*format!("{b}/Documents/DmGameProbe.framework/DmGameProbe"))
            );
            assert_eq!(
                cfg.get("profile"),
                Some(&*format!("{b}/Documents/profile.tsv"))
            );
            assert_eq!(
                cfg.get("shader_packs"),
                Some(&*format!("{b}/Documents/shaders/classic_v1"))
            );
            assert_eq!(
                cfg.get("nsp_dlc"),
                Some(&*format!("{b}/Documents/a.nsp|{b}/Documents/b.nsp"))
            );
            // what is not a path is left alone
            assert_eq!(cfg.get("game"), Some("G.nup"));
            assert_eq!(cfg.get("content"), Some("dlc:a.nsp,b.nsp"));
            assert!(r.line().contains("rebased onto the current container"));
            assert!(
                !cfg.iter().any(|(_, v)| v.contains(A)),
                "no value names the old container any more"
            );
        }
    }

    #[test]
    fn the_same_container_is_not_touched_even_when_private_differs() {
        let a = format!("/var/mobile/Containers/Data/Application/{A}");
        let mut cfg = config_under(&a);
        let before = cfg.clone();
        let docs = format!("/private{a}/Documents");
        assert!(rebase_config(&mut cfg, Path::new(&docs), None).is_empty());
        assert_eq!(cfg, before);
    }

    #[test]
    fn outside_a_container_nothing_moves() {
        let a = format!("/var/mobile/Containers/Data/Application/{A}");
        let mut cfg = config_under(&a);
        let before = cfg.clone();
        assert!(rebase_config(&mut cfg, Path::new("/Users/me/Documents"), None).is_empty());
        assert_eq!(cfg, before);
    }

    #[test]
    fn a_stale_bundle_is_replaced_by_the_current_one_and_never_by_the_data_container() {
        let old = format!("/var/containers/Bundle/Application/{A}/iBuilderNX.app");
        let new = format!("/var/containers/Bundle/Application/{B}/iBuilderNX.app");
        let data = format!("/var/mobile/Containers/Data/Application/{B}");
        let mut cfg = Config::parse(&format!(
            "host_dylib={old}/host-prebuilt.dylib\nframework_out={old}/Frameworks/DmGameProbe.framework/DmGameProbe\nextract_out={data}/Documents/extract\n"
        ));
        let docs = format!("{data}/Documents");
        let r = rebase_config(&mut cfg, Path::new(&docs), Some(Path::new(&new)));
        assert_eq!(r.bundle, ["framework_out", "host_dylib"]);
        assert!(r.data.is_empty());
        assert_eq!(
            cfg.get("host_dylib"),
            Some(&*format!("{new}/host-prebuilt.dylib"))
        );
        assert_eq!(
            cfg.get("framework_out"),
            Some(&*format!(
                "{new}/Frameworks/DmGameProbe.framework/DmGameProbe"
            ))
        );
        assert_eq!(
            cfg.get("extract_out"),
            Some(&*format!("{data}/Documents/extract"))
        );
        // without a bundle the bundle paths stay as they are
        let mut cfg2 = Config::parse(&format!("host_dylib={old}/h\n"));
        assert!(rebase_config(&mut cfg2, Path::new(&docs), None).is_empty());
    }
}
