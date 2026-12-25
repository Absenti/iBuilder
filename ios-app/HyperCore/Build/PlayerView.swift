import SwiftUI
import MetalKit
import UniformTypeIdentifiers

/// The game's surface.  It is a `CAMetalLayer` the engine draws into, handed over before the boot
/// (`ibuilder_set_game_layer`); the layer is CFRetained for the whole session, as the host keeps the
/// pointer.
struct GameView: UIViewRepresentable {
    final class Coordinator {
        var view: MTKView?
    }

    func makeCoordinator() -> Coordinator { Coordinator() }

    /// The layer is *not* handed to the engine here: at this point SwiftUI has not laid the view out
    /// and the boot may not have started.  `GameMetalView` registers it once it is on screen, and
    /// `ChainRunner.play()` waits for that registration before booting.
    func makeUIView(context: Context) -> MTKView {
        let view = Self.makeMetalView()
        context.coordinator.view = view
        return view
    }

    /// The configured surface.  `External/GameScreen.swift` builds it too and puts it where the player is: under the touch
    /// pad on this screen, or on an external display's window.
    static func makeMetalView() -> GameMetalView {
        let view = GameMetalView(frame: .zero, device: MTLCreateSystemDefaultDevice())
        view.colorPixelFormat = .bgra8Unorm
        // A1 writes the scaler's output into a private `mfxOutTex` and draws it 1:1 into the drawable,
        // so the drawable is only a render target and stays framebuffer-only (cheaper, and nothing can
        // sample the frame behind the engine's back).  Only A2, where the scaler writes the drawable
        // itself, needs it readable.  GameMetalView.notify() re-applies this on every layout.
        view.framebufferOnly = GameLayerRegistry.effectiveFramebufferOnly
        view.isPaused = true
        view.enableSetNeedsDisplay = false
        view.preferredFramesPerSecond = DynamicScaleGovernor.nominalFpsCap()
        return view
    }

    func updateUIView(_ uiView: MTKView, context: Context) {}
}

/// Full-screen player.  Shown when a built framework is being played; the UI stays out of the way
/// and a single tap brings the controls back.  The GPU cost and the thermal state of the run are
/// printed on top of the game — the numbers the accelerator decisions are judged on — and written to
/// `Documents/.diag/perf.jsonl` by `PerfMeter`.
struct PlayerView: View {
    let title: String
    /// the game's id: the player's `DM_EXTERNAL_DISPLAY` choice (TV or mirror) is read from its settings.tsv
    var gameID: String?
    /// Why the chain's run ended without a game (`ChainRunner.playFailure`): the boot overlay shows it, with a way out.
    var failure: String? = nil
    let onQuit: () -> Void
    @State private var controls = false
    @State private var hasFailure = false
    @State private var askQuit = false
    @State private var quitting = false
    @State private var amiiboSheet = false
    /// the app's ⚙︎ (in place of the engine's gear, always off: `ChainRunner.bootNow`): the game's settings, « Appliquer et relancer », « Quitter »
    @State private var settingsSheet = false
    @State private var activeAmiibo: String? = nil
    @State private var amiiboStatus: String? = nil
    @State private var pickingAmiibo = false
    @State private var savedAmiibos: [URL] = []
    @State private var captureToast: String? = nil
    @State private var toastSymbol = "camera.fill"
    /// The engine's heat gear at the last look (`HeatGearLogic`): a change of it is one short notice.
    @State private var heatGear: Int?
    private let heatLook = Timer.publish(every: 2, on: .main, in: .common).autoconnect()
    /// The guide overlay (« Guide et carte ») is up over the game.
    @State private var guideOpen = false
    /// Unified on-screen counter (`Off | FPS | HUD`).
    @State private var counterMode: ScreenCounterMode = .fps
    @StateObject private var screen = GameScreenModel()
    @StateObject private var gamepad = OverlayGamepadMonitor()
    @State private var savingCheckpoint = false
    @State private var a11yPrefs = AccessibilityCard.loadPrefs()

    private var canOfferApplyAndQuit: Bool {
        !ExportedGame.isPlayer && failure == nil && !(gameID ?? "").isEmpty
    }

    /// Beside the menu button (the app's ⚙︎, where the engine's gear was), never over it.
    private func barButtonShift(_ geo: GeometryProxy) -> CGSize {
        let i = geo.safeAreaInsets
        let shift = TouchLayoutLogic.barButtonShift(.init(size: CGSize(width: geo.size.width + i.leading + i.trailing, height: geo.size.height + i.top + i.bottom),
                                                          insets: .init(top: i.top, left: i.leading, bottom: i.bottom, right: i.trailing)),
                                                    onTV: screen.onDisplay)
        // held upright the top centre is the ⚙︎'s: the bar's button goes right beside it
        return shift == .zero ? CGSize(width: Self.gearSize / 2 + 8 + TouchLayoutLogic.barButton.width / 2, height: 0) : shift
    }

    /// The app's ⚙︎ at the top centre, the size of the engine's gear it replaces.
    static let gearSize: CGFloat = 36

    private var overlayAnimation: Animation? {
        a11yPrefs.reduceOverlayMotion ? nil : .snappy(duration: 0.2)
    }

