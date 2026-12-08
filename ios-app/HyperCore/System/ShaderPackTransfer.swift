import CryptoKit
import Foundation

/// Instant shader-pack sharing & optional HTTP mirror download (`<TitleID>.shaders.tar`).
///
/// Packs hold only translated Metal source + shader map tables (zero copyrighted game code or assets),
/// keyed by `(TitleID, shader_chain)` so `ibuilder_pipeline::shaderpack::install_shader_packs` can
/// unpack them directly in ~10 seconds instead of translating tens of thousands of shaders on device.
enum ShaderPackTransfer {
    enum PackError: LocalizedError {
        case failed(String)
        var errorDescription: String? {
            if case .failed(let msg) = self { return msg }
            return nil
        }
    }

    /// A title id is 16 hexadecimal digits, nothing else: it ends up in file names and in FFI paths (`ShaderPackNames`, shared with the NAS sync).
    static func isTitleID(_ s: String) -> Bool { ShaderPackNames.isTitleID(s) }

    /// A shader chain name is one path component made of letters, digits, `.`, `_` and `-` (never `..`, never a separator).
    static func isChainName(_ s: String) -> Bool { ShaderPackNames.isChainName(s) }

    /// The only file name a pack may have in Documents: `<16 hex digits>.shaders.tar`.
    static func isPackFileName(_ name: String) -> Bool { ShaderPackNames.isPackFileName(name) }

    /// A pack is translated shader text and tables: a few hundred MB at the very most.
    static let maxPackBytes: Int64 = 1 << 30

    static func cacheProfileDir(flags: UInt32) -> String {
        Engine.cacheDir(word: flags)
    }

    static func hasInstalledPack(titleID: String, flags: UInt32) -> Bool {
        let tid = titleID.uppercased()
        guard tid.count == 16 else { return false }
        let fm = FileManager.default
        let docs = Engine.documents
        let profile = cacheProfileDir(flags: flags)
        let candidates = [
            docs.appendingPathComponent("shaders/\(profile)/\(tid)/shader_map.tsv"),
            docs.appendingPathComponent("shaders/\(tid)/shader_map.tsv"),
            docs.appendingPathComponent("\(tid).shaders.tar"),
        ] + ["vk/vk_shaders.tsv", "gl/gl_shaders.tsv"].flatMap { t in
            // a game drawn through the GL / Vulkan layer: its library is that table and its MSL
            [docs.appendingPathComponent("shaders/\(profile)/\(tid)/\(t)"), docs.appendingPathComponent("shaders/\(tid)/\(t)")]
        }
        return candidates.contains { fm.fileExists(atPath: $0.path) }
    }

    /// `to`: where the pack is written (default: a temporary file for the share sheet).
    /// `cancellable`: the pack an export writes beside its IPA, stopped by « Annuler l'export » (`ibuilder_export_cancel`).
    static func exportPack(titleID: String, flags: UInt32, to destination: URL? = nil, cancellable: Bool = false) async -> Result<URL, Error> {
        let tid = titleID.uppercased()
        guard isTitleID(tid) else { return .failure(PackError.failed(String(localized: "Échec de l'export du pack de shaders."))) }
        let docsPath = Engine.documents.path
        let prof = cacheProfileDir(flags: flags)
        let outURL = destination ?? FileManager.default.temporaryDirectory.appendingPathComponent("\(tid).shaders.tar")
        return await Task.detached(priority: .userInitiated) {
            var errBuf = [CChar](repeating: 0, count: 512)
            let rc = docsPath.withCString { d in
                tid.withCString { t in
                    prof.withCString { p in
                        outURL.path.withCString { o in
                            cancellable
                                ? ibuilder_export_shader_pack(d, t, p, o, &errBuf, Int32(errBuf.count))
                                : ibuilder_shader_pack_export(d, t, p, o, &errBuf, Int32(errBuf.count))
                        }
                    }
                }
            }
            if rc == 0 {
                return .success(outURL)
            }
            let msg = String(cString: errBuf)
            return .failure(PackError.failed(msg.isEmpty ? String(localized: "Échec de l'export du pack de shaders.") : msg))
        }.value
    }

