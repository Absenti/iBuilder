import MessageUI
import SwiftUI

/// The panels of the player screen.  One game's: nothing here lists, imports or builds anything (the NAS panel only sends this game's saves).

// MARK: - Sauvegardes

/// Backup (« Faire une copie »), restore (asks first, keeps the current state as « avant-restauration »), export (the share sheet).
struct PlayerSavesSheet: View {
    let game: GameEntry?
    @Environment(\.dismiss) private var dismiss
    @State private var snaps: [Saves.Snapshot] = []
    @State private var message = ""
    @State private var restoring: Saves.Snapshot?
    @State private var deleteCandidate: Saves.Snapshot?
    @State private var shareURL: URL?
    @State private var picking = false
    /// a copy, a restore, an import, an export or a deletion runs off the main thread: one at a time
    @State private var busy = false
    @State private var reloadGen = 0

    private var id: String { game?.id ?? "" }

    var body: some View {
        let palette = game.map { CoverPalette.forItem(name: $0.name, iconData: $0.icon) } ?? .defaultFallback
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                HStack {
                    Text("Sauvegardes").font(Theme.display(24, .bold)).foregroundStyle(Theme.text)
                    Spacer()
                    Button("Fermer") { dismiss() }.foregroundStyle(palette.bright).disabled(busy)
                }
                // the sentence of the game page's timeline (Library/SaveTimeline.swift): the same retention
                Text("Une copie inchangée ne coûte presque rien : les fichiers identiques ne sont gardés qu'une fois. Tout est gardé sur 24 h, puis une copie par jour pendant 2 semaines, puis une par semaine ; les copies manuelles et épinglées restent.")
                    .font(Theme.body(12)).foregroundStyle(Theme.muted)
                HStack(spacing: 10) {
                    CapsuleButton(title: "Faire une copie", symbol: "plus.square.on.square", kind: .secondary, height: 46, font: 14) { copySave() }
                        .disabled(busy)
                        .accessibilityIdentifier("player-saves-copy")
                    CapsuleButton(title: "Partager la sauvegarde", symbol: "square.and.arrow.up", kind: .secondary, height: 46, font: 14) { shareSave() }
                        .disabled(busy)
                        .accessibilityIdentifier("player-saves-share")
                }
                VStack(alignment: .leading, spacing: 6) {
                    CapsuleButton(title: "Importer une sauvegarde…", symbol: "square.and.arrow.down", kind: .secondary, height: 46, font: 14) { picking = true }
                        .disabled(busy || id.isEmpty)
                        .accessibilityIdentifier("player-saves-import")
                    Text("Pour continuer ta partie d'iBuilderNX : partage sa sauvegarde depuis la fiche du jeu, puis choisis ici ce fichier .zip. La sauvegarde actuelle est d'abord gardée en copie.")
                        .font(Theme.body(11)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
                }
                if busy { ProgressView().controlSize(.small) }
                if !message.isEmpty { Text(message).font(Theme.body(12)).foregroundStyle(Theme.muted) }
                if snaps.isEmpty {
                    Text("Aucune copie.").font(Theme.body(13)).foregroundStyle(Theme.dim).padding(.top, 8)
                } else {
                    GroupCard {
                        ForEach(Array(snaps.enumerated()), id: \.element.id) { i, s in
                            if i > 0 { Hairline() }
                            HStack(spacing: 10) {
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(Saves.humanStamp.string(from: s.date)).font(Theme.body(14)).foregroundStyle(Theme.text)
                                    Text(verbatim: "\(s.origin.label) · \(byteText(s.bytes))").font(Theme.body(11)).foregroundStyle(Theme.muted)
                                }
                                Spacer()
                                Button("Restaurer") { restoring = s }.font(Theme.body(13, .semibold)).foregroundStyle(palette.bright)
                                Button { export(s) } label: {
                                    Image(systemName: "square.and.arrow.up").foregroundStyle(Theme.muted)
                                }
                                Button { deleteCandidate = s } label: { Image(systemName: "trash").foregroundStyle(Theme.error.opacity(0.85)) }
                            }
                            .buttonStyle(.plain).padding(.horizontal, 14).padding(.vertical, 11)
                            .disabled(busy).opacity(busy ? 0.4 : 1)
                        }
                    }
                }
            }
            .padding(Theme.inset)
        }
        .background(Theme.sheet.ignoresSafeArea())
        .preferredColorScheme(.dark)
        .interactiveDismissDisabled(busy)
        .task { await reload() }
        .sheet(item: $shareURL) { ShareSheet(url: $0) }
        .safeFileImporter(isPresented: $picking, allowedContentTypes: JKSV.zipTypes) { result in
            switch result {
            case .success(let url): importSave(url)
            case .failure(let error):
                if (error as? CocoaError)?.code != .userCancelled { message = error.localizedDescription }
            }
        }
        .alert("Restaurer cette sauvegarde ?", isPresented: Binding(get: { restoring != nil }, set: { if !$0 { restoring = nil } }), presenting: restoring) { snap in
            // `Saves.restore` holds the live save's gate: « Jouer » waits for it
            Button("Restaurer") { run({ Saves.restoreChosen(snap) }) { message = $0.message } }
            Button("Annuler", role: .cancel) {}
        } message: { _ in Text("Elle remplace la sauvegarde actuelle ; l'état actuel est d'abord conservé (« avant-restauration »).") }
        .alert("Supprimer cette copie ?", isPresented: Binding(get: { deleteCandidate != nil }, set: { if !$0 { deleteCandidate = nil } }), presenting: deleteCandidate) { snap in
            Button("Supprimer", role: .destructive) {
                run({ Saves.delete(snap) }) { message = $0 ? String(localized: "Copie supprimée.") : String(localized: "Suppression impossible : \(snap.folder)") }
            }
            Button("Annuler", role: .cancel) {}
        } message: { snap in
            Text("La copie du \(Saves.humanStampPrecise.string(from: snap.date)) sera supprimée. Les contenus qu'elle partage avec d'autres copies restent. Cela ne peut pas être annulé.")
        }
    }

    /// `work` off the main thread (it reads, hashes and copies the save), then `done` and the list again.
    private func run<T>(_ work: @escaping @Sendable () -> T, _ done: @escaping @MainActor (T) -> Void) {
        guard !id.isEmpty, !busy else { return }
        busy = true
        Task {
            let r = await Task.detached(priority: .userInitiated) { work() }.value
            done(r)
            await reload()
            busy = false
        }
    }

    private func copySave() {
        let tid = id
        run({ Saves.snapshotOutcome(titleID: tid, origin: .manuelle) }) { outcome in
            switch outcome {
            case .made, .unchanged: message = String(localized: "Copie faite.")
            case .noSave: message = String(localized: "Aucune sauvegarde à copier pour l'instant.")
            case .failed(let reason): message = String(localized: "Copie impossible : \(reason)")
            }
        }
    }

    private func shareSave() {
        let tid = id, name = game?.name
        run({ () -> (url: URL?, message: String) in
            switch Saves.snapshotOutcome(titleID: tid, origin: .manuelle) {
            case .made(let s):
                let r = Saves.exportArchive(s, gameName: name)
                return (r.url, r.message)
            case .noSave, .unchanged: return (nil, String(localized: "Aucune sauvegarde à partager pour l'instant."))
            case .failed(let reason): return (nil, String(localized: "Copie impossible : \(reason)"))
            }
        }) { shareURL = $0.url; message = $0.url == nil ? $0.message : "" }
    }

    /// A save shared by iBuilderNX (« Partager la sauvegarde » of the game page) or a JKSV one, in place of the selected account's: the current one is kept first (« avant-import »).
    private func importSave(_ url: URL) {
        let tid = id, name = game?.name ?? id
        let scoped = url.startAccessingSecurityScopedResource()
        guard !tid.isEmpty, !busy else {
            if scoped { url.stopAccessingSecurityScopedResource() }
            return
        }
        run({ () -> JKSV.Outcome in
            defer { if scoped { url.stopAccessingSecurityScopedResource() } }
            return JKSV.importBackup(from: url, titleID: tid, gameName: name)
        }) { message = $0.message }
    }

    private func export(_ snap: Saves.Snapshot) {
        let name = game?.name
        run({ Saves.exportArchive(snap, gameName: name) }) { shareURL = $0.url; message = $0.url == nil ? $0.message : "" }
    }

    private func reload() async {
        reloadGen &+= 1
        let gen = reloadGen
        let tid = id
        let list = tid.isEmpty ? [] : await Task.detached(priority: .userInitiated) { Saves.snapshots(for: tid) }.value
        if reloadGen == gen { snaps = list }
    }
}

