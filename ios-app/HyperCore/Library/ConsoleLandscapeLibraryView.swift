import GameController
import SwiftUI

/// Style F: Handheld Console OS landscape library (shown on iPhone in landscape orientation).
/// Features dynamic cover-colored ambient backdrop, L1/R1 top navigation pills, centered cover carousel
/// with long-press context menu, and a right-hand glass telemetry + profile + Play card.
struct ConsoleLandscapeLibraryView: View {
    let items: [ShelfItem]
    @Binding var tab: RootView.Tab
    @EnvironmentObject private var library: LibraryStore
    @EnvironmentObject private var chain: ChainRunner
    @EnvironmentObject private var sources: SourceStore
    @EnvironmentObject private var queue: BuildQueue
    @EnvironmentObject private var shelf: Shelf
    @ObservedObject private var games = GamesFolder.shared
    @ObservedObject private var remoteCovers = RemoteCovers.shared
    @Environment(\.scenePhase) private var scenePhase
    @State private var focused: String?
    @StateObject private var gamepad = ConsoleGamepadController()

    private var sortMode: LibrarySort {
        LibrarySort(rawValue: UIPrefs.librarySort) ?? .recent
    }

    private var sortedItems: [ShelfItem] {
        Shelf.sort(items.filter { !$0.isCompanion }, by: sortMode)
    }

    private var current: ShelfItem? {
        let list = sortedItems
        guard !list.isEmpty else { return nil }
        return list.first { $0.id == focused } ?? list[0]
    }

