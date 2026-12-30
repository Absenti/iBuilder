//! # ibuilder-pipeline
//!
//! The chain driver of the iPhone app: a port of `gameapp/gameapp_pipeline.py`, `gameapp/gameapp_shim.c` and the logic of the former C# app.
//!
//! * [`chain`]: the driver and the [`stage::Stage`] model (profile -> rewrite -> shaders -> assemble -> sign -> boot), result codes, the `ChainReport`.
//! * [`adapters`]: where the stage workers plug in. This crate depends on none of them.
//! * [`settings`], [`shaderpack`], [`profile`]: the settings/env-switch table, launcher.json, shader packs and the shader map, heap and address-space
//!   decisions.
//! * [`markers`], [`state`]: the run markers and the resume / boot-only state machine (`gameapp.running`, `.boot-only`, `.killed`, `.continue`, `.framework`,
//!   ...).
//! * [`timings`], [`logwindow`], [`memory`], [`thermal`], [`gate`], [`live`]: build timings, log rotation, memory lines, the thermal and memory gates, the
//!   live-shader queue.
//! * [`stop`]: the process-wide pause / cancel request that every long loop of the chain reads.
//! * `sys` (the only `unsafe`): the kernel's memory numbers, the address space, `dlopen` + the host's boot entry, the guest log redirection, the fatal-signal
//!   logger.
//!
//! No `fork`, `exec`, `posix_spawn` or `std::process::Command` anywhere: the chain starts no process.
//! Everything platform specific is `cfg`-gated (`target_vendor = "apple"` for Mach, `target_os = "ios"` for `os_proc_available_memory` and the early
//! reservation).

#![deny(unsafe_code)]

pub mod adapters;
pub mod assemble;
pub mod boot;
pub mod chain;
pub mod config;
pub mod ctx;
pub mod diag;
pub mod env;
pub mod error;
pub mod gate;
pub mod glcapture;
pub mod jit;
pub mod layers;
pub mod layout;
pub mod live;
pub mod log;
pub mod logwindow;
pub mod markers;
pub mod memfit;
pub mod memory;
pub mod mods;
pub mod nro;
pub mod packtar;
pub mod preflight;
pub mod prepare;
pub mod previous_engine;
pub mod profile;
pub mod profilepack;
pub mod rebase;
pub mod refresh;
pub mod rewrite;
pub mod romfs_defaults;
pub mod seedlist;
pub mod seedstore;
pub mod settings;
pub mod shaderpack;
pub mod shaders;
pub mod stage;
pub mod state;
pub mod stop;
pub mod testutil;
pub mod thermal;
pub mod timings;
pub mod trinity_steps;
pub mod tsv;
pub mod util;

#[allow(unsafe_code)]
pub mod sys;

#[cfg(any(test, feature = "mock"))]
pub mod mock;

pub use crate::chain::{ChainReport, run_chain};
pub use crate::ctx::{Ctx, View};
pub use crate::error::{PipelineError, Result};