    var body: some View {
        ZStack {
            // the game's surface with the engine's touch gamepad over it and the way to an external display (External/GameScreen.swift)
            GameScreen(model: screen, gameID: gameID) {
                quitting = true
                onQuit()
            }.ignoresSafeArea()
            BootOverlay(onDisplay: screen.onDisplay, failure: failure, onClose: onQuit)   // « Préparation du jeu »: until the host presents its first picture
            if counterMode == .fps {
                FpsCounterPill()
            } else if counterMode == .hud {
                PerfHudPill()
            }

            if failure == nil && !quitting && screen.onDisplay {
                VStack {
                    HStack {
                        Button {
                            refreshAmiiboState()
                            amiiboSheet = true
                        } label: {
                            HStack(spacing: 4) {
                                Image(systemName: "wave.3.right.circle.fill")
                                if let activeAmiibo {
                                    Text(activeAmiibo)
                                        .lineLimit(1)
                                }
                            }
                            .font(.hyper(11, .semibold))
                            .foregroundStyle(activeAmiibo != nil ? Theme.accent : Theme.text.opacity(0.85))
                            .padding(.horizontal, 10)
                            .padding(.vertical, 6)
                            .background(.ultraThinMaterial, in: Capsule())
                        }
                        .accessibilityIdentifier("player-amiibo-btn")
                        .padding(.top, counterMode == .hud ? 48 : (counterMode == .fps ? 36 : 12))
                        .padding(.leading, 12)
                        Spacer()
                    }
                    Spacer()
                }
            }

            if !controls && failure == nil && !quitting && !guideOpen {
                GeometryReader { geo in
                    VStack {
                        HStack {
                            Spacer()
                            Button {
                                settingsSheet = true
                            } label: {
                                Image(systemName: "gearshape.fill")
                                    .font(.system(size: 15, weight: .semibold))
                                    .foregroundStyle(Theme.text.opacity(0.9))
                                    .frame(width: Self.gearSize, height: Self.gearSize)
                                    .background(.ultraThinMaterial, in: Circle())
                                    .overlay(Circle().strokeBorder(Theme.line))
                                    .opacity(0.62)
                                    .contentShape(Circle())
                            }
                            .buttonStyle(.plain)
                            .accessibilityLabel(Text("Réglages du jeu"))
                            .accessibilityIdentifier("player-settings-gear")
                            .padding(.top, max(6, geo.safeAreaInsets.top))
                            Spacer()
                        }
                        Spacer()
                    }
                    .ignoresSafeArea()
                }
                GeometryReader { geo in
                    VStack {
                        HStack {
                            Spacer()
                            Button {
                                refreshAmiiboState()
                                withAnimation(overlayAnimation) { controls = true }
                                gamepad.state.isOpen = true
                            } label: {
                                Image(systemName: "slider.horizontal.3")
                                    .font(.system(size: 12, weight: .bold))
                                    .foregroundStyle(Theme.text.opacity(0.9))
                                    .frame(width: TouchLayoutLogic.barButton.width, height: TouchLayoutLogic.barButton.height)
                                    .background(.ultraThinMaterial, in: Capsule())
                                    .overlay(Capsule().strokeBorder(Theme.line))
                                    .opacity(0.62)
                            }
                            .buttonStyle(.plain)
                            .accessibilityIdentifier("player-drawer-trigger")
                            .padding(.top, max(6, geo.safeAreaInsets.top) + (Self.gearSize - TouchLayoutLogic.barButton.height) / 2)
                            .offset(barButtonShift(geo))
                            Spacer()
                        }
                        Spacer()
                    }
                    .ignoresSafeArea()
                }
            }

            if controls {
                GeometryReader { geo in
                    PlayerGameBarOverlay(
                        title: title,
                        gameID: gameID,
                        size: geo.size,
                        safeInsets: geo.safeAreaInsets,
                        activeAmiibo: activeAmiibo,
                        savingCheckpoint: savingCheckpoint,
                        showApplyAndQuit: canOfferApplyAndQuit,
                        reduceMotion: a11yPrefs.reduceOverlayMotion,
                        counterMode: $counterMode,
                        gamepad: gamepad,
                        onClose: {
                            withAnimation(overlayAnimation) { controls = false }
                            gamepad.state.isOpen = false
                        },
                        onOpenAmiibo: {
                            refreshAmiiboState()
                            amiiboSheet = true
                        },
                        onCapture: {
                            captureScreenshot()
                        },
                        onSaveCheckpoint: {
                            takeSaveCheckpoint()
                        },
                        onApplyAndQuit: {
                            applyAndQuitForRelaunch()
                        },
                        onGuide: {
                            openGuide()
                        },
                        onQuit: {
                            askQuit = true
                        }
                    )
                    .ignoresSafeArea()
                    .transition(.opacity.combined(with: .move(edge: .top)))
                }
            }
            if let captureToast {
                VStack {
                    Label(captureToast, systemImage: toastSymbol)
                        .font(.hyper(12, .semibold))
                        .foregroundStyle(Theme.text)
                        .padding(.horizontal, 12)
                        .padding(.vertical, 7)
                        .background(.ultraThinMaterial, in: Capsule())
                        .overlay(Capsule().strokeBorder(Theme.line))
                        .padding(.horizontal, 12)
                        .padding(.top, 14)
                    Spacer()
                }
                .allowsHitTesting(false)
                .transition(.opacity)
            }
            if guideOpen, let tid = gameID {
                // above everything but the quit curtain: opaque to touches, so nothing reaches the game's pad or this screen's tap
                GameGuideViewer(titleId: tid, name: title) { closeGuide() }
                    .transition(.opacity)
                    .zIndex(10)
            }
            if quitting { QuitCurtain() }
        }
        // No `.contentShape(Rectangle())` here: this stack is laid out inside the safe area and a content shape also bounds what its children
        // receive, so the game's pad lost every touch beside the notch (59 points on each side of an iPhone 14 Pro Max held sideways) and over
        // the home bar, where a player may move the controls. `GameScreen` covers the whole screen and takes the tap below by itself.
        // With the pad up, its gear has « Quit game » and a tap in the game is a button press: this gesture is switched off (`.subviews`),
        // not just ignored, because a recognised tap would cancel the touches the pad's own buttons are tracking.
        .gesture(TapGesture().onEnded {
            guard failure == nil && !quitting else { return }
            withAnimation(overlayAnimation) { controls.toggle() }
            gamepad.state.isOpen = controls
            if controls { refreshAmiiboState() }
        }, including: (screen.padUp || guideOpen || failure != nil || quitting) ? .subviews : .all)
        .onChange(of: controls) { _, open in
            if gamepad.state.isOpen != open {
                gamepad.state.isOpen = open
            }
        }
        .onChange(of: failure) { _, err in
            hasFailure = (err != nil)
            if err != nil {
                controls = false
                gamepad.state.isOpen = false
            }
        }
        .onReceive(NotificationCenter.default.publisher(for: .hyperCoreAccessibilityPrefsChanged)) { _ in
            a11yPrefs = AccessibilityCard.loadPrefs()
        }
        // shaders the game makes itself could not be translated beside it: its next start has them ready
        .onReceive(NotificationCenter.default.publisher(for: ShaderBridge.shadersWaitNotification)) { _ in
            showToast(String(localized: "Des textes ou des images manquent : quitte le jeu et relance-le, ils seront prêts."), symbol: "text.below.photo", seconds: 8)
        }
        // the gear's « Afficher les fps » changes it too
        .onReceive(NotificationCenter.default.publisher(for: .hyperCoreCounterModeChanged)) { _ in
            counterMode = InGameLiveBridge.currentCounterMode(gameID: gameID)
        }
        .onAppear {
            hasFailure = (failure != nil)
            a11yPrefs = AccessibilityCard.loadPrefs()
            counterMode = InGameLiveBridge.currentCounterMode(gameID: gameID)
            gamepad.state.isOpen = controls
            gamepad.accessibilityPrefsProvider = { AccessibilityCard.loadPrefs() }
            // never behind the guide viewer, the Amiibo sheet or the « Quitter » question (this screen's, or the gear's)
            gamepad.canOpenOverlay = { !hasFailure && !quitting && !guideOpen && !amiiboSheet && !settingsSheet && !askQuit && GameScreenController.current?.asksToQuit != true }
            gamepad.capabilitiesProvider = { [gameID] in
                OverlayGamepadCapabilities(
                    hasLowLatency: InGameLiveBridge.isLowLatencySupported,
                    hasHeatGears: InGameLiveBridge.isHeatGearsSupported,
                    hasSharpness: InGameLiveBridge.isSharpnessSupported,
                    hasLiveShaders: ExportedGame.translates,
                    hasPadLayouts: !InGameLiveBridge.offeredPadLayouts().isEmpty,
                    hasGameID: !(gameID ?? "").isEmpty,
                    presetCount: 4,
                    showApplyAndQuit: !ExportedGame.isPlayer && !hasFailure && !(gameID ?? "").isEmpty
                )
            }
            gamepad.onAction = { action in
                if case .setOpen(let open) = action {
                    if open && gamepad.canOpenOverlay?() == false {
                        gamepad.state.isOpen = false
                        return
                    }
                    withAnimation(overlayAnimation) { controls = open }
                    if open { refreshAmiiboState() }
                } else {
                    NotificationCenter.default.post(name: .hyperCoreOverlayGamepadAction, object: action)
                }
            }
            gamepad.start()
        }
        .onDisappear {
            gamepad.stop()
        }
        .sheet(isPresented: $amiiboSheet) { amiiboSheetBody }
        .sheet(isPresented: $settingsSheet) {
            InGameSettingsSheet(
                title: title,
                gameID: gameID,
                canApplyAndRestart: canOfferApplyAndQuit,
                onApplyAndRestart: {
                    // after the sheet is gone: the quit's curtain and the host's teardown are not under a sheet being dismissed
                    DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) { applyAndQuitForRelaunch() }
                },
                onQuit: {
                    DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) { askQuit = true }
                })
        }
        // the TV cover's ⚙︎ (External/GameScreen.swift)
        .onReceive(NotificationCenter.default.publisher(for: .openInGameSettings)) { _ in
            guard failure == nil, !quitting, !guideOpen else { return }
            withAnimation(overlayAnimation) { controls = false }
            settingsSheet = true
        }
        .onReceive(NotificationCenter.default.publisher(for: Notification.Name("GameAppAmiiboRequested"))) { _ in
            refreshAmiiboState()
            amiiboSheet = true
        }
        .onReceive(heatLook) { _ in lookAtHeat() }
        .onReceive(NotificationCenter.default.publisher(for: Notification.Name("GameAppHudToggleRequested"))) { _ in
            let next: ScreenCounterMode = (counterMode == .hud) ? .off : .hud
            counterMode = next
            InGameLiveBridge.setCounterMode(next, gameID: gameID)
        }
        .alert(Engine.quitAlertTitle, isPresented: $askQuit) {
            Button("Quitter", role: .destructive) {
                quitting = true
                onQuit()
            }
            Button("Continuer à jouer", role: .cancel) {}
        } message: {
            Text(Engine.quitAlertMessage)
        }
        .statusBarHidden()
        .persistentSystemOverlays(.hidden)
        .defersSystemGestures(on: .all)   // as the engine's own screen (front_ios.m): a control near an edge is played, not taken for a swipe out of the game
    }

    private func openGuide() {
        guard gameID != nil else { return }
        withAnimation(overlayAnimation) {
            controls = false
            guideOpen = true
        }
        gamepad.state.isOpen = false
        GameScreenController.current?.setGuideUp(true)
    }

    private func closeGuide() {
        withAnimation(.easeOut(duration: 0.18)) { guideOpen = false }
        GameScreenController.current?.setGuideUp(false)
    }

    private func refreshAmiiboState() {
        activeAmiibo = AmiiboBridge.activeName()
        savedAmiibos = AmiiboBridge.savedTags()
    }

    private func captureScreenshot() {
        guard let tid = gameID, !tid.isEmpty else { return }
        // The game's picture alone (GameScreenController.capturePicture): on the TV when it plays there, never the HUD, the pad or this drawer,
        // so nothing has to be hidden first.
        DispatchQueue.main.async {
            let img = GameScreenController.current?.capturePicture()
            if img == nil { RunJournal.app("capture : pas d'image du jeu (écran du jeu absent)") }
            guard let img, GameCaptures.save(img, for: tid) != nil else {
                showToast(String(localized: "La capture n'a pas pu être enregistrée."), symbol: "exclamationmark.triangle.fill")
                return
            }
            showToast(String(localized: "Capture enregistrée"))
        }
    }

    private func lookAtHeat() {
        guard !quitting, ibuilder_host_torn_down() == 0, let gear = InGameLiveBridge.heatGear() else { return }
        let notice = HeatGearLogic.notice(from: heatGear, to: gear, hot: ProcessInfo.processInfo.thermalState.rawValue >= ProcessInfo.ThermalState.serious.rawValue)
        heatGear = gear
        guard let notice else { return }
        let text: String
        switch notice {
        case .lighterPicture: text = String(localized: "Ça chauffe : image allégée, le temps de refroidir")
        case .rateHeld: text = String(localized: "Ça chauffe : images par seconde limitées")
        case .rateBack: text = String(localized: "Ça refroidit : images par seconde normales")
        case .normal: text = String(localized: "Refroidi : image normale")
        }
        showToast(text, symbol: notice == .lighterPicture || notice == .rateHeld ? "thermometer.high" : "thermometer.medium")
    }

    private func showToast(_ text: String, symbol: String = "camera.fill", seconds: Double = 2.4) {
        withAnimation(.easeInOut(duration: 0.18)) {
            toastSymbol = symbol
            captureToast = text
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + seconds) {
            withAnimation(.easeOut(duration: 0.25)) {
                if captureToast == text { captureToast = nil }
            }
        }
    }

    private func takeSaveCheckpoint() {
        guard let tid = gameID, !tid.isEmpty, !savingCheckpoint else { return }
        savingCheckpoint = true
        let thumbData: Data? = GameScreenController.current?.capturePicture().flatMap { LiveSaveCopy.encodeThumbnail($0) }
        Task.detached(priority: .userInitiated) {
            let result = LiveSaveCopy.snapshot(titleID: tid, thumbnailJPEG: thumbData)
            await MainActor.run {
                self.savingCheckpoint = false
                self.showToast(result.message)
            }
        }
    }

    private func applyAndQuitForRelaunch() {
        guard !quitting, !ExportedGame.isPlayer, failure == nil else { return }
        quitting = true
        // as Engine.quitGame: the game screen's lifecycle events stop telling the host anything, its save flush and graceful quit below must not meet a background's
        // save_sync_flush (nor a gamepad pause or a graphics suspend)
        GameLifecycle.quitInProgress = true
        let tid = gameID
        let docs = Engine.documents
        Task.detached(priority: .userInitiated) {
            LiveSaveCopy.flushHostSaves(timeoutMs: 5_000)
            if let tid, !tid.isEmpty {
                // a collection's game (Sunshine) comes back as itself, not as the collection's menu: the boot consumed its `program.bin`
                let program = RunJournal.markerProgram((try? String(contentsOf: RunJournal.marker, encoding: .utf8)) ?? "")
                if program > 0 { ProgramSwitch.writeRequest(index: program, owner: tid, documentsDir: docs) }
                _ = RelaunchGuardStore.arm(titleID: tid, reason: "reglages", documentsDir: docs)
                RunJournal.app("appliquer et quitter : marqueur de relance posé pour \(tid)")
            }
            await MainActor.run {
                // the relaunch marker is read at the next launch: this Quit keeps closing the app, whatever « Fermer l'app en quittant un jeu » says
                Engine.quitGameGracefully()
            }
        }
    }

    private func applyAmiiboOutcome(_ outcome: AmiiboScanOutcome) {
        refreshAmiiboState()
        switch outcome {
        case .scanned(let name):
            amiiboStatus = String(localized: "Amiibo détecté : \(name)")
        case .invalidDump:
            amiiboStatus = String(localized: "Fichier invalide : un dump Amiibo NTAG215 brut (.bin, 520–4096 octets) est requis.")
        case .readerBusy:
            amiiboStatus = String(localized: "Un Amiibo est déjà sur le lecteur : retire-le d'abord ou remplace-le.")
        case .hostUnavailable:
            amiiboStatus = String(localized: "Le lecteur Amiibo n'est disponible qu'en cours de partie.")
        case .ioFailed(let msg):
            amiiboStatus = msg
        }
    }

    private var amiiboSheetBody: some View {
        NavigationStack {
            List {
                Section("Lecteur NFC virtuel") {
                    if let active = activeAmiibo {
                        HStack {
                            Label(active, systemImage: "checkmark.circle.fill")
                                .foregroundStyle(Theme.accent)
                            Spacer()
                            Button("Retirer du lecteur", role: .destructive) {
                                AmiiboBridge.remove()
                                amiiboStatus = String(localized: "Amiibo retiré du lecteur.")
                                refreshAmiiboState()
                            }
                        }
                    } else {
                        Text("Aucun Amiibo posé sur le lecteur.")
                            .foregroundStyle(Theme.dim)
                    }
                    if let status = amiiboStatus {
                        Text(status)
                            .font(.hyper(12))
                            .foregroundStyle(Theme.muted)
                    }
                }
                Section {
                    Button {
                        pickingAmiibo = true
                    } label: {
                        Label("Importer un fichier Amiibo (.bin)", systemImage: "square.and.arrow.down")
                    }
                    Button {
                        savedAmiibos = AmiiboBridge.scanLocalFolder()
                        amiiboStatus = savedAmiibos.isEmpty
                            ? String(localized: "Aucun fichier .bin dans Documents/amiibo.")
                            : String(localized: "\(savedAmiibos.count) Amiibo(s) trouvé(s).")
                    } label: {
                        Label("Scanner le dossier local", systemImage: "arrow.clockwise")
                    }
                    // an exported game's folder is not shown in Fichiers (`UIFileSharingEnabled` leaves its Info.plist)
                    if !ExportedGame.isPlayer {
                        Button {
                            AmiiboBridge.openInFiles()
                        } label: {
                            Label("Ouvrir le dossier dans Fichiers", systemImage: "folder")
                        }
                    }
                }
                if !savedAmiibos.isEmpty {
                    Section("Amiibo enregistrés") {
                        ForEach(savedAmiibos, id: \.path) { url in
                            Button {
                                if activeAmiibo != nil { AmiiboBridge.remove() }
                                applyAmiiboOutcome(AmiiboBridge.scan(path: url.path))
                            } label: {
                                HStack {
                                    Text(url.deletingPathExtension().lastPathComponent)
                                        .foregroundStyle(Theme.text)
                                    Spacer()
                                    Text("Scanner")
                                        .font(.hyper(12, .semibold))
                                        .foregroundStyle(Theme.accent)
                                }
                            }
                        }
                        .onDelete { offsets in
                            for idx in offsets {
                                AmiiboBridge.deleteSaved(url: savedAmiibos[idx])
                            }
                            refreshAmiiboState()
                        }
                    }
                    .listRowBackground(Theme.surface)
                }
            }
            .scrollContentBackground(.hidden)
            .background(Theme.sheet.ignoresSafeArea())
            .preferredColorScheme(.dark)
            .navigationTitle("Amiibo")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Fermer") { amiiboSheet = false }
                }
            }
            .onAppear { refreshAmiiboState() }
            .safeFileImporter(isPresented: $pickingAmiibo, allowedContentTypes: [.data], allowsMultipleSelection: false) { result in
                guard case .success(let urls) = result, let url = urls.first else { return }
                let name = url.deletingPathExtension().lastPathComponent
                Task { @MainActor in
                    // the file may have to come down from iCloud Drive: read off the main thread, then written and put on the reader here
                    switch await AmiiboBridge.readTagAsync(from: url) {
                    case .success(let data): applyAmiiboOutcome(AmiiboBridge.importAndScan(data: data, suggestedName: name, replaceActive: true))
                    case .failure(AmiiboBridge.ReadError.invalidSize): applyAmiiboOutcome(.invalidDump)
                    case .failure(let error): applyAmiiboOutcome(.ioFailed(error.localizedDescription))
                    }
                }
            }
        }
    }
}

