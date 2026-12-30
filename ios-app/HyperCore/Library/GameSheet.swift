import SwiftUI
import PhotosUI
import UniformTypeIdentifiers

/// The game's page: header with the cover, Play / Delete, three tiles, the settings the chain really reads,
/// the accelerations, saves, the update, the cover, the logs.
struct GameSheet: View {
    let item: ShelfItem
    @EnvironmentObject private var library: LibraryStore
    @EnvironmentObject private var chain: ChainRunner
    @EnvironmentObject private var sources: SourceStore
    @EnvironmentObject private var queue: BuildQueue
    @EnvironmentObject private var shelf: Shelf
    @Environment(\.dismiss) private var dismiss
    @State private var snaps: [Saves.Snapshot] = []
    @State private var sizes: (build: Int64, shaders: Int64) = (0, 0)
    @State private var shareURL: URL?
    @State private var sharingLogs = false
    @ObservedObject private var packShare = ShaderPackShare.shared
    @State private var restoring: Saves.Snapshot?
    @State private var deleteCandidate: Saves.Snapshot?
    @State private var saveBusy = false
    /// bumped when rows were written behind the segments' back (the advice, the diagnostic): the settings card reads them again
    @State private var tick = 0
    /// the answer of the last action on this page (a copy, a restore, the advice, the re-assembly), shown under the buttons
    @State private var feedback: (text: String, ok: Bool)?
    @State private var reassembling = false
    @State private var nupPrograms: [Engine.NupProgramInfo] = []
    /// the program id the package's head names: the program a build takes when none is chosen
    @State private var nupHeadID: UInt64?
    private var nupAutoProgram: Engine.NupProgramInfo? {
        PackageMetaLogic.autoProgram(nupPrograms.map(\.programId), head: nupHeadID).map { nupPrograms[$0] }
    }
    @State private var nupProgramSel: Int? = nil
    @State private var nupVersionSel: UInt32? = nil
    @State private var resigningCert = false
    @ObservedObject private var sideStoreCert = SideStoreCertImport.shared
    @State private var hasIdentity = false
    @State private var pickingP12 = false
    @State private var certHealth: CertTeamCheck.CertHealth = .missing
    @State private var certLabel = ""
    /// what « Jouer » does first with a game of an earlier engine (iOS 26)
    @State private var launchStep: OldFrameworkLogic.Step = .play
    @State private var certImportedAfterFailure = false
    @State private var diagnosis: CrashDoctor.Diagnosis?
    @State private var confirmFix = false
    @State private var showMods = false
    @State private var showControls = false
    @State private var controlsLine = ""
    @State private var showGuide = false
    @State private var guideLine = String(localized: "vide")
    @State private var modsLine = String(localized: "aucun")
    @State private var sheetTab: SheetTab = .perf
    @State private var sessionRecord: SessionRecord?
    @State private var shaderPlan: ShaderPrep.Plan?
    /// the memory advisory of this game on this device (`ibuilder_memory_fit`); nil until measured, `level == nil` where there is no verdict (the simulator)
    @State private var memoryFit: MemoryFit?
    @State private var memoryFitGen = 0
    @State private var customProfiles: [CustomProfile] = []
    @State private var captures: [URL] = []
    @State private var captureThumbs: [URL: UIImage] = [:]
    @State private var isExportOnly = false
    @State private var collectionPrograms: [ProgramSwitch.ProgramOption] = []
    @State private var viewingCapture: URL?
    @State private var perfMetaGen: Int = 0
    /// Answers of the profiles' match and impact estimator that read the game's files (`loadPerfMeta`), with the game they are of; nil until read.
    /// Stores the file fact `checked120` rather than a frozen `hz120` so Low Power Mode and external display changes update live.
    @State private var perfSupports: (id: String, unreal: Bool, checked120: Bool, renderScale: Bool)?
    @State private var reloadGen: Int = 0
    @State private var gfxFeatures = GameGfxFeatures(
        hasRuntimeFile: false,
        shadows: true, trilinear: true, aniso: true,
        tess: false, geo: false, bloom: false, cubemap: false
    )
    private static let apple9Table: Set<String> = Apple9TableLogic.load(bundleURL: Bundle.main.bundleURL)

    @State private var showRemoteBackups = false
    @State private var importingSave = false
    @State private var remoteBackups: [RemoteSourceFile] = []
    /// The sources the last listing could not read (`"<source> : <reason>"`), shown above the list.
    @State private var remoteBackupListErrors: [String] = []
    @State private var loadingRemoteBackups = false
    @State private var restoringRemoteBackup = false
    /// The NAS backup being fetched (its row shows the progress), its progress, cancel flag, the error of the last try, and the listing task.
    @State private var restoringBackupID: String?
    @State private var restoreProgress: Double = 0
    @State private var restoreCancel: CancelFlag?
    @State private var remoteBackupError: String?
    @State private var remoteBackupsTask: Task<Void, Never>?
    @ObservedObject private var upstream = UpstreamRefresh.shared
    /// A save of this game put on the NAS by another device after this one's last change (`SaveSyncCheck`); the person confirms before it replaces anything.
    @ObservedObject private var saveSync = SaveSyncCheck.shared
    @ObservedObject private var uploads = UploadStore.shared
    @State private var confirmNasSave: SaveSyncCheck.Found?
    /// Unresolved iCloud DMSYNC1 conflict for this game (`CloudSavesBookmark`), resolved via one-shot `DM_SAVE_SYNC_CHOICE`.
    @State private var cloudConflict: CloudSavesBookmark.PendingConflict?
    @State private var otherCloudConflicts: [(user: Int, conflict: CloudSavesBookmark.PendingConflict)] = []
    @State private var cloudProbeGen: Int = 0
    @State private var snapsGen: Int = 0
    /// the updates / DLCs of this game a source holds and this device does not (failed, skipped or added since): « Disponible sur le NAS »
    @State private var nasOffer: SourceStore.CompanionChoice?
    private var nasOfferWatchKey: [Int] {
        [sources.files.count, sources.downloads.count, sources.pausedDownloads.count, sources.queuedCompanions.count]
    }
    /// the base game without its update while a newer version is known: « Mise à jour recommandée », which never disables « Build » or « Jouer »
    @State private var updateAdvice: UpdateSelectionLogic.Recommendation?
    /// the last build is a 32-bit program with a profile the app guessed
    @State private var experimentalArm32 = false

    enum SheetTab: String, CaseIterable, Identifiable {
        case perf = "Perf"
        case settings = "Réglages"
        case files = "Mods & Fichiers"
        var id: String { rawValue }
        /// literals, not `LocalizedStringKey(rawValue)`: the key extraction and `check-l10n.sh` only see literals
        var title: LocalizedStringKey {
            switch self {
            case .perf: return "Perf"
            case .settings: return "Réglages"
            case .files: return "Mods & Fichiers"
            }
        }
    }

    private var id: String { item.game?.id ?? item.titleId ?? "" }
    private var game: GameEntry? {
        let tid = id
        return (tid.isEmpty ? nil : library.games.first { $0.id.caseInsensitiveCompare(tid) == .orderedSame }) ?? item.game
    }
    private var isBuilt: Bool { item.state == .built || (game?.built ?? false) }
    /// the game's file is there locally to build from: imported, or a Files bookmark
    private var hasSource: Bool { item.importEntry != nil || item.external != nil }

    /// The .nup the program/version picker reads: one in the app's folders, or one opened in place.
    private var nupSourceKey: String { item.importEntry?.id ?? item.external?.id ?? "" }
    /// Persistence key for NUP program/version selection: title ID when known, else the source key (R10-14).
    private var nupSelKey: String { !id.isEmpty ? id : nupSourceKey }

    private func clearStaleNupVersion(for prog: Engine.NupProgramInfo?) {
        guard let v = nupVersionSel else { return }
        let valid: Bool = {
            guard let p = prog else { return false }
            return v == 0 ? p.hasBase : p.versions.contains(v)
        }()
        if !valid {
            nupVersionSel = nil
            Engine.NupSelectionStore.setVersion(nil, for: nupSelKey)
        }
    }

    /// The .nup's programs for the picker (R9-H9); an opened-in-place one is read through its bookmark, inside its security scope.
    private func loadNupPrograms() async {
        nupProgramSel = Engine.NupSelectionStore.program(for: nupSelKey)
        nupVersionSel = Engine.NupSelectionStore.version(for: nupSelKey)
        let path: String? = item.importEntry?.id
        let external: ExternalGame? = item.external
        guard item.kind == "NUP", path != nil || external != nil else { nupPrograms = []; return }
        let (progs, head): ([Engine.NupProgramInfo], UInt64?) = await Task.detached(priority: .utility) { () -> ([Engine.NupProgramInfo], UInt64?) in
            func look(_ path: String) -> ([Engine.NupProgramInfo], UInt64?) {
                guard !FolderScan.isDataless(path: path) else { return ([], nil) }
                let progs = Engine.readNupPrograms(path: path) ?? []
                return (progs, progs.count > 1 ? Engine.readNupHead(path: path)?.titleId : nil)
            }
            if let path { return look(path) }
            guard let external else { return ([], nil) }
            return ExternalLibrary.withURL(external) { look($0.path) } ?? ([], nil)
        }.value
        guard !Task.isCancelled else { return }
        nupPrograms = progs
        nupHeadID = head
        if let sel = nupProgramSel, !progs.contains(where: { $0.index == sel }) {
            nupProgramSel = nil
            Engine.NupSelectionStore.setProgram(nil, for: nupSelKey)
        }
        let active = progs.first(where: { $0.index == nupProgramSel }) ?? PackageMetaLogic.autoProgram(progs.map(\.programId), head: head).map { progs[$0] }
        clearStaleNupVersion(for: active)
    }
    /// the local file is gone, but a copy of this game still sits on a NAS source
    private var remoteFallback: RemoteFile? { hasSource ? nil : item.remote }
    /// Why « Build » / « Reconstruire » is greyed, nil when it can start.
    private var buildBlockedReason: String? {
        EngineRebuildBannerLogic.buildBlockedReason(hasSource: hasSource, keysNeeded: item.needsProdKeys, keysPresent: library.keysPresent,
                                                    deviceBlockReason: DeviceCompat.blockReason)
    }
    private var resolvedItem: ShelfItem {
        var copy = item
        if let game {
            copy.game = game
            // a built game the boot would refuse keeps « Build »: forcing « Jouer » here led to a boot that refused it (review of 16f4fa1, bug 3)
            if game.built, Shelf.bootRefusal(of: game) == nil { copy.state = .built }
        }
        return copy
    }

    var body: some View {
        let palette = CoverPalette.forItem(name: item.name, iconData: item.icon)
        ZStack(alignment: .bottom) {
            ScrollView {
                VStack(spacing: 0) {
                    // sections erased for the iPhone's 1 MB main stack (see SettingsHome.body)
                    AnyView(header(palette: palette))
                    VStack(spacing: 14) {
                        AnyView(engineRebuildBanner(palette: palette))
                        AnyView(tabPicker(palette: palette))
                        AnyView(feedbackBanner)
                        AnyView(updateAdviceBanner)
                        AnyView(apple9NoticeBanner)
                        AnyView(nasSaveBanner)
                        AnyView(cloudConflictBanner)
                        AnyView(glCaptureBanner)
                        AnyView(collectionProgramsCard(palette: palette))
                        // « Médecin automatique » (System/FlagDoctor.swift): after a failed play run, on every tab (a search runs over several launches)
                        if !id.isEmpty && !ExportedGame.isPlayer {
                            FlagDoctorCard(
                                titleID: id, gameName: item.name, built: isBuilt,
                                onLaunchTrial: {
                                    // the test's flag word is already in `library.games`: `resolvedItem` boots with it
                                    let playItem = resolvedItem
                                    dismiss()
                                    shelf.play(playItem)
                                },
                                onFeedback: { text, ok in
                                    feedback = (text, ok)
                                    tick += 1
                                })
                        }
                        switch sheetTab {
                        case .perf:
                            AnyView(perfTab(palette: palette))
                        case .settings:
                            GameSettingsCard(id: id, refresh: $tick)
                        case .files:
                            AnyView(tiles)
                            PreFlightCard(item: item)
                            if let game, isBuilt { ShaderPrepSection(game: game) }
                            AnyView(savesCard(palette: palette))
                            AnyView(actionsCard)
                            if !id.isEmpty { GameShaderDevToolsView(id: id, refresh: $tick) }
                            AnyView(diagnosisCard)
                            AnyView(storageCard)
                        }
                    }
                    .padding(.horizontal, 20).padding(.top, 12).padding(.bottom, 96)
                }
            }
            .scrollDismissesKeyboard(.immediately)
            // stays behind the keyboard: above it, it would cover the results of the settings search
            VStack(spacing: 0) {
                Spacer(minLength: 0)
                AnyView(floatingCTA(palette: palette))
            }
            .ignoresSafeArea(.keyboard, edges: .bottom)
        }
        .background(Theme.sheet.ignoresSafeArea())
        .preferredColorScheme(.dark)
        .environment(\.gameAccent, palette.bright)
        .environment(\.gameOnAccent, palette.onAccent)
        .onAppear {
            if !id.isEmpty { GameSettingsFile.cleanRetiredSettings(id) }
            reload()
            loadPerfMeta()
            checkNasSave()
            refreshCloudConflict()
        }
        .onChange(of: item.id) { _, _ in
            if !id.isEmpty { GameSettingsFile.cleanRetiredSettings(id) }
            feedback = nil
            memoryFit = nil
            certImportedAfterFailure = false
            reload()
            loadPerfMeta()
            checkNasSave()
            refreshCloudConflict()
        }
        .onChange(of: sheetTab) { _, newTab in
            if newTab == .perf {
                customProfiles = CustomProfilesStore.load(from: GameSettingsFile.customProfilesURL)
            }
        }
        .task(id: DiagnosisKey(rc: chain.lastRC, running: chain.running, game: chain.lastRunGameID)) { await loadDiagnosis() }
        .task(id: nupSourceKey) { await loadNupPrograms() }
        // the title of this entry became known: what was read was for none
        .onChange(of: id) { _, _ in loadPerfMeta() }
        .onChange(of: chain.runEndCount) { _, _ in
            library.refresh()
            loadPerfMeta()   // a build writes what tells the engine of the game
            reload()
            refreshCloudConflict()
        }
        .onChange(of: chain.running, handleChainRunningChange)
        .onReceive(NotificationCenter.default.publisher(for: CloudSavesBookmark.stateDidChange).receive(on: DispatchQueue.main)) { _ in
            cloudProbeGen &+= 1
            if !ExportedGame.isPlayer && CloudSavesBookmark.hasBookmark && !id.isEmpty {
                let slot = Saves.activeUser(for: id)
                cloudConflict = CloudSavesBookmark.pendingConflict(for: id)
                otherCloudConflicts = CloudSavesBookmark.pendingConflicts(for: id, excludingUser: slot)
            } else {
                cloudConflict = nil
                otherCloudConflicts = []
            }
        }
        .onReceive(NotificationCenter.default.publisher(for: .identityDidChange)) { _ in
            refreshIdentityState()
            if hasIdentity && !certHealth.isProblem {
                certImportedAfterFailure = true
            }
        }
        .onReceive(NotificationCenter.default.publisher(for: .NSProcessInfoPowerStateDidChange).receive(on: DispatchQueue.main)) { _ in
            tick += 1
        }
        .onReceive(NotificationCenter.default.publisher(for: UIApplication.didBecomeActiveNotification).receive(on: DispatchQueue.main)) { _ in
            tick += 1
        }
        .confirmationDialog(diagnosis?.fix?.title ?? "", isPresented: $confirmFix, titleVisibility: .visible) {
            if let fix = diagnosis?.fix {
                Button(fix.title) {
                    let line = CrashDoctor.apply(fix, to: id)
                    feedback = (line, line == fix.done)
                    tick += 1
                }
            }
            Button("Annuler", role: .cancel) {}
        } message: { Text(diagnosis?.fix?.question ?? "") }
        .sheet(item: $shareURL) { url in ShareSheet(url: url) }
        .onAppear { takeShaderPack() }
        .onChange(of: packShare.ended?.titleID) { _, tid in if tid != nil { takeShaderPack() } }
        .sheet(item: $viewingCapture) { url in
            CapturePreviewSheet(
                url: url,
                onShare: {
                    viewingCapture = nil
                    shareURL = url
                },
                onDeleted: {
                    viewingCapture = nil
                    reload()
                }
            )
        }
        .sheet(isPresented: $showMods, onDismiss: { reload() }) {
            ModsSheet(name: item.name, titleId: id, built: item.state == .built) {
                dismiss(); shelf.build(item, library: library, chain: chain, queue: queue)
            }
            .environment(\.gameAccent, palette.bright)
            .environment(\.gameOnAccent, palette.onAccent)
        }
        .sheet(isPresented: $showControls, onDismiss: { refreshControlsLine() }) {
            ControlsSheet(name: item.name, titleId: id)
                .environment(\.gameAccent, palette.bright)
                .environment(\.gameOnAccent, palette.onAccent)
        }
        .sheet(isPresented: $showGuide, onDismiss: { refreshGuideLine() }) {
            GameGuideEditorSheet(name: item.name, titleId: id)
        }
        .onAppear { refreshGuideLine(); refreshControlsLine() }
        .onChange(of: nasOfferWatchKey, initial: true) { _, _ in refreshNasOffer() }
        .onChange(of: item.id) { _, _ in refreshNasOffer() }
        // the settings card can switch the account: the save copies listed are then the other account's
        .onChange(of: tick) { _, _ in
            refreshSnapshotsOffMain()
            refreshCloudConflict()
            loadMemoryFit()   // « Mémoire du jeu sur le stockage » is one of the settings it goes by
        }
        .task(id: updateAdviceKey) { await loadUpdateAdvice(updateAdviceKey) }
        .alert("Restaurer cette sauvegarde ?", isPresented: Binding(get: { restoring != nil }, set: { if !$0 { restoring = nil } }), presenting: restoring) { snap in
            Button("Restaurer") { restoreSnapshot(snap) }
            Button("Annuler", role: .cancel) {}
        } message: { _ in Text("Elle remplace la sauvegarde actuelle ; l'état actuel est d'abord conservé (« avant-restauration »).") }
        .alert(SaveProfilesLogic.deleteQuestion(profile: deleteCandidate?.profileName, date: "").title,
               isPresented: Binding(get: { deleteCandidate != nil }, set: { if !$0 { deleteCandidate = nil } }), presenting: deleteCandidate) { snap in
            Button("Supprimer", role: .destructive) { deleteSnapshot(snap) }
            Button("Annuler", role: .cancel) {}
        } message: { snap in
            Text(SaveProfilesLogic.deleteQuestion(profile: snap.profileName, date: Saves.humanStampPrecise.string(from: snap.date)).message)
        }
        .alert("Remplacer la sauvegarde de cet appareil ?", isPresented: Binding(get: { confirmNasSave != nil }, set: { if !$0 { confirmNasSave = nil } }), presenting: confirmNasSave) { found in
            Button("Remplacer") { restoreRemoteBackup(found.zip, pinFirst: true) }
            Button("Annuler", role: .cancel) {}
        } message: { found in
            Text("La sauvegarde de la NAS (\(found.manifest.deviceName), \(Self.relativeDateText(found.savedAt))) remplace celle de cet appareil. L'état actuel est d'abord gardé et épinglé (« avant-sync-nas »).")
        }
        .sheet(isPresented: $showRemoteBackups, onDismiss: { remoteBackupsTask?.cancel(); remoteBackupsTask = nil }) {
            RemoteSaveBackupsSheet(
                gameName: item.name,
                backups: remoteBackups,
                loading: loadingRemoteBackups,
                restoringID: restoringBackupID,
                progress: restoreProgress,
                error: remoteBackupError,
                listErrors: remoteBackupListErrors,
                blocked: chain.running,
                accent: palette.bright,
                onRestore: { remote in restoreRemoteBackup(remote) },
                onCancelRestore: { restoreCancel?.set() },
                onClose: { showRemoteBackups = false }
            )
        }
        .safeFileImporter(isPresented: $importingSave, allowedContentTypes: JKSV.zipTypes, allowsMultipleSelection: false) { result in
            switch result {
            case .success(let urls):
                guard let url = urls.first else { return }
                importLocalSave(url)
            case .failure(let error):
                if (error as? CocoaError)?.code != .userCancelled {
                    feedback = (error.localizedDescription, false)
                }
            }
        }
        .modifier(P12Import(isPresented: $pickingP12) { feedback = ($0, $1) })
    }

