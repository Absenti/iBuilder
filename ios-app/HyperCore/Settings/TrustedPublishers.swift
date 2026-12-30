import Foundation
import Security

/// The engine publishers the user trusts (docs/HOST-OTA.md, « Qui peut signer un moteur »).
///
/// An engine pack carries its publisher's Ed25519 key and the core checks the pack was signed by it, but that says nothing about whether the
/// key deserves trust: that is the user's decision, taken on first use (like SSH).  The decision lives HERE, in the Keychain, and not in a file
/// of `Documents/engine/`:
///
///  - `Documents` is visible and writable from Files (and by anything that can write the app's sandbox), so a trust list kept there could be
///    edited — or restored from a backup — to make any engine "trusted".  A Keychain item cannot be edited from Files, is not part of the
///    iTunes/Finder backup (`…ThisDeviceOnly`) and survives a reinstall-over (the bundle id does not change);
///  - it is readable after the first unlock (`AfterFirstUnlock`, not `WhenUnlocked`): a launch in the background must not mistake a locked
///    Keychain for « nobody is trusted » and drop the active engine.
///
/// The list is JSON in ONE Keychain item; the Rust core reads and edits it (`ibuilder_host_trust_*`: fingerprints are computed in one place,
/// never here) and receives it at every call that needs it.  An absent, unreadable or inconsistent list means « nobody is trusted »: the install is
/// refused and installed engines cannot be activated (the bundled one always can).
///
/// What this does NOT protect: code already running inside the app's sandbox can call the same Keychain.  And a build signed with another
/// application identifier (re-signed by another account) cannot see these items: the list is then empty, which is the safe side — trust again.
/// When the Keychain refuses (an app signed with no application identifier, as the simulator build is: -34018) the list is kept in memory until
/// the app quits and never written anywhere else, like the NAS secrets (`SFTPSecrets`).
enum TrustedPublishers {
    struct Publisher: Decodable, Identifiable, Hashable {
        let name: String
        /// `ed25519:` + the 64 hex of the SHA-256 of the key: this is the identity.
        let fingerprint: String
        let key: String
        let added: UInt64

        var id: String { fingerprint }
        /// `ed25519:a1b2c3d4…e5f60718`, for the lists only (never compared).
        var short: String {
            let h = fingerprint.replacingOccurrences(of: "ed25519:", with: "")
            return h.count >= 20 ? "ed25519:\(h.prefix(8))…\(h.suffix(8))" : fingerprint
        }
    }

    private struct ListFile: Decodable { let publishers: [Publisher] }

    /// Posted when the list changed: « Moteur » and « Lecteurs de formats » are on the same page and both show it.
    static let changed = Notification.Name("ibuildernx.trusted-publishers")

    private static let service = "dev.ibuildernx.engine-publishers"
    private static let account = "list"
    private static var memory: String?
    private static let lock = NSLock()

    private static var baseQuery: [String: Any] {
        [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service, kSecAttrAccount as String: account]
    }

    /// Whether the last write reached the Keychain (false: the list is only in memory until the app quits).
    private(set) static var persisted = true

    /// The JSON as stored, handed to the core as is (it reads it fail-closed).  nil: nothing stored, nobody is trusted.
    static var rawJSON: String? {
        lock.lock(); let held = memory; lock.unlock()
        if let held { return held }
        var q = baseQuery
        q[kSecReturnData as String] = true
        q[kSecMatchLimit as String] = kSecMatchLimitOne
        var out: AnyObject?
        guard SecItemCopyMatching(q as CFDictionary, &out) == errSecSuccess, let data = out as? Data else { return nil }
        return String(data: data, encoding: .utf8)
    }

    @discardableResult
    private static func store(_ json: String) -> OSStatus {
        SecItemDelete(baseQuery as CFDictionary)
        lock.lock(); memory = nil; lock.unlock()
        var q = baseQuery
        q[kSecValueData as String] = Data(json.utf8)
        q[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        let status = SecItemAdd(q as CFDictionary, nil)
        if status != errSecSuccess { lock.lock(); memory = json; lock.unlock() }
        persisted = status == errSecSuccess
        NotificationCenter.default.post(name: changed, object: nil)
        return status
    }

    /// The trusted publishers as the core reads them (only coherent entries).
    static func list() -> [Publisher] {
        let r = (rawJSON ?? "").withCString { l in text { ibuilder_host_trust_list(l, $0, $1) } }
        guard r.rc >= 0, let data = r.text.data(using: .utf8) else { return [] }
        let dec = JSONDecoder()
        dec.keyDecodingStrategy = .convertFromSnakeCase
        return (try? dec.decode(ListFile.self, from: data))?.publishers ?? []
    }

    /// Trusts a publisher: `keyOrFingerprint` is the 64 hex of its public key or its full `ed25519:` fingerprint.
    static func add(name: String, keyOrFingerprint: String) -> (ok: Bool, message: String) {
        let r = (rawJSON ?? "").withCString { l in
            name.withCString { n in keyOrFingerprint.withCString { k in text { ibuilder_host_trust_add(l, n, k, $0, $1) } } }
        }
        guard r.rc == 0 else { return (false, r.text) }
        store(r.text)
        RunJournal.app("moteur : éditeur de confiance ajouté · \(name)")
        return (true, persisted ? String(localized: "Éditeur ajouté.") : String(localized: "Éditeur ajouté pour cette session seulement : le Trousseau refuse d'enregistrer la liste ici."))
    }

    /// Stops trusting a publisher (its fingerprint, in full).  Engines already installed from it stay listed; they cannot be activated until it is trusted again.
    static func remove(fingerprint: String) -> (ok: Bool, message: String) {
        let r = (rawJSON ?? "").withCString { l in fingerprint.withCString { f in text { ibuilder_host_trust_remove(l, f, $0, $1) } } }
        guard r.rc == 0 else { return (false, r.text) }
        store(r.text)
        RunJournal.app("moteur : éditeur retiré de la liste de confiance · \(fingerprint.prefix(24))")
        return (true, String(localized: "Éditeur retiré."))
    }

    private static func text(_ call: (UnsafeMutablePointer<CChar>, Int32) -> Int32) -> (rc: Int32, text: String) {
        // room for the list as it is and one more publisher: `_add` / `_remove` answer 0, not the length, and a cut list stored back would trust nobody
        CoreTextLogic.read(first: max(64 * 1024, (rawJSON?.utf8.count ?? 0) * 2 + 4096), call)
    }
}
