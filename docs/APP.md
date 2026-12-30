# The app (SwiftUI + C + Rust)

`ios-app/` is the app. `app/` holds only its C shim (built by `scripts/build-app.sh`), the per-game tables and a
profile fixture.

## Layers

```
SwiftUI views            Bibliothèque / Build / Réglages   ios-app/HyperCore/{Library,Build,Settings}
Shelf / SourceStore      what a game is on screen, where games come from (Library/Shelf.swift, Engine/Sources.swift)
BuildQueue               the queue, the heat file, the end-of-build notice (Engine/BuildQueue.swift)
Engine.swift             the only door to the Rust core    (bridging header -> ibuilder.h)
ShaderBridge.swift       dlopen of the NativeAOT dylib      (a build, or a shader the library lacks)
libibuilder_ffi.a        the chain, through ibuilder.h      crates/ibuilder-ffi
RyujinxShaderBridge      dmsh_xlate as an iOS dylib         shader-bridge/ (NativeAOT, net9.0)
```

The app never links the .NET runtime: `RyujinxShaderBridge.framework` is embedded
(`embed: true`, `codeSign: true`) but declared `link: false` in `ios-app/project.yml`, so it is not
in the executable's `LC_LOAD_DYLIB` list (checked by `scripts/verify-ipa.sh`). `ShaderBridge.load()`
runs `dlopen(..., RTLD_NOW | RTLD_GLOBAL)` in a build session, and in a game at the first shader its
library lacks (`sessionTool`): some games compile shaders themselves (DEAD OR ALIVE Xtreme 3 Scarlet: 7,
its menu texts), and no build can have those. NativeAOT has no `dlclose`, so a game that lacks nothing
never opens it. An exported game carries the bridge too (10 MB, 4 in the IPA) and uses it the same way.

For a build it runs with a heap a core, six at most (`ServerGarbageCollection`, `ShaderBridgeLogic.buildStart`):
faster with several threads, 555 MB of addresses with `DOTNET_GCSegmentSize` at 32 MB (20 GB without).

What it takes of a game (.NET 9.0.23, measured 2026-12-22): one heap (`DOTNET_gcServer=0`), 69 MB of
addresses with the same segment size, both of which `prepareForGame` sets before the engine starts; 6 MB of
memory, 1 to 10 more for a few shaders. A game played after a build in the same session keeps the build's. The runtime ends the process when it does
not get its addresses, so `ShaderBridgeLogic` asks for a free block of 256 MB first. With no such block the
shader waits (`LiveQueue::postpone`), is tried again for three minutes, and is translated before the next
start of the game. Where addresses are short (LiveContainer: one hole of 6 GB) the translator is never
opened before the engine, whose block needs that hole whole.

## The interface

Three tabs, the same cards and palette as the .NET app it replaces (iBuilderRust); [../README.md](../README.md) shows
the Library on iPad and the Build tab on iPhone.

* **Theme** (`App/Theme.swift`): warm black ground `#0E0E12`, cards `#19191F`, ivory text `#F1ECE3`, one amber accent
  `#EFB15A` (black text on it), mint OK, red errors; capsule buttons, state pills, a floating capsule tab bar.
* **Bibliothèque**: cover flow (default) or grid (`UIPrefs.libraryGrid`); one row of capsules per state (`StateButtons`); a
  long press or the « ··· » menu (`ItemMenu`); a tap on a built game opens `GameSheet`.  `Shelf.items` merges what is built
  (`Documents/games/<id>/`), what is on the phone as a file and what a source holds into one list of six states.
* **Build**: « + » menu, the build that runs (five stages, Pause / Reprendre / Annuler), the queue, « Prêts à construire »,
  « Dans le cloud ».
* **Réglages**: four tiles, storage bar, BUILD switches (written to `gameapp.settings.tsv`, read by the chain:
  `parallel_shaders`, `low_performance`, `fast_build`, `xlate_optimized`), SOURCES, DIAGNOSTICS.  The previous Réglages is
  « Avancé » (signature, `.p12`, profils en ligne, Memoryless, storage, saves).

* **First launch** (`App/WelcomeView.swift`, rules in `WelcomeLogic.swift`): four short steps, prod.keys, the `.p12`, memory, the first game; each shows what is already there and uses the imports of Réglages
  (`Settings/IdentityImports.swift`). It shows by itself once, to somebody with neither keys nor games, never over a build or a game nor in an exported app; Réglages › « Assistant de démarrage » opens it again.