    // MARK: Parts

    private func header(palette: CoverPalette) -> some View {
        let _ = shelf.prefsVersion
        let playtime = UIPrefs.formatPlaytime(UIPrefs.playtimeSeconds(for: id))
        let isFav = UIPrefs.isFavorite(item.favoriteKey)
        return ZStack(alignment: .bottomLeading) {
            CoverView(
                name: item.name,
                icon: item.icon,
                cloud: item.state == .cloudOnly || item.state == .downloading,
                radius: 0,
                initialsSize: 80
            )
                .frame(height: 196).frame(maxWidth: .infinity).clipped()
            LinearGradient(
                colors: [palette.glow.opacity(0.35), Color.black.opacity(0.84)],
                startPoint: .top,
                endPoint: .bottom
            )
            .frame(height: 196)
            VStack(alignment: .leading, spacing: 4) {
                Text(item.name).font(Theme.display(24, .bold)).foregroundStyle(.white).lineLimit(2)
                HStack(spacing: 8) {
                    Text([item.titleId, item.meta.isEmpty ? nil : item.meta].compactMap { $0 }.joined(separator: " · "))
                        .font(.system(size: 11, design: .monospaced)).foregroundStyle(.white.opacity(0.78)).lineLimit(2)
                    if !playtime.isEmpty {
                        HStack(spacing: 4) {
                            Image(systemName: "clock.fill").font(.system(size: 10))
                            Text(playtime).font(Theme.body(11, .semibold))
                        }
                        .foregroundStyle(.white)
                        .padding(.horizontal, 8).padding(.vertical, 3)
                        .background(Capsule().fill(Color.black.opacity(0.55)))
                    }
                }
            }
            .padding(.horizontal, 20).padding(.bottom, 14)
        }
        .overlay(alignment: .topLeading) {
            Button { dismiss() } label: {
                Image(systemName: "xmark").font(.system(size: 16, weight: .semibold)).foregroundStyle(.white)
                    .frame(width: 44, height: 44).background(Circle().fill(Color.black.opacity(0.45)))
            }
            .buttonStyle(.plain).padding(12)
        }
        .overlay(alignment: .topTrailing) {
            Button { shelf.toggleFavorite(item) } label: {
                Image(systemName: isFav ? "star.fill" : "star")
                    .font(.system(size: 16, weight: .semibold))
                    .foregroundStyle(isFav ? Theme.warn : .white)
                    .frame(width: 44, height: 44)
                    .background(Circle().fill(Color.black.opacity(0.45)))
            }
            .buttonStyle(.plain).padding(12)
            .accessibilityLabel(isFav ? "Retirer des favoris" : "Épingler aux favoris")
        }
        .frame(height: 196)
    }

    private func tabPicker(palette: CoverPalette) -> some View {
        HStack(spacing: 4) {
            ForEach(SheetTab.allCases) { t in
                let active = sheetTab == t
                Button {
                    withAnimation(.snappy(duration: 0.2)) { sheetTab = t }
                } label: {
                    Text(t.title)
                        .font(Theme.body(13, .semibold))
                        .foregroundStyle(active ? palette.onAccent : Theme.text.opacity(0.78))
                        .frame(maxWidth: .infinity)
                        .frame(height: 34)
                        .background(Capsule().fill(active ? palette.bright : Color.clear))
                }
                .buttonStyle(.plain)
                .accessibilityAddTraits(active ? .isSelected : [])
                .accessibilityHint(Text("Affiche cette section de la fiche du jeu."))
            }
        }
        .padding(4)
        .background(Capsule().fill(Theme.surface))
    }

