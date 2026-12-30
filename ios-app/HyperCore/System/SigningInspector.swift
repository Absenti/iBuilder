import CryptoKit
import Foundation
import Security

/// What the process is actually signed as, read from the kernel (`csops`), not from `Info.plist`.
///
/// Why it matters: an installer with an **explicit** profile (FlareStore and friends) re-signs the
/// app so that the `application-identifier` entitlement is `<TEAM>.<bundle id>`, while
/// `CFBundleIdentifier` stays `dev.ibuilder.app`.  The document picker's remote service compares
/// the two, and refuses to hand out a sandbox extension when they disagree — the picker closes
/// without ever calling its delegate.  This type makes that disagreement visible instead of silent.
enum SigningInspector {
    struct Status {
        let infoPlistBundleID: String
        let entitledBundleID: String?
        let teamIdentifier: String?
        let codeDirectoryIdentity: String?
        let hasIncreasedMemoryLimit: Bool?
        let provisioningExpiration: Date?
        let provisioningTeamID: String?
        var hasExtendedAddressing: Bool? = nil

        /// `TEAM.*` — a wildcard profile names no app in particular, so there is nothing to compare.
        var isWildcard: Bool {
            guard let id = entitledBundleID else { return false }
            return id.contains("*")
        }

        var hasMismatch: Bool {
            guard let id = entitledBundleID, !isWildcard else { return false }
            return id != infoPlistBundleID
        }

        var daysUntilExpiration: Double? {
            provisioningExpiration.map { $0.timeIntervalSinceNow / 86_400.0 }
        }

        var isExpired: Bool {
            daysUntilExpiration.map { $0 <= 0 } ?? false
        }

        var isExpiringSoon: Bool {
            daysUntilExpiration.map { $0 > 0 && $0 < 2.0 } ?? false
        }

        var expirationSummary: String? {
            guard let days = daysUntilExpiration else { return nil }
            if days <= 0 {
                return String(localized: "profil expiré")
            }
            if days < 1.0 {
                let hours = max(1, Int((days * 24.0).rounded(.down)))
                return hours == 1 ? String(localized: "1 h restante") : String(localized: "\(hours) h restantes")
            }
            let wholeDays = Int(days.rounded(.down))
            return wholeDays == 1
                ? String(localized: "1 jour restant")
                : String(localized: "\(wholeDays) jours restants")
        }

        var increasedMemorySummary: String { Self.entitlementSummary(hasIncreasedMemoryLimit) }
        var extendedAddressingSummary: String { Self.entitlementSummary(hasExtendedAddressing) }

        /// What the kernel granted this process; `file` (the executable's own signature: 1, 0, -1) only where csops says nothing. In LiveContainer the two
        /// differ: the file is iBuilderNX's or the exported game's, the rights are LiveContainer's.
        func increasedMemory(file: Int32) -> Bool? { hasIncreasedMemoryLimit ?? (file < 0 ? nil : file == 1) }
        func extendedAddressing(file: Int32) -> Bool? { hasExtendedAddressing ?? (file < 0 ? nil : file == 1) }

        static func entitlementSummary(_ granted: Bool?) -> String {
            switch granted {
            case .some(true): return String(localized: "oui")
            case .some(false): return String(localized: "non (absent du profil)")
            case .none: return String(localized: "illisible")
            }
        }

        var summary: String {
            guard let id = entitledBundleID else { return String(localized: "entitlement illisible") }
            if isWildcard { return String(localized: "profil générique (\(id))") }
            return hasMismatch ? String(localized: "décalage : \(id) ≠ \(infoPlistBundleID)") : String(localized: "aligné (\(id))")
        }
    }

    // csops(2) is a private-but-stable BSD call; the constants are the ones in <sys/codesign.h>.
    @_silgen_name("csops")
    private static func csops(_ pid: pid_t, _ ops: UInt32, _ addr: UnsafeMutableRawPointer?, _ size: Int) -> Int32

    private static let CS_OPS_ENTITLEMENTS_BLOB: UInt32 = 7
    private static let CS_OPS_IDENTITY: UInt32 = 11
    private static let MAGIC_ENTITLEMENTS: UInt32 = 0xFADE_7171

    static let current: Status = inspect()

