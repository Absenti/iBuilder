import Foundation

/// Per-game GPU capabilities detected either at runtime by `nvn_mtl.m` (`gfx_features.txt`)
/// or statically from shader stage manifests (`shader_map.tsv`, `pso_user.tsv`, `pso_manifest.tsv`).
/// Used to show experimental GPU/thermal toggles only for titles that actually use each feature.
struct GameGfxFeatures: Equatable {
    var hasRuntimeFile: Bool
    var shadows: Bool
    var trilinear: Bool
    var aniso: Bool
    var tess: Bool
    var geo: Bool
    var bloom: Bool
    var cubemap: Bool

    static let all = GameGfxFeatures(
        hasRuntimeFile: true,
        shadows: true,
        trilinear: true,
        aniso: true,
        tess: true,
        geo: true,
        bloom: true,
        cubemap: true
    )

    func supports(key: String) -> Bool {
        switch key {
        case "skip_shadows": return shadows
        case "no_trilinear": return trilinear
        case "aniso_cap":    return aniso
        case "skip_tess":    return tess
        case "skip_geo":     return geo
        case "skip_bloom":   return bloom
        case "skip_cubemap": return cubemap
        default:             return true
        }
    }
}

enum GameGfxFeatureDetector {
    static func detect(titleID: String, documentsDir: URL, bundleDir: URL?) -> GameGfxFeatures {
        let tid = titleID.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        guard !tid.isEmpty else {
            return GameGfxFeatures(
                hasRuntimeFile: false,
                shadows: true, trilinear: true, aniso: true,
                tess: false, geo: false, bloom: false, cubemap: false
            )
        }

        let fm = FileManager.default
        let runtimeURL = documentsDir.appendingPathComponent("games/\(tid)/gfx_features.txt")
        var hasRuntimeFile = false
        var runtimeTokens: Set<String> = []
        if fm.fileExists(atPath: runtimeURL.path),
           let text = try? String(contentsOf: runtimeURL, encoding: .utf8) {
            hasRuntimeFile = true
            runtimeTokens = parseRuntimeTokens(text)
        }

        var staticTess = runtimeTokens.contains("tess")
        var staticGeo = runtimeTokens.contains("geo")

        if !(staticTess && staticGeo) {
            let shaderMapCandidates: [URL] = [
                documentsDir.appendingPathComponent("shaders/classic_v1/\(tid)/shader_map.tsv"),
                documentsDir.appendingPathComponent("shaders/bindless_v1/\(tid)/shader_map.tsv"),
                documentsDir.appendingPathComponent("shaders/\(tid)/shader_map.tsv"),
                documentsDir.appendingPathComponent("profile-derived/\(tid)/shader_map.tsv"),
            ]
            for url in shaderMapCandidates where fm.fileExists(atPath: url.path) {
                streamLines(url: url) { line in
                    if line.hasPrefix("#") { return true }
                    let fields = line.split(separator: "\t", omittingEmptySubsequences: false)
                    if fields.count >= 3 {
                        applyShaderMapStage(fields[2], tess: &staticTess, geo: &staticGeo)
                    }
                    return !(staticTess && staticGeo)
                }
                if staticTess && staticGeo { break }
            }
        }

        if !(staticTess && staticGeo) {
            var psoCandidates: [URL] = [
                documentsDir.appendingPathComponent("games/\(tid)/pso_user.tsv"),
                documentsDir.appendingPathComponent("games/\(tid)/pso_manifest.tsv"),
                documentsDir.appendingPathComponent("profile-derived/\(tid)/pso_manifest.tsv"),
                documentsDir.appendingPathComponent("profiles-cache/\(tid)/pso_manifest.tsv"),
            ]
            if let bundleDir {
                psoCandidates.append(bundleDir.appendingPathComponent("dm/games/\(tid)/pso_manifest.tsv"))
            }
            for url in psoCandidates where fm.fileExists(atPath: url.path) {
                streamLines(url: url) { line in
                    if line.hasPrefix("#") { return true }
                    let fields = line.split(separator: "\t", omittingEmptySubsequences: false)
                    if fields.count >= 3 && fields[0] == "S" {
                        applyPsoStage(fields[2], tess: &staticTess, geo: &staticGeo)
                    }
                    return !(staticTess && staticGeo)
                }
                if staticTess && staticGeo { break }
            }
        }

        if hasRuntimeFile {
            let saw3D = runtimeTokens.contains("3d")
            return GameGfxFeatures(
                hasRuntimeFile: true,
                shadows: saw3D ? runtimeTokens.contains("shadows") : true,
                trilinear: saw3D ? runtimeTokens.contains("trilinear") : true,
                aniso: saw3D ? runtimeTokens.contains("aniso") : true,
                tess: runtimeTokens.contains("tess") || staticTess,
                geo: runtimeTokens.contains("geo") || staticGeo,
                bloom: runtimeTokens.contains("bloom"),
                cubemap: runtimeTokens.contains("cubemap")
            )
        } else {
            return GameGfxFeatures(
                hasRuntimeFile: false,
                shadows: true,
                trilinear: true,
                aniso: true,
                tess: staticTess,
                geo: staticGeo,
                bloom: false,
                cubemap: false
            )
        }
    }

