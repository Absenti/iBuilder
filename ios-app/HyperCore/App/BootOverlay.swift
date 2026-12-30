import SwiftUI

/// « Préparation du jeu »: what the player sees while the host prepares the game before its first picture
/// (iBuilderRust `GameAppBootOverlay.cs`, patch 0055).
///
/// The host compiles the game's shader libraries and pipelines from its seed lists BEFORE the first frame (a cold
/// Metal cache: 50 s for 1 359 lines on a phone that never ran the game, several minutes for the 5 000 lines of
/// Mario Kart 8 Deluxe in a freshly installed app, device logs of 2026-11-19), and a black screen with « 0 fps »
/// looks like a hang.  So a panel says what is going on: the time since the game view came up, the number of shader
/// libraries compiled so far (the host's line `shader libraries from source: N compiled on this device`, logged
/// every 500) and the step the engine is at (`BootStepLogic`): the pipeline lists, the shader pairs, each with its count
/// and a bar, or the write of the archive. Without such a line (the log has none yet, or the game has no seed list)
/// there is no bar and no number: the panel never invents a progress. Once the steps are over it says that the game
/// starts, with no bar left standing at its end.
///
/// A step that lasts (`BootStepLogic.skipAfter`) can be skipped, with an engine that knows how (`mtl_prepare_skip`):
/// the game starts and builds the rest while it runs.
///
/// It goes away at the first picture (the host's `[bootprof] ... present #1:` line in `gameapp.guest.log`), or
/// after 30 minutes.  It takes no touch (a tap still reaches the game view and its controls), except for the skip and when the run ended WITHOUT booting (`fail`): the spinner is gone, the
/// card says why in plain words and has a button to leave (device log of 2026-11-30: a stale config made every launch fail while the panel kept saying « démarrage »).
/// Nor does it imply that shaders are compiling before the log has said so: with no `pipeline prepare` / `shader libraries` line it says « démarrage », and after
/// `quietAfter` seconds without such a line it says that nothing points to a preparation.
/// Tracks foreground-active elapsed time for `BootProgress` so iOS suspension does not trip the timeout.
struct BootActiveClock {
    static let maxTickStep: TimeInterval = 5
    static let timeoutSeconds = 1800

    private(set) var elapsed: TimeInterval = 0
    private var lastTick: Date?

    var seconds: Int { Int(elapsed) }
    var timedOut: Bool { seconds > Self.timeoutSeconds }

    mutating func reset(at now: Date = Date()) {
        elapsed = 0
        lastTick = now
    }

    /// Adds the wall-clock step since the previous tick, clamped to `maxTickStep` so a background jump counts as at most one tick window.
    @discardableResult
    mutating func advance(to now: Date = Date()) -> Int {
        if let prev = lastTick {
            let dt = now.timeIntervalSince(prev)
            elapsed += min(max(0, dt), Self.maxTickStep)
        }
        lastTick = now
        return seconds
    }

    /// Clears the anchor while the timer is stopped so time spent paused is not added on resume.
    mutating func pause() {
        lastTick = nil
    }
}

@MainActor
final class BootProgress: ObservableObject {
    @Published private(set) var seconds = 0
    @Published private(set) var compiled = 0
    /// what the engine does before the first picture; nil until its log has said it
    @Published private(set) var step: BootStep?
    /// the player asked to skip the steps
    @Published private(set) var skipped = false
    /// this engine can skip them; asked once a step is known (the engine is loaded by then)
    @Published private(set) var engineCanSkip = false
    @Published private(set) var visible = true
    /// the guest log has said something about the shader libraries or the pipelines (`shader libraries from source`, `pipeline prepare`): only then is the host known to be preparing them
    @Published private(set) var sawPreparation = false
    /// true when pipeline preparation before frame 0 is disabled (`pipeline_prepare_mode=none` or engine logged `DM_PSO_PREPARE=0`)
    @Published private(set) var noPrepare = false
    /// why the run ended without a game, in plain French; nil while the boot is under way
    @Published private(set) var failure: String?

    /// Seconds without a preparation line after which the panel stops saying « démarrage » only.
    static let quietAfter = 20

    private var timer: Timer?
    private var presented = false
    private var scanInFlight = false
    private var clock = BootActiveClock()
    private var stepsBegan: Date?   // the first step the log spoke of
    private var offset: UInt64 = 0
    private let logURL: URL

