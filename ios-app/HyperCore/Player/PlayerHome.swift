import SwiftUI
#if canImport(GameController)
import GameController
#endif

/// The screen of an exported app (`ExportedGame.isPlayer`): ONE game, as iBuilderRust's player screen (`GameAppLibrary.BuildPlayerPage`).
///
/// The game's cover large on a ground lit by its colour, its name and when it was last saved, one « Jouer », then the tiles
/// (saves, settings, controls, mods, captures, NAS, language, diagnostics) and the logs.  No tabs, and nothing about importing, building, sources, keys or other
/// games: none of that is reachable from here, and `ChainRunner` itself refuses to start a build in a player (see `startInner`).
/// Nothing in this folder reads `GamesFolder`, `IncomingFileRouter` or `BuildQueue`, so a player never watches a folder for games;
/// `SourceStore` holds at most the NAS its saves are sent to (`NASLink`, « NAS »), never a source of games.
struct PlayerRoot: View {
    @StateObject private var chain = ChainRunner()
    @State private var playing: GameEntry?
    @State private var playGate = DiskRoomLogic.PlayStartGate()
    @Environment(\.scenePhase) private var scenePhase
    /// The export's shader library (« Sans les shaders »): the game does not start without it.
    @StateObject private var shaderPack = PlayerShaderPack()

    var body: some View {
        PlayerHome(isPlaying: playing != nil, play: start)
            .environmentObject(chain)
            .environmentObject(shaderPack)
            .onChange(of: playing?.id) { _, id in if id != nil { chain.forgetPlayFailure() } }   // the last launch's failure is not this one's
            .onChange(of: chain.running || playing != nil) { wasBusy, busy in
                ShaderPrep.shared.setBusy(busy)
                // a session just ended (both playing == nil and chain.running == false): its save is copied and sent
                if wasBusy && !busy {
                    AutoSaveSync.syncPlayerIfEnabled(busy: false)
                }
            }
            .fullScreenCover(item: $playing) { game in
                PlayerView(title: game.name, gameID: game.id, failure: chain.playFailure) {
                    if chain.playFailure != nil {
                        playing = nil
                    } else {
                        chain.quitPlay { playing = nil }
                    }
                }
                .onAppear {
                    // same order as the app's player: the present path first, a snapshot of the save, then the boot
                    GameLayerRegistry.requestedMode = Engine.metalFXRequestedMode(word: game.flags, gameID: game.id)
                    let id = game.id
                    Task {
                        // the save is read and copied off the main thread; closed meanwhile: nothing boots
                        _ = await Task.detached(priority: .userInitiated) { Saves.snapshotAllUsers(titleID: id, origin: .auto) }.value
                        guard playing?.id == id else { return }
                        chain.play(game: game)
                    }
                }
            }
            .modifier(HeatAlert())
            .task {
                // a run the engine stopped for want of room is said at the next opening (an exported app has no « Stockage » screen)
                if let verdict = RunJournal.previousRun() ?? RunJournal.lastVerdict { DiskRoom.tellStop(verdict, openStorage: nil) }
                // the NAS the export carries becomes the save backup target, then the saves not sent yet go (after the first paint)
                NASLink.importBundledIfNeeded()
                try? await Task.sleep(nanoseconds: 5_000_000_000)
                AutoSaveSync.syncPlayerIfEnabled(busy: chain.running || playing != nil)
            }
            .onChange(of: scenePhase) { _, phase in
                if phase == .active { AutoSaveSync.syncPlayerIfEnabled(busy: chain.running || playing != nil) }
                if phase == .background { Engine.excludeBuildsFromBackup() }
            }
    }

    private func start(_ game: GameEntry) {
        guard game.built else { return }
        shaderPack.refresh()
        // an export without its shaders is never booted blind: the card on the home screen asks for the pack
        guard shaderPack.playable else { return }
        guard !ExportedGame.romfsAbsent || ExportedGame.ensureRomfsInPlace() else { return }
        guard PlayerHome.missingContainerPaths().isEmpty && !PlayerHome.requiresKeys() else { return }
        guard playGate.begin(canStart: playing == nil) else { return }
        // asked again: a pack may have been picked while the heat question waited
        DiskRoom.guardPlay(game, cancelled: { playGate.finish() }) {
            playGate.finish()
            HeatGate.shared.gate(game.name) { if shaderPack.playable { playing = game } }
        }
    }
}

/// The game an exported app carries, as the rest of the app knows a game.
extension ExportedGame {
    static var entry: GameEntry? {
        guard let tid = titleId else { return nil }
        let dir = Engine.gameDir(tid)
        let cover = FileManager.default.contents(atPath: dir.appendingPathComponent("cover.jpg").path)
            ?? FileManager.default.contents(atPath: dir.appendingPathComponent("icon.jpg").path)
        return GameEntry(id: tid, name: manifest?["name"].flatMap { $0.isEmpty ? nil : $0 } ?? tid, icon: cover,
                         built: FileManager.default.fileExists(atPath: frameworkURL.path), flags: Engine.flags(titleId: tid))
    }
}

