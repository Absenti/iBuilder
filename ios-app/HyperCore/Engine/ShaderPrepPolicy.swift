import Foundation

/// What a « Préparer les shaders » run covers.
enum ShaderPrepScope: String, Equatable {
    case start, all
}

/// Pure, UI-independent snapshot of a game's shader preparation plan, shared by `ShaderPrep`,
/// `ShaderPrepSection`, `ShaderPrepMenuItem`, and `Shelf` so every view and play guard agrees.
struct ShaderPrepPlanState: Equatable {
    var total = 0
    var prepared = 0
    var doneCapMiB: Int? = nil
    var startTotal = 0
    var startDoneCapMiB: Int? = nil
    var seen = 0
    var nothing: String? = nil
}

/// Primary button state for a game's « Préparer les shaders » card.
enum ShaderPrepPrimaryAction: Equatable {
    case unavailable
    case complete
    case startReady
    case resume
    case prepare
}

/// Single source of truth for shader-preparation completeness, default scope, and play prompting.
enum ShaderPrepPolicy {
    static func capSatisfied(_ doneCapMiB: Int?, sourceCapMiB: Int) -> Bool {
        guard let doneCap = doneCapMiB else { return false }
        if doneCap == 0 { return true }
        return sourceCapMiB > 0 && doneCap >= sourceCapMiB
    }

    /// Whether the game's libraries are all prepared (either all libraries or up to the active MiB cap,
    /// read from `prepare.done`); a game with nothing to prepare counts as ready.
    static func isComplete(_ plan: ShaderPrepPlanState, sourceCapMiB: Int) -> Bool {
        if plan.nothing != nil || plan.total == 0 || plan.prepared >= plan.total { return true }
        return capSatisfied(plan.doneCapMiB, sourceCapMiB: sourceCapMiB)
    }

    /// Whether « Début du jeu » is prepared: a whole preparation covers it, else a run of that scope
    /// that finished (read from `prepare.start.done`, up to the active MiB cap like `isComplete`).
    static func isStartReady(_ plan: ShaderPrepPlanState, sourceCapMiB: Int) -> Bool {
        if isComplete(plan, sourceCapMiB: sourceCapMiB) {
            return plan.nothing == nil && plan.total > 0
        }
        guard plan.nothing == nil else { return false }
        return capSatisfied(plan.startDoneCapMiB, sourceCapMiB: sourceCapMiB)
    }

    /// « Début du jeu » when the plan has a `seen` group, else the whole plan. When « Début du jeu » is
    /// already prepared and the whole preparation is not, « Tout »: the sheet must not open on a disabled
    /// « Début du jeu prêt » button when there is more to do.
    static func defaultScope(_ plan: ShaderPrepPlanState?, sourceCapMiB: Int) -> ShaderPrepScope {
        guard let plan, plan.seen > 0 else { return .all }
        return isStartReady(plan, sourceCapMiB: sourceCapMiB) && !isComplete(plan, sourceCapMiB: sourceCapMiB) ? .all : .start
    }

    /// Whether tapping « Jouer » should warn the user that shaders are not prepared yet.
    /// Does not prompt once the full pack is complete, once « Début du jeu » is ready, or when at most
    /// 25 libraries remain.
    static func shouldPromptBeforePlay(_ plan: ShaderPrepPlanState, sourceCapMiB: Int) -> Bool {
        if isComplete(plan, sourceCapMiB: sourceCapMiB) || isStartReady(plan, sourceCapMiB: sourceCapMiB) {
            return false
        }
        return max(0, plan.total - plan.prepared) > 25
    }

    static func primaryAction(_ plan: ShaderPrepPlanState?, scope: ShaderPrepScope, sourceCapMiB: Int) -> ShaderPrepPrimaryAction {
        guard let plan, plan.nothing == nil, plan.total > 0 else { return .unavailable }
        if isComplete(plan, sourceCapMiB: sourceCapMiB) { return .complete }
        if scope == .start && isStartReady(plan, sourceCapMiB: sourceCapMiB) { return .startReady }
        if plan.prepared > 0 && plan.prepared < plan.total { return .resume }
        return .prepare
    }

