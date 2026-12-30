import Foundation

/// The player an IPA export makes of this app (docs/EXPORT-LIVECONTAINER.md).
///
/// An exported IPA is this app's own bundle with one game inside: `Frameworks/DmGameProbe.framework` (the game, loaded from
/// the bundle: every installer signs `Frameworks/`) and `ExportedGame/` (a manifest and the files the boot reads from
/// Documents).  This file is the player's half of that contract:
///
///   * `isPlayer`: the bundle carries `ExportedGame/manifest.tsv` (written by `ibuilder-export`, read as `KEY<TAB>value`);
///   * `frameworkURL`: where the boot finds the game (the bundle, not `Documents/DmGameProbe.framework`);
///   * the shader translator travels (`translates`): a shader the library lacks is translated while the game runs, as in iBuilderNX;
///   * an export « sans les shaders » (`shadersAbsent`, manifest `shaders absent`) carries no shader library: the player cannot make it whole
///     (the IPA has no `ExeFS/main` of the game), so it is given the `<id>.shaders.tar` the main app made (`installShaderPack`, or the file
///     dropped in Documents, which the boot unpacks by itself) and refuses to boot until a library is there (`shaderLibrary`);
///   * `installIfNeeded()`: at the launch, the game's small files go into Documents (the stamp, the profile, the game's
///     folder: never over the player's own, `ExportInstallLogic`, so settings stay), and the big ones (the rewritten modules, the shader
///     library, the game's files) are cloned there once per export (APFS clone: the same blocks, no second copy);
///   * a light export over an older one: the RomFS.img and the shader library already imported are compared with this export's (`romfsOutdated`,
///     `shaderPackOutdated`), and asked for again when they are another version's.
///
/// Nothing here runs in the app itself: with no manifest `isPlayer` is false and every call returns at once.
enum ExportedGame {
    static var root: URL { Bundle.main.bundleURL.appendingPathComponent("ExportedGame", isDirectory: true) }

    /// `KEY<TAB>value` rows of `ExportedGame/manifest.tsv`, or nil in the app itself.
    static let manifest: [String: String]? = {
        guard let text = try? String(contentsOf: root.appendingPathComponent("manifest.tsv"), encoding: .utf8) else { return nil }
        var out: [String: String] = [:]
        for line in text.split(separator: "\n") {
            let parts = line.split(separator: "\t", maxSplits: 1, omittingEmptySubsequences: false)
            if parts.count == 2 { out[String(parts[0])] = String(parts[1]) }
        }
        return out["title_id"] == nil ? nil : out
    }()

    /// A shader the library lacks can be translated during the game: always in iBuilderNX, in an exported app when its IPA carries the translator.
    static var translates: Bool { !isPlayer || ShaderBridge.frameworkPresent }

    static var isPlayer: Bool { manifest != nil }
    /// « Shaders OpenGL gardés d'une session à l'autre » (`shader_gl_capture`, the chain's crate::glcapture): the export carries the app's choice (manifest
    /// `gl_capture on`), which the player takes at its first launch unless it already chose; it changes it in its own Réglages (`PlayerSettingsSheet`).
    static let glCaptureKey = "shader_gl_capture"
    static var titleId: String? { manifest?["title_id"] }

    // MARK: « Sans les shaders »

    /// An export « sans RomFS.img » (`IBUILDER_EXPORT_NO_ROMFS`): no RomFS image or descriptor is shipped in the IPA.
    static var romfsAbsent: Bool { manifest?["romfs"] == "absent" }
    static var omittedRomfsBytes: Int64 { manifest?["romfs_omitted_bytes"].flatMap { Int64($0) } ?? 0 }

    /// Checks that `url` is a regular file starting with the 8-byte `DMROMFS1` full-image header.
    static func isValidFullRomfs(_ url: URL) -> Bool {
        var isDir: ObjCBool = false
        guard fm.fileExists(atPath: url.path, isDirectory: &isDir), !isDir.boolValue,
              let fh = try? FileHandle(forReadingFrom: url) else { return false }
        defer { try? fh.close() }
        guard let head = try? fh.read(upToCount: 8) else { return false }
        return head == Data("DMROMFS1".utf8)
    }

    /// A full image, and the one this export was made with (its size): the files of another version of the game with this one's code would not play.
    static func isThisRomfs(_ url: URL) -> Bool {
        let size = (try? fm.attributesOfItem(atPath: url.path)[.size] as? NSNumber)?.int64Value ?? 0
        return isValidFullRomfs(url) && ExportInstallLogic.romfsFits(size: size, expected: omittedRomfsBytes)
    }

    private static var romfsImage: URL { Engine.documents.appendingPathComponent("extract/RomFS.img") }

    /// The RomFS.img in place is the one of another version of the game (imported for an earlier export).
    static var romfsOutdated: Bool { romfsAbsent && isValidFullRomfs(romfsImage) && !isThisRomfs(romfsImage) }

    static var romfsOutdatedText: String {
        String(localized: "Ce RomFS.img n'est pas celui de cette version du jeu : importe celui qui a été écrit avec cet export.")
    }

