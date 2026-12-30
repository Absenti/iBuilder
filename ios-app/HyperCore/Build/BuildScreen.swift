import SwiftUI
import UIKit

// MARK: - The numbers the screen shows

/// The build's clock: the time left, the steps with their times, the lines of the live log.  `GameAppUi.BuildSteps` / `TimeLeft` / `LeftText` /
/// `Clock` / `KindOfLine` of the reference app, on this app's own stage numbers (the chain's `stage k/n`).
enum BuildClock {
    /// `4:12`, `0:02`, `1:03:20`
    static func clock(_ t: TimeInterval) -> String {
        let s = Int(max(0, t.rounded(.down)))
        return s >= 3600 ? String(format: "%ld:%02ld:%02ld", s / 3600, s % 3600 / 60, s % 60) : String(format: "%ld:%02ld", s / 60, s % 60)
    }

    /// `2 min 05 s`, the way the build's line says elapsed time
    static func elapsed(_ t: TimeInterval) -> String {
        let s = Int(max(0, t.rounded(.down)))
        if s < 60 { return String(localized: "\(s) s") }
        if s < 3600 { return String(localized: "\(s / 60) min \(String(format: "%02d", s % 60)) s") }
        return String(localized: "\(s / 3600) h \(String(format: "%02d", s % 3600 / 60)) min")
    }

    /// « ~3 min », « ~1 h 05 », « moins d'une minute »; « — » when it cannot be told yet
    static func left(_ t: TimeInterval?) -> String {
        guard let t else { return "—" }
        if t < 60 { return String(localized: "moins d'une minute") }
        if t < 3600 { return String(localized: "~\(Int((t / 60).rounded(.up))) min") }
        return String(localized: "~\(Int(t / 3600)) h \(String(format: "%02d", Int(t) % 3600 / 60))")
    }

    /// `(1234/5009 shaders)` in the stage text
    static func shaderCounter(_ text: String) -> (done: Int, total: Int)? {
        guard let r = text.range(of: #"\((\d+)/(\d+) shaders\)"#, options: .regularExpression) else { return nil }
        let nums = text[r].split { !$0.isNumber }.compactMap { Int($0) }
        return nums.count == 2 ? (nums[0], nums[1]) : nil
    }

    /// The time a build has left: while the shaders are translated, from their actual rolling compile pace (`ShaderPace`),
    /// regardless of stage index; else from the whole bar's pace once it is past 5 %.  nil when it cannot be told yet.
    static func estimate(stageText: String, fraction: Double, shaderPace: ChainRunner.ShaderPace, elapsed: TimeInterval, now: Date) -> (left: TimeInterval?, ratePerSec: Double?) {
        if let c = shaderCounter(stageText), c.total > c.done {
            if let est = shaderPace.estimate(done: c.done, total: c.total, now: now) {
                return (est.remaining, est.ratePerSec)
            }
            return (nil, nil)
        }
        if fraction >= 0.05, fraction < 1, elapsed > 10 { return (elapsed * (1 - fraction) / fraction, nil) }
        return (nil, nil)
    }

    enum LogKind { case info, stage, warning, error }

    static func kind(of line: String) -> LogKind {
        let l = line.trimmingCharacters(in: .whitespaces)
        if l.isEmpty { return .info }
        if l.hasPrefix("stage ") || l.hasPrefix("=== ") { return .stage }
        if l.contains("[RED]") || l.contains("FAILED") || l.contains("Traceback") || l.contains("Exception:") || l.lowercased().hasPrefix("error")
            || l.contains(" error:") || l.contains("could not be translated") { return .error }
        if l.contains("[ORANGE]") || l.localizedCaseInsensitiveContains("warning") || l.contains("[WARN]") || l.contains("refused") || l.contains("MISSING") { return .warning }
        return .info
    }
}

// MARK: - The screen

/// The build screen: the game, a large ring with how far the build is and the step in its middle, the five stages as chips (done with their time, now, next),
/// the time left and the memory, the last lines of the log (a tap opens it), and Pause / Annuler fixed at the bottom.  Reached from the « En cours » card.
/// `GameBuildViewController` of the reference app (design C); the wording is this app's French.
struct BuildScreen: View {
    /// the game it was opened on
    let item: ShelfItem
    @EnvironmentObject private var chain: ChainRunner
    @EnvironmentObject private var library: LibraryStore
    @EnvironmentObject private var queue: BuildQueue
    @EnvironmentObject private var shelf: Shelf

