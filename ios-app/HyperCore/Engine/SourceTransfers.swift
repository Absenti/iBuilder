import Foundation
import SwiftUI
import Darwin

// MARK: - Sending a file to a source (NAS over SFTP, or a Files folder)

/// What the reference app's `Nas.Upload` does, for the two sources that can be written to:
///
/// * a NAS over SFTP: the bytes go to `<name>.<installation>.part` on the server, renamed once they are all there (the old file stays until then); a part left by a cut
///   connection is continued; a read-only folder, a full disk and a cancel each have their own words (`ibuilder_sftp_upload`, crates/ibuilder-sftp);
/// * a folder chosen in the Files app (iCloud Drive, a mounted share...): a copy with progress through its security-scoped bookmark, written to `<name>.part`
///   then renamed, with the permission and the space errors named.
///
/// What goes where, under the source's folder: an exported app → `Exports/<name>`; a game file → `<name>` (it is then listed as a game of that source, so another
/// iPhone can download it); a save backup → `SaveBackups/<Game> [<title id>]/<date> <origin>.zip`.  `Exports` and `SaveBackups` are the folders the listing
/// already leaves out.  A LAN (HyperForge) server only serves: it is never offered.
///
/// **Never sent**: `prod.keys`, `title.keys`, a `.p12` / `.pfx` / `.pem` / `.key` certificate, a `.mobileprovision` (refused by name here and again in the Rust core).
///
/// # The API for a list of exported apps (or any other place)
///
///     SendToSourceMenu(file: ipaURL, kind: .export)                      // a menu of the sources; progress and « Annuler » replace it while it runs
///     SendToSourceMenu(file: url, kind: .game) { Label("Envoyer", systemImage: "icloud.and.arrow.up") }     // your own label
///     UploadStore.shared.upload(file: url, kind: .export, to: sourceId)  // from code
///     UploadStore.shared.targets                                         // the sources that can receive a file
///     UploadStore.shared.isRunning(file: url, kind: .export)            // for your own row
enum UploadKind: String {
    /// `shaders`: a shader pack and its sidecar, sent by the NAS sync (`ShaderPackSync`) under `ShaderPacks/…`
    case export, game, save, shaders

    var word: String {
        switch self {
        case .export: String(localized: "l'export")
        case .game: String(localized: "le jeu")
        case .save: String(localized: "la sauvegarde")
        case .shaders: String(localized: "le pack de shaders")
        }
    }
}

enum UploadGuard {
    /// The name of a file that holds a secret of the user and is never sent, else nil.
    static func refusal(for url: URL) -> String? {
        let n = url.lastPathComponent.lowercased()
        if ["prod.keys", "title.keys", "dev.keys"].contains(n) { return n }
        for e in [".p12", ".pfx", ".pem", ".key", ".mobileprovision"] where n.hasSuffix(e) { return n }
        return nil
    }
}

struct UploadJob: Identifiable, Equatable {
    var id: String
    var key: String
    var title: String
    var sourceName: String
    var state: DownloadState
}

struct UploadResult: Identifiable, Equatable {
    var id: String { key + "|" + text }
    var key: String
    var ok: Bool
    var text: String
    var date: Date = Date()
}

@MainActor
final class UploadStore: ObservableObject {
    static let shared = UploadStore()

    @Published private(set) var jobs: [String: UploadJob] = [:]
    @Published var last: UploadResult?
    private var cancels: [String: CancelFlag] = [:]
    private var speedTrackers: [String: DownloadSpeedTracker] = [:]

    /// The sources a file can be sent to: a NAS whose key is pinned and whose secret is stored, and a Files folder with its bookmark.
    var targets: [GameSource] {
        SourceStore.shared.sources.filter { s in
            switch s.kind {
            case .sftp: return s.sftp?.isComplete == true && s.sftp?.hostKey.isEmpty == false && SFTPSecrets.hasSecret(source: s.id)
            case .folder: return s.bookmark != nil
            case .lan: return false
            }
        }
    }

    static func key(file: URL, kind: UploadKind) -> String { kind.rawValue + "|" + file.path }

    func isRunning(file: URL, kind: UploadKind) -> Bool { !running(Self.key(file: file, kind: kind)).isEmpty }
    func running(_ key: String) -> [UploadJob] { jobs.values.filter { $0.key == key } }
    func cancel(jobId: String) { cancels[jobId]?.set() }
    func cancelAll() { for flag in cancels.values { flag.set() } }

    /// The path of a save backup under a source: `SaveBackups/<Game> [<title id>]/<date> <origin> (<device>).zip`
    /// for account 1, and `SaveBackups/<Game> [<title id>] (user<N>)/...` for accounts 2..8 so multi-account
    /// uploads never collide with account 1 (R10-15).
    static func components(for snap: Saves.Snapshot) -> [String] {
        let game = GameTitleFormatter.validCachedTitle(
            try? String(contentsOf: Engine.gameDir(snap.titleID).appendingPathComponent("name.txt"), encoding: .utf8)
        ) ?? snap.titleID
        let slot = Saves.owner(of: snap)
        let folder = slot > 1 ? "\(game) [\(snap.titleID)] (user\(slot))" : "\(game) [\(snap.titleID)]"
        let f = DateFormatter()
        f.locale = Locale(identifier: "en_US_POSIX")
        f.dateFormat = "yyyy-MM-dd HH.mm.ss"
        return ["SaveBackups", folder,
                SaveSyncLogic.backupFileName(stamp: f.string(from: snap.date), origin: snap.origin.label, device: UIDevice.current.name)]
    }

    private static func defaultComponents(file: URL, kind: UploadKind) -> [String] {
        kind == .export ? ["Exports", file.lastPathComponent] : [file.lastPathComponent]
    }

    private static func clean(_ part: String) -> String {
        var t = part.replacingOccurrences(of: "/", with: "-").replacingOccurrences(of: ":", with: "-").trimmingCharacters(in: .whitespaces)
        while t.hasPrefix(".") { t.removeFirst() }
        t = t.trimmingCharacters(in: .whitespaces)
        return t.isEmpty || t == "." || t == ".." ? "_" : t
    }