    private static func inspect() -> Status {
        let infoID = Bundle.main.bundleIdentifier ?? ""
        let blob = entitlementsBlob()
        var entitled: String?
        var team: String?
        var increasedMemory: Bool?
        var extendedAddressing: Bool?
        if let blob, let plist = try? PropertyListSerialization.propertyList(from: blob, options: [], format: nil),
           let dict = plist as? [String: Any] {
            entitled = dict["application-identifier"] as? String
            team = dict["com.apple.developer.team-identifier"] as? String
            increasedMemory = (dict["com.apple.developer.kernel.increased-memory-limit"] as? Bool) ?? false
            extendedAddressing = (dict["com.apple.developer.kernel.extended-virtual-addressing"] as? Bool) ?? false
        }
        let provData = Bundle.main.url(forResource: "embedded", withExtension: "mobileprovision")
            .flatMap { try? Data(contentsOf: $0) }
        let prov: (expiration: Date?, teamID: String?) = provData.map(parseProvisioningProfile) ?? (nil, nil)
        return Status(
            infoPlistBundleID: infoID,
            entitledBundleID: entitled.flatMap(bundleID(fromEntitlement:)),
            teamIdentifier: team,
            codeDirectoryIdentity: identityString(),
            hasIncreasedMemoryLimit: increasedMemory,
            // a LiveContainer guest may keep the profile of another account, which iOS does not look at
            provisioningExpiration: team == nil || prov.teamID == nil || prov.teamID == team ? prov.expiration : nil,
            provisioningTeamID: prov.teamID,
            hasExtendedAddressing: extendedAddressing
        )
    }

    /// Extracts `ExpirationDate` and the first `TeamIdentifier` from a CMS-wrapped `.mobileprovision` blob.
    static func parseProvisioningProfile(_ data: Data) -> (expiration: Date?, teamID: String?) {
        for marker in [Data("<?xml".utf8), Data("<plist".utf8)] {
            guard let start = data.range(of: marker),
                  let end = data.range(of: Data("</plist>".utf8), in: start.lowerBound..<data.endIndex) else {
                continue
            }
            let xml = data[start.lowerBound..<end.upperBound]
            if let plist = try? PropertyListSerialization.propertyList(from: xml, options: [], format: nil),
               let dict = plist as? [String: Any] {
                let expiration = dict["ExpirationDate"] as? Date
                let teamID = (dict["TeamIdentifier"] as? [String])?.first
                return (expiration, teamID)
            }
        }
        return (nil, nil)
    }

    /// `ABCDE12345.com.example.sideloaded` -> `com.example.sideloaded`.
    /// The prefix is cut at the FIRST dot rather than compared with the team id: they usually agree,
    /// and when they do not the entitlement is still the app's identifier.
    static func bundleID(fromEntitlement value: String) -> String? {
        guard !value.contains("*") else { return value }
        guard let dot = value.firstIndex(of: ".") else { return nil }
        let tail = String(value[value.index(after: dot)...])
        return tail.isEmpty ? nil : tail
    }

    private static func entitlementsBlob() -> Data? {
        for size in [64 << 10, 256 << 10] {
            var buf = [UInt8](repeating: 0, count: size)
            let rc: Int32 = buf.withUnsafeMutableBytes { raw in
                csops(getpid(), CS_OPS_ENTITLEMENTS_BLOB, raw.baseAddress, raw.count)
            }
            if rc == 0 {
                return stripHeader(buf)
            }
            if errno != ERANGE { return nil }
        }
        return nil
    }

