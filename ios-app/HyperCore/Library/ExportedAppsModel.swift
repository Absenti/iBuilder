import Foundation
import Compression

/// What an exported IPA says about itself: the rows of its `ExportedGame/manifest.tsv` (written by `ibuilder-export`),
/// read straight from the archive's central directory.  An IPA can be over 4 GiB (ZIP64), so nothing here loads the file:
/// the tail locates the central directory, the central directory locates the one small entry, and only that entry is read.
enum IPAManifest {
    /// `KEY<TAB>value` rows, or nil when the file is not an iBuilderNX export (no manifest, not a zip, unreadable).
    static func read(_ url: URL) -> [String: String]? {
        guard let fh = try? FileHandle(forReadingFrom: url) else { return nil }
        defer { try? fh.close() }
        guard let size = try? fh.seekToEnd(), size >= 22 else { return nil }

        func bytes(_ at: UInt64, _ n: Int) -> Data? {
            // no `at + n`: a corrupt offset near UInt64.max would overflow
            guard n >= 0, at <= size, UInt64(n) <= size - at else { return nil }
            do { try fh.seek(toOffset: at); return try fh.read(upToCount: n) } catch { return nil }
        }
        func u16(_ d: Data, _ o: Int) -> Int { Int(d[d.startIndex + o]) | Int(d[d.startIndex + o + 1]) << 8 }
        func u32(_ d: Data, _ o: Int) -> UInt64 { UInt64(u16(d, o)) | UInt64(u16(d, o + 2)) << 16 }
        func u64(_ d: Data, _ o: Int) -> UInt64 { u32(d, o) | u32(d, o + 4) << 32 }

        // end of central directory: in the last 64 KiB + 22 bytes
        let tailLen = Int(min(size, 65_557))
        guard let tail = bytes(size - UInt64(tailLen), tailLen),
              let eocd = (0...(tailLen - 22)).reversed().first(where: { u32(tail, $0) == 0x0605_4B50 })
        else { return nil }
        var cdSize = u32(tail, eocd + 12), cdOff = u32(tail, eocd + 16)
        if (cdOff == 0xFFFF_FFFF || cdSize == 0xFFFF_FFFF), eocd >= 20, u32(tail, eocd - 20) == 0x0706_4B50 {
            let e64 = u64(tail, eocd - 20 + 8)
            guard let r = bytes(e64, 56), u32(r, 0) == 0x0606_4B50 else { return nil }
            cdSize = u64(r, 40)
            cdOff = u64(r, 48)
        }
        guard cdSize > 0, cdSize < 64 << 20, let cd = bytes(cdOff, Int(cdSize)) else { return nil }

        var o = 0
        while o + 46 <= cd.count, u32(cd, o) == 0x0201_4B50 {
            let method = u16(cd, o + 10)
            var comp = u32(cd, o + 20), uncomp = u32(cd, o + 24)
            let nameLen = u16(cd, o + 28), extraLen = u16(cd, o + 30), commentLen = u16(cd, o + 32)
            var lh = u32(cd, o + 42)
            guard o + 46 + nameLen + extraLen <= cd.count else { return nil }
            let name = String(decoding: cd[(cd.startIndex + o + 46)..<(cd.startIndex + o + 46 + nameLen)], as: UTF8.self)
            if name.hasSuffix(".app/ExportedGame/manifest.tsv") {
                // ZIP64 extra: only the saturated fields are present, in this order
                var x = o + 46 + nameLen
                let end = x + extraLen
                while x + 4 <= end {
                    let id = u16(cd, x), len = u16(cd, x + 2)
                    if id == 1 {
                        // a corrupt field may announce more than the extra (or the directory) holds: every read stays inside it
                        var p = x + 4
                        let fieldEnd = min(end, x + 4 + len)
                        if uncomp == 0xFFFF_FFFF { guard p + 8 <= fieldEnd else { return nil }; uncomp = u64(cd, p); p += 8 }
                        if comp == 0xFFFF_FFFF { guard p + 8 <= fieldEnd else { return nil }; comp = u64(cd, p); p += 8 }
                        if lh == 0xFFFF_FFFF { guard p + 8 <= fieldEnd else { return nil }; lh = u64(cd, p) }
                    }
                    x += 4 + len
                }
                guard comp < 1 << 20, uncomp < 1 << 20, let local = bytes(lh, 30), u32(local, 0) == 0x0403_4B50 else { return nil }
                let dataAt = lh + 30 + UInt64(u16(local, 26)) + UInt64(u16(local, 28))
                guard let raw = bytes(dataAt, Int(comp)), !raw.isEmpty else { return nil }
                var plain = raw
                if method == 8 {
                    var out = Data(count: Int(uncomp) + 64)
                    let n = out.withUnsafeMutableBytes { dst in
                        raw.withUnsafeBytes { src in
                            compression_decode_buffer(dst.bindMemory(to: UInt8.self).baseAddress!, dst.count,
                                                      src.bindMemory(to: UInt8.self).baseAddress!, src.count, nil, COMPRESSION_ZLIB)
                        }
                    }
                    guard n > 0 else { return nil }
                    plain = out.prefix(n)
                } else if method != 0 { return nil }
                return parse(String(decoding: plain, as: UTF8.self))
            }
            o += 46 + nameLen + extraLen + commentLen
        }
        return nil
    }

