import SwiftUI
import UniformTypeIdentifiers

struct RootView: View {
    enum Tab: String, CaseIterable, Identifiable {
        case library = "Bibliothèque"
        case build = "Build"
        case settings = "Réglages"
        var id: String { rawValue }

        var symbol: String {
            switch self {
            case .library: "square.grid.2x2.fill"
            case .build: "hammer.fill"
            case .settings: "gearshape.fill"
            }
        }

        /// What the tab bar, the sidebar and VoiceOver say.  `rawValue` is NOT shown: it is the tab's identity (the `-startTab`
        /// launch argument, `tab-bibliothèque` identifiers, `shelf.requestedTab`) and must stay as it is in every language.
        var title: LocalizedStringKey {
            switch self {
            case .library: "Bibliothèque"
            case .build: "Build"
            case .settings: "Réglages"
            }
        }
    }

    @State private var tab: Tab = RootView.initialTab
    /// One runner for the whole app: the Build tab starts it, the Library can start a game with it.
    @StateObject private var chain = ChainRunner()
    /// Read, not observed: the downloads' progress changes this store every second, and observing it here re-rendered the whole app
    /// (the transfer alert observes it in `TransferFailureAlert`, the badges in their own views).
    private var sources: SourceStore { SourceStore.shared }
    @StateObject private var queue = BuildQueue()
    @StateObject private var shelf = Shelf()
    /// « Optimiser le stockage » asked by Siri / Raccourcis: the Réglages tab opens on the confirmation
    @ObservedObject private var optimizeRequest = StorageOptimizeRequest.shared
    @EnvironmentObject private var library: LibraryStore
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.horizontalSizeClass) private var sizeClass
    @State private var lastRefreshAll = Date.distantPast
    /// the « Shaders · n % » pill was tapped: the preparation's sheet
    @State private var showShaderPrep = false
    @State private var relaunchChecked = false
    @State private var playLaunchToken: UUID?
    @State private var playLaunchTask: Task<Void, Never>?
    @ObservedObject private var router = IncomingFileRouter.shared
    @ObservedObject private var pipelinePrebuild = PipelinePrebuild.shared

    /// `-startTab build` (a launch argument) opens a tab directly: the simulator screenshots and
    /// the UI checks use it, and it costs the app nothing.
    static var initialTab: Tab {
        let args = ProcessInfo.processInfo.arguments
        if let i = args.firstIndex(of: "-startTab"), i + 1 < args.count {
            let want = args[i + 1].lowercased()
            if let t = Tab.allCases.first(where: { $0.rawValue.lowercased() == want || ($0 == .library && want == "library") || ($0 == .settings && want == "settings") }) {
                return t
            }
        }
        return .library
    }

    var body: some View {
        // An exported IPA (docs/EXPORT-LIVECONTAINER.md) is a one-game player: its own screen, none of the tabs below, so none of
        // the state they own (the sources, the build queue, the shelf) is even created.
        if ExportedGame.isPlayer { PlayerRoot() } else { standardBody }
    }

    private var standardBody: some View {
        // A regular width of at least 820 pt (an iPad's full screen, a wide Stage Manager window) takes the iPad layout: the sidebar,
        // the Library's hero, the inspector (Pad/).  Anything narrower keeps the iPhone's, rotations and Split View included.
        GeometryReader { geo in
            let pad = PadLayout.applies(regularWidth: sizeClass == .regular, width: geo.size.width, player: false, isPadIdiom: UIDevice.current.userInterfaceIdiom == .pad)
            let landscapeConsole = !pad && geo.size.width > geo.size.height
            content(pad: pad, landscapeConsole: landscapeConsole)
        }
    }

    private func content(pad: Bool, landscapeConsole: Bool) -> some View {
        ZStack(alignment: .bottom) {
            Theme.ambient
            if !pad && !landscapeConsole {
                FocusGlowBackground()
            }
            if pad {
                PadShell(tab: $tab)
            } else {
                ZStack {
                    Group {
                        if landscapeConsole {
                            ConsoleLandscapeLibraryHost(tab: $tab)
                        } else {
                            LibraryView()
                        }
                    }
                    .opacity(tab == .library ? 1 : 0)
                    .allowsHitTesting(tab == .library)
                    .accessibilityHidden(tab != .library)
                    BuildView()
                        .opacity(tab == .build ? 1 : 0)
                        .allowsHitTesting(tab == .build)
                        .accessibilityHidden(tab != .build)
                    SettingsHome(isActive: tab == .settings)
                        .opacity(tab == .settings ? 1 : 0)
                        .allowsHitTesting(tab == .settings)
                        .accessibilityHidden(tab != .settings)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .padding(.bottom, (landscapeConsole && tab == .library) ? 0 : 76)

                if !(landscapeConsole && tab == .library) {
                    VStack(spacing: 8) {
                        if tab != .build {
                            BackgroundActivityPill(chain: chain) { target in
                                switch target {
                                // the shaders being prepared: their own sheet (the game's progress, its buttons, the queue), not a tab to search
                                case .shaders: showShaderPrep = true
                                case .transfers, .build:
                                    shelf.requestedBuildTab = target == .transfers ? "transfers" : "builds"
                                    withAnimation(.snappy(duration: 0.18)) { tab = .build }
                                }
                            }
                        }
                        tabBar
                    }
                }
            }
        }
        // Files app / "Ouvrir avec": a URL that is NOT in Documents/Inbox arrived in place.  The scene
        // delegate would also carry `options.openInPlace`, but taking over the scene breaks
        // SwiftUI's own window setup; the Inbox path is the same signal and costs nothing.
        .onOpenURL { url in
            if SideStoreCertImport.shared.handle(url: url) { return }
            let inbox = url.standardizedFileURL.path.contains("/Documents/Inbox/")
            IncomingFileRouter.shared.handle(url: url, openInPlace: !inbox)
            library.refresh()
        }
        // the game's page: a bottom sheet on the phone, the right inspector in the iPad layout (Pad/PadShell.swift)
        .sheet(item: pad ? .constant(nil) : $shelf.sheet, onDismiss: { sources.deferCompanionChoice = false }) { item in
            GameSheet(item: shelf.current(item, in: shelf.items(library: library, sources: sources, chain: chain, queue: queue))).id(item.id)
                .onAppear { if !pad { sources.deferCompanionChoice = true } }
                .environmentObject(library).environmentObject(chain).environmentObject(sources)
                .environmentObject(queue).environmentObject(shelf)
        }
        .sheet(item: $shelf.exporting) { game in ExportSheet(game: game) }
        .alert("Fichier copié, pas ouvert en place", isPresented: Binding(
            get: { router.pendingInbox != nil },
            set: { if !$0 { router.dismissInbox() } })) {
            Button("Déplacer dans la bibliothèque") { router.moveFromInbox(); library.refresh() }
            Button("Supprimer la copie", role: .destructive) { router.discardInbox() }
            Button("Plus tard", role: .cancel) { router.dismissInbox() }
        } message: {
            Text("iOS a copié ce fichier au lieu de l'ouvrir sur place. Le déplacer est instantané (renommage APFS) ; le supprimer libère l'espace.")
        }
        // what became of the last incoming file (added in place, a refused read, a shader pack, the Inbox move): after the Inbox alert, never on top of it
        .alert("Fichier reçu", isPresented: Binding(
            get: { router.pendingInbox == nil && router.lastResult != nil },
            set: { if !$0 { router.clearLastResult() } })) {
            Button("OK", role: .cancel) { router.clearLastResult() }
        } message: {
            Text(router.lastResult ?? "")
        }
        .onChange(of: shelf.playing) { _, game in
            GamesFolder.shared.pollingPaused = (game != nil)
            // the last launch's failure is not this one's
            if game != nil { chain.forgetPlayFailure() }
            // Set before the fullScreenCover constructs GameView/GameMetalView so framebufferOnly starts aligned.
            if let game { GameLayerRegistry.requestedMode = Engine.metalFXRequestedMode(word: game.flags, gameID: game.id) }
        }
        .fullScreenCover(item: $shelf.playing) { game in
            PlayerView(title: game.name, gameID: game.id, failure: playLaunchTask != nil ? nil : chain.playFailure) {
                dismissPlaying()
            }
            .onAppear { startPlaying(game) }
            .onDisappear { cancelPlayLaunch() }
        }
        .coverChooser()
        .overlay { if let name = shelf.preparing { PreparingOverlay(name: name) } }
        .overlay { BootRefillOverlay() }   // « Vérification des shaders du démarrage… » (Engine/BootRefill.swift), up between « Jouer » and the game
        .onChange(of: optimizeRequest.pending, initial: true) { _, asked in if asked { tab = .settings } }
        .modifier(DeleteAndUpdate())
        .modifier(AddGamePresenter())
        .alert("Les shaders de ce jeu ne sont pas préparés", isPresented: Binding(get: { shelf.prepareAsk != nil }, set: { shown in
            // the setter can run before the tapped button's action (HeatAlert): the question is dropped once the tap is over
            guard !shown, let id = shelf.prepareAsk?.id else { return }
            DispatchQueue.main.async { shelf.dropPrepareAsk(id) }
        })) {
            Button("Préparer d'abord") { shelf.answerPrepareAsk(prepareFirst: true) }
            Button("Jouer quand même", role: .destructive) { shelf.answerPrepareAsk(prepareFirst: false) }
        } message: {
            Text("Le premier lancement compilera les shaders avant la première image ou pendant que tu joues : l'attente ou le gel de l'image peut durer plusieurs minutes.")
        }
        .modifier(HeatAlert())
        .sheet(isPresented: $showShaderPrep) { ShaderPrepNowSheet() }
        .modifier(TransferFailureAlert {
            shelf.requestedBuildTab = "transfers"
            tab = .build
        })
        // « Mises à jour et DLC »: the one presenter of `SourceStore.companionChoice`, whichever view asked for the download
        .modifier(CompanionChoicePresenter())
        .modifier(WelcomePresenter())   // the first-launch assistant (App/WelcomeView.swift)
        .onChange(of: shelf.requestedTab) { _, want in
            guard let want else { return }
            switch want {
            case "Build": tab = .build
            case "Réglages": tab = .settings
            case "Sources": tab = .settings; shelf.settingsPage = "sources"
            case "Bibliothèque": tab = .library
            default: break
            }
            shelf.requestedTab = nil
        }
        .onChange(of: chain.running || shelf.playing != nil || pipelinePrebuild.running) { wasBusy, busy in
            ShaderPrep.shared.setBusy(busy)   // « Préparer les shaders » waits for a build, pipeline prebuild, or a game
            if wasBusy, !busy, chain.lastRunWasPlay, let tid = chain.lastRunGameID { keepSave(of: tid) }
        }
        .onChange(of: chain.running) { _, running in
            // the build's thermal gate reads the file; a game has no reader, and a write every 3 s on the main thread
            if running, !chain.lastRunWasPlay { queue.startHeat() } else { queue.stopHeat() }
        }
        .onChange(of: queue.items) { _, _ in shelf.refreshQueueNotice(queue) }
        .onChange(of: queue.autostart) { _, _ in shelf.refreshQueueNotice(queue) }
        .onChange(of: chain.slotNotKeptNotice) { _, note in if let note { shelf.notice = note } }
        .onChange(of: chain.finishCount) { _, _ in
            // the run that ended (`ended*`): an automatic resume may already have started the next one and changed `currentContainer` / `lastRC`
            let entry = chain.endedContainer.flatMap { cur in
                library.imports.first { URL(fileURLWithPath: $0.id).lastPathComponent == cur }
            }
            let tid = entry.flatMap { Shelf.tid(of: $0) }
                ?? chain.endedContainer.flatMap { FolderScan.titleId(in: $0) }
            let name = tid.flatMap { id in library.games.first { $0.id.caseInsensitiveCompare(id) == .orderedSame }?.name }
                ?? chain.endedContainer.map { Shelf.clean(($0 as NSString).deletingPathExtension) }
                ?? String(localized: "Le jeu")
            // a resumed build that ended before the chain read `gameapp.killed` still has its note, and its banner
            ResumeBuild.shared.load(library: library)
            // the update that went into a successful build is stamped by ChainRunner (`update.used`, file/size/version/date)
            queue.chainEnded(rc: chain.endedRC, container: chain.endedContainer, name: name, autoResumes: chain.endedAutoResumes, library: library, chain: chain)
            shelf.refreshQueueNotice(queue)
            // a build started from the library that fails at once (a damaged file) changed nothing on that screen: the reason is in the Build tab
            if !chain.lastRunWasPlay, tab != .build, CrashDoctor.isFailure(chain.endedRC) {
                shelf.flashNotice(String(localized: "« \(name) » : le build s'est arrêté, la raison est dans l'onglet Build."), duration: 6)
            }
            library.refresh()
        }
        .onReceive(NotificationCenter.default.publisher(for: PartialBuild.discarded)) { _ in library.refresh() }
        .onReceive(NotificationCenter.default.publisher(for: SourceStore.landed)) { _ in
            GamesFolder.shared.scan()
            library.refresh()
        }
        .onReceive(NotificationCenter.default.publisher(for: Engine.prodKeysDidChange)) { _ in
            library.refresh()
            RemoteCovers.shared.handleProdKeysChanged(imports: library.imports)
        }
        // the keyboard: ⌘1-3 the pages, ⌘R the sources, ⌘I and ⇧⌘I the import (App/AppShortcuts.swift); none acts under a game
        .onReceive(AppActions.events) { event in
            guard shelf.playing == nil else { return }
            switch event {
            case .tab(let t): withAnimation(.snappy(duration: 0.18)) { tab = t }
            case .refreshSources:
                GamesFolder.shared.scan(); library.refresh()
                if !chain.running { sources.refreshAll() }
            case .addFile:
                guard !chain.running else { return }
                shelf.addFile(library: library)
            case .addFolder:
                guard !chain.running, !ImportMode.copyOnly else { return }   // FlareStore: no in-place folder (SafeFileImporter.swift)
                shelf.adding = .folder
            }
        }
        .onChange(of: scenePhase) { _, phase in
            // relist the sources when the app comes back after 15 minutes, never while something runs
            if phase == .active, !sources.sources.isEmpty, !chain.running, Date().timeIntervalSince(lastRefreshAll) > 900 {
                lastRefreshAll = Date()
                sources.refreshAll()
            }
            // newer start-time tables for the Library's games (docs/UPSTREAM-PROFILES.md): the core keeps its own day per game, the switches and the connection are checked there
            if phase == .active {
                autoRefreshUpstreamTables()
                AutoSaveSync.syncPendingSavesIfEnabled(library: library, chain: chain)
                checkNasSaves()
            }
            if phase == .background { Engine.excludeBuildsFromBackup() }
        }
        .task {
            // its first answer comes a moment after it starts: asked for the first time by the pass 30 s below, it said « costly » on Wi-Fi too
            _ = NetworkGate.shared
            // the sources the user added are listed again at launch (the cached list shows at once)
            if !sources.sources.isEmpty { lastRefreshAll = Date(); sources.refreshAll() }
            // the saves: a session ends by quitting the app, so « after the game » is the next launch: a snapshot of every save that changed,
            // the legacy full copies deduplicated, the retention applied (System/Storage.swift, `Saves.launchMaintenance`)
            if !ExportedGame.isPlayer {
                Task {
                    try? await Task.sleep(nanoseconds: 3_000_000_000)
                    guard !chain.running, shelf.playing == nil else { return }
                    Saves.launchMaintenance(titleIDs: Saves.knownTitleIDs()) { chain.running || shelf.playing != nil }
                }
            }
            // a while after launch, once the Library is read and nothing is building: the upstream tables' daily pass
            Task {
                try? await Task.sleep(nanoseconds: 30_000_000_000)
                autoRefreshUpstreamTables()
                AutoSaveSync.syncPendingSavesIfEnabled(library: library, chain: chain)
                checkNasSaves()
            }
            // `-simulateShortcut library|build|settings|refresh`: sends the event the keyboard shortcut would (the simulator cannot press ⌘)
            let args = ProcessInfo.processInfo.arguments
            if let i = args.firstIndex(of: "-simulateShortcut"), i + 1 < args.count {
                try? await Task.sleep(nanoseconds: 1_500_000_000)
                switch args[i + 1] {
                case "library": AppActions.events.send(.tab(.library))
                case "build": AppActions.events.send(.tab(.build))
                case "settings": AppActions.events.send(.tab(.settings))
                case "refresh": AppActions.events.send(.refreshSources)
                default: break
                }
            }
            // `-debugPlayer`: opens the game screen on a made-up game (no build, no boot), to look at the pad, the boot overlay and the external display
            if GameScreenController.debugPlayer, shelf.playing == nil {
                shelf.playing = GameEntry(id: "0100DEB000000000", name: "Jeu de démonstration", icon: nil, built: true, flags: 0)
            }
            // « Appliquer et quitter » (Overlay C): wait until the initial library scan completes
            // so `library.games` is populated before consuming the single-use relaunch marker.
            await consumePendingRelaunchIfReady()
        }
        .onChange(of: library.hasLoaded) { _, loaded in
            if loaded {
                Task { await consumePendingRelaunchIfReady() }
            }
        }
        .onAppear { shelf.chain = chain }   // « Jouer » re-assembles a game built before the fix for iOS 26 first (Shelf.renewOldEngine)
        // after every modifier that reads them: an environment object is seen by what is INSIDE
        .environmentObject(chain)
        .environmentObject(sources)
        .environmentObject(queue)
        .environmentObject(shelf)
    }

    private func cancelPlayLaunch() {
        playLaunchTask?.cancel()
        playLaunchTask = nil
        playLaunchToken = nil
    }

    private func dismissPlaying() {
        if playLaunchTask != nil {
            cancelPlayLaunch()
            FlagDoctor.shared.withdrawUnstarted()
            shelf.playing = nil
        } else if GameScreenController.debugPlayer || chain.playFailure != nil {
            if chain.playFailure != nil
                && chain.playFailure != ChainRunner.reopenToPlayText
                && chain.playFailure != ChainRunner.programSwitchReopenText {
                RelaunchGuardStore.clear(documentsDir: Engine.documents)
            }
            // a launch refused before the chain (no surface, the shader preparation still running) leaves a test of the flag doctor armed
            FlagDoctor.shared.withdrawUnstarted()
            shelf.playing = nil
        } else {
            // the host stops in this process (or the launch is cancelled) and the player is back in the app (Réglages can ask for the old close instead)
            chain.quitPlay { shelf.playing = nil }
        }
    }

    /// The session ended and the app stays open: the save is copied now (nothing new when it did not change), then sent.  The launch's own pass is over, and
    /// the next one may be days away: another device would have started from an old save.
    private func keepSave(of titleID: String) {
        let job = LongJob("save-after-game")   // « Quitter » then Accueil: iOS suspends the app within seconds, the copy needs its grace
        Task {
            _ = await Task.detached(priority: .userInitiated) { Saves.snapshotAllUsers(titleID: titleID, origin: .auto) }.value
            // the sync reads the copies first; once its upload is there, the transfer keeps the app alive by itself (`BackgroundTransfer`)
            await AutoSaveSync.syncPendingSavesIfEnabled(library: library, chain: chain)?.value
            job.end()
        }
    }

    private func startPlaying(_ game: GameEntry) {
        // The present path is settled before the player view builds its MTKView: A1 pillarbox by
        // default (framebufferOnly stays YES), A2 only when asked for and legal on this drawable.
        GameLayerRegistry.requestedMode = Engine.metalFXRequestedMode(word: game.flags, gameID: game.id)
        // `-debugPlayer`: the game screen with a test picture and no game (External/GameScreen.swift), nothing is booted
        guard !GameScreenController.debugPlayer else { return }
        // the launch pass over the saves stops: nothing reads a save in the background while a game plays
        Saves.maintenanceCancel.set()
        cancelPlayLaunch()
        let token = UUID()
        playLaunchToken = token
        // « avant la partie »: a manifest only when the save did not change since the newest snapshot (`Library/SaveTimeline.swift`)
        let gameId = game.id
        playLaunchTask = Task.detached(priority: .userInitiated) {
            _ = Saves.snapshotAllUsers(titleID: gameId, origin: .auto)
            await MainActor.run {
                guard !Task.isCancelled, self.playLaunchToken == token, shelf.playing?.id == gameId else { return }
                self.playLaunchTask = nil
                chain.play(game: game)
            }
        }
    }

    /// Consumes `gameapp.relaunch-once` (or a pending in-game `program.bin` handoff from `oe::ExecuteProgram`)
    /// at most once per app open, only after `library.games` has loaded.
    private func consumePendingRelaunchIfReady() async {
        guard !relaunchChecked, library.hasLoaded, !ExportedGame.isPlayer, !GameScreenController.debugPlayer, shelf.playing == nil else { return }
        relaunchChecked = true
        if !RelaunchGuardStore.hasPendingMarker(documentsDir: Engine.documents) {
            _ = RunJournal.previousRun()
            if let handoff = ProgramSwitch.pendingHandoff(documentsDir: Engine.documents) {
                // only right after the run that made the switch: a leftover `program.bin` (the game died before its boot read it, or a relaunch
                // the anti-loop guard refused) is kept for the player's next Play, never booted by itself on every app open
                guard RunJournal.lastRunWasProgramHandoff,
                      !chain.running, !RunJournal.running,
                      BuildSlots.blocker() == nil,
                      BuildSlots.isPlayable(handoff.titleID),
                      let game = library.games.first(where: { $0.id.caseInsensitiveCompare(handoff.titleID) == .orderedSame })
                else { return }
                await relaunch(game, why: "relance directe pour bascule de programme (programme \(handoff.programIndex))")
            } else if let tid = RunJournal.lastRunRestartedGame {
                // a game of one program asked for its own restart (DELTARUNE's chapters, a change of language): the boot reads the parameters it left
                guard !chain.running, !RunJournal.running,
                      BuildSlots.blocker() == nil,
                      BuildSlots.isPlayable(tid),
                      let game = library.games.first(where: { $0.id.caseInsensitiveCompare(tid) == .orderedSame })
                else { return }
                await relaunch(game, why: "relance directe demandée par le jeu")
            }
            return
        }
        // the launch's verdict, whichever comes first (this or `LaunchRecovery`): once per process, kept in `lastVerdict` for the other
        _ = RunJournal.previousRun()
        let verdict = RunJournal.lastVerdict
        let abnormal = verdict.map { $0.code != 0 && $0.code != 1 && $0.code != 5 } ?? false
        let decision = RelaunchGuardStore.consume(
            documentsDir: Engine.documents,
            previousRunAbnormal: abnormal,
            buildRunning: chain.running || RunJournal.running,
            isPlayable: { tid in
                BuildSlots.blocker() == nil && BuildSlots.isPlayable(tid)
            }
        )
        switch decision {
        case .launch(let tid):
            if let game = library.games.first(where: { $0.id.caseInsensitiveCompare(tid) == .orderedSame }) {
                await relaunch(game, why: "relance directe par marqueur")
            } else {
                RunJournal.app("relance directe ignorée : jeu \(tid) introuvable dans la bibliothèque")
            }
        case .refusedLoop(let why):
            RunJournal.app("relance directe refusée (garde-fou anti-boucle) : \(why)")
        case .expired:
            RunJournal.app("relance directe ignorée : marqueur expiré")
        case .deferred(let why):
            RunJournal.app("relance directe ignorée : \(why)")
        case .invalid, .none:
            break
        }
    }

    /// Boots `game` by itself, its files swapped in first when Documents holds another one (its pending `program.bin` survives the swap).  A program that
    /// cannot run here (Super Mario Galaxy, chosen in the collection's own menu) is said, instead of a game that stops at its start.
    private func relaunch(_ game: GameEntry, why reason: String) async {
        if let why = ProgramSwitch.takePendingBlocker(titleID: game.id, collectionName: game.name, documentsDir: Engine.documents, activeOwner: BuildSlots.owner()) {
            RunJournal.app("\(reason) refusée, \(game.id) : \(why)")
            shelf.notice = why
            return
        }
        RunJournal.app("\(reason) : \(game.id)")
        if !BuildSlots.isActive(game.id), case .failed(let why) = await BuildSlots.ensureActive(titleID: game.id) {
            RunJournal.app("relance directe refusée : \(why)")
            return
        }
        shelf.playing = game
    }

    /// Is a NAS save of a built game newer than this device's? (`SaveSyncCheck`: background, throttled to once per 10 minutes per title,
    /// nothing without an SFTP source, never while a build or a game runs.)
    private func checkNasSaves() {
        guard !chain.running, !RunJournal.running, shelf.playing == nil else { return }
        SaveSyncCheck.shared.check(titleIDs: library.games.filter(\.built).map(\.id))
    }

    /// Never while a build or a game runs, never on a costly connection (`UpstreamRefresh.autoIfDue`).
    private func autoRefreshUpstreamTables() {
        let busy = chain.running || RunJournal.running || shelf.playing != nil
        UpstreamRefresh.shared.autoIfDue(ids: UpstreamRefresh.ids(library: library), busy: busy)
    }

    private var tabBar: some View {
        FluidBottomTabBar(tab: $tab, chain: chain)
    }
}

