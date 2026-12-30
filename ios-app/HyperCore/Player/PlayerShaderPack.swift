import SwiftUI
import UniformTypeIdentifiers

/// The player of an export « sans les shaders » (`ExportedGame.shadersAbsent`): it has no shader library and cannot make one (the IPA does not carry the game's
/// `ExeFS/main`; the translator it has only adds the shaders the game asks for), so it asks for the `<id>.shaders.tar` the main app wrote in `Exports/<game>/` (or fiche du jeu › Partager le pack de shaders), copies it into its Documents
/// with a progress bar, unpacks it into its own writable `Documents/shaders/<cache profile>/<id>` (`ExportedGame.installShaderPack`) and only then lets the game start.
/// A library imported for an earlier export of the game (another version of it) still plays, but lacks the shaders that changed: `outdated` asks for this export's.
/// A tar the person dropped in Documents with the Files app is found too (`ExportedGame.shaderLibrary() == .tarWaiting`).
/// Without a library « Jouer » stays off and this card says why: the game is never booted blind (the core refuses such a boot too, `RC_NO_SHADER_LIBRARY`).
@MainActor
final class PlayerShaderPack: ObservableObject {
    enum Phase: Equatable {
        case idle
        case copying(Double)
        case installing(Double)
        case failed(String)
    }

    @Published private(set) var library: ExportedGame.ShaderLibrary = ExportedGame.shadersAbsent ? ExportedGame.shaderLibrary() : .ready
    @Published private(set) var phase: Phase = .idle
    @Published private(set) var outdated = ExportedGame.shaderPackOutdated()

    /// The game may start: its library is there (or this export carries it).
    var ready: Bool { !ExportedGame.shadersAbsent || library == .ready }
    /// This export's pack is asked for: there is no library, or it is an earlier export's.
    var wanted: Bool { !ready || outdated }
    var playable: Bool { ExportInstallLogic.mayPlay(shadersReady: ready, packBusy: busy) }
    var busy: Bool {
        switch phase {
        case .copying, .installing: return true
        default: return false
        }
    }

    /// At launch, nothing is being copied yet: what a killed import left (up to the size of the pack or RomFS.img), and packs set aside as damaged.
    private static func sweepLeftovers() {
        let fm = FileManager.default
        if ExportedGame.shadersAbsent, let tar = ExportedGame.packTarURL {
            for end in [".part", ".bad"] { try? fm.removeItem(atPath: tar.path + end) }
        }
        let extract = Engine.documents.appendingPathComponent("extract", isDirectory: true)
        for name in (try? fm.contentsOfDirectory(atPath: extract.path)) ?? [] where name.hasPrefix("RomFS.img.") && name.hasSuffix(".part") {
            try? fm.removeItem(at: extract.appendingPathComponent(name))
        }
    }

    init() { Self.sweepLeftovers() }

    func refresh() {
        guard ExportedGame.shadersAbsent, !busy else { return }
        library = ExportedGame.shaderLibrary()
        outdated = ExportedGame.shaderPackOutdated()
        if library == .ready, !outdated { phase = .idle }
    }

