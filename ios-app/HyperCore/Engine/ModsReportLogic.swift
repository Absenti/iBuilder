import Foundation

/// What the build chain and the boot say about each mod, read back for the mods sheet's badges.
///
/// - `games/<id>/cheats-report.tsv` (written at each start by `ibuilder-mods::boot`): one row per cheat file,
///   `mod \t file \t build id \t status \t sections kept \t sections set aside`, status one of `exact`, `relocated`, `other-build`,
///   `no-reference`, `unknown-build`.
/// - `games/<id>/mods-conflicts.tsv` (written by `ibuilder-mods::chain::plan` at each build): one row per pair of patches of different
///   mods writing the same bytes differently, `module \t first mod \t first patch \t second mod \t second patch \t 0xoffset \t bytes`;
///   the second is applied last, so its bytes are the ones the game runs.
/// - `games/<id>/mods-unapplied.tsv` (written by the same plan): `mod \t why`, the enabled mods whose code patches do not reach the game.
///
/// Pure: in the Swift gate.
enum ModsReportLogic {
    struct Cheats: Equatable {
        /// cheat files written for another build of the game and moved onto this one
        var relocatedFiles = 0
        /// sections of moved files that could not be placed (ambiguous or missing code), left out
        var setAside = 0
        /// files for another build, left out because a file for this build is there
        var otherBuild = 0
        /// files for another build with nothing to move them onto (no reference image of the game)
        var noReference = 0

        var isEmpty: Bool { relocatedFiles == 0 && setAside == 0 && otherBuild == 0 && noReference == 0 }
    }

    struct Conflict: Equatable {
        let other: String
        /// this mod's bytes are the ones kept (it is applied after `other`)
        let wins: Bool
    }

    struct FileConflict: Equatable {
        let other: String
        /// this mod's files are the ones kept (for RomFS/AOC, the first enabled mod wins)
        let wins: Bool
        let count: Int
        let sample: String
    }

    /// Why a mod's code patches were left out of the last build.
    enum Unapplied: String {
        /// none of them names a module of this version of the game
        case otherBuild = "other-build"
        /// for another game of a collection, whose code the build does not patch
        case otherProgram = "other-program"
    }

    static func deleteDisabled(exportedPlayer: Bool, hasCode: Bool) -> Bool {
        exportedPlayer && hasCode
    }

    static func unapplied(tsv: String) -> [String: Unapplied] {
        var out: [String: Unapplied] = [:]
        for line in tsv.split(whereSeparator: \.isNewline) {
            let f = line.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
            guard f.count >= 2, !f[0].isEmpty, let why = Unapplied(rawValue: f[1]) else { continue }
            out[f[0]] = why
        }
        return out
    }

    static func cheats(tsv: String) -> [String: Cheats] {
        var out: [String: Cheats] = [:]
        for line in tsv.split(whereSeparator: \.isNewline) {
            let f = line.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
            guard f.count >= 6, !f[0].isEmpty else { continue }
            var c = out[f[0], default: Cheats()]
            switch f[3] {
            case "relocated":
                if (Int(f[4]) ?? 0) > 0 { c.relocatedFiles += 1 }
                c.setAside += Int(f[5]) ?? 0
            case "other-build": c.otherBuild += 1
            case "no-reference", "unknown-build": c.noReference += 1
            default: break
            }
            out[f[0]] = c
        }
        return out.filter { !$0.value.isEmpty }
    }

    /// Per mod, the other mods it collides with, each once (several modules or patches of the same pair are one note), in the order the
    /// rows name them. A pair seen both ways (two patch files applied in different orders per module) counts as lost.
    static func conflicts(tsv: String) -> [String: [Conflict]] {
        var out: [String: [Conflict]] = [:]
        func note(_ mod: String, _ other: String, wins: Bool) {
            guard mod != other else { return }
            var list = out[mod, default: []]
            if let i = list.firstIndex(where: { $0.other == other }) {
                if list[i].wins && !wins { list[i] = Conflict(other: other, wins: false) }
            } else {
                list.append(Conflict(other: other, wins: wins))
            }
            out[mod] = list
        }
        for line in tsv.split(whereSeparator: \.isNewline) {
            let f = line.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
            guard f.count >= 7, !f[1].isEmpty, !f[3].isEmpty else { continue }
            note(f[1], f[3], wins: false)
            note(f[3], f[1], wins: true)
        }
        return out
    }

    /// Parses `ibuilder_mods_file_conflicts` TSV (`winner\tloser\tcount\tsample`): for RomFS/AOC overlays the first enabled mod wins.
    static func parseFileConflicts(tsv: String) -> [String: [FileConflict]] {
        var out: [String: [FileConflict]] = [:]
        func note(_ mod: String, _ other: String, wins: Bool, count: Int, sample: String) {
            guard mod != other else { return }
            var list = out[mod, default: []]
            if let i = list.firstIndex(where: { $0.other == other }) {
                let prev = list[i]
                let keptSample = prev.sample.isEmpty ? sample : prev.sample
                list[i] = FileConflict(other: other, wins: prev.wins && wins, count: prev.count + count, sample: keptSample)
            } else {
                list.append(FileConflict(other: other, wins: wins, count: count, sample: sample))
            }
            out[mod] = list
        }
        for line in tsv.split(whereSeparator: \.isNewline) {
            let f = line.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
            guard f.count >= 4, !f[0].isEmpty, !f[1].isEmpty, let count = Int(f[2]), count > 0 else { continue }
            note(f[0], f[1], wins: true, count: count, sample: f[3])
            note(f[1], f[0], wins: false, count: count, sample: f[3])
        }
        return out
    }
}

/// The catalogue of graphics mods the game page can suggest (#36, prepared): name, title id, game version, source URL, licence. It ships EMPTY
/// (`Mods.catalogueJSON`, or a `mods-catalogue.json` in the app's bundle); the page shows its section only when an entry matches the game. Nothing is downloaded:
/// an entry is a link the player opens.
struct GraphicsModEntry: Codable, Equatable {
    let name: String
    let titleID: String
    /// the game version the mod was made for: the update's raw version number as the build stamps it (`update.used` `version=`, « 0 » the base game), or « * » for any
    let gameVersion: String
    let sourceURL: String
    let licence: String

    enum CodingKeys: String, CodingKey {
        case name, titleID = "title_id", gameVersion = "game_version", sourceURL = "source_url", licence
    }
}

enum GraphicsModsCatalogue {
    /// The entries of a catalogue JSON array; a bad file, or an entry missing a field, an http(s) source or a licence, is dropped.
    static func parse(_ data: Data) -> [GraphicsModEntry] {
        guard let all = try? JSONDecoder().decode([GraphicsModEntry].self, from: data) else { return [] }
        return all.filter { e in
            !e.name.trimmingCharacters(in: .whitespaces).isEmpty
                && e.titleID.count == 16 && e.titleID.allSatisfy(\.isHexDigit)
                && !e.licence.trimmingCharacters(in: .whitespaces).isEmpty
                && (e.sourceURL.hasPrefix("https://") || e.sourceURL.hasPrefix("http://"))
        }
    }

    /// The entries for this game: the same title id (any case) and the game's version, or « * ». `gameVersion` nil (not known): only « * » entries.
    static func matches(_ entries: [GraphicsModEntry], titleID: String, gameVersion: String?) -> [GraphicsModEntry] {
        entries.filter { e in
            guard e.titleID.caseInsensitiveCompare(titleID) == .orderedSame else { return false }
            if e.gameVersion == "*" { return true }
            guard let gameVersion else { return false }
            return e.gameVersion == gameVersion
        }
    }
}
