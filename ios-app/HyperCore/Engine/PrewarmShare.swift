import CryptoKit
import Foundation

// MARK: - Pure logic (testable without UIKit / network)

/// Validates, filters, and serializes `pso_user.tsv` into `prewarm-filtered-v2`
/// (compatible with `nxnative/dm/ios/Sources/PrewarmUpload.swift` and `ibuilder-shaderbuild/src/prewarm_share.rs`).
enum PrewarmShareLogic {
    static let formatVersion = "prewarm-filtered-v2"
    static let filteredHeader = "# prewarm-filtered-v2"
    static let maxEntriesPerGame = 20_000
    static let maxLineBytes = 2048

    struct Package: Equatable {
        let gameID: String
        let shaderChain: String
        let entries: [String]
        let droppedInvalid: Int
        let truncated: Bool

        var serialized: String {
            var out = "\(PrewarmShareLogic.filteredHeader)\tgame=\(gameID)\tchain=\(shaderChain)\tcount=\(entries.count)\n"
            for row in entries {
                out += row
                out += "\n"
            }
            return out
        }
    }

    private static let hex16: (Substring) -> Bool = { s in
        s.count == 16 && s.utf8.allSatisfy { ($0 >= 0x30 && $0 <= 0x39) || ($0 >= 0x61 && $0 <= 0x66) }
    }

    private static func isHex(_ s: Substring, allowedLengths: Set<Int>) -> Bool {
        allowedLengths.contains(s.count)
            && s.utf8.allSatisfy { ($0 >= 0x30 && $0 <= 0x39) || ($0 >= 0x61 && $0 <= 0x66) }
    }

    /// Structural validation of a `pso_user.tsv` row (drops legacy `S` rows, path traversal, control chars).
    static func isValidRow(_ raw: Substring) -> Bool {
        let t = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !t.isEmpty, !t.hasPrefix("#"), t.utf8.count <= maxLineBytes else { return false }
        if t.contains("..") || t.contains("/") || t.contains("\\") { return false }
        let fields = t.split(separator: "\t", omittingEmptySubsequences: false)
        guard let kind = fields.first else { return false }
        switch kind {
        case "C":
            guard fields.count == 2, fields[1].hasSuffix("_b") else { return false }
            return hex16(fields[1].dropLast(2))
        case "G":
            return fields.count == 3 && hex16(fields[1]) && hex16(fields[2])
        case "R":
            return fields.count == 2 && isHex(fields[1], allowedLengths: [864, 880, 1008, 1024])
        case "M":
            guard fields.count == 3 else { return false }
            let taskOK = fields[1] == "-" || (fields[1].hasSuffix("_b") && hex16(fields[1].dropLast(2)))
            return taskOK && isHex(fields[2], allowedLengths: [864, 880, 1008, 1024])
        default:
            return false
        }
    }

    /// Parses a `shader_map.tsv` into `[key: stage]` for cross-checking rows.
    static func parseShaderMap(_ text: String) -> [String: String] {
        var map: [String: String] = [:]
        for line in text.split(whereSeparator: \.isNewline) {
            if line.hasPrefix("#") || line.hasPrefix("package\t") { continue }
            let cols = line.split(separator: "\t", maxSplits: 4, omittingEmptySubsequences: false)
            if cols.count >= 4 {
                map[String(cols[3])] = String(cols[2])
            }
        }
        return map
    }

    private static func rowMatchesShaderMap(_ row: String, shaders: [String: String]) -> Bool {
        guard !shaders.isEmpty else { return true }
        let fields = row.split(separator: "\t", omittingEmptySubsequences: false)
        guard let kind = fields.first else { return false }
        switch kind {
        case "C":
            let key = String(fields[1].dropLast(2))
            return shaders[key] == "compute"
        case "G":
            return shaders[String(fields[1])] == "vertex" && shaders[String(fields[2])] == "geometry"
        case "R", "M":
            return true
        default:
            return false
        }
    }

    static func buildPackage(gameID: String, shaderChain: String, rawTSV: String, shaderMapTSV: String? = nil) -> Package {
        let shaders = shaderMapTSV.map(parseShaderMap) ?? [:]
        var unique = Set<String>()
        var dropped = 0
        for rawLine in rawTSV.split(whereSeparator: \.isNewline) {
            let trimmed = rawLine.trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed.isEmpty || trimmed.hasPrefix("#") { continue }
            guard isValidRow(Substring(trimmed)), rowMatchesShaderMap(trimmed, shaders: shaders) else {
                dropped += 1
                continue
            }
            unique.insert(trimmed)
        }
        let sorted = unique.sorted()
        let truncated = sorted.count > maxEntriesPerGame
        let entries = truncated ? Array(sorted.prefix(maxEntriesPerGame)) : sorted
        return Package(
            gameID: gameID.uppercased(),
            shaderChain: shaderChain,
            entries: entries,
            droppedInvalid: dropped,
            truncated: truncated
        )
    }