    var body: some View {
        let _ = shelf.prefsVersion
        let _ = remoteCovers.revision
        let list = sortedItems
        let cur = current
        let palette = cur.map { CoverPalette.forItem(name: $0.name, iconData: $0.icon) } ?? CoverPalette.defaultFallback

        ZStack {
            // Dynamic blurred game backdrop
            if let cur {
                CoverView(name: cur.name, icon: cur.icon, cloud: false, radius: 0, initialsSize: 96)
                    .blur(radius: 46)
                    .opacity(0.32)
                    .overlay(
                        LinearGradient(
                            colors: [palette.glow, Theme.ground.opacity(0.90), Theme.ground],
                            startPoint: .topLeading,
                            endPoint: .bottomTrailing
                        )
                    )
                    .ignoresSafeArea()
                    .animation(.easeInOut(duration: 0.35), value: cur.id)
            } else {
                Theme.ground.ignoresSafeArea()
            }

            VStack(spacing: 12) {
                topConsoleBar(palette: palette)
                PreparingBanner(games: games)
                    .padding(.horizontal, 16)
                // a build iOS ended: the portrait library shows the same row
                ResumeBanner()
                    .padding(.horizontal, 16)

                if let cur {
                    HStack(spacing: 18) {
                        // Horizontal cover carousel
                        ScrollViewReader { proxy in
                            ScrollView(.horizontal) {
                                LazyHStack(spacing: 14) {
                                    ForEach(list) { item in
                                        let sel = item.id == cur.id
                                        let itemPal = CoverPalette.forItem(name: item.name, iconData: item.icon)
                                        CoverCard(item: item)
                                            .frame(width: sel ? 184 : 146, height: sel ? 184 : 146)
                                            .id(item.id)
                                            .overlay(
                                                RoundedRectangle(cornerRadius: 38, style: .continuous)
                                                    .strokeBorder(sel ? itemPal.primary : .clear, lineWidth: 2.5)
                                            )
                                            .overlay(alignment: .bottomLeading) {
                                                if UIPrefs.isFavorite(item.favoriteKey) {
                                                    Image(systemName: "star.fill")
                                                        .font(.system(size: 11, weight: .bold))
                                                        .foregroundStyle(Theme.warn)
                                                        .padding(7)
                                                        .background(Circle().fill(Color.black.opacity(0.68)))
                                                        .padding(8)
                                                }
                                            }
                                            .shadow(color: sel ? itemPal.glow : .clear, radius: 18, y: 8)
                                            .scaleEffect(sel ? 1.0 : 0.94)
                                            .animation(.snappy(duration: 0.25), value: cur.id)
                                            .onTapGesture {
                                                if sel {
                                                    shelf.sheet = item
                                                } else {
                                                    withAnimation(.snappy(duration: 0.25)) {
                                                        focused = item.id
                                                        proxy.scrollTo(item.id, anchor: .center)
                                                    }
                                                }
                                            }
                                            .contextMenu { ItemMenu(item: item) }
                                    }
                                }
                                .padding(.horizontal, 12)
                                .padding(.vertical, 10)
                            }
                            .scrollIndicators(.hidden)
                            .frame(maxWidth: .infinity)
                            .onChange(of: focused) { _, id in
                                guard let id else { return }
                                withAnimation(.snappy(duration: 0.22)) {
                                    proxy.scrollTo(id, anchor: .center)
                                }
                            }
                        }

                        // Right glass telemetry & launch card
                        rightLaunchCard(item: cur, palette: palette)
                            .frame(width: 260)
                    }
                    .padding(.horizontal, 16)
                    .padding(.bottom, 10)
                } else {
                    Spacer()
                    VStack(spacing: 12) {
                        Text("Aucun jeu dans la bibliothèque")
                            .font(Theme.display(16, .semibold))
                            .foregroundStyle(Theme.muted)
                        CapsuleButton(title: "Ajouter un jeu", symbol: "plus", height: 42, font: 14, expand: false) {
                            tab = .build
                        }
                    }
                    Spacer()
                }
            }
            .padding(.top, 8)
            .overlay(alignment: .bottom) {
                if let notice = shelf.notice {
                    Text(notice)
                        .font(Theme.body(12, .medium))
                        .foregroundStyle(Theme.text)
                        .padding(.horizontal, 14)
                        .padding(.vertical, 7)
                        .background(RoundedRectangle(cornerRadius: 15, style: .continuous).fill(Theme.surface.opacity(0.92)))
                        .overlay(RoundedRectangle(cornerRadius: 15, style: .continuous).strokeBorder(Theme.line))
                        .padding(.bottom, 10)
                        .padding(.leading, 16)
                        // under the covers, never over the launch card's buttons (260 wide, 16 from the edge)
                        .padding(.trailing, cur == nil ? 16 : 260 + 16 + 18)
                        .onTapGesture { shelf.notice = nil }
                }
            }
        }
        .onAppear {
            if focused == nil { focused = sortedItems.first?.id }
            games.prepare()
            library.refresh()
            remoteCovers.scanLocalImports(library.imports)
            configureGamepad()
            if IPAExport.interruptedAtLaunch { IPAExport.interruptedAtLaunch = false; shelf.notice = IPAExport.interruptedText }
        }
        .task {
            // a launch straight into landscape shows this library, not LibraryView: the run before it is judged here then
            if let v = await LaunchRecovery.run(library: library, chain: chain, queue: queue, shelf: shelf),
               ResumeBuild.shared.note == nil, shelf.notice == nil {
                shelf.notice = v.notice
            }
        }
        .onDisappear {
            gamepad.stop()
        }
        .onChange(of: shelf.playing?.id) { _, playing in
            if playing != nil {
                gamepad.isActive = false
                gamepad.stop()
            } else {
                configureGamepad()
            }
        }
        .onChange(of: shelf.sheet?.id) { _, sheet in
            gamepad.isActive = (shelf.playing == nil && sheet == nil)
        }
        .onChange(of: items) { _, _ in
            updateGamepadHandlers()
        }
        .onChange(of: tab) { _, _ in
            updateGamepadHandlers()
        }
        .onChange(of: scenePhase) { _, phase in
            if phase == .active { games.scan(); library.refresh() }
        }
        .onChange(of: games.files) { _, _ in library.refresh() }
        .onChange(of: library.imports) { _, imports in remoteCovers.scanLocalImports(imports) }
        .onChange(of: sortedItems.map(\.id)) { _, ids in
            if focused == nil || !ids.contains(focused!) { focused = ids.first }
        }
    }