    var body: some View {
        BuildScreenContent(item: subject)
            // « Reprendre » on a hot phone asks here: the alert of the screen below this cover cannot show
            .modifier(HeatAlert(inCover: true))
            .onAppear { HeatGate.shared.coverUp = true }
            .onDisappear { HeatGate.shared.coverUp = false }
    }

    /// The game the chain's state is about: the one the screen was opened on, then the next of the queue once its build runs (`BuildScreenLogic.subject`).
    private var subject: ShelfItem {
        func container(_ i: ShelfItem) -> String? { i.fileName ?? i.external.map(\.containerName) }
        // a hot re-assembly has no container (`currentContainer` is still the last build's), and a play is no build
        let file = chain.lastRunWasReassembly ? nil : chain.currentContainer
        let tid = chain.lastRunWasPlay ? nil : chain.lastRunGameID
        let games = shelf.items(library: library, sources: SourceStore.shared, chain: chain, queue: queue) + [item]   // `item`: gone from the shelf since (hidden, deleted)
        if let i = BuildScreenLogic.subject(container: file, runGameID: tid, among: games.map { .init(titleID: $0.titleId, container: container($0)) }) { return games[i] }
        guard let file, !file.isEmpty, container(item) != nil else { return item }
        // a build of a game the shelf does not list: its file's name, never the previous game's
        return ShelfItem(id: "active-run", name: Shelf.clean((file as NSString).deletingPathExtension), titleId: tid, kind: "", size: 0, icon: nil,
                         state: chain.buildRunning ? .building : .notBuilt)
    }
}

private struct BuildScreenContent: View {
    let item: ShelfItem
    @EnvironmentObject private var chain: ChainRunner
    @EnvironmentObject private var library: LibraryStore
    @EnvironmentObject private var queue: BuildQueue
    @EnvironmentObject private var shelf: Shelf
    @Environment(\.dismiss) private var dismiss
    @State private var showLog = false
    @State private var confirmCancel = false
    @State private var notify = UIPrefs.notifyOnBuildEnd
    @State private var notifyDenied = false
    @State private var gentleBg = AppSettings.bool("build_gentle_bg", default: false)
    /// the ring never goes back within a run
    @State private var shown: Double = 0
    @State private var shownRun = -1
    @State private var info = ibuilder_address_space()
    @State private var haveInfo = false

    private var names: [String] {
        let base = [String(localized: "Lecture et profil"), String(localized: "Réécriture"), String(localized: "Shaders"), String(localized: "Assemblage et signature")]
        return chain.stageCount == 4 ? base : base + [String(localized: "Démarrage")]
    }
    private var chips: [String] {
        chain.stageCount == 4
            ? [String(localized: "Profil"), String(localized: "Réécriture"), String(localized: "Shaders"), String(localized: "Signature")]
            : [String(localized: "Lecture"), String(localized: "Réécriture"), String(localized: "Shaders"), String(localized: "Signature"), String(localized: "Jeu")]
    }
    private var paused: Bool {
        if chain.running { return false }
        // paused before the app was closed: the card knows it from the disk (`Shelf.items`), and no run of this launch was for its file
        if item.state == .paused && !ChainRunner.sameContainer(chain.currentContainer, item.fileName ?? item.external?.containerName) { return true }
        return chain.pausedContainer != nil && ChainRunner.sameContainer(chain.pausedContainer, chain.currentContainer)
    }
    /// The outcome of the last BUILD: a hot re-assembly's or a game play's `lastRC` says nothing about it.
    private var lastBuildRC: Int32? { (chain.lastRunWasReassembly || chain.lastRunWasPlay) ? nil : chain.lastRC }
    private var continuing: Bool { !chain.running && lastBuildRC == 75 }
    private var cancelled: Bool { !chain.running && lastBuildRC == 130 }
    private var failed: Bool { !chain.running && !paused && !continuing && (lastBuildRC ?? 0) != 0 && lastBuildRC != 130 }
    private var finishedOK: Bool { !chain.running && !paused && lastBuildRC == 0 }
    private var tooFew: TooFewShaders? { finishedOK ? item.titleId.flatMap { DrawNothing.tooFew(titleID: $0, flags: Engine.flags(titleId: $0)) } : nil }
    private var unsupported: Bool { finishedOK && item.titleId.map { DrawNothing.check(titleID: $0).unsupported } ?? false }