    /// Ensures `Documents/extract/RomFS.img` is this export's full `DMROMFS1` image; if dropped at `Documents/RomFS.img`, moves it into `Documents/extract/RomFS.img`.
    static func ensureRomfsInPlace() -> Bool {
        let target = romfsImage
        if isThisRomfs(target) { return true }
        let rootCandidates = ["RomFS.img", "romfs.img"]
        for name in rootCandidates {
            let candidate = Engine.documents.appendingPathComponent(name)
            if isThisRomfs(candidate) {
                try? fm.createDirectory(at: target.deletingLastPathComponent(), withIntermediateDirectories: true)
                // swapped in one step: what was there is only dropped once the new image is in place
                let moved = fm.fileExists(atPath: target.path)
                    ? (try? fm.replaceItemAt(target, withItemAt: candidate)) != nil
                    : (try? fm.moveItem(at: candidate, to: target)) != nil
                if moved {
                    try? fm.removeItem(at: Engine.documents.appendingPathComponent("extract/RomFS.img.src"))
                    RunJournal.app("export : RomFS.img déplacé vers extract/RomFS.img")
                    return true
                }
            }
        }
        return false
    }

    /// The folder of the main app's `Exports/` where an export leaves the files its IPA does not carry (`IPAExport.companionDir`): the game's
    /// name, made safe for a folder name, else its title id. The exported app names it in its instructions (it reads the same name in its manifest).
    nonisolated static func companionFolderName(name: String, titleId: String) -> String {
        ExportCompanionLogic.folderName(name: name, titleId: titleId)
    }

    /// Where the main app left the files this export asks for: Fichiers › iBuilderNX › Exports › this folder (nil in the app itself).
    static var companionFolder: String? {
        guard let m = manifest, let tid = m["title_id"] else { return nil }
        return companionFolderName(name: m["name"] ?? "", titleId: tid)
    }

    /// The IPA was exported without its shader library (`ExportedGame/manifest.tsv`: `shaders` `absent`). Absent from an older manifest: the library is there.
    static var shadersAbsent: Bool { manifest?["shaders"] == "absent" }
    /// What the library weighs (the bytes the export left out), for the card that asks for the pack.
    static var omittedShaderBytes: Int64 { manifest?["shaders_omitted_bytes"].flatMap { Int64($0) } ?? 0 }
    /// How many shaders the library holds, when the export knew.
    static var shaderCount: Int { manifest?["shader_map_rows"].flatMap { Int($0) } ?? 0 }

    enum ShaderLibrary: Equatable {
        /// a library of this app's chain and its shader map are in `Documents/shaders/<cache profile>/<id>`
        case ready
        /// `<id>.shaders.tar` is in Documents, not unpacked yet
        case tarWaiting
        case missing
    }

    /// The player's own writable cache profile folder name (`classic_v1` / `bindless_v1`): where the library is, whatever the export carried.
    static var cacheProfile: String { Engine.cacheDir(word: titleId.map { Engine.flags(titleId: $0) } ?? 0) }

    /// `ibuilder_shader_pack_state`: looks only. Anything the core cannot answer reads as `missing`.
    static func shaderLibrary() -> ShaderLibrary {
        guard let tid = titleId else { return .missing }
        var buf = [CChar](repeating: 0, count: 64)
        let rc = ibuilder_shader_pack_state(Engine.documents.path, tid, cacheProfile, FrameworkCheck.appShaderChain, &buf, 64)
        guard rc == 0 else { return .missing }
        switch String(cString: buf) {
        case "ready": return .ready
        case "tar": return .tarWaiting
        default: return .missing
        }
    }

    /// The library in Documents is not the one this export was made with (imported for an earlier export): `pack.txt` of the export's small tables against its own.
    static func shaderPackOutdated() -> Bool {
        guard shadersAbsent, let tid = titleId else { return false }
        func text(_ url: URL) -> String? { (try? Data(contentsOf: url)).map { String(decoding: $0, as: UTF8.self) } }
        return !ExportInstallLogic.samePack(export: text(root.appendingPathComponent("shader-tables/pack.txt")), installed: text(installedPack(tid).appendingPathComponent("pack.txt")))
    }

    private static func installedPack(_ tid: String) -> URL {
        Engine.documents.appendingPathComponent("shaders/\(cacheProfile)/\(tid.uppercased())", isDirectory: true)
    }

    /// The installed library, told apart from the one that replaces it: its folder, which an install swaps whole (a pack may have no `pack.txt`); nil: none.
    static func shaderPackIdentity() -> UInt64? {
        guard let tid = titleId else { return nil }
        return (try? fm.attributesOfItem(atPath: installedPack(tid).path)[.systemFileNumber] as? NSNumber)?.uint64Value
    }

    /// `ibuilder_shader_pack_install`: unpacks the waiting `<id>.shaders.tar` into the player's own `Documents/shaders/<cache profile>/<id>`. Slow for a big library (off the
    /// main thread). `nil`: the library is there; else why not (already localized by the core in French, shown as is).
    nonisolated static func installShaderPack() -> String? {
        guard let tid = titleId else { return String(localized: "Cet export est incomplet : il n'annonce aucun jeu.") }
        var buf = [CChar](repeating: 0, count: 512)
        let rc = ibuilder_shader_pack_install(Engine.documents.path, tid, cacheProfile, FrameworkCheck.appShaderChain, &buf, 512)
        if rc == 0 { return nil }
        let why = String(cString: buf)
        RunJournal.app("export : installation du pack de shaders refusée (\(rc)) \(why)")
        return why.isEmpty ? String(localized: "Le pack de shaders n'a pas pu être installé (\(rc)).") : why
    }