    /// The file the person picked (Files, AirDrop): validated by name, copied beside the app's own files under the name the core looks for, then installed.
    func importPack(from url: URL) {
        guard let tid = ExportedGame.titleId, let dest = ExportedGame.packTarURL, !busy else { return }
        let name = url.lastPathComponent
        if ShaderPackNames.isUnfinishedPackName(name) { phase = .failed(ShaderPackTransfer.unfinishedText); return }
        guard ShaderPackTransfer.isPackFileName(name) else {
            phase = .failed(String(localized: "Import du pack impossible : le nom doit être « <identifiant du titre>.shaders.tar »."))
            return
        }
        guard String(name.prefix(16)).uppercased() == tid.uppercased() else {
            phase = .failed(String(localized: "Ce pack est celui d'un autre jeu : il faut « \(tid.uppercased()).shaders.tar »."))
            return
        }
        // the tar already waiting in Documents (dropped there with Files): unpack it, no copy onto itself
        if url.standardizedFileURL.resolvingSymlinksInPath().path == dest.standardizedFileURL.resolvingSymlinksInPath().path {
            afterCopy(failure: nil, job: LongJob("player-shader-pack"))
            return
        }
        let scoped = url.startAccessingSecurityScopedResource()
        let part = Engine.documents.appendingPathComponent("\(dest.lastPathComponent).part")
        let job = LongJob("player-shader-pack")
        phase = .copying(0)
        Task.detached(priority: .userInitiated) { [weak self] in
            defer { if scoped { url.stopAccessingSecurityScopedResource() } }
            let fm = FileManager.default
            try? fm.removeItem(at: part)   // an import cut short: its room counts below
            var failure: String?
            // coordinated: a pack in iCloud Drive or another provider is downloaded first, as for RomFS.img
            var coordErr: NSError?
            var copyErr: Error?
            var spaceFailure: String?
            NSFileCoordinator().coordinate(readingItemAt: url, options: [], error: &coordErr) { readURL in
                let size = (try? readURL.resourceValues(forKeys: [.fileSizeKey]).fileSize).flatMap { Int64($0) } ?? 0
                // the copy and the unpacked library exist together for a moment (an unreadable pack is counted as its own size)
                let unpacked = max(size, ibuilder_shader_pack_unpacked_size(readURL.path))
                let need = size + unpacked + (256 << 20)
                let free = Engine.freeBytes
                if size > 0, free >= 0, free < need {
                    spaceFailure = String(localized: "Place insuffisante : il faut environ \(byteText(need)) libres pour ce pack.")
                    return
                }
                let poll = Self.pollSize(of: part, total: size) { [weak self] f in self?.phase = .copying(f) }
                defer { poll.cancel() }
                do {
                    try fm.copyItem(at: readURL, to: part)
                    // one step over a tar already there (same folder): removed first, a failed move or a kill in between left none
                    guard rename(part.path, dest.path) == 0 else { throw NSError(domain: NSPOSIXErrorDomain, code: Int(errno)) }
                } catch {
                    copyErr = error
                }
            }
            if let spaceFailure {
                try? fm.removeItem(at: part)
                failure = spaceFailure
            } else if let error = copyErr ?? coordErr {
                try? fm.removeItem(at: part)
                failure = String(localized: "Copie du pack impossible : \(error.localizedDescription)")
            }
            await MainActor.run {
                guard let self else { job.end(); return }
                self.afterCopy(failure: failure, job: job)
            }
        }
    }

    /// Unpacks the tar waiting in Documents (just copied, or dropped there with Files).
    func installWaiting() {
        guard !busy else { return }
        afterCopy(failure: nil, job: LongJob("player-shader-pack"))
    }

