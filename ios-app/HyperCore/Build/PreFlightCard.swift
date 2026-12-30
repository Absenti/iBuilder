import SwiftUI

/// « Contrôle pré-vol » of a game that is not built yet: the keys, the room the build is likely to need, and whether this iPhone can run it.
///
/// The room is an ESTIMATE and says so: the game's own files stay where they are (a .nup, .nsp, .xci or block .nsz is read in place; a solid .nsz is written out, `solidBytes`;
/// a dump folder is packed, about 1.1 times its size; a file opened in place is extracted whole, `BuildScreenLogic.gameBytes`),
/// but the build then writes the game's shader library (about 2 GB, up to 11 GB on the biggest games) and the translation cache (up to 4 GB when it is kept).  A format
/// that the build cannot read is reported by the diagnostic after a failure, not guessed here.  The card is hidden while a build runs or is paused: it answers « can I start? ».
struct PreFlightCard: View {
    let item: ShelfItem
    @EnvironmentObject private var library: LibraryStore
    @EnvironmentObject private var chain: ChainRunner
    /// measured off the main thread: the library already prepared for this game, if any
    @State private var shaderBytes: Int64 = 0
    /// measured with it: what the build writes for a .nup's own files; nil: another kind, or not readable
    @State private var nupBytes: Int64?
    /// and what solid .nsz / .xcz files among the game, its update and its DLC make the build write
    @State private var solid: (program: Int64?, dlc: Int64) = (nil, 0)

    /// The game's file, or the update this build would take (`Shelf.startNow`), lies outside Documents: the RomFS cannot be mounted there.
    private var openedInPlace: Bool {
        item.external != nil || (Shelf.externalUpdate(for: item.titleId, library: library) != nil && Shelf.updateFile(forTitleId: item.titleId, library: library) == nil)
    }

    private var kind: String { item.kind.uppercased() }
    private var needsKeys: Bool { ["NSP", "XCI", "NSZ", "XCZ"].contains(kind) }
    private var keysOK: Bool { !needsKeys || library.keysPresent }

    private struct Estimate {
        var game: Int64
        var shaders: Int64
        var cache: Int64
        var total: Int64 { game + shaders + cache }
    }

    private var estimate: Estimate {
        let game = BuildScreenLogic.gameBytes(kind: kind, size: item.size, openedInPlace: openedInPlace, measured: nupBytes ?? solid.program) + solid.dlc
        // stage 3 refuses to start under `shader_free_gib` (8 GB: the translation's work plus its library), whatever the game
        let shaders = max(shaderBytes, 8 << 30)
        let cache: Int64 = AppSettings.bool("shader_cache_keep", default: false) ? 4 << 30 : 512 << 20
        return Estimate(game: game, shaders: shaders, cache: cache)
    }

    private var visible: Bool { !chain.running && chain.pausedContainer == nil && item.state == .notBuilt }

    var body: some View {
        if visible {
            let est = estimate
            let free = library.freeBytes
            let spaceOK = free >= est.total + (512 << 20)
            VStack(alignment: .leading, spacing: 10) {
                SectionLabel(title: "Contrôle pré-vol")
                GroupCard {
                    row("Clés Switch", value: needsKeys ? (keysOK ? String(localized: "Présentes") : String(localized: "Manquantes")) : String(localized: "Non requises"), ok: keysOK,
                        caption: needsKeys && !keysOK ? String(localized: "Importe prod.keys dans Réglages › Clés.") : nil)
                    Hairline()
                    row("Espace pour le build", value: "≈ \(byteText(est.total))", ok: spaceOK,
                        caption: (shaderBytes == 0
                            ? String(localized: "Estimation : jeu extrait \(byteText(est.game)) · shaders au moins \(byteText(est.shaders)) · cache de traduction \(byteText(est.cache)). Libre : \(byteText(free)).")
                            : String(localized: "Estimation : jeu extrait \(byteText(est.game)) · shaders \(byteText(est.shaders)) · cache de traduction \(byteText(est.cache)). Libre : \(byteText(free))."))
                            + (BuildScreenLogic.movingSparesExtraction(kind: kind, openedInPlace: openedInPlace, measured: nupBytes, size: item.size, solid: solid.program != nil) ? "\n" + String(localized: "Fichier ouvert sur place : le jeu est extrait en entier. Mets-le dans « games » pour l'éviter.") : ""))
                    Hairline()
                    row("Cet \(DeviceCompat.deviceWord)", value: DeviceCompat.canRun ? String(localized: "Compatible") : String(localized: "Incompatible"), ok: DeviceCompat.canRun,
                        caption: DeviceCompat.canRun ? nil : DeviceCompat.blockReason)
                }
            }
            .task(id: item.titleId) { await measure() }
            .task(id: item.id) { await measureNup() }
            .task(id: "\(item.id)|\(library.imports.count)|\(library.externals.count)") { await measureSolid() }
        }
    }

