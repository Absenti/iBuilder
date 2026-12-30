import Foundation
import SwiftUI

/// Runs the Rust chain (`ibuilder_run_chain`) on a thread of its own and streams its log lines.
///
/// This is the whole build driver: the app writes `gameapp.config` (the same keys the C# app
/// wrote), hands the library the callbacks it needs, and lets it run profile → rewrite → shaders →
/// assemble → sign. No stage is re-implemented here.
///
/// The translator callback is the NativeAOT bridge (`ShaderBridge.translate`, same contract as
/// `ibuilder_tool_fn`). SPIRV-Cross is not registered yet: until the shim is linked (next step)
/// stage 3 can convert Switch code to SPIR-V but not finish the MSL, and the chain says so.
@MainActor
final class ChainRunner: ObservableObject {
    @Published private(set) var running = false
    @Published private(set) var lines: [String] = []
    @Published private(set) var stageText = ""
    @Published private(set) var stageFraction: Double = 0
    @Published private(set) var stageIndex = 0
    @Published private(set) var stageCount = 0
    @Published private(set) var lastResult = ""
    @Published private(set) var lastRC: Int32?
    /// Set when a build/re-assembly succeeded but could not be captured into its slot: surfaced as a visible notice.
    @Published private(set) var slotNotKeptNotice: String?
    /// Why the last « Jouer » ended without a game on screen, in plain French (nil while it is under way, and when the game booted): the boot overlay shows it instead of its spinner.
    @Published private(set) var playFailure: String?
    /// The file name of the container the current (or last) build reads: the Library and the Build tab
    /// match their rows on it.  `pausedContainer` is set while that build is paused (rc 131).
    @Published private(set) var currentContainer: String?
    @Published private(set) var pausedContainer: String?
    /// Which game the last run (a build, a hot re-assembly or a play) was for, kept after it ends: the title id (upper case) when known, and the container's file
    /// name.  The Crash Doctor only speaks about the game that failed.
    private(set) var lastRunGameID: String?
    private(set) var lastRunContainer: String?
    /// Counts the builds/boots that ended: the queue and the notification wait on it.  A hot re-assembly of the host is not a build (it has no container and
    /// must not end a queued or paused item): it moves `reassembleCount` instead.  Views that only refresh after any run observe `runEndCount`.
    @Published private(set) var finishCount = 0 {
        // the run that just ended, as it ended: a resume iOS's pause asked for (`BackgroundBuild`) can start the next run before SwiftUI
        // delivers `finishCount`'s change, and `start` clears `lastRC` / sets `currentContainer` (the build queue read rc nil: « failed »)
        didSet { endedRC = lastRC; endedContainer = currentContainer; endedAutoResumes = false; endedAt = Date() }
    }
    /// `lastRC` / `currentContainer` of the run `finishCount` last counted, and whether it resumes by itself (a pause iOS imposed): what `BuildQueue.chainEnded` is given.
    private(set) var endedRC: Int32?
    private(set) var endedContainer: String?
    private(set) var endedAutoResumes = false
    /// Counts the hot re-assemblies of the host that ended (`reassembleHost`).
    @Published private(set) var reassembleCount = 0
    /// Moves after any run ended, a build or a re-assembly.
    var runEndCount: Int { finishCount + reassembleCount }
    /// A build (or a boot) is running, not a hot re-assembly: what shows a game as « building » (the container is still the last build's during a
    /// re-assembly, which has none).
    var buildRunning: Bool { running && !lastRunWasReassembly && !lastRunWasPlay }
    /// Whether the last run started was a hot re-assembly of the host (its `lastRC` is not a build's: the build banner and the queue ignore it).
    @Published private(set) var lastRunWasReassembly = false
    /// Whether the last run started was a « Jouer » (a boot of the built game), not a build: the Médecin automatique only reads a play's failure.
    @Published private(set) var lastRunWasPlay = false
    /// The last build used a provisional profile while Réglages › Profils en ligne was off: the Build tab offers the switch (it stays off until the person turns it on).
    @Published private(set) var provisionalWithUpstreamOff = false
    @Published private(set) var stopRequest = 0
    private var onReassembleFinished: ((Int32) -> Void)?
    /// Rolling pace tracker for shader translation/build progress, immune to initial cache skips and mid-build thermal shifts.
    struct ShaderPace {
        private(set) var total: Int = 0
        private(set) var originDone: Int = 0
        private(set) var originAt: Date?
        private(set) var samples: [(at: Date, done: Int)] = []

        mutating func reset() {
            total = 0
            originDone = 0
            originAt = nil
            samples.removeAll(keepingCapacity: true)
        }

        mutating func record(done: Int, total: Int, at now: Date = Date()) {
            guard total > 0, done >= 0 else { return }
            if self.total != total || done < (samples.last?.done ?? 0) {
                self.total = total
                originDone = done
                originAt = now
                samples = [(now, done)]
                return
            }
            if let last = samples.last {
                // Rebase when a fast cache/resume burst (> 200 sh/s) transitions to real shader compilation (< 100 sh/s).
                if let originAt, samples.count >= 2 {
                    let prev = samples[samples.count - 2]
                    let prevDt = last.at.timeIntervalSince(prev.at)
                    let curDt = now.timeIntervalSince(last.at)
                    let prevRate = prevDt > 0.05 ? Double(last.done - prev.done) / prevDt : 0
                    let curRate = curDt > 0.2 ? Double(done - last.done) / curDt : 0
                    let totalElapsed = last.at.timeIntervalSince(originAt)
                    let overallRate = totalElapsed > 0.05 ? Double(last.done - originDone) / totalElapsed : 0
                    if (prevRate > 200 || overallRate > 200), curRate > 0, curRate < 100 {
                        originDone = last.done
                        self.originAt = last.at
                        samples = [last, (now, done)]
                        return
                    }
                }
                if now.timeIntervalSince(last.at) >= 1.0 || done > last.done {
                    samples.append((now, done))
                }
            } else {
                originDone = done
                originAt = now
                samples.append((now, done))
            }
            let cutoff = now.addingTimeInterval(-60)
            while samples.count > 2, samples[1].at < cutoff {
                samples.removeFirst()
            }
        }

        func estimate(done: Int, total: Int, now: Date = Date()) -> (remaining: TimeInterval, ratePerSec: Double)? {
            guard total > done, done >= 0 else { return nil }
            let anchor: (at: Date, done: Int)? = samples.first(where: {
                now.timeIntervalSince($0.at) >= 5.0 && (done - $0.done) >= 5
            }) ?? originAt.flatMap { t0 in
                (now.timeIntervalSince(t0) >= 5.0 && (done - originDone) >= 5) ? (t0, originDone) : nil
            }
            guard let anchor else { return nil }
            let dt = now.timeIntervalSince(anchor.at)
            let dd = done - anchor.done
            guard dt >= 5.0, dd >= 5 else { return nil }
            let rate = Double(dd) / dt
            guard rate > 0 else { return nil }
            return (Double(total - done) / rate, rate)
        }
    }

    /// When the run started and when each stage was first seen (1...5): the build screen's clock and its time left.
    private(set) var startedAt: Date?
    /// When the last build ended (nil while one runs): what its screen's elapsed time stops at.
    private(set) var endedAt: Date?
    private(set) var stageStarts: [Int: Date] = [:]
    private(set) var shaderPace = ShaderPace()
    /// The last stage text the chain reported, kept after the run ends (a paused build's `(1234/5009 shaders)`).
    private(set) var lastProgressText = ""

    private var stopping = false
    /// `applyProgress` looked at the seed list of the game this build reads (once a build)
    private var seedListAsked = false
    /// `quitPlay` cancelled the launch under way: `play` and `bootNow` look at it after each wait, the chain hears `ibuilder_request_stop`.
    private var playCancelled = false
    /// `gameapp_run_chain` was started for the launch under way: only the chain can end it from then on.
    private var playChainStarted = false
    /// The program of a multi-program collection the last play booted (0: the launcher, or a game with one program).
    private(set) var lastRunProgram = 0
    /// Set by `stop`: ends the NAS shader-pack fetch that runs before the chain exists (the chain itself hears `ibuilder_request_stop`).
    private var preChainStop: CancelFlag?
    private var configPath: String = ""
    private let session = BuildSession()
    private var beatTask: Task<Void, Never>?

    var configURL: URL { Engine.documents.appendingPathComponent("gameapp.config") }

    // MARK: - The config the chain reads

    /// The identity `scripts/bundle-data.sh` wrote into the bundle: the same keys the reference app
    /// stamped (`app_build`, `framework_id`, `shader_chain`).
    private var buildInfo: [String: String] {
        guard let url = Bundle.main.url(forResource: "HyperBuild", withExtension: "plist"),
              let dict = NSDictionary(contentsOf: url) as? [String: String]
        else { return [:] }
        return dict
    }

    /// What the chain's stage 1 reads a container as: `dump=` for an unpacked dump folder
    /// (`base/`/`updates/`/`dlc/` or KaiDump), `nup=` for a Switch 2 package, `nsp=` (+ `keys=`)
    /// for a `.nsp` / `.xci` / `.nsz` — the container is detected by the chain, the extension only
    /// picks the key (`crates/ibuilder-cli/src/adapters.rs`, `RustDump` / `RustNup` / `RustNsp`).
    nonisolated static func configKey(for container: URL) -> String? {
        if DumpFolderLogic.isDumpFolder(container) { return "dump" }
        switch container.pathExtension.lowercased() {
        case "nup": return "nup"
        case "nsp", "xci", "nsz", "xcz": return "nsp"
        default: return nil
        }
    }

    /// Builds an `UpdateSelectionLogic.Candidate` for a local file, reading its CNMT patch version when requested and keys are present.
    nonisolated static func updateCandidate(for url: URL, metaVersion: UInt32? = nil, readMeta: Bool = true) -> UpdateSelectionLogic.Candidate {
        let vals = try? url.resourceValues(forKeys: [.fileSizeKey, .contentModificationDateKey])
        let size = vals?.fileSize.map(Int64.init) ?? 0
        let mod = vals?.contentModificationDate
        let ver: UInt32? = metaVersion ?? {
            guard readMeta, Engine.keysPresent,
                  let metas = Engine.readContentMetas(path: url.path),
                  let primary = PackageMetaLogic.primary(metas),
                  primary.kind == .patch else { return nil }
            return primary.version
        }()
        return UpdateSelectionLogic.Candidate(path: url.path, name: url.lastPathComponent, metaVersion: ver, size: size, modifiedAt: mod)
    }

    /// The update of `titleID` inside the game's own file, as a candidate that names that file; nil when it holds none.
    nonisolated static func embeddedUpdate(of titleID: String?, in container: URL?, metas: [PackageMeta]?) -> UpdateSelectionLogic.Candidate? {
        guard let titleID = titleID?.uppercased(), let container, let metas,
              let version = metas.filter({ $0.kind == .patch && $0.applicationHex.uppercased() == titleID }).map(\.version).max() else { return nil }
        return updateCandidate(for: container, metaVersion: version, readMeta: false)
    }

    /// Selects the newest update for `titleId` across `passed` (e.g. an external bookmark or caller-chosen file)
    /// and local update containers in `games/`, `imports/`, and `Documents/`.
    nonisolated static func resolveNewestUpdate(
        for titleId: String?,
        container: URL?,
        passed: URL?,
        in dirs: [URL] = [Engine.gamesDir, Engine.importsDir, Engine.documents]
    ) -> UpdateSelectionLogic.Candidate? {
        let fm = FileManager.default
        let containerStd = container?.standardizedFileURL.path
        var seen = Set<String>()
        var candidates: [UpdateSelectionLogic.Candidate] = []

        if let passed, fm.fileExists(atPath: passed.path) {
            let std = passed.standardizedFileURL.path
            if seen.insert(std).inserted {
                candidates.append(updateCandidate(for: passed))
            }
        }
        if let base = titleId?.uppercased(), !base.isEmpty {
            let keysReady = Engine.keysPresent
            for dir in dirs {
                guard let entries = try? fm.contentsOfDirectory(
                    at: dir,
                    includingPropertiesForKeys: [.isDirectoryKey, .fileSizeKey, .contentModificationDateKey],
                    options: [.skipsHiddenFiles]
                ) else { continue }
                for u in entries {
                    let isDir = (try? u.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) ?? false
                    guard !isDir else { continue }
                    guard ["nsp", "xci", "nsz", "xcz"].contains(u.pathExtension.lowercased()) else { continue }
                    let std = u.standardizedFileURL.path
                    if std == containerStd || !seen.insert(std).inserted { continue }
                    var metaVersion: UInt32?
                    if keysReady,
                       let metas = Engine.readContentMetas(path: u.path),
                       let primary = PackageMetaLogic.primary(metas) {
                        switch primary.kind {
                        case .patch:
                            guard primary.applicationHex == base else { continue }
                            metaVersion = primary.version
                        case .application, .addOn:
                            continue
                        case .other:
                            guard let tid = FolderScan.titleId(in: u.lastPathComponent),
                                  case .update(let of) = ContentKind.of(titleId: tid),
                                  of == base else { continue }
                        }
                    } else {
                        guard let tid = FolderScan.titleId(in: u.lastPathComponent),
                              case .update(let of) = ContentKind.of(titleId: tid),
                              of == base else { continue }
                    }
                    candidates.append(updateCandidate(for: u, metaVersion: metaVersion, readMeta: false))
                }
            }
        }
        return UpdateSelectionLogic.selectNewest(candidates)
    }