/// Over the game from the player's Quit until the app is back.  Some games write their save only when they are asked to leave: past two seconds it says so,
/// a frozen « Fermeture du jeu… » would invite the player to kill the app.
private struct QuitCurtain: View {
    @State private var saving = false

    var body: some View {
        ZStack {
            Color.black.opacity(0.75).ignoresSafeArea()
            VStack(spacing: 12) {
                ProgressView().tint(.white)
                Text(saving ? "Le jeu enregistre…" : "Fermeture du jeu…").font(.hyper(14, .medium)).foregroundStyle(Theme.text)
            }
        }
        .task {
            try? await Task.sleep(for: .seconds(GameQuitLogic.savingNotice))
            // a launch given up before the engine ran has nothing to save
            if !Task.isCancelled, Engine.engineLoaded { saving = true }
        }
    }
}

/// Isolated observer for `PerfMeter.shared` so `PlayerView` does not re-evaluate every second when the HUD is off.
private struct PerfHudPill: View {
    @ObservedObject private var perf = PerfMeter.shared

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(perf.hudLine)
                .font(.system(size: 9, design: .monospaced))
                .foregroundStyle(Theme.text.opacity(0.75))
            // The active present path and the two rectangles the geometry computes: A1 pillarbox,
            // A2 direct or off, with drawable / 16:9 image / mfxOutTex and the bar widths.
            Text(GameLayerRegistry.hudLine)
                .font(.system(size: 8, design: .monospaced))
                .foregroundStyle(Theme.text.opacity(0.55))
            if let warning = perf.warning {
                Text(warning)
                    .font(.system(size: 9, weight: .semibold, design: .monospaced))
                    .foregroundStyle(Theme.warn)
            }
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 4)
        .background(Color.black.opacity(0.62), in: RoundedRectangle(cornerRadius: 8))
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .padding(.top, 8)
        .padding(.leading, 8)
        .allowsHitTesting(false)
    }
}

