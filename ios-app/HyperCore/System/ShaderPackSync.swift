import Foundation

/// Shader packs shared through the user's NAS (Réglages › Sources › « Synchroniser les packs de shaders sur le NAS », off by default): a pack built on one device is
/// fetched by another one (or after a reinstall) before its stage 3, instead of translating every shader again.
///
/// * **Pull** (`pullBeforeBuild`, before the chain starts): the NAS folder of this device's key is listed, the sidecar read and judged (`ShaderPackSyncLogic.pullDecision`),
///   then the pack is fetched to `tmp/`, its size and SHA-256 checked, and moved to `Documents/<TitleID>.shaders.tar`, where stage 3's `install_shader_packs` validates and
///   unpacks it (the HTTPS mirror's path).  Best effort: the listing and the sidecar have a short time limit, the pack stops when it stalls, and any failure only means the
///   build translates as it would have.
/// * **Push** (`pushAfterBuild`, after a build that ended well): when the local pack is whole and newer than the NAS's, it is exported (`ibuilder_shader_pack_export`) and
///   sent with `UploadStore` (in the background, with its row under « Envois en cours »), then its sidecar.
///
/// The NAS layout and every decision are in `ShaderPackSyncLogic` (tested by scripts/gate-swift-tests.sh).
enum ShaderPackSync {
    /// The listing and the sidecar: answered within this, or the pull is skipped.
    static let quickTimeout: Double = 20
    /// The pack's transfer stops when no byte came for this long.
    static let stallTimeout: Double = 45
    /// NAS uploads stop when no byte has progressed for this long (no hard total duration cap, so slow NAS links finish).
    static let uploadStallTimeout: Double = 60

    // MARK: Where

    /// The NAS chosen for the sync, while it is usable (its key pinned, its secret stored).  Never in an exported game's player (as `AutoSaveSync`).
    @MainActor static func source() -> GameSource? {
        let id = AppSettings.string(ShaderPackSyncLogic.settingKey) ?? ""
        guard !id.isEmpty, !ExportedGame.isPlayer else { return nil }
        return UploadStore.shared.targets.first { $0.id == id && $0.kind == .sftp }
    }

    /// This device's key for a game: nil when the library has no AIR compiler fingerprint (no stage 3) or a name is not safe.
    static func key(titleID: String, chain: String, flags: UInt32) -> ShaderPackSyncLogic.Key? {
        let tid = titleID.uppercased()
        guard ShaderPackNames.isTitleID(tid) else { return nil }
        let docs = Engine.documents.path
        let text = Engine.text { buf, cap in docs.withCString { d in tid.withCString { t in ibuilder_shader_pack_sync_key(d, t, buf, cap) } } }
        guard let k = ShaderPackSyncLogic.parseSyncKey(text) else { return nil }
        return ShaderPackSyncLogic.key(titleID: tid, chain: chain, profile: Engine.cacheDir(word: flags), compilerFP: k.compilerFP, airEmit: k.airEmit)
    }

    /// `Documents/shaders/<cache profile>/<TitleID>`: the only pack the sync reads or sends (never the profile-less one).
    static func packDir(_ key: ShaderPackSyncLogic.Key) -> URL {
        Engine.documents.appendingPathComponent("shaders", isDirectory: true)
            .appendingPathComponent(key.profile, isDirectory: true)
            .appendingPathComponent(key.titleID, isDirectory: true)
    }

    /// The installed pack of the key, as `ShaderPackSyncLogic` reads it (nil: none, or no `pack.txt`).
    static func localSummary(_ key: ShaderPackSyncLogic.Key) -> ShaderPackSyncLogic.PackSummary? {
        let dir = packDir(key)
        let fm = FileManager.default
        guard let txt = try? String(contentsOf: dir.appendingPathComponent("pack.txt"), encoding: .utf8),
              fm.fileExists(atPath: dir.appendingPathComponent("shader_map.tsv").path),
              let names = try? fm.contentsOfDirectory(atPath: dir.path) else { return nil }
        var entries: [(name: String, size: Int64)] = []
        for name in names where !name.hasPrefix(".") {
            let url = dir.appendingPathComponent(name)
            let vals = try? url.resourceValues(forKeys: [.isDirectoryKey, .isRegularFileKey, .fileSizeKey, .isSymbolicLinkKey])
            if vals?.isSymbolicLink == true { continue }
            if vals?.isDirectory == true {
                entries.append((name, folderBytes(url)))
            } else if vals?.isRegularFile == true {
                entries.append((name, Int64(vals?.fileSize ?? 0)))
            }
        }
        return ShaderPackSyncLogic.summary(packTxt: txt, entries: entries)
    }

    private static func folderBytes(_ dir: URL) -> Int64 {
        guard let e = FileManager.default.enumerator(at: dir, includingPropertiesForKeys: [.isRegularFileKey, .fileSizeKey], options: []) else { return 0 }
        var total: Int64 = 0
        for case let url as URL in e {
            let v = try? url.resourceValues(forKeys: [.isRegularFileKey, .fileSizeKey])
            if v?.isRegularFile == true { total += Int64(v?.fileSize ?? 0) }
        }
        return total
    }

    private static func freeBytes() -> Int64? {
        (try? Engine.documents.resourceValues(forKeys: [.volumeAvailableCapacityForImportantUsageKey]))?.volumeAvailableCapacityForImportantUsage
    }

    /// `ibuilder_shader_pack_state`: `ready` when the key's library and map are there (and no tar waits).
    private static func isReady(_ key: ShaderPackSyncLogic.Key) -> Bool {
        let docs = Engine.documents.path
        let word = Engine.text { buf, cap in
            docs.withCString { d in key.titleID.withCString { t in key.profile.withCString { p in key.chain.withCString { c in
                ibuilder_shader_pack_state(d, t, p, c, buf, cap)
            } } } }
        }
        return word == "ready"
    }

    // MARK: The NAS side

    private struct Remote {
        let source: GameSource
        let cfg: SFTPConfig
        let secret: String
        let passphrase: String?
        /// the key's folder, as a path for the core
        let dir: String
    }