    /// Validates a `prewarm-inbox` upload endpoint (strictly HTTPS `script.google.com/macros/s/<id>/exec`).
    static func validatedEndpoint(_ raw: String, titleID: String, version: String) -> URL? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty,
              var comps = URLComponents(string: trimmed),
              comps.scheme == "https",
              comps.host == "script.google.com",
              comps.user == nil,
              comps.password == nil else {
            return nil
        }
        let path = comps.path
        guard path.hasPrefix("/macros/s/"), path.hasSuffix("/exec") else { return nil }
        let mid = path.dropFirst("/macros/s/".count).dropLast("/exec".count)
        guard !mid.isEmpty, mid.allSatisfy({ $0.isASCII && ($0.isLetter || $0.isNumber || $0 == "_" || $0 == "-") }) else {
            return nil
        }
        let tid = titleID.uppercased()
        guard tid.count == 16, tid.allSatisfy({ $0.isHexDigit }) else { return nil }
        let ver = version.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !ver.isEmpty, ver.count <= 64 else { return nil }
        comps.queryItems = [
            URLQueryItem(name: "title", value: tid),
            URLQueryItem(name: "version", value: ver)
        ]
        comps.percentEncodedQuery = comps.percentEncodedQuery?.replacingOccurrences(of: "+", with: "%2B")
        comps.fragment = nil
        return comps.url
    }

    static func sha256Hex(_ data: Data) -> String {
        SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
    }
}

// MARK: - Opt-in client & local exporter

private final class PrewarmRedirectDelegate: NSObject, URLSessionTaskDelegate {
    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        guard task.originalRequest?.url?.host == "script.google.com",
              request.httpMethod == "GET",
              let url = request.url,
              url.scheme == "https",
              url.host == "script.googleusercontent.com" else {
            completionHandler(nil)
            return
        }
        completionHandler(URLRequest(url: url))
    }
}

/// Strictly opt-in (`enabled == false` by default) client for exporting or uploading
/// filtered `pso_user.tsv` pipeline key lists (`prewarm-filtered-v2`).
enum PrewarmShare {
    static let enabledKey = "prewarm.upload.optIn"
    static let endpointKey = "prewarm.upload.endpoint"
    private static let receiptPrefix = "prewarm.uploadedDigest."
    private static let maxBytes = 32 * 1024 * 1024
    private static let session = URLSession(configuration: .ephemeral, delegate: PrewarmRedirectDelegate(), delegateQueue: nil)

    static var isOptedIn: Bool {
        get { UserDefaults.standard.bool(forKey: enabledKey) }
        set { UserDefaults.standard.set(newValue, forKey: enabledKey) }
    }

    static var configuredEndpoint: String {
        get {
            if let saved = UserDefaults.standard.string(forKey: endpointKey), !saved.isEmpty {
                return saved
            }
            return (Bundle.main.object(forInfoDictionaryKey: "DMPrewarmUploadURL") as? String) ?? ""
        }
        set {
            let trimmed = newValue.trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed.isEmpty {
                UserDefaults.standard.removeObject(forKey: endpointKey)
            } else {
                UserDefaults.standard.set(trimmed, forKey: endpointKey)
            }
        }
    }

    /// The active app shader chain from `HyperBuild.plist` (`shader_chain`), falling back to `"v1"` when absent.
    static var currentShaderChain: String {
        guard let url = Bundle.main.url(forResource: "HyperBuild", withExtension: "plist"),
              let dict = NSDictionary(contentsOf: url) as? [String: String],
              let chain = dict["shader_chain"]?.trimmingCharacters(in: .whitespacesAndNewlines),
              !chain.isEmpty else {
            return "v1"
        }
        return chain
    }

    /// Locates a game's `shader_map.tsv` in `Documents/shaders/<cacheDir>/<TID>/shader_map.tsv`, falling back to `Documents/shaders/<TID>/shader_map.tsv`.
    static func shaderMapURL(for titleID: String) -> URL? {
        let tid = titleID.uppercased()
        let fm = FileManager.default
        let shadersRoot = Engine.documents.appendingPathComponent("shaders", isDirectory: true)
        let cacheDir = Engine.cacheDir(word: Engine.flags(titleId: tid))
        var candidates: [URL] = []
        if !cacheDir.isEmpty {
            candidates.append(
                shadersRoot
                    .appendingPathComponent(cacheDir, isDirectory: true)
                    .appendingPathComponent(tid, isDirectory: true)
                    .appendingPathComponent("shader_map.tsv")
            )
        }
        candidates.append(
            shadersRoot
                .appendingPathComponent(tid, isDirectory: true)
                .appendingPathComponent("shader_map.tsv")
        )
        return candidates.first { fm.fileExists(atPath: $0.path) }
    }