    /// Sends `file` (a file, or for a save a folder that is zipped first) to the source.  `components` is where it goes under the source's folder (default: by kind, under
    /// its own name).  `scoped`: `file` came from a picker, whose security scope is held for the transfer.
    /// `onComplete`: true once everything is on the source; false too for a save whose sidecar did not go (the save itself is there, `last` says it was sent).
    func upload(file: URL, kind: UploadKind, title: String? = nil, components: [String]? = nil, to sourceId: String, scoped: Bool = false, onComplete: (@MainActor (Bool) -> Void)? = nil) {
        let key = Self.key(file: file, kind: kind)
        let jobId = key + "|" + sourceId
        guard jobs[jobId] == nil, let src = SourceStore.shared.source(sourceId) else { return }
        if let secret = UploadGuard.refusal(for: file) {
            last = UploadResult(key: key, ok: false, text: String(localized: "\(secret) ne part jamais de l'\(DeviceCompat.deviceWord) : envoi refusé."))
            return
        }
        let name = title ?? file.lastPathComponent
        var parts = (components ?? Self.defaultComponents(file: file, kind: kind)).map(Self.clean)
        if parts.isEmpty { parts = [Self.clean(file.lastPathComponent)] }
        // a save backup sent to a NAS is followed by a sidecar (the title, the device, the hash of every file): another device reads it to know
        // whether this save is newer than its own (`SaveSyncLogic`, `SaveSyncCheck`)
        let sidecar = (kind == .save && src.kind == .sftp) ? SaveSidecar.plan(file: file, parts: parts) : nil
        let flag = CancelFlag()
        cancels[jobId] = flag
        jobs[jobId] = UploadJob(id: jobId, key: key, title: name, sourceName: src.name,
                                state: DownloadState(done: 0, total: 0, rate: 0, phase: String(localized: "Préparation")))
        BackgroundTransfer.shared.sync(downloads: SourceStore.shared.downloads, uploads: jobs)
        RunJournal.app("envoi : \(kind.rawValue) \(name) → \(src.name)")
        Task.detached(priority: .utility) {   // the transfer leaves the cores to the interface (as the downloads)
            let report: @Sendable (Int64, Int64) -> Void = { done, total in
                Task { @MainActor in
                    guard var j = UploadStore.shared.jobs[jobId] else { return }
                    j.state.done = done
                    j.state.total = max(total, j.state.total)
                    // over the last seconds, as the downloads: what an earlier attempt sent is in `done` from the start
                    var tracker = UploadStore.shared.speedTrackers[jobId] ?? DownloadSpeedTracker()
                    j.state.rate = tracker.record(bytes: done, total: total, at: Date().timeIntervalSinceReferenceDate).speedBytesPerSec
                    UploadStore.shared.speedTrackers[jobId] = tracker
                    j.state.phase = String(localized: "Envoi")
                    UploadStore.shared.jobs[jobId] = j
                }
            }
            let scope = scoped && file.startAccessingSecurityScopedResource()
            var temp: URL?
            var outcome: UploadResult
            var wasCancelled = false
            var announced = true
            do {
                defer {
                    if scope { file.stopAccessingSecurityScopedResource() }
                    if let temp { try? FileManager.default.removeItem(at: temp) }
                    // C2-G-2.2: delete asCopy picker temp copy only once the upload finishes (never earlier).
                    if scoped, TempSweepLogic.isInTemp(file) { try? FileManager.default.removeItem(at: file) }
                }
                var local = file
                // a deduplicated snapshot has no `save` folder: its files are materialized for the zip, then removed
                var materialized: URL?
                defer { if let materialized { try? FileManager.default.removeItem(at: materialized) } }
                var tree = file
                if kind == .save, let m = SaveVault.materializedPayload(file, scratchParent: FileManager.default.temporaryDirectory) {
                    tree = m.folder
                    materialized = m.temporary
                }
                if (try? tree.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true {
                    local = kind == .save ? try Self.zippedSave(tree) : try Self.zipped(tree)
                    temp = local
                }
                let where_: String
                switch src.kind {
                case .sftp: where_ = try Self.sendSFTP(local, src: src, parts: parts, cancel: flag, progress: report)
                case .folder: where_ = try Self.sendFolder(local, src: src, parts: parts, cancel: flag, progress: report)
                case .lan: throw SourceError(text: String(localized: "un serveur du réseau local ne reçoit rien"))
                }
                if let sidecar { announced = SaveSidecar.send(sidecar, tree: tree, src: src, cancel: flag) }
                outcome = UploadResult(key: key, ok: true, text: String(localized: "Envoyé : \(name) → \(src.name) (\(where_))."))
            } catch {
                let text = error.localizedDescription
                wasCancelled = (error as? SourceError)?.isCancelled == true
                outcome = UploadResult(key: key, ok: false, text: wasCancelled ? String(localized: "Envoi annulé : \(name).") : String(localized: "Envoi impossible : \(text)"))
            }
            let endedCancelled = wasCancelled
            let complete = outcome.ok && announced
            await MainActor.run {
                BackgroundTransfer.shared.noteOutcome(ok: outcome.ok, cancelled: endedCancelled)
                UploadStore.shared.jobs[jobId] = nil
                UploadStore.shared.cancels[jobId] = nil
                UploadStore.shared.speedTrackers[jobId] = nil
                UploadStore.shared.last = outcome
                BackgroundTransfer.shared.sync(downloads: SourceStore.shared.downloads, uploads: UploadStore.shared.jobs)
                RunJournal.app("envoi : " + outcome.text)
                NotificationCenter.default.post(name: SourceStore.landed, object: nil)
                onComplete?(complete)
            }
        }
    }

    // MARK: A folder, zipped for the upload (a save backup is a folder)

    nonisolated static func zipped(_ dir: URL) throws -> URL {
        var coordError: NSError?
        var result: Result<URL, Error> = .failure(SourceError(text: String(localized: "archive impossible")))
        NSFileCoordinator().coordinate(readingItemAt: dir, options: .forUploading, error: &coordError) { archive in
            do {
                let dest = FileManager.default.temporaryDirectory.appendingPathComponent("upload-\(UUID().uuidString).zip")
                try FileManager.default.copyItem(at: archive, to: dest)
                result = .success(dest)
            } catch { result = .failure(error) }
        }
        if let coordError { throw coordError }
        return try result.get()
    }

    /// Zips a save folder with entries at the archive root (compatible with `ibuilder_jksv_import`).
    nonisolated static func zippedSave(_ dir: URL) throws -> URL {
        let dest = FileManager.default.temporaryDirectory.appendingPathComponent("upload-save-\(UUID().uuidString).zip")
        var buf = [CChar](repeating: 0, count: 512)
        let rc = ibuilder_jksv_export(dir.path, dest.path, &buf, Int32(buf.count))
        guard rc == 0 else {
            try? FileManager.default.removeItem(at: dest)
            let msg = String(cString: buf)
            throw SourceError(text: msg.isEmpty ? String(localized: "archive impossible") : msg)
        }
        return dest
    }

    // MARK: NAS over SFTP

    /// Returns where it went, for the message.
    nonisolated static func sendSFTP(_ local: URL, src: GameSource, parts: [String], cancel: CancelFlag,
                                             progress: @escaping @Sendable (Int64, Int64) -> Void) throws -> String {
        guard let cfg = src.sftp, !cfg.hostKey.isEmpty else { throw SourceError(text: String(localized: "la clé du serveur n'est pas enregistrée : ouvre la source et vérifie le serveur")) }
        guard let secret = SFTPSecrets.get(source: src.id, field: "secret") else { throw SourceError(text: String(localized: "le mot de passe ou la clé n'est plus dans le Trousseau : ouvre la source et saisis-le à nouveau")) }
        let base = cfg.folder.trimmingCharacters(in: .whitespaces)
        var remote = (base.count > 1 && base.hasSuffix("/")) ? String(base.dropLast()) : base
        for p in parts {
            if remote.isEmpty { remote = p }
            else if remote == "/" { remote = "/\(p)" }
            else { remote = "\(remote)/\(p)" }
        }
        let rc = SFTPUpload.send(cfg, secret: secret, passphrase: SFTPSecrets.get(source: src.id, field: "passphrase"),
                                 local: local.path, remote: remote, cancel: cancel, progress: progress)
        if rc == SFTP.cancelled { throw SourceError(text: SourceError.cancelledText) }
        if rc != 0 {
            let core = Engine.lastError()
            throw SourceError(text: rc == SFTP.cutShort ? String(localized: "\(core) (la reprise est possible : relance l'envoi)") : core)
        }
        return remote
    }

    // MARK: A Files folder

    nonisolated private static func sendFolder(_ local: URL, src: GameSource, parts: [String], cancel: CancelFlag,
                                               progress: @escaping @Sendable (Int64, Int64) -> Void) throws -> String {
        guard let bookmark = src.bookmark else { throw SourceError(text: String(localized: "signet perdu : retire ce dossier et ajoute-le à nouveau")) }
        var stale = false
        guard let root = try? URL(resolvingBookmarkData: bookmark, options: [], relativeTo: nil, bookmarkDataIsStale: &stale) else {
            throw SourceError(text: String(localized: "dossier inaccessible : rebranche le disque ou vérifie le partage, sinon retire ce dossier et ajoute-le à nouveau"))
        }
        let scoped = root.startAccessingSecurityScopedResource()
        defer { if scoped { root.stopAccessingSecurityScopedResource() } }
        guard FileManager.default.isReadableFile(atPath: root.path) else { throw SourceError(text: String(localized: "dossier illisible (le serveur ou le service est-il joignable ?)")) }
        var dest = root
        for p in parts { dest.appendPathComponent(p) }
        let size = (try? local.resourceValues(forKeys: [.fileSizeKey]).fileSize).map(Int64.init) ?? 0
        // room, when the volume says: an unknown answer is not a refusal
        if let free = (try? root.resourceValues(forKeys: [.volumeAvailableCapacityForImportantUsageKey]))?.volumeAvailableCapacityForImportantUsage, free > 0, size > free {
            throw SourceError(text: String(localized: "pas assez de place dans ce dossier : il faut \(byteText(size)), \(byteText(free)) libres"))
        }
        try copyOut(local, to: dest, size: size, cancel: cancel, progress: progress)
        return parts.joined(separator: "/")
    }

    /// `<dest>.part`, then renamed; the old file stays until the new one is whole.  The errors of a read-only folder and of a full volume are named.
    nonisolated static func copyOut(_ src: URL, to dest: URL, size: Int64, cancel: CancelFlag, progress: @Sendable (Int64, Int64) -> Void) throws {
        let fm = FileManager.default
        func named(_ e: Int32, _ what: String) -> SourceError {
            switch e {
            case EACCES, EPERM, EROFS: return SourceError(text: String(localized: "écriture refusée dans ce dossier (\(what)) : il est en lecture seule, ou tu n'as pas le droit d'y écrire"))
            case ENOSPC, EDQUOT: return SourceError(text: String(localized: "plus de place dans ce dossier (\(what)) : libère de l'espace, ou choisis une autre source"))
            default: return SourceError(text: String(localized: "\(what) : erreur \(e) (\(String(cString: strerror(e))))"))
            }
        }
        do { try fm.createDirectory(at: dest.deletingLastPathComponent(), withIntermediateDirectories: true) } catch {
            let ns = error as NSError
            if ns.domain == NSCocoaErrorDomain, ns.code == NSFileWriteNoPermissionError || ns.code == NSFileWriteVolumeReadOnlyError {
                throw named(EACCES, dest.deletingLastPathComponent().lastPathComponent)
            }
            if ns.domain == NSCocoaErrorDomain, ns.code == NSFileWriteOutOfSpaceError { throw named(ENOSPC, dest.deletingLastPathComponent().lastPathComponent) }
            throw error
        }
        let part = dest.deletingLastPathComponent().appendingPathComponent("\(dest.lastPathComponent).\(UUID().uuidString.prefix(8)).part") // ends in .part: the leftover sweeps find a killed copy
        try? fm.removeItem(at: part)
        let rfd = open(src.path, O_RDONLY)
        guard rfd >= 0 else { throw SourceError(text: String(localized: "lecture impossible : \(src.lastPathComponent) (errno \(errno))")) }
        defer { close(rfd) }
        let wfd = open(part.path, O_WRONLY | O_CREAT | O_TRUNC, 0o644)
        guard wfd >= 0 else { throw named(errno, part.lastPathComponent) }
        var wClosed = false
        defer { if !wClosed { close(wfd) } }
        func fail(_ error: Error) -> Error {
            if !wClosed { close(wfd); wClosed = true }
            try? fm.removeItem(at: part)
            return error
        }
        let cap = 4 << 20
        let buf = UnsafeMutableRawPointer.allocate(byteCount: cap, alignment: 16384)
        defer { buf.deallocate() }
        var done: Int64 = 0
        var last = Date.distantPast
        progress(0, size)
        while true {
            if cancel.isSet { throw fail(SourceError(text: SourceError.cancelledText)) }
            let n = read(rfd, buf, cap)
            if n < 0 {
                let err = errno
                if err == EINTR { continue }
                throw fail(SourceError(text: String(localized: "lecture interrompue (errno \(err))")))
            }
            if n == 0 { break }
            var off = 0
            while off < n {
                let w = write(wfd, buf + off, n - off)
                if w < 0 {
                    let err = errno
                    if err == EINTR { continue }
                    throw fail(named(err, part.lastPathComponent))
                }
                off += w
            }
            done += Int64(n)
            if Date().timeIntervalSince(last) > 0.3 { last = Date(); progress(done, size) }
        }
        progress(done, size)
        if size > 0, done < size { throw fail(SourceError(text: String(localized: "copie incomplète (\(done) sur \(size) octets)"))) }
        if fsync(wfd) != 0 { throw fail(named(errno, part.lastPathComponent)) }
        close(wfd); wClosed = true
        // the old file goes only now
        if fm.fileExists(atPath: dest.path) {
            do { _ = try fm.replaceItemAt(dest, withItemAt: part) } catch { throw fail(error) }
        } else {
            do { try fm.moveItem(at: part, to: dest) } catch { throw fail(error) }
        }
    }
}

// MARK: - The C door

enum SFTPUpload {
    /// `ibuilder_sftp_upload`: returns the core's code (0, `SFTP.cancelled`, `SFTP.cutShort`, or another refusal: `Engine.lastError()` has the words).
    /// `progress` gets (bytes sent, total) while it runs, and once more when it has ended.
    static func send(_ cfg: SFTPConfig, secret: String, passphrase: String?, local: String, remote: String,
                     cancel: CancelFlag, progress: @escaping (Int64, Int64) -> Void) -> Int32 {
        let prog = UnsafeMutablePointer<Int64>.allocate(capacity: 2)
        prog.initialize(repeating: 0, count: 2)
        defer { prog.deallocate() }
        func report() {
            // the total first: the core writes it last, so a known total never comes with a count from before it
            let total = hc_atomic_load_i64(prog.advanced(by: 1))
            progress(hc_atomic_load_i64(prog), total)
        }
        defer { report() }
        return cancel.bridgingToCore(partPath: nil, total: 0, progress: { _, _ in report() }) { flag in
            SFTPArgs.with(cfg, secret: secret, passphrase: passphrase) { h, u, k, s, pass, pin in
                local.withCString { l in remote.withCString { r in
                    ibuilder_sftp_upload(h, Int32(cfg.port), u, k, s, pass, pin, l, r, SaveSidecar.installID, flag, prog)
                } }
            }
        }
    }
}

/// The C strings of a NAS record for one call (`SFTP.call` is private to its file): host, user, auth kind, secret, passphrase (nil when none), pinned key.
enum SFTPArgs {
    static func with(_ cfg: SFTPConfig, secret: String, passphrase: String?,
                     _ body: (UnsafePointer<CChar>, UnsafePointer<CChar>, UnsafePointer<CChar>, UnsafePointer<CChar>,
                              UnsafePointer<CChar>?, UnsafePointer<CChar>) -> Int32) -> Int32 {
        cfg.host.withCString { h in cfg.user.withCString { u in cfg.auth.withCString { k in secret.withCString { s in cfg.hostKey.withCString { pin in
            if let passphrase, !passphrase.isEmpty { return passphrase.withCString { body(h, u, k, s, $0, pin) } }
            return body(h, u, k, s, nil, pin)
        } } } } }
    }
}

// MARK: - Views

/// A menu of the sources a file can be sent to; while it runs, the progress and « Annuler » take its place; the outcome is an alert on this control only.
struct SendToSourceMenu<Label: View>: View {
    let file: URL
    let kind: UploadKind
    var title: String? = nil
    var components: [String]? = nil
    var scoped = false
    @ViewBuilder var label: () -> Label
    @ObservedObject private var store = UploadStore.shared
    @ObservedObject private var sources = SourceStore.shared

