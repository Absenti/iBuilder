import SwiftUI

/// « Préparation du jeu »: what the player sees while the host prepares the game before its first picture
/// (iBuilderRust `GameAppBootOverlay.cs`, patch 0055).
///
/// The host compiles the game's shader libraries and pipelines from its seed lists BEFORE the first frame (a cold
/// Metal cache: 50 s for 1 359 lines on a phone that never ran the game, several minutes for the 5 000 lines of
/// Mario Kart 8 Deluxe in a freshly installed app, device logs of 2026-11-19), and a black screen with « 0 fps »
/// looks like a hang.  So a panel says what is going on: the time since the game view came up, the number of shader
/// libraries compiled so far (the host's line `shader libraries from source: N compiled on this device`, logged
/// every 500) and how far the pipelines are (`pipeline prepare: X of N lines done after …`, and the closing
/// `pipeline prepare: N lines (…) in … s`): « X / N pipelines préparés » with a bar. Without such a line (the log has
/// none yet, or the game has no seed list) there is no bar and no number: the panel never invents a progress.
/// The line `pipeline prepare: head X of Y lines done` is the first part of the list on its own (its Y is not the
/// whole list's N): it is not shown as progress.
///
/// It goes away at the first picture (the host's `[bootprof] ... present #1:` line in `gameapp.guest.log`), or
/// after 30 minutes.  It takes no touch (a tap still reaches the game view and its controls), except when the run ended WITHOUT booting (`fail`): the spinner is gone, the
/// card says why in plain words and has a button to leave (device log of 2026-11-30: a stale config made every launch fail while the panel kept saying « démarrage »).
/// Nor does it imply that shaders are compiling before the log has said so: with no `pipeline prepare` / `shader libraries` line it says « démarrage », and after
/// `quietAfter` seconds without such a line it says that nothing points to a preparation.
@MainActor
final class BootProgress: ObservableObject {
    @Published private(set) var seconds = 0
    @Published private(set) var compiled = 0
    @Published private(set) var lines = 0
    /// pipelines prepared so far, of `lines`; both 0 until a `pipeline prepare: X of N lines` line was read
    @Published private(set) var prepared = 0
    @Published private(set) var visible = true
    /// the guest log has said something about the shader libraries or the pipelines (`shader libraries from source`, `pipeline prepare`): only then is the host known to be preparing them
    @Published private(set) var sawPreparation = false
    /// why the run ended without a game, in plain French; nil while the boot is under way
    @Published private(set) var failure: String?

    /// Seconds without a preparation line after which the panel stops saying « démarrage » only.
    static let quietAfter = 20

    private var timer: Timer?
    private var presented = false
    private var scanInFlight = false
    private var started = Date()
    private var offset: UInt64 = 0
    private let logURL: URL

    /// A scripted run: `-bootOverlayDemo` keeps the panel (and fakes a few counters) so a screenshot can show it without a game.
    private let demo = ProcessInfo.processInfo.arguments.contains("-bootOverlayDemo")

    init(logURL: URL = RunJournal.guestLog) {
        self.logURL = logURL
        offset = (try? FileManager.default.attributesOfItem(atPath: logURL.path)[.size] as? UInt64) ?? 0
    }

