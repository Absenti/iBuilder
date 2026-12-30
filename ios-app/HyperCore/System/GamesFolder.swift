import Foundation
import UIKit

/// `Documents/Games/`: the zero-copy door that works with every certificate.
///
/// The picker in `asCopy: false` is refused outright when the signature is misaligned (FlareStore's
/// explicit profile), so the folder is not a fallback — it is the primary path.  A file dropped here
/// belongs to the app already: no security scope, no bookmark, no copy.
@MainActor
final class GamesFolder: ObservableObject {
    static let shared = GamesFolder()

    @Published private(set) var files: [URL] = []
    /// Paused while a game is actively playing so the 2 s timer does not wake the CPU mid-frame.
    var pollingPaused = false

    private var pollTask: Task<Void, Never>?
    private var scanInFlight = false

    nonisolated static let kinds: Set<String> = ["nsp", "xci", "nsz", "xcz", "ncz", "ibz", "nup"]

    /// The file being made usable (`Engine.importNormalize`) and how far it is, 0...1; nil when nothing runs.
    @Published private(set) var preparing: String?
    @Published private(set) var preparingFraction = 0.0
    /// The last file that could not be made usable, with the reason (the Diagnostic log has it too).
    @Published private(set) var preparingFailure: String?
    /// A file made usable but that is not a whole game on its own (a bare `.ncz` wrapped into a `.nsz`): the name of the made file.
    @Published private(set) var preparingNotice: String?
    /// Where the other files of the archives unpacked went, or why an archive stayed: one sentence a line, until dismissed.
    @Published private(set) var othersNotice: String?
    /// "name|folder" of what was already looked at: a file is handled once per state of the folder, a failure is not retried in a
    /// loop, but it is once the folder changes (the volume that was missing has arrived).
    private var looked: Set<String> = []
    /// "name|size|mtime" of cancelled sources: a cancel is not undone by the next scan, while a source that itself
    /// changes is tried again.
    private var skippedSources: Set<String> = []
    /// "name|size|mtime" of the archives whose game came out but not all of their other files: they stay, and are not unpacked again.  On the disk (`keptKey`):
    /// `looked` is gone with the app, and the next launch would make `Game (2).nsp`.
    private static let keptKey = "games.keptArchives"
    private var keptArchives = Set(UserDefaults.standard.stringArray(forKey: keptKey) ?? []) {
        didSet { UserDefaults.standard.set(Array(keptArchives), forKey: Self.keptKey) }
    }
    /// Snapshot of loose-NCA folder entries taken right before running `importNormalize`, so we only delete
    /// the folder if its exact files/sizes/mtimes are still unchanged after packing.
    private var runningDirSnapshot: [String: (Int64, TimeInterval)]?
    /// The whole folder at the previous scan ("name|size|date" of every file, the parts inside a split folder included).
    private var lastFolder = ""
    /// A preparation runs (the banner only shows once it reports progress: a file that needs nothing does not flash it).
    private var running: String?
    /// Resolved path of the file currently being normalized (set before the first progress callback so deletes can see it immediately).
    @Published private(set) var runningPath: String?
    /// Detached normalization task, awaited by `cancelPreparingAndWait(forPath:)`.
    private var prepareTask: Task<Void, Never>?
    /// Source fingerprint ("name|size|mtime") of the currently running item.
    private var runningSourceKey: String?
    /// Read by the core between blocks: 1 stops the preparation that runs.
    private var cancelFlag: UnsafeMutablePointer<Int32>?
    /// Keeps the screen awake and holds background grace while a multi-GB unpack/conversion runs (C2-G-2.6).
    private var preparingJob: LongJob?
    /// A source already converted that a build still reads: removed at the first scan after it.  On the disk too (`heldKey`): an app closed meanwhile
    /// would convert it again, and fail on the file already made.
    private struct Held: Codable {
        struct File: Codable { var path: String; var size: Int64; var date: TimeInterval; var isFolder: Bool }   // `path`: under the games folder
        var files: [File]
        var folder: [String: File]?
        var made: [String]?   // what it was converted to: the source stays when one of them is missing
        var target: String?
    }
    private static let heldKey = "games.heldSources"
    private var heldSources: [Held] = (UserDefaults.standard.data(forKey: heldKey)).flatMap { try? JSONDecoder().decode([Held].self, from: $0) } ?? [] {
        didSet {
            if heldSources.isEmpty { UserDefaults.standard.removeObject(forKey: Self.heldKey) }
            else { UserDefaults.standard.set(try? JSONEncoder().encode(heldSources), forKey: Self.heldKey) }
        }
    }
    /// The files the build under way or paused in this session reads (`ChainRunner.inputNames`), before `gameapp.config` and the build's marker say so; nil when there is none.
    var sessionInputs: (() -> Set<String>?)?
    /// A file was replaced by another one (`old name, new name`): the build queue names its games by file.
    var onReplaced: ((String, String, Bool) -> Void)?   // old name, new name, the old file is gone