    static func parseRuntimeTokens(_ text: String) -> Set<String> {
        var out: Set<String> = []
        for tok in text.lowercased().components(separatedBy: CharacterSet.whitespacesAndNewlines.union(CharacterSet(charactersIn: ","))) {
            let t = tok.trimmingCharacters(in: .whitespacesAndNewlines)
            if !t.isEmpty { out.insert(t) }
        }
        return out
    }

    private static func applyShaderMapStage(_ raw: Substring, tess: inout Bool, geo: inout Bool) {
        let s = raw.trimmingCharacters(in: .whitespaces).lowercased()
        if s == "gs" || s == "geometry" {
            geo = true
        } else if s == "hull" || s == "domain" || s == "hs" || s == "ds" || s == "tess_control" || s == "tess_eval" {
            tess = true
        }
    }

    private static func applyPsoStage(_ raw: Substring, tess: inout Bool, geo: inout Bool) {
        let s = raw.trimmingCharacters(in: .whitespaces).lowercased()
        if s == "2" || s == "gs" || s == "geometry" {
            geo = true
        } else if s == "hull" || s == "domain" || s == "hs" || s == "ds" || s == "tess_control" || s == "tess_eval" {
            tess = true
        }
    }

    static func scanShaderMap(_ text: String, tess: inout Bool, geo: inout Bool) {
        for line in text.split(whereSeparator: \.isNewline) {
            if line.hasPrefix("#") { continue }
            let fields = line.split(separator: "\t", omittingEmptySubsequences: false)
            if fields.count >= 3 {
                applyShaderMapStage(fields[2], tess: &tess, geo: &geo)
            }
            if tess && geo { return }
        }
    }

    static func scanPsoManifest(_ text: String, tess: inout Bool, geo: inout Bool) {
        for line in text.split(whereSeparator: \.isNewline) {
            if line.hasPrefix("#") { continue }
            let fields = line.split(separator: "\t", omittingEmptySubsequences: false)
            if fields.count >= 3 && fields[0] == "S" {
                applyPsoStage(fields[2], tess: &tess, geo: &geo)
            }
            if tess && geo { return }
        }
    }

    private static func streamLines(url: URL, body: (Substring) -> Bool) {
        guard let fh = try? FileHandle(forReadingFrom: url) else { return }
        defer { try? fh.close() }
        var carry = Data()
        let chunkBytes = 65_536
        let nl = UInt8(ascii: "\n")
        while true {
            guard let chunk = try? fh.read(upToCount: chunkBytes), !chunk.isEmpty else { break }
            carry.append(chunk)
            while let idx = carry.firstIndex(of: nl) {
                let lineData = carry.subdata(in: carry.startIndex..<idx)
                carry.removeSubrange(carry.startIndex...idx)
                if let str = String(data: lineData, encoding: .utf8), !body(str[...]) {
                    return
                }
            }
        }
        if !carry.isEmpty, let str = String(data: carry, encoding: .utf8) {
            _ = body(str[...])
        }
    }
}
