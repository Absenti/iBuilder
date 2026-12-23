//! The order a build translates in: the shaders the game asked for first.
//!
//! A build that is stopped (the app's Pause or Cancel, a kill by the system) keeps every shader it finished, and the next build takes them from the cache. What it finished first should be
//! what the game asks for first, so that a partial build already covers the title screen and the first area, and so that a later "translate the rest in the background" has a head to
//! stand on. The profile says what the game asked for:
//!
//! 1. **class 0**: the keys of `shader_seen.tsv` (the shaders a playtest met: the first column of each line);
//! 2. **class 1**: the keys the prewarm seed `pso_manifest.tsv` names, in the order it first names them (an `S` or `C` row names its shader, an `R` row its vertex and fragment shaders, which
//!    the row's pipeline key holds as two 24-byte names, an `M` row its mesh pipeline's shaders and its task shader);
//! 3. **class 2**: everything else, in the map's key order.
//!
//! A pixel shader that a paired vertex shader waits for takes the class of the best of those vertex shaders (it is finished first, `build::Sched`). Nothing the order does reaches an
//! output: the digests, the cache entries and the library (composed in name order from all of them) are what they would be in any other order. `BuildOptions::priority`
//! (default on; `IBUILDER_SHADER_PRIORITY=0` turns it off) and the two tables being in the profile folder are the whole of it: without `shader_seen.tsv` and `pso_manifest.tsv` there is
//! one class and the order is the map's, as it has always been.
use crate::game::Game;
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// the class of a key nothing names
pub const REST: u8 = 2;
/// what the classes are called in the log
pub const NAMES: [&str; 3] = [
    "the shaders of shader_seen.tsv",
    "the shaders of pso_manifest.tsv",
    "the rest",
];

/// What the profile says about the order: a class per named key, and the manifest's rank for class 1
#[derive(Debug, Default)]
pub struct Priority {
    class: HashMap<String, u8>,
    rank: HashMap<String, usize>,
}

/// a table's data lines split at tabs (blank lines and `#` comments left out); a missing file has none
fn rows(p: &Path) -> Vec<Vec<String>> {
    let Some(t) = crate::game::read_table(p) else {
        return Vec::new();
    };
    String::from_utf8_lossy(&t)
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| l.split('\t').map(str::to_string).collect())
        .collect()
}

/// `<key>_b` -> `<key>` (the manifest may name a library by its file stem)
fn bare(k: &str) -> &str {
    k.strip_suffix("_b").unwrap_or(k)
}