    var url: URL { Engine.gamesRootDir }

    /// Created at launch with a placeholder so the folder shows up in the Files app before the user
    /// has dropped anything (an empty folder is not always listed).
    func prepare() {
        let fm = FileManager.default
        try? fm.createDirectory(at: url, withIntermediateDirectories: true)
        let placeholder = url.appendingPathComponent(".placeholder")
        if !fm.fileExists(atPath: placeholder.path) {
            try? Data("dépose ici un .nup / .nsp / .xci / .nsz : il apparaîtra dans la Bibliothèque, sans copie et sans sélecteur.\n".utf8)
                .write(to: placeholder)
        }
        adoptLegacyFolder()
        scan()
        startPolling()
    }

    /// Picks a free destination URL inside `dir`, inserting ` (n)` before split/multi-volume suffixes
    /// (`.nsp.00`, `.7z.001`, `.part2.rar`) and omitting any dot when there is no extension.
    nonisolated static func uniqueCollisionURL(in dir: URL, for name: String, startingAt: Int = 2) -> URL {
        let fm = FileManager.default
        if startingAt <= 2 {
            let direct = dir.appendingPathComponent(name)
            if !fm.fileExists(atPath: direct.path) { return direct }
        }

        let (base, suffix) = splitStemAndSuffix(name)
        var n = max(2, startingAt)
        while true {
            let candidate = suffix.isEmpty ? "\(base) (\(n))" : "\(base) (\(n))\(suffix)"
            let url = dir.appendingPathComponent(candidate)
            if !fm.fileExists(atPath: url.path) { return url }
            n += 1
        }
    }

    nonisolated private static func splitStemAndSuffix(_ name: String) -> (String, String) {
        let ns = name as NSString
        let ext = ns.pathExtension
        if ext.isEmpty { return (name, "") }
        let stem = ns.deletingPathExtension
        let prevExt = (stem as NSString).pathExtension
        let extLower = ext.lowercased()
        let prevLower = prevExt.lowercased()
        let doubleExts: Set<String> = ["nsp", "xci", "nsz", "xcz", "7z", "zip"]
        // Split dumps (`Game.nsp.00`, `Game.7z.001`) or multi-volume RAR (`Game.part2.rar`).
        if !prevExt.isEmpty && (
            (doubleExts.contains(prevLower) && extLower.allSatisfy(\.isNumber))
            || (extLower == "rar" && prevLower.hasPrefix("part") && prevLower.dropFirst(4).allSatisfy(\.isNumber) && prevLower.count > 4)
        ) {
            let base = (stem as NSString).deletingPathExtension
            return (base, ".\(prevExt).\(ext)")
        }
        return (stem, ".\(ext)")
    }

    /// A build of the day created `Documents/Jeux/`; its drops are moved into the single folder and
    /// the empty shell is removed only once nothing remains in it.
    private func adoptLegacyFolder() {
        let legacy = Engine.documents.appendingPathComponent("Jeux", isDirectory: true)
        let fm = FileManager.default
        guard fm.fileExists(atPath: legacy.path),
              legacy.resolvingSymlinksInPath().standardizedFileURL != url.resolvingSymlinksInPath().standardizedFileURL else { return }
        let items = (try? fm.contentsOfDirectory(at: legacy, includingPropertiesForKeys: nil)) ?? []
        for item in items where !item.lastPathComponent.hasPrefix(".") {
            let dest = Self.uniqueCollisionURL(in: url, for: item.lastPathComponent)
            try? fm.moveItem(at: item, to: dest)
        }
        let remaining = ((try? fm.contentsOfDirectory(at: legacy, includingPropertiesForKeys: nil)) ?? [])
            .filter { !$0.lastPathComponent.hasPrefix(".") }
        if remaining.isEmpty {
            try? fm.removeItem(at: legacy)
        } else {
            RunJournal.app("migration Documents/Jeux incomplète (\(remaining.count) élément(s) restant(s)) : dossier conservé")
        }
    }

    private struct CandidateInfo: Sendable {
        let url: URL
        let name: String
        let sourceKey: String
        let dirSnapshot: [String: (Int64, TimeInterval)]?
    }

    private struct ScanSnapshot: Sendable {
        let nextFiles: [URL]
        let folderFingerprint: String
        let newestDate: Date
        let candidates: [CandidateInfo]
    }

