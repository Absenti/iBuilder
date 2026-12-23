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
        if name == "learned_shaders", c.last.map(String.init) == learnedMap { return .player }
        if name == "aoc" || buildFiles.contains(name) { return .build }
        if playerFiles.contains(name) || name == "save" || name.hasPrefix("save_") || name.hasPrefix("save.") { return .player }
        return .once
    }

    static let profilesFile = "custom-profiles.json"
    /// Which shaders were translated in play (`learned_shaders/b-<chain>/`, crates/ibuilder-pipeline shaders.rs).
    static let learnedMap = "learned_map.tsv"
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
