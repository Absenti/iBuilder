//! The integration tests of this crate, in one program: each file of `tests/` used to be linked on its own (seconds and tens of megabytes apiece). A test is
//! `<file>::<name>`: `cargo test -p ibuilder-rewrite --test all <file>::` runs one file.
//!
//! A new file goes here, or in a `[[test]]` of its own in Cargo.toml when it changes something the whole process shares (`crates/ibuilder-testkit/tests/every_test_runs.rs`
//! fails when a file is in neither).
#![allow(clippy::duplicate_mod)] // the shared helpers are a module of each file that uses them, as when it was a program of its own

#[path = "arm32_simd_exec.rs"]
mod arm32_simd_exec;
#[path = "arm32_thumb_exec.rs"]
mod arm32_thumb_exec;
#[path = "arm32_xlate.rs"]
mod arm32_xlate;
#[path = "damaged_module.rs"]
mod damaged_module;
#[path = "dynamic_match_cuts.rs"]
mod dynamic_match_cuts;
#[path = "engine_sync_ports.rs"]
mod engine_sync_ports;
#[path = "grizzy.rs"]
mod grizzy;
#[path = "katana_wake.rs"]
mod katana_wake;
#[path = "layout.rs"]
mod layout;
#[path = "oracle.rs"]
mod oracle;
#[path = "patch_coverage.rs"]
mod patch_coverage;
#[path = "select.rs"]
mod select;
#[path = "synthetic.rs"]
mod synthetic;
#[path = "turbo_rewrite.rs"]
mod turbo_rewrite;
