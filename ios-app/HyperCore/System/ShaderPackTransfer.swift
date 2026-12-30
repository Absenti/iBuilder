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

    static var unfinishedText: String {
        String(localized: "Ce fichier est incomplet : son export a été interrompu. Refais l'export dans iBuilderNX et garde l'app ouverte jusqu'au bout.")
    }

    /// What the optional HTTPS mirror may send. A file the player brings has the wider limit of the NAS sync (`ShaderPackSyncLogic.maxPackBytes`): Pokopia's pack is 10 GB.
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

    /// Writes the pack to `destination` (default: a temporary file for the share sheet), its big files compressed. `progress`: 0 to 1, a few times a second, on any thread.
    /// Below the interface's priority: reading 10 GB at the interface's own made the whole app stutter.
    static func exportPack(titleID: String, flags: UInt32, to destination: URL? = nil, cancel: CancelFlag = CancelFlag(),
                           progress: (@Sendable (Double) -> Void)? = nil) async -> Result<URL, Error> {
        let tid = titleID.uppercased()
        guard isTitleID(tid) else { return .failure(PackError.failed(String(localized: "Échec de l'export du pack de shaders."))) }
        let docsPath = Engine.documents.path
        let prof = cacheProfileDir(flags: flags)
        let outURL = destination ?? FileManager.default.temporaryDirectory.appendingPathComponent("\(tid).shaders.tar")
        return await Task.detached(priority: .utility) {
            let bytes = packBytes(titleID: tid, profile: prof)
            let need = ShaderPackNames.roomToExport(bytes), free = Engine.freeBytes
            if free >= 0, free < need {
                RunJournal.app("pack de shaders \(tid) : pas assez de place (\(byteText(free)) libres, \(byteText(need)) demandés)")
                return .failure(PackError.failed(String(localized: "Place insuffisante : il faut environ \(byteText(need)) libres pour ce pack.")))
            }
            let start = Date()
            RunJournal.app("pack de shaders \(tid) : export de \(byteText(bytes)) commencé")
            var errBuf = [CChar](repeating: 0, count: 512)
            let counters = UnsafeMutablePointer<Int64>.allocate(capacity: 2)
            counters.initialize(repeating: 0, count: 2)
            let timer = DispatchSource.makeTimerSource(queue: .global(qos: .utility))
            timer.schedule(deadline: .now() + 0.3, repeating: 0.3)
            timer.setEventHandler {
                let total = hc_atomic_load_i64(counters + 1)
                if total > 0 { progress?(min(1, Double(hc_atomic_load_i64(counters)) / Double(total))) }
            }
            // the counters are freed once no tick can read them any more
            timer.setCancelHandler { counters.deallocate() }
            timer.resume()
            let rc = cancel.bridgingToCore(partPath: nil, total: 0, progress: nil) { flag in
                ibuilder_shader_pack_share(docsPath, tid, prof, outURL.path, flag, counters, &errBuf, Int32(errBuf.count))
            }
            timer.cancel()
            let secs = Int(Date().timeIntervalSince(start))
            if rc == 0 {
                RunJournal.app("pack de shaders \(tid) : prêt en \(secs) s, \(byteText(SourceStore.liveFileSize(atPath: outURL.path)))")
                return .success(outURL)
            }
            let msg = String(cString: errBuf)
            RunJournal.app("pack de shaders \(tid) : arrêté après \(secs) s (\(rc)) \(msg)")
            if rc == SFTP.cancelled { return .failure(PackError.failed(String(localized: "export annulé"))) }
            return .failure(PackError.failed(msg.isEmpty ? String(localized: "Échec de l'export du pack de shaders.") : msg))
        }.value
    }

    /// Whether the new pack fits beside what is on the disk now (unknown free space: yes, as for the export itself).
    nonisolated static func hasRoomToExport(titleID: String, flags: UInt32) -> Bool {
        let free = Engine.freeBytes
        return free < 0 || free >= ShaderPackNames.roomToExport(packBytes(titleID: titleID.uppercased(), profile: cacheProfileDir(flags: flags)))
    }

    /// The installed library's size, from the folder `exportPack` reads.
    nonisolated private static func packBytes(titleID: String, profile: String) -> Int64 {
        let root = Engine.documents.appendingPathComponent("shaders", isDirectory: true)
        let own = root.appendingPathComponent(profile, isDirectory: true).appendingPathComponent(titleID, isDirectory: true)
        let dir = !profile.isEmpty && FileManager.default.fileExists(atPath: own.path) ? own : root.appendingPathComponent(titleID, isDirectory: true)
        return Storage.size(of: dir)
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

/// « Partager le pack de shaders »: one export at a time for the whole app, that goes on when the game's page is closed, with its progress and « Annuler ».
@MainActor
final class ShaderPackShare: ObservableObject {
    static let shared = ShaderPackShare()

    struct Running: Equatable {
        let titleID: String
        var fraction: Double
    }
    enum Outcome {
        case ready(URL)
        case failed(String)
    }

    @Published private(set) var running: Running?
    /// The last export's result, until the page of its game takes it (`take`).
    @Published private(set) var ended: (titleID: String, outcome: Outcome)?
    private var cancelFlag: CancelFlag?

    private func discardEnded() {
        if case .ready(let oldURL) = ended?.outcome {
            try? FileManager.default.removeItem(at: oldURL)
        }
        ended = nil
    }

    func start(titleID: String, flags: UInt32) {
        guard running == nil else { return }
        let tid = titleID.uppercased()
        let cancel = CancelFlag(), job = LongJob("shader-pack")
        cancelFlag = cancel
        discardEnded()
        running = Running(titleID: tid, fraction: 0)
        Task {
            let r = await ShaderPackTransfer.exportPack(titleID: tid, flags: flags, cancel: cancel) { f in
                Task { @MainActor in
                    guard ShaderPackShare.shared.running?.titleID == tid else { return }
                    ShaderPackShare.shared.running?.fraction = f
                }
            }
            job.end()
            running = nil
            cancelFlag = nil
            switch r {
            case .success(let url):
                if cancel.isSet {
                    try? FileManager.default.removeItem(at: url)
                } else {
                    discardEnded()
                    ended = (tid, .ready(url))
                }
            case .failure(let err): if !cancel.isSet { ended = (tid, .failed(err.localizedDescription)) }
            }
        }
    }

    func cancel() { cancelFlag?.set() }

    func reset() {
        cancelFlag?.set()
        discardEnded()
    }

    func take(titleID: String) -> Outcome? {
        guard let e = ended, e.titleID == titleID.uppercased() else { return nil }
        ended = nil
        return e.outcome
    }
}
