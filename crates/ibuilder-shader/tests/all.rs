//! The integration tests of this crate, in one program: each file of `tests/` used to be linked on its own (seconds and tens of megabytes apiece). A test is
//! `<file>::<name>`: `cargo test -p ibuilder-shader --test all <file>::` runs one file.
//!
//! A new file goes here, or in a `[[test]]` of its own in Cargo.toml when it changes something the whole process shares (`crates/ibuilder-testkit/tests/every_test_runs.rs`
//! fails when a file is in neither).
#![allow(clippy::duplicate_mod)] // the shared helpers are a module of each file that uses them, as when it was a program of its own

#[path = "chain_id.rs"]
mod chain_id;
#[path = "discard_unify.rs"]
mod discard_unify;
#[path = "finish_cases.rs"]
mod finish_cases;
#[path = "finish_corpus.rs"]
mod finish_corpus;
#[path = "fragment_real.rs"]
mod fragment_real;
#[path = "oracle.rs"]
mod oracle;
#[path = "reflect_capture.rs"]
mod reflect_capture;
#[path = "steps.rs"]
mod steps;
#[path = "tessmesh_cases.rs"]
mod tessmesh_cases;
#[path = "tessmesh_finish.rs"]
mod tessmesh_finish;
#[path = "units.rs"]
mod units;
#[path = "vertex_cases.rs"]
mod vertex_cases;
#[path = "vertex_real.rs"]
mod vertex_real;