    var body: some View {
        let key = UploadStore.key(file: file, kind: kind)
        let active = store.running(key)
        Group {
            if let job = active.first {
                HStack(spacing: 8) {
                    ProgressView(value: job.state.fraction).frame(idealWidth: 90, maxWidth: 90)
                    Text(job.state.total > 0 ? "\(Int(job.state.fraction * 100)) %" : job.state.phase)
                        .font(Theme.body(11, .medium)).foregroundStyle(Theme.muted)
                    Button("Annuler") { store.cancel(jobId: job.id) }.font(Theme.body(11, .semibold)).foregroundStyle(Theme.warn)
                }
                .buttonStyle(.plain)
            } else {
                let targets = store.targets
                Menu {
                    if targets.isEmpty {
                        Text("Aucune source ne peut recevoir : ajoute une NAS (SFTP) ou un dossier dans Réglages › Sources.")
                    }
                    ForEach(targets) { s in
                        Button { store.upload(file: file, kind: kind, title: title, components: components, to: s.id, scoped: scoped) } label: {
                            SwiftUI.Label("\(s.name) · \(s.location)", systemImage: s.kind == .sftp ? "externaldrive.connected.to.line.below" : "folder")
                        }
                    }
                } label: { label() }
            }
        }
        .alert(store.last?.ok == false ? "Envoi impossible" : "Envoi", isPresented: Binding(get: { store.last?.key == key }, set: { if !$0 { store.last = nil } })) {
            Button("OK") { store.last = nil }
        } message: { Text(store.last?.text ?? "") }
    }
}

extension SendToSourceMenu where Label == SwiftUI.Label<Text, Image> {
    /// The default label: « Envoyer vers une source ».
    init(file: URL, kind: UploadKind, title: String? = nil, components: [String]? = nil, scoped: Bool = false) {
        self.init(file: file, kind: kind, title: title, components: components, scoped: scoped) {
            SwiftUI.Label("Envoyer vers une source", systemImage: "icloud.and.arrow.up")
        }
    }
}

/// The transfers in progress (the Sources page): one row each, a bar, « Annuler ».
struct UploadsCard: View {
    @ObservedObject private var store = UploadStore.shared