// MARK: - Réglages

/// What the chain reads before the boot (`settings.tsv`): the same four choices as the game sheet.
struct PlayerSettingsSheet: View {
    let game: GameEntry?
    @Environment(\.dismiss) private var dismiss
    @State private var tick = 0
    @State private var glCapture = AppSettings.bool(ExportedGame.glCaptureKey, default: false)

    var body: some View {
        let palette = game.map { CoverPalette.forItem(name: $0.name, iconData: $0.icon) } ?? .defaultFallback
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                HStack {
                    Text("Réglages").font(Theme.display(24, .bold)).foregroundStyle(Theme.text)
                    Spacer()
                    Button("Fermer") { dismiss() }.foregroundStyle(palette.bright)
                }
                if let id = game?.id {
                    GameSettingsCard(id: id, refresh: $tick)
                }
                // the app's own language (the game's is a row of the card above): the same row as iBuilderNX's Réglages
                GroupCard { AppLanguageRow() }
                // the same switch as iBuilderNX's Réglages › Expérimental (`shader_gl_capture`, read by the chain at the boot: crate::glcapture); the export carries
                // the app's choice (manifest `gl_capture`, set at the first launch by `ExportedGame.installIfNeeded`)
                GroupCard {
                    Toggle(isOn: $glCapture) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text("Shaders OpenGL gardés d'une session à l'autre (expérimental)").font(Theme.body(14, .medium)).foregroundStyle(Theme.text)
                            Text("Les shaders OpenGL qu'un jeu compile en jouant sont gardés, puis traduits au lancement suivant : ce qui manquait à l'écran apparaît dès la session d'après. S'applique au prochain lancement du jeu.")
                                .font(Theme.body(11)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
                        }
                    }
                    .toggleStyle(SwitchToggleStyle(tint: palette.bright))
                    .onChange(of: glCapture) { _, on in AppSettings.set(ExportedGame.glCaptureKey, bool: on) }
                    .accessibilityIdentifier("player-gl-capture")
                }
            }
            .padding(Theme.inset)
        }
        .scrollDismissesKeyboard(.immediately)
        .background(Theme.sheet.ignoresSafeArea())
        .preferredColorScheme(.dark)
        .environment(\.gameAccent, palette.bright)
        .environment(\.gameOnAccent, palette.onAccent)
    }
}