private struct FluidBottomTabBar: View {
    @Binding var tab: RootView.Tab
    @ObservedObject var chain: ChainRunner
    @State private var dragX: CGFloat? = nil

    private let tabs = RootView.Tab.allCases

    var body: some View {
        GeometryReader { geo in
            let count = max(1, tabs.count)
            let innerW = max(1, geo.size.width - 12)
            let slotW = innerW / CGFloat(count)
            let activeIdx = tabs.firstIndex(of: tab) ?? 0
            let targetX = CGFloat(activeIdx) * slotW
            let rawX = dragX ?? targetX
            let clampedX = min(max(0, rawX), innerW - slotW)

            ZStack(alignment: .leading) {
                Capsule()
                    .fill(Color.white.opacity(0.10))
                    .overlay(Capsule().strokeBorder(Color.white.opacity(0.08)))
                    .frame(width: slotW, height: 50)
                    .offset(x: clampedX)
                    .animation(dragX == nil ? .spring(response: 0.28, dampingFraction: 0.78) : nil, value: clampedX)

                HStack(spacing: 0) {
                    ForEach(Array(tabs.enumerated()), id: \.element.id) { _, item in
                        let selected = tab == item
                        HStack(spacing: 5) {
                            if item == .build {
                                BuildTabBadgeIcon(symbol: item.symbol, active: selected, chain: chain)
                            } else {
                                Image(systemName: item.symbol)
                                    .font(.system(size: 15, weight: .semibold))
                            }
                            Text(item.title)
                                .font(Theme.body(12, .semibold))
                                .lineLimit(1)
                                .minimumScaleFactor(0.75)
                        }
                        .frame(width: slotW, height: 50)
                        .foregroundStyle(selected ? Theme.accent : Theme.text.opacity(0.82))
                        .contentShape(Rectangle())
                        .accessibilityElement(children: .combine)
                        .accessibilityLabel(item.title)
                        .accessibilityAddTraits(selected ? [.isButton, .isSelected] : .isButton)
                        .accessibilityAction {
                            withAnimation(.snappy(duration: 0.18)) { tab = item }
                        }
                        .accessibilityIdentifier("tab-" + item.rawValue.lowercased())
                    }
                }
            }
            .padding(6)
            .contentShape(Capsule())
            .gesture(
                DragGesture(minimumDistance: 0)
                    .onChanged { value in
                        let localX = value.location.x - 6
                        let idx = min(count - 1, max(0, Int(floor(localX / slotW))))
                        if tabs[idx] != tab {
                            UISelectionFeedbackGenerator().selectionChanged()
                            tab = tabs[idx]
                        }
                        if abs(value.translation.width) > 4 {
                            dragX = localX - slotW / 2
                        }
                    }
                    .onEnded { value in
                        let localX = value.location.x - 6
                        let idx = min(count - 1, max(0, Int(floor(localX / slotW))))
                        withAnimation(.spring(response: 0.28, dampingFraction: 0.78)) {
                            dragX = nil
                            tab = tabs[idx]
                        }
                    }
            )
        }
        .frame(height: 62)
        .background(
            Capsule()
                .fill(Color(red: 0.09, green: 0.09, blue: 0.115).opacity(0.97))
                .overlay(Capsule().strokeBorder(Color.white.opacity(0.14)))
        )
        .shadow(color: .black.opacity(0.5), radius: 18, y: 10)
        .frame(maxWidth: 420)
        .padding(.horizontal, 20)
        .padding(.bottom, 4)
    }
}

