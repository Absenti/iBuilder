import Combine
import Foundation
import Security
#if canImport(UIKit)
import UIKit
#endif

extension Notification.Name {
    static let identityDidChange = Notification.Name("IBuilderIdentityDidChange")
}

/// A store that hands its signing certificate to another app on request: it shows its own confirmation, replaces
/// `$(BASE64_CERT)` and `$(PASSWORD)` in the callback template and opens the result. Read in each store's source:
/// SideStore `URLHandler.swift`, AltStore Classic `AppDelegate.swift` (2.2.1+, branch `classic`; AltStore PAL has no such
/// request), Feather `FeatherApp.swift` (2.2.0+). KSign, FlareStore and TrollStore have none: their users pick a `.p12`.
/// `scheme` must be listed in Info.plist's `LSApplicationQueriesSchemes`.
enum CertStore: String, CaseIterable, Identifiable {
    case sideStore, altStore, feather

    var id: String { rawValue }
    var name: String {
        switch self {
        case .sideStore: "SideStore"
        case .altStore: "AltStore"
        case .feather: "Feather"
        }
    }
    var scheme: String {
        switch self {
        case .sideStore: "sidestore"
        case .altStore: "altstore-classic"
        case .feather: "feather"
        }
    }
    var exportHost: String { self == .feather ? "export-certificate" : "certificate" }

    /// The stores a button is shown for: only installed ones (empty when none is found; `.p12` is shown beside it, C2-C-2.11).
    static func offered(isInstalled: (CertStore) -> Bool) -> [CertStore] {
        allCases.filter(isInstalled)
    }

    #if canImport(UIKit)
    @MainActor static var offered: [CertStore] {
        // A LiveContainer guest cannot receive the store's answer (LiveContainer owns the callback): its own button is shown instead.
        SideStoreCertImport.runsInLiveContainer ? [] : offered { store in URL(string: "\(store.scheme)://").map { UIApplication.shared.canOpenURL($0) } ?? false }
    }
    #endif
}

