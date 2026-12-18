import SwiftUI
import UIKit
import Security

struct SettingsView: View {
    /// the card to open on (its `.id`), from the search of the Réglages tab
    var openAt: String?
    @EnvironmentObject private var library: LibraryStore
    @EnvironmentObject private var chain: ChainRunner
    @State private var addressSpace: String = "—"
    @State private var identifier: String = "—"
    @State private var pickingP12 = false
    @State private var pendingP12: Data?
    /// the picked .p12 is being read (an iCloud file evicted from the device is downloaded first)
    @State private var readingP12 = false
    @State private var passphrase = ""
    @State private var askingPassphrase = false
    @State private var identityStatus = ""
    @State private var identityTint: Color = Theme.dim
    /// « Play in iBuilder » (`CertTeamCheck.playInApp`)
    @State private var playInApp: (can: Bool?, label: String) = (nil, "")
    @State private var identityNote = ""
    @ObservedObject private var pickerLog = PickerLog.shared
    @ObservedObject private var sideStoreCert = SideStoreCertImport.shared
    @State private var signStatus = SigningInspector.current.summary
    @State private var copiedDiagnostic = false
    @State private var storage: [Storage.Item] = []
    @State private var saves: [Saves.Entry] = []
    @State private var savesGeneration = 0
    @State private var exports: [URL] = []
    /// What the last storage or save action did (`ok` false: it failed or was refused), said under « Optimiser le stockage ».
    @State private var freed: (text: String, ok: Bool)?
    /// Newest first, all of them: the card shows the three latest and counts the rest.
    @State private var snapshots: [String: [Saves.Snapshot]] = [:]
    @State private var restoreCandidate: Saves.Snapshot?
    /// JKSV: the game an import is for, while the picker is up
    @State private var jksvTarget: Saves.Entry?
    @State private var jksvPicking = false
    /// « Optimiser le stockage »: what the card says and what it would free
    @State private var usage: StorageOptimizer.Report?
    @State private var optimizing = false
    @State private var confirmOptimize = false
    /// « Vider les exports » asked: the bytes its confirmation names
    @State private var clearingExports: Int64?
    @ObservedObject private var prep = ShaderPrep.shared
    @ObservedObject private var uploads = UploadStore.shared
    /// « Optimiser le stockage » asked from Siri / Raccourcis: the app opens here and asks, nothing is deleted before the answer
    @ObservedObject private var optimizeRequest = StorageOptimizeRequest.shared
    /// The `-geometrySelftest` trace, or the last button press's.
    @State private var geometryOutcome = MetalFXSelftest.lastResult
    @State private var shareURL: URL?

