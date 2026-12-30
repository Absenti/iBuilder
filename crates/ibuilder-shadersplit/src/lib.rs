//! `ibuilder-shadersplit`: the shader split of the engine (`gfx/tools/shader_split.py`) and the phone's wrapper of it (`gameapp/shader_device.py`: `split`, `JobMemo`) in Rust.
//!
//! Input: the game's RomFS (a `DMROMFS1` image or a folder), its `main` NSO, the add-on content roots, the game's profile folder. Output: `pkg/{ps,vs,cs,gs}_{data,main}.bin`
//! (`BTCDBTCD` records: key, control section, code area) and `tables/{shader_map,shader_facts,shader_pairs,pso_pairs}.tsv`, byte-identical to the Python's.
//! See `docs/shaders/SHADERSPLIT-RUST.md` for the Python-to-Rust table, what is verified and the containers this port does not read ([`error::Failure::Unsupported`]).

// No `unsafe` anywhere but `aes::hw` (the ARMv8 AES instructions behind one documented boundary, see `aes.rs`): `deny`, not `forbid`, so that one module can allow it.
#![deny(unsafe_code)]

pub mod aes;
pub mod apf;
pub mod archive;
pub mod bethesda;
pub mod bl;
pub mod bpak;
pub mod builtin_oodle;
pub mod bytes;
pub mod bzip2;
pub mod carve;
pub mod casc;
pub mod codecs;
pub mod cpck;
pub mod cpk;
pub mod cra;
pub mod ctl;
pub mod datnx;
pub mod dbx;
pub mod diesel;
pub mod drp;
pub mod easf;
pub mod error;
pub mod falcom;
pub mod forge;
pub mod frostbite;
pub mod game;
pub mod gdat;
pub mod glslc;
pub mod godot_pck;
pub mod halley_pack;
pub mod hvp;
pub mod idcl;
pub mod idtech_res;
pub mod iga;
pub mod image;
pub mod inflate;
pub mod jobs;
pub mod keen_pak;
pub mod kha;
pub mod kit;
pub mod ktgl;
pub mod liquid;
pub mod live;
pub mod lspk;
pub mod lzma1;
pub mod lzx;
pub mod memo;
pub mod metaltech;
pub mod mvgl;
pub mod nlg;
pub mod nsgz;
pub mod nvn;
pub mod nxcx;
pub mod nxsd;
pub mod oodle;
pub mod pak2;
pub mod parc;
pub mod pdat;
pub mod ppkg;
pub mod pyjson;
pub mod rage_wad;
pub mod readers;
pub mod record;
pub mod redengine;
pub mod renderdragon;
pub mod rpf6;
pub mod rpkg;
pub mod rt;
pub mod saber;
pub mod scan;
pub mod scan_types;
pub mod sharc;
pub mod smash_arc;
pub mod snowdrop;
pub mod source;
pub mod spelunky;
pub mod spill;
pub mod split;
pub mod telltale;
pub mod tiger;
pub mod trinity;
pub mod ttdat;
pub mod uepak;
pub mod uestore;
pub mod unity;
pub mod unity_bundle;
pub mod vbf;
pub mod vc;
pub mod vfs2;
pub mod vfs3;
pub mod vfs3_early;
pub mod ycd;
// generated file, kept exactly as tools/gen_known_trees.py writes it (rustfmt would reflow it, so a regeneration would not reproduce the committed text)
#[rustfmt::skip]
mod unity_trees;
pub mod zlibx;
pub mod zstd;

pub use builtin_oodle::BuiltinOodle;
pub use carve::CarveLimits;
pub use error::{Failure, SplitError};
pub use oodle::{OodleDecoder, is_oodle_error};
pub use split::{
    CARVE_DEFAULT_ON, Carve, JobGate, NoGate, SplitOptions, SplitStats, split, split_version,
};
pub use zstd::{Ruzstd, Zstd};
