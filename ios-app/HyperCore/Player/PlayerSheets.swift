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
    @State private var shareURL: URL?

    private var id: String { game?.id ?? "" }

    var body: some View {
        let palette = game.map { CoverPalette.forItem(name: $0.name, iconData: $0.icon) } ?? .defaultFallback
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                HStack {
                    Text("Sauvegardes").font(Theme.display(24, .bold)).foregroundStyle(Theme.text)
                    Spacer()
                    Button("Fermer") { dismiss() }.foregroundStyle(palette.bright)
                }
                Text("Ta progression reste sur cet \(DeviceCompat.deviceWord). Au lancement d'une partie, une copie se fait aussi toute seule si la sauvegarde a changé ; les 5 dernières copies auto sont gardées.")
                    .font(Theme.body(12)).foregroundStyle(Theme.muted)
                HStack(spacing: 10) {
                    CapsuleButton(title: "Faire une copie", symbol: "plus.square.on.square", kind: .secondary, height: 46, font: 14) {
                        switch Saves.snapshotOutcome(titleID: id, origin: .manuelle) {
                        case .made, .unchanged: message = String(localized: "Copie faite.")
                        case .noSave: message = String(localized: "Aucune sauvegarde à copier pour l'instant.")
                        case .failed(let reason): message = String(localized: "Copie impossible : \(reason)")
                        }
                        reload()
                    }.accessibilityIdentifier("player-saves-copy")
                    CapsuleButton(title: "Partager la sauvegarde", symbol: "square.and.arrow.up", kind: .secondary, height: 46, font: 14) {
                        switch Saves.snapshotOutcome(titleID: id, origin: .manuelle) {
                        case .made(let s):
                            let r = Saves.exportArchive(s, gameName: game?.name)
                            if let u = r.url { shareURL = u; message = "" } else { message = r.message }
                        case .noSave, .unchanged:
                            message = String(localized: "Aucune sauvegarde à partager pour l'instant.")
                        case .failed(let reason):
                            message = String(localized: "Copie impossible : \(reason)")
                        }
                        reload()
                    }.accessibilityIdentifier("player-saves-share")
                }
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
                                Button {
                                    let r = Saves.exportArchive(s, gameName: game?.name)
                                    if let u = r.url { shareURL = u; message = "" } else { message = r.message }
                                } label: {
                                    Image(systemName: "square.and.arrow.up").foregroundStyle(Theme.muted)
                                }
                                Button { if Saves.delete(s) { reload() } } label: { Image(systemName: "trash").foregroundStyle(Theme.error.opacity(0.85)) }
                            }
                            .buttonStyle(.plain).padding(.horizontal, 14).padding(.vertical, 11)
                        }
                    }
                }
            }
            .padding(Theme.inset)
        }
        .background(Theme.sheet.ignoresSafeArea())
        .preferredColorScheme(.dark)
        .onAppear(perform: reload)
        .sheet(item: $shareURL) { ShareSheet(url: $0) }
        .alert("Restaurer cette sauvegarde ?", isPresented: Binding(get: { restoring != nil }, set: { if !$0 { restoring = nil } }), presenting: restoring) { snap in
            Button("Restaurer") { message = Saves.restore(snap).message; reload() }
            Button("Annuler", role: .cancel) {}
        } message: { _ in Text("Elle remplace la sauvegarde actuelle ; l'état actuel est d'abord conservé (« avant-restauration »).") }
    }

    private func reload() { snaps = id.isEmpty ? [] : Saves.snapshots(for: id) }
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
        let romfsImported = ExportedGame.isValidFullRomfs(Engine.documents.appendingPathComponent("extract/RomFS.img"))
            || ["RomFS.img", "romfs.img"].contains { ExportedGame.isValidFullRomfs(Engine.documents.appendingPathComponent($0)) }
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
                    InfoRow(label: "Exporté le", value: v("exported"), mono: true, tint: Theme.dim)
                    InfoRow(label: "Version de l'app", value: v("app_version"), mono: true, tint: Theme.dim)
                    InfoRow(label: "Moteur", value: String(v("framework_id").prefix(12)), mono: true, tint: Theme.dim)
                    InfoRow(label: "Chaîne de shaders", value: String(v("shader_chain").prefix(12)), mono: true, tint: Theme.dim)
                    InfoRow(label: "Hôte", value: m["host"] == "ota" ? "OTA · \(v("host_label")) (\(String(v("host_sha").prefix(8))))" : String(localized: "intégré"), tint: Theme.dim)
                    InfoRow(label: "Fichiers du jeu", value: m["romfs"] == "full" ? String(localized: "dans l'IPA") : m["romfs"] == "reference" ? String(localized: "à placer dans Documents") : m["romfs"] == "absent" ? (romfsImported ? String(localized: "RomFS.img importé") : String(localized: "RomFS.img à importer")) : "—", tint: Theme.dim)
                    InfoRow(label: "Shaders", value: !ExportedGame.shadersAbsent ? String(localized: "dans l'IPA")
                            : { switch ExportedGame.shaderLibrary() {
                                case .ready: return String(localized: "pack importé")
                                case .tarWaiting: return String(localized: "pack en attente d'installation")
                                case .missing: return String(localized: "pack à importer")
                            } }(), tint: Theme.dim)
                    InfoRow(label: "Libre sur cet \(DeviceCompat.deviceWord)", value: byteText(Engine.freeBytes), mono: true)
                })
                certificateCard
                if let missing = PlayerHome.missingGameFiles() {
                    Text(missing).font(Theme.body(12)).foregroundStyle(Theme.warn).fixedSize(horizontal: false, vertical: true)
                }
                if let previous {
                    Text("iOS a mis fin à la dernière partie (\(previous.kindText)) : \(previous.summary)")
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
                Text("Vous avez un problème ? N'hésitez pas à envoyer vos logs pour aider à améliorer l'app (sans données privées).")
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
                                                    Text(verbatim: fileByteText(remote.size))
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
        } message: { _ in
            Text("Elle remplace la sauvegarde actuelle ; l'état actuel est d'abord conservé (« avant-import »).")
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
                    let res = JKSV.importBackup(from: zipURL, titleID: tid, gameName: gameName)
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