    private static func remote(_ src: GameSource, key: ShaderPackSyncLogic.Key) -> Remote? {
        guard let cfg = src.sftp, cfg.isComplete, !cfg.hostKey.isEmpty,
              let secret = SFTPSecrets.get(source: src.id, field: "secret"),
              let dir = ShaderPackSyncLogic.remotePath(base: cfg.folder, parts: ShaderPackSyncLogic.remoteDirComponents(key)) else { return nil }
        return Remote(source: src, cfg: cfg, secret: secret, passphrase: SFTPSecrets.get(source: src.id, field: "passphrase"), dir: dir)
    }

    private enum Listed {
        case files(meta: SFTP.Entry?, pack: SFTP.Entry?)
        /// the key's folder does not exist yet: nothing was ever sent for it
        case empty
        case failed(String)
        case timedOut
    }

    private static func list(_ r: Remote, key: ShaderPackSyncLogic.Key, stop: CancelFlag = CancelFlag()) async -> Listed {
        guard !stop.isSet else { return .failed(SourceError.cancelledText) }
        var cfg = r.cfg
        cfg.folder = r.dir
        let (secret, passphrase) = (r.secret, r.passphrase)
        guard let result = await bounded(quickTimeout, stop: stop, { SFTP.list(cfg, secret: secret, passphrase: passphrase, cancel: stop) }) else {
            return stop.isSet ? .failed(SourceError.cancelledText) : .timedOut
        }
        switch result {
        case .success(let l):
            return .files(meta: l.files.first { $0.rel == ShaderPackSyncLogic.metaFileName(key) },
                          pack: l.files.first { $0.rel == ShaderPackSyncLogic.packFileName(key) })
        case .failure(let e):
            if e.isCancelled || stop.isSet { return .failed(SourceError.cancelledText) }
            let text = e.text
            if text.lowercased().contains("no such file") { return .empty }
            // the servers word a missing folder their own way: when the source's own folder lists, the connection is fine and the key's folder is what is missing
            guard !stop.isSet else { return .failed(SourceError.cancelledText) }
            let base = r.cfg
            guard let probe = await bounded(quickTimeout, stop: stop, { SFTP.listDirs(base, secret: secret, passphrase: passphrase) }) else {
                return stop.isSet ? .failed(SourceError.cancelledText) : .timedOut
            }
            if case .success = probe { return .empty }
            return .failed(text)
        }
    }

    /// Reads the sidecar the listing showed (nil: too big, unreadable, not answered in time).
    private static func fetchMeta(_ r: Remote, entry: SFTP.Entry, stop: CancelFlag = CancelFlag()) async -> ShaderPackSyncLogic.Meta? {
        guard !stop.isSet, entry.size > 0, entry.size <= ShaderPackSyncLogic.maxMetaBytes else { return nil }
        let part = FileManager.default.temporaryDirectory.appendingPathComponent("shader-sync-\(UUID().uuidString).json")
        defer { try? FileManager.default.removeItem(at: part) }
        let cancel = CancelFlag()
        let (cfg, secret, passphrase, path) = (r.cfg, r.secret, r.passphrase, entry.path)
        let timer = DispatchWorkItem { cancel.set() }
        DispatchQueue.global().asyncAfter(deadline: .now() + quickTimeout, execute: timer)
        defer { timer.cancel() }
        let rc = await Task.detached(priority: .userInitiated) {
            cancel.bridgingToCore(partPath: nil, total: 0, progress: { _, _ in
                if stop.isSet { cancel.set() }
            }) { flag in
                if stop.isSet { hc_atomic_store_i32(flag, 1) }
                return SFTP.download(cfg, secret: secret, passphrase: passphrase, remote: path, part: part.path, cancel: flag)
            }
        }.value
        guard rc == 0, !stop.isSet, let data = try? Data(contentsOf: part) else { return nil }
        return ShaderPackSyncLogic.decode(data)
    }

    /// A blocking core call, bounded by both `seconds` and `stop`: nil when it has not answered in time or was cancelled.
    private static func bounded<T>(_ seconds: Double, stop: CancelFlag = CancelFlag(), _ body: @escaping () -> T) async -> T? {
        guard !stop.isSet else { return nil }
        return await withCheckedContinuation { (c: CheckedContinuation<T?, Never>) in
            let once = BoundedOnce(c)
            DispatchQueue.global(qos: .userInitiated).async { once.resume(body()) }
            DispatchQueue.global().asyncAfter(deadline: .now() + seconds) { once.resume(nil) }
            // Poll `stop` briefly so pausing/cancelling a build never waits the full 30 s quickTimeout (C2-G-1.26).
            func watchStop() {
                guard !once.isDone else { return }
                if stop.isSet { once.resume(nil); return }
                DispatchQueue.global().asyncAfter(deadline: .now() + 0.2) { watchStop() }
            }
            DispatchQueue.global().asyncAfter(deadline: .now() + 0.2) { watchStop() }
        }
    }

    // MARK: Pull

