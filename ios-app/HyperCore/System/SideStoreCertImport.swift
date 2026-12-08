import Combine
import Foundation
import Security
#if canImport(UIKit)
import UIKit
#endif

extension Notification.Name {
    static let identityDidChange = Notification.Name("IBuilderIdentityDidChange")
}

/// 1-tap certificate import from SideStore (`sidestore://certificate?callback_template=...`).
///
/// The callback keeps `&pw=$(PASSWORD)` at the very end of the query string so passphrases
/// containing `&`, `=`, or `#` are preserved verbatim, and handles base64url / unencoded `+` / space.
@MainActor
final class SideStoreCertImport: ObservableObject {
    static let shared = SideStoreCertImport()

    @Published var lastMessage = ""
    @Published var lastSuccess = false

    static let callbackScheme = "ibuildernx"
    static let callbackHost = "sidestore-cert"

    /// How long after `openSideStore()` SideStore's answer is accepted (the user may have to unlock or confirm in SideStore).
    static let pendingRequestLifetime: TimeInterval = 10 * 60
    /// Set by `openSideStore()`, cleared by the first callback that uses it: a callback nobody asked for (another app, a web
    /// page) must not replace the signing identity. In memory only: the request URL carries no nonce (SideStore fills in the template it is given).
    private(set) var pendingRequestDeadline: Date?

    /// Whether a callback arriving at `now` answers a request of this process that is still open.
    nonisolated static func acceptsCallback(pendingDeadline: Date?, now: Date) -> Bool {
        guard let deadline = pendingDeadline else { return false }
        return now <= deadline
    }

    static func requestURL() -> URL? {
        let template = "\(callbackScheme)://\(callbackHost)?cert=$(BASE64_CERT)&pw=$(PASSWORD)"
        let unreserved = CharacterSet.alphanumerics.union(CharacterSet(charactersIn: "-._~"))
        guard let encoded = template.addingPercentEncoding(withAllowedCharacters: unreserved) else { return nil }
        return URL(string: "sidestore://certificate?callback_template=\(encoded)")
    }

    func openSideStore() {
        lastMessage = ""
        lastSuccess = false
        pendingRequestDeadline = nil
        guard let url = Self.requestURL() else {
            lastMessage = String(localized: "URL SideStore invalide.")
            return
        }
        pendingRequestDeadline = Date().addingTimeInterval(Self.pendingRequestLifetime)
        #if canImport(UIKit)
        UIApplication.shared.open(url) { [weak self] ok in
            guard let self, !ok else { return }
            self.pendingRequestDeadline = nil
            self.lastSuccess = false
            self.lastMessage = String(localized: "Impossible d'ouvrir SideStore : vérifie qu'il est installé sur cet appareil.")
        }
        #else
        _ = url
        lastSuccess = false
        #endif
    }

    private static func decodeBase64Flexible(_ raw: String) -> Data? {
        var s = (raw.removingPercentEncoding ?? raw)
            .replacingOccurrences(of: " ", with: "+")
            .replacingOccurrences(of: "-", with: "+")
            .replacingOccurrences(of: "_", with: "/")
            .trimmingCharacters(in: .whitespacesAndNewlines)
        let rem = s.count % 4
        if rem != 0 {
            s += String(repeating: "=", count: 4 - rem)
        }
        guard !s.isEmpty, let data = Data(base64Encoded: s), !data.isEmpty else { return nil }
        return data
    }

    private static func isValidPKCS12(_ data: Data, passphrase: String) -> Bool {
        var items: CFArray?
        let options: NSDictionary = [kSecImportExportPassphrase as String: passphrase]
        return SecPKCS12Import(data as CFData, options, &items) == errSecSuccess
    }

    /// Parses `ibuildernx://sidestore-cert?cert=<base64>&pw=<passphrase>`.
    static func parseCallbackURL(_ url: URL) -> (p12: Data, passphrase: String)? {
        guard url.scheme?.lowercased() == callbackScheme,
              url.host?.lowercased() == callbackHost,
              let baseQuery = url.query else {
            return nil
        }
        // Reattach fragment in case an unencoded `#` appeared inside the substituted passphrase.
        let query = url.fragment.map { "\(baseQuery)#\($0)" } ?? baseQuery
        let certRaw: String
        let pwRaw: String
        if let pwRange = query.range(of: "&pw=") {
            certRaw = String(query[..<pwRange.lowerBound])
            pwRaw = String(query[pwRange.upperBound...])
        } else {
            certRaw = query
            pwRaw = ""
        }
        guard certRaw.hasPrefix("cert=") else { return nil }
        let b64Encoded = String(certRaw.dropFirst("cert=".count))
        guard let data = decodeBase64Flexible(b64Encoded) else { return nil }
        let passphrase = pwRaw.removingPercentEncoding ?? pwRaw
        return (data, passphrase)
    }

    /// Handles `ibuildernx://` URLs. Returns `true` if the URL was consumed.
    @discardableResult
    func handle(url: URL, now: Date = Date()) -> Bool {
        guard url.scheme?.lowercased() == Self.callbackScheme else { return false }
        if url.host?.lowercased() == Self.callbackHost {
            // one-time: whatever this callback holds, the request it answers is used up
            let requested = Self.acceptsCallback(pendingDeadline: pendingRequestDeadline, now: now)
            pendingRequestDeadline = nil
            guard requested else {
                lastSuccess = false
                lastMessage = String(localized: "Certificat refusé : aucun import SideStore n'est en cours. Le certificat actuel est conservé ; pour en importer un, touche le bouton SideStore dans l'app.")
                return true
            }
        }
        guard let parsed = Self.parseCallbackURL(url) else {
            lastSuccess = false
            lastMessage = String(localized: "Réponse SideStore illisible ou certificat vide.")
            return true
        }
        guard Self.isValidPKCS12(parsed.p12, passphrase: parsed.passphrase) else {
            lastSuccess = false
            lastMessage = String(localized: "Certificat SideStore invalide ou mot de passe incorrect.")
            return true
        }
        let rc = parsed.p12.withUnsafeBytes { raw -> Int32 in
            guard let base = raw.bindMemory(to: UInt8.self).baseAddress else { return -1 }
            return parsed.passphrase.withCString { gameapp_identity_store_bytes(base, parsed.p12.count, $0) }
        }
        if rc == 0 || rc == 1 {
            lastSuccess = true
            lastMessage = rc == 0
                ? String(localized: "Certificat SideStore importé dans le Keychain (\(parsed.p12.count) octets).")
                : String(localized: "Certificat SideStore enregistré en stockage protégé (\(parsed.p12.count) octets).")
            NotificationCenter.default.post(name: .identityDidChange, object: nil)
        } else {
            lastSuccess = false
            lastMessage = String(localized: "Import SideStore refusé (code \(Int(rc))).")
        }
        return true
    }
}