    @ViewBuilder
    private func perfTab(palette: CoverPalette) -> some View {
        let _ = tick
        let rows = id.isEmpty ? [:] : GameSettingsFile.allEffectiveRows(id)
        let activePreset = id.isEmpty ? "standard" : GameSettingsFile.preset(id)

        if isBuilt && !id.isEmpty, let shaderPlan {
            let shownPlan = ShaderPrep.shared.plan(id) ?? shaderPlan
            if shownPlan.total > 0 || shownPlan.airCount > 0 {
                GameAirBadgeCard(titleID: id, gameName: item.name, plan: shaderPlan, accent: palette.bright)
            }
        }
        if let memoryFit, memoryFit.level != nil {
            MemoryFitView(fit: memoryFit)
        }
        if isBuilt && !id.isEmpty {
            AirStatusCard(titleID: id, flags: game?.flags ?? item.game?.flags ?? 0)
        }
        // until the game's files are read, no profile is said to be the one in use: neither a custom one nor, with custom ones, a built-in one
        let supports = perfSupports.flatMap { $0.id == id ? $0 : nil }
        let matchPending = !customProfiles.isEmpty && supports == nil
        let baseRows = id.isEmpty ? [:] : GameSettingsFile.presetRows(activePreset, for: id)
        let matchedCustomID: String? = id.isEmpty || supports == nil ? nil : customProfiles.first {
            CustomProfilesStore.matches(
                profile: $0,
                basePreset: activePreset,
                basePresetRows: baseRows,
                effectiveRows: rows,
                supports40: GameSettingsFile.supports40(id),
                supportsSwitch2: GameSettingsFile.supportsSwitch2(id),
                supportsUnreal: supports?.unreal ?? false,
                supportsDynRes: GameSettingsFile.supportsDynamicResolution(id),
                gfxFeatures: gfxFeatures,
                supportsSupersample: GameSettingsFile.supportsSupersample(id),
                supports120: GameSettingsFile.screenIs120Hz && (supports?.checked120 ?? false),
                accepted: GameSettingsFile.accepted,
                accepts: GameSettingsFile.accepts(key:value:)
            )
        }?.id

        SessionHistoryChartCard(
            record: sessionRecord,
            accent: palette.primary,
            onReduceHeat: id.isEmpty ? nil : {
                func now(_ key: String) -> String? { GameSettingsFile.effective(id, key)?.value }
                let writes = HeatReduceLogic.rows(
                    thermalCap: now("thermal_cap"),
                    heatGears: now("heat_gears"),
                    skipShadows: now("skip_shadows"),
                    noTrilinear: now("no_trilinear"),
                    shadows: gfxFeatures.shadows,
                    trilinear: gfxFeatures.trilinear
                )
                let names = [
                    "thermal_cap": String(localized: "Bridage thermique"),
                    "heat_gears": String(localized: "Image allégée"),
                    "skip_shadows": String(localized: "Ombres 1/2"),
                    "no_trilinear": String(localized: "Bilinéaire"),
                ]
                let applied = writes.filter { GameSettingsFile.set(id, $0.key, $0.value) }.compactMap { names[$0.key] }
                tick += 1
                feedback = writes.isEmpty ? (String(localized: "Les réglages anti-chauffe sont déjà en place : rien n'a été changé."), true)
                    : applied.isEmpty ? (String(localized: "Le réglage n'a pas pu être écrit : rien n'a changé."), false)
                    : (String(localized: "Réglages anti-chauffe appliqués : \(applied.formatted(.list(type: .and, width: .narrow)))."), true)
            }
        )

        if !id.isEmpty {
            // Quick profile pills (with long-press delete on custom profiles)
            ScrollView(.horizontal) {
                HStack(spacing: 8) {
                    ForEach([
                        ("standard", String(localized: "Standard")),
                        ("memory", String(localized: "Éco / Mémoire")),
                    ] + (GameSettingsFile.supports40(id) ? [("quality_40", String(localized: "Fluide 40"))] : []), id: \.0) { key, title in
                        let on = !matchPending && matchedCustomID == nil && activePreset == key
                        Button {
                            GameSettingsFile.applyBuiltInPreset(key, to: id)
                            tick += 1
                        } label: {
                            Text(title)
                                .font(Theme.body(12, .semibold))
                                .foregroundStyle(on ? palette.onPrimary : Theme.text)
                                .padding(.horizontal, 12).padding(.vertical, 7)
                                .background(Capsule().fill(on ? palette.primary : Theme.surface))
                        }
                        .buttonStyle(.plain)
                    }
                    ForEach(customProfiles) { cp in
                        let on = matchedCustomID == cp.id
                        Button {
                            GameSettingsFile.applyCustomProfile(cp, to: id)
                            tick += 1
                        } label: {
                            Text(cp.name)
                                .font(Theme.body(12, .semibold))
                                .foregroundStyle(on ? palette.onPrimary : Theme.text)
                                .padding(.horizontal, 12).padding(.vertical, 7)
                                .background(Capsule().fill(on ? palette.primary : Theme.raised))
                        }
                        .buttonStyle(.plain)
                        .contextMenu {
                            Button(role: .destructive) {
                                _ = CustomProfilesStore.delete(id: cp.id, in: GameSettingsFile.customProfilesURL)
                                customProfiles = CustomProfilesStore.load(from: GameSettingsFile.customProfilesURL)
                            } label: { Label("Supprimer ce profil", systemImage: "trash") }
                        }
                    }
                }
            }
            .scrollIndicators(.hidden)

            // Live impact estimation badges
            if !id.isEmpty, upstream.status.refreshedIds.contains(id.uppercased()) {
                HStack(spacing: 6) {
                    Image(systemName: "checkmark.seal.fill").font(.system(size: 11, weight: .bold))
                    Text("Profil en ligne à jour").font(Theme.body(12, .semibold))
                }
                .foregroundStyle(palette.bright)
                .padding(.horizontal, 10)
                .padding(.vertical, 5)
                .background(Capsule().fill(palette.bright.opacity(0.14)))
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            // optional (Réglages: « Estimations d'impact des réglages »): rough orders of magnitude from the effective rows, not measurements
            if AppSettings.bool("perf_impact_badges", default: true) {
                let impact = PerfImpactEstimator.estimate(preset: activePreset, rows: rows,
                                                          honoursRenderScale: perfSupports?.id == id && (perfSupports?.renderScale == true))
                VStack(alignment: .leading, spacing: 4) {
                    HStack(spacing: 8) {
                        impactBadgePill(impact.fps, accent: palette.bright)
                        impactBadgePill(impact.heat, accent: palette.bright)
                        impactBadgePill(impact.ram, accent: palette.bright)
                    }
                    Text("Estimation indicative, pas une mesure").font(Theme.body(11)).foregroundStyle(Theme.dim)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }

            // 2x2 Tactile Optimization Tiles (matching the merged Option B settings)
            let reliefMode = MergedSettings.GpuEffectsReliefMode.read(
                skipShadows: rows["skip_shadows"],
                noTrilinear: rows["no_trilinear"],
                skipTess: rows["skip_tess"],
                skipGeo: rows["skip_geo"],
                skipBloom: rows["skip_bloom"],
                skipCubemap: rows["skip_cubemap"]
            )
            let anisoMode = MergedSettings.AnisoMode.read(aniso: rows["aniso"], anisoCap: rows["aniso_cap"])
            let texMode = MergedSettings.TextureQualityMode.read(
                mipSkip: rows["mip_skip"],
                lodBias: rows["lod_bias"],
                lodBiasAuto: rows["lod_bias_auto"],
                ueLodBias: rows["ue_lod_bias"]
            )
            let thermalMode = MergedSettings.ThermalMode.read(
                thermalCap: rows["thermal_cap"],
                heatGears: rows["heat_gears"]
            )

            LazyVGrid(columns: [GridItem(.flexible(), spacing: 10), GridItem(.flexible(), spacing: 10)], spacing: 10) {
                if GameSettingsFile.nvnOnly(id, "skip_shadows") != .hidden {
                    tactileTile(
                        title: "Effets GPU",
                        state: reliefMode == .off ? String(localized: "Auto") : reliefMode == .light ? String(localized: "Léger") : String(localized: "Fort"),
                        impact: String(localized: "GPU −25 %"),
                        symbol: "shadow",
                        active: reliefMode != .off,
                        tint: palette.primary
                    ) {
                        let next: MergedSettings.GpuEffectsReliefMode = reliefMode == .off ? .light : reliefMode == .light ? .strong : .off
                        let plan = MergedSettings.GpuEffectsReliefMode.write(next)
                        if !plan.remove.isEmpty { GameSettingsFile.remove(id, keys: plan.remove) }
                        for (k, v) in plan.set { GameSettingsFile.set(id, k, v) }
                        tick += 1
                    }
                }
                if (supports?.unreal ?? false) || GameSettingsFile.nvnOnly(id, "mip_skip") != .hidden {
                    tactileTile(
                        title: "Textures",
                        state: texMode == .auto ? String(localized: "Auto") : texMode == .high ? String(localized: "Haute") : texMode == .normal ? String(localized: "Normale") : String(localized: "Basse"),
                        impact: String(localized: "Mémoire −"),
                        symbol: "square.grid.3x3.topleft.filled",
                        active: texMode != .auto,
                        tint: palette.primary
                    ) {
                        let next: MergedSettings.TextureQualityMode = texMode == .auto ? .normal : texMode == .normal ? .low : .auto
                        let forces = GameSettingsFile.presetRows(activePreset, for: id)["mip_skip"] != nil
                        let plan = MergedSettings.TextureQualityMode.write(next, isUnreal: supports?.unreal ?? false, profileForcesMipSkip: forces)
                        if !plan.remove.isEmpty { GameSettingsFile.remove(id, keys: plan.remove) }
                        for (k, v) in plan.set { GameSettingsFile.set(id, k, v) }
                        tick += 1
                    }
                }
                if (gfxFeatures.aniso || anisoMode != .auto) && GameSettingsFile.nvnOnly(id, "aniso") != .hidden {
                    tactileTile(
                        title: "Anisotropie",
                        state: anisoMode == .auto ? String(localized: "Auto") : "\(anisoMode.rawValue)×",
                        impact: String(localized: "Netteté / BP"),
                        symbol: "lines.measurement.horizontal",
                        active: anisoMode != .auto,
                        tint: palette.primary
                    ) {
                        let next: MergedSettings.AnisoMode = anisoMode == .auto ? .x2 : anisoMode == .x2 ? .x1 : .auto
                        let plan = MergedSettings.AnisoMode.write(next)
                        if !plan.remove.isEmpty { GameSettingsFile.remove(id, keys: plan.remove) }
                        for (k, v) in plan.set { GameSettingsFile.set(id, k, v) }
                        tick += 1
                    }
                }
                tactileTile(
                    title: "Chaleur",
                    state: thermalMode == .auto ? String(localized: "Auto") : thermalMode == .pictureOnly ? String(localized: "Image seule") : String(localized: "Coupée"),
                    impact: String(localized: "Thermique"),
                    symbol: "snowflake",
                    active: thermalMode != .auto,
                    tint: Theme.ok
                ) {
                    let next: MergedSettings.ThermalMode = thermalMode == .auto ? .pictureOnly : thermalMode == .pictureOnly ? .off : .auto
                    let plan = MergedSettings.ThermalMode.write(next)
                    if !plan.remove.isEmpty { GameSettingsFile.remove(id, keys: plan.remove) }
                    for (k, v) in plan.set { GameSettingsFile.set(id, k, v) }
                    tick += 1
                }
            }

            if !captures.isEmpty {
                capturesCard
            }
        }
    }

    private func impactBadgePill(_ badge: PerfImpactBadge, accent: Color) -> some View {
        let tone: Color = switch badge.tone {
        case .ok: Theme.ok
        case .accent: accent
        case .warn: Theme.warn
        case .neutral: Theme.muted
        }
        return HStack(spacing: 4) {
            Image(systemName: badge.symbol).font(.system(size: 10, weight: .bold))
            Text(badge.label).font(Theme.body(11, .semibold))
        }
        .foregroundStyle(tone)
        .padding(.horizontal, 9)
        .padding(.vertical, 5)
        .background(Capsule().fill(tone.opacity(badge.tone == .neutral ? 0.10 : 0.16)))
    }

    private var capturesCard: some View {
        VStack(alignment: .leading, spacing: 10) {
            SectionLabel(title: "Captures en jeu", trailing: String(captures.count))
            ScrollView(.horizontal) {
                HStack(spacing: 10) {
                    ForEach(captures) { url in
                        if let img = captureThumbs[url] {
                            Button { viewingCapture = url } label: {
                                Image(uiImage: img)
                                    .resizable()
                                    .aspectRatio(16 / 9, contentMode: .fill)
                                    .frame(width: 128, height: 72)
                                    .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
                                    .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.line))
                            }
                            .buttonStyle(.plain)
                        }
                    }
                }
            }
            .scrollIndicators(.hidden)
        }
        .padding(14)
        .background(RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous).fill(Theme.surface))
    }

    private func tactileTile(
        title: LocalizedStringKey,
        state: String,
        impact: String,
        symbol: String,
        active: Bool,
        tint: Color,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            VStack(alignment: .leading, spacing: 6) {
                HStack {
                    Image(systemName: symbol)
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(active ? tint : Theme.muted)
                    Spacer()
                    Circle()
                        .fill(active ? tint : Theme.raised)
                        .frame(width: 9, height: 9)
                }
                Text(title)
                    .font(Theme.body(14, .semibold))
                    .foregroundStyle(Theme.text)
                Text(state)
                    .font(Theme.body(12))
                    .foregroundStyle(active ? tint : Theme.muted)
                Text(impact)
                    .font(Theme.display(10, .bold))
                    .foregroundStyle(active ? tint : Theme.dim)
                    .padding(.horizontal, 7)
                    .padding(.vertical, 3)
                    .background(Capsule().fill(active ? tint.opacity(0.16) : Theme.ground))
            }
            .padding(12)
            .frame(maxWidth: .infinity, alignment: .leading)
            .cardSurface(border: active ? tint.opacity(0.5) : Theme.line)
        }
        .buttonStyle(.plain)
    }

    /// Only for a game on this device (a game still on a source gets them with its download).
    private func refreshNasOffer() {
        nasOffer = item.remote == nil && !id.isEmpty ? sources.companionChoice(forTitleId: id, title: item.name) : nil
    }

    /// What `updateAdvice` depends on: read again when the game, its files, its build or the sources' offer change.
    private struct UpdateAdviceKey: Equatable {
        let id: String; let file: String?; let built: Bool; let update: String?; let sourceHasUpdate: Bool; let runs: Int
    }

    private var updateAdviceKey: UpdateAdviceKey {
        let local = Shelf.updateFile(forTitleId: id, library: library)?.path ?? Shelf.externalUpdate(for: id, library: library)?.id
        return UpdateAdviceKey(id: id, file: item.importEntry?.id ?? item.external?.id, built: isBuilt, update: local,
                               sourceHasUpdate: nasOffer.map { CompanionChoiceLogic.counts($0.entries).updates > 0 } ?? false, runs: chain.runEndCount)
    }

    /// The table, the build ids and the file's content metas are read off the main thread.
    private func loadUpdateAdvice(_ key: UpdateAdviceKey) async {
        let titleId = key.id
        experimentalArm32 = await Task.detached(priority: .utility) { RemoteCovers.isExperimentalArm32(titleId: titleId) }.value
        guard !Task.isCancelled else { return }
        // a .nup or a dump folder carries its own updates: no .nsp update is offered or advised for it
        guard !key.id.isEmpty, item.kind != "NUP", item.kind != "DUMP", item.importEntry != nil || item.external != nil || isBuilt, key.update == nil else {
            updateAdvice = nil
            return
        }
        let path = item.importEntry?.id
        let external = item.external
        let advice = await Task.detached(priority: .utility) { () -> UpdateSelectionLogic.Recommendation? in
            let stamp = UpdateSelectionLogic.BuiltUpdateStamp.stampURL(gameDir: Engine.gameDir(key.id))
            let builtWithUpdate = key.built && FileManager.default.fileExists(atPath: stamp.path)
            let metas: [PackageMeta]? = Engine.loadDirectKeys(reason: "mise à jour recommandée")
                ? (path.flatMap { FolderScan.isDataless(path: $0) ? nil : Engine.readContentMetas(path: $0) }
                    ?? external.flatMap { ExternalLibrary.withURL($0) { FolderScan.isDataless(path: $0.path) ? nil : Engine.readContentMetas(path: $0.path) } ?? nil })
                : nil
            let fileHasUpdate = metas.flatMap { m in m.isEmpty ? nil : m.contains { $0.kind == .patch && $0.applicationHex == key.id.uppercased() } }
            return UpdateSelectionLogic.recommendation(gameTsv: RemoteCovers.knownGameTable(titleId: key.id),
                                                       buildIds: key.built ? Mods.buildIDs(titleId: key.id) : [],
                                                       hasUpdate: builtWithUpdate, fileHasUpdate: fileHasUpdate, sourceHasUpdate: key.sourceHasUpdate)
        }.value
        guard !Task.isCancelled else { return }
        updateAdvice = advice
    }

    private static func updateAdviceText(_ advice: UpdateSelectionLogic.Recommendation) -> String {
        if let v = advice.version {
            return String(localized: "Mise à jour recommandée : la version \(v) est celle que le profil de ce jeu connaît. Sans elle, le jeu peut avoir des bugs ou ne pas se lancer.")
        }
        return String(localized: "Mise à jour recommandée : ce jeu est ici dans sa version de base. Sans sa mise à jour, il peut avoir des bugs ou ne pas se lancer.")
    }

    /// « 1 mise à jour · 2 DLC »
    static func nasOfferLine(_ offer: SourceStore.CompanionChoice) -> String {
        let n = CompanionChoiceLogic.counts(offer.entries)
        var parts: [String] = []
        if n.updates == 1 { parts.append(String(localized: "1 mise à jour")) } else if n.updates > 1 { parts.append(String(localized: "\(n.updates) mises à jour")) }
        if n.dlcs > 0 { parts.append(String(localized: "\(n.dlcs) DLC")) }
        return parts.joined(separator: " · ")
    }

    private var actionsCard: some View {
        GroupCard {
            Button { dismiss(); shelf.pickingCover = item } label: { ListRow(title: "Choisir une couverture…", symbol: "photo") }
                .buttonStyle(.plain)
            Hairline()
            if item.kind != "NUP" && item.kind != "DUMP" {
                Button { dismiss(); shelf.pickingUpdate = item } label: {
                    ListRow(title: "Ajouter mise à jour ou DLC…", value: item.extras ?? String(localized: "aucune"), symbol: "plus.square.on.square")
                }.buttonStyle(.plain)
                Hairline()
                // B: an update / DLC that failed or was left on the source is said here and offered again (« Mises à jour et DLC », no « Jeu seul »)
                if let offer = nasOffer {
                    Button { dismiss(); sources.offerCompanions(forTitleId: offer.titleId, title: item.name) } label: {
                        ListRow(title: "Disponible sur le NAS", value: Self.nasOfferLine(offer), symbol: "externaldrive.connected.to.line.below")
                    }
                    .buttonStyle(.plain)
                    .accessibilityIdentifier("game-nas-companions")
                    Hairline()
                }
            }
            DLCRow(item: item, id: id); Hairline()
            if item.kind == "NUP", !nupPrograms.isEmpty {
                let activeProg = nupPrograms.first(where: { $0.index == nupProgramSel }) ?? nupAutoProgram
                if nupPrograms.count > 1 {
                    Menu {
                        Button(String(localized: "Auto")) {
                            nupProgramSel = nil
                            Engine.NupSelectionStore.setProgram(nil, for: nupSelKey)
                            clearStaleNupVersion(for: nupAutoProgram)
                        }
                        ForEach(nupPrograms, id: \.index) { p in
                            Button("p\(p.index) · \(p.programId)") {
                                nupProgramSel = p.index
                                Engine.NupSelectionStore.setProgram(p.index, for: nupSelKey)
                                clearStaleNupVersion(for: p)
                            }
                        }
                    } label: {
                        ListRow(title: "NUP", value: nupProgramSel.map { "p\($0)" } ?? String(localized: "Auto"), symbol: "square.stack.3d.up")
                    }.buttonStyle(.plain)
                    Hairline()
                }
                if let p = activeProg, (p.versions.count + (p.hasBase ? 1 : 0)) > 1 {
                    Menu {
                        Button(String(localized: "Auto")) {
                            nupVersionSel = nil
                            Engine.NupSelectionStore.setVersion(nil, for: nupSelKey)
                        }
                        if p.hasBase {
                            Button("v0") {
                                nupVersionSel = 0
                                Engine.NupSelectionStore.setVersion(0, for: nupSelKey)
                            }
                        }
                        ForEach(p.versions.reversed(), id: \.self) { v in
                            Button("v\(v)") {
                                nupVersionSel = v
                                Engine.NupSelectionStore.setVersion(v, for: nupSelKey)
                            }
                        }
                    } label: {
                        ListRow(title: "Version", value: nupVersionSel.map { "v\($0)" } ?? String(localized: "Auto"), symbol: "tag")
                    }.buttonStyle(.plain)
                    Hairline()
                }
            }
            if !id.isEmpty {
                Button { showControls = true } label: { ListRow(title: "Commandes", value: controlsLine, symbol: "gamecontroller") }
                    .buttonStyle(.plain).accessibilityIdentifier("game-controls")
                Hairline()
            }
            if Mods.valid(id) {
                Button { showMods = true } label: { ListRow(title: "Mods et cheats", value: modsLine, symbol: "wand.and.stars") }
                    .buttonStyle(.plain).accessibilityIdentifier("game-mods")
                Hairline()
                // the graphics mods catalogue (Mods.graphicsCatalogue, shipped empty): a section only when an entry matches this game
                let suggested = Mods.suggestedGraphicsMods(id)
                if !suggested.isEmpty {
                    VStack(alignment: .leading, spacing: 6) {
                        Text("Mods graphiques suggérés").font(Theme.body(13, .semibold)).foregroundStyle(Theme.text)
                        ForEach(suggested, id: \.sourceURL) { m in
                            if let url = URL(string: m.sourceURL) {
                                Link(destination: url) {
                                    VStack(alignment: .leading, spacing: 1) {
                                        Text(verbatim: m.name).font(Theme.body(13)).foregroundStyle(Theme.text)
                                        Text("Licence : \(m.licence)").font(Theme.body(11)).foregroundStyle(Theme.muted)
                                    }
                                }
                            }
                        }
                        Text("Lien vers la source du mod : rien n'est téléchargé par l'app.").font(Theme.body(11)).foregroundStyle(Theme.dim)
                    }
                    .padding(.horizontal, 16).padding(.vertical, 10)
                    .accessibilityIdentifier("game-graphics-mods")
                    Hairline()
                }
            }
            if !id.isEmpty {
                Button { showGuide = true } label: { ListRow(title: "Guide et carte", value: guideLine, symbol: "map") }
                    .buttonStyle(.plain).accessibilityIdentifier("game-guide")
                Hairline()
            }
            Button { shareLogs() } label: { ListRow(title: "Logs", value: "Les plus récents, dans un zip", symbol: "doc.text") }
                .buttonStyle(.plain)
                .disabled(sharingLogs)
            if !id.isEmpty {
                Hairline()
                Button { shareCompatCard() } label: {
                    ListRow(title: "Fiche du jeu", value: "ce qui a été mesuré, en texte", symbol: "list.bullet.clipboard",
                            caption: "Durée, images par seconde, chaleur et réglages de la dernière partie. Elle ne dit jamais « compatible » : seulement ce qui a été mesuré.")
                }
                .buttonStyle(.plain).accessibilityIdentifier("game-compat-card")
            }
            if isBuilt, let g = game, !ExportedGame.isPlayer {
                Hairline()
                Button {
                    dismiss()
                    shelf.exporting = g
                } label: {
                    ListRow(title: "Exporter en IPA…", value: "LiveContainer / SideStore", symbol: "square.and.arrow.up.on.square")
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier("game-export-ipa")
            }
            if !id.isEmpty, ShaderPackTransfer.hasInstalledPack(titleID: id, flags: game?.flags ?? 0) {
                Hairline()
                shaderPackRow
            }
            if !id.isEmpty {
                let airOff = GameSettingsFile.value(id, "air_emit") == "0"
                let globalAirOn = AppSettings.bool("shader_air_emit", default: true)
                let airValue: String = airOff
                    ? String(localized: "Forcé .metal")
                    : globalAirOn ? String(localized: "Auto") : String(localized: "Auto (coupé dans Réglages)")
                let airTint: Color = (airOff || !globalAirOn) ? Theme.warn : Theme.ok
                Hairline()
                HStack(spacing: 8) {
                    Button {
                        if airOff {
                            _ = GameSettingsFile.remove(id, keys: ["air_emit"])
                            feedback = (String(localized: "Compilateur AIR automatique réactivé pour ce jeu. Effet au prochain build."), true)
                        } else {
                            _ = GameSettingsFile.set(id, "air_emit", "0")
                            feedback = (String(localized: "Compilateur AIR désactivé pour ce jeu. Effet au prochain build."), true)
                        }
                        tick += 1
                    } label: {
                        ListRow(
                            title: "Compilateur AIR",
                            value: airValue,
                            valueTint: airTint,
                            symbol: "cpu",
                            chevron: false,
                            caption: "Effet au prochain build."
                        )
                    }
                    .buttonStyle(.plain)
                    InfoHintButton(
                        title: "Compilateur AIR (par jeu)",
                        message: "Auto compile en binaire AIR sur \(DeviceCompat.deviceWord) avec repli .metal automatique (ou en .metal si AIR est coupé dans Réglages). Bascule sur Forcé .metal uniquement si ce jeu présente un bug visuel ou graphique avec AIR. Effet au prochain build."
                    )
                    .padding(.trailing, 14)
                }
            }
            Hairline()
            if let remote = remoteFallback {
                let downloading = sources.downloads[remote.id] != nil
                Button { sources.download(remote); dismiss() } label: {
                    ListRow(title: "Télécharger depuis la NAS",
                            value: downloading ? "en cours…" : nil,
                            symbol: "icloud.and.arrow.down",
                            chevron: false,
                            caption: "Le fichier local a disparu mais une copie est sur la NAS : retélécharge-la pour reconstruire le jeu.")
                }
                .buttonStyle(.plain).disabled(downloading)
                .accessibilityIdentifier("game-redownload-nas")
            } else {
                let missing = EngineRebuildBannerLogic.sourceMissing(hasSource: hasSource)
                Button { dismiss(); shelf.build(item, library: library, chain: chain, queue: queue) } label: {
                    ListRow(title: chain.running ? Text("Reconstruire (mettre en file)") : Text("Reconstruire"), symbol: "arrow.clockwise", caption: missing.map { Text(verbatim: $0) })
                }.buttonStyle(.plain).disabled(!hasSource)
            }
            // a game of a previous engine whose library is of another shader chain: this host would refuse its library, only a rebuild moves it
            if isBuilt, !id.isEmpty, let refused = EngineRebuildBannerLogic.reassembleRefused(otherChain: resolvedItem.previousEngineOtherChain) {
                Hairline()
                ListRow(title: Text("Réassembler le moteur"), symbol: "bolt.shield", chevron: false, caption: Text(verbatim: refused))
                    .opacity(0.6)
                    .accessibilityIdentifier("game-reassemble-refused")
                if hasIdentity, !ExportedGame.isPlayer {
                    Hairline()
                    Button { guard !chain.running else { return }; resigningCert = true; reassembling = true; chain.resignFramework(for: id) } label: {
                        ListRow(title: "Re-signer le jeu (nouveau .p12)", value: chain.running && resigningCert ? "en cours…" : nil, symbol: "signature", chevron: false,
                                caption: "Re-signe uniquement le framework du jeu avec ton certificat .p12 actuel en quelques secondes, sans toucher au moteur ni aux shaders.")
                    }
                    .buttonStyle(.plain).disabled(chain.running)
                    .accessibilityIdentifier("game-resign-cert")
                }
            } else if isBuilt, !id.isEmpty {
                Hairline()
                Button { guard !chain.running else { return }; reassembling = true; chain.reassembleHost(for: id) } label: {
                    ListRow(title: "Réassembler le moteur", value: chain.running && reassembling && !resigningCert ? "en cours…" : nil, symbol: "bolt.shield", chevron: false,
                            caption: "Refait seulement le fichier du moteur de ce jeu, avec le moteur actif : plus rapide qu'une reconstruction, rien d'autre n'est retraité.")
                }
                .buttonStyle(.plain).disabled(chain.running)
                .accessibilityIdentifier("game-reassemble")
                if hasIdentity, !ExportedGame.isPlayer {
                    Hairline()
                    Button { guard !chain.running else { return }; resigningCert = true; reassembling = true; chain.resignFramework(for: id) } label: {
                        ListRow(title: "Re-signer le jeu (nouveau .p12)", value: chain.running && resigningCert ? "en cours…" : nil, symbol: "signature", chevron: false,
                                caption: "Re-signe uniquement le framework du jeu avec ton certificat .p12 actuel en quelques secondes, sans toucher au moteur ni aux shaders.")
                    }
                    .buttonStyle(.plain).disabled(chain.running)
                    .accessibilityIdentifier("game-resign-cert")
                }
            }
        }
    }

    private func floatingCTA(palette: CoverPalette) -> some View {
        let local = item.importEntry != nil || item.game != nil || item.external != nil
        // the memory advisory, before Play, only when the game will not fit this device; it never disables the button
        let memoryWarning = resolvedItem.state == .built ? memoryFit.flatMap { MemoryFitLogic.playWarning($0, device: DeviceCompat.deviceWord) } : nil
        // « Build » greyed (no file to build from, no prod.keys, a device that cannot run games): said here, not only greyed
        let sourceMissing = (resolvedItem.state == .notBuilt && remoteFallback == nil) ? buildBlockedReason : nil
        // signed ad hoc for export only (no .p12 at build time): the boot refuses it, so « Jouer » is greyed and says why (FrameworkCheck.exportOnly)
        let exportOnly = resolvedItem.state == .built && !ExportedGame.isPlayer && isExportOnly
        let certBuildFailure = !ExportedGame.isPlayer && diagnosis?.certificate == true
        return VStack(spacing: 8) {
        if exportOnly {
            let canResignNow = hasIdentity && !certHealth.isProblem && !id.isEmpty
            Label(FrameworkCheck.exportOnlyReason(hasIdentity: canResignNow), systemImage: "signature")
                .font(Theme.body(12))
                .foregroundStyle(Theme.warn)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
                .accessibilityIdentifier("game-export-only")
            if canResignNow {
                Button { resigningCert = true; reassembling = true; chain.resignFramework(for: id) } label: {
                    Label(chain.running && resigningCert ? "Re-signature en cours…" : "Re-signer avec le .p12", systemImage: "signature")
                        .font(Theme.body(13, .semibold))
                        .foregroundStyle(Theme.text)
                        .frame(maxWidth: .infinity).padding(.vertical, 8)
                        .background(RoundedRectangle(cornerRadius: 10).fill(Theme.tint.opacity(0.24)))
                }
                .buttonStyle(.plain).disabled(chain.running)
                .accessibilityIdentifier("game-export-only-resign")
            } else {
                if hasIdentity && certHealth.isProblem {
                    Label(String(localized: "Certificat actuel inutilisable (\(certLabel)) : importe le bon .p12 pour re-signer ce jeu."), systemImage: "exclamationmark.triangle.fill")
                        .font(Theme.body(12))
                        .foregroundStyle(Theme.warn)
                        .fixedSize(horizontal: false, vertical: true)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                certQuickImportRow()
            }
        } else if certBuildFailure && !certImportedAfterFailure {
            let failureHint = hasIdentity
                ? String(localized: "Le certificat importé ne correspond pas ou est invalide : importe le bon .p12 puis relance.")
                : String(localized: "Aucun certificat .p12 importé : importe-le puis relance.")
            Label(failureHint, systemImage: "signature")
                .font(Theme.body(12))
                .foregroundStyle(Theme.warn)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
            certQuickImportRow()
        } else if certBuildFailure && certImportedAfterFailure && isBuilt && resolvedItem.state == .built && hasIdentity && !certHealth.isProblem && !id.isEmpty {
            Button { resigningCert = true; reassembling = true; chain.resignFramework(for: id) } label: {
                Label(chain.running && resigningCert ? "Re-signature en cours…" : "Re-signer le jeu (nouveau .p12)", systemImage: "signature")
                    .font(Theme.body(13, .semibold))
                    .foregroundStyle(Theme.text)
                    .frame(maxWidth: .infinity).padding(.vertical, 8)
                    .background(RoundedRectangle(cornerRadius: 10).fill(Theme.tint.opacity(0.24)))
            }
            .buttonStyle(.plain).disabled(chain.running)
            .accessibilityIdentifier("game-cert-resign")
        }
        if let sourceMissing {
            Label(sourceMissing, systemImage: "doc.badge.ellipsis")
                .font(Theme.body(12))
                .foregroundStyle(Theme.warn)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
                .accessibilityIdentifier("game-source-missing")
        }
        if let memoryWarning {
            Label(memoryWarning, systemImage: "memorychip")
                .font(Theme.body(12))
                .foregroundStyle(Theme.warn)
                .lineLimit(3)
                .frame(maxWidth: .infinity, alignment: .leading)
                .accessibilityIdentifier("game-memory-warning")
        }
        if experimentalArm32, resolvedItem.state != .building {
            Label("Jeu 32 bits : expérimental. Son profil est deviné par l'app ; il peut ne pas démarrer ou s'arrêter en cours de partie.", systemImage: "testtube.2")
                .font(Theme.body(12))
                .foregroundStyle(Theme.warn)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
                .accessibilityIdentifier("game-arm32-experimental")
        }
        HStack(spacing: 10) {
            switch resolvedItem.state {
            case .built:
                let canPlay = !chain.running && DeviceCompat.canRun && !exportOnly
                Button { dismiss(); shelf.play(resolvedItem) } label: {
                    CTALabel(title: chain.running ? "Build en cours…" : "Jouer", symbol: "play.fill", ink: canPlay ? palette.onPrimary : Theme.dim, fill: canPlay ? palette.primary : Theme.raised)
                }
                .buttonStyle(.plain).disabled(!canPlay)
            case .notBuilt:
                if let remote = remoteFallback {
                    let downloading = sources.downloads[remote.id] != nil
                    Button { sources.download(remote); dismiss() } label: {
                        CTALabel(title: downloading ? "Téléchargement en cours…" : "Télécharger depuis la NAS", symbol: "icloud.and.arrow.down", ink: downloading ? Theme.dim : palette.onPrimary, fill: downloading ? Theme.raised : palette.primary)
                    }
                    .buttonStyle(.plain).disabled(downloading)
                } else {
                    let ok = hasSource && (library.keysPresent || !item.needsProdKeys) && DeviceCompat.canRun
                    Button { dismiss(); shelf.build(item, library: library, chain: chain, queue: queue) } label: {
                        CTALabel(title: chain.running ? "Mettre en file" : "Build", symbol: chain.running ? "list.number" : "hammer.fill", ink: ok ? palette.onPrimary : Theme.dim, fill: ok ? palette.primary : Theme.raised)
                    }
                    .buttonStyle(.plain).disabled(!ok)
                }
            case .paused:
                let canResume = !chain.running && DeviceCompat.canRun
                Button { dismiss(); shelf.resume(item, library: library, chain: chain, queue: queue) } label: {
                    CTALabel(title: "Reprendre", symbol: "play.fill", ink: canResume ? Theme.onAccent : Theme.dim, fill: canResume ? Theme.warn : Theme.raised)
                }
                .buttonStyle(.plain).disabled(!canResume)
            case .building:
                Button { dismiss(); shelf.requestedBuildTab = "builds"; shelf.requestedTab = "Build" } label: {
                    CTALabel(title: "Voir le build", symbol: "list.bullet.rectangle", ink: Theme.text, fill: Theme.raised)
                }
                .buttonStyle(.plain)
            case .cloudOnly:
                let paused = item.remote.map(sources.isPaused) ?? false
                Button { if let r = item.remote { sources.download(r) }; dismiss() } label: {
                    CTALabel(title: paused ? "Reprendre" : "Télécharger", symbol: paused ? "play.fill" : "icloud.and.arrow.down", ink: palette.onPrimary, fill: palette.primary)
                }
                .buttonStyle(.plain)
            case .downloading:
                let canCancel = sources.downloads[item.remote?.id ?? ""] != nil
                let canPause = item.remote.map(sources.canPause) ?? false
                let isPausing = item.remote.map(sources.isPausing) ?? false
                if canPause || isPausing {
                    Button { if let r = item.remote { sources.pause(r) } } label: {
                        CTALabel(title: isPausing ? "Mise en pause…" : "Pause", symbol: "pause.fill", ink: Theme.text, fill: Theme.raised)
                    }
                    .buttonStyle(.plain).disabled(!canPause || isPausing)
                }
                Button { if let r = item.remote { sources.cancel(r) }; dismiss() } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 16, weight: .bold))
                        .foregroundStyle(Theme.error)
                        .frame(width: 50, height: 50)
                        .background(Circle().fill(Theme.raised))
                }
                .buttonStyle(.plain).disabled(!canCancel)
            }
            if local && resolvedItem.state != .building {
                Button { shelf.confirmDelete = item; dismiss() } label: {
                    Image(systemName: "trash")
                        .font(.system(size: 16, weight: .semibold))
                        .foregroundStyle(Theme.error)
                        .frame(width: 50, height: 50)
                        .background(Circle().fill(Theme.raised))
                }
                .buttonStyle(.plain).disabled(chain.running)
            }
        }
        }
        .padding(.horizontal, 20)
        .padding(.vertical, 10)
        .background(.ultraThinMaterial)
    }

    private func certQuickImportRow() -> some View {
        HStack(spacing: 8) {
            ForEach(CertStore.offered) { store in
                Button { sideStoreCert.openStore(store) } label: {
                    Label("\(store.name) (1 tap)", systemImage: "arrow.down.app")
                        .font(Theme.body(12, .semibold))
                        .lineLimit(1).minimumScaleFactor(0.7)
                        .foregroundStyle(Theme.tint)
                        .frame(maxWidth: .infinity).padding(.vertical, 7)
                        .background(RoundedRectangle(cornerRadius: 10).fill(Theme.tint.opacity(0.20)))
                }
                .buttonStyle(.plain)
            }
            Button { pickingP12 = true } label: {
                Label("Importer un .p12", systemImage: "key.horizontal")
                    .font(Theme.body(12, .semibold))
                    .foregroundStyle(Theme.text)
                    .frame(maxWidth: .infinity).padding(.vertical, 7)
                    .background(RoundedRectangle(cornerRadius: 10).fill(Color.white.opacity(0.08)))
            }
            .buttonStyle(.plain)
            if SideStoreCertImport.runsInLiveContainer {
                Button {
                    sideStoreCert.importFromLiveContainer(automatic: false)
                    feedback = (sideStoreCert.lastMessage, sideStoreCert.lastSuccess)
                } label: {
                    Label("LiveContainer", systemImage: "shippingbox")
                        .font(Theme.body(12, .semibold))
                        .foregroundStyle(Theme.tint)
                        .padding(.horizontal, 10).padding(.vertical, 7)
                        .background(RoundedRectangle(cornerRadius: 10).fill(Theme.tint.opacity(0.20)))
                }
                .buttonStyle(.plain)
            }
        }
        .accessibilityIdentifier("game-cert-quick-import")
    }

    private func handleChainRunningChange(_ oldValue: Bool, _ running: Bool) {
        _ = oldValue
        if running {
            certImportedAfterFailure = false
            return
        }
        guard reassembling else { return }
        let wasResign = resigningCert
        reassembling = false
        resigningCert = false
        let ok = chain.lastRC == 0
        let why = chain.lastResult.isEmpty ? String(localized: "voir les logs") : chain.lastResult
        if wasResign {
            refreshIdentityState()
            if ok {
                if certHealth.isProblem {
                    feedback = (String(localized: "Jeu re-signé, mais le certificat pose problème (\(certLabel)) : le lancement dans l'app risque d'échouer."), false)
                } else if certHealth.isHealthy {
                    feedback = (String(localized: "Jeu re-signé avec ton certificat .p12 actuel : prêt à jouer."), true)
                } else {
                    feedback = (String(localized: "Jeu re-signé avec ton certificat .p12 actuel."), true)
                }
            } else {
                feedback = (String(localized: "Re-signature impossible : \(why)"), false)
            }
        } else {
            feedback = (ok ? String(localized: "Moteur réassemblé : « \(item.name) » utilise le moteur actif.") : String(localized: "Réassemblage impossible : \(why)"), ok)
        }
    }

    private func refreshIdentityState() {
        var len = 0
        let present = gameapp_identity_status(&len) == 1
        hasIdentity = present
        let eval = CertTeamCheck.evaluate(identityPresent: present, metadata: CertTeamCheck.loadMetadata(), inProfile: CertProfileCheck.current)
        certHealth = eval.health
        certLabel = eval.label
        launchStep = resolvedItem.previousEngineNote != nil && !id.isEmpty ? FrameworkCheck.launchStep(titleID: id, flags: Engine.flags(titleId: id)) : .play
    }

    /// The memory advisory: the core reads the game's table and its settings and measures this device (os_proc_available_memory, the address space), off the main thread.
    private func loadMemoryFit() {
        memoryFitGen &+= 1
        let gen = memoryFitGen
        let tid = id
        let docs = Engine.documents
        let bundle = Bundle.main.bundleURL
        guard !tid.isEmpty else { return }
        Task.detached(priority: .utility) {
            let fit = MemoryFitView.load(titleID: tid, documents: docs, bundle: bundle)
            await MainActor.run {
                guard self.memoryFitGen == gen else { return }
                self.memoryFit = fit
            }
        }
    }

    private func loadPerfMeta() {
        customProfiles = CustomProfilesStore.load(from: GameSettingsFile.customProfilesURL)
        perfMetaGen &+= 1
        let gen = perfMetaGen
        let tid = id
        let built = isBuilt
        let docs = Engine.documents
        let bundle = Bundle.main.bundleURL
        loadMemoryFit()
        Task.detached(priority: .userInitiated) {
            let rec = tid.isEmpty ? nil : SessionTelemetryStore.load(titleID: tid, documentsDir: docs)
            let gfx = GameGfxFeatureDetector.detect(titleID: tid, documentsDir: docs, bundleDir: bundle)
            // as `GameSettingsFile.supportsUnreal` / `supports120`, which read files: once here, not at each drawing for each custom profile
            let unreal = !tid.isEmpty && UnrealGameDetector.isUnreal(titleID: tid, documentsDir: docs, bundleDir: bundle)
            let checked120 = !tid.isEmpty
                && (UnrealGameDetector.gameTsvText(titleID: tid, documentsDir: docs, bundleDir: bundle).map(UnrealGameDetector.gameTsvChecked120) ?? false)
            let renderScale = !tid.isEmpty
                && (UnrealGameDetector.fixupsHeader(titleID: tid, documentsDir: docs).flatMap(UnrealGameDetector.fixupsRenderScaleMax) != nil)
            // with `gfxFeatures`: the match reads both
            await MainActor.run {
                guard self.perfMetaGen == gen else { return }
                self.gfxFeatures = gfx
                self.perfSupports = (tid, unreal, checked120, renderScale)
            }
            let plan = (!tid.isEmpty && built) ? await ShaderPrep.shared.planNow(tid) : nil
            await MainActor.run {
                guard self.perfMetaGen == gen else { return }
                self.sessionRecord = rec
                self.shaderPlan = plan
            }
        }
    }

    private var tiles: some View {
        HStack(spacing: 10) {
            tile("Shaders", sizes.shaders > 0 ? byteText(sizes.shaders) : "—")
            tile("Sauvegardes", snaps.isEmpty ? String(localized: "Aucune") : (snaps.count == 1 ? String(localized: "1 copie") : String(localized: "\(snaps.count) copies")))
            tile("Build", sizes.build > 0 ? byteText(sizes.build) : "—")
        }
    }

    private func tile(_ label: LocalizedStringKey, _ value: String) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(label).font(Theme.body(11)).foregroundStyle(Theme.muted)
            Text(value).font(Theme.display(16, .semibold)).foregroundStyle(Theme.text).lineLimit(1).minimumScaleFactor(0.7)
        }
        .padding(12).frame(maxWidth: .infinity, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: 14, style: .continuous).fill(Theme.surface))
    }

    /// « Ancien moteur » above the tabs (`EngineRebuildBannerLogic`): why « Jouer » became « Build », or that a game still playable with its own engine
    /// gets the new engine only once rebuilt, with « Reconstruire » right there.
    private func engineRebuildBanner(palette: CoverPalette) -> some View {
        let state = resolvedItem.state
        let banner = EngineRebuildBannerLogic.banner(
            staleReason: state == .notBuilt ? item.staleReason : nil,
            previousEngineNote: state == .built ? (resolvedItem.previousEngineNote ?? item.previousEngineNote) : nil,
            launch: launchStep,
            busy: state == .building || state == .paused,
            isPlayer: ExportedGame.isPlayer)
        return Group {
            if let banner {
                let must = banner.kind == .mustRebuild
                let tint = must ? Theme.warn : Theme.accent
                let canRebuild = hasSource && (library.keysPresent || !item.needsProdKeys) && DeviceCompat.canRun
                let missing = buildBlockedReason
                VStack(alignment: .leading, spacing: 8) {
                    VStack(alignment: .leading, spacing: 4) {
                        Label(banner.title, systemImage: must ? "exclamationmark.arrow.triangle.2.circlepath" : "arrow.triangle.2.circlepath")
                            .font(Theme.body(14, .semibold)).foregroundStyle(tint)
                        Text(banner.detail)
                            .font(Theme.body(13)).foregroundStyle(Theme.text)
                            .fixedSize(horizontal: false, vertical: true)
                        if let reason = banner.reason {
                            Text(verbatim: reason)
                                .font(Theme.body(11)).foregroundStyle(Theme.dim)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                    }
                    .accessibilityElement(children: .ignore)
                    .accessibilityLabel(Text(verbatim: EngineRebuildBannerLogic.accessibilityText(banner)))
                    .accessibilityHint(Text(verbatim: banner.reason ?? ""))
                    .accessibilityAddTraits(.isHeader)
                    if let remote = remoteFallback {
                        let downloading = sources.downloads[remote.id] != nil
                        Button {
                            sources.download(remote)
                            dismiss()
                        } label: {
                            Label(downloading ? String(localized: "Téléchargement en cours…") : String(localized: "Télécharger depuis la NAS"),
                                  systemImage: "icloud.and.arrow.down")
                                .font(Theme.body(14, .semibold))
                                .foregroundStyle(downloading ? Theme.dim : palette.onPrimary)
                                .frame(maxWidth: .infinity).frame(minHeight: 44)
                                .background(Capsule().fill(downloading ? Theme.raised : palette.primary))
                        }
                        .buttonStyle(.plain).disabled(downloading)
                        .accessibilityIdentifier("game-engine-redownload-nas")
                    } else {
                        Button {
                            dismiss()
                            shelf.build(item, library: library, chain: chain, queue: queue)
                        } label: {
                            Label(chain.running ? String(localized: "Reconstruire (mettre en file)") : String(localized: "Reconstruire"),
                                  systemImage: "arrow.clockwise")
                                .font(Theme.body(14, .semibold))
                                .foregroundStyle(canRebuild ? palette.onPrimary : Theme.dim)
                                .frame(maxWidth: .infinity).frame(minHeight: 44)
                                .background(Capsule().fill(canRebuild ? palette.primary : Theme.raised))
                        }
                        .buttonStyle(.plain).disabled(!canRebuild)
                        .accessibilityIdentifier("game-engine-rebuild")
                        if let missing {
                            Text(verbatim: missing)
                                .font(Theme.body(12)).foregroundStyle(Theme.warn)
                                .fixedSize(horizontal: false, vertical: true)
                                .accessibilityIdentifier("game-engine-rebuild-source-missing")
                        }
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(14)
                .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(tint.opacity(0.14)))
                .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).stroke(tint.opacity(0.5), lineWidth: 1))
                .accessibilityIdentifier("game-engine-banner")
            }
        }
    }

    /// « Une sauvegarde plus récente est sur le NAS » : a row, not an alert; nothing moves until the person confirms.
    private var nasSaveBanner: some View {
        Group {
            if !ExportedGame.isPlayer, let found = saveSync.newer(for: id) {
                let busy = restoringBackupID == found.zip.id
                VStack(alignment: .leading, spacing: 8) {
                    Label(String(localized: "Une sauvegarde plus récente est sur la NAS (\(found.manifest.deviceName), \(Self.relativeDateText(found.savedAt)))."),
                          systemImage: "externaldrive.badge.icloud")
                        .font(Theme.body(13, .medium)).foregroundStyle(Theme.accent)
                        .fixedSize(horizontal: false, vertical: true)
                    if busy {
                        HStack(spacing: 10) {
                            ProgressView(value: restoreProgress)
                            Button("Annuler") { restoreCancel?.set() }.font(Theme.body(13, .semibold))
                        }
                    } else {
                        HStack(spacing: 16) {
                            Button("Restaurer") { confirmNasSave = found }
                                .font(Theme.body(13, .semibold)).disabled(chain.running || savesActionBusy)
                            Button("Ignorer") { saveSync.dismiss(found) }
                                .font(Theme.body(13, .medium)).foregroundStyle(Theme.dim)
                        }
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, 14).padding(.vertical, 10)
                .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Theme.accent.opacity(0.12)))
                .accessibilityIdentifier("game-nas-save")
            }
        }
    }

    /// C-3.16: unresolved iCloud save conflict (`DMSYNC1`), letting the player choose local or iCloud for the next launch.
    private var cloudConflictBanner: some View {
        Group {
            if !ExportedGame.isPlayer, cloudConflict != nil || !otherCloudConflicts.isEmpty {
                VStack(alignment: .leading, spacing: 8) {
                    if let conflict = cloudConflict {
                        let r = conflict.report
                        Label(
                            conflict.cloudMissing
                                ? String(localized: "Conflit de sauvegarde iCloud : la sauvegarde iCloud a disparu, alors que cet appareil en a une (\(CloudSaveSyncReport.formatDate(r.localSaved)), \(CloudSaveSyncReport.formatSize(r.localSize))).")
                                : r.localErased
                                ? String(localized: "La sauvegarde a été effacée sur cet appareil. iCloud garde la dernière (\(CloudSaveSyncReport.formatDate(r.cloudSaved)), \(CloudSaveSyncReport.formatSize(r.cloudSize))) : touche « Garder iCloud » pour la reprendre.")
                                : String(localized: "Conflit de sauvegarde iCloud : cet appareil (\(CloudSaveSyncReport.formatDate(r.localSaved)), \(CloudSaveSyncReport.formatSize(r.localSize))) et \(r.cloudDeviceKind) (\(CloudSaveSyncReport.formatDate(r.cloudSaved)), \(CloudSaveSyncReport.formatSize(r.cloudSize))) ont tous deux modifié la sauvegarde."),
                            systemImage: "exclamationmark.icloud"
                        )
                        .font(Theme.body(13, .medium)).foregroundStyle(Theme.warn)
                        .fixedSize(horizontal: false, vertical: true)
                        HStack(spacing: 16) {
                            Button("Garder local") {
                                cloudProbeGen &+= 1
                                CloudSavesBookmark.setOneShotChoice(conflict.localChoice, for: id)
                                cloudConflict = nil
                                feedback = (r.localErased ? String(localized: "Rien n'est repris d'iCloud : ta prochaine sauvegarde y remplacera l'ancienne.")
                                    : String(localized: "Sauvegarde locale choisie : elle sera envoyée sur iCloud au prochain lancement."), true)
                            }
                            .font(Theme.body(13, .semibold)).foregroundStyle(Theme.warn)
                            .disabled(chain.running)
                            .accessibilityIdentifier("game-icloud-keep-local")
                            if let cloudChoice = conflict.cloudChoice {
                                Button("Garder iCloud") {
                                    cloudProbeGen &+= 1
                                    CloudSavesBookmark.setOneShotChoice(cloudChoice, for: id)
                                    cloudConflict = nil
                                    feedback = (String(localized: "Sauvegarde iCloud choisie : elle sera chargée au prochain lancement."), true)
                                }
                                .font(Theme.body(13, .semibold)).foregroundStyle(Theme.accent)
                                .disabled(chain.running)
                                .accessibilityIdentifier("game-icloud-keep-cloud")
                            }
                        }
                    }
                    if !otherCloudConflicts.isEmpty {
                        let reg = AccountUsersLogic.readRegistry(gameDir: Engine.gameDir(id)) ?? .defaultSingle
                        ForEach(otherCloudConflicts, id: \.user) { other in
                            let accountName = AccountUsersLogic.displayName(for: other.user, in: reg)
                            Label(
                                String(localized: "Conflit iCloud sur le compte \(accountName) : ouvre ce compte pour choisir quelle sauvegarde garder."),
                                systemImage: "exclamationmark.icloud"
                            )
                            .font(Theme.body(13, .medium)).foregroundStyle(Theme.warn)
                            .fixedSize(horizontal: false, vertical: true)
                        }
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, 14).padding(.vertical, 10)
                .background(
                    RoundedRectangle(cornerRadius: 12, style: .continuous)
                        .fill(Theme.warn.opacity(0.12))
                        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.warn.opacity(0.32), lineWidth: 1))
                )
                .accessibilityIdentifier("game-icloud-conflict")
            }
        }
    }

    /// Reads any recorded iCloud conflict for this game and, when the host is already loaded, probes `save_sync_report_user` off the main thread.
    private func refreshCloudConflict() {
        cloudProbeGen &+= 1
        let gen = cloudProbeGen
        let tid = id
        guard !ExportedGame.isPlayer, CloudSavesBookmark.hasBookmark, !tid.isEmpty else {
            cloudConflict = nil
            otherCloudConflicts = []
            return
        }
        let activeSlot = Saves.activeUser(for: tid)
        cloudConflict = CloudSavesBookmark.pendingConflict(for: tid)
        otherCloudConflicts = CloudSavesBookmark.pendingConflicts(for: tid, excludingUser: activeSlot)
        guard !chain.running, shelf.playing == nil else { return }
        Task.detached(priority: .utility) {
            let slot = Saves.activeUser(for: tid)
            // the save folder itself: given the game's folder, the engine hashed the whole game and called it a conflict
            _ = CloudSavesBookmark.probeAndRecordConflict(saveDir: Saves.liveSave(tid, user: slot).path, titleID: tid, userSlot: Int32(slot - 1), waitMs: 5_000)
            await MainActor.run {
                guard self.cloudProbeGen == gen, self.id == tid else { return }
                let currentSlot = Saves.activeUser(for: tid)
                self.cloudConflict = CloudSavesBookmark.pendingConflict(for: tid)
                self.otherCloudConflicts = CloudSavesBookmark.pendingConflicts(for: tid, excludingUser: currentSlot)
            }
        }
    }

    /// « Deux lancements nécessaires » (Library/EngineRebuildBannerLogic.swift `GLCaptureNoticeLogic`): an NVN game that also draws through OpenGL records
    /// those shaders on its first session and gets them translated on the next boot; until then its menus can stay missing.  A few stats, so per render;
    /// `tick` moves after a session and the note follows.
    private var updateAdviceBanner: some View {
        Group {
            if let updateAdvice, resolvedItem.state != .building {
                Label(Self.updateAdviceText(updateAdvice), systemImage: "arrow.up.circle")
                    .font(Theme.body(12))
                    .foregroundStyle(Theme.warn)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 14).padding(.vertical, 10)
                    .background(
                        RoundedRectangle(cornerRadius: 12, style: .continuous)
                            .fill(Theme.warn.opacity(0.12))
                            .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.warn.opacity(0.28), lineWidth: 1))
                    )
                    .accessibilityIdentifier("game-update-recommended")
            }
        }
    }

    private var apple9NoticeBanner: some View {
        Group {
            if !id.isEmpty, Apple9TableLogic.needsNotice(titleID: id, table: Self.apple9Table, supportsApple9: DeviceCompat.supportsApple9) {
                Label("Ce jeu demande une puce A17 Pro ou M3. Sur une puce plus ancienne, des objets peuvent manquer.", systemImage: "exclamationmark.triangle.fill")
                    .font(Theme.body(12))
                    .foregroundStyle(Theme.warn)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 14).padding(.vertical, 10)
                    .background(
                        RoundedRectangle(cornerRadius: 12, style: .continuous)
                            .fill(Theme.warn.opacity(0.12))
                            .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.warn.opacity(0.28), lineWidth: 1))
                    )
                    .accessibilityIdentifier("game-apple9-notice")
            }
        }
    }

    private var glCaptureBanner: some View {
        Group {
            if isBuilt, !id.isEmpty, let note = { () -> GLCaptureNoticeLogic.Notice? in
                _ = tick
                let p = GLCaptureNoticeLogic.probe(titleID: id, documentsDir: Engine.documents, bundleDir: Bundle.main.bundleURL)
                return GLCaptureNoticeLogic.notice(usesGLCapture: p.usesGLCapture, hasGLLibrary: p.hasGLLibrary, captured: p.captured)
            }() {
                VStack(alignment: .leading, spacing: 4) {
                    Label(note.title, systemImage: note.stage == .firstLaunch ? "arrow.triangle.2.circlepath" : "arrow.clockwise")
                        .font(Theme.body(13, .semibold)).foregroundStyle(Theme.accent)
                    Text(note.detail)
                        .font(Theme.body(12)).foregroundStyle(Theme.dim)
                        .fixedSize(horizontal: false, vertical: true)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, 14).padding(.vertical, 10)
                .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Theme.accent.opacity(0.12)))
                .accessibilityElement(children: .combine)
                .accessibilityIdentifier("game-gl-capture")
            }
        }
    }

    /// Multi-program collections (e.g. Super Mario 3D All-Stars): lets the player launch any
    /// program directly by writing `Documents/program.bin` before starting the game.
    @ViewBuilder
    private func collectionProgramsCard(palette: CoverPalette) -> some View {
        let programs = (isBuilt && !id.isEmpty && !ExportedGame.isPlayer) ? collectionPrograms : []
        if programs.count >= 2 {
            let canPlay = !chain.running && DeviceCompat.canRun && !isExportOnly
            VStack(alignment: .leading, spacing: 8) {
                Label("Programmes de la collection", systemImage: "square.stack.3d.up")
                    .font(Theme.body(13, .semibold)).foregroundStyle(Theme.text)
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 8) {
                        ForEach(programs) { prog in
                            Button {
                                dismiss()
                                shelf.play(resolvedItem, programIndex: prog.index)
                            } label: {
                                HStack(spacing: 6) {
                                    Image(systemName: "play.fill").font(.system(size: 11, weight: .bold))
                                    Text(programButtonLabel(prog))
                                        .font(Theme.body(13, .semibold))
                                        .lineLimit(1)
                                }
                                .foregroundStyle(canPlay ? palette.onPrimary : Theme.dim)
                                .padding(.horizontal, 12).padding(.vertical, 8)
                                .background(Capsule().fill(canPlay ? palette.primary : Theme.raised))
                            }
                            .buttonStyle(.plain)
                            .disabled(!canPlay || prog.blocked)
                            .opacity(prog.blocked ? 0.5 : 1)
                            .accessibilityIdentifier("game-program-\(prog.index)")
                        }
                    }
                }
                ForEach(programs.filter(\.blocked)) { prog in
                    Label(ProgramSwitch.blockerText(prog, name: programButtonLabel(prog)) ?? "", systemImage: "exclamationmark.triangle.fill")
                        .font(Theme.body(12)).foregroundStyle(Theme.warn).fixedSize(horizontal: false, vertical: true)
                        .accessibilityIdentifier("game-program-blocked-\(prog.index)")
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 14).padding(.vertical, 10)
            .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Theme.raised.opacity(0.6)))
            .accessibilityIdentifier("game-collection-programs")
        }
    }

    private func programButtonLabel(_ prog: ProgramSwitch.ProgramOption) -> String {
        if let short = prog.shortName(collectionName: resolvedItem.name) {
            if short.isEmpty {
                return prog.index == 0 ? String(localized: "Menu") : String(localized: "Programme \(prog.index)")
            }
            return short
        }
        return String(localized: "Programme \(prog.index)")
    }

    /// In the background, never while a build or a game runs; throttled (a minute here, ten in the foreground).
    private func checkNasSave() {
        guard isBuilt, !id.isEmpty, !chain.running, shelf.playing == nil else { return }
        SaveSyncCheck.shared.check(titleIDs: [id], interval: 60)
    }

    private var feedbackBanner: some View {
        Group {
            if let feedback {
                Label(feedback.text, systemImage: feedback.ok ? "checkmark.circle.fill" : "exclamationmark.triangle.fill")
                    .font(Theme.body(13, .medium)).foregroundStyle(feedback.ok ? Theme.ok : Theme.error)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 14).padding(.vertical, 10)
                    .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill((feedback.ok ? Theme.ok : Theme.error).opacity(0.12)))
                    .accessibilityIdentifier("game-feedback")
            }
        }
    }

    private struct DiagnosisKey: Hashable { let rc: Int32?; let running: Bool; let game: String? }

    /// Only the game whose run failed, only for a real failure; the logs are read off the main thread.
    private func loadDiagnosis() async {
        // a failed hot re-assembly is not a failed build: its own message says why (the logs of the last build would tell another story)
        guard !chain.running, !chain.lastRunWasReassembly, let rc = chain.lastRC, CrashDoctor.isFailure(rc), !id.isEmpty,
              let failed = chain.lastRunGameID, failed.caseInsensitiveCompare(id) == .orderedSame else { diagnosis = nil; return }
        let wasPlay = chain.lastRunWasPlay
        let reloadRefused = wasPlay && ibuilder_boot_refused_reload() != 0
        // the app must be opened again before a game can start: the game screen said so, nothing of this game failed
        if reloadRefused { diagnosis = nil; return }
        diagnosis = await CrashDoctor.diagnose(rc: rc, container: chain.lastRunContainer, wasPlay: wasPlay, refusedReason: chain.lastResult)
        // « plante » is said of a game that ran: not of a failed build nor of a launch refused before its start
        guard diagnosis?.gameStarted != false,
              CrashDoctorLogic.gameRan(wasPlay: wasPlay, hostSpent: ibuilder_host_spent() != 0, reloadRefused: reloadRefused) else { return }
        CompatRecordStore.record(id, state: .crashes, settings: GameSettingsFile.allEffectiveRows(id))
    }

    @ViewBuilder private var diagnosisCard: some View {
        if let d = diagnosis {
            VStack(alignment: .leading, spacing: 8) {
                HStack(alignment: .top, spacing: 10) {
                    Image(systemName: "stethoscope").font(.system(size: 15, weight: .medium)).foregroundStyle(Theme.warn).frame(width: 22)
                    VStack(alignment: .leading, spacing: 3) {
                        Text(d.headline).font(Theme.body(15, .semibold)).foregroundStyle(Theme.warn)
                        Text(d.explanation).font(Theme.body(12)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
                    }
                }
                if let fix = d.fix {
                    CapsuleButton(title: fix.title, kind: .secondary, height: 40, font: 14) { confirmFix = true }
                        .accessibilityIdentifier("diagnosis-fix")
                }
                if CrashDoctor.undoAvailable(id) {
                    profileUndoButton
                }
            }
            .padding(16)
            .background(RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous).fill(Theme.surface))
            .accessibilityIdentifier("game-diagnosis")
        } else if CrashDoctor.undoAvailable(id) {
            // the run after the fix went well: the card is gone, the way back stays
            VStack(alignment: .leading, spacing: 8) {
                Text("Un correctif du diagnostic est actif pour ce jeu.").font(Theme.body(12)).foregroundStyle(Theme.muted)
                    .fixedSize(horizontal: false, vertical: true)
                profileUndoButton
            }
            .padding(16)
            .background(RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous).fill(Theme.surface))
            .accessibilityIdentifier("game-diagnosis-undo")
        }
    }

    private var profileUndoButton: some View {
        CapsuleButton(title: "Revenir au profil d'origine", symbol: "arrow.uturn.backward", kind: .secondary, height: 40, font: 14) {
            let result = CrashDoctor.undo(id)
            feedback = (result.line, result.ok)
            tick += 1
        }
        .accessibilityIdentifier("diagnosis-undo")
    }

    private var savesActionBusy: Bool { saveBusy || restoringRemoteBackup }

    private func importSaveAction(_ accentColor: Color) -> some View {
        Button { importingSave = true } label: {
            Text("Importer").font(Theme.body(13, .semibold)).foregroundStyle((id.isEmpty || chain.running || savesActionBusy) ? Theme.dim : accentColor)
        }
        .buttonStyle(.plain)
        .disabled(id.isEmpty || chain.running || savesActionBusy)
        .accessibilityIdentifier("game-save-import")
    }
    @ViewBuilder private func remoteSaveAction(_ accentColor: Color) -> some View {
        if !id.isEmpty && !UploadStore.shared.targets.isEmpty {
            Button { openRemoteBackups() } label: {
                Text("Depuis la NAS").font(Theme.body(13, .semibold)).foregroundStyle((chain.running || savesActionBusy) ? Theme.dim : accentColor)
            }.buttonStyle(.plain).disabled(chain.running || savesActionBusy)
        }
    }
    private func saveTimelineAction() -> some View { SaveTimelineButton(titleID: id, gameName: item.name) { reload() } }
    private func shareSaveAction(_ accentColor: Color) -> some View {
        Button { shareLiveSave() } label: {
            Text("Partager").font(Theme.body(13, .semibold)).foregroundStyle((id.isEmpty || savesActionBusy) ? Theme.dim : accentColor)
        }.buttonStyle(.plain).disabled(id.isEmpty || savesActionBusy)
    }
    private func copySaveAction(_ accentColor: Color) -> some View {
        Button { copySave() } label: {
            Text("Faire une copie").font(Theme.body(13, .semibold)).foregroundStyle((id.isEmpty || savesActionBusy) ? Theme.dim : accentColor)
        }.buttonStyle(.plain).disabled(id.isEmpty || savesActionBusy)
    }

    private func snapshotTexts(_ s: Saves.Snapshot, beside: Bool) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(Self.relativeDateText(s.date))
                .font(Theme.body(14, .semibold))
                .foregroundStyle(Theme.text)
            Text(verbatim: "\(Saves.humanStamp.string(from: s.date)) · \(SaveProfilesLogic.rowText(s.origin.label, profile: s.profileName)) · \(byteText(s.bytes))")
                .font(Theme.body(11))
                .foregroundStyle(Theme.muted)
                .frame(idealWidth: beside ? 80 : nil, alignment: .leading)   // this line may wrap, but stays legible when the relative date above it is short ("hier", "gestern")
        }
    }

    @ViewBuilder private func snapshotActions(_ s: Saves.Snapshot, _ accentColor: Color) -> some View {
        Button("Restaurer") { restoring = s }.font(Theme.body(13, .semibold)).foregroundStyle(savesActionBusy ? Theme.dim : accentColor)
            .lineLimit(1).fixedSize()
            .disabled(savesActionBusy)
        Button { exportSnapshotArchive(s) } label: {
            Image(systemName: "square.and.arrow.up").foregroundStyle(savesActionBusy ? Theme.dim : Theme.muted)
        }
        .disabled(savesActionBusy)
        SendToSourceMenu(file: s.payload, kind: .save, title: s.folder, components: UploadStore.components(for: s)) {
            HStack(spacing: 4) {
                Image(systemName: "icloud.and.arrow.up").font(.system(size: 11, weight: .semibold))
                Text("Envoyer").font(Theme.body(11, .semibold)).lineLimit(1).fixedSize()
            }
            .foregroundStyle(accentColor)
            .padding(.horizontal, 8)
            .padding(.vertical, 5)
            .background(Capsule().fill(accentColor.opacity(0.16)))
        }
        Button { deleteCandidate = s } label: { Image(systemName: "trash").foregroundStyle(savesActionBusy ? Theme.dim : Theme.error.opacity(0.8)) }
            .disabled(savesActionBusy)
    }

    private func savesCard(palette: CoverPalette) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            // five actions do not fit beside the title on a 375–393 pt iPhone: the title goes above them, then they split in two rows.
            // `fixedSize`: the title's own spacer would otherwise take its share of the line and squeeze labels that do fit (Japanese)
            ViewThatFits(in: .horizontal) {
                HStack {
                    SectionLabel(title: "Sauvegardes")
                    Spacer()
                    HStack(spacing: 12) { importSaveAction(palette.bright); remoteSaveAction(palette.bright); saveTimelineAction(); shareSaveAction(palette.bright); copySaveAction(palette.bright) }.fixedSize(horizontal: true, vertical: false)
                }
                VStack(alignment: .leading, spacing: 8) {
                    SectionLabel(title: "Sauvegardes")
                    HStack(spacing: 12) { importSaveAction(palette.bright); remoteSaveAction(palette.bright); saveTimelineAction(); shareSaveAction(palette.bright); copySaveAction(palette.bright) }.fixedSize(horizontal: true, vertical: false)
                }
                VStack(alignment: .leading, spacing: 8) {
                    SectionLabel(title: "Sauvegardes")
                    HStack(spacing: 12) { importSaveAction(palette.bright); saveTimelineAction(); copySaveAction(palette.bright) }.fixedSize(horizontal: true, vertical: false)
                    HStack(spacing: 12) { shareSaveAction(palette.bright); remoteSaveAction(palette.bright) }.fixedSize(horizontal: true, vertical: false)
                }
                // long labels (Japanese, German, large text): two per row, so none is squeezed into a narrow column
                VStack(alignment: .leading, spacing: 10) {
                    SectionLabel(title: "Sauvegardes")
                    HStack(spacing: 16) { importSaveAction(palette.bright); saveTimelineAction() }
                    HStack(spacing: 16) { copySaveAction(palette.bright); shareSaveAction(palette.bright) }
                    remoteSaveAction(palette.bright)
                }
                // the largest text sizes: two do not fit side by side either
                VStack(alignment: .leading, spacing: 10) {
                    SectionLabel(title: "Sauvegardes")
                    importSaveAction(palette.bright); saveTimelineAction(); copySaveAction(palette.bright); shareSaveAction(palette.bright); remoteSaveAction(palette.bright)
                }
            }
            if saveBusy {
                ProgressView().controlSize(.small)
            }
            if snaps.isEmpty {
                Text("Aucune copie. Une copie se fait toute seule avant chaque partie, et au lancement suivant si la sauvegarde a changé ; la frise garde tout sur 24 h, puis une copie par jour pendant 2 semaines, puis une par semaine.").font(Theme.body(12)).foregroundStyle(Theme.muted)
            }
            ForEach(snaps.prefix(5)) { s in
                let uploadKey = UploadStore.key(file: s.payload, kind: .save)
                let uploadStacked = !uploads.running(uploadKey).isEmpty || uploads.last?.key == uploadKey
                // the date on one line beside the buttons; when there is no room for it (large text, German), or while an upload / its result alert for this snapshot is active, the buttons stay under the texts
                Group {
                    if uploadStacked {
                        VStack(alignment: .leading, spacing: 6) {
                            snapshotTexts(s, beside: false)
                            FlowLayout(spacing: 10) { snapshotActions(s, palette.bright) }
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                    } else {
                        ViewThatFits(in: .horizontal) {
                            HStack(spacing: 10) {
                                snapshotTexts(s, beside: true)
                                Spacer()
                                snapshotActions(s, palette.bright)
                            }
                            VStack(alignment: .leading, spacing: 6) {
                                snapshotTexts(s, beside: false)
                                FlowLayout(spacing: 10) { snapshotActions(s, palette.bright) }
                            }
                            .frame(maxWidth: .infinity, alignment: .leading)
                        }
                    }
                }
                .buttonStyle(.plain)
            }
            if snaps.count > 5 { Text(snaps.count == 6 ? String(localized: "+ 1 autre dans « Frise »") : String(localized: "+ \(snaps.count - 5) autres dans « Frise »")).font(Theme.body(11)).foregroundStyle(Theme.dim) }
        }
        .padding(16)
        .background(RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous).fill(Theme.surface))
    }

    private var storageCard: some View {
        let local = item.importEntry != nil || item.game != nil || item.external != nil
        let totalGameBytes = item.size + sizes.build + sizes.shaders
        return GroupCard {
            HStack(spacing: 10) {
                ListRow(
                    title: "Taille du jeu",
                    value: totalGameBytes > 0 ? byteText(totalGameBytes) : "—",
                    symbol: "internaldrive",
                    chevron: false
                )
                if local && resolvedItem.state != .building {
                    Button {
                        shelf.confirmDelete = item
                        dismiss()
                    } label: {
                        Image(systemName: "trash.fill")
                            .font(.system(size: 14, weight: .semibold))
                            .foregroundStyle(Theme.error)
                            .frame(width: 34, height: 34)
                            .background(Circle().fill(Theme.error.opacity(0.14)))
                    }
                    .buttonStyle(.plain)
                    .disabled(chain.running)
                    .padding(.trailing, 14)
                    .accessibilityLabel("Supprimer le jeu")
                    .accessibilityIdentifier("game-storage-delete")
                }
            }
            Hairline()
            ListRow(title: "Fichier du jeu", value: item.size > 0 ? byteText(item.size) : "—", chevron: false)
            Hairline()
            ListRow(title: "Build", value: sizes.build > 0 ? byteText(sizes.build) : "—", chevron: false)
            if let note = item.engineNote {
                Hairline()
                ListRow(title: Text("Moteur du build"), value: Text("à jour"), valueTint: Theme.ok, chevron: false, caption: Text(verbatim: note))
            } else if let note = item.previousEngineNote {
                Hairline()
                ListRow(title: Text("Moteur du build"), value: Text("précédent"), valueTint: Theme.warn, chevron: false, caption: Text(verbatim: note))
            }
            Hairline()
            ListRow(title: "Libre sur cet \(DeviceCompat.deviceWord)", value: byteText(library.freeBytes), chevron: false)
        }
    }

    private func restoreSnapshot(_ snap: Saves.Snapshot) {
        // a build or a game reads that save folder: never swapped under it (same guard as the NAS restore and the timeline)
        guard !chain.running else {
            feedback = (String(localized: "Un build est en cours : la sauvegarde ne peut pas être remplacée maintenant."), false)
            return
        }
        guard !savesActionBusy else { return }
        saveBusy = true
        Task {
            let r = await Task.detached(priority: .userInitiated) { Saves.restoreChosen(snap) }.value
            saveBusy = false
            feedback = (r.message, r.ok)
            reload()
        }
    }

    private func deleteSnapshot(_ snap: Saves.Snapshot) {
        guard !savesActionBusy else { return }
        saveBusy = true
        Task {
            let ok = await Task.detached(priority: .userInitiated) { Saves.delete(snap) }.value
            saveBusy = false
            feedback = ok
                ? (String(localized: "Copie supprimée."), true)
                : (String(localized: "Suppression impossible : \(snap.folder)"), false)
            reload()
        }
    }

    private func exportSnapshotArchive(_ snap: Saves.Snapshot) {
        guard !savesActionBusy else { return }
        saveBusy = true
        let gameName = item.name
        Task {
            let r = await Task.detached(priority: .userInitiated) { Saves.exportArchive(snap, gameName: gameName) }.value
            saveBusy = false
            if let u = r.url { shareURL = u; feedback = (r.message, true) }
            else { feedback = (r.message, false) }
        }
    }

    private func shareLiveSave() {
        guard !id.isEmpty, !savesActionBusy else { return }
        saveBusy = true
        let tid = id
        let gameName = item.name
        Task {
            let r = await Task.detached(priority: .userInitiated) { Saves.exportArchive(titleID: tid, gameName: gameName) }.value
            saveBusy = false
            if let u = r.url {
                shareURL = u
                feedback = (r.message, true)
            } else {
                feedback = (r.message, false)
            }
        }
    }

    private func importLocalSave(_ url: URL) {
        guard !id.isEmpty, !savesActionBusy else { return }
        guard !chain.running else {
            feedback = (String(localized: "Un build est en cours : la sauvegarde ne peut pas être remplacée maintenant."), false)
            return
        }
        saveBusy = true
        let tid = id
        let gameName = item.name
        let user = Saves.activeUser(for: tid)
        let scoped = url.startAccessingSecurityScopedResource()
        Task {
            let r = await Task.detached(priority: .userInitiated) {
                defer { if scoped { url.stopAccessingSecurityScopedResource() } }
                return JKSV.importBackup(from: url, titleID: tid, gameName: gameName, user: user)
            }.value
            saveBusy = false
            feedback = (r.message, r.ok)
            if r.ok {
                if user == 1 { SaveSyncCheck.shared.clear(titleID: tid) }   // the NAS's newer save it offers is account 1's
                CloudSavesBookmark.clearBlankStart(titleID: tid, user: user)
            }
            reload()
        }
    }

    private func copySave() {
        guard !id.isEmpty, !savesActionBusy else { return }
        saveBusy = true
        let tid = id
        Task {
            let outcome = await Task.detached(priority: .userInitiated) { Saves.snapshotOutcome(titleID: tid, origin: .manuelle) }.value
            saveBusy = false
            switch outcome {
            case .made, .unchanged:
                feedback = (String(localized: "Copie de la sauvegarde faite."), true)
            case .noSave:
                feedback = (String(localized: "Pas de copie : ce jeu n'a pas encore de sauvegarde."), false)
            case .failed(let reason):
                feedback = (String(localized: "Copie impossible : \(reason)"), false)
            }
            reload()
        }
    }

    private func refreshSnapshotsOffMain() {
        snapsGen &+= 1
        let gen = snapsGen
        let gid = id
        guard !gid.isEmpty else { snaps = []; return }
        Task.detached(priority: .userInitiated) {
            let list = Saves.snapshots(for: gid)
            await MainActor.run {
                guard self.snapsGen == gen, self.id == gid else { return }
                self.snaps = list
            }
        }
    }

    private static let relativeDateFormatter: RelativeDateTimeFormatter = {
        let f = RelativeDateTimeFormatter()
        f.unitsStyle = .short
        f.dateTimeStyle = .named   // « maintenant », not « dans 0 s »
        return f
    }()

    fileprivate static func relativeDateText(_ date: Date) -> String {
        let now = Date()   // a copy's date is written in whole seconds: one just made can be a moment ahead
        return relativeDateFormatter.localizedString(for: min(date, now), relativeTo: now)
    }

    private func refreshControlsLine() {
        guard !id.isEmpty else { return }
        controlsLine = ControlsSheet.line(titleId: id)
    }

    private func refreshGuideLine() {
        guard !id.isEmpty else { return }
        let s = GameGuideLogic.summary(notes: !GameGuide.notes(id).isEmpty, images: GameGuide.images(id).count)
        guard let s else { guideLine = String(localized: "vide"); return }
        var parts: [String] = []
        if s.notes { parts.append(String(localized: "notes")) }
        if s.images == 1 { parts.append(String(localized: "1 image")) } else if s.images > 1 { parts.append(String(localized: "\(s.images) images")) }
        guideLine = parts.joined(separator: " · ")
    }

    private func reload() {
        if game == nil || !(game?.built ?? false) { library.refresh() }
        captures = id.isEmpty ? [] : GameCaptures.list(for: id)
        let mods = Mods.list(titleId: id)
        let on = mods.filter(\.enabled).count
        if mods.isEmpty { modsLine = String(localized: "aucun") }
        else if on == 0 { modsLine = mods.count == 1 ? String(localized: "1 désactivé") : String(localized: "\(mods.count) désactivés") }
        else { modsLine = on == 1 ? String(localized: "1 actif") : String(localized: "\(on) actifs") }
        if Mods.rebuildNeeded(titleId: id), item.state == .built { modsLine += " · " + String(localized: "à reconstruire") }
        let gid = id
        reloadGen &+= 1
        let gen = reloadGen
        snapsGen &+= 1
        let sGen = snapsGen
        refreshIdentityState()
        let capList = captures
        if gid.isEmpty { snaps = [] }
        Task.detached {
            let loadedSnaps = gid.isEmpty ? [] : Saves.snapshots(for: gid)
            let build = gid.isEmpty ? 0 : Storage.buildBytes(titleID: gid)   // as « Stockage » counts it
            let sh = gid.isEmpty ? 0 : Self.shaderBytes(forTitleID: gid)
            let expOnly = !gid.isEmpty && !ExportedGame.isPlayer && FrameworkCheck.exportOnly(titleID: gid)
            // not gated on isBuilt: the library refresh that marks it built lands after this reload (the card checks isBuilt when it draws)
            let progs: [ProgramSwitch.ProgramOption] = (!gid.isEmpty && !ExportedGame.isPlayer)
                ? ProgramSwitch.programs(forTitleID: gid, documentsDir: Engine.documents, activeOwner: BuildSlots.owner())
                : []
            let finalThumbs = GameCaptures.thumbnails(capList)
            await MainActor.run {
                if self.snapsGen == sGen, self.id == gid {
                    snaps = loadedSnaps
                }
                guard self.reloadGen == gen, self.id == gid else { return }
                sizes = (build, sh)
                isExportOnly = expOnly
                collectionPrograms = progs
                captureThumbs = finalThumbs
            }
        }
    }

    /// Sums shader packs stored under `Documents/shaders/<profile>/<tid>` (and legacy `Documents/shaders/<tid>`).
    nonisolated private static func shaderBytes(forTitleID tid: String) -> Int64 {
        let fm = FileManager.default
        let root = Engine.documents.appendingPathComponent("shaders", isDirectory: true)
        var total: Int64 = 0
        let direct = root.appendingPathComponent(tid, isDirectory: true)
        if fm.fileExists(atPath: direct.path) {
            total += Storage.size(of: direct)
        }
        if let profiles = try? fm.contentsOfDirectory(at: root, includingPropertiesForKeys: [.isDirectoryKey], options: [.skipsHiddenFiles]) {
            for profileDir in profiles {
                guard profileDir.lastPathComponent.caseInsensitiveCompare(tid) != .orderedSame else { continue }
                let isDir = (try? profileDir.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) ?? false
                guard isDir else { continue }
                let candidate = profileDir.appendingPathComponent(tid, isDirectory: true)
                if fm.fileExists(atPath: candidate.path) {
                    total += Storage.size(of: candidate)
                }
            }
        }
        return total
    }

    private func openRemoteBackups() {
        let tid = id
        guard !tid.isEmpty else { return }
        remoteBackupsTask?.cancel()
        remoteBackups = []
        remoteBackupListErrors = []
        remoteBackupError = nil
        loadingRemoteBackups = true
        showRemoteBackups = true
        remoteBackupsTask = Task {
            let found = await SourceRemoteFiles.listSaveBackups(titleID: tid)
            guard !Task.isCancelled else { return }   // a newer listing (or the sheet closing) owns the state now
            remoteBackups = found.files
            remoteBackupListErrors = found.errors
            loadingRemoteBackups = false
        }
    }

    /// `pinFirst`: the NAS-newer-save path: the current save is first snapshotted and pinned (« avant-sync-nas »); the page shows the errors (no list is open).
    private func restoreRemoteBackup(_ remote: RemoteSourceFile, pinFirst: Bool = false) {
        let tid = id
        let gameName = item.name
        guard !tid.isEmpty, !savesActionBusy else { return }
        // the NAS-newer save is account 1's (`SaveSyncCheck`); a picked backup goes back to the account it was made from (its folder says it), whichever is
        // selected now: account 2's copy used to replace account 1's save
        let user = pinFirst ? 1 : remote.user
        // said, not swallowed: a build may have started after the list was opened
        guard !chain.running else {
            remoteBackupError = String(localized: "Un build est en cours : la sauvegarde ne peut pas être remplacée maintenant.")
            if pinFirst { feedback = (remoteBackupError ?? "", false); remoteBackupError = nil }
            return
        }
        let cancel = CancelFlag()
        restoringRemoteBackup = true
        restoringBackupID = remote.id
        restoreProgress = 0
        restoreCancel = cancel
        remoteBackupError = nil
        Task {
            let outcome = await SourceRemoteFiles.restoreSave(remote, titleID: tid, gameName: gameName, user: user, cancel: cancel, before: { [chain] in
                // the download took time: a build (or a hot re-assembly) may have started meanwhile and now reads that save folder
                if await chain.running { return String(localized: "Un build est en cours : la sauvegarde ne peut pas être remplacée maintenant.") }
                // nothing is lost: the current save is kept (manual, pinned) before the NAS one takes its place; no snapshot, no replacement
                guard pinFirst, Saves.hasLiveSaveData(tid, user: user) else { return nil }
                guard let kept = Saves.snapshot(titleID: tid, user: user, origin: .manuelle, label: "avant-sync-nas") else {
                    return String(localized: "Impossible de garder la sauvegarde actuelle : restauration annulée.")
                }
                if !Saves.setPinned(kept, true) { RunJournal.app("sync NAS : snapshot \(kept.folder) créé mais non épinglé (\(tid))") }
                return nil
            }) { fraction in
                if restoringBackupID == remote.id { restoreProgress = fraction }
            }
            restoringRemoteBackup = false
            restoringBackupID = nil
            restoreCancel = nil
            if outcome?.ok == true {
                showRemoteBackups = false
                feedback = outcome
                if user == 1 { SaveSyncCheck.shared.clear(titleID: tid) }
                CloudSavesBookmark.clearBlankStart(titleID: tid, user: user)
            } else if pinFirst {
                feedback = outcome
            } else {
                // the list stays open with the reason: another backup (or another try) is one tap away
                remoteBackupError = outcome?.text
            }
            reload()
        }
    }

    /// « Partager le pack de shaders »: a pack can be 10 GB, so the row shows how far it is and stops it; the page may be closed meanwhile.
    @ViewBuilder private var shaderPackRow: some View {
        if let run = packShare.running, run.titleID == id.uppercased() {
            VStack(alignment: .leading, spacing: 8) {
                HStack {
                    Text("Préparation du pack de shaders… \(Int(run.fraction * 100)) %")
                        .font(Theme.body(14, .medium)).foregroundStyle(Theme.text).monospacedDigit()
                    Spacer()
                    Button("Annuler") { packShare.cancel() }
                        .font(Theme.body(13, .semibold)).foregroundStyle(Theme.error)
                        .accessibilityIdentifier("game-pack-cancel")
                }
                ProgressBar(value: max(0.02, run.fraction), height: 6, tint: Theme.ok)
                Text("Garde l'app ouverte jusqu'au bout : l'écran reste allumé.")
                    .font(Theme.body(11)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
            }
            .padding(.horizontal, 16).padding(.vertical, 10)
            .accessibilityIdentifier("game-pack-progress")
        } else {
            let packExt = ".shaders.tar"
            let buildingThisGame = resolvedItem.state == .building || (chain.buildRunning && chain.lastRunGameID?.caseInsensitiveCompare(id) == .orderedSame)
            Button { packShare.start(titleID: id, flags: game?.flags ?? 0) } label: {
                ListRow(title: "Partager le pack de shaders", value: packExt, symbol: "square.and.arrow.up",
                        caption: buildingThisGame
                            ? "Build en cours pour ce jeu : attends la fin avant de partager le pack de shaders."
                            : packShare.running == nil
                                ? "Exporte les shaders déjà traduits via AirDrop ou Fichiers pour un autre \(DeviceCompat.deviceWord) (aucun fichier du jeu)."
                                : "Un autre pack de shaders est en préparation.")
            }
            .buttonStyle(.plain)
            .disabled(packShare.running != nil || buildingThisGame)
        }
    }

    /// The pack this page asked for, now or before it was closed: the share sheet, or why there is none.
    private func takeShaderPack() {
        switch packShare.take(titleID: id) {
        case .ready(let url): shareURL = url
        case .failed(let why): feedback = (why, false)
        case nil: break
        }
    }

    /// The game's card (`CompatCardLogic`) as a text file to share: measurements only, scrubbed like the logs.
    private func shareCompatCard() {
        let tid = id
        let name = item.name
        let docs = Engine.documents
        Task.detached(priority: .userInitiated) {
            let facts = CompatCardLogic.Facts(
                title: name, titleID: tid, appVersion: HostSurfaceProbe.appVersion, device: DeviceCompat.hardwareModel(),
                engine: HostSurfaceProbe.engineName(path: HostSurfaceProbe.activeEnginePath()),
                session: SessionTelemetryStore.load(titleID: tid, documentsDir: docs),
                settings: GameSettingsFile.allExplicitRows(tid))
            let text = LogRedactor.redact(CompatCardLogic.text(facts))
            let fm = FileManager.default
            let dir = fm.temporaryDirectory.appendingPathComponent("logs-\(Int(Date().timeIntervalSince1970))-card", isDirectory: true)
            try? fm.createDirectory(at: dir, withIntermediateDirectories: true)
            let dest = dir.appendingPathComponent("\(name.replacingOccurrences(of: "/", with: "-")) - fiche.txt")
            let ok = (try? text.write(to: dest, atomically: true, encoding: .utf8)) != nil
            await MainActor.run { if ok { shareURL = dest } else { feedback = (String(localized: "La fiche n'a pas pu être écrite."), false) } }
        }
    }

    /// The tail of every log, as one zip the share sheet can take out (scrubbed: DiagnosticLogs, LogRedactor).
    private func shareLogs() {
        guard !sharingLogs else { return }
        sharingLogs = true
        let name = item.name
        Task {
            // every log is read, scrubbed and zipped: seconds, off the main thread
            let url = await Task.detached(priority: .userInitiated) { DiagnosticLogs.zip(name: name) }.value
            sharingLogs = false
            // nil: no log yet, or the zip could not be made; said instead of doing nothing
            if let url { shareURL = url } else { feedback = (String(localized: "Pas de log à partager : il n'y en a pas encore, ou le zip n'a pas pu être créé."), false) }
        }
    }
}