    /// Before stage 3: fetches the NAS pack of this game when it is this device's key and newer than what the device has.  True when a pack now waits in Documents.
    /// Never throws, never blocks the build longer than the time limits: every failure is a line of the log, and the build goes on.
    /// `stop`: set when the user stops the build meanwhile (the fetch ends at once, nothing is left in Documents).
    /// `gameChanged`: this build takes another update than the last one did.
    static func pullBeforeBuild(titleID: String, chain: String, flags: UInt32, gameChanged: Bool = false, stop: CancelFlag, log: @escaping (String) -> Void) async -> Bool {
        guard let src = await MainActor.run(body: { source() }), !stop.isSet else { return false }
        // If NAS shader sync is enabled and the user has not explicitly turned `shader_cache_keep` off,
        // retain the CAS translation cache after stage 3 so `pushCasDelta` can upload new digests.
        await MainActor.run {
            if AppSettings.string("shader_cache_keep") == nil {
                AppSettings.set("shader_cache_keep", bool: true)
            }
        }
        // Sync per-game pso_user.tsv & CAS digest deltas first so BootRefill and stage 3 benefit from
        // pipelines discovered on other devices (e.g. iPad -> iPhone) and only missing CAS entries move.
        // C2-C-2.33: bail out immediately on the first unreachable NAS failure instead of waiting 3x30 s.
        let psoReachable = await syncPsoUser(src: src, titleID: titleID, stop: stop, log: log)
        guard psoReachable, !stop.isSet else { return false }
        if !chain.isEmpty {
            let casReachable = await pullCasDelta(src: src, chain: chain, stop: stop, log: log)
            guard casReachable, !stop.isSet else { return false }
        }
        guard !stop.isSet else { return false }
        guard let key = key(titleID: titleID, chain: chain, flags: flags) else {
            log("shader pack NAS: synchronisation ignorée (empreinte du compilateur AIR ou nom de pack indisponible)")
            return false
        }
        let fm = FileManager.default
        let dest = Engine.documents.appendingPathComponent(ShaderPackSyncLogic.packFileName(key))
        if fm.fileExists(atPath: dest.path) { return false }   // a pack already waits for stage 3
        guard let r = remote(src, key: key) else {
            log("shader pack NAS: \(src.name) n'est pas utilisable (clé du serveur ou mot de passe manquant)")
            return false
        }
        // keep `local` intact for `pullDecision` so an identical remote stamp returns `.upToDate` even when build options changed,
        // and pass `wanted` so a stale remote pack with mismatched options is never pulled
        let local = isReady(key) ? localSummary(key) : nil
        let wanted = ShaderPackSyncLogic.optionSettings.mapValues { AppSettings.bool($0, default: false) ? "1" : "0" }
        log("shader pack NAS: recherche de \(ShaderPackSyncLogic.packFileName(key)) sur \(src.name) (\(ShaderPackSyncLogic.modeFolder(key))/\(key.profile)/\(key.chain))…")
        let metaEntry: SFTP.Entry?, packEntry: SFTP.Entry?
        switch await list(r, key: key, stop: stop) {
        case .files(let m, let p): (metaEntry, packEntry) = (m, p)
        case .empty: (metaEntry, packEntry) = (nil, nil)
        case .timedOut:
            log("shader pack NAS: \(src.name) ne répond pas, synchronisation ignorée")
            return false
        case .failed(let why):
            if !stop.isSet { log("shader pack NAS: liste impossible (\(why)), synchronisation ignorée") }
            return false
        }
        var meta: ShaderPackSyncLogic.Meta?
        if let metaEntry { meta = await fetchMeta(r, entry: metaEntry, stop: stop) }
        if metaEntry != nil, meta == nil {
            log("[ORANGE] shader pack NAS: fiche \(ShaderPackSyncLogic.metaFileName(key)) illisible, pack ignoré")
            return false
        }
        let decision = ShaderPackSyncLogic.pullDecision(key: key, local: local, remote: meta, remoteTarSize: packEntry?.size, gameChanged: gameChanged, wanted: wanted)
        switch decision {
        case .pull: break
        case .noRemote:
            log("shader pack NAS: aucun pack pour \(key.titleID) avec ce compilateur et cette chaîne")
            return false
        case .incompatible:
            log("[ORANGE] shader pack NAS: la fiche du pack ne correspond pas à cette app (compilateur, chaîne ou profil), pack ignoré")
            return false
        case .badRemote:
            log("[ORANGE] shader pack NAS: le pack de \(key.titleID) est absent ou incomplet sur \(src.name), ignoré")
            return false
        case .madeOtherwise(let row):
            log("shader pack NAS: le pack de \(src.name) est plus récent mais vient d'autres données du jeu ou d'autres réglages (\(row)), le pack local est gardé")
            return false
        case .upToDate, .keepLocal:
            log("shader pack NAS: le pack local de \(key.titleID) est à jour")
            return false
        }
        guard let meta, let packEntry, !stop.isSet else { return false }
        guard ShaderPackSyncLogic.hasRoom(packBytes: meta.size, free: freeBytes()) else {
            log("[ORANGE] shader pack NAS: pas assez de place pour \(byteText(meta.size)) (et son installation), pack ignoré")
            return false
        }
        let part = fm.temporaryDirectory.appendingPathComponent("shader-sync-\(key.titleID)-\(UUID().uuidString).tar.part")
        defer { try? fm.removeItem(at: part) }
        log("shader pack NAS: téléchargement de \(byteText(meta.size))…")
        let cancel = CancelFlag()
        let watch = StallWatch(limit: stallTimeout)
        let (cfg, secret, passphrase, path, size) = (r.cfg, r.secret, r.passphrase, packEntry.path, meta.size)
        let rc = await Task.detached(priority: .userInitiated) {
            cancel.bridgingToCore(partPath: part.path, total: size, progress: { done, total in
                if stop.isSet || total > ShaderPackSyncLogic.maxPackBytes || done > size || watch.stalled(at: done) { cancel.set() }
            }) { flag in
                SFTP.download(cfg, secret: secret, passphrase: passphrase, remote: path, part: part.path, cancel: flag)
            }
        }.value
        guard rc == 0 else {
            log(stop.isSet ? "shader pack NAS: téléchargement arrêté avec la construction"
                : rc == SFTP.cancelled ? "shader pack NAS: téléchargement interrompu (plus de données depuis \(Int(stallTimeout)) s), la construction continue"
                : "shader pack NAS: téléchargement impossible (\(Engine.lastError())), la construction continue")
            return false
        }
        let got = SourceStore.liveFileSize(atPath: part.path)
        guard got == meta.size, let sha = try? ShaderPackTransfer.sha256Hex(of: part), sha == meta.sha256 else {
            log("[RED] shader pack NAS: taille ou empreinte SHA-256 invalide pour \(key.titleID), pack ignoré")
            return false
        }
        if fm.fileExists(atPath: dest.path) || stop.isSet { return false }
        do {
            try fm.moveItem(at: part, to: dest)
        } catch {
            log("shader pack NAS: pack non déposé (\(error.localizedDescription))")
            return false
        }
        log("shader pack NAS: \(ShaderPackSyncLogic.packFileName(key)) téléchargé depuis \(src.name) — installation au stage 3")
        await MainActor.run { RunJournal.app("shader pack NAS: \(key.titleID) récupéré de \(src.name) (\(meta.shaders) shaders, \(meta.made))") }
        return true
    }

    /// The first answer of `bounded` wins (the call's or the time limit's), the other is dropped.
    private final class BoundedOnce<T>: @unchecked Sendable {
        private let lock = NSLock()
        private var c: CheckedContinuation<T?, Never>?
        init(_ c: CheckedContinuation<T?, Never>) { self.c = c }
        var isDone: Bool { lock.lock(); defer { lock.unlock() }; return c == nil }
        func resume(_ v: T?) {
            lock.lock(); let cc = c; c = nil; lock.unlock()
            cc?.resume(returning: v)
        }
    }

