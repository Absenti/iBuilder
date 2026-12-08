import Foundation

/// The names a shader pack may carry: they end up in file names, in FFI paths and in NAS paths.  One definition for the whole app (`ShaderPackTransfer` forwards here).
enum ShaderPackNames {
    /// A title id is 16 hexadecimal digits, nothing else.
    static func isTitleID(_ s: String) -> Bool {
        s.utf8.count == 16 && s.utf8.allSatisfy { ($0 >= 48 && $0 <= 57) || ($0 >= 65 && $0 <= 70) || ($0 >= 97 && $0 <= 102) }
    }

    /// One path component made of letters, digits, `.`, `_` and `-` (never `..`, never a separator): a shader chain name, a cache profile folder.
    static func isChainName(_ s: String) -> Bool {
        !s.isEmpty && s.utf8.count <= 64 && s != "." && s != ".." && !s.contains("..")
            && s.utf8.allSatisfy { ($0 >= 48 && $0 <= 57) || ($0 >= 65 && $0 <= 90) || ($0 >= 97 && $0 <= 122) || $0 == 46 || $0 == 95 || $0 == 45 }
    }

    /// The only file name a pack may have in Documents: `<16 hex digits>.shaders.tar`.
    static func isPackFileName(_ name: String) -> Bool {
        guard name.lowercased().hasSuffix(".shaders.tar") else { return false }
        return isTitleID(String(name.dropLast(".shaders.tar".count)))
    }
}

/// Shader packs shared through the user's NAS (SFTP), the pure half: where a pack lives on the NAS, what its sidecar says, and whether to fetch or send it.
/// `ShaderPackSync` (the app) does the transfers; nothing here touches the disk or the network.
///
/// # The NAS layout, under the source's folder
///
///     ShaderPacks/<air|msl>-<AIR compiler fp>/<cache profile>/<shader chain>/<TitleID>.shaders.tar     the pack (`ibuilder_shader_pack_export`)
///     ShaderPacks/<air|msl>-<AIR compiler fp>/<cache profile>/<shader chain>/<TitleID>.shaders.json    its sidecar (`Meta`), sent after the pack
///
/// Every part of a pack's identity is a folder: the AIR compiler fingerprint (`ibuilder_air::COMPILER_FP`) and whether the library is AIR at all (`air_emit_wanted`), the cache
/// profile (`classic_v1` / `bindless_v1`), the shader chain.  A device only ever lists the one folder of its own key, so a pack of another compiler is not even seen; the sidecar
/// repeats the key and is checked field by field all the same, and the pack's SHA-256 is checked before it reaches Documents, where stage 3's `install_shader_packs` validates
/// its members (the same path as the HTTPS mirror's).
enum ShaderPackSyncLogic {
    /// `gameapp.settings.tsv`: the id of the NAS source packs are synced with; empty or missing = off (the default).
    static let settingKey = "shader_pack_nas_source"
    static let rootFolder = "ShaderPacks"
    static let metaFormat = "ibshaderpack-sync/1"
    /// A sidecar is a few hundred bytes: anything larger is not one.
    static let maxMetaBytes: Int64 = 16 * 1024
    /// The largest pack sent or fetched (a pack of tens of thousands of shaders is some GB; the transfer and the unpack each need that room again).
    static let maxPackBytes: Int64 = 16 << 30
    /// Room kept free on the device beyond what a fetch needs (the tar, then its unpacked copy).
    static let freeMargin: Int64 = 512 << 20

    // MARK: The key

    struct Key: Equatable {
        let titleID: String
        let chain: String
        let profile: String
        let compilerFP: String
        let airEmit: Bool
    }

    /// The AIR compiler fingerprint: hexadecimal digits (`{:016x}` today), lower case.
    static func isCompilerFP(_ s: String) -> Bool {
        (8...64).contains(s.utf8.count) && s.utf8.allSatisfy { ($0 >= 48 && $0 <= 57) || ($0 >= 97 && $0 <= 102) }
    }