private struct BuildTabBadgeIcon: View {
    let symbol: String
    let active: Bool
    @ObservedObject var chain: ChainRunner
    @ObservedObject private var prep = ShaderPrep.shared
    @ObservedObject private var sources = SourceStore.shared
    @ObservedObject private var uploads = UploadStore.shared

    var body: some View {
        let dlFrac = sources.downloads.values.first?.fraction ?? 0
        let ulFrac = uploads.jobs.values.first?.state.fraction ?? 0
        let hasDownload = !sources.downloads.isEmpty || !uploads.jobs.isEmpty
        let busy = chain.running || prep.current != nil || hasDownload
        let frac = chain.running ? chain.stageFraction : (hasDownload ? max(dlFrac, ulFrac) : prep.live.fraction)
        ZStack {
            Image(systemName: symbol).font(.system(size: active ? 15 : 16, weight: .semibold))
            if busy {
                Circle()
                    .stroke(Theme.accent.opacity(0.25), lineWidth: 2)
                    .frame(width: 26, height: 26)
                Circle()
                    .trim(from: 0, to: max(0.05, min(1, frac)))
                    .stroke(Theme.accent, style: StrokeStyle(lineWidth: 2, lineCap: .round))
                    .frame(width: 26, height: 26)
                    .rotationEffect(.degrees(-90))
            }
        }
    }
}