    func scan() {
        guard !scanInFlight else { return }
        scanInFlight = true
        let root = url
        Task.detached(priority: .utility) {
            let fm = FileManager.default
            // C2-G-1.27a: move `.xcz` dropped at Documents/ or Documents/imports/ into Documents/games/ so it gets converted to .nsz.
            Self.adoptRootXcz(into: root, fm: fm)
            let keys: [URLResourceKey] = [.fileSizeKey, .isDirectoryKey, .contentModificationDateKey]
            let keySet = Set(keys)
            let found = (try? fm.contentsOfDirectory(at: root, includingPropertiesForKeys: keys, options: [.skipsHiddenFiles])) ?? []
            var nextFiles: [URL] = []
            var lines: [String] = []
            var newest = Date.distantPast
            var candidates: [CandidateInfo] = []
            for item in found {
                let vals = try? item.resourceValues(forKeys: keySet)
                let isDir = vals?.isDirectory ?? false
                let name = item.lastPathComponent
                let isDumpDir = isDir && DumpFolderLogic.isDumpFolder(item)
                if (!isDir && Self.kinds.contains(item.pathExtension.lowercased())) || isDumpDir {
                    nextFiles.append(item)
                }
                let isLooseNca = isDir && !isDumpDir && Self.isLooseNcaFolder(item)
                let wanted = !isDumpDir && (Self.mayNeedPreparing(name, isDirectory: isDir) || isLooseNca)
                var entries: [(String, URLResourceValues?)] = [(name, vals)]
                if isDir, wanted {
                    let inner = (try? fm.contentsOfDirectory(at: item, includingPropertiesForKeys: keys, options: [.skipsHiddenFiles])) ?? []
                    entries += inner.map { ("\(name)/\($0.lastPathComponent)", try? $0.resourceValues(forKeys: keySet)) }
                }
                for (n, v) in entries {
                    let date = v?.contentModificationDate ?? .distantPast
                    newest = max(newest, date)
                    lines.append("\(n)|\(v?.fileSize ?? 0)|\(date.timeIntervalSince1970)")
                }
                if wanted {
                    let sz = vals?.fileSize ?? 0
                    let mt = vals?.contentModificationDate?.timeIntervalSince1970 ?? 0
                    let dirSnap = isLooseNca ? Self.directorySnapshot(item) : nil
                    candidates.append(CandidateInfo(url: item, name: name, sourceKey: "\(name)|\(sz)|\(mt)", dirSnapshot: dirSnap))
                }
            }
            nextFiles.sort { $0.lastPathComponent.localizedCaseInsensitiveCompare($1.lastPathComponent) == .orderedAscending }
            let snapshot = ScanSnapshot(
                nextFiles: nextFiles,
                folderFingerprint: lines.sorted().joined(separator: "\n"),
                newestDate: newest,
                candidates: candidates
            )
            await MainActor.run {
                self.scanInFlight = false
                if self.files != snapshot.nextFiles {
                    self.files = snapshot.nextFiles
                }
                self.prepareNext(snapshot)
            }
        }
    }

    // MARK: - Made usable once: an archive unpacked, a solid .nsz recut, a .xcz turned .nsz, a split dump joined

    /// What may need `Engine.importNormalize`, by name only (the core decides; a plain .nsz is looked at once and left as it is).
    nonisolated static func mayNeedPreparing(_ name: String, isDirectory: Bool) -> Bool {
        let lower = name.lowercased()
        let ext = (lower as NSString).pathExtension
        let stem = ((lower as NSString).deletingPathExtension as NSString).pathExtension
        let gameExts: Set<String> = ["nsp", "xci", "nsz", "xcz"]
        if isDirectory { return gameExts.contains(ext) }
        if ["zip", "7z", "rar", "nsz", "xcz", "ncz", "xc0", "ns0"].contains(ext) { return true }
        if ["00", "01", "000", "001"].contains(ext) { return gameExts.contains(stem) || stem == "7z" || stem == "zip" }
        return false
    }

    /// A folder holding **only** loose `.nca`/`.ncz` (plus `.tik`/`.cert`/`.xml`) that `repack` packs into a `.nsp`/`.nsz`.
    /// The whole folder is removed once packed, so a built `<TitleID>/` folder or one with anything else in it is never taken
    /// (same rule as `nca_dir_files` in the core).
    nonisolated static func isLooseNcaFolder(_ dir: URL) -> Bool {
        if dir.pathExtension.lowercased() == "part" { return false }
        let fm = FileManager.default
        let items = (try? fm.contentsOfDirectory(at: dir, includingPropertiesForKeys: [.isRegularFileKey], options: [.skipsHiddenFiles])) ?? []
        var hasNca = false
        for item in items {
            guard (try? item.resourceValues(forKeys: [.isRegularFileKey]).isRegularFile) == true else { return false }
            switch item.pathExtension.lowercased() {
            case "nca", "ncz": hasNca = true
            case "tik", "cert", "xml": break
            default: return false
            }
        }
        return hasNca
    }