    private static func progressText(_ st: DownloadState) -> String {
        guard st.total > 0 else { return st.phase }
        let done = byteText(st.done), total = byteText(st.total)
        if st.rate > 1_048_576 {
            return String(localized: "\(done) sur \(total) · \(Int(st.rate / Double(1 << 20))) Mo/s")
        }
        return String(localized: "\(done) sur \(total)")
    }

    var body: some View {
        let jobs = store.jobs.values.sorted { $0.id < $1.id }
        if !jobs.isEmpty {
            VStack(alignment: .leading, spacing: 10) {
                SectionLabel(title: "Envois en cours")
                GroupCard {
                    ForEach(jobs) { j in
                        VStack(alignment: .leading, spacing: 6) {
                            HStack {
                                Text("\(j.title) → \(j.sourceName)").font(Theme.body(14, .medium)).foregroundStyle(Theme.text).lineLimit(2)
                                Spacer()
                                Button("Annuler") { store.cancel(jobId: j.id) }.font(Theme.body(13, .semibold)).foregroundStyle(Theme.warn).buttonStyle(.plain)
                            }
                            ProgressView(value: j.state.fraction)
                            Text(Self.progressText(j.state))
                                .font(Theme.body(12)).foregroundStyle(Theme.muted)
                        }
                        .padding(.horizontal, 16).padding(.vertical, 12)
                        Hairline()
                    }
                }
            }
        }
    }
}

// MARK: - Remote source browsing (save backups & .ibhost packs) + AutoSaveSync

struct RemoteSourceFile: Identifiable, Hashable {
    var id: String { sourceId + "|" + remotePath }
    let sourceId: String
    let sourceName: String
    let name: String
    let rel: String
    let remotePath: String
    let size: Int64
    /// Account slot (`1...8`) parsed from the backup folder name (`(user2)`..`(user8)`), default `1` (C2-G-4.1).
    var user: Int = 1
}

enum SourceRemoteFiles {
    /// Every file of the `SaveBackups` folder of an SFTP source (one level of subfolders: `<Game> [<title id>]/<file>`).
    /// Returns `nil` when the source is not usable or unreachable, and `[]` when the folder was reached and is empty.
    nonisolated static func sftpSaveBackupListingResult(_ src: GameSource) -> [SFTP.Entry]? {
        guard src.kind == .sftp, let cfg = src.sftp, cfg.isComplete, !cfg.hostKey.isEmpty,
              let secret = SFTPSecrets.get(source: src.id, field: "secret") else { return nil }
        let passphrase = SFTPSecrets.get(source: src.id, field: "passphrase")
        var backupCfg = cfg
        let base = cfg.folder.trimmingCharacters(in: .whitespacesAndNewlines)
        backupCfg.folder = base.isEmpty ? "SaveBackups" : (base.hasSuffix("/") ? "\(base)SaveBackups" : "\(base)/SaveBackups")
        if case .success(let listing) = SFTP.list(backupCfg, secret: secret, passphrase: passphrase) { return listing.files }
        return nil
    }

    /// What a listing found, and the sources that could not be read (`"<source> : <reason>"`), so an unreachable NAS is not shown as an empty one.
    struct Listing {
        var files: [RemoteSourceFile] = []
        var errors: [String] = []
    }