    /// What a build reads from the disk before it starts: the game's id (its name, else the container's metas), the newest update and the
    /// container's metas (`writeConfig`).  Blocking (every CNMT of games/, imports/, Documents/): off the main thread (`startInner`).
    nonisolated static func resolveBuildInputs(gameID: String?, container: URL?, update: URL?, titleId: String?)
        -> (effectiveID: String?, selectedUpdate: UpdateSelectionLogic.Candidate?, containerMetas: [PackageMeta]?) {
        // the keys the container's mounts and metas decrypt with (a no-op once loaded this launch)
        Engine.loadDirectKeys(reason: "chaîne")
        let key = container.flatMap(configKey(for:))
        let isNsp = key == "nsp"
        let isDump = key == "dump"
        let named = (gameID ?? titleId ?? container.flatMap { FolderScan.titleId(in: $0.lastPathComponent) })?.uppercased()
        let dumpTid = isDump ? container.flatMap { Engine.inspectDump(path: $0.path)?.titleId } : nil
        let metas = (isNsp || (!isDump && named == nil)) ? container.flatMap { Engine.readContentMetas(path: $0.path) } : nil
        // Always pick the newest update for this title across `passed` and local `games/`/`imports/`/`Documents/`,
        // so a newer update (even a smaller `.nsz`) wins over an older one regardless of caller ordering.
        let effectiveID = dumpTid ?? named ?? metas.flatMap(PackageMetaLogic.primary)?.applicationHex
        let selected = isNsp ? Self.resolveNewestUpdate(for: effectiveID, container: container, passed: update) : nil
        // the update the game's own file holds, when it is newer than the separate one: `nsp_update=` names the file itself then, as stage 1 does when it is given no update
        return (effectiveID, UpdateSelectionLogic.withEmbedded(separate: selected, container: Self.embeddedUpdate(of: effectiveID, in: container, metas: metas)), metas)
    }

    /// Mirrors `GameAppMain.ConfigText` of the reference app: same keys, same order, same paths.
    /// `container` is what lets the chain read the game itself, with no extractor: a `.nup` as `nup=`,
    /// a `.nsp`/`.xci`/`.nsz` as `nsp=` with `keys=` (Documents/prod.keys) and, when given, the update
    /// to superpose as `nsp_update=`.  With `IBUILDER_ROMFS_SOURCE=1` (set by `startInner`) a
    /// `.nsp`/`.xci` under Documents (games/ is) gets a DirectArchive descriptor instead of a multi-GB
    /// RomFS.img; one outside it (opened in place) is extracted in full, the log says why.
    func writeConfig(game: GameEntry?, container: URL?, update: URL? = nil, titleId: String? = nil, extraDLCs: [URL] = [],
                     containerMetas: [PackageMeta]? = nil, nupProgram: Int? = nil, nupVersion: UInt32? = nil) -> URL? {
        let docs = Engine.documents
        let extract = docs.appendingPathComponent("extract")
        try? FileManager.default.createDirectory(at: extract, withIntermediateDirectories: true)

        let host = HostStore.resolveHostPath()
        let packedText = HostSurfaceProbe.rows(forHostAt: host)?.contains { $0.symbol == "dm_lib_pack_version" && $0.exported } ?? false
        var lines: [String] = [
            "extract_out=\(extract.path)",
            "exe_dir=\(extract.appendingPathComponent("ExeFS").path)",
            "modules=main subsdk0 sdk",
            "patched_dir=\(extract.appendingPathComponent("rewrite").path)",
            // the engine host the game is grafted onto: the bundled one, or the OTA one Réglages › Avancé › Moteur made active
            // (the core re-checks it against this app and falls back to the bundled one by itself: docs/HOST-OTA.md)
            "host_dylib=\(host)",
            // the text of the shader library is stored compressed for an engine that reads it, and written plain again for an older one
            "shader_lib_pack=\(packedText ? 1 : 0)",
            // an exported IPA boots the game from its bundle (every installer signs Frameworks/)
            "framework_out=\(ExportedGame.isPlayer ? ExportedGame.frameworkURL.path : docs.appendingPathComponent("DmGameProbe.framework/DmGameProbe").path)",
            "profile=\(docs.appendingPathComponent("profile.tsv").path)",
            "romfs=\(extract.appendingPathComponent("RomFS.img").path)",
            "shader_manifest=\(docs.appendingPathComponent("shader_manifest").path)",
            // Verrou #29: the pack the chain builds and reads lives under the profile the game's flags
            // select, so toggling bindless never reuses a Metal binary built for the other emission.
            "shader_packs=\(docs.appendingPathComponent("shaders").appendingPathComponent(Engine.cacheDir(word: game?.flags ?? 0)).path)",
            "boot_seconds=0",
            "keep_exefs=0",
        ]
        let info = buildInfo
        lines.append("app_build=\(info["app_build"] ?? "dev")")
        lines.append("title_langs=\(Engine.titleLanguages)")
        // the app's framework id with the active host folded in: a game built with another host is rebuilt (assembled and signed again, shaders kept)
        lines.append("framework_id=\(HostStore.frameworkId(base: info["framework_id"] ?? "dev"))")
        lines.append("shader_chain=\(info["shader_chain"] ?? "")")
        // Réglages › Profils en ligne: may the profile stage ask seedds/nxnative for a game no bundled table knows
        // (docs/UPSTREAM-PROFILES.md)?  Off: no request; a profile already in Documents/profiles-cache still serves.
        lines.append("profile_upstream=\(UpstreamProfiles.enabled ? 1 : 0)")
        // Réglages › Lecteurs de formats: whose packs the split may use for the files no reader of the app knows (docs/OTA-READERS.md).  No row without one.
        if let readers = FormatReaders.configLine() { lines.append(readers) }
        lines.append("game=\(container?.lastPathComponent ?? "")")
        // the DLC attached on the game's page (Library/DLCSheet.swift), by the game's id: its title when it has been built, else the item's or the one in the file's name
        let dlcID = game?.id ?? titleId ?? container.flatMap { FolderScan.titleId(in: $0.lastPathComponent) }
        let dlc = DLCStore.configValue(for: dlcID, extra: extraDLCs)
        let dlcURLs = dlc.isEmpty ? [] : dlc.split(separator: "|").map { URL(fileURLWithPath: String($0)) }
        lines.append("content=\(UpdateSelectionLogic.contentSignature(update: update, dlcs: dlcURLs))")
        if let container, let key = Self.configKey(for: container) {
            lines.append("\(key)=\(container.path)")
            if key == "nsp" {
                lines.append("keys=\(Engine.keysURL.path)")
                if let update { lines.append("nsp_update=\(update.path)") }
                // a collection of several games in one file: the game this build is for (a rebuild keeps its game), its own update merged (PackageMetaLogic.buildTitle)
                if let t = PackageMetaLogic.buildTitle(metas: containerMetas ?? Engine.readContentMetas(path: container.path) ?? [], titleId: titleId) {
                    lines.append("nsp_title=\(t)")
                }
                // each file is paired with the game by title id by stage 1 (docs/DLC.md); `|` separates them
                if !dlc.isEmpty { lines.append("nsp_dlc=\(dlc)") }
            } else if key == "nup" {
                // R9-H9: optional program index and update/base version selection for .nup containers
                if let p = nupProgram ?? Engine.NupSelectionStore.program(for: dlcID) {
                    lines.append("nup_program=\(p)")
                }
                if let v = nupVersion ?? Engine.NupSelectionStore.version(for: dlcID) {
                    lines.append("nup_version=\(v)")
                }
                // R9-M25: separate .nsp/.xci DLC containers attached to a .nup game
                if !dlc.isEmpty {
                    lines.append("keys=\(Engine.keysURL.path)")
                    lines.append("nsp_dlc=\(dlc)")
                }
            } else if key == "dump", !dlc.isEmpty {
                // the .nsp/.xci DLC attached to an unpacked dump's game, as for a .nup (they need prod.keys; without it stage 1 says so and builds the game alone)
                lines.append("keys=\(Engine.keysURL.path)")
                lines.append("nsp_dlc=\(dlc)")
            }
            // « Tolérer les dumps endommagés »: a container's hashes, and the files of a .nup or a dump that are not what their names promise
            if ["nsp", "nup", "dump"].contains(key), UserDefaults.standard.bool(forKey: "ibuilder.allowDamaged") {
                lines.append("allow_damaged=1")
            }
            // the player's own DLC images: put back in `aoc/` after stage 1 pruned it
            if ["nsp", "nup", "dump"].contains(key), let dlcID, !DLCStore.userImages(dlcID).isEmpty {
                lines.append("aoc_dir=\(DLCStore.userImagesDir(dlcID).path)")
            }
        }
        let text = lines.joined(separator: "\n") + "\n"
        do {
            try text.write(to: configURL, atomically: true, encoding: .utf8)
        } catch {
            // the file of the build before is still there: a chain that read it would work on another game
            RunJournal.app("gameapp.config n'a pas pu être écrit : \(error.localizedDescription)")
            return nil
        }
        return configURL
    }

    /// `gameapp.config` before this run wrote its own.
    private var configBefore: Data?
    /// `profile.tsv` then: a run that ends without having written its own left the build before it paused.
    private var profileBefore: Data?

    /// The run ended before the chain read anything, or before it wrote its own `profile.tsv`: the files in Documents are still those of the build before it, a paused one maybe, and the config names that one again.
    /// Left with this run's file, that pause went to this file's card, and deleting it took the other build's work.
    private func putConfigBack() {
        if let configBefore { try? configBefore.write(to: configURL, options: .atomic) } else { try? FileManager.default.removeItem(at: configURL) }
    }

    /// A small file the chain needs could not be written: in practice, a full disk.
    static var cannotWriteText: String {
        String(localized: "Impossible d'écrire sur l'appareil, sans doute plus de place : libère de l'espace, puis réessaie.")
    }

    // MARK: - Running

    /// Case-insensitive comparison for container filenames (`JEU.NSP` vs `jeu.nsp`).
    nonisolated static func sameContainer(_ a: String?, _ b: String?) -> Bool {
        guard let a, let b else { return false }
        return a.caseInsensitiveCompare(b) == .orderedSame
    }

    /// Why a build may not start for now although none runs (both end by themselves), or nil.  `start` refuses then: ask before it when the person must be told.
    static var startBlocker: String? {
        if PartialBuild.isDiscarding { return String(localized: "Écartement d'un build partiel en cours : réessaie dans un instant.") }
        if IPAExport.isExporting { return String(localized: "Un export IPA est en cours : attends sa fin avant de lancer un build.") }
        if PipelinePrebuild.shared.running { return String(localized: "Préparation des pipelines en cours : attends sa fin ou arrête-la avant de lancer un build.") }
        return nil
    }

    /// `external` is a game opened in place: its bookmark is resolved and its security scope is held
    /// for the whole run (the chain reads the container; nothing is copied).
    /// Returns `false` if the build cannot start (already running, export/discard in flight, or external file unresolvable).
    @discardableResult
    func start(game: GameEntry?, container: URL?, update: URL? = nil, external: ExternalGame? = nil, titleId: String? = nil, externalUpdate: ExternalGame? = nil, externalDLCs: [ExternalGame] = [], nupProgram: Int? = nil, nupVersion: UInt32? = nil) -> Bool {
        guard !running else { return false }
        if let why = Self.startBlocker {
            RunJournal.app("build refusé : \(why)")
            return false
        }
        func releaseScopes() {
            for scope in heldScopes { scope.stopAccessingSecurityScopedResource() }
            heldScopes.removeAll()
        }
        func resolve(_ ext: ExternalGame) -> URL? {
            var stale = false
            if let url = try? URL(resolvingBookmarkData: ext.bookmark, options: [], relativeTo: nil, bookmarkDataIsStale: &stale) {
                if url.startAccessingSecurityScopedResource() { heldScopes.append(url) }
                if stale { PickerLog.shared.add("bookmark périmé, résolu quand même : \(ext.name)") }
                return url
            } else {
                PickerLog.shared.add("bookmark irrésolvable : \(ext.name)")
                return nil
            }
        }
        let runURL: URL?
        if let external {
            guard let resolved = resolve(external) else {
                releaseScopes()
                RunJournal.app("build refusé : le fichier externe « \(external.name) » est introuvable")
                return false
            }
            runURL = resolved
        } else {
            runURL = container
        }
        guard runURL != nil else {
            releaseScopes()
            return false
        }
        lastStartParams = (game, container, update, external, titleId, externalUpdate, externalDLCs, nupProgram, nupVersion)
        let resolvedUpdate = update ?? externalUpdate.flatMap(resolve)
        let opened = externalDLCs.compactMap { ext in resolve(ext).map { (name: ext.containerName, url: $0) } }
        externalDLCNames = opened.map(\.name)
        let resolvedDLCs = opened.map(\.url)
        startInner(game: game, container: runURL, update: resolvedUpdate, titleId: titleId ?? external?.titleId, extraDLCs: resolvedDLCs, nupProgram: nupProgram, nupVersion: nupVersion)
        return true
    }