    /// A key whose every part is safe as one path component, or nil.  The title id is upper-cased, the fingerprint lower-cased.
    static func key(titleID: String, chain: String, profile: String, compilerFP: String, airEmit: Bool) -> Key? {
        let tid = titleID.uppercased()
        let fp = compilerFP.lowercased()
        guard ShaderPackNames.isTitleID(tid), ShaderPackNames.isChainName(chain), ShaderPackNames.isChainName(profile), isCompilerFP(fp) else { return nil }
        return Key(titleID: tid, chain: chain, profile: profile, compilerFP: fp, airEmit: airEmit)
    }

    /// `ibuilder_shader_pack_sync_key`'s text (`air_fp TAB <fp> LF air_emit TAB <0|1> LF`): nil when the library has no AIR compiler fingerprint (a build without stage 3:
    /// nothing is shared) or the text is not that.
    static func parseSyncKey(_ text: String) -> (compilerFP: String, airEmit: Bool)? {
        var fp: String?
        var air: Bool?
        for line in text.split(separator: "\n") {
            let f = line.split(separator: "\t", maxSplits: 1, omittingEmptySubsequences: false).map(String.init)
            guard f.count == 2 else { continue }
            switch f[0] {
            case "air_fp" where fp == nil: fp = f[1].trimmingCharacters(in: .whitespaces).lowercased()
            case "air_emit" where air == nil: air = f[1] == "1" ? true : (f[1] == "0" ? false : nil)
            default: break
            }
        }
        guard let fp, isCompilerFP(fp), let air else { return nil }
        return (fp, air)
    }

    static func modeFolder(_ key: Key) -> String { (key.airEmit ? "air-" : "msl-") + key.compilerFP }

    /// The folders of a key under the source's folder.
    static func remoteDirComponents(_ key: Key) -> [String] { [rootFolder, modeFolder(key), key.profile, key.chain] }
    static func packFileName(_ key: Key) -> String { "\(key.titleID).shaders.tar" }
    static func metaFileName(_ key: Key) -> String { "\(key.titleID).shaders.json" }

    /// `base` (the source's folder, as typed: empty = the login folder) joined with `parts`, the way `UploadStore` joins an upload's path: a trailing `/` of the base dropped,
    /// a root `/` kept.  Parts that are empty, `.` or `..`, or that hold a separator, are refused (nil): a remote path is never made of anything else.
    static func remotePath(base: String, parts: [String]) -> String? {
        guard !parts.isEmpty, parts.allSatisfy({ !$0.isEmpty && $0 != "." && $0 != ".." && !$0.contains("/") && !$0.contains("\0") }) else { return nil }
        let b = base.trimmingCharacters(in: .whitespaces)
        var remote = (b.count > 1 && b.hasSuffix("/")) ? String(b.dropLast()) : b
        for p in parts {
            if remote.isEmpty { remote = p }
            else if remote == "/" { remote = "/\(p)" }
            else { remote = "\(remote)/\(p)" }
        }
        return remote
    }

    // MARK: What a pack is

    /// A pack as its own files describe it (`pack.txt` + its top-level entries).  Every field survives `ibuilder_shader_pack_export` → NAS → install unchanged (no
    /// modification date is used), so the same pack reads the same on two devices and is never sent back and forth.
    struct PackSummary: Equatable {
        var chain: String?
        /// `pack.txt` `made`, the date part (`2026-12-06T10:00:00Z`; the whole text when it has no `, `)
        var made: String
        var shaders: Int
        var files: Int
        var bytes: Int64
        var partial: Bool
        var airEmit: Bool
        var airFP: String?
        /// the content identity: `pack.txt` and the name and size of every top-level entry
        var stamp: String
    }

    /// `pack.txt`'s `key TAB value` rows, the first of each key (as `pack_rows` reads them).
    static func packRows(_ text: String) -> [String: String] {
        var rows: [String: String] = [:]
        for line in text.split(separator: "\n") {
            let f = line.split(separator: "\t", maxSplits: 1, omittingEmptySubsequences: false).map { $0.trimmingCharacters(in: .whitespaces) }
            guard f.count == 2, !f[0].isEmpty, rows[f[0]] == nil else { continue }
            rows[f[0]] = f[1]
        }
        return rows
    }

