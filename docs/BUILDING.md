# Building and releasing

## What you need

A Mac with:

* Xcode with the iPhoneOS SDK, and XcodeGen (`brew install xcodegen`): `ios-app/project.yml` is the only project
  definition, no `.pbxproj` is committed.
* Rust (rustup) with the `aarch64-apple-ios` and `aarch64-apple-ios-sim` targets. With Homebrew's `rustup` keg, put it
  on `PATH` for the command only (`PATH=/opt/homebrew/opt/rustup/bin:$PATH cargo build ...`); the build scripts do it
  for themselves.
* A .NET SDK, for the NativeAOT shader bridge (`shader-bridge/`, `net9.0`; the runtime pack is downloaded on first
  publish). No iOS workload is needed.
* `cmake`, `ldid` and `xcodegen` (`brew install cmake ldid xcodegen`), plus Python 3.
* **Standalone build (default)**: `scripts/fetch-deps.sh device --app-only` downloads and verifies the third-party sources (`zsign` + `app/patches/zsign-inapp.patch`, `OpenSSL.xcframework`, `SPIRV-Cross`, `glslang`) and `scripts/fetch-engine-inputs.sh` the prebuilt engine half (host dylib, shader bridge, game tables and host sources, freely licensed shared fonts: the archive pinned by `sidestore/engine-inputs.env`), into gitignored `target/` and `dist/` folders. No private checkout or `scripts/local.env` is required.
* Xcode 27: the app does not compile with Xcode 26.6, the newest on GitHub's macOS runners today (see [IPA on GitHub](#ipa-on-github-releases)).
* **Maintainer / host-rebuild setup (optional)**: if you also rebuild the engine host dylibs from scratch (`scripts/build-host.sh`), point `IBUILDER_HOST_WORKTREE` in `scripts/local.env` at a host build worktree (read-only). Nothing in this repository writes there.

Your dumps, keys and certificates are never needed by the build and must never be committed.

## Configure

For a standalone build from a fresh clone, no configuration file is needed:

```bash
scripts/fetch-deps.sh device --app-only                                   # target/deps/, target/spvc/, target/glslang/
scripts/fetch-engine-inputs.sh                                            # dist/host-next/, dist/frameworks/device/, dist/font/, target/engine-inputs/engine
export IBUILDER_ENGINE_NEXT_DM=$PWD/target/engine-inputs/engine            # the engine tree the bundle's game tables come from
scripts/package-ipa.sh device
```

