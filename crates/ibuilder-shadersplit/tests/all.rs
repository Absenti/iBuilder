//! The integration tests of this crate, in one program: each file of `tests/` used to be linked on its own (seconds and tens of megabytes apiece). A test is
//! `<file>::<name>`: `cargo test -p ibuilder-shadersplit --test all <file>::` runs one file.
//!
//! A new file goes here, or in a `[[test]]` of its own in Cargo.toml when it changes something the whole process shares (`crates/ibuilder-testkit/tests/every_test_runs.rs`
//! fails when a file is in neither).
#![allow(clippy::duplicate_mod)] // the shared helpers are a module of each file that uses them, as when it was a program of its own

#[path = "apf.rs"]
mod apf;
#[path = "bulletstorm_ue3.rs"]
mod bulletstorm_ue3;
#[path = "carve.rs"]
mod carve;
#[path = "codecs.rs"]
mod codecs;
#[path = "common.rs"]
mod common;
#[path = "cpk.rs"]
mod cpk;
#[path = "cra.rs"]
mod cra;
#[path = "differential.rs"]
mod differential;
#[path = "easf.rs"]
mod easf;
#[path = "games.rs"]
mod games;
#[path = "grizzy.rs"]
mod grizzy;
#[path = "keen_pak.rs"]
mod keen_pak;
#[path = "kpka_sdf5.rs"]
mod kpka_sdf5;
#[path = "late_formats.rs"]
mod late_formats;
#[path = "made.rs"]
mod made;
#[path = "metaltech.rs"]
mod metaltech;
#[path = "missing_formats.rs"]
mod missing_formats;
#[path = "overflow_guards.rs"]
mod overflow_guards;
#[path = "readers.rs"]
mod readers;
#[path = "rebase.rs"]
mod rebase;
#[path = "record.rs"]
mod record;
#[path = "remedy_rfx.rs"]
mod remedy_rfx;
#[path = "rpf6.rs"]
mod rpf6;
#[path = "saber_ounce.rs"]
mod saber_ounce;
#[path = "shipped_tables.rs"]
mod shipped_tables;
#[path = "short_linkdata_index.rs"]
mod short_linkdata_index;
#[path = "sibling_roms.rs"]
mod sibling_roms;
#[path = "smash_trinity.rs"]
mod smash_trinity;
#[path = "snowdrop.rs"]
mod snowdrop;
#[path = "split_rest.rs"]
mod split_rest;
#[path = "sync5.rs"]
mod sync5;
#[path = "sync_readers.rs"]
mod sync_readers;
#[path = "synthetic.rs"]
mod synthetic;
#[path = "ttdat_frostbite.rs"]
mod ttdat_frostbite;
#[path = "uepak.rs"]
mod uepak;
#[path = "uepak_io.rs"]
mod uepak_io;
#[path = "unity_xor.rs"]
mod unity_xor;
#[path = "xnz.rs"]
mod xnz;
#[path = "zip_oodle.rs"]
mod zip_oodle;