    /// The progress callback's clock: stalled when `done` has not grown for `limit` seconds.
    private final class StallWatch: @unchecked Sendable {
        private let lock = NSLock()
        private let limit: Double
        private var last: Int64 = -1
        private var since = Date()
        init(limit: Double) { self.limit = limit }
        func stalled(at done: Int64) -> Bool {
            lock.lock(); defer { lock.unlock() }
            if done != last { last = done; since = Date(); return false }
            return Date().timeIntervalSince(since) > limit
        }
    }

    /// Runs `ibuilder_sftp_upload` with a stall watchdog on sent bytes (`prog[0]`): never caps total transfer duration on slow NAS links,
    /// while still cancelling stalled connections after `stallLimit` seconds with no progress.
    private static func uploadWithStallWatch(_ cfg: SFTPConfig, secret: String, passphrase: String?,
                                             local: String, remote: String, stallLimit: Double = uploadStallTimeout) async -> Int32 {
        await Task.detached(priority: .utility) {
            let stop = CancelFlag()
            let watcherGroup = DispatchGroup()
            let flag = UnsafeMutablePointer<Int32>.allocate(capacity: 1)
            flag.initialize(to: 0)
            let prog = UnsafeMutablePointer<Int64>.allocate(capacity: 2)
            prog.initialize(repeating: 0, count: 2)
            defer {
                stop.set()
                watcherGroup.wait()
                flag.deallocate()
                prog.deallocate()
            }
            let watch = StallWatch(limit: stallLimit)
            watcherGroup.enter()
            let watcher = Thread {
                defer { watcherGroup.leave() }
                while !stop.isSet {
                    if watch.stalled(at: hc_atomic_load_i64(prog)) {
                        hc_atomic_store_i32(flag, 1)
                        break
                    }
                    for _ in 0..<5 {
                        if stop.isSet { break }
                        Thread.sleep(forTimeInterval: 0.05)
                    }
                }
            }
            watcher.start()
            return SFTPUpload.send(cfg, secret: secret, passphrase: passphrase,
                                   local: local, remote: remote, cancel: flag, progress: prog)
        }.value
    }

    // MARK: Push

    @MainActor private static var inFlight: Set<String> = []

    /// After a build that ended well: sends the game's pack to the NAS when it is whole and newer than the NAS's.  Background; a failure is a line of the journal.
    @MainActor static func pushAfterBuild(titleID: String, chain: String, flags: UInt32) {
        guard let src = source(), !chain.isEmpty else { return }
        let tid = titleID.uppercased()
        guard ShaderPackNames.isTitleID(tid), !inFlight.contains(tid) else { return }
        inFlight.insert(tid)
        let sourceId = src.id
        Task.detached(priority: .utility) {
            await syncPsoUser(src: src, titleID: tid) { line in
                Task { @MainActor in RunJournal.app(line) }
            }
            await pushCasDelta(src: src, chain: chain) { line in
                Task { @MainActor in RunJournal.app(line) }
            }
            let prepared = await preparePush(src: src, titleID: tid, chain: chain, flags: flags)
            await MainActor.run {
                guard let p = prepared else { inFlight.remove(tid); return }
                let cleanup: @MainActor () -> Void = {
                    try? FileManager.default.removeItem(at: p.folder)
                    inFlight.remove(tid)
                }
                guard UploadStore.shared.targets.contains(where: { $0.id == sourceId }) else { cleanup(); return }
                let title = String(localized: "Pack de shaders \(tid)")
                UploadStore.shared.upload(file: p.tar, kind: .shaders, title: title, components: p.tarComponents, to: sourceId) { ok in
                    guard ok, UploadStore.shared.targets.contains(where: { $0.id == sourceId }) else { cleanup(); return }
                    // the sidecar goes last: until it is there, the NAS's old one does not describe the new pack, and a fetch refuses it (size, SHA-256)
                    UploadStore.shared.upload(file: p.meta, kind: .shaders, title: title, components: p.metaComponents, to: sourceId) { ok in
                        RunJournal.app(ok ? "shader pack NAS: \(tid) envoyé (\(p.shaders) shaders)" : "shader pack NAS: fiche de \(tid) non envoyée")
                        cleanup()
                    }
                    if !UploadStore.shared.isRunning(file: p.meta, kind: .shaders) { cleanup() }
                }
                if !UploadStore.shared.isRunning(file: p.tar, kind: .shaders) { cleanup() }
            }
        }
    }

    private struct PreparedPush {
        let folder: URL
        let tar: URL
        let meta: URL
        let tarComponents: [String]
        let metaComponents: [String]
        let shaders: Int
    }