extension URL: Identifiable { public var id: String { absoluteString } }

struct ShareSheet: UIViewControllerRepresentable {
    let url: URL
    func makeUIViewController(context: Context) -> UIActivityViewController {
        let vc = UIActivityViewController(activityItems: [url], applicationActivities: nil)
        // A file the app wrote in tmp/ only to share it goes once the sheet is done (shared or dismissed): it used to stay until iOS
        // emptied tmp/, hundreds of megabytes for a shader pack. The user's own files (captures, IPAs in Documents) are never touched.
        let url = self.url
        vc.completionWithItemsHandler = { _, _, _, _ in
            TempSweepLogic.shared([url])
        }
        return vc
    }
    func updateUIViewController(_ vc: UIActivityViewController, context: Context) {}
}

/// One capture, whole: shared or deleted from there (the game page, and the exported app's « Captures »).
struct CapturePreviewSheet: View {
    let url: URL
    let onShare: () -> Void
    /// The file is gone: the caller closes this and reads its list again.
    let onDeleted: () -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var confirmDelete = false
    @State private var deleteFailed = false

    var body: some View {
        NavigationStack {
            ZStack {
                Theme.ground.ignoresSafeArea()
                if let img = UIImage(contentsOfFile: url.path) {
                    Image(uiImage: img)
                        .resizable()
                        .aspectRatio(contentMode: .fit)
                        .padding()
                }
            }
            .safeAreaInset(edge: .bottom) {
                if deleteFailed {
                    Text("La capture n'a pas pu être supprimée.")
                        .font(Theme.body(13, .medium)).foregroundStyle(Theme.error)
                        .fixedSize(horizontal: false, vertical: true)
                        .padding()
                        .accessibilityIdentifier("capture-delete-failed")
                }
            }
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button("Fermer") { dismiss() }
                }
                ToolbarItemGroup(placement: .topBarTrailing) {
                    Button(action: onShare) { Image(systemName: "square.and.arrow.up") }
                    Button(role: .destructive) { deleteFailed = false; confirmDelete = true } label: { Image(systemName: "trash") }
                }
            }
            // there is no way back from a deleted capture
            .alert("Supprimer cette capture ?", isPresented: $confirmDelete) {
                Button("Supprimer", role: .destructive) {
                    if GameCaptures.delete(url) { onDeleted() } else { deleteFailed = true }
                }
                Button("Annuler", role: .cancel) {}
            }
        }
        .preferredColorScheme(.dark)
    }
}

