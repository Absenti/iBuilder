//! The types every reader shares: a found shader, the per-job context, a file's scan result.

use crate::ctl::{KeyRules, St, check, same_shader, skey};
use crate::error::{Failure, Res};
use crate::oodle::OodleDecoder;
use crate::unity::Trees;
use crate::zstd::Zstd;
use std::cell::RefCell;
use std::collections::HashMap;

/// `(where, stage, control section, code area)`: one shader found in a file
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shader {
    pub label: String,
    pub st: St,
    pub ctl: Vec<u8>,
    pub code: Vec<u8>,
}

impl Shader {
    pub fn new(label: impl Into<String>, st: St, ctl: &[u8], code: &[u8]) -> Shader {
        Shader {
            label: label.into(),
            st,
            ctl: ctl.to_vec(),
            code: code.to_vec(),
        }
    }
}

/// `check(label, st, ctl, code)` as the readers use it: `None` when the pair is consistent
pub fn why(st: St, ctl: &[u8], code: &[u8]) -> Res<Option<&'static str>> {
    check(st, ctl, code)
}

/// The tag `var_pairs` gives a tuple (the Python's tuples): a variation pair `(vertex or mesh key, pixel key)` (`shader_pairs.tsv`), a BAHS program variation (`'prog'`,
/// `pso_pairs.tsv`), a legacy Unity pass-input cover (`'cover'`: the `# cover:` section of `pso_pairs.tsv`, faf91a9d), a vertex / geometry pair (`'geo'`, `geo_pairs.tsv`, 610baa4d), or a
/// task / mesh / pixel triple (`'mesh'`, `mesh_pairs.tsv`, 685d2aec)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PairKind {
    Var,
    Prog,
    Cover,
    Geo,
    Mesh,
}

/// A pair of keys and its kind. A mesh triple is `(a: task key or '-', b: mesh key, c: pixel key or '-')`; `c` is empty for every other kind
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Pair {
    pub a: String,
    pub b: String,
    pub kind: PairKind,
    pub c: String,
}

impl Pair {
    pub fn new(a: impl Into<String>, b: impl Into<String>, kind: PairKind) -> Pair {
        Pair {
            a: a.into(),
            b: b.into(),
            kind,
            c: String::new(),
        }
    }
}

/// What `scan_file` returns beside the shaders: the Unity type trees this file carries, a deferred Unity scan (`DeferredUnity`, 34a7b06: the trees the file gave before it met a
/// serialized file without one, kept where `'defer'` dropped them; for a CPK job, the indices of its entries to scan again), or `('unreadable', why, count)`
#[derive(Clone, Debug)]
pub enum Extra {
    Trees(Trees),
    Defer(Trees, Option<Vec<usize>>),
    Unreadable { why: String, count: usize },
}

/// `(relative path, {key: shader} in first-seen order, pairs, extra)`
#[derive(Clone, Debug)]
pub struct FileResult {
    pub rel: String,
    pub uniq: Vec<(String, Shader)>,
    pub pairs: Vec<Pair>,
    pub extra: Extra,
}

impl FileResult {
    pub fn empty(rel: &str) -> FileResult {
        FileResult {
            rel: rel.to_string(),
            uniq: Vec::new(),
            pairs: Vec::new(),
            extra: Extra::Trees(Trees::new()),
        }
    }
}

/// `_filter_target_nvn2(res, want)` (nxnative 4a226034): with a known target generation, only the shaders of that generation (NVN2 control section or not) stay, and the pairs that
/// name a key left out go too (`'-'` stands for no key in a mesh triple). A deferred Unity scan and an unreadable file are left as they are
pub fn filter_target_nvn2(mut r: FileResult, want: Option<bool>) -> FileResult {
    let Some(want) = want else { return r };
    if r.uniq.is_empty() || !matches!(r.extra, Extra::Trees(_)) {
        return r;
    }
    let n = r.uniq.len();
    r.uniq.retain(|(_, v)| crate::ctl::nvn2_ctl(&v.ctl) == want);
    if r.uniq.len() == n {
        return r;
    }
    let kept: std::collections::HashSet<&str> = r.uniq.iter().map(|(k, _)| k.as_str()).collect();
    let ok = |k: &str| k == "-" || kept.contains(k);
    r.pairs
        .retain(|p| ok(&p.a) && ok(&p.b) && (p.kind != PairKind::Mesh || ok(&p.c)));
    r
}