struct PlayerHome: View {
    let isPlaying: Bool
    let play: (GameEntry) -> Void
    @EnvironmentObject private var chain: ChainRunner
    @EnvironmentObject private var shaderPack: PlayerShaderPack
    @ObservedObject private var prep = ShaderPrep.shared
    @ObservedObject private var sources = SourceStore.shared
    @State private var game = ExportedGame.entry
    @State private var panel: Panel?
    @State private var savesBusy = false
    @State private var romfsReady = !ExportedGame.romfsAbsent || ExportedGame.ensureRomfsInPlace()
    @State private var missingContainers: [String] = []
    @State private var needsKeys = false
    @State private var pickingImport = false
    @State private var importTarget: ImportTarget?
    @State private var copyingFile = false
    @State private var copyProgress = 0.0
    @State private var importError: String?
    /// The files card asked for while nothing is missing (« Diagnostic », or a check that has something to say): « Remplacer » is on its rows.
    @State private var showFiles = false
    @State private var lastSaved = ""
    @State private var copies = 0
    @State private var settingsLine = ""
    @State private var modsLine = ""
    @State private var controlsLine = ""
    @State private var capturesLine = ""
    @State private var nasLine = ""
    @State private var languageLine = AppLanguageRow.currentValue
    @State private var shareURL: URL?
    @State private var logsMessage: String?
    @State private var sharingLogs = false
    @State private var showGuide = false
    @State private var hasGuide = false
    @Environment(\.scenePhase) private var scenePhase

    enum Panel: String, Identifiable { case saves, settings, controls, mods, captures, nas, language, diagnostics; var id: String { rawValue } }
    enum ImportTarget {
        case romfs
        case container(String)
        case prodKeys
    }

    private var gameFilesReady: Bool {
        romfsReady && missingContainers.isEmpty && !needsKeys
    }

    private var canPlay: Bool {
        guard let game else { return false }
        return game.built && !chain.running && !copyingFile && DeviceCompat.canRun && shaderPack.playable && gameFilesReady
    }