    /// One at a time, off the main thread, and only once the **whole folder** has held still: same files, sizes and dates as at the
    /// previous scan (2 s) and nothing written in the last 10 s.  All directory inspection is already done in `scan()` off the main thread.
    private func prepareNext(_ snapshot: ScanSnapshot) {
        let folder = snapshot.folderFingerprint
        defer { lastFolder = folder }
        if !heldSources.isEmpty {
            let inputs = buildInputs()
            let over = heldSources.filter { !Self.isInput(heldPaths($0), inputs) }
            if !over.isEmpty {
                heldSources.removeAll { Self.isInput(heldPaths($0), inputs) == false }
                for h in over { removeHeld(h) }
                return   // this listing names the ones just removed
            }
            // those still there are inputs: not converted again below
        }
        // a date in the future is no write under way: a dump copied from a machine whose clock was ahead would stop every preparation
        guard running == nil, folder == lastFolder, abs(snapshot.newestDate.timeIntervalSinceNow) > 10 else { return }
        // a kept archive is forgotten once no file of its name is there: the same one put back later is unpacked
        let there = keptArchives.filter { key in
            let name = key.split(separator: "|", omittingEmptySubsequences: false).dropLast(2).joined(separator: "|")
            return FileManager.default.fileExists(atPath: url.appendingPathComponent(name).path)
        }
        if there.count != keptArchives.count { keptArchives = there }
        let state = folder.hashValue
        let open = snapshot.candidates.filter { !looked.contains("\($0.name)|\(state)") && !skippedSources.contains($0.sourceKey) && !keptArchives.contains($0.sourceKey) }
        guard !open.isEmpty else { return }
        let inputs = buildInputs()   // a file a build reads (or will read again when resumed) waits
        guard let candidate = open.first(where: { !Self.isInput([$0.url.path], inputs) }) else { return }
        let name = candidate.name
        looked.insert("\(name)|\(state)")
        running = name
        runningSourceKey = candidate.sourceKey
        runningDirSnapshot = candidate.dirSnapshot
        let flag = UnsafeMutablePointer<Int32>.allocate(capacity: 1)
        flag.initialize(to: 0)
        cancelFlag = flag
        let flagBits = Int(bitPattern: flag)
        let path = candidate.url.path
        runningPath = candidate.url.resolvingSymlinksInPath().standardizedFileURL.path
        let task = Task.detached(priority: .utility) {
            let result = Engine.importNormalize(path: path, cancel: UnsafeMutablePointer<Int32>(bitPattern: flagBits)) { f in
                Task { @MainActor in GamesFolder.shared.progressed(name, f) }
            }
            await MainActor.run { GamesFolder.shared.prepared(name, result) }
        }
        prepareTask = task
    }

    /// Moves regular `.xcz` files dropped in `Documents/` or `Documents/imports/` into `Documents/games/`
    /// so `GamesFolder` normalizes them to `.nsz` instead of leaving them invisible (C2-G-1.27a).
    nonisolated static func adoptRootXcz(into gamesDir: URL, fm: FileManager = .default) {
        let sources = [Engine.documents, Engine.importsDir]
        let gamesStd = gamesDir.resolvingSymlinksInPath().standardizedFileURL.path
        for dir in sources where dir.resolvingSymlinksInPath().standardizedFileURL.path != gamesStd {
            guard let entries = try? fm.contentsOfDirectory(
                at: dir,
                includingPropertiesForKeys: [.isRegularFileKey, .isSymbolicLinkKey],
                options: [.skipsHiddenFiles]
            ) else { continue }
            for item in entries where item.pathExtension.lowercased() == "xcz" {
                let vals = try? item.resourceValues(forKeys: [.isRegularFileKey, .isSymbolicLinkKey])
                guard vals?.isRegularFile == true, vals?.isSymbolicLink != true else { continue }
                try? fm.createDirectory(at: gamesDir, withIntermediateDirectories: true)
                let dest = uniqueCollisionURL(in: gamesDir, for: item.lastPathComponent)
                try? fm.moveItem(at: item, to: dest)
            }
        }
    }

    /// Work has started on `name`: the banner shows (a file that needs nothing reports no progress and never shows it).
    private func progressed(_ name: String, _ fraction: Double) {
        guard running == name else { return }
        if preparingJob == nil { preparingJob = LongJob("games-prepare") }
        preparing = name
        preparingFraction = fraction
    }

    /// The banner's Annuler: the core stops between blocks, removes what it was writing and leaves the sources as they were.
    func cancelPreparing() {
        if let cancelFlag { hc_atomic_store_i32(cancelFlag, 1) }
    }

    /// True while `Engine.importNormalize` is running for the file at `path`
    /// (checks `runningPath`, not just `preparing`, which stays nil until the first progress callback).
    func isPreparing(path: String) -> Bool {
        guard let runningPath else { return false }
        let target = URL(fileURLWithPath: path).resolvingSymlinksInPath().standardizedFileURL.path
        return target == runningPath
    }

    /// Cancels normalization of `path` (if currently running) and waits until `importNormalize` and `prepared(...)` finish.
    func cancelPreparingAndWait(forPath path: String) async {
        guard isPreparing(path: path), let task = prepareTask else { return }
        cancelPreparing()
        await task.value
    }

