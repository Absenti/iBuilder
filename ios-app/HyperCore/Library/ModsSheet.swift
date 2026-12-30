import SwiftUI
import UniformTypeIdentifiers

/// « Mods et cheats » of one game (the reference app's `GameAppModsViewController`): a switch per mod, per `.pchtxt`
/// patch block and per cheat; « Ajouter… » reads a `.zip` or a folder (Atmosphere, Ryujinx / yuzu or loose layouts) and
/// keeps only what belongs to this game; delete.  It changes files only: the build chain applies them, and the sheet says
/// which kind needs a rebuild (code patches) and which does not (RomFS files and cheats, read at each start).
struct ModsSheet: View {
    let name: String
    let titleId: String
    /// the game has a build on this iPhone: a change of its code patches then needs a rebuild
    let built: Bool
    let onRebuild: () -> Void

    private static var hookDone = false

    @Environment(\.dismiss) private var dismiss
    @Environment(\.gameAccent) private var gameAccent
    @State private var mods: [Mods.Mod] = []
    @State private var changed = false
    @State private var picking = false
    @State private var importing = false
    @State private var report: (title: String, text: String)?
    @State private var deleting: Mods.Mod?
    @State private var buildIDs: [String] = []
    @State private var cheatNotes: [String: ModsReportLogic.Cheats] = [:]
    @State private var conflictNotes: [String: [ModsReportLogic.Conflict]] = [:]
    @State private var fileConflictNotes: [String: [ModsReportLogic.FileConflict]] = [:]
    @State private var fileConflictTurn = 0
    @State private var unappliedNotes: [String: ModsReportLogic.Unapplied] = [:]

