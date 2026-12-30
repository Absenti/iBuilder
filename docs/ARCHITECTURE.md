# Architecture

iBuilderNX turns a Nintendo Switch game, from the user's own dump, into a native iOS game, on the iPhone or iPad. This page
follows the chain from the input file to the running game. Details of each part are in [reference/](reference/).

## The chain

```
 input (.nsp .xci .nsz, or .nup for a Switch 2 game)
   |
   0  extract       hc-vfs reads a .nsp / .xci / .nsz in process -- ExeFS, RomFS.img, control data, icon, by extents
                    (a .ncz inside is read as a virtual NCA); ibuilder-nup reads a .nup for a Switch 2 game
   1  profile       ibuilder-profile derives the per-game profile (profile.tsv, game.tsv)
   2  rewrite       ibuilder-rewrite (+ ibuilder-a64, ibuilder-nso) patches the ARM64 NSO modules
   3  shaders       ibuilder-shadersplit -> translate (Ryujinx translator, SPIRV-Cross) -> ibuilder-shaderbuild
                    (+ ibuilder-shader) -> a shader library image per game
   4  assemble      ibuilder-macho links the engine host + rewritten modules into one Mach-O framework
      sign          ad hoc signature (ibuilder-sign on the Mac; zsign with the Keychain identity in the app; with no .p12
                    in the app, zsign ad hoc: an export-only build, stamped signature=adhoc-export and never booted)
   5  boot          the app dlopens the framework and calls the host's entry point: the game runs in-process
```

Stages 1 to 4 run in one Rust library, `ibuilder-pipeline`, which owns the stage order, the settings, the run markers
(so an interrupted build resumes), the timing and memory/thermal gates, and the logs. It is reached through a stable C
ABI (`ibuilder-ffi`, `include/ibuilder.h`) or the Mac command line (`ibuilder-cli`). See
[reference/pipeline.md](reference/pipeline.md).

Rule of the chain: for every valid input, each stage's output is byte-identical to what the original Python toolchain
produces. That is the test oracle (see [../CONTRIBUTING.md](../CONTRIBUTING.md)). The pieces that run
on the phone use no `fork`, `exec` or embedded interpreter.

## The crates

33 crates under `crates/`, all in one Cargo workspace.