    static func canStart(_ action: ShaderPrepPrimaryAction) -> Bool {
        action == .resume || action == .prepare
    }

    static func showReset(_ plan: ShaderPrepPlanState?, sourceCapMiB: Int) -> Bool {
        guard let plan else { return false }
        if plan.prepared > 0 { return true }
        return plan.nothing == nil && plan.total > 0
            && (isComplete(plan, sourceCapMiB: sourceCapMiB) || isStartReady(plan, sourceCapMiB: sourceCapMiB))
    }

    /// Whether the run iOS offers while the phone charges starts now.  Not from « chaud » on (`ProcessInfo.ThermalState.serious`), whatever « Pause quand l'iPhone chauffe »
    /// says: nobody waits for it, and another charge will do.
    static func overnightMayStart(thermalRaw: Int) -> Bool { thermalRaw < 2 }

    /// A file of a picked `pso/` folder (`dm/gfx/tools/pso_offline.py`'s output): its name, its size, and for `prebuilt.tsv` its text.
    struct PsoImportEntry: Equatable {
        let name: String
        let size: Int
        let text: String?
    }

    /// Which files of a picked `pso/` folder are imported, and whether they make an offline archive the host uses (`DM_PSO_BUNDLE`,
    /// `profile.rs`: a `prebuilt.tsv` or at least one `.mtl4a`). An empty file is left out; `prebuilt.tsv` is kept only when it is the
    /// host's prebuild stamp (`pso_offline.py` `stamp`: a `chain\t<version>` row first, then `depth` and `pairs`).
    static func psoImportSelection(_ entries: [PsoImportEntry]) -> (names: [String], active: Bool) {
        let allowed: Set<String> = ["mtl4a", "keys", "tsv"]
        var names: [String] = []
        var active = false
        for e in entries {
            let ext = (e.name as NSString).pathExtension.lowercased()
            guard allowed.contains(ext), e.size > 0 else { continue }
            if e.name.lowercased() == "prebuilt.tsv" {
                guard isPrebuiltStamp(e.text ?? "") else { continue }
                active = true
            } else if ext == "mtl4a" {
                active = true
            }
            names.append(e.name)
        }
        return (names, active)
    }

    /// `prebuilt.tsv` as `pso_offline.py` writes it: its first non-comment row is `chain\t<version>`, and it has a `pairs` row.
    static func isPrebuiltStamp(_ text: String) -> Bool {
        let rows = text.split(whereSeparator: \.isNewline).map { $0.trimmingCharacters(in: .whitespaces) }
            .filter { !$0.isEmpty && !$0.hasPrefix("#") }
        guard let first = rows.first, first.hasPrefix("chain\t"), first.count > "chain\t".count else { return false }
        return rows.contains { $0.hasPrefix("pairs\t") }
    }
}

/// Snapshot of a game's local temporary GPU pipeline archive (`MTLBinaryArchive`: `pipelines-*.mtlarchive` / `layer-pipelines-*.mtlarchive`; Metal 4, the default for NVN
/// games: `pso_archive/*.mtl4a`).
struct GpuArchiveStatus: Equatable {
    var archivedPipelines = 0
    var archiveBytes: Int64 = 0
    var archiveFiles = 0
    var staleOS = false
    var userPipelines = 0
    var hasSeedManifest = false
    var armed = false

    var canPrecompile: Bool { userPipelines > 0 || hasSeedManifest }
}

/// Inspects a game's temporary GPU binary archive and manages the one-shot full pre-compile arming
/// (`DM_PSO_PREPARE_PERCENT=100`, `DM_PSO_USER_FIRST=1`, `DM_PSO_BINARY_ARCHIVE=1`) consumed on the next launch.
enum GpuArchivePrepLogic {
    static let markerFileName = "gpu_archive_precompile.flag"

