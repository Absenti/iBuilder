# iBuilderNX

iBuilderNX turns a Nintendo Switch game you own into a game that runs natively on an iPhone or iPad. The whole
conversion runs **on the device itself**: a SwiftUI app drives a Rust core that reads your own dump, rewrites the game's
ARM64 code for iOS, translates its shaders to Metal ahead of time and grafts it onto a prebuilt emulation engine host
(nxnative with the NX2Apple patches). The game then runs inside the app's process, with no CPU translation.

Version **0.2.0**, still experimental: results vary from game to game. It replaces iBuilder 0.1.x under the same bundle
identifier (`dev.ibuilder.app`): an installed iBuilder is updated in place and keeps its saves and `prod.keys`; its
built games come from another engine and are offered for a rebuild.

<p align="center">
  <img src="docs/screenshots/ipad-library.png" width="520" alt="Library on iPad">
  <img src="docs/screenshots/iphone-build.png" width="200" alt="Build tab on iPhone">
</p>

> [!WARNING]
> **No games, no keys, no firmware are provided**, and the app never downloads any.
> Use iBuilderNX **only with games you own**, dumped from your own console, with the **keys dumped from your own
> console** (`prod.keys`). Not affiliated with, authorised or endorsed by Nintendo or Apple. Personal and educational
> use only; piracy is not supported.

## Requirements

* **iOS 26 or later and an A14 chip or newer** (the GPU must support the Metal 4 family). The engine host is linked
  for iOS 26. The app itself installs from iOS 17 so it can tell you why a device is not supported, but below iOS 26
  or without Metal 4 it refuses to build or play.
* iPhone and iPad.
* A14 to A16 GPUs have no BC textures: the engine decodes them on the CPU (slower texture loading, more memory).
  Devices with less than about 6 GB of RAM are at the limit with heavy games. The app shows both notes.
* A sideloading service (SideStore, AltStore or similar) that keeps the app's
  `com.apple.developer.kernel.increased-memory-limit` entitlement.
* Interface languages: English, French, Spanish and Simplified Chinese (follows iOS, or chosen in the app's settings).

## What it does

* **Library**: the games you have built, the dumps on the device and the ones a source holds, in one list (cover flow
  or grid).
* **Sources**: a folder from the Files app (iCloud Drive and other providers), a NAS over SFTP (pinned host key,
  credentials in the Keychain), or another machine on the local network. Nothing is contacted until you add a source.
* **Build**: `.nsp`, `.xci` and `.nsz` dumps (and `.nup` for Switch 2 games), with updates and DLC. The build runs in
  stages (extract, profile, rewrite, shaders, assemble, sign), can be paused, resumed after the app is closed, and
  queued.
* **Play**: the built game is loaded and booted in process. Controllers and a touch overlay are supported.
* **Per-game settings**: performance presets, screen fit, and the game's language when the game offers several.
* **Mods and cheats**: Atmosphere-style mods, `.pchtxt` patches and cheats, per game.
* **Export**: a built game can be exported as its own `.ipa` for SideStore / AltStore or LiveContainer
  (see [docs/EXPORT-LIVECONTAINER.md](docs/EXPORT-LIVECONTAINER.md)).
* **Signed profile packs**: optional per-game profiles, accepted only from publishers you trust
  (see [docs/HOST-OTA.md](docs/HOST-OTA.md)).

## Repository layout

| Part | What | Where |
|---|---|---|
| App | SwiftUI + a small C/Obj-C layer, bundle `dev.ibuilder.app` | `ios-app/` (XcodeGen: `ios-app/project.yml`) |
| Core | 29 Rust crates behind one C ABI | `crates/`, `crates/ibuilder-ffi/include/ibuilder.h` |
| Contract | Flags and result codes shared by Swift, Rust and C | `contracts/hyper_abi.h` |
| Shader bridge | The engine's shader translator (Ryujinx.Graphics.Shader) as a NativeAOT iOS framework, loaded only during a build | `shader-bridge/` |
| C shim | zsign, SPIRV-Cross, glslang and zstd glue linked into the app | `app/` |
| Engine patches | Patches applied to the pinned engine tree to build the host | `engine-patches/`, `engine-patches-next/` |
| SideStore source | The AltStore / SideStore source of the app | `apps.json` (engine pin: `sidestore/engine-pin.env`) |

Start with [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md); [docs/README.md](docs/README.md) lists every document.

## Building

Be aware before you start: **the app cannot be built from this repository alone.** The build needs inputs that are
not published here: a checkout of the original iOSBuilder project (`IOSBUILDER` in `scripts/local.env`), which
provides the prebuilt engine host or the patched engine tree to rebuild it from, the zsign and OpenSSL sources, the
zstd sources and the SPIRV-Cross archives. The Rust crates and their tests do build and run on their own; tests whose
inputs are missing are skipped.

Tools: macOS with Xcode (iPhoneOS SDK), a .NET SDK (the `net9.0` NativeAOT runtime pack is downloaded on first
publish), Rust with the `aarch64-apple-ios` and `aarch64-apple-ios-sim` targets, XcodeGen, Python 3 and `ldid`
(`brew install ldid xcodegen`).

```bash
cp scripts/local.env.example scripts/local.env   # point IOSBUILDER at your iOSBuilder checkout
scripts/gate-all.sh --no-tests                    # format, lint and repository checks
scripts/gate-all.sh                               # the same, then the Rust tests (missing inputs skip)
scripts/package-ipa.sh simulator                  # .app for the simulator, signed ad hoc, verified
scripts/package-ipa.sh device                     # .ipa for a device, signed ad hoc, verified
```

`package-ipa.sh` builds the Rust core, the C shim and the shader bridge when they are missing, generates the Xcode
project (no `.pbxproj` is committed), copies the bundle data and checks the result with `scripts/verify-ipa.sh`.
Details, the engine host and releases: [docs/BUILDING.md](docs/BUILDING.md) and [docs/ENGINE.md](docs/ENGINE.md).

## Installing and releases

Add this source to SideStore or AltStore (it is the same source iBuilder used):

```
https://raw.githubusercontent.com/Absenti/iBuilder/main/apps.json
```

Each release has the IPA and its `.sha256`; a release is listed in `apps.json` by `.github/workflows/release.yml` once
the IPA passes its checks. A fork sets its own `owner/repo` with `scripts/make-source.sh --repo`
(see [docs/RELEASE-PIPELINE.md](docs/RELEASE-PIPELINE.md)).

## Credits and licensing

* [nxnative](https://github.com/seedds/nxnative) by seedds (MIT): the emulation engine. This repository holds
  patches for it, not the engine tree.
* [NX2Apple](https://github.com/LNPANDY/NX2Apple) by LNPANDY and contributors (MIT): the engine's patch queue.
* Ryujinx's shader translator, SPIRV-Cross, glslang, zsign, OpenSSL, zstd, the Rust dependencies and the fonts: see
  [NOTICE.md](NOTICE.md).
* iBuilderNX's own code is MIT ([LICENSE](LICENSE)).

Contributing: [CONTRIBUTING.md](CONTRIBUTING.md). Security reports: [SECURITY.md](SECURITY.md).

"Nintendo" and "Switch" are trademarks of Nintendo.
