import CryptoKit
import Foundation

// MARK: - AutoSaveSyncLogic

/// Pure decision helpers for automatic save backup synchronization and NAS backup matching.
enum AutoSaveSyncLogic {
    /// Composite UserDefaults key scoping save sync stamps to destination source, title ID, and account slot (1..8).
    /// Account 1 keeps the legacy `<targetId>|<TID>` format so existing stamps stay valid (C2-C-3.17).
    static func stampKey(targetId: String, titleID: String, user: Int = 1) -> String {
        let base = "\(targetId)|\(titleID.trimmingCharacters(in: .whitespacesAndNewlines).uppercased())"
        return user > 1 ? "\(base)#u\(user)" : base
    }

    /// Extracts the account slot (`1...8`) from a remote backup relative path's folder name only
    /// (`<Game> [<TID>] (user2)/...` .. `(user8)` -> `2...8`; anything else -> `1`, C2-G-4.1).
    static func account(ofFolder rel: String) -> Int {
        let folder: Substring
        if let slash = rel.lastIndex(of: "/") {
            let dirPath = rel[..<slash]
            if let prev = dirPath.lastIndex(of: "/") {
                folder = dirPath[dirPath.index(after: prev)...]
            } else {
                folder = dirPath
            }
        } else {
            folder = rel[...]
        }
        guard let closeBracket = folder.lastIndex(of: "]") else { return 1 }
        let tail = folder[folder.index(after: closeBracket)...].trimmingCharacters(in: .whitespaces).lowercased()
        guard tail.hasPrefix("(user"), tail.hasSuffix(")") else { return 1 }
        let digits = tail.dropFirst(5).dropLast(1)
        guard digits.count == 1, let n = Int(digits), (2...8).contains(n) else { return 1 }
        return n
    }

    /// Returns true when the latest local snapshot is newer than the last synced timestamp (with 1s tolerance).
    static func needsSync(titleID: String, latestSnapDate: Date?, lastSyncedStamp: TimeInterval?) -> Bool {
        guard !titleID.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              let snapDate = latestSnapDate else { return false }
        guard let last = lastSyncedStamp else { return true }
        return snapDate.timeIntervalSince1970 > last + 1.0
    }

    /// Matches backup zip filenames produced by `UploadStore.components(for:)`:
    /// `SaveBackups/<Game> [<title id>]/<date> <origin>.zip`.
    static func isSaveBackupFile(_ rel: String, titleID: String) -> Bool {
        let trimmedID = titleID.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !trimmedID.isEmpty else { return false }
        let lower = rel.lowercased()
        guard lower.hasSuffix(".zip") else { return false }
        return lower.contains("[\(trimmedID)]")
    }

    /// Sorts backup entries newest-first by filename (matches `yyyy-MM-dd HH.mm.ss ...zip`).
    static func newestBackupFirst<T>(_ items: [T], nameOf: (T) -> String) -> [T] {
        items.sorted { nameOf($0).localizedStandardCompare(nameOf($1)) == .orderedDescending }
    }
}

// MARK: - UpstreamETagCache

/// Lightweight disk cache for HTTP `ETag` / `If-None-Match` responses in `UpstreamProfiles`.
final class UpstreamETagCache: @unchecked Sendable {
    struct Entry: Codable, Equatable {
        var etag: String
        var lastUsed: TimeInterval
    }

    private let directory: URL
    private let indexURL: URL
    private let maxEntries: Int
    private let lock = NSLock()

    init(directory: URL, maxEntries: Int = 256) {
        self.directory = directory
        self.indexURL = directory.appendingPathComponent("upstream-etags.json")
        self.maxEntries = max(1, maxEntries)
    }

    func etag(for url: String, accept: String = "*/*") -> String? {
        lock.lock()
        defer { lock.unlock() }
        return loadIndex()[cacheKey(url: url, accept: accept)]?.etag
    }

    /// Atomically verifies that both an ETag and a cached body within `maxBytes` exist for `(url, accept)`.
    func lookup(url: String, accept: String = "*/*", maxBytes: Int64) -> String? {
        lock.lock()
        defer { lock.unlock() }
        let key = cacheKey(url: url, accept: accept)
        guard let entry = loadIndex()[key] else { return nil }
        let body = bodyURL(forKey: key)
        guard isValidBody(body, maxBytes: maxBytes) else { return nil }
        return entry.etag
    }