    /// The Metal 4 archive's folder beside `pso_user.tsv` (`nvn_mtl.m`): `<seq>-<pipelines>.mtl4a` and `p<seq>.mtl4a`, an index beside each (`.keys`), what was prebuilt.
    static let metal4Folder = "pso_archive"

    /// How many pipelines a `.mtl4a` file holds: its name says it, else its index does (`arch_keys_write`: 8 bytes of magic, « complete », the count, both 32 bits).  0: unknown.
    static func metal4Pipelines(_ name: String, in dir: URL) -> Int {
        let stem = (name as NSString).deletingPathExtension
        if let dash = stem.lastIndex(of: "-"), let n = Int(stem[stem.index(after: dash)...]), n > 0 { return n }
        guard let h = try? FileHandle(forReadingFrom: dir.appendingPathComponent(stem + ".keys")) else { return 0 }
        defer { try? h.close() }
        guard let head = try? h.read(upToCount: 16), head.count == 16, head.prefix(7) == Data("DMPSOIX".utf8) else { return 0 }
        return head.suffix(4).reversed().reduce(0) { $0 << 8 | Int($1) }
    }

    private static func isArchivePayload(_ name: String) -> Bool {
        (name.hasPrefix("pipelines-") || name.hasPrefix("layer-pipelines-")) && name.hasSuffix(".mtlarchive")
    }

    private static func isArchiveArtifact(_ name: String) -> Bool {
        if name == "pso_tail.tsv" { return true }
        guard name.hasPrefix("pipelines-") || name.hasPrefix("layer-pipelines-") else { return false }
        return name.hasSuffix(".mtlarchive")
            || name.hasSuffix(".mtlarchive.hdr")
            || name.hasSuffix(".mtlarchive.tmp")
            || name.hasSuffix(".mtlarchive.fail")
    }

    /// Counts pipeline rows (`R\t`, `C\t`, `M\t`) in `pso_user.tsv`.
    static func countUserPipelines(at url: URL) -> Int {
        guard let text = try? String(contentsOf: url, encoding: .utf8) else { return 0 }
        var count = 0
        text.enumerateLines { line, _ in
            guard line.count >= 2 else { return }
            let first = line.first
            let second = line[line.index(after: line.startIndex)]
            if second == "\t" && (first == "R" || first == "C" || first == "M") {
                count += 1
            }
        }
        return count
    }

    /// Reads the game's archive status from `gameDir` and optional `manifestDirs` (`pso_manifest.tsv[.gz]`).
    static func inspect(
        gameDir: URL,
        manifestDirs: [URL] = [],
        currentOS: String = ProcessInfo.processInfo.operatingSystemVersionString
    ) -> GpuArchiveStatus {
        let fm = FileManager.default
        var status = GpuArchiveStatus()
        status.armed = fm.fileExists(atPath: gameDir.appendingPathComponent(markerFileName).path)
        status.userPipelines = countUserPipelines(at: gameDir.appendingPathComponent("pso_user.tsv"))

        let searchDirs = [gameDir] + manifestDirs
        for dir in searchDirs {
            if fm.fileExists(atPath: dir.appendingPathComponent("pso_manifest.tsv").path)
                || fm.fileExists(atPath: dir.appendingPathComponent("pso_manifest.tsv.gz").path) {
                status.hasSeedManifest = true
                break
            }
        }

        let entries = (try? fm.contentsOfDirectory(atPath: gameDir.path)) ?? []
        for name in entries where isArchivePayload(name) {
            let fileURL = gameDir.appendingPathComponent(name)
            let size = ((try? fm.attributesOfItem(atPath: fileURL.path)[.size]) as? NSNumber)?.int64Value ?? 0
            status.archiveFiles += 1
            status.archiveBytes += size

            let hdrURL = gameDir.appendingPathComponent(name + ".hdr")
            if let hdr = try? String(contentsOf: hdrURL, encoding: .utf8) {
                for line in hdr.split(separator: "\n") {
                    if line.hasPrefix("pipelines="), let n = Int(line.dropFirst(10)) {
                        status.archivedPipelines += max(0, n)
                    } else if line.hasPrefix("os=") {
                        let osVal = String(line.dropFirst(3))
                        if !currentOS.isEmpty && !osVal.hasPrefix(currentOS) {
                            status.staleOS = true
                        }
                    }
                }
            }
        }
        let metal4 = gameDir.appendingPathComponent(metal4Folder, isDirectory: true)
        for name in (try? fm.contentsOfDirectory(atPath: metal4.path)) ?? [] where name.hasSuffix(".mtl4a") {
            status.archiveFiles += 1
            status.archiveBytes += ((try? fm.attributesOfItem(atPath: metal4.appendingPathComponent(name).path)[.size]) as? NSNumber)?.int64Value ?? 0
            status.archivedPipelines += metal4Pipelines(name, in: metal4)
        }
        return status
    }