private struct BackgroundActivityPill: View {
    @ObservedObject var chain: ChainRunner
    @ObservedObject private var prep = ShaderPrep.shared
    @ObservedObject private var sources = SourceStore.shared
    @ObservedObject private var uploads = UploadStore.shared
    let onTap: (_ target: Target) -> Void

    /// what the pill shows, so what a tap opens
    enum Target { case build, transfers, shaders }

    var body: some View {
        let activeDL = sources.downloads.values.first
        let activeUL = uploads.jobs.values.first?.state
        if chain.running || prep.current != nil || activeDL != nil || activeUL != nil {
            let isTransfer = !chain.running && (activeDL != nil || activeUL != nil)
            let frac = max(0, min(1, chain.running ? chain.stageFraction : (activeDL?.fraction ?? activeUL?.fraction ?? prep.live.fraction)))
            let pct = Int((frac * 100).rounded())
            let label: String = {
                if chain.running { return String(localized: "Build · \(pct) %") }
                if activeDL != nil { return String(localized: "Téléchargement · \(pct) %") }
                if activeUL != nil { return String(localized: "Envoi · \(pct) %") }
                return String(localized: "Shaders · \(pct) %")
            }()
            Button { onTap(chain.running ? .build : isTransfer ? .transfers : .shaders) } label: {
                HStack(spacing: 8) {
                    Circle().fill(Theme.accent).frame(width: 7, height: 7)
                    Text(label)
                        .font(Theme.body(11, .bold))
                        .foregroundStyle(Theme.text)
                    ProgressBar(value: frac, height: 4)
                        .frame(width: 56)
                    Image(systemName: "chevron.right")
                        .font(.system(size: 10, weight: .bold))
                        .foregroundStyle(Theme.muted)
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 6)
                .background(.ultraThinMaterial, in: Capsule())
                .overlay(Capsule().strokeBorder(Theme.accent.opacity(0.35), lineWidth: 1))
                .shadow(color: .black.opacity(0.35), radius: 8, y: 4)
            }
            .buttonStyle(.plain)
            .transition(.opacity.combined(with: .move(edge: .bottom)))
        }
    }
}