    /// Atomically verifies `expectedETag`, copies the cached body to `destURL`, and updates LRU `lastUsed`.
    func copyCachedBody(url: String, accept: String = "*/*", expectedETag: String, maxBytes: Int64, to destURL: URL) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        let key = cacheKey(url: url, accept: accept)
        var index = loadIndex()
        guard var entry = index[key], entry.etag == expectedETag else { return false }
        let body = bodyURL(forKey: key)
        guard isValidBody(body, maxBytes: maxBytes) else { return false }
        let fm = FileManager.default
        try? fm.removeItem(at: destURL)
        do {
            try fm.copyItem(at: body, to: destURL)
        } catch {
            return false
        }
        entry.lastUsed = Date().timeIntervalSince1970
        index[key] = entry
        saveIndex(index)
        return true
    }

    func cachedBodyURL(for url: String, accept: String = "*/*", maxBytes: Int64) -> URL? {
        lock.lock()
        defer { lock.unlock() }
        let body = bodyURL(forKey: cacheKey(url: url, accept: accept))
        return isValidBody(body, maxBytes: maxBytes) ? body : nil
    }

    func store(url: String, accept: String = "*/*", etag: String?, bodyFile: URL) {
        let trimmed = etag?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        guard !trimmed.isEmpty else { return }
        lock.lock()
        defer { lock.unlock() }
        let fm = FileManager.default
        try? fm.createDirectory(at: directory, withIntermediateDirectories: true)
        let key = cacheKey(url: url, accept: accept)
        let dest = bodyURL(forKey: key)
        let tmp = directory.appendingPathComponent(".\(UUID().uuidString).tmp")
        try? fm.removeItem(at: tmp)
        do {
            try fm.copyItem(at: bodyFile, to: tmp)
            if fm.fileExists(atPath: dest.path) {
                _ = try fm.replaceItemAt(dest, withItemAt: tmp)
            } else {
                try fm.moveItem(at: tmp, to: dest)
            }
        } catch {
            try? fm.removeItem(at: tmp)
            return
        }
        var index = loadIndex()
        index[key] = Entry(etag: trimmed, lastUsed: Date().timeIntervalSince1970)
        if index.count > maxEntries {
            let overflow = index.count - maxEntries
            let victims = index.sorted { $0.value.lastUsed < $1.value.lastUsed }.prefix(overflow).map(\.key)
            for victim in victims {
                index.removeValue(forKey: victim)
                try? fm.removeItem(at: bodyURL(forKey: victim))
            }
        }
        saveIndex(index)
    }

    func purge(url: String, accept: String = "*/*") {
        lock.lock()
        defer { lock.unlock() }
        let key = cacheKey(url: url, accept: accept)
        var index = loadIndex()
        index.removeValue(forKey: key)
        saveIndex(index)
        try? FileManager.default.removeItem(at: bodyURL(forKey: key))
    }

    func clearAll() {
        lock.lock()
        defer { lock.unlock() }
        try? FileManager.default.removeItem(at: directory)
    }

    private func cacheKey(url: String, accept: String) -> String {
        "\(accept)\n\(url)"
    }

    private func isValidBody(_ body: URL, maxBytes: Int64) -> Bool {
        let fm = FileManager.default
        guard fm.fileExists(atPath: body.path),
              let attrs = try? fm.attributesOfItem(atPath: body.path),
              let size = (attrs[.size] as? NSNumber)?.int64Value,
              size <= maxBytes else {
            return false
        }
        return true
    }

    private func bodyURL(forKey key: String) -> URL {
        let digest = SHA256.hash(data: Data(key.utf8))
        let hex = digest.map { String(format: "%02x", $0) }.joined()
        return directory.appendingPathComponent("\(hex).body")
    }

    private func loadIndex() -> [String: Entry] {
        guard let data = try? Data(contentsOf: indexURL),
              let decoded = try? JSONDecoder().decode([String: Entry].self, from: data) else {
            return [:]
        }
        return decoded
    }

    private func saveIndex(_ index: [String: Entry]) {
        guard let data = try? JSONEncoder().encode(index) else { return }
        try? data.write(to: indexURL, options: .atomic)
    }
}

// MARK: - BatchReassemblePlanner

struct BatchReassembleTarget: Identifiable, Equatable, Hashable {
    let id: String
    let name: String
    let built: Bool
}

struct BatchReassembleState: Equatable {
    struct Failure: Equatable {
        let id: String
        let reason: String
    }

    let targets: [BatchReassembleTarget]
    var index: Int = 0
    var succeeded: [String] = []
    var failed: [Failure] = []
    var cancelled: Bool = false

    /// The game being (or about to be) re-assembled; nil once every target ran.  A cancel does not clear it: the re-assembly already running still ends,
    /// and its result is recorded against this game.
    var current: BatchReassembleTarget? {
        guard index >= 0, index < targets.count else { return nil }
        return targets[index]
    }