    nonisolated private static func directorySnapshot(_ dir: URL) -> [String: (Int64, TimeInterval)] {
        let fm = FileManager.default
        let items = (try? fm.contentsOfDirectory(at: dir, includingPropertiesForKeys: [.fileSizeKey, .contentModificationDateKey], options: [.skipsHiddenFiles])) ?? []
        var snap: [String: (Int64, TimeInterval)] = [:]
        for it in items {
            let v = try? it.resourceValues(forKeys: [.fileSizeKey, .contentModificationDateKey])
            snap[it.lastPathComponent] = (Int64(v?.fileSize ?? 0), v?.contentModificationDate?.timeIntervalSince1970 ?? 0)
        }
        return snap
    }

    /// The files the build under way, paused or killed by iOS reads (names of gameapp.config); empty when there is none.
    private func buildInputs() -> Set<String> {
        let session = sessionInputs?()
        let fm = FileManager.default
        var out = session ?? []
        // the notes of a killed or paused build name its file even when gameapp.config was written again without it (a re-assembly)
        for note in [ResumeBuild.killedURL] + ResumeBuild.continueURLs {
            guard let text = try? String(contentsOf: note, encoding: .utf8) else { continue }
            for line in text.split(whereSeparator: \.isNewline) where line.hasPrefix("game=") {
                let name = line.dropFirst(5).trimmingCharacters(in: .whitespaces)
                if !name.isEmpty { out.insert((name as NSString).lastPathComponent.lowercased()) }
            }
        }
        guard session != nil || RunJournal.running || fm.fileExists(atPath: ResumeBuild.killedURL.path)
                || fm.fileExists(atPath: Engine.documents.appendingPathComponent("gameapp.continue").path) || BuildSlots.pausedOwner() != nil,
              let data = try? Data(contentsOf: Engine.documents.appendingPathComponent("gameapp.config")) else { return out }
        for line in String(decoding: data, as: UTF8.self).split(whereSeparator: \.isNewline) {
            guard let eq = line.firstIndex(of: "="), ["game", "nsp_update", "nsp_dlc"].contains(line[..<eq].trimmingCharacters(in: .whitespaces)) else { continue }
            for part in line[line.index(after: eq)...].split(separator: "|") {
                out.insert((part.trimmingCharacters(in: .whitespaces) as NSString).lastPathComponent.lowercased())
            }
        }
        return out
    }

    private static func isInput(_ sources: [String], _ inputs: Set<String>) -> Bool {
        !inputs.isEmpty && sources.contains { p in
            let n = p as NSString
            return inputs.contains(n.lastPathComponent.lowercased()) || inputs.contains((n.deletingLastPathComponent as NSString).lastPathComponent.lowercased())
        }
    }

    private func heldPaths(_ h: Held) -> [String] { h.files.map { url.appendingPathComponent($0.path).path } }

    /// Under the games folder when it is there (the container's own path changes with an update).
    private func relative(_ file: String) -> String {
        let root = url.resolvingSymlinksInPath().standardizedFileURL.path + "/"
        let path = URL(fileURLWithPath: file).resolvingSymlinksInPath().standardizedFileURL.path
        return path.hasPrefix(root) ? String(path.dropFirst(root.count)) : path
    }

    /// The file `relative` noted.
    private func noted(_ path: String) -> URL { path.hasPrefix("/") ? URL(fileURLWithPath: path) : url.appendingPathComponent(path) }

    /// Notes `sources` for later; what is outside the games folder is not ours to remove.
    private func hold(_ sources: [String], dirSnap: [String: (Int64, TimeInterval)]?, made: [String], target: String?) {
        let root = url.resolvingSymlinksInPath().standardizedFileURL.path + "/"
        let files = sources.compactMap { source -> Held.File? in
            let u = URL(fileURLWithPath: source)
            let path = u.resolvingSymlinksInPath().standardizedFileURL.path
            guard path.hasPrefix(root), let v = try? u.resourceValues(forKeys: [.fileSizeKey, .contentModificationDateKey, .isDirectoryKey]) else { return nil }
            return Held.File(path: String(path.dropFirst(root.count)), size: Int64(v.fileSize ?? 0),
                             date: v.contentModificationDate?.timeIntervalSince1970 ?? 0, isFolder: v.isDirectory == true)
        }
        guard !files.isEmpty else { return }
        let folder = dirSnap.map { $0.reduce(into: [String: Held.File]()) { $0[$1.key] = Held.File(path: $1.key, size: $1.value.0, date: $1.value.1, isFolder: false) } }
        heldSources.append(Held(files: files, folder: folder, made: made.map(relative), target: target))
    }