`fetch-engine-inputs.sh` downloads the archive from the pre-release `ENGINE_INPUTS_TAG` of `sidestore/engine-inputs.env`. When that pre-release is not on the Releases page (they are not all kept), pass it an archive you have
(`scripts/fetch-engine-inputs.sh <archive>`), or build the engine half: `scripts/make-next-base.sh`, then `scripts/build-host.sh device` ([below](#the-engine-host-shipped-or-next-ibuilder_engine_next)); `IBUILDER_ENGINE_NEXT_DM` is then not needed.

Without `--app-only`, `fetch-deps.sh` also prepares the previous engine (`IBUILDER_ENGINE_NEXT=0`, [below](#the-engine-host-shipped-or-next-ibuilder_engine_next)).

### IPA on GitHub (releases)

`.github/workflows/build-ipa.yml` builds the release IPA on a macOS runner: `gh workflow run build-ipa.yml -f tag=v<version>` (or push the tag). It builds the app half from source (`scripts/fetch-deps.sh device --app-only`, then `scripts/package-ipa.sh device`), takes the prebuilt engine half (host dylib, shader bridge, engine tables and host sources, fonts) from the archive pinned in `sidestore/engine-inputs.env` (`scripts/fetch-engine-inputs.sh`), names the result `iBuilder-<version>.ipa` + `.sha256`, attaches both to the release (a draft's notes are kept), publishes it and starts `release.yml`. `MARKETING_VERSION` in `ios-app/project.yml` must equal the tag's version.

Today the runner's newest Xcode (26.6) does not compile the app, so this workflow fails at `package-ipa.sh`. 0.2.2 to 0.2.8 are built on the maintainer's Mac with Xcode 27 and attached by hand: see [Releasing](#releasing-and-the-sidestore--altstore-source), "By hand".

When the engine host is rebuilt: `scripts/make-engine-inputs.sh`, upload the archive to a new `engine-inputs-*` pre-release, and update the three lines of `sidestore/engine-inputs.env` in a pull request.

For maintainer workflows (rebuilding the host dylib or running local oracle tests), copy and edit `scripts/local.env`:

```bash
cp scripts/local.env.example scripts/local.env     # ignored by git; edit it
```

Optional overrides in `scripts/local.env`: `DEPS_DIR` (default `target/deps`), `IBUILDER_ENGINE_DM` (the engine tree the shader bridge and bundle data are taken from, default `target/deps/engine`), `IBUILDER_HOST_WORKTREE` (only for `scripts/build-host.sh`), `IBUILDER_FIXTURES` and `IBUILDER_SCRATCH` (optional oracle fixtures for byte-compare tests). Every script sources `scripts/local.env` first and so do the Rust tests; an exported variable wins over the file. A script that needs a missing variable stops and names it.

## Gates and tests

```bash
scripts/gate-all.sh --no-tests                       # stubs, generated project, ABI parity, Swift unit tests: seconds
scripts/gate-all.sh                                  # the same, then cargo test --workspace --exclude ibuilder-glvk
scripts/test-report.sh                               # all Rust tests, then "N passed, K skipped for missing fixtures"
IBUILDER_STRICT_FIXTURES=1 scripts/test-report.sh    # the same, failing on any skipped test
scripts/gate-swift-tests.sh                          # only the Swift unit tests (after a Swift change)
scripts/l10n-extract.sh && scripts/check-l10n.sh     # after adding or changing a localized Swift string
scripts/build-ios-ffi.sh                             # libibuilder_ffi.a for device and simulator
```

A test whose input (a dump, keys, or an external oracle fixture) is missing **skips**; it never fails.

## Build the app

```bash
scripts/package-ipa.sh simulator    # dist/iBuilderNX-simulator.app, signed ad hoc, verified
scripts/package-ipa.sh device       # dist/iBuilderNX-<date>-<time>.ipa and its .sha256, signed ad hoc, verified
```

The device IPA is ad hoc signed; SideStore or AltStore re-sign it with the user's Apple ID. `package-ipa.sh`:

1. builds the Rust core (`scripts/build-ios-ffi.sh`, `--features real-stages`; its cache is keyed on the sources);
2. builds the C shim when `build/shim/<kind>/` has none (`scripts/build-app.sh <kind>`): zsign + OpenSSL, the
   SPIRV-Cross wrapper (`app/c/spvc_cli.c`), the glslang wrapper (`app/c/glslang_cli.cpp`),
   checked against the functions `ios-app/HyperCore/Support/gameapp_shim.h` declares;
3. builds the shader bridge when `dist/frameworks/` has none (`scripts/build-shader-bridge.sh`);
4. generates the Xcode project with XcodeGen and builds the app;
5. copies the host (`dist/host-next/host-prebuilt-loadable-{ios,sim}.dylib`; `dist/host/` with `IBUILDER_ENGINE_NEXT=0`) and the bundle data (`scripts/bundle-data.sh`:
   game tables, host sources, the shared-font stand-ins, `HyperBuild.plist`);
6. signs every Mach-O (the increased-memory-limit entitlement must be in the signature) and runs
   `scripts/verify-ipa.sh` on the result.

`scripts/build-app.sh` compares its inputs with the pins in `app/inputs.tsv` (size and sha256): a mismatch is a warning,
fatal with `PIN_STRICT=1`. Delete `build/shim/` or `dist/frameworks/` to force a rebuild of the shim or the bridge.

### CFBundleVersion

`scripts/package-ipa.sh [device|simulator]` injects `CURRENT_PROJECT_VERSION` = UTC build time
`YYYYMMDDHHMM`, raised to last+1 when the clock is not ahead of the last value packaged for that kind
(`dist/.last-bundle-version-<kind>`, gitignored). installd rejects a lower CFBundleVersion than the
installed one, and SideStore/FlareStore reinstall the same bundle id to keep `Documents/`.
`scripts/verify-ipa.sh` fails an artifact whose version is not numeric or is below that record.

### The framework id

Every app build has a build id and a **framework id**, written by `scripts/bundle-data.sh` into the bundle's
`HyperBuild.plist` (`app_build`, `framework_id`, `shader_chain`, `host_sha256`). The chain stamps them into a built
game. After an app update, a built game whose stamp names the same framework id is ready: Play boots it, nothing is
rebuilt. A different framework id means the game is rebuilt, unless it can boot with the engine it was built with.

**Booting with the earlier engine** (`crates/ibuilder-pipeline/src/previous_engine.rs`). A built framework contains the host it was
grafted onto, and its rewrite, RomFS image and shader library were made by the same app: a later app can dlopen it and run that old
host on those files. Such a game stays « Jouer » (pill « Prêt · moteur précédent », the game sheet says which engine) when:

* its stamp names a build and it is not signed for export only;
* the stamp's `hyper_abi=` (absent: 1) is this app's `HYPER_ABI_VERSION` (`contracts/hyper_abi.h`): **bump it when a symbol the app
  calls in the host changes its meaning**, so that older games are rebuilt instead of booted;
* the library of its own chain is still in `Documents/shaders/<profile>/<id>/`: the stamp's `shader_chain=`, or for a stamp written
  before that line, the one chain the pack holds (two: refused). A game with no shader (`<id>.none`) or a GL / Vulkan layer pack needs
  none, whatever chain its stamp names. A library whose text is compressed also needs the stamp's `shader_lib_pack=1` (an engine that reads it).

The boot (`boot_only`) and the shelf (`ibuilder_framework_previous_engine`) apply the same function, on the same facts: « Jouer » first
brings `gameapp.config` (written by the last build) to this app's identity and chain and to the played game's pack folder, the cache
profile of its flags (`PlayConfigLogic`); a stamp whose `hyper_abi=` is not this app's is refused even when the config would call the
framework this app's own. The boot then uses the framework's chain for this run, builds nothing (`shader_build=0`), installs no
`<id>.shaders.tar` waiting in Documents (it would replace the old engine's library; the next build installs it) and writes
`host=previous` in `Documents/engine/boot.marker`, so the OTA engine history does not judge the active engine on that run.
« Reconstruire » moves the game to this app's engine; « Réassembler le moteur » is offered only when the library is of this app's chain.
« Préparer les shaders » names the engine the game boots with (its chain, the framework id of its `prepare.tsv`).

The framework id is the first 16 hex digits of the sha256 of the host dylib's sha256 followed by its shader chain id:
the two things that change what a build produces and how it boots.

`scripts/framework-id.sh [device|simulator] [--id]` prints a wider listing (`scripts/lib-hash.sh`,
`framework_id_listing`: the host, the chain, the stage crates, the game tables, the engine's profile sources and its
extractor `dm/tools/nx_extract/Program.cs`) and its hash, without building anything. It is a diagnostic: the app reads
only `HyperBuild.plist`.

### Fonts

A game needs the Switch's shared fonts. `scripts/bundle-data.sh` copies six stand-ins from the first of
`FONT_STANDINS_DIR`, `dist/font/`, and the engine tree's `dm/font/` that has any. Stand-ins made
with the engine's defaults are derived from macOS's Arial Unicode and Arial Rounded Bold: such an IPA is for your own
phone and must never be shared (see [../NOTICE.md](../NOTICE.md)). For an IPA you share, make the stand-ins from a
freely licensed font and point the build at them:

```bash
python3 scripts/make-free-fonts.py <engine dm/tools dir> NotoSansCJKjp-Regular.otf <out dir>     # needs fonttools
FONT_STANDINS_DIR=<out dir> scripts/package-ipa.sh device
```

A device IPA without stand-ins is refused (a game that waits for `GetSharedFontLoadState`, Mario Kart 8 Deluxe among them, stays on
« Préparation du jeu » for ever); `ALLOW_NO_FONTS=1` packages it anyway. A licence file beside the fonts (`LICENSE*`) goes into the
bundle with them.

### Licences

`licenses/` holds the licence text of everything the app embeds and `components.tsv` lists it (file, name, version, licence); [../NOTICE.md](../NOTICE.md) says what each piece is for.
`scripts/bundle-data.sh` copies both to `Licenses/` in the app, which « Réglages › Licences » reads offline, an exported game too (it is the same app bundle).
`scripts/gate-licenses.sh` (in `gate-all.sh`), `verify-ipa.sh` and `verify-export-ipa.sh` fail when a text is missing. After `Cargo.lock` changed, `scripts/licenses.py lock` says which crates
the list of Rust licences lacks. A new component needs its text, taken from the source that is really embedded, and its row.

### Seed lists

The seed lists of the games leave the app: `bundle-data.sh` writes them to `dist/seed-lists/pso-lists-<sha>.bin`, to be published **before** the IPA when it is new
([RELEASE-PIPELINE.md](RELEASE-PIPELINE.md), « Les listes de départ »). `SEED_LISTS_IN_IPA=1` keeps them in the app. Outside CI they stay in it by themselves when the
published file does not answer.

## The engine host: shipped, or next (`IBUILDER_ENGINE_NEXT`)

The app grafts each game onto a prebuilt engine host (`host-prebuilt-loadable-{ios,sim}.dylib`). Two engines can make it, chosen by **one variable**:

| | default (unset / `1`) | `IBUILDER_ENGINE_NEXT=0` |
| --- | --- | --- |
| engine | nxnative `9f59267e` + the 44 NX2Apple `v1.5.5` `c2a619b3` patches re-cut in `engine-patches-next/fork/` (`scripts/make-next-base.sh`) | the previous engine: nxnative a3663659 + the 54 NX2Apple patches + base engine patches |
| patches | `engine-patches-next/` with its `fork/`, `base/`, `host/` and `load/` (`PORTING.tsv` says patch by patch what became of the previous series) | `engine-patches/` and host patches `0006..0013` |
| shader chain | `e2490ba328fe` (nxnative's own is `bfe61e92d46e`; `engine-patches-next/0950` to `0993` change it) | `6c53446391cc` |
| host written to | `dist/host-next/` (`dist/host` is never touched) | `dist/host/` |
| work folder | `target/host-work-next` | `target/host-work` |
| data of the IPA (game tables, host sources, chain id) | the patched tree the host build left in `target/host-work-next/engine` (`IBUILDER_ENGINE_NEXT_DM` names another) | `$IBUILDER_ENGINE_DM`, else `target/deps/engine` |

The published app ships the default; `0` is kept to rebuild the previous engine. The stage 3 code in this repository builds libraries for the default's chain only. The variable is read by `scripts/lib-engine-next.sh`, which every one of them
sources; it lists, with the reason of each, what the switch sets (`NXPOCKET_ENGINE_BASE`, `ENGINE_PATCH_DIR`, `HOST_PACHES_DIR`, `EXPECT_CHAIN`, `HOST_WORK`, `HOST_OUT`, `DM_DATA_CONST_ADDR`, ...); a variable already in the environment wins.

```bash
scripts/make-next-base.sh                                   # once, with the network (about 1.2 GB): target/engine-sync/base-next
scripts/build-host.sh device                                # dist/host-next/host-prebuilt-loadable-ios.dylib, HOST-MANIFEST.txt (about a minute)
HOST_TESTS=1 scripts/build-host.sh device                   # + the engine's own self-tests on this Mac (about 45 minutes)
scripts/package-ipa.sh device                               # the IPA with that host and the patched tree's data
```

What stops a build, by name:

* **the series is not the shipped one's twin**: `scripts/check-next-series.sh` compares `engine-patches/` with `engine-patches-next/SHIPPED.sha256` (the sha256 of every shipped patch when the next series was cut). A patch that changed, or one
  added since, has to be re-cut into `engine-patches-next/` (or marked dropped in `PORTING.tsv`), and then `scripts/check-next-series.sh --record`. `IBUILDER_NEXT_DRIFT_OK=1` builds anyway and says what drifted;
* **the host's segment layout** (`check_layout` in `build-host.sh`, both modes): `__DATA_CONST` and `__DATA` high on a 16 KiB page, no two segments overlapping, a gap for the game below them of at least `HOST_GAP_MIN` and at most `HOST_GAP_MAX` (640 and 800 MiB with the switch), and (`HOST_DC_MARGIN`,
  `0x10000` with the switch) room between `__DATA_CONST` and `__DATA`. The next host's `__DATA_CONST` is `0x30000` bytes, linked at `0x2ff80000` (`DM_DATA_CONST_ADDR`), below `__DATA` at `0x30000000` (`DM_DATA_ADDR`).
  The gap has a ceiling because dyld takes the image's whole span in one piece: at the former `0x80000000` the framework took 2.04 GB of the one 6.00 GB hole an iPhone app without the memory entitlements has
  (LiveContainer), and the guest's 5 GB block no longer fitted beside it (`reserve guest AS`, 2026-12-16).
  The assembler (`ibuilder-macho`) reads the gap from the host and refuses overlaps, a game that reaches the high segments, and a host that overlaps itself; its tests cover the next host's layout;
* **a switch the app sets that the new host no longer reads** (`HOST_ENV_CHECK=1`, the switch sets it): every `DM_*` name in `crates/`, `ios-app/`, `app/` that the old host read must be in the new one; `HOST_ENV_ALLOW_LOST` names the ones given up on purpose;
* **an export lost** (`HOST_EXPORTS_ALLOW_LOST` names the nine internal ones that went), a symbol the app resolves (`host_symbol`, the shim) not exported, a missing marker of a patch of the series;
* **package-ipa.sh**: the Rust stage 3 builds libraries for the chain in `scripts/rust-shader-chain.txt` (today `e2490ba328fe`). It names and stamps them with the chain it is given, the host's, so with a host of another chain it would
  make libraries the host accepts and reads wrong: `package-ipa.sh` refuses such a host. When the engine's chain moves, port it to the Rust crates first ([SHADER-CHAIN-PORT.md](SHADER-CHAIN-PORT.md)), then change that file and `EXPECT_CHAIN` in
  `scripts/lib-engine-next.sh`. `IBUILDER_NEXT_OLD_RUST_CHAIN_OK=1` packages anyway, for verification only (the artifact says so: `HyperBuild.plist` `rust_shader_chain`). The host itself refuses a library of another chain by name and does
  not crash (`t_chain_refuse`, and the two texts `build-host.sh` checks in the dylib).

A new chain means every built game is rebuilt once after the app update; saves stay. `docs/ENGINE-UPSTREAM-SYNC.md` has the history of each base.

## Other checks

```bash
scripts/check-no-spawn.sh <app folder>     # the app imports no fork / exec / spawn
scripts/check-forbidden-files.sh           # no key, certificate, profile, game container or Switch module in the tree
scripts/verify-export-ipa.sh <Name.ipa>    # checks a game exported by the app
scripts/usb-install.sh <app folder>        # sign a COPY with Xcode's provisioning and install it over USB (developer use)
```

## What CI does

`.github/workflows/ci.yml` runs on every push to `main` and every pull request: `fmt`, `clippy`, `test` (cargo nextest
plus doc tests, with skipped tests counted), `c-tests` (`app/c/test`), `no-spawn`, `scripts` (shellcheck), `forbidden-files`,
`secrets` (gitleaks), `ios-ffi` (both iOS targets build) and `workflows` (actionlint). The app and the IPA are not built
in CI: they need inputs that are not in this repository.

## Releasing, and the SideStore / AltStore source

A *source* is a JSON file listing apps: name, bundle id, icon and, per version, the IPA URL, size, sha256 and minimum
iOS. SideStore and AltStore read it, install the IPA from its URL, and offer an update when the listed version is newer
than the installed one. This repository has **one** source, `apps.json`; the IPAs are assets of the GitHub
releases, not files in the repository. It is the source iBuilder already published (`dev.ibuilder.source`), so the
installs of iBuilder 0.1.x are offered iBuilderNX as an update: see [RELEASE-PIPELINE.md](RELEASE-PIPELINE.md).

Add the source in the client with this URL, or open `sidestore://source?url=<URL>` / `altstore://source?url=<URL>`:

```
https://raw.githubusercontent.com/Absenti/iBuilder/main/apps.json
```

The client re-signs the IPA with the user's certificate. The same holds for a game the app exports: with no `.p12`
imported its framework is signed ad hoc (stamped `signature=adhoc-export`, never booted inside the app), and the
installer re-signs it with the rest of the IPA. The size and sha256 in the source are those of the file as released.
Each release has `<ipa>.sha256` next to the IPA; compare it with `shasum -a 256` and with the entry in the source.

To release:

1. `scripts/release-local.sh --repo Absenti/iBuilder` runs the gates, the tests, the host build, `package-ipa.sh device`
   and `verify-ipa.sh`, leaves the IPA and its `.sha256` in `dist/release/` and adds the version to
   `apps.json` (nothing is committed or pushed). Set `FONT_STANDINS_DIR` to free stand-ins first (see Fonts).
2. Publish the seed lists when their release does not exist yet (« Les listes de départ » of [RELEASE-PIPELINE.md](RELEASE-PIPELINE.md)), then a GitHub release (not a pre-release) with the IPA and its `.sha256`.
3. `.github/workflows/release.yml` runs on `release: published`: it downloads the IPA, checks it against the `.sha256`
   asset and GitHub's digest, runs `scripts/verify-ipa.sh` (from the tagged tree) and `scripts/check-no-spawn.sh`, then
   runs `scripts/update-source.py` (version, build and minimum iOS read from the IPA's `Info.plist`; the date from the
   release) and opens a pull request `release/apps-json-<tag>` that changes `apps.json` only.
4. Review and merge it. Merging publishes the update: the clients read `main`.

By hand, the way releases are made since 0.2.2:

1. Set `MARKETING_VERSION`. When the engine host was rebuilt: `scripts/make-engine-inputs.sh`, upload the archive to a new pre-release `engine-inputs-<chain>`, update `sidestore/engine-inputs.env`.
2. `scripts/package-ipa.sh device` on a Mac with Xcode 27; publish `dist/seed-lists/pso-lists-<sha>.bin` when its release does not exist yet ([RELEASE-PIPELINE.md](RELEASE-PIPELINE.md), « Les listes de départ »); copy the result as `iBuilder-<version>.ipa` and write `iBuilder-<version>.ipa.sha256` beside it (`shasum -a 256`).
3. Create the release `v<version>` as a draft on the commit the IPA was built from, attach the two files, publish it as the latest. The new tag also starts `build-ipa.yml`: cancel that run (it never overwrites a published IPA).
4. `release.yml` then checks the IPA and opens the `apps.json` pull request, as in steps 3 and 4 above.

`apps.json` can also be updated from the IPA on disk:

```bash
python3 -I scripts/update-source.py --repo <owner>/<repo> --tag v0.1.0 --ipa dist/iBuilderNX-<date>.ipa
python3 -I scripts/update-source.py --validate --require-versions
```

Things to know:

* Enable *Settings > Actions > General > Allow GitHub Actions to create and approve pull requests*, or the workflow can
  only push the branch. A pull request opened by a workflow does not start `pull_request` workflows: close and reopen
  it, or run `gh workflow run ci.yml --ref release/apps-json-<tag>`.
* A release must raise `CFBundleShortVersionString` (`MARKETING_VERSION` in `ios-app/project.yml`). `update-source.py`
  replaces the entry with the same version and build, so repeating the pair gives the phones nothing to update to.
* The source also declares the app's permissions (`appPermissions`: the increased-memory-limit entitlement);
  AltStore refuses an install whose declared permissions differ from the IPA's, so `update-source.py` compares them
  when it can read the IPA.
* The source keeps the newest 10 versions, newest first, in the v2 format (`versions[]`).
* Pre-releases are not listed automatically: run the workflow by hand (*Actions > Release > Run workflow*, with the tag).
* `package-ipa.sh` blanks the build machine's home directory out of the bundle (step 4e, `scripts/scrub-build-paths.py`:
  every `/Users/<you>` becomes `/Users/xxxx` of the same length) before it signs, and `verify-ipa.sh` fails when one is
  left. Other personal strings (a team id, a host name) are not looked for: check a release with `strings` before you
  publish it.