    /// The next game to start: none once the batch was cancelled or every target ran.
    var next: BatchReassembleTarget? {
        cancelled ? nil : current
    }

    var isFinished: Bool {
        cancelled || index >= targets.count
    }

    var fraction: Double {
        guard !targets.isEmpty else { return 1.0 }
        return min(1.0, Double(index) / Double(targets.count))
    }

    mutating func recordSuccess() {
        guard let cur = current else { return }
        succeeded.append(cur.id)
        index += 1
    }

    mutating func recordFailure(reason: String) {
        guard let cur = current else { return }
        failed.append(Failure(id: cur.id, reason: reason))
        index += 1
    }

    /// Stops the batch after the game in flight (a hot re-assembly is not interrupted halfway: the host would be left unsigned).
    mutating func cancel() {
        cancelled = true
    }
}

/// An exported IPA carries the engine identity it was assembled with (`framework_id` of its manifest: the app's build with the active engine
/// host folded in, `HostStore.frameworkId`). It is behind when that identity is not this app's current one: the engine or the app changed since.
/// Pure: in the logic tests.
enum ExportStaleness {
    enum Verdict: Equatable { case current, outdated, unknown }

    static func verdict(manifestFrameworkId: String?, current: String) -> Verdict {
        guard let have = manifestFrameworkId?.trimmingCharacters(in: .whitespacesAndNewlines), !have.isEmpty,
              !current.isEmpty, current != "dev" else { return .unknown }
        return have == current ? .current : .outdated
    }
}

enum BatchReassemblePlanner {
    /// Filters to built games, normalizes title IDs to uppercase, deduplicates preserving first match,
    /// and sorts case-insensitively by game name.
    static func plan(games: [BatchReassembleTarget]) -> [BatchReassembleTarget] {
        var seen = Set<String>()
        var unique: [BatchReassembleTarget] = []
        for g in games where g.built {
            let tid = g.id.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
            guard !tid.isEmpty, seen.insert(tid).inserted else { continue }
            let trimmedName = g.name.trimmingCharacters(in: .whitespacesAndNewlines)
            unique.append(BatchReassembleTarget(id: tid, name: trimmedName.isEmpty ? tid : trimmedName, built: true))
        }
        return unique.sorted { $0.name.localizedCaseInsensitiveCompare($1.name) == .orderedAscending }
    }
}

// MARK: - HostPackFilter

enum HostPackFilter {
    /// The folders the app itself writes on a source (`Exports/`, `SaveBackups/`) are never searched for packs, on any kind of source.
    static let appFolders: Set<String> = ["Exports", "SaveBackups"]

    /// Whether a path relative to the source root lies outside the app's own folders.
    static func isOutsideAppFolders(_ rel: String) -> Bool {
        let first = rel.split(separator: "/", omittingEmptySubsequences: true).first.map(String.init) ?? ""
        let isNested = rel.contains("/")
        return !(isNested && appFolders.contains(first))
    }

    /// Returns true for non-hidden `.ibhost` filenames without path traversal components.
    static func isHostPackFileName(_ name: String) -> Bool {
        let base = (name as NSString).lastPathComponent
        guard !base.isEmpty, !base.hasPrefix("."), !name.contains("..") else { return false }
        return base.lowercased().hasSuffix(".ibhost")
    }
}

// MARK: - UpstreamConditionalGet

/// Only the public repository's API calls use GitHub's authenticated quota. Raw downloads stay anonymous.
enum UpstreamGitHub {
    static let apiPrefix = "https://api.github.com/repos/seedds/nxnative/"

    static func acceptsToken(_ url: URL) -> Bool {
        guard url.absoluteString.hasPrefix(apiPrefix),
              let path = URLComponents(url: url, resolvingAgainstBaseURL: false)?.percentEncodedPath,
              !path.contains("%"), !path.split(separator: "/").contains(where: { $0 == "." || $0 == ".." }) else { return false }
        return ["commits/", "git/trees/", "contents/dm/games/"].contains { url.absoluteString.hasPrefix(apiPrefix + $0) }
    }

    /// Local syntax check only. Do not probe the account, or put a pasted value into an error message.
    static func token(_ input: String) -> String? {
        let value = input.trimmingCharacters(in: .whitespacesAndNewlines)
        guard value.utf8.count <= 512,
              ["github_pat_", "ghp_"].contains(where: { value.hasPrefix($0) && value.count > $0.count }),
              value.utf8.allSatisfy({ (48...57).contains($0) || (65...90).contains($0) || (97...122).contains($0) || $0 == 95 })
        else { return nil }
        return value
    }

