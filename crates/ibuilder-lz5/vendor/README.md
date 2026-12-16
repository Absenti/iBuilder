# LZ5 2.0.1 (vendored)

- Source: https://github.com/inikep/lz5, branch `lz5_v2.0` (LZ5_VERSION_NUMBER 20001, the version DRAGON QUEST XI S 1.0.4 links: `LZ5_versionNumber` = 20001).
- License: BSD-2-Clause (`LICENSE`), Yann Collet and Przemyslaw Skibinski.
- Kept: `lib/` decoder and encoder (the encoder only for the round-trip tests), `lib/entropy/` FSE/Huff0. Dropped: the frame format, xxhash, dll, tests.
- Local change: `ibuilder_lz5_prefix.h` (force-included by `build.rs`) renames the exported `FSE_*` / `HUF_*` symbols to `ibuilder_lz5_*`, so they cannot clash with libzstd's own copies. The upstream files are unmodified.