    /// The files of `folder` on an SFTP source, or why they could not be listed.  `missingIsEmpty`: a folder that does not exist yet (no backup was
    /// ever sent) is an empty listing, not an error.
    nonisolated private static func sftpListing(_ src: GameSource, folder: String? = nil, missingIsEmpty: Bool = false) -> Result<[SFTP.Entry], SourceError> {
        guard var cfg = src.sftp, cfg.isComplete, !cfg.hostKey.isEmpty else {
            return .failure(SourceError(text: String(localized: "la clé du serveur n'est pas enregistrée : ouvre la source et vérifie le serveur")))
        }
        guard let secret = SFTPSecrets.get(source: src.id, field: "secret") else {
            return .failure(SourceError(text: String(localized: "le mot de passe ou la clé n'est plus dans le Trousseau : ouvre la source et saisis-le à nouveau")))
        }
        if let folder { cfg.folder = folder }
        switch SFTP.list(cfg, secret: secret, passphrase: SFTPSecrets.get(source: src.id, field: "passphrase")) {
        case .success(let listing): return .success(listing.files)
        case .failure(let e):
            // the server's own words for a missing path (SSH_FX_NO_SUCH_FILE)
            if missingIsEmpty, e.text.localizedCaseInsensitiveContains("no such file") { return .success([]) }
            return .failure(e)
        }
    }

    /// The root of a Files folder source, or why it cannot be opened.
    nonisolated private static func folderRoot(_ src: GameSource) -> Result<URL, SourceError> {
        guard let bookmark = src.bookmark else { return .failure(SourceError(text: String(localized: "signet perdu : retire ce dossier et ajoute-le à nouveau"))) }
        var stale = false
        guard let root = try? URL(resolvingBookmarkData: bookmark, options: [], relativeTo: nil, bookmarkDataIsStale: &stale) else {
            return .failure(SourceError(text: String(localized: "dossier inaccessible : rebranche le disque ou vérifie le partage, sinon retire ce dossier et ajoute-le à nouveau")))
        }
        return .success(root)
    }

    nonisolated private static func unreadableFolder() -> SourceError {
        SourceError(text: String(localized: "dossier illisible (le serveur ou le service est-il joignable ?)"))
    }

    static func listSaveBackups(titleID: String) async -> Listing {
        let sources = await MainActor.run { UploadStore.shared.targets }
        let items = await Task.detached(priority: .userInitiated) {
            var collected: [RemoteSourceFile] = []
            var errors: [String] = []
            for src in sources {
                switch src.kind {
                case .sftp:
                    let base = (src.sftp?.folder ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
                    let folder = base.isEmpty ? "SaveBackups" : (base.hasSuffix("/") ? "\(base)SaveBackups" : "\(base)/SaveBackups")
                    switch sftpListing(src, folder: folder, missingIsEmpty: true) {
                    case .failure(let e):
                        errors.append("\(src.name) : \(e.localizedDescription)")
                    case .success(let entries):
                        for entry in entries where AutoSaveSyncLogic.isSaveBackupFile(entry.rel, titleID: titleID) {
                            let fileName = (entry.rel as NSString).lastPathComponent
                            let user = AutoSaveSyncLogic.account(ofFolder: entry.rel)
                            collected.append(RemoteSourceFile(sourceId: src.id, sourceName: src.name, name: fileName, rel: entry.rel, remotePath: entry.path, size: entry.size, user: user))
                        }
                    }
                case .folder:
                    let root: URL
                    switch folderRoot(src) {
                    case .failure(let e): errors.append("\(src.name) : \(e.localizedDescription)"); continue
                    case .success(let r): root = r
                    }
                    let scoped = root.startAccessingSecurityScopedResource()
                    defer { if scoped { root.stopAccessingSecurityScopedResource() } }
                    let fm = FileManager.default
                    guard fm.isReadableFile(atPath: root.path) else {
                        errors.append("\(src.name) : \(unreadableFolder().localizedDescription)")
                        continue
                    }
                    let saveRoot = root.appendingPathComponent("SaveBackups", isDirectory: true)
                    let resolvedSaveRoot = saveRoot.resolvingSymlinksInPath().path
                    guard fm.fileExists(atPath: saveRoot.path) else { continue }   // no backup sent there yet
                    guard let enumerator = fm.enumerator(at: saveRoot, includingPropertiesForKeys: [.isRegularFileKey, .fileSizeKey], options: [.skipsHiddenFiles]) else {
                        errors.append("\(src.name) : \(unreadableFolder().localizedDescription)")
                        continue
                    }
                    for case let fileURL as URL in enumerator {
                        let vals = try? fileURL.resourceValues(forKeys: [.isRegularFileKey, .fileSizeKey])
                        guard vals?.isRegularFile == true else { continue }
                        let resolvedFile = fileURL.resolvingSymlinksInPath().path
                        let prefix = resolvedSaveRoot.hasSuffix("/") ? resolvedSaveRoot : resolvedSaveRoot + "/"
                        guard resolvedFile.hasPrefix(prefix) else { continue }
                        let rel = String(resolvedFile.dropFirst(prefix.count))
                        guard AutoSaveSyncLogic.isSaveBackupFile(rel, titleID: titleID) else { continue }
                        let user = AutoSaveSyncLogic.account(ofFolder: rel)
                        collected.append(RemoteSourceFile(sourceId: src.id, sourceName: src.name, name: fileURL.lastPathComponent, rel: rel, remotePath: "SaveBackups/" + rel, size: Int64(vals?.fileSize ?? 0), user: user))
                    }
                case .lan:
                    continue
                }
            }
            return Listing(files: AutoSaveSyncLogic.newestBackupFirst(collected, nameOf: \.name), errors: errors)
        }.value
        return items
    }

    /// A save of the NAS put in place of this device's: downloaded to a temporary file, then imported off the main thread.  `before` is asked once the file
    /// is here: a reason to stop there, or nil.  nil: the player cancelled.
    static func restoreSave(_ file: RemoteSourceFile, titleID: String, gameName: String, user: Int, cancel: CancelFlag,
                            before: @escaping @Sendable () async -> String? = { nil },
                            progress: @escaping @MainActor (Double) -> Void) async -> (text: String, ok: Bool)? {
        let tmp = FileManager.default.temporaryDirectory.appendingPathComponent("nas-save-\(UUID().uuidString).zip")   // a name of `TempSweepLogic`
        defer { try? FileManager.default.removeItem(at: tmp) }
        let got = await download(file, to: tmp, cancel: cancel) { done, total in
            let fraction = total > 0 ? min(1, Double(done) / Double(total)) : 0
            Task { @MainActor in progress(fraction) }
        }
        if case .failure(let err) = got { return err.isCancelled ? nil : (err.text, false) }
        if cancel.isSet { return nil }
        return await Task.detached(priority: .userInitiated) {
            if let why = await before() { return (why, false) }
            let res = JKSV.importBackup(from: tmp, titleID: titleID, gameName: gameName, user: user)
            return (res.message, res.ok)
        }.value
    }

    static func listHostPacks() async -> Listing {
        let sources = await MainActor.run { UploadStore.shared.targets }
        let items = await Task.detached(priority: .userInitiated) {
            var collected: [RemoteSourceFile] = []
            var errors: [String] = []
            for src in sources {
                switch src.kind {
                case .sftp:
                    switch sftpListing(src) {
                    case .failure(let e):
                        errors.append("\(src.name) : \(e.localizedDescription)")
                    case .success(let entries):
                        for entry in entries where HostPackFilter.isHostPackFileName(entry.rel) && HostPackFilter.isOutsideAppFolders(entry.rel) {
                            let fileName = (entry.rel as NSString).lastPathComponent
                            collected.append(RemoteSourceFile(sourceId: src.id, sourceName: src.name, name: fileName, rel: entry.rel, remotePath: entry.path, size: entry.size))
                        }
                    }
                case .folder:
                    let root: URL
                    switch folderRoot(src) {
                    case .failure(let e): errors.append("\(src.name) : \(e.localizedDescription)"); continue
                    case .success(let r): root = r
                    }
                    let scoped = root.startAccessingSecurityScopedResource()
                    defer { if scoped { root.stopAccessingSecurityScopedResource() } }
                    let fm = FileManager.default
                    let top: [URL]
                    do {
                        top = try fm.contentsOfDirectory(at: root, includingPropertiesForKeys: [.isRegularFileKey, .isDirectoryKey, .fileSizeKey], options: [.skipsHiddenFiles])
                    } catch {
                        errors.append("\(src.name) : \(unreadableFolder().localizedDescription)")
                        continue
                    }
                    for item in top {
                        let vals = try? item.resourceValues(forKeys: [.isRegularFileKey, .isDirectoryKey, .fileSizeKey])
                        if vals?.isRegularFile == true, HostPackFilter.isHostPackFileName(item.lastPathComponent) {
                            collected.append(RemoteSourceFile(sourceId: src.id, sourceName: src.name, name: item.lastPathComponent, rel: item.lastPathComponent, remotePath: item.lastPathComponent, size: Int64(vals?.fileSize ?? 0)))
                        } else if vals?.isDirectory == true, HostPackFilter.isOutsideAppFolders(item.lastPathComponent + "/") {
                            let sub = (try? fm.contentsOfDirectory(at: item, includingPropertiesForKeys: [.isRegularFileKey, .fileSizeKey], options: [.skipsHiddenFiles])) ?? []
                            for child in sub {
                                let cv = try? child.resourceValues(forKeys: [.isRegularFileKey, .fileSizeKey])
                                if cv?.isRegularFile == true, HostPackFilter.isHostPackFileName(child.lastPathComponent) {
                                    let rel = "\(item.lastPathComponent)/\(child.lastPathComponent)"
                                    collected.append(RemoteSourceFile(sourceId: src.id, sourceName: src.name, name: child.lastPathComponent, rel: rel, remotePath: rel, size: Int64(cv?.fileSize ?? 0)))
                                }
                            }
                        }
                    }
                case .lan:
                    continue
                }
            }
            return Listing(files: collected.sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }, errors: errors)
        }.value
        return items
    }

