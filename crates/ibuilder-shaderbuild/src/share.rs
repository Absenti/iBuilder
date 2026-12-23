//! Each distinct shader is finished once.
//!
//! A game ships the same program under many keys: a key covers the whole control section, whose bytes about the compile (counters, sizes, a name) nothing here reads. Asterix has 20,956 shaders of
//! which 4,918 are distinct, Pokopia 27,046 and 12,708. The first shader of a group is translated and finished; the others wait for it as a paired vertex shader waits for its pixel shaders
//! (`build::Sched`) and take its stored entry, with their own names in it. A shader the cache already holds is the first of its group ([`First::of_entry`]): a paused build goes on with what it
//! has.
//!
//! **What makes two shaders the same** ([`share_id`]) is everything the translator and the finisher are given but the key: the job (stage, answers, options, `c1`), the code, the paired shaders'
//! locations, `bf_want`, the mesh flag. Never the record: what no reader takes from it cannot decide an output, and what a reader takes is in the job. The rest of what decides a file (the tools,
//! the chain, the switches) is one for the whole build. What is the shader's own in the files is its key, its source and its `pc_paired`: the names of the files and the first
//! members of the reflection ([`Finisher::relabel_reflection`]).
//!
//! **Never when unsure**: a finisher that does not say what it reads, a stage whose files name other things (geometry, task, mesh), a file that holds the first shader's key where no name is
//! expected, a first shader that failed: each shader is then made on its own, as before.
//!
//! **Memory**: of a finished group stay its identity and [`First`] (some hundred bytes): the files are read back from the store.
use crate::cache::{DecodedPack, Meta, Stored};
use crate::finish::Finisher;
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

pub(crate) type ShareId = [u8; 32];

/// What the finishing of a group's first shader said besides its files: what the build counts and logs for every shader
#[derive(Debug, Default)]
pub(crate) struct First {
    pub key: String,
    pub compute: bool,
    pub direct_air: bool,
    pub air_fallback: Option<String>,
    pub side_fallbacks: Vec<String>,
    pub fp16_relaxed: usize,
    pub log: Vec<String>,
}

impl First {
    /// The shader `key` from its cache entry (`None`: why a file stayed a source is not in the entry, and the build could not count its copies as it counts the shaders it makes)
    pub fn of_entry(key: &str, stored: &Stored, air_emit: bool, compute: bool) -> Option<First> {
        let has = |suffix: &str| {
            let name = |n: &str| n.strip_prefix(key) == Some(suffix);
            stored.files.iter().any(|(n, _, _)| name(n))
        };
        let mut side_fallbacks = Vec::new();
        if air_emit {
            if !has("_b.metallib") || has("_bv.metal") || has("_bx.metal") || has("_bf.metal") {
                return None;
            }
            for (file, why) in [("_bp.metal", "side_bp"), ("_bd.metal", "side_bd")] {
                if has(file) {
                    side_fallbacks.push(why.to_string());
                }
            }
        }
        Some(First {
            key: key.to_string(),
            compute,
            side_fallbacks,
            ..First::default()
        })
    }

    /// its log lines for the shader `key`
    pub fn log_of<'a>(&'a self, key: &'a str) -> impl Iterator<Item = String> + 'a {
        self.log.iter().map(move |l| l.replace(&self.key, key))
    }
}

enum Group {
    /// the first is being made; these shaders (`Sched`'s indices) wait for it
    Making(Vec<usize>),
    Made(Arc<First>),
    /// the first failed: each shader on its own
    Apart,
}

/// What a shader that is taken does
pub(crate) enum Claim {
    /// it is made; the group's others wait until [`Groups::end`]
    First,
    /// it waits (`parked` was called): the first is being made
    Wait,
    /// it takes the files of this one
    Same(Arc<First>),
    /// it is made for itself
    Apart,
}

#[derive(Default)]
pub(crate) struct Groups(Mutex<HashMap<ShareId, Group>>);

impl Groups {
    /// `parked` runs before anybody can end the wait
    pub fn claim(&self, id: ShareId, me: usize, parked: impl FnOnce()) -> Claim {
        let mut g = self.0.lock().unwrap();
        match g.get_mut(&id) {
            None => {
                g.insert(id, Group::Making(Vec::new()));
                Claim::First
            }
            Some(Group::Making(waiting)) => {
                waiting.push(me);
                parked();
                Claim::Wait
            }
            Some(Group::Made(first)) => Claim::Same(first.clone()),
            Some(Group::Apart) => Claim::Apart,
        }
    }

    /// A shader that is there before the build starts (the first one known of a group stays)
    pub fn known(&self, id: ShareId, first: First) {
        self.0
            .lock()
            .unwrap()
            .entry(id)
            .or_insert_with(|| Group::Made(Arc::new(first)));
    }

    /// The first of a group is done (`None`: it failed); returns the shaders that waited for it
    pub fn end(&self, id: &ShareId, first: Option<First>) -> Vec<usize> {
        let now = first.map_or(Group::Apart, |f| Group::Made(Arc::new(f)));
        match self.0.lock().unwrap().insert(*id, now) {
            Some(Group::Making(waiting)) => waiting,
            _ => Vec::new(),
        }
    }
}

/// The identity of what is made of a shader. `inputs`: the digest of its job and code; `locs`: the locations of its paired shaders (`None`: no pair), for the build and for the finisher
pub(crate) fn share_id(
    inputs: &[u8; 32],
    build_locs: Option<&BTreeSet<u32>>,
    finisher_locs: Option<&BTreeSet<u32>>,
    bf_want: bool,
    mesh_vs: bool,
) -> ShareId {
    let mut h = Sha256::new();
    h.update(inputs);
    for locs in [build_locs, finisher_locs] {
        match locs {
            None => h.update([0]),
            Some(l) => {
                h.update([1]);
                h.update((l.len() as u64).to_le_bytes());
                for n in l {
                    h.update(n.to_le_bytes());
                }
            }
        }
    }
    h.update([u8::from(bf_want), u8::from(mesh_vs)]);
    h.finalize().into()
}

/// The entry of `first` as the entry of `key`. `None`, and the shader is made for itself: it cannot be read, or names the first where no name is expected
pub(crate) fn files_of(
    fin: &dyn Finisher,
    first: &First,
    stored: &Stored,
    key: &str,
) -> Option<DecodedPack> {
    let named = |n: &str| Some(format!("{key}{}", n.strip_prefix(first.key.as_str())?));
    let files = stored
        .read_all()
        .ok()?
        .into_iter()
        .map(|(n, d)| {
            let d = if n.strip_prefix(first.key.as_str())? == "_b.json" {
                fin.relabel_reflection(&d, &first.key, key)?
            } else if n.ends_with(".json")
                || memchr::memmem::find(&d, first.key.as_bytes()).is_some()
            {
                return None;
            } else {
                d
            };
            Some((named(&n)?, d))
        })
        .collect::<Option<Vec<_>>>()?;
    let m = &stored.meta;
    let meta = Meta {
        c1: m.c1.iter().map(|n| named(n)).collect::<Option<_>>()?,
        cb: match &m.cb {
            Some((k, _)) if *k != first.key => return None,
            cb => cb.as_ref().map(|(_, t)| (key.to_string(), t.clone())),
        },
        tables: m.tables,
        locs: m.locs.clone(),
    };
    Some((meta, files))
}