/// Isolated compact FPS pill shown top-left when `counterMode == .fps`.
private struct FpsCounterPill: View {
    @ObservedObject private var perf = PerfMeter.shared

    var body: some View {
        HStack(spacing: 5) {
            Circle()
                .fill(perf.thermal.rawValue >= 2 ? Theme.warn : Theme.ok)
                .frame(width: 6, height: 6)
            Text(String(localized: "\(perf.liveFps.map { String(format: "%.0f", $0) } ?? "--") i/s"))
                .font(.system(size: 11, weight: .bold, design: .monospaced))
                .foregroundStyle(Theme.text)
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 4)
        .background(Color.black.opacity(0.62), in: Capsule())
        .overlay(Capsule().strokeBorder(Color.white.opacity(0.12)))
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .padding(.top, 8)
        .padding(.leading, 8)
        .allowsHitTesting(false)
    }
}

/// Overlay C: Top-center floating Game Bar + anchored frosted-glass popover (`Image` | `Manette` | `Profil`).
/// Keeps ~80% of the game visible and exposes every live engine control with clear French explanations.
private struct PlayerGameBarOverlay: View {
    enum PopoverTab: String {
        case image, controller, profile
    }

    let title: String
    let gameID: String?
    let size: CGSize
    let safeInsets: EdgeInsets
    let activeAmiibo: String?
    let savingCheckpoint: Bool
    let showApplyAndQuit: Bool
    let reduceMotion: Bool
    @Binding var counterMode: ScreenCounterMode
    @ObservedObject var gamepad: OverlayGamepadMonitor
    let onClose: () -> Void
    let onOpenAmiibo: () -> Void
    let onCapture: () -> Void
    let onSaveCheckpoint: () -> Void
    let onApplyAndQuit: () -> Void
    let onGuide: () -> Void
    let onQuit: () -> Void

    @ObservedObject private var perf = PerfMeter.shared
    @State private var openTab: PopoverTab? = .image
    @State private var consoleMode = 0
    @State private var pictureMode = PictureMode.fit
    @State private var lowLatency = false
    @State private var heatGears = true
    @State private var sharpMilli = 0
    @State private var liveShaders = "pause"
    @State private var gameRumble = true
    @State private var touchFeedback = true
    @State private var padLayout = 0
    @State private var offeredLayouts: [Int] = []
    @State private var activePreset = ""
    @State private var customProfiles: [CustomProfile] = []
    @State private var toast: String? = nil
    /// the game has a guide to show (read once when the bar opens)
    @State private var hasGuide = false

    var body: some View {
        ZStack(alignment: .top) {
            Color.black.opacity(0.18)
                .contentShape(Rectangle())
                .onTapGesture(perform: onClose)

            VStack(spacing: 8) {
                topBar
                if let openTab {
                    popoverCard(for: openTab)
                        .transition(.opacity.combined(with: .scale(scale: 0.96, anchor: .top)))
                }
            }
            .padding(.top, max(8, safeInsets.top + 4))
            .padding(.horizontal, max(12, max(safeInsets.leading, safeInsets.trailing)))
        }
        .onAppear {
            syncFromEngine()
            hasGuide = gameID.map { !$0.isEmpty && GameGuide.hasContent($0) } ?? false
            syncGamepadTab()
        }
        .onChange(of: openTab) { _, _ in syncGamepadTab() }
        .onReceive(NotificationCenter.default.publisher(for: .hyperCoreOverlayGamepadAction)) { note in
            guard let action = note.object as? OverlayGamepadAction else { return }
            handleGamepadAction(action)
        }
    }

    /// The bar with its labels where they fit on one line (landscape, iPad), else the same buttons as icons alone (an iPhone in portrait,
    /// 393 pt: the labels used to wrap or be cut mid-word, in French « Manette », « Capture », « Quitter »); the last resort scrolls.
    /// Every label keeps one line: a button is never as wide as half a word.
    private var topBar: some View {
        ViewThatFits(in: .horizontal) {
            topBarRow(iconsOnly: false)
            topBarRow(iconsOnly: true)
            ScrollView(.horizontal) { topBarRow(iconsOnly: true) }
                .scrollIndicators(.hidden)
        }
    }