    private static func preparePush(src: GameSource, titleID: String, chain: String, flags: UInt32) async -> PreparedPush? {
        func note(_ s: String) async { await MainActor.run { RunJournal.app("shader pack NAS: " + s) } }
        guard let key = key(titleID: titleID, chain: chain, flags: flags) else { return nil }
        guard isReady(key), let local = localSummary(key) else { return nil }
        guard ShaderPackSyncLogic.pushDecision(key: key, local: local, remote: nil) == .push else { return nil }
        guard local.bytes <= ShaderPackSyncLogic.maxPackBytes else {
            await note("\(titleID) non envoyé : pack de \(byteText(local.bytes)), plus que la limite")
            return nil
        }
        guard let r = remote(src, key: key) else { return nil }
        var remoteMeta: ShaderPackSyncLogic.Meta?
        switch await list(r, key: key) {
        case .files(let m, _):
            if let m { remoteMeta = await fetchMeta(r, entry: m) }
        case .empty: remoteMeta = nil
        case .timedOut:
            await note("\(src.name) ne répond pas, \(titleID) non envoyé")
            return nil
        case .failed(let why):
            await note("liste impossible (\(why)), \(titleID) non envoyé")
            return nil
        }
        switch ShaderPackSyncLogic.pushDecision(key: key, local: local, remote: remoteMeta) {
        case .push: break
        case .upToDate, .notShareable: return nil
        case .remoteNewer:
            await note("\(titleID) non envoyé : \(src.name) a un pack plus récent")
            return nil
        }
        if let free = freeBytes(), free > 0, local.bytes + ShaderPackSyncLogic.freeMargin > free {
            await note("\(titleID) non envoyé : pas assez de place pour l'archive (\(byteText(local.bytes)))")
            return nil
        }
        let fm = FileManager.default
        let folder = fm.temporaryDirectory.appendingPathComponent("shader-sync-\(UUID().uuidString)", isDirectory: true)
        do { try fm.createDirectory(at: folder, withIntermediateDirectories: true) } catch { return nil }
        var keep = false
        defer { if !keep { try? fm.removeItem(at: folder) } }
        let tar = folder.appendingPathComponent(ShaderPackSyncLogic.packFileName(key))
        var errBuf = [CChar](repeating: 0, count: 512)
        let docs = Engine.documents.path
        let rc = docs.withCString { d in key.titleID.withCString { t in key.profile.withCString { p in tar.path.withCString { o in
            ibuilder_shader_pack_export(d, t, p, o, &errBuf, Int32(errBuf.count))
        } } } }
        guard rc == 0 else {
            await note("export de \(titleID) impossible (\(String(cString: errBuf)))")
            return nil
        }
        // the pack may have changed while it was archived (a top-up): what is sent is described by what was read, or not sent
        guard localSummary(key) == local else { return nil }
        let size = SourceStore.liveFileSize(atPath: tar.path)
        guard size > 0, size <= ShaderPackSyncLogic.maxPackBytes, let sha = try? ShaderPackTransfer.sha256Hex(of: tar) else { return nil }
        let meta = ShaderPackSyncLogic.meta(for: key, summary: local, tarSize: size, sha256: sha)
        let metaURL = folder.appendingPathComponent(ShaderPackSyncLogic.metaFileName(key))
        do { try ShaderPackSyncLogic.encode(meta).write(to: metaURL, options: .atomic) } catch { return nil }
        let dir = ShaderPackSyncLogic.remoteDirComponents(key)
        keep = true
        return PreparedPush(folder: folder, tar: tar, meta: metaURL, tarComponents: dir + [ShaderPackSyncLogic.packFileName(key)],
                            metaComponents: dir + [ShaderPackSyncLogic.metaFileName(key)], shaders: local.shaders)
    }

    // MARK: - 6a: Differential CAS digest sync & multi-device pso_user.tsv merge

    private enum RemoteDirList {
        case files([SFTP.Entry])
        /// Folder does not exist yet on the NAS (verified by probing the source root).
        case empty
        case failed(String)
        case timedOut
    }

    /// Distinguishes a genuinely missing remote subfolder from a network/auth/timeout error so callers
    /// never treat a read failure as "remote file absent" and overwrite NAS data.
    private static func listRemoteDir(cfgBase: SFTPConfig, remoteDir: String, secret: String, passphrase: String?, stop: CancelFlag = CancelFlag()) async -> RemoteDirList {
        guard !stop.isSet else { return .failed(SourceError.cancelledText) }
        var listCfg = cfgBase
        listCfg.folder = remoteDir
        guard let result = await bounded(quickTimeout, stop: stop, { SFTP.list(listCfg, secret: secret, passphrase: passphrase, cancel: stop) }) else {
            return stop.isSet ? .failed(SourceError.cancelledText) : .timedOut
        }
        switch result {
        case .success(let listing):
            return .files(listing.files)
        case .failure(let err):
            if err.isCancelled || stop.isSet { return .failed(SourceError.cancelledText) }
            let text = err.text
            if text.lowercased().contains("no such file") { return .empty }
            guard !stop.isSet else { return .failed(SourceError.cancelledText) }
            guard let probe = await bounded(quickTimeout, stop: stop, { SFTP.listDirs(cfgBase, secret: secret, passphrase: passphrase) }) else {
                return stop.isSet ? .failed(SourceError.cancelledText) : .timedOut
            }
            if case .success = probe { return .empty }
            return .failed(text)
        }
    }

    /// Small dedicated lock for `cas-<chain>.applied-deltas.txt` (never uses `CasAccess`, which is held during builds; C2-G-1.26).
    private static let appliedDeltasLock = NSLock()

    private static func appliedDeltasURL(chain: String) -> URL {
        Engine.documents
            .appendingPathComponent("shadercache", isDirectory: true)
            .appendingPathComponent("cas-\(chain).applied-deltas.txt")
    }

    private static func readAppliedDeltas(chain: String) -> Set<String> {
        appliedDeltasLock.lock()
        defer { appliedDeltasLock.unlock() }
        return ShaderDeltaSyncLogic.parseAppliedDeltas((try? String(contentsOf: appliedDeltasURL(chain: chain), encoding: .utf8)) ?? "")
    }

    private static func recordAppliedDeltas(chain: String, adding signatures: Set<String>) {
        guard !signatures.isEmpty else { return }
        appliedDeltasLock.lock()
        defer { appliedDeltasLock.unlock() }
        let casDir = Engine.documents.appendingPathComponent("shadercache", isDirectory: true)
        let url = appliedDeltasURL(chain: chain)
        var current = ShaderDeltaSyncLogic.parseAppliedDeltas((try? String(contentsOf: url, encoding: .utf8)) ?? "")
        current.formUnion(signatures)
        try? FileManager.default.createDirectory(at: casDir, withIntermediateDirectories: true)
        try? Data(ShaderDeltaSyncLogic.formatAppliedDeltas(current).utf8).write(to: url, options: .atomic)
    }

