import Foundation

/// What an exported app does with the files its IPA carries (`ExportedGame.installIfNeeded`): whose each one is, the mods of a new export beside the player's
/// own, and whether the RomFS.img and the shader library already in Documents are the ones this export was made with. Pure: in the logic tests.
enum ExportInstallLogic {
    enum Owner: Equatable {
        /// the build's: a new export replaces it, and one that went missing is put back at any launch
        case build
        /// the player's once it is there: a new export only brings it where there is none
        case player
        /// `mods.tsv` and `mods/`: installed apart, mod by mod
        case mods
        /// `custom-profiles.json`: the export's profiles are added to the player's (`CustomProfilesStore.merge`)
        case profiles
        /// a new export replaces it, and it is never put back (what a game or the app may delete)
        case once
    }

    /// `rel`: a file of `ExportedGame/documents/`, as it goes in Documents.
    static func owner(_ rel: String) -> Owner {
        if rel == "gameapp.framework" || rel == "profile.tsv" || ["profile-derived/", "profiles-cache/", "profile-packs/", "extract/"].contains(where: rel.hasPrefix) { return .build }
        if rel == profilesFile { return .profiles }
        if rel == "touch_layout.json" || rel.hasPrefix("system/") { return .player }
        let c = rel.split(separator: "/", omittingEmptySubsequences: false)
        guard c.count >= 3, c[0] == "games" else { return .once }
        let name = String(c[2])
        if name == "mods.tsv" || name == "mods" { return .mods }
        if name == "learned_shaders", let file = c.last.map(String.init), file == learnedMap || isRefusedList(file) { return .player }
        if name == "aoc" || buildFiles.contains(name) { return .build }
        if playerFiles.contains(name) || name == "save" || name.hasPrefix("save_") || name.hasPrefix("save.") { return .player }
        return .once
    }

    static let profilesFile = "custom-profiles.json"
    /// Which shaders were translated in play (`learned_shaders/b-<chain>/`, crates/ibuilder-pipeline shaders.rs).
    static let learnedMap = "learned_map.tsv"
    /// The shaders whose converted library Metal refused, one list an AIR compiler (`learned_shaders/air_refused-<compiler>.txt`, shaders.rs `air_refused_path`).
    static func isRefusedList(_ file: String) -> Bool { file.hasPrefix("air_refused-") && file.hasSuffix(".txt") }
    private static let buildFiles: Set<String> = ["name.txt", "icon.jpg", "cover.jpg", "launcher.json", "build_ids.txt", "hyperflags.tsv", "mods.applied",
                                                  "source.txt", "update.used", "env.txt"]
    /// `alias-keep`: what this device measured when the game ran out of addresses.
    private static let playerFiles: Set<String> = ["settings.tsv", "saves", "snapshots", "touch_layout.json", "controller_map.json", "pso_user.tsv", "alias-keep"]

    /// Whether the file goes in Documents now. `fresh`: the first launch of this export; `exists`: a file is there.
    static func copies(_ rel: String, fresh: Bool, exists: Bool) -> Bool {
        if rel == "gameapp.framework" { return true }
        switch owner(rel) {
        case .build: return fresh || !exists
        case .player: return fresh && !exists
        case .once: return fresh
        case .mods, .profiles: return false
        }
    }

    /// The files an earlier export left that this one lacks (a DLC removed since, another program of the game), all relative to Documents. `sparse`: the
    /// manifest's `aoc_sparse`, the images rebuilt from their index (`<path>:<length>:<offset>;…`).
    static func leftBehind(installed: [String], carried: Set<String>, sparse: String?) -> [String] {
        let rebuilt = Set((sparse ?? "").split(separator: ";").compactMap { $0.split(separator: ":").first.map(String.init) })
        return installed.filter { !carried.contains($0) && !rebuilt.contains($0) }
    }

    // MARK: What a new export removes

    /// The preparation of the shaders (`games/<id>/prepare.*`) says what one app's Metal cache holds, for one export's library. The exports of before carried
    /// iBuilderNX's, and the exported app then said « Shaders prêts » with an empty cache: gone at every new export, the player's own with it.
    static func forgetPreparation(gameDir: URL) {
        for name in BuiltStateLogic.preparationFiles { try? FileManager.default.removeItem(at: gameDir.appendingPathComponent(name)) }
    }

