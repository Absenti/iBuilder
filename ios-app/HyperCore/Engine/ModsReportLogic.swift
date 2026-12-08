import Foundation

/// What the build chain and the boot say about each mod, read back for the mods sheet's badges.
///
/// - `games/<id>/cheats-report.tsv` (written at each start by `ibuilder-mods::boot`): one row per cheat file,
///   `mod \t file \t build id \t status \t sections kept \t sections set aside`, status one of `exact`, `relocated`, `other-build`,
///   `no-reference`, `unknown-build`.
/// - `games/<id>/mods-conflicts.tsv` (written by `ibuilder-mods::chain::plan` at each build): one row per pair of patches of different
///   mods writing the same bytes differently, `module \t first mod \t first patch \t second mod \t second patch \t 0xoffset \t bytes`;
///   the second is applied last, so its bytes are the ones the game runs.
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

    static func cheats(tsv: String) -> [String: Cheats] {
        var out: [String: Cheats] = [:]
        for line in tsv.split(whereSeparator: \.isNewline) {
            let f = line.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
            guard f.count >= 6, !f[0].isEmpty else { continue }
            var c = out[f[0], default: Cheats()]
            switch f[3] {
            case "relocated":
                c.relocatedFiles += 1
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
}
