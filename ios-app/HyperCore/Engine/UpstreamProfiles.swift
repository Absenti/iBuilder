import Foundation

/// Upstream game profiles (docs/UPSTREAM-PROFILES.md): for a game the app does not bundle a profile for, the
/// chain's profile stage may ask the engine's repository (github.com/seedds/nxnative, `dm/games/<title ID>/`).
///
/// The decision, the listing, the checks and the cache are the Rust core's (`ibuilder_profile::upstream`); this
/// file only owns the switch and the one HTTPS GET the core asks for, through `ibuilder_options.fetch`.  The
/// request carries nothing but the repository path of the title ID's folder: an ephemeral session (no cookie,
/// no cache, no credential), no header but `Accept`.
enum UpstreamProfiles {
    static let defaultsKey = "upstreamProfiles"

    /// Off until the player turns it on: the app never touched the network before this switch, and a title ID
    /// says which game is being built.  The Build log says when a profile could have been asked for.
    static var enabled: Bool {
        get { UserDefaults.standard.bool(forKey: defaultsKey) }
        set { UserDefaults.standard.set(newValue, forKey: defaultsKey) }
    }

    /// `Documents/profiles-cache` (the core's `CACHE_DIR`).
    static var cacheDir: URL { Engine.documents.appendingPathComponent("profiles-cache", isDirectory: true) }

    /// The title IDs with a cached profile (a folder with its `provenance.txt`).
    static func cachedIds() -> [String] {
        let fm = FileManager.default
        guard let names = try? fm.contentsOfDirectory(atPath: cacheDir.path) else { return [] }
        return names.filter { name in
            name.count == 16 && fm.fileExists(atPath: cacheDir.appendingPathComponent(name).appendingPathComponent("provenance.txt").path)
        }.sorted()
    }

    /// Removes the whole cache (the next build of such a game asks again, or derives the provisional profile).
    /// Returns the bytes freed.
    @MainActor @discardableResult
    static func clearCache() -> Int64 {
        let bytes = Storage.size(of: cacheDir)
        try? FileManager.default.removeItem(at: cacheDir)
        etagCache.clearAll()
        return bytes
    }

    /// The only hosts a request may go to; anything else is refused here too, whatever the core asks.
    static let allowedPrefixes = [
        "https://api.github.com/repos/seedds/nxnative/",
        "https://raw.githubusercontent.com/seedds/nxnative/",
    ]

    static let session: URLSession = {
        let c = URLSessionConfiguration.ephemeral
        c.httpCookieStorage = nil
        c.httpShouldSetCookies = false
        c.urlCache = nil
        c.requestCachePolicy = .reloadIgnoringLocalCacheData
        c.urlCredentialStorage = nil
        c.timeoutIntervalForRequest = 20
        c.timeoutIntervalForResource = 120
        c.waitsForConnectivity = false
        return URLSession(configuration: c)
    }()

    private static let etagCache: UpstreamETagCache = {
        let base = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first
            ?? FileManager.default.temporaryDirectory
        return UpstreamETagCache(directory: base.appendingPathComponent("upstream-etags", isDirectory: true))
    }()

    /// One GET, synchronous: the chain's thread waits (never the main thread: the chain runs detached).
    /// Returns the HTTP status, or a negative number with `message` set.
    static func get(url: String, accept: String, maxBytes: Int64, outPath: String, message: inout String) -> Int32 {
        guard allowedPrefixes.contains(where: { url.hasPrefix($0) }), let u = URL(string: url) else {
            message = "URL refusée par l'app : \(url)"
            return -2
        }
        return performGet(url: u, urlString: url, accept: accept, maxBytes: maxBytes, outPath: outPath, allowConditional: true, message: &message)
    }

    private static func performGet(url u: URL, urlString: String, accept: String, maxBytes: Int64, outPath: String,
                                   allowConditional: Bool, message: inout String) -> Int32 {
        UpstreamConditionalGet(session: session, cache: etagCache)
            .get(url: u, urlString: urlString, accept: accept, maxBytes: maxBytes, outPath: outPath,
                 allowConditional: allowConditional, message: &message)
    }
}

/// `ibuilder_fetch_fn` (crates/ibuilder-ffi/include/ibuilder.h).
let upstreamFetch: @convention(c) (UnsafeMutableRawPointer?, UnsafePointer<CChar>?, UnsafePointer<CChar>?, Int64,
                                   UnsafePointer<CChar>?, UnsafeMutablePointer<CChar>?, Int32) -> Int32 = { _, url, accept, maxBytes, outPath, err, errCap in
    guard let url, let outPath else { return -2 }
    var message = ""
    let rc = UpstreamProfiles.get(url: String(cString: url),
                                  accept: accept.map { String(cString: $0) } ?? "*/*",
                                  maxBytes: maxBytes, outPath: String(cString: outPath), message: &message)
    if rc < 0, let err, errCap > 0 {
        let bytes = Array(message.utf8.prefix(Int(errCap) - 1))
        for (i, b) in bytes.enumerated() { err[i] = CChar(bitPattern: b) }
        err[bytes.count] = 0
    }
    return rc
}