    /// The files a new export asks the player for, from its manifest; nil when it reads files (`romfs` `reference`, sparse images) and names none: not known.
    static func namedContainers(listed: [String], romfs: String?, sparse: String?) -> [String]? {
        listed.isEmpty && (romfs == "reference" || !(sparse ?? "").isEmpty) ? nil : listed
    }

    /// The only kinds of files ever deleted as an old container.
    private static let containerKinds: Set<String> = ["nsp", "xci", "nsz", "xcz", "nup"]

    /// The files of `previous` (what the export of before asked for) that can be deleted: not asked for by this one (`named`), not read by a description in
    /// place (`read`), and a game file of its own inside `docs`: no link, no folder, no way out of `docs`. `named` or `read` nil: not known, and none goes.
    static func droppedContainers(previous: [String], named: [String]?, read: [String]?, docs: URL) -> [String] {
        guard let named, let read else { return [] }
        let fm = FileManager.default
        func identity(_ path: String) -> [UInt64]? {
            let url = path.hasPrefix("/") ? URL(fileURLWithPath: path) : docs.appendingPathComponent(path)
            guard let a = try? fm.attributesOfItem(atPath: url.resolvingSymlinksInPath().path),
                  let volume = a[.systemNumber] as? NSNumber, let file = a[.systemFileNumber] as? NSNumber else { return nil }
            return [volume.uint64Value, file.uint64Value]
        }
        let kept = named + read
        // the same file under another spelling (the case of a name, an absolute path) is kept too
        let keptFiles = Set(kept.compactMap(identity))
        let base = docs.resolvingSymlinksInPath().standardizedFileURL.path
        return previous.filter { rel in
            let parts = rel.split(separator: "/", omittingEmptySubsequences: false)
            guard !parts.contains(where: { $0.isEmpty || $0 == "." || $0 == ".." }),
                  containerKinds.contains((rel as NSString).pathExtension.lowercased()),
                  !kept.contains(where: { $0.caseInsensitiveCompare(rel) == .orderedSame }) else { return false }
            let url = docs.appendingPathComponent(rel)
            let folder = url.deletingLastPathComponent().resolvingSymlinksInPath().standardizedFileURL.path
            guard folder == base || folder.hasPrefix(base + "/"),
                  (try? fm.attributesOfItem(atPath: url.path))?[.type] as? FileAttributeType == .typeRegular,
                  let file = identity(rel) else { return false }
            return !keptFiles.contains(file)
        }
    }

    /// The end of an export's installation. `installed`: all of its files are in place; else nothing is touched. The containers the export of before named and this
    /// one dropped are deleted (several GB nothing else can remove: the exported app's folder is not in Fichiers), and this one's are noted for the next in
    /// `.exported-containers-<id>`. Without that note (a first install, an app of before) nothing is deleted. Returns what was.
    static func settleContainers(titleId: String, installed: Bool, named: [String]?, read: [String]?, docs: URL) -> [String] {
        guard installed else { return [] }
        let fm = FileManager.default
        let record = docs.appendingPathComponent(".exported-containers-\(titleId)")
        let previous = ((try? String(contentsOf: record, encoding: .utf8)) ?? "").split(separator: "\n").map(String.init)
        let gone = droppedContainers(previous: previous, named: named, read: read, docs: docs).filter {
            (try? fm.removeItem(at: docs.appendingPathComponent($0))) != nil
        }
        // removed first: a note that cannot be written again must not leave an older export's
        try? fm.removeItem(at: record)
        if let named, !named.isEmpty { try? Data(named.map { $0 + "\n" }.joined().utf8).write(to: record, options: .atomic) }
        return gone
    }

    // MARK: Mods

    /// The mods an earlier export brought and this one lacks: removed in iBuilderNX. A mod the player added here is in neither list, and stays.
    static func goneMods(recorded: [String], carried: [String]) -> [String] {
        let here = Set(carried)
        return recorded.filter { !here.contains($0) && !$0.isEmpty && $0 != "." && $0 != ".." && !$0.contains("/") }
    }