    static func redirect(original: URLRequest?, proposed: URLRequest) -> URLRequest? {
        guard let original, original.value(forHTTPHeaderField: "Authorization") == nil,
              proposed.value(forHTTPHeaderField: "Authorization") == nil else { return nil }
        return proposed
    }
}

/// One synchronous HTTPS GET with an ETag revalidation (`UpstreamProfiles`): the session and the cache are given, so the logic tests drive it
/// with a stub `URLProtocol`.  A 304 is served from the cache; a 304 whose body is gone purges the entry and asks again unconditionally (once);
/// the ETag of a 200 is kept only after its body was written.  Returns the HTTP status, or a negative number with `message` set.
struct UpstreamConditionalGet {
    let session: URLSession
    let cache: UpstreamETagCache
    var timeout: TimeInterval = 150
    var githubToken: () -> String? = { nil }

    func get(url u: URL, urlString: String, accept: String, maxBytes: Int64, outPath: String,
             allowConditional: Bool, message: inout String) -> Int32 {
        var request = URLRequest(url: u)
        request.httpMethod = "GET"
        request.setValue(accept, forHTTPHeaderField: "Accept")
        if UpstreamGitHub.acceptsToken(u), let raw = githubToken(), let token = UpstreamGitHub.token(raw) {
            request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        }
        let expectedETag: String?
        if allowConditional,
           let tag = cache.lookup(url: urlString, accept: accept, maxBytes: maxBytes) {
            request.setValue(tag, forHTTPHeaderField: "If-None-Match")
            expectedETag = tag
        } else {
            expectedETag = nil
        }
        final class TransferState: @unchecked Sendable {
            let lock = NSLock()
            var timedOut = false
            var completed = false
            var status: Int32 = -1
            var failure = ""
            var needsUnconditionalRetry = false
        }
        let state = TransferState()
        let done = DispatchSemaphore(value: 0)
        let cache = self.cache
        let task = session.downloadTask(with: request) { tmp, response, error in
            defer { done.signal() }
            state.lock.lock()
            defer {
                state.completed = true
                state.lock.unlock()
            }
            if state.timedOut { return }
            if let error {
                state.failure = error.localizedDescription
                return
            }
            guard let http = response as? HTTPURLResponse else {
                state.failure = "pas de réponse HTTP"
                return
            }
            let out = URL(fileURLWithPath: outPath)
            if http.statusCode == 304 {
                if let expectedETag,
                   cache.copyCachedBody(url: urlString, accept: accept, expectedETag: expectedETag, maxBytes: maxBytes, to: out) {
                    state.status = 200
                    return
                }
                cache.purge(url: urlString, accept: accept)
                state.needsUnconditionalRetry = true
                return
            }
            guard let tmp else {
                state.failure = "pas de réponse HTTP"
                return
            }
            let size = (try? FileManager.default.attributesOfItem(atPath: tmp.path)[.size] as? NSNumber)?.int64Value ?? 0
            if size > maxBytes {
                state.failure = "réponse de \(size) octets, plus que les \(maxBytes) attendus"
                return
            }
            let fm = FileManager.default
            do {
                if fm.fileExists(atPath: out.path) {
                    _ = try fm.replaceItemAt(out, withItemAt: tmp)
                } else {
                    try fm.moveItem(at: tmp, to: out)
                }
            } catch {
                state.failure = "écriture de \(outPath) : \(error.localizedDescription)"
                return
            }
            if http.statusCode == 200 {
                cache.store(url: urlString, accept: accept, etag: http.value(forHTTPHeaderField: "ETag"), bodyFile: out)
            }
            state.status = Int32(http.statusCode)
        }
        task.resume()
        if done.wait(timeout: .now() + timeout) == .timedOut {
            state.lock.lock()
            let alreadyDone = state.completed
            if !alreadyDone { state.timedOut = true }
            state.lock.unlock()
            if !alreadyDone {
                task.cancel()
                message = "délai dépassé"
                return -1
            }
        }
        state.lock.lock()
        let status = state.status
        let failure = state.failure
        let needsUnconditionalRetry = state.needsUnconditionalRetry
        state.lock.unlock()
        if needsUnconditionalRetry && allowConditional {
            return get(url: u, urlString: urlString, accept: accept, maxBytes: maxBytes, outPath: outPath, allowConditional: false, message: &message)
        }
        if status < 0 { message = failure.isEmpty ? "échec" : failure }
        return status
    }
}