    /// Merges `Documents/games/<TitleID>/pso_user.tsv` with the NAS copy (`ShaderPacks/pso/<TitleID>/pso_user.tsv`).
    /// Newly seen pipelines from another device (e.g. iPad) are merged locally so `BootRefill` and `prepare.rs` warm them.
    /// Returns `false` when the NAS was unreachable or timed out so `pullBeforeBuild` can bail out early (C2-C-2.33).
    @discardableResult
    static func syncPsoUser(src: GameSource, titleID: String, stop: CancelFlag = CancelFlag(), log: @escaping (String) -> Void) async -> Bool {
        guard !stop.isSet else { return false }
        guard let cfgBase = src.sftp, cfgBase.isComplete, !cfgBase.hostKey.isEmpty,
              let secret = SFTPSecrets.get(source: src.id, field: "secret"),
              let comps = ShaderDeltaSyncLogic.psoRemoteDirComponents(titleID: titleID),
              let remoteDir = ShaderPackSyncLogic.remotePath(base: cfgBase.folder, parts: comps),
              let remoteFile = ShaderPackSyncLogic.remotePath(base: cfgBase.folder, parts: comps + ["pso_user.tsv"]) else { return true }
        let passphrase = SFTPSecrets.get(source: src.id, field: "passphrase")
        let tid = titleID.uppercased()
        let localURL = Engine.gameDir(tid).appendingPathComponent("pso_user.tsv")
        let localText = (try? String(contentsOf: localURL, encoding: .utf8)) ?? ""

        // Pull remote pso_user.tsv if present on the NAS; abort on any read error to avoid clobbering NAS data.
        var remoteText = ""
        let tmp = FileManager.default.temporaryDirectory.appendingPathComponent("shader-sync-pso-sync-\(tid)-\(UUID().uuidString).tsv")
        defer { try? FileManager.default.removeItem(at: tmp) }
        switch await listRemoteDir(cfgBase: cfgBase, remoteDir: remoteDir, secret: secret, passphrase: passphrase, stop: stop) {
        case .files(let files):
            if let entry = files.first(where: { $0.rel == "pso_user.tsv" }) {
                guard entry.size > 0, entry.size <= Int64(ShaderDeltaSyncLogic.maxPsoBytes) else {
                    log("pso_user NAS: fichier distant hors limites pour \(tid), synchronisation ignorée")
                    return true
                }
                let cancel = CancelFlag()
                let timer = DispatchWorkItem { cancel.set() }
                DispatchQueue.global().asyncAfter(deadline: .now() + quickTimeout, execute: timer)
                defer { timer.cancel() }
                let rc = await Task.detached(priority: .utility) {
                    cancel.bridgingToCore(partPath: nil, total: entry.size, progress: { _, _ in
                        if stop.isSet { cancel.set() }
                    }) { flag in
                        if stop.isSet { hc_atomic_store_i32(flag, 1) }
                        return SFTP.download(cfgBase, secret: secret, passphrase: passphrase, remote: entry.path, part: tmp.path, cancel: flag)
                    }
                }.value
                guard rc == 0, !stop.isSet, let text = try? String(contentsOf: tmp, encoding: .utf8) else {
                    if !stop.isSet { log("pso_user NAS: lecture impossible sur \(src.name) pour \(tid), écriture annulée") }
                    return false
                }
                remoteText = text
            }
        case .empty:
            remoteText = ""
        case .timedOut:
            log("pso_user NAS: \(src.name) ne répond pas pour \(tid), synchronisation ignorée")
            return false
        case .failed(let why):
            if !stop.isSet { log("pso_user NAS: liste impossible (\(why)) pour \(tid), synchronisation ignorée") }
            return false
        }

        let merged = ShaderDeltaSyncLogic.mergePsoUser(localText: localText, remoteText: remoteText)
        if merged.changedLocal {
            try? FileManager.default.createDirectory(at: localURL.deletingLastPathComponent(), withIntermediateDirectories: true)
            try? Data(merged.mergedText.utf8).write(to: localURL, options: .atomic)
            log("pso_user NAS: \(merged.addedFromRemote) pipeline(s) fusionné(s) depuis \(src.name) pour \(tid) (total \(merged.totalRows))")
        }
        if merged.remoteMissingLocalRows, !merged.mergedText.isEmpty, !stop.isSet {
            let outTmp = FileManager.default.temporaryDirectory.appendingPathComponent("shader-sync-pso-push-\(tid)-\(UUID().uuidString).tsv")
            defer { try? FileManager.default.removeItem(at: outTmp) }
            if (try? Data(merged.mergedText.utf8).write(to: outTmp, options: .atomic)) != nil {
                let cancel = CancelFlag()
                let timer = DispatchWorkItem { cancel.set() }
                DispatchQueue.global().asyncAfter(deadline: .now() + quickTimeout, execute: timer)
                defer { timer.cancel() }
                let rc = await Task.detached(priority: .utility) {
                    cancel.bridgingToCore(partPath: nil, total: Int64(merged.mergedText.utf8.count), progress: { _, _ in
                        if stop.isSet { cancel.set() }
                    }) { flag in
                        if stop.isSet { hc_atomic_store_i32(flag, 1) }
                        return SFTP.upload(cfgBase, secret: secret, passphrase: passphrase, local: outTmp.path, remote: remoteFile, cancel: flag)
                    }
                }.value
                if rc == 0 {
                    log("pso_user NAS: \(merged.totalRows) pipeline(s) envoyé(s) sur \(src.name) pour \(tid)")
                }
            }
        }
        return true
    }