    var body: some View {
        ZStack {
            Theme.ground.ignoresSafeArea()
            if let game {
                let palette = CoverPalette.forItem(name: game.name, iconData: game.icon)
                cinemaBackdrop(game: game, palette: palette)
                ScrollView {
                    VStack(spacing: 18) {
                        CoverView(name: game.name, icon: game.icon, radius: 34, initialsSize: 72)
                            .frame(width: 204, height: 204)
                            .overlay(RoundedRectangle(cornerRadius: 34, style: .continuous).strokeBorder(palette.primary.opacity(0.45), lineWidth: 1.5))
                            .shadow(color: palette.glow.opacity(0.75), radius: 28, y: 16)
                            .padding(.top, 38)
                            .accessibilityIdentifier("player-cover")

                        VStack(spacing: 8) {
                            Text(game.name)
                                .font(Theme.display(28, .bold))
                                .foregroundStyle(.white)
                                .multilineTextAlignment(.center)
                                .lineLimit(3)

                            statusPill(game: game)
                        }

                        if (ExportedGame.romfsAbsent && !romfsReady) || shaderPack.wanted {
                            beforePlayCard(palette: palette)
                        }

                        if shaderPack.wanted {
                            PlayerShaderCard(pack: shaderPack)
                        } else if let prepCard = shaderPrepProgressCard(game: game, palette: palette) {
                            prepCard
                        }

                        if ExportedGame.romfsAbsent && !romfsReady {
                            playerRomfsCard(palette: palette)
                        }
                        // also after a launch that failed: a wrong file of the game is replaced from there
                        if !missingContainers.isEmpty || needsKeys || (!ExportedGame.containers.isEmpty && (showFiles || chain.playFailure != nil)) {
                            playerReferenceFilesCard(palette: palette)
                        }

                        VStack(spacing: 8) {
                            Button { play(game) } label: {
                                Label(chain.running ? "En cours…" : "Jouer", systemImage: "play.fill")
                                    .font(Theme.display(19, .bold))
                                    .foregroundStyle(canPlay ? palette.onPrimary : Theme.dim)
                                    .frame(maxWidth: .infinity)
                                    .frame(height: 58)
                                    .background(
                                        Capsule().fill(canPlay ? palette.primary : Theme.raised)
                                    )
                                    .shadow(color: (shaderPack.playable && gameFilesReady) ? palette.glow.opacity(0.6) : .clear, radius: 16, y: 6)
                            }
                            .buttonStyle(.plain)
                            .disabled(!canPlay)
                            .accessibilityIdentifier("primary-action")

                            if let why = DeviceCompat.blockReason {
                                Text(why).font(Theme.body(13, .medium)).foregroundStyle(Theme.error).multilineTextAlignment(.center)
                            } else if !game.built {
                                Text("Le jeu n'est pas dans cette app : réexporte-le depuis iBuilderNX.")
                                    .font(Theme.body(13, .medium)).foregroundStyle(Theme.error).multilineTextAlignment(.center)
                            }
                        }

                        HStack(spacing: 10) {
                            glassTile("Sauvegardes", symbol: "clock.arrow.circlepath", line: Text(copiesLine), id: "player-saves") { panel = .saves }
                            glassTile("Réglages", symbol: "slider.horizontal.3", line: Text(settingsLine), id: "player-settings") { panel = .settings }
                            glassTile("Commandes", symbol: "gamecontroller", line: Text(controlsLine), id: "player-controls") { panel = .controls }
                        }
                        .fixedSize(horizontal: false, vertical: true)   // the three tiles as tall as the tallest
                        HStack(spacing: 10) {
                            glassTile("Mods et cheats", symbol: "puzzlepiece.extension", line: Text(modsLine), id: "player-mods") { panel = .mods }
                            glassTile("Captures", symbol: "photo.on.rectangle", line: Text(capturesLine), id: "player-captures") { panel = .captures }
                            glassTile("NAS", symbol: "externaldrive.connected.to.line.below", line: Text(nasLine), id: "player-nas") { panel = .nas }
                        }
                        .fixedSize(horizontal: false, vertical: true)
                        HStack(spacing: 10) {
                            glassTile("Langue", symbol: "globe", line: Text(languageLine), id: "player-language") { panel = .language }
                            glassTile("Diagnostic", symbol: "waveform.path.ecg", line: Text("Moteur & espace"), id: "player-diagnostics") { panel = .diagnostics }
                        }
                        .fixedSize(horizontal: false, vertical: true)

                        if hasGuide {
                            Button { showGuide = true } label: {
                                HStack(spacing: 6) {
                                    Image(systemName: "map")
                                    Text("Guide")
                                }
                                .font(Theme.body(12, .semibold))
                                .foregroundStyle(Theme.muted)
                                .padding(.horizontal, 14)
                                .padding(.vertical, 8)
                                .background(Capsule().fill(.ultraThinMaterial))
                                .overlay(Capsule().strokeBorder(Theme.line))
                            }
                            .buttonStyle(.plain)
                            .accessibilityIdentifier("player-guide")
                        }

                        Button { shareLogs(game) } label: {
                            HStack(spacing: 6) {
                                Image(systemName: "doc.text")
                                Text("Partager les logs")
                            }
                            .font(Theme.body(12, .semibold))
                            .foregroundStyle(Theme.muted)
                            .padding(.horizontal, 14)
                            .padding(.vertical, 8)
                            .background(Capsule().fill(.ultraThinMaterial))
                            .overlay(Capsule().strokeBorder(Theme.line))
                        }
                        .buttonStyle(.plain)
                        .disabled(sharingLogs)
                        .accessibilityIdentifier("player-logs")

                        if let logsMessage {
                            Text(logsMessage).font(Theme.body(12)).foregroundStyle(Theme.muted).multilineTextAlignment(.center)
                        }
                        Text("Fait avec iBuilderNX").font(Theme.body(12)).foregroundStyle(Theme.dim).padding(.top, 4)
                    }
                    .padding(.horizontal, Theme.inset)
                    .padding(.bottom, 28)
                    .frame(maxWidth: 520)
                    .frame(maxWidth: .infinity)
                }
                .scrollIndicators(.hidden)
                .environment(\.gameAccent, palette.bright)
                .environment(\.gameOnAccent, palette.onAccent)
            } else {
                Text("Cet export est incomplet : il n'annonce aucun jeu.").font(Theme.body(14)).foregroundStyle(Theme.muted)
            }
        }
        .preferredColorScheme(.dark)
        .onAppear {
            NASLink.importBundledIfNeeded()
            refresh()
            syncGamepad()
        }
        .onChange(of: sources.sources.count) { _, _ in nasLine = NASLink.playerLine() }
        .onDisappear { PlayerGamepadHelper.shared.detach() }
        .onChange(of: isPlaying) { _, _ in syncGamepad() }
        // the game's screen goes after `isPlaying` and puts back the buttons it found, which this screen had let go of: they are taken again after it
        .onReceive(NotificationCenter.default.publisher(for: OverlayGamepadMonitor.released)) { _ in syncGamepad() }
        .onChange(of: scenePhase) { _, p in if p == .active { refresh() } }
        .onChange(of: chain.running) { _, _ in refresh() }
        // a pack just imported: its shader plan (the card that precompiles what is missing) shows at once
        .onChange(of: shaderPack.wanted) { _, wanted in
            if !wanted, let g = game { prep.refreshPlan(g.id, force: true) }
        }
        .sheet(item: $panel, onDismiss: refresh) { p in
            switch p {
            case .saves: PlayerSavesSheet(game: game, busy: $savesBusy)
            case .settings: PlayerSettingsSheet(game: game)
            case .diagnostics: PlayerDiagnosticsSheet(game: game, replaceFiles: { showFiles = true }).environmentObject(chain)
            case .controls:
                if let game {
                    let palette = CoverPalette.forItem(name: game.name, iconData: game.icon)
                    ControlsSheet(name: game.name, titleId: game.id)
                        .environment(\.gameAccent, palette.bright)
                        .environment(\.gameOnAccent, palette.onAccent)
                }
            case .captures: PlayerCapturesSheet(game: game)
            case .mods:
                if let game {
                    // RomFS files and cheats are applied at each start (`apply_mods`): no rebuild, which a player cannot do
                    ModsSheet(name: game.name, titleId: game.id, built: false, onRebuild: {})
                        .environment(\.gameAccent, CoverPalette.forItem(name: game.name, iconData: game.icon).bright)
                }
            case .nas: PlayerNASSheet(game: game)
            case .language: PlayerLanguageSheet(game: game)
            }
        }
        .sheet(item: $shareURL) { url in ShareSheet(url: url) }
        .fullScreenCover(isPresented: $showGuide) {
            if let game { GameGuideViewer(titleId: game.id, name: game.name) { showGuide = false } }
        }
        .safeFileImporter(
            isPresented: $pickingImport,
            allowedContentTypes: [.data, .plainText]
        ) { result in
            let target = importTarget
            importTarget = nil
            switch result {
            case .success(let url):
                if let target { handlePickedImport(url, target: target) }
            case .failure(let err):
                let nsErr = err as NSError
                if nsErr.domain != NSCocoaErrorDomain || nsErr.code != NSUserCancelledError {
                    importError = err.localizedDescription
                }
            }
        }
    }

    private func cinemaBackdrop(game: GameEntry, palette: CoverPalette) -> some View {
        ZStack {
            CoverView(name: game.name, icon: game.icon, radius: 0, initialsSize: 96)
                .blur(radius: 48)
                .opacity(0.36)
                .ignoresSafeArea()
            LinearGradient(
                colors: [palette.glow.opacity(0.45), Theme.ground.opacity(0.88), Theme.ground],
                startPoint: .top,
                endPoint: .bottom
            )
            .ignoresSafeArea()
        }
        .allowsHitTesting(false)
    }

