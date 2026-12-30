# ibuilder-ooz

A vendored copy of [oozextract](https://crates.io/crates/oozextract) 0.5.7 from crates.io, which declares the MIT license. Its upstream readme is in `UPSTREAM-README.md`. The library name stays `oozextract`.

oozextract is a Rust port of [powzix/ooz](https://github.com/powzix/ooz), which is GPL-3.0-or-later: this copy is taken under that license, and so is iBuilderNX.

## Changes from upstream

- **No panics on malformed input.** The workspace builds with `panic = "abort"`, so a panic would end the whole process. Every index, slice, `unwrap`, `expect`, `assert!` and `unreachable!` that `Extractor::read_from_slice` can reach now returns an `OozError` instead:
  - checked access goes through `get`/`get_mut`/`get_copy`;
  - `assert!` is replaced by the crate's `ensure!` macro;
  - arithmetic that only overflows on bad data uses `wrapping_*` (the release semantics of the original C).

  Indexes that are provably in bounds keep a local `#[allow(clippy::indexing_slicing)]` with a short proof comment.
- **Fewer decoder types.** Only Kraken (0x6), Mermaid/Selkie (0xA) and Leviathan (0xC) are accepted. LZB16, LZNA and BitKnit are refused with an error and are left to the game's own decoder. Their code still compiles but cannot be reached.
- **Upstream tests removed.** They need `testdata`, which is not vendored. In their place, `lib.rs` has a deterministic fuzz test (`cargo test -p ibuilder-ooz`): 20,000 generated streams that must never panic, including dev-profile overflow checks.
- `src/main.rs` (the `unoodle` CLI) is not included.
- **`wide` 1.x** (upstream uses 0.7): `as_array`, `simd_gt` and `to_bitmask` replace the renamed calls. The decoded output is the same: Pokémon Legends: Arceus's shader split (12,851 shaders) is byte-identical before and after.

## Checks

```
cargo clippy -p ibuilder-ooz -- -W clippy::indexing_slicing -W clippy::unwrap_used -W clippy::expect_used -W clippy::panic -W clippy::unreachable
cargo test -p ibuilder-ooz
```

The only warnings left are in the unreachable `lzna.rs`/`bitknit.rs` code.

Format files one by one with `rustfmt --edition 2021 <file>`, never `cargo fmt`.
