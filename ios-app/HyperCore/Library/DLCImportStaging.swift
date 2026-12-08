import Foundation

/// A DLC file picked in Files goes to its place in `games/` only once it is accepted (G-2.7, G-5.5): copied (cloned when it can be) into a hidden
/// folder next to it (`.dlc-import-<UUID>/`, which « Optimiser le stockage » frees when an import was killed: StorageLeftoverLogic), checked there,
/// then moved over the file of the same name. A refused file never replaces a file that was already there; a file already at its place is checked
/// where it is. Shared by the DLC sheet and the library's « Ajouter mise à jour ou DLC… ».
enum DLCImportStaging {
    /// `place` copies `src` to the given path (`GameImport.place`; `src` is readable, its security scope held by the caller), `check` judges a file
    /// (`DLCStore.check`). The result is `check`'s, or the copy's error said with the file's name.
    static func importFile<Found>(_ src: URL, to dest: URL, place: (_ src: URL, _ to: URL) throws -> Void,
                                  check: (URL) -> (found: [Found], refusal: String?)) -> (found: [Found], refusal: String?) {
        let name = dest.lastPathComponent
        // the file already in games/: checked where it is (a copy onto itself would be no copy at all)
        if src.standardizedFileURL.path == dest.standardizedFileURL.path { return check(dest) }
        let fm = FileManager.default
        // the staged copy keeps its name (the check's messages and the container's type read it)
        let staging = dest.deletingLastPathComponent().appendingPathComponent(".dlc-import-\(UUID().uuidString)", isDirectory: true)
        defer { try? fm.removeItem(at: staging) }
        let staged = staging.appendingPathComponent(name)
        try? fm.createDirectory(at: staging, withIntermediateDirectories: true)
        do { try place(src, staged) } catch { return ([], "\(name) (\(error.localizedDescription))") }
        let r = check(staged)
        if r.refusal != nil { return r }
        do {
            if fm.fileExists(atPath: dest.path) {
                _ = try fm.replaceItemAt(dest, withItemAt: staged)
            } else {
                try fm.moveItem(at: staged, to: dest)
            }
        } catch { return ([], "\(name) (\(error.localizedDescription))") }
        return r
    }
}