    private static func identityString() -> String? {
        var buf = [UInt8](repeating: 0, count: 4 << 10)
        let rc: Int32 = buf.withUnsafeMutableBytes { raw in
            csops(getpid(), CS_OPS_IDENTITY, raw.baseAddress, raw.count)
        }
        guard rc == 0 else { return nil }
        // XNU's CS_OPS_IDENTITY writes an 8-byte header (4-byte magic: 0 on Darwin, followed by a
        // 4-byte big-endian total length including those 8 bytes) then the NUL-terminated identity
        // string.  If byte 0 is non-zero and no known blob header matches, fall back to a bare string.
        let data: Data
        if let stripped = stripIdentityHeader(buf) {
            data = stripped
        } else {
            data = Data(buf.prefix { $0 != 0 })
        }
        let text = String(decoding: data, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
        return text.isEmpty ? nil : text
    }

    /// Parses the 8-byte header returned by `CS_OPS_IDENTITY`: 4-byte magic (`0` on XNU or a
    /// `0xFADE....` CS magic) + 4-byte big-endian total length, followed by a NUL-terminated string.
    private static func stripIdentityHeader(_ buf: [UInt8]) -> Data? {
        guard buf.count > 8 else { return nil }
        let magic = (UInt32(buf[0]) << 24) | (UInt32(buf[1]) << 16) | (UInt32(buf[2]) << 8) | UInt32(buf[3])
        guard magic == 0 || (magic >> 16) == 0xFADE else { return nil }
        let total = (Int(buf[4]) << 24) | (Int(buf[5]) << 16) | (Int(buf[6]) << 8) | Int(buf[7])
        guard total > 8 else { return nil }
        let payloadLen = min(total - 8, buf.count - 8)
        let slice = buf[8..<(8 + payloadLen)].prefix { $0 != 0 }
        return Data(slice)
    }

    /// The blob starts with an 8-byte header: magic 0xFADE7171 then a big-endian length.
    static func stripHeader(_ buf: [UInt8]) -> Data? {
        guard buf.count > 8 else { return nil }
        let magic = (UInt32(buf[0]) << 24) | (UInt32(buf[1]) << 16) | (UInt32(buf[2]) << 8) | UInt32(buf[3])
        guard magic == MAGIC_ENTITLEMENTS else { return nil }
        let length = (Int(buf[4]) << 24) | (Int(buf[5]) << 16) | (Int(buf[6]) << 8) | Int(buf[7])
        guard length > 8 else { return nil }
        let n = min(length - 8, buf.count - 8)
        return Data(buf[8..<(8 + n)])
    }
}

/// Non-blocking Team ID check for imported `.p12` signing certificates.
///
/// Compares the certificate subject's Organizational Unit (OU, OID `2.5.4.11` — Apple's Team ID)
/// against the app's own `SigningInspector.current.teamIdentifier` (read from the kernel via
/// `csops`, which is what iOS checks on `dlopen`). Placed alongside `SigningInspector` so it is
/// compiled by `HyperCore.xcodeproj` and `gate-swift-tests.sh` without modifying the project file.
enum CertTeamCheck {
    /// OID 2.5.4.11 (`organizationalUnitName` / `OU`) encoded in DER (without tag/length).
    private static let ouOID: [UInt8] = [0x55, 0x04, 0x0B]
    /// OID 2.5.4.3 (`commonName` / `CN`) encoded in DER (without tag/length).
    private static let cnOID: [UInt8] = [0x55, 0x04, 0x03]
    private static let metadataDefaultsKey = "HyperCore.certMetadata.v1"

    /// Public, non-secret metadata extracted from an imported `.p12`'s leaf certificate.
    struct CertDetails: Equatable, Codable {
        let teamID: String?
        let commonName: String?
        let notAfter: Date?
        /// first bytes of the SHA-256 of the public certificate: two certificates of one team differ by nothing else here (nil: imported by an older app)
        var print: String? = nil

        /// Distribution certificates lack `get-task-allow` and cannot run code `dlopen`'d from Documents.
        var isDistribution: Bool {
            guard let cn = commonName?.lowercased() else { return false }
            return cn.contains("distribution")
        }
    }

    /// High-level health status displayed in Settings (never blocks import).
    enum CertHealth: Equatable {
        case missing
        case valid(team: String)
        case wrongTeam(cert: String, app: String)
        /// of the right team, but not the certificate this app was installed with: its profile does not list it, so iOS refuses every game signed with it
        /// (an iPad Pro M5, December 24, 2026: 8 launches refused before the player found the right .p12)
        case notInProfile
        case expired
        case distribution
        case presentUnknown

        var isHealthy: Bool {
            if case .valid = self { return true }
            return false
        }

        var isProblem: Bool {
            switch self {
            case .wrongTeam, .notInProfile, .expired, .distribution: return true
            case .missing, .valid, .presentUnknown: return false
            }
        }
    }