/// What a scan job needs besides the bytes: the profile's key rule, the zstd, Unity's common strings and borrowed trees, the dictionaries, the log, and the files of the roots
/// (the readers that go through a sibling file: `.dict` beside `.data`, `.pkiswitch` beside `.pkdswitch`, ...). One per job (the BAHS variation labels are local to it).
pub struct Ctx<'a> {
    pub rules: &'a KeyRules,
    pub zstd: &'a dyn Zstd,
    pub common: Option<&'a HashMap<u32, String>>,
    /// `TREES`: the Shader / ComputeShader type trees borrowed in the second pass (empty in the first)
    pub borrowed: &'a Trees,
    /// `ZDICTS`: zstd dictionaries by ID
    pub zdicts: &'a HashMap<u32, Vec<u8>>,
    pub log: &'a (dyn Fn(&str) + Sync),
    pub files: &'a crate::split::FileIndex,
    /// Optional Oodle / LZ5 decoder (game's own decoder in-process or via `dmhost`).
    pub oodle: Option<&'a dyn OodleDecoder>,
    /// `BAHS_VAR`: BAHS entry label to the program variation it belongs to
    pub bahs_var: RefCell<HashMap<String, String>>,
    /// `TARGET_NVN2` (nxnative 4a226034): whether the target program's SDK is Switch 2 (`Some(true)`: Ounce / NVN2), Switch 1 (`Some(false)`), or unknown (`None`, no `sdk` beside
    /// main). Retro Studios' RFRM forms are read for their NVN2 chunks when it is `Some(true)`, for their SNVN chunks otherwise
    pub target_nvn2: Option<bool>,
}

impl<'a> Ctx<'a> {
    pub fn skey(&self, ctl: &[u8], code: &[u8]) -> Res<String> {
        skey(self.rules, ctl, code)
    }
    pub fn same_shader(&self, a: &Shader, b: &Shader) -> Res<bool> {
        same_shader(self.rules, (&a.ctl, &a.code), (&b.ctl, &b.code))
    }
    pub fn print(&self, line: &str) {
        (self.log)(line)
    }
}

/// `uniq_keys(found)`: one entry per key, the first copy; a key whose two copies differ is `red()`
pub fn uniq_keys(cx: &Ctx<'_>, found: Vec<Shader>) -> Res<Vec<(String, Shader)>> {
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut uniq: Vec<(String, Shader)> = Vec::new();
    for s in found {
        let key = cx.skey(&s.ctl, &s.code)?;
        if let Some(&i) = index.get(&key) {
            if !cx.same_shader(&uniq[i].1, &s)? {
                return Err(Failure::Red(format!(
                    "key {key} is the same but the control section or code area differs ({})",
                    s.label
                )));
            }
            continue;
        }
        index.insert(key.clone(), uniq.len());
        uniq.push((key, s));
    }
    Ok(uniq)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bethesda::testkit::{nvn2, shader};

    /// nxnative 4a226034 (`_filter_target_nvn2`): the other generation's shaders and the pairs that name them go; no target keeps everything; a deferred scan is left alone
    #[test]
    fn target_generation_filter() {
        let (c1, k1) = shader(1, St::Vs, 0x100);
        let (c2, k2) = nvn2(2, St::Vs, 0xd8, 0x100);
        let (c3, k3) = nvn2(3, St::Ps, 0xd8, 0x100);
        let r = FileResult {
            rel: "a".into(),
            uniq: vec![
                ("k1".into(), Shader::new("/a#1", St::Vs, &c1, &k1)),
                ("k2".into(), Shader::new("/a#2", St::Vs, &c2, &k2)),
                ("k3".into(), Shader::new("/a#3", St::Ps, &c3, &k3)),
            ],
            pairs: vec![
                Pair::new("k1", "k3", PairKind::Var),
                Pair::new("k2", "k3", PairKind::Var),
                Pair {
                    a: "-".into(),
                    b: "k2".into(),
                    kind: PairKind::Mesh,
                    c: "k1".into(),
                },
            ],
            extra: Extra::Trees(Trees::new()),
        };
        let keys = |r: &FileResult| r.uniq.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>();
        let two = filter_target_nvn2(r.clone(), Some(true));
        assert_eq!(keys(&two), ["k2", "k3"]);
        assert_eq!(two.pairs, [Pair::new("k2", "k3", PairKind::Var)]);
        let one = filter_target_nvn2(r.clone(), Some(false));
        assert_eq!(keys(&one), ["k1"]);
        assert!(one.pairs.is_empty());
        assert_eq!(filter_target_nvn2(r.clone(), None).uniq.len(), 3);
        let mut d = r;
        d.extra = Extra::Defer(Trees::new(), None);
        assert_eq!(filter_target_nvn2(d, Some(true)).uniq.len(), 3);
    }
}