    init() {
        GamesFolder.shared.sessionInputs = { [weak self] in self?.inputNames }
    }

    /// The names of the files the run under way, or the paused build, reads (`GamesFolder` removes no such source); nil when there is none.
    private var inputNames: Set<String>? {
        guard running || pausedContainer != nil else { return nil }
        return Set([currentContainer, lastStartParams?.container?.lastPathComponent, lastStartParams?.update?.lastPathComponent].compactMap { $0?.lowercased() })
    }

    private var heldScopes: [URL] = []
    /// The DLCs opened in place that the last build could reach, by the name their card knows them by (`dlc.used`).
    private var externalDLCNames: [String] = []
    private var lastStartParams: (game: GameEntry?, container: URL?, update: URL?, external: ExternalGame?, titleId: String?, externalUpdate: ExternalGame?, externalDLCs: [ExternalGame], nupProgram: Int?, nupVersion: UInt32?)?
    /// The flag word of the run being played, kept between `play()` and `bootNow()`.
    private var playWord: UInt32 = 0
    /// The game being played (used to regenerate `gameapp.config` in exported standalone players).
    private var playGame: GameEntry?
    /// Environment keys set by `setAccelerators` during the previous run, so turning a flag off
    /// genuinely clears them instead of leaving stale `DM_*` switches in the process environment.
    private var activeAcceleratorKeys: Set<String> = []
    private nonisolated let logLock = NSLock()
    private nonisolated(unsafe) var pendingLines: [String] = []
    private nonisolated(unsafe) var flushScheduled = false
    /// `progress`: the newest report of the current stage waiting to be published (under `logLock`), at most ~4 times a second: every change re-renders
    /// the views that observe the runner.  A new stage is published at once.
    private nonisolated(unsafe) var pendingProgress: (k: Int, n: Int, text: String, fraction: Double)?
    private nonisolated(unsafe) var progressScheduled = false
    private nonisolated(unsafe) var progressStage = -1
    /// The stop asked for this run (1 pause, 2 cancel; under `logLock`).  `ibuilder_run_chain` withdraws a request made before it started
    /// (`stop::clear`), so one asked during the shader quiesce or the NAS download would be lost: the chain's callbacks ask it again.
    private nonisolated(unsafe) var stopWanted: Int32 = 0

    private func resetStopWanted() {
        logLock.lock()
        stopWanted = 0
        logLock.unlock()
        Self.systemStopLock.lock()
        Self.systemStop = 0
        Self.systemStopLock.unlock()
        // the byte a finished run (or an iOS pause between runs) left must not read as « a stop is already asked » before this run's chain clears it
        _ = ibuilder_request_stop(Int32(IBUILDER_STOP_NONE))
    }

    /// A pause iOS imposes (background time ran out), asked outside `stop(cancel:)`: kept like `stopWanted` so the chain's `stop::clear` at its start
    /// does not drop one asked during the shader quiesce or the NAS download (C-2.7).
    private nonisolated static let systemStopLock = NSLock()
    private nonisolated(unsafe) static var systemStop: Int32 = 0

    nonisolated static func requestSystemPause() {
        systemStopLock.lock()
        systemStop = max(systemStop, Int32(IBUILDER_STOP_PAUSE))
        systemStopLock.unlock()
        _ = ibuilder_request_stop(Int32(IBUILDER_STOP_PAUSE))
    }

    nonisolated private static func systemStopNow() -> Int32 {
        systemStopLock.lock()
        defer { systemStopLock.unlock() }
        return systemStop
    }

    /// From the chain's callbacks (any thread): a stop asked before the chain started is asked again, now that the chain runs.  Idempotent.
    nonisolated fileprivate func reapplyStop() {
        logLock.lock()
        let want = max(stopWanted, Self.systemStopNow())
        logLock.unlock()
        if want > 0 { _ = ibuilder_request_stop(want) }
    }

    /// The stop asked for this run so far (0 none, 1 pause, 2 cancel).
    nonisolated fileprivate func stopWantedNow() -> Int32 {
        logLock.lock()
        defer { logLock.unlock() }
        return max(stopWanted, Self.systemStopNow())
    }

    private func cleanupBuildResources(success: Bool) {
        flushPendingLinesNow()
        beatTask?.cancel()
        beatTask = nil
        RunJournal.finish()
        session.release()
        endedAutoResumes = BackgroundBuild.shared.end(success: success)
        for scope in heldScopes { scope.stopAccessingSecurityScopedResource() }
        heldScopes.removeAll()
    }

    private func clearPendingLines() {
        logLock.lock()
        pendingLines.removeAll()
        pendingProgress = nil
        progressStage = -1
        logLock.unlock()
    }

    private func startInner(game: GameEntry?, container: URL?, update: URL?, titleId: String? = nil, extraDLCs: [URL] = [], nupProgram: Int? = nil, nupVersion: UInt32? = nil) {
        // An exported player (`ExportedGame.isPlayer`) plays its one game and builds nothing: the only way into the chain is `play()`.
        guard !running, !ExportedGame.isPlayer else {
            if ExportedGame.isPlayer { RunJournal.app("lecteur exporté : une construction est refusée") }
            return
        }
        running = true
        stopping = false
        stopRequest = 0
        resetStopWanted()
        lastRunWasReassembly = false
        lastRunWasPlay = false
        lastRunGameID = (game?.id ?? titleId ?? container.flatMap { FolderScan.titleId(in: $0.lastPathComponent) })?.uppercased()
        lastRunContainer = container?.lastPathComponent
        currentContainer = container?.lastPathComponent
        pausedContainer = nil
        startedAt = Date()
        endedAt = nil
        stageStarts = [:]
        seedListAsked = false
        shaderPace.reset()
        lastProgressText = ""
        clearPendingLines()
        lines = []
        provisionalWithUpstreamOff = false
        stageText = String(localized: "démarrage…")
        stageFraction = 0
        stageIndex = 0
        stageCount = 0
        lastResult = ""
        lastRC = nil
        slotNotKeptNotice = nil
        // `setenv` / `unsetenv` while another thread calls `getenv` is undefined behaviour, and the shader preparation's workers (Metal compiles, the core) read the environment:
        // they are stopped for real (cancelled and joined, not merely asked to pause) before the switches below are written.
        Task { @MainActor in
            // the update and the container's metas are read off the main thread first (every CNMT on the disk): the interface stays live.
            // Before the quiesce, so nothing awaits between it and the switches; a stop asked meanwhile is seen by `startAfterQuiesce`
            let inputs = await Task.detached(priority: .userInitiated) {
                Self.resolveBuildInputs(gameID: game?.id, container: container, update: update, titleId: titleId)
            }.value
            guard await ShaderPrep.shared.quiesceForEnvironmentChange() else {
                // the preparation's workers still run: the environment is not written (undefined behaviour), the build does not start
                self.stageText = String(localized: "la préparation des shaders ne s'arrête pas : réessaie dans un instant")
                self.lastResult = String(localized: "la préparation des shaders n'a pas pu être arrêtée à temps")
                self.lastRC = 1
                self.finishCount += 1
                RunJournal.app("construction refusée : la préparation des shaders ne s'est pas arrêtée en 2 minutes")
                self.cleanupBuildResources(success: false)
                self.lines = [self.lastResult]
                self.running = false
                return
            }
            self.startAfterQuiesce(game: game, container: container, update: update, extraDLCs: extraDLCs, inputs: inputs, nupProgram: nupProgram, nupVersion: nupVersion)
        }
    }

