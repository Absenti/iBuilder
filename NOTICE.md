# Third-party notices

iBuilderNX is free software: copyright (C) 2026 Absenti and contributors, under the GNU General Public License, version 3 or
(at your option) any later version (see [LICENSE](LICENSE)). It comes with no warranty. The source of every published app is at
<https://github.com/Absenti/iBuilder>, under the tag of its version. Up to 0.2.7 the project's own code was offered under the MIT
license: what was contributed then keeps that notice (`licenses/ibuildernx-mit.txt`). The license changed because of the built-in
Oodle decoder (section 4). Every other component below keeps its own license, all of them compatible with this one. This file lists what else the project uses or
embeds, what for, and under which license. It is not legal advice: each upstream's own license text is authoritative.
Where this repository cannot verify a license, the line says **check upstream** instead of guessing.

The texts themselves are in [`licenses/`](licenses/) (`components.tsv` is the list; `scripts/licenses.py collect` copies them from the sources
the app is built from). They travel in the app with this file (`Licenses/`, shown in Réglages › Licences) and in every game it exports;
`scripts/verify-ipa.sh` and `scripts/verify-export-ipa.sh` fail when one is missing.

## What is NOT in this repository, and never will be

* No Nintendo code, no keys, no firmware, no game data, no shader dump, no decrypted content, and none of the console's
  system fonts (see section 5 for the fonts the app does ship).
* Users bring their own game dump and the `prod.keys` of their own console. The project never downloads any of it.
* No code of LiveContainer (AGPL-3.0): `app/c/inapp_shim.cpp` is written against zsign's own headers, as its header says.
* "Nintendo" and "Switch" are trademarks of Nintendo. This project is not affiliated with, authorised or endorsed by
  Nintendo or Apple.

## 1. The emulation engine the app embeds

The engine is third-party. Its source is **not** in this repository: the app embeds a prebuilt, loadable build of it (the
"host", `host-prebuilt.dylib` in the IPA) to which the user's game is attached on the phone.
`scripts/build-host.sh` rebuilds that host from an engine
checkout given as an input.