    /// Pulls any unapplied CAS delta packs (`delta-*.pack`) from `ShaderPacks/cas/<chain>/` and appends missing digests locally.
    /// Returns `false` when the NAS was unreachable or cancelled so `pullBeforeBuild` can bail out early (C2-C-2.33).
    @discardableResult
    static func pullCasDelta(src: GameSource, chain: String, stop: CancelFlag, log: @escaping (String) -> Void) async -> Bool {
        guard !stop.isSet else { return false }
        guard let cfgBase = src.sftp, cfgBase.isComplete, !cfgBase.hostKey.isEmpty,
              let secret = SFTPSecrets.get(source: src.id, field: "secret"),
              let comps = ShaderDeltaSyncLogic.casRemoteDirComponents(chain: chain),
              let remoteDir = ShaderPackSyncLogic.remotePath(base: cfgBase.folder, parts: comps) else { return true }
        let passphrase = SFTPSecrets.get(source: src.id, field: "passphrase")
        let files: [SFTP.Entry]
        switch await listRemoteDir(cfgBase: cfgBase, remoteDir: remoteDir, secret: secret, passphrase: passphrase, stop: stop) {
        case .files(let f): files = f
        case .empty: return true
        case .timedOut, .failed: return false
        }
        let listed = files.filter { $0.rel.hasPrefix("delta-") && $0.rel.hasSuffix(".pack") && $0.size > 0 }
        let deltas = listed.filter { $0.size <= ShaderDeltaSyncLogic.maxDeltaBytes }
        // sent whole by an app from before the split in parts: its shaders are in digests.txt, so nothing sends them again while both files are there
        for big in listed where big.size > ShaderDeltaSyncLogic.maxDeltaBytes {
            log("[ORANGE] CAS delta NAS: \(big.rel) ignoré (\(byteText(big.size)), plus que la limite) : supprime-le avec digests.txt sur \(src.name) pour qu'il soit renvoyé en plusieurs fichiers")
        }
        guard !deltas.isEmpty else { return true }

        let casDir = Engine.documents.appendingPathComponent("shadercache", isDirectory: true)
        let packURL = casDir.appendingPathComponent("cas-\(chain).pack")
        let idxURL = casDir.appendingPathComponent("cas-\(chain).idx")
        let hasExistingPack = FileManager.default.fileExists(atPath: packURL.path)
        let applied: Set<String> = hasExistingPack ? readAppliedDeltas(chain: chain) : []
        var newlyApplied = Set<String>()

        var totalImported = 0
        for entry in deltas.sorted(by: { $0.rel < $1.rel }) {
            if stop.isSet { break }
            let sig = ShaderDeltaSyncLogic.deltaSignature(name: entry.rel, size: entry.size)
            if applied.contains(sig) || newlyApplied.contains(sig) { continue }
            // the fetched file, then its shaders added to the cache
            guard ShaderPackSyncLogic.hasRoom(packBytes: entry.size, free: freeBytes()) else {
                log("CAS delta NAS: \(entry.rel) ignoré (pas assez de place pour \(byteText(entry.size)))")
                continue
            }
            let part = FileManager.default.temporaryDirectory.appendingPathComponent("shader-sync-cas-delta-\(UUID().uuidString).pack")
            defer { try? FileManager.default.removeItem(at: part) }
            let cancel = CancelFlag()
            let watch = StallWatch(limit: stallTimeout)
            let rc = await Task.detached(priority: .utility) {
                cancel.bridgingToCore(partPath: part.path, total: entry.size, progress: { done, _ in
                    if stop.isSet || watch.stalled(at: done) { cancel.set() }
                }) { flag in
                    if stop.isSet { hc_atomic_store_i32(flag, 1) }
                    return SFTP.download(cfgBase, secret: secret, passphrase: passphrase, remote: entry.path, part: part.path, cancel: flag)
                }
            }.value
            guard rc == 0 else {
                if !stop.isSet { log("CAS delta NAS: \(entry.rel) non téléchargé, repris au prochain build") }
                continue
            }
            // the pack is written: not while a push of an earlier build reads it (G-2.8)
            await ShaderDeltaSyncLogic.CasAccess.shared.acquire()
            let imported = try? ShaderDeltaSyncLogic.importCasDelta(deltaURL: part, packURL: packURL, idxURL: idxURL)
            await ShaderDeltaSyncLogic.CasAccess.shared.release()
            if let res = imported {
                totalImported += res.imported
                newlyApplied.insert(sig)
            } else {
                log("CAS delta NAS: \(entry.rel) ignoré (fichier illisible ou écriture impossible)")
            }
        }
        recordAppliedDeltas(chain: chain, adding: newlyApplied)
        if totalImported > 0 {
            log("CAS delta NAS: \(totalImported) nouveau(x) shader(s) importé(s) dans cas-\(chain).pack")
        }
        return true
    }

    /// Serializes `pushCasDelta` per shader chain so back-to-back queued builds on the same chain
    /// never concurrently upload duplicate deltas or race on `cas-<chain>.applied-deltas.txt` and remote `digests.txt`.
    private actor CasPushGate {
        static let shared = CasPushGate()
        private var held: Set<String> = []
        private var waiters: [String: [CheckedContinuation<Void, Never>]] = [:]

        func acquire(chain: String) async {
            if !held.contains(chain) {
                held.insert(chain)
                return
            }
            await withCheckedContinuation { continuation in
                waiters[chain, default: []].append(continuation)
            }
        }

        func release(chain: String) {
            if var queue = waiters[chain], !queue.isEmpty {
                let next = queue.removeFirst()
                if queue.isEmpty {
                    waiters.removeValue(forKey: chain)
                } else {
                    waiters[chain] = queue
                }
                next.resume()
            } else {
                held.remove(chain)
            }
        }
    }

    /// Exports only CAS digests missing from `ShaderPacks/cas/<chain>/digests.txt` into `delta-<stamp>.pack` files a device can fetch and uploads them.
    static func pushCasDelta(src: GameSource, chain: String, log: @escaping (String) -> Void) async {
        guard !chain.isEmpty else { return }
        await CasPushGate.shared.acquire(chain: chain)
        await pushCasDeltaLocked(src: src, chain: chain, log: log)
        await CasPushGate.shared.release(chain: chain)
    }