    /// Fetches one file of a source (a save backup, an `.ibhost` pack) to `localURL`.  `cancel` stops it (`SourceError.cancelledText`, nothing left
    /// behind); `progress` gets `(done, total)` bytes while it runs.
    static func download(_ file: RemoteSourceFile, to localURL: URL, cancel: CancelFlag = CancelFlag(),
                         progress: (@Sendable (Int64, Int64) -> Void)? = nil) async -> Result<URL, SourceError> {
        let src = await MainActor.run { SourceStore.shared.source(file.sourceId) }
        guard let src else { return .failure(SourceError(text: String(localized: "Source introuvable."))) }
        return await Task.detached(priority: .userInitiated) {
            let fm = FileManager.default
            let partURL = localURL.deletingLastPathComponent()
                .appendingPathComponent("\(localURL.lastPathComponent).\(UUID().uuidString.prefix(8)).part")
            try? fm.removeItem(at: partURL)
            func promotePart() throws {
                try fm.createDirectory(at: localURL.deletingLastPathComponent(), withIntermediateDirectories: true)
                if fm.fileExists(atPath: localURL.path) {
                    _ = try fm.replaceItemAt(localURL, withItemAt: partURL)
                } else {
                    try fm.moveItem(at: partURL, to: localURL)
                }
            }
            switch src.kind {
            case .sftp:
                guard let cfg = src.sftp, cfg.isComplete, !cfg.hostKey.isEmpty,
                      let secret = SFTPSecrets.get(source: src.id, field: "secret") else {
                    return .failure(SourceError(text: String(localized: "Identifiants SFTP manquants.")))
                }
                let passphrase = SFTPSecrets.get(source: src.id, field: "passphrase")
                let rc = cancel.bridgingToCore(partPath: partURL.path, total: file.size, progress: progress) { flag in
                    SFTP.download(cfg, secret: secret, passphrase: passphrase, remote: file.remotePath, part: partURL.path, cancel: flag)
                }
                guard rc == 0 else {
                    try? fm.removeItem(at: partURL)
                    if rc == SFTP.cancelled { return .failure(SourceError(text: SourceError.cancelledText)) }
                    let msg = Engine.lastError()
                    return .failure(SourceError(text: msg.isEmpty ? String(localized: "Téléchargement impossible.") : msg))
                }
                do {
                    try promotePart()
                } catch {
                    try? fm.removeItem(at: partURL)
                    return .failure(SourceError(text: error.localizedDescription))
                }
                progress?(file.size, file.size)
                return .success(localURL)
            case .folder:
                guard let bookmark = src.bookmark else {
                    return .failure(SourceError(text: String(localized: "Signet du dossier introuvable.")))
                }
                var stale = false
                guard let root = try? URL(resolvingBookmarkData: bookmark, options: [], relativeTo: nil, bookmarkDataIsStale: &stale) else {
                    return .failure(SourceError(text: String(localized: "Signet du dossier invalide.")))
                }
                let scoped = root.startAccessingSecurityScopedResource()
                defer { if scoped { root.stopAccessingSecurityScopedResource() } }
                var sourceURL = root
                for comp in file.remotePath.split(separator: "/") where !comp.isEmpty && comp != "." && comp != ".." {
                    sourceURL.appendPathComponent(String(comp))
                }
                var coordError: NSError?
                var copyResult: Result<URL, SourceError> = .failure(SourceError(text: String(localized: "Copie impossible.")))
                NSFileCoordinator().coordinate(readingItemAt: sourceURL, options: [], error: &coordError) { readable in
                    do {
                        try Self.copyChunked(from: readable, to: partURL, total: file.size, cancel: cancel, progress: progress)
                        try promotePart()
                        copyResult = .success(localURL)
                    } catch {
                        try? fm.removeItem(at: partURL)
                        copyResult = .failure((error as? SourceError) ?? SourceError(text: error.localizedDescription))
                    }
                }
                if let coordError {
                    try? fm.removeItem(at: partURL)
                    return .failure(SourceError(text: coordError.localizedDescription))
                }
                return copyResult
            case .lan:
                return .failure(SourceError(text: String(localized: "Source LAN en lecture seule.")))
            }
        }.value
    }