| crate | what |
|---|---|
| `ibuilder-pipeline`, `ibuilder-ffi`, `ibuilder-cli`, `ibuilder-alloc` | chain driver, C ABI (`include/ibuilder.h`), Mac CLI, allocator that returns big blocks to the kernel |
| `ibuilder-nup`, `ibuilder-profile` | Switch 2 container; per-game profile ([reference/profile-and-nup.md](reference/profile-and-nup.md)) |
| `hc-vfs`, `hc-keys` | `.nsp` / `.xci` container reading: PFS0/HFS0, NCA headers and AES-XTS, RomFS by extents; `prod.keys` and the key derivation |
| `ibuilder-nso`, `ibuilder-a64`, `ibuilder-rewrite` | NSO modules, AArch64 encoding and decoding, the module rewriter ([reference/rewrite.md](reference/rewrite.md)) |
| `ibuilder-shadersplit`, `ibuilder-shader`, `ibuilder-shaderbuild`, `ibuilder-lzham` | stage 3 for NVN games ([reference/shaders.md](reference/shaders.md), [reference/shader-split.md](reference/shader-split.md)); LZHAM decompression for `.DATNX` shader archives |
| `ibuilder-ooz`, `ibuilder-lz5` | the built-in Oodle (Kraken, Mermaid, Selkie, Leviathan) and LZ5 decoders of the shader split, tried before the game's own |
| `ibuilder-readers` | the interpreter of the format readers installed over the air, for the containers no built-in reader knows ([OTA-READERS.md](OTA-READERS.md)) |
| `ibuilder-glvk` | stage 3 for OpenGL / Vulkan games (GLSL and SPIR-V to MSL) |
| `ibuilder-air` | the on-device compiler from SPIR-V to Apple AIR (`.metallib`), with `.metal` source as the fallback ([PLAN-ONDEVICE-AIR-COMPILER.md](PLAN-ONDEVICE-AIR-COMPILER.md)) |
| `ibuilder-macho`, `ibuilder-sign`, `ibuilder-pack` | assembler, ad hoc signer, `.nxgame` packager ([reference/assemble-sign-pack.md](reference/assemble-sign-pack.md)) |
| `ibuilder-libpack` | the compressed text files of a shader library: written by stage 3, read back by every tool of the app ([reference/shaders.md](reference/shaders.md)) |
| `ibuilder-export` | a built game exported as its own IPA ([EXPORT-LIVECONTAINER.md](EXPORT-LIVECONTAINER.md)) |
| `ibuilder-mods` | Atmosphere-style mods and cheats ([reference/mods.md](reference/mods.md)) |
| `ibuilder-sftp`, `hc-forge-lan` | game sources: a NAS over SFTP (pinned host key), and a game server / resumable client on the local network (`IBFL0001`) |
| `hc-ota` | Ed25519-signed packs: per-game profiles, engine host updates and format readers, accepted only from trusted publishers ([HOST-OTA.md](HOST-OTA.md), [OTA-READERS.md](OTA-READERS.md)) |
| `hc-core`, `hc-flags`, `hc-validate` | shared zero-dep helpers (atomic writes, confined paths, UTF-8 slicing, decision journal, `control.nacp`); the per-game acceleration flags (`contracts/hyper_abi.h`); the A/B render check of the memoryless path ([MEMORYLESS-PROOF.md](MEMORYLESS-PROOF.md)) |
| `ibuilder-testkit` | shared test helpers (`skip`, `have`, `compare_files`, `local_env`, ...); never linked into the app |

## The app

The app is a SwiftUI application (`ios-app/`, generated by XcodeGen from `ios-app/project.yml`), with a small C layer
and the Rust core:

```
 SwiftUI views (Library, Build, Settings, Player)      ios-app/HyperCore/
   |  Engine.swift: the only door to the Rust core (bridging header -> ibuilder.h)
   |  ShaderBridge.swift: dlopen of RyujinxShaderBridge.framework (NativeAOT), in a build session, or in a game that lacks a shader
   v
 libgameappshim_rust.a   app/gameapp_shim_rust.c : Keychain identity, host symbols, translator trampoline
                          zsign + OpenSSL, SPIRV-Cross wrapper, glslang wrapper   (scripts/build-app.sh)
   |  ibuilder.h
 libibuilder_ffi.a       the Rust chain (--features real-stages)
```

* The Swift side owns the UI, the game library, the sources (Files app folders, SFTP, local network), saves, exports,
  and decides when to start, stop or resume a build. It reads the files the Rust library writes (`gameapp.stage`, run
  markers, logs, `build_times.tsv`) and the chain's result code. [APP.md](APP.md) describes it.
* The result code of a build: 0 ok, 4 no shader library, 5 not assembled or signed, 75 stopped on purpose before stage 3
  (next launch continues), 130 cancelled, 131 paused. A build that returns 4 or 5 is never stamped as ready.