// MARK: - Cover chooser

/// « Choisir une couverture… »: the Photos picker (no permission prompt) or a file; 512 × 512, JPEG 0.9, centred
/// square crop, written as `games/<id>/cover.jpg`.  `icon.jpg` (the package's own) is what the library shows,
/// the library prefers `cover.jpg` over it, and a build never touches `cover.jpg`.
struct CoverChooser: ViewModifier {
    @EnvironmentObject private var shelf: Shelf
    @EnvironmentObject private var library: LibraryStore
    /// asked from the game's sheet on the phone: the dialog waits for that sheet to be gone (`deferCompanionChoice`), as « Mises à jour et DLC » does
    @ObservedObject private var sources = SourceStore.shared
    @State private var photos = false
    @State private var files = false
    @State private var pendingFilesPicker = false
    @State private var photo: PhotosPickerItem?

    func body(content: Content) -> some View {
        content
            .confirmationDialog("Choisir une couverture", isPresented: Binding(get: { shelf.pickingCover != nil && !sources.deferCompanionChoice && !photos && !files && !pendingFilesPicker },
                                                                              set: { if !$0 && !photos && !files && !pendingFilesPicker { shelf.pickingCover = nil } }),
                                titleVisibility: .visible) {
                Button("Photothèque…") { photos = true }
                Button("Fichiers…") {
                    if ImportMode.copyOnly {
                        pendingFilesPicker = true
                        DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) {
                            files = true
                            pendingFilesPicker = false
                        }
                    } else {
                        files = true
                    }
                }
                if let it = shelf.pickingCover, let id = it.game?.id ?? it.titleId,
                   FileManager.default.fileExists(atPath: Engine.gameDir(id).appendingPathComponent("cover.jpg").path) {
                    Button("Retirer la couverture choisie", role: .destructive) { remove(id) }
                }
                Button("Annuler", role: .cancel) { shelf.pickingCover = nil }
            } message: { Text(shelf.pickingCover?.name ?? "") }
            .photosPicker(isPresented: $photos, selection: $photo, matching: .images)
            .onChange(of: photo) { _, new in
                guard let new else { return }
                Task {
                    do {
                        if let data = try await new.loadTransferable(type: Data.self) { apply(data) } else { unreadable(nil) }
                    } catch {
                        unreadable(error)
                    }
                    photo = nil; photos = false
                }
            }
            .onChange(of: photos) { _, on in if !on && !files { if photo == nil { shelf.pickingCover = nil } } }
            .safeFileImporter(isPresented: $files, allowedContentTypes: [.image]) { result in
                switch result {
                case .success(let url):
                    let scoped = url.startAccessingSecurityScopedResource()
                    defer { if scoped { url.stopAccessingSecurityScopedResource() } }
                    do { apply(try Data(contentsOf: url)) } catch { unreadable(error) }
                case .failure(let error):
                    if (error as? CocoaError)?.code == .userCancelled { shelf.pickingCover = nil } else { unreadable(error) }
                }
                files = false
            }
    }

    private func apply(_ data: Data) {
        defer { shelf.pickingCover = nil }
        guard let item = shelf.pickingCover, let id = item.game?.id ?? item.titleId, let img = UIImage(data: data) else {
            shelf.notice = String(localized: "Couverture non changée : ce jeu n'a pas d'identifiant de titre ou l'image est illisible.")
            return
        }
        let side: CGFloat = 512
        let fmt = UIGraphicsImageRendererFormat(); fmt.scale = 1
        let crop = min(img.size.width, img.size.height)
        let out = UIGraphicsImageRenderer(size: CGSize(width: side, height: side), format: fmt).image { _ in
            let scale = side / crop
            let w = img.size.width * scale, h = img.size.height * scale
            img.draw(in: CGRect(x: (side - w) / 2, y: (side - h) / 2, width: w, height: h))
        }
        guard let jpeg = out.jpegData(compressionQuality: 0.9) else {
            shelf.notice = String(localized: "Couverture non changée : ce jeu n'a pas d'identifiant de titre ou l'image est illisible.")
            return
        }
        let dir = Engine.gameDir(id)
        do {
            try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
            try jpeg.write(to: dir.appendingPathComponent("cover.jpg"), options: .atomic)
        } catch {
            shelf.notice = String(localized: "Couverture non changée : elle n'a pas pu être enregistrée (\(error.localizedDescription)).")
            return
        }
        shelf.flashNotice(String(localized: "« \(item.name) » a la couverture que tu as choisie."))
        library.refresh()
    }

    /// The picked image could not be read (Photos, Files): said, not dropped.
    private func unreadable(_ error: Error?) {
        shelf.notice = error.map { String(localized: "Couverture non changée : l'image n'a pas pu être lue (\($0.localizedDescription)).") }
            ?? String(localized: "Couverture non changée : l'image n'a pas pu être lue.")
        shelf.pickingCover = nil
    }

    private func remove(_ id: String) {
        let dir = Engine.gameDir(id)
        shelf.pickingCover = nil
        do {
            try FileManager.default.removeItem(at: dir.appendingPathComponent("cover.jpg"))
        } catch {
            shelf.notice = String(localized: "La couverture n'a pas pu être retirée : \(error.localizedDescription)")
            return
        }
        shelf.flashNotice(String(localized: "Couverture retirée : l'icône du paquet revient."))
        library.refresh()
    }
}