* **The images-per-second counter** (`Build/CounterPlace.swift`, rules in `CounterPlaceLogic.swift`): the app draws it, not the engine. On the picture, a finger that rests on it 0.6 s and then pulls moves it. Over a
  control of the pad (its own place is above ZL) a touch is the control's to its end, whatever it does; there, « Déplacer » under « Compteur à l'écran » arms the counter for 10 s: the next touch on it takes it at once and
  never reaches the game. A touch elsewhere, the menu or the end of the game disarms it. « Remettre à sa place » is beside it. One place for every game (`UserDefaults` `counterPlace`, a share of the safe area); during TV play
  it stays on the phone.

## Sources

Nothing is contacted until the user adds a source, and nothing is added automatically.

| Source | What it reads | Notes |
|---|---|---|
| Dossier (Files app) | a security-scoped bookmark: iCloud Drive, Google Drive, OneDrive, Dropbox, SMB shares the Files app connected to | two levels of subfolders (400 max), iCloud placeholders listed under their real name; a game is copied on request (coordinated read, APFS clone else copy, `.part` then rename, free-space check) |
| Réseau local (HyperForge) | one `host:port` the user typed; `ibuilder_lan_list` / `ibuilder_lan_download` over `hc-forge-lan` | resumable, SHA-256 checked; no encryption, no authentication, no discovery; not cancellable (the part is kept) |
| NAS (SFTP) | one `host:port`, `ibuilder_sftp_*` over `crates/ibuilder-sftp` (russh, pure Rust) | the server's key is read without logging in, the user trusts and pins it, another key is refused before any credential is sent; a password or a private key lives in the Keychain; two levels of subfolders; resumable (`tmp/sftp/<source>/<name>.part`), cancellable |

The list of what a source holds is cached in `Application Support/ibuildernx.sources.json` and shown at once at the next
launch; sources are listed again at launch and after 15 minutes in the foreground, never while a build runs.

« Ajouter depuis un dossier sans copier » (Build › « + ») picks a folder once (not kept as a source) and copies the chosen
files the same way.

## Mods and cheats, heat, the framework check

* **Mods et cheats** (game sheet › « Mods et cheats », `Library/ModsSheet.swift`): `ibuilder_mods_*` (`crates/ibuilder-ffi/src/mods.rs` over
  `crates/ibuilder-mods::manage`) lists the store `Documents/games/<id>/mods/<mod>/{romfs,exefs,cheats}`, switches a mod, a `.pchtxt` block
  or a cheat (`mods.tsv`), deletes, and imports a `.zip` or a folder (Atmosphere, Ryujinx / yuzu, loose layouts; what is not this game's
  is left out and said). The chain applies them: code patches in stage 2 (« Reconstruire pour appliquer » when `mods.applied` differs),
  RomFS files and cheats at each boot.
* **Heat** (`Engine/Heat.swift`): before a build, a resume, a queue step or a play on a serious or critical thermal state, « Contrôle de
  chaleur » asks (Démarrer quand même / Attendre); « Attendre » starts by itself at fair or nominal.
* **Framework check** (`Engine/FrameworkCheck.swift`): `ibuilder_classify_framework_id` on `Documents/gameapp.framework` and the ids in
  `HyperBuild.plist`. Same framework id: playable, no rebuild; otherwise « À reconstruire » with the reason.
