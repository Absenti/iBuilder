import SwiftUI

/// « Apps exportées »: every IPA of `Documents/Exports/`, under the games of the Library (where iBuilderRust has it).
/// One row per IPA: the game's cover, its name, what the file weighs, how it is signed, when it was made and with which
/// engine and chain (read back from its manifest), then Partager (the share sheet: AirDrop, Files, « Ouvrir avec »
/// LiveContainer / SideStore), Réexporter and Supprimer (asks first).
///
/// Réexporter is offered for the game the last build left in Documents (`ibuilder_export_built_game`): an export is
/// made of the framework, `extract/` and the profile of that build, and a build replaces them.  iBuilderRust has the
/// same rule (`GameAppExport` reads `Documents/DmGameProbe.framework`).  For any other IPA the row says which game to
/// build again, instead of showing a dead button.
struct ExportedAppsSection: View {
    @EnvironmentObject private var library: LibraryStore
    @EnvironmentObject private var chain: ChainRunner
    @EnvironmentObject private var shelf: Shelf
    @StateObject private var model = ExportedAppsModel()
    @ObservedObject private var uploads = UploadStore.shared
    @State private var deleting: ExportedApp?
    /// this app's engine identity now (`FrameworkCheck.appIdentity`), read when the list is reloaded: an IPA assembled with another one is behind
    @State private var currentFrameworkId = ""
    @Environment(\.scenePhase) private var scenePhase