    private func statusPill(game: GameEntry) -> some View {
        // same source of truth as the prep card below: "ready" only once the pack is here AND nothing is left to precompile
        let ready = shaderPack.ready
        let running = ready && prep.isCurrent(game.id)
        let toPrepare = ready && !running && hasIncompletePrepPlan(game.id)
        let dotTone = (ready && !shaderPack.outdated && !running && !toPrepare) ? Theme.ok : Theme.warn
        let shaderSummary: String
        if !ready {
            shaderSummary = String(localized: "Shaders requis")
        } else if shaderPack.outdated {
            shaderSummary = String(localized: "Shaders à mettre à jour")
        } else if running {
            shaderSummary = String(localized: "Préparation des shaders en cours")
        } else if toPrepare {
            shaderSummary = String(localized: "Shaders à préparer")
        } else {
            shaderSummary = String(localized: "Shaders prêts")
        }
        return HStack(spacing: 6) {
            Circle().fill(dotTone).frame(width: 7, height: 7)
            Text(shaderSummary)
                .font(Theme.body(12, .semibold))
                .foregroundStyle(.white)
            if !lastSaved.isEmpty {
                Text("·").foregroundStyle(.white.opacity(0.45))
                Text(lastSaved)
                    .font(Theme.body(12))
                    .foregroundStyle(.white.opacity(0.78))
                    .lineLimit(1)
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 6)
        .background(Capsule().fill(.ultraThinMaterial))
        .overlay(Capsule().strokeBorder(Theme.line))
    }

    private func hasIncompletePrepPlan(_ id: String) -> Bool {
        prep.plan(id).map { $0.nothing == nil && $0.total > 0 && !prep.isComplete($0) } ?? false
    }

    private func shaderPrepProgressCard(game: GameEntry, palette: CoverPalette) -> AnyView? {
        let isRunning = prep.isCurrent(game.id)
        let plan = prep.plan(game.id)
        guard isRunning || hasIncompletePrepPlan(game.id) else { return nil }

        let frac: Double
        let countLabel: String
        if isRunning {
            frac = prep.live.fraction
            countLabel = "\(prep.live.done) / \(prep.live.total) shaders"
        } else if let p = plan {
            frac = p.total > 0 ? Double(p.prepared) / Double(p.total) : 0
            countLabel = "\(p.prepared) / \(p.total) shaders"
        } else {
            return nil
        }
        let pct = Int((max(0, min(1, frac)) * 100).rounded())

        return AnyView(
            VStack(alignment: .leading, spacing: 10) {
                HStack {
                    Image(systemName: "bolt.fill")
                        .font(.system(size: 13, weight: .bold))
                        .foregroundStyle(palette.primary)
                    Text(isRunning ? "Préparation des shaders en cours" : "Shaders à préparer")
                        .font(Theme.display(14, .bold))
                        .foregroundStyle(Theme.text)
                    Spacer()
                    Text("\(pct) %")
                        .font(.system(size: 13, weight: .bold, design: .monospaced))
                        .foregroundStyle(palette.primary)
                }
                ProgressBar(value: max(0.03, frac), height: 7, tint: palette.bright)
                HStack {
                    Text(countLabel)
                        .font(.system(size: 12, design: .monospaced))
                        .foregroundStyle(Theme.muted)
                    Spacer()
                    if isRunning {
                        Button(prep.userPaused ? "Reprendre" : "Pause") {
                            if prep.userPaused { prep.resume() } else { prep.pause() }
                        }
                        .font(Theme.display(12, .bold))
                        .foregroundStyle(palette.primary)
                        .buttonStyle(.plain)
                    } else if let p = plan {
                        Button("Préparer") {
                            prep.enqueue(game.id, name: game.name, scope: prep.defaultScope(p))
                        }
                        .font(Theme.display(12, .bold))
                        .foregroundStyle(palette.onPrimary)
                        .padding(.horizontal, 10)
                        .padding(.vertical, 5)
                        .background(Capsule().fill(palette.primary))
                        .buttonStyle(.plain)
                    }
                }
            }
            .padding(14)
            .background(
                RoundedRectangle(cornerRadius: 18, style: .continuous)
                    .fill(.ultraThinMaterial)
                    .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).strokeBorder(palette.primary.opacity(0.35), lineWidth: 1))
            )
        )
    }

    private var copiesLine: String {
        copies == 0 ? String(localized: "aucune copie") : copies == 1 ? String(localized: "1 copie") : String(localized: "\(copies) copies")
    }

    private func glassTile(_ head: LocalizedStringKey, symbol: String, line: Text, id: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            VStack(alignment: .leading, spacing: 5) {
                Image(systemName: symbol)
                    .font(.system(size: 15, weight: .semibold))
                    .foregroundStyle(Theme.text)
                Text(head)
                    .font(Theme.body(13, .semibold))
                    .foregroundStyle(Theme.text)
                    .lineLimit(1)
                    .minimumScaleFactor(0.8)
                line
                    .font(Theme.body(10))
                    .foregroundStyle(Theme.muted)
                    .lineLimit(2)
                    .multilineTextAlignment(.leading)
            }
            .padding(12)
            .frame(maxWidth: .infinity, minHeight: 86, maxHeight: .infinity, alignment: .topLeading)
            .background(
                RoundedRectangle(cornerRadius: 18, style: .continuous)
                    .fill(.ultraThinMaterial)
                    .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).fill(Theme.surface.opacity(0.55)))
                    .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).strokeBorder(Theme.line))
            )
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier(id)
    }

    private func refresh() {
        game = ExportedGame.entry
        guard let g = game else { return }
        hasGuide = GameGuide.hasContent(g.id)
        // the game makes its save folder at its first start: an empty one is no save yet
        let live = Saves.all().first { $0.id.caseInsensitiveCompare(g.id) == .orderedSame && $0.bytes > 0 }
        lastSaved = live?.date.map { String(localized: "Sauvegarde : \($0.formatted(.relative(presentation: .named)))") }
            ?? String(localized: "Aucune sauvegarde")
        copies = Saves.snapshots(for: g.id).count
        let preset = GameSettingsFile.presetDisplayName(GameSettingsFile.preset(g.id))
        let fpsVal = GameSettingsFile.effective(g.id, "fps")?.value
        let fps = (fpsVal != nil && fpsVal != "auto") ? String(localized: "\(fpsVal!) i/s") : String(localized: "fps du jeu")
        settingsLine = "\(preset) · \(fps)"
        let activeMods = Mods.list(titleId: g.id).filter(\.enabled).count
        modsLine = activeMods == 0 ? String(localized: "Aucun mod actif") : (activeMods == 1 ? String(localized: "1 mod actif") : String(localized: "\(activeMods) mods actifs"))
        controlsLine = ControlsSheet.line(titleId: g.id)
        let shots = GameCaptures.list(for: g.id).count
        capturesLine = shots == 0 ? String(localized: "aucune") : shots == 1 ? String(localized: "1 image") : String(localized: "\(shots) images")
        nasLine = NASLink.playerLine()
        languageLine = AppLanguageRow.currentValue
        // while an import runs, a container's place is empty or not accepted yet: nothing else touches it
        if !copyingFile {
            ExportedGame.undoInterruptedImports()
            Self.moveRootContainersIntoPlace()
        }
        missingContainers = Self.missingContainerPaths()
        needsKeys = Self.requiresKeys()
        shaderPack.refresh()
        romfsReady = !ExportedGame.romfsAbsent || ExportedGame.ensureRomfsInPlace()
        prep.refreshPlan(g.id, force: false)
    }

    /// Something other than a panel covers the screen (guide, share sheet, file picker, a copy in progress, the heat question): the controller buttons
    /// must not start a game or open a panel behind it.
    private var otherModalOpen: Bool {
        showGuide || shareURL != nil || pickingImport || copyingFile || HeatGate.shared.ask != nil
    }

    private func syncGamepad() {
        if isPlaying {
            PlayerGamepadHelper.shared.detach()
        } else {
            PlayerGamepadHelper.shared.attach(
                onA: { if !isPlaying, panel == nil, !otherModalOpen, canPlay, let g = game { play(g) } },
                onX: { if !isPlaying, !chain.running, panel == nil, !otherModalOpen { panel = .settings } },
                onY: { if !isPlaying, !chain.running, panel == nil, !otherModalOpen { panel = .saves } },
                onB: {
                    // « Commandes » is left with its own buttons: a layout being moved is not lost to a press of B
                    guard !isPlaying, !chain.running, !otherModalOpen, panel != .controls, !savesBusy else { return }
                    if panel != nil { panel = nil }
                    else { panel = .diagnostics }
                }
            )
        }
    }

    static func missingContainerPaths() -> [String] {
        let containers = ExportPlanInfo.containerNames(ExportedGame.manifest?["containers"] ?? "")
        guard !containers.isEmpty else { return [] }
        return containers.filter { !FileManager.default.fileExists(atPath: Engine.documents.appendingPathComponent($0).path) }
    }

    static func requiresKeys() -> Bool {
        let containers = ExportPlanInfo.containerNames(ExportedGame.manifest?["containers"] ?? "")
        guard !containers.isEmpty else { return false }
        return containers.contains(where: { !$0.lowercased().hasSuffix(".nup") }) && !Engine.keysPresent
    }

    /// Moves any required container dropped at the root of `Documents/` into `Documents/games/...`.
    private static func moveRootContainersIntoPlace() {
        let containers = ExportPlanInfo.containerNames(ExportedGame.manifest?["containers"] ?? "")
        guard !containers.isEmpty else { return }
        let fm = FileManager.default
        for rel in containers {
            let dest = Engine.documents.appendingPathComponent(rel)
            if fm.fileExists(atPath: dest.path) { continue }
            let fileName = URL(fileURLWithPath: rel).lastPathComponent
            let rootCandidate = Engine.documents.appendingPathComponent(fileName)
            if fm.fileExists(atPath: rootCandidate.path) {
                try? fm.createDirectory(at: dest.deletingLastPathComponent(), withIntermediateDirectories: true)
                _ = try? fm.moveItem(at: rootCandidate, to: dest)
            }
        }
    }

    private func playerReferenceFilesCard(palette: CoverPalette) -> some View {
        let allContainers = ExportPlanInfo.containerNames(ExportedGame.manifest?["containers"] ?? "")
        let required = !missingContainers.isEmpty || needsKeys
        // prod.keys again, after a refusal: keys too old for the game read as a wrong file
        let askKeys = needsKeys || (importError != nil && allContainers.contains { !$0.lowercased().hasSuffix(".nup") })
        return VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                Image(systemName: "folder.badge.plus")
                    .font(.system(size: 14, weight: .bold))
                    .foregroundStyle(required ? Theme.warn : Theme.muted)
                Text(required ? "Fichiers du jeu requis" : "Fichiers du jeu")
                    .font(Theme.display(15, .bold))
                    .foregroundStyle(Theme.text)
                Spacer()
                if !required && showFiles {
                    Button("Fermer") { showFiles = false; importError = nil }
                        .font(Theme.body(11, .semibold))
                        .foregroundStyle(Theme.muted)
                        .buttonStyle(.plain)
                        .disabled(copyingFile)
                }
            }

            if !allContainers.isEmpty {
                VStack(alignment: .leading, spacing: 6) {
                    ForEach(allContainers, id: \.self) { rel in
                        let present = !missingContainers.contains(rel)
                        HStack(spacing: 8) {
                            Image(systemName: present ? "checkmark.circle.fill" : "exclamationmark.circle.fill")
                                .font(.system(size: 13, weight: .semibold))
                                .foregroundStyle(present ? Theme.ok : Theme.warn)
                            Text(URL(fileURLWithPath: rel).lastPathComponent)
                                .font(Theme.body(12, .medium))
                                .foregroundStyle(Theme.text)
                                .lineLimit(1)
                                .truncationMode(.middle)
                            Spacer(minLength: 4)
                            if !present && missingContainers.count > 1 {
                                Button {
                                    importTarget = .container(rel)
                                    pickingImport = true
                                } label: {
                                    Text("Importer")
                                        .font(Theme.body(11, .semibold))
                                        .foregroundStyle(palette.onAccent)
                                        .padding(.horizontal, 10)
                                        .padding(.vertical, 5)
                                        .background(Capsule().fill(palette.bright))
                                }
                                .buttonStyle(.plain)
                                .disabled(copyingFile)
                            } else if present {
                                // the file in place stays until the one picked is accepted
                                Button {
                                    importTarget = .container(rel)
                                    pickingImport = true
                                } label: {
                                    Text("Remplacer")
                                        .font(Theme.body(11, .semibold))
                                        .foregroundStyle(Theme.muted)
                                        .padding(.horizontal, 10)
                                        .padding(.vertical, 5)
                                        .overlay(Capsule().strokeBorder(Theme.edge))
                                }
                                .buttonStyle(.plain)
                                .disabled(copyingFile || chain.running)
                            }
                        }
                    }
                }
            }

            if copyingFile {
                VStack(alignment: .leading, spacing: 6) {
                    ProgressBar(value: max(0.03, copyProgress), height: 7, tint: palette.bright)
                    Text("Import en cours… \(Int((copyProgress * 100).rounded())) %")
                        .font(Theme.body(11, .semibold))
                        .foregroundStyle(Theme.muted)
                        .monospacedDigit()
                }
            }

            if let importError {
                Text(importError)
                    .font(Theme.body(12))
                    .foregroundStyle(Theme.error)
                    .fixedSize(horizontal: false, vertical: true)
            }

            HStack(spacing: 8) {
                if missingContainers.count == 1, let nextMissing = missingContainers.first {
                    Button {
                        importTarget = .container(nextMissing)
                        pickingImport = true
                    } label: {
                        HStack(spacing: 6) {
                            Image(systemName: "doc.badge.plus").font(.system(size: 13, weight: .semibold))
                            Text("Importer le jeu…").font(Theme.body(13, .semibold))
                        }
                        .foregroundStyle(palette.onAccent)
                        .frame(maxWidth: .infinity)
                        .frame(height: 42)
                        .background(Capsule().fill(palette.bright))
                    }
                    .buttonStyle(.plain)
                    .disabled(copyingFile)
                }

                if askKeys {
                    Button {
                        importTarget = .prodKeys
                        pickingImport = true
                    } label: {
                        HStack(spacing: 6) {
                            Image(systemName: "key.fill").font(.system(size: 13, weight: .semibold))
                            Text("Importer prod.keys…").font(Theme.body(13, .semibold))
                        }
                        .foregroundStyle(Theme.text)
                        .frame(maxWidth: .infinity)
                        .frame(height: 42)
                        .background(Capsule().fill(Theme.raised))
                        .overlay(Capsule().strokeBorder(Theme.edge))
                    }
                    .buttonStyle(.plain)
                    .disabled(copyingFile)
                }
            }
        }
        .padding(14)
        .background(
            RoundedRectangle(cornerRadius: 18, style: .continuous)
                .fill(.ultraThinMaterial)
                .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).strokeBorder(required ? Theme.warn.opacity(0.45) : Theme.line, lineWidth: 1))
        )
    }

    /// « Avant de jouer »: the files a light export left in iBuilderNX's `Exports/<game>/`, each with its state, where they are and how to bring
    /// them here. The cards below hold the import buttons.
    private func beforePlayCard(palette: CoverPalette) -> some View {
        let folder = ExportedGame.companionFolder ?? ""
        let id = ExportedGame.titleId?.uppercased() ?? ""
        var steps: [(name: String, done: Bool)] = []
        if ExportedGame.romfsAbsent { steps.append(("RomFS.img", romfsReady)) }
        if ExportedGame.shadersAbsent { steps.append(("\(id).shaders.tar", !shaderPack.wanted)) }
        let whereText = String(localized: "Dans l'app Fichiers › Sur mon \(DeviceCompat.deviceWord) › iBuilderNX › Exports › \(folder). iBuilderNX les y écrit à l'export de cet IPA.")
        let howText = String(localized: "Touche « Importer » ci-dessous et choisis le fichier dans ce dossier. Depuis un autre appareil : AirDrop puis « Enregistrer dans Fichiers », et « Importer » ici.")
        return VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                Image(systemName: "list.number")
                    .font(.system(size: 14, weight: .bold))
                    .foregroundStyle(palette.bright)
                Text("Avant de jouer")
                    .font(Theme.display(15, .bold))
                    .foregroundStyle(Theme.text)
                Spacer()
                InfoHintButton(
                    title: "Avant de jouer",
                    message: whereText + "\n\n" + howText
                )
            }
            Text(steps.count > 1
                 ? "Cet IPA allégé ne contient pas ces fichiers. Importe-les une seule fois :"
                 : "Cet IPA allégé ne contient pas ce fichier. Importe-le une seule fois :")
                .font(Theme.body(12))
                .foregroundStyle(Theme.muted)
                .fixedSize(horizontal: false, vertical: true)
            ForEach(Array(steps.enumerated()), id: \.offset) { i, step in
                HStack(spacing: 8) {
                    Image(systemName: step.done ? "checkmark.circle.fill" : "\(i + 1).circle")
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(step.done ? Theme.ok : Theme.warn)
                    Text(step.name)
                        .font(.hyper(13, .semibold))
                        .foregroundStyle(Theme.text)
                    Spacer()
                    Text(step.done ? "importé" : "à importer")
                        .font(Theme.body(11, .semibold))
                        .foregroundStyle(step.done ? Theme.ok : Theme.warn)
                }
            }
            Text("Dans Fichiers › iBuilderNX › Exports › \(folder).")
                .font(Theme.body(12))
                .foregroundStyle(Theme.muted)
                .fixedSize(horizontal: false, vertical: true)
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(
            RoundedRectangle(cornerRadius: 18, style: .continuous)
                .fill(.ultraThinMaterial)
                .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).strokeBorder(palette.bright.opacity(0.45), lineWidth: 1))
        )
        .accessibilityIdentifier("player-before-play")
    }

    private func playerRomfsCard(palette: CoverPalette) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                Image(systemName: "externaldrive.badge.plus")
                    .font(.system(size: 14, weight: .bold))
                    .foregroundStyle(Theme.warn)
                Text("RomFS.img requis")
                    .font(Theme.display(15, .bold))
                    .foregroundStyle(Theme.text)
                Spacer()
                if ExportedGame.omittedRomfsBytes > 0 {
                    Text(byteText(ExportedGame.omittedRomfsBytes))
                        .font(Theme.body(11, .semibold))
                        .foregroundStyle(Theme.muted)
                }
            }
            if copyingFile {
                ProgressBar(value: max(0.03, copyProgress), height: 7, tint: palette.bright)
            } else if importError == nil, ExportedGame.romfsOutdated {
                Text(ExportedGame.romfsOutdatedText)
                    .font(Theme.body(12))
                    .foregroundStyle(Theme.muted)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if let importError {
                Text(importError)
                    .font(Theme.body(12))
                    .foregroundStyle(Theme.error)
                    .fixedSize(horizontal: false, vertical: true)
            }
            Button {
                importTarget = .romfs
                pickingImport = true
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: "doc.badge.plus").font(.system(size: 13, weight: .semibold))
                    Text("Importer RomFS.img…").font(Theme.body(13, .semibold))
                }
                .foregroundStyle(palette.onAccent)
                .frame(maxWidth: .infinity)
                .frame(height: 42)
                .background(Capsule().fill(palette.bright))
                .opacity(copyingFile ? 0.45 : 1)
            }
            .buttonStyle(.plain)
            .disabled(copyingFile)
        }
        .padding(14)
        .background(
            RoundedRectangle(cornerRadius: 18, style: .continuous)
                .fill(.ultraThinMaterial)
                .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).strokeBorder(Theme.warn.opacity(0.45), lineWidth: 1))
        )
    }

    private func handlePickedImport(_ url: URL, target: ImportTarget) {
        importError = nil
        var target = target
        let dest: URL
        switch target {
        case .romfs:
            if url.pathExtension.lowercased() != "img" {
                importError = String(localized: "Fichier invalide : sélectionne le fichier RomFS.img (.img).")
                return
            }
            dest = Engine.documents.appendingPathComponent("extract/RomFS.img")
        case .container(let rel):
            // a missing row's button also takes the file named for another missing one there; « Remplacer » stays on its own row. Which file it is, `importContainer` checks
            let matchedRel = !missingContainers.contains(rel) ? rel : missingContainers.first(where: {
                URL(fileURLWithPath: $0).lastPathComponent.caseInsensitiveCompare(url.lastPathComponent) == .orderedSame
            }) ?? rel
            target = .container(matchedRel)
            let expectedExt = URL(fileURLWithPath: matchedRel).pathExtension.lowercased()
            if !expectedExt.isEmpty && url.pathExtension.lowercased() != expectedExt {
                importError = String(localized: "Extension attendue : .\(expectedExt).")
                return
            }
            dest = Engine.documents.appendingPathComponent(matchedRel)
        case .prodKeys:
            dest = Engine.keysURL
        }
        copyingFile = true
        copyProgress = 0
        let scoped = url.startAccessingSecurityScopedResource()
        let job = LongJob("player-import")
        let wanted = target
        Task.detached(priority: .userInitiated) {
            defer { if scoped { url.stopAccessingSecurityScopedResource() } }
            let errorMessage: String?
            var note: String?
            do {
                var coordErr: NSError?
                var innerErr: Error?
                NSFileCoordinator().coordinate(readingItemAt: url, options: [], error: &coordErr) { readURL in
                    do {
                        switch wanted {
                        case .romfs:
                            guard ExportedGame.isValidFullRomfs(readURL) else {
                                throw NSError(domain: "ExportImport", code: 1, userInfo: [NSLocalizedDescriptionKey: String(localized: "Ce fichier n'est pas une image RomFS.img valide (DMROMFS1).")])
                            }
                            guard ExportedGame.isThisRomfs(readURL) else {
                                throw NSError(domain: "ExportImport", code: 3, userInfo: [NSLocalizedDescriptionKey: ExportedGame.romfsOutdatedText])
                            }
                            // the image of an earlier export plays no more: its room (as much again) is for this one
                            if ExportedGame.romfsOutdated { try? FileManager.default.removeItem(at: dest) }
                            _ = try GameImport.place(src: readURL, dest: dest, expected: 0, cancel: CancelFlag()) { done, total in
                                let frac = total > 0 ? min(1, Double(done) / Double(total)) : 0
                                Task { @MainActor in self.copyProgress = frac }
                            }
                            try? FileManager.default.removeItem(at: Engine.documents.appendingPathComponent("extract/RomFS.img.src"))
                        case .prodKeys:
                            defer {
                                if TempSweepLogic.isInTemp(readURL) { try? FileManager.default.removeItem(at: readURL) }
                            }
                            let attrs = try FileManager.default.attributesOfItem(atPath: readURL.path)
                            let sz = (attrs[.size] as? NSNumber)?.int64Value ?? 0
                            guard sz > 0 && sz <= 262_144,
                                  let text = try? String(contentsOf: readURL, encoding: .utf8),
                                  text.contains("master_key") else {
                                throw NSError(domain: "ExportImport", code: 2, userInfo: [NSLocalizedDescriptionKey: String(localized: "Ce fichier ne ressemble pas à un prod.keys valide.")])
                            }
                            // validated by the engine before it replaces the current prod.keys: a refused file leaves the old one and its keys
                            try Engine.installProdKeys(Data(contentsOf: readURL), reason: "player")
                            Task { @MainActor in self.copyProgress = 1 }
                            // the files taken without keys are checked now
                            note = ExportedGame.recheckContainers()
                        case .container:
                            guard case .container(let rel) = wanted else { break }
                            try ExportedGame.importContainer(readURL, as: rel) { done, total in
                                let frac = total > 0 ? min(1, Double(done) / Double(total)) : 0
                                Task { @MainActor in self.copyProgress = frac }
                            }
                        }
                    } catch {
                        innerErr = error
                    }
                }
                if let err = innerErr ?? coordErr { throw err }
                errorMessage = nil
            } catch {
                errorMessage = error.localizedDescription
            }
            let said = note
            await MainActor.run {
                job.end()
                self.copyingFile = false
                if let errorMessage {
                    self.importError = errorMessage
                } else {
                    self.copyProgress = 1
                    if let said { self.importError = said; self.showFiles = true }
                    self.refresh()
                }
            }
        }
    }

    /// An export that references the game's files (or DirectArchive DLCs) needs its containers in Documents, and `prod.keys`
    /// for a `.nsp`/`.xci`: said here, before a « Jouer » that could not read its game.
    static func missingGameFiles() -> String? {
        let containers = ExportPlanInfo.containerNames(ExportedGame.manifest?["containers"] ?? "")
        guard !containers.isEmpty else { return nil }
        let gone = containers.filter { !FileManager.default.fileExists(atPath: Engine.documents.appendingPathComponent($0).path) }
        if !gone.isEmpty {
            return String(localized: "Les fichiers du jeu ne sont pas dans cet export : importe \(gone.joined(separator: ", ")) avec le bouton d'import de cette app.")
        }
        if containers.contains(where: { !$0.lowercased().hasSuffix(".nup") }), !Engine.keysPresent {
            return String(localized: "prod.keys manque dans les Documents de cette app : le jeu ne peut pas être lu sans.")
        }
        return nil
    }

    private func shareLogs(_ game: GameEntry) {
        guard !sharingLogs else { return }
        sharingLogs = true
        let name = game.name
        Task {
            // every log is read, scrubbed and zipped: seconds, off the main thread
            let url = await Task.detached(priority: .userInitiated) { PlayerLogs.zip(name: name) }.value
            sharingLogs = false
            if let url { shareURL = url; logsMessage = nil } else { logsMessage = String(localized: "Il n'y a pas encore de log.") }
        }
    }
}

