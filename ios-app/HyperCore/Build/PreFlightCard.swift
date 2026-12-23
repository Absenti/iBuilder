import SwiftUI

/// « Contrôle pré-vol » of a game that is not built yet: the keys, the room the build is likely to need, and whether this iPhone can run it.
///
/// The room is an ESTIMATE and says so: the game's own files stay where they are (a .nsp, .xci or .nsz is mounted in place; a .nup is unpacked, about 1.1 times its size),
/// but the build then writes the game's shader library (about 2 GB, up to 11 GB on the biggest games) and the translation cache (up to 4 GB when it is kept).  A format
/// that the build cannot read is reported by the diagnostic after a failure, not guessed here.  The card is hidden while a build runs or is paused: it answers « can I start? ».
struct PreFlightCard: View {
    let item: ShelfItem
    @EnvironmentObject private var library: LibraryStore
    @EnvironmentObject private var chain: ChainRunner
    /// measured off the main thread: the library already prepared for this game, if any
    @State private var shaderBytes: Int64 = 0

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
        // a .nup is read whole and a dump folder is packed whole into RomFS.img: both need about their own size
        let game: Int64 = kind == "NUP" || kind == "DUMP" ? max(Int64(Double(item.size) * 1.1), 512 << 20) : 512 << 20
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
                        caption: String(localized: "Estimation : jeu extrait \(byteText(est.game)) · shaders \(byteText(est.shaders)) · cache de traduction \(byteText(est.cache)). Libre : \(byteText(free))."))
                    Hairline()
                    row("Cet \(DeviceCompat.deviceWord)", value: DeviceCompat.canRun ? String(localized: "Compatible") : String(localized: "Incompatible"), ok: DeviceCompat.canRun,
                        caption: DeviceCompat.canRun ? nil : DeviceCompat.blockReason)
                }
            }
            .task(id: item.titleId) { await measure() }
        }
    }

    private func measure() async {
        guard let tid = item.titleId, !tid.isEmpty else { return }
        let bytes = await Task.detached(priority: .utility) { () -> Int64 in
            let shaders = Engine.documents.appendingPathComponent("shaders")
            let fm = FileManager.default
            let caches = (try? fm.contentsOfDirectory(at: shaders, includingPropertiesForKeys: nil)) ?? []
            return caches.reduce(Int64(0)) { $0 + Storage.sizeOffMain($1.appendingPathComponent(tid.uppercased())) }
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