    private func topConsoleBar(palette: CoverPalette) -> some View {
        HStack(spacing: 10) {
            shoulderBadge("L1") { cycleTab(-1) }
            HStack(spacing: 6) {
                ForEach(RootView.Tab.allCases) { t in
                    let active = tab == t
                    Button {
                        withAnimation(.snappy(duration: 0.18)) { tab = t }
                    } label: {
                        HStack(spacing: 5) {
                            Image(systemName: t.symbol).font(.system(size: 11, weight: .semibold))
                            Text(t.title).font(Theme.body(12, .semibold))
                        }
                        .foregroundStyle(active ? palette.onPrimary : Theme.text.opacity(0.8))
                        .padding(.horizontal, 12)
                        .padding(.vertical, 6)
                        .background(Capsule().fill(active ? palette.primary : Theme.surface.opacity(0.75)))
                    }
                    .buttonStyle(.plain)
                }
            }
            shoulderBadge("R1") { cycleTab(1) }
            Spacer()
            if gamepad.connected {
                HStack(spacing: 4) {
                    Image(systemName: "gamecontroller.fill")
                        .font(.system(size: 11, weight: .semibold))
                    Text("Manette")
                        .font(Theme.body(11, .semibold))
                }
                .foregroundStyle(Theme.ok)
                .padding(.horizontal, 9)
                .padding(.vertical, 5)
                .background(Capsule().fill(Theme.ok.opacity(0.16)))
            }
            if let cur = current {
                Button { shelf.sheet = cur } label: {
                    Image(systemName: "slider.horizontal.3")
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(Theme.text)
                        .frame(width: 34, height: 30)
                        .background(Capsule().fill(Theme.surface.opacity(0.78)))
                }
                .buttonStyle(.plain)
                .accessibilityLabel("Réglages de ce jeu")
            }
        }
        .padding(.horizontal, 18)
    }