* With no signing identity (the signer's rc 10, 12, 13) stage 4b signs ad hoc through `ibuilder_options.sign_adhoc` and the
  build is 0, stamped for export only: the app offers Export IPA, not Play, and "Sign again to play" once a `.p12` is imported.
* The shim asks Metal whether the GPU reads BC textures; without them (`IBUILDER_FLAG_GPU_NO_BC`) every boot sets
  `DM_PROF_TEX_BC_CPU=1` and the host decodes them on the CPU. A GPU with them gets no change.
* `ios-app/HyperCore/App/DeviceCompat.swift` refuses Build and Play below iOS 26 or without the Metal 4 GPU family
  (A14 and newer), although the app installs from iOS 17.
* The bundle carries only the data the Rust chain reads (`dm/games/*/game.tsv`, `settings.tsv`, host sources for the
  profile, `host-prebuilt.dylib`, `HyperBuild.plist`). No Python, no `.py` files. The .NET code is limited to the
  NativeAOT shader bridge, which is embedded but not linked (`scripts/verify-ipa.sh` checks it).
* An exported game is this app's bundle plus the built game (`ExportedGame/manifest.tsv` makes the executable run as
  that game's player). The layout is described at the end of this page.

## The engine host

The game does not run on a translated CPU. The rewritten NSO modules are native ARM64 code that runs in the iPhone's
process, and the Switch's system services and GPU API are provided by a C host (the nxnative engine with the NX2Apple
patches; third party, pinned). The host is a prebuilt dylib that the assembler grafts the game onto, which becomes
`DmGameProbe.framework`. This repository adds a series of patches to it (`engine-patches/`, and its re-cut for the next engine base in
`engine-patches-next/`, see [ENGINE.md](ENGINE.md)).
Graphics go through Metal; shaders are translated ahead of time by stage 3 and the library is read by the host
(`DM_MSL_DIR`).

## Where data lives on the phone

Under the app's `Documents/` (visible in the Files app, except the dot folder):

| path | content |
|---|---|
| `extract/` | the extracted dump: `ExeFS` modules, `RomFS.img`, and `flat/` (the rewriter's outputs: `<module>.patched.bin` and the fixup/site/gate/cut tables) |
| `DmGameProbe.framework/` | the assembled and signed game |
| `shaders/<title id>/` | the shader library `b-<chain>.img` and the tables the host reads beside it |
| `games/<title id>/` | per-game files: icon, `env.txt` (host switches), mods, learned pipeline lists |
| `profile.tsv`, `profile-derived/` | runtime profile and derived game tables |
| `gameapp.config`, `gameapp.settings`, `gameapp.stage`, run markers, `*.log`, `build_times.tsv` | build configuration, progress and logs |
| `.diag/` | hidden diagnostics ([DIAGNOSTICS.md](DIAGNOSTICS.md)) |

## Exported game IPA layout

The app can export a built game as an `.ipa` (`crates/ibuilder-export`). The layout, for a tool that wants to
post-process one:

```
Payload/<Name>.app/
  Info.plist                      its own bundle id (dev.ibuildernx.game.<title id>), the game's name and icon, IBExportedGame
  HyperCore                       the app executable (becomes the player because ExportedGame/manifest.tsv exists)
  host-prebuilt.dylib, dm/, HyperBuild.plist, Frameworks/ (OpenSSL, and the shader bridge: the player translates what its library lacks)
  Frameworks/DmGameProbe.framework/DmGameProbe   the game: host + rewritten modules, signed
  GameIcon60x60@2x.png, @3x.png
  ExportedGame/
    manifest.tsv                  key<TAB>value: what this export is and what it needs
    documents/                    first-launch seed for Documents (files already there are never overwritten)
    extract/flat/                 the rewritten modules and their tables (the boot reads them)
    extract/RomFS.img             the game's files, when embedded
    extract/RomFS.img.sparse + .src   the index and the DirectArchive descriptor, when only referenced
    pack/                         the shader library (the player clones it into Documents/shaders/<cache>/<id>)
    shader-tables/                INSTEAD of pack/ in an export without shaders: only the library's small tables
                                  (manifest `shaders` = `absent`; see docs/EXPORT-LIVECONTAINER.md)
  _CodeSignature/CodeResources    the resource seal (ad hoc mode)
```

At launch in player mode the app seeds Documents from `ExportedGame/documents/`, points the chain at the bundle and
Play runs a boot-only chain (no build stage runs). Every Mach-O is signed again by the export (ad hoc, or with the
user's identity); a sideloading service re-signs them at install. A replaced `DmGameProbe`, `patched.bin` or shader
library must stay consistent with the other files of the same game (the host loads `<m>.patched.bin`, `.fixups.tsv`
and `.gates.tsv` from `extract/flat/` at every boot; the library file name carries the host's chain id).
