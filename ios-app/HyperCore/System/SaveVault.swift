import CryptoKit
import Foundation

/// « Frise des sauvegardes » : the content-addressed store behind the save snapshots.  No UIKit, no SwiftUI, no app state: every function takes
/// the folders it works on, so the whole store is compiled and exercised on macOS by `scripts/gate-swift-tests.sh`.
///
/// LAYOUT, per game (`Documents/Saves/<TitleID>/`):
///   `.blobs/<2 hex>/<sha-256>`   one file per distinct content, written once (temp + fsync + rename), read-only, never modified
///   `<horodatage>[-label]/manifest.json`   a snapshot: format 2, `entries` = path → sha-256, size, POSIX mode (+ mtime, only a hint)
///   `<horodatage>[-label]/save/`   a LEGACY snapshot (format 1, a full APFS clone or copy): still listed and restorable, migrated lazily
/// Hidden names (`.blobs`, `.pending-*`, `.trash-*`, `.legacy-save-*`) never list as snapshots.
///
/// CRASH SAFETY.  A blob is visible under its name only once complete (rename of an fsynced temp).  A snapshot becomes visible only by the
/// rename of a hidden `.pending-*` folder that already holds its fsynced manifest, written after every blob it names.  A migration commits by
/// renaming the new manifest over the old one only after every blob is re-hashed and the legacy payload is re-hashed again and found equal;
/// the payload is removed only after that commit.  Blobs leave only through `gc`, which refuses to run when any snapshot's references are
/// unknown.  Every mutation of a game's store holds that store's lock, so a GC never sees a half-made snapshot of this process.
enum SaveVault {
    static let format = 2
    static let method = "dedup"

    // MARK: - Model

    struct FileEntry: Codable, Hashable {
        var path: String
        /// lowercase hex SHA-256 of the bytes
        var hash: String
        var size: Int64
        /// POSIX permission bits
        var mode: Int
        /// seconds since 1970: lets an unchanged file skip hashing next time (never part of the content's identity)
        var mtime: Double?
    }

    struct Manifest: Codable, Equatable {
        var format: Int?
        var titleID: String?
        var date: Date?
        var origin: String?
        var label: String?
        var pinned: Bool?
        var bytes: Int64?
        /// number of files (the key format 1 already used for that count)
        var files: Int?
        var method: String?
        var app: String?
        var note: String?
        var entries: [FileEntry]?
        var dirs: [String]?
        /// the method of the full copy a migrated snapshot came from
        var migratedFrom: String?

        enum CodingKeys: String, CodingKey {
            case format, titleID, date, origin, label, pinned, bytes, files, method, app, note, entries, dirs, migratedFrom
        }

        init(format: Int? = nil, titleID: String? = nil, date: Date? = nil, origin: String? = nil, label: String? = nil, pinned: Bool? = nil,
             bytes: Int64? = nil, files: Int? = nil, method: String? = nil, app: String? = nil, note: String? = nil,
             entries: [FileEntry]? = nil, dirs: [String]? = nil, migratedFrom: String? = nil) {
            self.format = format; self.titleID = titleID; self.date = date; self.origin = origin; self.label = label; self.pinned = pinned
            self.bytes = bytes; self.files = files; self.method = method; self.app = app; self.note = note
            self.entries = entries; self.dirs = dirs; self.migratedFrom = migratedFrom
        }

        /// Lenient on the date (format 1 wrote it without fractional seconds, an unreadable date is no date), strict on the rest.
        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            format = try c.decodeIfPresent(Int.self, forKey: .format)
            titleID = try c.decodeIfPresent(String.self, forKey: .titleID)
            if let s = try? c.decodeIfPresent(String.self, forKey: .date) { date = SaveVault.parseDate(s) } else { date = nil }
            origin = try c.decodeIfPresent(String.self, forKey: .origin)
            label = try c.decodeIfPresent(String.self, forKey: .label)
            pinned = try c.decodeIfPresent(Bool.self, forKey: .pinned)
            bytes = try c.decodeIfPresent(Int64.self, forKey: .bytes)
            files = try c.decodeIfPresent(Int.self, forKey: .files)
            method = try c.decodeIfPresent(String.self, forKey: .method)
            app = try c.decodeIfPresent(String.self, forKey: .app)
            note = try c.decodeIfPresent(String.self, forKey: .note)
            entries = try c.decodeIfPresent([FileEntry].self, forKey: .entries)
            dirs = try c.decodeIfPresent([String].self, forKey: .dirs)
            migratedFrom = try c.decodeIfPresent(String.self, forKey: .migratedFrom)
        }

        func encode(to encoder: Encoder) throws {
            var c = encoder.container(keyedBy: CodingKeys.self)
            try c.encodeIfPresent(format, forKey: .format)
            try c.encodeIfPresent(titleID, forKey: .titleID)
            try c.encodeIfPresent(date.map(SaveVault.formatDate), forKey: .date)
            try c.encodeIfPresent(origin, forKey: .origin)
            try c.encodeIfPresent(label, forKey: .label)
            try c.encodeIfPresent(pinned, forKey: .pinned)
            try c.encodeIfPresent(bytes, forKey: .bytes)
            try c.encodeIfPresent(files, forKey: .files)
            try c.encodeIfPresent(method, forKey: .method)
            try c.encodeIfPresent(app, forKey: .app)
            try c.encodeIfPresent(note, forKey: .note)
            try c.encodeIfPresent(entries, forKey: .entries)
            try c.encodeIfPresent(dirs, forKey: .dirs)
            try c.encodeIfPresent(migratedFrom, forKey: .migratedFrom)
        }