    private func shoulderBadge(_ text: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(text)
                .font(Theme.display(11, .bold))
                .foregroundStyle(Theme.muted)
                .padding(.horizontal, 8)
                .padding(.vertical, 4)
                .background(RoundedRectangle(cornerRadius: 6, style: .continuous).fill(Theme.raised.opacity(0.85)))
        }
        .buttonStyle(.plain)
    }

    private func rightLaunchCard(item: ShelfItem, palette: CoverPalette) -> some View {
        let tid = item.game?.id ?? item.titleId ?? ""
        let rec = tid.isEmpty ? nil : SessionTelemetryStore.load(titleID: tid, documentsDir: Engine.documents)
        let preset = tid.isEmpty ? "standard" : GameSettingsFile.preset(tid)
        let playtime = UIPrefs.formatPlaytime(UIPrefs.playtimeSeconds(for: tid))
        let isFav = UIPrefs.isFavorite(item.favoriteKey)

        return VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .top, spacing: 6) {
                Text(item.name)
                    .font(Theme.display(17, .bold))
                    .foregroundStyle(Theme.text)
                    .lineLimit(2)
                if isFav {
                    Image(systemName: "star.fill")
                        .font(.system(size: 13, weight: .bold))
                        .foregroundStyle(Theme.warn)
                        .padding(.top, 2)
                }
            }

            VStack(alignment: .leading, spacing: 4) {
                Text("Télémétrie")
                    .font(Theme.body(10, .semibold))
                    .foregroundStyle(Theme.dim)
                    .textCase(.uppercase)
                if let rec {
                    HStack(spacing: 6) {
                        Circle().fill(rec.peakThermalRaw <= 1 ? Theme.ok : Theme.warn).frame(width: 7, height: 7)
                        Text(String(format: "%.0f", rec.avgFps))
                            .font(Theme.display(12, .bold))
                            .foregroundStyle(Theme.text)
                        Text("i/s")
                            .font(Theme.body(11, .semibold))
                            .foregroundStyle(Theme.muted)
                        Text("·")
                            .foregroundStyle(Theme.dim)
                        Text(rec.thermalDisplayLabel)
                            .font(Theme.body(12))
                            .foregroundStyle(Theme.muted)
                    }
                } else {
                    Text(item.pill.text)
                        .font(Theme.body(12, .semibold))
                        .foregroundStyle(item.pill.tone)
                }
            }

            HStack(spacing: 6) {
                Text("Profil :")
                    .font(Theme.body(11))
                    .foregroundStyle(Theme.dim)
                Text(GameSettingsFile.presetDisplayName(preset))
                    .font(Theme.body(11, .semibold))
                    .foregroundStyle(palette.primary)
                    .padding(.horizontal, 8)
                    .padding(.vertical, 3)
                    .background(Capsule().fill(palette.primary.opacity(0.16)))
                if !playtime.isEmpty {
                    Spacer(minLength: 2)
                    HStack(spacing: 3) {
                        Image(systemName: "clock")
                            .font(.system(size: 10, weight: .semibold))
                        Text(playtime)
                            .font(Theme.body(11, .medium))
                    }
                    .foregroundStyle(Theme.muted)
                }
            }

            Spacer(minLength: 2)

            HStack(spacing: 8) {
                Button { shelf.sheet = item } label: {
                    Text("Perf")
                        .font(Theme.body(13, .semibold))
                        .foregroundStyle(Theme.text)
                        .frame(height: 40)
                        .padding(.horizontal, 12)
                        .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Theme.raised))
                }
                .buttonStyle(.plain)

                primaryCTA(item: item, palette: palette)
            }

            if let blocked = buildBlockedReason(item) {
                Text(verbatim: blocked)
                    .font(Theme.body(11))
                    .foregroundStyle(Theme.warn)
                    .lineLimit(4)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .padding(14)
        .background(
            RoundedRectangle(cornerRadius: 18, style: .continuous)
                .fill(Theme.surface.opacity(0.84))
                .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).strokeBorder(palette.primary.opacity(0.35), lineWidth: 1))
        )
    }

    /// Why « Build » is greyed for a game not built yet (no prod.keys, a device that cannot run games), nil otherwise.  A missing file is said
    /// by `Shelf.build` when the button is pressed: the button is not greyed for it.
    private func buildBlockedReason(_ item: ShelfItem) -> String? {
        guard item.state == .notBuilt else { return nil }
        return EngineRebuildBannerLogic.buildBlockedReason(hasSource: true, keysNeeded: item.needsProdKeys, keysPresent: library.keysPresent,
                                                           deviceBlockReason: DeviceCompat.blockReason)
    }

    @ViewBuilder
    private func primaryCTA(item: ShelfItem, palette: CoverPalette) -> some View {
        switch item.state {
        case .built:
            let canPlay = !chain.running && DeviceCompat.canRun
            Button { shelf.play(item) } label: {
                Label("Jouer", systemImage: "play.fill")
                    .font(Theme.display(14, .bold))
                    .foregroundStyle(canPlay ? palette.onPrimary : Theme.dim)
                    .frame(maxWidth: .infinity).frame(height: 40)
                    .background(Capsule().fill(canPlay ? palette.primary : Theme.raised))
            }
            .buttonStyle(.plain)
            .disabled(!canPlay)
        case .notBuilt:
            let ok = (library.keysPresent || !item.needsProdKeys) && DeviceCompat.canRun
            Button { shelf.build(item, library: library, chain: chain, queue: queue) } label: {
                Label(chain.running ? "File" : "Build", systemImage: "hammer.fill")
                    .font(Theme.display(14, .bold))
                    .foregroundStyle(ok ? palette.onPrimary : Theme.dim)
                    .frame(maxWidth: .infinity).frame(height: 40)
                    .background(Capsule().fill(ok ? palette.primary : Theme.raised))
            }
            .buttonStyle(.plain)
            .disabled(!ok)
        case .paused:
            let canResume = !chain.running && DeviceCompat.canRun
            Button { shelf.resume(item, library: library, chain: chain, queue: queue) } label: {
                Label("Reprendre", systemImage: "play.fill")
                    .font(Theme.display(14, .bold))
                    .foregroundStyle(canResume ? Theme.onAccent : Theme.dim)
                    .frame(maxWidth: .infinity).frame(height: 40)
                    .background(Capsule().fill(canResume ? Theme.warn : Theme.raised))
            }
            .buttonStyle(.plain)
            .disabled(!canResume)
        case .building:
            Button { shelf.requestedBuildTab = "builds"; tab = .build } label: {
                Text("Build \(Int(item.progress * 100)) %")
                    .font(Theme.body(13, .semibold))
                    .foregroundStyle(Theme.text)
                    .frame(maxWidth: .infinity).frame(height: 40)
                    .background(Capsule().fill(Theme.raised))
            }
            .buttonStyle(.plain)
        case .cloudOnly:
            let paused = item.remote.map(sources.isPaused) ?? false
            Button { if let r = item.remote { sources.download(r) } } label: {
                Label(paused ? "Reprendre" : "Télécharger", systemImage: paused ? "play.fill" : "icloud.and.arrow.down")
                    .font(Theme.display(13, .bold))
                    .foregroundStyle(palette.onPrimary)
                    .frame(maxWidth: .infinity).frame(height: 40)
                    .background(Capsule().fill(palette.primary))
            }
            .buttonStyle(.plain)
        case .downloading:
            let canCancel = sources.downloads[item.remote?.id ?? ""]?.cancellable ?? false
            let canPause = item.remote.map(sources.canPause) ?? false
            let isPausing = item.remote.map(sources.isPausing) ?? false
            HStack(spacing: 8) {
                if canPause || isPausing {
                    Button { if let r = item.remote { sources.pause(r) } } label: {
                        Label(isPausing ? "Pause…" : "Pause", systemImage: "pause.fill")
                            .font(Theme.display(13, .bold))
                            .foregroundStyle(Theme.text)
                            .frame(maxWidth: .infinity).frame(height: 40)
                            .background(Capsule().fill(Theme.raised))
                    }
                    .buttonStyle(.plain)
                    .disabled(!canPause || isPausing)
                }
                Button { if let r = item.remote { sources.cancel(r) } } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 13, weight: .bold))
                        .foregroundStyle(Theme.error)
                        .frame(width: 40, height: 40)
                        .background(Circle().fill(Theme.raised))
                }
                .buttonStyle(.plain)
                .disabled(!canCancel)
            }
        }
    }

    private func cycleTab(_ delta: Int) {
        let all = RootView.Tab.allCases
        guard let i = all.firstIndex(of: tab) else { return }
        let next = (i + delta + all.count) % all.count
        withAnimation(.snappy(duration: 0.18)) { tab = all[next] }
    }

    private func configureGamepad() {
        updateGamepadHandlers()
        gamepad.start()
    }

    private func updateGamepadHandlers() {
        gamepad.isActive = (shelf.playing == nil && shelf.sheet == nil)
        gamepad.onMove = { delta in
            guard tab == .library, AppActions.keysAreFree, shelf.preparing == nil else { return }
            let list = sortedItems
            guard !list.isEmpty else { return }
            let idx = list.firstIndex { $0.id == focused } ?? 0
            let next = (idx + delta + list.count) % list.count
            focused = list[next].id
        }
        gamepad.onTabDelta = { delta in
            guard AppActions.keysAreFree, shelf.preparing == nil else { return }
            cycleTab(delta)
        }
        gamepad.onPrimary = {
            guard tab == .library, AppActions.keysAreFree, shelf.preparing == nil, let cur = current else { return }
            switch cur.state {
            case .built where !chain.running && DeviceCompat.canRun:
                shelf.play(cur)
            case .notBuilt where (library.keysPresent || !cur.needsProdKeys) && DeviceCompat.canRun:
                shelf.build(cur, library: library, chain: chain, queue: queue)
            case .paused where !chain.running && DeviceCompat.canRun:
                shelf.resume(cur, library: library, chain: chain, queue: queue)
            case .cloudOnly:
                if let r = cur.remote { sources.download(r) }
            case .notBuilt:
                // the button is greyed: A says why instead of doing nothing
                shelf.notice = buildBlockedReason(cur)
            case .built, .paused:
                if let why = DeviceCompat.blockReason { shelf.notice = why }
            default:
                break
            }
        }
        gamepad.onDetails = {
            guard tab == .library, AppActions.keysAreFree, shelf.preparing == nil else { return }
            if let cur = current { shelf.sheet = cur }
        }
    }
}