/// the two 24-byte names at the head of a pipeline key (`pso_skey`: 96 hex digits, vertex name then fragment name, each padded with zeros), as they read; `None` when it is not one
fn pipeline_names(h: &str) -> Option<(String, String)> {
    let h = h.get(..96)?;
    let mut b = [0u8; 48];
    for (i, o) in b.iter_mut().enumerate() {
        *o = u8::from_str_radix(h.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    let name = |s: &[u8]| {
        let end = s.iter().position(|c| *c == 0).unwrap_or(s.len());
        String::from_utf8_lossy(&s[..end]).into_owned()
    };
    Some((name(&b[..24]), name(&b[24..48])))
}

impl Priority {
    /// The profile folder's `shader_seen.tsv` and pipeline record (`Game::manifest_path`: `pso_manifest.tsv.gz` first, the only form v1.5.3 ships for most games, else
    /// `pso_manifest.tsv`) (`None`: neither is there, or neither names a key, so there is nothing to reorder)
    pub fn load(game: &Game) -> Option<Priority> {
        Priority::from_tables(&game.table("shader_seen.tsv"), &game.manifest_path())
    }

    pub fn from_tables(seen: &Path, manifest: &Path) -> Option<Priority> {
        let mut p = Priority::default();
        for r in rows(seen) {
            let k = r[0].trim();
            if k.len() == 16 {
                p.class.insert(k.to_string(), 0);
            }
        }
        let mut next = 0usize;
        let mut name = |p: &mut Priority, k: &str| {
            let k = bare(k.trim());
            if k.is_empty() || k == "-" || p.rank.contains_key(k) {
                return;
            }
            p.rank.insert(k.to_string(), next);
            next += 1;
            p.class.entry(k.to_string()).or_insert(1);
        };
        for r in rows(manifest) {
            match r[0].as_str() {
                "S" | "C" if r.len() > 1 => name(&mut p, &r[1]),
                "R" if r.len() > 1 => {
                    if let Some((v, f)) = pipeline_names(&r[1]) {
                        name(&mut p, &v);
                        name(&mut p, &f);
                    }
                }
                "M" if r.len() > 2 => {
                    if let Some((v, f)) = pipeline_names(&r[2]) {
                        name(&mut p, &v);
                        name(&mut p, &f);
                    }
                    name(&mut p, &r[1]);
                }
                _ => {}
            }
        }
        (!p.class.is_empty()).then_some(p)
    }

    /// 0, 1 or [`REST`]
    pub fn class_of(&self, key: &str) -> u8 {
        self.class.get(key).copied().unwrap_or(REST)
    }

    /// the sort key of a shader: its class, then for class 1 the manifest's order (the others keep the order they have: the sort is stable)
    fn sort_key(&self, key: &str) -> (u8, usize) {
        let c = self.class_of(key);
        (
            c,
            if c == 1 {
                self.rank.get(key).copied().unwrap_or(usize::MAX)
            } else {
                0
            },
        )
    }

    /// `keys` in the order the build takes them, and the class of each (by position)
    pub fn arrange(&self, keys: Vec<String>) -> (Vec<String>, Vec<u8>) {
        let mut v = keys;
        v.sort_by_cached_key(|k| self.sort_key(k));
        let c = v.iter().map(|k| self.class_of(k)).collect();
        (v, c)
    }
}

/// The classes of `keys` when there is no table to order by: all of them the first
pub fn no_priority(n: usize) -> Vec<u8> {
    vec![0; n]
}

/// Raises the class of a shader to the best class of the shaders that wait for it: `waiting[i]` lists the indices of the shaders waiting for shader `i`
pub fn inherit(class: &mut [u8], waiting: &[Vec<usize>]) {
    let own: Vec<u8> = class.to_vec();
    for (i, ws) in waiting.iter().enumerate() {
        if let Some(best) = ws.iter().map(|&w| own[w]).min() {
            class[i] = class[i].min(best);
        }
    }
}

/// `keys` named by nothing the profile says, for the log
pub fn counts(classes: &[u8]) -> [usize; 3] {
    let mut n = [0usize; 3];
    for c in classes {
        n[(*c as usize).min(2)] += 1;
    }
    n
}

/// The keys of the shaders of a class (a set, for the milestones)
pub fn keys_of(keys: &[String], classes: &[u8], class: u8) -> HashSet<String> {
    keys.iter()
        .zip(classes)
        .filter(|(_, c)| **c == class)
        .map(|(k, _)| k.clone())
        .collect()
}

/// Fast-boot partial shader build mode (generic for any game).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FastBootMode {
    #[default]
    Off,
    /// Prefer `shader_seen.tsv` + compute + paired pixel shaders; falls back to `pso_manifest` + non-effect shaders.
    SeenAndCore,
    /// Build `shader_seen` + `pso_manifest` + compute + all non-effect shaders (defers `/Effect/`).
    NoEffects,
}

impl FastBootMode {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "seen" | "fast" | "1" | "seen_and_core" => Self::SeenAndCore,
            "no_effects" | "noeffects" | "2" => Self::NoEffects,
            _ => Self::Off,
        }
    }
}

/// Returns true if a shader's source path belongs to particle/VFX effects that can safely be deferred.
pub fn is_effect_source(src: &str) -> bool {
    let lower = src.to_ascii_lowercase();
    lower.contains("/effect/")
        || lower.contains("/vfx/")
        || lower.contains("/particle/")
        || lower.contains("/particles/")
}