    /// Result of inspecting a `.p12` via OpenSSL (`nxpocket_p12_certificate`, which supports legacy
    /// ciphers and MAC-less SideStore exports) with fallback to `SecPKCS12Import`.
    enum PKCS12InspectResult: Equatable {
        case ok(der: Data)
        case wrongPassword
        case invalid
    }

    /// Inspects a PKCS#12 blob using `nxpocket_p12_certificate` (OpenSSL + legacy provider, matching
    /// zsign's exact rules for SideStore MAC-less exports). Falls back to `SecPKCS12Import` only
    /// when `nxpocket_p12_certificate` is unavailable (e.g. unit test harness returning `< 0`).
    static func inspectPKCS12(_ data: Data, passphrase: String) -> PKCS12InspectResult {
        guard !data.isEmpty else { return .invalid }
        var derBuf = [UInt8](repeating: 0, count: 64 * 1024)
        var derLen: Int32 = 0
        var errBuf = [CChar](repeating: 0, count: 256)
        let rc: Int32 = data.withUnsafeBytes { raw in
            guard let base = raw.bindMemory(to: UInt8.self).baseAddress else { return -1 }
            return passphrase.withCString { pass in
                nxpocket_p12_certificate(base, Int32(data.count), pass, &derBuf, Int32(derBuf.count), &derLen, &errBuf, Int32(errBuf.count))
            }
        }
        if rc == 0, derLen > 0, Int(derLen) <= derBuf.count {
            return .ok(der: Data(derBuf.prefix(Int(derLen))))
        }
        if rc == 1 { // NXPOCKET_P12_WRONG_PASSWORD
            return .wrongPassword
        }
        if rc > 0 { // UNREADABLE / NO_CERTIFICATE / TOO_LARGE
            return .invalid
        }
        // rc < 0: OpenSSL shim unavailable (macOS unit-test harness) -> fall back to SecPKCS12Import.
        var items: CFArray?
        let options: NSDictionary = [kSecImportExportPassphrase as String: passphrase]
        let status = SecPKCS12Import(data as CFData, options, &items)
        if status == errSecAuthFailed { return .wrongPassword }
        guard status == errSecSuccess,
              let list = items as? [[String: Any]] else {
            return .invalid
        }
        for entry in list {
            guard let raw = entry[kSecImportItemIdentity as String] else { continue }
            let cfVal = raw as CFTypeRef
            guard CFGetTypeID(cfVal) == SecIdentityGetTypeID() else { continue }
            // swiftlint:disable:next force_cast
            let identity = raw as! SecIdentity
            var cert: SecCertificate?
            if SecIdentityCopyCertificate(identity, &cert) == errSecSuccess, let cert {
                return .ok(der: SecCertificateCopyData(cert) as Data)
            }
        }
        return .invalid
    }

    /// Returns `true` when the `.p12` opens with an empty passphrase (`""`), including MAC-less
    /// SideStore exports, allowing manual `.p12` import without showing the passphrase prompt.
    static func opensWithEmptyPassphrase(_ data: Data) -> Bool {
        if case .ok = inspectPKCS12(data, passphrase: "") { return true }
        return false
    }

    /// Returns `true` when `passphrase` is explicitly rejected as wrong for `data`.
    static func isWrongPassphrase(_ data: Data, passphrase: String) -> Bool {
        inspectPKCS12(data, passphrase: passphrase) == .wrongPassword
    }

    /// Validates a `.p12` before overwriting the stored certificate.
    /// Rejects `.wrongPassword` and OpenSSL `.invalid` (`rc > 0`, which zsign would also reject),
    /// while keeping acceptance when the OpenSSL shim is absent (`rc < 0`, e.g. unit-test harness)
    /// unless `SecPKCS12Import` explicitly reports `errSecAuthFailed`.
    static func rejectForStore(_ data: Data, passphrase: String) -> PKCS12InspectResult? {
        guard !data.isEmpty else { return .invalid }
        var derBuf = [UInt8](repeating: 0, count: 64 * 1024)
        var derLen: Int32 = 0
        var errBuf = [CChar](repeating: 0, count: 256)
        let rc: Int32 = data.withUnsafeBytes { raw in
            guard let base = raw.bindMemory(to: UInt8.self).baseAddress else { return -1 }
            return passphrase.withCString { pass in
                nxpocket_p12_certificate(base, Int32(data.count), pass, &derBuf, Int32(derBuf.count), &derLen, &errBuf, Int32(errBuf.count))
            }
        }
        if rc == 0 { return nil }
        if rc == 1 { return .wrongPassword }
        if rc > 0 { return .invalid }
        var items: CFArray?
        let options: NSDictionary = [kSecImportExportPassphrase as String: passphrase]
        let status = SecPKCS12Import(data as CFData, options, &items)
        return status == errSecAuthFailed ? .wrongPassword : nil
    }