@MainActor
private final class ConsoleGamepadController: ObservableObject {
    @Published private(set) var connected = false
    var isActive = false
    var onMove: ((Int) -> Void)?
    var onTabDelta: ((Int) -> Void)?
    var onPrimary: (() -> Void)?
    var onDetails: (() -> Void)?

    private var connectObs: NSObjectProtocol?
    private var disconnectObs: NSObjectProtocol?
    private var lastStickMove = Date.distantPast
    private var attached: [GCController] = []

    func start() {
        stop()
        attachAll()
        connectObs = NotificationCenter.default.addObserver(
            forName: .GCControllerDidConnect,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated { self?.attachAll() }
        }
        disconnectObs = NotificationCenter.default.addObserver(
            forName: .GCControllerDidDisconnect,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated { self?.attachAll() }
        }
    }

    func stop() {
        if let connectObs { NotificationCenter.default.removeObserver(connectObs) }
        if let disconnectObs { NotificationCenter.default.removeObserver(disconnectObs) }
        connectObs = nil
        disconnectObs = nil
        for c in attached {
            c.extendedGamepad?.valueChangedHandler = nil
            c.extendedGamepad?.dpad.left.pressedChangedHandler = nil
            c.extendedGamepad?.dpad.right.pressedChangedHandler = nil
            c.extendedGamepad?.leftThumbstick.xAxis.valueChangedHandler = nil
            c.extendedGamepad?.leftShoulder.pressedChangedHandler = nil
            c.extendedGamepad?.rightShoulder.pressedChangedHandler = nil
            c.extendedGamepad?.buttonA.pressedChangedHandler = nil
            c.extendedGamepad?.buttonY.pressedChangedHandler = nil
            c.extendedGamepad?.buttonMenu.pressedChangedHandler = nil
        }
        attached.removeAll()
    }

