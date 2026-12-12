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

* **100% on-device conversion**: supports `.nsp`, `.xci`, `.nsz` (and `.nup` for Switch 2) with updates and DLC — pause, resume and queue builds anytime.
* **Native ARM64 & Metal 4**: ahead-of-time code rewriting and shader compilation, with no CPU translation at runtime.
* **Flexible sources**: import from Files / iCloud Drive, a NAS over SFTP (Keychain-backed), or your local network.
* **Standalone IPA export**: export any built game as its own `.ipa` for SideStore, AltStore or LiveContainer ([guide](docs/EXPORT-LIVECONTAINER.md)).
* **Full play experience**: controllers and customizable touch overlay, per-game presets, Atmosphere mods, `.pchtxt` patches and cheats.
* **Multilingual**: English, French, Spanish and Simplified Chinese.

## Requirements

* **iPhone or iPad on iOS 26+** with an **A14 chip or newer** (Metal 4). Devices with 6 GB+ RAM and A17+ GPUs (native BC textures) give the best results.
* **SideStore / AltStore** (or any signer preserving the `increased-memory-limit` entitlement).
* **Experimental (v0.2.2)**: compatibility varies from game to game.

## Build from source

Requires macOS with Xcode, Rust (`aarch64-apple-ios`), .NET 9 SDK, `cmake`, `xcodegen`, `ldid` and Python 3 (`brew install cmake ldid xcodegen`).

```bash
./scripts/fetch-deps.sh          # fetches pinned third-party deps (zsign, OpenSSL, zstd, SPIRV-Cross, glslang, engine & fonts)
./scripts/package-ipa.sh device  # builds, signs ad hoc and verifies the .ipa in dist/
```

See [docs/BUILDING.md](docs/BUILDING.md) for simulator builds, tests and advanced options, or [docs/README.md](docs/README.md) for the full documentation.

## Credits & License

Built on [nxnative](https://github.com/seedds/nxnative) (MIT), [NX2Apple](https://github.com/LNPANDY/NX2Apple) (MIT), Ryujinx's shader translator, SPIRV-Cross, glslang, zsign, OpenSSL and zstd — see [NOTICE.md](NOTICE.md).  
iBuilderNX is licensed under the [MIT License](LICENSE). Contributions welcome ([CONTRIBUTING.md](CONTRIBUTING.md)).

<sub>"Nintendo" and "Switch" are trademarks of Nintendo.</sub>