    var body: some View {
        Group {
        // an exported player has no business exporting
        if !ExportedGame.isPlayer, !model.apps.isEmpty {
            VStack(alignment: .leading, spacing: 10) {
                SectionLabel(title: "Apps exportées", trailing: summary)
                GroupCard {
                    ForEach(Array(model.apps.enumerated()), id: \.element.id) { i, app in
                        if i > 0 { Hairline() }
                        row(app).accessibilityIdentifier("exported-app-\(i)")
                    }
                }
                Text(footnote).font(Theme.body(11)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
            }
            .alert("Supprimer cet IPA ?", isPresented: Binding(get: { deleting != nil }, set: { if !$0 { deleting = nil } }), presenting: deleting) { app in
                Button("Supprimer l'IPA", role: .destructive) { model.delete(app); deleting = nil }
                Button("Annuler", role: .cancel) { deleting = nil }
            } message: { app in
                let beside = model.companions(of: app)
                if beside.isEmpty {
                    Text("« \(app.url.lastPathComponent) » (\(byteText(app.size))) est effacé de Documents/Exports. Le jeu, ses sauvegardes et son build ne sont pas touchés ; l'IPA peut être refait. Cela ne peut pas être annulé.")
                } else {
                    let names = beside.map(\.lastPathComponent).joined(separator: ", ")
                    let folder = beside[0].deletingLastPathComponent().lastPathComponent
                    let bytes = ExportedAppsModel.freedBytes(beside)
                    Text("« \(app.url.lastPathComponent) » (\(byteText(app.size))) est effacé de Documents/Exports, avec \(names) écrits pour lui dans Exports/\(folder)/ (\(byteText(bytes)) libérés). Le jeu, ses sauvegardes et son build ne sont pas touchés ; un nouvel export les refait. Cela ne peut pas être annulé.")
                }
            }
        }
        }
        .alert(model.failure ?? "", isPresented: Binding(get: { model.failure != nil }, set: { if !$0 { model.failure = nil } })) {
            Button("OK", role: .cancel) {}
        }
        .onAppear { if !ExportedGame.isPlayer { reload() } }
        .onChange(of: scenePhase) { _, p in if p == .active, !ExportedGame.isPlayer { reload() } }
        .onChange(of: shelf.exporting?.id) { _, now in if now == nil, !ExportedGame.isPlayer { reload() } }
        .onReceive(NotificationCenter.default.publisher(for: Storage.exportsChanged)) { _ in if !ExportedGame.isPlayer { reload() } }
    }

    private func reload() {
        model.reload()
        currentFrameworkId = FrameworkCheck.appIdentity.frameworkId
    }

    private var summary: String {
        let total = model.apps.reduce(Int64(0)) { $0 + $1.size }
        return "\(model.apps.count) · \(byteText(total))"
    }

    private var footnote: String {
        String(localized: "Réexporter demande un jeu construit. Si les fichiers d'un autre jeu sont en place, ceux de ce jeu sont remis en place d'abord (quelques secondes, sans recopier le jeu).")
    }

    private func game(for app: ExportedApp) -> GameEntry? {
        app.titleId.flatMap { id in library.games.first { $0.id.caseInsensitiveCompare(id) == .orderedSame } }
    }

    private func canReexport(_ app: ExportedApp) -> Bool {
        guard let g = game(for: app) else { return false }
        return g.built && !chain.running
    }

    private func row(_ app: ExportedApp) -> some View {
        let g = game(for: app)
        let uploading = uploads.isRunning(file: app.url, kind: .export)
        return VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .top, spacing: 12) {
                CoverView(name: app.name, icon: g?.icon, radius: 10, initialsSize: 18)
                    .frame(width: 56, height: 56)
                VStack(alignment: .leading, spacing: 3) {
                    Text(app.name).font(Theme.body(15, .semibold)).foregroundStyle(Theme.text).lineLimit(2)
                    Text([byteText(app.size), app.signingText, app.date.formatted(date: .abbreviated, time: .shortened)].joined(separator: " · "))
                        .font(Theme.body(12)).foregroundStyle(Theme.muted)
                    Text(app.engineText)
                        .font(.system(size: 10, design: .monospaced)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
                    if let f = app.filesText {
                        Text(f).font(Theme.body(11)).foregroundStyle(app.manifest?["romfs"] == "full" ? Theme.ok : Theme.warn)
                    }
                    if ExportStaleness.verdict(manifestFrameworkId: app.manifest?["framework_id"], current: currentFrameworkId) == .outdated {
                        Label("Moteur plus ancien que celui de l'app : réexporte pour le mettre à jour", systemImage: "arrow.triangle.2.circlepath")
                            .font(Theme.body(11, .semibold)).foregroundStyle(Theme.warn)
                            .fixedSize(horizontal: false, vertical: true)
                            .accessibilityIdentifier("exported-outdated")
                    }
                }
                Spacer(minLength: 0)
            }
            HStack(spacing: 8) {
                ShareLink(item: app.url) { action("Partager", "square.and.arrow.up", Theme.text) }
                    .accessibilityIdentifier("exported-share")
                // to the NAS (SFTP) or a Files folder source, into its Exports/ folder (SourceTransfers.swift)
                SendToSourceMenu(file: app.url, kind: .export) { action("Envoyer", "icloud.and.arrow.up", Theme.text) }
                    .accessibilityIdentifier("exported-send")
                Button {
                    if let g, canReexport(app) { shelf.exporting = g }
                } label: { action("Réexporter", "arrow.clockwise", canReexport(app) ? Theme.text : Theme.dim) }
                    .buttonStyle(.plain).disabled(!canReexport(app))
                    .accessibilityIdentifier("exported-reexport")
                Button { deleting = app } label: { action("Supprimer", "trash", uploading ? Theme.dim : Theme.error) }
                    .buttonStyle(.plain)
                    .disabled(uploading)
                    .accessibilityIdentifier("exported-delete")
            }
            if !canReexport(app) {
                Text(reexportWhy(app, g)).font(Theme.body(11)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
            }
        }
        .padding(14)
    }

    private func reexportWhy(_ app: ExportedApp, _ g: GameEntry?) -> String {
        if app.manifest == nil { return String(localized: "Réexporter : cet IPA n'a pas été écrit par cette app.") }
        if chain.running { return String(localized: "Réexporter : une construction est en cours.") }
        guard let g else { return String(localized: "Réexporter : ce jeu n'est plus dans la bibliothèque.") }
        return String(localized: "Réexporter : « \(g.name) » n'est pas construit.")
    }

    private func action(_ title: LocalizedStringKey, _ symbol: String, _ tint: Color) -> some View {
        HStack(spacing: 4) {
            Image(systemName: symbol).font(.system(size: 11, weight: .semibold))
            Text(title).font(Theme.body(12, .semibold)).lineLimit(1).minimumScaleFactor(0.7)
        }
            .padding(.horizontal, 5).frame(maxWidth: .infinity).padding(.vertical, 9)
            .background(Capsule().fill(Theme.raised))
            .foregroundStyle(tint)
    }
}