    static func tryDownloadFromMirror(titleID: String, chain: String, log: @escaping (String) -> Void) async -> Bool {
        guard AppSettings.bool("shader_pack_mirror_enabled", default: false),
              isChainName(chain),
              let rawBase = AppSettings.string("shader_pack_mirror_url")?.trimmingCharacters(in: .whitespacesAndNewlines),
              !rawBase.isEmpty,
              !chain.isEmpty
        else { return false }
        let tid = titleID.uppercased()
        guard isTitleID(tid), let base = URL(string: rawBase.hasSuffix("/") ? rawBase : rawBase + "/") else { return false }
        // https only: an unencrypted mirror could swap the pack on the way (and ATS refuses it anyway)
        guard base.scheme?.lowercased() == "https", base.host?.isEmpty == false else { return false }

        let tarURL = base.appendingPathComponent(chain).appendingPathComponent("\(tid).shaders.tar")
        let shaURL = base.appendingPathComponent(chain).appendingPathComponent("\(tid).shaders.tar.sha256")
        let dest = Engine.documents.appendingPathComponent("\(tid).shaders.tar")
        // The partial file lives in tmp/, never in Documents: a failure or a cancel leaves nothing the library could scan.
        let part = FileManager.default.temporaryDirectory.appendingPathComponent("\(tid).shaders.tar.part")
        if FileManager.default.fileExists(atPath: dest.path) { return true }

        log("shader pack mirror: recherche de \(tid).shaders.tar (\(chain))…")
        let fm = FileManager.default
        var moved = false
        defer { if !moved { try? fm.removeItem(at: part) } }
        do {
            // The SHA-256 file is required and fetched first: a pack nobody can verify is not even downloaded.
            guard let (shaData, shaResp) = try? await URLSession.shared.data(from: shaURL),
                  let shaHttp = shaResp as? HTTPURLResponse, shaHttp.statusCode == 200, shaData.count <= 1024,
                  let expected = String(data: shaData, encoding: .utf8)?
                    .split(whereSeparator: { $0.isWhitespace }).first?
                    .lowercased(),
                  expected.count == 64, expected.utf8.allSatisfy({ ($0 >= 48 && $0 <= 57) || ($0 >= 97 && $0 <= 102) })
            else {
                log("[RED] shader pack mirror: fichier .sha256 absent ou invalide pour \(tid), pack ignoré")
                return false
            }
            try? fm.removeItem(at: part)
            switch try await PackDownload.fetch(tarURL, to: part, limit: maxPackBytes) {
            case .ok: break
            case .missing:
                log("shader pack mirror: aucun pack disponible pour \(tid)")
                return false
            case .tooBig:
                log("[RED] shader pack mirror: pack trop gros pour \(tid), ignoré")
                return false
            }
            let got = try sha256Hex(of: part)
            guard got == expected else {
                log("[RED] shader pack mirror: empreinte SHA-256 invalide pour \(tid)")
                return false
            }
            try? fm.removeItem(at: dest)
            try fm.moveItem(at: part, to: dest)
            moved = true
            log("shader pack mirror: \(tid).shaders.tar téléchargé — installation au stage 3")
            return true
        } catch {
            log("shader pack mirror: téléchargement ignoré (\(error.localizedDescription))")
            return false
        }
    }

    /// One download to a file: `URLSessionDownloadTask` writes to disk in large chunks (no per-byte loop), and the delegate cancels as soon as the bytes written pass
    /// the cap or the answer is not a 200.  The file ends at `to`, or does not exist.
    private final class PackDownload: NSObject, URLSessionDownloadDelegate {
        enum Outcome { case ok, missing, tooBig }
        private let lock = NSLock()
        private let target: URL
        private let limit: Int64
        private var outcome: Outcome = .ok
        private var failure: Error?
        private var cont: CheckedContinuation<Outcome, Error>?
        private var pendingResult: Result<Outcome, Error>?

        private init(target: URL, limit: Int64) { self.target = target; self.limit = limit }

        static func fetch(_ url: URL, to target: URL, limit: Int64) async throws -> Outcome {
            let d = PackDownload(target: target, limit: limit)
            let session = URLSession(configuration: .ephemeral, delegate: d, delegateQueue: nil)
            defer { session.finishTasksAndInvalidate() }
            let task = session.downloadTask(with: url)
            return try await withTaskCancellationHandler {
                try await withCheckedThrowingContinuation { (c: CheckedContinuation<Outcome, Error>) in
                    d.lock.lock()
                    if let result = d.pendingResult {
                        d.pendingResult = nil
                        d.lock.unlock()
                        c.resume(with: result)
                        return
                    }
                    d.cont = c
                    d.lock.unlock()
                    task.resume()
                }
            } onCancel: { task.cancel() }
        }

        private func check(_ t: URLSessionTask, written: Int64, expected: Int64) {
            if let http = t.response as? HTTPURLResponse, http.statusCode != 200 {
                lock.lock(); outcome = .missing; lock.unlock()
                t.cancel()
                return
            }
            if written > limit || expected > limit {
                lock.lock(); outcome = .tooBig; lock.unlock()
                t.cancel()
            }
        }

        func urlSession(_ s: URLSession, downloadTask t: URLSessionDownloadTask, didWriteData _: Int64, totalBytesWritten: Int64, totalBytesExpectedToWrite: Int64) {
            check(t, written: totalBytesWritten, expected: totalBytesExpectedToWrite)
        }

        func urlSession(_ s: URLSession, downloadTask t: URLSessionDownloadTask, didFinishDownloadingTo location: URL) {
            // the system deletes `location` when this returns: the file is moved now
            guard let http = t.response as? HTTPURLResponse, http.statusCode == 200 else {
                lock.lock(); outcome = .missing; lock.unlock()
                return
            }
            let size = ((try? FileManager.default.attributesOfItem(atPath: location.path)[.size]) as? NSNumber)?.int64Value ?? 0
            if size > limit {
                lock.lock(); outcome = .tooBig; lock.unlock()
                return
            }
            do {
                try? FileManager.default.removeItem(at: target)
                try FileManager.default.moveItem(at: location, to: target)
            } catch {
                lock.lock(); failure = error; lock.unlock()
            }
        }

        func urlSession(_ s: URLSession, task t: URLSessionTask, didCompleteWithError error: Error?) {
            lock.lock()
            let curOutcome = outcome
            let curFailure = failure
            let c = cont
            cont = nil
            let result: Result<Outcome, Error>
            if curOutcome != .ok {
                try? FileManager.default.removeItem(at: target)
                result = .success(curOutcome)
            } else if let curFailure {
                result = .failure(curFailure)
            } else if let error {
                result = .failure(error)
            } else {
                result = .success(.ok)
            }
            if c == nil {
                pendingResult = result
            }
            lock.unlock()
            c?.resume(with: result)
        }
    }

    static func sha256Hex(of fileURL: URL) throws -> String {
        let handle = try FileHandle(forReadingFrom: fileURL)
        defer { try? handle.close() }
        var hasher = SHA256()
        while autoreleasepool(invoking: {
            let chunk = handle.readData(ofLength: 1 << 20)
            guard !chunk.isEmpty else { return false }
            hasher.update(data: chunk)
            return true
        }) {}
        return hasher.finalize().map { String(format: "%02x", $0) }.joined()
    }
}
