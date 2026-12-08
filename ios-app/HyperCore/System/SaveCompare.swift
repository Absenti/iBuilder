import Foundation

/// Decides whether two save trees are the same, cheaply and correctly.  Pure: no app state, so it
/// can be compiled and tested on its own.
///
/// One entry per regular file: relative path, size, modification date.  The layouts (paths and
/// sizes) must match exactly.  Then, per file: same modification date and same size is taken as
/// identical (a clonefile or a copy keeps the date); otherwise the bytes are compared, so a
/// touched-but-equal file does not count as a change and a rewritten one never slips through.
enum SaveCompare {
    struct FileInfo: Equatable {
        let path: String
        let size: Int64
        let date: Date?
    }

    /// Regular files under `root`, sorted by relative path.  A single-file root yields one entry
    /// with an empty path.
    static func listing(of root: URL) -> [FileInfo] {
        let fm = FileManager.default
        var isDir: ObjCBool = false
        guard fm.fileExists(atPath: root.path, isDirectory: &isDir) else { return [] }
        let keys: [URLResourceKey] = [.isRegularFileKey, .fileSizeKey, .contentModificationDateKey]
        func info(_ url: URL, _ rel: String) -> FileInfo? {
            guard let v = try? url.resourceValues(forKeys: Set(keys)), v.isRegularFile == true else { return nil }
            return FileInfo(path: rel, size: Int64(v.fileSize ?? 0), date: v.contentModificationDate)
        }
        if !isDir.boolValue { return info(root, "").map { [$0] } ?? [] }
        var out: [FileInfo] = []
        let base = root.resolvingSymlinksInPath().path
        guard let e = fm.enumerator(at: root, includingPropertiesForKeys: keys, options: [], errorHandler: nil) else { return [] }
        while let url = e.nextObject() as? URL {
            var rel = url.resolvingSymlinksInPath().path
            if rel.hasPrefix(base) { rel.removeFirst(base.count) }
            while rel.hasPrefix("/") { rel.removeFirst() }
            if let f = info(url, rel) { out.append(f) }
        }
        return out.sorted { $0.path < $1.path }
    }

    /// Same relative paths and sizes, in the same order.
    static func sameLayout(_ a: [FileInfo], _ b: [FileInfo]) -> Bool {
        a.count == b.count && zip(a, b).allSatisfy { $0.path == $1.path && $0.size == $1.size }
    }

    /// nil when the layouts differ (the trees differ); otherwise the files whose dates differ and
    /// whose bytes therefore have to be compared.
    static func pathsNeedingContentCheck(_ a: [FileInfo], _ b: [FileInfo]) -> [String]? {
        guard sameLayout(a, b) else { return nil }
        return zip(a, b).filter { $0.0.date != $0.1.date }.map { $0.0.path }
    }

    static func identical(_ a: URL, _ b: URL) -> Bool {
        let la = listing(of: a), lb = listing(of: b)
        guard let check = pathsNeedingContentCheck(la, lb) else { return false }
        for rel in check {
            let ua = rel.isEmpty ? a : a.appendingPathComponent(rel)
            let ub = rel.isEmpty ? b : b.appendingPathComponent(rel)
            guard let da = try? Data(contentsOf: ua, options: .mappedIfSafe),
                  let db = try? Data(contentsOf: ub, options: .mappedIfSafe), da == db else { return false }
        }
        return true
    }
}