/// What the « + » menus, the welcome screen, ⌘I and ⇧⌘I ask `AddGamePresenter` for (`Shelf.adding`).
enum AddGame { case copyChoice, folder, howTo }

extension Shelf {
    /// « Ajouter un fichier de jeu », from everywhere: an install that opens nothing in place asks before its picker copies the whole game.
    func addFile(library: LibraryStore) {
        if ImportMode.copyOnly { adding = .copyChoice } else { Self.pickFile(library: library) }
    }

    fileprivate static func pickFile(library: LibraryStore) {
        PickerPresenter.shared.present { url in
            library.registerPicked(url)
            GamesFolder.shared.scan()
            library.refresh()
        } onCancel: { }
    }
}

/// The « + » of the Library and of the Build tab.
struct AddGameMenu: View {
    let size: CGFloat
    @EnvironmentObject private var library: LibraryStore
    @EnvironmentObject private var shelf: Shelf

    var body: some View {
        Menu {
            Button { shelf.addFile(library: library) } label: { Label("Ajouter un fichier de jeu", systemImage: "doc.badge.plus") }
            if ImportMode.copyOnly {
                Button { shelf.adding = .howTo } label: { Label("Dossier indisponible avec cette signature : dépose dans Fichiers", systemImage: "folder.badge.questionmark") }
            } else {
                Button { shelf.adding = .folder } label: { Label("Ajouter depuis un dossier sans copier", systemImage: "folder.badge.plus") }
            }
            Button { shelf.requestedTab = "Sources" } label: { Label("Depuis iCloud ou un NAS", systemImage: "icloud") }
            Button { shelf.adding = .howTo } label: { Label("Comment ajouter depuis Fichiers", systemImage: "square.and.arrow.up") }
        } label: {
            Image(systemName: "plus").font(.system(size: 16, weight: .bold)).foregroundStyle(Theme.onAccent)
                .frame(width: size, height: size).background(Theme.deepAccent, in: Circle())
        }
        .accessibilityLabel("Ajouter un jeu")
    }
}