/// 1-tap certificate import from a store (`CertStore`), e.g. `sidestore://certificate?callback_template=...`.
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

    /// How long after `openStore()` the store's answer is accepted (the user may have to unlock or confirm there).
    static let pendingRequestLifetime: TimeInterval = 5 * 60
    /// Persisted deadline key so the 5-minute window survives an iOS cold relaunch while the user is in the store.
    static let pendingRequestDeadlineKey = "dev.ibuilder.sidestore.pendingRequestDeadline"
    /// The store the pending request was sent to, for the messages (persisted like the deadline).
    static let pendingStoreKey = "dev.ibuilder.sidestore.pendingStore"
    /// One-time random nonce bound to the outgoing `openStore()` request so another app/page cannot hijack the callback.
    static let pendingNonceKey = "dev.ibuilder.sidestore.pendingNonce"
    var pendingNonce: String? { defaults.string(forKey: Self.pendingNonceKey) }
    private let defaults: UserDefaults
    /// Set by `openStore()`, cleared by the first callback that uses it: a callback nobody asked for (another app, a web
    /// page) must not replace the signing identity. Persisted in `UserDefaults` for `pendingRequestLifetime` so a cold relaunch
    /// from the store still honours the user's request, while staying strictly one-time.
    private(set) var pendingRequestDeadline: Date?

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        let ts = defaults.double(forKey: Self.pendingRequestDeadlineKey)
        if ts > 0 {
            self.pendingRequestDeadline = Date(timeIntervalSince1970: ts)
        }
    }

    private func setPendingDeadline(_ deadline: Date?) {
        pendingRequestDeadline = deadline
        if let deadline {
            defaults.set(deadline.timeIntervalSince1970, forKey: Self.pendingRequestDeadlineKey)
        } else {
            defaults.removeObject(forKey: Self.pendingRequestDeadlineKey)
            defaults.removeObject(forKey: Self.pendingNonceKey)
        }
    }

    private var pendingStore: CertStore {
        defaults.string(forKey: Self.pendingStoreKey).flatMap(CertStore.init(rawValue:)) ?? .sideStore
    }

    /// Reads the pending deadline (from memory or `UserDefaults` after a cold relaunch) and clears both immediately.
    private func consumePendingDeadline() -> Date? {
        let deadline: Date?
        if let mem = pendingRequestDeadline {
            deadline = mem
        } else {
            let ts = defaults.double(forKey: Self.pendingRequestDeadlineKey)
            deadline = ts > 0 ? Date(timeIntervalSince1970: ts) : nil
        }
        setPendingDeadline(nil)
        return deadline
    }

    /// Whether a callback arriving at `now` answers a request of this process that is still open.
    nonisolated static func acceptsCallback(pendingDeadline: Date?, now: Date) -> Bool {
        guard let deadline = pendingDeadline else { return false }
        return now <= deadline
    }

    static func requestURL(for store: CertStore = .sideStore, nonce: String? = nil) -> URL? {
        let noncePart = nonce.map { "nonce=\($0)&" } ?? ""
        let template = "\(callbackScheme)://\(callbackHost)?\(noncePart)cert=$(BASE64_CERT)&pw=$(PASSWORD)"
        let unreserved = CharacterSet.alphanumerics.union(CharacterSet(charactersIn: "-._~"))
        guard let encoded = template.addingPercentEncoding(withAllowedCharacters: unreserved) else { return nil }
        return URL(string: "\(store.scheme)://\(store.exportHost)?callback_template=\(encoded)")
    }

    func openStore(_ store: CertStore = .sideStore, now: Date = Date()) {
        lastMessage = ""
        lastSuccess = false
        setPendingDeadline(nil)
        let nonce = UUID().uuidString.replacingOccurrences(of: "-", with: "").lowercased()
        guard let url = Self.requestURL(for: store, nonce: nonce) else {
            Self.onAutoImportLog?("\(store.name) 1 tap : URL de demande invalide")
            lastMessage = String(localized: "URL \(store.name) invalide.")
            return
        }
        defaults.set(store.rawValue, forKey: Self.pendingStoreKey)
        defaults.set(nonce, forKey: Self.pendingNonceKey)
        setPendingDeadline(now.addingTimeInterval(Self.pendingRequestLifetime))
        Self.onAutoImportLog?("\(store.name) 1 tap : demande d'export envoyée (fenêtre 5 min)")
        #if canImport(UIKit)
        UIApplication.shared.open(url) { [weak self] ok in
            guard let self else { return }
            if ok {
                Self.onAutoImportLog?("\(store.name) 1 tap : \(store.name) ouvert")
                return
            }
            self.setPendingDeadline(nil)
            Self.onAutoImportLog?("\(store.name) 1 tap : impossible d'ouvrir \(store.name)")
            self.lastSuccess = false
            self.lastMessage = String(localized: "Impossible d'ouvrir \(store.name) : vérifie qu'il est installé sur cet appareil.")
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

    /// Optional log sink wired by the app to `RunJournal.app` so silent automatic LiveContainer
    /// checks leave a trace in the journal without coupling this file to `RunJournal`.
    nonisolated(unsafe) static var onAutoImportLog: ((String) -> Void)?

    private static func isValidPKCS12(_ data: Data, passphrase: String) -> Bool {
        if case .ok = CertTeamCheck.inspectPKCS12(data, passphrase: passphrase) { return true }
        return false
    }

    /// Parses `ibuildernx://sidestore-cert?[nonce=<hex>&]cert=<base64>&pw=<passphrase>`.
    static func parseCallbackURL(_ url: URL) -> (p12: Data, passphrase: String, rawPassphrase: String, nonce: String?)? {
        guard url.scheme?.lowercased() == callbackScheme,
              url.host?.lowercased() == callbackHost,
              let baseQuery = url.query else {
            return nil
        }
        // Reattach fragment in case an unencoded `#` appeared inside the substituted passphrase.
        var query = url.fragment.map { "\(baseQuery)#\($0)" } ?? baseQuery
        var nonce: String? = nil
        if query.hasPrefix("nonce="), let amp = query.range(of: "&") {
            let n = String(query[query.index(query.startIndex, offsetBy: "nonce=".count)..<amp.lowerBound])
            if !n.isEmpty { nonce = n }
            query = String(query[amp.upperBound...])
        }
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
        return (data, passphrase, pwRaw, nonce)
    }

    // MARK: - LiveContainer

    /// Whether this app runs as a LiveContainer guest (LiveContainer sets `LC_HOME_PATH` and its classes live in the process).
    nonisolated static var runsInLiveContainer: Bool {
        getenv("LC_HOME_PATH") != nil || NSClassFromString("LCSharedUtils") != nil
    }

    /// The certificate LiveContainer signs with in JIT-less mode (the one the user imported into LiveContainer), read from
    /// LiveContainer's own app-group defaults: `+[NSUserDefaults lcSharedDefaults]` keys `LCCertificateData` and
    /// `LCCertificatePassword` (LiveContainer `LCBootstrap.m`, `LCSettingsView.swift`). A plain `UserDefaults(suiteName:)`
    /// would not work: LiveContainer redirects a guest's preference domains into the guest's own container. Private,
    /// unversioned API, so every call is guarded; nil when absent (JIT mode, never imported, older LiveContainer).
    /// Kept in memory only; never logged.
    /// Checks that a class method exists and returns an Objective-C object (`"@"`) before calling `perform(_:)`.
    nonisolated private static func classMethodReturnsObject(_ cls: AnyClass, _ sel: Selector) -> Bool {
        guard let m = class_getClassMethod(cls, sel) else { return false }
        let raw = method_copyReturnType(m)
        defer { free(raw) }
        return String(cString: raw) == "@"
    }

    nonisolated static func liveContainerCertificate() -> (p12: Data, passphrase: String)? {
        guard runsInLiveContainer else { return nil }
        var data: Data?
        var pass: String?
        let shared = NSSelectorFromString("lcSharedDefaults")
        if classMethodReturnsObject(UserDefaults.self, shared),
           let ud = UserDefaults.perform(shared)?.takeUnretainedValue() as? UserDefaults {
            data = ud.data(forKey: "LCCertificateData")
            pass = ud.string(forKey: "LCCertificatePassword")
        }
        if pass == nil, let cls = NSClassFromString("LCSharedUtils") as? NSObject.Type {
            let sel = NSSelectorFromString("certificatePassword")
            if classMethodReturnsObject(cls, sel) { pass = cls.perform(sel)?.takeUnretainedValue() as? String }
        }
        guard let p12 = data, !p12.isEmpty else { return nil }
        return (p12, pass ?? "")   // an empty passphrase is normal (SideStore's export)
    }

    /// Takes LiveContainer's certificate into the Keychain, as the .p12 import does. `automatic` (at launch): only when no
    /// certificate is imported yet and silent when LiveContainer has none; the button (`automatic == false`) replaces the
    /// current one and always says what happened.
    func importFromLiveContainer(automatic: Bool) {
        if automatic {
            var len = 0
            guard gameapp_identity_status(&len) == 0 else { return }
        }
        guard let cert = Self.liveContainerCertificate() else {
            if automatic {
                Self.onAutoImportLog?("import auto LiveContainer : aucun certificat trouvé (mode JIT-less non configuré ?)")
            } else {
                lastSuccess = false
                Self.onAutoImportLog?("LiveContainer 1 tap : aucun certificat trouvé")
                lastMessage = String(localized: "Aucun certificat trouvé dans LiveContainer : importe-le d'abord dans LiveContainer (mode JIT-less), ou importe un .p12 ici.")
            }
            return
        }
        if CertTeamCheck.rejectForStore(cert.p12, passphrase: cert.passphrase) != nil {
            Self.onAutoImportLog?("LiveContainer \(automatic ? "auto" : "1 tap") : certificat illisible ou mot de passe incorrect")
            if !automatic {
                lastSuccess = false
                lastMessage = String(localized: "Certificat LiveContainer illisible ou mot de passe incorrect.")
            }
            return
        }
        let rc = cert.p12.withUnsafeBytes { raw -> Int32 in
            guard let base = raw.bindMemory(to: UInt8.self).baseAddress else { return -1 }
            return cert.passphrase.withCString { gameapp_identity_store_bytes(base, cert.p12.count, $0) }
        }
        if rc == 0 || rc == 1 {
            CertTeamCheck.saveMetadata(forPKCS12: cert.p12, passphrase: cert.passphrase)
            CertProfileCheck.forget()
            Self.onAutoImportLog?("LiveContainer \(automatic ? "auto" : "1 tap") : certificat importé (\(cert.p12.count) octets), \(CertTeamCheck.logFacts(forPKCS12: cert.p12, passphrase: cert.passphrase))")
            lastSuccess = true
            var msg = rc == 0
                ? String(localized: "Certificat LiveContainer importé dans le Keychain (\(cert.p12.count) octets).")
                : String(localized: "Certificat LiveContainer enregistré en stockage protégé (\(cert.p12.count) octets).")
            if let warn = CertTeamCheck.mismatchWarning(forPKCS12: cert.p12, passphrase: cert.passphrase) ?? CertTeamCheck.profileWarning(inProfile: CertProfileCheck.current) {
                msg += "\n" + warn
            }
            lastMessage = msg
            NotificationCenter.default.post(name: .identityDidChange, object: nil)
        } else {
            Self.onAutoImportLog?("LiveContainer \(automatic ? "auto" : "1 tap") : enregistrement refusé (code \(Int(rc)))")
            if !automatic {
                lastSuccess = false
                lastMessage = Self.isDiskFullStoreError(rc)
                    ? Self.diskFullStoreMessage
                    : String(localized: "Import LiveContainer refusé (code \(Int(rc))).")
            }
        }
    }

    /// Handles `ibuildernx://sidestore-cert?...` URLs. Returns `true` if the URL was consumed.
    @discardableResult
    func handle(url: URL, now: Date = Date()) -> Bool {
        guard url.scheme?.lowercased() == Self.callbackScheme,
              url.host?.lowercased() == Self.callbackHost else { return false }
        let store = pendingStore.name
        Self.onAutoImportLog?("\(store) 1 tap : callback reçu")
        // R7-10: verify the request is open AND the callback carries the matching one-time nonce BEFORE consuming the
        // pending request, so a stray/malformed URL from another app cannot cancel an import in progress.
        let currentDeadline: Date? = pendingRequestDeadline ?? {
            let ts = defaults.double(forKey: Self.pendingRequestDeadlineKey)
            return ts > 0 ? Date(timeIntervalSince1970: ts) : nil
        }()
        let requested = Self.acceptsCallback(pendingDeadline: currentDeadline, now: now)
        guard requested else {
            if currentDeadline != nil { setPendingDeadline(nil) }
            Self.onAutoImportLog?("\(store) 1 tap : callback refusé (aucune demande en cours ou expirée)")
            lastSuccess = false
            lastMessage = String(localized: "Certificat refusé : aucun import n'est en cours. Le certificat actuel est conservé ; pour en importer un, touche le bouton de ton store dans l'app.")
            return true
        }
        guard let expectedNonce = defaults.string(forKey: Self.pendingNonceKey), !expectedNonce.isEmpty else {
            // Persisted deadline without a nonce (e.g. upgrade mid-flow): refuse rather than skipping the nonce check.
            setPendingDeadline(nil)
            Self.onAutoImportLog?("\(store) 1 tap : callback refusé (jeton de demande manquant)")
            lastSuccess = false
            lastMessage = String(localized: "Certificat refusé : aucun import n'est en cours. Le certificat actuel est conservé ; pour en importer un, touche le bouton de ton store dans l'app.")
            return true
        }
        guard var parsed = Self.parseCallbackURL(url) else {
            Self.onAutoImportLog?("\(store) 1 tap : réponse illisible ou certificat vide")
            lastSuccess = false
            lastMessage = String(localized: "Réponse \(store) illisible ou certificat vide.")
            return true
        }
        guard parsed.nonce == expectedNonce else {
            Self.onAutoImportLog?("\(store) 1 tap : callback refusé (jeton de demande invalide)")
            lastSuccess = false
            lastMessage = String(localized: "Certificat refusé : aucun import n'est en cours. Le certificat actuel est conservé ; pour en importer un, touche le bouton de ton store dans l'app.")
            return true
        }
        // Valid nonce for this pending request: consume it now so it remains strictly one-time.
        _ = consumePendingDeadline()
        // The stores put the password in as it is, not percent-encoded: one holding a "%41" must not be decoded.
        if !Self.isValidPKCS12(parsed.p12, passphrase: parsed.passphrase), parsed.rawPassphrase != parsed.passphrase,
           Self.isValidPKCS12(parsed.p12, passphrase: parsed.rawPassphrase) {
            parsed.passphrase = parsed.rawPassphrase
        }
        guard Self.isValidPKCS12(parsed.p12, passphrase: parsed.passphrase) else {
            Self.onAutoImportLog?("\(store) 1 tap : certificat invalide ou mot de passe incorrect")
            lastSuccess = false
            lastMessage = String(localized: "Certificat \(store) invalide ou mot de passe incorrect.")
            return true
        }
        let rc = parsed.p12.withUnsafeBytes { raw -> Int32 in
            guard let base = raw.bindMemory(to: UInt8.self).baseAddress else { return -1 }
            return parsed.passphrase.withCString { gameapp_identity_store_bytes(base, parsed.p12.count, $0) }
        }
        if rc == 0 || rc == 1 {
            CertTeamCheck.saveMetadata(forPKCS12: parsed.p12, passphrase: parsed.passphrase)
            CertProfileCheck.forget()
            Self.onAutoImportLog?("\(store) 1 tap : \(CertTeamCheck.logFacts(forPKCS12: parsed.p12, passphrase: parsed.passphrase))")
            lastSuccess = true
            Self.onAutoImportLog?(
                rc == 0
                    ? "\(store) 1 tap : certificat importé dans le Keychain (\(parsed.p12.count) octets)"
                    : "\(store) 1 tap : certificat enregistré en stockage protégé (\(parsed.p12.count) octets)"
            )
            var msg = rc == 0
                ? String(localized: "Certificat \(store) importé dans le Keychain (\(parsed.p12.count) octets).")
                : String(localized: "Certificat \(store) enregistré en stockage protégé (\(parsed.p12.count) octets).")
            if let warn = CertTeamCheck.mismatchWarning(forPKCS12: parsed.p12, passphrase: parsed.passphrase) ?? CertTeamCheck.profileWarning(inProfile: CertProfileCheck.current) {
                msg += "\n" + warn
            }
            lastMessage = msg
            NotificationCenter.default.post(name: .identityDidChange, object: nil)
        } else {
            Self.onAutoImportLog?("\(store) 1 tap : enregistrement refusé (code \(Int(rc)))")
            lastSuccess = false
            lastMessage = Self.isDiskFullStoreError(rc)
                ? Self.diskFullStoreMessage
                : String(localized: "Import \(store) refusé (code \(Int(rc))).")
        }
        return true
    }

    /// Reads a user-picked `.p12` off the main thread through `NSFileCoordinator` so evicted
    /// iCloud Drive files are materialized first and slow file providers never block the UI.
    nonisolated static func readPickedP12(at url: URL) async -> (Data?, String?) {
        await Task.detached { () -> (Data?, String?) in
            let scoped = url.startAccessingSecurityScopedResource()
            defer {
                if scoped { url.stopAccessingSecurityScopedResource() }
                if TempSweepLogic.isInTemp(url) { try? FileManager.default.removeItem(at: url) }
            }
            var err: NSError?
            var read: Data?
            var readError: Error?
            NSFileCoordinator().coordinate(readingItemAt: url, options: [], error: &err) { u in
                do { read = try Data(contentsOf: u) } catch { readError = error }
            }
            return (read, (err ?? readError)?.localizedDescription)
        }.value
    }

    /// Matches `IDENTITY_FILE_ERR_BASE - ENOSPC/EDQUOT` returned by `gameapp_identity_store_bytes` on Darwin.
    nonisolated static func isDiskFullStoreError(_ rc: Int32) -> Bool {
        rc == -100028 || rc == -100069
    }

    nonisolated static var diskFullStoreMessage: String {
        String(localized: "Pas assez de place pour enregistrer le certificat (.p12) sur cet appareil.")
    }

    /// Stores a manually picked `.p12` into the Keychain (rejecting only a wrong passphrase so
    /// MAC-less or legacy RC2 `.p12` files still work with zsign), persists non-secret metadata,
    /// and appends any non-blocking Team ID mismatch warning.
    @discardableResult
    static func storeManualP12(_ data: Data, passphrase: String) -> (ok: Bool, message: String) {
        if let rej = CertTeamCheck.rejectForStore(data, passphrase: passphrase) {
            if rej == .wrongPassword {
                return (false, String(localized: "Mauvaise phrase pour ce .p12 : rien n'a été importé, ton certificat actuel est conservé."))
            }
            return (false, String(localized: "Ce fichier .p12 est invalide ou illisible : rien n'a été importé, ton certificat actuel est conservé."))
        }
        let rc = data.withUnsafeBytes { raw -> Int32 in
            guard let base = raw.bindMemory(to: UInt8.self).baseAddress else { return -1 }
            return passphrase.withCString { gameapp_identity_store_bytes(base, data.count, $0) }
        }
        if rc == 0 || rc == 1 {
            CertTeamCheck.saveMetadata(forPKCS12: data, passphrase: passphrase)
            CertProfileCheck.forget()
            onAutoImportLog?(".p12 importé à la main (\(data.count) octets), \(CertTeamCheck.logFacts(forPKCS12: data, passphrase: passphrase))")
            var note = rc == 0
                ? String(localized: "certificat importé")
                : String(localized: "certificat enregistré (stockage protégé)")
            if let warn = CertTeamCheck.mismatchWarning(forPKCS12: data, passphrase: passphrase) ?? CertTeamCheck.profileWarning(inProfile: CertProfileCheck.current) {
                note += "\n" + warn
            }
            SideStoreCertImport.shared.lastMessage = ""
            NotificationCenter.default.post(name: .identityDidChange, object: nil)
            return (true, note)
        }
        if isDiskFullStoreError(rc) {
            return (false, diskFullStoreMessage)
        }
        return (false, String(localized: "import refusé (code \(Int(rc)))"))
    }
}
