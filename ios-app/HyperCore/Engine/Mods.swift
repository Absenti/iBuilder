import Foundation

/// Mods and cheats of one game, through the Rust core (`ibuilder_mods_*`, crates/ibuilder-mods `manage`).
/// The store is `Documents/games/<title id>/mods/<mod>/{romfs,exefs,cheats}` and `mods.tsv`; this file only lists,
/// switches, deletes and imports.  Applying is the chain's job (stage 2 for code patches, each boot for RomFS
/// files and cheats).
enum Mods {
    /// The graphics mods catalogue shipped with the app (`GraphicsModsCatalogue`): EMPTY on purpose until entries with a source and a licence are reviewed.
    /// A `mods-catalogue.json` in the app's bundle replaces it.
    static let catalogueJSON = "[]"

    static var graphicsCatalogue: [GraphicsModEntry] {
        if let url = Bundle.main.url(forResource: "mods-catalogue", withExtension: "json"), let data = try? Data(contentsOf: url) {
            return GraphicsModsCatalogue.parse(data)
        }
        return GraphicsModsCatalogue.parse(Data(catalogueJSON.utf8))
    }

    /// The catalogue's entries for this game and the version its build ran with.
    static func suggestedGraphicsMods(_ titleID: String) -> [GraphicsModEntry] {
        guard !titleID.isEmpty else { return [] }
        let all = graphicsCatalogue
        guard !all.isEmpty else { return [] }
        return GraphicsModsCatalogue.matches(all, titleID: titleID, gameVersion: String(CompatRecordStore.gameVersion(titleID)))
    }

    struct Switch: Identifiable, Hashable {
        var id: String { name }
        let name: String
        var on: Bool
    }

    struct Mod: Identifiable, Hashable {
        var id: String { name }
        let name: String
        var enabled: Bool
        let romfsFiles: Int
        let exefsFiles: Int
        let cheatFiles: Int
        let bytes: Int64
        var patches: [Switch] = []
        var cheats: [Switch] = []

        /// « 3 fichiers RomFS · 1 patch de code · 2 cheats · 4 Mo »
        var summary: String {
            var parts: [String] = []
            if romfsFiles > 0 { parts.append(romfsFiles == 1 ? String(localized: "1 fichier RomFS") : String(localized: "\(romfsFiles) fichiers RomFS")) }
            if exefsFiles > 0 { parts.append(exefsFiles == 1 ? String(localized: "1 fichier de patch de code") : String(localized: "\(exefsFiles) fichiers de patch de code")) }
            if cheatFiles > 0 { parts.append(cheats.count == 1 ? String(localized: "1 cheat") : String(localized: "\(cheats.count) cheats")) }
            let f = ByteCountFormatter()
            f.allowedUnits = [.useBytes, .useKB, .useMB, .useGB]
            f.countStyle = .file
            f.allowsNonnumericFormatting = false
            parts.append(f.string(fromByteCount: bytes))
            return parts.joined(separator: " · ")
        }
    }

    struct Report {
        let mods: [String]
        let kept: Int
        let notes: [String]
    }

    static func valid(_ titleId: String) -> Bool {
        titleId.count == 16 && titleId.allSatisfy { $0.isHexDigit }
    }

    static func list(titleId: String) -> [Mod] {
        guard valid(titleId) else { return [] }
        let raw = Engine.text { buf, cap in
            Engine.documents.path.withCString { d in titleId.withCString { ibuilder_mods_list(d, $0, buf, cap) } }
        }
        var out: [Mod] = []
        for line in raw.split(separator: "\n") {
            let f = line.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
            switch f.first {
            case "mod" where f.count >= 7:
                out.append(Mod(name: f[1], enabled: f[2] == "1", romfsFiles: Int(f[3]) ?? 0, exefsFiles: Int(f[4]) ?? 0,
                               cheatFiles: Int(f[5]) ?? 0, bytes: Int64(f[6]) ?? 0))
            case "patch" where f.count >= 4:
                if let i = out.lastIndex(where: { $0.name == f[1] }) { out[i].patches.append(Switch(name: f[2], on: f[3] == "1")) }
            case "cheat" where f.count >= 4:
                if let i = out.lastIndex(where: { $0.name == f[1] }) { out[i].cheats.append(Switch(name: f[2], on: f[3] == "1")) }
            default: break
            }
        }
        return out
    }