    var body: some View {
        let palette = CoverPalette.forItem(name: item.name, iconData: item.icon)
        return TimelineView(.periodic(from: .now, by: 1)) { ctx in
            let now = ctx.date
            ZStack(alignment: .bottom) {
                Theme.ground.ignoresSafeArea()
                    .overlay(
                        LinearGradient(colors: [palette.glow.opacity(0.28), .clear], startPoint: .top, endPoint: .center)
                            .ignoresSafeArea()
                    )
                ScrollView {
                    VStack(spacing: 18) {
                        top(now: now)
                        ring(now: now)
                        thermalBadge
                        chipsRow(now: now)
                        cards(now: now)
                        notices
                        liveLog
                        Color.clear.frame(height: 130)
                    }
                    .padding(.horizontal, Theme.inset).padding(.top, 8)
                    .frame(maxWidth: 560).frame(maxWidth: .infinity)
                }
                .scrollIndicators(.hidden)
                bottomBar
            }
        }
        .preferredColorScheme(.dark)
        .accessibilityIdentifier("build-screen")
        .sheet(isPresented: $showLog) { BuildLogSheet().environmentObject(chain) }
        .confirmationDialog("Annuler le build ?", isPresented: $confirmCancel, titleVisibility: .visible) {
            Button("Annuler le build", role: .destructive) { chain.stop(cancel: true) }
            Button("Continuer", role: .cancel) {}
        } message: {
            Text(verbatim: BuildScreenLogic.cancelText(stage: chain.stageIndex))
        }
        // the question was about the build that just ended: answered now, it would stop the next one
        .onChange(of: chain.runEndCount) { _, _ in confirmCancel = false }
        .alert(String(localized: "Notifications désactivées"), isPresented: $notifyDenied) {
            Button(String(localized: "Ouvrir les Réglages")) { BuildQueue.openSystemSettings() }
            Button(String(localized: "Fermer"), role: .cancel) {}
        } message: {
            Text(BuildQueue.permissionDeniedMessage)
        }
        .onAppear {
            haveInfo = ibuilder_address_space_info(&info) == 0
            gentleBg = AppSettings.bool("build_gentle_bg", default: false)
        }
    }

    // MARK: Parts

    private func top(now: Date) -> some View {
        HStack(spacing: 12) {
            Button { dismiss() } label: {
                Image(systemName: "chevron.down").font(.system(size: 15, weight: .bold)).foregroundStyle(Theme.text)
                    .frame(width: 40, height: 40).background(Circle().fill(Theme.raised))
            }
            .buttonStyle(.plain).accessibilityLabel("Revenir à la bibliothèque").accessibilityIdentifier("build-screen-close")
            CoverView(name: item.name, icon: item.icon, radius: 10, initialsSize: 14).frame(width: 40, height: 40)
            VStack(alignment: .leading, spacing: 1) {
                Text(item.name).font(Theme.display(16, .semibold)).foregroundStyle(Theme.text).lineLimit(1)
                Text(meta(now: now)).font(Theme.body(12)).foregroundStyle(Theme.muted).lineLimit(1)
            }
            Spacer(minLength: 0)
        }
    }

    private func meta(now: Date) -> String {
        var parts: [String] = []
        if !item.kind.isEmpty { parts.append(item.kind) }
        if item.size > 0 { parts.append(byteText(item.size)) }
        if let start = chain.startedAt, chain.running { parts.append(String(localized: "écoulé \(BuildClock.elapsed(now.timeIntervalSince(start)))")) }
        if let heat = BuildHeat.chip(BuildHeat.state), chain.running { parts.append("\(DeviceCompat.deviceWord) \(heat)") }
        return parts.joined(separator: " · ")
    }

    private var fraction: Double {
        if finishedOK { return 1 }
        // a stopped run keeps where it was (`stageFraction` is only reset by the next start): the screen opened on a paused build used to show 0 %
        return max(shown, chain.running || paused || continuing || failed || cancelled ? chain.stageFraction : 0)
    }

