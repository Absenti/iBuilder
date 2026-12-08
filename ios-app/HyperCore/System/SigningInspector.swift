import Foundation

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
                return String(localized: "\(hours) h restantes")
            }
            let wholeDays = Int(days.rounded(.down))
            return wholeDays == 1
                ? String(localized: "1 jour restant")
                : String(localized: "\(wholeDays) jours restants")
        }

        var increasedMemorySummary: String {
            switch hasIncreasedMemoryLimit {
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
        if let blob, let plist = try? PropertyListSerialization.propertyList(from: blob, options: [], format: nil),
           let dict = plist as? [String: Any] {
            entitled = dict["application-identifier"] as? String
            team = dict["com.apple.developer.team-identifier"] as? String
            increasedMemory = (dict["com.apple.developer.kernel.increased-memory-limit"] as? Bool) ?? false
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
            provisioningExpiration: prov.expiration,
            provisioningTeamID: prov.teamID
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