    /// Extracts public certificate metadata (OU/Team ID, CN, `notAfter`) from a PKCS#12 blob via
    /// OpenSSL (`nxpocket_p12_certificate`, supporting SideStore MAC-less exports) or `SecPKCS12Import`.
    static func certificateDetails(fromPKCS12 data: Data, passphrase: String) -> CertDetails? {
        guard case .ok(let der) = inspectPKCS12(data, passphrase: passphrase) else {
            return nil
        }
        return certificateDetails(fromCertificateDER: der)
    }

    /// Extracts the certificate's Organizational Unit (OU / Team ID) from a PKCS#12 blob.
    static func teamID(fromPKCS12 data: Data, passphrase: String) -> String? {
        certificateDetails(fromPKCS12: data, passphrase: passphrase)?.teamID
    }

    /// Persists ONLY non-secret public certificate metadata (Team ID, CN, expiration) after a
    /// successful import so Settings can show a clear status badge. Clears stale metadata when
    /// iOS cannot read the newly imported `.p12`.
    static func saveMetadata(forPKCS12 data: Data, passphrase: String, defaults: UserDefaults = .standard) {
        defaults.removeObject(forKey: metadataDefaultsKey)
        guard case .ok(let der) = inspectPKCS12(data, passphrase: passphrase), var details = certificateDetails(fromCertificateDER: der) else { return }
        details.print = fingerprint(der)
        if let encoded = try? JSONEncoder().encode(details) { defaults.set(encoded, forKey: metadataDefaultsKey) }
    }

    /// The certificate in one log line: team, the app's team, expiry, first bytes of the public certificate's SHA-256. Nothing secret, no name.
    static func logFacts(forPKCS12 data: Data, passphrase: String, appTeamID: String? = SigningInspector.current.teamIdentifier) -> String {
        guard case .ok(let der) = inspectPKCS12(data, passphrase: passphrase) else { return "certificat non vérifiable" }
        let details = certificateDetails(fromCertificateDER: der)
        let print = fingerprint(der)
        let expiry = details?.notAfter.map { ISO8601DateFormatter().string(from: $0) } ?? "?"
        return "équipe \(details?.teamID ?? "?") (app : \(appTeamID ?? "?")), expire \(expiry), empreinte \(print)"
    }

    private static func fingerprint(_ der: Data) -> String { SHA256.hash(data: der).prefix(4).map { String(format: "%02x", $0) }.joined() }

    static func loadMetadata(defaults: UserDefaults = .standard) -> CertDetails? {
        guard let raw = defaults.data(forKey: metadataDefaultsKey) else { return nil }
        return try? JSONDecoder().decode(CertDetails.self, from: raw)
    }