    private func topBarRow(iconsOnly: Bool) -> some View {
        HStack(spacing: iconsOnly ? 2 : 6) {
            // Live FPS + thermal status
            HStack(spacing: 5) {
                Circle()
                    .fill(perf.thermal.rawValue >= 2 ? Theme.warn : Theme.ok)
                    .frame(width: 7, height: 7)
                Text(String(localized: "\(perf.liveFps.map { String(format: "%.0f", $0) } ?? "—") i/s"))
                    .font(Theme.display(12, .bold))
                    .foregroundStyle(Theme.text)
                    .lineLimit(1)
                    .fixedSize()
                if size.width >= 520 && !iconsOnly {
                    Text(perf.thermalDisplay)
                        .font(Theme.body(11, .medium))
                        .foregroundStyle(perf.thermal.rawValue >= 2 ? Theme.warn : Theme.ok)
                        .lineLimit(1)
                        .fixedSize()
                }
            }
            .padding(.horizontal, iconsOnly ? 4 : 8)

            Divider().frame(height: 20).overlay(Theme.line)

            // 1-tap FPS counter toggle
            barButton(
                symbol: "speedometer",
                label: "FPS",
                iconsOnly: iconsOnly,
                active: counterMode != .off
            ) {
                let next: ScreenCounterMode = (counterMode == .off) ? .fps : .off
                counterMode = next
                InGameLiveBridge.setCounterMode(next, gameID: gameID)
            }

            barButton(
                symbol: "tv",
                label: "Image",
                iconsOnly: iconsOnly,
                active: openTab == .image
            ) {
                withAnimation(.snappy(duration: 0.18)) {
                    openTab = (openTab == .image) ? nil : .image
                }
            }

            barButton(
                symbol: "gamecontroller.fill",
                label: "Manette",
                iconsOnly: iconsOnly,
                active: openTab == .controller
            ) {
                withAnimation(.snappy(duration: 0.18)) {
                    openTab = (openTab == .controller) ? nil : .controller
                }
            }

            barButton(
                symbol: "slider.horizontal.3",
                label: "Profil",
                iconsOnly: iconsOnly,
                active: openTab == .profile
            ) {
                withAnimation(.snappy(duration: 0.18)) {
                    openTab = (openTab == .profile) ? nil : .profile
                }
            }

            if gameID != nil {
                barButton(
                    symbol: "bookmark.fill",
                    label: "Point",
                    iconsOnly: iconsOnly,
                    active: savingCheckpoint,
                    action: onSaveCheckpoint
                )
                .accessibilityLabel(Text("Point de sauvegarde"))
                .accessibilityHint(Text("Copie de la dernière sauvegarde écrite par le jeu"))
                barButton(
                    symbol: "camera.fill",
                    label: "Capture",
                    iconsOnly: iconsOnly,
                    active: false,
                    action: onCapture
                )
                .accessibilityLabel(Text("Capture d'écran"))
                if hasGuide {
                    barButton(
                        symbol: "map.fill",
                        label: "Guide",
                        iconsOnly: iconsOnly,
                        active: false,
                        action: onGuide
                    )
                    .accessibilityLabel(Text("Guide et carte"))
                }
            }

            Button(action: onQuit) {
                VStack(spacing: 1) {
                    Image(systemName: "power")
                        .font(.system(size: 12, weight: .bold))
                    if !iconsOnly {
                        Text("Quitter")
                            .font(Theme.body(9, .semibold))
                            .lineLimit(1)
                            .fixedSize()
                    }
                }
                .foregroundStyle(Theme.error)
                .padding(.horizontal, iconsOnly ? 7 : 8)
                .padding(.vertical, 4)
                .frame(minHeight: iconsOnly ? 30 : nil)
                .background(RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Theme.error.opacity(0.14)))
            }
            .buttonStyle(.plain)
            .accessibilityLabel(Text("Quitter"))

            Button(action: onClose) {
                Image(systemName: "xmark")
                    .font(.system(size: 11, weight: .bold))
                    .foregroundStyle(Theme.muted)
                    .frame(width: 26, height: 26)
                    .background(Circle().fill(Theme.raised))
            }
            .buttonStyle(.plain)
        }
        .padding(.horizontal, iconsOnly ? 6 : 8)
        .padding(.vertical, 6)
        .background(.ultraThinMaterial, in: Capsule())
        .overlay(Capsule().strokeBorder(Theme.line))
        .shadow(color: .black.opacity(0.45), radius: 14, y: 6)
    }

    private func barButton(symbol: String, label: LocalizedStringKey, iconsOnly: Bool, active: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            VStack(spacing: 1) {
                Image(systemName: symbol)
                    .font(.system(size: 12, weight: .semibold))
                if !iconsOnly {
                    Text(label)
                        .font(Theme.body(9, .semibold))
                        .lineLimit(1)
                        .fixedSize()
                }
            }
            .foregroundStyle(active ? Theme.accent : Theme.text.opacity(0.84))
            .padding(.horizontal, iconsOnly ? 7 : 8)
            .padding(.vertical, 4)
            .frame(minHeight: iconsOnly ? 30 : nil)
            .background(
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .fill(active ? Theme.accent.opacity(0.18) : Color.clear)
                    .overlay(
                        RoundedRectangle(cornerRadius: 10, style: .continuous)
                            .strokeBorder(active ? Theme.accent.opacity(0.55) : Color.clear, lineWidth: 1)
                    )
            )
        }
        .buttonStyle(.plain)
        .accessibilityLabel(Text(label))
    }

    private func popoverCard(for tab: PopoverTab) -> some View {
        let maxW = min(430, max(280, size.width - 28))
        let maxH = max(180, size.height - safeInsets.top - safeInsets.bottom - 88)
        return ScrollView(.vertical) {
            VStack(alignment: .leading, spacing: 11) {
                switch tab {
                case .image:
                    imagePopoverBody
                case .controller:
                    controllerPopoverBody
                case .profile:
                    profilePopoverBody
                }
            }
            .padding(14)
        }
        .scrollIndicators(.hidden)
        .frame(maxWidth: maxW)
        .frame(maxHeight: maxH)
        .fixedSize(horizontal: false, vertical: true)
        .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).strokeBorder(Theme.line))
        .shadow(color: .black.opacity(0.5), radius: 18, y: 8)
    }

    @ViewBuilder
    private var imagePopoverBody: some View {
        liveRow(
            title: "Compteur à l'écran",
            subtitle: "Rien, FPS seul ou HUD complet"
        ) {
            pillSegment(
                options: [(.off, String(localized: "Off")), (.fps, "FPS"), (.hud, "HUD")],
                selection: counterMode
            ) { mode in
                counterMode = mode
                InGameLiveBridge.setCounterMode(mode, gameID: gameID)
            }
        }
        .overlay(focusRing(for: .counterMode))

        Divider().overlay(Theme.line)

        liveRow(
            title: "Mode Console",
            subtitle: consoleMode == 0
                ? "Portable : moins de chauffe et meilleure autonomie"
                : "TV : rendu plus net, plus gourmand en GPU"
        ) {
            pillSegment(
                options: [(0, String(localized: "Portable")), (1, "TV")],
                selection: consoleMode
            ) { m in
                consoleMode = m
                InGameLiveBridge.setConsoleMode(m, gameID: gameID)
            }
        }
        .overlay(focusRing(for: .consoleMode))

        if InGameLiveBridge.isHeatGearsSupported {
            Divider().overlay(Theme.line)
            HStack(spacing: 10) {
                VStack(alignment: .leading, spacing: 2) {
                    Text("Image allégée quand ça chauffe")
                        .font(Theme.body(13, .semibold))
                        .foregroundStyle(Theme.text)
                    Text("Le jeu passe seul en image portable, puis revient quand c'est refroidi")
                        .font(Theme.body(11))
                        .foregroundStyle(Theme.muted)
                }
                Spacer()
                Toggle("", isOn: Binding(
                    get: { heatGears },
                    set: { on in
                        heatGears = on
                        InGameLiveBridge.setHeatGears(on, gameID: gameID)
                    }
                ))
                .labelsHidden()
                .tint(Theme.ok)
            }
            .overlay(focusRing(for: .heatGears))
        }

        Divider().overlay(Theme.line)

        liveRow(
            title: "Cadrage",
            subtitle: pictureCaption
        ) {
            pillSegment(
                options: [(PictureMode.fit, String(localized: "Ajustée")), (.fill, String(localized: "Remplie")), (.stretch, String(localized: "Étirée"))],
                selection: pictureMode
            ) { mode in
                pictureMode = mode
                InGameLiveBridge.setPictureMode(mode, gameID: gameID)
            }
        }
        .overlay(focusRing(for: .pictureFill))

        if InGameLiveBridge.isLowLatencySupported {
            Divider().overlay(Theme.line)
            HStack(spacing: 10) {
                VStack(alignment: .leading, spacing: 2) {
                    Text("Faible latence")
                        .font(Theme.body(13, .semibold))
                        .foregroundStyle(Theme.text)
                    Text("Réduit le délai entre tes boutons et l'image")
                        .font(Theme.body(11))
                        .foregroundStyle(Theme.muted)
                }
                Spacer()
                Toggle("", isOn: Binding(
                    get: { lowLatency },
                    set: { on in
                        lowLatency = on
                        InGameLiveBridge.setLowLatency(on, gameID: gameID)
                    }
                ))
                .labelsHidden()
                .tint(Theme.ok)
            }
            .overlay(focusRing(for: .lowLatency))
        }

        if InGameLiveBridge.isSharpnessSupported {
            Divider().overlay(Theme.line)
            VStack(alignment: .leading, spacing: 6) {
                HStack {
                    Text("Netteté (RCAS)")
                        .font(Theme.body(13, .semibold))
                        .foregroundStyle(Theme.text)
                    Spacer()
                    Text("Sans chauffe")
                        .font(Theme.body(10, .medium))
                        .foregroundStyle(Theme.muted)
                }
                pillSegment(
                    options: [(0, String(localized: "Off")), (250, "25%"), (500, "50%"), (750, "75%"), (1000, "100%")],
                    selection: closestSharpStep(sharpMilli)
                ) { milli in
                    sharpMilli = milli
                    InGameLiveBridge.setSharpnessMilli(milli, gameID: gameID)
                }
            }
            .overlay(focusRing(for: .sharpness))
        }

        if ExportedGame.translates {
            Divider().overlay(Theme.line)

            VStack(alignment: .leading, spacing: 6) {
                Text("Shaders manquants")
                    .font(Theme.body(13, .semibold))
                    .foregroundStyle(Theme.text)
                pillSegment(
                    options: [("pause", String(localized: "Pause")), ("skip", String(localized: "Fluide")), ("off", String(localized: "Ignorer"))],
                    selection: liveShaders
                ) { mode in
                    liveShaders = mode
                    InGameLiveBridge.setLiveShaders(mode, gameID: gameID)
                }
                Text(liveShadersCaption)
                    .font(Theme.body(11))
                    .foregroundStyle(Theme.muted)
                    .fixedSize(horizontal: false, vertical: true)
            }
            .overlay(focusRing(for: .liveShaders))
        }

        if gameID != nil {
            Divider().overlay(Theme.line)
            checkpointButton
        }
    }

    @ViewBuilder
    private var controllerPopoverBody: some View {
        if !offeredLayouts.isEmpty {
            liveRow(
                title: "Disposition tactile",
                subtitle: "Adapte la manette à l'écran"
            ) {
                pillSegment(
                    options: offeredLayouts.map { ($0, $0 == 0 ? String(localized: "Manette") : $0 == 1 ? "3D" : String(localized: "Tactile")) },
                    selection: padLayout
                ) { layout in
                    padLayout = layout
                    InGameLiveBridge.setPadLayout(layout)
                }
            }
            .overlay(focusRing(for: .padLayout))
            Divider().overlay(Theme.line)
        }

        HStack(spacing: 10) {
            VStack(alignment: .leading, spacing: 2) {
                Text("Vibrations du jeu")
                    .font(Theme.body(13, .semibold))
                    .foregroundStyle(Theme.text)
                Text("Retour haptique déclenché par le jeu")
                    .font(Theme.body(11))
                    .foregroundStyle(Theme.muted)
            }
            Spacer()
            Toggle("", isOn: Binding(
                get: { gameRumble },
                set: { on in
                    gameRumble = on
                    InGameLiveBridge.setGameRumble(on, gameID: gameID)
                }
            ))
            .labelsHidden()
            .tint(Theme.accent)
        }
        .overlay(focusRing(for: .gameRumble))

        Divider().overlay(Theme.line)

        HStack(spacing: 10) {
            VStack(alignment: .leading, spacing: 2) {
                Text("Retour tactile boutons")
                    .font(Theme.body(13, .semibold))
                    .foregroundStyle(Theme.text)
                Text("Légère vibration au toucher des touches")
                    .font(Theme.body(11))
                    .foregroundStyle(Theme.muted)
            }
            Spacer()
            Toggle("", isOn: Binding(
                get: { touchFeedback },
                set: { on in
                    touchFeedback = on
                    InGameLiveBridge.setTouchFeedback(on, gameID: gameID)
                }
            ))
            .labelsHidden()
            .tint(Theme.accent)
        }
        .overlay(focusRing(for: .touchFeedback))

        Divider().overlay(Theme.line)

        Button(action: onOpenAmiibo) {
            HStack(spacing: 10) {
                Image(systemName: "wave.3.right.circle.fill")
                    .font(.system(size: 16))
                    .foregroundStyle(activeAmiibo != nil ? Theme.accent : Theme.text)
                VStack(alignment: .leading, spacing: 1) {
                    Text("Amiibo (NFC)")
                        .font(Theme.body(13, .semibold))
                        .foregroundStyle(Theme.text)
                    Text(activeAmiibo ?? String(localized: "Scanner un Amiibo…"))
                        .font(Theme.body(11))
                        .foregroundStyle(activeAmiibo != nil ? Theme.accent : Theme.muted)
                }
                Spacer()
                Image(systemName: "chevron.right")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(Theme.dim)
            }
            .padding(10)
            .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Theme.raised))
            .overlay(focusRing(for: .amiibo))
        }
        .buttonStyle(.plain)
    }

    @ViewBuilder
    private var profilePopoverBody: some View {
        // Live sparkline card
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text(title)
                    .font(Theme.display(13, .bold))
                    .foregroundStyle(Theme.text)
                    .lineLimit(1)
                Spacer()
                Text(perf.liveFps.map { String(localized: "\(String(format: "%.0f", $0)) i/s") } ?? "—")
                    .font(Theme.display(12, .bold))
                    .foregroundStyle(Theme.accent)
            }
            frameSparkline(perf.liveFrameMs)
                .frame(height: 30)
        }
        .padding(10)
        .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Theme.surface.opacity(0.85)))

        if let gid = gameID, !gid.isEmpty {
            checkpointButton

            VStack(alignment: .leading, spacing: 6) {
                Text("Profil au prochain lancement")
                    .font(Theme.body(11, .semibold))
                    .foregroundStyle(Theme.muted)
                let cur = activePreset.isEmpty ? GameSettingsFile.preset(gid) : activePreset
                let options: [(String, String)] = [
                    ("coolboost", String(localized: "Éco")),
                    (GameSettingsFile.autoTuneAllows40(gid) ? "quality_40" : "standard",
                     GameSettingsFile.autoTuneAllows40(gid) ? String(localized: "40 i/s") : "Standard"),
                    ("turbo_fps", String(localized: "Max")),
                    ("memory", String(localized: "Mémoire")),
                ]
                HStack(spacing: 6) {
                    ForEach(Array(options.enumerated()), id: \.offset) { idx, opt in
                        let (key, label) = opt
                        let on = cur == key
                        Button {
                            _ = GameSettingsFile.applyBuiltInPreset(key, to: gid)
                            activePreset = key
                            toast = String(localized: "Profil \(label) enregistré pour le prochain lancement.")
                        } label: {
                            Text(label)
                                .font(Theme.display(11, .bold))
                                .foregroundStyle(on ? Theme.onAccent : Theme.text)
                                .frame(maxWidth: .infinity).frame(height: 30)
                                .background(Capsule().fill(on ? Theme.accent : Theme.raised))
                                .overlay(focusRing(for: .preset(idx), capsule: true))
                        }
                        .buttonStyle(.plain)
                    }
                }
                if !customProfiles.isEmpty {
                    ScrollView(.horizontal) {
                        HStack(spacing: 6) {
                            ForEach(customProfiles) { cp in
                                Button {
                                    _ = GameSettingsFile.applyCustomProfile(cp, to: gid)
                                    activePreset = cp.basePreset
                                    toast = String(localized: "Profil « \(cp.name) » appliqué.")
                                } label: {
                                    Text(cp.name)
                                        .font(Theme.body(11, .semibold))
                                        .foregroundStyle(Theme.text)
                                        .padding(.horizontal, 10).frame(height: 28)
                                        .background(Capsule().fill(Theme.raised))
                                }
                                .buttonStyle(.plain)
                            }
                        }
                    }
                    .scrollIndicators(.hidden)
                }
                if let toast {
                    Text(toast)
                        .font(Theme.body(11))
                        .foregroundStyle(Theme.ok)
                        .fixedSize(horizontal: false, vertical: true)
                }

                if showApplyAndQuit {
                    Divider().overlay(Theme.line).padding(.vertical, 2)

                    Button(action: onApplyAndQuit) {
                        HStack(spacing: 10) {
                            Image(systemName: "arrow.triangle.2.circlepath.circle.fill")
                                .font(.system(size: 16))
                                .foregroundStyle(Theme.accent)
                            VStack(alignment: .leading, spacing: 2) {
                                Text("Appliquer et quitter")
                                    .font(Theme.body(13, .semibold))
                                    .foregroundStyle(Theme.text)
                                Text("Enregistre les réglages et ferme l'app : le jeu repart tout seul si tu la rouvres dans les 10 minutes.")
                                    .font(Theme.body(10))
                                    .foregroundStyle(Theme.muted)
                                    .fixedSize(horizontal: false, vertical: true)
                            }
                            Spacer(minLength: 4)
                        }
                        .padding(10)
                        .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Theme.accent.opacity(0.14)))
                        .overlay(focusRing(for: .applyAndQuit))
                    }
                    .buttonStyle(.plain)
                    .accessibilityIdentifier("player-apply-and-quit")
                }
            }
        }
    }

    private var checkpointButton: some View {
        Button(action: onSaveCheckpoint) {
            HStack(spacing: 10) {
                Image(systemName: savingCheckpoint ? "hourglass" : "bookmark.fill")
                    .font(.system(size: 15))
                    .foregroundStyle(Theme.accent)
                VStack(alignment: .leading, spacing: 1) {
                    Text("Point de sauvegarde")
                        .font(Theme.body(13, .semibold))
                        .foregroundStyle(Theme.text)
                    Text("Copie de la dernière sauvegarde écrite par le jeu")
                        .font(Theme.body(10))
                        .foregroundStyle(Theme.muted)
                        .fixedSize(horizontal: false, vertical: true)
                }
                Spacer(minLength: 4)
            }
            .padding(10)
            .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Theme.raised))
            .overlay(focusRing(for: .saveCheckpoint))
        }
        .buttonStyle(.plain)
        .disabled(savingCheckpoint)
        .accessibilityIdentifier("player-save-checkpoint")
    }

    private func focusRing(for item: OverlayFocusItem, capsule: Bool = false) -> some View {
        let caps = OverlayGamepadCapabilities(
            hasLowLatency: InGameLiveBridge.isLowLatencySupported,
            hasHeatGears: InGameLiveBridge.isHeatGearsSupported,
            hasSharpness: InGameLiveBridge.isSharpnessSupported,
            hasLiveShaders: ExportedGame.translates,
            hasPadLayouts: !offeredLayouts.isEmpty,
            hasGameID: !(gameID ?? "").isEmpty,
            presetCount: 4,
            showApplyAndQuit: showApplyAndQuit
        )
        let active = gamepad.state.isOpen && gamepad.state.focusedItem(caps: caps) == item
        return Group {
            if capsule {
                Capsule().strokeBorder(active ? Theme.accent : Color.clear, lineWidth: 2)
            } else {
                RoundedRectangle(cornerRadius: 12, style: .continuous)
                    .strokeBorder(active ? Theme.accent : Color.clear, lineWidth: 2)
            }
        }
    }

    private func syncGamepadTab() {
        switch openTab {
        case .image: gamepad.state.tab = .image
        case .controller: gamepad.state.tab = .controller
        case .profile: gamepad.state.tab = .profile
        case nil: break
        }
    }

    private func handleGamepadAction(_ action: OverlayGamepadAction) {
        switch action {
        case .setOpen:
            break
        case .setTab(let t):
            withAnimation(reduceMotion ? nil : .snappy(duration: 0.16)) {
                switch t {
                case .image: openTab = .image
                case .controller: openTab = .controller
                case .profile: openTab = .profile
                }
            }
        case .cycleCounter(let delta):
            let all = ScreenCounterMode.allCases
            let idx = all.firstIndex(of: counterMode) ?? 0
            let next = all[(idx + delta + all.count) % all.count]
            counterMode = next
            InGameLiveBridge.setCounterMode(next, gameID: gameID)
        case .toggleConsoleMode:
            consoleMode = (consoleMode == 0) ? 1 : 0
            InGameLiveBridge.setConsoleMode(consoleMode, gameID: gameID)
        case .toggleHeatGears:
            guard InGameLiveBridge.isHeatGearsSupported else { return }
            heatGears.toggle()
            InGameLiveBridge.setHeatGears(heatGears, gameID: gameID)
        case .stepPictureMode(let delta):
            pictureMode = pictureMode.stepped(delta)
            InGameLiveBridge.setPictureMode(pictureMode, gameID: gameID)
        case .toggleLowLatency:
            guard InGameLiveBridge.isLowLatencySupported else { return }
            lowLatency.toggle()
            InGameLiveBridge.setLowLatency(lowLatency, gameID: gameID)
        case .stepSharpness(let delta):
            guard InGameLiveBridge.isSharpnessSupported else { return }
            let steps = [0, 250, 500, 750, 1000]
            let idx = steps.firstIndex(of: closestSharpStep(sharpMilli)) ?? 0
            let next = steps[(idx + delta + steps.count) % steps.count]
            sharpMilli = next
            InGameLiveBridge.setSharpnessMilli(next, gameID: gameID)
        case .stepLiveShaders(let delta):
            let modes = ["pause", "skip", "off"]
            let idx = modes.firstIndex(of: liveShaders) ?? 0
            let next = modes[(idx + delta + modes.count) % modes.count]
            liveShaders = next
            InGameLiveBridge.setLiveShaders(next, gameID: gameID)
        case .stepPadLayout(let delta):
            guard !offeredLayouts.isEmpty else { return }
            let idx = offeredLayouts.firstIndex(of: padLayout) ?? 0
            let next = offeredLayouts[(idx + delta + offeredLayouts.count) % offeredLayouts.count]
            padLayout = next
            InGameLiveBridge.setPadLayout(next)
        case .toggleGameRumble:
            gameRumble.toggle()
            InGameLiveBridge.setGameRumble(gameRumble, gameID: gameID)
        case .toggleTouchFeedback:
            touchFeedback.toggle()
            InGameLiveBridge.setTouchFeedback(touchFeedback, gameID: gameID)
        case .openAmiibo:
            onOpenAmiibo()
        case .saveCheckpoint:
            onSaveCheckpoint()
        case .selectPreset(let idx):
            guard let gid = gameID, !gid.isEmpty else { return }
            let keys = ["coolboost", GameSettingsFile.autoTuneAllows40(gid) ? "quality_40" : "standard", "turbo_fps", "memory"]
            guard keys.indices.contains(idx) else { return }
            _ = GameSettingsFile.applyBuiltInPreset(keys[idx], to: gid)
            activePreset = keys[idx]
            toast = String(localized: "Profil enregistré pour le prochain lancement.")
        case .applyAndQuit:
            onApplyAndQuit()
        }
    }

    @ViewBuilder
    private func liveRow<Control: View>(
        title: LocalizedStringKey,
        subtitle: LocalizedStringKey,
        @ViewBuilder control: () -> Control
    ) -> some View {
        let label = VStack(alignment: .leading, spacing: 2) {
            Text(title)
                .font(Theme.body(13, .semibold))
                .foregroundStyle(Theme.text)
            Text(subtitle)
                .font(Theme.body(10))
                .foregroundStyle(Theme.muted)
                .fixedSize(horizontal: false, vertical: true)
        }
        // an iPhone in portrait: the popover is ~340 pt wide, the choices go under the title instead of squeezing « Ajustée » / « Remplie »
        if size.width < Self.compactWidth {
            VStack(alignment: .leading, spacing: 6) {
                label
                control()
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        } else {
            HStack(spacing: 10) {
                label
                Spacer(minLength: 6)
                control()
            }
        }
    }

    /// Below this width (an iPhone in portrait) the popover's rows stack their choices under their title.
    static let compactWidth: CGFloat = 520

    private func pillSegment<T: Hashable>(
        options: [(T, String)],
        selection: T,
        onSelect: @escaping (T) -> Void
    ) -> some View {
        HStack(spacing: 2) {
            ForEach(Array(options.enumerated()), id: \.offset) { _, opt in
                let on = opt.0 == selection
                Button { onSelect(opt.0) } label: {
                    Text(opt.1)
                        .font(Theme.body(11, .semibold))
                        .lineLimit(1)
                        .fixedSize()
                        .foregroundStyle(on ? Theme.onAccent : Theme.text.opacity(0.85))
                        .padding(.horizontal, 9)
                        .frame(height: 26)
                        .background(Capsule().fill(on ? Theme.accent : Color.clear))
                }
                .buttonStyle(.plain)
            }
        }
        .padding(2)
        .background(Capsule().fill(Theme.raised))
    }

    private var pictureCaption: LocalizedStringKey {
        switch pictureMode {
        case .fit: return "Toute l'image du jeu, avec des bandes si besoin"
        case .fill: return "Plein écran : remplit l'\(DeviceCompat.deviceWord) (bords rognés)"
        case .stretch: return "Toute l'image sur tout l'écran, un peu déformée"
        }
    }

    private var liveShadersCaption: LocalizedStringKey {
        switch liveShaders {
        case "skip": return "Fluide : continue de jouer, l'effet apparaît juste après"
        case "off": return "Ignorer : ne compile pas en jeu (certains effets absents)"
        default: return "Pause : fige 1 instant pour afficher l'objet dès la 1re image"
        }
    }

    private func closestSharpStep(_ milli: Int) -> Int {
        [0, 250, 500, 750, 1000].min(by: { abs($0 - milli) < abs($1 - milli) }) ?? 0
    }

    private func syncFromEngine() {
        consoleMode = InGameLiveBridge.consoleMode(gameID: gameID)
        pictureMode = InGameLiveBridge.pictureMode(gameID: gameID)
        lowLatency = InGameLiveBridge.lowLatency(gameID: gameID)
        heatGears = InGameLiveBridge.heatGears(gameID: gameID)
        sharpMilli = InGameLiveBridge.sharpnessMilli(gameID: gameID)
        liveShaders = InGameLiveBridge.liveShaders(gameID: gameID)
        gameRumble = InGameLiveBridge.gameRumble(gameID: gameID)
        touchFeedback = InGameLiveBridge.touchFeedback(gameID: gameID)
        offeredLayouts = InGameLiveBridge.offeredPadLayouts()
        padLayout = InGameLiveBridge.padLayout()
        if let gid = gameID, !gid.isEmpty {
            activePreset = GameSettingsFile.preset(gid)
        }
        customProfiles = CustomProfilesStore.load(from: GameSettingsFile.customProfilesURL)
    }

    private func frameSparkline(_ msList: [Double]) -> some View {
        Canvas { ctx, size in
            let w = size.width, h = size.height
            guard msList.count >= 2, w > 4, h > 4 else { return }
            let hi = max(33.3, msList.max() ?? 33.3)
            var p = Path()
            for (i, v) in msList.enumerated() {
                let x = w * Double(i) / Double(msList.count - 1)
                let y = h - min(1.0, max(0.0, v / hi)) * (h - 4) - 2
                if i == 0 { p.move(to: CGPoint(x: x, y: y)) } else { p.addLine(to: CGPoint(x: x, y: y)) }
            }
            ctx.stroke(p, with: .color(Theme.accent), style: StrokeStyle(lineWidth: 2, lineCap: .round, lineJoin: .round))
        }
    }
}

