import Foundation

/// The files an export « Sans RomFS.img » / « Sans les shaders » leaves beside its IPA, in `Exports/<game>/`: `RomFS.img` and
/// `<TITLEID>.shaders.tar`. Deleting the IPA takes them with it (a new export writes them again), unless another IPA still in
/// `Exports/` was exported to the same folder and asks for them.
///
/// A shader pack goes only when the IPA export wrote it: the export notes each file it writes (name, size, modification time) in
/// the folder's `.ipa-export.tsv`, and a pack that is not there as noted (shared from the game page, « Partager le pack de shaders »,
/// and saved in that folder, or replaced since) is the user's and stays.
enum ExportCompanionLogic {
    /// Characters that break naive XML manifests (`Install.plist`) or local HTTP install URLs in installers such as FlareStore.
    static let installerUnsafeChars = CharacterSet(charactersIn: "&<>#%")

    static func hasInstallerUnsafeChars(_ name: String) -> Bool {
        name.unicodeScalars.contains { installerUnsafeChars.contains($0) }
    }

    /// Default exported app name: replaces `&` with the localized conjunction (e.g. "et" / "and") and strips `<`, `>`, `#`, `%` and control characters.
    static func defaultExportName(_ raw: String, conjunction: String) -> String {
        let conj = conjunction.trimmingCharacters(in: .whitespacesAndNewlines)
        let bad = CharacterSet(charactersIn: "<>#%").union(.controlCharacters).union(.newlines)
        var out = ""
        for scalar in raw.unicodeScalars {
            if scalar == "&" {
                out.append(conj.isEmpty ? " " : " \(conj) ")
            } else if bad.contains(scalar) {
                out.append(" ")
            } else {
                out.unicodeScalars.append(scalar)
            }
        }
        return out.split(whereSeparator: \.isWhitespace).joined(separator: " ")
    }

    /// Final app name passed to `ibuilder-export`: prefers the player's edited name (sanitized), else the sanitized game name.
    static func resolvedExportName(custom: String?, gameName: String, conjunction: String) -> String {
        if let custom {
            let clean = defaultExportName(custom, conjunction: conjunction)
            if !clean.isEmpty { return clean }
        }
        let fallback = defaultExportName(gameName, conjunction: conjunction)
        return fallback.isEmpty ? gameName : fallback
    }

    /// `Exports/<this>/`: the game's name made safe for a folder name, else its title id.
    static func folderName(name: String, titleId: String) -> String {
        let bad = CharacterSet(charactersIn: "/\\:?*\"<>|&#%").union(.controlCharacters).union(.newlines)
        let cleaned = name.unicodeScalars.map { bad.contains($0) ? "-" : String($0) }.joined()
            .trimmingCharacters(in: .whitespaces.union(CharacterSet(charactersIn: ".")))
        return cleaned.isEmpty ? titleId.uppercased() : String(cleaned.prefix(80))
    }

    /// Pre-lot-2 folder name (kept `&`, `#`, `%`) so deleting an older export still cleans up its companion files.
    static func legacyFolderName(name: String, titleId: String) -> String {
        let bad = CharacterSet(charactersIn: "/\\:?*\"<>|").union(.controlCharacters).union(.newlines)
        let cleaned = name.unicodeScalars.map { bad.contains($0) ? "-" : String($0) }.joined()
            .trimmingCharacters(in: .whitespaces.union(CharacterSet(charactersIn: ".")))
        return cleaned.isEmpty ? titleId.uppercased() : String(cleaned.prefix(80))
    }

    static let romfsName = "RomFS.img"
    static let recordName = ".ipa-export.tsv"
    static func packName(titleId: String) -> String { "\(titleId.uppercased()).shaders.tar" }

    /// What a killed export left in `Exports/` (`folder` nil) or in one of its game folders: files it was still writing, never shown as an export. The core writes each file
    /// under `<name>.part` first, in folders of its own (`.export-<pid>-<n>`, `.aoc-<pid>-<n>`).
    static func isKilledExportLeftover(_ name: String, inGameFolder: Bool) -> Bool {
        if inGameFolder { return name.hasPrefix(".RomFS.img.new") || name.hasSuffix(".shaders.tar.part") }
        return name.hasPrefix(".export-") || name.hasPrefix(".aoc-") || name.hasSuffix(".ipa.part")
    }