    /// Evaluates the certificate status for display in Settings. `inProfile`: `gameapp_certificate_in_profile()` (`CertProfileCheck.current`), only a certain « no » says anything.
    static func evaluate(
        identityPresent: Bool,
        metadata: CertDetails?,
        inProfile: Int32 = -1,
        appTeamID: String? = SigningInspector.current.teamIdentifier,
        now: Date = Date()
    ) -> (health: CertHealth, label: String) {
        guard identityPresent else {
            return (.missing, String(localized: "non importé (export seulement)"))
        }
        let other = (health: CertHealth.notInProfile, label: String(localized: "pas celui de l'app (absent de son profil)"))
        guard let meta = metadata else {
            return inProfile == 0 ? other : (.presentUnknown, String(localized: "présent (équipe non vérifiable)"))
        }
        if let exp = meta.notAfter, exp <= now {
            return (.expired, String(localized: "expiré (à renouveler)"))
        }
        let certTeam = meta.teamID?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let appTeam = appTeamID?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if !certTeam.isEmpty && !appTeam.isEmpty && certTeam.caseInsensitiveCompare(appTeam) != .orderedSame {
            return (.wrongTeam(cert: certTeam, app: appTeam), String(localized: "mauvaise équipe (\(certTeam) ≠ \(appTeam))"))
        }
        if meta.isDistribution {
            return (.distribution, String(localized: "certificat Distribution (export uniquement)"))
        }
        if inProfile == 0 { return other }
        if !certTeam.isEmpty && !appTeam.isEmpty {
            return (.valid(team: certTeam), String(localized: "valide (équipe \(certTeam))"))
        }
        if !certTeam.isEmpty {
            return (.presentUnknown, String(localized: "présent (équipe \(certTeam), équipe de l'app inconnue)"))
        }
        return (.presentUnknown, String(localized: "présent (équipe non vérifiable)"))
    }

    /// « Play in iBuilder »: can this app start a built game itself with the imported certificate? `nil` when it cannot be told before trying.
    /// `relaxedEnv` is `gameapp_relaxed_signing_env()`: with JIT, TrollStore or on a Mac a game starts without a certificate.
    static func playInApp(health: CertHealth, relaxedEnv: String) -> (can: Bool?, label: String) {
        if case .valid = health { return (true, String(localized: "oui")) }
        switch relaxedEnv {
        case "": break
        case "jit": return (true, String(localized: "oui, tant que le JIT est actif"))
        default: return (true, String(localized: "oui, sans certificat (\(relaxedEnv == "mac" ? "Mac" : "TrollStore"))"))
        }
        switch health {
        case .valid: return (true, String(localized: "oui"))
        case .missing: return (false, String(localized: "non : aucun certificat importé"))
        case .expired: return (false, String(localized: "non : certificat expiré"))
        case .wrongTeam, .notInProfile: return (false, String(localized: "non : pas le certificat qui a signé l'app"))
        case .distribution: return (false, String(localized: "non : certificat Distribution"))
        case .presentUnknown: return (nil, String(localized: "à confirmer en lançant un jeu"))
        }
    }

