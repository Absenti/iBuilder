import Foundation
import SwiftUI

/// What the phone's thermal state means for a build, as the reference app reads it (`BuildHeat`, `GameAppQueue.cs`):
/// 0 nominal, 1 fair, 2 serious, 3 critical.  While a build runs the app writes `Documents/gameapp.thermal`
/// (`BuildQueue.writeHeat`) and the chain's thermal gate stops starting new work at serious; this file is the other
/// half, before a build or a play starts.
enum BuildHeat {
    static let serious = 2

    /// `-fakeThermal 2 [-fakeThermalCoolAfter 45]` (launch arguments, so only a developer can pass them): a hot phone for
    /// the simulator, which has none; the state falls back to nominal that many seconds after launch.
    private static let launched = Date()
    private static var fake: Int? {
        let d = UserDefaults.standard
        guard d.object(forKey: "fakeThermal") != nil else { return nil }
        let after = d.integer(forKey: "fakeThermalCoolAfter")
        if after > 0, Date().timeIntervalSince(launched) > Double(after) { return 0 }
        return min(max(d.integer(forKey: "fakeThermal"), 0), 3)
    }

    static var state: Int {
        if let fake { return fake }
        switch ProcessInfo.processInfo.thermalState {
        case .nominal: return 0
        case .fair: return 1
        case .serious: return 2
        default: return 3
        }
    }

    /// Ask before starting when the phone is already hot.
    static func shouldAsk(_ state: Int) -> Bool { state >= serious }

    /// « Attendre » ends when it is back to fair or nominal.
    static func coolEnough(_ state: Int) -> Bool { state <= 1 }

    /// The quiet note on the build screen: nothing while nominal.
    static func chip(_ state: Int) -> String? {
        switch state {
        case 1: return String(localized: "tiède")
        case 2: return String(localized: "chaud")
        case 3...: return String(localized: "très chaud : pas de nouveau travail")
        default: return nil
        }
    }

    /// Short thermal label used in notification bar and lock screen progress.
    static func shortLabel(_ state: Int) -> String {
        switch state {
        case 1: return String(localized: "Tiède")
        case 2: return String(localized: "Chaud")
        case 3...: return String(localized: "Critique")
        default: return String(localized: "Nominal")
        }
    }

    /// Detailed thermal status badge displayed under the build ring.
    static func buildStatus(_ state: Int) -> (text: String, symbol: String, level: Int) {
        switch state {
        case 1: return (String(localized: "Tiède"), "thermometer.medium", 1)
        case 2: return (String(localized: "Chaud · ralentissement"), "thermometer.high", 2)
        case 3...: return (String(localized: "Critique · pause auto"), "thermometer.sun.fill", 3)
        default: return (String(localized: "Nominal"), "thermometer.low", 0)
        }
    }

    /// `Documents/gameapp.thermal`: « <state> <lowperf> », read by the chain.
    static func line(state: Int, lowPerformance: Bool) -> String { "\(min(max(state, 0), 3)) \(lowPerformance ? 1 : 0)\n" }
}

/// « Contrôle de chaleur »: before a build, a resume, a queue step or a play on a hot phone, ask whether to wait.
/// « Attendre » keeps the action until the phone is back to fair or nominal (the system's notification, and a 2 s
/// look as well: the notification is not delivered while the app is suspended); « Démarrer quand même » runs it now.
@MainActor
final class HeatGate: ObservableObject {
    static let shared = HeatGate()

    struct Ask: Identifiable {
        let id = UUID()
        let what: String
        let action: () -> Void
        let cancelled: (() -> Void)?
    }

    struct Waiter: Identifiable {
        let id = UUID()
        let what: String
        let action: () -> Void
        let cancelled: (() -> Void)?
    }

    @Published var ask: Ask?
    @Published private(set) var waiters: [Waiter] = []
    /// the state seen at the last look (so the card follows it)
    @Published private(set) var thermal = 0
    private var timer: Timer?
    private var observer: NSObjectProtocol?

    var currentChip: String? { BuildHeat.chip(BuildHeat.state) }

    /// Runs `action` now unless the phone is hot, in which case the alert asks.  `cancelled`: « Annuler », in the alert or in the wait that follows it.
    func gate(_ what: String, cancelled: (() -> Void)? = nil, _ action: @escaping () -> Void) {
        guard BuildHeat.shouldAsk(BuildHeat.state) else { action(); return }
        ask = Ask(what: what, action: action, cancelled: cancelled)
        RunJournal.app("chaleur : l'iPhone est chaud (état \(BuildHeat.state)), « \(what) » demande avant de démarrer")
    }

    func startAnyway() {
        guard let a = ask else { return }
        ask = nil
        waiters.removeAll { $0.what.caseInsensitiveCompare(a.what) == .orderedSame }
        if waiters.isEmpty { unwatch() }
        RunJournal.app("chaleur : « \(a.what) » démarre quand même")
        a.action()
    }

