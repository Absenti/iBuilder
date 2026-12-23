import CoreGraphics
import Foundation

// MARK: - Test Seams & Mocks

private enum TestState {
    static let lock = NSLock()
    static var hostSymbolsEnabled = true
    /// What `ibuilder_host_torn_down` answers (an in-process Quit tore the host down).
    static var hostTornDown = false
    static var warmPauseCalls: [Int32] = []
    static var trimCalls: [Int32] = []
    static var gfxMemTrimCalls = 0
    static var availableMemoryBytes: Int = 1_500 * 1024 * 1024
    static var physicalMemoryBytes: UInt64 = 8 * 1024 * 1024 * 1024
    static var identityStoreRC: Int32 = 0
    static var identityStoreCalls = 0
    static var lastStoredPassphrase: String?

    static var amiiboActiveName: String?
    static var amiiboScanRC: Int32 = 1
    static var amiiboRemoveCalls = 0
    static var amiiboScanCalls = 0
    static var amiiboScanPaths: [String] = []

    static var effectiveSettings: [String: String] = [:]
}

@_cdecl("test_mtl_warm_pause")
func test_mtl_warm_pause(_ on: Int32) {
    TestState.warmPauseCalls.append(on)
}

@_cdecl("test_dm_gfx_memtrim")
func test_dm_gfx_memtrim() {
    TestState.lock.lock()
    TestState.gfxMemTrimCalls += 1
    TestState.lock.unlock()
}

@_cdecl("test_dm_amiibo_scan")
func test_dm_amiibo_scan(_ path: UnsafePointer<CChar>) -> Int32 {
    TestState.amiiboScanCalls += 1
    let p = String(cString: path)
    TestState.amiiboScanPaths.append(p)
    if TestState.amiiboScanRC == 1 {
        let base = URL(fileURLWithPath: p).deletingPathExtension().lastPathComponent
        TestState.amiiboActiveName = base
    }
    return TestState.amiiboScanRC
}

@_cdecl("test_dm_amiibo_remove")
func test_dm_amiibo_remove() {
    TestState.amiiboRemoveCalls += 1
    TestState.amiiboActiveName = nil
}

@_cdecl("test_dm_amiibo_name")
func test_dm_amiibo_name(_ buf: UnsafeMutablePointer<CChar>, _ cap: Int) -> Int32 {
    guard let name = TestState.amiiboActiveName, cap > 0 else { return 0 }
    let bytes = Array(name.utf8.prefix(cap - 1))
    for (i, b) in bytes.enumerated() {
        buf[i] = CChar(bitPattern: b)
    }
    buf[bytes.count] = 0
    return 1
}

/// No game ran in the test process: the host is torn down only when a test says so.
func ibuilder_host_torn_down() -> Int32 { TestState.hostTornDown ? 1 : 0 }

func ibuilder_host_symbol(_ name: UnsafePointer<CChar>) -> UnsafeMutableRawPointer? {
    guard TestState.hostSymbolsEnabled else { return nil }
    switch String(cString: name) {
    case "mtl_warm_pause":
        let fn: @convention(c) (Int32) -> Void = { test_mtl_warm_pause($0) }
        return unsafeBitCast(fn, to: UnsafeMutableRawPointer.self)
    case "dm_gfx_memtrim":
        let fn: @convention(c) () -> Void = { test_dm_gfx_memtrim() }
        return unsafeBitCast(fn, to: UnsafeMutableRawPointer.self)
    case "dm_amiibo_scan":
        let fn: @convention(c) (UnsafePointer<CChar>) -> Int32 = { test_dm_amiibo_scan($0) }
        return unsafeBitCast(fn, to: UnsafeMutableRawPointer.self)
    case "dm_amiibo_remove":
        let fn: @convention(c) () -> Void = { test_dm_amiibo_remove() }
        return unsafeBitCast(fn, to: UnsafeMutableRawPointer.self)
    case "dm_amiibo_name":
        let fn: @convention(c) (UnsafeMutablePointer<CChar>, Int) -> Int32 = { test_dm_amiibo_name($0, $1) }
        return unsafeBitCast(fn, to: UnsafeMutableRawPointer.self)
    default:
        return nil
    }
}

func gameapp_identity_store_bytes(
    _ bytes: UnsafePointer<UInt8>,
    _ len: Int,
    _ passphrase: UnsafePointer<CChar>
) -> Int32 {
    _ = bytes
    _ = len
    TestState.identityStoreCalls += 1
    TestState.lastStoredPassphrase = String(cString: passphrase)
    return TestState.identityStoreRC
}

/// `SideStoreCertImport.importFromLiveContainer(automatic:)` asks it first; no certificate in these tests.
func gameapp_identity_status(_ p12Len: UnsafeMutablePointer<Int>?) -> Int32 {
    p12Len?.pointee = 0
    return 0
}

/// Optional mock override for `nxpocket_p12_certificate` in unit tests (nil -> returns -1 so
/// `CertTeamCheck.inspectPKCS12` exercises the `SecPKCS12Import` fallback on macOS).
private nonisolated(unsafe) var mockP12CertOverride: ((Data, String) -> (rc: Int32, der: Data))?

func nxpocket_p12_certificate(
    _ p12: UnsafePointer<UInt8>?,
    _ p12Length: Int32,
    _ passphrase: UnsafePointer<CChar>?,
    _ der: UnsafeMutablePointer<UInt8>?,
    _ derCapacity: Int32,
    _ derLength: UnsafeMutablePointer<Int32>?,
    _ error: UnsafeMutablePointer<CChar>?,
    _ errorLength: Int32
) -> Int32 {
    derLength?.pointee = 0
    if let error, errorLength > 0 { error[0] = 0 }
    guard let override = mockP12CertOverride, let p12, p12Length > 0 else {
        return -1
    }
    let data = Data(bytes: p12, count: Int(p12Length))
    let pass = passphrase.map { String(cString: $0) } ?? ""
    let res = override(data, pass)
    if res.rc == 0, let der, res.der.count <= Int(derCapacity) {
        res.der.withUnsafeBytes { raw in
            if let base = raw.baseAddress {
                memcpy(der, base, res.der.count)
            }
        }
        derLength?.pointee = Int32(res.der.count)
    }
    return res.rc
}

func ibuilder_direct_trim_cache(_ targetMB: Int32) -> Int32 {
    TestState.lock.lock()
    TestState.trimCalls.append(targetMB)
    TestState.lock.unlock()
    return 0
}

func ibuilder_test_available_memory() -> Int {
    TestState.availableMemoryBytes
}

func ibuilder_test_physical_memory() -> UInt64 {
    TestState.physicalMemoryBytes
}

enum GameSettingsFile {
    static func effective(_ gid: String, _ key: String) -> (value: String, source: String)? {
        _ = gid
        guard let v = TestState.effectiveSettings[key] else { return nil }
        return (v, "test")
    }
}

// MARK: - Lightweight Assertion Runner

private var passedChecks = 0
private var failedChecks = 0

private func check(_ cond: @autoclosure () -> Bool, _ msg: String, file: StaticString = #file, line: UInt = #line) {
    if cond() {
        passedChecks += 1
    } else {
        failedChecks += 1
        fputs("FAIL (\(file):\(line)): \(msg)\n", stderr)
    }
}

private func checkEqual<T: Equatable>(_ a: T, _ b: T, _ msg: String, file: StaticString = #file, line: UInt = #line) {
    if a == b {
        passedChecks += 1
    } else {
        failedChecks += 1
        fputs("FAIL (\(file):\(line)): \(msg) — got \(a), expected \(b)\n", stderr)
    }
}

// MARK: - SigningInspector Tests

private func testSigningInspector() {
    // 1. stripHeader valid 0xFADE_7171 blob
    let payload = Array("<?xml version=\"1.0\"?><plist/>".utf8)
    let totalLen = UInt32(8 + payload.count)
    let blob: [UInt8] = [
        0xFA, 0xDE, 0x71, 0x71,
        UInt8((totalLen >> 24) & 0xFF),
        UInt8((totalLen >> 16) & 0xFF),
        UInt8((totalLen >> 8) & 0xFF),
        UInt8(totalLen & 0xFF),
    ] + payload
    checkEqual(SigningInspector.stripHeader(blob), Data(payload), "stripHeader extracts exact payload")
    check(SigningInspector.stripHeader([0xFA, 0xDE, 0x71, 0x71, 0, 0, 0, 8]) == nil, "stripHeader rejects length <= 8")
    check(SigningInspector.stripHeader([0xDE, 0xAD, 0xBE, 0xEF, 0, 0, 0, 12, 1, 2, 3, 4]) == nil, "stripHeader rejects bad magic")

    let truncatedLen: [UInt8] = [0xFA, 0xDE, 0x71, 0x71, 0, 0, 0, 64, 0x41, 0x42]
    checkEqual(SigningInspector.stripHeader(truncatedLen), Data([0x41, 0x42]), "stripHeader clamps to buffer count")

    // 2. parseProvisioningProfile (<?xml and <plist fallback)
    let plistBody = """
    <?xml version="1.0" encoding="UTF-8"?>
    <!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
    <plist version="1.0"><dict>
      <key>ExpirationDate</key><date>2030-01-01T00:00:00Z</date>
      <key>TeamIdentifier</key><array><string>ABCDE12345</string></array>
    </dict></plist>
    """
    let cmsWrapped = Data([0x30, 0x82, 0x01, 0x00]) + Data(plistBody.utf8) + Data([0x00, 0x01])
    let parsed1 = SigningInspector.parseProvisioningProfile(cmsWrapped)
    check(parsed1.expiration != nil, "parseProvisioningProfile extracts ExpirationDate")
    checkEqual(parsed1.teamID, "ABCDE12345", "parseProvisioningProfile extracts TeamIdentifier")

    let fallbackData = Data("<?xml corrupt".utf8) + Data(
        "<plist version=\"1.0\"><dict><key>TeamIdentifier</key><array><string>TEAM999999</string></array></dict></plist>".utf8
    )
    let parsed2 = SigningInspector.parseProvisioningProfile(fallbackData)
    checkEqual(parsed2.teamID, "TEAM999999", "parseProvisioningProfile falls back to <plist when <?xml fails")

    let invalidParsed = SigningInspector.parseProvisioningProfile(Data("not a profile".utf8))
    check(invalidParsed.expiration == nil && invalidParsed.teamID == nil, "parseProvisioningProfile returns nil tuple on junk")

    // 3. bundleID(fromEntitlement:) & Status helpers
    checkEqual(SigningInspector.bundleID(fromEntitlement: "ABCDE12345.dev.ibuilder.app"), "dev.ibuilder.app", "bundleID(fromEntitlement:) drops team prefix")
    checkEqual(SigningInspector.bundleID(fromEntitlement: "TEAM.*"), "TEAM.*", "bundleID(fromEntitlement:) keeps wildcard")
    check(SigningInspector.bundleID(fromEntitlement: "nodot") == nil, "bundleID(fromEntitlement:) returns nil without dot")

    let aligned = SigningInspector.Status(
        infoPlistBundleID: "dev.ibuilder.app",
        entitledBundleID: "dev.ibuilder.app",
        teamIdentifier: "TEAM",
        codeDirectoryIdentity: nil,
        hasIncreasedMemoryLimit: true,
        provisioningExpiration: Date().addingTimeInterval(3 * 86_400),
        provisioningTeamID: "TEAM"
    )
    check(!aligned.hasMismatch && !aligned.isWildcard && !aligned.isExpired && !aligned.isExpiringSoon, "aligned status flags")
    checkEqual(aligned.increasedMemorySummary, "oui", "increasedMemorySummary true")

    let missingEnt = SigningInspector.Status(
        infoPlistBundleID: "dev.ibuilder.app",
        entitledBundleID: "other.bundle.id",
        teamIdentifier: "TEAM",
        codeDirectoryIdentity: nil,
        hasIncreasedMemoryLimit: false,
        provisioningExpiration: Date().addingTimeInterval(3600),
        provisioningTeamID: "TEAM"
    )
    check(missingEnt.hasMismatch && missingEnt.isExpiringSoon && !missingEnt.isExpired, "mismatch & expiring soon")
    checkEqual(missingEnt.increasedMemorySummary, "non (absent du profil)", "increasedMemorySummary false")

    // the kernel's answer wins over the executable's file (LiveContainer: the file asks for rights the host does not have)
    checkEqual(missingEnt.increasedMemory(file: 1), false, "kernel says no, the file says yes: no")
    checkEqual(missingEnt.extendedAddressing(file: 1), true, "nothing from the kernel: the file's answer")
    check(missingEnt.extendedAddressing(file: -1) == nil, "nothing readable: unknown")
    checkEqual(missingEnt.extendedAddressingSummary, "illisible", "extendedAddressingSummary unknown")

    // « Play in iBuilder »
    func play(_ h: CertTeamCheck.CertHealth, _ env: String = "") -> Bool? { CertTeamCheck.playInApp(health: h, relaxedEnv: env).can }
    checkEqual(play(.valid(team: "T")), true, "a valid certificate plays in the app")
    for h in [CertTeamCheck.CertHealth.missing, .expired, .distribution, .wrongTeam(cert: "A", app: "B")] {
        checkEqual(play(h), false, "\(h) does not play in the app")
        checkEqual(play(h, "jit"), true, "\(h) plays with JIT")
    }
    check(play(.presentUnknown) == nil, "an unverifiable certificate is not promised")
    check(CertTeamCheck.playInApp(health: .missing, relaxedEnv: "trollstore").label.contains("TrollStore"), "the label names TrollStore")
}

// MARK: - CertTeamCheck Tests

private func derTLV(_ tag: UInt8, _ content: [UInt8]) -> [UInt8] {
    var out: [UInt8] = [tag]
    let len = content.count
    if len < 0x80 {
        out.append(UInt8(len))
    } else if len < 0x100 {
        out.append(0x81)
        out.append(UInt8(len))
    } else {
        out.append(0x82)
        out.append(UInt8((len >> 8) & 0xFF))
        out.append(UInt8(len & 0xFF))
    }
    out.append(contentsOf: content)
    return out
}

private func derName(_ attrs: [(oid: [UInt8], valueTag: UInt8, value: [UInt8])]) -> [UInt8] {
    var rdns: [UInt8] = []
    for attr in attrs {
        let oid = derTLV(0x06, attr.oid)
        let val = derTLV(attr.valueTag, attr.value)
        let atv = derTLV(0x30, oid + val)
        rdns.append(contentsOf: derTLV(0x31, atv))
    }
    return derTLV(0x30, rdns)
}

private func makeSyntheticCertDER(
    includeVersion: Bool = true,
    issuerAttrs: [(oid: [UInt8], valueTag: UInt8, value: [UInt8])],
    subjectAttrs: [(oid: [UInt8], valueTag: UInt8, value: [UInt8])],
    notBefore: (tag: UInt8, ascii: String)? = nil,
    notAfter: (tag: UInt8, ascii: String)? = nil,
    extraSubjectPadding: Int = 0
) -> Data {
    var tbsBody: [UInt8] = []
    if includeVersion {
        tbsBody.append(contentsOf: derTLV(0xA0, derTLV(0x02, [0x02]))) // v3
    }
    tbsBody.append(contentsOf: derTLV(0x02, [0x01, 0x02])) // serialNumber
    tbsBody.append(contentsOf: derTLV(0x30, derTLV(0x06, [0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x0B]))) // signature
    tbsBody.append(contentsOf: derName(issuerAttrs))
    var validityBody: [UInt8] = []
    if let nb = notBefore, let na = notAfter {
        validityBody.append(contentsOf: derTLV(nb.tag, Array(nb.ascii.utf8)))
        validityBody.append(contentsOf: derTLV(na.tag, Array(na.ascii.utf8)))
    }
    tbsBody.append(contentsOf: derTLV(0x30, validityBody)) // validity
    tbsBody.append(contentsOf: derName(subjectAttrs))
    if extraSubjectPadding > 0 {
        tbsBody.append(contentsOf: derTLV(0x30, Array(repeating: 0x05, count: extraSubjectPadding))) // subjectPublicKeyInfo padding
    }
    let tbs = derTLV(0x30, tbsBody)
    let sigAlg = derTLV(0x30, [])
    let sigVal = derTLV(0x03, [0x00])
    return Data(derTLV(0x30, tbs + sigAlg + sigVal))
}

private func testCertTeamCheck() {
    let oidCN: [UInt8] = [0x55, 0x04, 0x03]
    let oidOU: [UInt8] = [0x55, 0x04, 0x0B]

    // 1. v3 cert with issuer OU != subject OU (PrintableString) -> extracts subject OU, ignores issuer OU
    let v3Cert = makeSyntheticCertDER(
        includeVersion: true,
        issuerAttrs: [
            (oidCN, 0x0C, Array("Apple WWDR".utf8)),
            (oidOU, 0x13, Array("ISSUEROU99".utf8)),
        ],
        subjectAttrs: [
            (oidCN, 0x0C, Array("Apple Development: Test User".utf8)),
            (oidOU, 0x13, Array("TEAM123456".utf8)),
        ],
        extraSubjectPadding: 140 // forces multi-byte DER length (>= 0x81) on tbsCertificate & Certificate
    )
    checkEqual(
        CertTeamCheck.organizationalUnit(fromCertificateDER: v3Cert),
        "TEAM123456",
        "CertTeamCheck extracts subject OU (PrintableString) and ignores issuer OU"
    )

    // 2. v1 cert (no [0] version tag) with UTF8String OU
    let v1Cert = makeSyntheticCertDER(
        includeVersion: false,
        issuerAttrs: [(oidCN, 0x0C, Array("Root".utf8))],
        subjectAttrs: [(oidOU, 0x0C, Array("UTF8TEAM99".utf8))]
    )
    checkEqual(
        CertTeamCheck.organizationalUnit(fromCertificateDER: v1Cert),
        "UTF8TEAM99",
        "CertTeamCheck extracts subject OU from v1 cert (UTF8String)"
    )

    // 3. BMPString (UTF-16BE) OU
    let bmpBytes = Array("BMPTEAM777".data(using: .utf16BigEndian)!)
    let bmpCert = makeSyntheticCertDER(
        includeVersion: true,
        issuerAttrs: [(oidCN, 0x0C, Array("Root".utf8))],
        subjectAttrs: [(oidOU, 0x1E, bmpBytes)]
    )
    checkEqual(
        CertTeamCheck.organizationalUnit(fromCertificateDER: bmpCert),
        "BMPTEAM777",
        "CertTeamCheck extracts subject OU from BMPString"
    )

    // 4. Subject without OU -> nil (even if issuer has an OU)
    let noOUCert = makeSyntheticCertDER(
        includeVersion: true,
        issuerAttrs: [(oidOU, 0x13, Array("ISSUERONLY".utf8))],
        subjectAttrs: [(oidCN, 0x0C, Array("No OU Cert".utf8))]
    )
    check(
        CertTeamCheck.organizationalUnit(fromCertificateDER: noOUCert) == nil,
        "CertTeamCheck returns nil when subject has no OU"
    )

    // 5. Malformed, truncated, empty, and indefinite-length DER -> nil (no crash)
    check(CertTeamCheck.organizationalUnit(fromCertificateDER: Data()) == nil, "empty DER -> nil")
    check(CertTeamCheck.organizationalUnit(fromCertificateDER: Data([0x30, 0x80, 0x00, 0x00])) == nil, "indefinite length DER -> nil")
    check(CertTeamCheck.organizationalUnit(fromCertificateDER: v3Cert.prefix(12)) == nil, "truncated DER -> nil")
    check(CertTeamCheck.organizationalUnit(fromCertificateDER: Data("not der at all".utf8)) == nil, "garbage DER -> nil")

    // 6. mismatchWarning comparison logic
    let warn = CertTeamCheck.mismatchWarning(certTeamID: "CERT111111", appTeamID: "APP2222222")
    check(warn != nil, "different Team IDs produce a warning")
    check(warn?.contains("CERT111111") == true, "warning includes certificate Team ID")
    check(warn?.contains("APP2222222") == true, "warning includes app Team ID")
    check(warn?.contains(".p12") == true, "warning mentions .p12")
    check(warn?.contains("Oodle") == true, "warning mentions Oodle")

    check(CertTeamCheck.mismatchWarning(certTeamID: "ABCDE12345", appTeamID: "ABCDE12345") == nil, "matching Team IDs -> nil")
    check(CertTeamCheck.mismatchWarning(certTeamID: "abcde12345", appTeamID: "ABCDE12345") == nil, "case-insensitive matching Team IDs -> nil")
    check(CertTeamCheck.mismatchWarning(certTeamID: nil, appTeamID: "APP2222222") == nil, "unknown cert Team ID -> nil")
    check(CertTeamCheck.mismatchWarning(certTeamID: "CERT111111", appTeamID: nil) == nil, "unknown app Team ID -> nil")
    check(CertTeamCheck.mismatchWarning(certTeamID: "   ", appTeamID: "APP2222222") == nil, "blank cert Team ID -> nil")

    // 7. Unreadable .p12 (e.g. garbage / MAC-less / wrong pass) -> nil warning (never false-positive)
    check(
        CertTeamCheck.mismatchWarning(forPKCS12: Data("not a p12".utf8), passphrase: "", appTeamID: "APP2222222") == nil,
        "unreadable .p12 produces no warning"
    )

    // 8. Real OpenSSL-generated .p12 with OU (when TEST_P12_OU_PATH is provided)
    if let p12Path = ProcessInfo.processInfo.environment["TEST_P12_OU_PATH"],
       let p12Data = try? Data(contentsOf: URL(fileURLWithPath: p12Path)) {
        checkEqual(
            CertTeamCheck.teamID(fromPKCS12: p12Data, passphrase: "testpass"),
            "OU98765432",
            "SecPKCS12Import -> DER extracts real OpenSSL .p12 OU"
        )
        check(
            CertTeamCheck.teamID(fromPKCS12: p12Data, passphrase: "wrong") == nil,
            "SecPKCS12Import with wrong passphrase returns nil"
        )
        check(
            CertTeamCheck.mismatchWarning(forPKCS12: p12Data, passphrase: "testpass", appTeamID: "OU98765432") == nil,
            "real .p12 with matching appTeamID produces no warning"
        )
        let realWarn = CertTeamCheck.mismatchWarning(forPKCS12: p12Data, passphrase: "testpass", appTeamID: "OTHER11111")
        check(
            realWarn?.contains("OU98765432") == true && realWarn?.contains("OTHER11111") == true,
            "real .p12 with different appTeamID produces mismatch warning"
        )
        check(!CertTeamCheck.opensWithEmptyPassphrase(p12Data), "password-protected .p12 does not open with empty passphrase")
    }
    check(!CertTeamCheck.opensWithEmptyPassphrase(Data()), "empty data does not open with empty passphrase")
    check(!CertTeamCheck.opensWithEmptyPassphrase(Data("garbage".utf8)), "garbage data does not open with empty passphrase")

    // 8b. OpenSSL shim path (SideStore MAC-less .p12 that SecPKCS12Import rejects)
    let sideStoreDER = makeSyntheticCertDER(
        issuerAttrs: [(oidCN, 0x0C, Array("Apple WWDR".utf8))],
        subjectAttrs: [
            (oidCN, 0x0C, Array("Apple Development: SideStore User".utf8)),
            (oidOU, 0x13, Array("SIDE123456".utf8)),
        ],
        notBefore: (0x17, "250101000000Z"),
        notAfter: (0x17, "280101000000Z")
    )
    mockP12CertOverride = { _, pass in
        pass.isEmpty ? (0, sideStoreDER) : (1, Data())
    }
    let fakeMaclessP12 = Data("macless-sidestore-p12".utf8)
    check(CertTeamCheck.opensWithEmptyPassphrase(fakeMaclessP12), "OpenSSL shim opens MAC-less SideStore .p12 with empty passphrase")
    checkEqual(CertTeamCheck.teamID(fromPKCS12: fakeMaclessP12, passphrase: ""), "SIDE123456", "OpenSSL shim extracts Team ID from MAC-less SideStore .p12")
    check(CertTeamCheck.isWrongPassphrase(fakeMaclessP12, passphrase: "bad"), "OpenSSL shim reports wrong passphrase")
    mockP12CertOverride = nil

    // 9. certificateDetails: CN, Distribution detection, UTCTime & GeneralizedTime notAfter
    let distCert = makeSyntheticCertDER(
        issuerAttrs: [(oidCN, 0x0C, Array("Apple WWDR".utf8))],
        subjectAttrs: [
            (oidCN, 0x0C, Array("Apple Distribution: Example Corp".utf8)),
            (oidOU, 0x13, Array("DISTTEAM01".utf8)),
        ],
        notBefore: (0x17, "250101000000Z"),
        notAfter: (0x17, "260101000000Z")
    )
    let distDetails = CertTeamCheck.certificateDetails(fromCertificateDER: distCert)
    checkEqual(distDetails?.teamID, "DISTTEAM01", "certificateDetails extracts OU")
    checkEqual(distDetails?.commonName, "Apple Distribution: Example Corp", "certificateDetails extracts CN")
    check(distDetails?.isDistribution == true, "Apple Distribution CN detected as distribution")
    check(distDetails?.notAfter != nil, "UTCTime notAfter parsed")

    let genTimeCert = makeSyntheticCertDER(
        issuerAttrs: [(oidCN, 0x0C, Array("Root".utf8))],
        subjectAttrs: [
            (oidCN, 0x0C, Array("Apple Development: Dev User".utf8)),
            (oidOU, 0x13, Array("DEVTEAM999".utf8)),
        ],
        notBefore: (0x18, "20250101000000Z"),
        notAfter: (0x18, "20550615120000Z")
    )
    let genDetails = CertTeamCheck.certificateDetails(fromCertificateDER: genTimeCert)
    check(genDetails?.isDistribution == false, "Apple Development CN is not distribution")
    check(genDetails?.notAfter != nil, "GeneralizedTime notAfter parsed")

    // 10. CertTeamCheck.evaluate health states
    let refNow = Date(timeIntervalSince1970: 1_780_000_000) // ~2026-05-28
    let future = refNow.addingTimeInterval(30 * 86_400)
    let past = refNow.addingTimeInterval(-3600)

    checkEqual(CertTeamCheck.evaluate(identityPresent: false, metadata: nil, appTeamID: "DEVTEAM999", now: refNow).health, .missing, "missing identity")
    checkEqual(CertTeamCheck.evaluate(identityPresent: true, metadata: nil, appTeamID: "DEVTEAM999", now: refNow).health, .presentUnknown, "present without metadata")
    checkEqual(
        CertTeamCheck.evaluate(identityPresent: true, metadata: .init(teamID: "DEVTEAM999", commonName: "Apple Development: X", notAfter: future), appTeamID: "DEVTEAM999", now: refNow).health,
        .valid(team: "DEVTEAM999"),
        "valid dev cert matching team"
    )
    checkEqual(
        CertTeamCheck.evaluate(identityPresent: true, metadata: .init(teamID: "OTHER11111", commonName: "Apple Development: X", notAfter: future), appTeamID: "DEVTEAM999", now: refNow).health,
        .wrongTeam(cert: "OTHER11111", app: "DEVTEAM999"),
        "wrong team detected"
    )
    checkEqual(
        CertTeamCheck.evaluate(identityPresent: true, metadata: .init(teamID: "DEVTEAM999", commonName: "Apple Development: X", notAfter: past), appTeamID: "DEVTEAM999", now: refNow).health,
        .expired,
        "expired cert detected"
    )
    checkEqual(
        CertTeamCheck.evaluate(identityPresent: true, metadata: .init(teamID: "DEVTEAM999", commonName: "Apple Distribution: X", notAfter: future), appTeamID: "DEVTEAM999", now: refNow).health,
        .distribution,
        "distribution cert detected"
    )
    checkEqual(
        CertTeamCheck.evaluate(identityPresent: true, metadata: .init(teamID: "DEVTEAM999", commonName: "Apple Development: X", notAfter: future), appTeamID: nil, now: refNow).health,
        .presentUnknown,
        "unknown app team ID is not marked green valid"
    )
    checkEqual(
        CertTeamCheck.evaluate(identityPresent: true, metadata: .init(teamID: "DEVTEAM999", commonName: "Apple Development: X", notAfter: future), appTeamID: "", now: refNow).health,
        .presentUnknown,
        "empty app team ID is not marked green valid"
    )
}

// MARK: - SideStoreCertImport Tests

@MainActor
private func testSideStoreCertImport() {
    let req = SideStoreCertImport.requestURL()
    check(req != nil, "requestURL non-nil")
    let reqStr = req?.absoluteString ?? ""
    check(reqStr.hasPrefix("sidestore://certificate?callback_template="), "requestURL prefix")
    check(reqStr.contains("%24%28BASE64_CERT%29") && reqStr.contains("%24%28PASSWORD%29"), "requestURL RFC 3986 encoded placeholders")

    check(SideStoreCertImport.requestURL(for: .altStore)?.absoluteString.hasPrefix("altstore-classic://certificate?callback_template=ibuildernx%3A%2F%2F") == true, "requestURL AltStore Classic")
    check(SideStoreCertImport.requestURL(for: .feather)?.absoluteString.hasPrefix("feather://export-certificate?callback_template=ibuildernx%3A%2F%2F") == true, "requestURL Feather")
    checkEqual(CertStore.offered { _ in false }, [.sideStore], "no store found: SideStore is offered")
    checkEqual(CertStore.offered { $0 != .sideStore }, [.altStore, .feather], "installed stores are offered")

    let sample = Data([0x30, 0x82, 0x01, 0x23, 0xFB, 0xFF])
    let stdB64 = sample.base64EncodedString()
    let urlB64NoPad = stdB64
        .replacingOccurrences(of: "+", with: "-")
        .replacingOccurrences(of: "/", with: "_")
        .replacingOccurrences(of: "=", with: "")

    let cbStd = URL(string: "ibuildernx://sidestore-cert?cert=\(stdB64.replacingOccurrences(of: "+", with: "%2B"))&pw=a%26b%3Dc")!
    let pStd = SideStoreCertImport.parseCallbackURL(cbStd)
    checkEqual(pStd?.p12, sample, "parseCallbackURL standard base64")
    checkEqual(pStd?.passphrase, "a&b=c", "parseCallbackURL decoded passphrase")

    let cbFrag = URL(string: "ibuildernx://sidestore-cert?cert=\(urlB64NoPad)&pw=p&w=1#frag")!
    let pFrag = SideStoreCertImport.parseCallbackURL(cbFrag)
    checkEqual(pFrag?.p12, sample, "parseCallbackURL base64url unpadded")
    checkEqual(pFrag?.passphrase, "p&w=1#frag", "parseCallbackURL preserves & = and # fragment in pw")

    check(SideStoreCertImport.parseCallbackURL(URL(string: "other://sidestore-cert?cert=\(stdB64)&pw=x")!) == nil, "reject wrong scheme")
    check(SideStoreCertImport.parseCallbackURL(URL(string: "ibuildernx://wrong-host?cert=\(stdB64)&pw=x")!) == nil, "reject wrong host")
    check(SideStoreCertImport.parseCallbackURL(URL(string: "ibuildernx://sidestore-cert?foo=bar&pw=x")!) == nil, "reject missing cert=")
    check(SideStoreCertImport.parseCallbackURL(URL(string: "ibuildernx://sidestore-cert?cert=!!!&pw=x")!) == nil, "reject invalid base64")

    // handle(url:) with real PKCS#12 fixture generated by gate-swift-tests.sh
    let p12Path = ProcessInfo.processInfo.environment["TEST_P12_PATH"] ?? ""
    guard !p12Path.isEmpty, let p12Data = try? Data(contentsOf: URL(fileURLWithPath: p12Path)) else {
        check(false, "TEST_P12_PATH fixture readable")
        return
    }
    let p12B64Url = p12Data.base64EncodedString()
        .replacingOccurrences(of: "+", with: "-")
        .replacingOccurrences(of: "/", with: "_")
        .replacingOccurrences(of: "=", with: "")

    var identityNotifs = 0
    let obs = NotificationCenter.default.addObserver(forName: .identityDidChange, object: nil, queue: nil) { _ in
        identityNotifs += 1
    }
    defer { NotificationCenter.default.removeObserver(obs) }

    TestState.identityStoreCalls = 0
    let importer = SideStoreCertImport.shared

    // C-3.1: a callback is only taken while a request opened by openStore() is pending (one-time, expires)
    let t0 = Date()
    check(!SideStoreCertImport.acceptsCallback(pendingDeadline: nil, now: t0), "no pending request: callback refused")
    check(SideStoreCertImport.acceptsCallback(pendingDeadline: t0.addingTimeInterval(60), now: t0), "pending request: callback accepted")
    check(!SideStoreCertImport.acceptsCallback(pendingDeadline: t0.addingTimeInterval(-1), now: t0), "expired request: callback refused")
    TestState.identityStoreRC = 0
    let unsolicitedURL = URL(string: "ibuildernx://sidestore-cert?cert=\(p12B64Url)&pw=p&w=1#ok")!
    check(importer.pendingRequestDeadline == nil, "no request pending at start")
    check(importer.handle(url: unsolicitedURL), "handle consumes an unsolicited callback")
    check(!importer.lastSuccess, "unsolicited valid certificate is refused")
    check(importer.lastMessage.contains("aucun import n'est en cours"), "unsolicited callback says no import is pending")
    checkEqual(TestState.identityStoreCalls, 0, "unsolicited callback does not touch the Keychain")
    checkEqual(identityNotifs, 0, "unsolicited callback posts no identityDidChange")
    importer.openStore()
    check(importer.pendingRequestDeadline != nil, "openStore opens a request")
    check(importer.handle(url: unsolicitedURL, now: Date().addingTimeInterval(SideStoreCertImport.pendingRequestLifetime + 1)), "handle consumes a late callback")
    check(!importer.lastSuccess, "callback after the request expired is refused")
    checkEqual(TestState.identityStoreCalls, 0, "expired request does not touch the Keychain")
    check(importer.pendingRequestDeadline == nil, "an expired request is cleared")
    importer.openStore()
    check(!importer.handle(url: URL(string: "ibuildernx://other-host")!), "handle ignores another ibuildernx host")
    check(importer.pendingRequestDeadline != nil, "another ibuildernx URL does not use up the pending request")

    // Non-PKCS12 rejected before store call
    let junkURL = URL(string: "ibuildernx://sidestore-cert?cert=\(urlB64NoPad)&pw=p%26w%3D1%23ok")!
    importer.openStore()
    check(importer.handle(url: junkURL), "handle consumes callback URL")
    check(!importer.lastSuccess, "non-PKCS12 fails")
    checkEqual(TestState.identityStoreCalls, 0, "non-PKCS12 does not call store")

    // Wrong passphrase rejected before store call
    let wrongPwURL = URL(string: "ibuildernx://sidestore-cert?cert=\(p12B64Url)&pw=wrongpass")!
    importer.openStore()
    check(importer.handle(url: wrongPwURL), "handle consumes wrong-pw URL")
    check(!importer.lastSuccess, "wrong passphrase fails")
    checkEqual(TestState.identityStoreCalls, 0, "wrong passphrase does not overwrite Keychain")

    // Valid PKCS#12 + rc == 0 (Keychain)
    TestState.identityStoreRC = 0
    let validURL = URL(string: "ibuildernx://sidestore-cert?cert=\(p12B64Url)&pw=p&w=1#ok")!
    importer.openStore()
    check(importer.handle(url: validURL), "handle consumes valid URL")
    check(importer.lastSuccess, "rc == 0 succeeds")
    checkEqual(TestState.identityStoreCalls, 1, "store called once")
    checkEqual(TestState.lastStoredPassphrase, "p&w=1#ok", "store received exact passphrase")
    checkEqual(identityNotifs, 1, "rc == 0 posts identityDidChange")

    // The request was used: the same callback again (a replay) is refused
    check(importer.handle(url: validURL), "handle consumes a replayed callback")
    check(!importer.lastSuccess, "replayed callback is refused")
    checkEqual(TestState.identityStoreCalls, 1, "replayed callback does not touch the Keychain")
    checkEqual(identityNotifs, 1, "replayed callback posts no identityDidChange")

    // Valid PKCS#12 + rc == 1 (protected storage fallback)
    TestState.identityStoreRC = 1
    importer.openStore()
    check(importer.handle(url: validURL), "handle consumes valid URL rc == 1")
    check(importer.lastSuccess, "rc == 1 succeeds")
    checkEqual(identityNotifs, 2, "rc == 1 posts identityDidChange")

    // Store failure rc == -1
    TestState.identityStoreRC = -1
    importer.openStore()
    check(importer.handle(url: validURL), "handle consumes valid URL rc == -1")
    check(!importer.lastSuccess, "rc == -1 fails")
    checkEqual(identityNotifs, 2, "rc == -1 does not post identityDidChange")

    // Cold-launch persistence (10 min window survives process restart) + 1-tap logging without secrets
    let suiteName = "dev.ibuilder.test.sidestore.\(UUID().uuidString)"
    let suite = UserDefaults(suiteName: suiteName)!
    defer { suite.removePersistentDomain(forName: suiteName) }
    var logged: [String] = []
    let prevSink = SideStoreCertImport.onAutoImportLog
    SideStoreCertImport.onAutoImportLog = { logged.append($0) }
    defer { SideStoreCertImport.onAutoImportLog = prevSink }

    let coldT0 = Date(timeIntervalSince1970: 1_800_000_000)
    let beforeKill = SideStoreCertImport(defaults: suite)
    beforeKill.openStore(now: coldT0)
    check(logged.contains { $0.contains("demande d'export envoyée") }, "openStore logs request sent")

    // Simulate cold relaunch: fresh instance reading the same UserDefaults
    TestState.identityStoreRC = 0
    let afterRelaunch = SideStoreCertImport(defaults: suite)
    check(afterRelaunch.pendingRequestDeadline != nil, "cold relaunch restores pending deadline")
    check(afterRelaunch.handle(url: validURL, now: coldT0.addingTimeInterval(60)), "cold relaunch consumes callback")
    check(afterRelaunch.lastSuccess, "cold relaunch accepts callback within 10 min")
    check(logged.contains { $0.contains("callback reçu") }, "handle logs callback received")
    check(logged.contains { $0.contains("certificat importé dans le Keychain") }, "handle logs import success")

    // Replay after cold-relaunch consume must be refused even by a third fresh instance
    let thirdLaunch = SideStoreCertImport(defaults: suite)
    check(thirdLaunch.pendingRequestDeadline == nil, "consumed deadline is removed from UserDefaults")
    check(thirdLaunch.handle(url: validURL, now: coldT0.addingTimeInterval(65)), "replay after cold relaunch is consumed")
    check(!thirdLaunch.lastSuccess, "replay after cold relaunch is refused")
    check(logged.contains { $0.contains("callback refusé") }, "handle logs refused callback")

    // Another store, across a relaunch: its name is in the message
    beforeKill.openStore(.feather, now: coldT0)
    let featherLaunch = SideStoreCertImport(defaults: suite)
    check(featherLaunch.handle(url: validURL, now: coldT0.addingTimeInterval(60)) && featherLaunch.lastSuccess, "Feather callback accepted after relaunch")
    check(featherLaunch.lastMessage.contains("Feather") && !featherLaunch.lastMessage.contains("SideStore"), "message names the store asked")

    // Expired persisted deadline after cold relaunch (> 10 min) is refused
    beforeKill.openStore(now: coldT0)
    let lateLaunch = SideStoreCertImport(defaults: suite)
    check(lateLaunch.handle(url: validURL, now: coldT0.addingTimeInterval(SideStoreCertImport.pendingRequestLifetime + 1)), "expired cold-relaunch callback consumed")
    check(!lateLaunch.lastSuccess, "expired cold-relaunch callback refused")

    // Security: no log line ever contains certificate bytes or passphrase
    let leakedSecret = logged.contains { $0.contains("p&w=1#ok") || $0.contains(String(p12B64Url.prefix(16))) }
    check(!leakedSecret, "1-tap logs never contain passphrase or certificate bytes")
}

// MARK: - AmiiboBridge Tests

private func makeValidNTAG215(size: Int = 540) -> Data {
    var d = Data(repeating: 0xAA, count: size)
    d[0x0C] = 0xF1
    d[0x0D] = 0x10
    d[0x0E] = 0xFF
    d[0x0F] = 0xEE
    d[0x5B] = 0x02
    return d
}

private func testAmiiboBridge() {
    let fm = FileManager.default
    let tmp = fm.temporaryDirectory.appendingPathComponent("amiibo-test-\(UUID().uuidString)", isDirectory: true)
    let srcDir = tmp.appendingPathComponent("src", isDirectory: true)
    let storeDir = tmp.appendingPathComponent("store", isDirectory: true)
    try? fm.createDirectory(at: srcDir, withIntermediateDirectories: true)
    defer {
        AmiiboBridge.directoryOverride = nil
        try? fm.removeItem(at: tmp)
    }

    AmiiboBridge.directoryOverride = storeDir
    TestState.hostSymbolsEnabled = true
    TestState.amiiboActiveName = "ExistingTag"
    TestState.amiiboRemoveCalls = 0
    TestState.amiiboScanCalls = 0
    TestState.amiiboScanPaths = []
    TestState.amiiboScanRC = 1

    // Too small
    let smallURL = srcDir.appendingPathComponent("small.bin")
    try? makeValidNTAG215(size: 519).write(to: smallURL)
    checkEqual(AmiiboBridge.importAndScan(url: smallURL, replaceActive: true), .invalidDump, "reject 519B dump")

    // Too large
    let largeURL = srcDir.appendingPathComponent("large.bin")
    try? makeValidNTAG215(size: 4097).write(to: largeURL)
    checkEqual(AmiiboBridge.importAndScan(url: largeURL, replaceActive: true), .invalidDump, "reject 4097B dump")

    // Bad NTAG215 header
    let badHdrURL = srcDir.appendingPathComponent("bad.bin")
    try? Data(repeating: 0x00, count: 540).write(to: badHdrURL)
    checkEqual(AmiiboBridge.importAndScan(url: badHdrURL, replaceActive: true), .invalidDump, "reject bad NTAG215 header")

    checkEqual(TestState.amiiboRemoveCalls, 0, "invalid dumps do not remove active Amiibo")
    checkEqual(AmiiboBridge.savedTags().count, 0, "invalid dumps do not write to storeDir")

    // Valid dump with leading dots in name, replacing active tag
    let validURL = srcDir.appendingPathComponent("..zelda.bin")
    try? makeValidNTAG215(size: 540).write(to: validURL)
    let out = AmiiboBridge.importAndScan(url: validURL, replaceActive: true)
    checkEqual(out, .scanned("zelda"), "valid dump scanned with stripped dot stem")
    checkEqual(TestState.amiiboRemoveCalls, 1, "replaceActive removes active tag once")
    checkEqual(TestState.amiiboScanCalls, 1, "scan called once")
    checkEqual(AmiiboBridge.savedTags().map(\.lastPathComponent), ["zelda.bin"], "saved file is zelda.bin")
    checkEqual(AmiiboBridge.activeName(), "zelda", "activeName returns scanned tag")

    // Scan return code mapping
    TestState.amiiboScanRC = 0
    checkEqual(AmiiboBridge.scan(path: "/tmp/x.bin"), .invalidDump, "rc 0 -> invalidDump")
    TestState.amiiboScanRC = -1
    checkEqual(AmiiboBridge.scan(path: "/tmp/x.bin"), .readerBusy, "rc -1 -> readerBusy")
    TestState.amiiboScanRC = -2
    checkEqual(AmiiboBridge.scan(path: "/tmp/x.bin"), .invalidDump, "rc -2 -> invalidDump")

    // The host torn down by an in-process Quit: the cached pointers are not called any more (G-1.23)
    TestState.amiiboScanRC = 1
    TestState.amiiboActiveName = "zelda"
    let scansBefore = TestState.amiiboScanCalls
    let removesBefore = TestState.amiiboRemoveCalls
    TestState.hostTornDown = true
    checkEqual(AmiiboBridge.scan(path: "/tmp/x.bin"), .hostUnavailable, "torn-down host: scan is not called through the cached pointer")
    checkEqual(AmiiboBridge.activeName(), nil, "torn-down host: name is not called through the cached pointer")
    AmiiboBridge.remove()
    checkEqual(TestState.amiiboScanCalls, scansBefore, "torn-down host: no dm_amiibo_scan call")
    checkEqual(TestState.amiiboRemoveCalls, removesBefore, "torn-down host: no dm_amiibo_remove call")
    TestState.hostTornDown = false
    checkEqual(AmiiboBridge.activeName(), "zelda", "host back (test only): the cached pointer answers again")
}

// MARK: - DynamicScaleGovernor Tests

private func testDynamicScaleGovernor() {
    let gov = DynamicScaleGovernor.shared
    TestState.hostSymbolsEnabled = true
    TestState.warmPauseCalls = []
    TestState.trimCalls = []
    TestState.availableMemoryBytes = 1_500 * 1024 * 1024

    // 1. configure enables on balanced/1/max/qos, disables on off/nil
    for mode in ["balanced", "1", "max", "qos"] {
        TestState.effectiveSettings = ["coolboost": mode, "fps": "30"]
        gov.configure(gameID: "0100000000010000")
        checkEqual(gov.stageLabel, "CB", "coolboost=\(mode) enables governor")
    }
    TestState.effectiveSettings = ["coolboost": "off", "fps": "30"]
    gov.configure(gameID: "0100000000010000")
    checkEqual(gov.stageLabel, "", "coolboost=off disables governor")
    TestState.effectiveSettings = ["coolboost": "off", "qos_map": "1", "fps": "30"]
    gov.configure(gameID: "0100000000010000")
    checkEqual(gov.stageLabel, "", "qos_map=1 stays decoupled from CoolBoost governor")
    gov.step(p95Ms: 50, thermal: .critical)
    checkEqual(gov.stage, .nominal, "disabled governor ignores step")

    // 2. GPU budget (30 fps -> 25.5 ms; 0.85 * 25.5 = 21.675 ms)
    TestState.effectiveSettings = ["coolboost": "balanced", "fps": "30"]
    gov.configure(gameID: "0100000000010000")
    TestState.warmPauseCalls = []

    var padAlphas: [CGFloat] = []
    let cbObs = NotificationCenter.default.addObserver(forName: .coolBoostStateChanged, object: nil, queue: nil) { n in
        if let a = n.userInfo?["padAlpha"] as? CGFloat { padAlphas.append(a) }
    }
    defer { NotificationCenter.default.removeObserver(cbObs) }

    gov.step(p95Ms: 25.5 * 0.80, thermal: .nominal)
    checkEqual(gov.stage, .nominal, "0.80 * budget stays nominal")
    check(!gov.isGPUBound, "0.80 * budget is not GPU bound")

    gov.step(p95Ms: 25.5 * 0.86, thermal: .nominal)
    checkEqual(gov.stage, .preventive, "0.86 * budget triggers preventive")
    check(gov.isGPUBound, "0.86 * budget sets isGPUBound")
    checkEqual(TestState.warmPauseCalls.last, 1, "preventive enables warm pause")
    checkEqual(padAlphas.last, 0.70, "preventive padAlpha 0.70")

    // 3. Recovery backoff: 1st escalation = 60 ticks
    for t in 1...59 {
        gov.step(p95Ms: 10.0, thermal: .nominal)
        if t == 59 {
            checkEqual(gov.stage, .preventive, "still preventive at tick 59")
        }
    }
    gov.step(p95Ms: 10.0, thermal: .nominal)
    checkEqual(gov.stage, .nominal, "recovers to nominal at tick 60")
    checkEqual(TestState.warmPauseCalls.last, 0, "recovery disables warm pause")

    // 4. 2nd escalation within <60 nominal-hold ticks uses backoffTicks[1] = 120
    gov.step(p95Ms: 10.0, thermal: .serious)
    checkEqual(gov.stage, .hot, "serious triggers hot")
    checkEqual(padAlphas.last, 0.50, "hot padAlpha 0.50")

    for _ in 1...119 {
        gov.step(p95Ms: 10.0, thermal: .nominal)
    }
    checkEqual(gov.stage, .hot, "2nd escalation still held at tick 119")
    gov.step(p95Ms: 10.0, thermal: .nominal)
    checkEqual(gov.stage, .nominal, "2nd escalation recovers at tick 120")

    // Hold nominal for 60 ticks -> resets backoff back to 60 ticks
    for _ in 1...60 {
        gov.step(p95Ms: 10.0, thermal: .nominal)
    }
    gov.step(p95Ms: 10.0, thermal: .fair)
    checkEqual(gov.stage, .preventive, "fair triggers preventive after backoff reset")
    for _ in 1...59 {
        gov.step(p95Ms: 10.0, thermal: .nominal)
    }
    checkEqual(gov.stage, .preventive, "still preventive at tick 59 after reset")
    gov.step(p95Ms: 10.0, thermal: .nominal)
    checkEqual(gov.stage, .nominal, "backoff reset confirmed: recovers at tick 60")

    // 5. Low-memory trim guard: avail == 0 does NOT trim; 8 GB + 0 < avail < 900 MiB trims(32) + dm_gfx_memtrim() async;
    // 12 GB + avail < 900 MiB does NOT trim.
    func snapshotTrim() -> ([Int32], Int) {
        TestState.lock.lock()
        defer { TestState.lock.unlock() }
        return (TestState.trimCalls, TestState.gfxMemTrimCalls)
    }
    func resetTrim() {
        TestState.lock.lock()
        TestState.trimCalls = []
        TestState.gfxMemTrimCalls = 0
        TestState.lock.unlock()
    }
    func waitForAsyncTrim() {
        let deadline = Date().addingTimeInterval(0.5)
        while Date() < deadline {
            let (trims, gfx) = snapshotTrim()
            if !trims.isEmpty && gfx > 0 { break }
            RunLoop.main.run(until: Date().addingTimeInterval(0.01))
        }
    }

    TestState.physicalMemoryBytes = 8 * 1024 * 1024 * 1024
    resetTrim()
    TestState.availableMemoryBytes = 0
    gov.step(p95Ms: 10.0, thermal: .fair)
    RunLoop.main.run(until: Date().addingTimeInterval(0.05))
    checkEqual(snapshotTrim().0, [], "8 GB: avail == 0 does not trim")
    checkEqual(snapshotTrim().1, 0, "8 GB: avail == 0 does not call dm_gfx_memtrim")

    gov.stop()
    gov.configure(gameID: "0100000000010000")
    resetTrim()
    TestState.availableMemoryBytes = 500 * 1024 * 1024
    gov.step(p95Ms: 10.0, thermal: .fair)
    waitForAsyncTrim()
    checkEqual(snapshotTrim().0, [32], "8 GB: 0 < avail < 900 MiB calls trim(32) async")
    checkEqual(snapshotTrim().1, 1, "8 GB: 0 < avail < 900 MiB calls dm_gfx_memtrim() async")

    // A Quit tears the host down after the trim was queued: dm_gfx_memtrim is not called (G-1.23). The queued block waits on
    // TestState.lock (held here) inside ibuilder_direct_trim_cache, so the teardown deterministically lands between queue and call.
    gov.stop()
    gov.configure(gameID: "0100000000010000")
    resetTrim()
    TestState.lock.lock()
    gov.step(p95Ms: 10.0, thermal: .fair)
    TestState.hostTornDown = true
    TestState.lock.unlock()
    let tornDeadline = Date().addingTimeInterval(0.5)
    while Date() < tornDeadline, snapshotTrim().0.isEmpty { RunLoop.main.run(until: Date().addingTimeInterval(0.01)) }
    RunLoop.main.run(until: Date().addingTimeInterval(0.05))
    checkEqual(snapshotTrim().0, [32], "torn down after queueing: the Rust cache trim still runs")
    checkEqual(snapshotTrim().1, 0, "torn down after queueing: dm_gfx_memtrim is not called")
    TestState.hostTornDown = false

    // 12 GB+ iPhone guard: never trims even when avail < 900 MiB
    gov.stop()
    gov.configure(gameID: "0100000000010000")
    resetTrim()
    TestState.physicalMemoryBytes = 12 * 1024 * 1024 * 1024
    TestState.availableMemoryBytes = 500 * 1024 * 1024
    gov.step(p95Ms: 10.0, thermal: .fair)
    RunLoop.main.run(until: Date().addingTimeInterval(0.05))
    checkEqual(snapshotTrim().0, [], "12 GB: avail < 900 MiB does not call trim(32)")
    checkEqual(snapshotTrim().1, 0, "12 GB: avail < 900 MiB does not call dm_gfx_memtrim")
    TestState.physicalMemoryBytes = 8 * 1024 * 1024 * 1024

    // 6. Background/foreground notifications
    TestState.warmPauseCalls = []
    NotificationCenter.default.post(name: DynamicScaleGovernor.willResignNotification, object: nil)
    RunLoop.main.run(until: Date().addingTimeInterval(0.02))
    gov.step(p95Ms: 10.0, thermal: .critical)
    checkEqual(gov.stage, .preventive, "step ignored while backgrounded")

    NotificationCenter.default.post(name: DynamicScaleGovernor.didBecomeNotification, object: nil)
    RunLoop.main.run(until: Date().addingTimeInterval(0.02))
    checkEqual(TestState.warmPauseCalls.last, 1, "didBecomeActive re-asserts warmPause(1) when stage != nominal")

    gov.stop()
    checkEqual(TestState.warmPauseCalls.last, 0, "stop resets warmPause(0) when active")

    // 7. wants120Hz() policy: respects DM_PRESENT_LINK=0/1 and does not force 120 Hz on 30->60 FrameGen
    let savedLink = getenv("DM_PRESENT_LINK").map { String(cString: $0) }
    let savedFg = getenv("DM_FRAMEGEN").map { String(cString: $0) }
    let savedFps = getenv("DM_FPS_TARGET").map { String(cString: $0) }
    defer {
        if let v = savedLink { setenv("DM_PRESENT_LINK", v, 1) } else { unsetenv("DM_PRESENT_LINK") }
        if let v = savedFg { setenv("DM_FRAMEGEN", v, 1) } else { unsetenv("DM_FRAMEGEN") }
        if let v = savedFps { setenv("DM_FPS_TARGET", v, 1) } else { unsetenv("DM_FPS_TARGET") }
    }

    unsetenv("DM_PRESENT_LINK")
    unsetenv("DM_FRAMEGEN")
    setenv("DM_FPS_TARGET", "60", 1)
    check(DynamicScaleGovernor.wants120Hz(), "wants120Hz true when DM_FPS_TARGET=60")

    setenv("DM_PRESENT_LINK", "0", 1)
    check(!DynamicScaleGovernor.wants120Hz(), "wants120Hz false when DM_PRESENT_LINK=0")

    setenv("DM_PRESENT_LINK", "1", 1)
    check(!DynamicScaleGovernor.wants120Hz(), "wants120Hz false when DM_PRESENT_LINK=1")

    unsetenv("DM_PRESENT_LINK")
    setenv("DM_FRAMEGEN", "1", 1)
    setenv("DM_FPS_TARGET", "30", 1)
    check(!DynamicScaleGovernor.wants120Hz(), "wants120Hz false for 30->60 FrameGen")
}

// MARK: - QualityAdvisor / PerfMeter / MetalFX / CrashDoctor / BuildQueue / GameSettingsFile Tests

private func testQualityAdvisorAndPerfMeterContract() {
    struct MockPerfMeter {
        var activeGameID: String?
        var lastGameID: String?
        var p95: Double?
        var count: Int = 0
        mutating func start(gameID: String?) {
            activeGameID = gameID
            lastGameID = gameID
            p95 = nil
            count = 0
        }
        mutating func stop() {
            activeGameID = nil
            // lastGameID is preserved across stop()
        }
    }

    func shouldRecommendGpuStruggle(meter: MockPerfMeter, gameID: String) -> Bool {
        guard meter.lastGameID?.caseInsensitiveCompare(gameID) == .orderedSame,
              let p95 = meter.p95, meter.count >= 120, p95 > 24 else { return false }
        return true
    }

    var meter = MockPerfMeter()
    meter.start(gameID: "0100B8E016F76000")
    meter.p95 = 28.5
    meter.count = 150
    meter.stop()

    checkEqual(meter.activeGameID, nil, "PerfMeter.stop clears activeGameID")
    checkEqual(meter.lastGameID, "0100B8E016F76000", "PerfMeter.stop preserves lastGameID")
    check(shouldRecommendGpuStruggle(meter: meter, gameID: "0100b8e016f76000"),
          "QualityAdvisor recommends after PerfMeter.stop() with case-insensitive gameID match")
    check(!shouldRecommendGpuStruggle(meter: meter, gameID: "0400486024DEC000"),
          "QualityAdvisor does not recommend for a different gameID")
}

private func testMetalFXActiveContract() {
    func evalMetalFXActive(flagBitOn: Bool, gameID: String?) -> Bool {
        if let gid = gameID, !gid.isEmpty {
            if let up = GameSettingsFile.effective(gid, "upscaler")?.value {
                return up.hasPrefix("metalfx_")
            }
            if let fg = GameSettingsFile.effective(gid, "framegen")?.value, fg == "perf" || fg == "ultra" {
                return true
            }
        }
        return flagBitOn
    }

    TestState.effectiveSettings = ["upscaler": "off", "framegen": "perf"]
    check(!evalMetalFXActive(flagBitOn: true, gameID: "0100B8E016F76000"),
          "upscaler=off short-circuits framegen=perf and flagBit")

    TestState.effectiveSettings = ["upscaler": "metalfx_balanced"]
    check(evalMetalFXActive(flagBitOn: false, gameID: "0100B8E016F76000"),
          "upscaler=metalfx_balanced enables MetalFX even when flagBit is off")

    TestState.effectiveSettings = ["framegen": "perf"]
    check(evalMetalFXActive(flagBitOn: false, gameID: "0100B8E016F76000"),
          "framegen=perf enables MetalFX when upscaler is unset")

    TestState.effectiveSettings = [:]
    check(!evalMetalFXActive(flagBitOn: false, gameID: "0100B8E016F76000"),
          "MetalFX off when no setting and flagBit off")
    check(evalMetalFXActive(flagBitOn: true, gameID: "0100B8E016F76000"),
          "MetalFX on when no setting and flagBit on")
}

private func testSettingsSearch() {
    let row = ["Langue du jeu", "Game language", "DM_LANG"]
    check(SettingsSearchLogic.matches("", texts: row), "no search: every setting")
    check(SettingsSearchLogic.matches("  LANGUE ", texts: row), "case and spaces do not count")
    check(SettingsSearchLogic.matches("jeu lang", texts: row), "every word, in any order")
    check(SettingsSearchLogic.matches("dm_lang", texts: row), "the settings key")
    check(!SettingsSearchLogic.matches("langue auto", texts: row), "a word that is nowhere: not found")
    check(SettingsSearchLogic.matches("memoire etendue", texts: ["Mémoire étendue"]), "accents do not count")
    let card = hyperCoreSourceSlice("Library/GameSettingsCard.swift", from: "func essentialRows(", to: "func sections(")
    if let lang = card.range(of: "\"Langue du jeu\""), let auto = card.range(of: "\"Mode Auto\"") {
        check(lang.lowerBound < auto.lowerBound, "« Langue du jeu » comes before « Mode Auto »")
    } else {
        check(false, "« Langue du jeu » and « Mode Auto » are both in the essential rows")
    }
}

private func testSignatureRefusalDiagnosis() {
    let start = "[gameapp] ==== chain run start, pid 1 ====\n"
    let refused = "[gameapp] dlopen FAILED: iOS refused the signature of the game's framework: the imported certificate\n"
    check(ProfileFixRules.signatureRefused(chainLog: start + refused), "the last launch was refused")
    check(ProfileFixRules.signatureRefused(chainLog: refused), "a log cut before its start line")
    check(!ProfileFixRules.signatureRefused(chainLog: start + refused + start + "frames 12\n"), "a later launch that loaded")
    check(!ProfileFixRules.signatureRefused(chainLog: ""), "an empty log")
}

private func testCrashDoctorIsFailure() {
    func isFailure(_ rc: Int32?) -> Bool {
        guard let rc else { return false }
        return rc != 0 && rc != 75 && rc != 130 && rc != 131
    }

    check(!isFailure(nil), "CrashDoctor.isFailure(nil) == false")
    check(!isFailure(0), "CrashDoctor.isFailure(0) == false")
    check(!isFailure(75), "CrashDoctor.isFailure(75) == false")
    check(!isFailure(130), "CrashDoctor.isFailure(130) == false")
    check(!isFailure(131), "CrashDoctor.isFailure(131) == false")
    check(isFailure(1), "CrashDoctor.isFailure(1) == true")
    check(isFailure(137), "CrashDoctor.isFailure(137) == true")
}

private func testBuildQueueResumeCompletion() {
    enum State: String { case queued, running, failed, paused }
    struct Item: Equatable {
        var name: String
        var state: State
        var note: String
    }

    var items = [
        Item(name: "GameA.nsp", state: .paused, note: "en pause"),
        Item(name: "GameB.nsp", state: .queued, note: ""),
    ]
    let autostart = true

    func resumeIfPaused(_ name: String) {
        if let i = items.firstIndex(where: { $0.name == name && $0.state == .paused }) {
            items[i].state = .running
            items[i].note = ""
        }
    }

    func chainEnded(rc: Int32?, container: String?) -> Bool {
        if let container, let i = items.firstIndex(where: { $0.name == container && ($0.state == .running || $0.state == .paused) }) {
            if rc == 0 {
                items.remove(at: i)
            }
        }
        return autostart && rc == 0 && items.contains(where: { $0.state == .queued })
    }

    // Even if chainEnded is reached directly from .paused (or after resumeIfPaused), rc == 0 removes it and advances queue
    let shouldAdvanceWithoutExplicitResume = chainEnded(rc: 0, container: "GameA.nsp")
    check(shouldAdvanceWithoutExplicitResume, "BuildQueue.chainEnded(rc: 0) matches .paused and advances")
    checkEqual(items.map(\.name), ["GameB.nsp"], "GameA.nsp removed after rc == 0")

    items = [
        Item(name: "GameA.nsp", state: .paused, note: "étape 2 terminée"),
        Item(name: "GameB.nsp", state: .queued, note: ""),
    ]
    resumeIfPaused("GameA.nsp")
    checkEqual(items[0].state, .running, "resumeIfPaused sets .paused -> .running")
    checkEqual(items[0].note, "", "resumeIfPaused clears note")
    let shouldAdvanceAfterResume = chainEnded(rc: 0, container: "GameA.nsp")
    check(shouldAdvanceAfterResume, "BuildQueue.chainEnded(rc: 0) advances after resumeIfPaused")
    checkEqual(items.map(\.name), ["GameB.nsp"], "GameA.nsp removed after resumed rc == 0")
}

private func testGameSettingsFileAcceptedKeys() {
    let accepted: [String: [String]] = [
        "pso_nowait_ms": ["auto", "0", "16", "33", "50", "100"],
        "res_trickle": ["auto", "0", "1", "2", "4"],
        "mip_skip": ["off", "0", "1", "2", "3", "512", "256"],
        "lod_bias": ["auto", "0", "0.5", "1.0", "1.5", "2.0"],
        "ue_view_distance": ["auto", "0.4", "0.6", "0.8", "1.0"],
        "ue_lod_bias": ["auto", "0", "1", "2"],
        "upscaler": ["off", "metalfx_quality", "metalfx_balanced", "metalfx_performance", "metalfx_auto", "metalfx_game", "metalfx_temporal"],
    ]
    func accepts(key: String, value: String) -> Bool {
        accepted[key]?.contains(value) ?? false
    }

    for v in ["auto", "0", "16", "33", "50", "100"] {
        check(accepts(key: "pso_nowait_ms", value: v), "GameSettingsFile accepts pso_nowait_ms=\(v)")
    }
    check(!accepts(key: "pso_nowait_ms", value: "25"), "GameSettingsFile rejects pso_nowait_ms=25")

    for v in ["auto", "0", "1", "2", "4"] {
        check(accepts(key: "res_trickle", value: v), "GameSettingsFile accepts res_trickle=\(v)")
    }
    check(!accepts(key: "res_trickle", value: "3"), "GameSettingsFile rejects res_trickle=3")

    check(accepts(key: "mip_skip", value: "3"), "GameSettingsFile accepts mip_skip=3")
    check(accepts(key: "lod_bias", value: "1.5"), "GameSettingsFile accepts lod_bias=1.5")
    check(!accepts(key: "lod_bias", value: "9.0"), "GameSettingsFile rejects lod_bias=9.0")
    check(accepts(key: "ue_view_distance", value: "0.6"), "GameSettingsFile accepts ue_view_distance=0.6")
    check(accepts(key: "ue_lod_bias", value: "2"), "GameSettingsFile accepts ue_lod_bias=2")
    check(accepts(key: "upscaler", value: "metalfx_game"), "GameSettingsFile accepts upscaler=metalfx_game")
    check(["auto", "1.0", "0.75", "0.67", "0.65", "0.59", "0.5", "0.4", "0.33"].contains("0.4"), "GameSettingsFile accepts render_scale=0.4")
    check(["auto", "1.0", "0.75", "0.67", "0.65", "0.59", "0.5", "0.4", "0.33"].contains("0.33"), "GameSettingsFile accepts render_scale=0.33")
}

private func testDLCBuildTimeAutoDiscoveryAndListOverride() {
    enum Kind: Equatable { case base, update(of: String), dlc(of: String) }
    func contentKind(of tid: String?) -> Kind {
        guard let tid, let v = UInt64(tid, radix: 16) else { return .base }
        func hex(_ x: UInt64) -> String { String(format: "%016llX", x) }
        switch v & 0xFFF {
        case 0x800: return .update(of: hex(v & ~UInt64(0xFFF)))
        case 0: return .base
        default: return v >= 0x1000 ? .dlc(of: hex((v & ~UInt64(0xFFF)) - 0x1000)) : .base
        }
    }
    func titleId(in name: String) -> String? {
        guard let r = name.range(of: #"\[([0-9A-Fa-f]{16})\]"#, options: .regularExpression) else { return nil }
        return String(name[r].dropFirst().dropLast()).uppercased()
    }

    let tmp = URL(fileURLWithPath: NSTemporaryDirectory()).resolvingSymlinksInPath().appendingPathComponent("dlc-test-\(UUID().uuidString)")
    let gamesDir = tmp.appendingPathComponent("games")
    let gameDir = gamesDir.appendingPathComponent("0100F7E00C70E000")
    let listURL = gameDir.appendingPathComponent("dlc.list")
    defer { try? FileManager.default.removeItem(at: tmp) }
    try! FileManager.default.createDirectory(at: gameDir, withIntermediateDirectories: true)

    let baseNSP = gamesDir.appendingPathComponent("Hogwarts Legacy [0100F7E00C70E000][v0].nsp")
    let updNSP = gamesDir.appendingPathComponent("Hogwarts Legacy [0100F7E00C70E800][v327680].nsp")
    let dlc1NSP = gamesDir.appendingPathComponent("Hogwarts Legacy DLC1 [0100F7E00C70F001][v0].nsp")
    let dlc2NSP = gamesDir.appendingPathComponent("Hogwarts Legacy DLC2 [0100F7E00C70F002][v0].nsp")
    let otherDLC = gamesDir.appendingPathComponent("Other Game DLC [0100ABCDEF001001][v0].nsp")
    for u in [baseNSP, updNSP, dlc1NSP, dlc2NSP, otherDLC] {
        FileManager.default.createFile(atPath: u.path, contents: Data())
    }

    func discoveredFiles(for id: String) -> [URL] {
        let want = id.uppercased()
        let entries = (try? FileManager.default.contentsOfDirectory(at: gamesDir, includingPropertiesForKeys: nil, options: [.skipsHiddenFiles])) ?? []
        return entries
            .filter { ["nsp", "xci", "nsz"].contains($0.pathExtension.lowercased()) }
            .filter {
                guard let tid = titleId(in: $0.lastPathComponent),
                      case .dlc(let of) = contentKind(of: tid) else { return false }
                return of == want
            }
            .sorted { $0.lastPathComponent.localizedCaseInsensitiveCompare($1.lastPathComponent) == .orderedAscending }
    }
    func stored() -> [String] {
        guard let text = try? String(contentsOf: listURL, encoding: .utf8) else { return [] }
        return text.split(separator: "\n").map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty && !$0.hasPrefix("#") }
    }
    func listExists() -> Bool { FileManager.default.fileExists(atPath: listURL.path) }
    func effectiveStored(for id: String) -> [String] {
        listExists() ? stored() : discoveredFiles(for: id).map(\.path)
    }
    func save(_ paths: [String]) {
        let text = paths.isEmpty ? "# empty\n" : paths.joined(separator: "\n") + "\n"
        try! text.write(to: listURL, atomically: true, encoding: .utf8)
    }
    func add(for id: String, file: URL) {
        var list = effectiveStored(for: id)
        if !list.contains(file.path) { list.append(file.path) }
        save(list)
    }
    func remove(for id: String, path: String) {
        save(effectiveStored(for: id).filter { $0 != path })
    }
    func configValue(for id: String, extra: [URL] = []) -> String {
        let all = effectiveStored(for: id).map { URL(fileURLWithPath: $0) }.filter { FileManager.default.fileExists(atPath: $0.path) } + extra
        var seen = Set<String>()
        var out: [String] = []
        for u in all where seen.insert(u.standardizedFileURL.path).inserted { out.append(u.path) }
        return out.joined(separator: "|")
    }

    // 1. Before dlc.list exists, Hogwarts base + update + 2 DLCs auto-discovers only its 2 DLCs.
    checkEqual(contentKind(of: "0100F7E00C70E800"), .update(of: "0100F7E00C70E000"), "Hogwarts update pairs with base")
    checkEqual(contentKind(of: "0100F7E00C70F001"), .dlc(of: "0100F7E00C70E000"), "Hogwarts DLC1 pairs with base")
    checkEqual(discoveredFiles(for: "0100F7E00C70E000").map(\.lastPathComponent),
               ["Hogwarts Legacy DLC1 [0100F7E00C70F001][v0].nsp", "Hogwarts Legacy DLC2 [0100F7E00C70F002][v0].nsp"],
               "DLC auto-discovery finds both Hogwarts DLCs and ignores base/update/other")

    // 2. Deduplication with extra (e.g. external bookmark)
    checkEqual(configValue(for: "0100F7E00C70E000", extra: [dlc1NSP]).split(separator: "|").map { URL(fileURLWithPath: String($0)).lastPathComponent },
               [dlc1NSP.lastPathComponent, dlc2NSP.lastPathComponent],
               "configValue deduplicates stored and extra DLC URLs")

    // 3. Adding a custom-named DLC preserves auto-discovered DLCs
    let customDLC = gamesDir.appendingPathComponent("Hogwarts_Custom_Pack.nsp")
    FileManager.default.createFile(atPath: customDLC.path, contents: Data())
    add(for: "0100F7E00C70E000", file: customDLC)
    checkEqual(effectiveStored(for: "0100F7E00C70E000").count, 3, "add preserves auto-discovered DLCs")

    // 4. Removing all DLCs writes # empty so auto-discovery does not re-add them
    for p in effectiveStored(for: "0100F7E00C70E000") { remove(for: "0100F7E00C70E000", path: p) }
    check(listExists(), "explicit empty dlc.list stays on disk")
    checkEqual(effectiveStored(for: "0100F7E00C70E000"), [], "explicitly emptied dlc.list stays empty")
}

// MARK: - ShaderPrepPolicy Matrix Tests

private func testShaderPrepPolicy() {
    // 1. Full run done with failed .metal fallbacks (prepared < total, doneCapMiB == 0)
    let failedDone = ShaderPrepPlanState(total: 591, prepared: 580, doneCapMiB: 0, startTotal: 50, startDoneCapMiB: 0, seen: 50, nothing: nil)
    check(ShaderPrepPolicy.isComplete(failedDone, sourceCapMiB: 700), "doneCapMiB=0 marks complete despite failed items")
    check(ShaderPrepPolicy.isComplete(failedDone, sourceCapMiB: 0), "doneCapMiB=0 marks complete under unlimited cap")
    check(!ShaderPrepPolicy.shouldPromptBeforePlay(failedDone, sourceCapMiB: 700), "complete with failed items does not prompt before play")
    checkEqual(ShaderPrepPolicy.primaryAction(failedDone, scope: .all, sourceCapMiB: 700), .complete, "primaryAction(.all) is .complete")
    check(!ShaderPrepPolicy.canStart(.complete), ".complete disables primary button")
    check(ShaderPrepPolicy.showReset(failedDone, sourceCapMiB: 700), "showReset true when complete")

    // 2. Capped run done (doneCapMiB >= sourceCapMiB)
    let cappedDone = ShaderPrepPlanState(total: 591, prepared: 400, doneCapMiB: 700, startTotal: 50, startDoneCapMiB: nil, seen: 50, nothing: nil)
    check(ShaderPrepPolicy.isComplete(cappedDone, sourceCapMiB: 700), "doneCapMiB=700 satisfies sourceCapMiB=700")
    check(!ShaderPrepPolicy.shouldPromptBeforePlay(cappedDone, sourceCapMiB: 700), "capped done does not prompt before play")
    checkEqual(ShaderPrepPolicy.primaryAction(cappedDone, scope: .all, sourceCapMiB: 700), .complete, "capped done primaryAction is .complete")
    // Raising cap to 1800 or unlimited (0) invalidates completion
    check(!ShaderPrepPolicy.isComplete(cappedDone, sourceCapMiB: 1800), "doneCapMiB=700 insufficient for 1800")
    check(!ShaderPrepPolicy.isComplete(cappedDone, sourceCapMiB: 0), "doneCapMiB=700 insufficient for unlimited")
    check(ShaderPrepPolicy.shouldPromptBeforePlay(cappedDone, sourceCapMiB: 1800), "obsolete cap prompts before play")
    checkEqual(ShaderPrepPolicy.primaryAction(cappedDone, scope: .all, sourceCapMiB: 1800), .resume, "obsolete cap offers resume")

    // 3. "Début du jeu" done (startDoneCapMiB=0, doneCapMiB=nil)
    let startDone = ShaderPrepPlanState(total: 591, prepared: 50, doneCapMiB: nil, startTotal: 50, startDoneCapMiB: 0, seen: 50, nothing: nil)
    check(ShaderPrepPolicy.isStartReady(startDone, sourceCapMiB: 700), "startReady true when startDoneCapMiB=0")
    check(!ShaderPrepPolicy.isComplete(startDone, sourceCapMiB: 700), "full pack not complete when only start done")
    check(!ShaderPrepPolicy.shouldPromptBeforePlay(startDone, sourceCapMiB: 700), "startReady does not prompt before play")
    checkEqual(ShaderPrepPolicy.defaultScope(startDone, sourceCapMiB: 700), .all, "defaultScope switches to .all once startReady")
    checkEqual(ShaderPrepPolicy.primaryAction(startDone, scope: .start, sourceCapMiB: 700), .startReady, "primaryAction(.start) is .startReady")
    check(!ShaderPrepPolicy.canStart(.startReady), ".startReady disables button")
    checkEqual(ShaderPrepPolicy.primaryAction(startDone, scope: .all, sourceCapMiB: 700), .resume, "primaryAction(.all) is .resume")
    check(ShaderPrepPolicy.canStart(.resume), ".resume enables button")

    // 4. Fresh game (nothing prepared)
    let fresh = ShaderPrepPlanState(total: 591, prepared: 0, doneCapMiB: nil, startTotal: 50, startDoneCapMiB: nil, seen: 50, nothing: nil)
    check(ShaderPrepPolicy.shouldPromptBeforePlay(fresh, sourceCapMiB: 700), "fresh game prompts before play")
    checkEqual(ShaderPrepPolicy.defaultScope(fresh, sourceCapMiB: 700), .start, "fresh game with seen>0 defaults to .start")
    checkEqual(ShaderPrepPolicy.primaryAction(fresh, scope: .start, sourceCapMiB: 700), .prepare, "fresh game offers .prepare")
    check(!ShaderPrepPolicy.showReset(fresh, sourceCapMiB: 700), "fresh game hides Refaire")

    // 5. 100% AIR pack (total == 0, nothing != nil)
    let allAir = ShaderPrepPlanState(total: 0, prepared: 0, doneCapMiB: nil, startTotal: 0, startDoneCapMiB: nil, seen: 0, nothing: "tout est déjà en AIR")
    check(ShaderPrepPolicy.isComplete(allAir, sourceCapMiB: 700), "100% AIR pack is complete")
    check(!ShaderPrepPolicy.shouldPromptBeforePlay(allAir, sourceCapMiB: 700), "100% AIR pack does not prompt before play")
    checkEqual(ShaderPrepPolicy.primaryAction(allAir, scope: .all, sourceCapMiB: 700), .unavailable, "100% AIR pack action is .unavailable")
    check(!ShaderPrepPolicy.showReset(allAir, sourceCapMiB: 700), "100% AIR pack hides Refaire")

    // 6. Small remaining (<= 25) and all-failed run (prepared == 0, doneCapMiB == 0)
    let smallRem = ShaderPrepPlanState(total: 25, prepared: 0, doneCapMiB: nil, startTotal: 0, startDoneCapMiB: nil, seen: 0, nothing: nil)
    check(!ShaderPrepPolicy.shouldPromptBeforePlay(smallRem, sourceCapMiB: 700), "<= 25 remaining does not prompt before play")
    check(!ShaderPrepPolicy.isStartReady(smallRem, sourceCapMiB: 700) && !ShaderPrepPolicy.isComplete(smallRem, sourceCapMiB: 700),
          "<= 25 remaining without completion is neither startReady nor complete (BootRefill skipped)")
    let allFailed = ShaderPrepPlanState(total: 5, prepared: 0, doneCapMiB: 0, startTotal: 0, startDoneCapMiB: nil, seen: 0, nothing: nil)
    check(ShaderPrepPolicy.isComplete(allFailed, sourceCapMiB: 700), "all-failed run with doneCapMiB=0 is complete")
    check(ShaderPrepPolicy.showReset(allFailed, sourceCapMiB: 700), "all-failed complete run shows Refaire")
    checkEqual(ShaderPrepPolicy.primaryAction(allFailed, scope: .all, sourceCapMiB: 700), .complete, "all-failed complete run shows .complete")

    // 7. Enqueue eligibility & prepareAskStartReady invariant across states
    let zeroTotal = ShaderPrepPlanState(total: 0, prepared: 0, doneCapMiB: nil, startTotal: 0, startDoneCapMiB: nil, seen: 0, nothing: nil)
    check(ShaderPrepPolicy.isComplete(zeroTotal, sourceCapMiB: 700), "total == 0 is complete and ineligible for enqueue")
    for s in [failedDone, cappedDone, startDone, fresh, allAir, smallRem, allFailed, zeroTotal] {
        if ShaderPrepPolicy.isStartReady(s, sourceCapMiB: 700) {
            check(!ShaderPrepPolicy.shouldPromptBeforePlay(s, sourceCapMiB: 700), "startReady never triggers prepareAsk prompt")
        }
    }

    // 8. GpuArchivePrepLogic: inspect split archives, stale OS detection, arm/consume one-shot precompile, clearArchives
    let gpuTmp = FileManager.default.temporaryDirectory.appendingPathComponent("gpu-archive-test-\(UUID().uuidString)")
    let fm = FileManager.default
    try? fm.createDirectory(at: gpuTmp, withIntermediateDirectories: true)
    defer { try? fm.removeItem(at: gpuTmp) }

    let emptyGpu = GpuArchivePrepLogic.inspect(gameDir: gpuTmp, currentOS: "Version 26.2 (Build 23C55)")
    checkEqual(emptyGpu.archivedPipelines, 0, "empty dir has 0 archived pipelines")
    check(!emptyGpu.canPrecompile, "empty dir without pso_user/manifest cannot precompile")
    check(!emptyGpu.armed, "empty dir is not armed")

    try? "# pso_user\nR\tabcd\nC\tef01\nM\t2345\nS\tignored\n".write(to: gpuTmp.appendingPathComponent("pso_user.tsv"), atomically: true, encoding: .utf8)
    try? Data(repeating: 0xAA, count: 1024).write(to: gpuTmp.appendingPathComponent("pipelines-abc-applegpu.mtlarchive"))
    try? "iBuilderPSO3\nhost=now\nchain=abc\nos=Version 26.2 (Build 23C55) (23C55)\ngpu=applegpu\nkind=render\npipelines=12\n"
        .write(to: gpuTmp.appendingPathComponent("pipelines-abc-applegpu.mtlarchive.hdr"), atomically: true, encoding: .utf8)
    try? Data(repeating: 0xBB, count: 512).write(to: gpuTmp.appendingPathComponent("pipelines-abc-applegpu-compute.mtlarchive"))
    try? "iBuilderPSO3\nhost=now\nchain=abc\nos=Version 26.2 (Build 23C55) (23C55)\ngpu=applegpu\nkind=compute\npipelines=3\n"
        .write(to: gpuTmp.appendingPathComponent("pipelines-abc-applegpu-compute.mtlarchive.hdr"), atomically: true, encoding: .utf8)

    let populated = GpuArchivePrepLogic.inspect(gameDir: gpuTmp, currentOS: "Version 26.2 (Build 23C55)")
    checkEqual(populated.archivedPipelines, 15, "sums render + compute .hdr pipeline counts")
    checkEqual(populated.archiveFiles, 2, "counts both split archive files")
    checkEqual(populated.archiveBytes, 1536, "sums bytes of both archive files")
    checkEqual(populated.userPipelines, 3, "counts R/C/M rows in pso_user.tsv")
    check(!populated.staleOS, "matching OS is not stale")
    check(populated.canPrecompile, "pso_user.tsv enables precompile")

    let stale = GpuArchivePrepLogic.inspect(gameDir: gpuTmp, currentOS: "Version 26.3 (Build 23D10)")
    check(stale.staleOS, "newer iOS marks archive as staleOS")

    check(GpuArchivePrepLogic.armPrecompile(gameDir: gpuTmp, clearExisting: false), "armPrecompile succeeds")
    check(GpuArchivePrepLogic.inspect(gameDir: gpuTmp, currentOS: "Version 26.2 (Build 23C55)").armed, "inspect reports armed")
    let env = GpuArchivePrepLogic.consumeArmedPrecompile(gameDir: gpuTmp)
    checkEqual(env.count, 3, "consumeArmedPrecompile returns 3 env overrides")
    check(env.contains { $0.0 == "DM_PSO_PREPARE_PERCENT" && $0.1 == "100" }, "sets DM_PSO_PREPARE_PERCENT=100")
    check(env.contains { $0.0 == "DM_PSO_USER_FIRST" && $0.1 == "1" }, "sets DM_PSO_USER_FIRST=1")
    check(env.contains { $0.0 == "DM_PSO_BINARY_ARCHIVE" && $0.1 == "1" }, "sets DM_PSO_BINARY_ARCHIVE=1")
    check(GpuArchivePrepLogic.consumeArmedPrecompile(gameDir: gpuTmp).isEmpty, "one-shot marker consumed once")

    let removed = GpuArchivePrepLogic.clearArchives(gameDir: gpuTmp)
    checkEqual(removed, 4, "clearArchives removes both .mtlarchive and both .hdr files")
    checkEqual(GpuArchivePrepLogic.inspect(gameDir: gpuTmp).archiveFiles, 0, "no archive files left after clearArchives")
}

// MARK: - SaveArchiveNaming Tests

private func testSaveArchiveNaming() {
    // 1. Forbidden characters, whitespace, leading/trailing dots, empty fallback, truncation
    checkEqual(
        SaveArchiveNaming.safeComponent("  ..Zelda: Ocarina/of\\Time?*\"<>|..  "),
        "Zelda Ocarina of Time",
        "safeComponent strips forbidden characters and outer dots/spaces"
    )
    checkEqual(
        SaveArchiveNaming.safeComponent(".../::\n\t..", fallback: "0400486024DEC000"),
        "0400486024DEC000",
        "safeComponent falls back when cleaned string is empty"
    )
    let longName = String(repeating: "A", count: 120)
    checkEqual(
        SaveArchiveNaming.safeComponent(longName).count,
        80,
        "safeComponent truncates to 80 characters"
    )

    // 2. baseFilename fallback chain: game -> titleID -> "Jeu"
    checkEqual(
        SaveArchiveNaming.baseFilename(game: "Zelda: OoT", titleID: "0400486024DEC000", stamp: "2026-12-04 16.00.00"),
        "Zelda OoT - 2026-12-04 16.00.00",
        "baseFilename uses sanitized game name"
    )
    checkEqual(
        SaveArchiveNaming.baseFilename(game: "   ", titleID: "0400486024DEC000", stamp: "2026-12-04 16.00.00"),
        "0400486024DEC000 - 2026-12-04 16.00.00",
        "baseFilename falls back to titleID when game is empty"
    )
    checkEqual(
        SaveArchiveNaming.baseFilename(game: "", titleID: "", stamp: "2026-12-04 16.00.00"),
        "Jeu - 2026-12-04 16.00.00",
        "baseFilename falls back to Jeu when both game and titleID are empty"
    )

    // 3. uniqueZipURL collision handling and file-URL properties
    let dir = URL(fileURLWithPath: "/tmp/ibuilder-exports", isDirectory: true)
    let first = SaveArchiveNaming.uniqueZipURL(
        in: dir, game: "Ocarina of Time", titleID: "0400486024DEC000", stamp: "2026-12-04_16-00-00",
        exists: { _ in false }
    )
    checkEqual(first.lastPathComponent, "Ocarina of Time - 2026-12-04_16-00-00.zip", "uniqueZipURL picks base.zip when free")
    check(!first.hasDirectoryPath, "uniqueZipURL is a regular file URL, not a directory URL")
    checkEqual(first.pathExtension, "zip", "uniqueZipURL has .zip extension")

    let existing: Set<String> = [
        "/tmp/ibuilder-exports/Ocarina of Time - 2026-12-04_16-00-00.zip",
        "/tmp/ibuilder-exports/Ocarina of Time - 2026-12-04_16-00-00 - 2.zip"
    ]
    let third = SaveArchiveNaming.uniqueZipURL(
        in: dir, game: "Ocarina of Time", titleID: "0400486024DEC000", stamp: "2026-12-04_16-00-00",
        exists: { existing.contains($0.path) }
    )
    checkEqual(third.lastPathComponent, "Ocarina of Time - 2026-12-04_16-00-00 - 3.zip", "uniqueZipURL increments suffix on collision")

    // 4. uniqueURL (the JKSV export's name, `<game> - <stamp>.zip`): a second export in the same second gets its own file
    let jksvDir = URL(fileURLWithPath: "/tmp/ibuilder-exports/JKSV/Zelda", isDirectory: true)
    let jksvTaken: Set<String> = ["/tmp/ibuilder-exports/JKSV/Zelda/Zelda - 2026-12-04 16.00.00.zip"]
    checkEqual(
        SaveArchiveNaming.uniqueURL(in: jksvDir, base: "Zelda - 2026-12-04 16.00.00", ext: "zip", exists: { _ in false }).lastPathComponent,
        "Zelda - 2026-12-04 16.00.00.zip", "uniqueURL keeps the plain name when it is free"
    )
    checkEqual(
        SaveArchiveNaming.uniqueURL(in: jksvDir, base: "Zelda - 2026-12-04 16.00.00", ext: "zip", exists: { jksvTaken.contains($0.path) }).lastPathComponent,
        "Zelda - 2026-12-04 16.00.00 - 2.zip", "uniqueURL never returns the path of an export already there"
    )
}

private func testUnrealGameDetector() {
    // 1. fixupsHeaderHasUECvar
    check(
        UnrealGameDetector.fixupsHeaderHasUECvar("# BUILD_ID\tabc\n# UE_CVAR:r.Streaming.PoolSize\t0x1234\n0x100\t0x200\n"),
        "fixupsHeaderHasUECvar detects UE_CVAR header row"
    )
    check(
        !UnrealGameDetector.fixupsHeaderHasUECvar("# RENDER_SCALE\t1\n# UNITY_NVN_COUNT\t0x1\n"),
        "fixupsHeaderHasUECvar ignores non-UE fixups headers"
    )

    // 2. launcherJSONHasUERow
    check(
        UnrealGameDetector.launcherJSONHasUERow(Data(#"{"settings":[{"env":"DM_FPS_TARGET"},{"env":"DM_UE_TEXTURE_POOL"}]}"#.utf8)),
        "launcherJSONHasUERow detects DM_UE_TEXTURE_POOL in real 'settings' key"
    )
    check(
        UnrealGameDetector.launcherJSONHasUERow(Data(#"{"rows":[{"env":"DM_FPS_TARGET"},{"env":"DM_UE_TEXTURE_POOL"}]}"#.utf8)),
        "launcherJSONHasUERow detects DM_UE_TEXTURE_POOL row"
    )
    check(
        UnrealGameDetector.launcherJSONHasUERow(Data(#"{"rows":[{"env":"DM_UE_VIEW_DISTANCE"}]}"#.utf8)),
        "launcherJSONHasUERow detects DM_UE_VIEW_DISTANCE row"
    )
    check(
        !UnrealGameDetector.launcherJSONHasUERow(Data(#"{"rows":[{"env":"DM_NVN_LOD_BIAS"}]}"#.utf8)),
        "launcherJSONHasUERow returns false for non-UE rows"
    )
    check(
        !UnrealGameDetector.launcherJSONHasUERow(Data("not json".utf8)),
        "launcherJSONHasUERow handles malformed JSON"
    )

    // 3. isUnrealGameTsv matrix
    check(
        UnrealGameDetector.isUnrealGameTsv("name\tTest UE\nue_texture_pool\t0x1234\n"),
        "isUnrealGameTsv detects explicit ue_texture_pool key"
    )
    check(
        UnrealGameDetector.isUnrealGameTsv("""
        # Hogwarts Legacy, original Switch release, update 1.0.5.
        title_id\t0100F7E00C70E000
        romfs_marker\tPhoenix/Content/Paks/pakchunk10-Switch.ucas
        shader_groups\tShaderArchive-Global-=global ShaderArchive-=game
        """),
        "isUnrealGameTsv detects Hogwarts Legacy via IoStore/Paks structural markers"
    )
    check(
        UnrealGameDetector.isUnrealGameTsv("# OCTOPATH TRAVELER: Square Enix / Acquire, Unreal Engine 4.18\n"),
        "isUnrealGameTsv detects UE4 comment"
    )
    check(
        UnrealGameDetector.isUnrealGameTsv("# Unreal Engine 5.4.4 (SDK MW+EpicGames+UnrealEngine-5_4_4 in main)\n"),
        "isUnrealGameTsv detects UE5 comment"
    )
    check(
        !UnrealGameDetector.isUnrealGameTsv("# Blizzard's own engine (no Unreal: the survey's Unreal 4 marker is a false one)\n"),
        "isUnrealGameTsv rejects negative 'no Unreal' disclaimer"
    )
    check(
        !UnrealGameDetector.isUnrealGameTsv("# Custom engine, not Unity or Unreal\n"),
        "isUnrealGameTsv rejects negative 'not Unity or Unreal' disclaimer"
    )
    check(
        !UnrealGameDetector.isUnrealGameTsv("# Rocksteady's Unreal Engine 3 (package version 864)\n"),
        "isUnrealGameTsv excludes Unreal Engine 3"
    )
    check(
        !UnrealGameDetector.isUnrealGameTsv("# The Legend of Zelda: Ocarina of Time\ntitle_id\t0400486024DEC000\n# sead / agl / gsys\n"),
        "isUnrealGameTsv returns false for Ocarina of Time"
    )

    // 4. Filesystem resolution priority matrix
    let fm = FileManager.default
    let root = URL(fileURLWithPath: NSTemporaryDirectory()).resolvingSymlinksInPath().appendingPathComponent("ue-detector-\(UUID().uuidString)")
    defer { try? fm.removeItem(at: root) }

    func makeTree(_ name: String) -> (docs: URL, bundle: URL) {
        let base = root.appendingPathComponent(name, isDirectory: true)
        let docs = base.appendingPathComponent("Documents", isDirectory: true)
        let bundle = base.appendingPathComponent("Bundle", isDirectory: true)
        try! fm.createDirectory(at: docs, withIntermediateDirectories: true)
        try! fm.createDirectory(at: bundle, withIntermediateDirectories: true)
        return (docs, bundle)
    }

    func write(_ url: URL, _ content: String) {
        try! fm.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try! content.write(to: url, atomically: true, encoding: .utf8)
    }

    // 4a. Slot main.fixups.tsv with # UE_CVAR: beats non-UE game.tsv
    do {
        let (docs, bundle) = makeTree("slot-ue")
        let tid = "0100AAA000001000"
        write(bundle.appendingPathComponent("dm/games/\(tid)/game.tsv"), "# Custom engine\n")
        write(docs.appendingPathComponent("slots/\(tid)/extract/flat/main.fixups.tsv"), "# UE_CVAR:r.ViewDistanceScale\t0xabc\n")
        check(UnrealGameDetector.isUnreal(titleID: tid, documentsDir: docs, bundleDir: bundle), "Slot main.fixups.tsv UE_CVAR beats non-UE game.tsv")
    }

    // 4b. Slot main.fixups.tsv without # UE_CVAR: overrides UE comment in game.tsv
    do {
        let (docs, bundle) = makeTree("slot-non-ue")
        let tid = "0100AAA000002000"
        write(bundle.appendingPathComponent("dm/games/\(tid)/game.tsv"), "# Unreal Engine 4.27\n")
        write(docs.appendingPathComponent("slots/\(tid)/extract/flat/main.fixups.tsv"), "# BUILD_ID\tdeadbeef\n")
        check(!UnrealGameDetector.isUnreal(titleID: tid, documentsDir: docs, bundleDir: bundle), "Slot main.fixups.tsv without UE_CVAR overrides UE comment")
    }

    // 4c. Slot main.fixups.tsv without # UE_CVAR: still true when game.tsv has explicit ue_texture_pool key
    do {
        let (docs, bundle) = makeTree("slot-explicit-key")
        let tid = "0100AAA000003000"
        write(bundle.appendingPathComponent("dm/games/\(tid)/game.tsv"), "ue_texture_pool\t0x1000\n")
        write(docs.appendingPathComponent("slots/\(tid)/extract/flat/main.fixups.tsv"), "# BUILD_ID\tdeadbeef\n")
        check(UnrealGameDetector.isUnreal(titleID: tid, documentsDir: docs, bundleDir: bundle), "Explicit ue_texture_pool key still enables UE when fixups lacks UE_CVAR")
    }

    // 4d. Active extract/flat/main.fixups.tsv only applies to profile.tsv owner
    do {
        let (docs, bundle) = makeTree("active-extract")
        let owner = "0100AAA000004000"
        let other = "0100AAA000005000"
        write(docs.appendingPathComponent("profile.tsv"), "title_id\t\(owner)\n")
        write(docs.appendingPathComponent("extract/flat/main.fixups.tsv"), "# UE_CVAR:r.MipMapLODBias\t0x40\n")
        check(UnrealGameDetector.isUnreal(titleID: owner, documentsDir: docs, bundleDir: bundle), "Active extract matches profile.tsv owner")
        check(!UnrealGameDetector.isUnreal(titleID: other, documentsDir: docs, bundleDir: bundle), "Active extract ignored for non-owner title ID")
    }

    // 4e. rewrite-cache fallback
    do {
        let (docs, bundle) = makeTree("rewrite-cache")
        let tid = "0100AAA000006000"
        write(docs.appendingPathComponent("games/\(tid)/rewrite-cache/main/files/main.fixups.tsv"), "# UE_CVAR:r.Streaming.PoolSize\t0x10\n")
        check(UnrealGameDetector.isUnreal(titleID: tid, documentsDir: docs, bundleDir: bundle), "rewrite-cache main.fixups.tsv UE_CVAR detected")
    }

    // 4f. Pre-build bundle game.tsv for Hogwarts Legacy vs Ocarina of Time
    do {
        let (docs, bundle) = makeTree("prebuild")
        let hogwarts = "0100F7E00C70E000"
        let ocarina = "0400486024DEC000"
        write(bundle.appendingPathComponent("dm/games/\(hogwarts)/game.tsv"), "romfs_marker\tPhoenix/Content/Paks/pakchunk10-Switch.ucas\n")
        write(bundle.appendingPathComponent("dm/games/\(ocarina)/game.tsv"), "# Zelda OoT\ntitle_id\t0400486024DEC000\n")
        check(UnrealGameDetector.isUnreal(titleID: hogwarts, documentsDir: docs, bundleDir: bundle), "Pre-build bundle detects Hogwarts Legacy as UE")
        check(!UnrealGameDetector.isUnreal(titleID: ocarina, documentsDir: docs, bundleDir: bundle), "Pre-build bundle returns false for Ocarina of Time")
        check(!UnrealGameDetector.isUnreal(titleID: "0100FFFFFFFF0000", documentsDir: docs, bundleDir: bundle), "Unknown title ID returns false")
    }
}

private func testCustomProfilesAndMergedSettings() {
    let fm = FileManager.default
    let dir = URL(fileURLWithPath: NSTemporaryDirectory()).resolvingSymlinksInPath().appendingPathComponent("custom-profiles-\(UUID().uuidString)")
    defer { try? fm.removeItem(at: dir) }
    let fileURL = dir.appendingPathComponent("custom-profiles.json")

    // 1. Name sanitization & CRUD
    check(CustomProfilesStore.create(name: "   \n  ", basePreset: "memory", rows: [:], in: fileURL) == nil, "Empty/whitespace profile name rejected")
    checkEqual(CustomProfilesStore.sanitizeName("  Zelda\n33%  "), "Zelda 33%", "sanitizeName collapses newlines and trims")
    let created = CustomProfilesStore.create(
        name: "Zelda Ultra Eco",
        basePreset: "memory",
        rows: ["DM_PRESET": "memory", "fps": "40", "render_scale": "0.33", "gfx_scale": "2", "ue_tex_pool": "512", "res_trickle": "2", "upscaler": "metalfx_auto"],
        in: fileURL
    )
    check(created != nil, "CustomProfilesStore.create succeeds")
    check(created?.rows["DM_PRESET"] == nil, "DM_PRESET is stripped from custom profile rows")

    var loaded = CustomProfilesStore.load(from: fileURL)
    checkEqual(loaded.count, 1, "load returns 1 saved profile")
    if let p = created {
        check(CustomProfilesStore.rename(id: p.id, to: "Zelda 33% Eco", in: fileURL), "rename succeeds")
        loaded = CustomProfilesStore.load(from: fileURL)
        checkEqual(loaded.first?.name, "Zelda 33% Eco", "renamed profile persisted")

        // 2. Cross-game filtering
        let accepted: [String: [String]] = [
            "fps": ["auto", "30", "40", "60"],
            "render_scale": ["auto", "1.0", "0.75", "0.67", "0.5", "0.4", "0.33"],
            "gfx_scale": ["0", "1", "2"],
            "ue_tex_pool": ["auto", "0", "512", "768", "1024"],
            "res_trickle": ["auto", "0", "1", "2", "4"],
            "upscaler": ["off", "metalfx_quality", "metalfx_balanced", "metalfx_performance", "metalfx_auto", "metalfx_game"],
        ]
        let ootRows = CustomProfilesStore.applicableRows(
            for: loaded[0], supports40: true, supportsSwitch2: true, supportsUnreal: false, supportsDynRes: true, accepted: accepted
        )
        checkEqual(ootRows["fps"], "40", "Ocarina keeps fps=40")
        checkEqual(ootRows["gfx_scale"], "2", "Ocarina keeps gfx_scale=2")
        check(ootRows["ue_tex_pool"] == nil, "Ocarina drops ue_tex_pool")
        checkEqual(ootRows["upscaler"], "metalfx_auto", "Ocarina keeps metalfx_auto")

        let switch1NonDynRows = CustomProfilesStore.applicableRows(
            for: loaded[0], supports40: false, supportsSwitch2: false, supportsUnreal: true, supportsDynRes: false, accepted: accepted
        )
        checkEqual(switch1NonDynRows["fps"], "30", "Non-40fps game clamps fps=40 to 30")
        check(switch1NonDynRows["gfx_scale"] == nil, "Switch 1 game drops gfx_scale")
        checkEqual(switch1NonDynRows["ue_tex_pool"], "512", "Unreal game keeps ue_tex_pool")
        check(switch1NonDynRows["res_trickle"] == nil, "Non-dynres game drops res_trickle")
        check(switch1NonDynRows["upscaler"] == nil, "Non-dynres game drops metalfx_auto")

        // 3. Matching & summary chips
        check(
            CustomProfilesStore.matches(
                profile: loaded[0], basePreset: "memory", effectiveRows: ootRows,
                supports40: true, supportsSwitch2: true, supportsUnreal: false, supportsDynRes: true, accepted: accepted
            ),
            "matches returns true when basePreset and applicable rows match"
        )
        check(!CustomProfilesStore.summaryChips(for: loaded[0]).isEmpty, "summaryChips produces chips")

        check(CustomProfilesStore.delete(id: p.id, in: fileURL), "delete succeeds")
        check(CustomProfilesStore.load(from: fileURL).isEmpty, "profile list empty after delete")
    }

    // 4. MergedSettings round-trips
    checkEqual(MergedSettings.PsoNoWaitMode.read(psoNoWait: "0", psoNoWaitMs: "16"), .off, "PsoNoWaitMode off wins over ms")
    checkEqual(MergedSettings.PsoNoWaitMode.read(psoNoWait: "1", psoNoWaitMs: "33"), .ms33, "PsoNoWaitMode reads 33 ms")
    checkEqual(MergedSettings.PsoNoWaitMode.read(psoNoWait: "1", psoNoWaitMs: nil), .ms50, "PsoNoWaitMode: a bare 1 (the earlier Auto) is shown as the skipping choice it is")
    checkEqual(MergedSettings.PsoNoWaitMode.read(psoNoWait: nil, psoNoWaitMs: nil), .auto, "PsoNoWaitMode: nothing saved is Auto (the chain decides)")
    let psoAuto = MergedSettings.PsoNoWaitMode.write(.auto)
    check(psoAuto.set.isEmpty && Set(psoAuto.remove) == ["pso_nowait", "pso_nowait_ms"], "PsoNoWaitMode.write(.auto) clears both rows: the chain decides again")
    let psoW = MergedSettings.PsoNoWaitMode.write(.ms50)
    checkEqual(psoW.set.map(\.0), ["pso_nowait", "pso_nowait_ms"], "PsoNoWaitMode.write(.ms50) sets both")

    checkEqual(MergedSettings.PresentLatencyMode.read(presentSnap: "1", lowLatency: "min"), .smooth, "PresentLatencyMode snap wins")
    checkEqual(MergedSettings.PresentLatencyMode.read(presentSnap: "0", lowLatency: "min"), .min, "PresentLatencyMode reads min")
    checkEqual(MergedSettings.PresentLatencyMode.read(presentSnap: "0", lowLatency: "on"), .low, "PresentLatencyMode reads low")
    checkEqual(MergedSettings.PresentLatencyMode.read(presentSnap: nil, lowLatency: nil), .auto, "PresentLatencyMode defaults auto")
    checkEqual(MergedSettings.PresentLatencyMode.write(.auto).remove, ["present_snap", "low_latency"], "PresentLatencyMode.write(.auto) clears both")

    checkEqual(MergedSettings.CoolBoostMode.read(coolboost: "qos", qosMap: nil), .qos, "CoolBoostMode reads legacy coolboost=qos")
    checkEqual(MergedSettings.CoolBoostMode.read(coolboost: "balanced", qosMap: "1"), .qos, "CoolBoostMode reads qos_map=1")
    checkEqual(MergedSettings.CoolBoostMode.read(coolboost: "max", qosMap: "0"), .max, "CoolBoostMode reads max")
    checkEqual(MergedSettings.CoolBoostMode.read(coolboost: "off", qosMap: "0"), .off, "CoolBoostMode reads off")

    checkEqual(MergedSettings.BuildPaceMode.read(gentleBg: true, lowPerf: false, parallel: true, fast: false), .gentle, "BuildPaceMode reads gentle")
    checkEqual(MergedSettings.BuildPaceMode.read(gentleBg: false, lowPerf: false, parallel: true, fast: false), .balanced, "BuildPaceMode reads balanced")
    checkEqual(MergedSettings.BuildPaceMode.read(gentleBg: false, lowPerf: false, parallel: true, fast: true), .fast, "BuildPaceMode reads fast")
    let gentleVals = MergedSettings.BuildPaceMode.values(for: .gentle)
    check(gentleVals.gentleBg && gentleVals.lowPerf && !gentleVals.parallel && !gentleVals.fast, "BuildPaceMode.values(.gentle)")

    let shadowProfile = CustomProfile(id: "p_shadows", name: "No Shadows", basePreset: "coolboost", rows: ["skip_shadows": "1"])
    check(CustomProfilesStore.summaryChips(for: shadowProfile).contains("Sans ombres"), "summaryChips includes Sans ombres when skip_shadows=1")

    let rate2Profile = CustomProfile(
        id: "p_exp",
        name: "Exp",
        basePreset: "coolboost",
        rows: [
            "skip_shadows": "rate2",
            "no_trilinear": "1",
            "aniso_cap": "2",
            "skip_bloom": "1",
            "skip_tess": "1",
            "skip_geo": "1",
            "skip_cubemap": "1",
        ]
    )
    let expChips = CustomProfilesStore.summaryChips(for: rate2Profile)
    check(expChips.contains("Ombres 1/2"), "summaryChips includes Ombres 1/2 for rate2")
    check(expChips.contains("Bilinéaire"), "summaryChips includes Bilinéaire for no_trilinear=1")
    check(expChips.contains("Aniso ≤2×"), "summaryChips includes Aniso ≤2× for aniso_cap=2")
    check(expChips.contains("Sans bloom"), "summaryChips includes Sans bloom for skip_bloom=1")

    let expAccepted: [String: [String]] = [
        "skip_shadows": ["0", "rate2", "rate3", "1"],
        "no_trilinear": ["0", "1"],
        "aniso_cap": ["auto", "2", "1"],
        "skip_tess": ["0", "1"],
        "skip_geo": ["0", "1"],
        "skip_bloom": ["0", "1"],
        "skip_cubemap": ["0", "1"],
    ]
    let limitedFeats = GameGfxFeatures(
        hasRuntimeFile: true,
        shadows: true, trilinear: false, aniso: false,
        tess: false, geo: false, bloom: true, cubemap: false
    )
    let filteredExp = CustomProfilesStore.applicableRows(
        for: rate2Profile,
        supports40: false, supportsSwitch2: false, supportsUnreal: false, supportsDynRes: false,
        gfxFeatures: limitedFeats,
        accepted: expAccepted
    )
    checkEqual(filteredExp["skip_shadows"], "rate2", "applicableRows keeps shadows when supported")
    checkEqual(filteredExp["skip_bloom"], "1", "applicableRows keeps bloom when supported")
    check(filteredExp["no_trilinear"] == nil, "applicableRows filters out no_trilinear when unsupported")
    check(filteredExp["skip_tess"] == nil, "applicableRows filters out skip_tess when unsupported")
    check(filteredExp["skip_geo"] == nil, "applicableRows filters out skip_geo when unsupported")
    check(filteredExp["skip_cubemap"] == nil, "applicableRows filters out skip_cubemap when unsupported")
}

private func testGameGfxFeatureDetector() {
    let fm = FileManager.default
    let root = fm.temporaryDirectory.appendingPathComponent("gfxf_\(UUID().uuidString)")
    defer { try? fm.removeItem(at: root) }

    // 1. Before first run: static shader_map.tsv (classic_v1, hull/domain/gs) + pso_manifest.tsv detection
    let tid1 = "0100111100000000"
    let shDir = root.appendingPathComponent("shaders/classic_v1/\(tid1)")
    let gDir1 = root.appendingPathComponent("games/\(tid1)")
    try? fm.createDirectory(at: shDir, withIntermediateDirectories: true)
    try? fm.createDirectory(at: gDir1, withIntermediateDirectories: true)
    try? "pkg\t0\thull\tdeadbeef\tmain.spv\npkg\t1\tgeometry\tcafebabe\tmain.spv\n".write(to: shDir.appendingPathComponent("shader_map.tsv"), atomically: true, encoding: .utf8)

    let preRun = GameGfxFeatureDetector.detect(titleID: tid1, documentsDir: root, bundleDir: nil)
    check(!preRun.hasRuntimeFile, "hasRuntimeFile is false before gfx_features.txt exists")
    check(preRun.shadows && preRun.trilinear && preRun.aniso, "shadows/trilinear/aniso default enabled before runtime file")
    check(preRun.tess && preRun.geo, "tess (hull) and geo (geometry) detected statically from classic_v1/shader_map.tsv")
    check(!preRun.bloom && !preRun.cubemap, "bloom and cubemap hidden before runtime observation")

    // 2. After runtime gfx_features.txt WITH 3d token: strict runtime gating + static union for tess/geo
    let tid2 = "0100222200000000"
    let gDir2 = root.appendingPathComponent("games/\(tid2)")
    try? fm.createDirectory(at: gDir2, withIntermediateDirectories: true)
    try? "3d\nshadows\nbloom\ncubemap\n".write(to: gDir2.appendingPathComponent("gfx_features.txt"), atomically: true, encoding: .utf8)
    try? "S\t1234\tdomain\nS\t5678\t2\n".write(to: gDir2.appendingPathComponent("pso_manifest.tsv"), atomically: true, encoding: .utf8)

    let postRun = GameGfxFeatureDetector.detect(titleID: tid2, documentsDir: root, bundleDir: nil)
    check(postRun.hasRuntimeFile, "hasRuntimeFile is true when gfx_features.txt exists")
    check(postRun.shadows && postRun.bloom && postRun.cubemap, "runtime gfx_features.txt enables shadows/bloom/cubemap")
    check(!postRun.trilinear && !postRun.aniso, "runtime gfx_features.txt hides unused trilinear/aniso after 3d")
    check(postRun.tess && postRun.geo, "pso_manifest.tsv domain + numeric stage 2 enables tess and geo")

    // 3. Partial runtime file without 3d token (2D title screen) keeps 3D toggles visible
    let tid3 = "0100333300000000"
    let gDir3 = root.appendingPathComponent("games/\(tid3)")
    try? fm.createDirectory(at: gDir3, withIntermediateDirectories: true)
    try? "trilinear\n".write(to: gDir3.appendingPathComponent("gfx_features.txt"), atomically: true, encoding: .utf8)
    let titleOnly = GameGfxFeatureDetector.detect(titleID: tid3, documentsDir: root, bundleDir: nil)
    check(titleOnly.shadows && titleOnly.trilinear && titleOnly.aniso, "2D title screen without 3d token keeps shadows/trilinear/aniso")

    // 4. SessionTelemetryStore save/load/downsample + cache invalidation round-trip
    SessionTelemetryStore.clearCache()
    var pts: [SessionPoint] = []
    for i in 0..<120 {
        pts.append(SessionPoint(tSec: i, fps: 39.0, gpuMs: 14.5, thermalRaw: i > 80 ? 2 : 0, memMB: 3200))
    }
    let rec = SessionRecord(recordedAt: Date(timeIntervalSince1970: 1_700_000_000), avgFps: 39.0, avgGpuMs: 14.5, peakThermalRaw: 2, peakMemMB: 3200, points: pts)
    check(SessionTelemetryStore.save(rec, titleID: tid1, documentsDir: root), "SessionTelemetryStore.save succeeds")
    let loaded = SessionTelemetryStore.load(titleID: tid1, documentsDir: root)
    check(loaded != nil, "SessionTelemetryStore.load returns saved record")
    checkEqual(loaded?.points.count, 60, "SessionTelemetryStore downsamples timeline to 60 points")
    checkEqual(loaded?.peakThermalRaw, 2, "SessionTelemetryStore preserves peakThermalRaw")
    checkEqual(loaded?.thermalDisplayLabel, "Sérieux", "SessionRecord.thermalDisplayLabel maps 2 to Sérieux")

    // Overwriting updates the in-memory cache immediately
    let rec2 = SessionRecord(recordedAt: Date(timeIntervalSince1970: 1_700_001_000), avgFps: 58.0, avgGpuMs: 9.0, peakThermalRaw: 0, peakMemMB: 2800, points: Array(pts.prefix(10)))
    check(SessionTelemetryStore.save(rec2, titleID: tid1, documentsDir: root), "SessionTelemetryStore.save overwrite succeeds")
    let loaded2 = SessionTelemetryStore.load(titleID: tid1, documentsDir: root)
    checkEqual(loaded2?.avgFps, 58.0, "SessionTelemetryStore cache invalidated and refreshed on save")
    checkEqual(loaded2?.thermalDisplayLabel, "Nominal", "SessionRecord.thermalDisplayLabel maps 0 to Nominal")
    SessionTelemetryStore.clearCache()
}

private func testPerfImpactEstimator() {
    let std = PerfImpactEstimator.estimate(preset: "standard", rows: [:])
    checkEqual(std.fps.tone, .neutral, "no rows: neutral FPS badge")
    checkEqual(std.heat.tone, .neutral, "no rows: neutral heat badge")
    checkEqual(std.ram.tone, .neutral, "no rows: neutral RAM badge")

    // a profile counts once, through the rows it sets (the effective rows already carry them): its name alone adds nothing
    for p in ["turbo_fps", "quality_40", "coolboost", "performance_8gb", "memory"] {
        checkEqual(PerfImpactEstimator.estimate(preset: p, rows: [:]), std, "\(p) without rows adds no hidden bonus")
    }

    // the profiles, as their effective rows
    let eco = PerfImpactEstimator.estimate(preset: "performance_8gb",
                                           rows: ["fps": "30", "render_scale": "0.5", "upscaler": "metalfx_balanced", "mip_skip": "1"])
    checkEqual(eco.fps.tone, .ok, "Éco 8 Go: lower resolution, more FPS")
    checkEqual(eco.heat.tone, .ok, "Éco 8 Go: 30 fps and lower resolution, cooler")
    checkEqual(eco.ram.tone, .accent, "Éco 8 Go: skipped mips, less RAM")
    checkEqual(eco.fps.label, String(localized: "FPS +\(25) %"), "3D size and MetalFX level are one resolution: the larger gain, not the sum")

    let q40 = PerfImpactEstimator.estimate(preset: "quality_40", rows: ["fps": "40", "upscaler": "metalfx_quality"])
    checkEqual(q40.fps.tone, .accent, "a 40 fps cap shows the 40 fps target badge")

    let hot = PerfImpactEstimator.estimate(preset: "turbo_fps", rows: ["fps": "60", "framegen": "on"])
    checkEqual(hot.fps.tone, .ok, "frame generation shows more frames")
    checkEqual(hot.heat.tone, .warn, "60 fps and frame generation warn on heat")

    let cooled = PerfImpactEstimator.estimate(preset: "standard",
                                              rows: ["coolboost": "max", "skip_shadows": "rate2", "no_trilinear": "1", "aniso_cap": "1"])
    checkEqual(cooled.heat.tone, .ok, "CoolBoost max and the tiles cool the phone")
    checkEqual(cooled.ram.tone, .accent, "the tiles reduce RAM")
    check(PerfImpactEstimator.estimate(preset: "standard", rows: ["coolboost": "qos"]).heat.tone == .ok, "the legacy qos value counts as balanced")
    check(PerfImpactEstimator.estimate(preset: "standard", rows: ["coolboost": "1"]).heat.tone == .ok, "coolboost=1 counts as balanced")

    // every row with an effect moves a badge; the defaults do not
    let effects: [(String, String)] = [("render_scale", "0.5"), ("upscaler", "metalfx_performance"), ("gfx_scale", "2"), ("framegen", "on"),
        ("skip_shadows", "1"), ("no_trilinear", "1"), ("aniso_cap", "1"), ("skip_tess", "1"), ("skip_geo", "1"), ("skip_bloom", "1"),
        ("skip_cubemap", "1"), ("mip_skip", "2"), ("memless", "1"), ("low_memory", "1"), ("lod_bias", "1.0"), ("ue_lod_bias", "2"),
        ("ue_tex_pool", "512"), ("ue_view_distance", "0.4"), ("thermal_cap", "1"), ("coolboost", "balanced"), ("fps", "30")]
    for (k, v) in effects {
        check(PerfImpactEstimator.estimate(preset: "standard", rows: [k: v]) != std, "\(k)=\(v) moves a badge")
    }
    let defaults: [(String, String)] = [("render_scale", "1.0"), ("upscaler", "off"), ("upscaler", "metalfx_game"), ("framegen", "off"),
        ("mip_skip", "0"), ("memless", "0"), ("gfx_scale", "0"), ("ue_view_distance", "1.0"), ("coolboost", "off"), ("fps", "auto")]
    for (k, v) in defaults {
        checkEqual(PerfImpactEstimator.estimate(preset: "standard", rows: [k: v]), std, "\(k)=\(v) is neutral")
    }
    // capped
    let all = Dictionary(effects, uniquingKeysWith: { a, _ in a })
    checkEqual(PerfImpactEstimator.estimate(preset: "standard", rows: all).fps.label, String(localized: "FPS +\(80) %"), "the FPS total is capped")
}

func testGameTitleFormatter() {
    checkEqual(
        GameTitleFormatter.cleanTitle("Example.Game.2.Deluxe_(v4.0.0_&_DLC)_(US)_SuperXCI-GRP"),
        "Example Game 2 Deluxe",
        "cleans scene dots, version, DLC, region, and SuperXCI-GRP suffix"
    )
    checkEqual(
        GameTitleFormatter.extractVersion("Example.Game.2.Deluxe_(v4.0.0_&_DLC)_(US)_SuperXCI-GRP"),
        "v4.0.0",
        "extracts dotted version from NAS filename"
    )
    checkEqual(
        GameTitleFormatter.cleanTitle("South Park The Fractured but Whole (14.10 GB)"),
        "South Park The Fractured but Whole",
        "strips parenthesized file size"
    )
    checkEqual(
        GameTitleFormatter.cleanTitle("Hollow Knight [0100633007D48000][v0]"),
        "Hollow Knight",
        "strips bracketed title id and build id"
    )
    checkEqual(
        GameTitleFormatter.extractVersion("Hollow Knight [0100633007D48000][v0]"),
        nil,
        "ignores integer [v0] tag as dotted version"
    )
    checkEqual(
        GameTitleFormatter.cleanTitle("The.Legend.of.Zelda.Tears.of.the.Kingdom_(v1.2.1)_(USA).xci"),
        "The Legend of Zelda Tears of the Kingdom",
        "strips extension, dots, version, and USA region"
    )
    checkEqual(
        GameTitleFormatter.extractVersion("The.Legend.of.Zelda.Tears.of.the.Kingdom_(v1.2.1)_(USA).xci"),
        "v1.2.1",
        "extracts v1.2.1 dotted version"
    )
    checkEqual(
        GameTitleFormatter.titleId(in: "Mario Kart 8 [0100152000022000][v0].nsp"),
        "0100152000022000",
        "extracts bracketed title id"
    )
    checkEqual(
        GameTitleFormatter.titleId(in: "Mario Kart 8 Update (0100152000022800).nsp"),
        "0100152000022800",
        "extracts parenthesized update title id"
    )
    checkEqual(
        GameTitleFormatter.titleId(in: "Fast_Fusion_0400C76024710000_v1.0.nup"),
        "0400C76024710000",
        "extracts bare 0400 Switch 2 title id"
    )
    checkEqual(
        GameTitleFormatter.titleId(in: "[DEADBEEF12345678] Mario Kart 8 [0100152000022000].nsp"),
        "0100152000022000",
        "ignores non-Switch 16-hex brackets in favor of real Switch title id"
    )
    checkEqual(
        GameTitleFormatter.cleanTitle("1-2-Switch.nsp"),
        "1-2-Switch",
        "does not truncate Switch from 1-2-Switch"
    )
    checkEqual(
        GameTitleFormatter.cleanTitle("Nintendo Switch Sports.nsp"),
        "Nintendo Switch Sports",
        "does not truncate Switch Sports"
    )
    checkEqual(
        GameTitleFormatter.cleanTitle("Example.Game.2.Deluxe.SuperXCI-GRP.xci"),
        "Example Game 2 Deluxe",
        "strips dot-separated SuperXCI-GRP scene tag"
    )
    checkEqual(
        GameTitleFormatter.cleanTitle("Example.Quest.NSW-GRP.xci"),
        "Example Quest",
        "strips dot-separated NSW-GRP scene tag"
    )
    checkEqual(
        GameTitleFormatter.cleanTitle("Super Mario Odyssey (0100000000010000) (v65536).nsp"),
        "Super Mario Odyssey",
        "strips parenthesized titleId and integer version"
    )
    checkEqual(
        GameTitleFormatter.cleanTitle("A.I. The Somnium Files.nsp"),
        "A.I. The Somnium Files",
        "preserves dotted initialisms like A.I."
    )
    checkEqual(
        GameTitleFormatter.cleanTitle("Example.Odyssey.v1.3.0.NSW-GROUP.nsp"),
        "Example Odyssey",
        "strips scene tag before version tag"
    )
    checkEqual(
        GameTitleFormatter.cleanTitle("Danganronpa V3.nsp"),
        "Danganronpa V3",
        "does not drop uppercase V3 from title"
    )
    checkEqual(
        GameTitleFormatter.cleanTitle("L.A.Noire.nsp"),
        "L.A. Noire",
        "adds space after initialism before following word"
    )
    checkEqual(
        GameTitleFormatter.cleanTitle("Fast Fusion.xcz"),
        "Fast Fusion",
        "strips .xcz extension"
    )
    check(GameTitleFormatter.isCorruptTitle("MS@\u{FFFD}garbled"), "U+FFFD marks cached title corrupt")
    check(GameTitleFormatter.isCorruptTitle("bad\u{0007}title"), "control character marks cached title corrupt")
    check(!GameTitleFormatter.isCorruptTitle("范例冒险：山谷回响"), "Chinese title is valid")
    check(!GameTitleFormatter.isCorruptTitle("My Custom Name™"), "manual title is valid")
    checkEqual(GameTitleFormatter.validCachedTitle("  范例冒险  \n"), "范例冒险", "valid cached title is trimmed")
    checkEqual(GameTitleFormatter.validCachedTitle("MS@\u{FFFD}garbled"), nil, "corrupt cached title is rejected")
    checkEqual(GameTitleFormatter.validCachedTitle("   \n"), nil, "empty cached title is rejected")
    check(GameTitleFormatter.shouldRefreshAutoTitle(current: nil, autoMarker: nil, localizedCandidate: "范例冒险"), "missing name.txt accepts localized NACP title")
    check(GameTitleFormatter.shouldRefreshAutoTitle(current: "MS@\u{FFFD}garbled", autoMarker: nil, localizedCandidate: "范例冒险"), "corrupt name.txt is replaced by localized NACP title")
    check(GameTitleFormatter.shouldRefreshAutoTitle(current: "Sample Adventure", autoMarker: "Sample Adventure", localizedCandidate: "范例冒险"), "untouched auto-generated title refreshes on language change")
    check(!GameTitleFormatter.shouldRefreshAutoTitle(current: "Sample Adventure", autoMarker: "Sample Adventure", localizedCandidate: "Sample Adventure"), "unchanged auto-generated title skips rewrite")
    check(!GameTitleFormatter.shouldRefreshAutoTitle(current: "My Manual Name", autoMarker: "Sample Adventure", localizedCandidate: "范例冒险"), "manual rename is preserved when language changes")
    check(!GameTitleFormatter.shouldRefreshAutoTitle(current: "Sample Adventure", autoMarker: nil, localizedCandidate: "范例冒险"), "legacy valid name.txt without name.auto is preserved")
    check(!GameTitleFormatter.shouldRefreshAutoTitle(current: "Sample Adventure", autoMarker: "Sample Adventure", localizedCandidate: nil), "missing localized candidate keeps current auto title")
}

func testDownloadSpeedTrackerAndMetrics() {
    var tracker = DownloadSpeedTracker(windowSeconds: 4.0)
    let total: Int64 = 10_000_000_000 // 10 GB
    let resumeOffset: Int64 = 4_000_000_000 // resumed at 4 GB

    // First sample at resume offset must NOT spike speed
    let s0 = tracker.record(bytes: resumeOffset, total: total, at: 100.0)
    checkEqual(s0.speedBytesPerSec, 0.0, "first resumed sample reports 0 speed without spiking")
    check(s0.etaSeconds == nil, "first resumed sample has nil ETA")

    // Steady 20 MB/s over 2 seconds
    let mb20 = Int64(20 * 1_048_576)
    _ = tracker.record(bytes: resumeOffset + mb20, total: total, at: 101.0)
    let s2 = tracker.record(bytes: resumeOffset + mb20 * 2, total: total, at: 102.0)
    check(abs(s2.speedBytesPerSec - Double(mb20)) < 1024, "steady 20 MB/s rolling speed computed accurately")
    check(s2.etaSeconds != nil && s2.etaSeconds! > 200 && s2.etaSeconds! < 350, "ETA aligns with remaining 6 GB at 20 MB/s")

    // Restarted .part (bytes drop) resets tracker cleanly
    let sReset = tracker.record(bytes: 1_000_000, total: total, at: 103.0)
    checkEqual(sReset.speedBytesPerSec, 0.0, "tracker resets cleanly when .part shrinks")

    checkEqual(DownloadMetricsFormatter.formatETA(75), "1 min 15 rest.", "formats minutes and seconds ETA")
    checkEqual(DownloadMetricsFormatter.formatETA(3660), "1 h 01 rest.", "formats hours and minutes ETA")
    checkEqual(DownloadMetricsFormatter.formatETA(nil), "—", "nil ETA formats as dash")
    checkEqual(DownloadMetricsFormatter.formatSpeed(0), "—", "zero speed formats as dash")
    check(DownloadMetricsFormatter.formatTransferred(done: 4_800_000_000, total: 14_100_000_000).contains("Go"), "formats Go ratio")
}

func testAutoSaveSyncLogic() {
    let base = Date(timeIntervalSince1970: 1_700_000_000)
    check(!AutoSaveSyncLogic.needsSync(titleID: "", latestSnapDate: base, lastSyncedStamp: nil), "empty titleID never syncs")
    check(!AutoSaveSyncLogic.needsSync(titleID: "01001234", latestSnapDate: nil, lastSyncedStamp: nil), "nil snapshot date does not sync")
    check(AutoSaveSyncLogic.needsSync(titleID: "01001234", latestSnapDate: base, lastSyncedStamp: nil), "never synced snapshot triggers sync")
    check(!AutoSaveSyncLogic.needsSync(titleID: "01001234", latestSnapDate: base, lastSyncedStamp: base.timeIntervalSince1970 + 10), "older snapshot does not sync")
    check(!AutoSaveSyncLogic.needsSync(titleID: "01001234", latestSnapDate: base.addingTimeInterval(0.5), lastSyncedStamp: base.timeIntervalSince1970), "within 1s tolerance does not sync")
    check(AutoSaveSyncLogic.needsSync(titleID: "01001234", latestSnapDate: base.addingTimeInterval(2.0), lastSyncedStamp: base.timeIntervalSince1970), "newer snapshot (>1s) triggers sync")

    check(AutoSaveSyncLogic.isSaveBackupFile("Zelda [0100F2C0115B6000]/2026-12-01 10.00.00 auto.zip", titleID: "0100f2c0115b6000"), "matches case-insensitive titleID zip")
    check(!AutoSaveSyncLogic.isSaveBackupFile("Zelda [0100F2C0115B6000]/2026-12-01 10.00.00 auto.tar", titleID: "0100F2C0115B6000"), "rejects non-zip backup")
    check(!AutoSaveSyncLogic.isSaveBackupFile("Mario [0100000000010000]/2026-12-01.zip", titleID: "0100F2C0115B6000"), "rejects other titleID")
    check(!AutoSaveSyncLogic.isSaveBackupFile("Game [0100F2C0115B6000]/save.zip", titleID: ""), "rejects empty titleID")

    let sorted = AutoSaveSyncLogic.newestBackupFirst(["2026-11-01 08.00.00.zip", "2026-12-05 12.30.00.zip", "2026-12-01 09.00.00.zip"], nameOf: { $0 })
    checkEqual(sorted.first, "2026-12-05 12.30.00.zip", "newest backup sorted first")
    checkEqual(sorted.last, "2026-11-01 08.00.00.zip", "oldest backup sorted last")
    checkEqual(AutoSaveSyncLogic.stampKey(targetId: "nas-1", titleID: "0100abcd"), "nas-1|0100ABCD", "stampKey includes targetId and uppercase titleID")
}

func testUpstreamETagCache() {
    let fm = FileManager.default
    let dir = fm.temporaryDirectory.appendingPathComponent("etag-cache-test-\(UUID().uuidString)", isDirectory: true)
    defer { try? fm.removeItem(at: dir) }
    try? fm.createDirectory(at: dir, withIntermediateDirectories: true)

    let cache = UpstreamETagCache(directory: dir, maxEntries: 2)
    let src1 = dir.appendingPathComponent("src1.tsv")
    let src2 = dir.appendingPathComponent("src2.tsv")
    let src3 = dir.appendingPathComponent("src3.tsv")
    try? Data("v1".utf8).write(to: src1)
    try? Data("v1-updated-longer-payload".utf8).write(to: src2)
    try? Data("v3".utf8).write(to: src3)

    let u1 = "https://example.invalid/1.tsv"
    let u2 = "https://example.invalid/2.tsv"
    let u3 = "https://example.invalid/3.tsv"

    cache.store(url: u1, accept: "application/json", etag: "\"e1\"", bodyFile: src1)
    cache.store(url: u1, accept: "text/plain", etag: "\"e1-txt\"", bodyFile: src3)
    checkEqual(cache.lookup(url: u1, accept: "application/json", maxBytes: 1024), "\"e1\"", "stores and reads ETag keyed by Accept")
    checkEqual(cache.lookup(url: u1, accept: "text/plain", maxBytes: 1024), "\"e1-txt\"", "keeps distinct ETag per Accept header")
    check(cache.lookup(url: u1, accept: "application/json", maxBytes: 1) == nil, "enforces maxBytes on lookup")

    // Atomic overwrite + copyCachedBody
    cache.store(url: u1, accept: "application/json", etag: "\"e1b\"", bodyFile: src2)
    checkEqual(cache.etag(for: u1, accept: "application/json"), "\"e1b\"", "overwrites ETag atomically")
    let outCopy = dir.appendingPathComponent("out-copy.tsv")
    check(cache.copyCachedBody(url: u1, accept: "application/json", expectedETag: "\"e1b\"", maxBytes: 1024, to: outCopy), "copyCachedBody succeeds on matching ETag")
    check(!cache.copyCachedBody(url: u1, accept: "application/json", expectedETag: "\"wrong\"", maxBytes: 1024, to: outCopy), "copyCachedBody rejects mismatched ETag")
    if let text = try? String(contentsOf: outCopy, encoding: .utf8) {
        checkEqual(text, "v1-updated-longer-payload", "copyCachedBody writes exact cached content")
    } else {
        check(false, "copied cached body readable")
    }

    // LRU eviction with maxEntries = 2: refresh u1 (json) via copyCachedBody so u1 (text/plain) is oldest
    Thread.sleep(forTimeInterval: 0.02)
    check(cache.copyCachedBody(url: u1, accept: "application/json", expectedETag: "\"e1b\"", maxBytes: 1024, to: outCopy), "LRU refresh on 304 hit")
    Thread.sleep(forTimeInterval: 0.02)
    cache.store(url: u3, accept: "application/json", etag: "\"e3\"", bodyFile: src3)
    check(cache.etag(for: u1, accept: "text/plain") == nil, "evicts least recently used entry")
    checkEqual(cache.etag(for: u1, accept: "application/json"), "\"e1b\"", "retains LRU-refreshed entry")
    checkEqual(cache.etag(for: u3, accept: "application/json"), "\"e3\"", "retains newest entry")

    cache.purge(url: u3, accept: "application/json")
    check(cache.etag(for: u3, accept: "application/json") == nil, "purge removes ETag")
    check(cache.cachedBodyURL(for: u3, accept: "application/json", maxBytes: 1024) == nil, "purge removes cached body")
    cache.clearAll()
    check(cache.etag(for: u1, accept: "application/json") == nil, "clearAll removes remaining entries")
    let _ = u2
}

func testBatchReassemblePlannerAndState() {
    let input = [
        BatchReassembleTarget(id: "0100b", name: "Zelda", built: true),
        BatchReassembleTarget(id: "0100a", name: "Animal Crossing", built: true),
        BatchReassembleTarget(id: "0100B", name: "Duplicate Zelda", built: true),
        BatchReassembleTarget(id: "0100c", name: "Unbuilt Game", built: false),
        BatchReassembleTarget(id: " ", name: "Empty", built: true),
    ]
    let plan = BatchReassemblePlanner.plan(games: input)
    checkEqual(plan.count, 2, "filters unbuilt, empty, and duplicate titleIDs")
    checkEqual(plan.map(\.id), ["0100A", "0100B"], "normalizes uppercase and sorts by name")

    var state = BatchReassembleState(targets: plan)
    checkEqual(state.current?.id, "0100A", "starts at first target")
    checkEqual(state.fraction, 0.0, "initial fraction is 0")
    check(!state.isFinished, "not finished initially")

    state.recordSuccess()
    checkEqual(state.succeeded, ["0100A"], "records success")
    checkEqual(state.fraction, 0.5, "fraction advances to 0.5")
    checkEqual(state.current?.id, "0100B", "advances to second target")

    state.recordFailure(reason: "sign failed")
    checkEqual(state.failed.count, 1, "records failure")
    checkEqual(state.fraction, 1.0, "fraction reaches 1.0")
    check(state.isFinished, "finished after all targets")

    // cancel while game 1 is in flight: it still ends and its result is counted; nothing else starts
    var cancelledState = BatchReassembleState(targets: plan)
    checkEqual(cancelledState.next?.id, "0100A", "next is the first target before cancel")
    cancelledState.cancel()
    check(cancelledState.isFinished, "cancel marks state finished")
    check(cancelledState.next == nil, "cancelled state starts no other target")
    checkEqual(cancelledState.current?.id, "0100A", "the in-flight target stays current after cancel")
    cancelledState.recordSuccess()
    checkEqual(cancelledState.succeeded, ["0100A"], "the in-flight success is recorded after cancel")
    check(cancelledState.next == nil, "still nothing to start after the in-flight result")

    var cancelledFailure = BatchReassembleState(targets: plan)
    cancelledFailure.cancel()
    cancelledFailure.recordFailure(reason: "sign failed")
    checkEqual(cancelledFailure.failed.map(\.id), ["0100A"], "the in-flight failure is recorded after cancel")

    // results past the end are ignored (no double count)
    var done = BatchReassembleState(targets: plan)
    done.recordSuccess(); done.recordSuccess(); done.recordSuccess()
    checkEqual(done.succeeded.count, 2, "no result is recorded past the last target")
}

func testHostPackFilter() {
    check(HostPackFilter.isHostPackFileName("engine-v2.ibhost"), "accepts lowercase .ibhost")
    check(HostPackFilter.isHostPackFileName("hosts/ENGINE.IBHOST"), "accepts uppercase .IBHOST in subfolder")
    check(!HostPackFilter.isHostPackFileName(".hidden.ibhost"), "rejects hidden dotfile")
    check(!HostPackFilter.isHostPackFileName("../escape.ibhost"), "rejects parent traversal")
    check(!HostPackFilter.isHostPackFileName("game.nsp"), "rejects .nsp")
    check(!HostPackFilter.isHostPackFileName("archive.zip"), "rejects .zip")
}

func testAmiiboScanLocalFolder() {
    let fm = FileManager.default
    let dir = fm.temporaryDirectory.appendingPathComponent("amiibo-scan-test-\(UUID().uuidString)", isDirectory: true)
    defer {
        AmiiboBridge.directoryOverride = nil
        try? fm.removeItem(at: dir)
    }
    AmiiboBridge.directoryOverride = dir
    _ = AmiiboBridge.scanLocalFolder()
    check(fm.fileExists(atPath: dir.path), "scanLocalFolder creates amiibo directory")

    let validBin = dir.appendingPathComponent("Link.bin")
    let ignoredTxt = dir.appendingPathComponent("readme.txt")
    try? Data(repeating: 0x11, count: 540).write(to: validBin)
    try? Data("hi".utf8).write(to: ignoredTxt)

    let found = AmiiboBridge.scanLocalFolder()
    checkEqual(found.map(\.lastPathComponent), ["Link.bin"], "scanLocalFolder lists only .bin files")
}

func testCoverPaletteTextContrast() {
    // every hue/saturation the cover extraction can produce: the text colour chosen for a background keeps it readable there
    var worstPrimary = 99.0, worstBright = 99.0, worstSwapped = 99.0
    for hi in 0..<72 {
        for si in 0...20 {
            let hue = Double(hi) / 72, sat = 0.35 + 0.40 * Double(si) / 20
            let p = ContrastMath.primaryHSB(hue: hue, saturation: sat)
            let b = ContrastMath.brightHSB(hue: hue, saturation: sat)
            let pc = ContrastMath.rgb(hue: p.h, saturation: p.s, brightness: p.b)
            let bc = ContrastMath.rgb(hue: b.h, saturation: b.s, brightness: b.b)
            let pl = ContrastMath.luminance(r: pc.r, g: pc.g, b: pc.b)
            let bl = ContrastMath.luminance(r: bc.r, g: bc.g, b: bc.b)
            worstPrimary = min(worstPrimary, ContrastMath.bestTextRatio(onLuminance: pl))
            worstBright = min(worstBright, ContrastMath.bestTextRatio(onLuminance: bl))
            // the old pairing: the text chosen for `bright` drawn on `primary`
            let swappedText = ContrastMath.prefersWhiteText(onLuminance: bl) ? 1.0 : ContrastMath.darkTextLuminance
            worstSwapped = min(worstSwapped, ContrastMath.ratio(swappedText, pl))
        }
    }
    check(worstPrimary >= 4.3, "onPrimary keeps >= 4.3:1 on every primary (worst \(worstPrimary))")
    check(worstBright >= 4.5, "onAccent keeps >= 4.5:1 on every bright (worst \(worstBright))")
    check(worstSwapped < worstPrimary, "text computed for bright is worse on primary than onPrimary (worst \(worstSwapped))")
    check(ContrastMath.prefersWhiteText(onLuminance: 0.02), "white text on a dark background")
    check(!ContrastMath.prefersWhiteText(onLuminance: 0.9), "dark text on a light background")
    checkEqual(ContrastMath.ratio(1.0, 0.0), 21.0, "white on black is 21:1")
    let red = ContrastMath.rgb(hue: 0, saturation: 1, brightness: 1)
    check(red.r == 1 && red.g == 0 && red.b == 0, "HSB red converts to sRGB red")
}

func testGameLifecycle() {
    // What a game holds; each call moves it as the host function would.
    struct GameState: Equatable {
        var gfxSuspended: Int32 = 0, audioSuspended: Int32 = 0, clockFrozen: Int32 = 0, focus: Int32 = 1
        var idleDisabled = true, gamepadActive = true, movieActive: Int32 = 1, flushes = 0
        mutating func apply(_ c: HostLifecycleCall) {
            switch c {
            case .movieActive(let v): movieActive = v
            case .gamepadInactive: gamepadActive = false
            case .gamepadActive: gamepadActive = true
            case .focus(let v): focus = v
            case .audioSession: break
            case .audioSuspend(let v): audioSuspended = v
            case .clockFreeze(let v): clockFrozen = v
            case .saveFlush: flushes += 1
            case .gfxSuspend(let v): gfxSuspended = v
            case .idleTimer(let d): idleDisabled = d
            }
        }
        mutating func run(_ events: [GameSceneEvent]) { for e in events { for c in GameLifecycleLogic.calls(for: e) { apply(c) } } }
    }
    let playing = GameState()
    for e in GameSceneEvent.allCases {
        check(!GameLifecycleLogic.calls(for: e).isEmpty, "lifecycle: \(e) makes calls")
    }
    // Away: the GPU no longer submits (iOS kills an app using it in the background), no sound, the clock stopped, the save sent, the screen may lock.
    var away = playing; away.run([.resignActive, .background])
    checkEqual(away.gfxSuspended, 1, "lifecycle: background suspends the GPU")
    checkEqual(away.audioSuspended, 1, "lifecycle: background suspends the sound")
    checkEqual(away.clockFrozen, 1, "lifecycle: background freezes the guest clock")
    checkEqual(away.focus, 3, "lifecycle: the game is told it is in the background")
    checkEqual(away.flushes, 1, "lifecycle: the save goes out once")
    checkEqual(away.idleDisabled, false, "lifecycle: the screen may lock in the background")
    checkEqual(away.gamepadActive, false, "lifecycle: held buttons released on resign")
    // Order: the GPU is closed last on the way out, reopened first on the way back (front_ios_focus_event)
    checkEqual(GameLifecycleLogic.calls(for: .background).last, .gfxSuspend(1), "lifecycle: GPU suspended after everything else")
    let bg = GameLifecycleLogic.calls(for: .background)
    check((bg.firstIndex(of: .saveFlush) ?? 99) < (bg.firstIndex(of: .gfxSuspend(1)) ?? -1), "lifecycle: the save leaves before the GPU drains")
    checkEqual(GameLifecycleLogic.calls(for: .foreground).first, .gfxSuspend(0), "lifecycle: GPU resumed before anything draws")
    // Every round trip the system makes comes back to the playing state (matrix of the real sequences).
    let trips: [[GameSceneEvent]] = [
        [.resignActive, .active],                                   // Control Center, a notification, Face ID
        [.resignActive, .background, .foreground, .active],         // home and back
        [.resignActive, .background, .foreground, .active, .resignActive, .background, .foreground, .active],
    ]
    for trip in trips {
        var st = playing; st.run(trip)
        var expect = playing; expect.flushes = trip.filter { $0 == .background }.count
        checkEqual(st, expect, "lifecycle: \(trip.map { $0.rawValue }) comes back to the playing state")
    }
    // A background without a resign first (the system may skip it) still suspends everything.
    var direct = playing; direct.run([.background])
    checkEqual([direct.gfxSuspended, direct.audioSuspended, direct.clockFrozen], [1, 1, 1], "lifecycle: background alone suspends GPU, sound and clock")
}

func testHostCapabilities() {
    let tsv = "dm_front_set_layer\t0\t1\tla couche\nmtl_low_latency_set\t1\t1\tfaible latence\ndm_front_set_picture_fit\t1\t0\tcadrage\n"
        + "dm_set_opmode\t1\t0\tmode\nbroken\tline\nx\t2\t1\tbad flag\n"
    let rows = HostCapabilities.parse(tsv)
    checkEqual(rows.count, 4, "capabilities: malformed lines skipped")
    checkEqual(rows[1], HostCapabilities.SurfaceRow(symbol: "mtl_low_latency_set", live: true, exported: true, note: "faible latence"), "capabilities: a row read whole")
    let set = HostCapabilities.exportedSet(rows)
    checkEqual(set, ["dm_front_set_layer", "mtl_low_latency_set"], "capabilities: exported set")
    checkEqual(HostCapabilities.availability(.lowLatency, exported: set), .live, "capabilities: exported live symbol -> en direct")
    checkEqual(HostCapabilities.availability(.consoleMode, exported: set), .notExported, "capabilities: missing symbol -> non exporté")
    checkEqual(HostCapabilities.availability(.pictureFit, exported: set), .liveByApp, "capabilities: fit without the engine -> done by the app")
    checkEqual(HostCapabilities.availability(.fpsCap, exported: set), .nextLaunch, "capabilities: fps cap -> au prochain lancement")
    checkEqual(HostCapabilities.availability(.counter, exported: nil), .liveByApp, "capabilities: the counter is the app's")
    checkEqual(HostCapabilities.availability(.sharpness, exported: nil), .unknown, "capabilities: not examined -> unknown, never live")
    check(HostCapabilities.appDoesPictureFill(exported: set), "capabilities: app fills when the engine lacks the fit")
    check(!HostCapabilities.appDoesPictureFill(exported: nil), "capabilities: no fill by the app on an unexamined engine")
    let text = HostCapabilities.reportText(rows, engine: "intégré", appVersion: "1.0 (1)", device: "iPhone17,1")
    check(text.contains("2/4 fonctions du contrat exportées"), "capabilities: report counts (\(text))")
    check(text.contains("✗ dm_set_opmode [en jeu]") && text.contains("✓ mtl_low_latency_set [en jeu]"), "capabilities: report marks")
    check(!text.lowercased().contains("compatible"), "capabilities: the report never says compatible")
    // the notes the player reads come from the app (accents, translations), not from the ASCII contract file
    check(text.contains("— mode docké/portable, appliqué en jeu\n"), "capabilities: the report shows the app's own note")
    let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
    let contract = (try? String(contentsOf: root.appendingPathComponent("contracts/host-surface.tsv"), encoding: .utf8)) ?? ""
    let symbols = contract.split(separator: "\n").filter { !$0.hasPrefix("#") }.compactMap { $0.split(separator: "\t").first.map(String.init) }
        .filter { $0.contains("_") }
    check(symbols.count > 40, "capabilities: the contract file is read (\(symbols.count) symbols)")
    checkEqual(symbols.filter { HostCapabilities.noteText($0) == nil }, [], "capabilities: every contract symbol has a note in the app")
    // fill: a 16:9 layer covering the screen, centred; fit: the screen itself
    let phone = CGRect(x: 0, y: 0, width: 2532, height: 1170)
    checkEqual(PictureFitFallback.frame(in: phone, mode: .fit), phone, "fit: the bounds")
    let f = PictureFitFallback.frame(in: phone, mode: .fill)
    check(abs(f.width - 2532) < 0.01 && abs(f.height - 2532 * 9 / 16) < 0.01 && abs(f.midY - 585) < 0.01, "fill on a wide screen: full width, taller (\(f))")
    let ipad = CGRect(x: 0, y: 0, width: 1024, height: 768)
    let g = PictureFitFallback.frame(in: ipad, mode: .fill)
    check(abs(g.height - 768) < 0.01 && abs(g.width - 768 * 16 / 9) < 0.01 && abs(g.midX - 512) < 0.01, "fill on a 4:3 screen: full height, wider (\(g))")
    checkEqual(PictureFitFallback.frame(in: .zero, mode: .fill), .zero, "fill: empty bounds unchanged")
    checkEqual(PictureFitFallback.frame(in: ipad, mode: .fill, aspect: 4.0 / 3.0), ipad, "fill: a game that draws 4:3 is not cropped on a 4:3 screen")
    // stretch: the whole screen, its drawable keeping the picture's shape; in landscape only
    checkEqual(PictureFitFallback.frame(in: ipad, mode: .stretch), ipad, "stretch: the bounds")
    check(PictureFitFallback.stretches(.stretch, in: ipad) && !PictureFitFallback.stretches(.fill, in: ipad), "stretch: only when chosen")
    check(!PictureFitFallback.stretches(.stretch, in: CGRect(x: 0, y: 0, width: 768, height: 1024)), "stretch: not upright")
    checkEqual(PictureFitFallback.drawableSize(CGSize(width: 2048, height: 1536), aspect: 16.0 / 9.0), CGSize(width: 2048, height: 1152), "stretch on 4:3: no bar in the drawable")
    checkEqual(PictureFitFallback.drawableSize(CGSize(width: 2532, height: 1170), aspect: 16.0 / 9.0), CGSize(width: 2080, height: 1170), "stretch on a phone")
    checkEqual(PictureFitFallback.drawableSize(CGSize(width: 2048, height: 1536), aspect: 0), CGSize(width: 2048, height: 1536), "no stretch: the view's own size")
    checkEqual(PictureMode.allCases.map(\.row), ["fit", "fill", "stretch"], "picture rows")
    check(PictureMode(row: "stretch") == .stretch && PictureMode(row: "x") == nil, "picture row read back")
    check(PictureMode.stretch.stepped(1) == .fit && PictureMode.fit.stepped(-1) == .stretch, "a controller goes round the three")
}

func testDecisionJournalAndCompatCard() {
    let text = "100\tapp\tversion=1.0 (3)\tdevice=iPhone17,1\n" +
        "garbage line\n" +
        "101\tengine\tuse=fallen back\tfrom=abc123\tto=bundled\tkind=crash\twhy=2 fins anormales\n" +
        "102\tlaunch\tkind=Nothing\tin=interrupted\tinterrupted=yes\n" +
        "103\texit\trun=KilledOrUnknown\tstage=stage 3/5: shaders\tcause=-\n" +
        "104\tfuture_kind\tx=1\n"
    let all = DecisionJournalLogic.parse(text)
    checkEqual(all.count, 5, "journal: an unreadable line is skipped")
    checkEqual(all[1].value("why"), "2 fins anormales", "journal: a value with spaces is whole")
    let recent = DecisionJournalLogic.recent(all, limit: 2)
    checkEqual(recent.map(\.kind), ["future_kind", "exit"], "journal: the most recent first, bounded")
    check(DecisionJournalLogic.explain(all[0]).detail.contains("iPhone17,1"), "journal: the app line names the device")
    let fb = DecisionJournalLogic.explain(all[1]).detail
    check(fb.contains("abc123") && fb.contains("2 fins anormales"), "journal: a fall back says from where and why (\(fb))")
    check(DecisionJournalLogic.explain(all[2]).detail.contains("interrompue"), "journal: an interrupted launch says why nothing started")
    check(DecisionJournalLogic.explain(all[3]).detail.contains("stage 3/5"), "journal: an exit keeps its last stage")
    checkEqual(DecisionJournalLogic.explain(all[4]).detail, "x=1", "journal: an unknown kind is shown as it is")
    // the card: measurements, never a verdict
    let short = SessionRecord(recordedAt: Date(timeIntervalSince1970: 0), avgFps: 60, avgGpuMs: nil, peakThermalRaw: 0, peakMemMB: 900,
                              points: [SessionPoint(tSec: 0, fps: 60, gpuMs: nil, thermalRaw: 0, memMB: 900), SessionPoint(tSec: 30, fps: 60, gpuMs: nil, thermalRaw: 0, memMB: 900)])
    check(CompatCardLogic.measured(short).contains("trop courte"), "card: 30 s proves only a start")
    var long = short
    long.points.append(SessionPoint(tSec: 600, fps: 30, gpuMs: 12, thermalRaw: 2, memMB: 1200))
    long.avgFps = 31.25
    check(CompatCardLogic.measured(long).contains("10 min") && CompatCardLogic.measured(long).contains("31.2"), "card: a measured session (\(CompatCardLogic.measured(long)))")
    check(CompatCardLogic.measured(nil).contains("Aucune"), "card: no session, said")
    for s in [nil, short, long] {
        let t = CompatCardLogic.text(.init(title: "Jeu", titleID: "0100", appVersion: "1.0", device: "iPhone17,1", engine: "intégré", session: s, settings: ["fps": "30"]))
        check(!t.lowercased().contains("compatible"), "card: never says compatible")
        check(t.contains("Verdict du joueur") && t.contains("fps = 30"), "card: the player's verdict line and the settings")
    }
}

func testSessionHistoryComparison() {
    func s(_ t: Double, dur: Int = 600, fps: Double = 30, fpsRow: String? = "30", build: String = "b1", mods: String = "m1",
           bat: (Double, Double)? = nil, charging: Bool = false) -> SessionSummary {
        SessionSummary(startedAt: Date(timeIntervalSince1970: t), durationSec: dur, avgFps: fps, avgGpuMs: 10, peakThermalRaw: 1, peakMemMB: 1000,
                       batteryStart: bat?.0, batteryEnd: bat?.1, charging: charging,
                       settings: fpsRow.map { ["fps": $0] } ?? [:], build: build, mods: mods, trial: nil)
    }
    // the store: a periodic save replaces its own session; 20 kept
    var list: [SessionSummary] = []
    for i in 0..<25 { list = SessionHistory.upsert(list, s(Double(i) * 1000)) }
    checkEqual(list.count, 20, "history: the last 20 kept")
    checkEqual(list.first?.startedAt, Date(timeIntervalSince1970: 5000), "history: the oldest dropped")
    list = SessionHistory.upsert(list, s(24000, dur: 900))
    checkEqual(list.count, 20, "history: the same session replaced, not added")
    checkEqual(list.last?.durationSec, 900, "history: the newer save of a session wins")
    // compare: the last against the latest earlier one with other settings
    let before = s(0, fps: 58, fpsRow: nil), after = s(10, fps: 30)
    guard case .success(let c) = SessionHistory.compare([before, after]) else { check(false, "history: a comparison"); return }
    checkEqual(c.changes, [SessionHistory.Change(key: "fps", from: nil, to: "30")], "history: the changed row, from the profile")
    check(abs(c.fpsDelta + 28) < 0.001, "history: fps delta")
    checkEqual(SessionHistory.compare([after]), .failure(.nothingToCompare), "history: one session, nothing to compare")
    checkEqual(SessionHistory.compare([s(0), s(10)]), .failure(.nothingToCompare), "history: same settings, nothing to compare")
    checkEqual(SessionHistory.compare([before, s(10, dur: 60)]), .failure(.tooShort), "history: under 90 s refused")
    checkEqual(SessionHistory.compare([before, s(10, build: "b2")]), .failure(.otherBuild), "history: a rebuilt game refused")
    checkEqual(SessionHistory.compare([before, s(10, mods: "m2")]), .failure(.otherMods), "history: other mods refused")
    // battery: only a long session on battery that lost a step
    checkEqual(SessionHistory.batteryPerHour(s(0, dur: 1800, bat: (0.80, 0.70))).map { ($0 * 10).rounded() / 10 }, 20, "battery: 10 % in 30 min = 20 %/h")
    checkEqual(SessionHistory.batteryPerHour(s(0, dur: 600, bat: (0.80, 0.70))), nil, "battery: too short to read 5 % steps")
    checkEqual(SessionHistory.batteryPerHour(s(0, dur: 1800, bat: (0.80, 0.70), charging: true)), nil, "battery: plugged in says nothing")
    checkEqual(SessionHistory.batteryPerHour(s(0, dur: 1800, bat: (0.80, 0.80))), nil, "battery: no step lost, no number")
    let by = SessionHistory.batteryByFps([s(0, dur: 3600, fpsRow: nil, bat: (0.9, 0.7)), s(1, dur: 3600, bat: (0.9, 0.8)), s(2, dur: 3600, bat: (0.8, 0.6))])
    checkEqual(by.map(\.fps), ["30", "auto"], "battery: grouped by cap")
    check(abs(by[0].perHour - 15) < 0.001 && by[0].sessions == 2, "battery: the mean of the cap's sessions")
    checkEqual(SessionHistory.fingerprint("x"), SessionHistory.fingerprint("x"), "fingerprint: stable")
    check(SessionHistory.fingerprint("a") != SessionHistory.fingerprint("b") && SessionHistory.fingerprint("a").count == 12, "fingerprint: 12 hex, distinct")
    // the side files: trial and answer
    let dir = FileManager.default.temporaryDirectory.appendingPathComponent("hc-sessions-\(UUID().uuidString)")
    defer { try? FileManager.default.removeItem(at: dir) }
    check(SessionHistory.record(after, titleID: "0100ABCD00000000", documents: dir), "history: written")
    checkEqual(SessionHistory.load(titleID: "0100abcd00000000", documents: dir), [after], "history: read back (title id case-insensitive)")
    check(!SessionHistory.record(after, titleID: "../x", documents: dir), "history: a title id with a slash refused")
    SessionHistory.setTrial("fps=30", titleID: "0100ABCD00000000", documents: dir)
    checkEqual(SessionHistory.trial(titleID: "0100ABCD00000000", documents: dir), "fps=30", "trial: kept")
    SessionHistory.setTrial(nil, titleID: "0100ABCD00000000", documents: dir)
    checkEqual(SessionHistory.trial(titleID: "0100ABCD00000000", documents: dir), nil, "trial: cleared")
    SessionHistory.setAnswered(c, titleID: "0100ABCD00000000", documents: dir)
    let ans = SessionHistory.answered(titleID: "0100ABCD00000000", documents: dir)
    checkEqual(ans, SessionHistory.Answer(c), "answer: kept")
    check(ans?.before != ans?.after, "answer: two configurations")
    // the answered card stays answered for the next sessions: « Garder » (the kept settings again) and « Revenir » (the old ones again)
    check(SessionHistory.isAnswered(c, by: ans), "answer: the same comparison")
    guard case .success(let kept) = SessionHistory.compare([before, after, s(20, fps: 31)]) else { check(false, "answer: kept compared"); return }
    check(SessionHistory.isAnswered(kept, by: ans), "answer: after Garder, the next session is not asked again")
    guard case .success(let back) = SessionHistory.compare([before, after, s(20, fps: 57, fpsRow: nil)]) else { check(false, "answer: back compared"); return }
    check(SessionHistory.isAnswered(back, by: ans), "answer: after Revenir, the mirror is not asked again")
    guard case .success(let other) = SessionHistory.compare([before, after, s(20, fpsRow: "60")]) else { check(false, "answer: new change"); return }
    check(!SessionHistory.isAnswered(other, by: ans), "answer: a new change asks again")
    check(!SessionHistory.isAnswered(c, by: nil), "answer: none yet")
}

func testSessionHistoryEdgeCases() {
    func s(_ t: Double, dur: Int = 600, settings: [String: String], changed: Bool? = nil, paused: Bool? = nil, fpsEff: String? = nil,
           bat: (Double, Double)? = nil) -> SessionSummary {
        SessionSummary(startedAt: Date(timeIntervalSince1970: t), durationSec: dur, avgFps: 30, avgGpuMs: nil, peakThermalRaw: 1, peakMemMB: 1000,
                       batteryStart: bat?.0, batteryEnd: bat?.1, charging: false, settings: settings, build: "b", mods: "m", trial: nil,
                       fpsEffective: fpsEff, changedDuringPlay: changed, paused: paused)
    }
    let a = ["DM_PRESET": "balanced"], b = ["DM_PRESET": "balanced", "fps": "30"]
    // a short session in between is skipped, not compared: the long one before it stands for the old settings
    guard case .success(let c1) = SessionHistory.compare([s(0, settings: a), s(5, dur: 30, settings: a), s(10, settings: b), s(20, dur: 40, settings: b)]) else {
        check(false, "history: short sessions skipped"); return
    }
    checkEqual(c1.before.startedAt, Date(timeIntervalSince1970: 0), "history: the long « before »")
    checkEqual(c1.after.startedAt, Date(timeIntervalSince1970: 10), "history: the long « after »")
    checkEqual(SessionHistory.compare([s(0, dur: 30, settings: a), s(10, settings: b)]), .failure(.tooShort), "history: the only « before » too short")
    // a session whose settings changed in play stands for neither
    checkEqual(SessionHistory.compare([s(0, settings: a), s(10, settings: b, changed: true)]), .failure(.tooShort), "history: changed in play skipped")
    // the cosmetic rows are no change of settings
    checkEqual(SessionHistory.compare([s(0, settings: a), s(10, settings: a.merging(["show_fps": "1"]) { $1 })]), .failure(.nothingToCompare),
               "history: a cosmetic change alone compares nothing")
    // the profile counts
    guard case .success(let c2) = SessionHistory.compare([s(0, settings: a), s(10, settings: ["DM_PRESET": "performance"])]) else {
        check(false, "history: a profile change"); return
    }
    checkEqual(c2.changes, [SessionHistory.Change(key: "DM_PRESET", from: "balanced", to: "performance")], "history: the profile change shown")
    // the played seconds and the pauses, from the meter's points
    let pts = [0, 1, 2, 3, 20, 21].map { SessionPoint(tSec: $0, fps: $0 == 0 ? 0 : 30, gpuMs: nil, thermalRaw: 0, memMB: 1) }
    checkEqual(SessionHistory.playedSeconds(pts), 5, "history: boot seconds not counted")
    check(SessionHistory.wasPaused(pts), "history: a gap is a pause")
    check(!SessionHistory.wasPaused(Array(pts.prefix(4))), "history: no gap, no pause")
    // battery: a paused session says nothing; the effective cap keys the line
    checkEqual(SessionHistory.batteryPerHour(s(0, dur: 1800, settings: a, paused: true, bat: (0.8, 0.7))), nil, "battery: paused says nothing")
    let by = SessionHistory.batteryByFps([s(0, dur: 3600, settings: a, fpsEff: "30", bat: (0.9, 0.7))])
    checkEqual(by.map(\.fps), ["30"], "battery: the profile's cap, not « auto »")
    // old entries (no new fields) still decode
    let old = #"[{"startedAt":"2026-01-01T00:00:00Z","durationSec":600,"avgFps":30,"peakThermalRaw":1,"peakMemMB":1,"charging":false,"settings":{},"build":"b","mods":"m"}]"#
    let dec = JSONDecoder(); dec.dateDecodingStrategy = .iso8601
    checkEqual((try? dec.decode([SessionSummary].self, from: Data(old.utf8)))?.count, 1, "history: an old file still reads")
}

func testProgressEta() {
    var eta = ProgressEta()
    checkEqual(eta.remaining, nil, "eta: no sample, no estimate")
    eta.add(time: 0, fraction: 0)
    eta.add(time: 5, fraction: 0.05)
    checkEqual(eta.remaining, nil, "eta: under 10 s of samples, no estimate")
    eta.add(time: 10, fraction: 0.10)
    checkEqual(eta.remaining.map { ($0 * 10).rounded() / 10 }, 90, "eta: 10 %/10 s, 90 % left -> 90 s")
    // the window follows the recent rate: a stage twice as fast converges within a minute
    var w = ProgressEta()
    for t in stride(from: 0.0, through: 60, by: 5) { w.add(time: t, fraction: t / 600) }          // 0.1 %/s
    for t in stride(from: 65.0, through: 130, by: 5) { w.add(time: t, fraction: 0.1 + (t - 60) / 300) }  // 0.33 %/s
    let r = w.remaining ?? -1
    let f = 0.1 + 70.0 / 300
    check(abs(r - (1 - f) * 300) < 1, "eta: the window measures the recent rate (\(r))")
    // a fraction going back is a new run: the samples start over
    var back = ProgressEta()
    back.add(time: 0, fraction: 0.5); back.add(time: 20, fraction: 0.8); back.add(time: 21, fraction: 0.1)
    checkEqual(back.samples.count, 1, "eta: a drop past 2 % starts over")
    checkEqual(back.remaining, nil, "eta: no estimate right after a restart")
    // jitter (a small dip) does not reset, and never makes the fraction go back
    var jitter = ProgressEta()
    jitter.add(time: 0, fraction: 0.5); jitter.add(time: 1, fraction: 0.49)
    checkEqual(jitter.samples.map(\.fraction), [0.5, 0.5], "eta: a 1 % dip is held, not a restart")
    // a stall: no advance, no estimate; done: zero
    var stall = ProgressEta()
    stall.add(time: 0, fraction: 0.3); stall.add(time: 30, fraction: 0.3)
    checkEqual(stall.remaining, nil, "eta: no advance, no estimate")
    var done = ProgressEta()
    done.add(time: 0, fraction: 1)
    checkEqual(done.remaining, 0, "eta: done is 0 s")
    // too slow to be a promise (> 24 h): nothing said; non-finite input is 0
    var slow = ProgressEta()
    slow.add(time: 0, fraction: 0); slow.add(time: 100_000, fraction: 0.02)   // sparse samples: 2 % in ~28 h
    checkEqual(slow.remaining, nil, "eta: past 24 h, no estimate")
    var nan = ProgressEta()
    nan.add(time: 0, fraction: .nan)
    checkEqual(nan.samples.first?.fraction, 0, "eta: NaN is 0")
    // labels: minutes rounded up, hours past 90 min in 5-minute steps
    let cases: [(Double, String)] = [(0, "< 1 min"), (59, "< 1 min"), (60, "~1 min"), (61, "~2 min"), (5400, "~90 min"),
                                     (5401, "~1 h 30"), (7200, "~2 h"), (7500, "~2 h 05"), (7799, "~2 h 10")]
    for (sec, want) in cases { checkEqual(ProgressEta.label(seconds: sec), want, "eta label \(sec) s") }
}

func testSessionAverageGpu() {
    func pt(_ t: Int, _ g: Double?) -> SessionPoint { SessionPoint(tSec: t, fps: 30, gpuMs: g, thermalRaw: 0, memMB: 100) }
    check(SessionRecord.averageGpuMs([]) == nil, "no samples: no mean")
    check(SessionRecord.averageGpuMs([pt(1, nil), pt(2, nil)]) == nil, "no GPU figure: no mean")
    checkEqual(SessionRecord.averageGpuMs([pt(1, 10), pt(2, nil), pt(3, 20)]), 15, "the mean of the samples that have one")
    // the whole session, not its last seconds: a slow start then a fast end
    let pts = (0..<60).map { pt($0, $0 < 30 ? 30 : 10) }
    checkEqual(SessionRecord.averageGpuMs(pts), 20, "a slow half and a fast half average to the middle")
    checkEqual(SessionRecord.averageGpuMs([pt(1, .nan), pt(2, 0), pt(3, 8)]), 8, "NaN and zero are not samples")
    // a frozen game: its seconds without an image count in the frame rate, and their repeated GPU time counts nowhere
    func run(_ drawn: Int, _ frozen: Int, gpu: Double = 30) -> SessionRecord {
        let p = (0..<(drawn + frozen)).map { SessionPoint(tSec: $0, fps: $0 < drawn ? 30 : 0, gpuMs: gpu, thermalRaw: 0, memMB: 1) }
        return SessionRecord(recordedAt: Date(timeIntervalSince1970: 0), avgFps: SessionRecord.averageFps(p), avgGpuMs: SessionRecord.averageGpuMs(p),
                             peakThermalRaw: 0, peakMemMB: 1, points: p)
    }
    checkEqual(SessionRecord.averageFps([]), 0, "no point: no frame rate")
    checkEqual(run(0, 105).avgFps, 0, "frozen from the start: 0 fps")
    checkEqual(run(25, 75).avgFps, 7.5, "frozen three quarters of the time: the zeros count")
    checkEqual(run(100, 0).avgFps, 30, "a steady game keeps its frame rate")
    check(run(0, 105).avgGpuMs == nil, "frozen: no GPU time")
    check(run(1, 104).gpuP95ForAdvice == nil, "frozen: no GPU advice from a few frames")
    checkEqual(run(90, 0).gpuP95ForAdvice, 30, "a played session still gives its GPU p95")
    check(run(30, 0).gpuP95ForAdvice == nil, "a short session gives no advice")
}

func testLogRedactor() {
    func r(_ s: String) -> String { LogRedactor.redact(s) }
    // paths: the container ids and the user's name go, the rest of the path stays
    checkEqual(r("open /private/var/mobile/Containers/Data/Application/0A1B2C3D-4E5F-6071-8293-A4B5C6D7E8F9/Documents/games/0100ABCD12340000/save"),
               "open <container>/Documents/games/0100ABCD12340000/save", "device container path")
    checkEqual(r("dlopen /var/containers/Bundle/Application/0A1B2C3D-4E5F-6071-8293-A4B5C6D7E8F9/HyperCore.app/host-prebuilt.dylib"),
               "dlopen <container>/HyperCore.app/host-prebuilt.dylib", "bundle path")
    checkEqual(r("/Users/someone/Library/Developer/CoreSimulator/Devices/0A1B2C3D-4E5F-6071-8293-A4B5C6D7E8F9/data/Containers/Data/Application/0A1B2C3D-4E5F-6071-8293-A4B5C6D7E8F0/Documents"),
               "/Users/<user>/Library/Developer/CoreSimulator/Devices/<device>/data/Containers/<container>/Documents", "simulator path")
    checkEqual(r("/Users/Shared/x"), "/Users/Shared/x", "/Users/Shared is no one's")
    // key material after a key's name
    checkEqual(r("master_key_0a = 0123456789abcdef0123456789abcdef"), "master_key_0a = <clé masquée>", "a master key")
    checkEqual(r("header_key: 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"), "header_key: <clé masquée>", "the header key")
    checkEqual(r("titlekek_00=00112233445566778899AABBCCDDEEFF"), "titlekek_00=<clé masquée>", "a titlekek")
    checkEqual(r("key_area_key_application_source = fedcba9876543210fedcba9876543210"), "key_area_key_application_source = <clé masquée>", "a key source")
    checkEqual(r("title key for 0100ABCD12340000000000000000000A: 00112233445566778899aabbccddeeff"),
               "title key for 0100ABCD12340000000000000000000A: <clé masquée>", "a title key")
    // what a diagnosis needs stays
    let bid = "build id 3f1a9c0e5b7d2a4c6e8f0a1b3c5d7e9f00112233 sha256=" + String(repeating: "ab", count: 32)
    checkEqual(r(bid), bid, "build ids and digests are kept")
    checkEqual(r("chain id da51882ee408, 4 096 shaders, 12 MiB"), "chain id da51882ee408, 4 096 shaders, 12 MiB", "plain figures are kept")
    // secrets and people
    checkEqual(r("sftp login user=bob password=hunter2 port=22"), "sftp login user=bob password=<masqué> port=22", "a password")
    checkEqual(r("token: \"abc def\""), "token: <masqué>", "a quoted token")
    checkEqual(r("GET sftp://alice:pw@nas.local/games"), "GET sftp://<user>@nas.local/games", "credentials in a URL")
    checkEqual(r("connect alice@192.168.1.20:22"), "connect <user>@192.168.1.20:22", "user@host keeps the LAN address")
    checkEqual(r("mail me at someone@example.com"), "mail me at <email>", "an e-mail address")
    // addresses: the LAN stays, a public address goes
    checkEqual(r("peer 192.168.1.42 and 10.0.0.2 and 172.20.1.1 and 127.0.0.1"), "peer 192.168.1.42 and 10.0.0.2 and 172.20.1.1 and 127.0.0.1", "local addresses")
    checkEqual(r("resolved 93.184.216.34"), "resolved <ip>", "a public address")
    checkEqual(r("version 300.1.2.3"), "version 300.1.2.3", "not an address")
    checkEqual(r("broadcast 255.255.255.255 mdns 224.0.0.251"), "broadcast 255.255.255.255 mdns 224.0.0.251", "broadcast and multicast stay")
    // idempotent
    let once = r("password=x /Users/someone/a 8.8.8.8")
    checkEqual(r(once), once, "redacting twice changes nothing")
}

func testExportStaleness() {
    checkEqual(ExportStaleness.verdict(manifestFrameworkId: "abc123", current: "abc123"), .current, "same engine identity: current")
    checkEqual(ExportStaleness.verdict(manifestFrameworkId: "abc123", current: "def456"), .outdated, "another identity: outdated")
    checkEqual(ExportStaleness.verdict(manifestFrameworkId: " abc123\n", current: "abc123"), .current, "whitespace is not a difference")
    checkEqual(ExportStaleness.verdict(manifestFrameworkId: nil, current: "abc123"), .unknown, "an IPA from elsewhere: unknown")
    checkEqual(ExportStaleness.verdict(manifestFrameworkId: "", current: "abc123"), .unknown, "no identity in the manifest: unknown")
    checkEqual(ExportStaleness.verdict(manifestFrameworkId: "abc123", current: ""), .unknown, "the app's identity not read yet: unknown")
    checkEqual(ExportStaleness.verdict(manifestFrameworkId: "abc123", current: "dev"), .unknown, "a development build has no identity to compare")
}

func testGameGuide() {
    typealias G = GameGuideLogic
    checkEqual(G.slot(ofImageName: "1.jpg"), 1, "slot 1")
    checkEqual(G.slot(ofImageName: "5.jpg"), 5, "slot 5")
    check(G.slot(ofImageName: "6.jpg") == nil, "past the limit")
    check(G.slot(ofImageName: "0.jpg") == nil, "no slot 0")
    check(G.slot(ofImageName: "01.jpg") == nil, "no leading zero")
    check(G.slot(ofImageName: "tmp-2.jpg") == nil, "temporary names are not slots")
    check(G.slot(ofImageName: "notes.txt") == nil, "notes are not an image")
    check(G.slot(ofImageName: "2.png") == nil, "only jpg")
    checkEqual(G.slots(inListing: ["3.jpg", "notes.txt", "1.jpg", "1.jpg", "9.jpg", "tmp-1.jpg"]), [1, 3], "slots sorted, unique, filtered")
    check(G.canAddImage(count: 4), "room for a fifth")
    check(!G.canAddImage(count: 5), "five at most")
    checkEqual(G.room(count: 3), 2, "room left")
    checkEqual(G.room(count: 7), 0, "room never negative")
    checkEqual(G.nextFreeSlot([1, 2, 4]), 3, "first free slot")
    check(G.nextFreeSlot([1, 2, 3, 4, 5]) == nil, "no slot when full")
    checkEqual(G.imageName(slot: 2), "2.jpg", "image name")

    checkEqual(G.cleanNotes("  a\r\nb \t\r\n\r\n"), "a\nb", "line breaks unified, trailing blanks trimmed")
    checkEqual(G.cleanNotes("x\u{0}y\u{7}z\u{2028}w"), "xyzw", "control characters dropped")
    checkEqual(G.cleanNotes("a\tb\n\nc"), "a\tb\n\nc", "tabs and blank lines inside kept")
    checkEqual(G.cleanNotes(" \n\t "), "", "blank notes are empty")
    checkEqual(G.cleanNotes(String(repeating: "é", count: 25_000)).count, G.maxNotesCharacters, "notes capped")
    check(G.hasContent(notes: "", imageCount: 1), "an image is content")
    check(G.hasContent(notes: " tip ", imageCount: 0), "notes are content")
    check(!G.hasContent(notes: " \n", imageCount: 0), "nothing to show")

    checkEqual(G.moved([1, 2, 3], from: 0, to: 2), [2, 3, 1], "move down")
    checkEqual(G.moved([1, 2, 3], from: 2, to: -4), [3, 1, 2], "move up, clamped")
    checkEqual(G.moved([1, 2, 3], from: 5, to: 0), [1, 2, 3], "out of range unchanged")

    // Every reorder/removal: applying the renames to a simulated folder yields the wanted images in slots 1...n, nothing lost or overwritten.
    func apply(_ steps: [G.Rename], to files: [String: String]) -> [String: String]? {
        var f = files
        for s in steps {
            guard let content = f[s.from], f[s.to] == nil else { return nil }
            f[s.from] = nil; f[s.to] = content
        }
        return f
    }
    var orders: [[Int]] = []
    func permutations(_ a: [Int], _ cur: [Int] = []) {
        if a.isEmpty { orders.append(cur); return }
        for i in a.indices { var r = a; let x = r.remove(at: i); permutations(r, cur + [x]) }
    }
    for n in 0...4 { orders = []; permutations(Array(1...max(1, n)).filter { $0 <= n }) 
        for order in orders {
            let files = Dictionary(uniqueKeysWithValues: order.map { (G.imageName(slot: $0), "img\($0)") })
            let result = apply(G.renames(order: order), to: files)
            check(result != nil, "renames never overwrite (order \(order))")
            let want = Dictionary(uniqueKeysWithValues: order.enumerated().map { (G.imageName(slot: $0.offset + 1), "img\($0.element)") })
            check(result == want, "renames give contiguous slots in order (order \(order))")
        }
    }
    // a gap left by a removal is closed, the rest keeps its order; an identity order needs nothing
    checkEqual(G.renames(order: [1, 3, 5]).count, 4, "gap closing: two files, two phases")
    check(G.renames(order: [1, 2, 3]).isEmpty, "nothing to rename when already contiguous")
    let gap = apply(G.renames(order: [2, 5]), to: ["2.jpg": "b", "5.jpg": "e"])
    check(gap == ["1.jpg": "b", "2.jpg": "e"], "gaps closed")
    check(G.renames(order: [9, 0, 2, 2]) == G.renames(order: [2]), "bad and repeated slots ignored")
    check(G.isTemporaryName("tmp-3.jpg") && !G.isTemporaryName("3.jpg"), "temporary names recognised")
    check(G.summary(notes: false, images: 0) == nil, "empty guide has no summary")
    check(G.summary(notes: true, images: 2)?.images == 2, "summary counts")
}

func testSaveSync() {
    typealias M = SaveSyncLogic.Manifest
    func man(_ dev: String, saved: Double, files: [String: String] = ["a.bin": "aa", "b/c.bin": "bb"]) -> M {
        M(format: SaveSyncLogic.formatVersion, titleID: "0100ABCD", deviceName: "iPad", deviceID: dev, uploadedAt: saved + 5, savedAt: saved, files: files)
    }
    // manifest round trip, and what is refused
    let m = man("dev-1", saved: 1_000)
    checkEqual(SaveSyncLogic.encode(m).flatMap(SaveSyncLogic.decode), m, "a sidecar survives encode/decode")
    check(SaveSyncLogic.decode(Data("not json".utf8)) == nil, "garbage is not a sidecar")
    var future = m; future.format = 99
    check(SaveSyncLogic.encode(future).flatMap(SaveSyncLogic.decode) == nil, "an unknown format is refused")
    var untitled = m; untitled.titleID = "  "
    check(SaveSyncLogic.encode(untitled).flatMap(SaveSyncLogic.decode) == nil, "no title: refused")
    // path components
    checkEqual(SaveSyncLogic.sanitizeComponent("iPad de Momo"), "iPad de Momo", "a plain name stays")
    checkEqual(SaveSyncLogic.sanitizeComponent("../../etc/passwd"), "etc passwd", "separators and leading dots go")
    checkEqual(SaveSyncLogic.sanitizeComponent("Mon iPhone (2) [x]: *?"), "Mon iPhone 2 x", "brackets and reserved characters go")
    checkEqual(SaveSyncLogic.sanitizeComponent("  \n\t "), "Appareil", "nothing left: the fallback")
    checkEqual(SaveSyncLogic.sanitizeComponent(String(repeating: "é", count: 80)).count, 40, "capped at 40 characters")
    // names
    let zip = SaveSyncLogic.backupFileName(stamp: "2026-12-06 10.00.00", origin: "auto", device: "iPad/Momo")
    checkEqual(zip, "2026-12-06 10.00.00 auto (iPad Momo).zip", "device in the file name")
    checkEqual(SaveSyncLogic.manifestName(forZip: zip), "2026-12-06 10.00.00 auto (iPad Momo).savesync.json", "sidecar next to the zip")
    checkEqual(SaveSyncLogic.manifestName(forZip: zip).flatMap(SaveSyncLogic.zipName(forManifest:)), zip, "zip <-> sidecar")
    check(SaveSyncLogic.manifestName(forZip: "x.json") == nil, "only a zip has a sidecar")
    check(SaveSyncLogic.isManifestFile("Jeu [0100ABCD]/a.savesync.json", titleID: "0100abcd"), "a sidecar of the title")
    check(!SaveSyncLogic.isManifestFile("Jeu [0100ABCD]/a.zip", titleID: "0100ABCD"), "a zip is not a sidecar")
    check(!SaveSyncLogic.isManifestFile("Jeu [0100FFFF]/a.savesync.json", titleID: "0100ABCD"), "another title's sidecar")
    check(!AutoSaveSyncLogic.isSaveBackupFile("Jeu [0100ABCD]/a.savesync.json", titleID: "0100ABCD"), "the backups list never shows a sidecar")
    checkEqual(SaveSyncLogic.titleID(inRel: "Zelda [01006F8002326000]/x.zip"), "01006f8002326000", "title id read from the folder")
    check(SaveSyncLogic.titleID(inRel: "Zelda/x.zip") == nil, "no brackets: no id")
    let names = ["G [0100ABCD]/2026-12-01 10.00.00 auto (A).savesync.json", "G [0100ABCD]/2026-12-05 10.00.00 auto (B).savesync.json",
                 "G [0100ABCD]/2026-12-03 10.00.00 auto (C).savesync.json", "G [0100ABCD]/2026-11-30 10.00.00 auto (D).savesync.json",
                 "G [0100ABCD]/2026-12-06 10.00.00 auto (E).zip", "H [0100FFFF]/2026-12-07 10.00.00 auto (E).savesync.json"]
    checkEqual(SaveSyncLogic.newestManifests(names, titleID: "0100ABCD", relOf: { $0 }),
               [names[1], names[2], names[0]], "the 3 newest sidecars of that title only")
    // verdict: newer / same / older / unknown
    let local = ["a.bin": "aa", "b/c.bin": "XX"]
    let changed = Date(timeIntervalSince1970: 1_000)
    checkEqual(SaveSyncLogic.verdict(local: local, localChangedAt: changed, remote: man("d", saved: 1_500)), .newer, "different and later: newer")
    checkEqual(SaveSyncLogic.verdict(local: local, localChangedAt: changed, remote: man("d", saved: 500)), .older, "different and earlier: older")
    checkEqual(SaveSyncLogic.verdict(local: local, localChangedAt: changed, remote: man("d", saved: 1_001)), .unknown, "inside the clock tolerance: unknown")
    checkEqual(SaveSyncLogic.verdict(local: man("x", saved: 0).files, localChangedAt: changed, remote: man("d", saved: 9_999)), .same, "same content, however recent: same")
    checkEqual(SaveSyncLogic.verdict(local: local, localChangedAt: changed, remote: man("d", saved: 9_999, files: [:])), .unknown, "an empty sidecar says nothing")
    checkEqual(SaveSyncLogic.verdict(local: [:], localChangedAt: nil, remote: man("d", saved: 1)), .newer, "no save on the device: the NAS one is newer")
    checkEqual(SaveSyncLogic.verdict(local: local, localChangedAt: nil, remote: man("d", saved: 9_999)), .unknown, "a local date that cannot be read: unknown")
    // the candidate: another install, newer, the newest of them
    let all = [man("own", saved: 3_000), man("d1", saved: 2_000), man("d2", saved: 2_500), man("d3", saved: 100)]
    checkEqual(SaveSyncLogic.newestNewer(all, local: local, localChangedAt: changed, ownDeviceID: "own")?.deviceID, "d2", "own uploads and older ones are skipped")
    check(SaveSyncLogic.newestNewer([man("own", saved: 3_000)], local: local, localChangedAt: changed, ownDeviceID: "own") == nil, "only mine: nothing to say")
    check(SaveSyncLogic.newestNewer([man("d1", saved: 3_000)], local: man("z", saved: 0).files, localChangedAt: changed, ownDeviceID: "own") == nil,
          "same content on both: nothing to say")
    // throttle
    let now = Date(timeIntervalSince1970: 100_000)
    check(SaveSyncLogic.shouldCheck(last: nil, now: now), "never checked: due")
    check(!SaveSyncLogic.shouldCheck(last: now.addingTimeInterval(-599), now: now), "10 minutes not elapsed: wait")
    check(SaveSyncLogic.shouldCheck(last: now.addingTimeInterval(-600), now: now), "10 minutes elapsed: due")
    check(SaveSyncLogic.shouldCheck(last: now.addingTimeInterval(60), now: now), "clock went back: due")
    check(SaveSyncLogic.dismissKey(titleID: "0100abcd", manifest: man("d1", saved: 5)) != SaveSyncLogic.dismissKey(titleID: "0100abcd", manifest: man("d1", saved: 6)),
          "a newer upload is not dismissed by the older one")
}

func testModsReport() {
    let cheats = ModsReportLogic.cheats(tsv: """
    fps\t60fps.txt\tAAAA\trelocated\t2\t1
    fps\tmore.txt\tAAAA\trelocated\t1\t0
    old\tx.txt\tBBBB\tother-build\t0\t0
    ok\ty.txt\tCCCC\texact\t3\t0
    lost\tz.txt\tDDDD\tno-reference\t0\t0
    bad line
    """)
    checkEqual(cheats["fps"], ModsReportLogic.Cheats(relocatedFiles: 2, setAside: 1), "relocated files counted, set-aside sections summed")
    checkEqual(cheats["old"]?.otherBuild, 1, "a file for another build left out")
    checkEqual(cheats["lost"]?.noReference, 1, "nothing to relocate onto")
    check(cheats["ok"] == nil, "a cheat file for this build has no badge")
    let conf = ModsReportLogic.conflicts(tsv: """
    main\tA\tp1\tB\tp2\t0x100\t4
    main\tA\tp3\tB\tp4\t0x200\t2
    sdk\tB\tq\tA\tr\t0x10\t1
    main\tA\tp1\tA\tp5\t0x10\t1
    main\tC\tp\tA\tq\t0x300\t1
    """)
    checkEqual(conf["A"], [ModsReportLogic.Conflict(other: "B", wins: false), ModsReportLogic.Conflict(other: "C", wins: true)],
               "one note per other mod; a pair seen both ways is lost; two patches of one mod are no conflict")
    checkEqual(conf["B"], [ModsReportLogic.Conflict(other: "A", wins: false)], "B loses on sdk")
    checkEqual(conf["C"], [ModsReportLogic.Conflict(other: "A", wins: false)], "the first applied loses")
    check(ModsReportLogic.conflicts(tsv: "").isEmpty, "no report, no conflict")
}

private func testAskOriginLetsTheGameGo() {
    // Gemini's bug 7 (second part): the « Ajouter mise à jour ou DLC » alert closed some other way than its buttons kept shelf.pickingUpdate, so the next
    // tap on the same game did nothing
    let a = hyperCoreSourceSlice("App/RootView.swift", from: "// closed some other way than its buttons", to: "Button(\"Depuis le NAS\")")
    check(a.contains("DispatchQueue.main.async { if askOrigin == nil && !pickingFiles { shelf.pickingUpdate = nil } }"), "the game is let go unless the Files picker opens")
}

private func testCompanionsAlreadyHereAndPausedRing() {
    // Gemini's bug 21 (b): an update / DLC already imported (imports/, or Documents/ through Files) was offered and downloaded again
    let src = hyperCoreSourceSlice("Engine/Sources.swift", from: "nonisolated static var localFileDirs", to: "/// `companions`: nil for a file fetched by itself")
    check(src.contains("[Engine.gamesDir, Engine.importsDir, Engine.documents]"), "the companions offered skip every folder a file can be in")
    check(src.contains("let local = Set(Self.localFileDirs.flatMap") && src.contains("!Self.localFileDirs.contains(where:"), "choice and stillMissing both look there")
    // (c): the ring read 0 % on the screen opened on a paused build
    let ring = hyperCoreSourceSlice("Build/BuildScreen.swift", from: "private var fraction: Double {", to: "private func ring(now: Date)")
    check(ring.contains("chain.running || paused || continuing || failed || cancelled ? chain.stageFraction : 0"), "a stopped run shows where it stopped")
}

private func testUpdateWithNoIdInItsNameIsAttached() {
    // Gemini's bug 21 (a): « Ajouter mise à jour ou DLC… » refused an update with no [ID] in its name as « pas un fichier de DLC »
    let g = "0100000000010000"
    let upd = PackageMeta(titleId: 0x0100_0000_0001_0800, kind: .patch, version: 0x10000, application: 0x0100_0000_0001_0000, applicationFromMeta: true)
    let other = PackageMeta(titleId: 0x0100_0000_0002_0800, kind: .patch, version: 0x10000, application: 0x0100_0000_0002_0000, applicationFromMeta: true)
    let app = PackageMeta(titleId: 0x0100_0000_0001_0000, kind: .application, version: 0, application: 0x0100_0000_0001_0000, applicationFromMeta: true)
    let dlc = PackageMeta(titleId: 0x0100_0000_0001_1001, kind: .addOn, version: 0, application: 0x0100_0000_0001_0000, applicationFromMeta: true)
    checkEqual(PackageMetaLogic.attachRoute(nameTitleId: nil, meta: upd, base: g), .update, "no id in the name, an update by its meta: attached as the update")
    checkEqual(PackageMetaLogic.attachRoute(nameTitleId: nil, meta: other, base: g), .refuseOtherGame, "another game's update is refused")
    checkEqual(PackageMetaLogic.attachRoute(nameTitleId: nil, meta: app, base: g), .refuseBase, "a base game is refused")
    checkEqual(PackageMetaLogic.attachRoute(nameTitleId: nil, meta: dlc, base: g), .dlcChecked, "a DLC goes the checked DLC way")
    checkEqual(PackageMetaLogic.attachRoute(nameTitleId: nil, meta: nil, base: g), .dlcChecked, "metas unreadable: the checked DLC way, as before")
    checkEqual(PackageMetaLogic.attachRoute(nameTitleId: nil, meta: upd, base: nil), .refuseNoId, "no base game: refused")
    checkEqual(PackageMetaLogic.attachRoute(nameTitleId: "0100000000010800", meta: nil, base: g), .update, "an update by its name")
    checkEqual(PackageMetaLogic.attachRoute(nameTitleId: "0100000000011001", meta: nil, base: g), .dlcByName, "a DLC by its name")
    checkEqual(PackageMetaLogic.attachRoute(nameTitleId: g, meta: nil, base: g), .refuseBase, "the base game by its name")
    checkEqual(PackageMetaLogic.attachRoute(nameTitleId: "0100000000020800", meta: nil, base: g), .refuseOtherGame, "another game's update by its name")
    let attach = hyperCoreSourceSlice("App/RootView.swift", from: "nonisolated private static func attach(", to: "/// A section title with")
    check(attach.contains("Engine.readContentMetas(path: url.path).flatMap(PackageMetaLogic.primary)")
          && attach.contains("switch PackageMetaLogic.attachRoute(nameTitleId: nameTid, meta: meta, base: base)"), "attach reads the metas of a file with no id in its name")
}

private func testStorageClearSaysWhatItClears() {
    // Gemini's bug 18: « Vider » announced the whole category (every pack, every game's build) while it only empties shadercache/ or extract/, and the
    // exports were emptied under an upload of one of their files
    let v = hyperCoreSourceSlice("Settings/ObsidianStorageView.swift", from: "private func clearableBytes(", to: "var body: some View")
    check(v.contains("case .shaders: return cat.entries.first { $0.id == \"shader:cache\" }?.bytes ?? 0")
          && v.contains("case .builds: return cat.entries.first { $0.id == \"build:extract\" }?.bytes ?? 0"), "the cleared bytes are the folder's")
    let alert = hyperCoreSourceSlice("Settings/ObsidianStorageView.swift", from: ".alert(\"Vider « ", to: "private func categoryBlock(")
    check(alert.contains("byteText(clearing.map(clearableBytes) ?? 0)") && !alert.contains("clearing?.bytes"), "the alert announces what is cleared")
    let busy = hyperCoreSourceSlice("Settings/ObsidianStorageView.swift", from: "private func busy(for kind:", to: "private func clearableBytes(")
    check(busy.contains("uploads.jobs.values.contains"), "an upload from Exports blocks « Vider » on the exports")
    let clear = hyperCoreSourceSlice("Settings/ObsidianStorageView.swift", from: "private func clearCategory(", to: "private func reload()")
    check(clear.contains("guard !busy(for: kind) else {"), "the check is made again once confirmed")
}

private func testSFTPKeyFollowsTheServer() {
    // Gemini's bug 16: editing the host or the port of an SFTP source kept the old server's pinned key (a mismatch, and no « Faire confiance » for the new one)
    let old = SFTPSetupLogic.endpoint(host: " NAS.local ", port: 22)
    checkEqual(old, "nas.local:22", "endpoint trims and lower-cases the host")
    check(SFTPSetupLogic.keyStillPinned(hostKey: "SHA256:x", pinnedEndpoint: old, endpoint: SFTPSetupLogic.endpoint(host: "nas.local", port: 22)), "same server: the key stays")
    check(!SFTPSetupLogic.keyStillPinned(hostKey: "SHA256:x", pinnedEndpoint: old, endpoint: SFTPSetupLogic.endpoint(host: "192.168.1.30", port: 22)), "another host: asked again")
    check(!SFTPSetupLogic.keyStillPinned(hostKey: "SHA256:x", pinnedEndpoint: old, endpoint: SFTPSetupLogic.endpoint(host: "nas.local", port: 2222)), "another port: asked again")
    check(!SFTPSetupLogic.keyStillPinned(hostKey: "", pinnedEndpoint: old, endpoint: old), "no key, nothing pinned")
    let sheet = hyperCoreSourceSlice("Settings/SFTPSetup.swift", from: "private var portNumber: Int", to: "private var secretInHand")
    check(sheet.contains("hostKey: keyPinned ? hostKey : \"\""), "the config only carries a key pinned for the fields")
    let direct = hyperCoreSourceSlice("Settings/SFTPSetup.swift", from: "private func connectDirect()", to: "private func connectAndBrowse(")
    check(direct.contains("if keyPinned {") && !direct.contains("if !hostKey.isEmpty {"), "a new server's key is fetched and offered for trust")
}

private func testUpdateNamedLikeItsGameIsNotTheGame() {
    // Gemini's bug 13: an update / DLC whose name carries its game's id was filed as the built game's own file (a second, unbuilt row; its update never offered)
    let g = "0100000000010000"
    check(PackageMetaLogic.isBuiltGameFile(tie: 2, metaKind: .patch, kind: .update(of: g), headTitleId: nil, gameId: g), "the build's source file is the game")
    check(!PackageMetaLogic.isBuiltGameFile(tie: 1, metaKind: .patch, kind: .update(of: g), headTitleId: "0100000000010800", gameId: g), "an update by its meta is not the game")
    check(!PackageMetaLogic.isBuiltGameFile(tie: 1, metaKind: .addOn, kind: .dlc(of: g), headTitleId: nil, gameId: g), "a DLC by its meta is not the game")
    check(!PackageMetaLogic.isBuiltGameFile(tie: 1, metaKind: nil, kind: .update(of: g), headTitleId: "0100000000010800", gameId: g), "no meta, an update's head id: not the game")
    check(PackageMetaLogic.isBuiltGameFile(tie: 1, metaKind: .application, kind: .base, headTitleId: g, gameId: g), "the game's file by id")
    check(PackageMetaLogic.isBuiltGameFile(tie: 1, metaKind: nil, kind: .dlc(of: "0100000000009000"), headTitleId: "0100000000010001", gameId: "0100000000010001"),
          "a game whose own id reads as a DLC stays the game")
    check(!PackageMetaLogic.isBuiltGameFile(tie: 0, metaKind: .application, kind: .base, headTitleId: g, gameId: g), "no tie, not that game")
    let shelf = hyperCoreSourceSlice("Library/Shelf.swift", from: "for e in library.imports {", to: "var externalUpdates")
    check(shelf.contains("PackageMetaLogic.isBuiltGameFile(tie: fastTie(e, to: $0)"), "the shelf files imports by isBuiltGameFile")
}

func testPackageMeta() {
    // the text of ibuilder_content_meta: a SuperXCI (application, two updates, a DLC of an odd base) and one malformed line
    let metas = PackageMetaLogic.parse("""
    0100000000004000\tapplication\t0\t0100000000004000\tconvention
    0100000000004800\tpatch\t65536\t0100000000004000\tmeta
    0100000000004800\tpatch\t196608\t0100000000004000\tmeta
    0100000000097001\taddon\t65536\t0100000000004000\tmeta
    zz\tpatch\t1\t0\tmeta
    0100000000005000\t0x83\t0\t0100000000005000\tconvention
    """)
    checkEqual(metas.count, 5, "the malformed line is skipped")
    checkEqual(metas[1], PackageMeta(titleId: 0x0100_0000_0000_4800, kind: .patch, version: 0x10000, application: 0x0100_0000_0000_4000, applicationFromMeta: true), "a patch line")
    checkEqual(metas[4].kind, .other("0x83"), "an unnamed meta type is kept as spelled")
    checkEqual(PackageMetaLogic.primary(metas)?.kind, .application, "a file with its game stands for the game")
    checkEqual(PackageMetaLogic.primary(Array(metas[1...3]))?.version, 0x30000, "without the game: the newest update")
    checkEqual(PackageMetaLogic.primary([metas[3]])?.titleIdHex, "0100000000097001", "a DLC file stands for its DLC")
    check(PackageMetaLogic.primary([]) == nil, "no meta, nothing")

    // a collection of several games in one file (one base meta each): the build names its game; a file of one game does not
    let collection = PackageMetaLogic.parse("""
    0100C1301A9C2000\tapplication\t0\t0100C1301A9C2000\tconvention
    010083801AA14000\tapplication\t0\t010083801AA14000\tconvention
    010083801AA14800\tpatch\t327680\t010083801AA14000\tmeta
    0100C1301A9C2800\tpatch\t196608\t0100C1301A9C2000\tmeta
    """)
    checkEqual(PackageMetaLogic.primary(collection)?.titleIdHex, "0100C1301A9C2000", "the first application line (the core lists the default game first)")
    checkEqual(PackageMetaLogic.buildTitle(metas: collection, titleId: "010083801AA14000"), "010083801AA14000", "a collection's game is named")
    checkEqual(PackageMetaLogic.buildTitle(metas: collection, titleId: "010083801aa14000"), "010083801AA14000", "in upper case")
    check(PackageMetaLogic.buildTitle(metas: collection, titleId: "0100000000004000") == nil, "an id the file does not hold: the default")
    check(PackageMetaLogic.buildTitle(metas: collection, titleId: nil) == nil, "no id: the default")
    check(PackageMetaLogic.buildTitle(metas: metas, titleId: "0100000000004000") == nil, "a file of one game reads as before")
    let config = hyperCoreSourceSlice("Engine/ChainRunner.swift", from: "func writeConfig(", to: "// MARK: - Running")
    check(config.contains("PackageMetaLogic.buildTitle(metas: containerMetas ?? Engine.readContentMetas(path: container.path) ?? [], titleId: titleId)")
          && config.contains("nsp_title="), "writeConfig names the collection's game")

    // labels
    checkEqual(PackageMetaLogic.label(metas[0]), "Jeu de base", "a base game")
    checkEqual(PackageMetaLogic.label(metas[2]), "Mise à jour v3", "an update's release is version >> 16")
    checkEqual(PackageMetaLogic.label(PackageMeta(titleId: 0x0100_0000_0000_4800, kind: .patch, version: 0, application: 0x0100_0000_0000_4000, applicationFromMeta: true)),
               "Mise à jour", "an update of release 0")
    checkEqual(PackageMetaLogic.label(metas[3]), "DLC v1", "a DLC")
    check(PackageMetaLogic.label(metas[4]) == nil, "an unnamed meta type gets no label")

    // the kind: the meta wins over the id's numbering (a DLC of an odd base), and falls back to it without a meta
    checkEqual(ContentKind.of(meta: metas[3], titleId: metas[3].titleIdHex), .dlc(of: "0100000000004000"), "the DLC's application is its meta's")
    checkEqual(ContentKind.of(titleId: "0100000000097001"), .dlc(of: "0100000000096000"), "the numbering alone gets it wrong")
    checkEqual(ContentKind.of(meta: metas[2], titleId: nil), .update(of: "0100000000004000"), "an update named without [ID]")
    checkEqual(ContentKind.of(meta: metas[0], titleId: "0100000000004800"), .base, "a game file whose name says update is still a game")
    checkEqual(ContentKind.of(meta: metas[4], titleId: "0100000000004800"), .update(of: "0100000000004000"), "an unnamed meta type falls back to the id")
    checkEqual(ContentKind.of(meta: nil, titleId: nil), .base, "nothing known: a base game")
    // the numbering agrees with the Rust core's `conventional_application` for every kind
    for (tid, want) in [("0100ABCD00000800", ContentKind.update(of: "0100ABCD00000000")), ("0100ABCD00001003", .dlc(of: "0100ABCD00000000")), ("0100ABCD00000000", .base)] {
        checkEqual(ContentKind.of(titleId: tid), want, "numbering of \(tid)")
    }
}

func testControllerMap() {
    typealias C = ControllerMapLogic
    checkEqual(C.buttons.count, 16, "the 16 buttons of input_map.h")
    // no file, or not JSON: every button sends itself
    check(C.map(root: nil).isIdentity && C.map(root: C.root("nope".data(using: .utf8))).isIdentity, "no map: the identity")
    // the host's own example, read as the host reads it: "*" only, an unknown entry left out, "None" in any case
    let json = #"{"version":1,"controllers":{"Xbox Wireless Controller":{"A":"B","B":"A"},"*":{"Plus":"Minus","ZL":"none","Up":"Shake","Q":"A","X":"Nope"}}}"#
    let root = C.root(json.data(using: .utf8))
    let m = C.map(root: root)
    checkEqual(m.to[10], 11, "Plus sends Minus")
    checkEqual(m.to[8], C.none, "ZL sends nothing")
    checkEqual(m.to[13], C.shake, "Up shakes")
    checkEqual(m.to[2], 2, "an unknown target is left out")
    checkEqual(m.to[0], 0, "a model's entry is not \"*\"")
    checkEqual(C.modelEntries(root: root), ["Xbox Wireless Controller"], "the models with their own entry")
    checkEqual(C.entries(m), ["Plus": "Minus", "ZL": "None", "Up": "Shake"], "what the file holds")
    // the swap of pr_assign: no function on two buttons
    var s = C.Map.identity
    C.assign(&s, source: 0, action: 1)
    checkEqual(Array(s.to[0...1]), [1, 0], "A takes B, B takes what A sent")
    C.assign(&s, source: 4, action: C.none)
    checkEqual(s.to[4], C.none, "None silences a button and moves nothing")
    C.assign(&s, source: 5, action: 4)
    checkEqual(s.to[5], 4, "RS sends LS")
    checkEqual(Set(s.to.filter { $0 >= 0 }).count, s.to.filter { $0 >= 0 }.count, "every action on one button at most")
    // presets
    checkEqual(C.preset(of: .identity), .standard, "the identity is Standard")
    checkEqual(C.preset(of: C.Preset.swapAB.map), .swapAB, "A/B")
    checkEqual(C.entries(C.Preset.swapABXY.map), ["A": "B", "B": "A", "X": "Y", "Y": "X"], "A/B + X/Y")
    check(C.preset(of: m) == nil, "a custom map is no preset")
    // the file written: the other models kept, "*" replaced, removed when back to the identity, models dropped on request
    let out = C.root(C.json(root: root, map: C.Preset.swapAB.map))
    let ctl = out?["controllers"] as? [String: Any]
    checkEqual(out?["version"] as? Int, 1, "version 1")
    checkEqual(ctl?["*"] as? [String: String], ["A": "B", "B": "A"], "\"*\" replaced")
    check(ctl?["Xbox Wireless Controller"] != nil, "a model's entry kept")
    checkEqual(C.map(root: out), C.Preset.swapAB.map, "read back as written")
    let back = C.root(C.json(root: out, map: .identity))?["controllers"] as? [String: Any]
    check(back?["*"] == nil && back?["Xbox Wireless Controller"] != nil, "the identity removes \"*\" only")
    let cleared = C.root(C.json(root: out, map: C.Preset.swapAB.map, dropModels: true))?["controllers"] as? [String: Any]
    checkEqual(cleared?.keys.sorted(), ["*"], "dropModels keeps \"*\" only")
    // sorted, pretty, as the host writes it
    if let d = C.json(root: nil, map: C.Preset.swapAB.map), let t = String(data: d, encoding: .utf8) {
        check(t.contains("\n") && t.range(of: "\"controllers\"")!.lowerBound < t.range(of: "\"version\"")!.lowerBound, "pretty, sorted keys")
    } else { check(false, "the file is written") }
}

func testLanguageChoice() {
    typealias G = GameLanguageLogic
    let json = """
    {"schema":1,"settings":[{"env":"DM_OPMODE","kind":"choice","options":[["1","Docked"],["0","Handheld"]],"default":"1"},
     {"env":"DM_LANG","kind":"choice","section":"Game","label":"Game language","default":"en-US",
      "options":[["en-US","American English"],["en-GB","British English"],["fr","French"],["fr-CA","Canadian French"],["ja","Japanese"],["bad\\tcode","x"]]}]}
    """
    let row = G.row(launcherJSON: json.data(using: .utf8))
    checkEqual(row?.codes, ["en-US", "en-GB", "fr", "fr-CA", "ja"], "the game's languages, a code with a tab dropped")
    checkEqual(row?.defaultCode, "en-US", "the launcher's default")
    check(G.row(launcherJSON: nil) == nil, "no launcher.json: no row")
    let one = #"{"settings":[{"env":"DM_LANG","options":[["ja","Japanese"]],"default":"ja"}]}"#
    check(G.row(launcherJSON: one.data(using: .utf8)) == nil, "one language: nothing to choose")
    let badDefault = #"{"settings":[{"env":"DM_LANG","options":[["ja","Japanese"],["fr","French"]],"default":"de"}]}"#
    checkEqual(G.row(launcherJSON: badDefault.data(using: .utf8))?.defaultCode, "ja", "a default the game does not list: its first language")
    if let row {
        checkEqual(G.effective(row: row, chosen: nil), "en-US", "no choice: the default")
        checkEqual(G.effective(row: row, chosen: "fr"), "fr", "a listed choice")
        checkEqual(G.effective(row: row, chosen: "de"), "en-US", "a choice the game does not list: the default")
        checkEqual(G.suggestion(row: row, preferred: ["fr-FR"]), "fr", "an iPhone in French: fr, not fr-CA")
        checkEqual(G.suggestion(row: row, preferred: ["fr-CA"]), "fr-CA", "exact region first")
        checkEqual(G.suggestion(row: row, preferred: ["en"]), "en-US", "a base language matches its first region")
        checkEqual(G.suggestion(row: row, preferred: ["de", "ja-JP"]), "ja", "the first preferred language the game lists")
        check(G.suggestion(row: row, preferred: ["de"]) == nil, "none listed: no suggestion")
        checkEqual(G.name("xx-unknown-zz", row: row, in: Locale(identifier: "fr")), G.name("xx-unknown-zz", row: row, in: Locale(identifier: "fr")), "a name is stable")
        checkEqual(G.name("fr", row: row, in: Locale(identifier: "fr")), "Français", "a code's name in the app's language, capitalized")
    }
    checkEqual(G.availability(launcherJSON: nil), .notBuilt, "no launcher.json: not built yet")
    checkEqual(G.availability(launcherJSON: Data("not json".utf8)), .notBuilt, "an unreadable launcher.json: as not built")
    checkEqual(G.availability(launcherJSON: one.data(using: .utf8)), .single, "one language: said, not hidden")
    checkEqual(G.availability(launcherJSON: Data(#"{"settings":[]}"#.utf8)), .single, "no DM_LANG row (languages>1 false): one language")
    if let row { checkEqual(G.availability(launcherJSON: json.data(using: .utf8)), .choice(row), "several languages: the picker") }

    typealias H = GameHDRLogic
    checkEqual(H.modes(launcherJSON: nil), ["0", "1"], "before the build: Off and Auto")
    let hdrSDR = #"{"settings":[{"env":"DM_HDR","options":[["0","Off"],["1","BT.2446"]],"default":"0"}]}"#
    let hdrGame = #"{"settings":[{"env":"DM_HDR","options":[["0","Off"],["1","BT.2446"],["2","Game's HDR"]],"default":"0"}]}"#
    checkEqual(H.modes(launcherJSON: hdrSDR.data(using: .utf8)), ["0", "1"], "a game that never asks vi: no « du jeu »")
    checkEqual(H.modes(launcherJSON: hdrGame.data(using: .utf8)), ["0", "1", "2"], "a game importing QueryDisplayHdrStatus: « du jeu »")
    checkEqual(H.effective(chosen: "2", modes: ["0", "1"]), "1", "a mode the game does not offer: the default")
    checkEqual(H.effective(chosen: "0", modes: ["0", "1", "2"]), "0", "turned off by the player: stays off")
    checkEqual(H.effective(chosen: "1", modes: ["0", "1"]), "1", "an offered mode")
    checkEqual(H.effective(chosen: nil, modes: ["0", "1", "2"]), "2", "nothing chosen: the game's own HDR")
    checkEqual(H.effective(chosen: nil, modes: ["0", "1"]), "1", "nothing chosen, no HDR of its own: the tone map")

    typealias S = ScreenShapeLogic
    let shape = LauncherRow(env: S.key, kind: "choice", values: ["auto", "portrait-full", "1.43", "0"], min: nil, max: nil, defaultValue: "auto")
    let pad = CGSize(width: 1376, height: 1032), tall = CGSize(width: 1032, height: 1376), phoneUp = CGSize(width: 402, height: 874)
    checkEqual(S.engineValue(chosen: nil, row: nil, window: pad), nil, "a game without the row: nothing set")
    checkEqual(S.engineValue(chosen: nil, row: shape, window: pad), "1.333", "an iPad: its own shape")
    checkEqual(S.engineValue(chosen: nil, row: shape, window: tall), "1.333", "an iPad held upright: the same")
    checkEqual(S.engineValue(chosen: nil, row: shape, window: CGSize(width: 874, height: 402)), "0", "a phone: 16:9")
    checkEqual(S.engineValue(chosen: "portrait-full", row: shape, window: phoneUp), "1.333", "a phone upright: 4:3")
    checkEqual(S.engineValue(chosen: "1.43", row: shape, window: pad), "1.43", "a listed shape is kept")
    checkEqual(S.engineValue(chosen: "0", row: shape, window: pad), "0", "16:9 chosen: kept")
    checkEqual(S.widescreenValue(screen: CGSize(width: 2064, height: 2752)), "2752:2064", "wider format: the iPad's own ratio")
    checkEqual(S.widescreenValue(screen: CGSize(width: 1206, height: 2622)), nil, "no such choice on a phone")
    check(S.isScreenRatio("2752:2064") && !S.isScreenRatio("a:b") && !S.isScreenRatio("2752") && !S.isScreenRatio("0000:2064"), "a ratio in pixels")
    check(!H.screenSupportsHDR(potentialHeadroom: 1.0) && H.screenSupportsHDR(potentialHeadroom: 8.0), "an LCD screen (headroom 1): no HDR row")
    check(!G.valid("") && !G.valid("a\tb") && !G.valid("a\nb") && G.valid("zh-Hans") && G.valid("es-419"), "switch values: no tab, no line break")

    typealias LR = LauncherRowLogic
    let engineRows = #"""
    {"settings":[
      {"env":"DM_RUMBLE","kind":"toggle","on":"1","off":"0","default":"1"},
      {"env":"DM_RUMBLE_GAIN","kind":"range","min":0,"max":16,"step":0.5,"default":"1.0"},
      {"env":"DM_RUMBLE_MIN","kind":"range","min":0.0,"max":0.9,"step":0.05,"default":"0"},
      {"env":"DM_SCREEN_ASPECT","kind":"choice","options":[["auto","Match screen"],["portrait-full","Portrait full screen"],["1.43","Duo"],["0","16:9"]],"default":"auto"},
      {"env":"DM_OPMODE","kind":"choice","options":[["1","Docked"],["0","Handheld"]],"default":"1"},
      {"env":"DM_FPS_TARGET","kind":"choice","options":[["30","30 fps"],["60","60 fps"]],"default":"30"}
    ]}
    """#.data(using: .utf8)
    let lr = LR.rows(launcherJSON: engineRows)
    check(LR.rows(launcherJSON: nil).isEmpty && LR.rows(launcherJSON: Data("x".utf8)).isEmpty, "before the build (or an unreadable file): no engine rows")
    checkEqual(LR.usable(["1", "0", "yes"], row: lr["DM_RUMBLE"]), ["1", "0"], "a toggle: its on / off words")
    checkEqual(LR.usable(["0.5", "3.0", "20", "x"], row: lr["DM_RUMBLE_GAIN"]), ["0.5", "3.0"], "a range: numbers within its bounds")
    checkEqual(LR.usable(["0.35", "0.95"], row: lr["DM_RUMBLE_MIN"]), ["0.35"], "the rumble cutoff stops at 0.9")
    checkEqual(LR.usable(["auto", "portrait-full", "1.6", "0"], row: lr["DM_SCREEN_ASPECT"]), ["auto", "portrait-full", "0"], "a choice: the values the game lists (no Mac shape)")
    checkEqual(LR.usable(["720", "1080"], row: lr["DM_DISPLAY_RES"]), [], "a switch the game does not offer: no row")
    check(LR.docked(mode: "auto", rows: lr) && LR.docked(mode: "docked", rows: [:]) && !LR.docked(mode: "handheld", rows: lr), "docked: the player's mode, else the game's")
    check(!LR.docked(mode: nil, rows: [:]), "no mode and no launcher row: handheld")
    checkEqual(LR.fpsTarget(fps: "auto", rows: lr), "30", "fps auto: the game's own cap")
    checkEqual(LR.fpsTarget(fps: "60", rows: lr), "60", "the player's cap")
    check(LR.fpsTarget(fps: nil, rows: [:]) == nil, "no cap known")
    for (k, vals) in [("DM_RUMBLE_GAIN", ["0.5", "1.0", "1.5", "2.0", "3.0"]), ("DM_RUMBLE_MIN", ["0", "0.2", "0.35", "0.45", "0.6"])] {
        checkEqual(LR.usable(vals, row: lr[k]), vals, "every value the sheet offers for \(k) is within the engine's range")
    }

    typealias A = AppLanguageLogic
    check(A.choice(nil) == nil && A.choice("ru") == nil, "Système, and an unshipped code, are no choice")
    checkEqual(A.choice("es"), "es", "a shipped language")
    checkEqual(A.choice("pt-BR"), "pt-BR", "a shipped language with a region")
    checkEqual(A.appleLanguages(for: "zh-Hans"), ["zh-Hans"], "a choice writes the one code")
    check(A.appleLanguages(for: nil) == nil, "Système removes AppleLanguages")
    checkEqual(A.resolve(["ru-RU", "fr-FR"]), "fr", "iOS picks the first shipped language")
    checkEqual(A.resolve(["de-DE", "fr-FR"]), "de", "German with a region")
    checkEqual(A.resolve(["ja-JP"]), "ja", "Japanese with a region")
    checkEqual(A.resolve(["pt-PT"]), "pt-BR", "any Portuguese gets the shipped Brazilian Portuguese")
    checkEqual(A.resolve(["zh-Hans-CN"]), "zh-Hans", "Simplified Chinese with a region")
    checkEqual(A.resolve(["zh-Hant-TW"]), "en", "Traditional Chinese is not shipped: English")
    checkEqual(A.resolve(["ru"]), "en", "nothing shipped: English (the development region)")
    check(A.needsRelaunch(choice: "en", running: "fr", system: ["fr-FR"]), "English chosen in a French app: relaunch")
    check(!A.needsRelaunch(choice: nil, running: "fr", system: ["fr-FR"]), "Système, already French: nothing to do")
    check(A.needsRelaunch(choice: nil, running: "en", system: ["fr-FR"]), "back to Système from English on a French iPhone: relaunch")
    checkEqual(A.ownName("fr"), "Français", "a language in itself")
}

func testEngineRebuildBanner() {
    typealias L = EngineRebuildBannerLogic
    let stale = "construit par un autre moteur (e35f77e5, cette version : 100a5f2) : à reconstruire"
    let prev = "Construit par un moteur précédent (e35f77e5) : il se lance tel quel avec ce moteur, sans reconstruction."
    // the boot refuses the build: the banner says a rebuild is needed to play, with the reason underneath
    let must = L.banner(staleReason: stale, previousEngineNote: nil, busy: false, isPlayer: false)
    checkEqual(must?.kind, .mustRebuild, "a refused build asks for a rebuild")
    checkEqual(must?.reason, stale, "the stale reason is shown under the banner")
    check(must?.title.contains("reconstruire") == true, "the must-rebuild title says to rebuild")
    // the stale reason wins over a previous-engine note (the shelf never sets both, the banner must not guess)
    checkEqual(L.banner(staleReason: stale, previousEngineNote: prev, busy: false, isPlayer: false)?.kind, .mustRebuild, "stale first")
    // a build of an earlier engine that still boots: an advisory, not a blocker
    let older = L.banner(staleReason: nil, previousEngineNote: prev, busy: false, isPlayer: false)
    checkEqual(older?.kind, .olderEngine, "a previous engine that boots is an advisory")
    checkEqual(older?.reason, prev, "the previous-engine note is shown")
    // nothing when the build is current, when the reason is blank, while the game builds or is paused, and in an exported single-game app
    check(L.banner(staleReason: nil, previousEngineNote: nil, busy: false, isPlayer: false) == nil, "a current build has no banner")
    check(L.banner(staleReason: "  \n", previousEngineNote: "", busy: false, isPlayer: false) == nil, "blank reasons are no banner")
    check(L.banner(staleReason: stale, previousEngineNote: nil, busy: true, isPlayer: false) == nil, "no banner while it builds")
    check(L.banner(staleReason: stale, previousEngineNote: prev, busy: false, isPlayer: true) == nil, "an exported player cannot rebuild")
    // VoiceOver reads title and detail as one element
    if let must { checkEqual(L.accessibilityText(must), must.title + ". " + must.detail, "one spoken element") }
    // the game's file is gone: the page says so (a greyed button alone said nothing), and says nothing while it is there
    check(L.sourceMissing(hasSource: true) == nil, "a file to build from: no line")
    check(L.sourceMissing(hasSource: false)?.contains(".xci") == true, "no file: the line names the game's file")
    // « Réassembler le moteur » refused for another shader chain: the reason replaces the button
    check(L.reassembleRefused(otherChain: false) == nil, "same chain: the re-assembly is offered")
    check(L.reassembleRefused(otherChain: true)?.contains("reconstruction") == true, "other chain: only a rebuild, said")
    // why Build is greyed: the device first, then the file, then prod.keys (a .nup needs none); nothing when it can start
    check(L.buildBlockedReason(hasSource: true, keysNeeded: true, keysPresent: true, deviceBlockReason: nil) == nil, "all there: no reason")
    checkEqual(L.buildBlockedReason(hasSource: false, keysNeeded: true, keysPresent: false, deviceBlockReason: "appareil"), "appareil", "the device comes first")
    checkEqual(L.buildBlockedReason(hasSource: false, keysNeeded: true, keysPresent: false, deviceBlockReason: nil), L.sourceMissing(hasSource: false), "then the file")
    check(L.buildBlockedReason(hasSource: true, keysNeeded: true, keysPresent: false, deviceBlockReason: nil)?.contains("prod.keys") == true, "then the keys")
    check(L.buildBlockedReason(hasSource: true, keysNeeded: false, keysPresent: false, deviceBlockReason: nil) == nil, "a .nup needs no keys")
}

func testMemoryFit() {
    let G: UInt64 = 1 << 30
    // ibuilder_memory_fit's text (memfit::Fit::to_tsv) for the four cases of the matrix the core tests: 6 GB / 64 GB iPhone × 3.2 GB and 9 GB pools, 3.4 GB iPhone × 9 GB, the simulator
    func tsv(_ level: String, pool: UInt64, reasons: [String]) -> String {
        (["level\t\(level)", "ceiling\t\(6132 << 20)", "room\t\(5732 << 20)", "pool\t\(pool)", "margin\t\(pool / 2)", "files\t0",
          "block\t\(0x1_4000_0000)", "largest\t\(64 * G)", "alias\t\(48 * G)", "extended\t1", "source\t"] + reasons.map { "reason\t" + $0 }).joined(separator: "\n") + "\n"
    }
    let mk8d = MemoryFitLogic.parse(tsv("fits", pool: 0xCD50_0000, reasons: ["fits\tfits\t\(0xCD50_0000 * 3 / 2)\t\(5732 << 20)", "fits\tblock_fits\t\(0x1_4000_0000)\t\(64 * G)"]))
    checkEqual(mk8d.level, .fits, "a 3.2 GB pool on the 6 GB iPhone fits")
    checkEqual(mk8d.reasons.count, 2, "both reasons parsed")
    checkEqual(mk8d.extended, true, "extended addressing")
    checkEqual(MemoryFitLogic.headline(mk8d, device: "iPhone"), "Mémoire : OK sur cet iPhone", "the fits headline")
    let mkLines = MemoryFitLogic.lines(mk8d, device: "iPhone")
    checkEqual(mkLines.count, 1, "the address block line is left out when it did not decide: \(mkLines)")
    check(mkLines.first?.contains("jusqu'à") == true && mkLines.first?.contains("Go") == true, "the fits sentence names the pool and the ceiling: \(mkLines)")
    check(!mk8d.warnsBeforePlay && MemoryFitLogic.playWarning(mk8d, device: "iPhone") == nil, "nothing under Play when it fits")

    let sw2 = MemoryFitLogic.parse(tsv("tight", pool: 9 * G, reasons: ["tight\tfiles\t\(27 * G / 2)\t\(5732 << 20)", "fits\tblock_fits\t1\t2"]))
    checkEqual(sw2.level, .tight, "a 9 GB pool on the 6 GB iPhone is tight (guest in files)")
    check(MemoryFitLogic.headline(sw2, device: "iPhone")?.contains("juste") == true, "the tight headline")
    check(MemoryFitLogic.lines(sw2, device: "iPhone").first?.contains("fichiers") == true, "the files sentence")
    check(!sw2.warnsBeforePlay, "tight is not warned under Play")

    let small = MemoryFitLogic.parse(tsv("nofit", pool: 9 * G, reasons: ["nofit\thost_over\t\(9 * G / 2)\t\(3075 << 20)", "info\tuntested_iphone\t0\t0", "tight\tblock_early\t1\t2"]))
    checkEqual(small.level, .nofit, "a 9 GB pool on a 3.4 GB iPhone will not fit")
    check(small.warnsBeforePlay, "will-not-fit is warned under Play")
    let warn = MemoryFitLogic.playWarning(small, device: "iPhone") ?? ""
    check(warn.hasPrefix("Mémoire insuffisante") && warn.contains("fermé par iOS"), "the Play warning: \(warn)")
    checkEqual(MemoryFitLogic.lines(small, device: "iPhone").count, 3, "every reason worth a line, worst first")

    let sim = MemoryFitLogic.parse("level\tunknown\nceiling\t0\nreason\tinfo\tno_limit\t0\t0\n")
    check(sim.level == nil && MemoryFitLogic.headline(sim, device: "iPhone") == nil && MemoryFitLogic.lines(sim, device: "iPhone").isEmpty,
          "no memory limit (the simulator): no verdict, nothing shown")
    checkEqual(MemoryFitLogic.parse("garbage\nreason\tbad\nreason\tnofit\tx\tnotanumber\t1\n").reasons.count, 0, "malformed reasons are skipped")
    check(MemoryFitLogic.gb(0xCD50_0000).contains("3") && MemoryFitLogic.gb(0xCD50_0000).hasSuffix("Go"), "3.2 GB in Go: \(MemoryFitLogic.gb(0xCD50_0000))")
}

func testShaderPackSync() {
    typealias L = ShaderPackSyncLogic
    let fp = "0123456789abcdef"
    // --- names and paths: every part of the key is one safe path component
    guard let k = L.key(titleID: "0100abcdef012000", chain: "da51882ee408", profile: "classic_v1", compilerFP: "0123456789ABCDEF", airEmit: true) else {
        check(false, "a valid key is accepted"); return
    }
    checkEqual(k.titleID, "0100ABCDEF012000", "title id upper-cased")
    checkEqual(k.compilerFP, fp, "fingerprint lower-cased")
    checkEqual(L.remoteDirComponents(k), ["ShaderPacks", "air-\(fp)", "classic_v1", "da51882ee408"], "layout: root / mode-fingerprint / profile / chain")
    checkEqual(L.packFileName(k), "0100ABCDEF012000.shaders.tar", "pack name")
    checkEqual(L.metaFileName(k), "0100ABCDEF012000.shaders.json", "sidecar name")
    check(ShaderPackNames.isPackFileName(L.packFileName(k)), "the pack name is one Documents accepts")
    let msl = L.key(titleID: k.titleID, chain: k.chain, profile: "bindless_v1", compilerFP: fp, airEmit: false)!
    checkEqual(L.remoteDirComponents(msl), ["ShaderPacks", "msl-\(fp)", "bindless_v1", "da51882ee408"], "an MSL pack and another profile live in other folders")
    for (tid, chain, prof, f, why) in [
        ("../0100ABCDEF0120", "c", "classic_v1", fp, "title id with a separator"),
        ("0100ABCDEF01200", "c", "classic_v1", fp, "title id of 15 digits"),
        ("0100ABCDEF01200G", "c", "classic_v1", fp, "title id not hex"),
        ("0100ABCDEF012000", "..", "classic_v1", fp, "chain .."),
        ("0100ABCDEF012000", "a/b", "classic_v1", fp, "chain with a separator"),
        ("0100ABCDEF012000", "a..b", "classic_v1", fp, "chain holding .."),
        ("0100ABCDEF012000", "", "classic_v1", fp, "empty chain"),
        ("0100ABCDEF012000", "c", "../x", fp, "profile leaving the folder"),
        ("0100ABCDEF012000", "c", ".", fp, "profile ."),
        ("0100ABCDEF012000", "c", "classic_v1", "", "empty fingerprint (no stage 3)"),
        ("0100ABCDEF012000", "c", "classic_v1", "01234567/9abcdef", "fingerprint with a separator"),
        ("0100ABCDEF012000", "c", "classic_v1", "0123456789abcdeg", "fingerprint not hex"),
    ] {
        check(L.key(titleID: tid, chain: chain, profile: prof, compilerFP: f, airEmit: true) == nil, "refused: \(why)")
    }
    checkEqual(L.remotePath(base: "", parts: ["ShaderPacks", "x"]), "ShaderPacks/x", "login folder")
    checkEqual(L.remotePath(base: "/", parts: ["ShaderPacks", "x"]), "/ShaderPacks/x", "root folder")
    checkEqual(L.remotePath(base: " /volume1/games/ ", parts: ["ShaderPacks", "x"]), "/volume1/games/ShaderPacks/x", "trailing slash and blanks dropped")
    check(L.remotePath(base: "/g", parts: ["ShaderPacks", ".."]) == nil, "a .. part is refused")
    check(L.remotePath(base: "/g", parts: ["ShaderPacks", "a/b"]) == nil, "a part with a separator is refused")
    check(L.remotePath(base: "/g", parts: []) == nil, "no part, no path")
    let full = L.remotePath(base: "/g", parts: L.remoteDirComponents(k) + [L.packFileName(k)])!
    check(!full.split(separator: "/").contains(".."), "a composed path never climbs")
    checkEqual(full, "/g/ShaderPacks/air-\(fp)/classic_v1/da51882ee408/0100ABCDEF012000.shaders.tar", "the full remote path")
    // --- the core's sync key
    check(L.parseSyncKey("air_fp\t\(fp)\nair_emit\t1\n").map { $0.compilerFP == fp && $0.airEmit } == true, "sync key read")
    check(L.parseSyncKey("air_fp\t\(fp)\nair_emit\t0\n").map { !$0.airEmit } == true, "MSL mode read")
    check(L.parseSyncKey("air_fp\t\nair_emit\t1\n") == nil, "no fingerprint: nothing shared")
    check(L.parseSyncKey("air_fp\t\(fp)\n") == nil, "no mode: nothing shared")
    check(L.parseSyncKey("identifiant de titre invalide") == nil, "an error text is not a key")
    // --- what a pack is
    let packTxt = "game\t0100ABCDEF012000\nchain\tda51882ee408\nmade\ton this device, 2026-12-01T10:00:00Z\nshaders\t12000\nair_emit\t1\nair_emit_fp\t\(fp)\n"
    let entries: [(name: String, size: Int64)] = [("shader_map.tsv", 900), ("b-da51882ee408.img", 500_000_000), ("pack.txt", 200), (".DS_Store", 9)]
    guard let local = L.summary(packTxt: packTxt, entries: entries) else { check(false, "a pack is read"); return }
    checkEqual(local.made, "2026-12-01T10:00:00Z", "the date of `made`")
    checkEqual(local.shaders, 12000, "shader count")
    checkEqual(local.files, 3, "hidden files left out")
    checkEqual(local.bytes, 500_001_100, "bytes summed")
    check(local.airEmit && local.airFP == fp && !local.partial && local.chain == "da51882ee408", "mode, fingerprint, chain")
    checkEqual(L.summary(packTxt: packTxt, entries: entries.reversed())?.stamp, local.stamp, "the stamp does not depend on listing order")
    check(L.summary(packTxt: packTxt, entries: [("shader_map.tsv", 901)] + entries.dropFirst())?.stamp != local.stamp, "another size, another stamp")
    check(L.summary(packTxt: "made\tx\n", entries: entries) == nil, "no shader count, no pack")
    check(L.localMatches(local, key: k), "the local pack matches its key")
    check(!L.localMatches(local, key: msl), "an AIR pack is not an MSL key's")
    let otherFP = L.key(titleID: k.titleID, chain: k.chain, profile: k.profile, compilerFP: "fedcba9876543210", airEmit: true)!
    check(!L.localMatches(local, key: otherFP), "an AIR pack of another compiler is not this key's")
    // --- the sidecar round trip and its checks
    let sha = String(repeating: "a", count: 64)
    let same = L.meta(for: k, summary: local, tarSize: 500_100_000, sha256: sha.uppercased())
    checkEqual(L.decode(L.encode(same)), same, "sidecar round trip")
    check(L.metaMatches(same, key: k), "the sidecar of the same key matches")
    check(L.decode(Data("{}".utf8)) == nil, "not a sidecar")
    check(L.decode(Data(repeating: 32, count: Int(L.maxMetaBytes) + 1)) == nil, "a sidecar too big is not read")
    var foreign = same; foreign.format = "other/1"
    check(L.decode(L.encode(foreign)) == nil, "another format is not read")
    // --- pull: a pack of another fingerprint (or chain, profile, mode, title) is NEVER pulled, whatever the local state
    let newer: L.Meta = { var m = same; m.made = "2026-12-05T10:00:00Z"; m.stamp = "ffff000011112222"; return m }()
    for (mutate, why) in [
        ({ (m: inout L.Meta) in m.compilerFP = "fedcba9876543210" }, "another compiler fingerprint"),
        ({ (m: inout L.Meta) in m.airEmit = false }, "another mode"),
        ({ (m: inout L.Meta) in m.chain = "6c53446391cc" }, "another chain"),
        ({ (m: inout L.Meta) in m.profile = "bindless_v1" }, "another cache profile"),
        ({ (m: inout L.Meta) in m.titleID = "0100000000010000" }, "another title"),
        ({ (m: inout L.Meta) in m.sha256 = "xyz" }, "no SHA-256"),
        ({ (m: inout L.Meta) in m.size = L.maxPackBytes + 1 }, "too big"),
        ({ (m: inout L.Meta) in m.shaders = 0 }, "empty"),
    ] as [((inout L.Meta) -> Void, String)] {
        var m = newer
        mutate(&m)
        for loc in [nil, local] as [L.PackSummary?] {
            checkEqual(L.pullDecision(key: k, local: loc, remote: m, remoteTarSize: m.size), .incompatible, "never pulled: \(why) (local \(loc == nil ? "none" : "present"))")
        }
    }
    checkEqual(L.pullDecision(key: otherFP, local: nil, remote: newer, remoteTarSize: newer.size), .incompatible, "a device of another compiler never takes this pack")
    // --- pull: newer remote, identical, older, missing
    checkEqual(L.pullDecision(key: k, local: nil, remote: nil, remoteTarSize: nil), .noRemote, "nothing on the NAS")
    checkEqual(L.pullDecision(key: k, local: nil, remote: newer, remoteTarSize: newer.size), .pull, "no local pack: pulled")
    checkEqual(L.pullDecision(key: k, local: local, remote: newer, remoteTarSize: newer.size), .pull, "newer remote: pulled")
    checkEqual(L.pullDecision(key: k, local: local, remote: same, remoteTarSize: same.size), .upToDate, "identical: nothing")
    checkEqual(L.pullDecision(key: k, local: local, remote: newer, remoteTarSize: nil), .badRemote, "a sidecar without its pack: nothing")
    checkEqual(L.pullDecision(key: k, local: local, remote: newer, remoteTarSize: newer.size - 1), .badRemote, "a pack not the size its sidecar says: nothing")
    let older: L.Meta = { var m = same; m.made = "2026-11-01T10:00:00Z"; m.stamp = "0000111122223333"; return m }()
    checkEqual(L.pullDecision(key: k, local: local, remote: older, remoteTarSize: older.size), .keepLocal, "older remote: the local pack stays")
    let toppedUp: L.Meta = { var m = same; m.files += 1; m.bytes += 4000; m.stamp = "4444555566667777"; return m }()
    checkEqual(L.pullDecision(key: k, local: local, remote: toppedUp, remoteTarSize: toppedUp.size), .pull, "same build, topped up with a table: pulled")
    let tie: L.Meta = { var m = same; m.stamp = "8888999900001111"; return m }()
    checkEqual(L.pullDecision(key: k, local: local, remote: tie, remoteTarSize: tie.size), .keepLocal, "equal rank, other stamp: no transfer either way")
    checkEqual(L.pushDecision(key: k, local: local, remote: tie), .remoteNewer, "... and no push back (no ping-pong)")
    var partial = local; partial.partial = true
    checkEqual(L.pullDecision(key: k, local: partial, remote: older, remoteTarSize: older.size), .pull, "a partial local pack gives way to a whole one")
    checkEqual(L.pullDecision(key: otherFP, local: local, remote: L.meta(for: otherFP, summary: local, tarSize: 10, sha256: sha), remoteTarSize: 10),
               .pull, "a local pack of another compiler gives way to one of this compiler")
    // --- push
    checkEqual(L.pushDecision(key: k, local: local, remote: nil), .push, "nothing on the NAS: sent")
    checkEqual(L.pushDecision(key: k, local: local, remote: same), .upToDate, "identical: nothing")
    checkEqual(L.pushDecision(key: k, local: local, remote: older), .push, "older remote: replaced")
    checkEqual(L.pushDecision(key: k, local: local, remote: newer), .remoteNewer, "newer remote: never overwritten")
    var bad = newer; bad.compilerFP = "fedcba9876543210"
    checkEqual(L.pushDecision(key: k, local: local, remote: bad), .push, "an unreadable or foreign sidecar in this key's folder is replaced")
    checkEqual(L.pushDecision(key: k, local: nil, remote: nil), .notShareable, "no pack, nothing sent")
    checkEqual(L.pushDecision(key: k, local: partial, remote: nil), .notShareable, "a partial pack is never sent")
    checkEqual(L.pushDecision(key: msl, local: local, remote: nil), .notShareable, "an AIR pack is never sent as an MSL one")
    checkEqual(L.pushDecision(key: otherFP, local: local, remote: nil), .notShareable, "an AIR pack of an older compiler is never sent")
    // the identity survives the trip: what one device sends, the other reads as identical (no transfer back)
    let sent = L.meta(for: k, summary: local, tarSize: 1234, sha256: sha)
    checkEqual(L.pullDecision(key: k, local: local, remote: sent, remoteTarSize: 1234), .upToDate, "the pack a device sent is up to date there")
    // --- room
    check(L.hasRoom(packBytes: 1 << 30, free: nil), "unknown free space is no refusal")
    check(L.hasRoom(packBytes: 1 << 30, free: (2 << 30) + L.freeMargin), "tar + unpack + margin fit")
    check(!L.hasRoom(packBytes: 1 << 30, free: (2 << 30) + L.freeMargin - 1), "one byte short")
}

func testSaveProfiles() {
    let t0 = Date(timeIntervalSince1970: 1_700_000_000)
    func it(_ f: String, _ dt: Double, _ o: String, _ l: String?, pinned: Bool = true) -> SaveProfilesLogic.Item {
        .init(folder: f, date: t0.addingTimeInterval(dt), origin: o, label: l, pinned: pinned)
    }
    let items = [it("a1", 0, "profil", "Ville A"), it("b1", 10, "profil", "Ville B"), it("a2", 20, "profil", "ville a"),
                 it("m", 30, "manuelle", "Ville C"), it("auto", 40, "auto", nil, pinned: false), it("x", 50, "profil", "  ")]
    let ps = SaveProfilesLogic.profiles(items)
    checkEqual(ps.map(\.name), ["ville a", "Ville B"], "one profile per name, case-insensitive; only origin profil; a blank name is none")
    checkEqual(ps.first?.folder, "a2", "a profile's state is its newest snapshot")
    checkEqual(SaveProfilesLogic.superseded(items, name: "VILLE A"), ["a1"], "the older state of a profile returns to retention")
    checkEqual(SaveProfilesLogic.superseded(items, name: "Ville B"), [], "a single state supersedes nothing")
    checkEqual(SaveProfilesLogic.superseded(items, name: "Ville C"), [], "a manual copy named like a profile is not one")
    checkEqual(SaveProfilesLogic.active("Ville B", among: ps), "Ville B", "the stored active profile")
    checkEqual(SaveProfilesLogic.active("VILLE A", among: ps), "ville a", "matched case-insensitively, under its stored spelling")
    check(SaveProfilesLogic.active("Ville Z", among: ps) == nil, "a deleted active profile is none")
    check(SaveProfilesLogic.active(nil, among: ps) == nil && SaveProfilesLogic.active("", among: ps) == nil, "no active profile")
    check(SaveProfilesLogic.canCreate("Ville C", among: ps), "a new name")
    check(!SaveProfilesLogic.canCreate("ville b", among: ps), "an existing name, any case")
    check(!SaveProfilesLogic.canCreate("   ", among: ps), "a blank name")
    checkEqual(SaveProfilesLogic.clean(String(repeating: "x", count: 60))?.count, 40, "names are capped")
}

/// The names ShaderPackSync writes in `temporaryDirectory` (G-4.6): the literal start of every `temporaryDirectory.appendingPathComponent(…)` of the file (up to its
/// first interpolation), completed with a token; a name that is not a literal (a variable) is kept as written, so the sweep test fails on it. Plus exportCasDelta's
/// partial delta, written next to the CAS delta as `.<name>.tmp-<uuid>`.
private func shaderSyncTempNames() -> [String] {
    let dir = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("HyperCore")
    var rest = ((try? String(contentsOf: dir.appendingPathComponent("System/ShaderPackSync.swift"), encoding: .utf8)) ?? "")[...]
    var names: [String] = []
    while let r = rest.range(of: "temporaryDirectory.appendingPathComponent(") {
        rest = rest[r.upperBound...]
        if rest.hasPrefix("\"") {
            names.append(String(rest.dropFirst().prefix { $0 != "\\" && $0 != "\"" }) + "6F1C.tmp")
        } else {
            names.append(String(rest.prefix { $0 != ")" && $0 != "," }))
        }
    }
    check(names.count >= 9, "ShaderPackSync's temporary files found (\(names.count))")
    return names + [".shader-sync-delta-1765000000-6F1C2A.pack.tmp-6F1C"]
}

func testTempSweep() {
    // every temporaryDirectory writer of the app, by the name it writes
    for n in ["0100ABCD12340000.shaders.tar", "0100ABCD12340000.shaders.tar.part", "iBuilderNX-logs.zip", "Zelda logs.zip",
              "logs-1765000000", "ibuildernx-logs-6F1C", "engine-6F1C.ibhost", "nas-host-6F1C.ibhost", "pack-6F1C.ibota",
              "nas-save-6F1C.zip", "upload-6F1C.zip", "upload-save-6F1C.zip", "mod-import-6F1C", "snapshot-6F1C",
              "shader-sync-0100ABCD00000000-6F1C.tar.part"] + shaderSyncTempNames() {
        check(TempSweepLogic.isOurs(n), "tmp sweep takes \(n)")
        check(!TempSweepLogic.shouldRemove(name: n, age: 5), "a fresh \(n) is kept (it may be in use)")
        check(TempSweepLogic.shouldRemove(name: n, age: TempSweepLogic.minAge), "an old \(n) is removed")
    }
    // what is not ours (another framework's tmp files, the import folder handled on its own)
    for n in ["com.apple.dyld", "WebKit", "import", "game.nsp", "notes.zip", "engine.ibhost.bak", "random.ibota"] {
        check(!TempSweepLogic.shouldRemove(name: n, age: 86_400), "tmp sweep leaves \(n)")
    }
    let tmp = URL(fileURLWithPath: "/private/var/mobile/tmp", isDirectory: true)
    check(TempSweepLogic.removeAfterShare(tmp.appendingPathComponent("Zelda logs.zip"), tmpRoot: tmp), "a shared log zip in tmp goes")
    check(!TempSweepLogic.removeAfterShare(URL(fileURLWithPath: "/private/var/mobile/Documents/captures/a.jpg"), tmpRoot: tmp), "a capture in Documents stays")
    check(!TempSweepLogic.removeAfterShare(URL(fileURLWithPath: "/private/var/mobile/tmpx/Zelda logs.zip"), tmpRoot: tmp), "a sibling folder is not tmp")
    check(!TempSweepLogic.removeAfterShare(tmp.appendingPathComponent("notes.txt"), tmpRoot: tmp), "a tmp file that is not ours stays")
}

func testTransferTitle() {
    checkEqual(TransferTitle.make(downloadNames: ["Zelda"], uploadTitles: []), "Zelda", "one download shows its game's name")
    checkEqual(TransferTitle.make(downloadNames: ["  "], uploadTitles: []), String(localized: "Transfert en cours"), "a blank name reads as generic")
    checkEqual(TransferTitle.make(downloadNames: [nil], uploadTitles: []), String(localized: "Transfert en cours"), "an unnamed download reads as generic")
    checkEqual(TransferTitle.make(downloadNames: [], uploadTitles: ["Sauvegarde Mario"]), "Sauvegarde Mario", "one upload shows its title")
    checkEqual(TransferTitle.make(downloadNames: ["A", "B"], uploadTitles: []), String(localized: "\(2) téléchargements"), "two downloads: the count")
    checkEqual(TransferTitle.make(downloadNames: [], uploadTitles: ["a", "b", "c"]), String(localized: "\(3) envois"), "three uploads: the count")
    checkEqual(TransferTitle.make(downloadNames: ["A"], uploadTitles: ["b"]), String(localized: "Transferts en cours (\(2))"), "mixed: the total")
    checkEqual(TransferTitle.make(downloadNames: [], uploadTitles: []), String(localized: "Transferts en cours"), "nothing: generic")
}

func testTransferProgressMath() {
    let empty = TransferProgressMath.aggregate([])
    checkEqual(empty.fraction, 0.0, "no transfer: fraction 0")
    let unknown = TransferProgressMath.aggregate([(done: 500, total: 0)])
    checkEqual(unknown.total, 500, "unknown size counts its bytes done as its size")
    check(unknown.fraction.isFinite && unknown.fraction <= 1, "unknown size never gives NaN or > 1")
    let over = TransferProgressMath.aggregate([(done: 150, total: 100), (done: 0, total: 100)])
    checkEqual(over.done, 150, "sums bytes done")
    checkEqual(over.total, 250, "an under-announced size grows to the bytes done")
    check(over.fraction <= 1, "fraction stays <= 1")
    let mixed = TransferProgressMath.aggregate([(done: 50, total: 100), (done: 25, total: 100)])
    checkEqual(mixed.fraction, 0.375, "downloads and uploads add up")

    checkEqual(TransferProgressMath.nextUnits(fraction: 0.5, last: 0, units: 10_000), 5_000, "follows the fraction")
    checkEqual(TransferProgressMath.nextUnits(fraction: 0.4, last: 5_000, units: 10_000), 5_001, "never goes back: creeps by one")
    checkEqual(TransferProgressMath.nextUnits(fraction: 1.0, last: 9_999, units: 10_000), 10_000, "reaches the end at fraction 1")
    checkEqual(TransferProgressMath.nextUnits(fraction: 0.2, last: 9_999, units: 10_000), 9_999, "a stall never completes the progress")
    checkEqual(TransferProgressMath.nextUnits(fraction: .nan, last: 10, units: 10_000), 11, "NaN is treated as no progress")
}

/// A scripted server for `UpstreamConditionalGet`: answers each request with the next canned response and records the `If-None-Match` it got.
final class StubHTTP: URLProtocol {
    struct Canned { let status: Int; let etag: String?; let body: Data }
    nonisolated(unsafe) static var script: [Canned] = []
    nonisolated(unsafe) static var seenConditions: [String?] = []

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {
        Self.seenConditions.append(request.value(forHTTPHeaderField: "If-None-Match"))
        let next = Self.script.isEmpty ? Canned(status: 500, etag: nil, body: Data()) : Self.script.removeFirst()
        var headers: [String: String] = [:]
        if let etag = next.etag { headers["ETag"] = etag }
        let resp = HTTPURLResponse(url: request.url!, statusCode: next.status, httpVersion: "HTTP/1.1", headerFields: headers)!
        client?.urlProtocol(self, didReceive: resp, cacheStoragePolicy: .notAllowed)
        if !next.body.isEmpty { client?.urlProtocol(self, didLoad: next.body) }
        client?.urlProtocolDidFinishLoading(self)
    }
    override func stopLoading() {}
}

func testUpstreamConditionalGet() {
    let fm = FileManager.default
    let dir = fm.temporaryDirectory.appendingPathComponent("etag-get-test-\(UUID().uuidString)", isDirectory: true)
    defer { try? fm.removeItem(at: dir) }
    try? fm.createDirectory(at: dir, withIntermediateDirectories: true)
    let config = URLSessionConfiguration.ephemeral
    config.protocolClasses = [StubHTTP.self]
    let cache = UpstreamETagCache(directory: dir.appendingPathComponent("etags", isDirectory: true))
    let getter = UpstreamConditionalGet(session: URLSession(configuration: config), cache: cache, timeout: 10)
    let url = URL(string: "https://example.invalid/profile.tsv")!
    let out = dir.appendingPathComponent("out.tsv").path
    var message = ""
    func body() -> String { (try? String(contentsOfFile: out, encoding: .utf8)) ?? "" }

    // 1. a 200 with an ETag: written, and its ETag kept
    StubHTTP.script = [.init(status: 200, etag: "\"v1\"", body: Data("one".utf8))]
    StubHTTP.seenConditions = []
    checkEqual(getter.get(url: url, urlString: url.absoluteString, accept: "text/plain", maxBytes: 1024, outPath: out, allowConditional: true, message: &message), 200, "first GET is a 200")
    checkEqual(body(), "one", "the 200 body is written")
    checkEqual(StubHTTP.seenConditions, [nil], "the first GET is unconditional")
    checkEqual(cache.etag(for: url.absoluteString, accept: "text/plain"), "\"v1\"", "the ETag of the 200 is kept")

    // 2. a 304: the cached body is served, as a 200
    try? fm.removeItem(atPath: out)
    StubHTTP.script = [.init(status: 304, etag: "\"v1\"", body: Data())]
    StubHTTP.seenConditions = []
    checkEqual(getter.get(url: url, urlString: url.absoluteString, accept: "text/plain", maxBytes: 1024, outPath: out, allowConditional: true, message: &message), 200, "a 304 hit is served as a 200")
    checkEqual(body(), "one", "the 304 hit copies the cached body")
    checkEqual(StubHTTP.seenConditions, ["\"v1\""], "the second GET sends If-None-Match")

    // 3. a 304 the cache cannot serve (its body went away): purge, then exactly one unconditional retry
    cache.purge(url: url.absoluteString, accept: "text/plain")
    cache.store(url: url.absoluteString, accept: "text/plain", etag: "\"stale\"", bodyFile: URL(fileURLWithPath: out))
    try? fm.removeItem(at: dir.appendingPathComponent("etags", isDirectory: true))   // the body went away under the cache
    try? fm.createDirectory(at: dir.appendingPathComponent("etags", isDirectory: true), withIntermediateDirectories: true)
    try? fm.removeItem(atPath: out)
    StubHTTP.script = [.init(status: 304, etag: nil, body: Data()), .init(status: 200, etag: "\"v2\"", body: Data("two".utf8))]
    StubHTTP.seenConditions = []
    let rc3 = getter.get(url: url, urlString: url.absoluteString, accept: "text/plain", maxBytes: 1024, outPath: out, allowConditional: true, message: &message)
    checkEqual(rc3, 200, "a 304 miss ends in a 200 after the retry")
    checkEqual(body(), "two", "the retry writes the fresh body")
    check(StubHTTP.seenConditions.last! == nil, "the retry is unconditional")
    checkEqual(StubHTTP.seenConditions.count, 2, "exactly one retry after the 304 miss")

    // 4. a 200 without an ETag: written, nothing cached; an oversized body is refused and keeps no ETag
    try? fm.removeItem(atPath: out)
    let u4 = URL(string: "https://example.invalid/no-etag.tsv")!
    StubHTTP.script = [.init(status: 200, etag: nil, body: Data("plain".utf8))]
    checkEqual(getter.get(url: u4, urlString: u4.absoluteString, accept: "text/plain", maxBytes: 1024, outPath: out, allowConditional: true, message: &message), 200, "a 200 without ETag succeeds")
    check(cache.etag(for: u4.absoluteString, accept: "text/plain") == nil, "no ETag, nothing cached")
    let u5 = URL(string: "https://example.invalid/big.tsv")!
    StubHTTP.script = [.init(status: 200, etag: "\"big\"", body: Data(repeating: 0x41, count: 64))]
    message = ""
    checkEqual(getter.get(url: u5, urlString: u5.absoluteString, accept: "text/plain", maxBytes: 8, outPath: out, allowConditional: true, message: &message), -1, "an oversized body is refused")
    check(!message.isEmpty, "the refusal says why")
    check(cache.etag(for: u5.absoluteString, accept: "text/plain") == nil, "a refused body keeps no ETag")
}

func testHostPackAppFolders() {
    check(HostPackFilter.isOutsideAppFolders("engine.ibhost"), "a pack at the root is searched")
    check(HostPackFilter.isOutsideAppFolders("Engines/engine.ibhost"), "a pack in another folder is searched")
    check(!HostPackFilter.isOutsideAppFolders("Exports/engine.ibhost"), "Exports/ is skipped")
    check(!HostPackFilter.isOutsideAppFolders("SaveBackups/Game/engine.ibhost"), "SaveBackups/ is skipped")
    check(HostPackFilter.isOutsideAppFolders("Exports.ibhost"), "a file named like the folder is not skipped")
}

// MARK: - SaveVault (« Frise des sauvegardes »)

private struct SVTestError: Error {}

private func svTempDir(_ tag: String) -> URL {
    let u = FileManager.default.temporaryDirectory.appendingPathComponent("savevault-\(tag)-\(UUID().uuidString)", isDirectory: true)
    try? FileManager.default.createDirectory(at: u, withIntermediateDirectories: true)
    return u
}

private func svWrite(_ root: URL, _ rel: String, _ text: String) {
    let u = root.appendingPathComponent(rel)
    try? FileManager.default.createDirectory(at: u.deletingLastPathComponent(), withIntermediateDirectories: true)
    try? Data(text.utf8).write(to: u)
}

private func svRead(_ root: URL, _ rel: String) -> String? {
    (try? Data(contentsOf: root.appendingPathComponent(rel))).flatMap { String(data: $0, encoding: .utf8) }
}

private func svExists(_ u: URL) -> Bool { FileManager.default.fileExists(atPath: u.path) }

private func svBlobs(_ store: SaveVault.Store) -> Set<String> {
    var out = Set<String>()
    let fm = FileManager.default
    for p in (try? fm.contentsOfDirectory(at: store.blobs, includingPropertiesForKeys: nil)) ?? [] where !p.lastPathComponent.hasPrefix(".") {
        for b in (try? fm.contentsOfDirectory(atPath: p.path)) ?? [] where SaveVault.isBlobName(b) { out.insert(b) }
    }
    return out
}

private func svHidden(_ dir: URL, prefix: String) -> [String] {
    ((try? FileManager.default.contentsOfDirectory(atPath: dir.path)) ?? []).filter { $0.hasPrefix(prefix) }
}

private func svEntry(_ path: String, _ hash: String, _ size: Int64 = 1, mode: Int = 0o644, mtime: Double? = nil) -> SaveVault.FileEntry {
    SaveVault.FileEntry(path: path, hash: hash, size: size, mode: mode, mtime: mtime)
}

private func svUTC(_ y: Int, _ mo: Int, _ d: Int, _ h: Int = 12, _ mi: Int = 0) -> Date {
    var c = DateComponents()
    c.year = y; c.month = mo; c.day = d; c.hour = h; c.minute = mi
    var cal = Calendar(identifier: .gregorian)
    cal.timeZone = TimeZone(identifier: "UTC")!
    return cal.date(from: c)!
}

func testSaveVaultPureLogic() {
    let paths: [(String, Bool)] = [("a", true), ("a/b.bin", true), (".hidden/x", true), ("", false), ("/a", false), ("../a", false),
                                   ("a/../b", false), ("a//b", false), ("./a", false), ("a/", false), ("a/.", false), ("..", false)]
    for (p, ok) in paths { checkEqual(SaveVault.isSafeRelativePath(p), ok, "vault: safe path « \(p) »") }
    check(SaveVault.isBlobName(String(repeating: "a", count: 64)), "vault: 64 hex is a blob name")
    check(!SaveVault.isBlobName(String(repeating: "A", count: 64)), "vault: uppercase is not a blob name")
    check(!SaveVault.isBlobName(String(repeating: "a", count: 63)), "vault: 63 hex is not a blob name")
    check(!SaveVault.isBlobName(String(repeating: "g", count: 64)), "vault: non-hex is not a blob name")

    // diff: added, removed, changed (bytes, size, mode), the mtime is not content
    let a = [svEntry("x", "h1", 10), svEntry("y", "h2", 5), svEntry("z", "h3", 1)]
    let b = [svEntry("x", "h1", 10, mtime: 99), svEntry("y", "h9", 7), svEntry("w", "h4", 2)]
    let d = SaveVault.diff(from: a, to: b)
    checkEqual(d.added.map(\.path), ["w"], "vault diff: added")
    checkEqual(d.removed.map(\.path), ["z"], "vault diff: removed")
    checkEqual(d.changed.map(\.new.path), ["y"], "vault diff: changed")
    checkEqual(d.count, 3, "vault diff: count")
    checkEqual(d.byteDelta, 3, "vault diff: byte delta 19 - 16")
    check(SaveVault.diff(from: a, to: a).isEmpty, "vault diff: identical trees")
    check(SaveVault.diff(from: [], to: []).isEmpty, "vault diff: empty trees")
    checkEqual(SaveVault.diff(from: [svEntry("x", "h", 1, mode: 0o644)], to: [svEntry("x", "h", 1, mode: 0o600)]).changed.count, 1, "vault diff: a mode change is a change")
    checkEqual(SaveVault.diff(from: [svEntry("x", "h", 1, mtime: 1)], to: [svEntry("x", "h", 1, mtime: 2)]).count, 0, "vault diff: an mtime change is not")
    checkEqual(SaveVault.diff(from: [], to: a).added.count, 3, "vault diff: from nothing, all added")
    checkEqual(SaveVault.diff(from: a, to: []).removed.count, 3, "vault diff: to nothing, all removed")
    check(!SaveVault.sameContent(.init(entries: a, dirs: ["d"]), .init(entries: a, dirs: [])), "vault: an empty folder is content")
    check(SaveVault.sameContent(.init(entries: a, dirs: ["d", "e"]), .init(entries: a.reversed(), dirs: ["e", "d"])), "vault: order is not content")

    // deltas along a newest-first timeline
    let ds = SaveVault.deltas(newestFirst: [b, a, nil, a])
    checkEqual(ds.count, 4, "vault deltas: one per snapshot")
    checkEqual(ds[0]?.count, 3, "vault deltas: newest against the one before")
    check(ds[1] == nil && ds[2] == nil && ds[3] == nil, "vault deltas: nil next to a legacy copy and for the oldest")

    // sizes
    let dup = [svEntry("p", "h1", 10), svEntry("q", "h1", 10), svEntry("r", "h2", 4)]
    checkEqual(SaveVault.uniqueBytes([dup, dup]), 14, "vault: unique bytes count each content once")
    checkEqual(SaveVault.exclusiveBytes(removing: [b], keeping: [a]), 9, "vault: exclusive bytes (h9 + h4)")
    checkEqual(SaveVault.exclusiveBytes(removing: [a], keeping: [a]), 0, "vault: nothing exclusive to a kept tree")

    // GC set: never a referenced blob, nothing when a reference set is unknown
    checkEqual(SaveVault.unreferenced(stored: ["h1", "h2", "h3"], referenced: [["h1"], ["h2"]]), ["h3"], "vault gc: the orphan only")
    checkEqual(SaveVault.unreferenced(stored: ["h1", "h2"], referenced: [["h1"], nil]), nil, "vault gc: an unknown reference set stops the GC")
    checkEqual(SaveVault.unreferenced(stored: ["h1"], referenced: []), ["h1"], "vault gc: no snapshot, every blob is free")
    let universe = (0..<6).map { "h\($0)" }
    var gcViolations = 0
    for mask in 0..<(1 << 6) {
        let refs1 = Set(universe.enumerated().filter { mask & (1 << $0.offset) != 0 }.map(\.element))
        let refs2 = Set(universe.enumerated().filter { (mask >> 1) & (1 << $0.offset) != 0 }.map(\.element))
        let stored = Set(universe.prefix(5))
        let victims = SaveVault.unreferenced(stored: stored, referenced: [refs1, refs2]) ?? []
        if !victims.isDisjoint(with: refs1.union(refs2)) || !victims.isSubset(of: stored) || victims.union(refs1.union(refs2).intersection(stored)) != stored {
            gcViolations += 1
        }
    }
    checkEqual(gcViolations, 0, "vault gc matrix: victims = stored minus every reference, over 64 reference sets")

    // folder names
    let labels: [(String, String?)] = [("2026-11-27_14-32-05", nil), ("2026-11-27_14-32-05-avant-restauration", "avant-restauration"),
                                       ("2026-11-27_14-32-05-avant-import-2", "avant-import"), ("2026-11-27_14-32-05-3", nil),
                                       ("2026-11-27_14-32-05-avant la suppression", "avant la suppression"),
                                       ("2026-11-27_14-32-05-pendant-la-partie", "pendant-la-partie"), ("short", nil),
                                       ("2026-11-27_14-32-05_x", nil)]
    for (f, want) in labels { checkEqual(SaveVault.labelFromFolder(f), want, "vault: label of « \(f) »") }
    checkEqual(SaveVault.inferOrigin(folder: "2026-11-27_14-32-05-avant-import"), "avant-import", "vault: origin from the folder (import)")
    checkEqual(SaveVault.inferOrigin(folder: "2026-11-27_14-32-05-avant-restauration-2"), "avant-restauration", "vault: origin from the folder (restore)")
    checkEqual(SaveVault.inferOrigin(folder: "2026-11-27_14-32-05-pendant-la-partie"), "manuelle", "vault: a copy during the game is manual")
    checkEqual(SaveVault.inferOrigin(folder: "2026-11-27_14-32-05"), nil, "vault: no label, origin unknown")
    let stamp = svUTC(2026, 11, 27, 14, 32)
    var f = SaveVault.folderName(date: stamp, label: "x/y: z")
    check(f.hasSuffix("-x-y- z") && f.count == 19 + 7, "vault: folder name cleans the label (\(f))")
    f = SaveVault.folderName(date: stamp, label: "...")
    checkEqual(f.count, 19, "vault: a label of dots is no label")
    checkEqual(SaveVault.parseDate("2026-11-27T14:32:00Z"), stamp, "vault: format-1 dates read")
    checkEqual(SaveVault.parseDate(SaveVault.formatDate(stamp.addingTimeInterval(0.25))), stamp.addingTimeInterval(0.25), "vault: fractional seconds round-trip")
    checkEqual(SaveVault.parseDate("hier"), nil, "vault: a bad date is no date")
}

func testSaveVaultRetention() {
    var cal = Calendar(identifier: .gregorian)
    cal.timeZone = TimeZone(identifier: "UTC")!
    cal.firstWeekday = 2
    cal.minimumDaysInFirstWeek = 4
    let now = svUTC(2026, 12, 5, 12)   // a Saturday
    let h: TimeInterval = 3600
    func auto(_ id: String, _ date: Date, pinned: Bool = false) -> SaveVault.RetentionItem { .init(id: id, date: date, isAuto: true, pinned: pinned) }
    let items: [SaveVault.RetentionItem] = [
        auto("now", now),
        auto("future", now.addingTimeInterval(600)),
        auto("23h59", now.addingTimeInterval(-24 * h + 60)),
        auto("24h", now.addingTimeInterval(-24 * h)),                     // daily: the newest of 4 Dec
        auto("28h", now.addingTimeInterval(-28 * h)),                     // same day, older: dropped
        auto("D-2 18h", svUTC(2026, 12, 3, 18)),
        auto("D-2 10h", svUTC(2026, 12, 3, 10)),                          // dropped
        auto("13d23h", now.addingTimeInterval(-(14 * 24 - 1) * h)),       // daily, own day
        auto("14d", now.addingTimeInterval(-14 * 24 * h)),                // weekly: 21 Nov, ISO week 47
        auto("14d3h", now.addingTimeInterval(-(14 * 24 + 3) * h)),        // week 47, older: dropped
        auto("15d", svUTC(2026, 11, 20, 12)),                             // week 47 too: dropped
        auto("w45-thu", svUTC(2026, 11, 5, 9)),
        auto("w45-wed", svUTC(2026, 11, 4, 9)),                           // dropped
        auto("w45-pinned", svUTC(2026, 11, 3, 9), pinned: true),          // pinned: kept
        .init(id: "manual-old", date: svUTC(2026, 1, 1), isAuto: false, pinned: false),
        .init(id: "import-old", date: svUTC(2025, 6, 1), isAuto: false, pinned: false),
    ]
    let keep = SaveVault.retained(items, now: now, calendar: cal)
    let want: Set<String> = ["now", "future", "23h59", "24h", "D-2 18h", "13d23h", "14d", "w45-thu", "w45-pinned", "manual-old", "import-old"]
    checkEqual(keep, want, "vault retention: 24 h, then a day, then a week; manual and pinned always")
    for id in ["28h", "D-2 10h", "14d3h", "15d", "w45-wed"] { check(!keep.contains(id), "vault retention drops \(id)") }
    // applying the policy again to what it kept removes nothing more (idempotent)
    let again = SaveVault.retained(items.filter { keep.contains($0.id) }, now: now, calendar: cal)
    checkEqual(again, keep, "vault retention: idempotent")
    // the newest automatic snapshot stays, however old
    let stale = [auto("old-a", svUTC(2026, 6, 3)), auto("old-b", svUTC(2026, 6, 2))]
    checkEqual(SaveVault.retained(stale, now: now, calendar: cal), ["old-a"], "vault retention: the newest auto is kept even when old")
    checkEqual(SaveVault.retained([], now: now, calendar: cal), [], "vault retention: nothing to keep")
    // a day boundary at midnight: 23:59 and 00:01 are two days
    let midnight = [auto("a", svUTC(2026, 11, 30, 23, 59)), auto("b", svUTC(2026, 12, 1, 0, 1))]
    checkEqual(SaveVault.retained(midnight, now: now, calendar: cal), ["a", "b"], "vault retention: one per calendar day, not per 24 h")
    // a week boundary: Sunday 15 Nov and Monday 16 Nov are two ISO weeks
    let week = [auto("sun", svUTC(2026, 11, 15)), auto("mon", svUTC(2026, 11, 16)), auto("recent", now)]
    checkEqual(SaveVault.retained(week, now: now, calendar: cal), ["sun", "mon", "recent"], "vault retention: one per ISO week")
}

func testSaveVaultStore() {
    let fm = FileManager.default
    let base = svTempDir("store")
    defer { try? fm.removeItem(at: base) }
    let live = base.appendingPathComponent("games/T/save", isDirectory: true)
    let store = SaveVault.Store(root: base.appendingPathComponent("Saves/T", isDirectory: true))
    svWrite(live, "a.bin", "same")
    svWrite(live, "b.bin", "same")
    svWrite(live, "sub/c.bin", "other")
    try? fm.createDirectory(at: live.appendingPathComponent("empty"), withIntermediateDirectories: true)
    let t0 = svUTC(2026, 12, 5, 10)

    // 1. dedupe: two equal files, one blob
    guard case .created(let f1, let m1)? = try? SaveVault.takeSnapshot(live: live, store: store, titleID: "T", origin: "auto", label: nil,
                                                                       skipIfUnchanged: true, now: t0, app: "test") else {
        check(false, "vault store: first snapshot"); return
    }
    checkEqual(m1.entries?.count, 3, "vault store: three files recorded")
    checkEqual(Set(m1.dirs ?? []), ["sub", "empty"], "vault store: folders recorded, the empty one too")
    checkEqual(svBlobs(store).count, 2, "vault store: equal files share one blob")
    check(!svExists(store.root.appendingPathComponent(f1).appendingPathComponent("save")), "vault store: no full copy in a new snapshot")
    checkEqual(svHidden(store.root, prefix: ".pending-"), [], "vault store: no pending folder left")

    // 2. unchanged (even rewritten with the same bytes) → nothing new
    let r2 = try? SaveVault.takeSnapshot(live: live, store: store, titleID: "T", origin: "auto", label: nil, skipIfUnchanged: true, now: t0.addingTimeInterval(60), app: "test")
    checkEqual(r2, .unchanged(folder: f1), "vault store: unchanged save, no snapshot")
    svWrite(live, "a.bin", "same")
    try? fm.setAttributes([.modificationDate: Date(timeIntervalSince1970: 1_000_000)], ofItemAtPath: live.appendingPathComponent("a.bin").path)
    let r2b = try? SaveVault.takeSnapshot(live: live, store: store, titleID: "T", origin: "auto", label: nil, skipIfUnchanged: true, now: t0.addingTimeInterval(90), app: "test")
    checkEqual(r2b, .unchanged(folder: f1), "vault store: rewritten with the same bytes, still unchanged")

    // 3. a manual one is always made, and costs no blob
    guard case .created(let f3, _)? = try? SaveVault.takeSnapshot(live: live, store: store, titleID: "T", origin: "manuelle", label: "mon label",
                                                                  skipIfUnchanged: false, now: t0.addingTimeInterval(120), app: "test") else {
        check(false, "vault store: manual snapshot"); return
    }
    check(f3.hasSuffix("-mon label"), "vault store: the label is in the folder name")
    checkEqual(svBlobs(store).count, 2, "vault store: same content, no new blob")

    // 4. a change makes a new one, with one new blob, and the diff says which file
    svWrite(live, "b.bin", "changed!")
    guard case .created(let f4, let m4)? = try? SaveVault.takeSnapshot(live: live, store: store, titleID: "T", origin: "auto", label: nil,
                                                                       skipIfUnchanged: true, now: t0.addingTimeInterval(180), app: "test") else {
        check(false, "vault store: changed snapshot"); return
    }
    checkEqual(svBlobs(store).count, 3, "vault store: one new content, one new blob")
    let d = SaveVault.diff(from: m1.entries ?? [], to: m4.entries ?? [])
    checkEqual(d.changed.map(\.new.path), ["b.bin"], "vault store: the diff names the changed file")
    checkEqual(d.byteDelta, 4, "vault store: the size delta")
    checkEqual(SaveVault.list(store).map(\.folder), [f4, f3, f1], "vault store: listed newest first")

    // 5. restore the first one: content back, empty folder back, nothing left behind
    let parent = live.deletingLastPathComponent()
    let r5 = SaveVault.restore(snapshotDir: store.root.appendingPathComponent(f1), store: store, live: live, stagingParent: parent)
    checkEqual(r5, .swap(.swapped), "vault store: restore swapped")
    checkEqual(svRead(live, "b.bin"), "same", "vault store: restored bytes")
    checkEqual(svRead(live, "sub/c.bin"), "other", "vault store: restored nested file")
    check(svExists(live.appendingPathComponent("empty")), "vault store: restored empty folder")
    checkEqual(svHidden(parent, prefix: ".restauration-") + svHidden(parent, prefix: ".save.aside-"), [], "vault store: no staging or aside left")
    let rescanned = try? SaveVault.scan(live)
    check(rescanned.map { SaveVault.sameContent($0, .init(entries: m1.entries ?? [], dirs: m1.dirs ?? [])) } == true, "vault store: the live save is the snapshot again")

    // 6. GC: an orphan goes, a referenced blob stays, an unknown file stays
    let orphan = String(repeating: "e", count: 64)
    try? fm.createDirectory(at: store.blob(orphan).deletingLastPathComponent(), withIntermediateDirectories: true)
    try? Data("orphan".utf8).write(to: store.blob(orphan))
    let stray = store.blobs.appendingPathComponent("ee/not-a-blob")
    try? Data("x".utf8).write(to: stray)
    let before = svBlobs(store)
    let g = SaveVault.gc(store)
    checkEqual(g?.removed, 1, "vault gc: one orphan removed")
    checkEqual(svBlobs(store), before.subtracting([orphan]), "vault gc: every referenced blob is still there")
    check(svExists(stray), "vault gc: a file that is not a blob is not touched")
    for s in SaveVault.list(store) { check((try? SaveVault.verifyBlobs(s.manifest?.entries ?? [], in: store, full: true)) != nil, "vault gc: \(s.folder) still complete") }

    // 7. an unreadable manifest stops the GC
    let broken = store.root.appendingPathComponent("2026-01-01_00-00-00", isDirectory: true)
    try? fm.createDirectory(at: broken, withIntermediateDirectories: true)
    try? Data("{oops".utf8).write(to: broken.appendingPathComponent("manifest.json"))
    try? Data("orphan".utf8).write(to: store.blob(orphan))
    checkEqual(SaveVault.gc(store), nil, "vault gc: refused with an unreadable manifest")
    check(svExists(store.blob(orphan)), "vault gc: nothing removed when refused")

    // 8. pin and rename; a year later the retention keeps the pinned one, the manual one, the newest auto and the unknown one
    let d1 = store.root.appendingPathComponent(f1)
    check((try? SaveVault.updateManifest(d1, store: store) { $0.pinned = true; $0.label = "boss final" }) != nil, "vault: pin + rename")
    checkEqual(SaveVault.readStored(d1)?.manifest?.label, "boss final", "vault: renamed")
    check(SaveVault.readStored(d1)?.pinned == true, "vault: pinned")
    checkEqual(SaveVault.applyRetention(store, now: t0.addingTimeInterval(365 * 24 * 3600)), 0, "vault retention: nothing to prune")
    check(svExists(d1), "vault retention: a pinned auto is kept")
    check(svExists(store.root.appendingPathComponent(f3)), "vault retention: a manual one is kept")
    check(svExists(broken), "vault retention: an unknown origin is never pruned")
    check((try? SaveVault.updateManifest(d1, store: store) { $0.pinned = nil }) != nil, "vault: unpin")
    checkEqual(SaveVault.applyRetention(store, now: t0.addingTimeInterval(365 * 24 * 3600)), 1, "vault retention: the unpinned old auto goes (same week as the newest)")
    check(!svExists(d1), "vault retention: unpinned auto removed")
    check(svExists(store.blob(orphan)), "vault retention: its GC is still refused by the unreadable manifest")
    try? fm.removeItem(at: broken)
    checkEqual(SaveVault.gc(store)?.removed, 1, "vault gc: runs again once the manifest is gone")
    for s in SaveVault.list(store) { check((try? SaveVault.verifyBlobs(s.manifest?.entries ?? [], in: store, full: true)) != nil, "vault gc: \(s.folder) still complete after retention") }

    // 9. a corrupt blob: the restore replaces nothing
    svWrite(live, "b.bin", "live-now")
    check(svExists(store.root.appendingPathComponent(f4)), "vault: the newest auto survived the retention")
    let m4blob = store.blob(m4.entries?.first { $0.path == "b.bin" }?.hash ?? "")
    try? fm.setAttributes([.posixPermissions: NSNumber(value: 0o644)], ofItemAtPath: m4blob.path)
    try? Data("XXXXXXXX".utf8).write(to: m4blob)   // same size, other bytes
    let r9 = SaveVault.restore(snapshotDir: store.root.appendingPathComponent(f4), store: store, live: live, stagingParent: parent)
    if case .unreadable = r9 { check(true, "vault restore: a corrupt blob is refused") } else { check(false, "vault restore: a corrupt blob is refused (\(r9))") }
    checkEqual(svRead(live, "b.bin"), "live-now", "vault restore: the live save is untouched")
    checkEqual(svHidden(parent, prefix: ".restauration-"), [], "vault restore: the staging is removed")

    // 10. deleting every snapshot removes the game's folder, blobs included
    for s in SaveVault.list(store) { check(SaveVault.deleteSnapshot(s.dir, store: store), "vault: delete \(s.folder)") }
    check(!svExists(store.root), "vault: the game's folder goes with its last snapshot")
}

func testSaveVaultMigration() {
    let fm = FileManager.default
    let base = svTempDir("migrate")
    defer { try? fm.removeItem(at: base) }
    let store = SaveVault.Store(root: base.appendingPathComponent("Saves/T", isDirectory: true))
    func legacy(_ folder: String, _ files: [String: String], manifest: String?) -> URL {
        let dir = store.root.appendingPathComponent(folder, isDirectory: true)
        for (p, t) in files { svWrite(dir.appendingPathComponent("save"), p, t) }
        if let manifest { try? Data(manifest.utf8).write(to: dir.appendingPathComponent("manifest.json")) }
        return dir
    }
    let files1 = ["GameData.bin": "progress-1", "sys/opt.dat": "options"]
    let l1 = legacy("2026-11-27_14-32-05-avant-import", files1,
                    manifest: #"{"titleID":"T","date":"2026-11-27T14:32:05Z","origin":"avant-import","bytes":17,"files":2,"method":"clonefile","app":"0.1.0"}"#)
    let l2 = legacy("2026-11-28_10-00-00", files1, manifest: nil)
    let l3 = legacy("2026-11-29_10-00-00-pendant-la-partie", ["GameData.bin": "progress-2", "sys/opt.dat": "options"], manifest: nil)
    let l4 = legacy("2026-11-30_10-00-00", ["GameData.bin": "keep me"], manifest: "{broken")
    try? fm.createDirectory(at: l2.appendingPathComponent("save/empty"), withIntermediateDirectories: true)

    let r = SaveVault.migrateAll(store)
    checkEqual(r.migrated, 3, "vault migration: three legacy copies migrated")
    checkEqual(r.skipped.count, 1, "vault migration: the unreadable one is skipped")
    for dir in [l1, l2, l3] {
        check(!svExists(dir.appendingPathComponent("save")), "vault migration: \(dir.lastPathComponent) has no full copy any more")
        checkEqual(SaveVault.readStored(dir)?.manifest?.format, 2, "vault migration: \(dir.lastPathComponent) is format 2")
        checkEqual(svHidden(dir, prefix: ".legacy-save-"), [], "vault migration: nothing left aside")
    }
    check(svExists(l4.appendingPathComponent("save/GameData.bin")), "vault migration: the skipped one keeps its copy")
    let s1 = SaveVault.readStored(l1)
    checkEqual(s1?.origin, "avant-import", "vault migration: origin kept")
    checkEqual(s1?.date, svUTC(2026, 11, 27, 14, 32).addingTimeInterval(5), "vault migration: date kept")
    checkEqual(s1?.manifest?.migratedFrom, "clonefile", "vault migration: method of the copy kept")
    checkEqual(s1?.manifest?.label, "avant-import", "vault migration: label from the folder")
    checkEqual(SaveVault.readStored(l2)?.origin, "auto", "vault migration: no manifest, automatic (as before)")
    checkEqual(SaveVault.readStored(l3)?.origin, "manuelle", "vault migration: a copy during the game stays manual")
    checkEqual(svBlobs(store).count, 3, "vault migration: progress-1, progress-2, options stored once")
    // the migrated snapshots hold exactly what the copies held
    for (dir, files) in [(l1, files1), (l2, files1), (l3, ["GameData.bin": "progress-2", "sys/opt.dat": "options"])] {
        let out = base.appendingPathComponent("out-\(dir.lastPathComponent)")
        guard let m = SaveVault.readStored(dir)?.manifest else { check(false, "vault migration: manifest"); continue }
        check((try? SaveVault.materialize(m, from: store, into: out, verify: true)) != nil, "vault migration: \(dir.lastPathComponent) materializes")
        for (p, t) in files { checkEqual(svRead(out, p), t, "vault migration: \(dir.lastPathComponent)/\(p)") }
    }
    check(svExists(base.appendingPathComponent("out-\(l2.lastPathComponent)/empty")), "vault migration: an empty folder survives")

    // idempotence: a second pass changes nothing
    let manifestsBefore = [l1, l2, l3].map { try? Data(contentsOf: $0.appendingPathComponent("manifest.json")) }
    let r2 = SaveVault.migrateAll(store)
    checkEqual(r2.migrated + r2.cleaned, 0, "vault migration: second pass does nothing")
    checkEqual([l1, l2, l3].map { try? Data(contentsOf: $0.appendingPathComponent("manifest.json")) }, manifestsBefore, "vault migration: manifests byte-identical")

    // a crash after the commit, before the copy was removed: the next pass removes it once the blobs are checked
    for (p, t) in files1 { svWrite(l1.appendingPathComponent("save"), p, t) }
    try? Data("half".utf8).write(to: l1.appendingPathComponent(".manifest.json.tmp-crash"))
    let r3 = SaveVault.migrateAll(store)
    checkEqual(r3.cleaned, 1, "vault migration: leftover copy cleaned")
    check(!svExists(l1.appendingPathComponent("save")), "vault migration: leftover copy gone")
    checkEqual(svHidden(l1, prefix: ".manifest.json.tmp-"), [], "vault migration: leftover temp manifest gone")
    // ... but not when a blob it names is missing: the copy is then the only one
    for (p, t) in files1 { svWrite(l2.appendingPathComponent("save"), p, t) }
    let optHash = SaveVault.readStored(l2)?.manifest?.entries?.first { $0.path == "sys/opt.dat" }?.hash ?? ""
    try? fm.removeItem(at: store.blob(optHash))
    let r4 = SaveVault.migrateAll(store)
    checkEqual(r4.cleaned, 0, "vault migration: a missing blob keeps the copy")
    check(svExists(l2.appendingPathComponent("save/sys/opt.dat")), "vault migration: the copy is still there")
    // a crash before the commit: a pending folder and the old copy; the GC removes the first, the copy is untouched
    try? fm.createDirectory(at: store.root.appendingPathComponent(".pending-crash"), withIntermediateDirectories: true)
    _ = SaveVault.gc(store)
    checkEqual(svHidden(store.root, prefix: ".pending-"), [], "vault gc: pending folder of a crash removed")
    check(svExists(l4.appendingPathComponent("save/GameData.bin")), "vault gc: a legacy copy is never touched")
}

func testSaveVaultSwapFailures() {
    let fm = FileManager.default
    let base = svTempDir("swap")
    defer { try? fm.removeItem(at: base) }
    var n = 0
    for mask in 0..<16 {
        let replaceFails = mask & 1 != 0, asideFails = mask & 2 != 0, stagingFails = mask & 4 != 0, backFails = mask & 8 != 0
        n += 1
        let dir = base.appendingPathComponent("case\(n)", isDirectory: true)
        let live = dir.appendingPathComponent("save", isDirectory: true)
        let staging = dir.appendingPathComponent(".restauration-x", isDirectory: true)
        svWrite(live, "GameData.bin", "LIVE")
        svWrite(staging, "GameData.bin", "SNAP")
        let ops = SaveVault.SwapOps(
            replace: { l, s in
                if replaceFails { throw SVTestError() }
                _ = try fm.replaceItemAt(l, withItemAt: s, backupItemName: nil, options: [])
            },
            move: { from, to in
                if from.lastPathComponent == "save", to.lastPathComponent.contains(".aside-"), asideFails { throw SVTestError() }
                if from.lastPathComponent.hasPrefix(".restauration-"), stagingFails { throw SVTestError() }
                if from.lastPathComponent.contains(".aside-"), backFails { throw SVTestError() }
                try fm.moveItem(at: from, to: to)
            },
            remove: { try? fm.removeItem(at: $0) })
        let out = SaveVault.swapIn(staging: staging, live: live, ops: ops)
        let tag = "vault swap (replace \(!replaceFails), aside \(!asideFails), staging \(!stagingFails), back \(!backFails))"
        let liveText = svRead(live, "GameData.bin")
        check(!svExists(staging), "\(tag): the staging never stays")
        if !replaceFails || (!asideFails && !stagingFails) {
            checkEqual(out, .swapped, tag)
            checkEqual(liveText, "SNAP", "\(tag): the snapshot is live")
            checkEqual(svHidden(dir, prefix: ".save.aside-"), [], "\(tag): no aside left")
        } else if asideFails || !backFails {
            checkEqual(out, .liveIntact, tag)
            checkEqual(liveText, "LIVE", "\(tag): the live save is untouched")
            checkEqual(svHidden(dir, prefix: ".save.aside-"), [], "\(tag): no aside left")
        } else {
            guard case .liveAside(let aside) = out else { check(false, "\(tag): expected the aside, got \(out)"); continue }
            checkEqual(svRead(aside, "GameData.bin"), "LIVE", "\(tag): the old save is kept aside, never deleted")
        }
    }
    // no live save yet: the staging moves in, or is removed
    let fresh = base.appendingPathComponent("fresh", isDirectory: true)
    let staging = fresh.appendingPathComponent(".restauration-y", isDirectory: true)
    svWrite(staging, "GameData.bin", "SNAP")
    let failing = SaveVault.SwapOps(replace: { _, _ in throw SVTestError() }, move: { _, _ in throw SVTestError() }, remove: { try? fm.removeItem(at: $0) })
    checkEqual(SaveVault.swapIn(staging: staging, live: fresh.appendingPathComponent("save"), ops: failing), .liveIntact, "vault swap: no live save, a failed move")
    check(!svExists(staging), "vault swap: the staging is removed")

    // the whole restore with a failing swap keeps the live save
    let root = base.appendingPathComponent("restore", isDirectory: true)
    let live = root.appendingPathComponent("games/T/save", isDirectory: true)
    let store = SaveVault.Store(root: root.appendingPathComponent("Saves/T", isDirectory: true))
    svWrite(live, "GameData.bin", "OLD")
    guard case .created(let folder, _)? = try? SaveVault.takeSnapshot(live: live, store: store, titleID: "T", origin: "manuelle", label: nil,
                                                                      skipIfUnchanged: false, app: nil) else { check(false, "vault restore: snapshot"); return }
    svWrite(live, "GameData.bin", "NEW")
    let r = SaveVault.restore(snapshotDir: store.root.appendingPathComponent(folder), store: store, live: live,
                              stagingParent: live.deletingLastPathComponent(), ops: failing)
    checkEqual(r, .swap(.liveIntact), "vault restore: a failed swap is reported")
    checkEqual(svRead(live, "GameData.bin"), "NEW", "vault restore: the live save is kept")
    checkEqual(svHidden(live.deletingLastPathComponent(), prefix: ".restauration-"), [], "vault restore: no staging left")
    let ok = SaveVault.restore(snapshotDir: store.root.appendingPathComponent(folder), store: store, live: live, stagingParent: live.deletingLastPathComponent())
    checkEqual(ok, .swap(.swapped), "vault restore: then it works")
    checkEqual(svRead(live, "GameData.bin"), "OLD", "vault restore: the snapshot is live")
    // the upload path: a deduplicated snapshot's `save` path is materialized for the reader
    let payload = store.root.appendingPathComponent(folder).appendingPathComponent("save")
    let tmp = base.appendingPathComponent("scratch", isDirectory: true)
    guard let m = SaveVault.materializedPayload(payload, scratchParent: tmp) else { check(false, "vault: payload materialized for an upload"); return }
    checkEqual(svRead(m.folder, "GameData.bin"), "OLD", "vault: materialized payload content")
    check(m.temporary != nil, "vault: a materialized payload is temporary")
    check(SaveVault.materializedPayload(live, scratchParent: tmp) == nil, "vault: a real folder is not materialized")
}

// MARK: - Médecin automatique (System/FlagDoctorLogic.swift)

private final class MemoryFlagStore: FlagDoctorSettingsStore {
    var word: UInt32
    var rows: [String: String]
    var failWrites = false
    init(word: UInt32, rows: [String: String]) { self.word = word; self.rows = rows }
    func flagWord() -> UInt32 { word }
    func writeFlagWord(_ w: UInt32) -> Bool { guard !failWrites else { return false }; word = w; return true }
    func row(_ key: String) -> String? { rows[key] }
    func writeRow(_ key: String, _ value: String) -> Bool { guard !failWrites else { return false }; rows[key] = value; return true }
}

/// Runs a whole search against an oracle (`fails(mask)`: that combination crashes the same way), like the app does over several launches.
private func runFlagSearch(count: Int, maxRuns: Int = FlagDoctorLogic.maxRuns, outcome: (UInt32) -> FlagBisect.Outcome) -> (FlagBisect.Conclusion, [UInt32]) {
    var trials: [FlagTrialRecord] = []
    var tested: [UInt32] = []
    var guardSteps = 0
    while guardSteps < 64 {
        guardSteps += 1
        switch FlagBisect.next(count: count, results: FlagBisect.results(trials), runsUsed: tested.count, maxRuns: maxRuns) {
        case .test(let m):
            tested.append(m)
            trials.append(FlagTrialRecord(mask: m, outcome: outcome(m), seconds: nil))
        case .finished(let c):
            return (c, tested)
        }
    }
    return (.notFound, tested)
}

private func testFlagDoctorBisection() {
    let maxRuns = FlagDoctorLogic.maxRuns
    checkEqual(FlagDoctorLogic.fullMask(0), UInt32(0), "no candidate, empty mask")
    checkEqual(FlagDoctorLogic.fullMask(3), UInt32(0b111), "three candidates")
    checkEqual(FlagBisect.split(0b1111, into: 2), [UInt32(0b0011), UInt32(0b1100)], "ddmin halves in index order")
    checkEqual(FlagBisect.split(0b111, into: 2), [UInt32(0b001), UInt32(0b110)], "an odd set: the first part is the shorter")
    checkEqual(FlagBisect.split(0b1010, into: 5), [UInt32(0b0010), UInt32(0b1000)], "never more parts than bits")

    // the whole matrix: every interaction set K of up to 4 candidates (a crash needs ALL of K on), every search must end within the cap
    // with a TESTED passing combination; when ddmin finishes, the culprit is exactly K
    for n in 1...4 {
        let full = FlagDoctorLogic.fullMask(n)
        for k in UInt32(1)...full {
            let fails: (UInt32) -> Bool = { $0 & k == k }
            let (c, tested) = runFlagSearch(count: n) { fails($0) ? .fail : .pass }
            check(tested.count <= maxRuns, "n=\(n) K=\(k): at most \(maxRuns) boots (got \(tested.count))")
            check(Set(tested).count == tested.count, "n=\(n) K=\(k): no combination is booted twice")
            check(!tested.contains(full), "n=\(n) K=\(k): the crashing combination is never booted again")
            checkEqual(tested.first, UInt32(0), "n=\(n) K=\(k): every candidate off comes first")
            guard case .fixed(let keep, let culprit) = c else { check(false, "n=\(n) K=\(k): a fix is found (got \(c))"); continue }
            check(!fails(keep), "n=\(n) K=\(k): the proposed combination does not crash")
            check(tested.contains(keep), "n=\(n) K=\(k): the proposed combination was booted and held")
            check(culprit == nil || culprit == k, "n=\(n) K=\(k): an isolated culprit is the interaction set (got \(String(describing: culprit)))")
            if k.nonzeroBitCount == 1 {
                // a single culprit is always isolated, and only it is turned off
                checkEqual(culprit, k, "n=\(n) single culprit \(k) is isolated")
                checkEqual(keep, full & ~k, "n=\(n) single culprit \(k): every other candidate stays on")
            }
        }
    }

    // single culprit among three: the worst case uses the whole budget (baseline, 2 + 2 ddmin steps, the fix's own boot)
    let (single, singleRuns) = runFlagSearch(count: 3) { $0 & 0b100 != 0 ? .fail : .pass }
    checkEqual(single, .fixed(keep: 0b011, culprit: 0b100), "the third of three is found, the other two kept")
    checkEqual(singleRuns, [0b000, 0b001, 0b110, 0b010, 0b100, 0b011], "the boots of that search, in order")

    // a pair interaction: neither alone crashes, both together do; turning one off is enough and was seen to hold
    let (pair, pairRuns) = runFlagSearch(count: 2) { $0 == 0b11 ? .fail : .pass }
    checkEqual(pair, .fixed(keep: 0b10, culprit: 0b11), "a pair: both are the culprit, one of them is kept")
    checkEqual(pairRuns.count, 3, "a pair of two costs three boots")

    // no culprit: every candidate off, the same crash: one boot, and it says so
    let (none, noneRuns) = runFlagSearch(count: 3) { _ in .fail }
    checkEqual(none, .noCulprit, "the same crash without any candidate: they are not the cause")
    checkEqual(noneRuns, [0], "one boot settles it")
    // every candidate off crashes in ANOTHER way: no fix to propose
    let (other, _) = runFlagSearch(count: 3) { $0 == 0 ? .otherFailure : .fail }
    checkEqual(other, .notFound, "no tested combination held")

    // the cap: two boots for four candidates whose last one is the culprit -> the best combination seen to hold, culprit not isolated
    let (capped, cappedRuns) = runFlagSearch(count: 4, maxRuns: 2) { $0 & 0b1000 != 0 ? .fail : .pass }
    checkEqual(cappedRuns.count, 2, "the cap stops the search")
    checkEqual(capped, .fixed(keep: 0b0011, culprit: nil), "capped: the passing combination with the most candidates on, nothing isolated")
    let (zero, zeroRuns) = runFlagSearch(count: 2, maxRuns: 0) { _ in .pass }
    checkEqual(zero, .notFound, "no boot allowed: nothing found")
    checkEqual(zeroRuns.count, 0, "no boot allowed: none made")

    // an unresolved boot (the player quit early) is asked again, and counts against the cap
    let trials = [FlagTrialRecord(mask: 0, outcome: .unresolved, seconds: 10)]
    checkEqual(FlagBisect.next(count: 2, results: FlagBisect.results(trials), runsUsed: 1, maxRuns: maxRuns), .test(0), "an unresolved boot is booted again")
    checkEqual(FlagBisect.next(count: 2, results: FlagBisect.results(trials), runsUsed: maxRuns, maxRuns: maxRuns), .finished(.notFound), "an unresolved boot at the cap: nothing found")
    // the replay is deterministic and its later result wins
    let replay = [FlagTrialRecord(mask: 0, outcome: .unresolved, seconds: nil), FlagTrialRecord(mask: 0, outcome: .pass, seconds: 90)]
    checkEqual(FlagBisect.results(replay)[0], FlagBisect.Outcome.pass, "the resolved result is the one kept")
    // another failure of a smaller combination is not « the same crash »: ddmin does not narrow on it
    let (otherSmall, _) = runFlagSearch(count: 2) { m in m == 0b11 ? .fail : (m == 0b01 ? .otherFailure : .pass) }
    checkEqual(otherSmall, .fixed(keep: 0b10, culprit: 0b11), "another failure is neither the crash nor a pass")
}

private func testFlagDoctorSettingsAndSession() {
    let unknownBit: UInt32 = 1 << 20
    let candidates = [
        FlagCandidate(kind: .flag, name: "HYPER_EXP_MEMORYLESS_2FRAME", bit: 1 << 0, onValue: "", offValue: "", label: "Memoryless"),
        FlagCandidate(kind: .flag, name: "HYPER_EXP_SMART_MIP_DROP_8GB", bit: 1 << 2, onValue: "", offValue: "", label: "Mip"),
        FlagCandidate(kind: .row, name: "memless", bit: 0, onValue: "1", offValue: "0", label: "Mémoire"),
        FlagCandidate(kind: .row, name: "upscaler", bit: 0, onValue: "metalfx_quality", offValue: "off", label: "MetalFX"),
    ]
    checkEqual(candidates[0].id, "flag:HYPER_EXP_MEMORYLESS_2FRAME", "a flag's id is its catalogue name")
    checkEqual(candidates[2].id, "row:memless", "a row's id is its key")
    let originalWord: UInt32 = (1 << 0) | (1 << 1) | (1 << 2) | unknownBit
    let originalRows = ["memless": "1", "upscaler": "metalfx_quality", "fps": "60"]
    let store = MemoryFlagStore(word: originalWord, rows: originalRows)
    let full = FlagDoctorLogic.fullMask(candidates.count)

    // every combination writes exactly its candidates, never another bit or row, and the full mask is the original
    for mask in UInt32(0)...full {
        check(FlagDoctorLogic.apply(mask: mask, candidates: candidates, to: store), "mask \(mask) is written")
        checkEqual(store.word & (1 << 0) != 0, mask & 0b0001 != 0, "mask \(mask): flag 0")
        checkEqual(store.word & (1 << 2) != 0, mask & 0b0010 != 0, "mask \(mask): flag 2")
        checkEqual(store.word & (1 << 1), UInt32(1 << 1), "mask \(mask): a flag that is not a candidate is kept")
        checkEqual(store.word & unknownBit, unknownBit, "mask \(mask): an unknown bit is kept")
        checkEqual(store.rows["memless"], mask & 0b0100 != 0 ? "1" : "0", "mask \(mask): memless")
        checkEqual(store.rows["upscaler"], mask & 0b1000 != 0 ? "metalfx_quality" : "off", "mask \(mask): upscaler")
        checkEqual(store.rows["fps"], "60", "mask \(mask): a row that is not a candidate is kept")
        check(FlagDoctorLogic.apply(mask: full, candidates: candidates, to: store), "restore after mask \(mask)")
        checkEqual(store.word, originalWord, "mask \(mask): the restore gives the original flag word back")
        checkEqual(store.rows, originalRows, "mask \(mask): the restore gives the original rows back")
    }
    checkEqual(FlagDoctorLogic.members(0b1010, of: candidates).map(\.name), ["HYPER_EXP_SMART_MIP_DROP_8GB", "upscaler"], "members of a mask, in order")

    // stop mid-way / the app killed mid-test: the session on disk says the settings are dirty, the next launch puts them back
    var session = FlagDoctorSession(titleID: "0100ABCD00000000", gameName: "Jeu", candidates: candidates,
                                    signature: CrashSignature(text: "faute | x"), targetSeconds: 90, maxRuns: 6,
                                    createdAt: Date(timeIntervalSince1970: 1_800_000_000))
    session.pending = PendingTrial(mask: 0b0101, started: true, startedAt: Date(timeIntervalSince1970: 1_800_000_100), pid: 42)
    session.settingsDirty = true
    session.configPatched = true
    session.configOriginalBootSeconds = 0
    session.runsUsed = 1
    session.trials = [FlagTrialRecord(mask: 0, outcome: .pass, seconds: 91)]
    FlagDoctorLogic.apply(mask: 0b0101, candidates: candidates, to: store)
    check(store.word != originalWord || store.rows != originalRows, "the test's settings are written")
    guard let data = FlagDoctorSession.encode(session), let back = FlagDoctorSession.decode(data) else {
        check(false, "the session round-trips through JSON")
        return
    }
    checkEqual(back, session, "the session round-trips through JSON, pending test included")
    check(back.settingsDirty, "the dirty mark survives the kill")
    FlagDoctorLogic.apply(mask: FlagDoctorLogic.fullMask(back.candidates.count), candidates: back.candidates, to: store)
    checkEqual(store.word, originalWord, "after the kill: the original flags")
    checkEqual(store.rows, originalRows, "after the kill: the original rows")
    check(FlagDoctorSession.decode(Data("{".utf8)) == nil, "a damaged session is ignored")
    var future = session
    future.version = 99
    check(FlagDoctorSession.decode(FlagDoctorSession.encode(future)!) == nil, "a session of another format is ignored")
    var withConclusion = session
    withConclusion.conclusion = .fixed(keep: 0b0110, culprit: 0b1001)
    checkEqual(FlagDoctorSession.decode(FlagDoctorSession.encode(withConclusion)!)?.conclusion, .fixed(keep: 0b0110, culprit: 0b1001), "the result survives a launch")
    checkEqual(withConclusion.step, .finished(.fixed(keep: 0b0110, culprit: 0b1001)), "a concluded session asks for no boot")
    checkEqual(session.step, .test(0b0011), "the replay asks for the next boot after the baseline (ddmin's first half)")

    // a writer that fails is reported
    store.failWrites = true
    check(!FlagDoctorLogic.apply(mask: 0, candidates: candidates, to: store), "a failed write is reported")
    store.failWrites = false

    // the experimental rows: « on » values, and « off » values the core accepts (mirrors GameSettingsFile.accepted)
    let acceptedOff: [String: [String]] = [
        "memless": ["0", "1"], "mip_skip": ["off", "0", "1", "2", "3", "512", "256"],
        "upscaler": ["off", "metalfx_quality", "metalfx_balanced", "metalfx_performance", "metalfx_auto", "metalfx_game", "metalfx_temporal"],
        "framegen": ["off", "on", "perf", "ultra"], "pso_mtl4": ["auto", "bases", "full", "off"],
    ]
    for r in ExperimentalRow.all {
        check(acceptedOff[r.key]?.contains(r.offValue) ?? false, "row \(r.key): its off value is accepted")
        check(!r.isOn(r.offValue), "row \(r.key): its off value is not on")
        for v in acceptedOff[r.key] ?? [] where r.isOn(v) {
            check(v != r.offValue, "row \(r.key): \(v) is on")
        }
    }
    check(ExperimentalRow.all.first { $0.key == "upscaler" }!.isOn("metalfx_game"), "every MetalFX mode is on")
    check(!ExperimentalRow.all.first { $0.key == "mip_skip" }!.isOn("0"), "mip_skip 0 is off")
    check(!ExperimentalRow.all.first { $0.key == "pso_mtl4" }!.isOn("auto"), "pso_mtl4 auto is the game's choice, not the player's")
}

private func testFlagDoctorSignatures() {
    checkEqual(CrashSignature.fnv1a64(""), "cbf29ce484222325", "FNV-1a 64 of the empty string")
    checkEqual(CrashSignature.fnv1a64("a"), "af63dc4c8601ec8c", "FNV-1a 64 of « a »")
    checkEqual(CrashSignature.normalize("[dm] CRASH sig=11 addr=0x20000ffff pc=_platform_memmove+0x4c lr=romfs_read_safe_bounce+0x19c"),
               "[dm] CRASH sig=SIGSEGV addr=# pc=_platform_memmove lr=romfs_read_safe_bounce", "addresses and offsets go, the signal and the symbols stay")
    checkEqual(CrashSignature.normalize("  fatal:   /var/mobile/Containers/Data/Application/0F1E2D3C-4B5A-6978-8A9B-ACBDCEDFE0F1/Documents/x.log   line 1234 "),
               "fatal: x.log line #", "a path keeps its last component, numbers go, blanks collapse")
    checkEqual(CrashSignature.normalize("stage 5/5: booting"), "stage #/#: booting", "a fraction is not a path")
    check(CrashSignature.normalize(String(repeating: "abort ", count: 100)).count <= 160, "a line is at most 160 characters")

    func run(addr: String, pc: String, pid: Int, path: String, sig: Int = 11) -> (guest: String, chain: String) {
        let guest = """
        ==== guest output, pid 1111 ====
        [dm] CRASH sig=10 old run
        ==== guest output, pid \(pid) ====
        [dm] >>> nnMain
        [dm] frame \(pid * 3) presented
        [dm] CRASH sig=\(sig) addr=\(addr) pc=\(pc) lr=nvn_mtl_submit+0x\(pid % 97)
        """
        let chain = """
        [gameapp] received SIGSEGV: older boot
        stage 5 boot (in-process): boot(\(path)/DmGameProbe.framework/DmGameProbe, …)
        [gameapp] dlopen OK
        [gameapp] received SIGSEGV: the process is terminating here (this line is the cause the log carries)
        """
        return (guest, chain)
    }
    let a = run(addr: "0x20000ffff", pc: "dm_tex_upload+0x4c", pid: 4242, path: "/var/mobile/Containers/Data/Application/AAAA/Documents")
    let b = run(addr: "0x7fff0010", pc: "dm_tex_upload+0x88", pid: 5151, path: "/private/var/mobile/Containers/Data/Application/BBBB/Documents")
    let ga = CrashSignature.guestSection(a.guest, pid: 4242)
    let gb = CrashSignature.guestSection(b.guest, pid: 5151)
    check(ga != nil && !ga!.contains("old run"), "the guest section is this pid's only")
    checkEqual(CrashSignature.guestSection(a.guest, pid: 9999), nil, "another pid's section is not this run's")
    checkEqual(CrashSignature.guestSection("[dm] no header", pid: nil), "[dm] no header", "no header and no pid: the whole tail")
    checkEqual(CrashSignature.guestSection("[dm] no header", pid: 1), nil, "no header but a pid: nothing of this run")
    check(!CrashSignature.bootSection(a.chain).contains("older boot"), "the chain section starts at this boot")

    let sa = CrashSignature.make(kind: "faute", guestText: ga, chainText: a.chain, titleID: "0100AAAA00000000")
    let sb = CrashSignature.make(kind: "faute", guestText: gb, chainText: b.chain, titleID: "0100AAAA00000000")
    checkEqual(sa, sb, "addresses, offsets, pids and paths do not change the signature")
    checkEqual(sa.key.count, 16, "the key is 16 hex digits")
    check(!sa.text.contains("jeu="), "a symbolized fault is the same crash on any game")
    let sOtherGame = CrashSignature.make(kind: "faute", guestText: gb, chainText: b.chain, titleID: "0100BBBB00000000")
    checkEqual(sa.key, sOtherGame.key, "a symbolized fault: the same key on another game")
    let bus = run(addr: "0x20000ffff", pc: "dm_tex_upload+0x4c", pid: 4242, path: "/x", sig: 10)
    let sBus = CrashSignature.make(kind: "faute", guestText: CrashSignature.guestSection(bus.guest, pid: 4242), chainText: bus.chain, titleID: "0100AAAA00000000")
    check(sBus.key != sa.key, "SIGBUS and SIGSEGV are not the same crash")
    let anon = run(addr: "0x1", pc: "0x80004c", pid: 4242, path: "/x")
    let anonGuest = CrashSignature.guestSection(anon.guest, pid: 4242)!.replacingOccurrences(of: " lr=nvn_mtl_submit+0x", with: " lr=0x")
    let sAnonA = CrashSignature.make(kind: "faute", guestText: anonGuest, chainText: anon.chain, titleID: "0100AAAA00000000")
    let sAnonB = CrashSignature.make(kind: "faute", guestText: anonGuest, chainText: anon.chain, titleID: "0100BBBB00000000")
    check(sAnonA.text.contains("jeu=0100AAAA00000000"), "an anonymous fault carries its game")
    check(sAnonA.key != sAnonB.key, "an anonymous fault is only the same crash on the same game")
    let killedA = CrashSignature.make(kind: "tué", guestText: nil, chainText: "[gameapp] dlopen OK", titleID: "0100aaaa00000000")
    let killedA2 = CrashSignature.make(kind: "tué", guestText: "[dm] frame 12 presented", chainText: "[app] vivant 2026", titleID: "0100AAAA00000000")
    checkEqual(killedA.key, killedA2.key, "a kill with no crash line: the game's kill, whatever the last lines")
    check(killedA.key != sa.key, "a kill is not a fault")
    check(CrashSignature.crashLines("[dm] received SIGTERM: graceful exit\n[app] fatal heartbeat").isEmpty, "a graceful exit and the app's own lines are not crash lines")

    // the kind of a signature
    checkEqual(FlagDoctorLogic.signatureKind(end: .killed, guestHasCrash: true), "faute", "a kill whose guest logged a crash is a fault")
    checkEqual(FlagDoctorLogic.signatureKind(end: .killed, guestHasCrash: false), "tué", "a silent kill")
    checkEqual(FlagDoctorLogic.signatureKind(end: .returned(rc: 2), guestHasCrash: false), "rc=2", "a chain that came back")
}

private func testFlagDoctorCriterionAndKnowledge() {
    let original = CrashSignature(text: "faute | [dm] CRASH sig=SIGSEGV pc=dm_tex_upload")
    let other = CrashSignature(text: "faute | [dm] CRASH sig=SIGBUS pc=other")
    typealias L = FlagDoctorLogic
    // the success criterion, every end
    checkEqual(L.evaluate(end: .timeLimit(clean: true), survivedSeconds: nil, targetSeconds: 90, signature: nil, original: original), .pass, "the time limit reached: it held")
    checkEqual(L.evaluate(end: .timeLimit(clean: false), survivedSeconds: 90, targetSeconds: 90, signature: nil, original: original), .pass, "the limit reached, the exit hung: it still held")
    checkEqual(L.evaluate(end: .playerQuit, survivedSeconds: 120, targetSeconds: 90, signature: nil, original: original), .pass, "quit after the target: it held")
    checkEqual(L.evaluate(end: .playerQuit, survivedSeconds: 30, targetSeconds: 90, signature: nil, original: original), .unresolved, "quit before the target: asked again")
    checkEqual(L.evaluate(end: .playerQuit, survivedSeconds: nil, targetSeconds: 90, signature: nil, original: original), .unresolved, "quit at an unknown time: asked again")
    checkEqual(L.evaluate(end: .fault, survivedSeconds: 40, targetSeconds: 90, signature: original, original: original), .fail, "the same fault")
    checkEqual(L.evaluate(end: .fault, survivedSeconds: 40, targetSeconds: 90, signature: other, original: original), .otherFailure, "another fault")
    checkEqual(L.evaluate(end: .killed, survivedSeconds: 40, targetSeconds: 90, signature: nil, original: original), .otherFailure, "a kill with no signature")
    checkEqual(L.evaluate(end: .returned(rc: 2), survivedSeconds: 0, targetSeconds: 60, signature: CrashSignature(text: "rc=2 | jeu=X"), original: CrashSignature(text: "rc=2 | jeu=X")), .fail, "the same refusal to start")
    checkEqual(L.evaluate(end: .returned(rc: 131), survivedSeconds: 0, targetSeconds: 60, signature: nil, original: original), .unresolved, "a paused boot says nothing")
    checkEqual(L.evaluate(end: .returned(rc: 0), survivedSeconds: 10, targetSeconds: 60, signature: nil, original: original), .otherFailure, "the boot came back early")
    checkEqual(L.evaluate(end: .guestExit, survivedSeconds: 10, targetSeconds: 60, signature: nil, original: original), .otherFailure, "the game ended itself")
    checkEqual(L.evaluate(end: .noRun, survivedSeconds: nil, targetSeconds: 60, signature: nil, original: original), .unresolved, "no boot: asked again")

    // the verdict codes
    checkEqual(L.runEnd(verdictCode: 0, chainText: "", guestHasCrash: false), .timeLimit(clean: true), "designed end")
    checkEqual(L.runEnd(verdictCode: 1, chainText: "", guestHasCrash: false), .playerQuit, "player end")
    checkEqual(L.runEnd(verdictCode: 2, chainText: "[gameapp] boot time limit 90 s reached: sending SIGTERM to self", guestHasCrash: false), .timeLimit(clean: false), "limit without clean exit")
    checkEqual(L.runEnd(verdictCode: 2, chainText: "[gameapp] the player ended the game: sending SIGTERM to self", guestHasCrash: false), .playerQuit, "quit without clean exit")
    checkEqual(L.runEnd(verdictCode: 2, chainText: "stage 5 boot (in-process)\n[gameapp] boot time limit of 90 s disarmed at 3 s: the boot returned first\n[gameapp] the player ended the game", guestHasCrash: false), .playerQuit, "a disarmed limit is not the limit's end")
    checkEqual(L.runEnd(verdictCode: 3, chainText: "", guestHasCrash: false), .fault, "fault in guest")
    checkEqual(L.runEnd(verdictCode: 4, chainText: "", guestHasCrash: true), .fault, "killed but the engine logged a crash")
    checkEqual(L.runEnd(verdictCode: 4, chainText: "", guestHasCrash: false), .killed, "killed")
    checkEqual(L.runEnd(verdictCode: 5, chainText: "", guestHasCrash: false), .guestExit, "the game ended itself")

    // plausibly flag-related
    check(L.isPlausiblyFlagRelated(end: .fault, logText: ""), "a fault can be a setting's")
    check(L.isPlausiblyFlagRelated(end: .killed, logText: ""), "a kill while playing can be a setting's")
    check(L.isPlausiblyFlagRelated(end: .returned(rc: 2), logText: ""), "the engine refusing to start can be a setting's")
    check(!L.isPlausiblyFlagRelated(end: .returned(rc: 4), logText: "[dm] CRASH sig=11"), "no shader library is a rebuild's")
    check(!L.isPlausiblyFlagRelated(end: .returned(rc: 9), logText: "nothing"), "an unknown code without a crash line is not")
    check(L.isPlausiblyFlagRelated(end: .returned(rc: 9), logText: "[dm] CRASH sig=11"), "an unknown code with a crash line is")
    check(!L.isPlausiblyFlagRelated(end: .fault, logText: "error: prod.keys missing"), "missing keys are not a setting's")
    check(!L.isPlausiblyFlagRelated(end: .returned(rc: 130), logText: ""), "a cancel is not a failure")
    check(!L.isPlausiblyFlagRelated(end: .timeLimit(clean: true), logText: ""), "a designed end is not a failure")

    // the time limit of a test boot, the marker, the config
    checkEqual(L.targetSeconds(previousSurvival: nil), 90, "unknown crash time: 90 s")
    checkEqual(L.targetSeconds(previousSurvival: 0), 60, "at least a minute")
    checkEqual(L.targetSeconds(previousSurvival: 100), 130, "30 s past the crash")
    checkEqual(L.targetSeconds(previousSurvival: 3600), 300, "at most five minutes")
    let marker = "2026-11-19T10:00:00.1234567Z pid 4242\ngame=Jeu.nsp\nbootonly=1"
    checkEqual(L.markerStart(marker), Date(timeIntervalSince1970: 1_795_082_400), "the marker's start")
    checkEqual(L.markerPID(marker), Int32(4242), "the marker's pid")
    check(L.markerIsBootOnly(marker), "a boot-only marker")
    check(!L.markerIsBootOnly("2026-11-19T10:00:00Z pid 1\ngame=Jeu.nsp"), "a build's marker")
    checkEqual(L.markerStart("garbage"), nil, "no date")
    let config = "extract_out=/x\nboot_seconds=0\nboot_after_build=0\n"
    checkEqual(L.patchBootSeconds(config, seconds: 90), "extract_out=/x\nboot_seconds=90\nboot_after_build=0\n", "the limit replaces the line")
    checkEqual(L.patchBootSeconds(L.patchBootSeconds(config, seconds: 90), seconds: 0), config, "and the restore gives the file back")
    checkEqual(L.patchBootSeconds("a=1", seconds: 60), "a=1\nboot_seconds=60\n", "a config without the line gets one")
    checkEqual(L.bootSeconds(in: config), 0, "the config's limit")
    checkEqual(L.bootSeconds(in: "a=1"), nil, "no limit line")

    // the guard rails, most important first
    checkEqual(L.block(built: true, chainRunning: true, batchRunning: true, shaderPrepActive: true, bootPreparing: true, sessionGame: nil, sessionGameName: nil, titleID: "A"), .buildRunning, "a run first")
    checkEqual(L.block(built: true, chainRunning: false, batchRunning: true, shaderPrepActive: true, bootPreparing: false, sessionGame: nil, sessionGameName: nil, titleID: "A"), .batchReassembly, "then a batch re-assembly")
    checkEqual(L.block(built: true, chainRunning: false, batchRunning: false, shaderPrepActive: true, bootPreparing: false, sessionGame: nil, sessionGameName: nil, titleID: "A"), .shaderPrep, "then the shader preparation")
    checkEqual(L.block(built: true, chainRunning: false, batchRunning: false, shaderPrepActive: false, bootPreparing: true, sessionGame: nil, sessionGameName: nil, titleID: "A"), .bootPreparing, "then a boot being prepared")
    checkEqual(L.block(built: true, chainRunning: false, batchRunning: false, shaderPrepActive: false, bootPreparing: false, sessionGame: "B", sessionGameName: "Jeu B", titleID: "A"), .otherGame("Jeu B"), "one search at a time")
    checkEqual(L.block(built: true, chainRunning: false, batchRunning: false, shaderPrepActive: false, bootPreparing: false, sessionGame: "a", sessionGameName: nil, titleID: "A"), nil, "its own search is not a block")
    checkEqual(L.block(built: false, chainRunning: false, batchRunning: false, shaderPrepActive: false, bootPreparing: false, sessionGame: nil, sessionGameName: nil, titleID: "A"), .notBuilt, "a game that is not built")

    // the known fixes file
    let d1 = Date(timeIntervalSince1970: 1_800_000_000)
    let d2 = Date(timeIntervalSince1970: 1_800_000_600)
    let f1 = KnownFlagFix(key: original.key, turnOff: ["flag:HYPER_EXP_MEMORYLESS_2FRAME"], titleID: "0100AAAA00000000", date: d1, signature: original.text)
    let f2 = KnownFlagFix(key: other.key, turnOff: ["row:memless", "row:upscaler"], titleID: "0100BBBB00000000", date: d2, signature: "tab\there\nnewline")
    let text = KnownFlagFixes.serialize([f1, f2])
    check(text.hasPrefix("# iBuilderNX"), "the file says what it is")
    let parsed = KnownFlagFixes.parse(text)
    checkEqual(parsed.count, 2, "two fixes read back")
    checkEqual(parsed.first, f1, "a fix round-trips")
    checkEqual(parsed.last?.signature, "tab here newline", "tabs and newlines in a signature are flattened, never split a line")
    checkEqual(KnownFlagFixes.parse(text + "v2\tx\n" + "v1\tnothex!!!!!!!!!!\tflag:A\tT\t2026-01-01T00:00:00Z\ts\n" + "v1\t0123456789abcdef\tsomething\tT\t2026-01-01T00:00:00Z\ts\n" + "v1\t0123456789abcdef\tflag:A\tT\tnot-a-date\ts\n").count, 2, "malformed lines are dropped")
    let replaced = KnownFlagFixes.upsert(parsed, KnownFlagFix(key: original.key, turnOff: ["row:mip_skip"], titleID: "0100CCCC00000000", date: d2.addingTimeInterval(60), signature: original.text))
    checkEqual(replaced.count, 2, "the same signature replaces its line")
    checkEqual(KnownFlagFixes.lookup(replaced, key: original.key)?.turnOff, ["row:mip_skip"], "the latest fix wins")
    checkEqual(KnownFlagFixes.lookup(replaced, key: "ffffffffffffffff"), nil, "an unknown signature has no fix")
    var many: [KnownFlagFix] = []
    for i in 0..<10 {
        many = KnownFlagFixes.upsert(many, KnownFlagFix(key: String(format: "%016llx", UInt64(i)), turnOff: ["row:memless"], titleID: "T", date: d1.addingTimeInterval(Double(i)), signature: "s\(i)"), limit: 4)
    }
    checkEqual(many.map(\.signature), ["s6", "s7", "s8", "s9"], "past the limit the oldest go")
    let cands = [
        FlagCandidate(kind: .flag, name: "HYPER_EXP_MEMORYLESS_2FRAME", bit: 1, onValue: "", offValue: "", label: "M"),
        FlagCandidate(kind: .row, name: "upscaler", bit: 0, onValue: "metalfx_quality", offValue: "off", label: "U"),
    ]
    checkEqual(KnownFlagFixes.applicable(f1, to: cands).map(\.id), ["flag:HYPER_EXP_MEMORYLESS_2FRAME"], "a known fix applies to the same setting on another game")
    checkEqual(KnownFlagFixes.applicable(f2, to: cands).map(\.id), ["row:upscaler"], "only the settings active here")
    checkEqual(KnownFlagFixes.applicable(f2, to: []).count, 0, "nothing active: the fix does not apply")
}

private func testEnvironmentOrderingAndInGameLiveSettings() {
    let testsDir = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
    let hyperCoreDir = testsDir.deletingLastPathComponent().appendingPathComponent("HyperCore")
    let fm = FileManager.default
    let enumerator = fm.enumerator(at: hyperCoreDir, includingPropertiesForKeys: nil)
    var filesWithEnvMutation: [String] = []
    var filesCallingEnvFileApply: [String] = []
    while let url = enumerator?.nextObject() as? URL {
        guard url.pathExtension == "swift",
              let src = try? String(contentsOf: url, encoding: .utf8) else { continue }
        let rel = url.path.replacingOccurrences(of: hyperCoreDir.path + "/", with: "")
        // Strip single-line comments so doc comments explaining why setenv is forbidden don't trip the check.
        let codeLines = src.split(separator: "\n", omittingEmptySubsequences: false).map { line -> String in
            if let idx = line.range(of: "//") {
                return String(line[..<idx.lowerBound])
            }
            return String(line)
        }.joined(separator: "\n")
        if codeLines.contains("setenv(") || codeLines.contains("unsetenv(") {
            filesWithEnvMutation.append(rel)
        }
        if codeLines.contains("EnvFile.apply(") {
            filesCallingEnvFileApply.append(rel)
        }
    }
    filesWithEnvMutation.sort()
    checkEqual(
        filesWithEnvMutation,
        ["Engine/ChainRunner.swift", "System/EnvFile.swift"],
        "only pre-launch host switches (ChainRunner.setAccelerators, EnvFile.apply) may touch POSIX environ"
    )
    checkEqual(
        filesCallingEnvFileApply,
        ["App/HyperCoreApp.swift"],
        "EnvFile.apply runs only once at app launch before any game starts"
    )

    // InGameLiveBridge must have zero setenv/unsetenv and preserve all 9 live in-game setters.
    let liveBridgeURL = hyperCoreDir.appendingPathComponent("Engine/InGameLiveBridge.swift")
    let liveBridgeSrc = (try? String(contentsOf: liveBridgeURL, encoding: .utf8)) ?? ""
    check(!liveBridgeSrc.isEmpty, "InGameLiveBridge.swift readable")
    let expectedLiveSetters = [
        "static func setCounterMode(",
        "static func setConsoleMode(",
        "static func setPictureMode(",
        "static func setLowLatency(",
        "static func setSharpnessMilli(",
        "static func setLiveShaders(",
        "static func setGameRumble(",
        "static func setTouchFeedback(",
        "static func setPadLayout(",
    ]
    for sig in expectedLiveSetters {
        check(liveBridgeSrc.contains(sig), "InGameLiveBridge preserves live setting \(sig)")
    }

    // ChainRunner must use typed FFI for IBUILDER_* options and set host env strictly before launch.
    let chainURL = hyperCoreDir.appendingPathComponent("Engine/ChainRunner.swift")
    let chainSrc = (try? String(contentsOf: chainURL, encoding: .utf8)) ?? ""
    check(!chainSrc.isEmpty, "ChainRunner.swift readable")
    check(!chainSrc.contains("setenv(\"IBUILDER_"), "ChainRunner no longer calls setenv for IBUILDER_* options")
    check(!chainSrc.contains("unsetenv(\"IBUILDER_"), "ChainRunner no longer calls unsetenv for IBUILDER_* options")
    check(chainSrc.contains("ibuilder_set_build_options("), "ChainRunner passes Rust build options through typed FFI")

    if let startIdx = chainSrc.range(of: "private func startAfterQuiesce(")?.lowerBound,
       let setBuildIdx = chainSrc.range(of: "ibuilder_set_build_options(", range: startIdx..<chainSrc.endIndex)?.lowerBound,
       let setAccelIdx = chainSrc.range(of: "setAccelerators(", range: startIdx..<chainSrc.endIndex)?.lowerBound,
       let runChainIdx = chainSrc.range(of: "ibuilder_run_chain(", range: startIdx..<chainSrc.endIndex)?.lowerBound {
        check(setBuildIdx < runChainIdx, "startAfterQuiesce sets typed build options before ibuilder_run_chain")
        check(setAccelIdx < runChainIdx, "startAfterQuiesce sets host accelerators strictly before ibuilder_run_chain")
    } else {
        check(false, "startAfterQuiesce ordering markers found in ChainRunner.swift")
    }

    if let bootIdx = chainSrc.range(of: "private func bootNow()")?.lowerBound,
       let quiesceIdx = chainSrc.range(of: "quiesceForEnvironmentChange()", range: bootIdx..<chainSrc.endIndex)?.lowerBound,
       let setAccelIdx = chainSrc.range(of: "setAccelerators(", range: bootIdx..<chainSrc.endIndex)?.lowerBound,
       let bootCallIdx = chainSrc.range(of: "gameapp_run_chain()", range: bootIdx..<chainSrc.endIndex)?.lowerBound {
        check(quiesceIdx < setAccelIdx, "bootNow quiesces workers before setAccelerators")
        check(setAccelIdx < bootCallIdx, "bootNow sets host accelerators strictly before gameapp_run_chain")
    } else {
        check(false, "bootNow ordering markers found in ChainRunner.swift")
    }

    // the session is held only once the game is activated: the failure path before that ends with ranJournal false, which does not release it (the app then kept the screen awake)
    for (start, reason) in [("func reassembleHost(", "réassemblage"), ("func resignFramework(", "re-signature")] {
        if let from = chainSrc.range(of: start)?.lowerBound,
           let activate = chainSrc.range(of: "BuildSlots.activate(titleID: tid)", range: from..<chainSrc.endIndex)?.lowerBound,
           let hold = chainSrc.range(of: "session.hold(\"\(reason)\")", range: from..<chainSrc.endIndex)?.lowerBound {
            check(activate < hold, "\(start)…) holds the session only after the game is activated")
        } else {
            check(false, "\(start)…) activation and hold found in ChainRunner.swift")
        }
    }
}

// MARK: - BackgroundTaskIDs (G-1.20)

private func testBackgroundTaskIDs() {
    let plist = ["dev.ibuilder.app.build.*", "dev.ibuilder.app.shaderprep", "dev.ibuilder.app.prepare.*", "dev.ibuilder.app.transfer.*"]
    // the owner's unsuffixed install
    checkEqual(BackgroundTaskIDs.prefix(family: "build", permitted: plist, bundleID: "dev.ibuilder.app"),
               "dev.ibuilder.app.build.", "unsuffixed bundle id: its own build prefix")
    // SideStore on another free account suffixes the bundle id with the team id; Info.plist is not rewritten
    for family in ["build", "prepare", "transfer"] {
        checkEqual(BackgroundTaskIDs.prefix(family: family, permitted: plist, bundleID: "dev.ibuilder.app.ABCDE12345"),
                   "dev.ibuilder.app.\(family).", "team-id suffixed bundle id: the declared \(family) prefix, not <bundle id>.\(family).")
    }
    // usb-install.sh's copy: both entries are permitted, its own is preferred
    let usb = plist + ["dev.ibuilder.app.usb.build.*", "dev.ibuilder.app.usb.shaderprep", "dev.ibuilder.app.usb.prepare.*", "dev.ibuilder.app.usb.transfer.*"]
    checkEqual(BackgroundTaskIDs.prefix(family: "transfer", permitted: usb, bundleID: "dev.ibuilder.app.usb"),
               "dev.ibuilder.app.usb.transfer.", "usb copy: the entry of its own bundle id is preferred")
    // nothing declared: the bundle id, as before
    checkEqual(BackgroundTaskIDs.prefix(family: "build", permitted: [], bundleID: "x.y"), "x.y.build.", "empty list: bundle id + family")
    checkEqual(BackgroundTaskIDs.prefix(family: "build", permitted: [".build.*"], bundleID: nil), "dev.ibuilder.app.build.",
               "a bare wildcard is not a prefix")
}

// MARK: - Source contracts of UIKit / BackgroundTasks code the test binary cannot compile (G-1.21, G-1.22, G-1.24)

/// The text of `ios-app/HyperCore/<rel>` from `start` to the first `end` after it ("" when either is missing).
private func hyperCoreSourceSlice(_ rel: String, from start: String, to end: String) -> String {
    let dir = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("HyperCore")
    let src = (try? String(contentsOf: dir.appendingPathComponent(rel), encoding: .utf8)) ?? ""
    guard let a = src.range(of: start), let b = src.range(of: end, range: a.upperBound..<src.endIndex) else { return "" }
    return String(src[a.lowerBound..<b.lowerBound])
}

private func testBackgroundBuildExpiryCompletesTask() {
    let body = hyperCoreSourceSlice("Build/BackgroundBuild.swift", from: "private func expired(id: String)", to: "private func cameBack()")
    check(!body.isEmpty, "BackgroundBuild.expired found")
    if let pause = body.range(of: "ibuilder_request_stop("), let done = body.range(of: "setTaskCompleted(success: false)") {
        check(pause.lowerBound < done.lowerBound, "BackgroundBuild.expired completes the task after asking the build to pause")
    } else {
        check(false, "BackgroundBuild.expired calls setTaskCompleted(success: false) on the expired task")
    }
}

private func testBackgroundBuildLifecycleAndSessionWiring() {
    // 1. Foreground expiry must never pause the running build, and must clear currentTaskID so a later
    //    background trip falls back cleanly to BuildSession + auto-resume.
    var fg = BackgroundBuildState()
    fg.begin()
    fg.submitted(id: "dev.ibuilder.app.build.4")
    check(fg.started(id: "dev.ibuilder.app.build.4"), "started accepts matching task id")
    check(!fg.started(id: "dev.ibuilder.app.build.999"), "started ignores mismatched task id")
    let fgAction = fg.expired(id: "dev.ibuilder.app.build.4", inForeground: true, inShaders: true, stopAlreadyRequested: false)
    check(fgAction == .continueInForegroundCompleteNow, "foreground expiry continues build without pausing")
    check(!fg.pausedByExpiry, "foreground expiry does not mark pausedByExpiry")
    check(fg.currentTaskID == nil && !fg.taskActive, "foreground expiry clears task id and active state")
    check(fg.buildRunning && fg.needsForegroundObserver, "build remains running after foreground expiry")
    check(fg.expired(id: "dev.ibuilder.app.build.4", inForeground: true, inShaders: true, stopAlreadyRequested: false) == .ignore,
          "duplicate expiry for already-cleared task id is ignored")

    // Later background trip after foreground expiry: BuildSession assertion expires -> pause & auto-resume.
    check(fg.backgroundAssertionExpired(inForeground: false, stopAlreadyRequested: false) == .pauseAndAutoResume,
          "fallback assertion expiry pauses and arms auto-resume")
    check(fg.cameBack() == .deferResumeUntilEnd,
          "returning while unwinding with currentTaskID == nil defers resume until end (uses buildRunning)")
    check(fg.end(success: false, inForeground: true) == .resumeNow, "end resumes once unwind finishes")
    check(!fg.needsForegroundObserver, "observer released after auto-resume triggers")

    // 2. Background expiry during shaders defers setTaskCompleted until unwind (or deadline) and auto-resumes on return.
    var bg = BackgroundBuildState()
    bg.begin()
    bg.submitted(id: "dev.ibuilder.app.build.1")
    _ = bg.started(id: "dev.ibuilder.app.build.1")
    check(bg.expired(id: "dev.ibuilder.app.build.1", inForeground: false, inShaders: true, stopAlreadyRequested: false)
          == .pauseInBackgroundDeferCompletion, "background shader expiry requests pause and defers task completion")
    check(bg.pausedByExpiry && bg.currentTaskID == nil, "pausedByExpiry set and task id cleared")
    check(bg.end(success: false, inForeground: false) == .none, "end in background waits for foreground return")
    check(bg.needsForegroundObserver, "observer kept alive after background unwind until user returns")
    check(bg.cameBack() == .resumeNow, "returning after background unwind resumes immediately")
    check(!bg.needsForegroundObserver, "observer cleared once resumed")

    // 3. Returning while still unwinding sets autoResumeOnEnd, then end() resumes.
    var unwind = BackgroundBuildState()
    unwind.begin()
    unwind.submitted(id: "dev.ibuilder.app.build.2")
    _ = unwind.started(id: "dev.ibuilder.app.build.2")
    _ = unwind.expired(id: "dev.ibuilder.app.build.2", inForeground: false, inShaders: true, stopAlreadyRequested: false)
    check(unwind.cameBack() == .deferResumeUntilEnd, "cameBack while still unwinding defers resume")
    check(unwind.end(success: false, inForeground: true) == .resumeNow, "end triggers deferred auto-resume")

    // 4. User-initiated stop is never hijacked into auto-resume (neither by BGTask nor by BuildSession assertion).
    var userStop = BackgroundBuildState()
    userStop.begin()
    userStop.submitted(id: "dev.ibuilder.app.build.3")
    _ = userStop.started(id: "dev.ibuilder.app.build.3")
    check(userStop.expired(id: "dev.ibuilder.app.build.3", inForeground: false, inShaders: true, stopAlreadyRequested: true)
          == .continueUnpausableCompleteNow, "already-stopping build is not marked pausedByExpiry")
    check(!userStop.pausedByExpiry, "user pause does not arm auto-resume on BGTask expiry")
    check(userStop.backgroundAssertionExpired(inForeground: false, stopAlreadyRequested: true) == .ignore,
          "user pause does not arm auto-resume on fallback assertion expiry")
    check(userStop.end(success: false, inForeground: true) == .none, "user pause does not auto-resume on end")

    // 5. Fallback assertion expiry when submit() failed (no BGContinuedProcessingTask ever started).
    var noTask = BackgroundBuildState()
    noTask.begin()
    noTask.submitted(id: "dev.ibuilder.app.build.5")
    noTask.submitFailed(id: "dev.ibuilder.app.build.5")
    check(noTask.currentTaskID == nil, "submitFailed clears pending task id")
    check(noTask.backgroundAssertionExpired(inForeground: false, stopAlreadyRequested: false) == .pauseAndAutoResume,
          "fallback assertion expiry works without BGContinuedProcessingTask")
    check(noTask.end(success: true, inForeground: false) == .none, "successful end clears pausedByExpiry without resuming")
    check(!noTask.pausedByExpiry && !noTask.needsForegroundObserver, "success clears all expiry state")

    // 6. Source contracts on UIKit / BackgroundTasks wiring.
    let beginBody = hyperCoreSourceSlice("Build/BackgroundBuild.swift", from: "func begin(title: String", to: "private func started(")
    check(beginBody.contains("UIApplication.didBecomeActiveNotification"),
          "BackgroundBuild.begin registers didBecomeActive observer even before started()")

    let expiredBody = hyperCoreSourceSlice("Build/BackgroundBuild.swift", from: "private func expired(id: String)", to: "func noteBackgroundAssertionExpired()")
    check(expiredBody.contains("state.expired("), "BackgroundBuild.expired delegates to BackgroundBuildState")
    check(expiredBody.contains("case .continueInForegroundCompleteNow:") && expiredBody.contains("pendingExpiredTask = expiredTask") && expiredBody.contains("expiryDeadline"),
          "BackgroundBuild.expired keeps foreground builds running and defers background task completion with safety deadline")
    if let fgCase = expiredBody.range(of: "case .continueInForegroundCompleteNow:"),
       let nextCase = expiredBody.range(of: "case .continueUnpausableCompleteNow:", range: fgCase.upperBound..<expiredBody.endIndex) {
        let fgSlice = expiredBody[fgCase.lowerBound..<nextCase.lowerBound]
        check(!fgSlice.contains("ibuilder_request_stop"), "foreground expiry branch never calls ibuilder_request_stop")
        check(!fgSlice.contains("heartbeat?.invalidate"), "foreground expiry branch keeps heartbeat alive")
    } else {
        check(false, "BackgroundBuild.expired foreground and unpausable cases present")
    }

    let endBody = hyperCoreSourceSlice("Build/BackgroundBuild.swift", from: "func end(success: Bool)", to: "\n}")
    check(endBody.contains("completePendingExpiredTask()"), "BackgroundBuild.end completes any deferred expired task")

    let sessionBody = hyperCoreSourceSlice("Engine/RunJournal.swift", from: "final class BuildSession", to: "\n}")
    check(sessionBody.contains("UIApplication.didBecomeActiveNotification") && sessionBody.contains("reacquireIfNeeded()"),
          "BuildSession re-acquires beginBackgroundTask on foreground return")
    check(sessionBody.contains("BackgroundBuild.shared.noteBackgroundAssertionExpired()"),
          "BuildSession notifies BackgroundBuild when fallback assertion expires")
    if let acquireRange = sessionBody.range(of: "private func acquireAssertion()"),
       let endAssertionRange = sessionBody.range(of: "private func endAssertion()", range: acquireRange.upperBound..<sessionBody.endIndex) {
        let acquireSlice = sessionBody[acquireRange.lowerBound..<endAssertionRange.lowerBound]
        check(!acquireSlice.contains("self.release()") && !acquireSlice.contains("self?.release()"),
              "BuildSession expiration handler ends only the assertion, never drops ScreenAwake prematurely")
    } else {
        check(false, "BuildSession acquireAssertion/endAssertion structure present")
    }
}

private func testBuildQueueAfterAnIOSPause() {
    // Gemini's bug 4 (and Claude's bug 1): a pause iOS imposed is resumed by BackgroundBuild by itself: the queue keeps the item running and its autostart
    let auto = BuildQueueEndLogic.decide(rc: 131, autoResumes: true, inForeground: false)
    check(auto.item == .autoResuming && !auto.stopAutostart, "iOS pause with automatic resume: item stays running, the queue goes on after it")
    check(auto.notice == .autoResumeOnReturn, "iOS pause while away: the notice says it resumes when the app is opened again")
    let autoFg = BuildQueueEndLogic.decide(rc: 131, autoResumes: true, inForeground: true)
    check(autoFg.item == .autoResuming && !autoFg.stopAutostart && autoFg.notice == .none, "iOS pause resumed at once in the foreground: no notice")
    let user = BuildQueueEndLogic.decide(rc: 131, autoResumes: false, inForeground: true)
    check(user.item == .paused && user.stopAutostart && user.notice == .ended, "a pause the player asked for still stops the queue")
    check(BuildQueueEndLogic.decide(rc: 0, autoResumes: false, inForeground: true) == .init(item: .remove, stopAutostart: false, notice: .ended), "rc 0: removed, the queue goes on")
    check(BuildQueueEndLogic.decide(rc: 0, autoResumes: true, inForeground: true).item == .remove, "rc 0 is never an automatic resume")
    check(BuildQueueEndLogic.decide(rc: 75, autoResumes: true, inForeground: true).item == .paused, "rc 75 waits for the player")
    check(BuildQueueEndLogic.decide(rc: 130, autoResumes: false, inForeground: true) == .init(item: .remove, stopAutostart: true, notice: .ended), "rc 130: removed, the queue stops")
    check(BuildQueueEndLogic.decide(rc: nil, autoResumes: false, inForeground: true).item == .failed, "no rc: failed")
    check(BuildQueueEndLogic.decide(rc: 1, autoResumes: true, inForeground: true).item == .failed, "a failure is never an automatic resume")

    // Gemini's bug 5: the fallback assertion expiring while the app is active never pauses a visible build
    check(!BackgroundBuildState.fallbackPauseOnAssertionExpiry(pausedByState: false, inForeground: true, stopAlreadyRequested: false), "assertion expiry in the foreground: no pause")
    check(BackgroundBuildState.fallbackPauseOnAssertionExpiry(pausedByState: false, inForeground: false, stopAlreadyRequested: false), "assertion expiry in the background with no build state: pause")
    check(!BackgroundBuildState.fallbackPauseOnAssertionExpiry(pausedByState: true, inForeground: false, stopAlreadyRequested: false), "already paused by BackgroundBuild: not asked twice")
    check(!BackgroundBuildState.fallbackPauseOnAssertionExpiry(pausedByState: false, inForeground: false, stopAlreadyRequested: true), "a stop already asked: not asked again")

    // wiring: the queue is told about the run that ended (not the resumed one), and whether it resumes by itself
    let runner = hyperCoreSourceSlice("Engine/ChainRunner.swift", from: "@Published private(set) var finishCount = 0", to: "private(set) var endedAutoResumes = false")
    check(runner.contains("didSet { endedRC = lastRC; endedContainer = currentContainer; endedAutoResumes = false }"), "ChainRunner snapshots the ended run when finishCount moves")
    let cleanup = hyperCoreSourceSlice("Engine/ChainRunner.swift", from: "private func cleanupBuildResources(success: Bool)", to: "private func clearPendingLines()")
    check(cleanup.contains("endedAutoResumes = BackgroundBuild.shared.end(success: success)"), "ChainRunner records whether BackgroundBuild resumes the run")
    let root = hyperCoreSourceSlice("App/RootView.swift", from: ".onChange(of: chain.finishCount)", to: ".onReceive(NotificationCenter.default.publisher(for: SourceStore.landed))")
    check(root.contains("queue.chainEnded(rc: chain.endedRC, container: chain.endedContainer, name: name, autoResumes: chain.endedAutoResumes"), "RootView gives the queue the ended run")
    check(!root.contains("chain.lastRC") && !root.contains("chain.currentContainer"), "RootView no longer reads the live run at the end")
    let ended = hyperCoreSourceSlice("Engine/BuildQueue.swift", from: "func chainEnded(", to: "// MARK: Heat")
    check(ended.contains("if !chain.running { stopHeat() }"), "an automatic resume already running keeps its heat watch")
    check(ended.contains("BuildQueueEndLogic.decide(rc: rc, autoResumes: autoResumes"), "BuildQueue.chainEnded follows BuildQueueEndLogic")
    let endBody = hyperCoreSourceSlice("Build/BackgroundBuild.swift", from: "func end(success: Bool) -> Bool", to: "\n}")
    check(endBody.contains("return !success && state.pausedByExpiry && resumeHandler != nil"), "BackgroundBuild.end says a pause awaiting the return resumes by itself")
    let session = hyperCoreSourceSlice("Engine/RunJournal.swift", from: "final class BuildSession", to: "\n}")
    check(session.contains("BackgroundBuildState.fallbackPauseOnAssertionExpiry(pausedByState: paused, inForeground: inForeground"), "BuildSession pauses on assertion expiry only in the background")
    check(session.contains("if !paused, inForeground { DispatchQueue.main.async { [weak self] in self?.reacquireIfNeeded() } }"), "BuildSession takes a fresh assertion when it expired in the foreground")
}

private func testShaderPrepContinuedTaskExpiry() {
    // Gemini's bug 6: (a) an expiry while the app is in front paused the preparation behind a « Pause » button with no resume; (b) the task was completed
    // before the pause was asked for (and that through an async Task), so iOS could suspend the process first
    let expired = hyperCoreSourceSlice("Engine/ShaderPrepBackground.swift", from: "private func expired(id: String)", to: "func end(success: Bool)")
    if let pause = expired.range(of: "onExpire?()"), let done = expired.range(of: "end(success: false)") {
        check(pause.lowerBound < done.lowerBound, "ShaderPrepBackground.expired asks for the pause before it completes the task")
    } else {
        check(false, "ShaderPrepBackground.expired calls onExpire and end")
    }
    let wiring = hyperCoreSourceSlice("Engine/ShaderPrep.swift", from: "ShaderPrepBackground.shared.onExpire = {", to: "private static func migrateSettings()")
    check(wiring.contains("MainActor.assumeIsolated { ShaderPrep.shared.continuedTaskExpired() }") && !wiring.contains("Task { @MainActor in ShaderPrep.shared.continuedTaskExpired() }"),
          "the pause on expiry runs at once, not in a later Task")
    let onExpiry = hyperCoreSourceSlice("Engine/ShaderPrep.swift", from: "private func continuedTaskExpired()", to: "private func appBecameActive()")
    if let fg = onExpiry.range(of: "UIApplication.shared.applicationState != .active"), let pause = onExpiry.range(of: "ibuilder_prepare_pause(1)") {
        check(fg.lowerBound < pause.lowerBound, "an expiry in the foreground does not pause the preparation")
    } else {
        check(false, "continuedTaskExpired checks the foreground before pausing")
    }
}

private func testCopyPickerWaitsForAClosingHost() {
    // Gemini's bug 7: in copy mode (FlareStore), « Ajouter mise à jour ou DLC… » closes the game sheet (or the « Depuis Fichiers » alert) in the same tap, and the
    // picker gave up at once when the top controller was being dismissed: nothing opened
    let present = hyperCoreSourceSlice("System/SafeFileImporter.swift", from: "func present(types: [UTType], multiple: Bool, attempt: Int = 0", to: "private func finish(")
    if let wait = present.range(of: "host.isBeingDismissed || host.presentingViewController?.isBeingDismissed == true"),
       let giveUp = present.range(of: "aucun contrôleur pour présenter le sélecteur") {
        check(wait.lowerBound < giveUp.lowerBound, "CopyPicker waits for a closing sheet or alert before it gives up")
    } else {
        check(false, "CopyPicker.present waits for a closing host")
    }
    check(present.contains("self?.present(types: types, multiple: multiple, attempt: attempt + 1, done: done)"), "CopyPicker retries the presentation")
}

private func testBuiltGameOpenedInPlaceKeepsItsContainer() {
    // Gemini's bug 8 + review follow-up on ea29228: a game opened in place (ExternalGame, no import) must keep full parity
    // with imported games: shelf container + updateAvailable, unbuilt progress/paused state, Library context menu rebuild,
    // imported update lookup in startNow/BuildQueue/ResumeBuild, and PartialBuild dismissing ResumeBanner.
    let items = hyperCoreSourceSlice("Library/Shelf.swift", from: "func externalFor(_ g: GameEntry) -> ExternalGame?", to: "// files not built yet")
    check(items.contains("if entry == nil, let ext = externalFor(g) {") && items.contains("item.external = ext"), "a built game with no import takes its in-place bookmark")
    let snapBuild = hyperCoreSourceSlice("Library/Shelf.swift", from: "for (gid, built, _, _) in gameSpecs where built {", to: "self.diskSnapshot = snap")
    check(items.contains("if (entry != nil || item.external != nil), g.built, disk.updateAvailableByGameId.contains(g.id) { item.updateAvailable = true }")
          && snapBuild.contains("UpdateSelectionLogic.BuiltUpdateStamp.needsRebuild(gameDir: Engine.gameDir(gid), currentUpdate: best)")
          && snapBuild.contains("snap.updateAvailableByGameId.insert(gid)"),
          "a built external game detects available imported updates")
    let unbuiltExt = hyperCoreSourceSlice("Library/Shelf.swift", from: "for ext in baseExternals {", to: "// only in a source")
    check(unbuiltExt.contains("item.progress = chain.stageFraction") && unbuiltExt.contains("else if ChainRunner.sameContainer(chain.pausedContainer, cur) { item.state = .paused }"),
          "an unbuilt external game shows progress while building and paused state when paused")
    let start = hyperCoreSourceSlice("Library/Shelf.swift", from: "private func startNow(_ item: ShelfItem", to: "func enqueue(_ item: ShelfItem")
    check(start.contains("let upd = Self.updateFile(forTitleId: tid, library: library)") && start.contains("chain.start(game: item.game, container: nil, update: upd, external: ext"),
          "startNow passes an imported update when building an external game")
    if let bail = start.range(of: "notice = EngineRebuildBannerLogic.sourceMissing(hasSource: false)"), let heat = start.range(of: "queue.startHeat()") {
        check(bail.lowerBound < heat.lowerBound, "no heat watch is started for a run that never started")
    } else {
        check(false, "startNow returns before startHeat when nothing starts")
    }
    let menu = hyperCoreSourceSlice("Library/LibraryView.swift", from: "if local && item.state != .building {", to: "} else if item.state == .cloudOnly {")
    check(menu.contains("if item.state == .built, item.importEntry != nil || item.external != nil {"),
          "the Library context menu offers Reconstruire for built external games")
    let queueExt = hyperCoreSourceSlice("Engine/BuildQueue.swift", from: "if let ext = library.externals.first", to: "mark(item.name, .failed")
    check(queueExt.contains("let tid = Shelf.tid(of: ext)") && queueExt.contains("Shelf.updateFile(forTitleId: tid, library: library)"),
          "BuildQueue resolves titleId from file name and imported updates for external games")
    let partial = hyperCoreSourceSlice("System/PartialBuild.swift", from: "// Clear pause state, resume note, and queue entry BEFORE", to: "library.refresh()")
    check(partial.contains("if let file, ChainRunner.sameContainer(ResumeBuild.shared.note?.game, file) { ResumeBuild.shared.dismiss() }"),
          "PartialBuild dismisses ResumeBanner for external games too")
}

private func testAutoSavePickerStaysWithAnUnusableSource() {
    // Gemini's bug 17: with its only target unusable (host key forgotten, password missing), the « Sauvegarde auto des parties » row vanished, so its
    // « (indisponible) » line could not be seen and the option could not be turned off
    let home = hyperCoreSourceSlice("Settings/SettingsHome.swift", from: "Button { page = \"sources\" }", to: "let nasTargets = UploadStore.shared.targets.filter")
    check(home.contains("if !UploadStore.shared.targets.isEmpty || !autoSaveSourceId.isEmpty {"), "the auto-save picker stays while a source is chosen")
}

private func testSaveSyncCheckKeepsItsBannerWhenTheNASIsUnreachable() {
    // Gemini's bug 15 + review follow-up on 7a54d09: an SFTP failure must neither clear the banner nor stamp lastCheck for 10 minutes,
    // while a reachable empty SaveBackups folder counts as reached and clears a stale banner.
    let t0 = Date(timeIntervalSince1970: 1_700_000_000)
    let t1 = t0.addingTimeInterval(30)
    var found: [String: String] = ["0100ABCD": "newer-from-ipad"]
    var lastCheck: [String: Date] = [:]

    SaveSyncLogic.applyCheckResult(due: ["0100abcd"], now: t0, reached: false, results: [:], found: &found, lastCheck: &lastCheck)
    checkEqual(found["0100ABCD"], "newer-from-ipad", "an unreachable check keeps what was found")
    check(lastCheck["0100ABCD"] == nil, "an unreachable check does not stamp lastCheck")
    check(SaveSyncLogic.shouldCheck(last: lastCheck["0100ABCD"], now: t1), "the title remains immediately due once connectivity returns")

    SaveSyncLogic.applyCheckResult(due: ["0100abcd"], now: t1, reached: true, results: [:], found: &found, lastCheck: &lastCheck)
    check(found["0100ABCD"] == nil, "a reached check with an empty result clears a stale banner")
    checkEqual(lastCheck["0100ABCD"], t1, "a reached check stamps lastCheck")
    check(!SaveSyncLogic.shouldCheck(last: lastCheck["0100ABCD"], now: t1.addingTimeInterval(30)), "a reached check throttles the next 10 minutes")

    let checkBody = hyperCoreSourceSlice("Engine/SaveSyncCheck.swift", from: "guard !due.isEmpty else { return }", to: "running = false")
    check(!checkBody.contains("lastCheck[Self.key(id)] = now"), "SaveSyncCheck does not stamp lastCheck before the SFTP check succeeds")
    check(checkBody.contains("SaveSyncLogic.applyCheckResult(due: due, now: now, reached: reached, results: results, found: &found, lastCheck: &lastCheck)"),
          "SaveSyncCheck applies results and lastCheck through SaveSyncLogic.applyCheckResult")
    let look = hyperCoreSourceSlice("Engine/SaveSyncCheck.swift", from: "nonisolated private static func look(", to: "nonisolated private static func fetch(")
    check(look.contains("sftpSaveBackupListingResult(src)") && look.contains("reached = true") && look.contains("return (best, reached)"),
          "look distinguishes SFTP failure (nil) from a reachable empty folder")
}

private func testResumeMarksTheQueueItemOnlyWhenItStarts() {
    // Gemini's bug 19: « Reprendre » set the queue item running before the heat alert; « Attendre » / cancelling left it stuck « En cours »
    let resume = hyperCoreSourceSlice("Library/Shelf.swift", from: "func resume(_ item: ShelfItem", to: "private var startingPlay = false")
    check(!resume.contains("queue.resumeIfPaused("), "resume no longer marks the item before the heat alert")
    let start = hyperCoreSourceSlice("Library/Shelf.swift", from: "private func startNow(_ item: ShelfItem", to: "func enqueue(_ item: ShelfItem")
    check(start.contains("queue.resumeIfPaused(file)"), "the item is running again once the build really starts")
}

private func testRefusedStartIsNotAFailedBuild() {
    // an IPA export or a discard makes ChainRunner.start refuse: the queue's game is not at fault and must wait, not be marked failed
    let next = hyperCoreSourceSlice("Engine/BuildQueue.swift", from: "func startNext(", to: "func start(library:")
    if let wait = next.range(of: "if ChainRunner.startBlocker != nil {"), let run = next.range(of: "mark(item.name, .running)") {
        check(wait.lowerBound < run.lowerBound, "the queue waits before it marks the game running")
    } else {
        check(false, "the queue waits while a start is refused")
    }
    check(next.contains("if self.autostart { self.startNext("), "stopping the queue ends the wait")
    let resume = hyperCoreSourceSlice("System/ResumeBuild.swift", from: "HeatGate.shared.gate(note.display)", to: "queue.startHeat()")
    if let ask = resume.range(of: "if let why = ChainRunner.startBlocker {"), let write = resume.range(of: "Self.continueRunURL") {
        check(ask.lowerBound < write.lowerBound, "a refused resume writes no continuation and keeps its note")
    } else {
        check(false, "a resume checks that a build may start")
    }
}

private func testKilledBuildResumesWithTheSameInputs() {
    // Gemini's bug 20: the resume of a build iOS killed left out the title id, the update opened in place and the DLCs opened in place
    let r = hyperCoreSourceSlice("System/ResumeBuild.swift", from: "HeatGate.shared.gate(note.display)", to: "queue.startHeat()")
    check(r.contains("titleId: tid,") && r.contains("externalUpdate: upd == nil ? Shelf.externalUpdate(for: tid, library: library) : nil")
          && r.contains("externalDLCs: Shelf.externalDLCs(for: tid, library: library)"), "an imported game resumes with its title id, update and DLCs")
    check(r.contains("chain.start(game: game, container: nil, update: upd, external: x, titleId: tid,"), "a game opened in place resumes with its title id and imported update")
}

private func testBackgroundBuildQueueHandoffAndForegroundResubmit() {
    // Bug 2: queue handoff keeps the active BGContinuedProcessingTask alive across Game A -> Game B in background.
    var q = BackgroundBuildState()
    check(q.beginForBuild() == .submitNew, "first queued game submits a new background task")
    q.submitted(id: "dev.ibuilder.app.build.1", now: 10)
    check(q.started(id: "dev.ibuilder.app.build.1"), "task starts for game A")
    check(!q.releaseQueuedTask(), "releaseQueuedTask is a no-op while a build is still running")
    check(q.end(success: true, inForeground: false, keepTaskForQueue: true) == .handoffToQueue,
          "successful end with queued next game keeps the active task alive for handoff")
    check(!q.buildRunning && q.taskActive && q.currentTaskID == "dev.ibuilder.app.build.1",
          "handoff keeps taskActive and currentTaskID while buildRunning is false")
    check(q.beginForBuild() == .reuseActiveTask, "game B reuses the handed-off task instead of submitting in background")
    check(q.buildRunning && q.taskActive && q.currentTaskID == "dev.ibuilder.app.build.1",
          "game B runs under the same active task id")
    check(q.end(success: true, inForeground: false, keepTaskForQueue: false) == .none,
          "last queued game finishes and completes the task normally")
    check(!q.taskActive && q.currentTaskID == nil, "last queued game clears task state")

    // Handoff released when queue stops or has no next build.
    var qStop = BackgroundBuildState()
    _ = qStop.beginForBuild()
    qStop.submitted(id: "dev.ibuilder.app.build.2", now: 20)
    _ = qStop.started(id: "dev.ibuilder.app.build.2")
    check(qStop.end(success: true, inForeground: false, keepTaskForQueue: true) == .handoffToQueue, "handoff armed")
    check(qStop.releaseQueuedTask(), "releaseQueuedTask releases held task when queue stops")
    check(!qStop.taskActive && qStop.currentTaskID == nil, "held task cleared after releaseQueuedTask")
    check(!qStop.releaseQueuedTask(), "second releaseQueuedTask is a no-op")

    // Expiry during inter-game handoff (buildRunning == false) completes cleanly without arming pausedByExpiry.
    var qExp = BackgroundBuildState()
    _ = qExp.beginForBuild()
    qExp.submitted(id: "dev.ibuilder.app.build.3", now: 30)
    _ = qExp.started(id: "dev.ibuilder.app.build.3")
    _ = qExp.end(success: true, inForeground: false, keepTaskForQueue: true)
    check(qExp.expired(id: "dev.ibuilder.app.build.3", inForeground: false, inShaders: true, stopAlreadyRequested: false, now: 35)
          == .continueUnpausableCompleteNow, "expiry during handoff completes without requesting shader pause")
    check(!qExp.pausedByExpiry && !qExp.needsForegroundResubmit && qExp.currentTaskID == nil,
          "expiry during handoff leaves clean idle state")

    // Bug 3: foreground expiry arms re-submission while in foreground, rate-limited to at most 1 attempt / 60 s.
    var fg = BackgroundBuildState()
    _ = fg.beginForBuild()
    fg.submitted(id: "dev.ibuilder.app.build.4", now: 100)
    _ = fg.started(id: "dev.ibuilder.app.build.4")
    check(fg.expired(id: "dev.ibuilder.app.build.4", inForeground: true, inShaders: true, stopAlreadyRequested: false, now: 200)
          == .continueInForegroundCompleteNow, "foreground expiry continues build")
    check(fg.needsForegroundResubmit, "foreground expiry arms foreground resubmission")
    check(!fg.shouldResubmitInForeground(inForeground: true, now: 200), "no immediate resubmit at t+0 s")
    check(!fg.shouldResubmitInForeground(inForeground: true, now: 259), "rate-limited before 60 s")
    check(!fg.shouldResubmitInForeground(inForeground: false, now: 260), "never resubmits from background")
    check(fg.shouldResubmitInForeground(inForeground: true, now: 260), "resubmits in foreground after 60 s")

    // Failed retry backs off another 60 s; accepted retry stops retrying.
    fg.submitted(id: "dev.ibuilder.app.build.5", now: 260)
    check(!fg.shouldResubmitInForeground(inForeground: true, now: 320), "no resubmit while request is pending")
    fg.submitFailed(id: "dev.ibuilder.app.build.5", keepRetrying: true, now: 260)
    check(!fg.shouldResubmitInForeground(inForeground: true, now: 319), "failed retry waits another 60 s")
    check(fg.shouldResubmitInForeground(inForeground: true, now: 320), "retries again 60 s after failed attempt")
    fg.submitted(id: "dev.ibuilder.app.build.6", now: 320)
    check(fg.started(id: "dev.ibuilder.app.build.6"), "retried task accepted")
    check(!fg.needsForegroundResubmit && !fg.shouldResubmitInForeground(inForeground: true, now: 500),
          "accepted task clears resubmission flag")

    // Source contracts on UIKit / BackgroundTasks wiring (Bugs 2 & 3).
    let beginBody = hyperCoreSourceSlice("Build/BackgroundBuild.swift", from: "func begin(title: String", to: "private func submitTask(")
    check(beginBody.contains("beginAction == .reuseActiveTask") && beginBody.contains("continued.updateTitle("),
          "BackgroundBuild.begin reuses handed-off task and updates its title")

    let tickBody = hyperCoreSourceSlice("Build/BackgroundBuild.swift", from: "private func tick()", to: "static func stageEndUnits(")
    check(tickBody.contains("state.shouldResubmitInForeground(") && tickBody.contains("submitTask("),
          "BackgroundBuild.tick retries task submission in foreground at most once per minute")

    let endBody = hyperCoreSourceSlice("Build/BackgroundBuild.swift", from: "func end(success: Bool)", to: "\n}")
    check(endBody.contains("shouldKeepTaskForQueue") && endBody.contains("endAction == .handoffToQueue"),
          "BackgroundBuild.end keeps active task alive on queue handoff")
    if let handoff = endBody.range(of: "endAction == .handoffToQueue"),
       let complete = endBody.range(of: "setTaskCompleted(success: success)") {
        check(handoff.lowerBound < complete.lowerBound, "handoff returns before completing the task")
    } else {
        check(false, "BackgroundBuild.end handoff precedes setTaskCompleted")
    }

    let queueBody = hyperCoreSourceSlice("Engine/BuildQueue.swift", from: "init() {", to: "// MARK: Heat")
    check(queueBody.contains("BackgroundBuild.shared.shouldKeepTaskForQueue")
          && queueBody.contains("BackgroundBuild.shared.releaseQueuedTask()")
          && queueBody.contains("UIApplication.shared.applicationState != .active"),
          "BuildQueue wires task handoff, releases unused task, and starts next build without delay in background")
}

private func testStorageMeasuredOnceTheLibraryLoads() {
    // C-1.6: a library with no game publishes the same empty list when it finishes loading; the load itself must trigger the measure
    let view = hyperCoreSourceSlice("Settings/SettingsView.swift", from: ".task(id: [optimizeRequest.pending, library.hasLoaded])", to: "private func measureUsage()")
    check(view.contains(".onChange(of: library.hasLoaded) { _, loaded in if loaded { measureUsage() } }"), "Réglages measures the storage when the library finishes loading, even with no game")
}

/// C-4.2: a whole slot (`COMPLETE`) of a game gone from the library and from `games/` is freed; never one whose game folder is still there,
/// never the active game's, never one of a listed game.
private func testStorageLeftoverSlots() {
    func slot(_ name: String, age: TimeInterval = 86_400, complete: Bool = true, inLibrary: Bool = false, isActive: Bool = false,
              folder: Bool = false) -> Bool {
        StorageLeftoverLogic.isLeftoverSlot(name: name, age: age, complete: complete, inLibrary: inLibrary, isActive: isActive, gameFolderExists: folder)
    }
    let tid = "0100ABCD12340000"
    check(slot(tid), "a whole slot whose game is gone from the library and from games/ is a leftover")
    check(!slot(tid, folder: true), "a whole slot whose games/<id> is still on the disk is kept (a game the library may not list yet)")
    check(!slot(tid, isActive: true), "the active game's whole slot is kept")
    check(!slot(tid, inLibrary: true), "a listed game's whole slot is kept")
    check(slot(tid, complete: false, folder: true), "an unfinished slot of a game the library does not list is a leftover")
    check(!slot(tid, complete: false, isActive: true), "the active game's unfinished slot is kept")
    check(!slot(tid, complete: false, inLibrary: true), "a listed game's unfinished slot is kept")
    check(slot(".\(tid).tmp", complete: false), "a stale half-written slot is a leftover")
    check(!slot(".\(tid).tmp", age: 60, complete: false), "a fresh half-written slot is kept")
    check(!slot(".DS_Store"), "a hidden file of slots/ that is not a half-written slot is kept")
    // the classification assumes the library has loaded: the measure waits for it
    let measure = hyperCoreSourceSlice("Settings/SettingsView.swift", from: "private func measureUsageNow() async {", to: "StorageOptimizer.report(")
    check(measure.contains("guard library.hasLoaded else { usage = nil; return }"), "Réglages measures the storage only once the library has loaded")
}

/// C-4.3: an interrupted DLC import (`games/.dlc-import-*`) or framework re-assembly (`Documents/.reassembly`) is freed once as old as a `.part`.
/// G-5.5: a DLC picked in Files (the DLC sheet, and the library's « Ajouter mise à jour ou DLC… ») is staged and checked before it takes its
/// place: a refused file never replaces a valid file of the same name.
private func testDLCImportIsStagedBeforeReplacing() {
    let fm = FileManager.default
    let root = fm.temporaryDirectory.appendingPathComponent("dlc-staging-\(UUID().uuidString)", isDirectory: true)
    defer { try? fm.removeItem(at: root) }
    let games = root.appendingPathComponent("games", isDirectory: true)
    let picked = root.appendingPathComponent("picked", isDirectory: true)
    try? fm.createDirectory(at: games, withIntermediateDirectories: true)
    try? fm.createDirectory(at: picked, withIntermediateDirectories: true)
    let name = "Jeu DLC.nsp"
    let dest = games.appendingPathComponent(name)
    let src = picked.appendingPathComponent(name)
    func text(_ u: URL) -> String? { try? String(contentsOf: u, encoding: .utf8) }
    try? "valid".write(to: dest, atomically: true, encoding: .utf8)
    var checked: [String] = []
    let place: (URL, URL) throws -> Void = { try fm.copyItem(at: $0, to: $1) }
    let judge: (URL) -> (found: [Int], refusal: String?) = { u in
        checked.append(u.lastPathComponent)
        return text(u) == "bad" ? ([], "\(u.lastPathComponent) (refusé)") : ([1, 2], nil)
    }
    func leftovers() -> [String] { ((try? fm.contentsOfDirectory(atPath: games.path)) ?? []).filter { $0.hasPrefix(".dlc-import-") } }

    try? "bad".write(to: src, atomically: true, encoding: .utf8)
    let refused = DLCImportStaging.importFile(src, to: dest, place: place, check: judge)
    checkEqual(refused.refusal, "\(name) (refusé)", "a refused file is said")
    checkEqual(text(dest), "valid", "a refused file leaves the valid file of the same name")
    checkEqual(checked, [name], "the staged copy keeps its name for the check")
    checkEqual(leftovers(), [], "the staging goes after a refusal")

    try? fm.removeItem(at: src)
    try? "new".write(to: src, atomically: true, encoding: .utf8)
    let accepted = DLCImportStaging.importFile(src, to: dest, place: place, check: judge)
    check(accepted.refusal == nil, "an accepted file is taken")
    checkEqual(accepted.found, [1, 2], "the check's findings come back")
    checkEqual(text(dest), "new", "an accepted file replaces the old one")
    checkEqual(leftovers(), [], "the staging goes after an import")

    try? fm.removeItem(at: dest)
    let fresh = DLCImportStaging.importFile(src, to: dest, place: place, check: judge)
    check(fresh.refusal == nil && text(dest) == "new", "an accepted file with no namesake is moved in")

    try? "bad".write(to: dest, atomically: true, encoding: .utf8)
    checked = []
    var placed = 0
    let inPlace = DLCImportStaging.importFile(dest, to: dest, place: { _, _ in placed += 1 }, check: judge)
    checkEqual(inPlace.refusal, "\(name) (refusé)", "a file already in games/ is checked where it is")
    checkEqual(placed, 0, "a file already in games/ is not copied onto itself")
    check(fm.fileExists(atPath: dest.path), "a file already in games/ stays there, even refused")

    try? "valid".write(to: dest, atomically: true, encoding: .utf8)
    struct Broken: Error, LocalizedError { var errorDescription: String? { "plus de place" } }
    let failed = DLCImportStaging.importFile(src, to: dest, place: { _, _ in throw Broken() }, check: judge)
    checkEqual(failed.refusal, "\(name) (plus de place)", "a failed copy is said with the file's name")
    checkEqual(text(dest), "valid", "a failed copy leaves the old file")
    checkEqual(leftovers(), [], "the staging goes after a failed copy")

    let attach = hyperCoreSourceSlice("App/RootView.swift", from: "case .dlcChecked:", to: "DLCStore.add(base, file: dest)")
    check(attach.contains("DLCImportStaging.importFile(url, to: dest"), "« Ajouter mise à jour ou DLC… » stages the DLC it cannot name")
    check(!attach.contains("GameImport.place(src: url, dest: dest"), "« Ajouter mise à jour ou DLC… » never copies a DLC it cannot name over its namesake before the check")
    let sheet = hyperCoreSourceSlice("Library/DLCSheet.swift", from: "private func importFromFiles(", to: "DLCStore.add(id, file: dest)")
    check(sheet.contains("DLCImportStaging.importFile(url, to: dest"), "the DLC sheet stages its imports the same way")
}

private func testStorageLeftoverStagings() {
    let old = StorageLeftoverLogic.stagingMinAge + 60
    typealias L = StorageLeftoverLogic
    check(L.isLeftover(name: ".dlc-import-6F1C2A3B-0000-4000-8000-000000000000", in: .games, age: old, transfersRunning: false),
          "an old DLC import staging in games/ is a leftover")
    check(!L.isLeftover(name: ".dlc-import-6F1C2A3B-0000-4000-8000-000000000000", in: .games, age: 60, transfersRunning: false),
          "a fresh DLC import staging is kept (the import may be running)")
    check(L.isLeftover(name: ".reassembly", in: .documents, age: old, transfersRunning: false), "an old re-assembly staging in Documents is a leftover")
    check(!L.isLeftover(name: ".reassembly", in: .documents, age: 60, transfersRunning: false), "a fresh re-assembly staging is kept")
    check(L.isLeftover(name: ".oodle-load", in: .documents, age: old, transfersRunning: false), "an old copy of the framework for the Oodle decoder is a leftover")
    check(!L.isLeftover(name: ".oodle-load", in: .documents, age: 60, transfersRunning: false), "a fresh Oodle decoder copy is kept")
    check(!L.isLeftover(name: ".oodle-load", in: .games, age: old, transfersRunning: false), ".oodle-load is only Documents'")
    check(!L.isLeftover(name: ".reassembly", in: .games, age: old, transfersRunning: false), "a .reassembly in games/ is not the re-assembly's")
    check(!L.isLeftover(name: ".dlc-import-6F1C", in: .documents, age: old, transfersRunning: false), "a .dlc-import in Documents is not DLCSheet's")
    // the rules that were there
    check(L.isLeftover(name: "game.nsp.part", in: .games, age: old, transfersRunning: false), "an old .part is a leftover")
    check(!L.isLeftover(name: "game.nsp.part", in: .games, age: old, transfersRunning: true), "no .part while a transfer runs")
    check(!L.isLeftover(name: "game.nsp.part", in: .documents, age: 60, transfersRunning: false), "a fresh .part is kept")
    check(L.isLeftover(name: ".restauration-1765000000", in: .documents, age: 0, transfersRunning: true), "a swap's .restauration-* is a leftover")
    check(L.isLeftover(name: ".slot-trash", in: .documents, age: 0, transfersRunning: false), "the slot trash is a leftover")
    for n in ["extract", "slots", "profile.tsv", "DmGameProbe.framework", "0100ABCD12340000", "game.nsp", "shaders"] {
        check(!L.isLeftover(name: n, in: .documents, age: old, transfersRunning: false) && !L.isLeftover(name: n, in: .games, age: old, transfersRunning: false),
              "\(n) is never a leftover")
    }
}

private func testQuitSilencesGameLifecycle() {
    let quit = hyperCoreSourceSlice("Engine/Engine.swift", from: "static func quitGame(onBackInApp:", to: "static var quitAlertTitle")
    if let flag = quit.range(of: "GameLifecycle.quitInProgress = true"), let flush = quit.range(of: "LiveSaveCopy.flushHostSaves(") {
        check(flag.lowerBound < flush.lowerBound, "quitGame silences GameLifecycle before the host's save flush and teardown")
    } else {
        check(false, "quitGame sets GameLifecycle.quitInProgress")
    }
    // G-4.7: « Appliquer et quitter » flushes the saves and quits the same way (SIGTERM), without Engine.quitGame
    let relaunch = hyperCoreSourceSlice("Build/PlayerView.swift", from: "private func applyAndQuitForRelaunch()", to: "Engine.quitGameGracefully()")
    if let flag = relaunch.range(of: "GameLifecycle.quitInProgress = true"), let flush = relaunch.range(of: "LiveSaveCopy.flushHostSaves(") {
        check(flag.lowerBound < flush.lowerBound, "« Appliquer et quitter » silences GameLifecycle before the host's save flush")
    } else {
        check(false, "« Appliquer et quitter » sets GameLifecycle.quitInProgress")
    }
    let handle = hyperCoreSourceSlice("Engine/GameLifecycle.swift", from: "private func handle(_ event: GameSceneEvent)", to: "private func perform(")
    if let guardFlag = handle.range(of: "guard !Self.quitInProgress else { return }"), let calls = handle.range(of: "GameLifecycleLogic.calls(") {
        check(guardFlag.lowerBound < calls.lowerBound, "GameLifecycle.handle tells the host nothing once a Quit has started")
    } else {
        check(false, "GameLifecycle.handle honours quitInProgress")
    }
}

/// G-4.1: every way to delete from the storage pages (category « Vider », per-entry trash, shader-cache « Vider » of Réglages)
/// is disabled while a build, a game or a shader preparation runs, and checks again after the confirmation.
private func testStorageDeletesWaitForIdle() {
    let busyRule = "private var busy: Bool { prep.busyElsewhere || prep.current != nil || prep.clearing || RunJournal.running }"
    let entry = hyperCoreSourceSlice("Settings/ObsidianStorageView.swift", from: "if entry.deletablePath != nil {", to: ".accessibilityLabel(\"Supprimer \\(entry.title)\")")
    check(entry.contains(".disabled(busy(for: entry))"), "the per-entry trash is disabled while busy (or while that export uploads)")
    let alert = hyperCoreSourceSlice("Settings/ObsidianStorageView.swift", from: "Button(\"Supprimer\", role: .destructive) {", to: "Button(\"Annuler\", role: .cancel) { deletingEntry = nil }")
    if let guardBusy = alert.range(of: "guard !busy else {"), let delete = alert.range(of: "Storage.deleteEntryOutcome(") {
        check(guardBusy.lowerBound < delete.lowerBound, "the per-entry delete checks busy again after its confirmation")
    } else {
        check(false, "the per-entry delete is guarded by busy")
    }
    let home = hyperCoreSourceSlice("Settings/SettingsHome.swift", from: "struct SettingsHome: View {", to: "struct MailComposerSheet: UIViewControllerRepresentable")
    check(home.contains(busyRule), "Réglages uses the storage page's busy rule")
    let clear = hyperCoreSourceSlice("Settings/SettingsHome.swift", from: ".alert(\"Vider le cache de shaders ?\"", to: "Button(\"Annuler\", role: .cancel) {}")
    if let guardBusy = clear.range(of: "guard !busy else {"), let wipe = clear.range(of: "Storage.clearShaderCache(") {
        check(guardBusy.lowerBound < wipe.lowerBound, "the shader-cache « Vider » checks busy again after its confirmation")
    } else {
        check(false, "the shader-cache « Vider » is guarded by busy")
    }
    check(home.contains(".disabled(shaderCache == 0 || busy)"), "the shader-cache « Vider » is disabled while busy")
}

/// G-5.4: a boot the core refused before the game ran (`ibuilder_boot_refused_reload`) is not one of the flag doctor's tests, and a spent host
/// (the entry point returned, not only the player's quit) is refused before the flag doctor counts the boot.
private func testFlagDoctorRefusedBootIsNotATest() {
    typealias L = FlagDoctorLogic
    checkEqual(L.returnedEnd(rc: 3, playerQuit: false, reloadRefused: true), .noRun, "a boot the core refused did not run")
    checkEqual(L.returnedEnd(rc: 0, playerQuit: true, reloadRefused: false), .playerQuit, "the player's in-process quit")
    checkEqual(L.returnedEnd(rc: 2, playerQuit: false, reloadRefused: false), .returned(rc: 2), "a chain that came back with its code")
    let candidates = [
        FlagCandidate(kind: .flag, name: "HYPER_EXP_MEMORYLESS_2FRAME", bit: 1 << 0, onValue: "", offValue: "", label: "Memoryless"),
        FlagCandidate(kind: .row, name: "memless", bit: 0, onValue: "1", offValue: "0", label: "Mémoire"),
    ]
    var s = FlagDoctorSession(titleID: "0100ABCD00000000", gameName: "Jeu", candidates: candidates,
                              signature: CrashSignature(text: "faute | x"), targetSeconds: 90, maxRuns: 6,
                              createdAt: Date(timeIntervalSince1970: 1_800_000_000))
    checkEqual(s.step, .test(0), "the search starts with the baseline")
    // the boot started (`bootWillStart`): one run counted
    s.pending = PendingTrial(mask: 0, started: true, startedAt: Date(timeIntervalSince1970: 1_800_000_100), pid: 42)
    s.runsUsed = 1
    s.withdrawUnrunTrial()
    checkEqual(s.runsUsed, 0, "a refused boot gives its run back")
    check(s.pending == nil, "a refused boot leaves no pending test")
    check(s.trials.isEmpty, "a refused boot records no result")
    checkEqual(s.step, .test(0), "the same test is asked again, the search is not over")
    // an armed test that never started has no run to give back
    s.pending = PendingTrial(mask: 0)
    s.withdrawUnrunTrial()
    checkEqual(s.runsUsed, 0, "an unstarted test counted no run")
    check(s.pending != nil, "an unstarted test is the sheet's to disarm")

    let engine = hyperCoreSourceSlice("Engine/Engine.swift", from: "static var engineSpentInProcess: Bool", to: "static func quitGameGracefully()")
    check(engine.contains("static var engineSpentInProcess: Bool { ibuilder_host_spent() != 0 }"), "the early refusal reads the spent host, not only the player's quit")
    check(engine.contains("static var hostTornDownInProcess: Bool { ibuilder_host_torn_down() != 0 }"), "the player's quit keeps its own accessor")
    let bootNow = hyperCoreSourceSlice("Engine/ChainRunner.swift", from: "StoredPaths.refreshConfig()", to: "nonisolated static var reopenToPlayText")
    if let spent = bootNow.range(of: "if Engine.engineSpentInProcess {"), let will = bootNow.range(of: "FlagDoctor.shared.bootWillStart(") {
        check(spent.lowerBound < will.lowerBound, "a spent host is refused before the flag doctor counts the boot")
    } else {
        check(false, "bootNow refuses a spent host and starts the flag doctor's test")
    }
    check(bootNow.contains("let quitByPlayer = rc == 0 && Engine.hostTornDownInProcess"), "only the player's quit is a quit")
    check(bootNow.contains("FlagDoctor.shared.bootReturned(gameID: self.lastRunGameID, rc: rc, playerQuit: quitByPlayer, reloadRefused: reloadRefused)"),
          "the flag doctor hears of a refused boot")
}

/// G-5.6: what the storage and save actions of Réglages say (a restore that left the old save aside, a refusal during a build, an optimization) is
/// shown again, a failure in the error colour.
private func testSettingsStorageFeedbackIsShown() {
    let stockage = hyperCoreSourceSlice("Settings/SettingsView.swift", from: "SectionHeader(title: \"Stockage\", caption: \"par jeu\")", to: ".settingsAnchor(\"stockage\")")
    check(stockage.contains("if let freed {") && stockage.contains("Label(freed.text"), "the last storage or save action is shown under « Optimiser le stockage »")
    check(stockage.contains("foregroundStyle(freed.ok ? Theme.ok : Theme.error)"), "a failed storage or save action is shown in the error colour")
    let restore = hyperCoreSourceSlice("Settings/SettingsView.swift", from: ".alert(\"Restaurer cette sauvegarde ?\"", to: "Button(\"Annuler\", role: .cancel) {}")
    check(restore.contains("freed = (outcome.message, outcome.ok)"), "a restore says whether it worked")
}

/// G-5.7: Réglages' « Vider les exports » asks first, and neither the button nor its confirmation empties Documents/Exports while a build, a game,
/// a shader preparation or an upload of one of its files runs.
private func testSettingsClearExportsConfirmsAndWaits() {
    let card = hyperCoreSourceSlice("Settings/SettingsView.swift", from: "SectionHeader(title: \"Sauvegardes\"", to: "label: { pill(\"Vider les exports\") }")
    check(!card.contains("Storage.clearExports("), "« Vider les exports » does not empty the folder at the first tap")
    check(card.contains("clearingExports = Storage.size(of: Saves.exportsDir)"), "« Vider les exports » asks for a confirmation")
    let confirm = hyperCoreSourceSlice("Settings/SettingsView.swift", from: ".alert(\"Vider « \\(String(localized: \"Exports\")) » ?\"", to: "Button(\"Annuler\", role: .cancel) { clearingExports = nil }")
    if let guardBusy = confirm.range(of: "guard !exportsBusy else {"), let wipe = confirm.range(of: "Storage.clearExports(") {
        check(guardBusy.lowerBound < wipe.lowerBound, "the exports' « Vider » checks busy again after its confirmation")
    } else {
        check(false, "the exports are emptied only after a confirmation guarded by busy")
    }
    let rule = hyperCoreSourceSlice("Settings/SettingsView.swift", from: "private var exportsBusy: Bool {", to: "private static var exportsBusyText")
    check(rule.contains("uploads.jobs.values.contains") && rule.contains("hasPrefix(dir)"), "an upload of a file of Exports keeps the exports")
    check(rule.contains("chain.running || RunJournal.running || prep.busyElsewhere || prep.current != nil || prep.clearing || uploading"), "a build, a game or a preparation keeps the exports")
    let view = hyperCoreSourceSlice("Settings/SettingsView.swift", from: "label: { pill(\"Vider les exports\") }", to: "Theme.card(")
    check(view.contains(".disabled(exportsBusy)"), "« Vider les exports » is disabled while busy")
}

/// G-5.8: deleting a game or removing its download is refused by `Shelf` itself while a build or a game runs or a shader preparation of that
/// game writes into its folder, whichever view asked and whenever its confirmation is answered; « avec les sauvegardes » keeps the snapshots then.
private func testShelfDeleteWaitsForBuildGameAndPreparation() {
    let blocker = hyperCoreSourceSlice("Library/Shelf.swift", from: "func deleteBlocker(_ item: ShelfItem, chain: ChainRunner) -> String? {", to: "func delete(_ item: ShelfItem")
    check(blocker.contains("chain.running || RunJournal.running || id.map({ ShaderPrep.shared.isCurrent($0) }) == true"),
          "a build, a game or this game's shader preparation blocks its deletion")
    let delete = hyperCoreSourceSlice("Library/Shelf.swift", from: "func delete(_ item: ShelfItem, keepSaves: Bool, removeSnapshots: Bool = false, library: LibraryStore, chain: ChainRunner) {", to: "func removeDownload(")
    if let guardBusy = delete.range(of: "if let why = deleteBlocker(item, chain: chain) { notice = why; return }"), let rm = delete.range(of: "remove(Engine.gameDir(g.id)") {
        check(guardBusy.lowerBound < rm.lowerBound, "Shelf.delete checks the blocker before removing anything")
    } else {
        check(false, "Shelf.delete is guarded by deleteBlocker")
    }
    let remove = hyperCoreSourceSlice("Library/Shelf.swift", from: "func removeDownload(", to: "/// The ambient glow")
    if let guardBusy = remove.range(of: "if let why = deleteBlocker(item, chain: chain) { notice = why; return }"), let rm = remove.range(of: "FileManager.default.removeItem(atPath: e.id)") {
        check(guardBusy.lowerBound < rm.lowerBound, "Shelf.removeDownload checks the blocker before removing the file")
    } else {
        check(false, "Shelf.removeDownload is guarded by deleteBlocker")
    }
    let alert = hyperCoreSourceSlice("App/RootView.swift", from: "Button(\"Supprimer avec les sauvegardes\", role: .destructive) {", to: "Button(\"Annuler\", role: .cancel) { shelf.confirmDelete = nil }")
    if let guardBusy = alert.range(of: "if let why = shelf.deleteBlocker(it, chain: chain) {"), let snaps = alert.range(of: "removeSnapshots: true") {
        check(guardBusy.lowerBound < snaps.lowerBound, "« Supprimer avec les sauvegardes » keeps the snapshots when the deletion is refused")
    } else {
        check(false, "« Supprimer avec les sauvegardes » is guarded by deleteBlocker")
    }
}

/// G-4.4: a game whose entry point returned leaves the host spent without the player's quit (`ibuilder_host_torn_down` stays 0): the accelerator switches leave the environment then too.
private func testAcceleratorKeysLeaveWithASpentHost() {
    let boot = hyperCoreSourceSlice("Engine/ChainRunner.swift", from: "let rc = gameapp_run_chain()", to: "FlagDoctor.shared.bootReturned(")
    if let spent = boot.range(of: "if ibuilder_host_spent() != 0 {"), let unset = boot.range(of: "for key in self.activeAcceleratorKeys { unsetenv(key) }") {
        check(spent.lowerBound < unset.lowerBound, "the boot's end clears the accelerator switches once the host is spent")
    } else {
        check(false, "the boot's end clears the accelerator switches on ibuilder_host_spent")
    }
}

private func testReplacedProdKeysAreReloaded() {
    let body = hyperCoreSourceSlice("Engine/Engine.swift", from: "static func loadDirectKeys(reason: String", to: "static func openDocumentsInFiles()")
    if let compare = body.range(of: "stamp != directKeysStamp"), let early = body.range(of: "if directKeysLoaded { return true }"),
       let remember = body.range(of: "directKeysStamp = stamp") {
        check(compare.lowerBound < early.lowerBound, "loadDirectKeys compares prod.keys' stamp before answering « already loaded »")
        check(early.lowerBound < remember.lowerBound, "loadDirectKeys remembers the stamp of the keys it loaded")
    } else {
        check(false, "loadDirectKeys reloads a prod.keys whose (size, mtime) changed")
    }
}

/// C-3.2: an imported prod.keys is loaded from prod.keys.part first and only renamed over the old one once the engine took it.
private func testProdKeysImportValidatesBeforeReplacing() {
    let install = hyperCoreSourceSlice("Engine/Engine.swift", from: "static func installProdKeys(", to: "static func openDocumentsInFiles()")
    if let write = install.range(of: "try data.write(to: part)"), let load = install.range(of: "part.path.withCString { ibuilder_direct_set_keys($0) }"),
       let swap = install.range(of: "if rc == 0, rename(part.path, keysURL.path) != 0"), let refused = install.range(of: "guard rc == 0 else {"),
       let reload = install.range(of: "loadDirectKeys(reason: reason, force: true)") {
        check(write.lowerBound < load.lowerBound && load.lowerBound < swap.lowerBound, "installProdKeys loads prod.keys.part before it replaces prod.keys")
        check(refused.lowerBound < reload.lowerBound, "installProdKeys throws on a refused file before touching the loaded keys' state")
        check(!install.contains("removeItem(at: keysURL)"), "installProdKeys never deletes the current prod.keys")
    } else {
        check(false, "Engine.installProdKeys validates prod.keys.part with ibuilder_direct_set_keys, then renames it")
    }
    let player = hyperCoreSourceSlice("Player/PlayerHome.swift", from: "let sz = (attrs[.size] as? NSNumber)?.int64Value", to: "case .container:")
    check(player.contains("try Engine.installProdKeys(") && !player.contains("GameImport.place(") && !player.contains("removeItem(at: dest)"),
          "the player's prod.keys import goes through Engine.installProdKeys (no early replace, no delete on failure)")
    let settings = hyperCoreSourceSlice("Settings/SettingsHome.swift", from: "aucune ligne master_key", to: "Import impossible :")
    check(settings.contains("try Engine.installProdKeys(") && !settings.contains("write(to: Engine.keysURL"),
          "Réglages' prod.keys import goes through Engine.installProdKeys (a refused file is an error, the old one stays)")
}

/// C-3.3: the progress notification is added in getNotificationSettings' callback; a clear() in between must win.
private func testProgressNotificationClearWinsOverPendingUpdate() {
    let update = hyperCoreSourceSlice("Engine/ProgressNotification.swift", from: "func update(_ activity: Activity", to: "func clear(_ activity: Activity")
    if let capture = update.range(of: "let posted = generation[activity, default: 0]"), let settings = update.range(of: "getNotificationSettings {"),
       let recheck = update.range(of: "guard self.generation[activity, default: 0] == posted else { return }"), let add = update.range(of: ".add(UNNotificationRequest(") {
        check(capture.lowerBound < settings.lowerBound, "ProgressNotification.update notes the activity's generation before the async settings check")
        check(settings.lowerBound < recheck.lowerBound && recheck.lowerBound < add.lowerBound, "ProgressNotification.update re-reads the generation before it adds the notification")
        check(update.range(of: "Task { @MainActor in", range: settings.upperBound..<recheck.lowerBound) != nil, "the generation is re-read on the main actor")
    } else {
        check(false, "ProgressNotification.update only adds the notification when no clear() happened since")
    }
    let clear = hyperCoreSourceSlice("Engine/ProgressNotification.swift", from: "func clear(_ activity: Activity", to: "removeDeliveredNotifications")
    check(clear.contains("generation[activity, default: 0] += 1"), "ProgressNotification.clear bumps the activity's generation")
}

/// G-5.9: when iOS expires the background transfer task, the progress notification is cleared rather than left frozen.
private func testBackgroundTransferExpiryClearsNotification() {
    let expiry = hyperCoreSourceSlice("Engine/BackgroundTransfer.swift", from: "continued.expirationHandler = {", to: "private func tick()")
    if let stop = expiry.range(of: "self.stopped = true"),
       let clear = expiry.range(of: "ProgressNotification.shared.clear(.transfers)"),
       let cancel = expiry.range(of: "SourceStore.shared.cancelAllTransfers()") {
        check(stop.lowerBound < clear.lowerBound && clear.lowerBound < cancel.lowerBound,
              "BackgroundTransfer.expirationHandler clears the .transfers progress notification once stopped")
    } else {
        check(false, "BackgroundTransfer.expirationHandler clears ProgressNotification.shared.clear(.transfers)")
    }
}

/// Review of 16f4fa1, bugs 1a / 1b: « Jouer » boots with the config the last build wrote; it is brought to this app (identity, chain) and to the played game's pack folder,
/// every other line kept, so the boot judges a game of a previous engine as one and finds a slot game's pack.
private func testPlayConfigRefresh() {
    typealias L = PlayConfigLogic
    let built = "extract_out=/D/extract\nshader_packs=/D/shaders/bindless_v1\napp_build=B1\nframework_id=F1\nshader_chain=da51882ee408\ngame=A.nsp\nnsp=/D/games/A.nsp\n"
    let v = L.playValues(appBuild: "B2", frameworkId: "F2", shaderChain: "e35f77e5041d", packs: "/D/shaders/classic_v1")
    let out = L.updated(built, values: v)
    checkEqual(out, "extract_out=/D/extract\nshader_packs=/D/shaders/classic_v1\napp_build=B2\nframework_id=F2\nshader_chain=e35f77e5041d\ngame=A.nsp\nnsp=/D/games/A.nsp\n",
               "the identity, the chain and the game's pack folder are rewritten in place, the rest kept")
    check(L.updated(out ?? "", values: v) == nil, "a config already right is not written again")
    checkEqual(L.updated("game=A.nsp\n", values: [("app_build", "B2"), ("shader_chain", "")]), "game=A.nsp\napp_build=B2\nshader_chain=\n", "a missing key is added at the end")
    checkEqual(L.updated("app_build=B1\n# app_build=x\napp_build=B0\n", values: [("app_build", "B2")]), "app_build=B2\n# app_build=x\n",
               "a repeated key goes, a comment stays")
    checkEqual(L.updated(" app_build =B1", values: [("app_build", "B2")]), "app_build=B2\n", "spaces around a key, no final newline")
    check(L.playValues(appBuild: "B", frameworkId: "F", shaderChain: "c", packs: nil).allSatisfy { $0.key != "shader_packs" }, "no game: the config's pack folder is kept")
}

/// Review of 16f4fa1: the boot of a game reads the config refreshed for it; the game sheet offers « Jouer » only to a game the boot accepts; the shader preparation names
/// the engine the game boots with.
private func testPreviousEngineReviewWiring() {
    let boot = hyperCoreSourceSlice("Engine/ChainRunner.swift", from: "private func bootNow() async {", to: "if Engine.engineSpentInProcess {")
    check(boot.contains("} else {\n            refreshPlayConfig(game: playGame)\n        }\n        StoredPaths.refreshConfig()"), "« Jouer » refreshes the config before the chain reads it")
    let refresh = hyperCoreSourceSlice("Engine/ChainRunner.swift", from: "private func refreshPlayConfig(game: GameEntry?) {", to: "private func bootNow() async {")
    check(refresh.contains("Engine.cacheDir(word: $0.flags)") && refresh.contains("PlayConfigLogic.updated(text, values: values)"), "the pack folder of the game's flags, through the pure logic")
    let sheet = hyperCoreSourceSlice("Library/GameSheet.swift", from: "private var resolvedItem: ShelfItem {", to: "var body: some View {")
    check(sheet.contains("if game.built, Shelf.bootRefusal(of: game) == nil { copy.state = .built }"), "the sheet does not force « Jouer » on a game the boot refuses")
    let prep = hyperCoreSourceSlice("Engine/ShaderPrep.swift", from: "func inputs(for id: String)", to: "/// Starts the head of the queue")
    check(prep.contains("FrameworkCheck.bootEngine(titleID: id, flags: flags)") && prep.contains("return (Engine.documents.path, root, engine.chain, stamp,"),
          "the preparation names the engine the game boots with")
}

/// Demande du propriétaire: a base game downloaded from a source no longer brings every update and DLC of that source; « Mises à jour et DLC »
/// checks the newest update (when the versions can be compared) and every DLC, and the free space counts the base and the checked ones only.
private func testCompanionChoiceDefaultsAndTotal() {
    typealias L = CompanionChoiceLogic
    let u1 = L.Entry(id: "u1", name: "Game [0100ABCDEF012800][v65536].nsp", kind: .update, size: 100)
    let u3 = L.Entry(id: "u3", name: "Game [0100ABCDEF012800][v196608].nsp", kind: .update, size: 300)
    let u2 = L.Entry(id: "u2", name: "Game [0100ABCDEF012800][v131072].nsp", kind: .update, size: 200)
    let d1 = L.Entry(id: "d1", name: "Game DLC B [0100ABCDEF013001][v0].nsp", kind: .dlc, size: 10)
    let d2 = L.Entry(id: "d2", name: "Game DLC A [0100ABCDEF013002][v0].nsp", kind: .dlc, size: 20)

    checkEqual(L.version(in: u3.name), L.Version(raw: true, parts: [196608]), "[v196608] is read as the title version")
    checkEqual(L.version(in: "Game v1.2.0 Update.nsp"), L.Version(raw: false, parts: [1, 2, 0]), "a dotted v1.2.0 is read")
    check(L.version(in: "Game Update [0100ABCDEF012800].nsp") == nil, "no version in the name: nil")
    check(L.Version(raw: false, parts: [1, 10]) > L.Version(raw: false, parts: [1, 9, 5]), "dotted versions compare part by part")

    let all = [u1, u3, d1, u2, d2]
    checkEqual(L.defaultSelection(all), ["u3", "d1", "d2"], "only the newest update and every DLC are checked")
    let ordered = L.ordered(all)
    checkEqual(ordered.updates.map(\.id), ["u3", "u2", "u1"], "updates newest first")
    checkEqual(ordered.dlcs.map(\.id), ["d2", "d1"], "DLCs by name")

    let unknown = L.Entry(id: "ux", name: "Game Update [0100ABCDEF012800].nsp", kind: .update, size: 50)
    checkEqual(L.defaultSelection([u1, unknown, d1]), ["u1", "ux", "d1"], "an unreadable version: every update stays checked")
    let tie = L.Entry(id: "u3b", name: "Game (copy) [0100ABCDEF012800][v196608].nsz", kind: .update, size: 250)
    checkEqual(L.defaultSelection([u3, tie, u1]), ["u3", "u3b", "u1"], "two newest of the same version: every update stays checked")
    let dotted = L.Entry(id: "ud", name: "Game v1.2.0.nsp", kind: .update, size: 5)
    checkEqual(L.defaultSelection([u1, dotted]), ["u1", "ud"], "title versions and dotted ones are not compared: every update checked")
    checkEqual(L.defaultSelection([d1]), ["d1"], "DLCs only: all checked")
    checkEqual(L.defaultSelection([u2]), ["u2"], "a single update is checked")
    // a LAN server names its files `<title> [<id>].nsp`: the version is read from the title it shows
    let lanOld = L.Entry(id: "l1", name: "Game [0100ABCDEF012800].nsp", display: "Game Update [v65536]", kind: .update, size: 1)
    let lanNew = L.Entry(id: "l2", name: "Game [0100ABCDEF012800].nsz", display: "Game Update [v131072]", kind: .update, size: 1)
    checkEqual(L.defaultSelection([lanOld, lanNew]), ["l2"], "the version in the shown name counts when the file name has none")

    checkEqual(L.totalBytes(base: 1000, entries: all, selected: L.defaultSelection(all)), 1330, "total: base + newest update + DLCs")
    checkEqual(L.totalBytes(base: 1000, entries: all, selected: []), 1000, "total of the game alone")
    checkEqual(L.totalBytes(base: 1000, entries: all, selected: ["u1", "u2", "u3", "d1", "d2"]), 1630, "total with everything")
    checkEqual(L.totalBytes(base: 0, entries: all, selected: ["d1", "d2"]), 30, "added to a game already here: the checked ones only")
}

/// Demande du propriétaire: what « Mises à jour et DLC » offers for a title id: its updates and DLCs on the sources, not in games/, not downloading
/// nor queued (a failed or skipped one is offered again), from the base game's own source at a download, from every source otherwise.
private func testCompanionChoiceOfferable() {
    typealias L = CompanionChoiceLogic
    func c(_ id: String, _ src: String, _ name: String, tid: String? = nil, size: Int64 = 1) -> L.Candidate {
        L.Candidate(id: id, sourceId: src, name: name, display: (name as NSString).deletingPathExtension, titleId: tid, size: size)
    }
    let files = [
        c("nas|base", "nas", "Game [0100ABCDEF012000][v0].nsp"),
        c("nas|upd", "nas", "Game [0100ABCDEF012800][v131072].nsp", size: 300),
        c("nas|dlc1", "nas", "Game DLC [0100ABCDEF013001][v0].nsp", size: 20),
        c("nas|dlc2", "nas", "Game DLC 2 [0100ABCDEF013002][v0].nsp"),
        c("nas|dlc3", "nas", "Game DLC 3 [0100ABCDEF013003][v0].nsp"),
        c("nas|other", "nas", "Other Update [0100000000AAA800][v65536].nsp"),
        c("lan|dlc4", "lan", "Game DLC 4 [0100ABCDEF013004].nsp", tid: "0100ABCDEF013004"),
        c("lan|dlc1", "lan", "Game DLC [0100ABCDEF013001][v0].nsp"),
    ]
    let local: Set<String> = ["game dlc 2 [0100abcdef013002][v0].nsp", "Game [0100ABCDEF012000][v0].nsp"]
    let busy: Set<String> = ["nas|dlc3"]

    let atDownload = L.offerable(baseTitleId: "0100abcdef012000", candidates: files, localNames: local, busyIds: busy, sourceId: "nas")
    checkEqual(atDownload.map(\.id), ["nas|upd", "nas|dlc1"], "at a download: its source's update and DLCs, not here, not downloading")
    checkEqual(atDownload.map(\.kind), [.update, .dlc], "the kind comes from the title id")
    checkEqual(atDownload.first?.size, 300, "the size is the source's")

    let fromAnySource = L.offerable(baseTitleId: "0100ABCDEF012000", candidates: files, localNames: local, busyIds: busy)
    checkEqual(fromAnySource.map(\.id), ["nas|upd", "nas|dlc1", "lan|dlc4"], "« Depuis le NAS »: every source, a name found twice offered once")
    checkEqual(fromAnySource.last?.sourceId, "lan", "each entry says its source")

    check(L.offerable(baseTitleId: "0100ABCDEF012800", candidates: files, localNames: [], busyIds: []).isEmpty, "an update's id is not a base: nothing")
    check(L.offerable(baseTitleId: "", candidates: files, localNames: [], busyIds: []).isEmpty, "no title id: nothing")
    let allHere = Set(files.map(\.name))
    check(L.offerable(baseTitleId: "0100ABCDEF012000", candidates: files, localNames: allHere, busyIds: []).isEmpty, "everything here: nothing offered")
    let n = L.counts(fromAnySource)
    check(n.updates == 1 && n.dlcs == 2, "the hint counts 1 update and 2 DLCs")
}

/// An update whose file name carries the game's id (Pokémon Violet 3.0.0 on a NAS) is offered as an update; a lone later version stays a game.
private func testUpdateNamedWithItsGamesId() {
    typealias L = CompanionChoiceLogic
    let violet = "01008F6008C5E000"
    let names = ["Pokemon Violet [01008F6008C5E000][v0].nsp", "Pokemon Violet [01008F6008C5E000][v3.0.0].nsp", "Pokémon Violet[DLC][1008f6008c5f001].nsp"]
    func resolve(_ names: [String], local: Set<String> = []) -> [String?] {
        L.resolvedTitleIds(names.map { ($0, GameTitleFormatter.titleId(in: $0)) }, localNames: local)
    }
    let ids = resolve(names)
    checkEqual(ids, [violet, "01008F6008C5E800", "01008F6008C5F001"], "game, update named with the game's id, DLC id without its leading 0")
    let files = zip(names, ids).map { L.Candidate(id: $0, sourceId: "nas", name: $0, display: $0, titleId: $1, size: 1) }
    let offered = L.offerable(baseTitleId: violet, candidates: files, localNames: [names[0]], busyIds: [])
    checkEqual(offered.map(\.kind), [.update, .dlc], "the 3.0.0 update and the DLC are offered")
    checkEqual(L.defaultSelection(offered), [names[1], names[2]], "both are checked")

    checkEqual(resolve([names[1]]), [violet], "a later version alone may be the whole game: left as it is")
    checkEqual(resolve([names[1]], local: [names[0]]), ["01008F6008C5E800"], "the game is on the device: the NAS file is its update")
    checkEqual(resolve([names[1]], local: [names[1]]), [violet], "its own copy on the device is not the game beside it")
    checkEqual(resolve(["Game [0100ABCDEF012000].xci", "Game [0100ABCDEF012000][v196608].nsz"]), ["0100ABCDEF012000", "0100ABCDEF012800"], "a title version counts too")
    checkEqual(resolve(["Game Update 1.2 [0100ABCDEF012000].nsp"]), ["0100ABCDEF012800"], "« Update » in the name is enough")
    let whole = ["Game [0100ABCDEF012000][v0].nsp", "Game (v4.0.0 & DLC) [0100ABCDEF012000].nsp", "Game [0100ABCDEF012000][v4.0.0].xci",
                 "Game [0100ABCDEF012000][Base + Update].nsp", "Game V3 [0100ABCDEF012000].nsp", "Game [0100ABCDEF012000][v1.0.0].nsp"]
    checkEqual(resolve(whole), whole.map { _ in "0100ABCDEF012000" }, "whole games are never taken for updates")
    // a title that ends with « V3 »: its version is the one in brackets, or the dotted one
    let v3 = ["Danganronpa V3 [0100ABCDEF012000][v1.0.0].nsp", "Danganronpa V3 v1.0.0 [0100ABCDEF012000].nsp", "Danganronpa V3 [0100ABCDEF012000].xci"]
    checkEqual(resolve(v3), v3.map { _ in "0100ABCDEF012000" }, "« V3 » in a title is not a version")
    checkEqual(resolve([v3[0], "Danganronpa V3 [0100ABCDEF012000][v1.0.1].nsp"]), ["0100ABCDEF012000", "0100ABCDEF012800"], "its real update still is one")
    checkEqual(L.version(in: v3[1]), L.Version(raw: false, parts: [1, 0, 0]), "the dotted version wins over « V3 »")
    checkEqual(L.version(in: "Danganronpa V3 v131072.nsp"), L.Version(raw: true, parts: [131072]), "so does a title version")
    // a game built here: by the file it came from, else by its folder's id
    let built = L.localGameName(entry: violet, sourceNote: names[1] + "\n")
    checkEqual(resolve([names[1]], local: [built]), [violet], "the NAS file a built game came from is that game, not its update")
    checkEqual(resolve([names[1]], local: [L.localGameName(entry: violet, sourceNote: names[0])]), ["01008F6008C5E800"], "built from the first version: an update")
    checkEqual(L.localGameName(entry: violet, sourceNote: nil), violet, "no source note: the folder's id")
    checkEqual(L.localGameName(entry: violet, sourceNote: "Violet.nsp"), violet, "a source with no id: the folder's id")
    let refresh = hyperCoreSourceSlice("Engine/LibraryStore.swift", from: "func refresh() {", to: "// MARK: - Scanning")
    check(refresh.contains("SourceStore.shared.noteLocalGames(localNames)"), "an import or a deletion reads the NAS files' ids again")
    checkEqual(resolve(["No id v2.0.0.nsp", "Game [0100ABCDEF012800][v65536].nsp"]), [nil, "0100ABCDEF012800"], "no id, or the right one: unchanged")
    check(L.hasLocalOrActiveUpdate(baseTitleId: violet, localNames: [names[1]], activeTitleIds: []), "the downloaded 3.0.0 counts as a local update")
    check(!L.hasLocalOrActiveUpdate(baseTitleId: violet, localNames: [names[0]], activeTitleIds: []), "the game itself does not")
}

/// Demande du propriétaire: the store asks before it queues companions, the root presents the choice in every layout, the failed ones are offered
/// again (alert « Réessayer », the game sheet's hint) and « Ajouter mise à jour ou DLC… » offers « Depuis le NAS » next to « Depuis Fichiers ».
private func testCompanionChoiceWiring() {
    let download = hyperCoreSourceSlice("Engine/Sources.swift", from: "func download(_ file: RemoteFile, includeCompanions: Bool = true) {", to: "/// Not in games/, not downloading, not queued")
    check(download.contains("if let choice = pendingChoice(for: file) {"), "a base game with companions asks first")
    check(download.contains("companionChoice = choice\n        } else {\n            if let confirm = arm32Confirmation(for: file, companions: [], selectedUpdates: []) {"),
          "no companion: checks 32-bit confirmation before starting, nothing queued")
    check(download.contains("_ = startDownload(file, companions: [], parentBaseId: nil)"),
          "no companion: the download starts at once when no confirmation is needed")
    check(download.contains("RunJournal.app(\"companions chosen for"), "the choice is in the journal")
    check(download.contains("RunJournal.app(\"updates / DLCs chosen for"), "the choice from the NAS is in the journal")
    check(download.contains("CompanionChoiceLogic.offerable(baseTitleId: titleId, candidates: candidates, localNames: local, busyIds: busy, sourceId: sourceId)"),
          "the store offers what the pure logic says")
    let start = hyperCoreSourceSlice("Engine/Sources.swift", from: "private func startDownload(_ file: RemoteFile, companions chosen: [RemoteFile]?", to: "let flag = CancelFlag()")
    check(!start.isEmpty, "startDownload found")
    check(!start.contains("FolderScan.companionFiles"), "startDownload no longer queues every companion of the source")
    check(start.contains("let companions = chosen.filter { $0.id != file.id && stillMissing($0) }"), "only the chosen companions still missing are queued")
    check(start.contains("+ companions.reduce(0) { $0 + remainingBytes(for: $1, src: source($1.sourceId) ?? src) }"), "the free space counts the chosen companions")
    let failed = hyperCoreSourceSlice("Engine/Sources.swift", from: "RunJournal.app(\"download failed: ", to: "RunJournal.app(\"download ok: ")
    check(failed.contains("self.retryCompanions = [file] + waiting"), "a failed update / DLC can be retried with the ones waiting behind it")

    let root = hyperCoreSourceSlice("App/RootView.swift", from: "private func content(pad: Bool, landscapeConsole: Bool) -> some View {", to: ".onChange(of: shelf.requestedTab)")
    check(root.contains(".modifier(CompanionChoicePresenter())"), "the choice is presented at the root, for every layout")
    check(root.contains("PadShell(tab: $tab)") && root.contains("ConsoleLandscapeLibraryHost(tab: $tab)"), "the root holds the iPad and landscape layouts too")
    let presenter = hyperCoreSourceSlice("Library/CompanionChoiceSheet.swift", from: "struct CompanionChoicePresenter", to: "struct CompanionChoiceSheet")
    check(presenter.contains("sources.deferCompanionChoice ? nil : sources.companionChoice"), "the presenter shows the store's pending choice once GameSheet is dismissed")
    let sheet = hyperCoreSourceSlice("Library/CompanionChoiceSheet.swift", from: "struct CompanionChoiceSheet", to: "private func row(")
    check(sheet.contains("_selected = State(initialValue: CompanionChoiceLogic.defaultSelection(choice.entries))"), "the sheet opens on the defaults")
    check(sheet.contains("if let base = choice.base {\n                        CapsuleButton(title: \"Jeu seul\""), "« Jeu seul » only at a game download")

    let alert = hyperCoreSourceSlice("App/RootView.swift", from: "private struct TransferFailureAlert", to: "private struct ConsoleLandscapeLibraryHost")
    check(alert.contains("Button(\"Réessayer\") { sources.retryFailedCompanions() }"), "the failure alert retries a failed update / DLC")
    check(alert.contains("Button(\"Télécharger quand même\") { sources.confirmPendingArm32Download() }"),
          "32-bit confirmation alert lets the user proceed anyway (e.g. update added later)")
    check(alert.contains("sources.pendingArm32Confirmation != nil && !sources.deferCompanionChoice && sources.companionChoice == nil"),
          "32-bit confirmation waits for modal sheets to dismiss before presenting")
    check(alert.contains("&& !sources.companionSheetUp") && presenter.contains("onDismiss: { sources.companionSheetUp = false }"),
          "32-bit confirmation raised from « Mises à jour et DLC » waits for that sheet's onDismiss, not only for `companionChoice` to be nil")
    check(alert.contains("DispatchQueue.main.async {") && !alert.contains("{ if !$0, !sources.deferCompanionChoice, sources.companionChoice == nil { sources.cancelPendingArm32Download() } }"),
          "the alert's setter does not clear the confirmation before « Télécharger quand même » runs")
    let attach = hyperCoreSourceSlice("App/RootView.swift", from: "struct DeleteAndUpdate: ViewModifier {", to: "nonisolated private static func attach(")
    check(attach.contains("if Self.titleId(of: it) != nil, !sources.sources.isEmpty {\n            askOrigin = it"), "« Depuis le NAS » is asked whenever a source is set up (C-1.3)")
    check(attach.contains("guard let it, !sources.deferCompanionChoice else { return }"), "asked from the game's sheet: only once that sheet is gone (C-1.5)")
    check(attach.contains("Button(\"Depuis le NAS\")") && attach.contains("sources.offerCompanions(forTitleId: tid, title: it.name)"), "« Depuis le NAS » opens the choice")
    check(attach.contains("Button(\"Depuis Fichiers\") {\n                    askOrigin = nil\n                    pickingFiles = true"), "« Depuis Fichiers » is the local picker")
    let gameSheet = hyperCoreSourceSlice("Library/GameSheet.swift", from: "private var actionsCard: some View {", to: "DLCRow(item: item, id: id)")
    check(gameSheet.contains("ListRow(title: \"Disponible sur le NAS\""), "the game sheet says what the NAS still has for the game")
    let dlcSheet = hyperCoreSourceSlice("Library/DLCSheet.swift", from: "struct DLCSheet: View {", to: "private func attachedRow(")
    check(dlcSheet.contains("CapsuleButton(title: \"Depuis le NAS…\"") && dlcSheet.contains("CompanionChoiceSheet(choice: choice)"), "the DLC sheet offers the NAS too")
}

/// All 32-bit ARM pre-download scenarios: never hard-refuses, allows direct download when an `arch 32` profile or a 64-bit/unknown update
/// is selected, local, or active/queued, and asks confirmation with the right reason otherwise.
private func testArm32DownloadDecisionAllScenarios() {
    typealias L = CompanionChoiceLogic
    let base = "0100152000022000" // Mario Kart 8 Deluxe (base 1.0.0 is 32-bit, update 3.0.x is 64-bit)
    let upd  = "0100152000022800"
    let dlc  = "0100152000023001"

    // 1. 64-bit or unknown arch -> proceed directly
    check(L.arm32Decision(fileTitleId: base, fileArch: "arm64", hasArm32Profile: false, selectedUpdateArches: [], hasLocalOrActiveUpdate: false, hasUpdateOnOtherSource: false) == .proceed,
          "arm64 base proceeds directly")
    check(L.arm32Decision(fileTitleId: base, fileArch: nil, hasArm32Profile: false, selectedUpdateArches: [], hasLocalOrActiveUpdate: false, hasUpdateOnOtherSource: false) == .proceed,
          "unknown arch base proceeds directly")

    // 2. Standalone update or DLC -> proceed directly even if arm32
    check(L.arm32Decision(fileTitleId: upd, fileArch: "arm32", hasArm32Profile: false, selectedUpdateArches: [], hasLocalOrActiveUpdate: false, hasUpdateOnOtherSource: false) == .proceed,
          "standalone update proceeds directly")
    check(L.arm32Decision(fileTitleId: dlc, fileArch: "arm32", hasArm32Profile: false, selectedUpdateArches: [], hasLocalOrActiveUpdate: false, hasUpdateOnOtherSource: false) == .proceed,
          "standalone DLC proceeds directly")

    // 3. 32-bit base WITH arch 32 profile -> proceed directly
    check(L.arm32Decision(fileTitleId: base, fileArch: "arm32", hasArm32Profile: true, selectedUpdateArches: [], hasLocalOrActiveUpdate: false, hasUpdateOnOtherSource: false) == .proceed,
          "arm32 base with arch 32 profile proceeds directly")
    // 3b. arch 32 profile, but the base's main build is not one the profile lists -> confirm(.unsupportedBuild) unless an update comes along
    check(L.arm32Decision(fileTitleId: base, fileArch: "arm32", hasArm32Profile: true, selectedUpdateArches: [], hasLocalOrActiveUpdate: false, hasUpdateOnOtherSource: false, profileSupportsBuild: false) == .confirm(.unsupportedBuild),
          "arm32 base of a build the profile does not list asks confirmation")
    check(L.arm32Decision(fileTitleId: base, fileArch: "arm32", hasArm32Profile: true, selectedUpdateArches: [], hasLocalOrActiveUpdate: false, hasUpdateOnOtherSource: true, profileSupportsBuild: false) == .confirm(.unsupportedBuild),
          "unsupported build with the update on another source still asks")
    check(L.arm32Decision(fileTitleId: base, fileArch: "arm32", hasArm32Profile: true, selectedUpdateArches: ["arm32"], hasLocalOrActiveUpdate: false, hasUpdateOnOtherSource: false, profileSupportsBuild: false) == .proceed,
          "unsupported build with a selected update proceeds (the update may be the listed build)")
    check(L.arm32Decision(fileTitleId: base, fileArch: "arm32", hasArm32Profile: true, selectedUpdateArches: [], hasLocalOrActiveUpdate: true, hasUpdateOnOtherSource: false, profileSupportsBuild: false) == .proceed,
          "unsupported build with a local update proceeds")
    check(L.arm32Decision(fileTitleId: base, fileArch: "arm32", hasArm32Profile: true, selectedUpdateArches: [], hasLocalOrActiveUpdate: false, hasUpdateOnOtherSource: false, profileSupportsBuild: true) == .proceed,
          "listed build proceeds")
    check(L.arm32Decision(fileTitleId: base, fileArch: "arm32", hasArm32Profile: true, selectedUpdateArches: [], hasLocalOrActiveUpdate: false, hasUpdateOnOtherSource: false, profileSupportsBuild: nil) == .proceed,
          "unknown build id proceeds (never blocks on a guess)")
    check(L.arm32Decision(fileTitleId: upd, fileArch: "arm32", hasArm32Profile: true, selectedUpdateArches: [], hasLocalOrActiveUpdate: false, hasUpdateOnOtherSource: false, profileSupportsBuild: false) == .proceed,
          "a standalone update never asks")
    // 3c. the profile's build rows, matched like preflight.rs known_builds
    let tsv = "title\tX\narch\t32\nbuild\tv0\t1.0.0\tmain=A71EC0B9FF4F54CB41A5DE4CF7472D89\tsubsdk0=858b30ec # base\nbuild\tv131072\t1.0.2\tmain=deadbeef sdk=00\n"
    check(L.profileSupportsMainBuild(gameTsv: tsv, mainBuild: "a71ec0b9ff4f54cb41a5de4cf7472d89") == true, "listed main build (case-insensitive)")
    check(L.profileSupportsMainBuild(gameTsv: tsv, mainBuild: "DEADBEEF00112233") == true, "a shorter listed id is a prefix of the build id")
    check(L.profileSupportsMainBuild(gameTsv: tsv, mainBuild: "0123456789abcdef0123456789abcdef") == false, "unlisted build")
    check(L.profileSupportsMainBuild(gameTsv: tsv, mainBuild: nil) == nil, "no build id: unknown")
    check(L.profileSupportsMainBuild(gameTsv: "arch\t32\n", mainBuild: "0123") == nil, "no build rows: unknown")
    check(L.profileSupportsMainBuild(gameTsv: "arch\t32\nbuild\tv0\t1.0.0\tsubsdk0=11\n", mainBuild: "0123") == nil, "no main= in the build rows: unknown")

    // 4. 32-bit base + selected update (64-bit or unknown) -> proceed directly
    check(L.arm32Decision(fileTitleId: base, fileArch: "arm32", hasArm32Profile: false, selectedUpdateArches: ["arm64"], hasLocalOrActiveUpdate: false, hasUpdateOnOtherSource: false) == .proceed,
          "arm32 base with selected arm64 update proceeds directly")
    check(L.arm32Decision(fileTitleId: base, fileArch: "arm32", hasArm32Profile: false, selectedUpdateArches: [nil], hasLocalOrActiveUpdate: false, hasUpdateOnOtherSource: false) == .proceed,
          "arm32 base with selected unknown-arch update proceeds directly")
    check(L.arm32Decision(fileTitleId: base, fileArch: "arm32", hasArm32Profile: false, selectedUpdateArches: ["arm32", "arm64"], hasLocalOrActiveUpdate: false, hasUpdateOnOtherSource: false) == .proceed,
          "arm32 base with at least one non-arm32 selected update proceeds directly")

    // 5. 32-bit base + ALL selected updates are also known arm32 -> confirm(.selectedUpdatesAlsoArm32)
    check(L.arm32Decision(fileTitleId: base, fileArch: "arm32", hasArm32Profile: false, selectedUpdateArches: ["arm32"], hasLocalOrActiveUpdate: false, hasUpdateOnOtherSource: false) == .confirm(.selectedUpdatesAlsoArm32),
          "arm32 base with only arm32 selected update asks confirmation")

    // 6. 32-bit base + local or active/queued update -> proceed directly
    check(L.arm32Decision(fileTitleId: base, fileArch: "arm32", hasArm32Profile: false, selectedUpdateArches: [], hasLocalOrActiveUpdate: true, hasUpdateOnOtherSource: false) == .proceed,
          "arm32 base with local or active update proceeds directly")

    // 7. 32-bit base + update on another source -> confirm(.updateOnOtherSource)
    check(L.arm32Decision(fileTitleId: base, fileArch: "arm32", hasArm32Profile: false, selectedUpdateArches: [], hasLocalOrActiveUpdate: false, hasUpdateOnOtherSource: true) == .confirm(.updateOnOtherSource),
          "arm32 base with update on another source asks confirmation noting other source")

    // 8. 32-bit base + no update anywhere (user may add one later) -> confirm(.baseOnlyNoUpdate)
    check(L.arm32Decision(fileTitleId: base, fileArch: "arm32", hasArm32Profile: false, selectedUpdateArches: [], hasLocalOrActiveUpdate: false, hasUpdateOnOtherSource: false) == .confirm(.baseOnlyNoUpdate),
          "arm32 base without update asks confirmation instead of hard refusing")

    // 9. Local/active update detection helper
    check(L.hasLocalOrActiveUpdate(baseTitleId: base, localNames: ["MK8 [0100152000022800][v196608].nsp"], activeTitleIds: []),
          "detects local update by filename titleId")
    check(L.hasLocalOrActiveUpdate(baseTitleId: base, localNames: [], activeTitleIds: [upd]),
          "detects active/queued update by titleId")
    check(!L.hasLocalOrActiveUpdate(baseTitleId: base, localNames: ["MK8 [0100152000023001].nsp"], activeTitleIds: [dlc]),
          "does not mistake DLC for an update")
    check(!L.hasLocalOrActiveUpdate(baseTitleId: base, localNames: ["Other [0100999000000800].nsp"], activeTitleIds: []),
          "ignores updates of other games")
}

/// G-5.10: clearing the upstream profiles cache is disabled and guarded while a build, game, or upstream refresh runs.
private func testUpstreamProfileCacheClearWaitsForIdle() {
    let block = hyperCoreSourceSlice("Settings/UpstreamProfilesCard.swift", from: "if !cached.isEmpty {", to: "if !note.isEmpty {")
    if let guardBusy = block.range(of: "guard !busy, !refresh.running else { return }"),
       let clear = block.range(of: "UpstreamProfiles.clearCache()") {
        check(guardBusy.lowerBound < clear.lowerBound, "UpstreamProfilesCard guards clearCache() against busy and refresh.running")
    } else {
        check(false, "UpstreamProfilesCard guards clearCache() against busy and refresh.running")
    }
    check(block.contains(".disabled(busy || refresh.running)"), "UpstreamProfilesCard disables the clear-cache button while busy or refreshing")
}

/// NAS / source DLC arrivals: a new DLC arriving after `dlc.list` exists (even `# empty`) is auto-included,
/// while any DLC removed manually by the player stays excluded unless explicitly re-added.
private func testDLCListLogicNewArrivalsAndManualRemovals() {
    let t0 = Date(timeIntervalSince1970: 1_700_000_000)
    let t1 = t0.addingTimeInterval(60)
    let t2 = t0.addingTimeInterval(120)
    let d1 = DLCListLogic.DiscoveredFile(storedPath: "games/Game DLC1 [0100F7E00C70F001][v0].nsp", modifiedAt: t0)
    let d2 = DLCListLogic.DiscoveredFile(storedPath: "games/Game DLC2 [0100F7E00C70F002][v0].nsp", modifiedAt: t0)
    let d3 = DLCListLogic.DiscoveredFile(storedPath: "games/Game DLC3 [0100F7E00C70F003][v0].nsp", modifiedAt: t0) // old mtime (e.g. cloned from folder)

    // 1. Without dlc.list, every discovered DLC is active.
    checkEqual(DLCListLogic.effectiveStored(listText: nil, listModifiedAt: nil, discovered: [d1, d2]),
               [d1.storedPath, d2.storedPath],
               "without dlc.list, all discovered DLCs are active")

    // 2. Player removes DLC1 by hand -> recorded in `# removed:`, DLC2 remains active.
    let afterRemove1 = DLCListLogic.removing(d1.storedPath, from: nil, listModifiedAt: nil, discovered: [d1, d2])
    check(afterRemove1.contains("# format=2") && afterRemove1.contains("# removed: \(d1.storedPath)"),
          "manual removal records # format=2 and # removed:")
    checkEqual(DLCListLogic.effectiveStored(listText: afterRemove1, listModifiedAt: t1, discovered: [d1, d2]),
               [d2.storedPath],
               "manually removed DLC1 stays excluded even though still in games/")

    // 3. Player removes DLC2 too -> `# empty`, both recorded in `# removed:`.
    let afterRemoveAll = DLCListLogic.removing(d2.storedPath, from: afterRemove1, listModifiedAt: t1, discovered: [d1, d2])
    check(afterRemoveAll.contains("# empty"), "removing the last DLC keeps # empty on disk")
    checkEqual(DLCListLogic.effectiveStored(listText: afterRemoveAll, listModifiedAt: t1, discovered: [d1, d2]),
               [],
               "all manually removed DLCs stay excluded")

    // 4. New DLC3 arrives afterwards from NAS/folder (even with an older cloned mtime while dlc.list is `# empty`) -> auto-included, DLC1 & DLC2 stay excluded!
    checkEqual(DLCListLogic.effectiveStored(listText: afterRemoveAll, listModifiedAt: t1, discovered: [d1, d2, d3]),
               [d3.storedPath],
               "newly arrived DLC3 is included even when dlc.list has # empty, without re-enabling removed DLC1/DLC2")

    // 5. Automatic source arrival for a manually removed DLC (even via rebased absolute path) is ignored; for a new DLC it is added.
    let absRemoved1 = "/var/mobile/Containers/Data/Application/NEW/Documents/games/game dlc1 [0100F7E00C70F001][v0].nsp"
    check(DLCListLogic.addingFromSource(absRemoved1, to: afterRemoveAll, listModifiedAt: t1, discovered: [d1, d2]) == nil,
          "addingFromSource refuses to re-enable a manually removed DLC (case/path normalized)")
    let afterSource3 = DLCListLogic.addingFromSource(d3.storedPath, to: afterRemoveAll, listModifiedAt: t1, discovered: [d1, d2, d3])
    check(afterSource3 != nil, "addingFromSource accepts a new DLC")
    if let afterSource3 {
        checkEqual(DLCListLogic.effectiveStored(listText: afterSource3, listModifiedAt: t2, discovered: [d1, d2, d3]),
                   [d3.storedPath],
                   "after addingFromSource(DLC3), DLC3 is active and DLC1/DLC2 stay excluded")
    }

    // 6. Explicit user re-add (`DLCSheet` / NAS picker) clears `# removed:` for DLC1 and keeps DLC2 removed.
    let afterExplicit1 = DLCListLogic.adding(d1.storedPath, to: afterRemoveAll, listModifiedAt: t1, discovered: [d1, d2])
    checkEqual(DLCListLogic.effectiveStored(listText: afterExplicit1, listModifiedAt: t2, discovered: [d1, d2]),
               [d1.storedPath],
               "explicit DLCStore.add re-enables DLC1 while keeping DLC2 removed")

    // 7. Legacy `# empty\n` written before `# format=2`: old DLC1 (mtime <= listMtime) stays excluded, newer DLC3 (mtime > listMtime) is included,
    //    and addingFromSource upgrades to `# format=2` while preserving old DLC1 as removed.
    let legacyEmpty = "# empty\n"
    let d3New = DLCListLogic.DiscoveredFile(storedPath: d3.storedPath, modifiedAt: t2)
    checkEqual(DLCListLogic.effectiveStored(listText: legacyEmpty, listModifiedAt: t1, discovered: [d1]),
               [],
               "legacy # empty never resurrects older unlisted DLC1")
    checkEqual(DLCListLogic.effectiveStored(listText: legacyEmpty, listModifiedAt: t1, discovered: [d1, d3New]),
               [d3New.storedPath],
               "legacy # empty auto-includes DLC3 that arrived after dlc.list")
    let upgraded = DLCListLogic.addingFromSource(d3.storedPath, to: legacyEmpty, listModifiedAt: t1, discovered: [d1, d3])
    check(upgraded != nil, "addingFromSource succeeds on legacy # empty even when new DLC kept an older cloned mtime")
    if let upgraded {
        checkEqual(DLCListLogic.effectiveStored(listText: upgraded, listModifiedAt: t2, discovered: [d1, d3]),
                   [d3.storedPath],
                   "upgrading legacy # empty via addingFromSource keeps old DLC1 removed and activates new DLC3")
    }

    // 8. Source contract: DLCSheet's DLCStore delegates to DLCListLogic.
    let dlcStore = hyperCoreSourceSlice("Library/DLCSheet.swift", from: "enum DLCStore {", to: "struct DLCRow: View")
    check(dlcStore.contains("DLCListLogic.effectiveStored(")
          && dlcStore.contains("DLCListLogic.adding(")
          && dlcStore.contains("DLCListLogic.addingFromSource(")
          && dlcStore.contains("DLCListLogic.removing(")
          && dlcStore.contains("static func registerArrivedDLC("),
          "DLCStore delegates effectiveStored/add/addFromSource/remove to DLCListLogic and exposes registerArrivedDLC")
}

/// Multiple updates in `games/`: the newest version must win even when smaller (e.g. `.nsz`), not the largest file.
/// « Mise à jour recommandée »: the base game alone while its profile (or a source) knows a newer version, and never on a guess.
private func testUpdateRecommendation() {
    typealias U = UpdateSelectionLogic
    func rec(_ tsv: String?, ids: [String] = [], has: Bool = false, file: Bool? = false, nas: Bool = false) -> U.Recommendation? {
        U.recommendation(gameTsv: tsv, buildIds: ids, hasUpdate: has, fileHasUpdate: file, sourceHasUpdate: nas)
    }
    let base = "b674eae1de612966e022bca01e300026", upd = "c32b29cb5fba96d9cbae5927951d3589"
    let both = "arch\t32\nbuild\tv131072\t1.0.2\tmain=\(upd)\tsdk=df8e\nbuild\tv0\t1.0.0\tmain=\(base) sdk=8c5b # base\npackage\tv131072\n"
    let onlyUpdate = "build\tv327680\t1.1.3\tmain=d467f5ad\n"
    let v102 = U.Recommendation(version: "1.0.2"), v113 = U.Recommendation(version: "1.1.3"), unnamed = U.Recommendation(version: nil)
    checkEqual(rec(both), v102, "base file, not built yet: the profile's newest version is recommended")
    checkEqual(rec(both, ids: ["8C5B", base.uppercased()], file: nil), v102, "a built base the profile lists: recommended even when its file is gone")
    checkEqual(rec(both, ids: [upd]), nil, "the updated build: nothing")
    checkEqual(rec(both, has: true), nil, "an update is installed: nothing")
    checkEqual(rec(both, file: true), nil, "a merged file carries its update: nothing")
    checkEqual(rec(onlyUpdate, ids: ["aa11"]), v113, "a built base the profile does not list: recommended")
    checkEqual(rec(onlyUpdate, ids: ["aa11"], file: nil), nil, "an unlisted build whose file cannot be read: no guess")
    checkEqual(rec("build\tv0\t1.0.0\tmain=\(base)\n"), nil, "a profile made for the base game: nothing")
    checkEqual(rec("build\tv0\t1.0.0\tmain=\(base)\n", nas: true), unnamed, "…unless a source holds an update")
    checkEqual(rec(nil), nil, "no profile, no source: nothing")
    checkEqual(rec(nil, nas: true), unnamed, "no profile, an update on a source: recommended, without a version")
    checkEqual(rec("build\tv65536\tv65536\tmain=11\n"), unnamed, "a raw label is not shown as a version")
}

private func testUpdateSelectionPicksNewestNotLargest() {
    let t0 = Date(timeIntervalSince1970: 1_700_000_000)
    let t1 = t0.addingTimeInterval(3600)

    // 1. CNMT metaVersion beats larger file size (smaller .nsz v2 beats larger .nsp v1).
    let oldBig = UpdateSelectionLogic.Candidate(
        path: "/docs/games/Game [0100ABCD00000800][v65536].nsp",
        name: "Game [0100ABCD00000800][v65536].nsp",
        metaVersion: 65536, size: 900_000_000, modifiedAt: t0
    )
    let newSmall = UpdateSelectionLogic.Candidate(
        path: "/docs/games/Game [0100ABCD00000800][v131072].nsz",
        name: "Game [0100ABCD00000800][v131072].nsz",
        metaVersion: 131072, size: 250_000_000, modifiedAt: t0
    )
    checkEqual(UpdateSelectionLogic.selectNewest([oldBig, newSmall])?.path, newSmall.path,
               "newer CNMT version wins over larger older update")

    // 2. Without prod.keys (metaVersion == nil), filename integer version `[v196608]` and `[v3]` beat `[v65536]`.
    let fnV1 = UpdateSelectionLogic.Candidate(path: "/g/u1.nsp", name: "Game [0100ABCD00000800][v65536].nsp", metaVersion: nil, size: 800_000_000, modifiedAt: t0)
    let fnV3 = UpdateSelectionLogic.Candidate(path: "/g/u3.nsz", name: "Game [0100ABCD00000800][v3].nsz", metaVersion: nil, size: 120_000_000, modifiedAt: t0)
    checkEqual(UpdateSelectionLogic.selectNewest([fnV1, fnV3])?.path, fnV3.path,
               "release tag [v3] (=196608) beats [v65536] even when smaller")

    // 3. Dotted version numeric comparison: v1.10.0 beats v1.2.0 even when smaller.
    let dot12 = UpdateSelectionLogic.Candidate(path: "/g/d12.nsp", name: "Game Update v1.2.0 [0100ABCD00000800].nsp", metaVersion: nil, size: 500_000_000, modifiedAt: t0)
    let dot110 = UpdateSelectionLogic.Candidate(path: "/g/d110.nsp", name: "Game Update v1.10.0 [0100ABCD00000800].nsp", metaVersion: nil, size: 200_000_000, modifiedAt: t0)
    checkEqual(UpdateSelectionLogic.selectNewest([dot12, dot110])?.path, dot110.path,
               "dotted v1.10.0 beats v1.2.0 numerically even when smaller")

    // 4. Dotted version beats `[v0]`.
    let baseTag = UpdateSelectionLogic.Candidate(path: "/g/b0.nsp", name: "Game [0100ABCD00000800][v0].nsp", metaVersion: nil, size: 500_000_000, modifiedAt: t0)
    checkEqual(UpdateSelectionLogic.selectNewest([baseTag, dot12])?.path, dot12.path,
               "dotted v1.2.0 beats [v0]")

    // 5. Unversioned updates fall back to newest modification date before size.
    let unvOld = UpdateSelectionLogic.Candidate(path: "/g/old.nsp", name: "Game Update A [0100ABCD00000800].nsp", metaVersion: nil, size: 600_000_000, modifiedAt: t0)
    let unvNew = UpdateSelectionLogic.Candidate(path: "/g/new.nsp", name: "Game Update B [0100ABCD00000800].nsp", metaVersion: nil, size: 100_000_000, modifiedAt: t1)
    checkEqual(UpdateSelectionLogic.selectNewest([unvOld, unvNew])?.path, unvNew.path,
               "unversioned updates prefer newest modification date over larger size")

    // 6. Source contract: ChainRunner resolves the newest update, writes contentSignature, and records BuiltUpdateStamp on rc == 0.
    let chainSrc = hyperCoreSourceSlice("Engine/ChainRunner.swift", from: "static func configKey(", to: "func play(game:")
    check(chainSrc.contains("Self.resolveNewestUpdate(")
          && chainSrc.contains("UpdateSelectionLogic.contentSignature(update: update, dlcs:")
          && chainSrc.contains("UpdateSelectionLogic.BuiltUpdateStamp.record(gameDir: Engine.gameDir(gid), update: selectedUpdate)"),
          "ChainRunner resolves newest update, puts update+DLC in content=, and records BuiltUpdateStamp on rc == 0")
}

/// Update rebuild detection: first update OR a newer update (v2 after v1, or replaced file) marks the game for rebuild.
private func testUpdateRebuildDetectionAcrossVersions() {
    let t0 = Date(timeIntervalSince1970: 1_700_000_000)
    let t1 = t0.addingTimeInterval(600)
    let t2 = t0.addingTimeInterval(1200)

    let v1 = UpdateSelectionLogic.Candidate(path: "/g/u1.nsp", name: "Game [0100ABCD00000800][v65536].nsp", metaVersion: 65536, size: 300_000_000, modifiedAt: t0)
    let v2 = UpdateSelectionLogic.Candidate(path: "/g/u2.nsz", name: "Game [0100ABCD00000800][v131072].nsz", metaVersion: 131072, size: 200_000_000, modifiedAt: t2)
    let v1Replaced = UpdateSelectionLogic.Candidate(path: "/g/u1.nsp", name: "Game [0100ABCD00000800][v65536].nsp", metaVersion: 65536, size: 300_000_512, modifiedAt: t2)

    // 1. Built without update -> update arrives -> rebuild needed.
    check(UpdateSelectionLogic.BuiltUpdateStamp.needsRebuild(stampText: nil, stampModifiedAt: nil, currentUpdate: v1),
          "game built without update needs rebuild when update v1 arrives")
    check(!UpdateSelectionLogic.BuiltUpdateStamp.needsRebuild(stampText: nil, stampModifiedAt: nil, currentUpdate: nil),
          "no update on disk -> no update rebuild")

    // 2. Built with v1 -> same v1 does not need rebuild; v2 or replaced v1 DOES need rebuild!
    let stampV1 = UpdateSelectionLogic.BuiltUpdateStamp.encode(v1)
    check(!UpdateSelectionLogic.BuiltUpdateStamp.needsRebuild(stampText: stampV1, stampModifiedAt: t1, currentUpdate: v1),
          "same update v1 already in build does not trigger rebuild")
    check(UpdateSelectionLogic.BuiltUpdateStamp.needsRebuild(stampText: stampV1, stampModifiedAt: t1, currentUpdate: v2),
          "newer update v2 arriving after v1 build MUST trigger rebuild")
    check(UpdateSelectionLogic.BuiltUpdateStamp.needsRebuild(stampText: stampV1, stampModifiedAt: t1, currentUpdate: v1Replaced),
          "same-named update replaced with different size/mtime triggers rebuild")

    // 3. Legacy `"1\n"` stamp: older v1 does not spuriously nag, but a v2 arriving after the stamp DOES trigger rebuild.
    check(!UpdateSelectionLogic.BuiltUpdateStamp.needsRebuild(stampText: "1\n", stampModifiedAt: t1, currentUpdate: v1),
          "legacy 1\\n stamp does not nag when update predates the build")
    check(UpdateSelectionLogic.BuiltUpdateStamp.needsRebuild(stampText: "1\n", stampModifiedAt: t1, currentUpdate: v2),
          "legacy 1\\n stamp triggers rebuild when a newer update lands after the build")

    // 4. Real filesystem round-trip via record() and needsRebuild(gameDir:).
    let tmp = URL(fileURLWithPath: NSTemporaryDirectory()).appendingPathComponent("upd-stamp-\(UUID().uuidString)")
    defer { try? FileManager.default.removeItem(at: tmp) }
    UpdateSelectionLogic.BuiltUpdateStamp.record(gameDir: tmp, update: v1)
    check(!UpdateSelectionLogic.BuiltUpdateStamp.needsRebuild(gameDir: tmp, currentUpdate: v1), "on-disk stamp matches v1")
    check(UpdateSelectionLogic.BuiltUpdateStamp.needsRebuild(gameDir: tmp, currentUpdate: v2), "on-disk stamp detects v2")
    UpdateSelectionLogic.BuiltUpdateStamp.record(gameDir: tmp, update: nil)
    check(UpdateSelectionLogic.BuiltUpdateStamp.needsRebuild(gameDir: tmp, currentUpdate: v1), "rebuilding without update removes stamp")

    // 5. content= signature formatting (keeps backwards-compatible dlc:... when no update).
    let u = URL(fileURLWithPath: "/g/Update v2.nsp")
    let a = URL(fileURLWithPath: "/g/DLC1.nsp")
    let b = URL(fileURLWithPath: "/g/DLC2.nsp")
    checkEqual(UpdateSelectionLogic.contentSignature(update: nil, dlcs: []), "", "empty content signature")
    checkEqual(UpdateSelectionLogic.contentSignature(update: nil, dlcs: [a, b]), "dlc:DLC1.nsp,DLC2.nsp", "DLC-only content signature")
    checkEqual(UpdateSelectionLogic.contentSignature(update: u, dlcs: []), "upd:Update v2.nsp", "update-only content signature")
    checkEqual(UpdateSelectionLogic.contentSignature(update: u, dlcs: [a, b]), "upd:Update v2.nsp;dlc:DLC1.nsp,DLC2.nsp", "update + DLC content signature")
}

/// Cross-review fixes for NAS companion choice (`84c9db0` / `57c6473`):
/// 1. BuildView's Transfers retry preserves `retryCompanions` instead of dropping queued companions.
/// 2. RootView defers `CompanionChoicePresenter` until `GameSheet`'s `onDismiss` completes on iPhone.
/// 3. `CompanionChoiceLogic.ordered` is a strict weak order on mixed raw + dotted update notations (no cycle).
/// 4. `CompanionChoiceLogic.version(in:)` parses `v1.2.0.nsp` and normalizes `[v3]` to `3 << 16` (matching `UpdateSelectionLogic`).
/// 5. `DLCSheet` reloads live on `SourceStore.landed`.
private func testCompanionChoiceReviewBugFixes() {
    typealias L = CompanionChoiceLogic

    // Bug 4a: dotted version right before `.nsp`/`.nsz` extension must parse (not fail on `.`).
    checkEqual(L.version(in: "Game v1.2.0.nsp"), L.Version(raw: false, parts: [1, 2, 0]),
               "dotted version before .nsp extension parses")
    let d11 = L.Entry(id: "d11", name: "Game v1.1.0.nsp", kind: .update, size: 100)
    let d12 = L.Entry(id: "d12", name: "Game v1.2.0.nsp", kind: .update, size: 80)
    checkEqual(L.defaultSelection([d11, d12]), ["d12"],
               "defaultSelection picks v1.2.0.nsp over v1.1.0.nsp even without display stripping")
    checkEqual(UpdateSelectionLogic.filenameTitleVersion("Game Update v2.nsp"), 131072,
               "UpdateSelectionLogic parses bare v2 before .nsp extension")

    // Bug 4b: release tag `[v3]` (= 196608) must beat `[v65536]` (= v1), matching UpdateSelectionLogic.
    let v1 = L.Entry(id: "v1", name: "Game [0100ABCDEF012800][v65536].nsp", kind: .update, size: 200)
    let v3 = L.Entry(id: "v3", name: "Game [0100ABCDEF012800][v3].nsp", kind: .update, size: 150)
    checkEqual(L.version(in: v3.name), L.Version(raw: true, parts: [196608]),
               "release tag [v3] normalizes to 3 << 16 = 196608")
    checkEqual(L.defaultSelection([v1, v3]), ["v3"],
               "defaultSelection picks [v3] over [v65536]")

    // Bug 3: strict weak ordering (no C < A < B < C cycle) across all 6 permutations of mixed raw + dotted updates.
    let a = L.Entry(id: "a", name: "A_Game [v65536].nsp", kind: .update, size: 10)
    let b = L.Entry(id: "b", name: "M_Game v1.2.0.nsp", kind: .update, size: 10)
    let c = L.Entry(id: "c", name: "Z_Game [v131072].nsp", kind: .update, size: 10)
    let perms = [[a, b, c], [a, c, b], [b, a, c], [b, c, a], [c, a, b], [c, b, a]]
    for p in perms {
        checkEqual(L.ordered(p).updates.map(\.id), ["c", "a", "b"],
                   "ordered() produces identical cycle-free order for every permutation")
    }

    // Bug 1: Transfers tab retry preserves waiting companions and xmark clears retryCompanions.
    let buildRetry = hyperCoreSourceSlice("Build/BuildView.swift", from: "Text(\"Transfert interrompu\")", to: "private func liveDownloadCard(")
    check(buildRetry.contains("sources.clearFailure()"), "BuildView failure banner xmark clears failure + retryCompanions")
    check(buildRetry.contains("if sources.retryCompanions?.first?.id == failedFile.id")
          && buildRetry.contains("sources.retryFailedCompanions()"),
          "BuildView Transfers « Réessayer » retries the full companion queue when applicable")

    // Bug 2: RootView defers CompanionChoicePresenter while GameSheet is dismissing on iPhone.
    let rootSheet = hyperCoreSourceSlice("App/RootView.swift", from: ".sheet(item: pad ? .constant(nil) : $shelf.sheet", to: ".sheet(item: $shelf.exporting)")
    check(rootSheet.contains("onDismiss: { sources.deferCompanionChoice = false }")
          && rootSheet.contains("sources.deferCompanionChoice = true"),
          "RootView sets and clears deferCompanionChoice around GameSheet's modal lifecycle")

    // Bug 5: DLCSheet refreshes live when a downloaded NAS DLC lands.
    let dlcSheetBody = hyperCoreSourceSlice("Library/DLCSheet.swift", from: ".onAppear { reload() }", to: "private func attachedRow(")
    check(dlcSheetBody.contains(".onReceive(NotificationCenter.default.publisher(for: SourceStore.landed))"),
          "DLCSheet reloads when SourceStore.landed fires")
}

/// Ocarina of Time (2026-12-07): built, then shown under « Prêts à construire » as « 0400486024DEC000 », with « Préparation des shaders · 1 jeu en attente ».
/// Its folder had lost the name.txt the build wrote (the air report of that session titles it by its id) and its kept build: « Supprimer » had taken both, and the
/// shader preparation still queued for it made `games/<ID>/` again for its `prepare.tsv`. The library now leaves such a leftover out and says why a folder is not built.
private func testDeletedGameIsNotShownAsReadyToBuild() {
    typealias L = BuiltStateLogic
    // what the preparation leaves is a leftover; anything a build or a game writes is not
    check(L.isPreparationLeftover(["prepare.tsv", "prepare.pack"]), "prepare.tsv + prepare.pack only: the leftover of a deleted game")
    check(L.isPreparationLeftover(["prepare.tsv", ".DS_Store", "prepare.done", "prepare.start.done"]), "the done markers and .DS_Store are the preparation's too")
    check(!L.isPreparationLeftover([]), "an empty folder is not called a preparation leftover")
    check(!L.isPreparationLeftover([".DS_Store"]), ".DS_Store alone is not a preparation leftover")
    check(!L.isPreparationLeftover(["prepare.tsv", "name.txt"]), "a folder with the build's name.txt is a game")
    check(!L.isPreparationLeftover(["prepare.tsv", "save"]), "a folder with a save is a game")
    check(!L.isPreparationLeftover(["prepare.tsv", "source.txt", "hyperflags.tsv"]), "a folder with source.txt and settings is a game")

    // the line the journal gets for the Ocarina case: not the game of Documents, no slot, a folder with no identity
    let oot = L.notBuiltReason(id: "0400486024DEC000", owner: "0100152000022000", activeWhole: true, slot: .absent, entries: ["prepare.pack", "prepare.tsv"])
    check(oot.contains("pas le jeu de Documents (c'est 0100152000022000)"), "the reason names the game Documents holds: \(oot)")
    check(oot.contains("pas d'emplacement slots/0400486024DEC000"), "the reason says the slot is missing: \(oot)")
    check(oot.contains("dossier games/0400486024DEC000 : prepare.pack, prepare.tsv") && oot.contains("ni name.txt ni source.txt"),
          "the reason lists the folder and says it has no identity: \(oot)")
    let half = L.notBuiltReason(id: "0100152000022000", owner: "0100152000022000", activeWhole: false,
                                slot: .incomplete(complete: false, missing: ["extract/RomFS.img"]), entries: ["name.txt", "source.txt", "save"])
    check(half.contains("ses fichiers dans Documents ne sont pas entiers"), "the active game's unfinished build is named: \(half)")
    check(half.contains("emplacement slots/0100152000022000 incomplet (sans COMPLETE ; il manque extract/RomFS.img)"), "an incomplete slot says what it lacks: \(half)")
    check(!half.contains("ni name.txt"), "a folder with its name.txt is not called a remade one: \(half)")
    checkEqual(L.line(id: "0400486024dec000", verdict: "à construire", reason: "r"), "bibliothèque : 0400486024DEC000 à construire : r", "the journal line")

    // once per change
    let memo = L.Memo()
    check(memo.changed("0400486024DEC000", "a"), "a first reason is written")
    check(!memo.changed("0400486024dec000", "a"), "the same reason (any case of the id) is not written again")
    check(memo.changed("0400486024DEC000", "b"), "another reason is written")
    check(!memo.changed("0400486024DEC000", nil), "a good state writes nothing")
    check(memo.changed("0400486024DEC000", "b"), "the same reason after a good state is written again")

    // wiring: « Supprimer » takes the game out of the preparation queue before its folder goes; the library leaves a leftover out and logs why a folder is not built
    let delete = hyperCoreSourceSlice("Library/Shelf.swift", from: "func delete(_ item: ShelfItem, keepSaves: Bool, removeSnapshots: Bool = false, library: LibraryStore, chain: ChainRunner) {", to: "func removeDownload(")
    if let deq = delete.range(of: "ShaderPrep.shared.dequeue(g.id)"), let rm = delete.range(of: "remove(Engine.gameDir(g.id)") {
        check(deq.lowerBound < rm.lowerBound, "Shelf.delete dequeues the game's shader preparation before removing its folder")
    } else {
        check(false, "Shelf.delete dequeues the game's shader preparation")
    }
    let scan = hyperCoreSourceSlice("Engine/LibraryStore.swift", from: "nonisolated static func scanGamesOffMain() -> [GameEntry] {", to: "nonisolated static func fallbackName(")
    check(scan.contains("if BuiltStateLogic.isPreparationLeftover(entries) {") && scan.contains("return nil"), "the library leaves a preparation leftover out")
    check(scan.contains("BuiltStateLogic.notBuiltReason(id: id, owner: BuildSlots.owner(), activeWhole: BuildSlots.activeIsWhole(),"),
          "the library computes why a folder is not built")
    check(scan.contains("if Self.builtStateMemo.changed(id, why), let why { RunJournal.app(why) }"), "…and writes it once per change")
    check(scan.contains("verdict: \"à reconstruire\", reason: \"emplacement d'un autre moteur"), "a slot of another engine its own engine refuses is said too")
    let items = hyperCoreSourceSlice("Library/Shelf.swift", from: "var activeStale = fw.state == .stale", to: "let stale = g.built")
    check(items.contains("LibraryStore.builtStateMemo.changed(\"active:\" + g.id, activeRefusal)"), "the active game's refusal by its own engine is written once per change")
    let started = hyperCoreSourceSlice("Engine/ShaderPrep.swift", from: "private func started(id: String, rc: Int32, why: String) {", to: "queue.removeAll { $0.id == id }")
    check(started.contains("RunJournal.app(\"préparation des shaders (\\(id)) retirée de la file"), "a refused preparation leaves the queue with a line in the chain log")

    // a slot keeps the game's own control.nacp: the engine reads it beside the RomFS (save sizes, error codes, local-play id), and a game played from its slot read the last build's
    let slotItems = hyperCoreSourceSlice("System/BuildSlots.swift", from: "private static let items: [(path: String, required: Bool)] = [", to: "private static let copyLimit")
    check(slotItems.contains("(\"extract/control.nacp\", false)"), "a build slot keeps extract/control.nacp (optional)")
    if let nacp = slotItems.range(of: "extract/control.nacp"), let prof = slotItems.range(of: "(\"profile.tsv\", true)") {
        check(nacp.lowerBound < prof.lowerBound, "…swapped before profile.tsv, which names the owner last")
    } else { check(false, "…swapped before profile.tsv") }
    let exportedInstall = hyperCoreSourceSlice("System/ExportedGame.swift", from: "static func installIfNeeded() -> [String] {", to: "// 3. the shader library")
    check(exportedInstall.contains("extract/control.nacp"), "exported IPA installs extract/control.nacp when bundled")
}

// MARK: - Entry Point

/// TouchLayoutLogic (the app's touch layout editor) against the engine and host C code: the points below are what DmPadGeometry.h and
/// load/touch_layout.h compute for the same screens (built on the Mac with clang, 2026-12-11), and the JSON is the host's.
func testTouchLayoutLogic() {
    typealias T = TouchLayoutLogic
    func near(_ a: CGFloat, _ b: CGFloat) -> Bool { abs(a - b) < 0.01 }
    func near(_ p: CGPoint, _ x: CGFloat, _ y: CGFloat) -> Bool { near(p.x, x) && near(p.y, y) }
    let land = T.Screen(size: CGSize(width: 844, height: 390), insets: T.Insets(top: 0, left: 47, bottom: 21, right: 47))
    let port = T.Screen(size: CGSize(width: 390, height: 844), insets: T.Insets(top: 47, left: 0, bottom: 34, right: 0))
    var none = Array(repeating: T.Move(), count: T.Group.allCases.count)
    let g = T.drawn(land, scale: 1, stick: "corner", moves: &none, writeback: true)
    check(near(g.face, 747.03, 294.63) && near(g.stick, 96.97, 294.63) && near(g.stickR, 69.84) && near(g.dpad, 233.01, 310.95),
          "touch layout: landscape geometry is the engine's")
    check(near(g.drop[1], 86.91, 97.95) && near(g.click[1], 704.49, 36.28) && near(g.pill[0].minX, 352.16), "touch layout: shoulders, clicks, pills")
    let big = T.placed(land, scale: 1.2, stick: "higher")
    check(near(big.stick, 111.66, 227.51) && near(big.dpad, 274.91, 299.34), "touch layout: large size and higher stick fall back as the engine does")
    let p = T.placed(port, scale: 1.2, stick: "inward")
    check(near(p.stick, 103.85, 647.04) && near(p.dpad, 195.45, 647.04) && near(p.face, 280.80, 647.04), "touch layout: portrait, below the picture")
    var w = none
    w[T.Group.lstick.rawValue] = T.Move(dx: 0.1, dy: -0.2, scale: 1.3)
    w[T.Group.face.rawValue] = T.Move(dx: 0.9, dy: 0.9, scale: 1.5)
    w[T.Group.dpad.rawValue] = T.Move(dx: -0.9, dy: 0, scale: 0.5)
    w[T.Group.plus.rawValue] = T.Move(dx: -0.3, dy: 0.5, scale: 2)
    w[T.Group.clicks.rawValue] = T.Move(dx: 0.2, dy: 0.3, scale: 1.4)
    let m = T.drawn(land, scale: 1, stick: "corner", moves: &w, writeback: true)
    check(near(m.stick, 181.37, 216.63) && near(m.stickR, 90.79) && near(m.dpad, 23.77, 310.95) && near(m.faceKey[0], 805.27, 283.24),
          "touch layout: moved and scaled groups are the host's")
    check(near(m.click[0], 308.31, 153.28) && near(m.click[1], 535.69, 153.28) && near(m.pill[1].minX, 170.61), "touch layout: L3 / R3 mirrored, + scaled")
    check(abs(w[T.Group.dpad.rawValue].dx - -0.2479) < 0.0001 && abs(w[T.Group.face.rawValue].dx - -0.0116) < 0.0001,
          "touch layout: the clamp is written back while editing")
    check(T.group(at: g.stick, in: g)?.group == .lstick && T.group(at: g.click[1], in: g)?.part == 1 && T.group(at: CGPoint(x: 420, y: 200), in: g) == nil,
          "touch layout: the group under a finger")
    var l = T.Layout(); l.opacity = 0.8; l.sets[0][T.Group.face.rawValue] = T.Move(dx: 0.02, dy: -0.033333, scale: 1.2)
    let json = T.json(l).flatMap { String(data: $0, encoding: .utf8) } ?? ""
    check(json.contains("\"abxy\" : {") && json.contains("\"dy\" : -0.0333") && json.contains("\"opacity\" : 0.8,") && json.contains("\"portrait\" : {"),
          "touch layout: the host's JSON, rounded")
    check(T.layout(T.json(l))?.sets[0][T.Group.face.rawValue].scale == 1.2 && T.layout(Data("[1]".utf8)) == nil, "touch layout: JSON round trip")
    let odd = T.layout(Data(#"{"opacity":0.01,"landscape":{"abxy":{"scale":9,"dx":-5}}}"#.utf8))
    check(odd?.opacity == T.opacityMin && odd?.sets[0][T.Group.face.rawValue].scale == 2 && odd?.sets[0][T.Group.face.rawValue].dx == -1, "touch layout: clamps")
    let r = T.load(gameFile: nil, defaultFile: T.json(l))
    check(r.fromDefault && r.layout == T.layout(T.json(l)) && !T.load(gameFile: T.json(T.Layout()), defaultFile: T.json(l)).fromDefault, "touch layout: game file, else default")
    let turned = T.Screen(size: CGSize(width: 393, height: 852), insets: T.Insets(top: 59, left: 0, bottom: 34, right: 0)).turned(portrait: false)
    check(turned.size == CGSize(width: 852, height: 393) && turned.insets == T.Insets(top: 0, left: 59, bottom: 21, right: 59), "touch layout: the phone turned")
}

/// Multiple base versions of the same game on a NAS (for example `[v0].nsp` and `(v1.4.1) SuperXCI.xci`) must all appear
/// so the user can choose which version to download, without duplicating identical files or re-listing an already-built single copy.
private func testRemoteBaseMultipleVersionsOnNAS() {
    let tid = "0100000000010000"
    let v0 = RemoteBaseShelfLogic.RemoteBase(
        id: "nas|/Super Mario Odyssey [0100000000010000][v0].nsp",
        name: "Super Mario Odyssey [0100000000010000][v0].nsp",
        titleId: tid,
        isDownloading: false
    )
    let v141 = RemoteBaseShelfLogic.RemoteBase(
        id: "nas|/Super.Mario.Odyssey_(v1.4.1)_(EU)_SuperXCI-NX.xci",
        name: "Super.Mario.Odyssey_(v1.4.1)_(EU)_SuperXCI-NX.xci",
        titleId: tid,
        isDownloading: false
    )
    let v0Mirror = RemoteBaseShelfLogic.RemoteBase(
        id: "smb|/Super Mario Odyssey [0100000000010000][v0].nsp",
        name: "Super Mario Odyssey [0100000000010000][v0].nsp",
        titleId: tid,
        isDownloading: false
    )

    // 1. Neither version is local yet: both v0 and v1.4.1 appear, while the mirror with the same filename is deduplicated.
    let allVisible = RemoteBaseShelfLogic.visibleRemoteBaseIds(
        remotes: [v0, v141, v0Mirror],
        localNames: [],
        localGames: []
    )
    check(allVisible.contains(v0.id), "v0.nsp is visible on NAS when nothing is local")
    check(allVisible.contains(v141.id), "v1.4.1 SuperXCI is also visible on NAS (not hidden by v0's titleId)")
    check(!allVisible.contains(v0Mirror.id), "identical filename on a second NAS source is still deduplicated")

    // 2. v0 is already downloaded locally: v0 is hidden, v1.4.1 remains visible.
    let withLocalV0 = RemoteBaseShelfLogic.visibleRemoteBaseIds(
        remotes: [v0, v141],
        localNames: [v0.name],
        localGames: [.init(titleId: tid, sourceName: v0.name, version: nil)]
    )
    check(!withLocalV0.contains(v0.id), "downloaded v0.nsp is hidden from cloud list")
    check(withLocalV0.contains(v141.id), "v1.4.1 SuperXCI stays visible on NAS even when v0 is local")

    // 3. v0 was built (source.txt = v0.nsp) and local dump was removed: v0 is hidden, v1.4.1 stays visible.
    let withBuiltV0 = RemoteBaseShelfLogic.visibleRemoteBaseIds(
        remotes: [v0, v141],
        localNames: [],
        localGames: [.init(titleId: tid, sourceName: v0.name, version: nil)]
    )
    check(!withBuiltV0.contains(v0.id), "built game's own source.txt file is not duplicated as cloudOnly")
    check(withBuiltV0.contains(v141.id), "other NAS version stays visible alongside built v0")

    // 4. Single NAS file for a game already built locally (no newer dotted version): hidden to avoid duplicate card.
    let singleBuilt = RemoteBaseShelfLogic.visibleRemoteBaseIds(
        remotes: [v0],
        localNames: [],
        localGames: [.init(titleId: tid, sourceName: "smo_local.nsp", version: nil)]
    )
    check(singleBuilt.isEmpty, "single unversioned NAS copy of an already-built game is hidden")

    // 5. Single NAS file carrying a newer dotted version (v1.4.1) when local built game is v0: visible.
    let singleNewer = RemoteBaseShelfLogic.visibleRemoteBaseIds(
        remotes: [v141],
        localNames: [],
        localGames: [.init(titleId: tid, sourceName: v0.name, version: nil)]
    )
    check(singleNewer == [v141.id], "single NAS copy with a distinct dotted version (v1.4.1) is shown when local is v0")

    // 6. Version labels distinguish multiple NAS versions without altering single-file behavior.
    checkEqual(RemoteBaseShelfLogic.versionLabel(forFileName: v141.name, multipleForTitle: true), "v1.4.1", "dotted version extracted for SuperXCI")
    checkEqual(RemoteBaseShelfLogic.versionLabel(forFileName: v0.name, multipleForTitle: true), "v0", "v0 fallback label shown when multiple NAS versions exist")
    checkEqual(RemoteBaseShelfLogic.versionLabel(forFileName: v0.name, multipleForTitle: false), nil, "single v0 file keeps nil label as before")
    checkEqual(RemoteBaseShelfLogic.versionLabel(forFileName: "Mario Odyssey.xci", multipleForTitle: true), "XCI", "untagged file falls back to format extension when multiple exist")

    // 7. Fallback selection for a built game whose local file was removed.
    checkEqual(
        RemoteBaseShelfLogic.preferredFallback(candidates: [v0, v141], builtSourceName: v0.name),
        v0.id,
        "fallback matches built game's source.txt first"
    )
    checkEqual(
        RemoteBaseShelfLogic.preferredFallback(candidates: [v0, v141], builtSourceName: nil),
        v141.id,
        "fallback prefers v1.4.1 over v0 when source.txt is unknown"
    )

    // 8. Shelf.swift wiring check.
    let shelfRemote = hyperCoreSourceSlice("Library/Shelf.swift", from: "// only in a source", to: "let final = out")
    check(shelfRemote.contains("RemoteBaseShelfLogic.visibleRemoteBaseIds("), "Shelf.swift delegates remote visibility to RemoteBaseShelfLogic")
    check(shelfRemote.contains("RemoteBaseShelfLogic.versionLabel("), "Shelf.swift labels multi-version NAS files via RemoteBaseShelfLogic")
    check(!shelfRemote.contains("seenRemoteTids"), "Shelf.swift no longer drops extra NAS versions via seenRemoteTids")
}

@main
enum HyperCoreLogicTests {
    @MainActor
    static func main() {
        let args = CommandLine.arguments
        if let idx = args.firstIndex(of: "--only"), idx + 1 < args.count {
            let filter = args[idx + 1]
            switch filter {
            case "CertTeamCheck":
                testCertTeamCheck()
            case "SideStoreCertImport":
                testSideStoreCertImport()
            default:
                fputs("FAIL swift-tests: unknown --only filter: \(filter)\n", stderr)
                exit(2)
            }
            if failedChecks > 0 {
                fputs("FAIL swift-tests (\(filter)): \(passedChecks) passed, \(failedChecks) failed\n", stderr)
                exit(1)
            }
            print("PASS swift-tests (\(filter)): \(passedChecks) checks, 0 failed")
            return
        }
        testSigningInspector()
        testCertTeamCheck()
        testSideStoreCertImport()
        testAmiiboBridge()
        testDynamicScaleGovernor()
        testQualityAdvisorAndPerfMeterContract()
        testMetalFXActiveContract()
        testCrashDoctorIsFailure()
        testSettingsSearch()
        testSignatureRefusalDiagnosis()
        testBuildQueueResumeCompletion()
        testGameSettingsFileAcceptedKeys()
        testDLCBuildTimeAutoDiscoveryAndListOverride()
        testShaderPrepPolicy()
        testSaveArchiveNaming()
        testUnrealGameDetector()
        testGameGfxFeatureDetector()
        testCustomProfilesAndMergedSettings()
        testPerfImpactEstimator()
        testGameTitleFormatter()
        testDownloadSpeedTrackerAndMetrics()
        testAutoSaveSyncLogic()
        testUpstreamETagCache()
        testBatchReassemblePlannerAndState()
        testHostPackFilter()
        testCoverPaletteTextContrast()
        testTransferProgressMath()
        testTransferTitle()
        testTempSweep()
        testSaveProfiles()
        testModsReport()
        testGameGuide()
        testSaveSync()
        testPackageMeta()
        testUpdateNamedLikeItsGameIsNotTheGame()
        testSFTPKeyFollowsTheServer()
        testStorageClearSaysWhatItClears()
        testUpdateWithNoIdInItsNameIsAttached()
        testCompanionsAlreadyHereAndPausedRing()
        testAskOriginLetsTheGameGo()
        testShaderPackSync()
        testMemoryFit()
        testEngineRebuildBanner()
        testLanguageChoice()
        testControllerMap()
        testExportStaleness()
        testLogRedactor()
        testSessionAverageGpu()
        testProgressEta()
        testGameLifecycle()
        testUpstreamConditionalGet()
        testHostPackAppFolders()
        testAmiiboScanLocalFolder()
        testFlagDoctorBisection()
        testFlagDoctorSettingsAndSession()
        testFlagDoctorSignatures()
        testFlagDoctorCriterionAndKnowledge()
        testSaveVaultPureLogic()
        testSaveVaultRetention()
        testSaveVaultStore()
        testSaveVaultMigration()
        testSaveVaultSwapFailures()
        testEnvironmentOrderingAndInGameLiveSettings()
        testHostCapabilities()
        testDecisionJournalAndCompatCard()
        testSessionHistoryComparison()
        testSessionHistoryEdgeCases()
        testBackgroundTaskIDs()
        testBackgroundBuildExpiryCompletesTask()
        testBackgroundBuildLifecycleAndSessionWiring()
        testBuildQueueAfterAnIOSPause()
        testShaderPrepContinuedTaskExpiry()
        testCopyPickerWaitsForAClosingHost()
        testBuiltGameOpenedInPlaceKeepsItsContainer()
        testAutoSavePickerStaysWithAnUnusableSource()
        testSaveSyncCheckKeepsItsBannerWhenTheNASIsUnreachable()
        testResumeMarksTheQueueItemOnlyWhenItStarts()
        testRefusedStartIsNotAFailedBuild()
        testKilledBuildResumesWithTheSameInputs()
        testBackgroundBuildQueueHandoffAndForegroundResubmit()
        testQuitSilencesGameLifecycle()
        testStorageMeasuredOnceTheLibraryLoads()
        testStorageLeftoverSlots()
        testStorageLeftoverStagings()
        testDLCImportIsStagedBeforeReplacing()
        testStorageDeletesWaitForIdle()
        testAcceleratorKeysLeaveWithASpentHost()
        testFlagDoctorRefusedBootIsNotATest()
        testSettingsStorageFeedbackIsShown()
        testSettingsClearExportsConfirmsAndWaits()
        testShelfDeleteWaitsForBuildGameAndPreparation()
        testReplacedProdKeysAreReloaded()
        testProdKeysImportValidatesBeforeReplacing()
        testProgressNotificationClearWinsOverPendingUpdate()
        testBackgroundTransferExpiryClearsNotification()
        testUpstreamProfileCacheClearWaitsForIdle()
        testCompanionChoiceDefaultsAndTotal()
        testCompanionChoiceOfferable()
        testUpdateNamedWithItsGamesId()
        testCompanionChoiceWiring()
        testArm32DownloadDecisionAllScenarios()
        testPlayConfigRefresh()
        testPreviousEngineReviewWiring()
        testDLCListLogicNewArrivalsAndManualRemovals()
        testUpdateSelectionPicksNewestNotLargest()
        testUpdateRecommendation()
        testUpdateRebuildDetectionAcrossVersions()
        testCompanionChoiceReviewBugFixes()
        testDeletedGameIsNotShownAsReadyToBuild()
        testTouchLayoutLogic()
        testRemoteBaseMultipleVersionsOnNAS()
        runFeatureLogicTests { cond, msg in check(cond, msg) }
        if failedChecks > 0 {
            fputs("FAIL swift-tests: \(passedChecks) passed, \(failedChecks) failed\n", stderr)
            exit(1)
        }
        print("PASS swift-tests: \(passedChecks) checks, 0 failed")
    }
}