    /// The build is over: its converted sources go, unless another file took the name meanwhile.
    private func removeHeld(_ h: Held) {
        // the converted file was deleted meanwhile (taken for a duplicate): the original is the only copy left
        let missing = (h.made ?? []).contains { !FileManager.default.fileExists(atPath: noted($0).path) }
        guard !missing else { return }
        let same = h.files.filter { f in
            guard let v = try? url.appendingPathComponent(f.path).resourceValues(forKeys: [.fileSizeKey, .contentModificationDateKey]) else { return false }
            return f.isFolder || (Int64(v.fileSize ?? 0) == f.size && v.contentModificationDate?.timeIntervalSince1970 == f.date)
        }
        removeSources(same.map { url.appendingPathComponent($0.path).path }, dirSnap: h.folder.map { $0.mapValues { ($0.size, $0.date) } })
        if let target = h.target {
            for f in same { replaced(url.appendingPathComponent(f.path).path, by: noted(h.made?.first ?? target)) }
        }
    }

    private func replaced(_ source: String, by target: URL) {
        let old = (source as NSString).lastPathComponent
        let gone = !FileManager.default.fileExists(atPath: source)
        // a built game's notes name the files it was given: the same one under its new name is no update and no DLC to add
        if gone { UpdateSelectionLogic.repointBuiltStamps(in: Engine.gamesDir, from: old, to: target) }
        onReplaced?(old, target.lastPathComponent, gone)
    }

    /// Only what is inside the games folder; a folder only while it holds what was converted.
    private func removeSources(_ sources: [String], dirSnap: [String: (Int64, TimeInterval)]?) {
        let fm = FileManager.default
        let rootPath = url.resolvingSymlinksInPath().standardizedFileURL.path
        for source in sources {
            let srcURL = URL(fileURLWithPath: source)
            let resolved = srcURL.resolvingSymlinksInPath().standardizedFileURL.path
            guard resolved != rootPath && resolved.hasPrefix(rootPath + "/") else { continue }
            if let snap = dirSnap, (try? srcURL.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true {
                let current = Self.directorySnapshot(srcURL)
                let unchanged = current.count == snap.count && snap.allSatisfy { k, v in
                    guard let cv = current[k] else { return false }
                    return cv.0 == v.0 && cv.1 == v.1
                }
                if unchanged {
                    for file in snap.keys {
                        try? fm.removeItem(at: srcURL.appendingPathComponent(file))
                    }
                    let left = ((try? fm.contentsOfDirectory(at: srcURL, includingPropertiesForKeys: nil)) ?? [])
                        .filter { $0.lastPathComponent != ".DS_Store" }
                    if left.isEmpty { try? fm.removeItem(at: srcURL) }
                }
            } else {
                try? fm.removeItem(at: srcURL)
            }
        }
    }

    private func prepared(_ name: String, _ result: Result<Engine.ImportNormalized, Engine.ImportNormalizeError>) {
        let srcKey = runningSourceKey
        let dirSnap = runningDirSnapshot
        preparing = nil
        running = nil
        runningPath = nil
        prepareTask = nil
        runningSourceKey = nil
        runningDirSnapshot = nil
        cancelFlag?.deallocate()
        cancelFlag = nil
        preparingJob?.end()
        preparingJob = nil
        switch result {
        case .success(let out) where out.made.isEmpty:
            break   // usable as it is
        case .success(let out):
            let made = out.made.map { ($0 as NSString).lastPathComponent }.joined(separator: ", ")
            if let why = out.kept {
                // the archive still holds the only copy of some of its files: it stays as it is
                if let srcKey { keptArchives.insert(srcKey) }
                tellOthers(String(localized: "Le jeu est sorti de \(name), mais pas tous ses autres fichiers : l'archive est gardée dans games. (\(why))"))
            } else {
                if out.made.count == 1 {
                    let target = URL(fileURLWithPath: out.made[0])
                    for source in out.sources {
                        Self.repointDLCLists(from: URL(fileURLWithPath: source), to: target)
                    }
                }
                // a held archive whose file was converted in its turn (unpacked, then recut) now stands on the new one
                let gone = Set(out.sources.map(relative))
                for i in heldSources.indices where !gone.isDisjoint(with: heldSources[i].made ?? []) {
                    heldSources[i].made = (heldSources[i].made ?? []).filter { !gone.contains($0) } + out.made.map(relative)
                    if heldSources[i].target != nil { heldSources[i].target = out.made.count == 1 ? made : nil }
                }
                if Self.isInput(out.sources, buildInputs()) {
                    hold(out.sources, dirSnap: dirSnap, made: out.made, target: out.made.count == 1 ? made : nil)
                } else {
                    removeSources(out.sources, dirSnap: dirSnap)
                }
                // after the removal: a paused build's place in the queue takes the new name only when the old file is gone
                if out.made.count == 1 { for source in out.sources { replaced(source, by: URL(fileURLWithPath: out.made[0])) } }
                if let others = out.others {
                    let folder = (others as NSString).lastPathComponent
                    tellOthers(String(localized: "Les autres fichiers de \(name) sont rangés dans « Autres fichiers/\(folder) » (app Fichiers)."))
                }
            }
            preparingFailure = nil
            // a bare .ncz is one NCA: wrapped, it has no CNMT / other NCAs, so it cannot be built or played by itself
            if (name as NSString).pathExtension.lowercased() == "ncz" {
                preparingNotice = made
            }
            let after = out.kept.map { "archive gardée : \($0)" } ?? "source retirée"
            PickerLog.shared.add("import préparé : \(name) -> \(made) (\(after))")
            let others = out.others.map { ", autres fichiers : \(($0 as NSString).lastPathComponent)" } ?? ""
            RunJournal.app("import préparé : \(name) -> \(made)\(others)" + (out.kept.map { " (archive gardée : \($0))" } ?? ""))
            scan()
        case .failure(.cancelled):
            if let srcKey { skippedSources.insert(srcKey) }
            PickerLog.shared.add("import interrompu : \(name)")
        case .failure(.failed(let why)):
            // not in `skippedSources`: unpack/repack leave the folder as it was, so `looked` already stops a loop, and a
            // first volume tried before the missing one arrived must be retried once the folder changes
            preparingFailure = "\(name) : \(why)"
            PickerLog.shared.add("import impossible : \(name) : \(why)")
            RunJournal.app("import impossible : \(name) : \(why)")
        }
    }

    func clearPreparingFailure() { preparingFailure = nil }
    func clearPreparingNotice() { preparingNotice = nil }
    func clearOthersNotice() { othersNotice = nil }

    private func tellOthers(_ sentence: String) {
        othersNotice = [othersNotice, sentence].compactMap { $0 }.joined(separator: "\n")
    }

    /// A DLC attached by hand is named by its path in `<TITLE ID>/dlc.list`: the made file takes the place of the one it replaces.
    private static func repointDLCLists(from old: URL, to new: URL) {
        let oldStored = DLCStore.stored(path: old)
        let dirs = (try? FileManager.default.contentsOfDirectory(at: Engine.gamesDir, includingPropertiesForKeys: nil)) ?? []
        for dir in dirs {
            let id = dir.lastPathComponent
            guard DLCStore.listExists(id), DLCStore.stored(id).contains(oldStored) else { continue }
            // the old line goes only once the new one is written (disk full): the DLC would leave the list without a word
            guard DLCStore.add(id, file: new) else {
                RunJournal.app("dlc.list de \(id) non écrit : \(new.lastPathComponent) n'y remplace pas \(old.lastPathComponent)")
                continue
            }
            DLCStore.remove(id, stored: oldStored)
        }
    }

    /// The Files app opens the folder itself; the path is percent-encoded (spaces, accents).
    func openInFiles() {
        let path = url.path.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed) ?? url.path
        let root = URL(string: "shareddocuments://")
        if let deep = URL(string: "shareddocuments://\(path)"), UIApplication.shared.canOpenURL(deep) {
            UIApplication.shared.open(deep) { ok in
                if !ok, let root {
                    UIApplication.shared.open(root)   // Files lands on "On My iPhone"; the folder is one tap away
                }
            }
        } else if let root {
            UIApplication.shared.open(root)   // Files lands on "On My iPhone"; the folder is one tap away
        }
    }