    /// Pure DER parser: extracts `subject` OU (OID `2.5.4.11`), `subject` CN (OID `2.5.4.3`), and
    /// `validity.notAfter` from an X.509 certificate (ignoring `issuer`). Returns `nil` on
    /// malformed or truncated DER input.
    static func certificateDetails(fromCertificateDER der: Data) -> CertDetails? {
        let bytes = [UInt8](der)
        var rootIdx = 0
        // Certificate ::= SEQUENCE { tbsCertificate, signatureAlgorithm, signatureValue }
        guard let certSeq = readTLV(bytes, at: &rootIdx), certSeq.tag == 0x30 else { return nil }

        var certIdx = certSeq.valueRange.lowerBound
        let certEnd = certSeq.valueRange.upperBound
        // tbsCertificate ::= SEQUENCE { [0] version OPTIONAL, serialNumber, signature, issuer, validity, subject, ... }
        guard let tbs = readTLV(bytes, at: &certIdx, limit: certEnd), tbs.tag == 0x30 else { return nil }

        var tbsIdx = tbs.valueRange.lowerBound
        let tbsEnd = tbs.valueRange.upperBound

        guard let first = readTLV(bytes, at: &tbsIdx, limit: tbsEnd) else { return nil }
        // Optional explicit [0] version tag (0xA0); otherwise `first` is already serialNumber (0x02).
        if first.tag == 0xA0 {
            guard let serial = readTLV(bytes, at: &tbsIdx, limit: tbsEnd), serial.tag == 0x02 else { return nil }
        } else if first.tag != 0x02 {
            return nil
        }
        // signature (SEQUENCE), issuer (SEQUENCE), validity (SEQUENCE), subject (SEQUENCE)
        guard let sig = readTLV(bytes, at: &tbsIdx, limit: tbsEnd), sig.tag == 0x30,
              let issuer = readTLV(bytes, at: &tbsIdx, limit: tbsEnd), issuer.tag == 0x30,
              let validity = readTLV(bytes, at: &tbsIdx, limit: tbsEnd), validity.tag == 0x30,
              let subject = readTLV(bytes, at: &tbsIdx, limit: tbsEnd), subject.tag == 0x30 else {
            return nil
        }
        _ = (sig, issuer)

        // validity ::= SEQUENCE { notBefore Time, notAfter Time }
        var notAfter: Date?
        var valIdx = validity.valueRange.lowerBound
        let valEnd = validity.valueRange.upperBound
        if readTLV(bytes, at: &valIdx, limit: valEnd) != nil,
           let notAfterTLV = readTLV(bytes, at: &valIdx, limit: valEnd) {
            notAfter = decodeDERTime(bytes, tag: notAfterTLV.tag, range: notAfterTLV.valueRange)
        }

        // subject ::= SEQUENCE OF SET (RDN) OF SEQUENCE (AttributeTypeAndValue { OID, value })
        var ouValue: String?
        var cnValue: String?
        var subIdx = subject.valueRange.lowerBound
        let subEnd = subject.valueRange.upperBound
        while subIdx < subEnd {
            guard let rdn = readTLV(bytes, at: &subIdx, limit: subEnd), rdn.tag == 0x31 else { return nil }
            var rdnIdx = rdn.valueRange.lowerBound
            let rdnEnd = rdn.valueRange.upperBound
            while rdnIdx < rdnEnd {
                guard let atv = readTLV(bytes, at: &rdnIdx, limit: rdnEnd), atv.tag == 0x30 else { return nil }
                var atvIdx = atv.valueRange.lowerBound
                let atvEnd = atv.valueRange.upperBound
                guard let oid = readTLV(bytes, at: &atvIdx, limit: atvEnd), oid.tag == 0x06,
                      let val = readTLV(bytes, at: &atvIdx, limit: atvEnd) else {
                    continue
                }
                if ouValue == nil,
                   bytes[oid.valueRange].elementsEqual(ouOID),
                   let decoded = decodeDERString(bytes, tag: val.tag, range: val.valueRange) {
                    let trimmed = decoded.trimmingCharacters(in: .whitespacesAndNewlines)
                    if !trimmed.isEmpty { ouValue = trimmed }
                } else if cnValue == nil,
                          bytes[oid.valueRange].elementsEqual(cnOID),
                          let decoded = decodeDERString(bytes, tag: val.tag, range: val.valueRange) {
                    let trimmed = decoded.trimmingCharacters(in: .whitespacesAndNewlines)
                    if !trimmed.isEmpty { cnValue = trimmed }
                }
            }
        }
        return CertDetails(teamID: ouValue, commonName: cnValue, notAfter: notAfter)
    }

    /// Pure DER parser: extracts the first Organizational Unit (OU, OID `2.5.4.11`) from the
    /// `subject` `Name` of an X.509 certificate (ignoring `issuer`).
    static func organizationalUnit(fromCertificateDER der: Data) -> String? {
        certificateDetails(fromCertificateDER: der)?.teamID
    }

    /// Returns a non-blocking warning when both `certTeamID` and `appTeamID` are known and differ.
    static func mismatchWarning(certTeamID: String?, appTeamID: String?) -> String? {
        guard let cert = certTeamID?.trimmingCharacters(in: .whitespacesAndNewlines), !cert.isEmpty,
              let app = appTeamID?.trimmingCharacters(in: .whitespacesAndNewlines), !app.isEmpty else {
            return nil
        }
        guard cert.caseInsensitiveCompare(app) != .orderedSame else {
            return nil
        }
        return String(
            localized: "Attention : ce certificat (équipe \(cert)) n'est pas celui de l'app (équipe \(app)). Les jeux Oodle et le lancement des jeux échoueront. Importe le .p12 qui a servi à installer l'app."
        )
    }

    /// Extracts the Team ID from a `.p12` blob and compares it with `appTeamID` (defaults to
    /// `SigningInspector.current.teamIdentifier`). Returns `nil` when either side is unknown or they match.
    static func mismatchWarning(
        forPKCS12 data: Data,
        passphrase: String,
        appTeamID: String? = SigningInspector.current.teamIdentifier
    ) -> String? {
        mismatchWarning(
            certTeamID: teamID(fromPKCS12: data, passphrase: passphrase),
            appTeamID: appTeamID
        )
    }