    /// Locates a game's per-title `pso_user.tsv` (`Documents/games/<tid>/pso_user.tsv`).
    static func psoUserURL(for titleID: String) -> URL? {
        let perGame = Engine.gameDir(titleID).appendingPathComponent("pso_user.tsv")
        return FileManager.default.fileExists(atPath: perGame.path) ? perGame : nil
    }

    /// Reads `pso_user.tsv` only if its on-disk size fits within `maxBytes` (avoids OOM on a huge/corrupt file).
    private static func readPsoUserText(for titleID: String) -> String? {
        guard let src = psoUserURL(for: titleID) else { return nil }
        if let size = (try? src.resourceValues(forKeys: [.fileSizeKey]))?.fileSize, size > maxBytes {
            return nil
        }
        guard let data = try? Data(contentsOf: src),
              data.count <= maxBytes,
              let text = String(data: data, encoding: .utf8) else {
            return nil
        }
        return text
    }

    /// Exports a validated `prewarm-filtered-v2` file for `titleID` into `Documents/games/<tid>/prewarm-filtered-v2.tsv`.
    static func exportLocal(titleID: String, shaderChain: String = currentShaderChain) -> Result<(url: URL, count: Int, dropped: Int), Error> {
        guard let text = readPsoUserText(for: titleID) else {
            return .failure(NSError(domain: "PrewarmShare", code: 1, userInfo: [
                NSLocalizedDescriptionKey: String(localized: "Aucun fichier pso_user.tsv trouvé pour ce jeu.")
            ]))
        }
        let shmap = shaderMapURL(for: titleID).flatMap { try? String(contentsOf: $0, encoding: .utf8) }
        let chain = shaderChain.isEmpty ? currentShaderChain : shaderChain
        let pkg = PrewarmShareLogic.buildPackage(gameID: titleID, shaderChain: chain, rawTSV: text, shaderMapTSV: shmap)
        guard !pkg.entries.isEmpty else {
            return .failure(NSError(domain: "PrewarmShare", code: 2, userInfo: [
                NSLocalizedDescriptionKey: String(localized: "Aucune ligne de pipeline valide à exporter.")
            ]))
        }
        let dest = Engine.gameDir(titleID).appendingPathComponent("prewarm-filtered-v2.tsv")
        do {
            try FileManager.default.createDirectory(at: dest.deletingLastPathComponent(), withIntermediateDirectories: true)
            try Data(pkg.serialized.utf8).write(to: dest, options: .atomic)
            return .success((dest, pkg.entries.count, pkg.droppedInvalid))
        } catch {
            return .failure(error)
        }
    }

    enum UploadOutcome: Equatable {
        case uploaded(rows: Int)
        case alreadyUploaded
        case disabled
        case invalidEndpoint
        case noData
        case failed(String)
    }

    /// Uploads a filtered `prewarm-filtered-v2` list for `titleID` when explicitly opted in and an endpoint is configured.
    static func upload(titleID: String, version: String = "1.0", shaderChain: String = currentShaderChain) async -> UploadOutcome {
        guard isOptedIn else { return .disabled }
        guard let url = PrewarmShareLogic.validatedEndpoint(configuredEndpoint, titleID: titleID, version: version) else {
            return .invalidEndpoint
        }
        guard let text = readPsoUserText(for: titleID) else {
            return .noData
        }
        let shmap = shaderMapURL(for: titleID).flatMap { try? String(contentsOf: $0, encoding: .utf8) }
        let chain = shaderChain.isEmpty ? currentShaderChain : shaderChain
        let pkg = PrewarmShareLogic.buildPackage(gameID: titleID, shaderChain: chain, rawTSV: text, shaderMapTSV: shmap)
        guard !pkg.entries.isEmpty else { return .noData }
        let payload = Data(pkg.serialized.utf8)
        let digest = PrewarmShareLogic.sha256Hex(payload)
        let key = receiptPrefix + titleID.uppercased()
        if UserDefaults.standard.string(forKey: key) == digest {
            return .alreadyUploaded
        }
        var req = URLRequest(url: url)
        req.httpMethod = "POST"
        req.setValue("text/tab-separated-values; charset=utf-8", forHTTPHeaderField: "Content-Type")
        req.timeoutInterval = 30
        do {
            let (_, resp) = try await session.upload(for: req, from: payload)
            guard let http = resp as? HTTPURLResponse, (200...299).contains(http.statusCode) else {
                let code = (resp as? HTTPURLResponse)?.statusCode ?? -1
                return .failed("HTTP \(code)")
            }
            UserDefaults.standard.set(digest, forKey: key)
            return .uploaded(rows: pkg.entries.count)
        } catch {
            return .failed(error.localizedDescription)
        }
    }
}
