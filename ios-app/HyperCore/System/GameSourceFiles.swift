import Foundation

/// The game files (`.nsp`, `.xci`, `.nup`, the update's) a built game reads while it runs: with DirectArchive the build keeps no copy of the game's data, only a description of where it is
/// (`extract/RomFS.img.src`, one more per other program and per DLC), so without one of these files the game is still « built » but cannot start.  Asked before such a file is deleted and
/// before a launch.
enum GameSourceFiles {
    /// The files a description names, relative to Documents; none when there is no description there, or not one.
    nonisolated static func containers(of src: URL) -> [String] {
        let docs = Engine.documents.path
        guard FileManager.default.fileExists(atPath: src.path) else { return [] }
        var rc: Int32 = 0
        let text = Engine.text { buf, cap in
            rc = docs.withCString { d in src.path.withCString { s in ibuilder_image_containers(d, s, buf, cap) } }
            return rc
        }
        guard rc >= 0 else { return [] }
        return text.split(whereSeparator: \.isNewline).map(String.init)
    }

    /// The image is the short one that leaves its data in the game's file (`DMROMFS2`): a full image needs no other file, even with an old description left beside it.
    nonisolated static func readsItsFile(_ image: URL) -> Bool {
        guard let h = try? FileHandle(forReadingFrom: image) else { return false }
        defer { try? h.close() }
        return (try? h.read(upToCount: 8)) == Data("DMROMFS2".utf8)
    }

    /// Where the build of this game is: Documents for the active one, else its slot; nil when it has none.
    nonisolated private static func buildDir(_ titleID: String) -> URL? {
        if BuildSlots.isActive(titleID) { return Engine.documents }
        return BuildSlots.hasSlot(titleID) ? BuildSlots.slotDir(titleID) : nil
    }

    nonisolated private static func files(ofImage image: URL) -> [String] {
        readsItsFile(image) ? containers(of: image.appendingPathExtension("src")) : []
    }

    nonisolated private static func images(in dir: URL) -> [URL] {
        ((try? FileManager.default.contentsOfDirectory(at: dir, includingPropertiesForKeys: nil)) ?? []).filter { $0.pathExtension == "img" }
    }

    /// The other programs of a collection, under a build's `extract/`: `romfs_programs/<n>.img` from a .nup or a dump, `program/<n>/RomFS.img`
    /// from a .nsp / .xci.
    nonisolated static func programImages(in extract: URL) -> [URL] {
        let numbered = (try? FileManager.default.contentsOfDirectory(at: extract.appendingPathComponent("program", isDirectory: true),
                                                                     includingPropertiesForKeys: nil)) ?? []
        return images(in: extract.appendingPathComponent("romfs_programs", isDirectory: true))
            + numbered.map { $0.appendingPathComponent("RomFS.img") }
    }

    /// The images the DLC of a game were staged as.
    nonisolated static func addOnImages(_ titleID: String) -> [URL] {
        images(in: Engine.gameDir(titleID).appendingPathComponent("aoc", isDirectory: true))
    }

    /// What `image` needs and is not there (relative to Documents): its description, without which nothing says where the data is, else the files that one names.
    nonisolated private static func gone(for image: URL) -> [String] {
        guard readsItsFile(image) else { return [] }
        let fm = FileManager.default
        let src = image.appendingPathExtension("src")
        guard fm.fileExists(atPath: src.path) else {
            let docs = Engine.documents.path + "/"
            return [src.path.hasPrefix(docs) ? String(src.path.dropFirst(docs.count)) : src.path]
        }
        return containers(of: src).filter { !$0.hasPrefix("/") && !fm.fileExists(atPath: Engine.documents.appendingPathComponent($0).path) }
    }

    /// The files this built game cannot start without and that are not there any more (named as they were, relative to Documents).
    nonisolated static func missing(for titleID: String) -> [String] {
        guard let dir = buildDir(titleID) else { return [] }
        return gone(for: dir.appendingPathComponent("extract/RomFS.img"))
    }

    /// The same for what the game can start without: the other programs of a collection and the DLC, whose data is then refused when it is mounted.
    nonisolated static func missingExtras(for titleID: String) -> [String] {
        guard let dir = buildDir(titleID) else { return [] }
        let all = programImages(in: dir.appendingPathComponent("extract", isDirectory: true)) + addOnImages(titleID)
        return Set(all.flatMap(gone(for:))).sorted()
    }

