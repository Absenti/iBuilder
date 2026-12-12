import SwiftUI

/// Obsidian Minimal storage section with expandable per-game accordion rows.
struct ObsidianStorageSection: View {
    var onChanged: (() -> Void)? = nil
    @State private var categories: [Storage.CategoryBreakdown] = []
    @State private var expanded: Set<Storage.CategoryKind> = []
    @State private var freeBytes: Int64 = Engine.freeBytes
    @State private var notice = ""
    @State private var deletingEntry: Storage.GameBreakdownEntry? = nil
    @State private var loading = true
    /// « Vider » asked: the category waiting for its confirmation
    @State private var clearing: Storage.CategoryBreakdown? = nil
    @ObservedObject private var prep = ShaderPrep.shared
    @ObservedObject private var uploads = UploadStore.shared

    /// A build, a game or a shader preparation runs: they read `extract/`, the shader cache and write the exports, so nothing is emptied under them
    /// (nor while an earlier delete still runs, `prep.clearing`).
    private var busy: Bool { prep.busyElsewhere || prep.current != nil || prep.clearing || RunJournal.running }

    /// `busy`, and for the exports an upload of one of their files (IPA, save copy, JKSV zip) too: « Vider » deleted the file it was sending.
    private func busy(for kind: Storage.CategoryKind) -> Bool {
        guard !busy else { return true }
        guard kind == .exports else { return false }
        let dir = Engine.documents.appendingPathComponent("Exports").resolvingSymlinksInPath().path + "/"
        return uploads.jobs.values.contains { job in
            // an upload's key is `<kind>|<path>` (`UploadStore.key`)
            guard let bar = job.key.firstIndex(of: "|") else { return false }
            return URL(fileURLWithPath: String(job.key[job.key.index(after: bar)...])).resolvingSymlinksInPath().path.hasPrefix(dir)
        }
    }

    /// `busy`, and for one export an upload of that file (or of a file inside that folder): the trash deleted the file it was sending.
    private func busy(for entry: Storage.GameBreakdownEntry) -> Bool {
        guard !busy else { return true }
        guard entry.id.hasPrefix("export:"), let path = entry.deletablePath else { return false }
        let target = URL(fileURLWithPath: path).resolvingSymlinksInPath().path
        return uploads.jobs.values.contains { job in
            // an upload's key is `<kind>|<path>` (`UploadStore.key`)
            guard let bar = job.key.firstIndex(of: "|") else { return false }
            let sent = URL(fileURLWithPath: String(job.key[job.key.index(after: bar)...])).resolvingSymlinksInPath().path
            return sent == target || sent.hasPrefix(target + "/")
        }
    }

    /// What « Vider » really deletes: the shaders' `shadercache/` and the builds' `extract/` only (the alert announced the whole category: the packs, or
    /// every game's build, several GB), the exports all of them.
    private func clearableBytes(_ cat: Storage.CategoryBreakdown) -> Int64 {
        switch cat.kind {
        case .shaders: return cat.entries.first { $0.id == "shader:cache" }?.bytes ?? 0
        case .builds: return cat.entries.first { $0.id == "build:extract" }?.bytes ?? 0
        default: return cat.bytes
        }
    }

    private var totalUsed: Int64 { categories.reduce(0) { $0 + $1.bytes } }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            VStack(alignment: .leading, spacing: 8) {
                HStack(alignment: .firstTextBaseline) {
                    Text(totalUsed > 0 ? String(localized: "\(byteText(totalUsed)) utilisés") : String(localized: "0 octet utilisé"))
                        .font(Theme.display(22, .bold))
                        .foregroundStyle(Theme.text)
                    Spacer()
                    Text("Libre : \(byteText(freeBytes))")
                        .font(Theme.body(12, .semibold))
                        .foregroundStyle(Theme.muted)
                }

                GeometryReader { g in
                    let denom = Double(max(1, totalUsed + freeBytes))
                    HStack(spacing: 2) {
                        ForEach(categories) { cat in
                            if cat.bytes > 0 {
                                RoundedRectangle(cornerRadius: 2)
                                    .fill(color(for: cat.kind))
                                    .frame(width: max(3, g.size.width * Double(cat.bytes) / denom))
                            }
                        }
                        if freeBytes > 0 {
                            RoundedRectangle(cornerRadius: 2)
                                .fill(Color.white.opacity(0.10))
                                .frame(maxWidth: .infinity)
                        }
                    }
                    .clipShape(Capsule())
                }
                .frame(height: 6)
            }