    /// The second half of `startInner`: the engine's switches, the config, the chain.  Runs only once the shader preparation is stopped.
    private func startAfterQuiesce(game: GameEntry?, container: URL?, update: URL?, extraDLCs: [URL] = [],
                                   inputs: (effectiveID: String?, selectedUpdate: UpdateSelectionLogic.Candidate?, containerMetas: [PackageMeta]?),
                                   nupProgram: Int? = nil, nupVersion: UInt32? = nil) {
        // DirectArchive: the container's RomFS is mounted, not unpacked (the host must be the patched
        // one; an unpatched host refuses a DMROMFS2 image outright, it never serves zeros).
        let gentleBg = AppSettings.bool("build_gentle_bg", default: false)
        ibuilder_set_gentle_build(gentleBg ? 1 : 0)
        // Rust-internal build switches go through typed in-memory FFI (never POSIX setenv).
        var buildOpts = ibuilder_build_options()
        buildOpts.struct_size = UInt32(MemoryLayout<ibuilder_build_options>.size)
        buildOpts.romfs_source = 1
        buildOpts.build_gentle_live = 1   // the build screen's switch acts on the build under way, both ways
        buildOpts.adaptive_thermal = (gentleBg || AppSettings.bool("adaptive_thermal", default: false)) ? 1 : 0
        switch AppSettings.resolveFastBootShaders() {
        case "seen": buildOpts.fast_boot = UInt8(IBUILDER_FAST_BOOT_SEEN)
        case "no_effects": buildOpts.fast_boot = UInt8(IBUILDER_FAST_BOOT_NO_EFFECTS)
        default: buildOpts.fast_boot = UInt8(IBUILDER_FAST_BOOT_OFF)
        }
        // the shader split's carving fallback (crates/ibuilder-shadersplit/src/carve.rs): automatic fallback when no known shader format matches, or forced on every game when enabled
        buildOpts.shader_carve = UInt8(AppSettings.bool("shader_carve", default: false) ? IBUILDER_SHADER_CARVE_ON : IBUILDER_SHADER_CARVE_FALLBACK)
        buildOpts.msl_minify = AppSettings.bool("shader_minify", default: false) ? 1 : 0
        buildOpts.lib_dedup = 1   // every build shares the ranges of identical files (`shaderpack::lib_dedup_wanted`)
        buildOpts.single_file_cas = AppSettings.bool("shader_single_file_cas", default: true) ? 1 : 0
        buildOpts.air_emit = Int8(IBUILDER_AIR_EMIT_UNSET)
        buildOpts.shader_pull = 0   // decided by the engine's rule for each game; the app no longer has a switch that forces the pulling libraries
        buildOpts.apple_silicon_turbo = AppSettings.bool("apple_silicon_turbo", default: false) ? 1 : 0
        _ = ibuilder_set_build_options(&buildOpts)
        // the keys, the game's id and the newest update were resolved off the main thread (`resolveBuildInputs`)
        let effectiveID = inputs.effectiveID
        // a file whose name has no title id (opened in place): what its headers said names the run, for the NAS pack, the update stamp and a cancel
        if lastRunGameID == nil, let effectiveID, !effectiveID.isEmpty { lastRunGameID = effectiveID.uppercased() }
        let selectedUpdate = inputs.selectedUpdate
        let effectiveUpdateURL = selectedUpdate.map { URL(fileURLWithPath: $0.path) } ?? update
        // Host-consumed pre-launch env vars (DM_*/MTL_*): set here strictly before ibuilder_run_chain / boot,
        // after ShaderPrep has quiesced, and never mutated once a game is running.
        setAccelerators(word: game?.flags ?? 0, gameID: game?.id, consumePrecompile: false)
        configBefore = try? Data(contentsOf: configURL)
        profileBefore = try? Data(contentsOf: Engine.documents.appendingPathComponent("profile.tsv"))
        guard let config = writeConfig(game: game, container: container, update: effectiveUpdateURL, titleId: effectiveID, extraDLCs: extraDLCs,
                                       containerMetas: inputs.containerMetas, nupProgram: nupProgram, nupVersion: nupVersion) else {
            RunJournal.app("construction refusée : gameapp.config n'a pas pu être écrit")
            stageText = String(localized: "arrêté")
            lastResult = Self.cannotWriteText
            lastRC = 1
            finishCount += 1
            cleanupBuildResources(success: false)
            lines = [lastResult]
            running = false
            return
        }
        if let container {
            lines.append("entrée : \(container.lastPathComponent) → \(Self.configKey(for: container).map { "\($0)=" } ?? "type inconnu")")
        }
        configPath = config.path
        // what this build is given, noted once it has succeeded (`dlc.used`)
        let takenDLC = UpdateSelectionLogic.BuiltDLCStamp.names(inConfig: (try? String(contentsOf: config, encoding: .utf8)) ?? "") + externalDLCNames
        // A build request supersedes any pending play request: the chain checks `gameapp.boot-only` before anything else, and a marker left
        // by a play that was killed (never consumed) made every build boot the old framework in the background instead (2026-12-10: "rebuild
        // Mario" and "build Hogwarts" both booted the 12-08 Mario framework). Same removal as `ResumeBuild`'s continuation.
        if (try? FileManager.default.removeItem(at: Engine.documents.appendingPathComponent("gameapp.boot-only"))) != nil {
            RunJournal.app("construction : une demande de lancement restée en attente (gameapp.boot-only) est retirée")
        }
        // The marker + the screen assertion: the next launch can say why this run stopped, and iOS
        // is asked to keep the process alive while it builds.
        // the marker names the container's FILE (what `gameapp.config`'s `game=` says) and its content identity (base, update, DLCs)
        let contentId = ResumeBuild.contentIdentity(fromConfig: config)
        RunJournal.begin(game: container?.lastPathComponent ?? game?.name, content: contentId)
        session.hold("build")
        // iOS 26: the build goes on in the background with the system's progress UI; elsewhere this says so in the journal and changes nothing
        BackgroundBuild.shared.begin(
            title: game?.name ?? container.map { Shelf.clean($0.deletingPathExtension().lastPathComponent) } ?? String(localized: "jeu"),
            provider: { [weak self] in
                guard let self else { return .init(fraction: 0, stageIndex: 0, stageCount: 0, text: "") }
                return .init(fraction: self.stageFraction, stageIndex: self.stageIndex, stageCount: self.stageCount, text: self.stageText)
            },
            onResume: { [weak self] in
                guard let self, !self.running, self.lastRC == 131, let p = self.lastStartParams else { return }
                let name = self.currentContainer ?? p.container?.lastPathComponent ?? p.external?.containerName
                guard Shelf.missing([p.externalUpdate].compactMap { $0 } + p.externalDLCs).isEmpty else {
                    RunJournal.app("reprise automatique impossible : mise à jour ou DLC externe introuvable")
                    BackgroundBuild.shared.onAutoResumeFailed?(name, String(localized: "La mise à jour ou un DLC du jeu est introuvable"))
                    return
                }
                let started = self.start(game: p.game, container: p.container, update: p.update, external: p.external, titleId: p.titleId, externalUpdate: p.externalUpdate, externalDLCs: p.externalDLCs, nupProgram: p.nupProgram, nupVersion: p.nupVersion)
                if !started {
                    RunJournal.app("reprise automatique refusée : la ligne de la file repasse en pause")
                    BackgroundBuild.shared.onAutoResumeFailed?(name, String(localized: "en pause : reprends-le depuis l'onglet Build"))
                }
            }
        )
        beatTask?.cancel()
        beatTask = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: 20_000_000_000)
                if Task.isCancelled { break }
                await MainActor.run {
                    RunJournal.beat(self?.stageText ?? "")
                    RunJournal.rotateLogs()
                }
            }
        }

        let ctx = Unmanaged.passUnretained(self).toOpaque()
        let docsPath = Engine.documents.path
        let bundlePath = Bundle.main.bundlePath
        let mirrorTID = lastRunGameID
        let mirrorChain = buildInfo["shader_chain"] ?? ""
        let mirrorFlags = game?.flags ?? 0
        // the pack in place was made for the game before this update: stage 3 builds it again, so it must not keep out a NAS pack made from other game files
        let gameChanged = mirrorTID.map { UpdateSelectionLogic.BuiltUpdateStamp.needsRebuild(gameDir: Engine.gameDir($0), currentUpdate: selectedUpdate) } ?? false
        let nasStop = CancelFlag()
        preChainStop = nasStop
        // Pause / Annuler pressed during the quiesce above: the downloads stop at once (the chain is asked again by `reapplyStop`)
        if stopRequest > 0 { nasStop.set() }
        Task.detached(priority: gentleBg ? .background : .userInitiated) {
            let ctxAny = UnsafeMutableRawPointer(ctx)
            // the user's NAS first (opt-in, best effort, bounded): a pack this device's key and newer than the local one waits in Documents for stage 3
            if let mirrorTID, !mirrorChain.isEmpty {
                _ = await ShaderPackSync.pullBeforeBuild(titleID: mirrorTID, chain: mirrorChain, flags: mirrorFlags, gameChanged: gameChanged, stop: nasStop) { line in
                    Task { @MainActor in self.appendLine(line) }
                }
            }
            // Pause / Annuler pressed meanwhile: no mirror download either (the chain is asked again by `reapplyStop`)
            if let mirrorTID, !mirrorChain.isEmpty, !nasStop.isSet,
               !ShaderPackTransfer.hasInstalledPack(titleID: mirrorTID, flags: mirrorFlags) {
                _ = await ShaderPackTransfer.tryDownloadFromMirror(titleID: mirrorTID, chain: mirrorChain) { line in
                    Task { @MainActor in self.appendLine(line) }
                }
            }
            // the game's seed list, which the app does not carry: stage 3 orders the shaders by it (« Essentiels » picks them with it).  Waited for a little, never required
            if let mirrorTID, !nasStop.isSet {
                await SeedLists.shared.beforeBuild(mirrorTID, stopped: { nasStop.isSet }) { self.appendLine($0) }
            }
            // Pause / Annuler pressed before the chain starts: stop here.  The chain would first invalidate the game in Documents (its stamp,
            // extract, flat) and only then see the stop, so a rebuild cancelled at once used to cost the game that was playable.
            let early = self.stopWantedNow()
            if early > 0 {
                await MainActor.run {
                    RunJournal.app("build stopped before the chain started (\(early == 2 ? "cancel" : "pause"))")
                    let rc: Int32 = early == 2 ? 130 : 131
                    self.lastRC = rc
                    self.pausedContainer = rc == 131 ? self.currentContainer : nil
                    if rc != 131 { self.lastStartParams = nil }
                    // « Annuler » on a resume: the paused build's files are still there, and go as after the chain's own cancel (else it stayed paused, the
                    // other games refused); so do the note and the continuation of a killed build it was resuming, even one that left no file paused
                    if rc == 130, let gid = self.lastRunGameID, BuildSlots.pausedOwner() == gid {
                        PartialBuild.discardAfterCancel(titleId: gid)
                    }
                    if rc == 130 { ResumeBuild.shared.cancelledBeforeStart(self.currentContainer) }
                    self.putConfigBack()
                    self.finishCount += 1
                    self.lastResult = String(localized: "code \(rc)")
                    self.stageText = String(localized: "arrêté")
                    self.running = false
                    self.cleanupBuildResources(success: false)
                }
                return
            }
            // the game now in Documents is about to be rewritten by this build: its slot is refreshed first (a no-op when Documents holds no finished build)
            guard BuildSlots.captureBeforeBuild(of: mirrorTID) else {
                await MainActor.run {
                    RunJournal.app("construction refusée : le jeu jouable dans Documents n'a pas pu être gardé, ce build l'aurait effacé")
                    self.putConfigBack()
                    self.lastRC = 1
                    self.finishCount += 1
                    self.stageText = String(localized: "arrêté")
                    self.lastResult = String(localized: "Impossible de garder le jeu actuel avant d'en changer (place ou droits) : rien n'a été modifié.")
                    self.cleanupBuildResources(success: false)
                    self.lines = [self.lastResult]
                    self.running = false
                }
                return
            }

            var err: Int32 = 0
            let handle: OpaquePointer? = docsPath.withCString { docsCStr in
                bundlePath.withCString { bundleCStr in
                    var opts = ibuilder_options()
                    opts.struct_size = UInt32(MemoryLayout<ibuilder_options>.size)
                    opts.documents_dir = docsCStr
                    opts.bundle_dir = bundleCStr
                    opts.log = chainLog
                    opts.log_user = ctxAny
                    opts.progress = chainProgress
                    opts.progress_user = ctxAny
                    // The C shim: zsign + OpenSSL (the user's .p12, else ad hoc), SPIRV-Cross and glslang.
                    opts.sign = gameapp_sign
                    opts.sign_adhoc = gameapp_sign_adhoc
                    opts.spirv_cross = gameapp_spirv_cross
                    opts.glslang = gameapp_glslang
                    // The translator is the NativeAOT bridge, registered both ways: in the options and in the
                    // shim's own registry (its gameapp_run_chain path reads that one).
                    opts.xlate = ShaderBridge.shared.toolPointer
                    if let xlate = ShaderBridge.shared.toolPointer { gameapp_set_xlate(xlate) }
                    ibuilder_set_xlate_mem(ShaderBridge.shared.memToolPointer)
                    ibuilder_set_spirv_cross_mem(gameapp_spirv_cross_mem)
                    opts.flags = 0
                    if gameapp_gpu_bc_textures() == 0 { opts.flags |= UInt32(IBUILDER_FLAG_GPU_NO_BC) }
                    // Upstream game profiles: the core asks through URLSession only when the switch is on.
                    if UpstreamProfiles.enabled { opts.fetch = upstreamFetch }
                    return ibuilder_create(&opts, &err)
                }
            }

            guard let handle else {
                var m = [CChar](repeating: 0, count: 512)
                _ = ibuilder_last_error(&m, 512)
                let msg = "ibuilder_create a échoué (\(err)) : \(String(cString: m))"
                let shown = String(localized: "ibuilder_create a échoué (\(err)) : \(String(cString: m))")
                await MainActor.run {
                    RunJournal.app("construction refusée : \(msg)")
                    self.putConfigBack()
                    self.lines.append(msg)
                    self.lastResult = shown
                    self.lastRC = err != 0 ? err : 1
                    self.finishCount += 1
                    self.running = false
                    self.cleanupBuildResources(success: false)
                }
                return
            }

            // Refresh Rust's certificate-presence flag so dlopen failure diagnostics distinguish no .p12 vs wrong .p12.
            _ = gameapp_identity_status(nil)
            // stage 3 compacts and appends the CAS translation cache: no NAS delta export or import meanwhile (G-2.8)
            await ShaderDeltaSyncLogic.CasAccess.shared.acquire()
            let rc = config.path.withCString { ibuilder_run_chain(handle, $0) }
            await ShaderDeltaSyncLogic.CasAccess.shared.release()
            await MainActor.run { RunJournal.app("ibuilder_run_chain -> \(rc)") }
            var status = [CChar](repeating: 0, count: 1024)
            _ = ibuilder_chain_status(handle, &status, 1024)
            ibuilder_destroy(handle)
            // A build that finished is kept as its game's slot BEFORE the run is declared over, so that the next build of the queue cannot start while the files are being cloned.
            let slotKept = rc == 0 ? BuildSlots.captureAfterBuild() : true
            let builtTid = rc == 0 ? BuildSlots.owner()?.uppercased() : nil

            let statusText = String(cString: status)
            await MainActor.run {
                let resolvedGid = (builtTid?.isEmpty == false ? builtTid : self.lastRunGameID)?.uppercased()
                var postBuildName = ""
                var postBuildSchedule: (@MainActor () -> Void)?
                if rc == 0, let gid = resolvedGid, !gid.isEmpty {
                    self.lastRunGameID = gid
                    UpdateSelectionLogic.BuiltUpdateStamp.record(gameDir: Engine.gameDir(gid), update: selectedUpdate)
                    UpdateSelectionLogic.BuiltDLCStamp.record(gameDir: Engine.gameDir(gid), names: takenDLC)
                    ShaderPrep.shared.invalidatePlans()
                    // the pack this build made or topped up goes to the user's NAS (opt-in; in the background, only when newer than the NAS's)
                    if !mirrorChain.isEmpty { ShaderPackSync.pushAfterBuild(titleID: gid, chain: mirrorChain, flags: mirrorFlags) }
                    let coldName = game?.name ?? self.currentContainer.map { Shelf.clean(URL(fileURLWithPath: $0).deletingPathExtension().lastPathComponent) } ?? gid
                    postBuildName = coldName
                    postBuildSchedule = {
                        Task { @MainActor in
                            let plan = await ShaderPrep.shared.planNow(gid)
                            if AppSettings.bool("auto_shader_prep", default: true), plan.total > 0 && !ShaderPrep.shared.isComplete(plan) {
                                let scope = ShaderPrep.shared.defaultScope(plan)
                                ShaderPrep.shared.enqueue(gid, name: coldName, scope: scope)
                            }
                            // after the run started now, never instead of it: what it leaves is for the charger
                            ShaderPrep.shared.scheduleColdChargerIfEnabled(gameID: gid, name: coldName)
                        }
                    }
                } else if rc == 0 {
                    ShaderPrep.shared.invalidatePlans()
                }
                self.lastRC = rc
                self.pausedContainer = (rc == 131 || rc == 75) ? self.currentContainer : nil
                if rc != 131 && rc != 75 { self.lastStartParams = nil }
                // ended while it read its file (damaged, no keys, paused there): the build paused in Documents is still another game's
                if rc != 0, rc != 75, let owner = BuildSlots.pausedOwner(), owner != self.lastRunGameID,
                   (try? Data(contentsOf: Engine.documents.appendingPathComponent("profile.tsv"))) == self.profileBefore { self.putConfigBack() }
                // a cancelled build leaves nothing that looks paused (C-2.5)
                if rc == 130 { PartialBuild.discardAfterCancel(titleId: self.lastRunGameID) }
                self.finishCount += 1
                self.lastResult = rc == 75
                    ? String(localized: "étape 2 terminée : prêt pour la suite (shaders)")
                    : (statusText.isEmpty ? String(localized: "code \(rc)") : String(localized: "code \(rc) · \(statusText.replacingOccurrences(of: "\n", with: " "))"))
                self.stageText = rc == 0 ? String(localized: "terminé") : rc == 75 ? String(localized: "prêt à continuer") : String(localized: "arrêté")
                if !slotKept { self.noteSlotNotKept() }
                self.running = false
                self.cleanupBuildResources(success: rc == 0)
                // Run optional post-build pipeline prebuild ONLY after the build is completely closed
                // and the game is marked ready (an iOS kill mid-prebuild never fails the build).
                if rc == 0, let gid = resolvedGid, !gid.isEmpty, let scheduleShaderPrep = postBuildSchedule {
                    PipelinePrebuild.shared.startAfterBuild(
                        titleID: gid,
                        name: postBuildName,
                        configURL: config,
                        buildRC: rc,
                        onFinished: scheduleShaderPrep
                    )
                }
            }
        }
    }

    /// Plays the framework this app built (`Documents/DmGameProbe.framework`).  The boot runs inside
    /// `gameapp_run_chain` (the shim's own options: in-process boot, zsign, SPIRV-Cross, the bridge);
    /// the game view must already have handed its CAMetalLayer over.
    ///
    /// `game` is what the flag word belongs to: the accelerators are set here too, because a fresh
    /// launch goes straight to a boot with no build before it, and a flag that only reached the
    /// engine during a build would do nothing on that path.
    func play(game: GameEntry? = nil) {
        if PipelinePrebuildLogic.blocksPlayWhileRunning(prebuildRunning: PipelinePrebuild.shared.running) {
            playFailure = String(localized: "Préparation des pipelines en cours : attends sa fin ou arrête-la avant de lancer un jeu.")
            return
        }
        guard !running else {
            // a build that waited for the same cool-down started first: said, instead of a game screen that turns for ever over a build
            if !lastRunWasPlay {
                playFailure = String(localized: "« \(game?.name ?? String(localized: "Le jeu")) » ne démarre pas : un build ou un jeu est déjà en cours.")
            }
            return
        }
        running = true
        playCancelled = false
        playChainStarted = false
        // the last run's outcome is not this game's: kept, the page of a game whose launch is refused below showed another game's failure
        lastRC = nil
        lastResult = ""
        lastRunProgram = 0
        lastRunWasReassembly = false
        lastRunWasPlay = true
        lines = []
        lastRunGameID = game?.id.uppercased()
        lastRunContainer = nil
        playGame = game
        playFailure = nil
        stageText = String(localized: "démarrage du jeu…")
        // A fresh launch can go straight to a boot: the RomFS mounts need the keys before it.
        Engine.loadDirectKeys(reason: "jeu")
        let word = game?.flags ?? 0
        playWord = word
        // a game built without its seed list: asked for behind the launch, which does not wait for it
        if let id = game?.id { SeedLists.shared.atLaunch(id, flags: word) }
        // The two numbers the run is judged on, journalled while the game draws.
        PerfMeter.shared.start(metalFX: Engine.metalFXActive(word: word, gameID: game?.id), gameID: game?.id)
        // The boot draws into the layer the view registered; wait for it before the chain starts,
        // otherwise the first frames go to a surface nothing displays (a black screen that the log
        // reports as frames presented).
        Task { @MainActor in
            let attached = await GameLayerRegistry.attach()
            if self.playCancelled { self.endCancelledPlay(); return }   // its screen is closed: no surface is not a failure to report
            guard attached else {
                self.refusePlay(
                    String(localized: "Aucune surface d'affichage n'est prête : ferme cet écran et relance le jeu."),
                    stage: String(localized: "surface Metal absente : le jeu n'a pas démarré"),
                    result: String(localized: "aucune couche à l'écran"))
                return
            }
            await self.bootNow()
        }
    }

    /// The player's Quit.  With the engine loaded it is `Engine.quitGame`.  Before that there is no game to stop (its SIGTERM would close the whole app):
    /// the launch is cancelled and the player is back in the library, at once while nothing of the chain runs (`bootNow` then stops at its next check),
    /// else when the chain has stopped (it hears the request at its safe points, the last one right after the engine's dlopen: sys/boot.rs).
    /// Réglages › « Fermer l'app en quittant un jeu » keeps closing the app, as its confirmation says.
    func quitPlay(onBackInApp: @escaping @MainActor () -> Void) {
        guard !UIPrefs.quitClosesApp else { Engine.quitGame(onBackInApp: onBackInApp); return }
        guard running, lastRunWasPlay else { onBackInApp(); return }   // the save's copy before « play », or a run already over
        if !playChainStarted {
            playCancelled = true
            RunJournal.app("démarrage annulé par le joueur avant la chaîne")
            onBackInApp()
            return
        }
        guard !Engine.engineLoaded else { Engine.quitGame(onBackInApp: onBackInApp); return }
        guard !playCancelled else { return }   // a second tap
        playCancelled = true
        RunJournal.app("démarrage annulé par le joueur : arrêt demandé à la chaîne")
        Task { @MainActor in
            while self.running {
                if Engine.engineLoaded {
                    // the request came after the chain's last check: a game runs, and is quit as one
                    self.playCancelled = false
                    _ = ibuilder_request_stop(Int32(IBUILDER_STOP_NONE))
                    Engine.quitGame(onBackInApp: onBackInApp)
                    return
                }
                // asked again each time: the chain withdraws, when it starts, a request made before (`stop::clear`)
                _ = ibuilder_request_stop(Int32(IBUILDER_STOP_CANCEL))
                try? await Task.sleep(nanoseconds: 50_000_000)
            }
            _ = ibuilder_request_stop(Int32(IBUILDER_STOP_NONE))
            onBackInApp()
        }
    }

    /// The end of a launch the player cancelled: neither a failure nor a run to diagnose.
    private func endCancelledPlay() {
        PerfMeter.shared.stop()
        _ = ibuilder_request_stop(Int32(IBUILDER_STOP_NONE))   // for this launch only: the shader preparation reads it too
        for key in activeAcceleratorKeys { unsetenv(key) }
        activeAcceleratorKeys = []
        stageText = String(localized: "arrêté")
        lastRC = nil
        lastResult = ""
        playFailure = nil
        playCancelled = false
        running = false
        FlagDoctor.shared.withdrawUnstarted()   // a test that never booted: its settings must not run the player's next game
    }

    /// A game screen opens: it must not show the last launch's failure before `play` clears it.
    func forgetPlayFailure() { if playFailure != nil { playFailure = nil } }

    /// The state `reassembleHost` and `resignFramework` start from; false: something runs (or this is an exported game), and `onComplete` is told.
    private func beginReassembly(of tid: String, stage: String, fraction: Double, onComplete: ((Int32) -> Void)?) -> Bool {
        guard !running, !ExportedGame.isPlayer else {
            onComplete?(1)
            return false
        }
        onReassembleFinished = onComplete
        running = true
        lastRunWasReassembly = true
        lastRunWasPlay = false
        stopping = false
        stopRequest = 0
        resetStopWanted()
        clearPendingLines()
        lines = []
        stageText = stage
        stageFraction = fraction
        lastResult = ""
        lastRC = nil
        slotNotKeptNotice = nil
        lastRunGameID = tid
        lastRunContainer = nil
        return true
    }

    /// The shader preparation stopped and the game the one in Documents; false: it could not be, and the run is over (`failed`).
    private func prepareReassembly(of tid: String, failed: String) async -> Bool {
        var why: String?
        if await !ShaderPrep.shared.quiesceForEnvironmentChange() {
            why = String(localized: "la préparation des shaders ne s'est pas arrêtée à temps")
        } else if case .failed(let reason) = await BuildSlots.ensureActive(titleID: tid) {
            why = reason
        }
        if let why { finishReassemble(rc: 1, text: failed, result: why, extra: nil, ranJournal: false) }
        return why == nil
    }

    /// Re-assembles and re-signs only the host framework (the extracted game, the NROs and the shaders are kept), with the engine host that is active now:
    /// the config is written again first (the trusted OTA host and the framework id are resolved from `HostStore`), and the run is journalled and held like a build.
    func reassembleHost(for titleID: String, onComplete: ((Int32) -> Void)? = nil) {
        let tid = titleID.uppercased()
        guard beginReassembly(of: tid, stage: String(localized: "préparation du jeu…"), fraction: 0.1, onComplete: onComplete) else { return }
        let ctx = Unmanaged.passUnretained(self).toOpaque()
        let docsPath = Engine.documents.path
        let bundlePath = Bundle.main.bundlePath
        Task { @MainActor in
            guard await self.prepareReassembly(of: tid, failed: String(localized: "échec réassemblage")) else { return }
            Task.detached(priority: .userInitiated) {
                let ctxAny = UnsafeMutableRawPointer(ctx)
                let written: String? = await MainActor.run {
                    let game = GameEntry(id: tid, name: tid, icon: nil, built: true, flags: Engine.flags(titleId: tid))
                    guard let path = self.writeConfig(game: game, container: nil)?.path else {
                        self.finishReassemble(rc: 1, text: String(localized: "échec réassemblage"), result: Self.cannotWriteText, extra: nil, ranJournal: false)
                        return nil
                    }
                    RunJournal.begin(game: nil)
                    self.session.hold("réassemblage")
                    self.stageText = String(localized: "réassemblage à chaud de l'hôte…")
                    self.stageFraction = 0.2
                    return path
                }
                guard let configPath = written else { return }
                var err: Int32 = 0
                let handle: OpaquePointer? = docsPath.withCString { docsCStr in
                    bundlePath.withCString { bundleCStr in
                        var opts = ibuilder_options()
                        opts.struct_size = UInt32(MemoryLayout<ibuilder_options>.size)
                        opts.documents_dir = docsCStr
                        opts.bundle_dir = bundleCStr
                        opts.log = chainLog
                        opts.log_user = ctxAny
                        opts.progress = chainProgress
                        opts.progress_user = ctxAny
                        opts.sign = gameapp_sign
                        opts.sign_adhoc = gameapp_sign_adhoc
                        opts.spirv_cross = gameapp_spirv_cross
                        opts.glslang = gameapp_glslang
                        // no translator: nothing here translates a shader, and to open it takes 512 MB of addresses from the game « Jouer » starts right after (`Shelf.renewOldEngine`)
                        opts.flags = gameapp_gpu_bc_textures() == 0 ? UInt32(IBUILDER_FLAG_GPU_NO_BC) : 0
                        return ibuilder_create(&opts, &err)
                    }
                }
                guard let handle else {
                    var m = [CChar](repeating: 0, count: 512)
                    _ = ibuilder_last_error(&m, 512)
                    let msg = "ibuilder_create a échoué (\(err)) : \(String(cString: m))"
                    let code: Int32 = err != 0 ? err : 1
                    let shown = String(localized: "ibuilder_create a échoué (\(code)) : \(String(cString: m))")
                    await MainActor.run { self.finishReassemble(rc: code, text: String(localized: "échec réassemblage"), result: shown, extra: msg, ranJournal: true) }
                    return
                }
                let rc = configPath.withCString { ibuilder_reassemble_host(handle, $0) }
                // read at once, on this thread (the core keeps it per thread)
                var lastError = [CChar](repeating: 0, count: 1024)
                if rc != 0 { _ = ibuilder_last_error(&lastError, 1024) }
                var status = [CChar](repeating: 0, count: 1024)
                _ = ibuilder_chain_status(handle, &status, 1024)
                ibuilder_destroy(handle)
                var msg = String(cString: status)
                // a refusal of the core (no extract/flat, a failed assembly) is in its last error, not in the run status: said, not « code 5 »
                if rc != 0, msg.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { msg = String(cString: lastError) }
                // kept as the game's slot before the run is over (nothing else may start meanwhile)
                let slotKept = rc == 0 ? BuildSlots.captureAfterBuild() : true
                await MainActor.run {
                    if rc == 0 { ShaderPrep.shared.invalidatePlans() }
                    self.finishReassemble(rc: rc, text: rc == 0 ? String(localized: "hôte réassemblé") : String(localized: "échec réassemblage"),
                                          result: rc == 0 ? String(localized: "réassemblage à chaud réussi") : (msg.isEmpty ? String(localized: "code \(rc)") : msg), extra: msg.isEmpty ? nil : msg, ranJournal: true)
                    if !slotKept { self.noteSlotNotKept() }
                }
            }
        }
    }

    /// A build that ended well but whose slot could not be kept (`BuildSlots` wrote why in the journal): the only copy is the one in
    /// Documents, and the next build replaces it. Said where the result is read, not only in the journal.
    private func noteSlotNotKept() {
        let note = String(localized: "Jeu construit, mais son emplacement n'a pas été enregistré (voir le log) : le prochain build l'effacera.")
        lastResult = note
        slotNotKeptNotice = note
        lines.append(note)
    }

    private func finishReassemble(rc: Int32, text: String, result: String, extra: String?, ranJournal: Bool) {
        flushPendingLinesNow()
        lastRC = rc
        stageFraction = 1
        stageText = text
        lastResult = result
        if let extra { lines.append(extra) } else if rc != 0 { lines.append(result) }
        if ranJournal {
            RunJournal.finish()
            session.release()
        }
        running = false
        reassembleCount += 1
        RunJournal.app("réassemblage de l'hôte (\(lastRunGameID ?? "?")) -> \(rc)")
        let callback = onReassembleFinished
        onReassembleFinished = nil
        callback?(rc)
    }

    /// Recovers `DmGameProbe.framework` if an earlier `resignFramework` was killed mid-swap between moving the original aside and moving the staged copy in.
    nonisolated static func recoverInterruptedResignIfNeeded(in docsURL: URL = Engine.documents) {
        let fm = FileManager.default
        let fwDir = docsURL.appendingPathComponent("DmGameProbe.framework", isDirectory: true)
        // `.reassembly`: the chain's re-assembly swaps the same way (`assemble::reassemble_from_flat`)
        for staging in [".resign", ".reassembly"] {
            let oldDir = docsURL.appendingPathComponent("\(staging)/DmGameProbe.framework.old", isDirectory: true)
            if !fm.fileExists(atPath: fwDir.path), fm.fileExists(atPath: oldDir.path) {
                try? fm.moveItem(at: oldDir, to: fwDir)
            }
        }
    }

    /// Re-signs only the already-built framework binary with the current Keychain `.p12` (`gameapp_sign_framework_again`),
    /// without reassembling the engine host or touching modules/shaders. Signs a staged copy first and swaps atomically so
    /// a failure leaves the previous framework intact.
    func resignFramework(for titleID: String, onComplete: ((Int32) -> Void)? = nil) {
        let tid = titleID.uppercased()
        guard beginReassembly(of: tid, stage: String(localized: "re-signature du jeu…"), fraction: 0.2, onComplete: onComplete) else { return }
        let docsURL = Engine.documents
        Task { @MainActor in
            guard await self.prepareReassembly(of: tid, failed: String(localized: "échec re-signature")) else { return }
            Task.detached(priority: .userInitiated) {
                await MainActor.run {
                    RunJournal.begin(game: nil)
                    self.session.hold("re-signature")   // released by finishReassemble(ranJournal: true): never before the activation, whose failure ends with ranJournal false
                }
                let fm = FileManager.default
                let fwDir = docsURL.appendingPathComponent("DmGameProbe.framework", isDirectory: true)
                let exeURL = fwDir.appendingPathComponent("DmGameProbe")
                let stagingRoot = docsURL.appendingPathComponent(".resign", isDirectory: true)
                let stagedDir = stagingRoot.appendingPathComponent("DmGameProbe.framework", isDirectory: true)
                let oldDir = stagingRoot.appendingPathComponent("DmGameProbe.framework.old", isDirectory: true)
                // If an earlier swap was interrupted, recover the original before wiping .resign.
                Self.recoverInterruptedResignIfNeeded(in: docsURL)
                guard fm.fileExists(atPath: exeURL.path) else {
                    await MainActor.run {
                        self.finishReassemble(rc: 11, text: String(localized: "échec re-signature"),
                                              result: String(localized: "framework du jeu introuvable"),
                                              extra: nil, ranJournal: true)
                    }
                    return
                }
                try? fm.removeItem(at: stagingRoot)
                do {
                    try fm.createDirectory(at: stagingRoot, withIntermediateDirectories: true)
                    try fm.copyItem(at: fwDir, to: stagedDir)
                } catch {
                    if fm.fileExists(atPath: oldDir.path) {
                        try? fm.removeItem(at: stagedDir)
                    } else {
                        try? fm.removeItem(at: stagingRoot)
                    }
                    let msg = error.localizedDescription
                    await MainActor.run {
                        self.finishReassemble(rc: 11, text: String(localized: "échec re-signature"), result: msg, extra: msg, ranJournal: true)
                    }
                    return
                }
                let rc: Int32 = stagedDir.path.withCString { dirCStr in
                    "DmGameProbe".withCString { exeCStr in
                        gameapp_sign_framework_again(dirCStr, exeCStr)
                    }
                }
                guard rc == 0 else {
                    try? fm.removeItem(at: stagingRoot)
                    let why = Self.resignFailureReason(rc)
                    await MainActor.run {
                        self.finishReassemble(rc: rc, text: String(localized: "échec re-signature"), result: why, extra: why, ranJournal: true)
                    }
                    return
                }
                do {
                    do {
                        _ = try fm.replaceItemAt(fwDir, withItemAt: stagedDir, backupItemName: nil, options: [])
                    } catch {
                        // Fallback when atomic replace refuses: move original aside, swap staged in, rollback on failure.
                        try fm.moveItem(at: fwDir, to: oldDir)
                        do {
                            try fm.moveItem(at: stagedDir, to: fwDir)
                        } catch {
                            try? fm.moveItem(at: oldDir, to: fwDir)
                            throw error
                        }
                    }
                } catch {
                    if fm.fileExists(atPath: oldDir.path) {
                        try? fm.removeItem(at: stagedDir)
                    } else {
                        try? fm.removeItem(at: stagingRoot)
                    }
                    let msg = error.localizedDescription
                    await MainActor.run {
                        self.finishReassemble(rc: 11, text: String(localized: "échec re-signature"), result: msg, extra: msg, ranJournal: true)
                    }
                    return
                }
                try? fm.removeItem(at: stagingRoot)
                let stampURL = docsURL.appendingPathComponent("gameapp.framework")
                if let stamp = try? String(contentsOf: stampURL, encoding: .utf8),
                   case let updated = FrameworkCheck.removingAdHocSignature(stamp), updated != stamp {
                    try? updated.write(to: stampURL, atomically: true, encoding: .utf8)
                }
                let slotKept = BuildSlots.captureAfterBuild()
                await MainActor.run {
                    self.finishReassemble(rc: 0, text: String(localized: "jeu re-signé"),
                                          result: String(localized: "re-signature réussie"),
                                          extra: nil, ranJournal: true)
                    if !slotKept { self.noteSlotNotKept() }
                }
            }
        }
    }

    private nonisolated static func resignFailureReason(_ rc: Int32) -> String {
        switch rc {
        case 11: return String(localized: "framework ou profil illisible")
        case 12, 13: return String(localized: "aucun certificat .p12 importé dans l'app")
        case 14: return String(localized: "la phrase du .p12 est trop longue")
        case 15: return String(localized: "l'écran était verrouillé, le certificat est illisible : déverrouille et réessaie")
        case 20: return String(localized: "zsign a refusé la signature (certificat invalide ou expiré)")
        case 21: return String(localized: "re-signature annulée")
        case 22: return String(localized: "plus assez de place sur l'appareil : libère de l'espace et réessaie")
        default: return String(localized: "code \(rc)")
        }
    }

    /// Sets exactly the switches the flags name — and says, in the run log, which flags wait for an
    /// engine switch and which were decided against (with the reason).  No "bientôt" anywhere.
    private func setAccelerators(word: UInt32, gameID: String?, consumePrecompile: Bool = false) {
        var (env, skipped) = Engine.acceleratorEnvForRun(word: word, gameID: gameID)
        if consumePrecompile, let gid = gameID, !gid.isEmpty {
            // the marker goes once the boot request is written (`bootNow`)
            let gpuPre = GpuArchivePrepLogic.armedPrecompile(gameDir: Engine.gameDir(gid))
            if !gpuPre.isEmpty {
                let preKeys = Set(gpuPre.map(\.0))
                env.removeAll { preKeys.contains($0.0) }
                env.append(contentsOf: gpuPre)
                lines.append("archive GPU : pré-compilation complète demandée pour ce lancement (DM_PSO_PREPARE_PERCENT=100)")
                RunJournal.app("archive GPU (\(gid)) : pré-compilation complète activée pour ce lancement")
            }
        }
        env.append(contentsOf: playDefaults(gameID: gameID, taken: Set(env.map(\.0))))
        let nextKeys = Set(env.map(\.0))
        for stale in activeAcceleratorKeys where !nextKeys.contains(stale) {
            unsetenv(stale)
        }
        for (name, value) in env { setenv(name, value, 1) }
        activeAcceleratorKeys = nextKeys
        if !skipped.isEmpty {
            lines.append("drapeau laissé au réglage du joueur : " + skipped.joined(separator: " · "))
        }
        if !env.isEmpty {
            lines.append("moteur : " + env.map { "\($0.0)=\($0.1)" }.joined(separator: " · "))
        }
        let pending = Engine.unwiredFlags(word: word)
        if !pending.isEmpty {
            lines.append("à câbler (aucun commutateur moteur) : " + pending.joined(separator: ", "))
        }
        let closed = Engine.discardedFlags(word: word)
        if !closed.isEmpty {
            lines.append("écarté : " + closed.map { "\($0.name) — \($0.reason)" }.joined(separator: " · "))
        }
    }

    /// HDR (on unless the player turned it off), the shape of the picture for the window the game is in (an iPad's 4:3, a TV's 16:9) and the controller choices of « Accessibilité »:
    /// `env.txt` and the switches already decided win.
    private func playDefaults(gameID: String?, taken: Set<String>) -> [(String, String)] {
        guard let gid = gameID, !gid.isEmpty else { return [] }
        let perGameEnv = EnvFile.read(at: Engine.gameDir(gid).appendingPathComponent("env.txt"))
        let named = taken
            .union(EnvFile.read().map(\.name))
            .union(perGameEnv.map(\.name))
        let shown = (GameLayerRegistry.layer?.delegate as? UIView)?.window
        let window = shown?.bounds.size ?? UIScreen.main.bounds.size, edges = shown?.safeAreaInsets ?? .zero
        let defaults = GameSettingsFile.playDefaults(gid, window: window, inset: max(edges.top, edges.left, edges.right)) + AccessibilityLogic.engineEnv(AccessibilityCard.loadPrefs())
        return defaults.filter { !named.contains($0.0) }
    }

    /// The config the last build wrote, brought to this app and to the game being played before the boot reads it (`PlayConfigLogic`): the app's identity and chain (an app
    /// update or an engine switch since that build), the game's shader pack folder (a game of its slot, of other flags than the last build's).
    private func refreshPlayConfig(game: GameEntry?) {
        guard let text = try? String(contentsOf: configURL, encoding: .utf8) else { return }
        let info = buildInfo
        let packs = game.map { Engine.documents.appendingPathComponent("shaders").appendingPathComponent(Engine.cacheDir(word: $0.flags)).path }
        let values = PlayConfigLogic.playValues(appBuild: info["app_build"] ?? "dev",
                                                frameworkId: HostStore.frameworkId(base: info["framework_id"] ?? "dev"),
                                                shaderChain: info["shader_chain"] ?? "", packs: packs)
        guard let out = PlayConfigLogic.updated(text, values: values) else { return }
        guard (try? out.write(to: configURL, atomically: true, encoding: .utf8)) != nil else {
            RunJournal.app("gameapp.config n'a pas pu être mis à jour pour ce lancement (plus de place ?)")
            return
        }
        RunJournal.app("gameapp.config : l'identité de l'app et le dossier des shaders du jeu sont mis à jour pour ce lancement")
    }

    private func refusePlay(_ text: String, stage: String = String(localized: "arrêté"), result: String? = nil, rc: Int32? = nil, journal: String? = nil) {
        PerfMeter.shared.stop()
        if let journal { RunJournal.app(journal) }
        stageText = stage
        lastResult = result ?? text
        if let rc { lastRC = rc }
        playFailure = text
        running = false
    }

    private func bootNow() async {
        // the engine's switches are written below: no shader-preparation worker may be reading the environment meanwhile
        let quiet = await ShaderPrep.shared.quiesceForEnvironmentChange()
        // the last wait before the chain: nothing was written for this launch yet
        if playCancelled { endCancelledPlay(); return }
        guard quiet else {
            refusePlay(
                String(localized: "La préparation des shaders ne s'arrête pas : ferme cet écran et réessaie dans un instant."),
                stage: String(localized: "la préparation des shaders ne s'arrête pas : réessaie dans un instant"),
                result: String(localized: "la préparation des shaders n'a pas pu être arrêtée à temps"),
                journal: "démarrage refusé : la préparation des shaders ne s'est pas arrêtée en 2 minutes")
            return
        }
        // a save being restored or imported (off the main thread) is in place before the engine opens it
        while Saves.liveSaveGate.isBusy, !playCancelled { try? await Task.sleep(nanoseconds: 50_000_000) }
        if playCancelled { endCancelledPlay(); return }
        clearPendingLines()
        lines = []
        // A program of a collection the engine cannot run (Super Mario Galaxy): whatever armed this boot, it would stop at its start.
        // Before the switches: a refused launch leaves nothing in the environment
        if !ExportedGame.isPlayer, let tid = lastRunGameID,
           let why = ProgramSwitch.takePendingBlocker(titleID: tid, collectionName: playGame?.name, documentsDir: Engine.documents, activeOwner: BuildSlots.owner()) {
            refusePlay(why, journal: "démarrage refusé (\(tid)) : \(why)")
            return
        }
        // After the reset above: the run log must open on the switches, never on a stale list.
        // A launch refused below (engine already used, nothing built) keeps the one-shot « pré-compiler au prochain lancement » for the real one.
        let willBoot = !Engine.engineSpentInProcess
            && Self.nothingToBoot(frameworkBuilt: frameworkBuilt, hasConfig: ExportedGame.isPlayer || FileManager.default.fileExists(atPath: configURL.path)) == nil
        setAccelerators(word: playWord, gameID: lastRunGameID, consumePrecompile: willBoot)
        for (name, value) in CloudSavesBookmark.launchEnvironment(externalSaveSyncPresent: getenv("DM_SAVE_SYNC") != nil, titleID: lastRunGameID) {
            if let value { setenv(name, value, 1) } else { unsetenv(name) }
        }
        for (name, value) in InGameMenuLocalization.environmentPairs() {
            setenv(name, value, 1)
        }
        #if os(iOS)
        let pendingPurgeCapMB: Int = {
            guard let gid = lastRunGameID,
                  let rawPurge = GameSettingsFile.effective(gid, "mem_purge_mb")?.value,
                  let capMB = Int(rawPurge), capMB > 0 else { return 0 }
            return capMB
        }()
        #else
        let pendingPurgeCapMB = 0
        #endif
        DynamicScaleGovernor.shared.prepareBootEnvironment(gameID: lastRunGameID)
        stageText = String(localized: "démarrage du jeu…")
        stageFraction = 0
        lastResult = ""
        lastRC = nil
        // The app may have been reinstalled or updated since the build: its containers have new names, and `gameapp.config` (written at build time) still has the old ones.
        // The paths are made current BEFORE the chain reads them (the core rebases what it loads too: ibuilder-pipeline rebase.rs; this makes the file itself right, and the
        // shim's DM_PROFILE with it).
        if ExportedGame.isPlayer {
            _ = writeConfig(game: playGame ?? ExportedGame.entry, container: nil)
        } else {
            refreshPlayConfig(game: playGame)
        }
        StoredPaths.refreshConfig()
        // A game already ran in this process (quit without closing the app, or its entry point returned): its engine cannot start a second one (iOS keeps
        // the loaded host, its state included), so the player is told to reopen the app instead of a boot the core refuses — before the flag doctor
        // counts this boot as one of its tests.
        if Engine.engineSpentInProcess {
            if !ExportedGame.isPlayer, let tid = lastRunGameID, !tid.isEmpty {
                _ = RelaunchGuardStore.arm(titleID: tid, reason: "relaunch", documentsDir: Engine.documents)
                RunJournal.app("démarrage différé : marqueur de relance posé pour \(tid) (moteur déjà utilisé dans cette session)")
            } else {
                RunJournal.app("démarrage refusé : un jeu a déjà tourné dans cette session (moteur arrêté dans l'app)")
            }
            refusePlay(Self.reopenToPlayText)
            return
        }
        // Signed under JIT and opened without it (a relaunch loses it): the core refuses it with « rien à lancer », said here for what it is.
        if !ExportedGame.isPlayer, let tid = lastRunGameID, FrameworkCheck.needsJIT(titleID: tid) {
            let why = FrameworkCheck.needsJITReason(hasIdentity: gameapp_identity_status(nil) == 1)
            refusePlay(why, journal: "démarrage refusé (\(tid)) : le jeu est signé sous JIT et le JIT n'est pas actif")
            return
        }
        // The game must be where the boot will look for it: otherwise this launch has nothing to boot, and saying so now beats a chain that fails behind a spinner.
        if let why = Self.nothingToBoot(frameworkBuilt: frameworkBuilt, hasConfig: ExportedGame.isPlayer || FileManager.default.fileExists(atPath: configURL.path)) {
            refusePlay(why.text, rc: 3, journal: "démarrage refusé : \(why.journal)")
            return
        }
        if ShaderBridge.frameworkPresent {   // an app exported before December 23, 2026 has no translator
            ShaderBridge.prepareForGame(gameDir: lastRunGameID.flatMap { $0.isEmpty ? nil : Engine.gameDir($0) })
            gameapp_set_xlate(ShaderBridge.sessionTool)
        }
        if let gid = lastRunGameID?.uppercased(), !gid.isEmpty, InGameLiveBridge.liveShaders(gameID: gid) != "off" {
            ShaderBridge.openForPartialLibrary(packTexts: ["shaders/\(Engine.cacheDir(word: playWord))/\(gid)/pack.txt", "shaders/\(gid)/pack.txt"].map(Engine.documents.appendingPathComponent))
        }
        // The launch state machine the chain reads: a boot request, not a build.  Without it the chain BUILDS, and a build starts by removing the
        // one that is there: a request that could not be written (a full disk) stops the launch here.
        do {
            try "boot the framework that is already built and signed\n".write(
                to: Engine.documents.appendingPathComponent("gameapp.boot-only"),
                atomically: true, encoding: .utf8)
        } catch {
            refusePlay(Self.cannotWriteText, rc: 3, journal: "démarrage refusé : gameapp.boot-only n'a pas pu être écrit (\(error.localizedDescription))")
            return
        }
        // what this launch uses up from here on, given back if the core refuses it after all
        let requests = lastRunGameID.flatMap { $0.isEmpty ? nil : LaunchRequests.pending(titleID: $0, gameDir: Engine.gameDir($0), documentsDir: Engine.documents) }
        if let gid = lastRunGameID, !gid.isEmpty { GpuArchivePrepLogic.cancelPrecompile(gameDir: Engine.gameDir(gid)) }
        // « Médecin automatique » (System/FlagDoctor.swift): a test boot of its search gets its time limit in the config the chain reads now.
        FlagDoctor.shared.bootWillStart(gameID: lastRunGameID, configURL: configURL)
        // The interrupted-run marker: a game killed while it plays (Jetsam, the watchdog) is read at the next launch (`RunJournal.previousRun`);
        // without it that launch saw no run at all, and the flag doctor's test boot and the engine host on trial had no verdict.
        // which program of a collection this boot starts (`program.bin`, which the chain consumes): the flag doctor only tests program 0
        lastRunProgram = ProgramSwitch.readPendingIndex(documentsDir: Engine.documents) ?? 0
        RunJournal.begin(game: lastRunGameID, bootOnly: true, program: lastRunProgram)
        playChainStarted = true
        // used up only now: every refusal above keeps the player's iCloud choice for the launch that boots
        let cloudChoice = CloudSavesBookmark.consumeChoice(for: lastRunGameID)
        Task.detached(priority: .userInitiated) {
            #if os(iOS)
            if pendingPurgeCapMB > 0 {
                let purged = PreLaunchMemoryPurge.run(capMB: pendingPurgeCapMB)
                RunJournal.app("purge mémoire pré-lancement : \(purged) Mo libérés (plafond \(pendingPurgeCapMB) Mo)")
            }
            #endif
            // program.bin as it is before the boot: only a file the game (re)writes during the run is a program switch
            let programRecordBefore = ProgramSwitch.stamp(documentsDir: Engine.documents)
            let rc = gameapp_run_chain()
            let sandboxBlocked = !ExportedGame.isPlayer && rc != 0 && ProfileFixRules.sandboxBlockedMmap(chainLog: RunJournal.tailText(RunJournal.chainLog))
            await MainActor.run {
                // the chain came back, so this process was not killed: the marker goes even on a path of the chain that left it
                if RunJournal.running { RunJournal.finish() }
                PerfMeter.shared.stop()
                self.lastRC = rc
                self.lastResult = String(localized: "jeu : code \(rc)")
                self.stageText = rc == 0 ? String(localized: "terminé") : String(localized: "arrêté")
                // the player's Quit tore the host down in this process (`Engine.quitGame`): a game that ended, not a failure to report
                let quitByPlayer = rc == 0 && Engine.hostTornDownInProcess
                // a multi-program game called oe::ExecuteProgram and wrote Documents/program.bin before ending
                // (a leftover from a manual pick or an earlier run that this boot failed before consuming is not one: it goes, and the failure is reported)
                let programRecordAfter = ProgramSwitch.stamp(documentsDir: Engine.documents)
                var pendingProgram: Int? = nil
                if ProgramSwitch.writtenDuringRun(before: programRecordBefore, after: programRecordAfter) {
                    pendingProgram = ProgramSwitch.readPendingIndex(documentsDir: Engine.documents)
                } else if programRecordAfter != nil {
                    ProgramSwitch.clear(documentsDir: Engine.documents)
                    RunJournal.app("program.bin non consommé par ce démarrage (code \(rc)) : supprimé, pas de bascule de programme")
                }
                // the program chosen in the collection's menu cannot run here: said now, not after the app was closed and opened again
                var programBlocked: String? = nil
                if pendingProgram != nil, !ExportedGame.isPlayer, let tid = self.lastRunGameID {
                    programBlocked = ProgramSwitch.takePendingBlocker(titleID: tid, collectionName: self.playGame?.name, documentsDir: Engine.documents, activeOwner: BuildSlots.owner())
                    if let programBlocked { RunJournal.app("bascule de programme refusée (\(tid)) : \(programBlocked)"); pendingProgram = nil }
                }
                let programSwitchPending = pendingProgram != nil
                if let nextProgram = pendingProgram, !ExportedGame.isPlayer, let tid = self.lastRunGameID, !tid.isEmpty {
                    _ = RelaunchGuardStore.arm(titleID: tid, reason: "program_switch", documentsDir: Engine.documents)
                    RunJournal.app("bascule de programme demandée (programme \(nextProgram)) : marqueur de relance posé pour \(tid)")
                }
                // the core refused this boot before loading anything (a spent host, a framework image already loaded): no game ran
                let reloadRefused = ibuilder_boot_refused_reload() != 0
                // the player's Quit stopped the launch before the engine ran anything
                let cancelled = self.playCancelled && ibuilder_host_spent() == 0
                if reloadRefused, !cancelled {   // as `bootNow`'s own refusal above: nothing ran, so nothing failed; `playFailure` below tells the player
                    self.lastRC = nil
                    self.lastResult = Self.reopenToPlayText
                }
                if reloadRefused, !cancelled, !programSwitchPending, let tid = self.lastRunGameID, !tid.isEmpty {
                    // no engine read them: the launch after the reopening is still the program, the iCloud save and the pre-compile the player asked for
                    requests?.giveBack(gameDir: Engine.gameDir(tid), documentsDir: Engine.documents)
                    if let cloudChoice { CloudSavesBookmark.setOneShotChoice(cloudChoice, for: tid) }
                    if !ExportedGame.isPlayer {
                        _ = RelaunchGuardStore.arm(titleID: tid, reason: "relaunch", documentsDir: Engine.documents)
                        RunJournal.app("démarrage différé : marqueur de relance posé pour \(tid) (moteur déjà utilisé)")
                    }
                }
                // the host is spent (the player's quit tore it down, or its entry point returned): the accelerator switches set for this run leave the process environment
                // (a build or a shader preparation that follows would read them)
                if ibuilder_host_spent() != 0 {
                    for key in self.activeAcceleratorKeys { unsetenv(key) }
                    self.activeAcceleratorKeys = []
                }
                if cancelled {
                    // no game ran: nothing failed, and the flag doctor's test (if this was one) is not counted
                    RunJournal.app("démarrage annulé : retour à iBuilderNX (code \(rc))")
                    FlagDoctor.shared.bootReturned(gameID: self.lastRunGameID, rc: rc, reloadRefused: true)
                    if let cloudChoice, let tid = self.lastRunGameID { CloudSavesBookmark.setOneShotChoice(cloudChoice, for: tid) }   // no engine read it
                    if let tid = self.lastRunGameID { requests?.giveBack(gameDir: Engine.gameDir(tid), documentsDir: Engine.documents, withProgram: false) }
                    self.endCancelledPlay()
                    return
                }
                // the chain came back: the game is not starting any more, so the overlay must not keep saying it is
                self.playFailure = programSwitchPending ? Self.programSwitchReopenText
                    : programBlocked != nil ? programBlocked
                    : quitByPlayer ? nil
                    : reloadRefused ? Self.reopenToPlayText
                    : Self.bootFailureText(rc: rc, sandboxBlocked: sandboxBlocked)
                self.running = false
                // a choice in the collection's menu says nothing of the flag doctor's test (if this boot was one): it is given back, or its card would wait for
                // ever on « Essai en cours » with the test's time limit left in the config
                if programSwitchPending { RunJournal.app("un programme a été choisi dans la collection : si ce lancement était un essai du médecin automatique, il est rendu") }
                FlagDoctor.shared.bootReturned(gameID: self.lastRunGameID, rc: rc, playerQuit: quitByPlayer && !programSwitchPending,
                                                reloadRefused: reloadRefused || programBlocked != nil || programSwitchPending)
            }
        }
    }

    // An exported game is its own app: it is that app the player closes, and there is no build to start again in it.

    /// What the player is told when a game already ran (and was quit) in this session: the engine is loaded once per process.
    nonisolated static var reopenToPlayText: String {
        ExportedGame.isPlayer
            ? String(localized: "Ferme cette app puis rouvre-la pour lancer le jeu : après une partie, il a besoin d'une app qui vient d'être ouverte.")
            : String(localized: "Ferme iBuilderNX puis rouvre-le pour lancer le jeu : après un build ou une partie, il a besoin d'une app qui vient d'être ouverte.")
    }

    /// What the player is told when a multi-program collection asked to switch to another program (`Documents/program.bin`).
    nonisolated static var programSwitchReopenText: String {
        ExportedGame.isPlayer
            ? String(localized: "Changement de programme dans la collection : ferme cette app puis rouvre-la pour lancer le jeu choisi.")
            : String(localized: "Changement de programme dans la collection : ferme iBuilderNX puis rouvre-le pour lancer le jeu choisi.")
    }

    /// What the player is told when the chain's run ended without a game (`gameapp_run_chain` returned `rc`; the library's own codes, `IBUILDER_RC_*`).
    nonisolated static func bootFailureText(rc: Int32, sandboxBlocked: Bool = false) -> String {
        if ExportedGame.isPlayer {
            switch rc {
            case 3, 5: return exportedGameMissingText
            case 4: return String(localized: "Ce jeu n'a pas ses shaders : réexporte-le depuis iBuilderNX.")
            case 2: return String(localized: "Le moteur n'a pas pu démarrer : relance le jeu, ou réexporte-le depuis iBuilderNX si cela continue.")
            case 0, 130, 131: break   // nothing to do with a build
            default: return String(localized: "Le jeu n'a pas pu démarrer (code \(rc)) : réexporte-le depuis iBuilderNX si cela se répète.")
            }
        }
        if sandboxBlocked {
            return String(localized: "Ce certificat ne permet pas de jouer dans l'app : exporte ce jeu en IPA depuis sa fiche.")
        }
        switch rc {
        case 3: return String(localized: "Le jeu construit est introuvable : relance un build.")
        case 4: return String(localized: "La bibliothèque de shaders de ce jeu manque : reconstruis le jeu, puis relance-le.")
        case 5: return String(localized: "Le build n'a pas produit de jeu jouable : relance un build.")
        case 2: return String(localized: "Le moteur n'a pas pu démarrer : relance le jeu, ou un build si cela continue.")
        case 130, 131: return String(localized: "Le démarrage a été interrompu.")
        case 0: return String(localized: "Le jeu s'est arrêté avant d'afficher une image.")
        default: return String(localized: "Le jeu n'a pas pu démarrer (code \(rc)) : ouvre sa fiche pour voir la cause.")
        }
    }

    nonisolated private static var exportedGameMissingText: String {
        String(localized: "Le jeu de cette app est absent ou abîmé : réexporte-le depuis iBuilderNX.")
    }

    /// Why a launch has nothing to boot, before the chain is asked to: the player's text and the journal's. nil when the framework and the config are there.
    nonisolated static func nothingToBoot(frameworkBuilt: Bool, hasConfig: Bool) -> (text: String, journal: String)? {
        let missing = ExportedGame.isPlayer ? exportedGameMissingText : String(localized: "Le jeu construit est introuvable : relance un build.")
        if !frameworkBuilt {
            return (missing, "pas de framework construit dans le conteneur actuel")
        }
        if !hasConfig {
            return (missing, "pas de gameapp.config : aucun build n'a été fait ici")
        }
        return nil
    }

    var frameworkPath: URL { ExportedGame.isPlayer ? ExportedGame.frameworkURL : Engine.documents.appendingPathComponent("DmGameProbe.framework/DmGameProbe") }
    var frameworkBuilt: Bool { FileManager.default.fileExists(atPath: frameworkPath.path) }

    /// `-demoBuild running|paused|failed` (a launch argument, for screenshots only): puts the published state of a build in front of the screens WITHOUT running the
    /// chain, so the build screen can be looked at on a simulator that has no game to build.  Nothing is started, nothing is written, the marker is untouched.
    func applyDemo(_ mode: String, container: String) {
        guard !running else { return }
        let now = Date()
        currentContainer = container
        startedAt = now.addingTimeInterval(-125)
        stageStarts = [1: now.addingTimeInterval(-120), 2: now.addingTimeInterval(-96), 3: now.addingTimeInterval(-61), 4: now.addingTimeInterval(-38)]
        shaderPace.reset()
        shaderPace.record(done: 450, total: 5009, at: now.addingTimeInterval(-38))
        shaderPace.record(done: 1204, total: 5009, at: now)
        stageIndex = 4
        stageCount = 5
        stageText = "translating the shaders (1204/5009 shaders)"
        lastProgressText = stageText
        stageFraction = 0.52
        lines = ["stage 1/5: reading the container", "stage 2/5: rewriting the modules (main, subsdk0, sdk)", "stage 3/5: profile ready",
                 "stage 4/5: translating the shaders (1204/5009 shaders)", "progress: 1204/5009", "shader 1204: ok (0.04 s)",
                 "[ORANGE] shader 1187: texture type not handled, a fallback is used"]
        switch mode {
        case "paused": running = false; pausedContainer = container; lastRC = 131; stageText = String(localized: "arrêté")
        case "failed": running = false; pausedContainer = nil; lastRC = 1; stageText = String(localized: "arrêté")
        default: running = true; pausedContainer = nil; lastRC = nil
        }
    }

    /// « Écarter le build partiel »: the paused build is no longer one.
    func forgetPause() {
        pausedContainer = nil
        lastStartParams = nil
    }

    func stop(cancel: Bool) {
        let want = cancel ? 2 : 1
        guard running, want > stopRequest else { return }
        stopping = true
        BackgroundBuild.shared.playerStopped()
        preChainStop?.set()
        stopRequest = Int(ibuilder_request_stop(Int32(want)))
        logLock.lock()
        stopWanted = max(stopWanted, Int32(want))
        logLock.unlock()
        appendLine("[app] arrêt demandé (\(cancel ? "annuler" : "pause"))")
    }

    // MARK: - Callbacks from the library (any thread)

    nonisolated fileprivate func appendLine(_ line: String) {
        let text = line.trimmingCharacters(in: .newlines)
        guard !text.isEmpty else { return }
        print("[chain] \(text)")
        let said = Self.profileSourceLine(text) ?? FormatReadersLogic.logLine(text)
        var scheduleFlush = false
        logLock.lock()
        pendingLines.append(text)
        if let said { pendingLines.append(said) }
        if !flushScheduled {
            flushScheduled = true
            scheduleFlush = true
        }
        logLock.unlock()
        if scheduleFlush {
            Task.detached(priority: .utility) { [weak self] in
                try? await Task.sleep(nanoseconds: 150_000_000)
                await self?.flushPendingLinesNow()
            }
        }
    }

    private func flushPendingLinesNow() {
        logLock.lock()
        let batch = pendingLines
        pendingLines.removeAll(keepingCapacity: true)
        flushScheduled = false
        logLock.unlock()
        guard !batch.isEmpty else { return }
        if batch.contains(Self.provisionalUpstreamOffLine) { provisionalWithUpstreamOff = true }
        lines.append(contentsOf: batch)
        if lines.count > 400 { lines.removeFirst(lines.count - 400) }
    }

    /// The profile stage's last line (`profile source: ...`, ibuilder_profile::derive) said in French in the Build log.
    nonisolated static let provisionalUpstreamOffLine = "profil : provisoire (déduit du jeu) — Réglages › Profils en ligne pourrait en trouver un"

    nonisolated static func profileSourceLine(_ text: String) -> String? {
        if text.hasPrefix("preflight warning: EXPERIMENTAL: this game's code is a 32-bit") {
            return "jeu 32 bits : mode expérimental (profil deviné), il peut ne pas démarrer ou s'arrêter en cours de partie"
        }
        guard text.hasPrefix("profile source: ") else { return nil }
        let rest = text.dropFirst("profile source: ".count)
        if rest.hasPrefix("registered") { return "profil : table embarquée dans l'app (jeu connu)" }
        if rest.hasPrefix("upstream cache") { return "profil : seedds/nxnative, servi par le cache (aucune requête)" }
        if rest.hasPrefix("upstream fetched") { return "profil : seedds/nxnative, téléchargé et vérifié" }
        if rest.hasPrefix("provisional") {
            return rest.contains("profile_upstream=0") ? provisionalUpstreamOffLine : "profil : provisoire (déduit du jeu)"
        }
        return nil
    }

    nonisolated fileprivate func progress(k: Int, n: Int, text: String, fraction: Double) {
        logLock.lock()
        let newStage = k != progressStage
        progressStage = k
        var schedule = false
        if newStage {
            pendingProgress = nil
        } else {
            pendingProgress = (k, n, text, fraction)
            if !progressScheduled { progressScheduled = true; schedule = true }
        }
        logLock.unlock()
        if newStage {
            Task { @MainActor in self.applyProgress(k: k, n: n, text: text, fraction: fraction) }
        } else if schedule {
            Task.detached(priority: .utility) { [weak self] in
                try? await Task.sleep(nanoseconds: 250_000_000)
                await self?.flushProgressNow()
            }
        }
    }

    private func flushProgressNow() {
        logLock.lock()
        let p = pendingProgress
        pendingProgress = nil
        progressScheduled = false
        logLock.unlock()
        // a report held back past the end of the run does not overwrite what the end said
        guard let p, running else { return }
        applyProgress(k: p.k, n: p.n, text: p.text, fraction: p.fraction)
    }

    private func applyProgress(k: Int, n: Int, text: String, fraction: Double) {
        if k > 0, stageStarts[k] == nil { stageStarts[k] = Date() }
        // stage 1 has read the game's files: a file whose name and headers said no title id has one now, and its list still comes before the shaders
        if k >= 2, !seedListAsked, buildRunning {
            seedListAsked = true
            if lastRunGameID == nil, let tid = StorageOptimizer.extractionTitle(in: Engine.documents) { SeedLists.shared.inBackground(tid, going: "le build continue") }
        }
        stageIndex = k
        stageCount = n
        stageText = text
        lastProgressText = text
        stageFraction = fraction
        if let c = BuildClock.shaderCounter(text) {
            shaderPace.record(done: c.done, total: c.total, at: Date())
        }
    }
}

// The C function pointers cannot capture, so they recover the runner from `user`.
private let chainLog: @convention(c) (UnsafeMutableRawPointer?, Int32, UnsafePointer<CChar>?) -> Void = { user, _, line in
    guard let user, let line else { return }
    let runner = Unmanaged<ChainRunner>.fromOpaque(user).takeUnretainedValue()
    runner.reapplyStop()
    runner.appendLine(String(cString: line))
}

private let chainProgress: @convention(c) (UnsafeMutableRawPointer?, Int32, Int32, UnsafePointer<CChar>?, Double) -> Void = { user, k, n, text, fraction in
    guard let user else { return }
    let runner = Unmanaged<ChainRunner>.fromOpaque(user).takeUnretainedValue()
    runner.reapplyStop()
    runner.progress(k: Int(k), n: Int(n), text: text.map { String(cString: $0) } ?? "", fraction: fraction)
}