    /// Removes all `.mtlarchive`, `.hdr`, `.tmp`, `.fail`, and `pso_tail.tsv` files in `gameDir`, and the Metal 4 archive's folder (the engine makes it again).
    /// `metal4` false leaves that one: after an iOS update the engine itself drops the files it cannot open any more.
    @discardableResult
    static func clearArchives(gameDir: URL, metal4: Bool = true) -> Int {
        let fm = FileManager.default
        let entries = (try? fm.contentsOfDirectory(atPath: gameDir.path)) ?? []
        var removed = 0
        for name in entries where isArchiveArtifact(name) {
            if (try? fm.removeItem(at: gameDir.appendingPathComponent(name))) != nil {
                removed += 1
            }
        }
        if metal4 {
            let dir = gameDir.appendingPathComponent(metal4Folder, isDirectory: true)
            let files = (try? fm.contentsOfDirectory(atPath: dir.path))?.count ?? 0
            if (try? fm.removeItem(at: dir)) != nil { removed += files }
        }
        return removed
    }

    /// Arms a one-shot full GPU archive pre-compile for the next launch of this game.
    @discardableResult
    static func armPrecompile(gameDir: URL, clearExisting: Bool = false) -> Bool {
        if clearExisting { clearArchives(gameDir: gameDir, metal4: false) }
        let marker = gameDir.appendingPathComponent(markerFileName)
        do {
            try FileManager.default.createDirectory(at: gameDir, withIntermediateDirectories: true)
            try "1\n".write(to: marker, atomically: true, encoding: .utf8)
            return true
        } catch {
            return false
        }
    }

    /// Cancels a previously armed one-shot GPU archive pre-compile.
    static func cancelPrecompile(gameDir: URL) {
        try? FileManager.default.removeItem(at: gameDir.appendingPathComponent(markerFileName))
    }

    /// Consumes the one-shot marker on game boot and returns the engine environment overrides, or empty when not armed.
    static func consumeArmedPrecompile(gameDir: URL) -> [(String, String)] {
        let env = armedPrecompile(gameDir: gameDir)
        if !env.isEmpty { cancelPrecompile(gameDir: gameDir) }
        return env
    }

    /// The same overrides, the marker left in place: a launch that can still be refused removes it (`cancelPrecompile`) once it is sure to boot.
    static func armedPrecompile(gameDir: URL) -> [(String, String)] {
        guard FileManager.default.fileExists(atPath: gameDir.appendingPathComponent(markerFileName).path) else { return [] }
        return [
            ("DM_PSO_PREPARE_PERCENT", "100"),
            ("DM_PSO_USER_FIRST", "1"),
            ("DM_PSO_BINARY_ARCHIVE", "1"),
        ]
    }
}