    /// `kind`: "mod", "patch" or "cheat".  Returns the reason when it failed.
    @discardableResult
    static func set(titleId: String, kind: String, mod: String, name: String?, on: Bool) -> String? {
        let rc = Engine.documents.path.withCString { d in
            titleId.withCString { t in
                kind.withCString { k in
                    mod.withCString { m in
                        if let name { return name.withCString { ibuilder_mods_set(d, t, k, m, $0, on ? 1 : 0) } }
                        return ibuilder_mods_set(d, t, k, m, nil, on ? 1 : 0)
                    }
                }
            }
        }
        return rc == 0 ? nil : Engine.lastError()
    }

    @discardableResult
    static func delete(titleId: String, mod: String) -> String? {
        let rc = Engine.documents.path.withCString { d in
            titleId.withCString { t in mod.withCString { ibuilder_mods_delete(d, t, $0) } }
        }
        return rc == 0 ? nil : Engine.lastError()
    }

    /// The enabled mods' code patches are not what the last build applied.
    static func rebuildNeeded(titleId: String) -> Bool {
        guard valid(titleId) else { return false }
        return Engine.documents.path.withCString { d in titleId.withCString { ibuilder_mods_rebuild_needed(d, $0) } } == 1
    }

    /// Enabled mods whose `romfs/` or `aoc/` trees replace the same relative path (the first enabled mod wins).
    static func fileConflicts(titleId: String) -> [String: [ModsReportLogic.FileConflict]] {
        guard valid(titleId) else { return [:] }
        var rc: Int32 = 0
        let raw = Engine.text { buf, cap in
            Engine.documents.path.withCString { d in
                titleId.withCString { rc = ibuilder_mods_file_conflicts(d, $0, buf, cap); return rc }
            }
        }
        guard rc >= 0 else { return [:] }
        return ModsReportLogic.parseFileConflicts(tsv: raw)
    }

    /// A .zip file or a folder, read where it is (the caller holds its security scope).  Blocking: off the main thread.
    static func importFrom(path: String, titleId: String) -> Result<Report, ImportError> {
        var buf = [CChar](repeating: 0, count: 16 * 1024)
        let rc = Engine.documents.path.withCString { d in
            titleId.withCString { t in path.withCString { ibuilder_mods_import(d, t, $0, &buf, Int32(buf.count)) } }
        }
        let text = String(cString: buf)
        guard rc == 0 else { return .failure(ImportError(message: text.isEmpty ? Engine.lastError() : text)) }
        var mods: [String] = [], notes: [String] = [], kept = 0
        for line in text.split(separator: "\n") {
            let f = line.split(separator: "\t", maxSplits: 1, omittingEmptySubsequences: false).map(String.init)
            guard f.count == 2 else { continue }
            switch f[0] {
            case "mod": mods.append(f[1])
            case "kept": kept = Int(f[1]) ?? 0
            case "note": notes.append(f[1])
            default: break
            }
        }
        return .success(Report(mods: mods, kept: kept, notes: notes))
    }

    /// Returns the Switch NSO Build IDs extracted for `titleId` (used for `.pchtxt` / `.ips` matching).
    static func buildIDs(titleId: String) -> [String] {
        guard valid(titleId) else { return [] }
        let raw = Engine.text { buf, cap in
            Engine.documents.path.withCString { d in titleId.withCString { ibuilder_mods_build_ids(d, $0, buf, cap) } }
        }
        return raw.split(separator: "\n").map { String($0).trimmingCharacters(in: .whitespacesAndNewlines) }.filter { !$0.isEmpty }
    }

    struct ImportError: Error { let message: String }
}
