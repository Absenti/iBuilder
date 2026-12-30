# Hidden diagnostics (`Documents/.diag`)

The app keeps a diagnostics folder, `Documents/.diag`. The Swift app, the Rust chain
(`crates/ibuilder-pipeline/src/diag.rs`) and the engine host write into it. A folder whose name starts with a dot is
not shown by the Files app; nothing here is sent anywhere.

## Fetch it from a Mac (phone on the cable, trusted, developer mode)

```
xcrun devicectl device copy from --device <udid> --domain-type appDataContainer --domain-identifier <bundle id> --source Documents/.diag --destination <folder>
```

The app's own log share (the game sheet, the player and Settings) zips the end of `gameapp.chain.log`,
`pipeline.stages.log`, `gameapp.guest.log` and `gameapp.decisions.tsv` (with `.1`) in `Documents/`, plus
`.diag/previous-run.txt`, `compat-records.txt` and `air-report.txt` when present.

## What is in it

| file | written by | content |
|---|---|---|
| `device.txt` | Swift (`ios-app/HyperCore/App/DeviceCompat.swift`, once at launch) | the device, the iOS version and whether it can run games (iOS 26, Metal 4, BC textures, memory) |
| `perf.jsonl` | Swift (`ios-app/HyperCore/Engine/PerfLog.swift`) | while a game runs: one line a second, one at start and one at stop (frame, GPU time per frame and its source, thermal state) |
| `pipeline-<session>.jsonl` | Rust (`ibuilder-pipeline/src/diag.rs`) | `chain` (pid, device, kernel, config without secrets, memory), `stage_begin` / `stage_end` (seconds, outcome, memory), `fail`, `stage` (when the step changes and every 30 s), `mem` (every `[mem:tag]` line as numbers), `log` (lines with `[RED]` / FAILED / REFUSED / warning / error / cannot / could not), `env` (the game's diagnostic switches), `boot_begin` / `boot_end` |
| `memstat-<session>.tsv` | the host (`DM_MEMSTAT`) | one line a second while a game runs: footprint, Metal allocation, resident and charged memory by region class |
| `env-applied.txt` | Swift (`ios-app/HyperCore/System/EnvFile.swift`) | the effective switches read from `Documents/env.txt` at launch |
| `selftest.txt`, `mfx-geometry.txt` | Swift self-tests (sources, MetalFX) | traces of the simulator self-checks, read back from the Mac |
| `previous-run.txt` | read, not written, by the current app | how the previous launch ended, when an earlier tool left one; the crash doctor and the log share include it |

## The host's switches turned on for a game (`diag::host_env`)

Only where nothing set them already (a test harness, `Documents/env.txt`); `diag_host=0` in `gameapp.config` leaves all of them off: `DM_BOOTPROF=1` (boot timing: mapping, relocation, Metal library, pipelines, uploads, first present), `DM_MEMSTAT=<.diag/memstat-...>` with `DM_MEMSTAT_WALK=60` (the walk of the whole map once a minute, the totals each second), `DM_PSO_WAITLOG=1` (draws that waited more than 20 ms for a pipeline), `DM_SLOWFRAME=1` (timing of dropped frames), `DM_HITCH_DUMP=2000:20` (no frame for 2 s: every guest thread, once per stall), `DM_FD_LOG=120`. The guest log (`gameapp.guest.log`) carries their lines.

## Putting a build on a phone that is on the cable

`scripts/usb-install.sh <app folder>` signs a COPY with Xcode's automatic provisioning (bundle id `dev.ibuilder.app.usb`, your team's development certificate, the entitlements already in the executable), installs it with `devicectl` and launches it. It never reads a provisioning profile or a private key. The deliverable `.ipa` stays ad hoc signed for SideStore / AltStore.

## Where a crash happened (`gameapp.chain.log`)

A fatal signal before the engine takes over (`ibuilder-pipeline/src/sys/signals.rs`) ends the log with three lines:

```
[gameapp] crash at: dyld+0x3f2c4, address 0x2ff8c0a08
[gameapp] crash called from: dyld+0x2e110, dyld+0x1c9f0, DmGameProbe+0x...
[gameapp] received SIGSEGV: the process is terminating here (this line is the cause the log carries)
```

`<image>+<offset>` is an offset from the image's header. The log also holds the build of iOS and of the app, which name the binaries: `atos -o <binary> -l 0x0 -offset <offset>`, or
the disassembly of the `dyld` of that build. While the game's framework loads, a fault of the loading thread is written there even when the .NET runtime of the shader translator owns the
signal. Once the game runs, faults are the engine's (`[dm] CRASH sig=` in `gameapp.guest.log`).

## Before you share a log

The files contain device names, file names and paths. Read them and remove personal information before posting them in an issue (see [../SECURITY.md](../SECURITY.md)).