// MARK: - Captures

/// The pictures the in-game bar's « Capture » keeps: this app's folder is not in Fichiers, so this is where they are seen, shared and deleted.
struct PlayerCapturesSheet: View {
    let game: GameEntry?
    @Environment(\.dismiss) private var dismiss
    @State private var captures: [URL] = []
    @State private var thumbs: [URL: UIImage] = [:]
    @State private var viewing: URL?
    @State private var toShare: URL?
    @State private var shareURL: URL?

    var body: some View {
        let palette = game.map { CoverPalette.forItem(name: $0.name, iconData: $0.icon) } ?? .defaultFallback
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                HStack {
                    Text("Captures").font(Theme.display(24, .bold)).foregroundStyle(Theme.text)
                    Spacer()
                    Button("Fermer") { dismiss() }.foregroundStyle(palette.bright)
                }
                Text(captures.isEmpty
                     ? "Aucune capture pour l'instant. Pendant la partie, ouvre la barre en haut de l'écran, puis touche « Capture »."
                     : "Les 8 dernières sont gardées. Touche une capture pour la partager ou la supprimer.")
                    .font(Theme.body(12)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
                LazyVGrid(columns: [GridItem(.adaptive(minimum: 150), spacing: 10)], spacing: 10) {
                    ForEach(captures) { url in
                        Button { viewing = url } label: {
                            Theme.raised
                                .aspectRatio(16 / 9, contentMode: .fit)
                                .overlay { if let img = thumbs[url] { Image(uiImage: img).resizable().scaledToFill() } }
                                .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
                                .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.line))
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel(Text("Capture d'écran"))
                        .accessibilityIdentifier("player-capture")
                    }
                }
            }
            .padding(Theme.inset)
        }
        .background(Theme.sheet.ignoresSafeArea())
        .preferredColorScheme(.dark)
        .task { await reload() }
        // the share sheet comes once the picture is closed: two sheets at once, and iOS shows neither
        .sheet(item: $viewing, onDismiss: { shareURL = toShare; toShare = nil }) { url in
            CapturePreviewSheet(
                url: url,
                onShare: { toShare = url; viewing = nil },
                onDelete: {
                    GameCaptures.delete(url)
                    viewing = nil
                    Task { await reload() }
                }
            )
        }
        .sheet(item: $shareURL) { ShareSheet(url: $0) }
    }

    private func reload() async {
        let list = game.map { GameCaptures.list(for: $0.id) } ?? []
        captures = list
        thumbs = await Task.detached(priority: .userInitiated) { GameCaptures.thumbnails(list) }.value
    }
}