extension View { func coverChooser() -> some View { modifier(CoverChooser()) } }

private struct GameAirBadgeCard: View {
    let titleID: String
    let gameName: String
    let plan: ShaderPrep.Plan
    let accent: Color
    @ObservedObject private var prep = ShaderPrep.shared
    @Environment(\.gameOnAccent) private var gameOnAccent

    var body: some View {
        // the preparation's own plan, which it keeps up to date: the sheet's is read when the page appears, and a run that ends (or « Refaire ») does not read it again
        let plan = prep.plan(titleID) ?? self.plan
        let totalAll = plan.airCount + plan.total
        let airPct = totalAll > 0 ? Int((Double(plan.airCount) * 100.0 / Double(totalAll)).rounded()) : 0
        let running = prep.isCurrent(titleID)
        let queued = prep.isQueued(titleID)
        let complete = ShaderPrep.shared.isComplete(plan)

        HStack(spacing: 10) {
            Image(systemName: plan.airCount > 0 ? "cpu.fill" : "sparkles")
                .font(.system(size: 14, weight: .semibold))
                .foregroundStyle(plan.total == 0 && plan.airCount > 0 ? Theme.ok : accent)

            VStack(alignment: .leading, spacing: 2) {
                if plan.airCount > 0 && plan.total == 0 {
                    Text("AIR 100 %")
                        .font(Theme.display(13, .bold))
                        .foregroundStyle(Theme.ok)
                    Text("Prêt sans compilation en jeu")
                        .font(Theme.body(11))
                        .foregroundStyle(Theme.muted)
                } else if plan.airCount > 0 {
                    Text("AIR \(airPct) % · .metal \(plan.prepared)/\(plan.total)")
                        .font(Theme.display(13, .bold))
                        .foregroundStyle(Theme.text)
                    Text(complete ? "Reliquat .metal prêt" : "Préparation .metal requise")
                        .font(Theme.body(11))
                        .foregroundStyle(Theme.muted)
                } else {
                    Text(".metal · \(plan.prepared)/\(plan.total) préparés")
                        .font(Theme.display(13, .bold))
                        .foregroundStyle(Theme.text)
                    Text(complete ? "Shaders prêts" : "Compilation .metal recommandée")
                        .font(Theme.body(11))
                        .foregroundStyle(Theme.muted)
                }
            }

            Spacer()

            if !complete && plan.total > 0 {
                if queued && !running && prep.stopped {
                    // A stopped queue does not start by itself: say so, and let the player start it here
                    Button("Reprendre la file") { prep.resumeQueue() }
                        .font(Theme.display(12, .bold))
                        .foregroundStyle(gameOnAccent)
                        .padding(.horizontal, 12).frame(height: 28)
                        .background(Capsule().fill(accent))
                } else if running || queued {
                    Text(running ? "En cours…" : "Dans la file")
                        .font(Theme.body(11, .semibold))
                        .foregroundStyle(accent)
                        .padding(.horizontal, 10).padding(.vertical, 5)
                        .background(Capsule().fill(accent.opacity(0.16)))
                } else {
                    Button("Préparer") {
                        ShaderPrep.shared.enqueue(titleID, name: gameName, scope: ShaderPrep.shared.defaultScope(plan))
                    }
                    .font(Theme.display(12, .bold))
                    .foregroundStyle(gameOnAccent)
                    .padding(.horizontal, 12).frame(height: 28)
                    .background(Capsule().fill(accent))
                    .buttonStyle(.plain)
                }
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
        .cardSurface()
    }
}

private struct RemoteSaveBackupsSheet: View {
    let gameName: String
    let backups: [RemoteSourceFile]
    let loading: Bool
    /// The backup being fetched and restored: only its row shows the progress.
    let restoringID: String?
    let progress: Double
    let error: String?
    /// The sources that could not be read: an empty list then does not mean there is no backup.
    let listErrors: [String]
    /// A build runs: nothing can be restored now (the rows say so instead of doing nothing).
    let blocked: Bool
    let accent: Color
    let onRestore: (RemoteSourceFile) -> Void
    let onCancelRestore: () -> Void
    let onClose: () -> Void
    @State private var confirmCandidate: RemoteSourceFile?

    private var restoring: Bool { restoringID != nil }

    var body: some View {
        NavigationStack {
            List {
                if let error {
                    Label(error, systemImage: "exclamationmark.triangle.fill")
                        .font(Theme.body(13)).foregroundStyle(Theme.error)
                } else if blocked && !restoring {
                    Label("Un build est en cours : tu pourras restaurer quand il sera fini.", systemImage: "hourglass")
                        .font(Theme.body(13)).foregroundStyle(Theme.warn)
                }
                if !loading {
                    ForEach(listErrors, id: \.self) { line in
                        Label(String(localized: "Lecture impossible : \(line)"), systemImage: "exclamationmark.triangle.fill")
                            .font(Theme.body(13)).foregroundStyle(Theme.error)
                    }
                }
                if loading {
                    HStack(spacing: 10) {
                        ProgressView()
                        Text("Recherche des sauvegardes sur la NAS…").font(Theme.body(14)).foregroundStyle(Theme.muted)
                    }
                } else if backups.isEmpty && !listErrors.isEmpty {
                    Text("Aucune sauvegarde trouvée pour « \(gameName) » sur les sources lisibles.")
                        .font(Theme.body(14))
                        .foregroundStyle(Theme.muted)
                } else if backups.isEmpty {
                    Text("Aucune sauvegarde trouvée dans SaveBackups pour « \(gameName) ».")
                        .font(Theme.body(14))
                        .foregroundStyle(Theme.muted)
                } else {
                    ForEach(backups) { entry in
                        Button { confirmCandidate = entry } label: {
                            VStack(alignment: .leading, spacing: 6) {
                                HStack(spacing: 12) {
                                    VStack(alignment: .leading, spacing: 3) {
                                        Text(entry.name).font(Theme.body(14, .semibold)).foregroundStyle(Theme.text)
                                        Text(verbatim: "\(String(localized: "Compte \(entry.user)")) · \(entry.sourceName) · \(byteText(entry.size))")
                                            .font(Theme.body(12)).foregroundStyle(Theme.muted)
                                    }
                                    Spacer()
                                    if restoringID == entry.id {
                                        Text(verbatim: "\(Int((progress * 100).rounded())) %")
                                            .font(Theme.body(12, .semibold)).foregroundStyle(Theme.muted).monospacedDigit()
                                    } else {
                                        Text("Restaurer").font(Theme.body(13, .semibold))
                                            .foregroundStyle(restoring || blocked ? Theme.dim : accent)
                                    }
                                }
                                if restoringID == entry.id {
                                    ProgressView(value: progress)
                                }
                            }
                        }
                        .disabled(restoring || blocked)
                    }
                }
            }
            .navigationTitle("Sauvegardes NAS")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    if restoring {
                        Button("Annuler", role: .cancel, action: onCancelRestore)
                    } else {
                        Button("Fermer", action: onClose)
                    }
                }
            }
            .alert(
                "Restaurer cette sauvegarde ?",
                isPresented: Binding(get: { confirmCandidate != nil }, set: { if !$0 { confirmCandidate = nil } }),
                presenting: confirmCandidate
            ) { entry in
                Button("Restaurer") {
                    confirmCandidate = nil
                    onRestore(entry)
                }
                Button("Annuler", role: .cancel) { confirmCandidate = nil }
            } message: { entry in
                Text("« \(entry.name) » remplacera la sauvegarde du compte \(entry.user) (une copie « avant-import » est d'abord conservée).")
            }
        }
        .interactiveDismissDisabled(restoring)
        .preferredColorScheme(.dark)
    }
}