| Component | Author | License | What it is used for here |
|---|---|---|---|
| nxnative (<https://github.com/seedds/nxnative>) | seedds | MIT, Copyright (c) 2026 seedds | The engine: ARM64 host, HLE services and the Metal graphics layer. Verified from the LICENSE file of the pinned engine tree. |
| NX2Apple (<https://github.com/LNPANDY/NX2Apple>) | LNPANDY and contributors | MIT (its license names seedds, jhaizhou, LNPANDY and NX2Apple contributors) | The pinned engine tree is nxnative plus NX2Apple's patch queue. |
| `engine-patches/*.patch` | upstream authors where a header names an upstream commit; this project otherwise | MIT; each header names its origin (`Upstream:` / `Source:` / `Origin:`), the author and the license | Patches applied to the previous engine base (`IBUILDER_ENGINE_NEXT=0`, frozen series). The attribution lines of every upstream patch are kept as the license asks. |
| `engine-patches-next/` (`*.patch`, `base/`, `host/`, `load/`) | as `engine-patches/`: each re-cut patch keeps the header of the shipped patch it comes from | MIT, as `engine-patches/` | The default shipped patch series (`IBUILDER_ENGINE_NEXT=1`, `scripts/build-host.sh`, `scripts/make-next-base.sh`). |
| mianmuhammadse/nxnative, branch `no-bc` (<https://github.com/mianmuhammadse/nxnative/tree/no-bc>), a community fork of nxnative | Mian Muhammad | MIT, Copyright (c) 2026 seedds (the fork keeps nxnative's LICENSE) | Ported in `engine-patches/0510` (GPU decode of BC textures at upload, the no-BC path on by itself), `0511` (BC1-3 stored as ASTC 4x4: the transcoder `bc2astc_body.inc` / `bc2astc_core.h` / `bc2astc_msl.h` / `nvn_bc2astc.c`, the Metal kernel and the fork's tests, copied unchanged) and `0512` (memory-pressure response, adapted). Each header names the fork's commits. |
| cheemu21/kid-with-sword-remake, branch `L` (<https://github.com/cheemu21/kid-with-sword-remake>), a community fork of nxnative | cheemu21, patpat, David Lepe | MIT, Copyright (c) 2026 seedds and contributors (nxnative's LICENSE; the fork is MIT too) | Ported in `engine-patches/0500` to `0505`, their re-cuts in `engine-patches-next/` (`0500`, `0502` to `0505`), and in `engine-patches-next/base/0203` (reached through dsi-hub/nxnative's HookLink). Each header names the fork's commits and their authors. |

Parts of the engine tree that the engine's own documentation (`dm/third_party/README.md` of the pinned tree) lists as used
by the host: dav1d (BSD-2-Clause), libvpx (BSD-3-Clause, with its patent grant), Opus (BSD-3-Clause), stb_vorbis (MIT or public domain),
bcdec (MIT or Unlicense), SPIRV-Cross (Apache-2.0), Vulkan-Headers (Apache-2.0 or MIT), code adapted from MacNativeGames (MIT), a texture layout
algorithm ported from deko3d (zlib license), the NVN names of `nvn.h` (MIT, h1k421) and the Steam controller's messages adapted from SDL (zlib
license). Which of them end up in the host binary you use: **check upstream**.

## 2. The app and what remains of `app/`

The app is a SwiftUI iOS application (`ios-app/`, Swift) over the Rust core (`crates/`, through the C ABI of
`crates/ibuilder-ffi`). The conversion chain itself (rewrite, assembly, signing, shader steps) is Rust and C and uses no
Python. The only .NET code in the IPA is the shader bridge below, compiled ahead of time (NativeAOT): no .NET runtime,
LibHac or SSH.NET is bundled.

| Component | License | What it is used for here |
|---|---|---|
| Ryujinx 1.3.2 (`Ryujinx.Graphics.Shader`, `Spv.Generator`), Ryujinx Team and Contributors | MIT (the LICENSE file of the engine's `dm/third_party/ryujinx`) | The Switch-to-SPIR-V shader translator `dmsh_xlate`, copied from the engine tree (with the engine's local changes listed in that folder's README) by `scripts/build-shader-bridge.sh` and published as `RyujinxShaderBridge.framework` (`shader-bridge/`). `shader-bridge/src/*.cs`, including `XlateCommonShim.cs` (a small stand-in for one `Ryujinx.Common` class), is written in this project |
| .NET NativeAOT runtime pack (Microsoft) | MIT. The runtime pack (9.0.23) carries its own third-party notices, copied with its license | The ahead-of-time runtime linked into `RyujinxShaderBridge.framework` |
| DM Sans and Outfit (`ios-app/HyperCore/Fonts/`) | SIL Open Font License 1.1 (`OFL-DMSans.txt`, `OFL-Outfit.txt`, next to the fonts) | The app's interface typefaces |

What remains of `app/` is this project's own code and data, under the repository's license (see [LICENSE](LICENSE)):

* `app/gameapp_shim_rust.c` and `app/c/` (`inapp_shim.cpp`, `spvc_cli.c`, `glslang_cli.cpp`):
  the C/C++ shim that `scripts/build-app.sh` compiles with the native libraries of section 3 into
  `libgameappshim_rust.a`, which the app links; `app/c/test/` holds its tests (CI job `c-tests`);
* `app/inputs.tsv`: the pins of those native build inputs;
* `app/game-tables/`: per-game tables that `scripts/bundle-data.sh` copies into the app;
* `app/profiles/`: a profile fixture read by the Rust tests.

## 3. Native libraries linked into the app (build inputs, not stored here)

| Component | License | What it is used for here |
|---|---|---|
| zsign (zhlynn), a locally patched copy | MIT (the LICENSE file of the pinned copy) | Signs what the app builds, in process (`app/c/inapp_shim.cpp` is this project's adapter) |
| OpenSSL, as the OpenSSL-Universal xcframework | Apache-2.0 for OpenSSL 3.x (older versions: the OpenSSL and SSLeay licenses); the pinned xcframework holds 3.6.5 (`opensslv.h`) | Cryptography for zsign, embedded as `OpenSSL.framework` |
| zlib 1.3.1 / minizip 1.1 | zlib license (the headers of the copies in zsign's `third-party/`) | Dependencies of zsign |
| SPIRV-Cross (Khronos), pinned `41c2648c` | Apache-2.0 (the LICENSE file of the pinned copy; its `LICENSES` folder also lists the Khronos free-use license, MIT and CC-BY-4.0 for some files) | SPIR-V to Metal Shading Language; static library driven in process by `app/c/spvc_cli.c` |
| glslang (Khronos), release 16.6.0, commit `e1b562a8` (`scripts/build-glslang.sh` fetches the release tarball, sha256 pinned there, into `target/`) | Read from the pinned copy's `LICENSE.txt`, `REUSE.toml` and `LICENSES/`: BSD-3-Clause (most of glslang proper), BSD-2-Clause, MIT, MIT-Khronos-old (`gl_types.h`, the SPIR-V headers), Apache-2.0 (`SPIRV/bitutils.h`, `SPIRV/hex_float.h`); the preprocessor (`MachineIndependent/preprocessor/Pp*.cpp`) also carries NVIDIA's 2002 notice (`AML-glslang`: use and redistribution allowed with the notice kept); the generated grammar `MachineIndependent/glslang_tab.cpp` is GNU Bison 3.8.2 output, GPL-3.0-or-later WITH Bison-exception-2.2, whose exception allows distributing it in a larger work under other terms (it is not a parser generator). Built without HLSL, SPIRV-Tools and the external folder | Compiles an OpenGL game's GLSL to SPIR-V (`glslangValidator`'s subset); static library driven in process by `app/c/glslang_cli.cpp` (no process is started) |

## 4. Rust dependencies

The 33 workspace crates are this project's own code, except the two vendored decoders below. They are
GPL-3.0-or-later (`license.workspace = true`); `hc-keys` is `MIT OR Apache-2.0`; `crates/ibuilder-lzham` is `Unlicense` and vendors
LZHAM's decompressor (`crates/ibuilder-lzham/vendor/`, Rich Geldreich, released to the public domain: see `vendor/LICENSE`).

The built-in Oodle / LZ5 decoder of stage 3 (`crates/ibuilder-shadersplit/src/builtin_oodle.rs`, tried before the game's
own decoder) uses two vendored decoders:

* `crates/ibuilder-lz5`: LZ5 2.0.1 (<https://github.com/inikep/lz5>, branch `lz5_v2.0`), Przemyslaw Skibinski and
  Yann Collet, BSD-2-Clause (`vendor/LICENSE`; its FSE / Huff0 entropy coder is BSD-2-Clause too). Files unchanged, symbols
  renamed through a prefix header (`vendor/README.md`).
* `crates/ibuilder-ooz`: oozextract 0.5.7 (<https://github.com/lvlvllvlvllvlvl/oozextract>), with its panics turned into
  errors (`README.md`). Its package declares MIT without a license text, but it describes itself as a port of powzix/ooz
  (<https://github.com/powzix/ooz>, Copyright (C) 2016 Powzix), whose sources are GPL-3.0-or-later: it is used under that
  license, and the app as a whole is released under it.

`crates/ibuilder-glvk/src/smolv.rs` is a Rust port of SMOL-V's decoder (<https://github.com/aras-p/smol-v>, Aras Pranckevičius, MIT or public domain).

The other compression wrappers (`crates/ibuilder-shadersplit/src/codecs.rs`) are this project's own code, except Brotli
(`brotli-decompressor`) and XZ (`lzma-rs`), in the table below. The LZ2K decoder is written from the specification of
<https://github.com/LunaticInAHat/liblz2k> (The Unlicense).

`Cargo.lock` pins 235 external packages. This table groups their licenses as `cargo metadata --format-version 1` reports
them for the whole graph (every target platform, so it includes packages the iOS build never compiles, such as `r-efi`
for UEFI or `wasi`). Run the same command again to regenerate it; a dependency update can change it.

| License expression | Packages | Crates (when few) |
|---|---|---|
| `MIT OR Apache-2.0` | 131 | |
| `Apache-2.0 OR MIT` | 49 | |
| `MIT` | 19 | bytes, capstone-sys, cfg_aliases, dashmap, data-encoding, fancy-regex, lz4_flex, lzma-rs, mio, nix, redox_syscall, ruzstd, simd-adler32, slab, tokio, tokio-macros, tokio-util, twox-hash, zmij |
| `Unlicense OR MIT` | 6 | aho-corasick, byteorder, jiff, jiff-core, jiff-static, memchr |
| `BSD-3-Clause` | 7 | alloc-no-stdlib, alloc-stdlib, curve25519-dalek, ed25519-dalek, subtle, zstd, zstd-safe |
| `Apache-2.0` | 5 | pageant, russh, russh-cryptovec, russh-sftp, russh-util |
| `MIT/Apache-2.0` (old spelling of MIT OR Apache-2.0) | 4 | curve25519-dalek-derive, ff, filetime, group |
| `BSD-3-Clause/MIT` (old spelling of BSD-3-Clause OR MIT) | 1 | brotli-decompressor |
| `Zlib OR Apache-2.0 OR MIT` | 2 | bytemuck, wide |
| `Zlib` | 2 | foldhash, zlib-rs |
| `0BSD OR MIT OR Apache-2.0` | 1 | adler2 |
| `MIT OR Apache-2.0 OR BSD-1-Clause` | 1 | fiat-crypto |
| `MIT OR Zlib OR Apache-2.0` | 1 | miniz_oxide |
| `MIT OR Apache-2.0 OR LGPL-2.1-or-later` | 1 | r-efi (UEFI targets only; used here under MIT OR Apache-2.0) |
| `Apache-2.0 AND ISC` | 1 | ring |
| `(MIT OR Apache-2.0) AND Unicode-3.0` | 1 | unicode-ident |
| `ISC` | 1 | untrusted |
| `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | 1 | wasi (WASI targets only) |
| `BSD-3-Clause AND BSD-2-Clause` | 1 | zstd-sys (bundles the zstd C library) |

**Copyleft check.** No crates.io dependency is GPL, AGPL or MPL; the vendored `crates/ibuilder-ooz` is GPL-3.0-or-later (above). The only LGPL mention is `r-efi`'s third option; it is
offered next to MIT and Apache-2.0, and `r-efi` is not in the dependency graph of `aarch64-apple-darwin` or
`aarch64-apple-ios` anyway. Every expression offers a permissive option.

`capstone-sys` (MIT, the Rust binding) compiles the bundled Capstone C library (BSD-3-Clause; its LLVM-derived files
carry the University of Illinois/NCSA license, see `LICENSE.TXT` and `LICENSE_LLVM.TXT` in the crate). `zstd-sys`
compiles the zstd C library (Meta; dual-licensed BSD / GPL-2.0, the BSD option is the one used).

### 4b. The SFTP client (`crates/ibuilder-sftp`, Réglages › Sources › NAS)

`ibuilder-sftp` is GPL-3.0-or-later like the other workspace crates. It depends on **russh 0.66** (with `russh-cryptovec`, `russh-util`) and
**russh-sftp 4** (Apache-2.0, <https://github.com/warp-tech/russh>, <https://github.com/AspectUnk/russh-sftp>), pure Rust,
built with the `ring` backend (`default-features = false`, features `ring`, `flate2` and the optional algorithms listed in its `Cargo.toml`: the default `aws-lc-rs` backend
needs cmake and a C++ toolchain). No system SSH library is linked. Apache-2.0 asks that its license text and notices travel
with a redistribution: this entry is where they are named. Licenses read with `cargo metadata --format-version 1
--filter-platform aarch64-apple-ios` for what only this crate brings (148 packages, the RustCrypto family, tokio and futures):
`MIT OR Apache-2.0` 77, `Apache-2.0 OR MIT` 42, `MIT` 10 (bytes, dashmap, data-encoding, mio, nix, simd-adler32, slab, tokio,
tokio-macros, tokio-util), `Unlicense OR MIT` 4, `Apache-2.0` 4 (russh, russh-cryptovec, russh-sftp, russh-util),
`BSD-3-Clause` 3 (curve25519-dalek, ed25519-dalek, subtle), `MIT/Apache-2.0` 2, and one each of `Apache-2.0 AND ISC` (**ring**,
whose C and assembly come from BoringSSL: its own `LICENSE` names the OpenSSL and ISC terms, **check upstream** for the exact
text of the version pinned in `Cargo.lock`), `ISC` (untrusted), `Zlib` (zlib-rs), `MIT OR Zlib OR Apache-2.0` (miniz_oxide),
`0BSD OR MIT OR Apache-2.0` (adler2) and `(MIT OR Apache-2.0) AND Unicode-3.0` (unicode-ident). No GPL, AGPL, LGPL or MPL.
`russh` depends on `ssh-key 0.7.0-rc.13`, a release candidate of the RustCrypto `ssh-key` crate: a version to revisit when
a final one ships.

## 5. Fonts

The app's own interface fonts (DM Sans, Outfit, SIL OFL 1.1) are listed in section 2.

The console's shared system fonts belong to Nintendo and are **not** included, distributed or derived here.
A game that waits for a system font does not boot, so `scripts/bundle-data.sh` copies six stand-ins into the bundle's
`dm/font/` folder, from the first of `FONT_STANDINS_DIR`, `dist/font/`, or the engine tree's `dm/font/` that has any:

* the five text cuts (`standard.ttf`, `chinese_simplified.ttf`, `chinese_simplified_ext.ttf`, `chinese_traditional.ttf`,
  `korean.ttf`) are unhinted subsets of ONE source font, cut by the engine's `make_shared_fonts.py` (fontTools, MIT).
  The engine's own default source is **macOS's Arial Unicode, a proprietary font (Monotype / Apple)**;
* `nintendo_ext.ttf` (controller-button icons) is drawn by the engine's `make_ext_font.py`; with the engine's defaults
  the letters inside its icons are outlines taken from **macOS's Arial Rounded Bold, also proprietary**.

`scripts/make-free-fonts.py` makes all six from a freely licensed font instead (it was written for Noto Sans CJK JP
Regular, SIL OFL 1.1; the letters of `nintendo_ext.ttf` come from the same font) and writes `LICENSE-FONTS.txt` next to
them. It refuses any font under `/System/Library`.

Consequences:

1. A **private build** whose stand-ins come from the engine's defaults embeds fonts derived from proprietary ones. It is
   for the person who built it, on their own phone. It must **never be redistributed**, and neither must an IPA exported
   from it.
2. A **published release IPA** must take its stand-ins from `FONT_STANDINS_DIR` filled by `scripts/make-free-fonts.py` from a freely licensed font, and `LICENSE-FONTS.txt`
   travels with them.

## 6. AIR Bitcode & Metallib Writer (`crates/ibuilder-air/vendor/spirv2air/`)

`crates/ibuilder-air/vendor/spirv2air/` embeds `airbc` (`airbc.h`, `airbc.cpp`), `mtlb` (`metallib.h`, `metallib.cpp`), and the standalone SSA optimization passes (`mem2reg`, `cleanup`, `cse`, `instsimplify`, `simplifycfg`) from [xenios-jp/spirv2air](https://github.com/xenios-jp/spirv2air) under the **BSD-3-Clause** license (see `crates/ibuilder-air/vendor/spirv2air/LICENSE`).

## 7. SPIR-V grammar (`crates/ibuilder-air/spirv-grammar/`)

`spirv.core.grammar.json` and `extinst.glsl.std.450.grammar.json` are copied unchanged from
[KhronosGroup/SPIRV-Headers](https://github.com/KhronosGroup/SPIRV-Headers) 1.4.363.0 (`include/spirv/unified1/`;
SPIR-V 1.6 revision 7, GLSL.std.450 version 100 revision 2), under the **MIT-style Khronos license** that each file
also carries in its `copyright` field (see `crates/ibuilder-air/spirv-grammar/LICENSE`). `crates/ibuilder-air/build.rs`
generates the translator's opcode, enumerant, GLSL.std.450 and operand-layout tables from them at build time.
