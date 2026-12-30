import Foundation

/// The build files in Documents that a slot does not hold, and when they go (pure but for the files it is given: in the logic tests).
enum BuildSlotsLogic {
    /// What a build reads and writes under `extract/`, never kept in a slot: after a swap it is the previous game's, and a library made at « Jouer » was
    /// translated from that game's `main`.
    static let buildOnly = ["extract/ExeFS", "extract/rewrite", "extract/container.stamp"]

    /// Whether deleting `titleID` takes the finished build in Documents too: it is this game's, its folder is gone, nothing reads it.
    /// Left there, the game came back « prêt à jouer » as soon as a setting made its folder again, and `extract/` (gigabytes) stayed.
    static func takesBootFiles(owner: String?, titleID: String, finished: Bool, folderExists: Bool, running: Bool, activating: Bool) -> Bool {
        owner?.caseInsensitiveCompare(titleID) == .orderedSame && finished && !folderExists && !running && !activating
    }

    /// Takes the finished build out of `docs`: the stamp first (the game is not « built » any more, whatever happens next), `profile.tsv`, which names its
    /// owner, last.  The folders are renamed (`trashPrefix`, swept at launch) for the caller to delete: `extract/` can hold 100 000 files.
    static func takeBootFiles(in docs: URL, trashPrefix: String) -> [URL] {
        let fm = FileManager.default
        var trash: [URL] = []
        try? fm.removeItem(at: docs.appendingPathComponent("gameapp.framework"))
        for name in ["DmGameProbe.framework", "extract"] {
            let url = docs.appendingPathComponent(name), aside = docs.appendingPathComponent(trashPrefix + UUID().uuidString)
            if (try? fm.moveItem(at: url, to: aside)) != nil { trash.append(aside) } else { try? fm.removeItem(at: url) }
        }
        try? fm.removeItem(at: docs.appendingPathComponent("profile.tsv"))
        return trash
    }

    /// A build left paused in Documents, as the files say it (the app that paused it may be closed since): its title (`BuildSlots.pausedOwner`) and the file
    /// `gameapp.config` names (`BuildSlots.configGame`).
    struct DiskPause: Equatable {
        var titleId: String
        var configGame: String?
    }

    /// A card of the library, for `pausedCard`: its title, its file (imported or opened in place), and whether the game is on the device at all.
    struct Card {
        var titleId: String?
        var file: String?
        var local: Bool
    }

    /// The card that is the paused build, so that « Reprendre » and « Écarter » are somewhere again after a relaunch: without one every other game was refused with no
    /// button left.  The file the build was started from comes first (a title can have two), then a card of that title with a file; a file whose name has no title id is
    /// known by the config alone.  The config may name another game's later run (one that ended while it read its file): a card of another title is never taken, nor one
    /// of no title while the paused game has its own.
    static func pausedCard(_ pause: DiskPause, cards: [Card]) -> Int? {
        func ofTitle(_ c: Card) -> Bool { c.titleId?.caseInsensitiveCompare(pause.titleId) == .orderedSame }
        func ofFile(_ c: Card) -> Bool { c.file != nil && pause.configGame != nil && c.file?.caseInsensitiveCompare(pause.configGame ?? "") == .orderedSame }
        return cards.firstIndex { ofTitle($0) && ofFile($0) }
            ?? cards.firstIndex { ofTitle($0) && $0.file != nil }
            ?? cards.firstIndex { $0.titleId == nil && ofFile($0) }
            ?? cards.firstIndex { ofTitle($0) && $0.local }
            ?? cards.firstIndex(where: ofTitle)
    }

    /// Whether the build iOS ended (`noted`: its file, `stage`: the last one it reached) is the one whose files are paused in Documents (`owner`): by a title its file
    /// answers to, or by the config it wrote, once it had written its own profile (stage 2 on: before that `profile.tsv` is the build's before it).
    static func killedOwnsPause(noted: String, stage: Int, noteTitles: Set<String>, configGame: String?, owner: String) -> Bool {
        if noteTitles.contains(where: { $0.caseInsensitiveCompare(owner) == .orderedSame }) { return true }
        return stage >= 2 && configGame?.caseInsensitiveCompare(noted) == .orderedSame
    }

    /// Whether a `Documents/gameapp.continue` note makes the profile in `Documents` a paused build when no `<TID>.work` folder exists yet (e.g. rc 75 after stage 2).
    /// When `configGame` is known, `game=` in the note must match it (case-insensitive) so a stale note from another game never marks this profile paused.
    static func continueNoteMatches(noteText: String, configGame: String?) -> Bool {
        let noteGame = noteText.split(whereSeparator: \.isNewline).lazy
            .compactMap { line -> String? in
                let trimmed = line.trimmingCharacters(in: .whitespaces)
                guard trimmed.hasPrefix("game=") else { return nil }
                return String(trimmed.dropFirst(5)).trimmingCharacters(in: .whitespaces)
            }
            .first ?? ""
        guard !noteGame.isEmpty else { return false }
        guard let configGame, !configGame.isEmpty else { return true }
        return noteGame.caseInsensitiveCompare(configGame) == .orderedSame
    }

    /// Whether `file` is what the paused build reads, so that deleting it takes that build's files too.  `inSession`: the file of the build paused since the app
    /// opened (`ChainRunner.pausedContainer`); `owner`: the title paused on disk; `configGame`: `gameapp.config`'s file, which speaks for that build unless it
    /// answers to other titles only (a later run of another game wrote it), or to none while a file of the library answers to `owner` (`ownerHasFile`);
    /// `titles`: the title ids a file answers to.
    static func isPausedInput(_ file: String, inSession: String?, owner: String?, configGame: String?, ownerHasFile: Bool, titles: (String) -> Set<String>) -> Bool {
        if inSession?.caseInsensitiveCompare(file) == .orderedSame { return true }
        guard let owner else { return false }
        func ofOwner(_ t: Set<String>) -> Bool { t.contains { $0.caseInsensitiveCompare(owner) == .orderedSame } }
        if let configGame {
            let t = titles(configGame)
            if ofOwner(t) || (t.isEmpty && !ownerHasFile) { return configGame.caseInsensitiveCompare(file) == .orderedSame }
        }
        return ofOwner(titles(file))
    }
}

/// A controller presented once the one that is closing has gone (`TopPresenter`).  It ends once, with `present` or with `failed`, whether that is known at once or
/// after waits: whoever asked then does without (a button that stayed off until the question was answered comes back).  Pure: in the Swift gate.
enum PresentWhenReadyLogic {
    enum Host: Equatable { case none, closing, ready }
    static let tries = 15

    /// `host`: looked at again at each try.  `wait`: calls `next` once the screen may have changed; a second call of the same `next` does nothing.
    @MainActor
    static func run(attempt: Int = 0, host: @escaping @MainActor () -> Host, wait: @escaping @MainActor (_ next: @escaping @MainActor () -> Void) -> Void,
                    present: @escaping @MainActor () -> Void, failed: @escaping @MainActor () -> Void) {
        switch host() {
        case .none: failed()
        case .ready: present()
        case .closing:
            guard attempt < tries else { failed(); return }
            var taken = false
            wait {
                guard !taken else { return }
                taken = true
                run(attempt: attempt + 1, host: host, wait: wait, present: present, failed: failed)
            }
        }
    }
}