private extension Notification.Name {
    static let hyperCoreOverlayGamepadAction = Notification.Name("HyperCoreOverlayGamepadAction")
}

/// Keys read from `Bundle.main` (`Localizable.strings`) by the host dylib's Objective-C in-game
/// gear menu (`load/front_pad.m`, `front_edit.m`, `front_pads.m`, `front_capture.m`, `cheats_menu.m`).
/// Referenced here so `scripts/l10n-extract.sh` and `scripts/check-l10n.sh` track every key.
private enum InGameMenuL10nKeys {
    static func registerForExtraction(player: Int, name: String, seconds: Int) -> [String] {
        [
            // front_pad.m
            String(localized: "Docké"),
            String(localized: "Ajuster"),
            String(localized: "Remplir l'écran"),
            String(localized: "Étirer à l'écran"),
            String(localized: "Mettre le jeu en pause un instant"),
            String(localized: "Continuer à jouer (affiché juste après)"),
            String(localized: "Désactivé (affiché sans)"),
            String(localized: "Frame generation, mémoire, résolution : dans les réglages du jeu (prochain lancement)"),
            String(localized: "Afficher les fps"),
            String(localized: "HUD perf"),
            String(localized: "Préparation des graphismes…"),
            String(localized: "Stick droit : glisse ici"),
            // front_pad.m: the controllers a game asks for, a save that failed, the user's choice
            String(localized: "{min} joueurs demandés"),
            String(localized: "Appuie sur un bouton de chaque manette pour rejoindre la partie."),
            String(localized: "Joueurs : {joined} sur {min}"),
            String(localized: "Échec de la sauvegarde"),
            String(localized: "Le stockage est plein : ta progression n'a pas été enregistrée. Libère de la place (Réglages › Général › Stockage), puis sauvegarde à nouveau."),
            String(localized: "La sauvegarde a échoué (erreur \(seconds)) : ta progression n'a pas été enregistrée."),
            String(localized: "Choisis un utilisateur"),
            String(localized: "Choisis qui va jouer. Chaque utilisateur garde sa propre progression."),
            String(localized: "\(name) (utilisateur \(player))"),
            String(localized: "\(name) (utilisateur \(player)), en cours"),
            String(localized: "Ajouter un utilisateur"),
            // front_edit.m
            String(localized: "Modifier les contrôles"),
            String(localized: "Par défaut"),
            String(localized: "Portrait : glisse ou pince un contrôle"),
            String(localized: "Paysage : glisse ou pince un contrôle"),
            String(localized: "Impossible d'enregistrer la disposition"),
            String(localized: "Enregistré par défaut pour les jeux sans disposition propre"),
            // front_pads.m
            String(localized: "Manettes"),
            String(localized: "Aucune manette connectée : les contrôles tactiles sont joueur 1"),
            String(localized: "Joueur \(player)"),
            String(localized: "Joueur \(player) : \(name)"),
            String(localized: "Joueur \(player) : boutons"),
            String(localized: "Numéro de joueur"),
            String(localized: "Reconfigurer les boutons"),
            String(localized: "Réinitialiser les boutons"),
            String(localized: "\(name). Touche un bouton Switch, puis appuie sur le bouton voulu."),
            String(localized: "Appuie sur un bouton de la manette…"),
            String(localized: "aucun"),
            String(localized: "Bouton de droite"),
            String(localized: "Bouton du bas"),
            String(localized: "Bouton du haut"),
            String(localized: "Bouton de gauche"),
            String(localized: "Bouton L1 / LB"),
            String(localized: "Bouton R1 / RB"),
            String(localized: "Gâchette gauche"),
            String(localized: "Gâchette droite"),
            String(localized: "Bouton Menu / Start"),
            String(localized: "Bouton View / Select"),
            // front_capture.m
            String(localized: "Enregistrer un clip"),
            String(localized: "Arrêter l'enregistrement"),
            String(localized: "Garder les 30 dernières s prêtes"),
            String(localized: "Enregistrer les 30 dernières s"),
            String(localized: "Accès à Photos désactivé : autorise l'ajout dans Réglages › Confidentialité et sécurité › Photos"),
            // the same as the engines of games built before say it (their own host asks for this key)
            String(localized: "Accès à Photos désactivé : autorise l'ajout dans Réglages › Confidentialité › Photos"),
            String(localized: "Aucune image à enregistrer pour l'instant"),
            String(localized: "Capture enregistrée dans Photos"),
            String(localized: "Impossible d'enregistrer la capture"),
            String(localized: "L'enregistrement d'écran n'est pas disponible ici"),
            String(localized: "L'enregistrement n'a pas démarré"),
            String(localized: "Enregistrement en cours : ouvre le menu et touche Arrêter l'enregistrement"),
            String(localized: "Aucun clip n'a été conservé"),
            String(localized: "Impossible de démarrer le buffer de clip"),
            String(localized: "Aucun clip enregistré : le buffer était désactivé ou vide"),
            String(localized: "Les \(seconds) dernières secondes sont dans Photos"),
            String(localized: "Impossible d'enregistrer le clip"),
            String(localized: "Clip enregistré dans Photos"),
            // dm_front_host.m, front_ui.m (load/0217 to 0223)
            String(localized: "Joueurs : {joined} sur {min}"),
            String(localized: "La sauvegarde a échoué (erreur \(player)) : ta progression n'a pas été enregistrée."),
            String(localized: "\(name) (utilisateur \(player))"),
            String(localized: "\(name) (utilisateur \(player)), en cours"),
            // cheats_menu.m
            String(localized: "Cheats"),
        ]
    }
}