    static var missingExtraTitle: String { String(localized: "Un fichier du jeu n'est plus là") }

    /// Asked before a launch when `missingExtras` names a file.
    static func missingExtraText(name: String, file: String) -> String {
        String(localized: "« \(name) » lit aussi « \(file) » pour un DLC ou un autre jeu de sa collection, et ce fichier n'est plus là : ce contenu manquera, ou le jeu affichera une erreur. Jouer quand même ?")
    }

    /// The names of the built games that read `file` while they run: their data, another program's or a DLC's.
    nonisolated static func readers(of file: URL) -> [String] {
        let fm = FileManager.default
        let wanted = file.standardizedFileURL.path
        var ids = Set((try? fm.contentsOfDirectory(atPath: BuildSlots.rootDir.path)) ?? [])
        if let owner = BuildSlots.owner() { ids.insert(owner) }
        return ids.sorted().compactMap { id -> String? in
            guard let dir = buildDir(id) else { return nil }
            let extract = dir.appendingPathComponent("extract", isDirectory: true)
            let all = [extract.appendingPathComponent("RomFS.img")] + programImages(in: extract) + addOnImages(id)
            guard all.contains(where: { image in
                files(ofImage: image).contains { !$0.hasPrefix("/") && Engine.documents.appendingPathComponent($0).standardizedFileURL.path == wanted }
            }) else { return nil }
            return GameTitleFormatter.validCachedTitle(try? String(contentsOf: Engine.gameDir(id).appendingPathComponent("name.txt"), encoding: .utf8)) ?? id
        }
    }

    /// What deleting a file these games read does to them.
    static func warning(readers: [String]) -> String {
        readers.count == 1
            ? String(localized: "« \(readers[0]) » lit ce fichier pendant qu'il tourne : sans lui, il ne démarrera plus tant que tu ne l'auras pas remis.")
            : String(localized: "Ces jeux lisent ce fichier pendant qu'ils tournent et ne démarreront plus sans lui : \(readers.joined(separator: ", ")).")
    }

    /// The first source file (file name) that no longer matches what this built game's DirectArchive descriptors expect (replaced under the same name).
    /// Checks `extract/RomFS.img`, `programImages`, and `addOnImages` off the main thread; returns nil when every present container still fits or cannot be checked (no `prod.keys`).
    nonisolated static func changed(for titleID: String) -> String? {
        guard let dir = buildDir(titleID) else { return nil }
        let docs = Engine.documents
        let fm = FileManager.default
        let extract = dir.appendingPathComponent("extract", isDirectory: true)
        let all = [extract.appendingPathComponent("RomFS.img")] + programImages(in: extract) + addOnImages(titleID)
        var keysTried = false
        var keysReady = false
        for image in all where readsItsFile(image) {
            let src = image.appendingPathExtension("src")
            guard fm.fileExists(atPath: src.path) else { continue }
            let rels = containers(of: src)
            guard !rels.isEmpty,
                  rels.allSatisfy({ !$0.hasPrefix("/") && fm.fileExists(atPath: docs.appendingPathComponent($0).path) }) else { continue }
            if let nupRel = rels.first(where: { $0.lowercased().hasSuffix(".nup") }) {
                let fits = docs.path.withCString { d in src.path.withCString { ibuilder_nup_fits(d, $0) } } == 0
                if !fits { return (nupRel as NSString).lastPathComponent }
                continue
            }
            if !keysTried {
                keysTried = true
                keysReady = Engine.loadDirectKeys(reason: "lancement")
            }
            guard keysReady else { continue }
            if !mounts(src) {
                return rels.first.map { ($0 as NSString).lastPathComponent }
            }
        }
        return nil
    }

    /// Opens a DirectArchive descriptor as the game will (`romfs_open`, first entry of `hyper_fs_ops_t`, closed by its fourth).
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

    /// Why the built game does not start: `file` was replaced under the same name since the build.
    static func changedText(file: String) -> String {
        String(localized: "« \(file) » a changé depuis le build : reconstruis le jeu.")
    }

    /// Why the built game `name` does not start: `file` is gone.
    static func missingText(name: String, file: String) -> String {
        String(localized: "« \(name) » ne démarre pas : il lit « \(file) » pendant qu'il tourne et ce fichier n'est plus là. Remets-le au même endroit (Fichiers › iBuilderNX), télécharge-le à nouveau, ou reconstruis le jeu.")
    }
}
