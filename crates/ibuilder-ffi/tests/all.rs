//! The integration tests of this crate, in one program: each file of `tests/` used to be linked on its own (seconds and tens of megabytes apiece). A test is
//! `<file>::<name>`: `cargo test -p ibuilder-ffi --test all <file>::` runs one file.
//!
//! A new file goes here, or in a `[[test]]` of its own in Cargo.toml when it changes something the whole process shares (`crates/ibuilder-testkit/tests/every_test_runs.rs`
//! fails when a file is in neither).
#![allow(clippy::duplicate_mod)] // the shared helpers are a module of each file that uses them, as when it was a program of its own

#[path = "lan.rs"]
mod lan;
#[path = "launcher_oracle.rs"]
mod launcher_oracle;
#[path = "launcher_oracle_all.rs"]
mod launcher_oracle_all;
#[path = "mods.rs"]
mod mods;
#[path = "nup_icon.rs"]
mod nup_icon;
#[path = "packs.rs"]
mod packs;
#[path = "remote_cover.rs"]
mod remote_cover;
#[path = "remote_cover_real.rs"]
mod remote_cover_real;
#[path = "sftp.rs"]
mod sftp;