    /// A cloud file that is not on the device is left alone: one read would download all of it.
    private func measureNup() async {
        nupBytes = nil
        guard kind == "NUP" else { return }
        let path = item.importEntry?.id, external = item.external
        let bytes = await Task.detached(priority: .utility) { () -> Int64? in
            func look(_ path: String) -> Int64? {
                var st = stat()
                guard stat(path, &st) == 0, st.st_flags & UInt32(SF_DATALESS) == 0 else { return nil }
                return Engine.nupGameBytes(path: path)
            }
            if let path { return look(path) }
            return external.flatMap { ExternalLibrary.withURL($0) { look($0.path) } ?? nil }
        }.value
        if !Task.isCancelled { nupBytes = bytes }
    }

    /// The files `Shelf.startNow` hands the build: the game, its update, its DLC.
    private func measureSolid() async {
        solid = (nil, 0)
        enum Source: Sendable {
            case file(String)
            case external(ExternalGame)
        }
        let tid = item.game?.id ?? item.titleId
        var base: Source?
        if needsKeys { base = item.importEntry.map { .file($0.id) } ?? item.external.map { .external($0) } }
        let own = item.importEntry.map { Shelf.updateFile(for: $0, library: library) } ?? Shelf.updateFile(forTitleId: tid, library: library)
        let update: Source? = own.map { .file($0.path) } ?? Shelf.externalUpdate(for: tid, library: library).map { .external($0) }
        let dlcID = tid ?? item.fileName.flatMap { FolderScan.titleId(in: $0) }
        let attached = DLCStore.configValue(for: dlcID).split(separator: "|").map { Source.file(String($0)) }
        let dlcs = attached + Shelf.externalDLCs(for: tid, library: library).map { Source.external($0) }
        let found = await Task.detached(priority: .utility) { () -> (program: Int64?, dlc: Int64) in
            func look(_ path: String) -> BuildScreenLogic.NcaBytes? {
                var st = stat()
                guard stat(path, &st) == 0, st.st_flags & UInt32(SF_DATALESS) == 0 else { return nil }
                return Engine.ncaBytes(path: path)
            }
            func bytes(_ source: Source) -> BuildScreenLogic.NcaBytes? {
                switch source {
                case .file(let path): look(path)
                case .external(let game): ExternalLibrary.withURL(game) { look($0.path) } ?? nil
                }
            }
            return BuildScreenLogic.solidBytes(base: base.flatMap(bytes), update: update.flatMap(bytes), dlcs: dlcs.compactMap(bytes))
        }.value
        if !Task.isCancelled { solid = found }
    }

    private func measure() async {
        guard let tid = item.titleId, !tid.isEmpty else { return }
        let bytes = await Task.detached(priority: .utility) { () -> Int64 in
            let shaders = Engine.documents.appendingPathComponent("shaders")
            let fm = FileManager.default
            let caches = (try? fm.contentsOfDirectory(at: shaders, includingPropertiesForKeys: nil)) ?? []
            return caches.reduce(Int64(0)) { $0 + Storage.size(of: $1.appendingPathComponent(tid.uppercased())) }
        }.value
        shaderBytes = bytes
    }

    /// The metrics of a `ListRow` (16 / 13 padding, 16-pt title, 12-pt caption), with a status mark instead of a symbol.
    private func row(_ title: LocalizedStringKey, value: String, ok: Bool, caption: String?) -> some View {
        HStack(spacing: 12) {
            Image(systemName: ok ? "checkmark.circle.fill" : "exclamationmark.triangle.fill")
                .font(.system(size: 15, weight: .medium)).foregroundStyle(ok ? Theme.ok : Theme.warn).frame(width: 22)
            VStack(alignment: .leading, spacing: 2) {
                Text(title).font(Theme.display(16, .medium)).foregroundStyle(Theme.text)
                if let caption { Text(caption).font(Theme.body(12)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true) }
            }
            Spacer(minLength: 8)
            Text(value).font(Theme.body(14)).foregroundStyle(ok ? Theme.muted : Theme.warn).multilineTextAlignment(.trailing)
        }
        .padding(.horizontal, 16).padding(.vertical, 13)
    }
}
