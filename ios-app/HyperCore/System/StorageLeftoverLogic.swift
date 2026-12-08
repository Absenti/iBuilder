import Foundation

/// Which entries « Optimiser le stockage » (`StorageOptimizer.report`) counts as what an interrupted copy, import, swap or build left behind.
/// Pure: in the logic tests.
enum StorageLeftoverLogic {
    /// Nothing still being written is this old: a `.part` no transfer is writing, an import's or a re-assembly's staging folder.
    static let stagingMinAge: TimeInterval = 6 * 3600
    /// A half-written slot (`slots/.<id>.tmp`) this old is not being written.
    static let slotTmpMinAge: TimeInterval = 3600

    /// Where an entry lies: directly in Documents, or directly in `games/`.
    enum Place { case documents, games }

    /// An entry directly in Documents or `games/`; `age`: since its newest modification (a folder's contents included), asked only for the
    /// names that need it.
    static func isLeftover(name: String, in place: Place, age: @autoclosure () -> TimeInterval, transfersRunning: Bool) -> Bool {
        if name.hasSuffix(".part") {
            // a transfer may be writing it: never while one runs, and never a fresh one (an import copy has no transfer to ask)
            return !transfersRunning && age() > stagingMinAge
        }
        if name.hasPrefix(".restauration-") || name == ".slot-trash" { return true }
        switch place {
        case .games:
            // DLCSheet's import staging (`.dlc-import-<UUID>/`): its `defer` does not run when the app is killed mid-copy or mid-check
            return name.hasPrefix(".dlc-import-") && age() > stagingMinAge
        case .documents:
            // the framework re-assembly's staging (`assemble::reassemble_from_flat`), otherwise removed only by the next re-assembly; the copy of the
            // framework the Oodle decoder was loaded from (`oodle::load_copy`), otherwise removed only by the next build (100–300 MB once the clone
            // diverged). A copy still mapped by this session may go too: dyld keeps its pages, and a later copy of the same build is the same image
            return (name == ".reassembly" || name == ".oodle-load") && age() > stagingMinAge
        }
    }

    /// An entry of `slots/`, measured once the library has loaded.  A half-written slot is one once stale.  A slot of a game the library
    /// lists, or the active game's, never is.  An unfinished one (no `COMPLETE`) of a game the library does not list is; a whole one only
    /// when its game folder (`games/<id>`) is gone from the disk too: the library may not list a game mid-import, a deleted game's folder
    /// is gone (`BuildSlots.remove` takes its slot, but a slot kept before that rule, or a folder deleted from Fichiers, stays).
    static func isLeftoverSlot(name: String, age: TimeInterval, complete: Bool, inLibrary: Bool, isActive: Bool, gameFolderExists: Bool) -> Bool {
        if name.hasPrefix(".") { return name.hasSuffix(".tmp") && age > slotTmpMinAge }
        if inLibrary || isActive { return false }
        return !complete || !gameFolderExists
    }
}