/// The last ten minutes of every log, as one zip the share sheet can take out (the same files the game sheet packs).
enum PlayerLogs {
    static func zip(name: String) -> URL? { DiagnosticLogs.zip(name: name) }   // scrubbed (LogRedactor)
}

@MainActor
private final class PlayerGamepadHelper {
    static let shared = PlayerGamepadHelper()

    private var connectObserver: NSObjectProtocol?
    #if canImport(GameController)
    private var wiredControllers: [ObjectIdentifier: GCController] = [:]
    #endif
    private var onA: (() -> Void)?
    private var onX: (() -> Void)?
    private var onY: (() -> Void)?
    private var onB: (() -> Void)?

    func attach(
        onA: @escaping () -> Void,
        onX: @escaping () -> Void,
        onY: @escaping () -> Void,
        onB: @escaping () -> Void
    ) {
        self.onA = onA
        self.onX = onX
        self.onY = onY
        self.onB = onB
        #if canImport(GameController)
        for controller in GCController.controllers() {
            wire(controller)
        }
        if connectObserver == nil {
            connectObserver = NotificationCenter.default.addObserver(
                forName: .GCControllerDidConnect,
                object: nil,
                queue: .main
            ) { [weak self] note in
                guard let controller = note.object as? GCController else { return }
                Task { @MainActor in self?.wire(controller) }
            }
        }
        #endif
    }