// MARK: - Langue

/// The app's own language, reachable directly from the player home screen.
struct PlayerLanguageSheet: View {
    let game: GameEntry?
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        let palette = game.map { CoverPalette.forItem(name: $0.name, iconData: $0.icon) } ?? .defaultFallback
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                HStack {
                    Text("Langue").font(Theme.display(24, .bold)).foregroundStyle(Theme.text)
                    Spacer()
                    Button("Fermer") { dismiss() }.foregroundStyle(palette.bright)
                }
                GroupCard { AppLanguageRow() }
            }
            .padding(Theme.inset)
        }
        .background(Theme.sheet.ignoresSafeArea())
        .preferredColorScheme(.dark)
        .environment(\.gameAccent, palette.bright)
        .environment(\.gameOnAccent, palette.onAccent)
    }
}

// MARK: - Diagnostics

/// What this export is and what it runs on, and the last log lines: what is asked for when a game does not start.
struct PlayerDiagnosticsSheet: View {
    let game: GameEntry?
    @EnvironmentObject private var chain: ChainRunner
    @Environment(\.dismiss) private var dismiss
    @State private var shareURL: URL?
    @State private var logsMessage: String?
    @State private var buildingAirReport = false
    @State private var airMailPayload: AirReportStore.Payload?
    @State private var previous = RunJournal.previousRun() ?? RunJournal.lastVerdict

    private var m: [String: String] { ExportedGame.manifest ?? [:] }
    private func v(_ key: String) -> String { m[key].flatMap { $0.isEmpty ? nil : $0 } ?? "—" }