    private func ring(now: Date) -> some View {
        let side: CGFloat = 250
        let f = min(1, max(0.005, fraction))
        let palette = CoverPalette.forItem(name: item.name, iconData: item.icon)
        let color: Color = failed ? Theme.error : finishedOK ? Theme.ok : (paused || continuing || cancelled) ? Theme.warn : palette.primary
        return ZStack {
            Circle().stroke(Color.white.opacity(0.10), lineWidth: 14)
            Circle().trim(from: 0, to: f)
                .stroke(color, style: StrokeStyle(lineWidth: 14, lineCap: .round))
                .rotationEffect(.degrees(-90))
                .animation(.easeOut(duration: 0.6), value: f)
            VStack(spacing: 3) {
                Text(stepOf).font(Theme.body(12, .semibold)).foregroundStyle(Theme.muted).tracking(0.6)
                Text("\(Int((fraction * 100).rounded())) %").font(Theme.display(56, .bold)).foregroundStyle(Theme.text)
                    .minimumScaleFactor(0.6).lineLimit(1)
                Text(stepName).font(Theme.body(15, .semibold)).foregroundStyle(Theme.text).lineLimit(1)
                if !stepDetail.isEmpty {
                    Text(stepDetail).font(.system(size: 11, design: .monospaced)).foregroundStyle(Theme.muted).lineLimit(2).multilineTextAlignment(.center)
                }
            }
            .frame(width: side - 70)
        }
        .frame(width: side, height: side)
        .padding(.vertical, 4)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("\(stepOf), \(Int((fraction * 100).rounded())) pour cent, \(stepName)")
        .accessibilityIdentifier("build-ring")
        .onChange(of: chain.stageFraction) { _, v in bump(v) }
        .onChange(of: chain.stageIndex) { _, _ in bump(chain.stageFraction) }
        .onAppear { bump(chain.stageFraction) }
    }

    /// The ring only ever moves forward during one run.
    private func bump(_ v: Double) {
        let run = chain.runEndCount * 2 + (chain.running ? 1 : 0)
        if chain.running, chain.startedAt != nil, shownRun != chain.startedAt.map({ Int($0.timeIntervalSince1970) }) {
            shown = 0
            shownRun = chain.startedAt.map { Int($0.timeIntervalSince1970) } ?? run
        }
        if chain.running, v > shown { shown = v }
    }

    private var stepOf: String {
        if chain.running { return chain.stageCount > 0 ? String(localized: "ÉTAPE \(max(1, chain.stageIndex)) SUR \(chain.stageCount)") : String(localized: "DÉMARRAGE") }
        if continuing { return String(localized: "PRÊT À CONTINUER") }
        if paused { return String(localized: "EN PAUSE") }
        if cancelled { return String(localized: "ANNULÉ") }
        if failed { return String(localized: "ARRÊTÉ") }
        return finishedOK ? String(localized: "CONSTRUIT") : String(localized: "PRÊT")
    }

    private var stepName: String {
        if chain.running {
            if chain.stopRequest == 1 { return String(localized: "Pause en cours…") }
            if chain.stopRequest == 2 { return String(localized: "Annulation…") }
            let i = chain.stageIndex - 1
            return names.indices.contains(i) ? names[i] : String(localized: "Démarrage")
        }
        if continuing { return String(localized: "Étape 2 terminée") }
        if paused { return String(localized: "Reprise possible") }
        if cancelled { return String(localized: "Build annulé") }
        if failed { return String(localized: "Voir le log") }
        return unsupported ? String(localized: "Pas encore pris en charge") : String(localized: "Prêt à jouer")
    }

    private var stepDetail: String {
        guard chain.running else { return "" }
        if chain.stopRequest != 0, let wait = BuildScreenLogic.stopDetail(stage: chain.stageIndex) { return wait }
        if let c = BuildClock.shaderCounter(chain.stageText) { return String(localized: "\(c.done.formatted()) / \(c.total.formatted()) shaders") }
        return StageTextLogic.shown(chain.stageText)
    }