    /// A 2 s timer while the app is in the foreground.  A `DispatchSource` on the folder's
    /// descriptor would be cheaper, but closing it from a cancel handler while `open` may hand the
    /// same descriptor number back aborts libdispatch (measured twice, `BUG in libdispatch … 0x4`),
    /// and the app is only open for a few minutes at a time: the timer is the honest trade.
    private func startPolling() {
        pollTask?.cancel()
        pollTask = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: 2_000_000_000)
                guard let self else { return }
                if !self.pollingPaused && UIApplication.shared.applicationState == .active {
                    self.scan()
                }
            }
        }
    }
}

/// The copies iOS leaves behind: `Documents/Inbox/` (a share that was copied), our own
/// `tmp/import/<UUID>/` (a picker copy while it is being triaged) and the app's own files in tmp/ (`TempSweepLogic`).  Both can hold tens of gigabytes
/// after a crash or a Jetsam kill, so they are emptied at launch, before anything else.
@MainActor
enum TemporaryImportCleanup {
    static var tmpRoot: URL { Engine.documents.appendingPathComponent("tmp/import", isDirectory: true) }

    @discardableResult
    static func purgeStaleImports() -> Int {
        let fm = FileManager.default
        var freed = 0
        if let items = try? fm.contentsOfDirectory(at: tmpRoot, includingPropertiesForKeys: [.fileSizeKey]) {
            for item in items {
                let size = (try? item.resourceValues(forKeys: [.fileSizeKey]).fileSize).map(Int64.init) ?? 0
                if (try? fm.removeItem(at: item)) != nil { freed += Int(size) }
            }
        }
        // R8-A1: keep Inbox items for 7 days so a user who tapped "Plus tard" does not lose their dump the next day,
        // never delete an item whose modification date is unreadable, and never touch an item currently awaiting user choice.
        let inbox = Engine.documents.appendingPathComponent("Inbox", isDirectory: true)
        let pendingInbox = IncomingFileRouter.shared.pendingInbox?.standardizedFileURL
        let cutoff = Date().addingTimeInterval(-7 * 86_400)
        if let items = try? fm.contentsOfDirectory(at: inbox, includingPropertiesForKeys: [.fileSizeKey, .contentModificationDateKey, .addedToDirectoryDateKey]) {
            for item in items {
                if let pendingInbox, item.standardizedFileURL == pendingInbox { continue }
                // counted from its arrival: a copy keeps the date of an old dump, and this runs at launch before the file is offered
                let vals = try? item.resourceValues(forKeys: [.fileSizeKey, .contentModificationDateKey, .addedToDirectoryDateKey])
                guard let modified = vals?.contentModificationDate, let arrived = vals?.addedToDirectoryDate, max(modified, arrived) < cutoff else { continue }
                let size = vals?.fileSize.map(Int64.init) ?? 0
                if (try? fm.removeItem(at: item)) != nil { freed += Int(size) }
            }
        }
        // What the app put in tmp/ to share or read back once (TempSweepLogic: shader packs, log zips, packs, NAS downloads...), left there
        // when a share sheet was not finished or the app was killed.
        // C2-G-2.2: also empty `tmp/*-Inbox/` (asCopy picker copies) at launch without age test, since no picker is open at launch.
        let tmp = fm.temporaryDirectory
        if let items = try? fm.contentsOfDirectory(at: tmp, includingPropertiesForKeys: [.totalFileAllocatedSizeKey, .contentModificationDateKey, .isDirectoryKey]) {
            for item in items {
                let vals = try? item.resourceValues(forKeys: [.totalFileAllocatedSizeKey, .contentModificationDateKey, .isDirectoryKey])
                if item.lastPathComponent.hasSuffix("-Inbox"), vals?.isDirectory == true {
                    if let children = try? fm.contentsOfDirectory(at: item, includingPropertiesForKeys: [.totalFileAllocatedSizeKey]) {
                        for child in children {
                            let size = (try? child.resourceValues(forKeys: [.totalFileAllocatedSizeKey]).totalFileAllocatedSize) ?? 0
                            if (try? fm.removeItem(at: child)) != nil { freed += size }
                        }
                    }
                    continue
                }
                let age = Date().timeIntervalSince(vals?.contentModificationDate ?? .distantPast)
                guard TempSweepLogic.shouldRemove(name: item.lastPathComponent, age: age) else { continue }
                let size = vals?.totalFileAllocatedSize ?? 0
                if (try? fm.removeItem(at: item)) != nil { freed += size }
            }
        }
        // Orphaned `*.part` files/folders left in `Documents/games/` after a crash or Jetsam kill (no import runs at launch).
        let gamesDir = Engine.gamesRootDir
        if let items = try? fm.contentsOfDirectory(at: gamesDir, includingPropertiesForKeys: [.totalFileAllocatedSizeKey]) {
            for item in items where item.pathExtension.lowercased() == "part" {
                let size = (try? item.resourceValues(forKeys: [.totalFileAllocatedSizeKey]).totalFileAllocatedSize) ?? 0
                if (try? fm.removeItem(at: item)) != nil { freed += size }
            }
        }
        if freed > 0 {
            RunJournal.app("nettoyage au lancement : \(fileByteText(Int64(freed))) rendus (tmp/import, Inbox, tmp, games/.part)")
        }
        return freed
    }

