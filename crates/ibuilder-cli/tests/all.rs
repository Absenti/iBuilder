//! The integration tests of this crate, in one program: each file of `tests/` used to be linked on its own (seconds and tens of megabytes apiece). A test is
//! `<file>::<name>`: `cargo test -p ibuilder-cli --test all <file>::` runs one file.
//!
//! A new file goes here, or in a `[[test]]` of its own in Cargo.toml when it changes something the whole process shares (`crates/ibuilder-testkit/tests/every_test_runs.rs`
//! fails when a file is in neither).
#![allow(clippy::duplicate_mod)] // the shared helpers are a module of each file that uses them, as when it was a program of its own

#[path = "format_readers.rs"]
mod format_readers;
#[path = "mods_chain.rs"]
mod mods_chain;
#[path = "nsp_stage1.rs"]
mod nsp_stage1;
#[path = "shaders_glue.rs"]
mod shaders_glue;
#[path = "shaders_pipeline.rs"]
mod shaders_pipeline;
#[path = "stale_extract.rs"]
mod stale_extract;