    /// Where the waiting pack goes in Documents (the name the boot and `shaderLibrary` look for).
    static var packTarURL: URL? { titleId.map { Engine.documents.appendingPathComponent("\($0.uppercased()).shaders.tar") } }

    // MARK: The game's own files (an export that references them)

    /// The files (relative to Documents) the player places for an export that does not carry the game's data.
    static var containers: [String] { ExportPlanInfo.containerNames(manifest?["containers"] ?? "") }

    /// Whether the file in place as the container `rel` is not the one this export was made with, and the metas read from it. nil: it is, or
    /// nothing can tell yet (no `prod.keys`; a .nup needs none). Slow (headers, metas and, with every file there, the image's tables): off the main thread.
    nonisolated private static func containerRefusal(_ rel: String) -> (refusal: ExportContainerLogic.Refusal, metas: [PackageMeta]?)? {
        guard let tid = titleId, let title = UInt64(tid, radix: 16) else { return nil }
        let docs = Engine.documents, path = docs.appendingPathComponent(rel).path
        let base = [docs.appendingPathComponent("extract/RomFS.img")] + GameSourceFiles.programImages(in: docs.appendingPathComponent("extract"))
        let addOns = GameSourceFiles.addOnImages(tid)
        // a .nup: the game it is of, then whether every image that reads it was written for that very file
        if rel.lowercased().hasSuffix(".nup") {
            guard let head = Engine.readNupHead(path: path) else { return (.unreadable, nil) }
            guard head.titleId == 0 || head.titleId == title
                    || Engine.readNupPrograms(path: path)?.contains(where: { UInt64($0.programId, radix: 16) == title }) == true else { return (.otherGame, nil) }
            let sources = (base + addOns).filter(GameSourceFiles.readsItsFile).map { $0.appendingPathExtension("src") }
            let fits = sources.filter { GameSourceFiles.containers(of: $0).contains(rel) }
                .allSatisfy { src in docs.path.withCString { d in src.path.withCString { ibuilder_nup_fits(d, $0) } } == 0 }
            return fits ? nil : (.notThisBuild(partner: nil), nil)
        }
        guard Engine.loadDirectKeys(reason: "export") else { return nil }
        var needs: Set<PackageMeta.Kind> = [], opens: Bool? = true, partner: String?, readers = 0
        for (index, image) in (base + addOns).enumerated() where GameSourceFiles.readsItsFile(image) {
            let src = image.appendingPathExtension("src")
            let files = GameSourceFiles.containers(of: src)
            guard let place = files.firstIndex(of: rel) else { continue }
            readers += 1
            if index == 0 {
                needs.insert(place == 0 ? .application : .patch)
            } else if addOns.contains(image) {
                needs.insert(.addOn)
            }
            if !files.allSatisfy({ FileManager.default.fileExists(atPath: docs.appendingPathComponent($0).path) }) {
                if opens == true { opens = nil }
            } else if opens != false, !mounts(src) {
                opens = false
                partner = files.first { $0 != rel }
            }
        }
        if readers == 0 { opens = nil }
        let metas = Engine.readContentMetas(path: path)
        guard let refusal = ExportContainerLogic.refusal(metas: metas, title: title, needs: needs, opens: opens, partner: partner) else { return nil }
        return (refusal, metas)
    }

    /// Opens a DirectArchive image as the game will (`romfs_open`, the first entry of the core's `hyper_fs_ops_t`, closed by its fourth): the
    /// title, programme, update, length and tables the descriptor records are compared with what its files hold.
    nonisolated private static func mounts(_ src: URL) -> Bool {
        typealias Open = @convention(c) (UnsafePointer<CChar>?, UnsafePointer<CChar>?, UnsafeMutablePointer<UInt64>?) -> Int32
        typealias Close = @convention(c) (Int32) -> Void
        guard let table = ibuilder_hyper_fs_ops(),
              let openImage = table.load(as: Open?.self),
              let closeImage = table.load(fromByteOffset: 3 * MemoryLayout<UnsafeRawPointer>.stride, as: Close?.self) else { return true }
        var size: UInt64 = 0
        let handle = src.path.withCString { openImage(nil, $0, &size) }
        guard handle > 0 else { return false }
        closeImage(handle)
        return true
    }

    nonisolated private static func containerText(_ refusal: ExportContainerLogic.Refusal, name: String) -> String {
        switch refusal {
        case .unreadable:
            return String(localized: "« \(name) » n'est pas un fichier de jeu lisible.")
        case .otherGame:
            return String(localized: "« \(name) » vient d'un autre jeu : choisis le fichier avec lequel ce jeu a été construit.")
        case .wrongKind:
            return String(localized: "« \(name) » n'est pas le fichier attendu ici : le jeu, sa mise à jour et ses DLC ont chacun le leur.")
        case .notThisBuild(nil):
            if name.lowercased().hasSuffix(".nup") {
                return String(localized: "« \(name) » n'est pas le fichier avec lequel ce jeu a été construit (autre version ?).")
            }
            return String(localized: "« \(name) » n'est pas le fichier avec lequel ce jeu a été construit (autre version ?), ou prod.keys est trop ancien pour le lire.")
        case .notThisBuild(let partner?):
            let other = (partner as NSString).lastPathComponent
            return String(localized: "« \(name) » ne s'accorde pas avec « \(other) » : remplace celui des deux qui n'est pas de la bonne version, ou importe un prod.keys plus récent.")
        }
    }

