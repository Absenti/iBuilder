//! `ibuilder-shader`: the Rust side of stage 3 (the on-device shader translation).
//!
//! What is ported (see `docs/shaders/SHADER-RUST.md`): the **MSL post-rewrite chain** of `dmsh_build.py finish()` (what `tools/shader_post.py` runs), for pixel, vertex
//! and compute shaders: every step of those stages. [`PostError::Unported`] is returned only for a stage the chain does not cover (gs / hs / ds / ts / ms) and, with the
//! documented trigger, for what `docs/shaders/SHADER-RUST.md` section 1 lists as gated; an `Ok` result is byte-identical to the Python's by construction of the tests, never a guess.
#![forbid(unsafe_code)]

pub mod text;
// generated file, kept exactly as tools/gen_templates.py writes it (rustfmt would reflow it, so a regeneration would not reproduce the committed text)
#[rustfmt::skip]
pub mod templates;
pub mod air_audit;
pub mod ampere;
pub mod atomic;
pub mod bit0;
pub mod blend;
pub mod border;
pub mod cs;
pub mod difftest;
pub mod finish;
pub mod fp16_relax;
pub mod fsuint;
pub mod guards;
pub mod hmma;
pub mod interval;
pub mod metalwa;
pub mod minify;
pub mod oracle;
pub mod pervertex;
pub mod pool;
pub mod post;
pub mod pyre;
pub mod romfs;
pub mod side;
pub mod specialize;
pub mod steps;
pub mod tables;
pub mod tf;
pub mod tools;
pub mod utest;
pub mod vs;
pub mod wide;
pub mod zsnap;

pub use post::{Job, PostOut, Stage, post_rewrites};

/// The shader chain this stage 3 implements: `dmsh_chain.version()` of nxnative 9f59267e, whose Python finisher, rewrites, library ABI
/// (`finish::abi`) and split these crates port. A library is stamped with it (its name `b-<chain>.img` and every json's `chain`), and a build asked for another chain (the host's,
/// `shader_chain` from the host dylib) is refused by name: a library of these contents stamped with another chain's id would be accepted by that host and read wrong.
/// `scripts/rust-shader-chain.txt` says the same (package-ipa.sh pairs a host with this stage only when they agree; `tests/chain_id.rs` checks the two).
pub const CHAIN: &str = "bfe61e92d46e";

/// Descriptor of a supported upstream shader ABI chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChainSpec {
    pub id: &'static str,
    pub upstream: &'static str,
    pub active: bool,
}

/// Known upstream shader chains (`bfe61e92d46e` is active; `6c53446391cc` is legacy pre-pin).
pub const KNOWN_CHAINS: &[ChainSpec] = &[
    ChainSpec {
        id: "bfe61e92d46e",
        upstream: "nxnative 9f59267e",
        active: true,
    },
    ChainSpec {
        id: "52ce8b6964cb",
        upstream: "nxnative 4a226034 (NX2Apple v1.5.5 c2a619b3)",
        active: false,
    },
    ChainSpec {
        id: "802d58183c87",
        upstream: "nxnative c0c465fa (NX2Apple main 65e00769)",
        active: false,
    },
    ChainSpec {
        id: "297be8ad2fb8",
        upstream: "nxnative fdbc3d0d (NX2Apple main ee669d76)",
        active: false,
    },
    ChainSpec {
        id: "1c374d88f11f",
        upstream: "nxnative 12809b7d (NX2Apple main 3eaf86bc)",
        active: false,
    },
    ChainSpec {
        id: "e35f77e5041d",
        upstream: "nxnative 100a5f2 (NX2Apple v1.5.4)",
        active: false,
    },
    ChainSpec {
        id: "da51882ee408",
        upstream: "nxnative 2b67b381 (NX2Apple v1.5.3)",
        active: false,
    },
    ChainSpec {
        id: "ce42b3f44d72",
        upstream: "nxnative 34a7b06 (NX2Apple v1.5.2)",
        active: false,
    },
    ChainSpec {
        id: "6c53446391cc",
        upstream: "nxnative 033793f0 (legacy)",
        active: false,
    },
];

/// The refusal of a build for another chain than [`CHAIN`], by name
pub fn chain_mismatch(asked: &str) -> Option<String> {
    (asked != CHAIN).then(|| {
        format!(
            "[RED] shader chain {asked} asked (the host's), but this stage 3 builds libraries of chain {CHAIN} only (nxnative 9f59267e): a library it built would carry the id {asked} \
             with another chain's contents. Pair this app with a host of chain {CHAIN}, or an app whose stage 3 implements {asked}"
        )
    })
}

/// Why the chain did not produce an output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PostError {
    /// a step the crate does not port would (or might) fire on this shader: run the Python for it
    Unported(&'static str),
    /// the Python raises ValueError / exits in this step for this shader (its build reports the shader as failed)
    Failed { step: &'static str, msg: String },
}

impl std::fmt::Display for PostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PostError::Unported(s) => write!(f, "unported step `{s}` may fire on this shader"),
            PostError::Failed { step, msg } => write!(f, "{step}: {msg}"),
        }
    }
}
impl std::error::Error for PostError {}

pub(crate) fn failed(step: &'static str, msg: impl Into<String>) -> PostError {
    PostError::Failed {
        step,
        msg: msg.into(),
    }
}