    var body: some View {
        NavigationStack {
            ScrollViewReader { proxy in
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    VStack(alignment: .leading, spacing: 6) {
                        Text("Réglages").font(.hyper(28, .bold)).foregroundStyle(Theme.text)
                            .accessibilityAddTraits(.isHeader)
                        Text("Ce que l'app sait d'elle-même, lu par le noyau Rust.")
                            .font(.hyper(12)).foregroundStyle(Theme.muted)
                    }

                    Theme.card(
                        VStack(alignment: .leading, spacing: 9) {
                            SectionHeader(title: "Application")
                            InfoRow(label: "Version", value: Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "?")
                            InfoRow(label: "Bundle", value: Bundle.main.bundleIdentifier ?? "?", mono: true)
                            InfoRow(label: "Signature", value: identifier, mono: true, tint: Theme.dim)
                            InfoRow(label: Text(verbatim: "prod.keys"),
                                    value: library.keysPresent
                                        ? (Engine.keyCount == 1 ? String(localized: "présent · 1 clé") : String(localized: "présent · \(Engine.keyCount) clés"))
                                        : String(localized: "manquant (dépose-le dans Documents)"),
                                    tint: library.keysPresent ? Theme.ok : Theme.warn)
                            Button { Engine.openDocumentsInFiles() } label: { pill("Ouvrir Documents dans Fichiers") }
                                .buttonStyle(.plain)
                        })

                    Theme.card(
                        VStack(alignment: .leading, spacing: 9) {
                            SectionHeader(title: "Noyau Rust")
                            InfoRow(label: Text(verbatim: "ABI"), value: "v\(Engine.abi)")
                            InfoRow(label: "Version", value: Engine.version, mono: true, tint: Theme.dim)
                            InfoRow(label: "Mémoire", value: Engine.memoryLine, mono: true, tint: Theme.dim)
                            InfoRow(label: "Espace disque", value: byteText(library.freeBytes))
                            InfoRow(label: "Adressage", value: addressSpace, mono: true, tint: Theme.dim)
                        })

                    Theme.card(
                        VStack(alignment: .leading, spacing: 9) {
                            SectionHeader(title: "Pont de shaders")
                            InfoRow(label: "Framework",
                                    value: ShaderBridge.frameworkPresent ? "embarqué" : "absent",
                                    tint: ShaderBridge.frameworkPresent ? Theme.ok : Theme.error)
                            InfoRow(label: "Chargé", value: ShaderBridge.shared.loaded ? "oui" : "non",
                                    tint: ShaderBridge.shared.loaded ? Theme.warn : Theme.dim)
                            InfoRow(label: "Drapeaux", value: "\(Engine.flagsCatalogue.count) connus")
                        })

                    UpstreamProfilesCard().settingsAnchor("profils")

                    ProfilePacksCard().settingsAnchor("packs")

                    EngineHostCard().settingsAnchor("moteur")

                    ExportSigningCard().settingsAnchor("export")

                    AccessibilityCard().settingsAnchor("accessibilite")

                    accelCard.settingsAnchor("accel")

                    metalFXCard.settingsAnchor("metalfx")

                    MemorylessEvidenceCard().settingsAnchor("preuves")

                    HCValidateCard().settingsAnchor("hcv")

                    // The one button to press when something is wrong: it copies everything.
                    Theme.card(
                        VStack(alignment: .leading, spacing: 8) {
                            SectionHeader(title: "Diagnostic", caption: "à m'envoyer")
                            Button {
                                UIPasteboard.general.string = diagnosticText()
                                copiedDiagnostic = true
                                DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) { copiedDiagnostic = false }
                            } label: {
                                Label(copiedDiagnostic ? "Copié — colle-le ici" : "Copier le diagnostic",
                                      systemImage: copiedDiagnostic ? "checkmark.circle.fill" : "doc.on.doc.fill")
                                    .font(.hyper(13, .semibold))
                                    .frame(maxWidth: .infinity).padding(.vertical, 11)
                                    .background(RoundedRectangle(cornerRadius: 14).fill(copiedDiagnostic ? Theme.ok.opacity(0.35) : Theme.tint))
                                    .foregroundStyle(Theme.onAccent)
                            }
                            .buttonStyle(.plain)
                        })
                    .settingsAnchor("diagnostic")

                    VStack(alignment: .leading, spacing: 10) {
                        SectionHeader(title: "Stockage", caption: "par jeu")
                        ObsidianStorageSection {
                            readFacts()
                            library.refresh()
                        }
                        optimizeBlock
                        if let freed {
                            Label(freed.text, systemImage: freed.ok ? "checkmark.circle.fill" : "exclamationmark.triangle.fill")
                                .font(.hyper(11)).foregroundStyle(freed.ok ? Theme.ok : Theme.error)
                                .fixedSize(horizontal: false, vertical: true)
                                .textSelection(.enabled)
                                .accessibilityIdentifier("settings-storage-feedback")
                        }
                    }
                    .settingsAnchor("stockage")

                    Theme.card(
                        VStack(alignment: .leading, spacing: 10) {
                            SectionHeader(title: "Sauvegardes", caption: "snapshots · Exports")
                            if saves.isEmpty {
                                Text("Aucune sauvegarde : une partie en crée une.").font(.hyper(11)).foregroundStyle(Theme.dim)
                            }
                            ForEach(saves) { save in
                                saveBlock(save)
                            }
                            HStack(spacing: 8) {
                                Button { Saves.openInFiles() } label: { pill("Ouvrir Exports") }
                                Button {
                                    guard !exportsBusy else { freed = (Self.exportsBusyText, false); return }
                                    clearingExports = Storage.size(of: Saves.exportsDir)
                                } label: { pill("Vider les exports") }
                                    .disabled(exportsBusy)
                                    .opacity(exportsBusy ? 0.4 : 1)
                            }
                            .buttonStyle(.plain)
                        })
                    .settingsAnchor("sauvegardes")

                    Theme.card(
                        VStack(alignment: .leading, spacing: 10) {
                            SectionHeader(title: Text("Signature"), caption: Text(verbatim: "kernel · csops"))
                            InfoRow(label: "Bundles", value: signStatus, mono: true,
                                    tint: SigningInspector.current.hasMismatch ? Theme.warn : Theme.ok)
                            InfoRow(label: Text(verbatim: "CodeDirectory"), value: SigningInspector.current.codeDirectoryIdentity ?? "—",
                                    mono: true, tint: Theme.dim)
                            InfoRow(label: "Mode du sélecteur",
                                    value: (SigningInspector.current.hasMismatch || SigningInspector.current.isWildcard)
                                        ? String(localized: "copie temporaire (profil décalé)") : String(localized: "ouverture sur place"),
                                    mono: true, tint: Theme.dim)
                            InfoRow(label: Text(verbatim: "increased-memory-limit"),
                                    value: SigningInspector.current.increasedMemorySummary,
                                    mono: true,
                                    tint: SigningInspector.current.hasIncreasedMemoryLimit == true ? Theme.ok
                                        : SigningInspector.current.hasIncreasedMemoryLimit == false ? Theme.warn : Theme.dim)
                            InfoRow(label: Text(verbatim: "extended-virtual-addressing"),
                                    value: SigningInspector.current.extendedAddressingSummary,
                                    mono: true,
                                    tint: SigningInspector.current.hasExtendedAddressing == true ? Theme.ok
                                        : SigningInspector.current.hasExtendedAddressing == false ? Theme.warn : Theme.dim)
                            if let expiry = SigningInspector.current.expirationSummary {
                                InfoRow(label: "Expiration du profil",
                                        value: expiry,
                                        mono: true,
                                        tint: (SigningInspector.current.isExpired || SigningInspector.current.isExpiringSoon) ? Theme.warn : Theme.dim)
                            }
                            Button {
                                UIPasteboard.general.string = diagnosticText()
                                copiedDiagnostic = true
                                DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) { copiedDiagnostic = false }
                            } label: {
                                Label(copiedDiagnostic ? "Copié" : "Copier le diagnostic",
                                      systemImage: copiedDiagnostic ? "checkmark" : "doc.on.doc")
                                    .font(.hyper(12, .semibold))
                                    .frame(maxWidth: .infinity).padding(.vertical, 9)
                                    .background(RoundedRectangle(cornerRadius: 12).fill(Theme.tint.opacity(0.85)))
                                    .foregroundStyle(Theme.onAccent)
                            }
                            .buttonStyle(.plain)
                        })
                    .settingsAnchor("signature")

                    Theme.card(
                        VStack(alignment: .leading, spacing: 10) {
                            SectionHeader(title: "Dossier Games", caption: "dépôt direct")
                            HStack(spacing: 10) {
                                Button {
                                    GamesFolder.shared.openInFiles()
                                } label: {
                                    Text("Ouvrir Games dans Fichiers").font(.hyper(12, .semibold))
                                        .frame(maxWidth: .infinity).padding(.vertical, 9)
                                        .background(RoundedRectangle(cornerRadius: 12).fill(Color.white.opacity(0.08)))
                                        .foregroundStyle(Theme.text)
                                }
                                .buttonStyle(.plain)
                            }
                            Text("Un fichier déposé dans Sur mon \(DeviceCompat.deviceWord) › iBuilderNX › Games apparaît dans la Bibliothèque, sans sélecteur ni copie.")
                                .font(.hyper(11)).foregroundStyle(Theme.dim)
                                .fixedSize(horizontal: false, vertical: true)
                        })
                    .settingsAnchor("games")

                    Theme.card(
                        VStack(alignment: .leading, spacing: 10) {
                            SectionHeader(title: "Sélecteur", caption: "log")
                            LogPane(title: "Derniers événements", source: .text(pickerLog.text), maxLines: 20)
                        })

                    Theme.card(
                        VStack(alignment: .leading, spacing: 10) {
                            SectionHeader(title: "Certificat", caption: "pour jouer dans l'app")
                            InfoRow(label: "Identité", value: identityStatus, mono: true, tint: identityTint)
                            InfoRow(label: Text(verbatim: "Play in iBuilder"), value: playInApp.label, mono: true,
                                    tint: playInApp.can == true ? Theme.ok : Theme.warn)
                            HStack(spacing: 8) {
                                Button {
                                    pickingP12 = true
                                } label: {
                                    Label("Importer un .p12", systemImage: "key.horizontal")
                                        .font(.hyper(12, .semibold))
                                        .frame(maxWidth: .infinity).padding(.vertical, 9)
                                        .background(RoundedRectangle(cornerRadius: 12).fill(Color.white.opacity(0.08)))
                                        .foregroundStyle(Theme.text)
                                }
                                .buttonStyle(.plain)
                                .disabled(readingP12)
                            }
                            if !SideStoreCertImport.runsInLiveContainer {
                                HStack(spacing: 8) {
                                    ForEach(CertStore.offered) { store in
                                        Button {
                                            sideStoreCert.openStore(store)
                                        } label: {
                                            Label("\(store.name) (1 tap)", systemImage: "arrow.down.app")
                                                .font(.hyper(12, .semibold))
                                                .lineLimit(1).minimumScaleFactor(0.7).padding(.horizontal, 6)
                                                .frame(maxWidth: .infinity).padding(.vertical, 9)
                                                .background(RoundedRectangle(cornerRadius: 12).fill(Theme.tint.opacity(0.22)))
                                                .foregroundStyle(Theme.tint)
                                        }
                                        .buttonStyle(.plain)
                                    }
                                }
                            }
                            if SideStoreCertImport.runsInLiveContainer {
                                Button {
                                    sideStoreCert.importFromLiveContainer(automatic: false)
                                    readFacts()
                                } label: {
                                    Label("LiveContainer (1 tap)", systemImage: "shippingbox")
                                        .font(.hyper(12, .semibold))
                                        .frame(maxWidth: .infinity).padding(.vertical, 9)
                                        .background(RoundedRectangle(cornerRadius: 12).fill(Theme.tint.opacity(0.22)))
                                        .foregroundStyle(Theme.tint)
                                }
                                .buttonStyle(.plain)
                            }
                            if !sideStoreCert.lastMessage.isEmpty {
                                Text(sideStoreCert.lastMessage).font(.system(size: 10, design: .monospaced))
                                    .foregroundStyle(sideStoreCert.lastSuccess ? Theme.ok : Theme.warn)
                                    .textSelection(.enabled)
                            }
                            if !identityNote.isEmpty {
                                Text(identityNote).font(.system(size: 10, design: .monospaced))
                                    .foregroundStyle(Theme.dim).textSelection(.enabled)
                            }
                            Text("Le .p12 et sa phrase restent dans le Keychain de l'appareil ; la chaîne ne les voit jamais. Sans certificat, un build est signé ad hoc : export seulement.")
                                .font(.hyper(11)).foregroundStyle(Theme.dim)
                                .fixedSize(horizontal: false, vertical: true)
                        })
                    .settingsAnchor("certificat")
                    .safeFileImporter(isPresented: $pickingP12, allowedContentTypes: [.data], allowsMultipleSelection: false) { result in
                        // « Annuler » in the copy picker (ImportMode.copyOnly) comes back as userCancelled: not a failure
                        if case .failure(let error) = result, (error as? CocoaError)?.code != .userCancelled {
                            identityNote = String(localized: "Le fichier .p12 n'a pas pu être ouvert : \(error.localizedDescription)")
                        }
                        if case .success(let urls) = result, let url = urls.first {
                            // read off the main thread through a file coordinator (as ProfilePacksCard does): an iCloud .p12 not on the device is downloaded first
                            readingP12 = true
                            Task {
                                let (data, reason) = await SideStoreCertImport.readPickedP12(at: url)
                                readingP12 = false
                                pendingP12 = data
                                passphrase = ""
                                if let data {
                                    if CertTeamCheck.opensWithEmptyPassphrase(data) {
                                        storeP12()
                                    } else {
                                        askingPassphrase = true
                                    }
                                } else {
                                    identityNote = reason.map { String(localized: "Le fichier .p12 n'a pas pu être lu : \($0)") }
                                        ?? String(localized: "Le fichier .p12 n'a pas pu être lu.")
                                    askingPassphrase = false
                                }
                            }
                        }
                    }
                    .alert("Phrase du .p12", isPresented: $askingPassphrase) {
                        SecureField("phrase", text: $passphrase)
                        Button("Annuler", role: .cancel) { pendingP12 = nil }
                        Button("Importer") { storeP12() }
                    } message: {
                        Text("Elle ne quitte pas l'appareil.")
                    }
                    .onReceive(NotificationCenter.default.publisher(for: .identityDidChange)) { _ in
                        readFacts()
                    }

                    Theme.card(
                        VStack(alignment: .leading, spacing: 14) {
                            SectionHeader(title: "Logs")
                            LogPane(title: Text(verbatim: "gameapp.chain.log"), source: .file("gameapp.chain.log"))
                            LogPane(title: Text(verbatim: "pipeline.stages.log"), source: .file("pipeline.stages.log"))
                            LogPane(title: Text(verbatim: "gameapp.guest.log"), source: .file("gameapp.guest.log"))
                        })

                    Theme.card(
                        VStack(alignment: .leading, spacing: 9) {
                            SectionHeader(title: "Documents")
                            Text(library.documentsPath)
                                .font(.system(size: 10, design: .monospaced))
                                .foregroundStyle(Theme.dim)
                                .textSelection(.enabled)
                            Button {
                                if let url = URL(string: UIApplication.openSettingsURLString) {
                                    UIApplication.shared.open(url)
                                }
                            } label: {
                                Text("Ouvrir les réglages iOS")
                                    .font(.hyper(12, .semibold))
                                    .frame(maxWidth: .infinity)
                                    .padding(.vertical, 9)
                                    .background(RoundedRectangle(cornerRadius: 12, style: .continuous)
                                        .fill(Color.white.opacity(0.08)))
                                    .foregroundStyle(Theme.text)
                            }
                            .buttonStyle(.plain)
                        })

                    Text("Le dossier Documents est visible dans Fichiers : c'est là que vont prod.keys, les imports et les caches.")
                        .font(.hyper(11)).foregroundStyle(Theme.dim)
                }
                .padding(.horizontal, Theme.inset)
                .padding(.top, 8)
                .padding(.bottom, 24)
            }
            .scrollIndicators(.hidden)
            .background(Theme.ground.ignoresSafeArea())
            .navigationBarHidden(true)
            .preferredColorScheme(.dark)
            .alert("Restaurer cette sauvegarde ?", isPresented: restorePrompt, presenting: restoreCandidate) { snap in
                Button("Restaurer") {
                    // a build (or a hot re-assembly) reads that save folder: nothing is swapped under it
                    guard !chain.running else {
                        freed = (String(localized: "Un build est en cours : la sauvegarde ne peut pas être remplacée maintenant."), false)
                        return
                    }
                    let outcome = Saves.restore(snap)
                    freed = (outcome.message, outcome.ok)
                    reloadSaves()
                }
                Button("Annuler", role: .cancel) {}
            } message: { snap in
                Text("Celle du \(Saves.humanStamp.string(from: snap.date)) remplacera la sauvegarde actuelle. L'état actuel sera d'abord conservé en « avant-restauration ».")
            }
            .safeFileImporter(isPresented: $jksvPicking, allowedContentTypes: JKSV.zipTypes, allowsMultipleSelection: false) { result in
                guard case .success(let urls) = result, let url = urls.first, let save = jksvTarget else { return }
                importJKSV(url, into: save)
            }
            .alert("Vider « \(String(localized: "Exports")) » ?",
                   isPresented: Binding(get: { clearingExports != nil }, set: { if !$0 { clearingExports = nil } })) {
                Button("Vider", role: .destructive) {
                    let bytes = clearingExports ?? 0
                    clearingExports = nil
                    // the state may have changed while the confirmation was up
                    guard !exportsBusy else { freed = (Self.exportsBusyText, false); return }
                    // off the main thread, the size the alert announced (not walked again)
                    Task {
                        let n = await Storage.clearExports(bytes: bytes)
                        freed = (String(localized: "Exports supprimés : \(fileByteText(n))"), true)
                        reloadSaves()
                    }
                }
                Button("Annuler", role: .cancel) { clearingExports = nil }
            } message: {
                Text("\(byteText(clearingExports ?? 0)) seront supprimés de cet \(DeviceCompat.deviceWord). Cela ne peut pas être annulé.")
            }
            .alert("Optimiser le stockage ?", isPresented: $confirmOptimize) {
                Button("Optimiser (\(sizeText(usage?.plan.bytes ?? 0)))", role: .destructive) { runOptimization() }
                Button("Annuler", role: .cancel) {}
            } message: { Text(optimizeMessage) }
            .sheet(item: $shareURL) { ShareSheet(url: $0) }
            // re-run once the library has loaded: a Siri request at a cold start arrives before the games are known
            .task(id: [optimizeRequest.pending, library.hasLoaded]) { await answerOptimizeRequest() }
            // the plan names the slots of games that are gone: measured again whenever the library's games change
            .onChange(of: library.games.map(\.id)) { _, _ in measureUsage() }
            // a library with no game: its list does not change when it finishes loading, the load itself must trigger the measure
            .onChange(of: library.hasLoaded) { _, loaded in if loaded { measureUsage() } }
            .task {
                guard let openAt else { return }
                // the sheet is still coming up: its cards have no position before; then again, once the cards above have their final height
                for delay: UInt64 in [400_000_000, 700_000_000] {
                    try? await Task.sleep(nanoseconds: delay)
                    guard !Task.isCancelled else { return }
                    withAnimation { proxy.scrollTo(openAt, anchor: .top) }
                }
            }
            .task {
                readFacts()
                await reloadSavesAsync()
                // `-jksvImport <zip or folder>`: the picker's answer for the first game with a save (simulators whose file picker cannot be driven)
                if let i = ProcessInfo.processInfo.arguments.firstIndex(of: "-jksvImport"), i + 1 < ProcessInfo.processInfo.arguments.count, let first = saves.first {
                    importJKSV(URL(fileURLWithPath: ProcessInfo.processInfo.arguments[i + 1]), into: first)
                }
                // `-exportSaves` runs one export and writes the outcome where a test can read it.
                if ProcessInfo.processInfo.arguments.contains("-exportSaves"), let first = saves.first(where: \.hasSave) {
                    let url = Saves.export(first)
                    let line = "export: \(url?.path ?? "nil") bytes \(url.map { Storage.size(of: $0) } ?? 0)\n"
                    let diag = Engine.documents.appendingPathComponent(".diag", isDirectory: true)
                    try? FileManager.default.createDirectory(at: diag, withIntermediateDirectories: true)
                    try? line.write(to: diag.appendingPathComponent("selftest.txt"), atomically: true, encoding: .utf8)
                }
                // `-snapshotSelftest`: create / list / restore, then leave the trace in
                // Documents/.diag/selftest.txt for the simulator run to be read back from the Mac.
                if ProcessInfo.processInfo.arguments.contains("-snapshotSelftest") {
                    _ = SavesSelftest.run()
                    reloadSaves()
                }
                // `-scrollTo stockage` lands on a section: screenshots, and one tap saved on a phone.
                let args = ProcessInfo.processInfo.arguments
                if args.contains("-geometrySelftest") {
                    geometryOutcome = MetalFXSelftest.lastResult
                }
                // `-perfSelftest`: runs the GPU/thermal meter for three seconds and stops it, so the
                // journal and its warning path can be checked without a game (the numbers are the
                // run's own: with no game, `gpu_source` is `none` and `gpu_ms` stays null, never 0).
                if args.contains("-perfSelftest") {
                    PerfMeter.shared.start(metalFX: false)
                    try? await Task.sleep(nanoseconds: 3_000_000_000)
                    PerfMeter.shared.stop()
                }
                if let i = args.firstIndex(of: "-scrollTo"), i + 1 < args.count {
                    try? await Task.sleep(nanoseconds: 400_000_000)
                    withAnimation { proxy.scrollTo(args[i + 1], anchor: .top) }
                }
            }
            }
        }
    }

    // MARK: - Accélérateurs

    /// Every flag of `HyperExperimentalFlags`, with the one verdict it has: câblé (it sets switches
    /// the engine reads), à câbler (no switch exists yet) or écarté (a dated decision closed it, with
    /// its reason).  The verdicts come from the Rust core (`ibuilder_flags_statuses`), so this screen
    /// cannot say "bientôt" about something the app already knows it will never wire.
    private var accelCard: some View {
        let catalogue = Engine.flagsCatalogue
        let wired = catalogue.filter { $0.state == .wired }.count
        let pending = catalogue.filter { $0.state == .pending }.count
        let closed = catalogue.filter { $0.state.isDiscarded }.count
        return Theme.card(
            VStack(alignment: .leading, spacing: 10) {
                SectionHeader(title: "Accélérateurs", caption: "ce que le moteur lit")
                Text("Trois états, et rien d'autre : câblé (le drapeau pose des commutateurs DM_*), à câbler (aucun commutateur ne le lit encore), écarté (décision datée, avec sa raison).")
                    .font(.hyper(11)).foregroundStyle(Theme.dim)
                    .fixedSize(horizontal: false, vertical: true)
                InfoRow(label: "Répartition", value: Self.breakdownText(wired: wired, pending: pending, closed: closed), tint: Theme.text)

                ForEach(catalogue.filter { $0.state == .wired }) { toggle in
                    VStack(alignment: .leading, spacing: 3) {
                        HStack(spacing: 6) {
                            Text(toggle.title).font(.hyper(13, .medium)).foregroundStyle(Theme.text)
                            FlagBadge(state: toggle.state)
                            Spacer(minLength: 0)
                        }
                        Text(toggle.statusLine)
                            .font(.system(size: 10, design: .monospaced))
                            .foregroundStyle(Theme.dim)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    .padding(.vertical, 2)
                }

                Text("Les 7 autres drapeaux ABI sans chemin moteur utilisable (bindless tier 2, ICB, function constants, UMA zéro-copie, vm_remap 16 Kio, hc-nv2msl, upscaler neuronal) sont écartés et masqués de l'interface.")
                    .font(.hyper(10)).foregroundStyle(Theme.dim)
                    .fixedSize(horizontal: false, vertical: true)

                // The one accelerator that is not a flag: the switches the engine reads from
                // Documents/env.txt, and the honest state of DM_NVN_MEMLESS_AB (no motor patch yet).
                MemorylessModeBlock().settingsAnchor("memless")
            })
    }

    /// « 2 câblés · 3 à câbler · 1 écarté »: four whole sentences, so a language can inflect each count.
    private static func breakdownText(wired: Int, pending: Int, closed: Int) -> String {
        switch (wired == 1, closed == 1) {
        case (true, true): String(localized: "\(wired) câblé · \(pending) à câbler · \(closed) écarté")
        case (true, false): String(localized: "\(wired) câblé · \(pending) à câbler · \(closed) écartés")
        case (false, true): String(localized: "\(wired) câblés · \(pending) à câbler · \(closed) écarté")
        case (false, false): String(localized: "\(wired) câblés · \(pending) à câbler · \(closed) écartés")
        }
    }

    /// The A1 geometry, on the screen this app is running on: mode, drawable, the 16:9 rectangle and
    /// the private texture the scaler writes, plus the gamma pair and the `framebufferOnly` each mode
    /// implies.  The selftest button runs the same arithmetic on three surfaces and encodes the final
    /// 1:1 pass on the GPU, so the numbers above are not just a claim printed in the UI.
    private var metalFXCard: some View {
        let screen = UIScreen.main.nativeBounds.size
        let w = max(Int(screen.width.rounded()), 1)
        let h = max(Int(screen.height.rounded()), 1)
        let requested = MetalFXMode.fromProcess()
        let a1 = MetalFXPlan.make(requested: .a1Pillarbox, drawableW: w, drawableH: h,
                                  drawableFormat: .bgra8Unorm)
        let a2 = MetalFXPlan.make(requested: .a2Direct, drawableW: w, drawableH: h,
                                  drawableFormat: .bgra8Unorm)
        let gamma = MetalFXColorPipeline.perceptual
        let screenText = "\(w)×\(h)"
        let gammaText = "\(gamma.inputFormat.shortName) → \(gamma.outputFormat.shortName) · \(gamma.name)"
        return Theme.card(
            VStack(alignment: .leading, spacing: 9) {
                SectionHeader(title: "MetalFX — géométrie A1", caption: "passe finale 1:1")
                Text("Le jeu rend en 16:9 ; le scaler écrit une texture privée `mfxOutTex` de la taille du rectangle 16:9 pillarboxé, puis une passe finale 1:1 la dessine centrée dans le drawable. Les bandes sont noires, jamais une image étirée.")
                    .font(.hyper(11)).foregroundStyle(Theme.dim)
                    .fixedSize(horizontal: false, vertical: true)
                InfoRow(label: "Mode demandé", value: requested.label, mono: true)
                InfoRow(label: "Mode actif (cet écran)",
                        value: (requested == .a2Direct ? a2 : a1).mode.label, mono: true)
                InfoRow(label: "Écran (pixels)", value: screenText, mono: true)
                Text(a1.displaySummary).font(.system(size: 10, design: .monospaced))
                    .foregroundStyle(Theme.text).fixedSize(horizontal: false, vertical: true)
                Text("A2 demandé : \(a2.mode.label) · \(a2.displayReason)")
                    .font(.system(size: 10, design: .monospaced))
                    .foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
                InfoRow(label: "Gamma (entrée → sortie)", value: gammaText, mono: true, tint: Theme.dim)
                InfoRow(label: Text(verbatim: "framebufferOnly"), value: "A1 YES · A2 NO", mono: true, tint: Theme.dim)
                Text("A1 est la voie recommandée : `framebufferOnly` reste YES (la couche n'est qu'une cible de rendu). A2 (`-mfxMode a2`) écrit le drawable et exige une image qui le remplit ; sinon la surface replie en A1.")
                    .font(.hyper(10)).foregroundStyle(Theme.dim)
                    .fixedSize(horizontal: false, vertical: true)
                HStack(spacing: 8) {
                    Button {
                        geometryOutcome = MetalFXSelftest.run()
                    } label: { pill("Vérifier 3 tailles d'écran") }
                    .buttonStyle(.plain)
                    Text(verbatim: "2556×1179 · 1179×2556 · 2732×2048")
                        .font(.system(size: 9, design: .monospaced)).foregroundStyle(Theme.dim)
                }
                if !geometryOutcome.isEmpty {
                    Text(geometryOutcome)
                        .font(.system(size: 9, design: .monospaced))
                        .foregroundStyle(Theme.dim)
                        .fixedSize(horizontal: false, vertical: true)
                        .padding(8)
                        .background(RoundedRectangle(cornerRadius: 10).fill(Color.white.opacity(0.04)))
                }
            })
    }

    /// One tap, one blob: everything needed to tell why a picker stays silent, without a Mac.
    private func diagnosticText() -> String {
        let s = SigningInspector.current
        let build = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "?"
        let buildID = (NSDictionary(contentsOf: Bundle.main.url(forResource: "HyperBuild", withExtension: "plist") ?? URL(fileURLWithPath: "/dev/null")) as? [String: String])?["app_build"] ?? "?"
        let ios = UIDevice.current.systemVersion
        let model = UIDevice.current.model
        let raw = """
        --- iBuilderNX diagnostic ---
        app        \(build) build \(Bundle.main.infoDictionary?["CFBundleVersion"] as? String ?? "?") (\(buildID))
        device     \(model) · iOS \(ios)
        bundle id  \(s.infoPlistBundleID)
        entitled   \(s.entitledBundleID ?? "illisible")
        team       \(s.teamIdentifier ?? "-")
        codedir    \(s.codeDirectoryIdentity ?? "-")
        mismatch   \(s.hasMismatch)  wildcard \(s.isWildcard)
        increased_memory \(s.increasedMemorySummary)
        extended_addressing \(s.extendedAddressingSummary)
        prov_expiry \(s.expirationSummary ?? "-")
        mode       \((SigningInspector.current.hasMismatch || SigningInspector.current.isWildcard) ? "copie" : "sur place")
        keys       \(library.keysPresent)
        --- sélecteur ---
        \(PickerLog.shared.text)
        --- dernier run ---
        \(RunJournal.tail(RunJournal.chainLog))
        """
        return LogRedactor.redact(raw)
    }

    // MARK: - Sauvegardes

    /// One game: its live save, the two actions on it, then the three latest snapshots.
    @ViewBuilder
    private func saveBlock(_ save: Saves.Entry) -> some View {
        let snaps = snapshots[save.id] ?? []
        VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(save.name).font(.hyper(13, .semibold)).foregroundStyle(Theme.text)
                Spacer(minLength: 6)
                Text(save.hasSave ? sizeText(save.bytes) : String(localized: "Aucune sauvegarde")).font(.hyper(10)).foregroundStyle(Theme.dim)
            }
            if let date = save.date {
                Text(verbatim: String(localized: "sauvegarde du \(Saves.humanStamp.string(from: date))"))
                    .font(.hyper(10)).foregroundStyle(Theme.dim)
            }
            HStack(spacing: 6) {
                Button { takeSnapshot(save) } label: { smallPill("Snapshot maintenant") }
                    .disabled(!save.hasSave).opacity(save.hasSave ? 1 : 0.4)
                Button { exportSave(save) } label: { smallPill("Exporter") }
                    .disabled(!save.hasSave).opacity(save.hasSave ? 1 : 0.4)
                Menu {
                    Button { exportJKSV(game: save.name, folder: Saves.liveSave(save.id)) } label: { Label("Exporter vers JKSV", systemImage: "square.and.arrow.up") }
                        .disabled(!save.hasSave)
                    Button { jksvTarget = save; jksvPicking = true } label: { Label("Importer une sauvegarde JKSV…", systemImage: "square.and.arrow.down") }
                        .disabled(chain.running)
                } label: { smallPill(verbatim: "JKSV") }
                    .accessibilityIdentifier("jksv-menu-\(save.id)")
                Spacer(minLength: 0)
            }
            .buttonStyle(.plain)

            if snaps.isEmpty {
                Text("Aucun snapshot : « Snapshot maintenant » en crée un.")
                    .font(.hyper(10)).foregroundStyle(Theme.dim)
            } else {
                VStack(spacing: 6) {
                    ForEach(snaps.prefix(3)) { snap in
                        snapshotRow(snap)
                    }
                }
                if snaps.count > 3 {
                    Text(verbatim: snaps.count - 3 == 1 ? String(localized: "+ 1 autre dans Fichiers › Saves") : String(localized: "+ \(snaps.count - 3) autres dans Fichiers › Saves"))
                        .font(.hyper(10)).foregroundStyle(Theme.dim)
                }
            }
        }
        .padding(10)
        .background(RoundedRectangle(cornerRadius: 14, style: .continuous).fill(Color.white.opacity(0.04)))
        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous)
            .strokeBorder(Color.white.opacity(0.06)))
    }

    /// One snapshot: when, how big, why -- and the three things one does with it.
    private func snapshotRow(_ snap: Saves.Snapshot) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Text(Saves.humanStampPrecise.string(from: snap.date))
                    .font(.hyper(10.5, .medium)).foregroundStyle(Theme.text)
                Text(snap.origin.label)
                    .font(.hyper(9, .semibold))
                    .padding(.horizontal, 5).padding(.vertical, 2)
                    .background(Capsule().fill(originTint(snap.origin).opacity(0.16)))
                    .foregroundStyle(originTint(snap.origin))
                Spacer(minLength: 4)
                Text("\(sizeText(snap.bytes)) · \(snap.fileCount) f.")
                    .font(.hyper(9)).foregroundStyle(Theme.dim)
            }
            HStack(spacing: 6) {
                Button { restoreCandidate = snap } label: { smallPill("Restaurer") }
                Button { exportSnapshot(snap) } label: { smallPill("Exporter") }
                Button { exportJKSV(game: saves.first { $0.id == snap.titleID }?.name ?? snap.titleID, snapshot: snap) } label: { smallPill(verbatim: "JKSV") }
                SendToSourceMenu(file: snap.payload, kind: .save, title: snap.folder, components: UploadStore.components(for: snap)) { smallPill("Envoyer") }
                Button { deleteSnapshot(snap) } label: { smallPill("Supprimer", tint: Theme.error) }
                Spacer(minLength: 0)
            }
            .buttonStyle(.plain)
            Text(snap.isDeduplicated ? "dédupliquée (contenu partagé entre copies)" : snap.method == "clonefile" ? "clone APFS" : "copie (clonefile indisponible)")
                .font(.hyper(9)).foregroundStyle(Theme.dim)
        }
        .padding(8)
        .background(RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Color.white.opacity(0.035)))
    }

    private func originTint(_ origin: Saves.Origin) -> Color {
        switch origin {
        case .manuelle: Theme.ok
        case .auto: Theme.dim
        case .avantRestauration, .avantImport: Theme.warn
        case .profil: Theme.tint
        }
    }

    private var restorePrompt: Binding<Bool> {
        Binding(get: { restoreCandidate != nil },
                set: { if !$0 { restoreCandidate = nil } })
    }

    private func takeSnapshot(_ save: Saves.Entry) {
        if let snap = Saves.snapshot(save) {
            freed = (String(localized: "Snapshot créé : \(snap.folder) · \(byteText(snap.bytes)) · \(snap.method)"), true)
        } else {
            freed = (String(localized: "Snapshot impossible : le dossier save est absent."), false)
        }
        reloadSaves()
    }

    private func exportSave(_ save: Saves.Entry) {
        let r = Saves.exportArchive(save)
        if let url = r.url {
            freed = (String(localized: "Sauvegarde exportée : \(url.lastPathComponent)"), true)
            reloadSaves()   // exports and the storage totals, off the main thread
            shareURL = url
        } else {
            freed = (r.message, false)
        }
    }

    private func exportSnapshot(_ snap: Saves.Snapshot) {
        let gameName = saves.first { $0.id == snap.titleID }?.name
        let r = Saves.exportArchive(snap, gameName: gameName)
        if let url = r.url {
            freed = (String(localized: "Snapshot exporté : \(url.lastPathComponent)"), true)
            reloadSaves()   // exports and the storage totals, off the main thread
            shareURL = url
        } else {
            freed = (r.message, false)
        }
    }

    private func deleteSnapshot(_ snap: Saves.Snapshot) {
        freed = Saves.delete(snap)
            ? (String(localized: "Snapshot supprimé : \(snap.folder)"), true)
            : (String(localized: "Suppression impossible : \(snap.folder)"), false)
        reloadSaves()
    }

    // MARK: - JKSV

    /// A snapshot's files, materialized for the zip when it is deduplicated.
    private func exportJKSV(game: String, snapshot snap: Saves.Snapshot) {
        guard let r = Saves.withReadableFolder(snap, { JKSV.export(game: game, folder: $0) }) else {
            freed = (String(localized: "Snapshot illisible ou abîmé : rien n'a été exporté."), false)
            return
        }
        showJKSVExport(r)
    }

    private func exportJKSV(game: String, folder: URL) {
        showJKSVExport(JKSV.export(game: game, folder: folder))
    }

    private func showJKSVExport(_ r: JKSV.Outcome) {
        freed = (r.message, r.ok)
        reloadSaves()
        if r.ok, let url = r.url { shareURL = url }
    }

    private func importJKSV(_ url: URL, into save: Saves.Entry) {
        guard !chain.running else { freed = (String(localized: "Un build ou un jeu tourne : importe quand il est fini."), false); return }
        let saveID = save.id
        let saveName = save.name
        jksvTarget = nil
        Task.detached(priority: .userInitiated) {
            let scoped = url.startAccessingSecurityScopedResource()
            defer { if scoped { url.stopAccessingSecurityScopedResource() } }
            let r = JKSV.importBackup(from: url, titleID: saveID, gameName: saveName)
            await MainActor.run {
                freed = (r.message, r.ok)
                if r.ok { SaveSyncCheck.shared.clear(titleID: saveID) }
                reloadSaves()
            }
        }
    }

    // MARK: - Optimiser le stockage

    /// The space per game and the one action: what regenerates by itself or is nobody's any more (System/StorageOptimizer.swift says why the
    /// reference app's « replace the game file by an empty one » is not what this app does).
    @ViewBuilder private var optimizeBlock: some View {
        SectionHeader(title: "Espace par jeu", caption: "optimiser")
        if let usage {
            ForEach(usage.games) { g in
                VStack(alignment: .leading, spacing: 2) {
                    HStack {
                        Text(g.name).font(.hyper(12, .semibold)).foregroundStyle(Theme.text).lineLimit(1)
                        Spacer(minLength: 6)
                        Text(sizeText(g.total)).font(.hyper(11, .semibold)).foregroundStyle(Theme.text)
                    }
                    Text(verbatim: [String(localized: "fichier \(sizeText(g.file))"), String(localized: "shaders \(sizeText(g.shaders))"),
                                    String(localized: "sauvegarde \(sizeText(g.saves))"), String(localized: "snapshots \(sizeText(g.snapshots))"),
                                    g.slotSharesExtraction ? String(localized: "build gardé \(sizeText(g.slot)), partagé avec l'extraction")
                                        : g.slot > 0 ? String(localized: "build gardé \(sizeText(g.slot))") : nil,
                                    g.ownsExtraction ? String(localized: "possède l'extraction") : nil].compactMap { $0 }.joined(separator: " · "))
                        .font(.hyper(10)).foregroundStyle(Theme.dim)
                }
            }
            if usage.extractBytes > 0 {
                InfoRow(label: "Extraction (partagée)", value: sizeText(usage.extractBytes) + (usage.extractOwner.map { " · \($0)" } ?? ""), mono: true, tint: Theme.dim)
            }
            Text(verbatim: usage.plan.isEmpty
                 ? String(localized: "Rien à optimiser : aucun dossier de travail abandonné, aucun reste de copie, les snapshots automatiques suivent déjà la règle de conservation.")
                 : String(localized: "Libère \(sizeText(usage.plan.bytes)) : \(usage.plan.folders.count + usage.plan.files.count) reste(s) de travail ou de copie abandonnés, \(usage.plan.oldSnapshots.count) snapshot(s) automatique(s) hors de la règle de conservation (tout sur 24 h, un par jour sur 2 semaines, un par semaine ensuite). Aucun fichier de jeu, aucune sauvegarde, aucun snapshot manuel ou épinglé n'est touché."))
                .font(.hyper(11)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
        } else {
            Text("Mesure en cours…").font(.hyper(11)).foregroundStyle(Theme.dim)
        }
        Button {
            guard let plan = usage?.plan, !plan.isEmpty else { return }
            if let why = optimizeBlocker { freed = (why, false); return }
            confirmOptimize = true
        } label: { pill(optimizing ? "Optimisation…" : "Optimiser le stockage") }
            .buttonStyle(.plain)
            .disabled(usage?.plan.isEmpty ?? true || optimizing || chain.running)
            .opacity((usage?.plan.isEmpty ?? true) ? 0.5 : 1)
            .accessibilityIdentifier("optimize-storage")
        Text("Avec DirectArchive un .nsp, .xci ou .nsz est lu en place : son fichier est le jeu, il n'est jamais remplacé par un fichier vide. Pour libérer l'extraction ou le cache, les deux boutons ci-dessus restent les tiens.")
            .font(.hyper(10)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
    }

    /// Documents/Exports is written by a build (the IPA), a game and a shader preparation (`ObsidianStorageSection`'s busy rule), and read by an
    /// upload of one of its files (IPA, save copy, JKSV zip): « Vider les exports » waits for them.
    private var exportsBusy: Bool {
        let dir = Saves.exportsDir.resolvingSymlinksInPath().path + "/"
        let uploading = uploads.jobs.values.contains { job in
            // an upload's key is `<kind>|<path>` (`UploadStore.key`)
            guard let bar = job.key.firstIndex(of: "|") else { return false }
            return URL(fileURLWithPath: String(job.key[job.key.index(after: bar)...])).resolvingSymlinksInPath().path.hasPrefix(dir)
        }
        return chain.running || RunJournal.running || prep.busyElsewhere || prep.current != nil || prep.clearing || uploading
    }

    private static var exportsBusyText: String {
        String(localized: "Un build, un jeu, une préparation de shaders ou un envoi est en cours : les exports ne sont pas vidés.")
    }

    /// Why nothing may be deleted right now, or nil: a build or a game runs, or a build can still be resumed (its files and work folders are not leftovers).
    private var optimizeBlocker: String? {
        if chain.running || RunJournal.running { return String(localized: "Un build ou un jeu tourne : optimise le stockage quand il est fini.") }
        return nil
    }

    private func measureUsage() {
        Task { await measureUsageNow() }
    }

    /// Nothing is measured before the library has loaded: with no game known yet, every kept build would read as nobody's.
    private func measureUsageNow() async {
        guard library.hasLoaded else { usage = nil; return }
        let games = library.games
        let keep = StorageOptimizer.buildsToKeep(chain: chain, games: games)
        let transfers = !SourceStore.shared.downloads.isEmpty
        let report = await StorageOptimizer.report(games: games, imports: library.imports, keepWorkFor: keep, transfersRunning: transfers,
                                                   snapshotsOf: { Saves.snapshots(for: $0) }, liveSave: { Saves.liveSave($0) })
        // the games changed meanwhile: the measure their change started is the one that counts
        guard library.games.map(\.id) == games.map(\.id) else { return }
        usage = report
    }

    private var optimizeMessage: String {
        guard let plan = usage?.plan else { return "" }
        return String(localized: "Libère \(sizeText(plan.bytes)) : \(plan.folders.count + plan.files.count) reste(s) de travail, de copie ou de build abandonnés, \(plan.oldSnapshots.count) snapshot(s) automatique(s) au-delà des dix derniers. Aucun fichier de jeu, aucune sauvegarde, aucun snapshot manuel, aucun build en pause n'est touché.")
    }

    private func runOptimization() {
        guard library.hasLoaded, let plan = usage?.plan, !plan.isEmpty, optimizeBlocker == nil else { return }
        optimizing = true
        Task {
            let n = await StorageOptimizer.optimize(plan)
            freed = (String(localized: "Stockage optimisé : \(sizeText(n)) libérés."), true)
            optimizing = false
            reloadSaves()
        }
    }

    /// The request of the Siri / Raccourcis action: measure, then show the same confirmation as the button.
    private func answerOptimizeRequest() async {
        guard optimizeRequest.pending, library.hasLoaded else { return }
        optimizeRequest.pending = false
        await measureUsageNow()
        if let why = optimizeBlocker { freed = (why, false); return }
        if usage?.plan.isEmpty ?? true { freed = (String(localized: "Rien à optimiser pour le moment."), true); return }
        confirmOptimize = true
    }

    /// The one reload the card needs: saves, their snapshots, exports and the storage totals (computed off main thread).
    private func reloadSaves() {
        Task { await reloadSavesAsync() }
    }

    private func reloadSavesAsync() async {
        savesGeneration += 1
        let generation = savesGeneration
        let loaded = await Task.detached(priority: .userInitiated) {
            let s = Saves.all(includeWithoutSave: true)
            let ex = Saves.exports()
            var map: [String: [Saves.Snapshot]] = [:]
            for save in s { map[save.id] = Saves.snapshots(for: save.id) }
            let st = Storage.breakdown()
            return (s, ex, map, st)
        }.value
        guard generation == savesGeneration else { return }   // a newer reload started meanwhile: its result is the one shown
        saves = loaded.0
        exports = loaded.1
        snapshots = loaded.2
        storage = loaded.3
        measureUsage()
    }

    private func sizeText(_ n: Int64) -> String {
        fileByteText(n)
    }

    private func smallPill(_ text: LocalizedStringKey, tint: Color = Theme.text) -> some View {
        smallPillLabel(Text(text), tint: tint)
    }

    /// A name that is not translated (JKSV).
    private func smallPill(verbatim text: String) -> some View {
        smallPillLabel(Text(verbatim: text), tint: Theme.text)
    }

    private func smallPillLabel(_ text: Text, tint: Color) -> some View {
        text
            .font(.hyper(10, .semibold))
            .padding(.horizontal, 9).padding(.vertical, 5)
            .background(Capsule().fill(Theme.panel))
            .overlay(Capsule().strokeBorder(Color.white.opacity(0.09)))
            .foregroundStyle(tint)
    }

    private func pill(_ text: LocalizedStringKey) -> some View {
        Text(text)
            .font(.hyper(11, .semibold))
            .padding(.horizontal, 10).padding(.vertical, 7)
            .background(Capsule().fill(Theme.panel))
            .overlay(Capsule().strokeBorder(Color.white.opacity(0.09)))
            .foregroundStyle(Theme.text)
    }

    private func readFacts() {
        var info = ibuilder_address_space()
        if ibuilder_address_space_info(&info) == 0 {
            let eva = SigningInspector.current.extendedAddressing(file: info.extended) == true ? String(localized: "oui") : String(localized: "non")
            let ram = SigningInspector.current.increasedMemory(file: info.increased_memory) == true ? String(localized: "oui") : String(localized: "non")
            addressSpace = String(localized: "EVA \(eva) · RAM+ \(ram) · \(byteText(Int64(info.largest))) max")
        } else {
            addressSpace = String(localized: "indisponible ici")
        }
        identifier = Engine.text { ibuilder_self_identifier($0, $1) }
        if identifier.isEmpty { identifier = "—" }
        var len: Int = 0
        let st = gameapp_identity_status(&len)
        // 0 = no identity, 1 = holding one (its size in len), < 0 = error.
        let eval = CertTeamCheck.evaluate(identityPresent: st == 1, metadata: CertTeamCheck.loadMetadata())
        playInApp = CertTeamCheck.playInApp(health: st < 0 ? .presentUnknown : eval.health, relaxedEnv: String(cString: gameapp_relaxed_signing_env()))
        if st < 0 {
            identityStatus = String(localized: "illisible")
            identityTint = Theme.warn
        } else {
            identityStatus = eval.label
            identityTint = eval.health.isHealthy ? Theme.ok : (eval.health.isProblem ? Theme.warn : Theme.dim)
        }
    }

    /// The .p12 goes straight into the Keychain through the shim; the app never writes it to disk.
    private func storeP12() {
        defer { pendingP12 = nil; passphrase = "" }
        guard let data = pendingP12 else { return }
        let res = SideStoreCertImport.storeManualP12(data, passphrase: passphrase)
        identityNote = res.message
        readFacts()
        reloadSaves()
    }
}

private extension View {
    /// The place `scrollTo(id)` brings to the top: it starts above the card, because the sheet's « Fermer » bar covers the first points of the list.
    func settingsAnchor(_ id: String) -> some View {
        background { Color.clear.id(id).padding(.top, -56).accessibilityHidden(true) }
    }
}
