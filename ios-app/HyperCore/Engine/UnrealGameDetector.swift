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
            // C2-G-1.24: installed OTA profile packs take precedence ahead of profile-derived, bundle, and profiles-cache.
            var candidates: [URL] = [
                documentsDir.appendingPathComponent("games/\(tid)/game.tsv"),
                documentsDir.appendingPathComponent("profile-packs/\(tid)/game.tsv"),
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

    /// The game's table (`game.tsv`): the game's folder, installed profile packs, the profile-derived one, the app's bundle, then the profiles cache (C2-G-1.24).
    static func gameTsvText(titleID: String, documentsDir: URL, bundleDir: URL?) -> String? {
        let tid = titleID.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        guard !tid.isEmpty else { return nil }
        var candidates: [URL] = [
            documentsDir.appendingPathComponent("games/\(tid)/game.tsv"),
            documentsDir.appendingPathComponent("profile-packs/\(tid)/game.tsv"),
            documentsDir.appendingPathComponent("profile-derived/\(tid)/game.tsv"),
        ]
        if let bundleDir { candidates.append(bundleDir.appendingPathComponent("dm/games/\(tid)/game.tsv")) }
        candidates.append(documentsDir.appendingPathComponent("profiles-cache/\(tid)/game.tsv"))
        for url in candidates {
            if let text = try? String(contentsOf: url, encoding: .utf8) { return text }
        }
        return nil
    }

    /// The header of the build's `main.fixups.tsv` (slots, the active extraction, the rewrite cache), or nil before a build.
    static func fixupsHeader(titleID: String, documentsDir: URL) -> String? {
        let tid = titleID.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        guard !tid.isEmpty else { return nil }
        var candidates: [URL] = [documentsDir.appendingPathComponent("slots/\(tid)/extract/flat/main.fixups.tsv")]
        if activeExtractionTitle(in: documentsDir) == tid {
            candidates.append(documentsDir.appendingPathComponent("extract/flat/main.fixups.tsv"))
        }
        candidates.append(documentsDir.appendingPathComponent("games/\(tid)/rewrite-cache/main/files/main.fixups.tsv"))
        for url in candidates where FileManager.default.fileExists(atPath: url.path) {
            if let h = readHeaderChunk(url: url) { return h }
        }
        return nil
    }

    /// `# RENDER_SCALE<TAB>n` of a fixups header (ibuilder-rewrite `output.rs`): the build has a render-scale stub whose largest scale is n (1 = it only lowers the size).
    /// nil: no stub, so the host keeps the game's size whatever `DM_RENDER_SCALE` says.
    static func fixupsRenderScaleMax(_ header: String) -> Int? {
        for line in header.split(whereSeparator: \.isNewline) where line.hasPrefix("# RENDER_SCALE") {
            let f = line.split(whereSeparator: { $0 == "\t" || $0 == " " })
            guard f.count >= 3 else { continue }
            let raw = String(f[2])
            if raw.hasPrefix("0x") || raw.hasPrefix("0X") { return Int(raw.dropFirst(2), radix: 16) }
            return Int(raw)
        }
        return nil
    }

    /// The player asked for another 3D size (a MetalFX mode's, a profile's or the size row's) and this build has no stub that takes it: the game draws at its own size, and
    /// nothing is lighter for it.  `honoured` nil: not built yet, nothing is known.
    static func scaleIsIgnored(honoured: Bool?, scale: Double?) -> Bool {
        guard honoured == false, let scale else { return false }
        return scale != 1
    }

    /// The game's table lets the host pace the present at the display's rate (`present_interval<TAB>display`): the condition of the engine's generic 40 (with no engine limiter).
    static func gameTsvPresentsAtDisplayRate(_ text: String) -> Bool {
        for line in text.split(whereSeparator: \.isNewline) where !line.hasPrefix("#") {
            let f = line.split(separator: "\t").map { $0.trimmingCharacters(in: .whitespaces) }
            if f.count >= 2, f[0] == "present_interval", f[1] == "display" { return true }
        }
        return false
    }

    /// The positive `fps_target` declared by `game.tsv` (e.g. `60` when the profile unlocks a game to 60 fps), or nil (C2-C-4.4).
    static func gameTsvFpsTarget(_ text: String) -> Int? {
        for line in text.split(whereSeparator: \.isNewline) where !line.hasPrefix("#") {
            let f = line.split(separator: "\t").map { $0.trimmingCharacters(in: .whitespaces) }
            if f.count >= 2, f[0] == "fps_target", let v = Int(f[1]), v > 0 { return v }
        }
        return nil
    }

    /// The game's speed was checked at 120 images/s (`fps_max<TAB>120`): the engine honours `DM_FPS_TARGET=120`.
    static func gameTsvChecked120(_ text: String) -> Bool {
        text.split(whereSeparator: \.isNewline).contains { line in
            let f = line.split(separator: "\t").map { $0.trimmingCharacters(in: .whitespaces) }
            return f.count >= 2 && f[0] == "fps_max" && f[1] == "120"
        }
    }

    private static func readHeaderChunk(url: URL) -> String? {
        guard let handle = try? FileHandle(forReadingFrom: url) else { return nil }
        defer { try? handle.close() }
        guard let data = try? handle.read(upToCount: headerChunkBytes) else { return nil }
        return String(decoding: data, as: UTF8.self)
    }
}