    private func attachAll() {
        for c in attached {
            c.extendedGamepad?.dpad.left.pressedChangedHandler = nil
            c.extendedGamepad?.dpad.right.pressedChangedHandler = nil
            c.extendedGamepad?.leftThumbstick.xAxis.valueChangedHandler = nil
            c.extendedGamepad?.leftShoulder.pressedChangedHandler = nil
            c.extendedGamepad?.rightShoulder.pressedChangedHandler = nil
            c.extendedGamepad?.buttonA.pressedChangedHandler = nil
            c.extendedGamepad?.buttonY.pressedChangedHandler = nil
            c.extendedGamepad?.buttonMenu.pressedChangedHandler = nil
        }
        let controllers = GCController.controllers().filter { $0.extendedGamepad != nil }
        attached = controllers
        connected = !controllers.isEmpty

        for c in controllers {
            c.handlerQueue = .main
            guard let pad = c.extendedGamepad else { continue }
            pad.dpad.left.pressedChangedHandler = { [weak self] _, _, pressed in
                guard pressed, let self, self.isActive else { return }
                self.onMove?(-1)
            }
            pad.dpad.right.pressedChangedHandler = { [weak self] _, _, pressed in
                guard pressed, let self, self.isActive else { return }
                self.onMove?(1)
            }
            pad.leftThumbstick.xAxis.valueChangedHandler = { [weak self] _, value in
                guard let self, self.isActive, abs(value) > 0.55 else { return }
                let now = Date()
                guard now.timeIntervalSince(self.lastStickMove) >= 0.22 else { return }
                self.lastStickMove = now
                self.onMove?(value > 0 ? 1 : -1)
            }
            pad.leftShoulder.pressedChangedHandler = { [weak self] _, _, pressed in
                guard pressed, let self, self.isActive else { return }
                self.onTabDelta?(-1)
            }
            pad.rightShoulder.pressedChangedHandler = { [weak self] _, _, pressed in
                guard pressed, let self, self.isActive else { return }
                self.onTabDelta?(1)
            }
            pad.buttonA.pressedChangedHandler = { [weak self] _, _, pressed in
                guard pressed, let self, self.isActive else { return }
                self.onPrimary?()
            }
            pad.buttonY.pressedChangedHandler = { [weak self] _, _, pressed in
                guard pressed, let self, self.isActive else { return }
                self.onDetails?()
            }
            pad.buttonMenu.pressedChangedHandler = { [weak self] _, _, pressed in
                guard pressed, let self, self.isActive else { return }
                self.onDetails?()
            }
        }
    }
}