    func detach() {
        onA = nil
        onX = nil
        onY = nil
        onB = nil
        if let connectObserver {
            NotificationCenter.default.removeObserver(connectObserver)
            self.connectObserver = nil
        }
        #if canImport(GameController)
        for controller in wiredControllers.values {
            guard let pad = controller.extendedGamepad else { continue }
            pad.buttonA.pressedChangedHandler = nil
            pad.buttonX.pressedChangedHandler = nil
            pad.buttonY.pressedChangedHandler = nil
            pad.buttonB.pressedChangedHandler = nil
        }
        wiredControllers.removeAll()
        #endif
    }

    #if canImport(GameController)
    private func wire(_ controller: GCController) {
        guard let pad = controller.extendedGamepad else { return }
        wiredControllers[ObjectIdentifier(controller)] = controller
        pad.buttonA.pressedChangedHandler = { [weak self] _, _, pressed in
            guard pressed else { return }
            Task { @MainActor in self?.onA?() }
        }
        pad.buttonX.pressedChangedHandler = { [weak self] _, _, pressed in
            guard pressed else { return }
            Task { @MainActor in self?.onX?() }
        }
        pad.buttonY.pressedChangedHandler = { [weak self] _, _, pressed in
            guard pressed else { return }
            Task { @MainActor in self?.onY?() }
        }
        pad.buttonB.pressedChangedHandler = { [weak self] _, _, pressed in
            guard pressed else { return }
            Task { @MainActor in self?.onB?() }
        }
    }
    #endif
}