/// « Ajouter un jeu »: carried by the root, which is there on every page, after the welcome screen and after a rotation.
private struct AddGamePresenter: ViewModifier {
    @EnvironmentObject private var shelf: Shelf
    @EnvironmentObject private var library: LibraryStore
    @EnvironmentObject private var sources: SourceStore
    @State private var folderSheet: FolderImportModel?

    func body(content: Content) -> some View {
        content
            .confirmationDialog("Cette installation ne permet pas l'ouverture sur place", isPresented: asked(.copyChoice), titleVisibility: .visible) {
                Button("Ouvrir le dossier Games (aucune copie)") { GamesFolder.shared.openInFiles() }
                Button("Choisir un fichier (copie temporaire)") { Shelf.pickFile(library: library) }
                Button("Annuler", role: .cancel) { }
            } message: {
                Text("Le sélecteur copiera le jeu dans l'app (espace libre : \(byteText(library.freeBytes))), puis le déplacera dans games. Déposer directement dans games ne copie rien.")
            }
            .alert("Ajouter depuis Fichiers", isPresented: asked(.howTo)) {
                Button("Ouvrir Fichiers") { GamesFolder.shared.openInFiles() }
                Button("Fermer", role: .cancel) {}
            } message: {
                Text("Dans Fichiers, touche longuement le jeu, Partager, iBuilderNX : il est ajouté là où il est, sans copie. Plusieurs fichiers (un jeu, sa mise à jour et ses DLC) peuvent être partagés ensemble.")
            }
            .background(Color.clear.fileImporter(isPresented: asked(.folder), allowedContentTypes: [.folder]) { result in
                if case .success(let url) = result { folderSheet = FolderImportModel(folder: url) }
            })
            .sheet(item: $folderSheet) { model in FolderImportSheet(model: model).environmentObject(sources).environmentObject(library) }
    }

    private func asked(_ what: AddGame) -> Binding<Bool> {
        Binding(get: { shelf.adding == what }, set: { if !$0 { shelf.adding = nil } })
    }
}

/// « Supprimer… » (with or without the saves) and « Ajouter une mise à jour… ».
struct DeleteAndUpdate: ViewModifier {
    @EnvironmentObject private var shelf: Shelf
    @EnvironmentObject private var library: LibraryStore
    @EnvironmentObject private var sources: SourceStore
    @EnvironmentObject private var chain: ChainRunner
    @EnvironmentObject private var queue: BuildQueue
    @State private var pickingFiles = false
    @State private var message: String?
    /// files picked in « Depuis Fichiers » being copied (several GB can take a while): shown so the app does not look idle
    @State private var copyingCount = 0
    /// « Ajouter mise à jour ou DLC… » on a game a source holds updates / DLCs of: « Depuis le NAS » or « Depuis Fichiers »
    @State private var askOrigin: ShelfItem?