/// Selects a prioritized subset of shader keys for a fast-boot partial build, closed under the
/// pixel shaders its vertex shaders are paired with in `pairs`. Returns `None` when `mode == Off`, when the game has
/// fewer than 64 shaders, or when the subset already covers >= 95% of the shader map.
pub fn select_fast_boot_keys(
    map: &crate::game::ShaderMap,
    priority: Option<&Priority>,
    pairs: &HashMap<String, std::collections::BTreeSet<String>>,
    mode: FastBootMode,
) -> Option<Vec<String>> {
    let total = map.loc.len();
    if mode == FastBootMode::Off || total < 64 {
        return None;
    }
    let mut selected: HashSet<String> = HashSet::new();
    let has_seen = priority
        .map(|p| p.class.values().any(|&c| c == 0))
        .unwrap_or(false);

    for key in map.loc.keys() {
        let stage = map.stage_of.get(key).map(String::as_str).unwrap_or("");
        if matches!(stage, "cs" | "compute") {
            selected.insert(key.clone());
            continue;
        }
        let class = priority.map(|p| p.class_of(key)).unwrap_or(REST);
        let src = map.source_of.get(key).map(String::as_str).unwrap_or("");
        let keep = match mode {
            FastBootMode::Off => true,
            FastBootMode::SeenAndCore => {
                if has_seen {
                    class == 0
                } else {
                    class <= 1 || !is_effect_source(src)
                }
            }
            FastBootMode::NoEffects => class <= 1 || !is_effect_source(src),
        };
        if keep {
            selected.insert(key.clone());
        }
    }

    // A selected vertex shader needs its pixel partners (`vs_pad` reads their MSL). The other way depends on what the selection is made from. With a list of the shaders a play met, the
    // vertex shaders those pixel shaders are drawn with are on it too, and the pair table says something else: a game of single-stage programs pairs EVERY vertex shader with a cover of a
    // few pixel shaders (Pokopia: 17,958 with 2), so one of these brought the whole table along (27,046 shaders for a list of 8,297). Only a pixel shader none of whose vertex shaders is
    // selected brings them: it could not be drawn at all (a list made on another version of the game).
    // Without such a list a pixel shader brings its vertex shaders, to a fixed point: a vertex shader missing from the library is drawn without until it is translated, in play or before the
    // next start.
    let from_a_play = mode == FastBootMode::SeenAndCore && has_seen;
    let mut vs_of: HashMap<&str, Vec<&str>> = HashMap::new();
    for (vs, ps_set) in pairs {
        for ps in ps_set {
            vs_of.entry(ps.as_str()).or_default().push(vs.as_str());
        }
    }
    if from_a_play {
        let alone: Vec<&str> = vs_of
            .iter()
            .filter(|(ps, vs)| selected.contains(**ps) && !vs.iter().any(|v| selected.contains(*v)))
            .flat_map(|(_, vs)| vs.iter().copied())
            .filter(|v| map.loc.contains_key(*v))
            .collect();
        selected.extend(alone.into_iter().map(str::to_string));
        vs_of.clear();
    }
    let mut work: Vec<String> = selected.iter().cloned().collect();
    while let Some(k) = work.pop() {
        let partners = pairs
            .get(&k)
            .into_iter()
            .flatten()
            .map(String::as_str)
            .chain(vs_of.get(k.as_str()).into_iter().flatten().copied());
        for other in partners {
            if map.loc.contains_key(other) && selected.insert(other.to_string()) {
                work.push(other.to_string());
            }
        }
    }

    if selected.is_empty() || selected.len() * 100 >= total * 95 {
        return None;
    }
    let mut out: Vec<String> = selected.into_iter().collect();
    out.sort();
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pk(v: &str, f: &str) -> String {
        let mut b = [0u8; 48];
        b[..v.len()].copy_from_slice(v.as_bytes());
        b[24..24 + f.len()].copy_from_slice(f.as_bytes());
        let mut s: String = b.iter().map(|c| format!("{c:02x}")).collect();
        s.push_str("deadbeef"); // what follows the names in a real key
        s
    }

    #[test]
    fn the_names_of_a_pipeline_key_read_back() {
        let k = pk("aaaaaaaaaaaaaaaa_b", "bbbbbbbbbbbbbbbb");
        assert_eq!(
            pipeline_names(&k),
            Some((
                "aaaaaaaaaaaaaaaa_b".to_string(),
                "bbbbbbbbbbbbbbbb".to_string()
            ))
        );
        assert_eq!(pipeline_names("zz"), None);
        assert_eq!(pipeline_names(&"g".repeat(96)), None);
    }

    #[test]
    fn seen_first_then_the_manifest_in_its_order_then_the_rest() {
        let d = std::env::temp_dir().join(format!("ibsb-order-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let hex = |c: char| c.to_string().repeat(16);
        std::fs::write(
            d.join("seen.tsv"),
            format!("# seen\n{}\n{}\tx\n", hex('5'), hex('3')),
        )
        .unwrap();
        std::fs::write(
            d.join("man.tsv"),
            format!(
                "# seed\nS\t{}_b\tps\nR\t{}\nC\t{}\nS\t{}\nM\t-\t{}\n",
                hex('7'),
                pk(&hex('1'), &hex('3')),
                hex('9'),
                hex('7'),
                pk(&hex('2'), "")
            ),
        )
        .unwrap();
        let p = Priority::from_tables(&d.join("seen.tsv"), &d.join("man.tsv")).unwrap();
        assert_eq!(p.class_of(&hex('5')), 0);
        assert_eq!(p.class_of(&hex('3')), 0, "seen wins over the manifest");
        assert_eq!(p.class_of(&hex('7')), 1);
        assert_eq!(p.class_of(&hex('0')), REST);
        let keys: Vec<String> = ['0', '1', '2', '3', '5', '7', '9', 'a']
            .iter()
            .map(|c| hex(*c))
            .collect();
        let (v, c) = p.arrange(keys);
        let order: Vec<char> = v.iter().map(|k| k.chars().next().unwrap()).collect();
        // class 0 in the order given ('3' < '5'), class 1 in the manifest's order (7, 1, 9, 2), the rest in the order given ('0', 'a')
        assert_eq!(order, vec!['3', '5', '7', '1', '9', '2', '0', 'a']);
        assert_eq!(c, vec![0, 0, 1, 1, 1, 1, 2, 2]);
        assert_eq!(counts(&c), [2, 4, 2]);
        // a pixel shader inherits the class of the vertex shader that waits for it
        let mut cl = vec![2u8, 0, 2];
        inherit(&mut cl, &[vec![1], vec![], vec![]]);
        assert_eq!(cl, vec![0, 0, 2]);
        // the same record gzipped (v1.5.3 ships most games' pso_manifest.tsv.gz only): the same classes
        {
            use std::io::Write;
            let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            z.write_all(&std::fs::read(d.join("man.tsv")).unwrap())
                .unwrap();
            std::fs::write(d.join("man.tsv.gz"), z.finish().unwrap()).unwrap();
            let g = Priority::from_tables(&d.join("seen.tsv"), &d.join("man.tsv.gz")).unwrap();
            assert_eq!(g.class_of(&hex('7')), 1);
            assert_eq!(g.class_of(&hex('9')), 1);
        }
        // no table: nothing to order by
        assert!(Priority::from_tables(&d.join("none"), &d.join("none")).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn fast_boot_selects_seen_compute_and_paired_and_falls_back_generically() {
        let mut map = crate::game::ShaderMap::default();
        for i in 0..80 {
            let k = format!("{i:016x}");
            map.loc.insert(k.clone(), ("ps_data.bin".into(), i));
            let stage = if i == 5 {
                "cs"
            } else if i < 10 {
                "vs"
            } else {
                "ps"
            };
            let src = if i >= 40 {
                "/Effect/Fire.sh"
            } else {
                "/Shader/World.sh"
            };
            map.stage_of.insert(k.clone(), stage.into());
            map.source_of.insert(k, src.into());
        }
        let mut pairs = HashMap::new();
        // Vertex shader 0000...0001 pairs with effect pixel shader 0000...0050 (0x32 = 50)
        pairs.insert(
            format!("{:016x}", 1),
            [format!("{:016x}", 50)].into_iter().collect(),
        );

        let d = std::env::temp_dir().join(format!("ibsb-fastboot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("seen.tsv"), format!("{:016x}\n", 1)).unwrap();
        let prio = Priority::from_tables(&d.join("seen.tsv"), &d.join("missing")).unwrap();

        let sub = select_fast_boot_keys(&map, Some(&prio), &pairs, FastBootMode::SeenAndCore)
            .expect("subset expected");
        assert!(sub.contains(&format!("{:016x}", 1)));
        assert!(sub.contains(&format!("{:016x}", 5)), "compute always kept");
        assert!(
            sub.contains(&format!("{:016x}", 50)),
            "paired pixel shader pulled in"
        );
        assert_eq!(sub.len(), 3);

        // Generic game with NO shader_seen.tsv: NoEffects keeps non-effect + compute + pairs
        let no_fx =
            select_fast_boot_keys(&map, None, &pairs, FastBootMode::NoEffects).expect("subset");
        assert_eq!(no_fx.len(), 41, "40 non-effect + paired 50");
        assert!(no_fx.contains(&format!("{:016x}", 50)));
        assert!(!no_fx.contains(&format!("{:016x}", 60)));

        let _ = std::fs::remove_dir_all(&d);
    }

    /// With a list from a play a vertex shader brings its pixel shaders, and a pixel shader its vertex shaders only when none of them is selected; without one, both ways to a fixed point
    #[test]
    fn fast_boot_closes_the_vertex_pixel_pairs() {
        let k = |i: u32| format!("{i:016x}");
        let mut map = crate::game::ShaderMap::default();
        // 100 shaders: 0..10 vertex, 10..100 pixel, none an effect; 5 compute
        for i in 0..100u32 {
            map.loc.insert(k(i), ("ps_data.bin".into(), i64::from(i)));
            let stage = if i == 5 {
                "cs"
            } else if i < 10 {
                "vs"
            } else {
                "ps"
            };
            map.stage_of.insert(k(i), stage.into());
            let src = if i >= 50 {
                "/Effect/Fire.sh"
            } else {
                "/Shader/World.sh"
            };
            map.source_of.insert(k(i), src.into());
        }
        // pixel 60 is drawn with vertex 7; vertex 7 also pairs with pixel 70, and pixel 70 with vertex 8
        let mut pairs: HashMap<String, std::collections::BTreeSet<String>> = HashMap::new();
        pairs.insert(k(7), [k(60), k(70)].into_iter().collect());
        pairs.insert(k(8), [k(70)].into_iter().collect());
        // vertex 1..=4 are paired with a cover: the pixel shaders 80 and 81, whatever they are drawn with
        for v in 1..=4 {
            pairs.insert(k(v), [k(80), k(81)].into_iter().collect());
        }
        let d = std::env::temp_dir().join(format!("ibsb-fastboot-closure-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let picked = |seen: &[u32], mode| {
            let text: String = seen.iter().map(|i| format!("{}\n", k(*i))).collect();
            std::fs::write(d.join("seen.tsv"), text).unwrap();
            let prio = Priority::from_tables(&d.join("seen.tsv"), &d.join("missing"));
            select_fast_boot_keys(&map, prio.as_ref(), &pairs, mode)
                .expect("subset")
                .iter()
                .map(|s| u32::from_str_radix(s, 16).unwrap())
                .collect::<Vec<_>>()
        };
        let seen = FastBootMode::SeenAndCore;
        // the play met pixel 60 and no vertex shader of it: 7 comes, with the pixel shaders 7 needs, and nothing for 70, which can be drawn with 7 (5 is the compute shader)
        assert_eq!(picked(&[60], seen), [5, 7, 60, 70]);
        assert_eq!(picked(&[7, 60], seen), [5, 7, 60, 70]);
        // the cover and one of its vertex shaders: not the three others
        assert_eq!(picked(&[2, 80, 90], seen), [2, 5, 80, 81, 90]);
        // no list: the whole of a pair group comes along (0..50 are no effects)
        let all: Vec<u32> = (0..50).chain([60, 70, 80, 81]).collect();
        assert_eq!(picked(&[], FastBootMode::NoEffects), all);
        let _ = std::fs::remove_dir_all(&d);
    }
}