    var body: some View {
        let palette = game.map { CoverPalette.forItem(name: $0.name, iconData: $0.icon) } ?? .defaultFallback
        // the RomFS.img the player imported (in extract/, or dropped at the root of Documents and moved in place at launch)
        let romfsImported = ["extract/RomFS.img", "RomFS.img", "romfs.img"].contains { ExportedGame.isThisRomfs(Engine.documents.appendingPathComponent($0)) }
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                HStack {
                    Text("Diagnostics").font(Theme.display(24, .bold)).foregroundStyle(Theme.text)
                    Spacer()
                    Button("Fermer") { dismiss() }.foregroundStyle(palette.bright)
                }
                Theme.card(VStack(alignment: .leading, spacing: 8) {
                    SectionHeader(title: "Cet export", caption: v("signing") == "identity" ? "certificat" : v("signing") == "adhoc" ? "ad hoc" : "")
                    InfoRow(label: "Jeu", value: game?.name ?? "—")
                    InfoRow(label: "Identifiant", value: v("title_id"), mono: true, tint: Theme.dim)
                    InfoRow(label: "Exporté le", value: ISO8601DateFormatter().date(from: v("exported"))?.formatted(date: .abbreviated, time: .shortened) ?? v("exported"), tint: Theme.dim)
                    InfoRow(label: "Version de l'app", value: v("app_version"), mono: true, tint: Theme.dim)
                    InfoRow(label: "Moteur", value: String(v("framework_id").prefix(12)), mono: true, tint: Theme.dim)
                    InfoRow(label: "Chaîne de shaders", value: String(v("shader_chain").prefix(12)), mono: true, tint: Theme.dim)
                    InfoRow(label: "Hôte", value: m["host"] == "ota" ? "OTA · \(v("host_label")) (\(String(v("host_sha").prefix(8))))" : String(localized: "intégré"), tint: Theme.dim)
                    InfoRow(label: "Fichiers du jeu", value: m["romfs"] == "full" ? String(localized: "dans l'IPA") : m["romfs"] == "reference" ? String(localized: "à placer dans Documents") : m["romfs"] == "absent" ? (romfsImported ? String(localized: "RomFS.img importé") : String(localized: "RomFS.img à importer")) : "—", tint: Theme.dim)
                    InfoRow(label: "Shaders", value: !ExportedGame.shadersAbsent ? String(localized: "dans l'IPA")
                            : { switch ExportedGame.shaderLibrary() {
                                case .ready: return ExportedGame.shaderPackOutdated() ? String(localized: "pack à importer") : String(localized: "pack importé")
                                case .tarWaiting: return String(localized: "pack en attente d'installation")
                                case .missing: return String(localized: "pack à importer")
                            } }(), tint: Theme.dim)
                    InfoRow(label: "Libre sur cet \(DeviceCompat.deviceWord)", value: byteText(Engine.freeBytes), mono: true)
                })
                certificateCard
                if let missing = PlayerHome.missingGameFiles() {
                    Text(missing).font(Theme.body(12)).foregroundStyle(Theme.warn).fixedSize(horizontal: false, vertical: true)
                }
                if let previous, !previous.endedCleanly {
                    Text(verbatim: previous.gameCrashed ? previous.summary : String(localized: "iOS a mis fin à la dernière partie (\(previous.kindText)) : \(previous.summary)"))
                        .font(Theme.body(12)).foregroundStyle(Theme.warn).fixedSize(horizontal: false, vertical: true)
                }
                if !chain.lines.isEmpty { LogPane(title: "Dernière partie", source: .text(chain.lines.joined(separator: "\n")), maxLines: 40) }
                LogPane(title: "Log de l'app", source: .file("gameapp.ui.log"), maxLines: 40)
                CapsuleButton(title: "Partager les logs", symbol: "square.and.arrow.up", kind: .secondary, height: 46, font: 14) {
                    // nil: no log yet, or the zip could not be made; said instead of doing nothing
                    if let url = PlayerLogs.zip(name: game?.name ?? "Jeu") { shareURL = url; logsMessage = nil } else { logsMessage = String(localized: "Pas de log à partager : il n'y en a pas encore, ou le zip n'a pas pu être créé.") }
                }
                // the same report as Réglages › Envoyer les logs of the full app (Mail with the redacted logs, the share sheet without Mail)
                CapsuleButton(title: "Envoyer les logs", symbol: "envelope", kind: .secondary, height: 46, font: 14) { sendAirReport() }
                    .disabled(buildingAirReport)
                    .accessibilityIdentifier("player-air-report")
                Text("Un problème ? Envoie tes logs pour aider à améliorer l'app (sans données privées).")
                    .font(Theme.body(11)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
                if let logsMessage { Text(logsMessage).font(Theme.body(12)).foregroundStyle(Theme.warn).fixedSize(horizontal: false, vertical: true) }
            }
            .padding(Theme.inset)
        }
        .background(Theme.sheet.ignoresSafeArea())
        .preferredColorScheme(.dark)
        .sheet(item: $shareURL) { ShareSheet(url: $0) }
        .sheet(item: $airMailPayload) { MailComposerSheet(payload: $0) }
    }

    /// What the certificate this app was installed with grants it: the two memory rights, read from the kernel (in LiveContainer they are LiveContainer's),
    /// and what they give on this device.
    private var certificateCard: some View {
        let signing = SigningInspector.current
        var info = ibuilder_address_space()
        let haveInfo = ibuilder_address_space_info(&info) == 0
        let incMem = signing.increasedMemory(file: haveInfo ? info.increased_memory : -1)
        let extVA = signing.extendedAddressing(file: haveInfo ? info.extended : -1)
        let ceiling = ibuilder_available_bytes()
        return Theme.card(VStack(alignment: .leading, spacing: 8) {
            SectionHeader(title: "Certificat")
            InfoRow(label: "Mémoire augmentée", value: SigningInspector.Status.entitlementSummary(incMem), tint: incMem == true ? Theme.ok : Theme.warn)
            InfoRow(label: "Adressage étendu", value: SigningInspector.Status.entitlementSummary(extVA), tint: extVA == true ? Theme.ok : Theme.warn)
            InfoRow(label: "Plafond mémoire", value: ceiling > 0 ? byteText(ceiling) : "—", mono: true)
            InfoRow(label: "Plus grand espace d'adresses", value: haveInfo ? byteText(Int64(info.largest)) : "—", mono: true)
            if let expiry = signing.expirationSummary {
                InfoRow(label: "Expiration du profil", value: expiry, tint: signing.isExpired || signing.isExpiringSoon ? Theme.warn : Theme.dim)
            }
            Text("Ces droits viennent du certificat qui a installé l'app. Dans LiveContainer, ce sont ceux de LiveContainer.")
                .font(Theme.body(11)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
        })
        .accessibilityIdentifier("player-certificate")
    }

    private func sendAirReport() {
        guard !buildingAirReport else { return }
        buildingAirReport = true
        Task.detached {
            let payload = AirReportStore.preparePayload()
            await MainActor.run {
                buildingAirReport = false
                guard let payload else {
                    logsMessage = String(localized: "Impossible de préparer les logs.")
                    return
                }
                logsMessage = nil
                if MFMailComposeViewController.canSendMail() { airMailPayload = payload } else { shareURL = payload.url }
            }
        }
    }
}