    /// `KEY<TAB>value` rows.
    static func parse(_ text: String) -> [String: String]? {
        var out: [String: String] = [:]
        for line in text.split(separator: "\n") {
            let p = line.split(separator: "\t", maxSplits: 1, omittingEmptySubsequences: false)
            if p.count == 2 { out[String(p[0])] = String(p[1]) }
        }
        return out["title_id"] == nil ? nil : out
    }
}

/// One IPA of `Documents/Exports/`, with what its manifest says.
struct ExportedApp: Identifiable, Equatable {
    var id: String { url.lastPathComponent }
    let url: URL
    let size: Int64
    let modified: Date
    /// nil: an IPA this app did not write (no `ExportedGame/manifest.tsv`)
    let manifest: [String: String]?

    var fileName: String { url.deletingPathExtension().lastPathComponent }
    var name: String { manifest?["name"].flatMap { $0.isEmpty ? nil : $0 } ?? fileName }
    var titleId: String? { manifest?["title_id"] }

    private static let isoFormatter = ISO8601DateFormatter()

    /// The date the export was made (the manifest's ISO time), else the file's.
    var date: Date {
        if let s = manifest?["exported"], let d = Self.isoFormatter.date(from: s) { return d }
        return modified
    }

    enum Signing { case adhoc, certificate, unknown }
    var signing: Signing {
        switch manifest?["signing"] {
        case "adhoc": .adhoc
        case "identity": .certificate
        default: .unknown
        }
    }
    var signingText: String {
        switch signing {
        case .adhoc: String(localized: "ad hoc")
        case .certificate: String(localized: "certificat")
        case .unknown: String(localized: "signature inconnue")
        }
    }

    /// « moteur 1.5.2 · chaîne ce42b3f4 · hôte intégré »: the engine and chain the game was assembled with.
    var engineText: String {
        guard let m = manifest else { return String(localized: "IPA d'une autre origine : moteur inconnu") }
        var parts: [String] = []
        if let v = m["app_version"], !v.isEmpty { parts.append(String(localized: "app \(v)")) }
        if let c = m["shader_chain"], !c.isEmpty { parts.append(String(localized: "chaîne \(String(c.prefix(8)))")) }
        if let f = m["framework_id"], !f.isEmpty { parts.append(String(localized: "moteur \(String(f.prefix(8)))")) }
        if m["host"] == "ota" {
            let label = m["host_label"].flatMap { $0.isEmpty ? nil : $0 } ?? "OTA"
            parts.append(String(localized: "hôte \(label) (\(m["host_sha"].map { String($0.prefix(8)) } ?? "?"))"))
        } else {
            parts.append(String(localized: "hôte intégré"))
        }
        return parts.joined(separator: " · ")
    }

    /// Whether the game's files travel in the IPA.
    var filesText: String? {
        switch manifest?["romfs"] {
        case "full": String(localized: "fichiers du jeu inclus")
        case "reference": String(localized: "fichiers du jeu à placer")
        default: nil
        }
    }
}

/// The list the « Apps exportées » section shows: every `.ipa` of `Documents/Exports/`, read off the main thread.
@MainActor
final class ExportedAppsModel: ObservableObject {
    @Published private(set) var apps: [ExportedApp] = []
    @Published private(set) var loaded = false
    /// Why the last delete did not happen, for the section's alert.
    @Published var failure: String?
    private var cache: [String: ExportedApp] = [:]
    private var reloads = 0