    /// The summary of a pack folder: its `pack.txt` text and its top-level entries (a folder counted with the bytes it holds).  Nil without a `pack.txt` that names a count.
    static func summary(packTxt: String, entries: [(name: String, size: Int64)]) -> PackSummary? {
        let rows = packRows(packTxt)
        guard let shaders = rows["shaders"].flatMap({ Int($0) }), shaders >= 0 else { return nil }
        let made = rows["made"] ?? ""
        let madeDate = made.range(of: ", ", options: .backwards).map { String(made[$0.upperBound...]) } ?? made
        let air = rows["air_emit"].map { ["1", "on", "yes", "true"].contains($0.lowercased()) } ?? false
        let sorted = entries.filter { !$0.name.hasPrefix(".") }.sorted { $0.name < $1.name }
        var h = FNV64()
        h.add(packTxt)
        for e in sorted { h.add("\n\(e.name)\t\(e.size)") }
        return PackSummary(chain: rows["chain"], made: madeDate, shaders: shaders, files: sorted.count, bytes: sorted.reduce(0) { $0 + max(0, $1.size) },
                           partial: rows["partial"] == "1", airEmit: air, airFP: rows["air_emit_fp"]?.lowercased(), stamp: h.hex)
    }

    /// Whether a local pack is one this key would build: the same chain (when `pack.txt` names one), the same mode, and for an AIR pack the same compiler.  A pack stage 3
    /// would throw away (`stale_air_emit`) is neither sent nor kept against a fetch.
    static func localMatches(_ s: PackSummary, key: Key) -> Bool {
        if let c = s.chain, c != key.chain { return false }
        if s.airEmit != key.airEmit { return false }
        if key.airEmit, s.airFP != key.compilerFP { return false }
        return true
    }

    // MARK: The sidecar

    struct Meta: Codable, Equatable {
        var format: String
        var titleID: String
        var chain: String
        var profile: String
        var compilerFP: String
        var airEmit: Bool
        var made: String
        var shaders: Int
        var files: Int
        var bytes: Int64
        var stamp: String
        /// the `.shaders.tar`'s size and SHA-256 (lower-case hex)
        var size: Int64
        var sha256: String
    }

    static func meta(for key: Key, summary s: PackSummary, tarSize: Int64, sha256: String) -> Meta {
        Meta(format: metaFormat, titleID: key.titleID, chain: key.chain, profile: key.profile, compilerFP: key.compilerFP, airEmit: key.airEmit,
             made: s.made, shaders: s.shaders, files: s.files, bytes: s.bytes, stamp: s.stamp, size: tarSize, sha256: sha256.lowercased())
    }

    static func encode(_ m: Meta) -> Data {
        let enc = JSONEncoder()
        enc.outputFormatting = [.sortedKeys]
        return (try? enc.encode(m)) ?? Data()
    }

    /// A sidecar read back from the NAS: nil when it is too big or not JSON of this format.  Its fields are judged by `metaMatches`.
    static func decode(_ data: Data) -> Meta? {
        guard Int64(data.count) <= maxMetaBytes, let m = try? JSONDecoder().decode(Meta.self, from: data), m.format == metaFormat else { return nil }
        return m
    }

    private static func isSHA256(_ s: String) -> Bool {
        s.utf8.count == 64 && s.utf8.allSatisfy { ($0 >= 48 && $0 <= 57) || ($0 >= 97 && $0 <= 102) }
    }

    private static func isPlainText(_ s: String, max: Int) -> Bool {
        s.utf8.count <= max && s.unicodeScalars.allSatisfy { $0.value >= 0x20 && $0.value != 0x7F }
    }

    /// A sidecar that describes a pack of exactly this key, whole and within bounds.  Anything else is never fetched.
    static func metaMatches(_ m: Meta, key: Key) -> Bool {
        m.format == metaFormat && m.titleID.uppercased() == key.titleID && m.chain == key.chain && m.profile == key.profile
            && m.compilerFP.lowercased() == key.compilerFP && m.airEmit == key.airEmit
            && m.shaders > 0 && m.files > 0 && m.bytes >= 0 && (1...maxPackBytes).contains(m.size) && isSHA256(m.sha256)
            && isPlainText(m.made, max: 64) && isPlainText(m.stamp, max: 64) && !m.stamp.isEmpty
    }