    func start() {
        guard timer == nil else { return }
        timer = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in
            Task { @MainActor in self?.tick() }
        }
        tick()
    }

    func stop() { timer?.invalidate(); timer = nil }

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
        started = Date()
        compiled = 0
        lines = 0
        prepared = 0
        sawPreparation = false
        offset = (try? FileManager.default.attributesOfItem(atPath: logURL.path)[.size] as? UInt64) ?? 0
        visible = true
        start()
    }

    private func tick() {
        seconds = Int(Date().timeIntervalSince(started))
        if demo {
            compiled = min(2400, seconds * 37)
            lines = 5012
            prepared = min(lines, seconds * 41)
            return
        }
        if seconds > 1800 { hide(); return }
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
                if delta.sawPreparation && !self.sawPreparation { self.sawPreparation = true }
                if delta.maxCompiled > self.compiled { self.compiled = delta.maxCompiled }
                if let p = delta.progress {
                    if p.total != self.lines { self.prepared = 0; self.lines = p.total }
                    let nextPrep = max(self.prepared, min(p.done, p.total))
                    if nextPrep != self.prepared { self.prepared = nextPrep }
                }
                if delta.firstPresent {
                    self.presented = true
                    self.hide()
                }
            }
        }
    }

    private func hide() {
        stop()
        withAnimation(.easeOut(duration: 0.3)) { visible = false }
    }

    private struct ScanDelta: Sendable {
        var nextOffset: UInt64
        var sawPreparation = false
        var maxCompiled = 0
        var progress: (done: Int, total: Int)?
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
        delta.progress = pipelineProgress(in: text)
        delta.firstPresent = text.contains("present #1:") || text.contains("present #1 ")
        return delta
    }

    nonisolated private static let compiledRegex = try? NSRegularExpression(pattern: #"shader libraries from source: (\d+) compiled"#)
    nonisolated private static let progressRegex = try? NSRegularExpression(pattern: #"pipeline prepare: (\d+) of (\d+) lines"#)
    nonisolated private static let finishedRegex = try? NSRegularExpression(pattern: #"pipeline prepare: (\d+) lines \("#)

    /// The last pipeline progress in `text`: `pipeline prepare: X of N lines done after …` gives (X, N), the closing `pipeline prepare: N lines (…) in … s` gives (N, N). `head X of Y lines done` has
    /// no `pipeline prepare: <digit>` and is not matched. nil when the text has neither.
    nonisolated static func pipelineProgress(in text: String) -> (done: Int, total: Int)? {
        var best: (at: Int, done: Int, total: Int)?
        let whole = NSRange(text.startIndex..., in: text)
        func int(_ m: NSTextCheckingResult, _ i: Int) -> Int? { Range(m.range(at: i), in: text).flatMap { Int(text[$0]) } }
        for m in progressRegex?.matches(in: text, range: whole) ?? [] {
            if let x = int(m, 1), let n = int(m, 2), n > 0, m.range.location >= (best?.at ?? 0) { best = (m.range.location, x, n) }
        }
        for m in finishedRegex?.matches(in: text, range: whole) ?? [] {
            if let n = int(m, 1), n > 0, m.range.location >= (best?.at ?? 0) { best = (m.range.location, n, n) }
        }
        return best.map { ($0.done, $0.total) }
    }

    var title: String {
        if failure != nil { return String(localized: "Le jeu n'a pas démarré") }
        return String(localized: "Préparation du jeu  \(seconds / 60):\(String(format: "%02d", seconds % 60))")
    }

    var detail: String {
        if let failure { return failure }
        // whole sentences, full stop included: the punctuation is the translator's (a Chinese full stop is not a Latin one)
        if compiled == 1 { return String(localized: "1 bibliothèque compilée pour l'instant.") }
        if compiled > 0 { return String(localized: "\(compiled) bibliothèques compilées pour l'instant.") }
        if sawPreparation || seconds < Self.quietAfter { return String(localized: "démarrage.") }
        return String(localized: "Le jeu démarre, mais rien n'indique encore une préparation de shaders.")
    }

    /// The pipelines' progress, only once the log has said it.
    var pipelineFraction: Double? { lines > 0 ? min(1, Double(prepared) / Double(lines)) : nil }
    var pipelineLine: String? { lines > 0 ? String(localized: "\(grouped(prepared)) / \(grouped(lines)) pipelines préparés") : nil }

    /// The first-launch explanation, only once the log has shown the host preparing shaders: before that it would be a guess.
    var showsNote: Bool { failure == nil && (sawPreparation || compiled > 0 || lines > 0) }

    var note: String {
        String(localized: "Le jeu prépare ses shaders avant la première image. C'est plus long la première fois, quelques secondes ensuite.")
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

    var body: some View {
        Group {
            if progress.visible {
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
                    if let f = progress.pipelineFraction, let line = progress.pipelineLine {
                        ProgressView(value: f).progressViewStyle(.linear).tint(.white).padding(.horizontal, 8)
                        Text(verbatim: line).font(Theme.body(13, .semibold)).monospacedDigit().foregroundStyle(Color.white.opacity(0.85))
                    }
                    if progress.showsNote {
                        Text(progress.note).font(Theme.body(13)).foregroundStyle(Color.white.opacity(0.85))
                            .multilineTextAlignment(.center).fixedSize(horizontal: false, vertical: true)
                    }
                    if progress.failure != nil {
                        Button(action: onClose) {
                            Text("Fermer").font(Theme.body(15, .semibold)).padding(.horizontal, 22).padding(.vertical, 8)
                        }
                        .buttonStyle(.borderedProminent).tint(.white).foregroundStyle(.black)
                        .accessibilityIdentifier("boot-overlay-leave")
                    }
                }
                .padding(16)
                .frame(maxWidth: 380)
                .background(RoundedRectangle(cornerRadius: 16, style: .continuous).fill(Color.black.opacity(0.72)))
                .padding(24)
                .transition(.opacity)
                .accessibilityElement(children: .combine)
                .accessibilityIdentifier("boot-overlay")
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: onDisplay ? .bottom : .center)
        .allowsHitTesting(progress.failure != nil)
        .onAppear { progress.start(); if let failure { progress.fail(failure) } }
        .onChange(of: failure) { _, reason in if let reason { progress.fail(reason) } else { progress.retry() } }
        .onDisappear { progress.stop() }
    }
}
