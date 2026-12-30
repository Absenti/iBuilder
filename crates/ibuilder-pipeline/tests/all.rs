//! The integration tests of this crate, in one program: each file of `tests/` used to be linked on its own (seconds and tens of megabytes apiece). A test is
//! `<file>::<name>`: `cargo test -p ibuilder-pipeline --test all <file>::` runs one file.
//!
//! A new file goes here, or in a `[[test]]` of its own in Cargo.toml when it changes something the whole process shares (`crates/ibuilder-testkit/tests/every_test_runs.rs`
//! fails when a file is in neither).
#![allow(clippy::duplicate_mod)] // the shared helpers are a module of each file that uses them, as when it was a program of its own

#[path = "chain_spec.rs"]
mod chain_spec;
#[path = "collection_spec.rs"]
mod collection_spec;
#[path = "config_arith.rs"]
mod config_arith;
#[path = "default_language.rs"]
mod default_language;
#[path = "delta_spec.rs"]
mod delta_spec;
#[path = "oodle_stage.rs"]
mod oodle_stage;
#[path = "pipeline_spec.rs"]
mod pipeline_spec;
#[path = "player_no_shaders_spec.rs"]
mod player_no_shaders_spec;
#[path = "preset_spec.rs"]
mod preset_spec;
#[path = "previous_engine_spec.rs"]
mod previous_engine_spec;
#[path = "pso_prepare_spec.rs"]
mod pso_prepare_spec;
#[path = "rebase_spec.rs"]
mod rebase_spec;
#[path = "resume_spec.rs"]
mod resume_spec;
#[path = "sign_rc.rs"]
mod sign_rc;
#[path = "split_record_spec.rs"]
mod split_record_spec;