    /// The folder an import of a container is done in, beside it: the copy, `was/` (the file it replaces) and `checking` (the new one is going to
    /// its place and is not accepted yet).
    private static let importPrefix = ".dlc-import-"

    /// Copies `src` to the place of the container `rel` and checks it there: the images name their files by path, so it has to be in its place to be
    /// opened. The file already there is set aside and comes back when the new one is refused. Throws the reason. Off the main thread.
    nonisolated static func importContainer(_ src: URL, as rel: String, progress: @escaping (Int64, Int64) -> Void) throws {
        let fm = FileManager.default
        let dest = Engine.documents.appendingPathComponent(rel)
        let name = src.lastPathComponent, file = dest.lastPathComponent
        func refused(_ r: ExportContainerLogic.Refusal) -> NSError {
            NSError(domain: "ExportImport", code: 4, userInfo: [NSLocalizedDescriptionKey: containerText(r, name: name)])
        }
        // the file already in its place: checked where it is, and left there
        if src.resolvingSymlinksInPath().standardizedFileURL.path == dest.resolvingSymlinksInPath().standardizedFileURL.path {
            if let bad = containerRefusal(rel) { throw refused(bad.refusal) }
            return
        }
        let work = dest.deletingLastPathComponent().appendingPathComponent("\(importPrefix)\(UUID().uuidString)", isDirectory: true)
        let staged = work.appendingPathComponent(file), previous = work.appendingPathComponent("was/\(file)"), checking = work.appendingPathComponent("checking")
        defer {
            // a file set aside that could not go back stays there, for `undoInterruptedImports`
            if fm.fileExists(atPath: dest.path) || !fm.fileExists(atPath: previous.path) { try? fm.removeItem(at: work) }
        }
        try fm.createDirectory(at: previous.deletingLastPathComponent(), withIntermediateDirectories: true)
        _ = try GameImport.place(src: src, dest: staged, expected: 0, cancel: CancelFlag(), progress: progress)
        let had = fm.fileExists(atPath: dest.path)
        try Data("\(had ? "+" : "-")\(file)".utf8).write(to: checking)
        if had { try fm.moveItem(at: dest, to: previous) }
        do {
            try fm.moveItem(at: staged, to: dest)
        } catch {
            if had { try? fm.moveItem(at: previous, to: dest) }
            throw error
        }
        if let bad = containerRefusal(rel) {
            try? fm.removeItem(at: dest)
            if had { try? fm.moveItem(at: previous, to: dest) }
            throw refused(bad.refusal)
        }
        try? fm.removeItem(at: checking)
    }

    /// What an import left when the app was closed during it: a file not accepted yet goes, the one it replaced comes back. Not while one runs.
    static func undoInterruptedImports() {
        let fm = FileManager.default
        for rel in containers {
            let dest = Engine.documents.appendingPathComponent(rel)
            let dir = dest.deletingLastPathComponent(), file = dest.lastPathComponent
            for name in (try? fm.contentsOfDirectory(atPath: dir.path)) ?? [] where name.hasPrefix(importPrefix) {
                let work = dir.appendingPathComponent(name, isDirectory: true)
                let previous = work.appendingPathComponent("was/\(file)")
                let mark = try? String(contentsOf: work.appendingPathComponent("checking"), encoding: .utf8)
                let aside = fm.fileExists(atPath: previous.path)
                // the new file reached its place (it left the work folder) and was never accepted
                if !fm.fileExists(atPath: work.appendingPathComponent(file).path), mark == "-\(file)" || (mark == "+\(file)" && aside) {
                    try? fm.removeItem(at: dest)
                }
                if aside, !fm.fileExists(atPath: dest.path) { try? fm.moveItem(at: previous, to: dest) }
                // another container's folder is left for its turn; a copy cut before anything moved belongs to none
                let others = (try? fm.contentsOfDirectory(atPath: work.appendingPathComponent("was").path)) ?? []
                if mark.map({ $0.dropFirst() == file[...] }) ?? others.allSatisfy({ $0 == file }) { try? fm.removeItem(at: work) }
            }
        }
    }

    /// `prod.keys` just arrived: the files taken without it are checked now. What to say (a wrong file is deleted), nil when all fit. Off the main
    /// thread.
    nonisolated static func recheckContainers() -> String? {
        let fm = FileManager.default
        var said: [String] = [], named: Set<String> = []
        // twice: a file that is plainly not this game's goes first, so that it is not what the others fail to open with
        for plainOnly in [true, false] {
            for rel in containers where !rel.lowercased().hasSuffix(".nup") && !named.contains(rel) {
                let url = Engine.documents.appendingPathComponent(rel)
                guard fm.fileExists(atPath: url.path), let bad = containerRefusal(rel) else { continue }
                if plainOnly, bad.refusal != .otherGame, bad.refusal != .wrongKind { continue }
                // already said from the other file's side
                if case .notThisBuild(let partner?) = bad.refusal, named.contains(partner) { continue }
                if ExportContainerLogic.deletesAccepted(bad.refusal, metas: bad.metas) { try? fm.removeItem(at: url) }
                named.insert(rel)
                said.append(containerText(bad.refusal, name: url.lastPathComponent))
            }
        }
        return said.isEmpty ? nil : said.joined(separator: "\n")
    }