    /// A file as the export left it.
    struct Stamp: Equatable {
        let size: Int64
        /// modification time, milliseconds since 1970
        let mtimeMs: Int64
    }

    /// Space needed for an export « Sans les shaders »: the shader library (and device pipeline archive) leaves the IPA,
    /// while the pack is written compressed beside it (`packRoom` from `ShaderPackNames.roomToExport`).
    static func spaceNeededWithoutShaders(needed: Int64, shaderDelta: Int64, pipelineArchive: Int64 = 0, packRoom: Int64) -> Int64 {
        let d = max(0, shaderDelta)
        let pack = max(0, d - max(0, pipelineArchive))
        return max(0, needed - d) + min(pack, max(0, packRoom))
    }

    /// `name<TAB>size<TAB>mtimeMs` rows of `.ipa-export.tsv`; a malformed row is skipped.
    static func parseRecord(_ text: String) -> [String: Stamp] {
        var out: [String: Stamp] = [:]
        for line in text.split(separator: "\n") {
            let p = line.split(separator: "\t", omittingEmptySubsequences: false)
            guard p.count == 3, !p[0].isEmpty, !p[0].contains("/"), let s = Int64(p[1]), let m = Int64(p[2]) else { continue }
            out[String(p[0])] = Stamp(size: s, mtimeMs: m)
        }
        return out
    }

    static func formatRecord(_ record: [String: Stamp]) -> String {
        record.keys.sorted().map { "\($0)\t\(record[$0]!.size)\t\(record[$0]!.mtimeMs)\n" }.joined()
    }

    /// The folder and file names (relative to `Exports/`) that go with the IPA whose manifest is `manifest`. `others` are the manifests
    /// of the IPAs that stay; `stamp` says how a file is now (nil: not there); `recorded` reads a folder's `.ipa-export.tsv`.
    /// - RomFS.img: the IPA left it out (`romfs absent`), and no other IPA of the folder does.
    /// - the pack: the IPA left its shaders out (`shaders absent`), the export wrote this very file (as recorded), and no other IPA of the
    ///   same game in the folder left its shaders out.
    /// An IPA this app did not write (no title id) has none.
    static func companions(of manifest: [String: String]?, others: [[String: String]?],
                           stamp: (String) -> Stamp?, recorded: (String) -> [String: Stamp]) -> [String] {
        guard let m = manifest, let tid = m["title_id"], !tid.isEmpty else { return [] }
        let name = m["name"] ?? ""
        let folder = folderName(name: name, titleId: tid)
        let legacy = legacyFolderName(name: name, titleId: tid)
        let candidates = legacy != folder ? [folder, legacy] : [folder]
        func sharing(_ f: String) -> [[String: String]] {
            others.compactMap { o -> [String: String]? in
                guard let o, let otid = o["title_id"], !otid.isEmpty else { return nil }
                let oname = o["name"] ?? ""
                return (folderName(name: oname, titleId: otid) == f || legacyFolderName(name: oname, titleId: otid) == f) ? o : nil
            }
        }
        var out: [String] = []
        if m["romfs"] == "absent" {
            for f in candidates where stamp("\(f)/\(romfsName)") != nil {
                if !sharing(f).contains(where: { $0["romfs"] == "absent" && $0["title_id"]?.uppercased() == tid.uppercased() }) {
                    out.append("\(f)/\(romfsName)")
                }
                break
            }
        }
        let pack = packName(titleId: tid)
        if m["shaders"] == "absent" {
            for f in candidates {
                if let now = stamp("\(f)/\(pack)") {
                    if recorded(f)[pack] == now,
                       !sharing(f).contains(where: { $0["shaders"] == "absent" && $0["title_id"]?.uppercased() == tid.uppercased() }) {
                        out.append("\(f)/\(pack)")
                    }
                    break
                }
            }
        }
        return out
    }
}
