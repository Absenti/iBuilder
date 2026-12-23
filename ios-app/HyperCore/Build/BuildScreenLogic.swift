import Foundation

/// What the build screens decide without SwiftUI (pure: in the logic tests).
enum BuildScreenLogic {
    /// A game of the shelf, as the chain can name it.
    struct Game: Equatable {
        let titleID: String?
        /// the file name of its container
        let container: String?
    }

    /// The game the chain's state (progress, buttons, result) is about, as an index in `games`: the container of the build, then its title id.  With several
    /// builds in the queue, the screen opened on the first one goes on with the next: the name, the cover and « Jouer » must follow (« Annuler » stops the
    /// build that runs, whatever the screen shows).  `container`: nil for a run that has none (a hot re-assembly); `runGameID`: nil when the last run was a play.
    static func subject(container: String?, runGameID: String?, among games: [Game]) -> Int? {
        func same(_ a: String?, _ b: String?) -> Bool {
            guard let a, let b, !a.isEmpty else { return false }
            return a.caseInsensitiveCompare(b) == .orderedSame
        }
        let ofFile = games.indices.filter { same(games[$0].container, container) }
        return ofFile.first { same(games[$0].titleID, runGameID) } ?? ofFile.first ?? games.indices.first { same(games[$0].titleID, runGameID) }
    }

    /// When stage `n` ended: the start of a later one, else the end of the run (« Signature » of a finished build went on counting), else not yet: `now`.
    static func stageEnd(_ n: Int, starts: [Int: Date], runEnded: Date?, now: Date) -> Date {
        starts.filter { $0.key > n }.values.min() ?? runEnded ?? now
    }

    /// Stage 2 stops between two modules (minutes on a big one), stage 3 between two shaders.
    static func pauseText(stage: Int) -> String {
        switch stage {
        case 2: String(localized: "Pause en cours (fin du module en cours, parfois une ou deux minutes)…")
        case 3: String(localized: "Pause en cours (fin du shader en cours)…")
        default: String(localized: "Pause en cours…")
        }
    }

    /// What a stop asked during stage 2 waits for, under « Pause en cours… » or « Annulation… »; nil when it is a matter of seconds.
    static func stopDetail(stage: Int) -> String? {
        stage == 2 ? String(localized: "fin du module en cours, parfois une ou deux minutes") : nil
    }

    /// The message of « Annuler le build ? ».
    static func cancelText(stage: Int) -> String {
        stage == 2
            ? String(localized: "Le build s'arrête après le module en cours, parfois une ou deux minutes. Les shaders déjà faits restent dans le cache ; les réglages, sauvegardes et couvertures ne sont jamais touchés.")
            : String(localized: "Le build s'arrête après le shader en cours. Les shaders déjà faits restent dans le cache ; les réglages, sauvegardes et couvertures ne sont jamais touchés.")
    }
}
