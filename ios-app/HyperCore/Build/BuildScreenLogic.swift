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

    /// The room « Contrôle pré-vol » counts for the game's own files.  A dump folder is packed whole into RomFS.img and needs about its size.  A .nup, .nsp, .xci or
    /// block-compressed .nsz is read where it lies, unless it or its update was opened in place, outside Documents: then it is extracted in full too.  `measured`: what
    /// the core counts for a .nup (`Engine.nupGameBytes`), whose files are bigger than the .nup itself once extracted, or extracted wherever it is when it stores large
    /// ones as zstd frames, or what a solid .nsz takes (`solidBytes`); nil: not known (yet), or read in place.
    static func gameBytes(kind: String, size: Int64, openedInPlace: Bool, measured: Int64? = nil) -> Int64 {
        max(kind == "DUMP" || openedInPlace ? Int64(Double(size) * 1.1) : 0, measured ?? 0, 512 << 20)
    }

    /// The bytes of a container's NCAs decompressed, and those of its solid `.ncz` entries (`Engine.ncaBytes`).
    struct NcaBytes: Equatable, Sendable { var all: Int64; var solid: Int64 }

    /// What a build writes for solid `.nsz` / `.xcz` files (one zstd stream, not blocks), which it cannot read in place.  `program`, when the base or its update is
    /// solid: the RomFS image, and with an update the solid streams decoded on disk beside it (a base alone is written in its stream's order); nil: read in place.
    /// `dlc`: the images of the solid DLC.  `base` nil: not a container (.nup, dump folder), or not readable.
    static func solidBytes(base: NcaBytes?, update: NcaBytes?, dlcs: [NcaBytes]) -> (program: Int64?, dlc: Int64) {
        let dlc = dlcs.reduce(Int64(0)) { $0 + ($1.solid > 0 ? $1.all : 0) }
        guard let base else { return (nil, dlc) }
        let spilled = base.solid + (update?.solid ?? 0)
        guard spilled > 0 else { return (nil, dlc) }
        return (base.all + (update.map { $0.all + spilled } ?? 0), dlc)
    }

    /// Whether putting the game in « games » spares its extraction: a dump folder is packed wherever it is.
    /// For a `.nup`, a large `measured` extraction size means moving it into `Documents` still packs it (e.g. > 16 MB zstd).
    static func movingSparesExtraction(kind: String, openedInPlace: Bool, measured: Int64? = nil, size: Int64 = 0, solid: Bool = false) -> Bool {
        guard openedInPlace, kind != "DUMP", !solid else { return false }
        if kind.uppercased() == "NUP", let measured, size > 0, measured >= size / 2 { return false }
        return true
    }

    /// The message of « Annuler le build ? ».
    static func cancelText(stage: Int) -> String {
        stage == 2
            ? String(localized: "Le build s'arrête après le module en cours (parfois une ou deux minutes). Les shaders déjà faits restent dans le cache (jusqu'à 2 Go sans « Garder le cache ») ; tes réglages, sauvegardes et couvertures ne sont pas touchés.")
            : String(localized: "Le build s'arrête après le shader en cours. Les shaders déjà faits restent dans le cache (jusqu'à 2 Go sans « Garder le cache ») ; tes réglages, sauvegardes et couvertures ne sont pas touchés.")
    }
}
