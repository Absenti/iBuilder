# iBuilderNX documentation

Start with [ARCHITECTURE.md](ARCHITECTURE.md). Paths are written from the repository root. Some documents are in
French (marked FR); they are the working notes of the part they describe.

## Overview and building

* [ARCHITECTURE.md](ARCHITECTURE.md): the chain end to end (stages, crates, the app, the engine host, where data lives on the phone, the exported IPA layout).
* [APP.md](APP.md): the SwiftUI app: layers, tabs, sources, mods, the build queue.
* [BUILDING.md](BUILDING.md): what the build needs, gates and tests, the IPA, fonts, the framework id, the shipped and next engine hosts, CI, releases and the SideStore / AltStore source.
* [RELEASE-PIPELINE.md](RELEASE-PIPELINE.md) (FR): the SideStore source, `scripts/release-local.sh` and the engine-bump workflow.
* [LOCALIZATION.md](LOCALIZATION.md): the app's nine languages and the localization scripts.
* [DIAGNOSTICS.md](DIAGNOSTICS.md): the app's hidden diagnostics folder and how to fetch it.
* Contributor rules: [../CONTRIBUTING.md](../CONTRIBUTING.md). Security: [../SECURITY.md](../SECURITY.md). Licenses: [../NOTICE.md](../NOTICE.md).

## Engine

* [ENGINE.md](ENGINE.md): the engine host, `engine-patches/` and `engine-patches-next/`, how the host is rebuilt and tested, the `DM_*` switches.
* [ENGINE-UPSTREAM-SYNC.md](ENGINE-UPSTREAM-SYNC.md) (FR): moving to a newer nxnative / NX2Apple base.
* [ENGINE-ACCEL.md](ENGINE-ACCEL.md) (FR): what the engine actually offers for the acceleration flags.
* [ENGINE-LOOKAHEAD.md](ENGINE-LOOKAHEAD.md) (FR): the MSAA resolve fusion look-ahead, checked against the engine.
* [HOST-OTA.md](HOST-OTA.md) (FR): signed profile packs and engine host updates (`hc-ota`).
* [OTA-READERS.md](OTA-READERS.md) (FR): format readers installed over the air (`ibuilder-readers`): the language, the tool, the signed pack.
* [UPSTREAM-PROFILES.md](UPSTREAM-PROFILES.md): profiling a game the app does not bundle from the engine repository's tables.
* [PERFORMANCE-TUNING.md](PERFORMANCE-TUNING.md) (FR): the per-game performance options and presets.
* [MEMORYLESS-PROOF.md](MEMORYLESS-PROOF.md) (FR): the on-device protocol that checks the memoryless render path.

## Shaders

* [SHADERS-PREPARE.md](SHADERS-PREPARE.md) (FR): "Prepare shaders": compiling a built game's libraries before playing.
* [SHADERS-OCARINA.md](SHADERS-OCARINA.md) (FR): the shaders of one heavy game, measured, and the on-device cache.
* [SHADER-CHAIN-PORT.md](SHADER-CHAIN-PORT.md) (FR): porting stage 3 to the next engine's shader chain.
* [SHADER-SPLIT-PORT-v153.md](SHADER-SPLIT-PORT-v153.md) (FR): the same for the shader split step.
* [SHADER-CHAIN-PORT-v154.md](SHADER-CHAIN-PORT-v154.md) (FR) and [SHADER-SPLIT-PORT-v154.md](SHADER-SPLIT-PORT-v154.md) (FR): the move to the v1.5.4 shader chain.
* [PLAN-ONDEVICE-AIR-COMPILER.md](PLAN-ONDEVICE-AIR-COMPILER.md) (FR): the plan for an on-device `.metallib` compiler (`ibuilder-air`).

## Games and export

* [DIRECT-ARCHIVE.md](DIRECT-ARCHIVE.md): playing a `.nsp` / `.xci` with its RomFS read in place, not extracted.
* [DLC.md](DLC.md) (FR): updates and DLC, in the build and in the game.
* [EXPORT-LIVECONTAINER.md](EXPORT-LIVECONTAINER.md) (FR): exporting a built game as an IPA for LiveContainer or SideStore.

## Reference (one document per part of the chain)

* [reference/pipeline.md](reference/pipeline.md): chain driver, C ABI, Mac CLI, memory design.
* [reference/profile-and-nup.md](reference/profile-and-nup.md): profile derivation and the Switch 2 `.nup` container.
* [reference/rewrite.md](reference/rewrite.md): the NSO module rewriter.
* [reference/shaders.md](reference/shaders.md): stage 3, split to library.
* [reference/shader-split.md](reference/shader-split.md): the shader split step.
* [reference/assemble-sign-pack.md](reference/assemble-sign-pack.md): Mach-O assembler, signer, `.nxgame` packager.
* [reference/mods.md](reference/mods.md): mods and cheats.
