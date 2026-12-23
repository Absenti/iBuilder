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
}