    func reload() {
        reloads += 1
        let turn = reloads
        let dir = IPAExport.exportsDir
        let known = cache
        Task.detached(priority: .utility) {
            let fm = FileManager.default
            let urls = (try? fm.contentsOfDirectory(at: dir, includingPropertiesForKeys: [.fileSizeKey, .contentModificationDateKey],
                                                    options: [.skipsHiddenFiles])) ?? []
            var out: [ExportedApp] = []
            for url in urls where url.pathExtension.lowercased() == "ipa" {
                let v = try? url.resourceValues(forKeys: [.fileSizeKey, .contentModificationDateKey])
                let size = Int64(v?.fileSize ?? 0), mod = v?.contentModificationDate ?? .distantPast
                // an IPA that did not change is not read again
                if let old = known[url.lastPathComponent], old.size == size, old.modified == mod { out.append(old); continue }
                out.append(ExportedApp(url: url, size: size, modified: mod, manifest: IPAManifest.read(url)))
            }
            out.sort { $0.date > $1.date }
            let result = out
            await MainActor.run {
                // an earlier reading that ends late would bring back an IPA just deleted
                guard turn == self.reloads else { return }
                self.apps = result
                self.cache = Dictionary(uniqueKeysWithValues: result.map { ($0.id, $0) })
                self.loaded = true
            }
        }
    }

    /// Removes the IPA and the files its export left beside it in `Exports/<game>/` (`companions(of:)`); the build, the saves and the
    /// game's shader library are not its. A RomFS.img hard-linked from `extract/` only loses that link: the game keeps its image.
    func delete(_ app: ExportedApp) {
        guard !UploadStore.shared.isRunning(file: app.url, kind: .export) else {
            failure = String(localized: "Un envoi de ce fichier est en cours : il n'est pas supprimé.")
            return
        }
        let beside = companions(of: app)
        do { try FileManager.default.removeItem(at: app.url) } catch {
            // the IPA is still there: so must be the files it needs
            if FileManager.default.fileExists(atPath: app.url.path) {
                failure = String(localized: "Suppression impossible : \(app.url.lastPathComponent)")
                reload()
                return
            }
        }
        for url in beside { IPAExport.discardCompanion(url) }
        reload()
    }

    /// The RomFS.img and `<id>.shaders.tar` an IPA export wrote in `Exports/<game>/` that go with this IPA: those still there, and not
    /// asked for by another IPA of the list that shares the folder (a re-export under another file name, the same game signed otherwise).
    func companions(of app: ExportedApp) -> [URL] {
        Self.companions(of: app, others: apps.filter { $0.id != app.id }, exportsDir: IPAExport.exportsDir)
    }

    /// For a delete that does not come from the list (the storage view, `Storage.deleteIPA`, which removes them): the companions of the IPA at
    /// `url` in `exportsDir`, the other IPAs of the folder read from disk, and the bytes removing the IPA and them frees.  Removes nothing.
    nonisolated static func deletePlan(at url: URL, exportsDir: URL = IPAExport.exportsDir) -> (beside: [URL], freed: Int64) {
        let fm = FileManager.default
        func app(_ u: URL) -> ExportedApp {
            ExportedApp(url: u, size: 0, modified: .distantPast, manifest: IPAManifest.read(u))
        }
        let others = ((try? fm.contentsOfDirectory(at: exportsDir, includingPropertiesForKeys: nil, options: [.skipsHiddenFiles])) ?? [])
            .filter { $0.pathExtension.lowercased() == "ipa" && $0.lastPathComponent != url.lastPathComponent }
            .map(app)
        let beside = companions(of: app(url), others: others, exportsDir: exportsDir)
        return (beside, freedBytes([url] + beside))
    }

    /// What removing these files frees: a RomFS.img hard-linked to the game's `extract/RomFS.img` frees nothing.
    nonisolated static func freedBytes(_ urls: [URL]) -> Int64 {
        urls.reduce(Int64(0)) { sum, url in
            guard let a = try? FileManager.default.attributesOfItem(atPath: url.path) else { return sum }
            if let links = a[.referenceCount] as? Int, links > 1 { return sum }
            return sum + ((a[.size] as? NSNumber)?.int64Value ?? 0)
        }
    }

    nonisolated static func companions(of app: ExportedApp, others: [ExportedApp], exportsDir: URL) -> [URL] {
        ExportCompanionLogic.companions(
            of: app.manifest, others: others.map(\.manifest),
            stamp: { IPAExport.companionStamp(exportsDir.appendingPathComponent($0)) },
            recorded: { IPAExport.companionRecord(exportsDir.appendingPathComponent($0, isDirectory: true)) }
        ).map { exportsDir.appendingPathComponent($0) }
    }
}