    func body(content: Content) -> some View {
        content
            .overlay(alignment: .top) {
                if copyingCount > 0 {
                    HStack(spacing: 8) {
                        ProgressView().controlSize(.small)
                        Text(copyingCount == 1 ? String(localized: "Copie de la mise à jour ou du DLC…") : String(localized: "Copie de \(copyingCount) fichiers…"))
                            .font(Theme.body(12, .semibold)).foregroundStyle(Theme.text)
                    }
                    .padding(.horizontal, 14).padding(.vertical, 8)
                    .background(.ultraThinMaterial, in: Capsule())
                    .padding(.top, 8)
                    .allowsHitTesting(false)
                    .transition(.opacity)
                }
            }
            .alert("Supprimer \(shelf.confirmDelete?.name ?? "") ?", isPresented: Binding(get: { shelf.confirmDelete != nil }, set: { if !$0 { shelf.confirmDelete = nil } })) {
                Button("Supprimer, garder les sauvegardes") { if let it = shelf.confirmDelete { shelf.delete(it, keepSaves: true, library: library, chain: chain, queue: queue) }; shelf.confirmDelete = nil }
                Button("Supprimer avec les sauvegardes", role: .destructive) {
                    if let it = shelf.confirmDelete {
                        // the state may have changed while the confirmation was up: the snapshots go only with the game
                        if let why = shelf.deleteBlocker(it, chain: chain) {
                            shelf.notice = why
                        } else {
                            // the save copies are removed by `delete`, which says when they could not be
                            shelf.delete(it, keepSaves: false, removeSnapshots: true, library: library, chain: chain, queue: queue)
                        }
                    }
                    shelf.confirmDelete = nil
                }
                Button("Annuler", role: .cancel) { shelf.confirmDelete = nil }
            } message: {
                Text("Libère le fichier du jeu, son build, ses shaders, ses réglages, ses mods et ses captures d'écran. Les sauvegardes sont gardées dans l'app sauf si tu choisis de les supprimer. Cela ne peut pas être annulé.")
            }
            // « Depuis le NAS » is asked whenever a source is set up (the scan may have paired nothing with this game: a name with no title id,
            // a file deeper than one subfolder); with no source, the Files picker opens at once, as before.  Asked from the game's sheet on the
            // phone: only once that sheet is gone (`deferCompanionChoice`), else the alert is lost in its dismissal and the button looks dead
            .onChange(of: shelf.pickingUpdate) { _, it in
                guard let it, !sources.deferCompanionChoice else { return }
                askUpdateOrigin(it)
            }
            .onChange(of: sources.deferCompanionChoice) { _, deferred in
                guard !deferred, let it = shelf.pickingUpdate, askOrigin == nil, !pickingFiles else { return }
                askUpdateOrigin(it)
            }
            // closed some other way than its buttons: the game is let go once the tap is over (not in the setter, which can run before « Depuis Fichiers »
            // sets `pickingFiles`), else the next tap on the same game changed nothing and `onChange(of: shelf.pickingUpdate)` never asked again
            .alert("Ajouter mise à jour ou DLC", isPresented: Binding(get: { askOrigin != nil }, set: {
                guard !$0 else { return }
                askOrigin = nil
                DispatchQueue.main.async { if askOrigin == nil && !pickingFiles { shelf.pickingUpdate = nil } }
            }), presenting: askOrigin) { it in
                Button("Depuis le NAS") {
                    askOrigin = nil
                    shelf.pickingUpdate = nil
                    // « Mises à jour et DLC » for this game, presented at the root (`CompanionChoicePresenter`), no « Jeu seul »
                    if let tid = Self.titleId(of: it), !sources.offerCompanions(forTitleId: tid, title: it.name) {
                        RunJournal.app("updates / DLCs from the sources: nothing found for \(tid)")
                        message = String(localized: "Aucune mise à jour ni aucun DLC de ce jeu sur tes sources. Le nom du fichier doit contenir le title ID entre crochets, et le fichier doit être à la racine de la source ou dans ses sous-dossiers (deux niveaux au plus). Sinon, passe par « Depuis Fichiers ».")
                    }
                }
                Button("Depuis Fichiers") {
                    askOrigin = nil
                    pickingFiles = true
                }
                Button("Annuler", role: .cancel) {
                    askOrigin = nil
                    shelf.pickingUpdate = nil
                }
            }
            .sheet(item: $shelf.pickingDLC, onDismiss: { library.refresh() }) { item in
                DLCSheet(item: item, id: item.game?.id ?? item.titleId ?? "").environmentObject(library).environmentObject(chain)
            }
            .safeFileImporter(isPresented: $pickingFiles, allowedContentTypes: [.item], allowsMultipleSelection: true) { result in
                if case .failure(let error) = result {
                    shelf.pickingUpdate = nil
                    // « Annuler » in the copy picker (ImportMode.copyOnly) comes back as userCancelled: not a failure
                    if (error as? CocoaError)?.code != .userCancelled {
                        message = String(localized: "Les fichiers choisis n'ont pas pu être ouverts : \(error.localizedDescription)")
                    }
                    return
                }
                guard case .success(let urls) = result, let target = shelf.pickingUpdate else {
                    shelf.pickingUpdate = nil
                    return
                }
                shelf.pickingUpdate = nil
                guard !urls.isEmpty else { return }
                let copying = urls.count
                copyingCount += copying   // a second copy started meanwhile keeps the overlay up until both end
                Task.detached(priority: .userInitiated) {
                    let msg = Self.attach(urls, toTitleId: (target.game?.id ?? target.titleId)?.uppercased())
                    await MainActor.run {
                        copyingCount = max(0, copyingCount - copying)
                        library.refresh()
                        message = msg
                    }
                }
            }
            .alert("Mise à jour et DLC", isPresented: Binding(get: { message != nil }, set: { if !$0 { message = nil } })) {
                Button("OK") { message = nil }
            } message: { Text(message ?? "") }
    }

    private func askUpdateOrigin(_ it: ShelfItem) {
        if Self.titleId(of: it) != nil, !sources.sources.isEmpty {
            askOrigin = it
        } else {
            pickingFiles = true
        }
    }

    /// The base game's title id updates and DLCs are added to (the one `attach` pairs them with).
    private static func titleId(of item: ShelfItem) -> String? {
        guard let tid = (item.game?.id ?? item.titleId)?.uppercased(), !tid.isEmpty else { return nil }
        return tid
    }

    /// Pairs by title id: an update is `<base id> | 0x800`, a DLC is `<base id> + 0x1000 + ...`.  Valid files are moved into `games/`
    /// (and DLCs are also added to `DLCStore` so the next build includes them); the others are said with the reason.
    /// Runs off `@MainActor` because multi-GB file copies would block the UI.
    nonisolated private static func attach(_ urls: [URL], toTitleId base: String?) -> String {
        var ok: [String] = [], refused: [String] = []
        for url in urls {
            let scoped = url.startAccessingSecurityScopedResource()
            defer { if scoped { url.stopAccessingSecurityScopedResource() } }
            let name = url.lastPathComponent
            guard ["nsp", "xci", "nsz", "xcz"].contains(url.pathExtension.lowercased()) else { refused.append(String(localized: "\(name) (pas un .nsp, .xci, .nsz ou .xcz)")); continue }
            // the name's [ID] first, else what the file's metas say: an update with no id in its name is an update, not a refused DLC
            let nameTid = FolderScan.titleId(in: name)
            let meta = nameTid == nil ? Engine.readContentMetas(path: url.path).flatMap(PackageMetaLogic.primary) : nil
            switch PackageMetaLogic.attachRoute(nameTitleId: nameTid, meta: meta, base: base) {
            case .update:
                do {
                    let dest = Engine.gamesDir.appendingPathComponent(name)
                    _ = try GameImport.place(src: url, dest: dest, expected: 0, cancel: CancelFlag()) { _, _ in }
                    ok.append(name)
                } catch { refused.append(String(localized: "\(name) (\(error.localizedDescription))")) }
            case .refuseBase:
                refused.append(String(localized: "\(name) (c'est un jeu de base, pas une mise à jour)")); continue
            case .refuseOtherGame:
                refused.append(String(localized: "\(name) (il appartient à un autre jeu)")); continue
            case .dlcByName:
                fallthrough
            case .dlcChecked:
                guard let base else { continue }
                if name.contains("|") { refused.append(String(localized: "\(name) (le nom contient « | »)")); continue }
                // staged and checked before it takes its place (`DLCImportStaging`): a refused file never replaces a valid one of the same name
                let dest = Engine.gamesDir.appendingPathComponent(name)
                let r = DLCImportStaging.importFile(url, to: dest, place: { src, to in
                    _ = try GameImport.place(src: src, dest: to, expected: 0, cancel: CancelFlag()) { _, _ in }
                }, check: { staged in
                    // a file whose name says it is this game's DLC (only then is there a name's id here) is still taken when the keys cannot say otherwise
                    if nameTid != nil, DLCStore.cannotCheck(staged, for: base) { return ([], nil) }
                    return DLCStore.check(staged, for: base)
                })
                if let why = r.refusal { refused.append(why); continue }
                DLCStore.add(base, file: dest)
                ok.append(r.found.isEmpty ? name : "\(name) (\(r.found.count) DLC)")
            case .refuseNoId:
                refused.append(String(localized: "\(name) (pas de [identifiant] dans le nom)"))
            }
        }
        var out = ""
        if !ok.isEmpty { out += String(localized: "Ajouté : \(ok.joined(separator: ", ")). Le prochain build l'inclura. ") }
        if !refused.isEmpty { out += String(localized: "Refusé : \(refused.joined(separator: " ; ")).") }
        return out.isEmpty ? String(localized: "Rien n'a été choisi.") : out
    }
}