    var body: some View {
        ZStack(alignment: .bottom) {
            Theme.sheet.ignoresSafeArea()
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    header
                    summaryCard
                    if mods.isEmpty {
                        Text("Aucun mod installé pour \(name).")
                            .font(Theme.body(13))
                            .foregroundStyle(Theme.muted)
                            .padding(16)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous).fill(Theme.surface))
                    } else {
                        ForEach(Array(mods.enumerated()), id: \.element.id) { index, mod in
                            card(mod, index: index)
                        }
                    }
                }
                .padding(.horizontal, 20)
                .padding(.top, 14)
                .padding(.bottom, 92)
            }
            .scrollIndicators(.hidden)

            bottomAddBar
        }
        .preferredColorScheme(.dark)
        .onAppear {
            buildIDs = Mods.buildIDs(titleId: titleId)
            reload()
            // `-modsImport <path under Documents>` (a launch argument, so only a developer can pass it): the same import as the
            // picker's, for the simulator, whose Files picker shows only the provider's root.
            let args = ProcessInfo.processInfo.arguments
            if !Self.hookDone, let i = args.firstIndex(of: "-modsImport"), i + 1 < args.count {
                Self.hookDone = true
                run(URL(fileURLWithPath: args[i + 1], relativeTo: Engine.documents).standardizedFileURL)
            }
        }
        .safeFileImporter(isPresented: $picking, allowedContentTypes: [.zip, .folder]) { result in
            switch result {
            case .success(let url):
                run(url)
            case .failure(let error):
                if (error as? CocoaError)?.code != .userCancelled {
                    report = (String(localized: "Non ajouté"), error.localizedDescription)
                }
            }
        }
        .alert(report?.title ?? "", isPresented: Binding(get: { report != nil }, set: { if !$0 { report = nil } })) {
            Button("OK") { report = nil }
        } message: { Text(report?.text ?? "") }
        .alert("Supprimer \(deleting?.name ?? "") ?", isPresented: Binding(get: { deleting != nil }, set: { if !$0 { deleting = nil } })) {
            Button("Supprimer", role: .destructive) {
                if let m = deleting {
                    if let why = Mods.delete(titleId: titleId, mod: m.name) { report = (String(localized: "Non supprimé"), why) }
                    else { RunJournal.app("mods : \(m.name) supprimé") }
                    reload()
                }
                deleting = nil
            }
            Button("Annuler", role: .cancel) { deleting = nil }
        } message: { Text("Ses fichiers sont retirés de cet \(DeviceCompat.deviceWord). L'archive ou le dossier d'où il vient n'est pas touché.") }
    }

    // MARK: Parts

    private var header: some View {
        HStack(alignment: .top, spacing: 10) {
            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 6) {
                    Text("Mods et cheats").font(Theme.display(22, .bold)).foregroundStyle(Theme.text)
                    InfoHintButton(
                        title: "Formats & application des mods",
                        message: "Prend en charge les dossiers Atmosphere (atmosphere/contents/<ID>/romfs, exefs, cheats), Ryujinx, yuzu, ainsi que les patchs .pchtxt / .ips en .zip ou dossier.\n\nLes patchs et les cheats qui modifient le code demandent une reconstruction. Les fichiers RomFS et les autres cheats s'appliquent au prochain lancement."
                    )
                }
                Text(name).font(Theme.body(13)).foregroundStyle(Theme.muted).lineLimit(2)
                if !buildIDs.isEmpty {
                    Text("Build ID : \(buildIDs.joined(separator: ", "))")
                        .font(.system(size: 11, design: .monospaced)).foregroundStyle(Theme.dim)
                        .lineLimit(2).textSelection(.enabled)
                }
            }
            Spacer()
            RoundIconButton(symbol: "xmark", size: 36, label: "Fermer") { dismiss() }
        }
    }

    private var summaryCard: some View {
        let activeCount = mods.filter(\.enabled).count
        return VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text(activeCount == 1 ? String(localized: "1 mod actif") : String(localized: "\(activeCount) mods actifs"))
                    .font(Theme.body(14, .semibold))
                    .foregroundStyle(Theme.text)
                Spacer()
                Text(mods.count == 1 ? String(localized: "1 installé") : String(localized: "\(mods.count) installés"))
                    .font(Theme.body(12, .medium))
                    .foregroundStyle(Theme.muted)
            }
            if changed {
                HStack(spacing: 10) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .font(.system(size: 12, weight: .bold))
                        .foregroundStyle(Theme.warn)
                    // an exported app cannot rebuild: its code patches are the ones built into it, only RomFS files and cheats change here
                    Text(ExportedGame.isPlayer
                         ? "Les patchs de code sont ceux choisis à l'export : ces interrupteurs ne les changent pas. Remets-les comme ils étaient, ou change-les dans iBuilderNX puis réexporte."
                         : (built ? "Patchs de code modifiés : reconstruction requise" : "Appliqués au prochain build"))
                        .font(Theme.body(12, .medium))
                        .foregroundStyle(Theme.warn)
                        .fixedSize(horizontal: false, vertical: true)
                    Spacer(minLength: 4)
                    if built && !ExportedGame.isPlayer {
                        Button("Reconstruire") { dismiss(); onRebuild() }
                            .font(Theme.display(12, .bold))
                            .foregroundStyle(Theme.onAccent)
                            .padding(.horizontal, 10)
                            .padding(.vertical, 6)
                            .background(Capsule().fill(Theme.warn))
                            .buttonStyle(.plain)
                    }
                }
                .padding(10)
                .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Theme.warn.opacity(0.12)))
                .accessibilityIdentifier("mods-note")
            } else if codeLocked, mods.contains(where: hasCode) {
                Text("Les patchs de code sont ceux choisis à l'export : ils se changent dans iBuilderNX, puis en réexportant. Les fichiers RomFS et les cheats se changent ici.")
                    .font(Theme.body(12))
                    .foregroundStyle(Theme.dim)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityIdentifier("mods-note")
            } else if !ExportedGame.isPlayer, !mods.contains(where: { $0.enabled && unappliedNotes[$0.name] != nil }) {
                Text("Rien à reconstruire : les patchs actifs sont à jour.")
                    .font(Theme.body(12))
                    .foregroundStyle(Theme.dim)
                    .accessibilityIdentifier("mods-note")
            }
        }
        .padding(14)
        .cardSurface()
    }

    /// In an exported app the code patches are baked into the game: a switch that says « off » would not turn them off, and a mod with files too would be left half on.  Free again while the
    /// choices differ from what is baked, so that they can be put back.
    private var codeLocked: Bool { ExportedGame.isPlayer && !changed }

    private func hasCode(_ mod: Mods.Mod) -> Bool { mod.exefsFiles > 0 || !mod.patches.isEmpty }

    private var bottomAddBar: some View {
        CapsuleButton(title: importing ? "Lecture en cours…" : "Ajouter un mod…", symbol: "plus.square.on.square", height: 50,
                      enabled: !importing) { picking = true }
            .accessibilityIdentifier("mods-add")
            .padding(.horizontal, 20)
            .padding(.vertical, 10)
            .background(.ultraThinMaterial)
    }

    private func card(_ mod: Mods.Mod, index: Int) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .center, spacing: 8) {
                Toggle(isOn: Binding(get: { mod.enabled }, set: { on in
                    apply("mod", mod, nil, on, label: "\(mod.name) \(on ? "activé" : "désactivé")")
                })) {
                    VStack(alignment: .leading, spacing: 4) {
                        HStack(spacing: 6) {
                            Text(mod.name).font(Theme.body(15, .semibold)).foregroundStyle(Theme.text)
                            if hasCode(mod) { typePill("Code", tint: gameAccent) }
                            if mod.cheatFiles > 0 || !mod.cheats.isEmpty { typePill("Cheat", tint: Theme.warn) }
                            if mod.romfsFiles > 0 { typePill("RomFS", tint: Theme.ok) }
                        }
                        if !mod.summary.isEmpty {
                            Text(mod.summary).font(Theme.body(12)).foregroundStyle(Theme.muted)
                        }
                        if mod.enabled { reportNotes(mod) }
                    }
                }
                .toggleStyle(SwitchToggleStyle(tint: gameAccent))
                .disabled(codeLocked && hasCode(mod))
                .accessibilityIdentifier("mod-switch-\(index)")
            }
            ForEach(Array(mod.patches.enumerated()), id: \.element.id) { j, p in
                switchRow(String(localized: "Patch : \(p.name)"), subtitle: nil, on: p.on, id: "patch-switch-\(index)-\(j)") { on in
                    apply("patch", mod, p.name, on, label: "\(mod.name), patch « \(p.name) » \(on ? "activé" : "désactivé")")
                }.padding(.leading, 12).disabled(codeLocked)
            }
            ForEach(Array(mod.cheats.enumerated()), id: \.element.id) { j, c in
                switchRow(String(localized: "Cheat : \(c.name)"), subtitle: nil, on: c.on, id: "cheat-switch-\(index)-\(j)") { on in
                    apply("cheat", mod, c.name, on, label: "\(mod.name), cheat « \(c.name) » \(on ? "activé" : "désactivé")")
                }.padding(.leading, 12)
            }
            Divider().overlay(Theme.line)
            HStack {
                Spacer()
                let cannotDelete = ModsReportLogic.deleteDisabled(exportedPlayer: ExportedGame.isPlayer, hasCode: hasCode(mod))
                Button { deleting = mod } label: {
                    Label("Supprimer", systemImage: "trash")
                        .font(Theme.body(12, .semibold))
                        .foregroundStyle(cannotDelete ? Theme.dim : Theme.error)
                }
                .buttonStyle(.plain)
                .disabled(cannotDelete)
                .accessibilityIdentifier("mod-delete-\(index)")
            }
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .cardSurface()
    }

    /// What the last build (patches left out, patch conflicts) and the last start (cheats moved onto this build) said about this mod.
    @ViewBuilder private func reportNotes(_ mod: Mods.Mod) -> some View {
        switch unappliedNotes[mod.name] {
        case .otherBuild:
            note("exclamationmark.triangle", tint: Theme.warn,
                 String(localized: "Patch de code fait pour une autre version du jeu : non appliqué"))
        case .otherProgram:
            note("exclamationmark.triangle", tint: Theme.warn,
                 String(localized: "Patch d'un des jeux de la collection : pas encore pris en charge"))
        case nil:
            EmptyView()
        }
        if let c = cheatNotes[mod.name] {
            if c.relocatedFiles > 0 {
                note("arrow.triangle.2.circlepath", tint: Theme.ok,
                     c.relocatedFiles == 1 ? String(localized: "Cheats adaptés à ta version du jeu (1 fichier)") : String(localized: "Cheats adaptés à ta version du jeu (\(c.relocatedFiles) fichiers)"))
            }
            if c.setAside > 0 {
                note("exclamationmark.triangle", tint: Theme.warn,
                     c.setAside == 1 ? String(localized: "1 cheat mis de côté : son code n'a pas été retrouvé dans ta version") : String(localized: "\(c.setAside) cheats mis de côté : leur code n'a pas été retrouvé dans ta version"))
            }
            if c.otherBuild > 0 {
                note("info.circle", tint: Theme.muted,
                     c.otherBuild == 1 ? String(localized: "1 fichier pour une autre version ignoré : celui de ta version est utilisé") : String(localized: "\(c.otherBuild) fichiers pour une autre version ignorés : celui de ta version est utilisé"))
            }
            if c.noReference > 0 {
                note("exclamationmark.triangle", tint: Theme.warn,
                     c.noReference == 1 ? String(localized: "1 fichier de cheats pour une autre version, inutilisable ici") : String(localized: "\(c.noReference) fichiers de cheats pour une autre version, inutilisables ici"))
            }
        }
        // the report is from the last build: a mod disabled or deleted since then collides with nothing
        let live = Set(mods.filter(\.enabled).map(\.name))
        ForEach((conflictNotes[mod.name] ?? []).filter { live.contains($0.other) }, id: \.other) { c in
            if c.wins {
                note("arrow.left.arrow.right", tint: Theme.warn,
                     String(localized: "Conflit avec « \(c.other) » : ce mod l'emporte sur les mêmes octets"))
            } else {
                note("arrow.left.arrow.right", tint: Theme.error,
                     String(localized: "Conflit avec « \(c.other) » : ses patchs écrasent une partie de ce mod"))
            }
        }
        ForEach((fileConflictNotes[mod.name] ?? []).filter { live.contains($0.other) }, id: \.other) { c in
            if c.wins {
                note("arrow.left.arrow.right", tint: Theme.warn,
                     String(localized: "Conflit de fichiers avec « \(c.other) » (\(c.count)) : ce mod l'emporte (ex. \(c.sample))."))
            } else {
                note("arrow.left.arrow.right", tint: Theme.error,
                     String(localized: "Conflit de fichiers avec « \(c.other) » (\(c.count)) : l'autre mod l'emporte sur ces fichiers (ex. \(c.sample))."))
            }
        }
    }

    private func note(_ symbol: String, tint: Color, _ text: String) -> some View {
        Label {
            Text(text).font(Theme.body(11, .medium)).foregroundStyle(tint)
        } icon: {
            Image(systemName: symbol).font(.system(size: 10, weight: .semibold)).foregroundStyle(tint)
        }
        .fixedSize(horizontal: false, vertical: true)
    }

    private func typePill(_ text: String, tint: Color) -> some View {
        Text(text)
            .font(Theme.display(10, .bold))
            .foregroundStyle(tint)
            .padding(.horizontal, 7)
            .padding(.vertical, 2)
            .background(Capsule().fill(tint.opacity(0.15)))
    }

    private func switchRow(_ title: String, subtitle: String?, on: Bool, id: String, headline: Bool = false,
                           set: @escaping (Bool) -> Void) -> some View {
        Toggle(isOn: Binding(get: { on }, set: set)) {
            VStack(alignment: .leading, spacing: 2) {
                Text(title).font(Theme.body(headline ? 16 : 14, headline ? .semibold : .medium)).foregroundStyle(Theme.text)
                if let subtitle { Text(subtitle).font(Theme.body(12)).foregroundStyle(Theme.muted) }
            }
        }
        .toggleStyle(SwitchToggleStyle(tint: gameAccent))
        .accessibilityIdentifier(id)
    }

    // MARK: Actions

    private func reload() {
        mods = Mods.list(titleId: titleId)
        changed = Mods.rebuildNeeded(titleId: titleId)
        let dir = Engine.gameDir(titleId)
        let read = { (name: String) in (try? String(contentsOf: dir.appendingPathComponent(name), encoding: .utf8)) ?? "" }
        cheatNotes = ModsReportLogic.cheats(tsv: read("cheats-report.tsv"))
        conflictNotes = ModsReportLogic.conflicts(tsv: read("mods-conflicts.tsv"))
        // the report is the last build's: while another one is due, a mod may have been replaced since
        unappliedNotes = changed ? [:] : ModsReportLogic.unapplied(tsv: read("mods-unapplied.tsv"))
        // RomFS/AOC overlays apply without rebuild, so compute file collisions live off the main thread
        fileConflictTurn += 1
        let turn = fileConflictTurn, tid = titleId
        Task {
            let live = await Task.detached(priority: .userInitiated) { Mods.fileConflicts(titleId: tid) }.value
            guard turn == fileConflictTurn else { return }
            fileConflictNotes = live
        }
    }

    private func apply(_ kind: String, _ mod: Mods.Mod, _ name: String?, _ on: Bool, label: String) {
        if let why = Mods.set(titleId: titleId, kind: kind, mod: mod.name, name: name, on: on) {
            report = (String(localized: "Réglage non enregistré"), why)
        } else {
            RunJournal.app("mods : \(label)")
        }
        reload()
    }

    /// The picked .zip is copied once (a coordinated read, which also brings an iCloud file down) and read from the copy;
    /// a folder is read where it is, under its security scope.
    private func run(_ url: URL) {
        importing = true
        let tid = titleId
        Task.detached {
            let fm = FileManager.default
            let scoped = url.startAccessingSecurityScopedResource()
            defer {
                if scoped { url.stopAccessingSecurityScopedResource() }
                if TempSweepLogic.isInTemp(url) { try? fm.removeItem(at: url) }
            }
            let isDir = (try? url.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) ?? false
            var path = url.path
            var scratch: URL?
            var failure: String?
            if !isDir {
                let dir = fm.temporaryDirectory.appendingPathComponent("mod-import-\(UUID().uuidString)", isDirectory: true)
                let dest = dir.appendingPathComponent(url.lastPathComponent)
                try? fm.createDirectory(at: dir, withIntermediateDirectories: true)
                var err: NSError?
                NSFileCoordinator().coordinate(readingItemAt: url, options: [], error: &err) { readable in
                    do { try fm.copyItem(at: readable, to: dest) } catch { failure = error.localizedDescription }
                }
                if let err { failure = err.localizedDescription }
                scratch = dir
                path = dest.path
            }
            let outcome: Result<Mods.Report, Mods.ImportError> =
                failure.map { .failure(Mods.ImportError(message: "\(url.lastPathComponent) : \($0)")) } ?? Mods.importFrom(path: path, titleId: tid)
            if let scratch { try? fm.removeItem(at: scratch) }
            await MainActor.run {
                importing = false
                switch outcome {
                case .success(let r):
                    RunJournal.app("mods : \(url.lastPathComponent) : \(r.kept) fichier(s) gardé(s) dans \(r.mods.joined(separator: ", "))"
                                   + (r.notes.isEmpty ? "" : " (\(r.notes.joined(separator: " ; ")))"))
                    let mods = r.mods.joined(separator: ", ")
                    let kept = r.kept == 1 ? String(localized: "\(mods) : 1 fichier gardé.") : String(localized: "\(mods) : \(r.kept) fichiers gardés.")
                    report = (String(localized: "Ajouté"), kept + r.notes.map { "\n• " + $0 }.joined())
                case .failure(let e):
                    RunJournal.app("mods : \(url.lastPathComponent) non ajouté : \(e.message)")
                    report = (String(localized: "Non ajouté"), e.message)
                }
                reload()
            }
        }
    }
}
