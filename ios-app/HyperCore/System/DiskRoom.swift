import SwiftUI

/// What the player is told about the room on the storage: after the engine stopped a game for want of it, and before a game that may run short
/// (`DiskRoomLogic`).
@MainActor
enum DiskRoom {
    private static var told = false

    /// The window about a run the engine stopped, once.  `openStorage`: the « Stockage » button, nil where there is no such screen (an exported app).
    static func tellStop(_ verdict: RunJournal.Verdict, openStorage: (() -> Void)?) {
        guard DiskRoomLogic.shouldTell(diskFull: verdict.diskFull, told: told) else { return }
        told = true
        var actions = [TopPresenter.Action(title: "OK", kind: .cancel)]
        if let openStorage { actions.append(.init(title: String(localized: "Stockage"), run: openStorage)) }
        TopPresenter.alert(title: String(localized: "\(name(of: verdict.game)) s'est arrêté : pas assez de place"),
                           message: stopText(verdict.stop), actions: actions, id: "disk-full-alert")
    }

    private static func stopText(_ stop: DiskRoomLogic.StopFigures?) -> String {
        guard let stop else {
            return String(localized: "Ce n'est pas un plantage. Le jeu écrit une partie de sa mémoire sur le stockage, et la place vraiment libre est devenue trop faible. Supprime un jeu ou des fichiers, puis relance ce jeu : pas besoin de reconstruire.")
        }
        func size(_ gb: Double) -> String { byteText(DiskRoomLogic.bytes(engineGB: gb)) }
        guard let shown = stop.shown else {
            return String(localized: "Ce n'est pas un plantage. Le jeu écrit une partie de sa mémoire sur le stockage, et il ne restait que \(size(stop.free)) vraiment libres. Supprime un jeu ou des fichiers, puis relance ce jeu : pas besoin de reconstruire.")
        }
        return String(localized: "Ce n'est pas un plantage. Le jeu écrit une partie de sa mémoire sur le stockage, et il ne restait que \(size(stop.free)) vraiment libres. iOS affiche \(size(shown)), mais une partie est encore occupée par des fichiers qu'il n'a pas effacés. Supprime un jeu ou des fichiers, puis relance ce jeu : pas besoin de reconstruire.")
    }

    private static func name(of titleID: String) -> String {
        if ExportedGame.isPlayer, let entry = ExportedGame.entry { return entry.name }
        guard !titleID.isEmpty else { return String(localized: "Le jeu") }
        let dir = Engine.gameDir(titleID)
        return GameTitleFormatter.validCachedTitle(try? String(contentsOf: dir.appendingPathComponent("name.txt"), encoding: .utf8))
            ?? LibraryStore.fallbackName(id: titleID, dir: dir) ?? titleID.uppercased()
    }

    /// The space really free for the game's files: `f_bavail`, as the engine reads it.  Not `Engine.freeBytes`, which counts what the system can purge.
    private static func freeBytes() -> Int64 {
        var fs = statfs()
        guard statfs(Engine.documents.path, &fs) == 0 else { return -1 }
        return Int64(fs.f_bavail) * Int64(fs.f_bsize)
    }

    /// Asks before a game that may be stopped for want of room; never blocks it.
    static func guardPlay(_ game: GameEntry, cancelled: @escaping () -> Void, proceed: @escaping () -> Void) {
        let id = game.id, documents = Engine.documents, bundle = Bundle.main.bundleURL
        Task { @MainActor in
            let fit = await Task.detached(priority: .userInitiated) { MemoryFitView.load(titleID: id, documents: documents, bundle: bundle) }.value
            let free = freeBytes()
            guard let short = DiskRoomLogic.shortfall(files: fit.files, pool: fit.pool, free: free) else { proceed(); return }
            RunJournal.app("jeu \(game.name) : \(free) octets vraiment libres, \(short) à libérer pour le pire cas de ses fichiers de mémoire, question avant de jouer")
            TopPresenter.alertBehindDismissal(
                title: String(localized: "Peu de place libre"),
                message: String(localized: "Il ne reste que \(byteText(free)) vraiment libres. \(game.name) risque de s'arrêter en cours de partie. Libère environ \(byteText(short))."),
                actions: [
                    .init(title: String(localized: "Jouer quand même"), run: proceed),
                    .init(title: String(localized: "Annuler"), kind: .cancel, run: cancelled),
                ], id: "disk-room-alert", otherwise: proceed)   // nothing to present on: never block a game on an alert that cannot show
        }
    }
}