    /// A copy by 1 MiB chunks that checks `cancel` and reports progress between chunks.
    nonisolated static func copyChunked(from: URL, to: URL, total: Int64, cancel: CancelFlag,
                                        progress: (@Sendable (Int64, Int64) -> Void)?) throws {
        let fm = FileManager.default
        guard fm.createFile(atPath: to.path, contents: nil) else { throw SourceError(text: String(localized: "Copie impossible.")) }
        let input = try FileHandle(forReadingFrom: from)
        defer { try? input.close() }
        let output = try FileHandle(forWritingTo: to)
        defer { try? output.close() }
        var done: Int64 = 0
        while true {
            if cancel.isSet { throw SourceError(text: SourceError.cancelledText) }
            let count: Int = try autoreleasepool {
                let chunk = try input.read(upToCount: 1 << 20) ?? Data()
                if chunk.isEmpty { return 0 }
                try output.write(contentsOf: chunk)
                return chunk.count
            }
            if count == 0 { break }
            done += Int64(count)
            progress?(done, max(total, done))
        }
    }
}

@MainActor
enum AutoSaveSync {
    static let sourceKey = "auto_save_backup_source"
    /// the exported app's « Sauvegarde automatique » switch (its NAS stays chosen when it is off)
    static let playerAutoKey = "player_nas_auto_backup"
    private static let stampsKey = "auto_save_backup_stamps"

    /// At most this many auto-save uploads at once (one SFTP session each).
    private static let maxConcurrent = 2
    /// A pass is under way (its listing, or its uploads): a second trigger (back to the foreground) waits for the next one.
    private static var syncing = false

    /// The task is over once the uploads are under way (`BackgroundTransfer` then keeps the app alive); nil: nothing was started.
    @discardableResult
    static func syncPendingSavesIfEnabled(library: LibraryStore, chain: ChainRunner) -> Task<Void, Never>? {
        guard !chain.running, !ExportedGame.isPlayer else { return nil }
        return sync(games: library.games.map { (id: $0.id, name: $0.name) }, snapshotFirst: false)
    }

    /// The exported app's pass (`ExportedGame.isPlayer`): its one game, never while it runs.  A player has no launch maintenance, so the
    /// save is copied first (`auto`: nothing new when it did not change), then sent when that copy is newer than the last one sent.
    static func syncPlayerIfEnabled(busy: Bool) {
        guard ExportedGame.isPlayer, !busy, AppSettings.bool(playerAutoKey, default: true), let game = ExportedGame.entry else { return }
        sync(games: [(id: game.id, name: game.name)], snapshotFirst: true)
    }

    /// The source the saves go to, when it can be sent to (its key pinned, its secret stored).
    static var target: GameSource? {
        let targetId = AppSettings.string(sourceKey) ?? ""
        guard !targetId.isEmpty else { return nil }
        return UploadStore.shared.targets.first { $0.id == targetId }
    }

    @discardableResult
    private static func sync(games: [(id: String, name: String)], snapshotFirst: Bool) -> Task<Void, Never>? {
        guard !syncing, let targetId = target?.id else { return nil }
        let stamps = (UserDefaults.standard.dictionary(forKey: stampsKey) as? [String: TimeInterval]) ?? [:]
        syncing = true
        return Task {
            // every game's manifests are read off the main thread (this runs at each return to the foreground)
            let latest = await Task.detached(priority: .utility) { () -> [(game: (id: String, name: String), user: Int, snap: Saves.Snapshot)] in
                // C2-C-3.17: sync every account slot 1..8 that has a save, not only account 1.
                // C2-C-1.11: skip snapshots with 0 files (`jksv_export` refuses an empty directory).
                var out: [(game: (id: String, name: String), user: Int, snap: Saves.Snapshot)] = []
                for g in games {
                    for slot in 1...AccountUsersLogic.maxUsers {
                        if snapshotFirst, Saves.hasLiveSaveData(g.id, user: slot) {
                            _ = Saves.snapshot(titleID: g.id, user: slot, origin: .auto)
                        }
                        if let snap = Saves.newest(for: g.id, user: slot), snap.fileCount > 0 {
                            out.append((game: g, user: slot, snap: snap))
                        }
                    }
                }
                return out
            }.value
            var pending = latest.filter { item in
                let key = AutoSaveSyncLogic.stampKey(targetId: targetId, titleID: item.game.id, user: item.user)
                return AutoSaveSyncLogic.needsSync(titleID: item.game.id, latestSnapDate: item.snap.date, lastSyncedStamp: stamps[key])
                    && !UploadStore.shared.isRunning(file: item.snap.payload, kind: .save)
            }
            guard !pending.isEmpty else { syncing = false; return }
            var inFlight = 0
            // the next one starts when one ends: never more than `maxConcurrent` sessions to the NAS
            @MainActor func next() {
                while inFlight < maxConcurrent, !pending.isEmpty {
                    let item = pending.removeFirst()
                    let key = AutoSaveSyncLogic.stampKey(targetId: targetId, titleID: item.game.id, user: item.user)
                    let snapStamp = item.snap.date.timeIntervalSince1970
                    // `upload` refuses without calling back (the same upload already running, the source gone, a refused file): not waited for
                    guard !UploadStore.shared.isRunning(file: item.snap.payload, kind: .save) else { continue }
                    inFlight += 1
                    UploadStore.shared.upload(file: item.snap.payload, kind: .save, title: item.game.name,
                                              components: UploadStore.components(for: item.snap), to: targetId) { ok in
                        inFlight -= 1
                        if ok {
                            var current = (UserDefaults.standard.dictionary(forKey: stampsKey) as? [String: TimeInterval]) ?? [:]
                            current[key] = snapStamp
                            UserDefaults.standard.set(current, forKey: stampsKey)
                        }
                        next()
                    }
                    if !UploadStore.shared.isRunning(file: item.snap.payload, kind: .save) { inFlight -= 1 }
                }
                if inFlight == 0, pending.isEmpty { syncing = false }
            }
            next()
        }
    }

