import Foundation

/// What a launch uses up before the core can still refuse it (« ferme l'app puis rouvre-la »): the program picked in a collection (`program.bin`, which the
/// core removes as it reads it) and the one-shot « Pré-compiler au prochain lancement ».  Read just before the boot, given back when no game ran, so the
/// launch after the reopening is the one the player asked for, not the collection's menu.  Pure files: in the Swift gate.
struct LaunchRequests: Equatable {
    let titleID: String
    /// nil: no program was asked for, or `program.bin` is another game's (the boot drops it)
    let program: Int?
    let programPayload: Data
    let precompile: Bool

    static func pending(titleID: String, gameDir: URL, documentsDir: URL) -> LaunchRequests {
        let program = ProgramSwitch.pendingIndex(for: titleID, documentsDir: documentsDir)
        let payload = program == nil ? Data() : Data((ProgramSwitch.stamp(documentsDir: documentsDir)?.data ?? Data()).dropFirst(4))
        return LaunchRequests(titleID: titleID, program: program, programPayload: payload,
                              precompile: !GpuArchivePrepLogic.armedPrecompile(gameDir: gameDir).isEmpty)
    }

    /// `withProgram` false: the player left the launch, a later « Jouer » opens the collection as usual.
    func giveBack(gameDir: URL, documentsDir: URL, withProgram: Bool = true) {
        if precompile { GpuArchivePrepLogic.armPrecompile(gameDir: gameDir) }
        // owned by this game: another collection started after the reopening must not open on this program
        if withProgram, let program { ProgramSwitch.writeRequest(index: program, payload: programPayload, owner: titleID, documentsDir: documentsDir) }
    }
}

/// Whose an answer about an iCloud save is (`CloudSavesBookmark`): each account of a game (1 to 8) has its own save folder, so its own conflict, its own
/// choice and its own « nouvelle partie ».
enum CloudSaveAccountLogic {
    /// The title and the account.  Account 1 is the bare title id, which every record written before the accounts were told apart already is.
    static func key(titleID: String, user: Int) -> String {
        let tid = titleID.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        return tid.isEmpty || user <= 1 ? tid : "\(tid)#\(user)"
    }

    /// Whether a boot settles a conflict noted before without asking: the iCloud folder is on (`DM_SAVE_SYNC`) and the engine is given no choice
    /// (`DM_SAVE_SYNC_CHOICE`: « Auto »), so the newest save wins.
    static func bootSettlesConflict(folder: String?, choice: String?) -> Bool {
        guard let folder, !folder.isEmpty, folder != "0" else { return false }
        return (choice ?? "").isEmpty
    }
}