        /// A format-2 manifest: its content is `entries`, stored in the blobs.
        var isDeduplicated: Bool { (format ?? 1) >= 2 && entries != nil }
    }

    /// The files and folders of a tree, as a snapshot records them.
    struct Tree: Equatable {
        var entries: [FileEntry]
        var dirs: [String]
        var bytes: Int64 { entries.reduce(0) { $0 + $1.size } }
    }

    struct ChangedFile: Hashable {
        let old: FileEntry
        let new: FileEntry
    }

    /// What changed from one tree to another (`from` is the older one).
    struct Diff: Equatable {
        var added: [FileEntry] = []
        var removed: [FileEntry] = []
        var changed: [ChangedFile] = []
        var isEmpty: Bool { added.isEmpty && removed.isEmpty && changed.isEmpty }
        var count: Int { added.count + removed.count + changed.count }
        /// logical size of `to` minus logical size of `from`
        var byteDelta: Int64 = 0
    }

    enum VaultError: Error, CustomStringConvertible {
        case notADirectory(String)
        case unsafePath(String)
        case missingBlob(String)
        case corruptBlob(String)
        case walk(String)
        case changedDuringMigration(String)
        case io(String)

        var description: String {
            switch self {
            case .notADirectory(let p): "pas un dossier : \(p)"
            case .unsafePath(let p): "chemin refusé : \(p)"
            case .missingBlob(let p): "contenu absent : \(p)"
            case .corruptBlob(let p): "contenu abîmé : \(p)"
            case .walk(let p): "lecture impossible : \(p)"
            case .changedDuringMigration(let p): "copie modifiée pendant la migration : \(p)"
            case .io(let p): p
            }
        }
    }

    // MARK: - Pure logic

    /// A path a manifest may name: relative, no `..`, no empty or `.` component.  A crafted manifest cannot write outside the folder it fills.
    static func isSafeRelativePath(_ p: String) -> Bool {
        guard !p.isEmpty, !p.hasPrefix("/"), !p.contains("\0") else { return false }
        for part in p.split(separator: "/", omittingEmptySubsequences: false) {
            if part.isEmpty || part == "." || part == ".." { return false }
        }
        return true
    }

    /// 64 lowercase hex characters.
    static func isBlobName(_ n: String) -> Bool {
        n.count == 64 && n.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
    }

    static func diff(from old: [FileEntry], to new: [FileEntry]) -> Diff {
        let o = Dictionary(old.map { ($0.path, $0) }, uniquingKeysWith: { a, _ in a })
        let n = Dictionary(new.map { ($0.path, $0) }, uniquingKeysWith: { a, _ in a })
        var d = Diff()
        for e in new.sorted(by: { $0.path < $1.path }) {
            if let before = o[e.path] {
                if before.hash != e.hash || before.size != e.size || before.mode != e.mode { d.changed.append(ChangedFile(old: before, new: e)) }
            } else {
                d.added.append(e)
            }
        }
        d.removed = old.filter { n[$0.path] == nil }.sorted { $0.path < $1.path }
        d.byteDelta = new.reduce(0) { $0 + $1.size } - old.reduce(0) { $0 + $1.size }
        return d
    }

    /// Same files (path, bytes, mode) and same folders.  The mtime is not content.
    static func sameContent(_ a: Tree, _ b: Tree) -> Bool {
        diff(from: a.entries, to: b.entries).isEmpty && Set(a.dirs) == Set(b.dirs)
    }

    /// For a timeline listed newest first: what each snapshot changed against the one before it (nil for the oldest, or when either side is
    /// a legacy copy whose files are not known).
    static func deltas(newestFirst trees: [[FileEntry]?]) -> [Diff?] {
        trees.indices.map { i in
            guard i + 1 < trees.count, let new = trees[i], let old = trees[i + 1] else { return nil }
            return diff(from: old, to: new)
        }
    }

    /// The bytes the distinct contents of these trees occupy once.
    static func uniqueBytes(_ trees: [[FileEntry]]) -> Int64 {
        var seen = Set<String>()
        var total: Int64 = 0
        for t in trees { for e in t where seen.insert(e.hash).inserted { total += e.size } }
        return total
    }

    /// What deleting `removing` would free once the GC runs: the contents no tree of `keeping` names.
    static func exclusiveBytes(removing: [[FileEntry]], keeping: [[FileEntry]]) -> Int64 {
        let kept = Set(keeping.flatMap { $0.map(\.hash) })
        var seen = Set<String>()
        var total: Int64 = 0
        for t in removing { for e in t where !kept.contains(e.hash) && seen.insert(e.hash).inserted { total += e.size } }
        return total
    }

    /// The blobs no snapshot names.  `referenced` holds one set per snapshot; a nil one is a snapshot whose references cannot be read, and
    /// then nothing is collected (nil): an unknown reference is never taken for no reference.
    static func unreferenced(stored: Set<String>, referenced: [Set<String>?]) -> Set<String>? {
        var all = Set<String>()
        for r in referenced {
            guard let r else { return nil }
            all.formUnion(r)
        }
        return stored.subtracting(all)
    }

    struct RetentionPolicy: Equatable {
        /// every automatic snapshot younger than this is kept
        var keepAllWithin: TimeInterval = 24 * 3600
        /// then the newest of each day up to this age, then the newest of each week
        var dailyWithin: TimeInterval = 14 * 24 * 3600
        static let standard = RetentionPolicy()
    }

    struct RetentionItem: Equatable {
        let id: String
        let date: Date
        let isAuto: Bool
        let pinned: Bool
    }

    /// The snapshots to keep.  Manual ones (and every non-`auto` origin: before a restore, an import, a deletion) and pinned ones are always
    /// kept; the newest automatic one too (the next automatic snapshot compares with it).  Automatic ones: all from the last 24 h, then the
    /// newest of each calendar day up to 2 weeks, then the newest of each week (`yearForWeekOfYear` / `weekOfYear` of `calendar`).
    static func retained(_ items: [RetentionItem], now: Date, policy: RetentionPolicy = .standard, calendar: Calendar = .current) -> Set<String> {
        var keep = Set<String>()
        for it in items where !it.isAuto || it.pinned { keep.insert(it.id) }
        let autos = items.filter { $0.isAuto && !$0.pinned }
            .sorted { $0.date == $1.date ? $0.id > $1.id : $0.date > $1.date }
        if let newest = autos.first { keep.insert(newest.id) }
        var buckets = Set<String>()
        for it in autos {
            let age = now.timeIntervalSince(it.date)
            if age < policy.keepAllWithin { keep.insert(it.id); continue }
            let key: String
            if age < policy.dailyWithin {
                let c = calendar.dateComponents([.year, .month, .day], from: it.date)
                key = "d\(c.year ?? 0)-\(c.month ?? 0)-\(c.day ?? 0)"
            } else {
                let c = calendar.dateComponents([.yearForWeekOfYear, .weekOfYear], from: it.date)
                key = "w\(c.yearForWeekOfYear ?? 0)-\(c.weekOfYear ?? 0)"
            }
            if buckets.insert(key).inserted { keep.insert(it.id) }
        }
        return keep
    }

    /// `2026-11-27_14-32-05-avant-restauration` → `avant-restauration`; `…-avant-import-2` → `avant-import`; a bare stamp or `…_05-3` → nil.
    static func labelFromFolder(_ folder: String) -> String? {
        let stampLength = 19   // yyyy-MM-dd_HH-mm-ss
        guard folder.count > stampLength + 1 else { return nil }
        let i = folder.index(folder.startIndex, offsetBy: stampLength)
        guard folder[i] == "-" else { return nil }
        var rest = String(folder[folder.index(after: i)...])
        if let dash = rest.lastIndex(of: "-"), dash != rest.startIndex,
           rest[rest.index(after: dash)...].allSatisfy(\.isNumber), rest.index(after: dash) != rest.endIndex {
            rest = String(rest[..<dash])
        }
        if rest.allSatisfy(\.isNumber) { return nil }
        return rest.isEmpty ? nil : rest
    }

    /// The origin a legacy snapshot without a readable manifest most likely had, from the label its folder carries.  nil: unknown.
    static func inferOrigin(folder: String) -> String? {
        switch labelFromFolder(folder) {
        case "avant-restauration": "avant-restauration"
        case "avant-import": "avant-import"
        case "avant la suppression", "pendant-la-partie": "manuelle"
        default: nil
        }
    }

    /// `2026-11-27_14-32-05` + `-label`: what the folder of a new snapshot is called (a `-2`, `-3` is added when the second is taken).
    static func folderName(date: Date, label: String?) -> String {
        let f = DateFormatter()
        f.locale = Locale(identifier: "en_US_POSIX")
        f.dateFormat = "yyyy-MM-dd_HH-mm-ss"
        let clean = label.map { l -> String in
            var t = l.replacingOccurrences(of: "/", with: "-").replacingOccurrences(of: ":", with: "-")
                .trimmingCharacters(in: .whitespacesAndNewlines)
            while t.hasPrefix(".") { t.removeFirst() }
            return String(t.prefix(60))
        }
        return f.string(from: date) + ((clean?.isEmpty == false) ? "-\(clean!)" : "")
    }

    static func parseDate(_ s: String) -> Date? {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        if let d = f.date(from: s) { return d }
        f.formatOptions = [.withInternetDateTime]
        return f.date(from: s)
    }

    static func formatDate(_ d: Date) -> String {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return f.string(from: d)
    }

    // MARK: - Store

    struct Store {
        /// `Documents/Saves/<TitleID>`
        let root: URL
        var blobs: URL { root.appendingPathComponent(".blobs", isDirectory: true) }
        var scratch: URL { blobs.appendingPathComponent(".tmp", isDirectory: true) }
        func blob(_ hash: String) -> URL {
            blobs.appendingPathComponent(String(hash.prefix(2)), isDirectory: true).appendingPathComponent(hash)
        }
    }

    /// A snapshot folder as found on disk.
    struct Stored {
        let folder: String
        let dir: URL
        /// nil: no manifest, or one that could not be read (`manifestUnreadable`)
        let manifest: Manifest?
        let manifestUnreadable: Bool
        /// a format-1 `save/` folder is there
        let legacyPayload: Bool
        let date: Date
        let origin: String?

        var isDeduplicated: Bool { manifest?.isDeduplicated == true }
        var isAuto: Bool { origin == "auto" }
        var pinned: Bool { manifest?.pinned == true }
        var payload: URL { dir.appendingPathComponent("save", isDirectory: true) }
        /// the blobs it names; nil when they cannot be known (an unreadable manifest and no legacy copy to fall back on)
        var references: Set<String>? {
            if let m = manifest, m.isDeduplicated { return Set(m.entries!.map(\.hash)) }
            if manifestUnreadable && !legacyPayload { return nil }
            if let m = manifest, (m.format ?? 1) >= 2 { return nil }   // a format 2 without entries: broken, references unknown
            return []
        }
    }

    // MARK: Locks

    private static let registryLock = NSLock()
    private static var locks: [String: NSRecursiveLock] = [:]

    /// Every mutation of one game's store runs under its lock (recursive: a snapshot runs the migration and the GC inside).
    static func withLock<T>(_ store: Store, _ body: () throws -> T) rethrows -> T {
        let key = store.root.standardizedFileURL.path
        registryLock.lock()
        let lock: NSRecursiveLock
        if let l = locks[key] { lock = l } else { lock = NSRecursiveLock(); locks[key] = lock }
        registryLock.unlock()
        lock.lock()
        defer { lock.unlock() }
        return try body()
    }

    // MARK: Low-level file work

    static func sha256(_ url: URL) throws -> (hash: String, size: Int64) {
        let h = try FileHandle(forReadingFrom: url)
        defer { try? h.close() }
        var hasher = SHA256()
        var size: Int64 = 0
        while true {
            let chunk = try h.read(upToCount: 1 << 20) ?? Data()
            if chunk.isEmpty { break }
            hasher.update(data: chunk)
            size += Int64(chunk.count)
        }
        return (hasher.finalize().map { String(format: "%02x", $0) }.joined(), size)
    }

    private static func fsyncPath(_ url: URL) {
        let fd = open(url.path, O_RDONLY)
        guard fd >= 0 else { return }
        _ = fsync(fd)
        close(fd)
    }

    private static func renameItem(_ from: URL, _ to: URL) throws {
        guard rename(from.path, to.path) == 0 else {
            throw VaultError.io("rename \(from.lastPathComponent) → \(to.lastPathComponent) : \(String(cString: strerror(errno)))")
        }
    }

    /// temp beside the target + fsync + rename over it: the target is the old file or the new one, never a half.
    static func atomicWrite(_ data: Data, to url: URL) throws {
        let tmp = url.deletingLastPathComponent().appendingPathComponent(".\(url.lastPathComponent).tmp-\(UUID().uuidString)")
        do {
            try data.write(to: tmp)
            fsyncPath(tmp)
            try renameItem(tmp, url)
        } catch {
            try? FileManager.default.removeItem(at: tmp)
            throw error
        }
    }

    private static func fileSize(_ url: URL) -> Int64? {
        guard let a = try? FileManager.default.attributesOfItem(atPath: url.path),
              (a[.type] as? FileAttributeType) == .typeRegular else { return nil }
        return (a[.size] as? NSNumber)?.int64Value
    }

    private static func isDirectory(_ url: URL) -> Bool {
        var d: ObjCBool = false
        return FileManager.default.fileExists(atPath: url.path, isDirectory: &d) && d.boolValue
    }

    /// What a folder takes on disk (allocated size of every file under it).
    static func diskBytes(_ url: URL) -> Int64 {
        let keys: [URLResourceKey] = [.totalFileAllocatedSizeKey, .fileSizeKey, .isRegularFileKey]
        guard let e = FileManager.default.enumerator(at: url, includingPropertiesForKeys: keys, options: [], errorHandler: nil) else { return 0 }
        var total: Int64 = 0
        while let f = e.nextObject() as? URL {
            guard let v = try? f.resourceValues(forKeys: Set(keys)), v.isRegularFile == true else { continue }
            total += Int64(v.totalFileAllocatedSize ?? v.fileSize ?? 0)
        }
        return total
    }

    static let encoder: JSONEncoder = {
        let e = JSONEncoder()
        e.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        return e
    }()

    // MARK: Walking a tree

    struct WalkedFile {
        let path: String
        let size: Int64
        let mode: Int
        let mtime: Double?
    }

    /// Regular files and folders under `root`, relative paths sorted.  Symbolic links and special files are not part of a save and are skipped;
    /// a folder that cannot be read fails the walk (an incomplete snapshot is never taken for a complete one).
    static func walk(_ root: URL) throws -> (files: [WalkedFile], dirs: [String]) {
        let fm = FileManager.default
        guard isDirectory(root) else { throw VaultError.notADirectory(root.lastPathComponent) }
        var failure: String?
        guard let e = fm.enumerator(at: root, includingPropertiesForKeys: nil, options: [], errorHandler: { url, _ in
            failure = url.lastPathComponent
            return false
        }) else { throw VaultError.walk(root.lastPathComponent) }
        let base = root.standardizedFileURL.pathComponents
        let baseResolved = root.resolvingSymlinksInPath().pathComponents
        var files: [WalkedFile] = []
        var dirs: [String] = []
        while let url = e.nextObject() as? URL {
            let comps = url.standardizedFileURL.pathComponents
            let rel: String
            if comps.count > base.count, Array(comps.prefix(base.count)) == base {
                rel = comps.dropFirst(base.count).joined(separator: "/")
            } else {
                let r = url.resolvingSymlinksInPath().pathComponents
                guard r.count > baseResolved.count, Array(r.prefix(baseResolved.count)) == baseResolved else { throw VaultError.walk(url.lastPathComponent) }
                rel = r.dropFirst(baseResolved.count).joined(separator: "/")
            }
            guard isSafeRelativePath(rel) else { throw VaultError.unsafePath(rel) }
            let a = try fm.attributesOfItem(atPath: url.path)
            switch a[.type] as? FileAttributeType {
            case .typeDirectory?:
                dirs.append(rel)
            case .typeRegular?:
                files.append(WalkedFile(path: rel,
                                        size: (a[.size] as? NSNumber)?.int64Value ?? 0,
                                        mode: (a[.posixPermissions] as? NSNumber)?.intValue ?? 0o644,
                                        mtime: (a[.modificationDate] as? Date)?.timeIntervalSince1970))
            default:
                continue
            }
        }
        if let failure { throw VaultError.walk(failure) }
        return (files.sorted { $0.path < $1.path }, dirs.sorted())
    }

    /// Hashes every file of `root` without storing anything (the live save compared with a snapshot, a legacy copy checked again).
    /// `reuse`: entries whose size and mtime still match are taken as they are, without reading the file.
    static func scan(_ root: URL, reuse: [String: FileEntry] = [:]) throws -> Tree {
        let w = try walk(root)
        var entries: [FileEntry] = []
        for f in w.files {
            if let prev = reuse[f.path], prev.size == f.size, sameMtime(prev.mtime, f.mtime) {
                entries.append(FileEntry(path: f.path, hash: prev.hash, size: f.size, mode: f.mode, mtime: f.mtime))
                continue
            }
            let h = try sha256(root.appendingPathComponent(f.path))
            entries.append(FileEntry(path: f.path, hash: h.hash, size: h.size, mode: f.mode, mtime: f.mtime))
        }
        return Tree(entries: entries, dirs: w.dirs)
    }

    private static func sameMtime(_ a: Double?, _ b: Double?) -> Bool {
        guard let a, let b else { return false }
        return abs(a - b) < 0.000_001
    }

    /// Stores the bytes of `src` (if no blob has them yet) and returns their hash.  The blob is named after the hash of ITS OWN bytes (the
    /// copy is hashed, not the source), so a source written meanwhile can never leave a blob whose name lies.
    static func storeBlob(copying src: URL, into store: Store) throws -> (hash: String, size: Int64) {
        let fm = FileManager.default
        let first = try sha256(src)
        if fileSize(store.blob(first.hash)) == first.size { return first }
        try fm.createDirectory(at: store.scratch, withIntermediateDirectories: true)
        let tmp = store.scratch.appendingPathComponent(UUID().uuidString)
        defer { try? fm.removeItem(at: tmp) }
        try fm.copyItem(at: src, to: tmp)   // an APFS clone where the volume allows it
        let stored = try sha256(tmp)
        let dest = store.blob(stored.hash)
        if fileSize(dest) == stored.size { return stored }
        try fm.createDirectory(at: dest.deletingLastPathComponent(), withIntermediateDirectories: true)
        try? fm.setAttributes([.posixPermissions: NSNumber(value: 0o444)], ofItemAtPath: tmp.path)
        fsyncPath(tmp)
        try renameItem(tmp, dest)
        return stored
    }

    /// Stores every file of `tree` and returns what a manifest records.  `reuse`: the newest snapshot's entries, whose blobs are taken
    /// again without reading a file whose size and mtime did not move.
    static func ingest(_ tree: URL, into store: Store, reuse: [String: FileEntry] = [:]) throws -> Tree {
        let w = try walk(tree)
        var entries: [FileEntry] = []
        for f in w.files {
            if let prev = reuse[f.path], prev.size == f.size, sameMtime(prev.mtime, f.mtime), fileSize(store.blob(prev.hash)) == f.size {
                entries.append(FileEntry(path: f.path, hash: prev.hash, size: f.size, mode: f.mode, mtime: f.mtime))
                continue
            }
            let s = try storeBlob(copying: tree.appendingPathComponent(f.path), into: store)
            entries.append(FileEntry(path: f.path, hash: s.hash, size: s.size, mode: f.mode, mtime: f.mtime))
        }
        return Tree(entries: entries, dirs: w.dirs)
    }

    /// Every blob of `entries` is there with its size (`full`: and its bytes hash to its name).
    static func verifyBlobs(_ entries: [FileEntry], in store: Store, full: Bool) throws {
        for e in entries {
            guard isBlobName(e.hash) else { throw VaultError.unsafePath(e.hash) }
            let b = store.blob(e.hash)
            guard let size = fileSize(b) else { throw VaultError.missingBlob(e.path) }
            guard size == e.size else { throw VaultError.corruptBlob(e.path) }
            if full {
                guard try sha256(b).hash == e.hash else { throw VaultError.corruptBlob(e.path) }
            }
        }
    }

    /// Writes the files of a manifest into `dest` (which must not exist yet): folders first, each file a clone of its blob with its mode and
    /// mtime.  `verify`: each written file is hashed again.  On any failure the partial `dest` is removed.
    static func materialize(_ manifest: Manifest, from store: Store, into dest: URL, verify: Bool) throws {
        let fm = FileManager.default
        guard let entries = manifest.entries else { throw VaultError.io("manifest sans contenu") }
        guard !fm.fileExists(atPath: dest.path) else { throw VaultError.io("destination déjà là : \(dest.lastPathComponent)") }
        do {
            try fm.createDirectory(at: dest, withIntermediateDirectories: true)
            for d in (manifest.dirs ?? []).sorted() {
                guard isSafeRelativePath(d) else { throw VaultError.unsafePath(d) }
                try fm.createDirectory(at: dest.appendingPathComponent(d, isDirectory: true), withIntermediateDirectories: true)
            }
            for e in entries {
                guard isSafeRelativePath(e.path) else { throw VaultError.unsafePath(e.path) }
                guard isBlobName(e.hash) else { throw VaultError.unsafePath(e.hash) }
                let target = dest.appendingPathComponent(e.path)
                try fm.createDirectory(at: target.deletingLastPathComponent(), withIntermediateDirectories: true)
                let blob = store.blob(e.hash)
                guard fileSize(blob) != nil else { throw VaultError.missingBlob(e.path) }
                try fm.copyItem(at: blob, to: target)
                if verify {
                    let h = try sha256(target)
                    guard h.hash == e.hash, h.size == e.size else { throw VaultError.corruptBlob(e.path) }
                } else if fileSize(target) != e.size {
                    throw VaultError.corruptBlob(e.path)
                }
                var attrs: [FileAttributeKey: Any] = [.posixPermissions: NSNumber(value: e.mode)]
                if let m = e.mtime { attrs[.modificationDate] = Date(timeIntervalSince1970: m) }
                try fm.setAttributes(attrs, ofItemAtPath: target.path)
            }
        } catch {
            try? fm.removeItem(at: dest)
            throw error
        }
    }

    // MARK: Reading the snapshots

    static func readManifest(_ dir: URL) -> (manifest: Manifest?, unreadable: Bool) {
        let url = dir.appendingPathComponent("manifest.json")
        guard FileManager.default.fileExists(atPath: url.path) else { return (nil, false) }
        guard let data = try? Data(contentsOf: url), let m = try? JSONDecoder().decode(Manifest.self, from: data) else { return (nil, true) }
        return (m, false)
    }

    static func readStored(_ dir: URL) -> Stored? {
        let fm = FileManager.default
        let folder = dir.lastPathComponent
        guard !folder.hasPrefix("."), isDirectory(dir) else { return nil }
        let (m, unreadable) = readManifest(dir)
        let legacy = isDirectory(dir.appendingPathComponent("save", isDirectory: true))
        guard m != nil || legacy || unreadable else { return nil }
        let fsDate = (try? fm.attributesOfItem(atPath: dir.path))?[.modificationDate] as? Date
        let date = m?.date ?? fsDate ?? .distantPast
        let origin: String? = m?.origin ?? inferOrigin(folder: folder) ?? (unreadable ? nil : "auto")
        return Stored(folder: folder, dir: dir, manifest: m, manifestUnreadable: unreadable, legacyPayload: legacy, date: date, origin: origin)
    }

    /// Newest first (same date: the later folder name first, `…-2` after `…`).
    static func list(_ store: Store) -> [Stored] {
        let dirs = (try? FileManager.default.contentsOfDirectory(at: store.root, includingPropertiesForKeys: nil, options: [])) ?? []
        return dirs.compactMap(readStored).sorted { $0.date == $1.date ? $0.folder > $1.folder : $0.date > $1.date }
    }

    // MARK: - Operations

    enum TakeResult: Equatable {
        case created(folder: String, manifest: Manifest)
        /// the live save holds what this snapshot already holds: nothing was written
        case unchanged(folder: String)
    }

    /// Snapshots `live` into `store`.  `skipIfUnchanged`: nothing is made when the newest snapshot (whatever its origin) has the same content.
    static func takeSnapshot(live: URL, store: Store, titleID: String, origin: String, label: String?, pinned: Bool = false,
                             skipIfUnchanged: Bool, now: Date = Date(), app: String?, note: String? = nil) throws -> TakeResult {
        try withLock(store) {
            let fm = FileManager.default
            try fm.createDirectory(at: store.root, withIntermediateDirectories: true)
            _ = migrateAll(store)
            let existing = list(store)
            let reuseFrom = existing.first { $0.isDeduplicated }?.manifest?.entries ?? []
            let reuse = Dictionary(reuseFrom.map { ($0.path, $0) }, uniquingKeysWith: { a, _ in a })
            let tree = try ingest(live, into: store, reuse: reuse)
            if skipIfUnchanged, let newest = existing.first, let m = newest.manifest, m.isDeduplicated,
               sameContent(Tree(entries: m.entries!, dirs: m.dirs ?? []), tree) {
                return .unchanged(folder: newest.folder)
            }
            let manifest = Manifest(format: format, titleID: titleID, date: now, origin: origin, label: label, pinned: pinned ? true : nil,
                                    bytes: tree.bytes, files: tree.entries.count, method: method, app: app, note: note,
                                    entries: tree.entries, dirs: tree.dirs)
            let folder = try commit(manifest, store: store, base: folderName(date: now, label: label))
            return .created(folder: folder, manifest: manifest)
        }
    }

    /// Writes the manifest in a hidden `.pending-*` folder, then renames it to the first free `base`, `base-2`, …
    private static func commit(_ manifest: Manifest, store: Store, base: String) throws -> String {
        let fm = FileManager.default
        let pending = store.root.appendingPathComponent(".pending-\(UUID().uuidString)", isDirectory: true)
        try fm.createDirectory(at: pending, withIntermediateDirectories: true)
        do {
            try atomicWrite(encoder.encode(manifest), to: pending.appendingPathComponent("manifest.json"))
            var folder = base
            var n = 2
            while fm.fileExists(atPath: store.root.appendingPathComponent(folder).path) { folder = "\(base)-\(n)"; n += 1 }
            try renameItem(pending, store.root.appendingPathComponent(folder, isDirectory: true))
            fsyncPath(store.root)
            return folder
        } catch {
            try? fm.removeItem(at: pending)
            throw error
        }
    }

    enum MigrationResult: Equatable {
        case alreadyDeduplicated
        case migrated
        /// a format-2 manifest was committed by an earlier run, its legacy copy is now removed
        case cleaned
        case skipped(String)
    }

    /// Turns a legacy full copy into a manifest + blobs.  Idempotent; safe to interrupt at any point (see the type's comment).
    static func migrate(_ snap: Stored, store: Store) -> MigrationResult {
        withLock(store) {
            let fm = FileManager.default
            // leftovers of an earlier drop of the legacy copy
            for child in (try? fm.contentsOfDirectory(atPath: snap.dir.path)) ?? [] where child.hasPrefix(".legacy-save-") || child.hasPrefix(".manifest.json.tmp-") {
                try? fm.removeItem(at: snap.dir.appendingPathComponent(child))
            }
            if let m = snap.manifest, m.isDeduplicated {
                guard snap.legacyPayload else { return .alreadyDeduplicated }
                // committed before: the blobs were verified then; check they are all still there before the copy goes
                do { try verifyBlobs(m.entries!, in: store, full: false) } catch { return .skipped("\(error)") }
                return dropPayload(snap) ? .cleaned : .skipped("copie ancienne non retirée")
            }
            guard snap.legacyPayload else { return .skipped("ni manifest ni copie") }
            guard !snap.manifestUnreadable else { return .skipped("manifest illisible") }
            do {
                let tree = try ingest(snap.payload, into: store, reuse: [:])
                try verifyBlobs(tree.entries, in: store, full: true)
                // the copy is read once more, straight from its files: what the manifest says is what the copy holds, now
                let again = try scan(snap.payload)
                guard sameContent(again, tree) else { throw VaultError.changedDuringMigration(snap.folder) }
                let old = snap.manifest
                let manifest = Manifest(format: format, titleID: old?.titleID, date: snap.date, origin: snap.origin ?? "auto",
                                        label: old?.label ?? labelFromFolder(snap.folder), pinned: old?.pinned,
                                        bytes: tree.bytes, files: tree.entries.count, method: method, app: old?.app, note: old?.note,
                                        entries: tree.entries, dirs: tree.dirs, migratedFrom: old?.method ?? "inconnu")
                // the commit: the new manifest replaces the old one in one rename
                try atomicWrite(encoder.encode(manifest), to: snap.dir.appendingPathComponent("manifest.json"))
            } catch {
                return .skipped("\(error)")
            }
            return dropPayload(snap) ? .migrated : .skipped("copie ancienne non retirée")
        }
    }

    /// The legacy `save/` leaves in one rename (to a hidden name), then is removed.
    private static func dropPayload(_ snap: Stored) -> Bool {
        let fm = FileManager.default
        let aside = snap.dir.appendingPathComponent(".legacy-save-\(UUID().uuidString)", isDirectory: true)
        guard (try? renameItem(snap.payload, aside)) != nil else { return false }
        try? fm.removeItem(at: aside)
        return true
    }

    struct MigrationReport: Equatable {
        var migrated = 0
        var cleaned = 0
        var skipped: [String] = []
    }

    static func migrateAll(_ store: Store) -> MigrationReport {
        withLock(store) {
            var r = MigrationReport()
            for s in list(store) {
                switch migrate(s, store: store) {
                case .migrated: r.migrated += 1
                case .cleaned: r.cleaned += 1
                case .alreadyDeduplicated: break
                case .skipped(let why): if s.legacyPayload { r.skipped.append("\(s.folder) : \(why)") }
                }
            }
            return r
        }
    }

    struct GCReport: Equatable {
        var removed = 0
        var bytes: Int64 = 0
    }

    /// Removes the blobs no snapshot names, and what an interrupted operation left (`.pending-*`, `.trash-*`, the scratch folder).
    /// nil: a snapshot's references could not be read, nothing was collected.
    @discardableResult
    static func gc(_ store: Store) -> GCReport? {
        withLock(store) {
            let fm = FileManager.default
            for child in (try? fm.contentsOfDirectory(atPath: store.root.path)) ?? [] where child.hasPrefix(".pending-") || child.hasPrefix(".trash-") {
                try? fm.removeItem(at: store.root.appendingPathComponent(child))
            }
            try? fm.removeItem(at: store.scratch)
            var stored: [String: URL] = [:]
            for prefix in (try? fm.contentsOfDirectory(at: store.blobs, includingPropertiesForKeys: nil, options: [])) ?? [] where !prefix.lastPathComponent.hasPrefix(".") {
                for b in (try? fm.contentsOfDirectory(at: prefix, includingPropertiesForKeys: nil, options: [])) ?? [] where isBlobName(b.lastPathComponent) {
                    stored[b.lastPathComponent] = b
                }
            }
            guard let victims = unreferenced(stored: Set(stored.keys), referenced: list(store).map(\.references)) else { return nil }
            var r = GCReport()
            for h in victims {
                guard let u = stored[h] else { continue }
                let size = fileSize(u) ?? 0
                if (try? fm.removeItem(at: u)) != nil { r.removed += 1; r.bytes += size }
            }
            for prefix in (try? fm.contentsOfDirectory(at: store.blobs, includingPropertiesForKeys: nil, options: [])) ?? [] {
                if ((try? fm.contentsOfDirectory(atPath: prefix.path)) ?? ["x"]).isEmpty { try? fm.removeItem(at: prefix) }
            }
            return r
        }
    }

    /// Removes one snapshot (one rename makes it disappear, then the files go), collects its blobs, and drops the game's folder once no
    /// snapshot is left in it.
    @discardableResult
    static func deleteSnapshot(_ dir: URL, store: Store) -> Bool {
        withLock(store) {
            let fm = FileManager.default
            guard fm.fileExists(atPath: dir.path) else { return false }
            let trash = store.root.appendingPathComponent(".trash-\(UUID().uuidString)", isDirectory: true)
            guard (try? renameItem(dir, trash)) != nil else { return false }
            try? fm.removeItem(at: trash)
            gc(store)
            removeRootIfEmpty(store)
            return true
        }
    }

    static func removeRootIfEmpty(_ store: Store) {
        withLock(store) {
            let fm = FileManager.default
            guard list(store).isEmpty else { return }
            let names = (try? fm.contentsOfDirectory(atPath: store.root.path)) ?? ["x"]
            // only what the store itself owns is left (its blobs, a scratch folder): nothing of the person's
            guard names.allSatisfy({ $0 == ".blobs" || $0.hasPrefix(".pending-") || $0.hasPrefix(".trash-") || $0 == ".DS_Store" }) else { return }
            try? fm.removeItem(at: store.root)
        }
    }

    /// Applies the retention policy to the automatic snapshots; returns how many were removed.
    @discardableResult
    static func applyRetention(_ store: Store, now: Date = Date(), policy: RetentionPolicy = .standard, calendar: Calendar = .current) -> Int {
        withLock(store) {
            let snaps = list(store)
            // an unknown origin (unreadable manifest) is never taken for automatic
            let items = snaps.map { RetentionItem(id: $0.folder, date: $0.date, isAuto: $0.isAuto, pinned: $0.pinned) }
            let keep = retained(items, now: now, policy: policy, calendar: calendar)
            var removed = 0
            let fm = FileManager.default
            for s in snaps where !keep.contains(s.folder) && s.isAuto && !s.pinned {
                let trash = store.root.appendingPathComponent(".trash-\(UUID().uuidString)", isDirectory: true)
                if (try? renameItem(s.dir, trash)) != nil { try? fm.removeItem(at: trash); removed += 1 }
            }
            if removed > 0 { gc(store) }
            return removed
        }
    }

    /// Changes a snapshot's manifest (pin, label).  A legacy copy is migrated first: only a format-2 manifest carries these.
    static func updateManifest(_ dir: URL, store: Store, _ change: (inout Manifest) -> Void) throws {
        try withLock(store) {
            guard var snap = readStored(dir) else { throw VaultError.io("snapshot absent : \(dir.lastPathComponent)") }
            if !snap.isDeduplicated {
                if case .skipped(let why) = migrate(snap, store: store) { throw VaultError.io(why) }
                guard let again = readStored(dir) else { throw VaultError.io("snapshot absent : \(dir.lastPathComponent)") }
                snap = again
            }
            guard var m = snap.manifest, m.isDeduplicated else { throw VaultError.io("manifest illisible : \(dir.lastPathComponent)") }
            change(&m)
            try atomicWrite(encoder.encode(m), to: dir.appendingPathComponent("manifest.json"))
        }
    }

    // MARK: Restore: materialize, then swap

    enum SwapOutcome: Equatable {
        case swapped
        /// nothing was replaced: the live save is the one that was there
        case liveIntact
        /// the live save was set aside and could not be put back: it is in this folder
        case liveAside(URL)
    }

    enum RestoreOutcome: Equatable {
        case unreadable(String)
        case swap(SwapOutcome)
    }

    /// The file operations of a swap, replaceable by a test that makes one of them fail.
    struct SwapOps {
        var replace: (_ live: URL, _ staging: URL) throws -> Void
        var move: (_ from: URL, _ to: URL) throws -> Void
        var remove: (_ url: URL) -> Void

        static let real = SwapOps(
            replace: { live, staging in _ = try FileManager.default.replaceItemAt(live, withItemAt: staging, backupItemName: nil, options: []) },
            move: { try FileManager.default.moveItem(at: $0, to: $1) },
            remove: { try? FileManager.default.removeItem(at: $0) })
    }

    /// Puts `staging` in place of `live`.  The live save is never deleted first: when the replacement refuses, it is set aside, the staging
    /// moves in, and if that fails the aside goes back.  The staging is removed on every failure.
    static func swapIn(staging: URL, live: URL, ops: SwapOps = .real) -> SwapOutcome {
        let fm = FileManager.default
        guard fm.fileExists(atPath: live.path) else {
            do { try ops.move(staging, live); return .swapped } catch { ops.remove(staging); return .liveIntact }
        }
        do { try ops.replace(live, staging); return .swapped } catch {}
        // a refused replacement that still took the live save away: the staging is all there is to put back
        if !fm.fileExists(atPath: live.path), fm.fileExists(atPath: staging.path) {
            if (try? ops.move(staging, live)) != nil { return .swapped }
        }
        let aside = live.deletingLastPathComponent().appendingPathComponent(".\(live.lastPathComponent).aside-\(UUID().uuidString)", isDirectory: true)
        do { try ops.move(live, aside) } catch { ops.remove(staging); return .liveIntact }
        if (try? ops.move(staging, live)) != nil {
            ops.remove(aside)
            return .swapped
        }
        if (try? ops.move(aside, live)) != nil {
            ops.remove(staging)
            return .liveIntact
        }
        ops.remove(staging)
        return .liveAside(aside)
    }

    /// Restores the snapshot in `dir` (read again from disk) as `live`: materialized and verified in a hidden staging folder of
    /// `stagingParent` (same volume), then swapped in.  A snapshot that cannot be read completely replaces nothing.
    static func restore(snapshotDir dir: URL, store: Store, live: URL, stagingParent: URL, ops: SwapOps = .real) -> RestoreOutcome {
        withLock(store) {
            let fm = FileManager.default
            guard let snap = readStored(dir) else { return .unreadable("snapshot absent") }
            let staging = stagingParent.appendingPathComponent(".restauration-\(UUID().uuidString)", isDirectory: true)
            do {
                if let m = snap.manifest, m.isDeduplicated {
                    try materialize(m, from: store, into: staging, verify: true)
                } else if snap.legacyPayload {
                    try fm.copyItem(at: snap.payload, to: staging)
                } else {
                    return .unreadable("manifest illisible")
                }
            } catch {
                try? fm.removeItem(at: staging)
                return .unreadable("\(error)")
            }
            return .swap(swapIn(staging: staging, live: live, ops: ops))
        }
    }

    /// A folder holding the files of the snapshot in `dir`, for a reader (a zip, an upload): the legacy copy itself, or the snapshot
    /// materialized into a new folder under `scratchParent` that the caller removes (`temporary`).
    static func readableFolder(snapshotDir dir: URL, store: Store, scratchParent: URL) throws -> (folder: URL, temporary: URL?) {
        try withLock(store) {
            guard let snap = readStored(dir) else { throw VaultError.io("snapshot absent : \(dir.lastPathComponent)") }
            if let m = snap.manifest, m.isDeduplicated {
                let holder = scratchParent.appendingPathComponent("snapshot-\(UUID().uuidString)", isDirectory: true)
                let folder = holder.appendingPathComponent("save", isDirectory: true)
                do { try materialize(m, from: store, into: folder, verify: false) } catch { try? FileManager.default.removeItem(at: holder); throw error }
                return (folder, holder)
            }
            guard snap.legacyPayload else { throw VaultError.io("manifest illisible : \(dir.lastPathComponent)") }
            return (snap.payload, nil)
        }
    }

    /// For an upload given a snapshot's `…/<folder>/save` path: when that folder is not there because the snapshot is deduplicated, its
    /// files materialized under `scratchParent`; nil when `payload` is not such a path (or is a real folder).
    static func materializedPayload(_ payload: URL, scratchParent: URL) -> (folder: URL, temporary: URL?)? {
        guard payload.lastPathComponent == "save", !FileManager.default.fileExists(atPath: payload.path) else { return nil }
        let dir = payload.deletingLastPathComponent()
        guard let snap = readStored(dir), snap.isDeduplicated else { return nil }
        let store = Store(root: dir.deletingLastPathComponent())
        return try? readableFolder(snapshotDir: dir, store: store, scratchParent: scratchParent)
    }
}
