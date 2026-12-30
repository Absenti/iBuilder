# iBuilderNX

**Play your Nintendo Switch games natively on iPhone and iPad — built right on your device, with no JIT and no PC required.**

iBuilderNX converts your own dumps into native ARM64 + Metal 4 games directly on iOS, powered by a Rust core and the [nxnative](https://github.com/seedds/nxnative) / [NX2Apple](https://github.com/LNPANDY/NX2Apple) engine.

<p align="center">
  <img src="docs/screenshots/ipad-library.png" width="520" alt="Library on iPad">
  <img src="docs/screenshots/iphone-build.png" width="200" alt="Build tab on iPhone">
</p>

> [!WARNING]
> **No games, keys or firmware are included or downloaded.** Use iBuilderNX only with games and `prod.keys` dumped from your own console. Personal and educational use only — not affiliated with Nintendo or Apple.

## Install

Add this source to **SideStore** or **AltStore** (updates iBuilder 0.1.x in place and keeps your saves and `prod.keys`):

```text
https://raw.githubusercontent.com/Absenti/iBuilder/main/apps.json
```

Or download the latest `.ipa` directly from [Releases](https://github.com/Absenti/iBuilder/releases).

## Highlights

* **100% on-device conversion**: `.nsp`, `.xci`, `.nsz`, unpacked dump folders and `.nup` (Switch 2), with updates and DLC. Pause, resume and queue builds anytime.
* **Native ARM64 & Metal 4**: ahead-of-time code rewriting, no JIT. Every shader is built before the first launch by default; one the game makes later is translated while you play, then kept.
* **Flexible sources**: Files / iCloud Drive, a NAS over SFTP (Keychain-backed) or your local network. You choose the updates and DLC to add.
* **Standalone IPA export**: any built game as its own `.ipa` for SideStore, AltStore or LiveContainer, with its settings, mods and controls ([guide](docs/EXPORT-LIVECONTAINER.md)).
* **Full play experience**: controllers, vibration, a touch layout you can move to the edges, MetalFX and frame generation, per-game presets, Atmosphere mods, `.pchtxt` patches and cheats.
* **Collections**: choose which game of a multi-game title to start.
* **Experimental 32-bit games**: the app tries them and tells you so; they may not start, or may stop while you play.
* **Built-in shader archive decoders** (Oodle, LZ5): the shaders of games that use these formats are read without your signing certificate.
* **Nine languages**: English, French, German, Italian, Spanish, Brazilian Portuguese, Japanese, Korean and Simplified Chinese.

## Requirements

* **iPhone or iPad on iOS 26+** with an **A14 chip or newer** (Metal 4). Devices with 6 GB+ RAM and A17+ GPUs (native BC textures) give the best results.
* **SideStore / AltStore** (or any signer preserving the `increased-memory-limit` entitlement).
* **Experimental (v0.2.8)**: compatibility varies from game to game.

## Build from source

Requires macOS with Xcode 27 (Xcode 26.6 does not compile the app), Rust (`aarch64-apple-ios`), .NET 9 SDK, `cmake`, `xcodegen`, `ldid` and Python 3 (`brew install cmake ldid xcodegen`).

```bash
./scripts/fetch-deps.sh device --app-only   # pinned third-party deps (zsign, OpenSSL, SPIRV-Cross, glslang)
./scripts/fetch-engine-inputs.sh            # the prebuilt engine half of the app (host, shader bridge, game tables, fonts), checked by sha256
export IBUILDER_ENGINE_NEXT_DM=$PWD/target/engine-inputs/engine
./scripts/package-ipa.sh device             # builds, signs ad hoc and verifies the .ipa in dist/
```

If the engine archive is not published for this version, build that half yourself: see [docs/BUILDING.md](docs/BUILDING.md), also for simulator builds, tests and advanced options, or [docs/README.md](docs/README.md) for the full documentation.

## Credits & License

Built on [nxnative](https://github.com/seedds/nxnative) (MIT), [NX2Apple](https://github.com/LNPANDY/NX2Apple) (MIT), Ryujinx's shader translator, SPIRV-Cross, glslang, zsign, OpenSSL and zstd — see [NOTICE.md](NOTICE.md).  
iBuilderNX is licensed under the [GNU GPL v3 or later](LICENSE) (MIT up to 0.2.7). Contributions welcome ([CONTRIBUTING.md](CONTRIBUTING.md)).

<sub>"Nintendo" and "Switch" are trademarks of Nintendo.</sub>