    /// « Envoyer maintenant » : a fresh copy of the save sent at once, whatever was sent before (`onDone` with the result's text).
    static func sendNow(titleID: String, name: String, onDone: @escaping @MainActor (Bool, String) -> Void) {
        guard let targetId = target?.id else {
            onDone(false, String(localized: "Aucune NAS prête : saisis son mot de passe d'abord."))
            return
        }
        Task {
            let result = await Task.detached(priority: .userInitiated) { () -> (slot: Int, snap: Saves.Snapshot?, failure: String?) in
                let slot = Saves.activeUser(for: titleID)
                if case .failed(let reason) = Saves.snapshotOutcome(titleID: titleID, user: slot, origin: .auto) { return (slot, nil, reason) }
                return (slot, Saves.newest(for: titleID, user: slot), nil)
            }.value
            // an older copy must not go in its place and be announced as sent
            if let reason = result.failure {
                onDone(false, String(localized: "Copie impossible : \(reason)"))
                return
            }
            guard let snap = result.snap else {
                onDone(false, String(localized: "Aucune sauvegarde à envoyer : joue d'abord une partie."))
                return
            }
            guard !UploadStore.shared.isRunning(file: snap.payload, kind: .save) else {
                onDone(false, String(localized: "Un envoi de cette sauvegarde est déjà en cours."))
                return
            }
            let baseKey = AutoSaveSyncLogic.stampKey(targetId: targetId, titleID: titleID)
            let key = result.slot > 1 ? "\(baseKey)#u\(result.slot)" : baseKey
            let stamp = snap.date.timeIntervalSince1970
            UploadStore.shared.upload(file: snap.payload, kind: .save, title: name, components: UploadStore.components(for: snap), to: targetId) { ok in
                if ok {
                    var current = (UserDefaults.standard.dictionary(forKey: stampsKey) as? [String: TimeInterval]) ?? [:]
                    current[key] = stamp
                    UserDefaults.standard.set(current, forKey: stampsKey)
                }
                let last = UploadStore.shared.last.flatMap { $0.key == UploadStore.key(file: snap.payload, kind: .save) ? $0 : nil }
                onDone(ok, ok ? String(localized: "Sauvegarde envoyée sur la NAS.")
                    : last?.ok == true ? String(localized: "Sauvegarde envoyée, mais tes autres appareils ne sont pas prévenus : renvoie-la.")
                    : (last?.text ?? String(localized: "Envoi impossible.")))
            }
            // refused before starting (no callback): say why
            if !UploadStore.shared.isRunning(file: snap.payload, kind: .save) {
                onDone(false, UploadStore.shared.last?.text ?? String(localized: "Envoi impossible."))
            }
        }
    }
}

/// The NAS an exported app sends its saves to (« Sauvegarde NAS » of the export sheet): written as `games/<id>/nas-link.json` only while
/// the IPA is written (so it travels in it), removed right after and at each launch.  The password or key is in it only when the user
/// asked for it at export; otherwise the exported app asks for it once and keeps it in its own Keychain (`SFTPSecrets`).
struct NASLink: Codable, Equatable {
    var name: String
    var config: SFTPConfig
    var secret: String?
    var passphrase: String?

    static let fileName = "nas-link.json"
    /// the export stamp of the last link the exported app took in (a newer export brings it again)
    private static let importedKey = "nas_link_imported"

    nonisolated static func url(titleID: String) -> URL { Engine.documents.appendingPathComponent("games/\(titleID)/\(fileName)") }

    /// The link of one NAS source, with its secret only when `withSecret` (nil: not a complete, trusted NAS).
    @MainActor static func make(sourceId: String, withSecret: Bool) -> NASLink? {
        guard let src = SourceStore.shared.source(sourceId), src.kind == .sftp, let cfg = src.sftp, cfg.isComplete, !cfg.hostKey.isEmpty else { return nil }
        return NASLink(name: src.name, config: cfg,
                       secret: withSecret ? SFTPSecrets.get(source: sourceId, field: "secret") : nil,
                       passphrase: withSecret ? SFTPSecrets.get(source: sourceId, field: "passphrase") : nil)
    }

    nonisolated func write(to url: URL) -> Bool {
        guard let data = try? JSONEncoder().encode(self) else { return false }
        try? FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        guard (try? data.write(to: url, options: [.atomic, .completeFileProtection])) != nil else { return false }
        var target = url
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try? target.setResourceValues(values)
        try? FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: url.path)
        return true
    }

    /// Any link left in Documents (an export stopped by a crash, a copy an older exported app made): removed.
    nonisolated static func purgeLeftovers() {
        let fm = FileManager.default
        let games = Engine.documents.appendingPathComponent("games", isDirectory: true)
        for tid in (try? fm.contentsOfDirectory(atPath: games.path)) ?? [] {
            let f = games.appendingPathComponent(tid).appendingPathComponent(fileName)
            if fm.fileExists(atPath: f.path) { try? fm.removeItem(at: f) }
        }
    }

    private static let forgotKey = "player.nas.forgotSecret"

    static func noteSecretForgotten() {
        UserDefaults.standard.set(true, forKey: forgotKey)
    }

    static func noteSecretSaved() {
        UserDefaults.standard.removeObject(forKey: forgotKey)
    }

    /// The exported app's first launch of an export that carries a link: the NAS becomes its save backup target (the same server
    /// already known is updated, not added twice).  Read from the app bundle, never copied into Documents.
    @MainActor static func importBundledIfNeeded() {
        guard ExportedGame.isPlayer, let tid = ExportedGame.titleId else { return }
        let bundled = ExportedGame.root.appendingPathComponent("documents/games/\(tid)/\(fileName)")
        guard let data = try? Data(contentsOf: bundled), let link = try? JSONDecoder().decode(NASLink.self, from: data),
              link.config.isComplete, !link.config.hostKey.isEmpty else { return }
        let stamp = ExportedGame.manifest?["exported"] ?? "?"
        let store = SourceStore.shared
        let known = store.sources.first {
            $0.kind == .sftp && $0.sftp?.host == link.config.host && $0.sftp?.port == link.config.port && $0.sftp?.user == link.config.user
        }
        if UserDefaults.standard.string(forKey: importedKey) == stamp {
            // Re-signing tools without Keychain access drop the secret between launches: reload from the bundle unless the player forgot it.
            guard !UserDefaults.standard.bool(forKey: forgotKey), let known else { return }
            var reloaded = false
            if !SFTPSecrets.hasSecret(source: known.id), let secret = link.secret, !secret.isEmpty {
                SFTPSecrets.set(secret, source: known.id, field: "secret")
                reloaded = true
            }
            if SFTPSecrets.get(source: known.id, field: "passphrase") == nil, let pass = link.passphrase, !pass.isEmpty {
                SFTPSecrets.set(pass, source: known.id, field: "passphrase")
                reloaded = true
            }
            if reloaded { RunJournal.app("NAS des sauvegardes : secret rechargé depuis l'export") }
            return
        }
        UserDefaults.standard.removeObject(forKey: forgotKey)
        let id: String
        if let known {
            store.updateSFTP(known.id, link.config, secret: link.secret ?? "", passphrase: link.passphrase ?? "", name: link.name, listNow: false)
            id = known.id
        } else {
            id = store.addSFTP(link.config, secret: link.secret ?? "", passphrase: link.passphrase ?? "", name: link.name, listNow: false)
        }
        AppSettings.set(AutoSaveSync.sourceKey, string: id)
        UserDefaults.standard.set(stamp, forKey: importedKey)
        RunJournal.app("NAS des sauvegardes reprise de l'export : \(link.config.host)" + (link.secret == nil ? " (mot de passe à saisir)" : ""))
    }

    /// The NAS source the exported app sends its saves to (whether or not its secret is stored yet).
    @MainActor static var playerSource: GameSource? {
        let id = AppSettings.string(AutoSaveSync.sourceKey) ?? ""
        guard !id.isEmpty, let s = SourceStore.shared.source(id), s.kind == .sftp else { return nil }
        return s
    }

    /// The NAS tile's line on the exported app's home screen.
    @MainActor static func playerLine() -> String {
        guard let s = playerSource else { return String(localized: "Non configurée") }
        return SFTPSecrets.hasSecret(source: s.id) ? s.name : String(localized: "Mot de passe requis")
    }
}