    private var thermalBadge: some View {
        let status = BuildHeat.buildStatus(BuildHeat.state)
        let tone: Color = switch status.level {
        case 0: Theme.ok
        case 1: Theme.accent
        case 2: Theme.warn
        default: Theme.error
        }
        return HStack(spacing: 6) {
            Image(systemName: status.symbol)
                .font(.system(size: 12, weight: .semibold))
            Text(status.text)
                .font(Theme.body(12, .semibold))
        }
        .foregroundStyle(tone)
        .padding(.horizontal, 12)
        .padding(.vertical, 6)
        .background(Capsule().fill(tone.opacity(0.15)))
        .overlay(Capsule().strokeBorder(tone.opacity(0.35), lineWidth: 1))
        .accessibilityIdentifier("build-thermal-badge")
    }

    private func chipsRow(now: Date) -> some View {
        HStack(spacing: 6) {
            ForEach(Array(chips.enumerated()), id: \.offset) { i, name in
                let n = i + 1
                let done = finishedOK || (chain.running || paused || continuing || failed) && n < chain.stageIndex
                let current = !finishedOK && n == chain.stageIndex && (chain.running || paused || continuing || failed)
                chip(name, done: done, current: current, time: stepTime(n, now: now, done: done))
            }
        }
        .frame(maxWidth: .infinity)
        .accessibilityElement(children: .contain)
    }

    private func stepTime(_ n: Int, now: Date, done: Bool) -> String? {
        guard let t0 = chain.stageStarts[n] else { return nil }
        guard done else { return nil }
        let end = BuildScreenLogic.stageEnd(n, starts: chain.stageStarts, runEnded: chain.running ? nil : chain.endedAt, now: now)
        return BuildClock.clock(end.timeIntervalSince(t0))
    }

    private func chip(_ name: String, done: Bool, current: Bool, time: String?) -> some View {
        Text(done && time != nil ? "\(name) \(time!)" : name)
            .font(Theme.body(11, current ? .semibold : .regular)).lineLimit(1).minimumScaleFactor(0.7)
            .padding(.horizontal, 9).frame(height: 28)
            .foregroundStyle(current ? Color.black : done ? Theme.text : Theme.muted)
            .background(Capsule().fill(current ? Theme.text : done ? Color.white.opacity(0.14) : .clear))
            .overlay(Capsule().strokeBorder(done || current ? .clear : Color.white.opacity(0.22)))
            .accessibilityLabel("\(name) : \(done ? String(localized: "fait") : current ? String(localized: "en cours") : String(localized: "à venir"))")
    }

    private func cards(now: Date) -> some View {
        let elapsed = chain.startedAt.map { now.timeIntervalSince($0) } ?? 0
        let est: (left: TimeInterval?, ratePerSec: Double?) = chain.running ? BuildClock.estimate(stageText: chain.stageText, fraction: fraction, shaderPace: chain.shaderPace, elapsed: elapsed, now: now) : (nil, nil)
        let left = est.left
        return HStack(alignment: .top, spacing: 10) {
            card("Temps restant") {
                Text(chain.running ? BuildClock.left(left) : finishedOK ? String(localized: "Terminé") : continuing ? String(localized: "À reprendre") : paused ? String(localized: "En pause") : cancelled ? String(localized: "Annulé") : failed ? String(localized: "Arrêté") : "—")
                    .font(Theme.display(22, .bold)).foregroundStyle(Theme.text).minimumScaleFactor(0.6).lineLimit(1)
                    .accessibilityIdentifier("build-time-left")
                Text(clockNote(left: left, rate: est.ratePerSec, now: now)).font(Theme.body(12)).foregroundStyle(Theme.muted).lineLimit(2)
            }
            card("Mémoire") {
                check(SigningInspector.current.increasedMemory(file: haveInfo ? info.increased_memory : -1) == true, "RAM débloquée", "RAM non débloquée")
                check(SigningInspector.current.extendedAddressing(file: haveInfo ? info.extended : -1) == true, "Adressage étendu", "Adressage non étendu")
                Text(chain.running ? Engine.memoryText : "").font(.system(size: 10, design: .monospaced)).foregroundStyle(Theme.muted).lineLimit(3)
                    .accessibilityIdentifier("build-memory-line")
            }
        }
    }