* Launch arguments for the simulator only (a developer passes them, a user cannot): `-fakeThermal <0-3> [-fakeThermalCoolAfter <s>]`,
  `-modsImport <path under Documents>`, `-sftpKeyFile <path under Documents>` (the Files picker of the simulator shows only the
  provider's root).

## Per game

`Documents/games/<id>/settings.tsv` (`mode`, `fps`, `picture`, `show_fps`) is read by the chain before the boot;
`cover.jpg` (chosen cover, preferred over `icon.jpg`); `update.used` marks an update that went into a successful build.
An update file (`…800`) in `games/` is paired by title id and passed as `nsp_update`.

## The flags the Build screen writes

`Engine.flagsStatuses` reads the list and verdicts from the Rust core (`ibuilder_flags_statuses`), the toggles
write through `ibuilder_flags_save` into `Documents/games/<title id>/hyperflags.tsv`, and the cache
sub-directory shown on screen comes from `ibuilder_flags_cache_dir` (`classic_v1` / `bindless_v1`).
No flag has a Swift-side default of its own: the contract is `contracts/hyper_abi.h`, and
`crates/hc-flags/tests/header_sync.rs` fails if the header and the Rust table disagree.

## Two artifacts

`scripts/package-ipa.sh device` builds the full app (shader translation included, 21/21 checks).
`scripts/package-ipa.sh device light` builds the same app **without** `RyujinxShaderBridge.framework`:
it plays games already built, it cannot build one.  17.4 MB vs 14.0 MB, and `verify-ipa.sh <ipa>
device light` states the four bridge claims as skipped instead of hiding them.

## What the app does end to end

Import (folder, picker, Files) → build (stage 1..4 of the Rust chain, shaders included) → **play**
(one tap on the card of a built game, or *Jouer* in the Build tab) → quit.  Réglages reports what the
app occupies and lets it go: `extract/` (the unpacked game and its RomFS image), the shader cache,
the built frameworks and the exports.  Saves are the chain's `games/<TitleID>/save`; *Exporter* copies
one into `Documents/Exports/<TitleID>_<date>/`, which *Ouvrir Exports* shows in Files.

The player hands its `CAMetalLayer` to the engine only once the view is on screen and sized, and the
boot waits for that hand-over: given the layer at view creation, the engine drew into a surface
nothing displayed and the screen stayed black while the log counted frames.

Quitting closes the app on purpose: the guest runs inside the process (NativeAOT cannot be unloaded)
and the host ends the process itself (`SIGTERM to self`, then 1-3 s writing the pipeline archive).
The player says so instead of letting it look like a crash.

## The picker and open-in-place

The rule is **zero copy**: a 30 GB dump is never duplicated.

* `PickerPresenter` presents `UIDocumentPickerViewController(forOpeningContentTypes:asCopy: copy)`
  with a **retained** delegate and both callbacks logged (`PickerLog`, shown in Réglages).
* `IncomingFileRouter` takes the security scope for the inspection only, probes the file with POSIX
  `open`/`fstat`/`pread` (size + magic, no memory), then stores a bookmark
  (`url.bookmarkData(options: [])` — never `.withSecurityScope`, which does not exist on iOS) in
  `Documents/library.json`.  The chain resolves that bookmark and holds the scope for the run.
* A URL that arrives in `Documents/Inbox/` was **copied** by iOS; the app says so and offers the
  APFS rename into `imports/` or deletion, never a silent duplicate.
* `Documents/games/` is both the drop folder and the built-probes folder: a dump at its root and a
  `<TitleID>/` built next to it, one place in the Files app.  It is created at launch (with a
  placeholder, so it shows up) and scanned at launch, on `.scenePhase == .active`, on
  pull-to-refresh and by a 2 s foreground poll timer (`GamesFolder`), so a drop appears while the app runs.
  Réglages and the library banner open it with `shareddocuments://<path>`.  A file there is ours:
  no security scope, no bookmark, no copy.  Do **not** add a second folder differing only by case:
  on a case-sensitive volume the sandbox cannot even read the case-variant path (measured), and the
  Files app shows two folders a user cannot tell apart.
* On a misaligned signature the picker cannot open in place at all, so `+` first explains the two
  routes (folder, or a temporary copy with the free space shown) and only then opens the picker in
  copy mode; the copy is renamed into `games/` at once, and `tmp/import/` + `Inbox/` are emptied at
  every launch so a crash never leaves 30 GB behind.
* `SigningInspector` reads the kernel's `application-identifier` (`csops`) and shows whether it
  disagrees with `CFBundleIdentifier` (an explicit profile re-signs as `TEAM.<bundle id>`; the
  picker's remote service then refuses the sandbox extension and closes without a delegate call).

## Importing a dump

Three paths, in this order of reliability:

1. **Files app → Documents** (« Sur mon iPhone › iBuilderNX ») : the file appears in *Imports*
   because the scan reads `Documents/` as well as `Documents/imports/`.
2. **+ → sélecteur** : copies the file into `Documents/imports/`.
3. **Ouvrir avec / partager vers iBuilderNX** : the app declares the type
   `dev.ibuildernx.switch-archive` (`.nup`, `.nsp`, `.xci`, `.nsz`, `.xcz`, `.ncz`, `.nca`), which is also what makes them selectable on an install
   whose picker refuses an unknown extension.

## Files on disk

| Path | Content |
|---|---|
| `Documents/prod.keys` | the user's keys (dropped through the Files app; `UIFileSharingEnabled`) |
| `Documents/imports/` | the dumps as imported, untouched — nothing is extracted yet |
| `Documents/games/<title id>/` | per game: `icon.jpg`, `name.txt`, `hyperflags.tsv` |
| `Documents/seed-lists/<title id>/` | the seed lists downloaded for the games ([UPSTREAM-PROFILES.md](UPSTREAM-PROFILES.md)); can be deleted, the app gets them again |
| `Documents/DmGameProbe.framework/` | the built game (written by the chain, not by the app) |

Protection: `Documents` is set to `NSFileProtectionCompleteUntilFirstUserAuthentication` at launch so
a locked screen does not revoke the keys of a running build (Verrou #27).

## The chain

`ChainRunner` writes `gameapp.config` (the same keys as the reference app: `extract_out`, `exe_dir`,
`modules`, `patched_dir`, `host_dylib`, `framework_out`, `profile`, `romfs`, `shader_manifest`,
`boot_*`, plus `nup=` for a Switch 2 package), then calls `ibuilder_create` + `ibuilder_run_chain` on
a detached task. Its log and progress callbacks append to the Build tab; the same lines are on disk
(`pipeline.stages.log`, `gameapp.chain.log`). `ibuilder_request_stop` cancels a run.

The translator callback is `ShaderBridge.toolPointer` (the NativeAOT entry, same contract as
`ibuilder_tool_fn`). SPIRV-Cross, glslang and zsign come from the C shim
(`app/gameapp_shim_rust.c`, built by `scripts/build-app.sh`, shipped as
`build/shim/<kind>/`): `gameapp_spirv_cross`, `gameapp_glslang`, `gameapp_sign` /
`gameapp_sign_identity` (an exported IPA) / `gameapp_sign_adhoc`. Signing needs the user's `.p12` in the Keychain (Réglages › Certificat); without
it the chain signs ad hoc, for export only.

## Play

*Jouer* (Build tab, only when `Documents/DmGameProbe.framework` exists) presents a full-screen
`MTKView`; its `CAMetalLayer` is handed to the host (`ibuilder_set_game_layer` +
`gameapp_set_game_layer`) and `gameapp_run_chain` boots the built framework in process. The overlay
toggles on tap. *Quitter* (`Engine.quitGame`) tears the host down **in the process** by default
(`ibuilder_quit_game_in_process` → the host's `dm_host_teardown_for_shell`: audio, graphics, the guest's
threads and its address space): the boot returns, the player is back in the app. The engine is loaded once
per process (dyld keeps the image, its state included), so a second game in the same session is refused
with « ferme iBuilderNX puis rouvre-le » (`Engine.engineSpentInProcess`). The old way — `ibuilder_quit_game`,
SIGTERM to self, the app closes — is used when Réglages › « Fermer l'app en quittant un jeu » is on, when the
host has no teardown, when the teardown has not come back in 20 s, and for « Appliquer et quitter » (its
relaunch marker is read at the next launch).

## Logs

Every log panel (`LogPane`) is selectable, has **Copier** (whole panel, one tap) and shares the file
it comes from; the files themselves stay in `Documents/`.

## Signing

`scripts/package-ipa.sh` builds with `CODE_SIGNING_ALLOWED=NO`, then signs every Mach-O itself:
`ldid -S` for the device, with the app's entitlements flattened to one line (ldid's plist reader
rejects a DOCTYPE); `codesign -s -` for the simulator, without entitlements (an ad-hoc simulator app
carrying `increased-memory-limit` does not launch). `scripts/verify-ipa.sh` reads the signature back.

## Launch arguments (test aids)

| Argument | Effect |
|---|---|
| `-startTab Build` | opens a tab directly (`Bibliothèque`, `Build`, `Réglages`) |
| `-sourcesSelftest <folder>` | lists a folder under Documents like a folder source and clones/copies its files into `games/`; trace in `Documents/.diag/selftest.txt` |
| `-showWelcome <0…3>` | opens the first-launch assistant on that step |
| `-seedListsURL <http://127.0.0.1:port/file>` | simulator only: downloads the seed lists from there |
| `-runChain` | starts the chain at launch (same as the Build tab's button) |