    /// A scripted run: `-bootOverlayDemo` keeps the panel (and fakes a few counters) so a screenshot can show it without a game.
    private let demo = ProcessInfo.processInfo.arguments.contains("-bootOverlayDemo")

    init(logURL: URL = RunJournal.guestLog) {
        self.logURL = logURL
        offset = (try? FileManager.default.attributesOfItem(atPath: logURL.path)[.size] as? UInt64) ?? 0
        noPrepare = !demo && PipelinePrebuildLogic.prepareMode(raw: AppSettings.string(PipelinePrebuildLogic.prepareModeKey)) == .none
    }

    func start() {
        guard timer == nil else { return }
        timer = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in
            Task { @MainActor in self?.tick() }
        }
        tick()
    }

    func stop() {
        timer?.invalidate()
        timer = nil
        clock.pause()
    }

    /// The chain's run ended without a game on screen: no spinner, no timer, the reason shown.
    func fail(_ reason: String) {
        guard !presented else { return }   // a picture was shown: this is not a boot that failed
        stop()
        failure = reason
        withAnimation(.easeOut(duration: 0.2)) { visible = true }
    }

    /// The failure is gone: another launch has begun on this screen (or the one shown was the launch before's).  The panel starts again with it.
    func retry() {
        guard failure != nil else { return }
        failure = nil
        clock.reset()
        seconds = 0
        compiled = 0
        step = nil
        stepsBegan = nil
        skipped = false
        sawPreparation = false
        noPrepare = !demo && PipelinePrebuildLogic.prepareMode(raw: AppSettings.string(PipelinePrebuildLogic.prepareModeKey)) == .none
        offset = (try? FileManager.default.attributesOfItem(atPath: logURL.path)[.size] as? UInt64) ?? 0
        visible = true
        start()
    }

    private func tick() {
        seconds = clock.advance()
        if demo {
            compiled = min(2400, seconds * 37)
            show(.lists(done: min(5012, seconds * 41), total: 5012))
            return
        }
        if clock.timedOut { hide(); return }
        guard !scanInFlight else { return }
        scanInFlight = true
        let url = logURL
        let curOffset = offset
        Task.detached(priority: .utility) { [weak self] in
            let delta = Self.scanChunk(logURL: url, offset: curOffset)
            await MainActor.run {
                guard let self else { return }
                self.scanInFlight = false
                guard !self.presented, self.failure == nil else { return }
                self.offset = delta.nextOffset
                if delta.noPrepare { self.noPrepare = true }
                if delta.sawPreparation && !self.sawPreparation { self.sawPreparation = true }
                if delta.maxCompiled > self.compiled { self.compiled = delta.maxCompiled }
                if let s = delta.step {
                    if s.blocks { self.noPrepare = false }
                    self.show(s)
                }
                if delta.firstPresent {
                    self.presented = true
                    self.hide()
                }
            }
        }
    }

    private func show(_ said: BootStep) {
        let s = BootStepLogic.next(step, said)
        if s != step { step = s }
        if stepsBegan == nil { stepsBegan = Date(); engineCanSkip = demo || InGameLiveBridge.canSkipPreparation }
    }

    var offersSkip: Bool {
        failure == nil && BootStepLogic.offersSkip(step: step, seconds: stepsBegan.map { Int(Date().timeIntervalSince($0)) } ?? 0, engineCan: engineCanSkip, asked: skipped)
    }

    /// The game does not wait any longer. An answer of « no step under way » is as good: the game is starting by itself.
    func skip() {
        guard !skipped else { return }
        skipped = true
        let cut = !demo && InGameLiveBridge.skipPreparation()
        RunJournal.app("préparation avant la première image : passée par le joueur après \(seconds) s (\(cut ? "le moteur l'arrête" : "déjà finie"))")
    }

    private func hide() {
        stop()
        withAnimation(.easeOut(duration: 0.3)) { visible = false }
    }

    private struct ScanDelta: Sendable {
        var nextOffset: UInt64
        var sawPreparation = false
        var noPrepare = false
        var maxCompiled = 0
        var step: BootStep?
        var firstPresent = false
    }

    /// Reads and parses new guest-log lines off the main thread; returns only the counters.
    nonisolated private static func scanChunk(logURL: URL, offset initialOffset: UInt64) -> ScanDelta {
        var delta = ScanDelta(nextOffset: initialOffset)
        guard let h = try? FileHandle(forReadingFrom: logURL) else { return delta }
        defer { try? h.close() }
        let size = (try? h.seekToEnd()) ?? 0
        var off = initialOffset
        if size < off { off = 0 }                                    // the log was started again
        if size - off > 2 << 20 { off = size - (2 << 20) }           // never read more than 2 MB at once
        try? h.seek(toOffset: off)
        let data = (try? h.readToEnd()) ?? Data()
        delta.nextOffset = off
        guard !data.isEmpty else { return delta }
        // Only advance `offset` through the last complete line (`\n`) so a line split across ticks
        // (including `present #1:` or `pipeline prepare:`) is never missed.
        let chunk: Data
        if let lastNewline = data.lastIndex(of: 0x0A) {
            let end = data.index(after: lastNewline)
            delta.nextOffset = off + UInt64(data.distance(from: data.startIndex, to: end))
            chunk = data[..<end]
        } else if data.count >= (2 << 20) {
            delta.nextOffset = off + UInt64(data.count)
            chunk = data
        } else {
            return delta
        }
        let text = String(decoding: chunk, as: UTF8.self)
        if text.contains("pipeline prepare") || text.contains("shader libraries") {
            delta.sawPreparation = true
        }
        if let r = compiledRegex {
            for m in r.matches(in: text, range: NSRange(text.startIndex..., in: text)) {
                if let g = Range(m.range(at: 1), in: text), let n = Int(text[g]) {
                    delta.maxCompiled = max(delta.maxCompiled, n)
                }
            }
        }
        delta.noPrepare = BootStepLogic.hasNoPrepare(in: text)
        delta.step = BootStepLogic.last(in: text)
        delta.firstPresent = text.contains("present #1:") || text.contains("present #1 ")
        return delta
    }

    nonisolated private static let compiledRegex = try? NSRegularExpression(pattern: #"shader libraries from source: (\d+) compiled"#)

    var title: String {
        if failure != nil { return String(localized: "Le jeu n'a pas démarré") }
        if noPrepare { return String(localized: "Démarrage du jeu  \(seconds / 60):\(String(format: "%02d", seconds % 60))") }
        return String(localized: "Préparation du jeu  \(seconds / 60):\(String(format: "%02d", seconds % 60))")
    }

    var detail: String {
        if let failure { return failure }
        if noPrepare { return String(localized: "démarrage.") }
        if skipped { return String(localized: "Le jeu démarre, le reste se prépare pendant la partie.") }
        if step == .starting { return String(localized: "démarrage.") }
        // whole sentences, full stop included: the punctuation is the translator's (a Chinese full stop is not a Latin one)
        if compiled == 1 { return String(localized: "1 bibliothèque compilée pour l'instant.") }
        if compiled > 0 { return String(localized: "\(compiled) bibliothèques compilées pour l'instant.") }
        if sawPreparation || seconds < Self.quietAfter { return String(localized: "démarrage.") }
        return String(localized: "Le jeu démarre, mais rien n'indique encore une préparation de shaders.")
    }

    /// The pipelines' progress, only once the log has said it.
    var stepFraction: Double? { (skipped || noPrepare) ? nil : step?.count.map { min(1, Double($0.done) / Double($0.total)) } }
    var stepLine: String? {
        guard !skipped, !noPrepare else { return nil }
        switch step {
        case .lists(let done, let total)?: return String(localized: "\(grouped(done)) / \(grouped(total)) pipelines préparés")
        case .pairs(let done, let total)?: return String(localized: "\(grouped(done)) / \(grouped(total)) paires de shaders préparées")
        case .writing(1)?: return String(localized: "Enregistrement d'un pipeline sur l'appareil…")
        case .writing(let n)?: return String(localized: "Enregistrement de \(grouped(n)) pipelines sur l'appareil…")
        case .starting?, nil: return nil
        }
    }

    /// The first-launch explanation, only once the log has shown the host preparing shaders: before that it would be a guess.
    var showsNote: Bool { failure == nil && !noPrepare && !skipped && step != .starting && (sawPreparation || compiled > 0 || step != nil) }

    var note: String {
        offersSkip
            ? String(localized: "Tu peux passer : le jeu démarre et prépare le reste pendant la partie, avec des saccades ou des objets en retard.")
            : String(localized: "Le jeu prépare ses shaders avant la première image. C'est plus long la première fois, quelques secondes ensuite.")
    }
}

struct BootOverlay: View {
    /// The picture is on an external display: this screen is the controller, its « sur la TV » cover is in the middle, the panel goes below it.
    var onDisplay = false
    /// The chain's run ended without booting (nil while it is under way): the reason, in plain French.
    var failure: String?
    /// The card's button leaves the player, by the player's own way out (`PlayerView.onQuit`): closing the cover alone left a flag doctor's test armed and the relaunch marker set.
    let onClose: () -> Void
    @StateObject private var progress = BootProgress()

    @ViewBuilder private var cardInfo: some View {
        VStack(spacing: 8) {
            if progress.failure == nil {
                ProgressView().progressViewStyle(.circular).tint(.white)
            } else {
                Image(systemName: "exclamationmark.triangle.fill").font(.system(size: 26)).foregroundStyle(.yellow)
            }
            Text(progress.title).font(Theme.display(17, .bold)).foregroundStyle(.white)
                .monospacedDigit()
            Text(progress.detail).font(Theme.body(13)).foregroundStyle(Color.white.opacity(0.85))
                .multilineTextAlignment(.center).fixedSize(horizontal: false, vertical: true)
            if let f = progress.stepFraction {
                ProgressView(value: f).progressViewStyle(.linear).tint(.white).padding(.horizontal, 8)
            }
            if let line = progress.stepLine {
                Text(verbatim: line).font(Theme.body(13, .semibold)).monospacedDigit().foregroundStyle(Color.white.opacity(0.85))
            }
            if progress.showsNote {
                Text(progress.note).font(Theme.body(13)).foregroundStyle(Color.white.opacity(0.85))
                    .multilineTextAlignment(.center).fixedSize(horizontal: false, vertical: true)
            }
        }
        .frame(maxWidth: .infinity)
    }

    var body: some View {
        GeometryReader { geo in
            Group {
                if progress.visible {
                    VStack(spacing: 8) {
                        // Scroll only when the body exceeds the remaining height so short cards stay compact
                        // while action buttons stay pinned and reachable on SE / AX3+.
                        ViewThatFits(in: .vertical) {
                            cardInfo
                            ScrollView(.vertical, showsIndicators: true) {
                                cardInfo
                            }
                        }
                        if progress.offersSkip {
                            Button { progress.skip() } label: {
                                Text("Passer").font(Theme.body(15, .semibold)).padding(.horizontal, 22).padding(.vertical, 8)
                            }
                            .buttonStyle(.borderedProminent).tint(.white).foregroundStyle(.black)
                            .layoutPriority(1)
                            .accessibilityIdentifier("boot-overlay-skip")
                        }
                        if progress.failure != nil {
                            Button(action: onClose) {
                                Text("Fermer").font(Theme.body(15, .semibold)).padding(.horizontal, 22).padding(.vertical, 8)
                            }
                            .buttonStyle(.borderedProminent).tint(.white).foregroundStyle(.black)
                            .layoutPriority(1)
                            .accessibilityIdentifier("boot-overlay-leave")
                        }
                    }
                    .padding(16)
                    .frame(maxWidth: 380, maxHeight: max(120, geo.size.height - 48))
                    .background(RoundedRectangle(cornerRadius: 16, style: .continuous).fill(Color.black.opacity(0.72)))
                    .padding(24)
                    .transition(.opacity)
                    .accessibilityElement(children: progress.failure == nil && !progress.offersSkip ? .combine : .contain)   // « Fermer » and « Passer » stay buttons of their own
                    .accessibilityIdentifier("boot-overlay")
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: onDisplay ? .bottom : .center)
        }
        .allowsHitTesting(progress.failure != nil || progress.offersSkip)
        .onAppear { progress.start(); if let failure { progress.fail(failure) } }
        .onChange(of: failure) { _, reason in if let reason { progress.fail(reason) } else { progress.retry() } }
        .onDisappear { progress.stop() }
    }
}
