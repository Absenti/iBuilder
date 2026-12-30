import Foundation
import Security

/// Never put credentials in the profile cache, settings files or the Rust callback arguments.
enum UpstreamProfileToken {
    private static var query: [String: Any] {
        [kSecClass as String: kSecClassGenericPassword,
         kSecAttrService as String: "dev.ibuildernx.upstream-github",
         kSecAttrAccount as String: "token"]
    }

    static func read() -> String? {
        var q = query
        q[kSecReturnData as String] = true
        var result: CFTypeRef?
        guard SecItemCopyMatching(q as CFDictionary, &result) == errSecSuccess, let data = result as? Data else { return nil }
        return String(data: data, encoding: .utf8)
    }

    static func set(_ input: String?) -> Bool {
        guard let input else {
            let status = SecItemDelete(query as CFDictionary)
            return status == errSecSuccess || status == errSecItemNotFound
        }
        guard let token = UpstreamGitHub.token(input) else { return false }
        let values: [String: Any] = [kSecValueData as String: Data(token.utf8),
                                     kSecAttrAccessible as String: kSecAttrAccessibleWhenUnlockedThisDeviceOnly]
        // Do not delete a working token if replacing it fails.
        let status = SecItemUpdate(query as CFDictionary, values as CFDictionary)
        guard status == errSecItemNotFound else { return status == errSecSuccess }
        let item = query.merging(values) { _, new in new }
        return SecItemAdd(item as CFDictionary, nil) == errSecSuccess
    }
}

private final class UpstreamRedirectDelegate: NSObject, URLSessionTaskDelegate {
    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(UpstreamGitHub.redirect(original: task.originalRequest, proposed: request))
    }
}

/// Upstream game profiles (docs/UPSTREAM-PROFILES.md): for a game the app does not bundle a profile for, the
/// chain's profile stage may ask the engine's repository (github.com/seedds/nxnative, `dm/games/<title ID>/`).
///
/// The decision, the listing, the checks and the cache are the Rust core's (`ibuilder_profile::upstream`); this
/// file owns the switch and the HTTPS GET the core asks for through `ibuilder_options.fetch`. The session is
/// ephemeral; only an explicit Keychain token can identify the account to the repository API.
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
        UpstreamGitHub.apiPrefix,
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
        return URLSession(configuration: c, delegate: UpstreamRedirectDelegate(), delegateQueue: nil)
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
        UpstreamConditionalGet(session: session, cache: etagCache, githubToken: UpstreamProfileToken.read)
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
