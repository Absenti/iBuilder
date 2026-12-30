//! The integration tests of this crate, in one program: each file of `tests/` used to be linked on its own (seconds and tens of megabytes apiece). A test is
//! `<file>::<name>`: `cargo test -p ibuilder-shaderbuild --test all <file>::` runs one file.
//!
//! A new file goes here, or in a `[[test]]` of its own in Cargo.toml when it changes something the whole process shares (`crates/ibuilder-testkit/tests/every_test_runs.rs`
//! fails when a file is in neither).
#![allow(clippy::duplicate_mod)] // the shared helpers are a module of each file that uses them, as when it was a program of its own

#[path = "air_refused.rs"]
mod air_refused;
#[path = "atomic_writes.rs"]
mod atomic_writes;
#[path = "driver.rs"]
mod driver;
#[path = "first_sample_kill.rs"]
mod first_sample_kill;
#[path = "ids_agree_with_shadersplit.rs"]
mod ids_agree_with_shadersplit;
#[path = "in_memory_build.rs"]
mod in_memory_build;
#[path = "jobs_oracle.rs"]
mod jobs_oracle;
#[path = "jobs_synthetic.rs"]
mod jobs_synthetic;
#[path = "kept_cache.rs"]
mod kept_cache;
#[path = "live_cover_pad.rs"]
mod live_cover_pad;
#[path = "live_oracle.rs"]
mod live_oracle;
#[path = "prev_library.rs"]
mod prev_library;
#[path = "pv_fallback.rs"]
mod pv_fallback;
#[path = "real_build.rs"]
mod real_build;
#[path = "rt_build.rs"]
mod rt_build;
#[path = "same_shaders.rs"]
mod same_shaders;
#[path = "struct_dedup_fp16.rs"]
mod struct_dedup_fp16;
#[path = "tables_streamed.rs"]
mod tables_streamed;
#[path = "tessmesh_e2e.rs"]
mod tessmesh_e2e;
#[path = "tool_memo.rs"]
mod tool_memo;
#[path = "translate_oracle.rs"]
mod translate_oracle;