            if !notice.isEmpty {
                Text(notice)
                    .font(Theme.body(12, .medium))
                    .foregroundStyle(Theme.ok)
            }

            if loading && categories.isEmpty {
                ProgressView()
                    .tint(Theme.accent)
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 16)
            } else {
                VStack(spacing: 0) {
                    ForEach(Array(categories.enumerated()), id: \.element.id) { idx, cat in
                        if idx > 0 { Hairline() }
                        categoryBlock(cat)
                    }
                }
                .background(
                    RoundedRectangle(cornerRadius: 16, style: .continuous)
                        .fill(Theme.surface)
                        .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).strokeBorder(Theme.line))
                )
            }
        }
        .onAppear { reload() }
        .alert("Supprimer « \(deletingEntry?.title ?? "") » ?",
               isPresented: Binding(get: { deletingEntry != nil }, set: { if !$0 { deletingEntry = nil } })) {
            Button("Supprimer", role: .destructive) {
                // the state may have changed while the confirmation was up
                guard !busy else {
                    notice = String(localized: "Un build, un jeu ou une préparation de shaders est en cours : rien n'est vidé.")
                    deletingEntry = nil
                    return
                }
                if let e = deletingEntry {
                    deletingEntry = nil
                    guard !busy(for: e) else {
                        notice = String(localized: "Un envoi de ce fichier est en cours : il n'est pas supprimé.")
                        return
                    }
                    Task {
                        let r = await Storage.deleteEntryOutcome(e)
                        notice = r.error.map { String(localized: "Suppression impossible : \($0)") } ?? String(localized: "Libéré : \(byteText(r.freed))")
                        reload()
                        onChanged?()
                    }
                }
            }
            Button("Annuler", role: .cancel) { deletingEntry = nil }
        } message: {
            Text("Ce fichier ou cache sera supprimé de cet \(DeviceCompat.deviceWord).")
        }
        .alert("Vider « \(clearing?.title ?? "") » ?",
               isPresented: Binding(get: { clearing != nil }, set: { if !$0 { clearing = nil } })) {
            Button("Vider", role: .destructive) {
                if let c = clearing { clearCategory(c) }
                clearing = nil
            }
            Button("Annuler", role: .cancel) { clearing = nil }
        } message: {
            Text("\(byteText(clearing.map(clearableBytes) ?? 0)) seront supprimés de cet \(DeviceCompat.deviceWord). Cela ne peut pas être annulé.")
        }
    }

    @ViewBuilder
    private func categoryBlock(_ cat: Storage.CategoryBreakdown) -> some View {
        let isOpen = expanded.contains(cat.kind)
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                Button {
                    guard !cat.entries.isEmpty else { return }
                    withAnimation(.snappy(duration: 0.22)) {
                        if isOpen { expanded.remove(cat.kind) } else { expanded.insert(cat.kind) }
                    }
                } label: {
                    HStack(spacing: 10) {
                        Circle()
                            .fill(color(for: cat.kind))
                            .frame(width: 8, height: 8)
                        Text(cat.title)
                            .font(Theme.body(15, .medium))
                            .foregroundStyle(Theme.text)
                        Text(cat.bytes > 0 ? byteText(cat.bytes) : "0 o")
                            .font(.system(size: 12, weight: .semibold, design: .monospaced))
                            .foregroundStyle(Theme.muted)
                            .padding(.horizontal, 8)
                            .padding(.vertical, 3)
                            .background(Capsule().fill(Theme.raised))
                        Spacer()
                        if !cat.entries.isEmpty {
                            Image(systemName: "chevron.right")
                                .font(.system(size: 11, weight: .semibold))
                                .foregroundStyle(Theme.dim)
                                .rotationEffect(.degrees(isOpen ? 90 : 0))
                        }
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)

                if let clearAction = quickClearTitle(for: cat) {
                    Button(clearAction) {
                        clearing = cat
                    }
                    .font(Theme.body(12, .semibold))
                    .foregroundStyle(Theme.error)
                    .buttonStyle(.plain)
                    .disabled(busy(for: cat.kind))
                    .opacity(busy(for: cat.kind) ? 0.4 : 1)
                }
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 13)

            if isOpen && !cat.entries.isEmpty {
                VStack(spacing: 0) {
                    ForEach(cat.entries) { entry in
                        Divider().overlay(Theme.line).padding(.leading, 32)
                        HStack(spacing: 10) {
                            VStack(alignment: .leading, spacing: 2) {
                                Text(entry.title)
                                    .font(Theme.body(13, .medium))
                                    .foregroundStyle(Theme.text)
                                    .lineLimit(1)
                                if let sub = entry.subtitle, !sub.isEmpty {
                                    Text(sub)
                                        .font(.system(size: 11, design: .monospaced))
                                        .foregroundStyle(Theme.dim)
                                        .lineLimit(1)
                                }
                            }
                            Spacer(minLength: 6)
                            Text(byteText(entry.bytes))
                                .font(.system(size: 12, design: .monospaced))
                                .foregroundStyle(Theme.muted)
                            if entry.deletablePath != nil {
                                Button { deletingEntry = entry } label: {
                                    Image(systemName: "trash")
                                        .font(.system(size: 12, weight: .semibold))
                                        .foregroundStyle(Theme.error.opacity(0.85))
                                        .frame(width: 28, height: 28)
                                        .background(Circle().fill(Theme.error.opacity(0.12)))
                                }
                                .buttonStyle(.plain)
                                .disabled(busy(for: entry))
                                .opacity(busy(for: entry) ? 0.4 : 1)
                                .accessibilityLabel("Supprimer \(entry.title)")
                            }
                        }
                        .padding(.leading, 32)
                        .padding(.trailing, 14)
                        .padding(.vertical, 9)
                        .background(Theme.ground.opacity(0.35))
                    }
                }
            }
        }
    }

    private func color(for kind: Storage.CategoryKind) -> Color {
        switch kind {
        case .games: return Theme.accent
        case .builds: return Theme.ok
        case .shaders: return Color(hex: 0xA855F7)
        case .saves: return Theme.warn
        case .exports: return Theme.muted
        }
    }

    private func quickClearTitle(for cat: Storage.CategoryBreakdown) -> String? {
        guard clearableBytes(cat) > 0 else { return nil }
        switch cat.kind {
        case .shaders:
            return FileManager.default.fileExists(atPath: Engine.documents.appendingPathComponent("shadercache").path)
                ? String(localized: "Vider") : nil
        case .builds:
            return FileManager.default.fileExists(atPath: Engine.documents.appendingPathComponent("extract").path)
                ? String(localized: "Vider") : nil
        case .exports:
            return String(localized: "Vider")
        default:
            return nil
        }
    }

    private func clearCategory(_ cat: Storage.CategoryBreakdown) {
        let kind = cat.kind
        // the state may have changed while the confirmation was up
        guard !busy else {
            notice = String(localized: "Un build, un jeu ou une préparation de shaders est en cours : rien n'est vidé.")
            return
        }
        guard !busy(for: kind) else {
            notice = String(localized: "Un envoi d'un export est en cours : les exports ne sont pas vidés.")
            return
        }
        // the size the alert announced, not walked again
        let bytes = clearableBytes(cat)
        Task {
            let r: Storage.FreeOutcome
            switch kind {
            case .shaders: r = await Storage.clearShaderCacheOutcome(bytes: bytes)
            case .builds: r = await Storage.clearExtractOutcome(bytes: bytes)
            case .exports: r = await Storage.clearExportsOutcome(bytes: bytes)
            default: r = Storage.FreeOutcome(freed: 0, error: nil)
            }
            notice = r.error.map { String(localized: "Suppression impossible : \($0)") } ?? String(localized: "Libéré : \(byteText(r.freed))")
            reload()
            onChanged?()
        }
    }

    private func reload() {
        loading = categories.isEmpty
        freeBytes = Engine.freeBytes
        Task.detached(priority: .userInitiated) {
            let cats = Storage.detailedBreakdown()
            await MainActor.run {
                self.categories = cats
                self.freeBytes = Engine.freeBytes
                self.loading = false
            }
        }
    }
}

/// Pushed Obsidian Minimal storage details page from SettingsHome.
struct StoragePage: View {
    @EnvironmentObject private var library: LibraryStore

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                Text("Stockage")
                    .font(Theme.display(26, .bold))
                    .foregroundStyle(Theme.text)
                Text("Touche une catégorie pour afficher le détail par jeu.")
                    .font(Theme.body(12))
                    .foregroundStyle(Theme.muted)
                ObsidianStorageSection {
                    library.refresh()
                }
            }
            .padding(.horizontal, Theme.inset)
            .padding(.top, 12)
            .padding(.bottom, 28)
            .frame(maxWidth: 700)
            .frame(maxWidth: .infinity)
        }
        .background(Theme.ground.ignoresSafeArea())
        .navigationTitle("Stockage")
        .navigationBarTitleDisplayMode(.inline)
        .preferredColorScheme(.dark)
    }
}