// MARK: - NAS

/// The NAS the exported app sends its saves to: the one chosen in « Exporter en IPA › Sauvegarde NAS » of iBuilderNX (`NASLink`).
/// Its password (or key) is asked here once when the export did not carry it, then kept in this app's Keychain.
struct PlayerNASSheet: View {
    let game: GameEntry?
    @Environment(\.dismiss) private var dismiss
    @ObservedObject private var sources = SourceStore.shared
    @State private var secret = ""
    @State private var passphrase = ""
    @State private var auto = AppSettings.bool(AutoSaveSync.playerAutoKey, default: true)
    @State private var sending = false
    @State private var loadingBackups = false
    @State private var backupsLoaded = false
    @State private var remoteBackups: [RemoteSourceFile] = []
    @State private var backupsTask: Task<Void, Never>?
    @State private var confirmRestore: RemoteSourceFile?
    @State private var restoring = false
    @State private var restoringID: String?
    @State private var restoreProgress = 0.0
    @State private var restoreCancel: CancelFlag?
    @State private var message: (text: String, ok: Bool)?
    @State private var tick = 0

    var body: some View {
        let palette = game.map { CoverPalette.forItem(name: $0.name, iconData: $0.icon) } ?? .defaultFallback
        let src = NASLink.playerSource
        let ready = src.map { _ in tick >= 0 && AutoSaveSync.target != nil } ?? false
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                HStack {
                    Text("NAS").font(Theme.display(24, .bold)).foregroundStyle(Theme.text)
                    Spacer()
                    Button("Fermer") { dismiss() }.foregroundStyle(palette.bright)
                }
                if let src, let cfg = src.sftp {
                    Theme.card(VStack(alignment: .leading, spacing: 8) {
                        SectionHeader(title: Text("Sauvegarde NAS"), caption: Text(ready ? "prête" : "mot de passe requis"))
                        InfoRow(label: "Serveur", value: src.name)
                        InfoRow(label: "Adresse", value: cfg.label, mono: true, tint: Theme.dim)
                        InfoRow(label: "Dossier", value: "SaveBackups/", mono: true, tint: Theme.dim)
                    })
                    if !ready {
                        Text(cfg.auth == "key"
                             ? "L'export ne contient pas la clé privée de la NAS : colle-la une fois ici, elle reste dans le Trousseau de cet \(DeviceCompat.deviceWord)."
                             : "L'export ne contient pas le mot de passe de la NAS : saisis-le une fois ici, il reste dans le Trousseau de cet \(DeviceCompat.deviceWord).")
                            .font(Theme.body(12)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
                        SecureField(cfg.auth == "key" ? String(localized: "Clé privée") : String(localized: "Mot de passe"), text: $secret)
                            .textContentType(.password)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                            .padding(12)
                            .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Theme.surface))
                            .accessibilityIdentifier("player-nas-secret")
                        if cfg.auth == "key" {
                            SecureField(String(localized: "Phrase secrète (facultative)"), text: $passphrase)
                                .textInputAutocapitalization(.never)
                                .autocorrectionDisabled()
                                .padding(12)
                                .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Theme.surface))
                        }
                        CapsuleButton(title: "Enregistrer", symbol: "key.fill", kind: .primary, height: 46, font: 14, enabled: !secret.isEmpty) {
                            sources.updateSFTP(src.id, cfg, secret: secret, passphrase: passphrase, name: src.name, listNow: false)
                            secret = ""
                            passphrase = ""
                            tick += 1
                            if let err = sources.lastFailure {
                                message = (err, false)
                                sources.lastFailure = nil
                            } else {
                                message = nil
                            }
                        }
                        .accessibilityIdentifier("player-nas-save-secret")
                    } else {
                        Toggle(isOn: $auto) {
                            VStack(alignment: .leading, spacing: 2) {
                                Text("Sauvegarde automatique").font(Theme.body(14, .medium)).foregroundStyle(Theme.text)
                                Text("Après chaque partie et au retour dans l'app, la sauvegarde est envoyée sur la NAS si elle a changé.")
                                    .font(Theme.body(11)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
                            }
                        }
                        .toggleStyle(SwitchToggleStyle(tint: palette.bright))
                        .onChange(of: auto) { _, on in AppSettings.set(AutoSaveSync.playerAutoKey, bool: on) }
                        .accessibilityIdentifier("player-nas-auto")
                        HStack(spacing: 10) {
                            CapsuleButton(title: "Envoyer maintenant", symbol: "arrow.up.to.line", kind: .secondary, height: 46, font: 14, enabled: !sending && !restoring && game != nil) {
                                guard let game, !sending, !restoring else { return }
                                sending = true
                                message = nil
                                AutoSaveSync.sendNow(titleID: game.id, name: game.name) { ok, text in
                                    sending = false
                                    message = (text, ok)
                                }
                            }
                            .accessibilityIdentifier("player-nas-send")
                            if sending { ProgressView().tint(palette.bright) }
                        }
                        HStack(spacing: 10) {
                            CapsuleButton(title: "Restaurer depuis la NAS", symbol: "arrow.down.to.line", kind: .secondary, height: 46, font: 14, enabled: !sending && !loadingBackups && !restoring && game != nil) {
                                loadRemoteBackups()
                            }
                            .accessibilityIdentifier("player-nas-restore")
                            if loadingBackups { ProgressView().tint(palette.bright) }
                        }
                        if backupsLoaded && !loadingBackups {
                            if remoteBackups.isEmpty {
                                Text("Aucune sauvegarde sur la NAS.")
                                    .font(Theme.body(12)).foregroundStyle(Theme.dim)
                            } else {
                                GroupCard {
                                    ForEach(Array(remoteBackups.enumerated()), id: \.element.id) { i, remote in
                                        if i > 0 { Hairline() }
                                        VStack(alignment: .leading, spacing: 6) {
                                            HStack(spacing: 10) {
                                                VStack(alignment: .leading, spacing: 2) {
                                                    Text(verbatim: remote.name)
                                                        .font(Theme.body(13, .medium)).foregroundStyle(Theme.text)
                                                        .lineLimit(1)
                                                    // the account it was sent from, which it goes back to
                                                    Text(verbatim: "\(String(localized: "Compte \(remote.user)")) · \(fileByteText(remote.size))")
                                                        .font(Theme.body(11)).foregroundStyle(Theme.muted)
                                                }
                                                Spacer()
                                                if restoringID == remote.id {
                                                    Button("Annuler") { restoreCancel?.set() }
                                                        .font(Theme.body(12, .semibold)).foregroundStyle(Theme.warn)
                                                        .buttonStyle(.plain)
                                                } else {
                                                    Button("Restaurer") { confirmRestore = remote }
                                                        .font(Theme.body(13, .semibold)).foregroundStyle(palette.bright)
                                                        .buttonStyle(.plain)
                                                        .disabled(restoring || sending)
                                                }
                                            }
                                            if restoringID == remote.id {
                                                ProgressBar(value: max(0.03, restoreProgress), height: 6, tint: palette.bright)
                                            }
                                        }
                                        .padding(.horizontal, 14).padding(.vertical, 10)
                                    }
                                }
                            }
                        }
                        Button("Oublier le mot de passe") {
                            SFTPSecrets.delete(source: src.id)
                            backupsLoaded = false
                            remoteBackups = []
                            message = nil
                            tick += 1
                        }
                        .font(Theme.body(12, .semibold)).foregroundStyle(Theme.muted)
                        .disabled(sending || restoring)
                    }
                } else {
                    Text("Aucune NAS dans cette app. Dans iBuilderNX, ouvre « Exporter en IPA », choisis ta NAS dans « Sauvegarde NAS », puis réexporte le jeu.")
                        .font(Theme.body(13)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
                }
                if let message {
                    Text(message.text).font(Theme.body(12)).foregroundStyle(message.ok ? Theme.ok : Theme.warn).fixedSize(horizontal: false, vertical: true)
                }
            }
            .padding(Theme.inset)
        }
        .background(Theme.sheet.ignoresSafeArea())
        .preferredColorScheme(.dark)
        .environment(\.gameAccent, palette.bright)
        .environment(\.gameOnAccent, palette.onAccent)
        .onDisappear {
            backupsTask?.cancel()
            restoreCancel?.set()
        }
        .alert(
            "Restaurer cette sauvegarde ?",
            isPresented: Binding(get: { confirmRestore != nil }, set: { if !$0 { confirmRestore = nil } }),
            presenting: confirmRestore
        ) { remote in
            Button("Restaurer") { restoreRemoteBackup(remote) }
            Button("Annuler", role: .cancel) {}
        } message: { remote in
            Text(verbatim: String(localized: "Compte \(remote.user)") + "\n" + String(localized: "Elle remplace la sauvegarde actuelle ; l'état actuel est d'abord conservé (« avant-import »)."))
        }
    }

    private func loadRemoteBackups() {
        guard let game, !loadingBackups, !restoring else { return }
        backupsTask?.cancel()
        loadingBackups = true
        backupsLoaded = false
        remoteBackups = []
        message = nil
        let tid = game.id
        backupsTask = Task {
            let found = await SourceRemoteFiles.listSaveBackups(titleID: tid)
            guard !Task.isCancelled else { return }
            remoteBackups = found.files
            loadingBackups = false
            backupsLoaded = true
            if found.files.isEmpty, let err = found.errors.first {
                message = (err, false)
            }
        }
    }

    private func restoreRemoteBackup(_ remote: RemoteSourceFile) {
        guard let game, !restoring, !sending else { return }
        let cancel = CancelFlag()
        restoring = true
        restoringID = remote.id
        restoreProgress = 0
        restoreCancel = cancel
        message = nil
        let tid = game.id
        let gameName = game.name
        // the account of the copy (its folder on the NAS), not the selected one: account 2's save never replaces account 1's
        let user = remote.user
        Task {
            let tmp = FileManager.default.temporaryDirectory
                .appendingPathComponent("player-nas-save-\(UUID().uuidString).zip")
            let dl = await SourceRemoteFiles.download(remote, to: tmp, cancel: cancel) { done, total in
                let fraction = total > 0 ? min(1, Double(done) / Double(total)) : 0
                Task { @MainActor in if restoringID == remote.id { restoreProgress = fraction } }
            }
            if case .failure(let err) = dl {
                try? FileManager.default.removeItem(at: tmp)
                restoring = false
                restoringID = nil
                restoreCancel = nil
                if !err.isCancelled { message = (err.text, false) }
                return
            }
            if cancel.isSet {
                try? FileManager.default.removeItem(at: tmp)
                restoring = false
                restoringID = nil
                restoreCancel = nil
                return
            }
            let outcome: (String, Bool) = await Task.detached(priority: .userInitiated) {
                defer { try? FileManager.default.removeItem(at: tmp) }
                switch dl {
                case .success(let zipURL):
                    let res = JKSV.importBackup(from: zipURL, titleID: tid, gameName: gameName, user: user)
                    return (res.message, res.ok)
                case .failure(let err):
                    return (err.text, false)
                }
            }.value
            restoring = false
            restoringID = nil
            restoreCancel = nil
            message = outcome
        }
    }
}