/// A section title with the small uppercase caption the screens use.
struct SectionHeader: View {
    let title: Text
    var caption: Text?

    init(title: Text, caption: Text? = nil) { self.title = title; self.caption = caption }
    /// Literals are localization keys.
    init(title: LocalizedStringKey, caption: LocalizedStringKey? = nil) { self.init(title: Text(title), caption: caption.map { Text($0) }) }
    /// A `String` caption (a phase, a count already localized) is shown as is.
    @_disfavoredOverload init<C: StringProtocol>(title: LocalizedStringKey, caption: C?) { self.init(title: Text(title), caption: caption.map { Text(verbatim: String($0)) }) }

    var body: some View {
        HStack(alignment: .firstTextBaseline) {
            title.font(.hyper(15, .semibold)).foregroundStyle(Theme.text)
            Spacer()
            if let caption {
                caption
                    .font(.hyper(10, .semibold))
                    .tracking(0.8)
                    .foregroundStyle(Theme.dim)
                    .textCase(.uppercase)
            }
        }
    }
}

/// The one word a flag is allowed to carry: « câblé » (it sets engine switches), « à câbler »
/// (no switch reads it yet) or « écarté » (a dated decision closed it, and the reason is printed).
struct FlagBadge: View {
    let state: Engine.FlagState

    private var color: Color {
        switch state {
        case .wired: Theme.ok
        case .pending: Theme.dim
        case .discarded: Theme.warn
        }
    }

    var body: some View {
        Text(state.label)
            .font(.hyper(9, .semibold))
            .padding(.horizontal, 5).padding(.vertical, 1)
            .background(Capsule().fill(color.opacity(0.18)))
            .foregroundStyle(color)
    }
}

/// A labelled value row: the shape Settings, the diagnostics and the build facts share.
struct InfoRow: View {
    let label: Text
    let value: Text
    var mono = false
    var tint: Color = Theme.text

    init(label: Text, value: Text, mono: Bool = false, tint: Color = Theme.text) {
        self.label = label; self.value = value; self.mono = mono; self.tint = tint
    }
    /// Literals (and ternaries of literals) are localization keys.
    init(label: LocalizedStringKey, value: LocalizedStringKey, mono: Bool = false, tint: Color = Theme.text) {
        self.init(label: Text(label), value: Text(value), mono: mono, tint: tint)
    }
    /// A literal label and a `String` value (a size, an identifier, a status already localized): the value is shown as is.
    @_disfavoredOverload
    init<V: StringProtocol>(label: LocalizedStringKey, value: V, mono: Bool = false, tint: Color = Theme.text) {
        self.init(label: Text(label), value: Text(verbatim: String(value)), mono: mono, tint: tint)
    }
    /// A label that is data too (`Text(verbatim: item.name)`) and a `String` value.
    @_disfavoredOverload
    init<V: StringProtocol>(label: Text, value: V, mono: Bool = false, tint: Color = Theme.text) {
        self.init(label: label, value: Text(verbatim: String(value)), mono: mono, tint: tint)
    }

    var body: some View {
        HStack(alignment: .firstTextBaseline) {
            label.font(.hyper(13)).foregroundStyle(Theme.muted)
            Spacer(minLength: 12)
            value
                .font(mono ? .system(size: 12, design: .monospaced) : .hyper(13, .medium))
                .foregroundStyle(tint)
                .multilineTextAlignment(.trailing)
        }
    }
}

/// The alert of a failed transfer: the only part of the root that needs to observe the transfers.
private struct TransferFailureAlert: ViewModifier {
    let openTransfers: () -> Void
    @ObservedObject private var sources = SourceStore.shared

    func body(content: Content) -> some View {
        content.alert("Transfert", isPresented: $sources.showFailureAlert) {
            // an update / DLC that failed: once more, with the ones chosen with it that were waiting behind it
            if let retry = sources.retryCompanions, !retry.isEmpty {
                Button("Réessayer") { sources.retryFailedCompanions() }
            }
            if sources.lastFailedFile != nil {
                Button("Ouvrir Transferts") {
                    sources.showFailureAlert = false
                    openTransfers()
                }
            }
            Button("OK") { sources.showFailureAlert = false }
        } message: {
            Text(sources.lastFailure ?? "")
        }
        .alert("Jeu 32 bits : expérimental", isPresented: Binding(
            get: { sources.pendingArm32Confirmation != nil && !sources.deferCompanionChoice && sources.companionChoice == nil && !sources.companionSheetUp },
            // the setter can run before the tapped button's action: clearing here made « Télécharger quand même » find nothing to confirm.  Closed some
            // other way (no button), the same confirmation is dropped once the tap is over
            set: { shown in
                guard !shown, let id = sources.pendingArm32Confirmation?.id else { return }
                DispatchQueue.main.async {
                    // hidden because a sheet came up (`get` false): kept, asked again once it is gone
                    guard sources.pendingArm32Confirmation?.id == id, !sources.deferCompanionChoice, sources.companionChoice == nil,
                          !sources.companionSheetUp else { return }
                    sources.cancelPendingArm32Download()
                }
            }
        )) {
            Button("Télécharger quand même") { sources.confirmPendingArm32Download() }
            Button("Annuler", role: .cancel) { sources.cancelPendingArm32Download() }
        } message: {
            Text(sources.pendingArm32Confirmation?.message ?? "")
        }
    }
}

/// The landscape Library with its items computed where the stores are observed (the root no longer observes the transfers, so items computed
/// there would go stale when a source's list or a download changes).
private struct ConsoleLandscapeLibraryHost: View {
    @Binding var tab: RootView.Tab
    @EnvironmentObject private var library: LibraryStore
    @EnvironmentObject private var chain: ChainRunner
    @EnvironmentObject private var sources: SourceStore
    @EnvironmentObject private var queue: BuildQueue
    @EnvironmentObject private var shelf: Shelf

    var body: some View {
        ConsoleLandscapeLibraryView(items: shelf.items(library: library, sources: sources, chain: chain, queue: queue), tab: $tab)
    }
}
