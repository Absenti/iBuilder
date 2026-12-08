import Foundation

/// Detects whether a Switch title is an Unreal Engine 4/5 game whose console variables
/// (`r.Streaming.PoolSize`, `r.ViewDistanceScale`, `r.MipMapLODBias`) the host can patch.
///
/// Used by `GameSettingsCard` so Unreal-specific rows (`ue_tex_pool`, `ue_view_distance`,
/// `ue_lod_bias`) are only shown for compatible Unreal Engine titles.
enum UnrealGameDetector {
    private static let ueLauncherEnvVars: Set<String> = [
        "DM_UE_TEXTURE_POOL",
        "DM_UE_VIEW_DISTANCE",
        "DM_UE_LOD_BIAS",
    ]

    private static let explicitUEGameTsvKeys: Set<String> = [
        "ue_texture_pool",
        "ue_fps_cvar",
        "ue_view_distance",
        "ue_lod_bias",
        "ue_foliage_distance",
        "ue_shadow_distance",
    ]

    private static let structuralUEMarkers: [String] = [
        "/content/paks/",
        "pakchunk",
        ".ucas",
        ".utoc",
        "shaderarchive-global-",
        "globalshadercache",
        "ushaderbytecode",
    ]

    private static let commentNegations: [String] = [
        "no unreal",
        "not unreal",
        "not unity or unreal",
        "non-unreal",
        "not an unreal",
        "not a unreal",
    ]

    private static let commentPositiveMarkers: [String] = [
        "unreal engine",
        "unreal 4",
        "unreal 5",
        "++ue4",
        "++ue5",
        "fmallocbinned",
        "ue_malloc",
        "ue_region",
        "ue_cvar",
    ]

    private static let headerChunkBytes = 65_536

    static func isUnreal(titleID: String, documentsDir: URL, bundleDir: URL?) -> Bool {
        let tid = titleID.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        guard !tid.isEmpty else { return false }

        let fm = FileManager.default

        func resolveGameTsv() -> String? {
            var candidates: [URL] = [
                documentsDir.appendingPathComponent("games/\(tid)/game.tsv"),
                documentsDir.appendingPathComponent("profile-derived/\(tid)/game.tsv"),
            ]
            if let bundleDir {
                candidates.append(bundleDir.appendingPathComponent("dm/games/\(tid)/game.tsv"))
            }
            candidates.append(documentsDir.appendingPathComponent("profiles-cache/\(tid)/game.tsv"))
            for url in candidates where fm.fileExists(atPath: url.path) {
                if let text = try? String(contentsOf: url, encoding: .utf8) {
                    return text
                }
            }
            return nil
        }

        // Priority 1: authoritative binary scan in main.fixups.tsv (slots -> active extract -> rewrite-cache).
        var fixupsCandidates: [URL] = [
            documentsDir.appendingPathComponent("slots/\(tid)/extract/flat/main.fixups.tsv"),
        ]
        if activeExtractionTitle(in: documentsDir) == tid {
            fixupsCandidates.append(documentsDir.appendingPathComponent("extract/flat/main.fixups.tsv"))
        }
        fixupsCandidates.append(documentsDir.appendingPathComponent("games/\(tid)/rewrite-cache/main/files/main.fixups.tsv"))

        for url in fixupsCandidates where fm.fileExists(atPath: url.path) {
            if let header = readHeaderChunk(url: url) {
                if fixupsHeaderHasUECvar(header) {
                    return true
                }
                if let gtsv = resolveGameTsv(), gameTsvHasExplicitUEKey(gtsv) {
                    return true
                }
                return false
            }
        }

        // Priority 2: generated launcher.json rows.
        let launcherURL = documentsDir.appendingPathComponent("games/\(tid)/launcher.json")
        if fm.fileExists(atPath: launcherURL.path),
           let data = try? Data(contentsOf: launcherURL),
           launcherJSONHasUERow(data) {
            return true
        }

        // Priority 3: pre-build game.tsv fallback.
        if let gtsv = resolveGameTsv() {
            return isUnrealGameTsv(gtsv)
        }

        return false
    }

    static func activeExtractionTitle(in docs: URL) -> String? {
        let url = docs.appendingPathComponent("profile.tsv")
        guard let text = try? String(contentsOf: url, encoding: .utf8) else { return nil }
        guard let line = text.split(separator: "\n").first(where: { $0.hasPrefix("title_id\t") }) else {
            return nil
        }
        return line.split(separator: "\t").dropFirst().first.map {
            String($0).trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        }
    }

    static func fixupsHeaderHasUECvar(_ text: String) -> Bool {
        for line in text.split(whereSeparator: \.isNewline) {
            if line.hasPrefix("# UE_CVAR:") {
                return true
            }
        }
        return false
    }

    static func launcherJSONHasUERow(_ data: Data) -> Bool {
        guard let root = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let rows = (root["settings"] as? [[String: Any]]) ?? (root["rows"] as? [[String: Any]]) else {
            return false
        }
        for row in rows {
            if let env = row["env"] as? String, ueLauncherEnvVars.contains(env) {
                return true
            }
        }
        return false
    }

    static func gameTsvHasExplicitUEKey(_ text: String) -> Bool {
        for rawLine in text.split(whereSeparator: \.isNewline) {
            let line = rawLine.trimmingCharacters(in: .whitespaces)
            if line.isEmpty || line.hasPrefix("#") { continue }
            guard let tab = line.firstIndex(of: "\t") else { continue }
            let key = line[..<tab].trimmingCharacters(in: .whitespaces).lowercased()
            if explicitUEGameTsvKeys.contains(key) {
                return true
            }
        }
        return false
    }

    static func isUnrealGameTsv(_ text: String) -> Bool {
        if gameTsvHasExplicitUEKey(text) {
            return true
        }
        for rawLine in text.split(whereSeparator: \.isNewline) {
            let line = rawLine.trimmingCharacters(in: .whitespaces)
            if line.isEmpty { continue }
            let lower = line.lowercased()
            if line.hasPrefix("#") {
                if commentNegations.contains(where: { lower.contains($0) }) {
                    continue
                }
                if lower.contains("unreal engine 3")
                    || lower.range(of: #"\bue3\b"#, options: .regularExpression) != nil {
                    continue
                }
                if commentPositiveMarkers.contains(where: { lower.contains($0) })
                    || lower.range(of: #"\bue[45]\b"#, options: .regularExpression) != nil {
                    return true
                }
            } else {
                if structuralUEMarkers.contains(where: { lower.contains($0) }) {
                    return true
                }
            }
        }
        return false
    }

    private static func readHeaderChunk(url: URL) -> String? {
        guard let handle = try? FileHandle(forReadingFrom: url) else { return nil }
        defer { try? handle.close() }
        guard let data = try? handle.read(upToCount: headerChunkBytes) else { return nil }
        return String(decoding: data, as: UTF8.self)
    }
}