    /// The game's executable inside the bundle.
    static var frameworkURL: URL {
        Bundle.main.bundleURL.appendingPathComponent("Frameworks/DmGameProbe.framework/DmGameProbe")
    }

    private static let fm = FileManager.default

    /// What the first launch of an export did, one line per step (also written to the run journal).
    @discardableResult
    static func installIfNeeded() -> [String] {
        guard let m = manifest, let tid = m["title_id"] else { return [] }
        let docs = Engine.documents
        var said: [String] = []
        func say(_ s: String) { said.append(s); RunJournal.app("export : \(s)") }

        // One marker per export (its timestamp): a newer export of the same game replaces the heavy files, the same one touches nothing.
        // Restoring an iCloud backup drops excluded folders, so missing `extract/flat` or a bundled shader pack also forces a reinstall.
        let exported = m["exported"] ?? "?"
        let marker = docs.appendingPathComponent(".exported-game-\(tid)")
        let done = (try? String(contentsOf: marker, encoding: .utf8))?.trimmingCharacters(in: .whitespacesAndNewlines)
        let flatPresent = fm.fileExists(atPath: docs.appendingPathComponent("extract/flat").path)
        let bundledPackMissing: Bool = {
            guard m["shaders"] != "absent", let rel = m["shader_pack"], !rel.contains("..") else { return false }
            return !fm.fileExists(atPath: docs.appendingPathComponent(rel).path)
        }()
        let fresh = done != exported || !flatPresent || bundledPackMissing

        // 0. the app's « Shaders OpenGL gardés d'une session à l'autre », when it was on at the export and the player has not chosen yet
        if m["gl_capture"] == "on", AppSettings.string(glCaptureKey) == nil {
            AppSettings.set(glCaptureKey, bool: true)
            say("shaders OpenGL gardés d'une session à l'autre : activé comme dans iBuilderNX")
        }
        // 0b. « Préparation des pipelines » (`pipeline_prepare_mode`), when exported with a choice and the player has not chosen yet
        if let prep = m["pipeline_prepare"],
           PipelinePrebuildLogic.PrepareMode(rawValue: prep) != nil,
           AppSettings.string(PipelinePrebuildLogic.prepareModeKey) == nil {
            AppSettings.set(PipelinePrebuildLogic.prepareModeKey, string: prep)
            say("préparation des pipelines : \(prep) comme dans iBuilderNX")
        }

        // 1. the small files: the build's are replaced by a new export, the player's stay (`ExportInstallLogic.owner`). A copy that fails leaves the marker unwritten: done again
        // at the next launch
        var ok = true
        let small = root.appendingPathComponent("documents", isDirectory: true)
        if fresh, !mergeLearned(tid, from: small) {
            ok = false
            say("shaders traduits en jeu : liste non mise à jour")
        }
        let smallRoot = small.resolvingSymlinksInPath().path + "/"
        if let walker = fm.enumerator(at: small, includingPropertiesForKeys: [.isDirectoryKey]) {
            var copied = 0, carried: Set<String> = []
            for case let url as URL in walker {
                if (try? url.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true { continue }
                let resolvedPath = url.resolvingSymlinksInPath().path
                guard resolvedPath.hasPrefix(smallRoot) else { continue }
                let rel = String(resolvedPath.dropFirst(smallRoot.count))
                // the NAS link (`NASLink`) is read from the bundle once, never copied where a backup of Documents could take it
                if rel.hasSuffix("/" + NASLink.fileName) { continue }
                carried.insert(rel)
                let dest = docs.appendingPathComponent(rel)
                guard ExportInstallLogic.copies(rel, fresh: fresh, exists: fm.fileExists(atPath: dest.path)) else { continue }
                do {
                    try swapIn(url, to: dest)
                    copied += 1
                } catch {
                    ok = false
                    say("\(rel) : copie impossible (\(error.localizedDescription))")
                }
            }
            if copied > 0 { say("\(copied) petit(s) fichier(s) dans Documents (profil, tampon, dossier du jeu)") }
            if fresh {
                // an earlier export's: the images of a DLC or of another program of the game, a table of the game this export takes from its own bundle
                let left = ["games/\(tid)/aoc", "extract/romfs_programs", "profile-derived/\(tid)", "profiles-cache/\(tid)", "profile-packs/\(tid)"].flatMap { filesUnder($0, in: docs) }
                for rel in ExportInstallLogic.leftBehind(installed: left, carried: carried, sparse: m["aoc_sparse"]) {
                    try? fm.removeItem(at: docs.appendingPathComponent(rel))
                }
                if !installMods(tid, from: small, say: say) { ok = false }
                let profiles = CustomProfilesStore.load(from: small.appendingPathComponent(ExportInstallLogic.profilesFile))
                if !CustomProfilesStore.merge(profiles, into: docs.appendingPathComponent(ExportInstallLogic.profilesFile)) {
                    ok = false
                    say("\(ExportInstallLogic.profilesFile) : copie impossible")
                }
            }
        }
        guard fresh else {
            Engine.excludeBuildsFromBackup()
            return said
        }
        ExportInstallLogic.forgetPreparation(gameDir: docs.appendingPathComponent("games/\(tid)"))

        // Reconstruct any sparse DirectArchive AOC images from `.sparse` pieces stored under `aoc-sparse/`
        if let aocSpec = m["aoc_sparse"], !aocSpec.isEmpty {
            for entry in aocSpec.split(separator: ";") {
                let parts = entry.split(separator: ":").map(String.init)
                guard parts.count == 3,
                      !parts[0].isEmpty,
                      !parts[0].contains(".."),
                      let total = UInt64(parts[1]),
                      let indexOff = UInt64(parts[2]) else {
                    ok = false
                    continue
                }
                let targetImg = docs.appendingPathComponent(parts[0])
                let piece = root.appendingPathComponent("aoc-sparse/\(parts[0]).sparse")
                if !rebuildSparse(piece: piece, total: total, indexOff: indexOff, into: targetImg, say: say) {
                    ok = false
                }
            }
        }

        // 2. the rewritten modules and the game's control.nacp (when bundled: save sizes, error codes, LDN LocalCommunicationId)
        if !replace(root.appendingPathComponent("extract/flat"), with: docs.appendingPathComponent("extract/flat"), what: "modules réécrits", say: say) {
            ok = false
        }
        // … and what the boot reads beside them: this export's, or none (an earlier export's would be read with these modules)
        for (rel, what) in [("extract/control.nacp", "données de contrôle (control.nacp)"), ("extract/html", "pages hors ligne du jeu"),
                            ("extract/romfs-defaults", "fichiers du jeu modifiés par le build"), ("extract/programs.tsv", "premier programme de la collection")] {
            let from = root.appendingPathComponent(rel), to = docs.appendingPathComponent(rel)
            if fm.fileExists(atPath: from.path) {
                if !replace(from, with: to, what: what, say: say) { ok = false }
            } else {
                try? fm.removeItem(at: to)
            }
        }
        try? fm.removeItem(at: docs.appendingPathComponent("games/\(tid)/romfs-defaults"))   // where an earlier export had them

        // 3. the shader library, where the boot looks for it
        if m["shaders"] == "absent" {
            // « sans les shaders »: no library to clone, and the one a former export left in Documents is NOT removed (the same game, the same chain: it still serves).
            // The game's small tables go where the pipeline looks for them when it tops a pack up (`Documents/profile-derived/<id>`), overwrite on fresh export.
            let tables = root.appendingPathComponent("shader-tables", isDirectory: true)
            let derived = docs.appendingPathComponent("profile-derived/\(tid)", isDirectory: true)
            var copied = 0
            for name in ["bf_want.tsv", "dual_want.tsv", "geo_mesh.tsv", "shader_facts_manual.tsv", "pso_manifest.tsv", "pso_manifest.tsv.gz", "shader_seen.tsv", "bench.tsv", "bc3_keep_rgba8.tsv"] {
                let src = tables.appendingPathComponent(name), dest = derived.appendingPathComponent(name)
                guard fm.fileExists(atPath: src.path) else { continue }
                try? fm.createDirectory(at: derived, withIntermediateDirectories: true)
                try? fm.removeItem(at: dest)
                if (try? fm.copyItem(at: src, to: dest)) != nil { copied += 1 }
            }
            say("export sans les shaders : la bibliothèque n'est pas dans l'IPA (\(copied) petite(s) table(s) du jeu en place), le pack \(tid).shaders.tar est à fournir")
        } else if let rel = m["shader_pack"], !rel.contains("..") {
            if !replace(root.appendingPathComponent("pack"), with: docs.appendingPathComponent(rel), what: "bibliothèque de shaders", say: say) {
                ok = false
            }
        }

        // 4. the game's files
        let image = docs.appendingPathComponent("extract/RomFS.img")
        try? fm.createDirectory(at: image.deletingLastPathComponent(), withIntermediateDirectories: true)
        switch m["romfs"] {
        case "full":
            if !replace(root.appendingPathComponent("extract/RomFS.img"), with: image, what: "fichiers du jeu (image complète)", say: say) {
                ok = false
            }
            try? fm.removeItem(at: docs.appendingPathComponent("extract/RomFS.img.src"))
        case "reference":
            if !rebuildSparse(m, into: image, say: say) { ok = false }
            let src = root.appendingPathComponent("extract/RomFS.img.src")
            let dstSrc = docs.appendingPathComponent("extract/RomFS.img.src")
            try? fm.removeItem(at: dstSrc)
            do {
                try fm.copyItem(at: src, to: dstSrc)
                say("le jeu n'est pas dans l'export : \(m["containers"].map { ExportPlanInfo.containerNames($0).joined(separator: ", ") } ?? "son conteneur") (+ prod.keys pour un .nsp/.xci) doit être dans les Documents de cette app")
            } catch {
                ok = false
                say("RomFS.img.src : copie impossible (\(error.localizedDescription))")
            }
        case "absent":
            try? fm.removeItem(at: docs.appendingPathComponent("extract/RomFS.img.src"))
            if fm.fileExists(atPath: image.path) && !isValidFullRomfs(image) {
                try? fm.removeItem(at: image)
            }
            let ready = ensureRomfsInPlace()
            say(ready ? "export sans RomFS.img : celui déjà importé est le bon"
                : "export sans RomFS.img : \(romfsOutdated ? "celui déjà importé est d'une autre version du jeu, " : "")à importer avant de jouer")
        default:
            say("aucun fichier de jeu dans cet export")
        }
        // the game files the export of before asked for and this one dropped (an update replaced, a DLC removed, the data now in the IPA): once this one is whole
        let named = ExportInstallLogic.namedContainers(listed: containers, romfs: m["romfs"], sparse: m["aoc_sparse"])
        for rel in ExportInstallLogic.settleContainers(titleId: tid, installed: ok, named: named, read: filesRead(tid), docs: docs) {
            say("\(rel) : ancien fichier du jeu supprimé, cet export ne le lit plus")
        }
        if ok {
            try? exported.write(to: marker, atomically: true, encoding: .utf8)
        }
        Engine.excludeBuildsFromBackup()
        return said
    }

    /// The game files the descriptions in place read (`<image>.src`: the game's, another program's, a DLC's), whatever the manifest lists: an earlier version
    /// left out the file the other program of a Switch 2 Edition reads when its game's RomFS did not go by reference. nil when one of them cannot be read.
    private static func filesRead(_ tid: String) -> [String]? {
        let docs = Engine.documents
        let others = ["extract/romfs_programs", "extract/program", "games/\(tid)/aoc"].flatMap { filesUnder($0, in: docs) }.filter { $0.hasSuffix(".img.src") }
        var read: [String] = []
        for rel in ["extract/RomFS.img.src"] + others where fm.fileExists(atPath: docs.appendingPathComponent(rel).path) {
            let names = GameSourceFiles.containers(of: docs.appendingPathComponent(rel))
            if names.isEmpty { return nil }
            read += names
        }
        return read
    }

    /// The shaders this app translated in play, beside those a new export brings: its list gets the export's rows, and so do the lists of the shaders Metal refused. Translated by another compiler, they go instead: their bytes
    /// (`raw/`) stay, and the next start translates them again. Before the files are copied: the list is the player's once it is there (`ExportInstallLogic.owner`).
    private static func mergeLearned(_ tid: String, from small: URL) -> Bool {
        let fm = FileManager.default, rel = "games/\(tid)/learned_shaders"
        let brought = small.appendingPathComponent(rel), here = Engine.documents.appendingPathComponent(rel)
        func text(_ dir: URL, _ name: String) -> String? { try? String(contentsOf: dir.appendingPathComponent(name), encoding: .utf8) }
        var ok = true
        let names = (try? fm.contentsOfDirectory(atPath: brought.path)) ?? []
        for list in names where ExportInstallLogic.isRefusedList(list) {
            guard let theirs = text(brought, list), let own = text(here, list) else { continue }
            let all = ExportInstallLogic.mergeRefusedList(player: own, export: theirs)
            if all != own, (try? all.write(to: here.appendingPathComponent(list), atomically: true, encoding: .utf8)) == nil { ok = false }
        }
        for chain in names where chain.hasPrefix("b-") {
            let from = brought.appendingPathComponent(chain), to = here.appendingPathComponent(chain)
            guard fm.fileExists(atPath: to.path) else { continue }
            guard ["air_emit.txt", "air_emit_fp.txt"].allSatisfy({ text(from, $0) == text(to, $0) }) else {
                if (try? fm.removeItem(at: to)) == nil { ok = false }
                continue
            }
            guard let theirs = text(from, ExportInstallLogic.learnedMap), let own = text(to, ExportInstallLogic.learnedMap) else { continue }
            let all = ExportInstallLogic.mergeLearnedMap(player: own, export: theirs)
            if all != own, (try? all.write(to: to.appendingPathComponent(ExportInstallLogic.learnedMap), atomically: true, encoding: .utf8)) == nil { ok = false }
        }
        return ok
    }

    /// The mods of a new export: each one it carries replaces the folder of the same name, one that an earlier export brought and this one lacks goes, and `mods.tsv` gets the rows the
    /// player has none of. `.exported-mods-<id>` keeps the names this export brought: without it (an export installed by an older version) nothing is removed.
    private static func installMods(_ tid: String, from small: URL, say: (String) -> Void) -> Bool {
        let docs = Engine.documents
        let bundled = small.appendingPathComponent("games/\(tid)", isDirectory: true), game = docs.appendingPathComponent("games/\(tid)", isDirectory: true)
        let carried = ((try? fm.contentsOfDirectory(atPath: bundled.appendingPathComponent("mods").path)) ?? []).filter { $0 != ".DS_Store" }.sorted()
        let record = docs.appendingPathComponent(".exported-mods-\(tid)")
        let recorded = ((try? String(contentsOf: record, encoding: .utf8)) ?? "").split(separator: "\n").map(String.init)
        let gone = ExportInstallLogic.goneMods(recorded: recorded, carried: carried)
        guard !carried.isEmpty || !gone.isEmpty else { return true }
        var ok = true
        for name in gone {
            let dir = game.appendingPathComponent("mods").appendingPathComponent(name)
            if fm.fileExists(atPath: dir.path), (try? fm.removeItem(at: dir)) == nil { ok = false }
        }
        for name in carried {
            do {
                try swapIn(bundled.appendingPathComponent("mods").appendingPathComponent(name), to: game.appendingPathComponent("mods").appendingPathComponent(name))
            } catch {
                ok = false
                say("mod \(name) : copie impossible (\(error.localizedDescription))")
            }
        }
        let state = game.appendingPathComponent("mods.tsv")
        func text(_ url: URL) -> String { (try? Data(contentsOf: url)).map { String(decoding: $0, as: UTF8.self) } ?? "" }
        let had = text(state)
        let merged = ExportInstallLogic.mergeModState(player: had, export: text(bundled.appendingPathComponent("mods.tsv")), gone: gone)
        if merged != had, (try? Data(merged.utf8).write(to: state, options: .atomic)) == nil { ok = false }
        if ok, (try? Data(carried.map { $0 + "\n" }.joined().utf8).write(to: record, options: .atomic)) == nil { ok = false }
        say("mods : \(carried.count) de cet export en place\(gone.isEmpty ? "" : ", \(gone.count) retiré(s) depuis l'export d'avant")")
        return ok
    }

    /// The files under `rel`, as paths relative to `base`.
    private static func filesUnder(_ rel: String, in base: URL) -> [String] {
        let dir = base.appendingPathComponent(rel, isDirectory: true)
        guard let walker = fm.enumerator(atPath: dir.path) else { return [] }
        return walker.compactMap { $0 as? String }.filter {
            var isDir: ObjCBool = false
            return fm.fileExists(atPath: dir.appendingPathComponent($0).path, isDirectory: &isDir) && !isDir.boolValue
        }.map { "\(rel)/\($0)" }
    }

    /// `to` becomes a clone of `from`. The clone is made beside it (`.<name>.part`) and swapped in one step: a kill or a full disk
    /// during the copy leaves the old folder (an earlier export) whole, never half of each.
    private static func swapIn(_ from: URL, to: URL) throws {
        try fm.createDirectory(at: to.deletingLastPathComponent(), withIntermediateDirectories: true)
        let part = to.deletingLastPathComponent().appendingPathComponent(".\(to.lastPathComponent).part")
        try? fm.removeItem(at: part)
        do {
            try fm.copyItem(at: from, to: part)
            if fm.fileExists(atPath: to.path) {
                _ = try fm.replaceItemAt(to, withItemAt: part)
            } else {
                try? fm.removeItem(at: to)   // a link to nothing: not « there », and in the way
                try fm.moveItem(at: part, to: to)
            }
        } catch {
            try? fm.removeItem(at: part)
            throw error
        }
    }

    /// `swapIn` of one piece of the export, said in the journal.
    @discardableResult
    private static func replace(_ from: URL, with to: URL, what: String, say: (String) -> Void) -> Bool {
        guard fm.fileExists(atPath: from.path) else { say("\(what) : absent de l'export"); return false }
        do {
            try swapIn(from, to: to)
            say("\(what) installés (clone APFS)")
            return true
        } catch {
            say("\(what) : copie impossible (\(error.localizedDescription))")
            return false
        }
    }

    /// A DirectArchive image is a header, a hole and an index at the end: the export carries the header and the index
    /// (`RomFS.img.sparse`), this lays them back in a sparse file of the original length.
    @discardableResult
    private static func rebuildSparse(_ m: [String: String], into image: URL, say: (String) -> Void) -> Bool {
        let piece = root.appendingPathComponent("extract/RomFS.img.sparse")
        guard let total = m["romfs_len"].flatMap({ UInt64($0) }),
              let indexOff = m["romfs_index_off"].flatMap({ UInt64($0) }) else {
            say("index du jeu illisible : image non recréée")
            return false
        }
        return rebuildSparse(piece: piece, total: total, indexOff: indexOff, into: image, say: say)
    }

    @discardableResult
    private static func rebuildSparse(piece: URL, total: UInt64, indexOff: UInt64, into image: URL, say: (String) -> Void) -> Bool {
        guard let data = try? Data(contentsOf: piece), data.count > 32 else {
            say("index du jeu illisible : image non recréée")
            return false
        }
        let indexLen = UInt64(data.count - 32)
        guard total > indexOff, indexLen <= total - indexOff else {
            say("index du jeu illisible : image non recréée")
            return false
        }
        try? fm.createDirectory(at: image.deletingLastPathComponent(), withIntermediateDirectories: true)
        let part = image.appendingPathExtension("part")
        try? fm.removeItem(at: part)
        let fd = open(part.path, O_WRONLY | O_CREAT | O_TRUNC, 0o644)
        guard fd >= 0 else { say("RomFS.img : création impossible (errno \(errno))"); return false }
        func pwriteAll(_ ptr: UnsafeRawPointer, count: Int, offset: off_t) -> Bool {
            var written = 0
            while written < count {
                let n = pwrite(fd, ptr.advanced(by: written), count - written, offset + off_t(written))
                if n > 0 {
                    written += n
                } else if n < 0 && errno == EINTR {
                    continue
                } else {
                    return false
                }
            }
            return true
        }
        var ok = ftruncate(fd, off_t(total)) == 0
        ok = ok && data.withUnsafeBytes { raw -> Bool in
            guard let base = raw.baseAddress else { return false }
            return pwriteAll(base, count: 32, offset: 0)
                && pwriteAll(base.advanced(by: 32), count: data.count - 32, offset: off_t(indexOff))
        }
        close(fd)
        // one step over the old image (same folder, so the same volume): removed first, a failed move or a kill in between left none
        if ok { ok = rename(part.path, image.path) == 0 }
        if !ok { try? fm.removeItem(at: part) }
        say(ok ? "index du jeu recréé (\(data.count - 32) octets d'index, image de \(total) octets, trou compris)" : "RomFS.img : écriture impossible (errno \(errno))")
        return ok
    }
}