    /// A picker copy lands in a temporary directory: move it (an APFS rename) into a folder we own
    /// before anything else touches it.
    static func adopt(_ url: URL) -> URL? {
        let fm = FileManager.default
        let box = tmpRoot.appendingPathComponent(UUID().uuidString, isDirectory: true)
        do {
            try fm.createDirectory(at: box, withIntermediateDirectories: true)
            let dest = box.appendingPathComponent(url.lastPathComponent)
            try fm.moveItem(at: url, to: dest)
            return dest
        } catch {
            PickerLog.shared.add("adoption impossible : \(error.localizedDescription)")
            return nil
        }
    }

    /// An adopted copy nobody wants: it goes, with the folder made for it.
    static func discard(_ adopted: URL) {
        let box = adopted.deletingLastPathComponent()
        guard box.deletingLastPathComponent().standardizedFileURL == tmpRoot.standardizedFileURL else { return }
        try? FileManager.default.removeItem(at: box)
    }

    /// The archive stays (DirectArchive reads the RomFS out of it while the game runs): a rename into
    /// `Documents/Games/`, with a suffix on a name collision.
    static func keepInGames(_ url: URL) -> URL? {
        let fm = FileManager.default
        try? fm.createDirectory(at: Engine.gamesRootDir, withIntermediateDirectories: true)
        let dest = GamesFolder.uniqueCollisionURL(in: Engine.gamesRootDir, for: url.lastPathComponent)
        do {
            try fm.moveItem(at: url, to: dest)
            return dest
        } catch {
            PickerLog.shared.add("déplacement vers Games impossible : \(error.localizedDescription)")
            return nil
        }
    }
}