    func wait() {
        guard let a = ask else { return }
        ask = nil
        whenCool(a.what, cancelled: a.cancelled, a.action)
    }

    /// The alert closed with no answer that goes on.  The other two buttons take `ask` first.
    func cancelAsk(_ id: UUID) {
        guard let a = ask, a.id == id else { return }
        ask = nil
        a.cancelled?()
    }

    /// Runs `action` when the thermal state is back to fair or nominal (now, if it already is).
    func whenCool(_ what: String, cancelled: (() -> Void)? = nil, _ action: @escaping () -> Void) {
        if BuildHeat.coolEnough(BuildHeat.state) { action(); return }
        thermal = BuildHeat.state
        waiters.append(Waiter(what: what, action: action, cancelled: cancelled))
        RunJournal.app("chaleur : « \(what) » attend que l'iPhone refroidisse (il démarre tout seul à tiède ou nominal)")
        watch()
    }

    func cancelWaiting() {
        let gone = waiters
        waiters = []
        unwatch()
        gone.forEach { $0.cancelled?() }
        RunJournal.app("chaleur : attente annulée")
    }

    private func watch() {
        guard timer == nil else { return }
        observer = NotificationCenter.default.addObserver(forName: ProcessInfo.thermalStateDidChangeNotification, object: nil, queue: .main) { [weak self] _ in
            Task { @MainActor in self?.check() }
        }
        timer = Timer.scheduledTimer(withTimeInterval: 2, repeats: true) { [weak self] _ in
            Task { @MainActor in self?.check() }
        }
    }

    private func unwatch() {
        timer?.invalidate(); timer = nil
        if let observer { NotificationCenter.default.removeObserver(observer) }
        observer = nil
    }

    private func check() {
        guard !waiters.isEmpty else { unwatch(); return }
        thermal = BuildHeat.state
        guard BuildHeat.coolEnough(BuildHeat.state) else { return }
        let ready = waiters
        waiters = []
        unwatch()
        RunJournal.app("chaleur : refroidi, démarrage")
        // one at a time: a build and a game that waited together must each see the other (`busyElsewhere` follows a moment later), or the game's screen opens over the build
        for (i, w) in ready.enumerated() {
            if i == 0 { w.action() } else { DispatchQueue.main.asyncAfter(deadline: .now() + 0.5 * Double(i), execute: w.action) }
        }
    }
}

/// The alert, one per app (RootView).
struct HeatAlert: ViewModifier {
    @ObservedObject private var gate = HeatGate.shared

    func body(content: Content) -> some View {
        content.alert("Contrôle de chaleur", isPresented: Binding(get: { gate.ask != nil }, set: { shown in
            // the setter can run before the tapped button's action: the question is dropped once the tap is over
            guard !shown, let id = gate.ask?.id else { return }
            DispatchQueue.main.async { gate.cancelAsk(id) }
        })) {
            Button("Démarrer quand même", role: .destructive) { gate.startAnyway() }
            Button("Attendre") { gate.wait() }
            Button("Annuler", role: .cancel) { if let id = gate.ask?.id { gate.cancelAsk(id) } }
        } message: {
            Text("Ton \(DeviceCompat.deviceWord) est chaud : attendre qu'il refroidisse avant de lancer « \(gate.ask?.what ?? "") » ? Il tournera plus lentement d'ici là. « Attendre » démarre tout seul quand l'\(DeviceCompat.deviceWord) est tiède ou nominal.")
        }
    }
}

/// What the Build tab shows while something waits for the phone to cool down.
struct HeatWaitCard: View {
    @ObservedObject private var gate = HeatGate.shared

    private var waitText: String {
        let names = gate.waiters.map(\.what).joined(separator: "», «")
        let current = BuildHeat.chip(gate.thermal) ?? String(localized: "nominal")
        return String(localized: "« \(names) » démarre tout seul quand l'\(DeviceCompat.deviceWord) est tiède ou nominal (état actuel : \(current)).")
    }

    var body: some View {
        if !gate.waiters.isEmpty {
            Theme.card(VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 8) {
                    Image(systemName: "thermometer.high").foregroundStyle(Theme.warn)
                    Text("L'\(DeviceCompat.deviceWord) refroidit").font(Theme.body(15, .semibold)).foregroundStyle(Theme.text)
                }
                Text(waitText)
                    .font(Theme.body(13)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
                CapsuleButton(title: "Annuler l'attente", symbol: "xmark", kind: .secondary, height: 40, font: 14) { gate.cancelWaiting() }
                    .accessibilityIdentifier("heat-cancel")
            })
            .accessibilityIdentifier("heat-wait")
        }
    }
}