    private func afterCopy(failure: String?, job: LongJob) {
        if let failure {
            job.end()
            phase = .failed(failure)
            return
        }
        let tar = ExportedGame.packTarURL
        let tid = ExportedGame.titleId?.uppercased() ?? ""
        phase = .installing(0)
        // `install_shader_packs` unpacks into `<id>.part` beside the final folder: its growth is the progress
        let part = Engine.documents.appendingPathComponent("shaders/\(ExportedGame.cacheProfile)/\(tid).part", isDirectory: true)
        Task.detached(priority: .userInitiated) { [weak self] in
            if !tid.isEmpty { try? FileManager.default.removeItem(at: part) }
            let total = tar.map { max(0, ibuilder_shader_pack_unpacked_size($0.path)) } ?? 0   // what the folder grows to, not the size of the compressed file
            let need = total + (256 << 20)
            let free = Engine.freeBytes
            if total > 0, free >= 0, free < need {
                await MainActor.run {
                    job.end()
                    self?.phase = .failed(String(localized: "Place insuffisante : il faut environ \(byteText(need)) libres pour ce pack."))
                }
                return
            }
            let poll = Self.pollSize(of: part, total: total) { [weak self] f in self?.phase = .installing(f) }
            let before = ExportedGame.shaderPackIdentity()
            let why = ExportedGame.installShaderPack()
            let replaced = ExportedGame.shaderPackIdentity() != before
            poll.cancel()
            await MainActor.run {
                job.end()
                guard let self else { return }
                self.library = ExportedGame.shaderLibrary()
                self.outdated = ExportedGame.shaderPackOutdated()
                self.phase = why.map { Phase.failed($0) } ?? .idle
                if why == nil, self.library != .ready {
                    self.phase = .failed(String(localized: "Le pack de shaders est installé mais ce jeu n'y trouve pas sa bibliothèque : refais le pack avec la même version d'iBuilderNX."))
                } else if why == nil {
                    // a library is there: this export's, or still another version's
                    switch ExportInstallLogic.packProblem(outdated: self.outdated, replaced: replaced) {
                    case .refused: self.phase = .failed(String(localized: "Ce pack n'a pas été installé : le fichier est abîmé ou incomplet. Refais l'export dans iBuilderNX, puis importe le nouveau pack."))
                    case .otherVersion: self.phase = .failed(String(localized: "Ce pack est celui d'une autre version du jeu : importe celui qui a été écrit avec cet export."))
                    case nil: break
                    }
                }
            }
        }
    }

    /// Reports `size(of url) / total` twice a second until cancelled (a file, or a folder being filled).
    private nonisolated static func pollSize(of url: URL, total: Int64, _ report: @escaping @MainActor (Double) -> Void) -> Task<Void, Never> {
        Task.detached(priority: .utility) {
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: 500_000_000)
                if Task.isCancelled { break }
                let have = Storage.size(of: url)
                let f = total > 0 ? min(0.99, Double(have) / Double(total)) : 0
                await MainActor.run { report(f) }
            }
        }
    }
}

/// The card of `PlayerHome` that asks for the pack. Shown while the export has no library or another version's, with an always-visible progress bar.
struct PlayerShaderCard: View {
    @ObservedObject var pack: PlayerShaderPack
    @State private var picking = false
    @State private var importError: String?
    @Environment(\.gameAccent) private var gameAccent
    private var outdated: Bool { pack.ready && pack.outdated }

    private var barFraction: Double {
        switch pack.phase {
        case .copying(let f): return max(0.03, min(1, f))
        case .installing(let f): return max(0.03, min(1, f))
        case .failed: return 0
        case .idle: return pack.library == .tarWaiting ? 0.5 : 0.04
        }
    }

    private var statusText: String {
        switch pack.phase {
        case .copying(let f): return String(localized: "Copie du pack… \(Int(f * 100)) %")
        case .installing(let f): return String(localized: "Installation des shaders… \(Int(f * 100)) %")
        case .failed: return String(localized: "Import à vérifier")
        case .idle:
            return pack.library == .tarWaiting
                ? String(localized: "Pack prêt à être installé")
                : String(localized: "En attente du pack .shaders.tar")
        }
    }