    private func clockNote(left: TimeInterval?, rate: Double?, now: Date) -> String {
        if chain.running {
            if let left {
                let end = String(localized: "fin vers \(now.addingTimeInterval(left).formatted(date: .omitted, time: .shortened))")
                if let rate, rate > 0 {
                    let pace = rate >= 10 ? "\(Int(rate.rounded())) sh/s" : rate >= 1 ? String(format: "%.1f sh/s", locale: .current, rate) : String(format: "%.1f s/sh", locale: .current, 1.0 / rate)
                    return "\(end) · \(pace)"
                }
                return end
            }
            return String(localized: "calculé dès que l'allure est connue")
        }
        if continuing { return String(localized: "redémarre l'app avant de reprendre pour libérer la mémoire") }
        if paused { return String(localized: "rien n'est jeté") }
        return ""
    }

    private func card<C: View>(_ title: LocalizedStringKey, @ViewBuilder _ content: () -> C) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(title).font(Theme.body(12)).foregroundStyle(Theme.muted)
            content()
        }
        .padding(14).frame(maxWidth: .infinity, alignment: .leading)
        .cardSurface(radius: 18)
    }

    private func check(_ ok: Bool, _ yes: LocalizedStringKey, _ no: LocalizedStringKey) -> some View {
        HStack(spacing: 6) {
            Text(verbatim: ok ? "✓" : "✗").font(Theme.display(13, .heavy)).foregroundStyle(ok ? Theme.ok : Theme.warn)
            Text(ok ? yes : no).font(Theme.body(13, .semibold)).foregroundStyle(Theme.text).lineLimit(1).minimumScaleFactor(0.7)
        }
    }

    @ViewBuilder private var notices: some View {
        VStack(spacing: 8) {
            if unsupported {
                noticeRow(String(localized: "Construit, mais pas encore pris en charge : \(DrawNothing.shortText)"), tint: Theme.warn)
            }
            if let tooFew { noticeRow(tooFew.shortText, tint: Theme.warn) }
            if continuing {
                noticeRow(String(localized: "Redémarre l'app avant de reprendre les shaders pour libérer un maximum de mémoire."), tint: Theme.warn)
            }
            if GPUNotice.applies, chain.running || paused || continuing {
                noticeRow(String(localized: "Ce GPU n'a pas de textures BC : elles sont décodées sur le processeur (plus lent, plus de mémoire)."), tint: Theme.warn)
            }
            if chain.running {
                noticeRow(String(localized: "Arrière-plan : \(BackgroundBuild.shared.status)"), tint: Theme.muted)
                Toggle(isOn: Binding(get: { gentleBg }, set: { on in
                    gentleBg = on
                    AppSettings.set("build_gentle_bg", bool: on)
                    ibuilder_set_gentle_build(on ? 1 : 0)
                    if on {
                        AppSettings.set("fast_build", bool: false)
                        ibuilder_set_fast_build(0)
                    }
                })) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("Mode doux en arrière-plan").font(Theme.body(13, .semibold)).foregroundStyle(Theme.text)
                        Text("Cœurs économes, 1 tâche et pause thermique actifs immédiatement.").font(Theme.body(11)).foregroundStyle(Theme.muted)
                    }
                }
                .toggleStyle(SwitchToggleStyle(tint: Theme.accent))
                .padding(.horizontal, 12).padding(.vertical, 8)
                .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Theme.surface))
            }
        }
    }

    private func noticeRow(_ text: String, tint: Color) -> some View {
        Text(text).font(Theme.body(12)).foregroundStyle(tint).fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var liveLog: some View {
        let lines = Array(chain.lines.suffix(8))
        return Button { showLog = true } label: {
            VStack(alignment: .leading, spacing: 8) {
                HStack {
                    Text("Log en direct").font(Theme.body(13, .semibold)).foregroundStyle(Theme.text)
                    Spacer()
                    Text("Ouvrir").font(Theme.body(13, .medium)).foregroundStyle(Theme.muted)
                    Image(systemName: "chevron.right").font(.system(size: 11, weight: .semibold)).foregroundStyle(Theme.muted)
                }
                if lines.isEmpty {
                    Text("Rien pour l'instant.").font(.system(size: 11.5, design: .monospaced)).foregroundStyle(Theme.muted)
                }
                ForEach(Array(lines.enumerated()), id: \.offset) { _, line in
                    let k = BuildClock.kind(of: line)
                    Text(line).font(.system(size: 11.5, weight: k == .error ? .semibold : .regular, design: .monospaced))
                        .foregroundStyle(k == .error ? Theme.error : k == .warning ? Theme.warn : Theme.muted)
                        .lineLimit(2).truncationMode(.tail).frame(maxWidth: .infinity, alignment: .leading)
                }
            }
            .padding(14).frame(maxWidth: .infinity, alignment: .leading)
            .background(RoundedRectangle(cornerRadius: 18, style: .continuous).fill(Color.black.opacity(0.35))
                .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).strokeBorder(Theme.line)))
        }
        .buttonStyle(.plain)
        .accessibilityLabel("Ouvrir le log de build").accessibilityIdentifier("build-live-log")
    }

    // MARK: The fixed bottom bar

    @ViewBuilder private var bottomBar: some View {
        VStack(spacing: 10) {
            if chain.running {
                HStack(spacing: 10) {
                    barButton(notify ? "Je serai prévenu" : "Me prévenir", notify ? "bell.fill" : "bell", .secondary, id: "build-notify") { toggleNotify() }
                    if !chain.lastRunWasReassembly {
                        barButton(chain.stopRequest == 1 ? "Pause…" : "Pause", "pause.fill", .secondary, enabled: chain.stopRequest == 0, id: "build-pause") { chain.stop(cancel: false) }
                    }
                }
                if !chain.lastRunWasReassembly {
                    barButton("Annuler le build", "xmark", .destructive, enabled: chain.stopRequest != 2, id: "build-cancel") { confirmCancel = true }
                }
            } else if paused || continuing {
                barButton("Reprendre", "play.fill", .primary, id: "build-primary") { resume() }
                HStack(spacing: 10) {
                    barButton("Log", "doc.text", .secondary, id: "build-log") { showLog = true }
                    barButton("Fermer", "chevron.down", .secondary, id: "build-close") { dismiss() }
                }
            } else if failed || cancelled {
                barButton("Voir le log", "doc.text", .primary, id: "build-primary") { showLog = true }
                barButton("Fermer", "chevron.down", .secondary, id: "build-close") { dismiss() }
            } else {
                if let built = builtItem {
                    barButton("Jouer", "play.fill", .primary, id: "build-primary") { dismiss(); shelf.play(built) }
                    barButton("Réglages & shaders", "bolt.fill", .secondary, id: "build-settings") { dismiss(); shelf.sheet = built }
                }
                barButton("Fermer", "chevron.down", .secondary, id: "build-close") { dismiss() }
            }
        }
        .padding(.horizontal, 18).padding(.top, 10).padding(.bottom, 10)
        .frame(maxWidth: .infinity)
        .background(LinearGradient(colors: [Theme.ground.opacity(0), Theme.ground.opacity(0.94), Theme.ground], startPoint: .top, endPoint: .center).ignoresSafeArea(edges: .bottom))
    }

    private enum Kind { case primary, secondary, destructive }

    private func barButton(_ title: LocalizedStringKey, _ symbol: String, _ kind: Kind, enabled: Bool = true, id: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Label(title, systemImage: symbol).font(Theme.display(16, .semibold))
                .frame(maxWidth: .infinity).frame(height: 52)
                .foregroundStyle(kind == .primary ? Color.black : kind == .destructive ? Theme.error : Theme.text)
                .background(Capsule().fill(kind == .primary ? Theme.accent : Theme.raised))
                .opacity(enabled ? 1 : 0.45)
        }
        .buttonStyle(.plain).disabled(!enabled).accessibilityIdentifier(id)
    }

    private var builtItem: ShelfItem? {
        guard finishedOK, let tid = item.titleId?.uppercased() else { return nil }
        return shelf.items(library: library, sources: SourceStore.shared, chain: chain, queue: queue)
            .first { $0.titleId?.uppercased() == tid && $0.state == .built }
    }

    private func toggleNotify() {
        if notify { notify = false; UIPrefs.notifyOnBuildEnd = false; return }
        BuildQueue.requestPermission { ok in notify = ok; UIPrefs.notifyOnBuildEnd = ok; notifyDenied = !ok }
    }

    private func resume() {
        shelf.resume(item, library: library, chain: chain, queue: queue)
    }
}