    /// Said after an import whose team is right (`mismatchWarning` has nothing to say) when the certificate still is not the one iOS accepts here.
    static func profileWarning(inProfile: Int32) -> String? {
        inProfile == 0
            ? String(localized: "Attention : ce certificat est de la bonne équipe, mais ce n'est pas celui avec lequel l'app est installée. iOS refusera de lancer tes jeux. Importe le .p12 qui a servi à installer l'app.")
            : nil
    }

    /// Whether a build asks first: games signed with this certificate cannot start in this app (an export is signed again by its installer). `relaxedEnv`: `gameapp_relaxed_signing_env()`.
    static func asksBeforeBuild(health: CertHealth, relaxedEnv: String) -> Bool {
        guard relaxedEnv.isEmpty else { return false }
        switch health {
        case .wrongTeam, .notInProfile: return true
        default: return false
        }
    }

    // MARK: - Minimal DER TLV Reader

    private struct TLV {
        let tag: UInt8
        let valueRange: Range<Int>
    }

    private static func readTLV(_ bytes: [UInt8], at index: inout Int, limit: Int? = nil) -> TLV? {
        let end = limit ?? bytes.count
        guard index < end else { return nil }
        let tag = bytes[index]
        index += 1
        // High-tag-number form (unused by X.509 fields we inspect, but skip cleanly if encountered).
        if (tag & 0x1F) == 0x1F {
            while index < end {
                let b = bytes[index]
                index += 1
                if (b & 0x80) == 0 { break }
            }
        }
        guard index < end else { return nil }
        let lenByte = bytes[index]
        index += 1
        let length: Int
        if lenByte < 0x80 {
            length = Int(lenByte)
        } else if lenByte == 0x80 {
            // Indefinite length is forbidden in DER.
            return nil
        } else {
            let numOctets = Int(lenByte & 0x7F)
            guard numOctets >= 1, numOctets <= 4, index + numOctets <= end else { return nil }
            var acc = 0
            for _ in 0..<numOctets {
                acc = (acc << 8) | Int(bytes[index])
                index += 1
            }
            length = acc
        }
        guard length >= 0, index <= end - length else { return nil }
        let range = index..<(index + length)
        index += length
        return TLV(tag: tag, valueRange: range)
    }

    private static func decodeDERString(_ bytes: [UInt8], tag: UInt8, range: Range<Int>) -> String? {
        let slice = Data(bytes[range])
        switch tag {
        case 0x0C, 0x13, 0x16, 0x14: // UTF8String, PrintableString, IA5String, TeletexString
            return String(data: slice, encoding: .utf8) ?? String(data: slice, encoding: .isoLatin1)
        case 0x1E: // BMPString (UCS-2 / UTF-16BE)
            return String(data: slice, encoding: .utf16BigEndian)
        default:
            return nil
        }
    }

    /// Parses DER UTCTime (`0x17`, `YYMMDDHHMMSSZ`) or GeneralizedTime (`0x18`, `YYYYMMDDHHMMSSZ`).
    private static func decodeDERTime(_ bytes: [UInt8], tag: UInt8, range: Range<Int>) -> Date? {
        guard tag == 0x17 || tag == 0x18,
              let s = String(data: Data(bytes[range]), encoding: .ascii),
              s.hasSuffix("Z") else {
            return nil
        }
        let body = String(s.dropLast())
        let fmt = DateFormatter()
        fmt.locale = Locale(identifier: "en_US_POSIX")
        fmt.timeZone = TimeZone(secondsFromGMT: 0)
        if tag == 0x17, body.count == 12 {
            // RFC 5280: YY >= 50 -> 19YY, YY < 50 -> 20YY
            guard let yy = Int(body.prefix(2)) else { return nil }
            let fullYear = yy >= 50 ? 1900 + yy : 2000 + yy
            fmt.dateFormat = "yyyyMMddHHmmss"
            return fmt.date(from: String(format: "%04d%@", fullYear, String(body.dropFirst(2))))
        } else if tag == 0x18, body.count == 14 {
            fmt.dateFormat = "yyyyMMddHHmmss"
            return fmt.date(from: body)
        }
        return nil
    }
}