    private var pctText: String {
        switch pack.phase {
        case .copying(let f), .installing(let f): return "\(Int(f * 100)) %"
        default: return pack.library == .tarWaiting ? "50 %" : "0 %"
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 11) {
            HStack(spacing: 8) {
                Image(systemName: "sparkles")
                    .font(.system(size: 14, weight: .bold))
                    .foregroundStyle(Theme.warn)
                Text(outdated ? "Shaders à mettre à jour" : "Préparation des shaders requise")
                    .font(Theme.display(15, .bold))
                    .foregroundStyle(Theme.text)
                Spacer()
                InfoHintButton(
                    title: "Pack de shaders requis",
                    message: what + "\n\n" + how
                )
            }

            if outdated {
                Text(what)
                    .font(Theme.body(12))
                    .foregroundStyle(Theme.muted)
                    .fixedSize(horizontal: false, vertical: true)
            }

            VStack(alignment: .leading, spacing: 6) {
                HStack {
                    Text(statusText)
                        .font(Theme.body(12, .semibold))
                        .foregroundStyle(pack.busy ? gameAccent : Theme.warn)
                    Spacer()
                    Text(pctText)
                        .font(.system(size: 12, weight: .bold, design: .monospaced))
                        .foregroundStyle(Theme.text)
                }
                ProgressBar(value: barFraction, height: 7, tint: gameAccent)
            }

            if case .failed(let why) = pack.phase {
                Text(why)
                    .font(Theme.body(12, .medium))
                    .foregroundStyle(Theme.error)
                    .fixedSize(horizontal: false, vertical: true)
            } else if let importError {
                Text(importError)
                    .font(Theme.body(12, .medium))
                    .foregroundStyle(Theme.error)
                    .fixedSize(horizontal: false, vertical: true)
            }

            if !pack.busy {
                buttons
            }
        }
        .padding(16)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(
            RoundedRectangle(cornerRadius: 20, style: .continuous)
                .fill(.ultraThinMaterial)
                .overlay(RoundedRectangle(cornerRadius: 20, style: .continuous).fill(Theme.surface.opacity(0.65)))
                .overlay(RoundedRectangle(cornerRadius: 20, style: .continuous).strokeBorder(Theme.warn.opacity(0.45), lineWidth: 1))
        )
        .safeFileImporter(isPresented: $picking, allowedContentTypes: [.data]) { result in
            switch result {
            case .success(let url):
                importError = nil
                pack.importPack(from: url)
            case .failure(let err):
                let nsErr = err as NSError
                if nsErr.domain != NSCocoaErrorDomain || nsErr.code != NSUserCancelledError {
                    importError = err.localizedDescription
                }
            }
        }
        .accessibilityIdentifier("player-shader-card")
    }

    private var buttons: some View {
        VStack(alignment: .leading, spacing: 8) {
            if pack.library == .tarWaiting {
                CapsuleButton(title: "Installer le pack", symbol: "arrow.down.doc", height: 42, font: 14) {
                    pack.installWaiting()
                }
                .accessibilityIdentifier("player-shader-install")
            }
            CapsuleButton(
                title: "Importer le pack de shaders…",
                symbol: "square.and.arrow.down",
                kind: pack.library == .tarWaiting ? .secondary : .primary,
                height: 42,
                font: 14
            ) {
                picking = true
            }
            .accessibilityIdentifier("player-shader-import")
        }
    }

    /// Two whole sentences, two keys per case (docs/LOCALIZATION.md: never glue fragments).
    private var what: String {
        if outdated {
            return String(localized: "Les shaders importés ne sont pas ceux de cette version du jeu : des objets peuvent manquer à l'écran. Importe le pack écrit avec cet export.")
        }
        let size = ExportedGame.omittedShaderBytes
        let count = ExportedGame.shaderCount
        if size > 0, count > 0 {
            return String(localized: "Sans sa bibliothèque de shaders (environ \(byteText(size)), \(count) shaders), ce jeu ne dessinerait rien : il ne démarre donc pas.")
        } else if size > 0 {
            return String(localized: "Sans sa bibliothèque de shaders (environ \(byteText(size))), ce jeu ne dessinerait rien : il ne démarre donc pas.")
        }
        return String(localized: "Sans sa bibliothèque de shaders, ce jeu ne dessinerait rien : il ne démarre donc pas.")
    }

    private var how: String {
        let id = ExportedGame.titleId?.uppercased() ?? ""
        return pack.library == .tarWaiting
            ? String(localized: "Le pack « \(id).shaders.tar » est dans cette app : installe-le.")
            : String(localized: "Cette app ne peut pas les traduire elle-même. Le fichier « \(id).shaders.tar » est dans iBuilderNX : Fichiers › Sur mon \(DeviceCompat.deviceWord) › iBuilderNX › Exports › \(ExportedGame.companionFolder ?? id). Importe-le ici.")
    }
}