    private static func pushCasDeltaLocked(src: GameSource, chain: String, log: @escaping (String) -> Void) async {
        guard let cfgBase = src.sftp, cfgBase.isComplete, !cfgBase.hostKey.isEmpty,
              let secret = SFTPSecrets.get(source: src.id, field: "secret"),
              let comps = ShaderDeltaSyncLogic.casRemoteDirComponents(chain: chain),
              let remoteDir = ShaderPackSyncLogic.remotePath(base: cfgBase.folder, parts: comps),
              let remoteManifest = ShaderPackSyncLogic.remotePath(base: cfgBase.folder, parts: comps + ["digests.txt"]) else { return }
        let passphrase = SFTPSecrets.get(source: src.id, field: "passphrase")
        let casDir = Engine.documents.appendingPathComponent("shadercache", isDirectory: true)
        let packURL = casDir.appendingPathComponent("cas-\(chain).pack")
        let idxURL = casDir.appendingPathComponent("cas-\(chain).idx")
        guard let idxData = try? Data(contentsOf: idxURL),
              let localEntries = ShaderDeltaSyncLogic.parseIndexLog(idxData),
              !localEntries.isEmpty else {
            let keepOn = await MainActor.run { AppSettings.bool("shader_cache_keep", default: false) }
            if !keepOn {
                log("CAS delta NAS: envoi ignoré (« Garder le cache de traduction » est désactivé)")
            }
            return
        }

        var remoteDigests: Set<String> = []
        switch await listRemoteDir(cfgBase: cfgBase, remoteDir: remoteDir, secret: secret, passphrase: passphrase) {
        case .files(let files):
            if let manifestEntry = files.first(where: { $0.rel == "digests.txt" }) {
                guard manifestEntry.size > 0, manifestEntry.size <= 16 * 1024 * 1024 else {
                    log("CAS delta NAS: digests.txt distant hors limites sur \(src.name), envoi annulé")
                    return
                }
                let tmpM = FileManager.default.temporaryDirectory.appendingPathComponent("shader-sync-cas-digests-\(UUID().uuidString).txt")
                defer { try? FileManager.default.removeItem(at: tmpM) }
                let cancel = CancelFlag()
                let timer = DispatchWorkItem { cancel.set() }
                DispatchQueue.global().asyncAfter(deadline: .now() + quickTimeout, execute: timer)
                defer { timer.cancel() }
                let rc = await Task.detached(priority: .utility) {
                    cancel.bridgingToCore(partPath: nil, total: manifestEntry.size, progress: nil) { flag in
                        SFTP.download(cfgBase, secret: secret, passphrase: passphrase, remote: manifestEntry.path, part: tmpM.path, cancel: flag)
                    }
                }.value
                guard rc == 0, let text = try? String(contentsOf: tmpM, encoding: .utf8) else {
                    log("CAS delta NAS: lecture de digests.txt impossible sur \(src.name), envoi annulé")
                    return
                }
                remoteDigests = ShaderDeltaSyncLogic.parseDigestManifest(text)
            }
        case .empty:
            remoteDigests = []
        case .timedOut:
            log("CAS delta NAS: \(src.name) ne répond pas, envoi annulé")
            return
        case .failed(let why):
            log("CAS delta NAS: liste impossible (\(why)), envoi annulé")
            return
        }

        let localDigests = Set(localEntries.keys)
        let missing = ShaderDeltaSyncLogic.missingOnRemote(local: localDigests, remote: remoteDigests)
        guard !missing.isEmpty else { return }

        // one delta file at a time, each below what a device fetches; the digests are announced after each, so what a cut push had sent is not sent again
        var left = missing.reduce(Int64(0)) { $0 + Int64(min(localEntries[$1]?.totalLen ?? 0, ShaderDeltaSyncLogic.maxRecordPayloadBytes)) }
        var sent = remoteDigests
        var (count, bytes, parts) = (0, Int64(0), 0)
        var more = true
        while more {
            let need = min(left, ShaderDeltaSyncLogic.maxDeltaBytes)
            if let free = freeBytes(), free > 0, need + ShaderPackSyncLogic.freeMargin > free {
                log("CAS delta NAS: pas assez de place pour préparer l'envoi (\(byteText(need))), \(sent.isDisjoint(with: missing) ? "rien n'est envoyé" : "la suite partira au prochain build")")
                break
            }
            let stamp = Int64(Date().timeIntervalSince1970)
            let deltaName = "delta-\(stamp)-\(UUID().uuidString.prefix(6)).pack"
            guard let remoteDelta = ShaderPackSyncLogic.remotePath(base: cfgBase.folder, parts: comps + [deltaName]) else { return }
            // the local copies carry TempSweepLogic's `shader-sync-` prefix (a sync killed mid-way leaves them to the launch sweep); the NAS name stays `delta-*.pack`
            let deltaTmp = FileManager.default.temporaryDirectory.appendingPathComponent("shader-sync-\(deltaName)")
            let manifestTmp = FileManager.default.temporaryDirectory.appendingPathComponent("shader-sync-digests-\(stamp)-\(UUID().uuidString.prefix(6)).txt")
            defer {
                try? FileManager.default.removeItem(at: deltaTmp)
                try? FileManager.default.removeItem(at: manifestTmp)
            }
            // read while nothing writes it: this push runs detached and the next build's pull or stage 3 may start meanwhile (G-2.8)
            await ShaderDeltaSyncLogic.CasAccess.shared.acquire()
            let exported = try? ShaderDeltaSyncLogic.exportCasDelta(packURL: packURL, idxURL: idxURL, excludeDigests: sent, deltaOutURL: deltaTmp)
            await ShaderDeltaSyncLogic.CasAccess.shared.release()
            guard let exp = exported, exp.exported > 0 else { break }

            let rcDelta = await uploadWithStallWatch(cfgBase, secret: secret, passphrase: passphrase,
                                                     local: deltaTmp.path, remote: remoteDelta)
            guard rcDelta == 0 else {
                log(rcDelta == SFTP.cancelled ? "CAS delta NAS: envoi interrompu (plus de progression depuis \(Int(uploadStallTimeout)) s)"
                    : "CAS delta NAS: envoi impossible (code \(rcDelta))")
                break
            }

            // Remember our own uploaded delta under the dedicated lock so `pullCasDelta` cannot race it (C2-G-1.26).
            recordAppliedDeltas(chain: chain, adding: [ShaderDeltaSyncLogic.deltaSignature(name: deltaName, size: exp.bytes)])

            // only what the delta really holds: an entry the export left out (unreadable, out of bounds) must be offered again next time
            let announced = sent.union(exp.digests)
            guard (try? Data(ShaderDeltaSyncLogic.formatDigestManifest(announced).utf8).write(to: manifestTmp, options: .atomic)) != nil else { break }
            let rcM = await uploadWithStallWatch(cfgBase, secret: secret, passphrase: passphrase,
                                                 local: manifestTmp.path, remote: remoteManifest)
            guard rcM == 0 else {
                log(rcM == SFTP.cancelled ? "CAS delta NAS: envoi du manifeste interrompu (plus de progression depuis \(Int(uploadStallTimeout)) s)"
                    : "CAS delta NAS: envoi du manifeste impossible (code \(rcM))")
                break
            }
            sent = announced
            left -= exp.bytes
            count += exp.exported
            bytes += exp.bytes
            parts += 1
            more = exp.more
        }
        if count > 0 {
            log("CAS delta NAS: \(count) nouveau(x) shader(s) envoyé(s) (\(byteText(bytes)) en \(parts) fichier(s), \(localEntries.count - missing.count) déjà présents)")
        }
    }
}