    // MARK: Which is newer

    /// Newer: built later, else more shaders, else more files, else more bytes (a top-up adds tables).  Equal on all four: neither (no transfer, whatever the stamps).
    static func isNewer(made a: String, _ aShaders: Int, _ aFiles: Int, _ aBytes: Int64, than b: String, _ bShaders: Int, _ bFiles: Int, _ bBytes: Int64) -> Bool {
        if a != b { return a > b }
        if aShaders != bShaders { return aShaders > bShaders }
        if aFiles != bFiles { return aFiles > bFiles }
        return aBytes > bBytes
    }

    static func isNewer(_ m: Meta, than s: PackSummary) -> Bool {
        isNewer(made: m.made, m.shaders, m.files, m.bytes, than: s.made, s.shaders, s.files, s.bytes)
    }

    static func isNewer(_ s: PackSummary, than m: Meta) -> Bool {
        isNewer(made: s.made, s.shaders, s.files, s.bytes, than: m.made, m.shaders, m.files, m.bytes)
    }

    // MARK: The decisions

    enum PullDecision: Equatable {
        case pull
        /// nothing on the NAS for this key
        case noRemote
        /// a sidecar that is not this key's (another compiler, chain, profile, mode, title) or out of bounds: never fetched
        case incompatible
        /// the listed pack is missing or not the size its sidecar says
        case badRemote
        /// the same pack as the local one
        case upToDate
        /// the local pack is as new or newer
        case keepLocal
    }

    /// Before stage 3: fetch the NAS pack when it is this key's and the device has none of its own that is usable and as new.
    /// `local`: the installed pack (nil: none); `remoteTarSize`: the size the listing shows for the pack (nil: not listed).
    static func pullDecision(key: Key, local: PackSummary?, remote: Meta?, remoteTarSize: Int64?) -> PullDecision {
        guard let remote else { return .noRemote }
        guard metaMatches(remote, key: key) else { return .incompatible }
        guard let remoteTarSize, remoteTarSize == remote.size else { return .badRemote }
        guard let local, localMatches(local, key: key), !local.partial else { return .pull }
        if local.stamp == remote.stamp { return .upToDate }
        return isNewer(remote, than: local) ? .pull : .keepLocal
    }

    enum PushDecision: Equatable {
        case push
        /// no whole pack of this key on the device (none, partial, another mode or compiler, empty)
        case notShareable
        case upToDate
        /// the NAS holds a newer pack: never overwritten by an older one
        case remoteNewer
    }

    /// After a build: send the local pack when it is whole, this key's, and newer than the NAS's (a missing or unreadable sidecar is replaced).
    static func pushDecision(key: Key, local: PackSummary?, remote: Meta?) -> PushDecision {
        guard let local, localMatches(local, key: key), !local.partial, local.shaders > 0 else { return .notShareable }
        guard let remote, metaMatches(remote, key: key) else { return .push }
        if local.stamp == remote.stamp { return .upToDate }
        return isNewer(local, than: remote) ? .push : .remoteNewer
    }

    /// Room for a fetch: the tar, then its unpacked copy, and a margin.  An unknown free space is not a refusal (as for an upload to a Files folder).
    static func hasRoom(packBytes: Int64, free: Int64?) -> Bool {
        guard let free, free > 0 else { return true }
        return packBytes <= (free - freeMargin) / 2
    }

    /// FNV-1a 64: a stable, dependency-free content identity (not a security check: the pack itself is verified by its SHA-256).
    struct FNV64 {
        private var h: UInt64 = 0xcbf2_9ce4_8422_2325
        mutating func add(_ s: String) {
            for b in s.utf8 { h ^= UInt64(b); h = h &* 0x0000_0100_0000_01b3 }
        }
        var hex: String { String(format: "%016llx", h) }
    }
}