    /// `mods.tsv` after a new export: the player's rows, then the export's for what the player has no row of; no row of a mod that is gone.
    static func mergeModState(player: String, export: String, gone: [String]) -> String {
        let gone = Set(gone)
        var seen: Set<String> = [], out: [String] = []
        for text in [player, export] {
            var here: Set<String> = []
            for line in text.split(whereSeparator: \.isNewline) {
                let c = line.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
                // `mod<TAB>name<TAB>1`, `patch<TAB>mod<TAB>name<TAB>1`, `cheat<TAB>mod<TAB>name<TAB>1` (crates/ibuilder-mods store.rs)
                let named = c[0] == "mod" ? 2 : (c[0] == "patch" || c[0] == "cheat") ? 3 : 0
                guard named > 0, c.count > named, !gone.contains(c[1]) else { continue }
                let key = c[..<named].joined(separator: "\t")
                guard !seen.contains(key) else { continue }
                here.insert(key)
                out.append(String(line))
            }
            seen.formUnion(here)
        }
        return out.map { $0 + "\n" }.joined()
    }

    /// The player's list of refused shaders with those the export knows of: the engine only adds to it, a key a line.
    static func mergeRefusedList(player: String, export: String) -> String {
        let keys = { (list: String) in list.split(whereSeparator: \.isNewline).map(String.init).filter { $0.count == 16 && $0.allSatisfy(\.isHexDigit) } }
        let own = Set(keys(player).map { $0.lowercased() })
        let new = keys(export).filter { !own.contains($0.lowercased()) }
        guard !new.isEmpty else { return player }
        return player + (player.isEmpty || player.hasSuffix("\n") ? "" : "\n") + new.joined(separator: "\n") + "\n"
    }

    /// The list of the shaders translated in play after a new export: the player's rows, then the export's for the shaders it has none of (`learned<TAB>0<TAB>stage<TAB>key<TAB>…`).
    static func mergeLearnedMap(player: String, export: String) -> String {
        func key(_ line: Substring) -> Substring? {
            let c = line.split(separator: "\t", omittingEmptySubsequences: false)
            return c.count > 3 && !line.hasPrefix("#") ? c[3] : nil
        }
        var have = Set(player.split(separator: "\n").compactMap(key))
        let new = export.split(separator: "\n").filter { key($0).map { have.insert($0).inserted } ?? false }
        guard !new.isEmpty else { return player }
        return player + (player.isEmpty || player.hasSuffix("\n") ? "" : "\n") + new.map { $0 + "\n" }.joined()
    }

    // MARK: The files imported by hand

    /// A RomFS.img of `size` bytes can be this export's: `expected` is what the manifest says was left out (0: it does not say).
    static func romfsFits(size: Int64, expected: Int64) -> Bool { expected <= 0 || size == expected }

    enum PackProblem: Equatable {
        /// the archive was not taken (damaged, cut short): the library of before is still there
        case refused
        /// it was taken, and is not this export's either
        case otherVersion
    }

    /// « Jouer » of an exported game. Not while a pack is copied or installed, even over a library that plays: the boot installs a waiting pack itself, on the same
    /// files, and two installations of one pack spoil it (it is then set aside as damaged).
    static func mayPlay(shadersReady: Bool, packBusy: Bool) -> Bool { shadersReady && !packBusy }

    /// What to say after an import that ended with a library. The core answers « there » as soon as one is, the earlier export's included.
    /// `replaced`: the library changed during the import; `outdated`: the one in place is not this export's.
    static func packProblem(outdated: Bool, replaced: Bool) -> PackProblem? {
        outdated ? (replaced ? .otherVersion : .refused) : nil
    }

    /// The library in Documents is the one the export's `pack.txt` describes: the same build of it. An export that does not say (`made`) is not judged. Only what names the library:
    /// a later build in iBuilderNX may add rows to a `pack.txt` whose shaders did not change.
    static func samePack(export: String?, installed: String?) -> Bool {
        func rows(_ text: String) -> [String: String] {
            var out: [String: String] = [:]
            for line in text.split(whereSeparator: \.isNewline) {
                let p = line.split(separator: "\t", maxSplits: 1, omittingEmptySubsequences: false)
                if p.count == 2 { out[String(p[0])] = String(p[1]) }
            }
            return out
        }
        let want = rows(export ?? "")
        guard want["made"] != nil else { return true }
        let have = rows(installed ?? "")
        return ["chain", "made", "shaders"].allSatisfy { want[$0] == have[$0] }
    }
}
