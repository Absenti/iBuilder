import Foundation
import UIKit
import UserNotifications

/// The build queue: games that wait for the current build to end, one after the other.  Same file as the
/// reference app (`Documents/build_queue.tsv`: `# autostart 0|1`, then `name TAB state TAB note`, and `TAB rebuild` for a rebuild), so the
/// two read the same list.  A game is named by its file; the container is looked up again at each start
/// (a reinstall moves the sandbox).  Reordering does not exist in the reference app either.
@MainActor
final class BuildQueue: ObservableObject {
    enum State: String { case queued, running, failed, paused }

    struct Item: Identifiable, Equatable {
        var id: String { name }
        var name: String          // the file name of the container (with its extension)
        var state: State
        var note: String
        var rebuild = false
    }

    @Published private(set) var items: [Item] = []
    @Published private(set) var autostart = false
    @Published var notice: String?
    /// The build the player paused while the queue was going on after it: resumed, the queue goes on again (« Pause » is not « Arrêter la file »).
    /// Not saved: a queue is never restarted after a relaunch.
    @Published private(set) var heldFor: String?

    private var url: URL { Engine.documents.appendingPathComponent("build_queue.tsv") }
    private var heat: Timer?

    init() {
        load()
        BackgroundBuild.shared.shouldKeepTaskForQueue = { [weak self] in
            guard let self else { return false }
            return self.autostart && self.nextQueued != nil
        }
        GamesFolder.shared.onReplaced = { [weak self] old, new, gone in self?.replaced(old, by: new, gone: gone) }
    }

    /// A waiting game whose file was converted (`Game.nsz` to `Game [blocs].nsz`) keeps its place under the new name.  A build under way keeps the name it started with;
    /// a paused one too, until its file is really gone.
    private func replaced(_ old: String, by new: String, gone: Bool) {
        guard let i = items.firstIndex(where: { ChainRunner.sameContainer($0.name, old) && ($0.state == .queued || $0.state == .failed || ($0.state == .paused && gone)) }) else { return }
        if contains(new) { items.remove(at: i) } else { items[i].name = new }
        if ChainRunner.sameContainer(heldFor, old) { heldFor = new }
        save()
    }

    // MARK: Persistence

    private func load() {
        guard let text = try? String(contentsOf: url, encoding: .utf8) else { return }
        var out: [Item] = []
        for line in text.split(separator: "\n") {
            if line.hasPrefix("#") { if line.contains("autostart 1") { autostart = true }; continue }
            let f = line.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
            guard f.count >= 2, let st = State(rawValue: f[1]) else { continue }
            // A build that was running when the app ended did not finish.
            let st2: State = st == .running ? .failed : st
            out.append(Item(name: f[0], state: st2, note: st == .running ? String(localized: "l'app a été fermée pendant ce build") : (f.count > 2 ? f[2] : ""),
                            rebuild: f.count > 3 && f[3] == "rebuild"))
        }
        items = out
        // a queue that was running when the app ended is not restarted behind the user's back
        autostart = false
    }

    private func save() {
        var s = "# autostart \(autostart ? 1 : 0)\n"
        for i in items { s += "\(i.name)\t\(i.state.rawValue)\t\(i.note.replacingOccurrences(of: "\t", with: " "))\(i.rebuild ? "\trebuild" : "")\n" }
        try? s.write(to: url, atomically: true, encoding: .utf8)
    }

    // MARK: Editing

    func contains(_ name: String) -> Bool { items.contains { ChainRunner.sameContainer($0.name, name) } }

    /// Says what happened; the Build tab shows it.
    @discardableResult
    func add(name: String, display: String, rebuild: Bool = false, buildingNow: Bool, anyBuildRunning: Bool = true) -> String {
        if buildingNow { return String(localized: "\(display) est en cours de build.") }
        let queuedMessage = anyBuildRunning
            ? String(localized: "\(display) attend dans la file : il démarre après le build en cours.")
            : String(localized: "\(display) ajouté à la file (onglet Build pour démarrer).")
        if let idx = items.firstIndex(where: { ChainRunner.sameContainer($0.name, name) }) {
            if items[idx].state == .failed {
                items[idx].state = .queued
                items[idx].note = ""
                items[idx].rebuild = rebuild
                if anyBuildRunning { autostart = true }
                save()
                return queuedMessage
            }
            if anyBuildRunning && items[idx].state == .queued && !autostart {
                autostart = true
                save()
                return queuedMessage
            }
            return String(localized: "\(display) est déjà dans la file.")
        }
        items.append(Item(name: name, state: .queued, note: "", rebuild: rebuild))
        if anyBuildRunning { autostart = true }
        save()
        return queuedMessage
    }

    func remove(_ name: String) {
        items.removeAll { ChainRunner.sameContainer($0.name, name) }
        if ChainRunner.sameContainer(heldFor, name) { heldFor = nil }
        save()
    }

    func canMoveUp(_ name: String) -> Bool {
        guard let idx = items.firstIndex(where: { ChainRunner.sameContainer($0.name, name) && $0.state == .queued }) else { return false }
        return items[..<idx].contains { $0.state == .queued }
    }

    func moveUp(_ name: String) {
        guard let idx = items.firstIndex(where: { ChainRunner.sameContainer($0.name, name) && $0.state == .queued }),
              let prev = items[..<idx].lastIndex(where: { $0.state == .queued }) else { return }
        items.swapAt(idx, prev)
        save()
    }

    func moveToFront(_ name: String) {
        guard let idx = items.firstIndex(where: { ChainRunner.sameContainer($0.name, name) && $0.state == .queued }),
              let first = items.firstIndex(where: { $0.state == .queued }),
              idx > first else { return }
        let item = items.remove(at: idx)
        items.insert(item, at: first)
        save()
    }

    func setAutostart(_ on: Bool) { autostart = on; save() }

    var nextQueued: Item? { items.first { $0.state == .queued } }
    var queuedCount: Int { items.filter { $0.state == .queued }.count }

    func mark(_ name: String, _ state: State, note: String = "") {
        guard let i = items.firstIndex(where: { ChainRunner.sameContainer($0.name, name) }) else { return }
        items[i].state = state
        items[i].note = note
        save()
    }

    /// The build of `name` started: its paused item runs again, and a queue held by its pause goes on after it.
    func resumeIfPaused(_ name: String) {
        if ChainRunner.sameContainer(heldFor, name) {
            heldFor = nil
            if nextQueued != nil { autostart = true; save() }
        }
        guard let i = items.firstIndex(where: { ChainRunner.sameContainer($0.name, name) && $0.state == .paused }) else { return }
        items[i].state = .running
        items[i].note = ""
        save()
    }

    // MARK: Running

    /// Starts the next waiting game when nothing runs.  Returns false when there is nothing to start.
    @discardableResult
    func startNext(library: LibraryStore, chain: ChainRunner) -> Bool {
        guard !chain.running else { return false }
        guard let item = nextQueued else {
            autostart = false
            save()
            BackgroundBuild.shared.releaseQueuedTask()
            return false
        }
        // an export or a discard holds Documents: the chain would refuse, and the game is not at fault. It stays queued and starts when that ends
        if ChainRunner.startBlocker != nil {
            retryWhenFree(library: library, chain: chain)
            return true
        }
        // a hot phone: the next game starts by itself once it has cooled down (« Contrôle de chaleur »)
        if BuildHeat.shouldAsk(BuildHeat.state) {
            let what = (item.name as NSString).deletingPathExtension
            if !HeatGate.shared.waiters.contains(where: { $0.what == what }) {
                HeatGate.shared.whenCool(what, cancelled: { [weak self] in self?.stop() }) { [weak self] in
                    guard let self, self.autostart else { return }
                    self.startWhenFree(library: library, chain: chain)
                }
            }
            return true
        }
        guard let entry = library.imports.first(where: { ChainRunner.sameContainer(URL(fileURLWithPath: $0.id).lastPathComponent, item.name) }) else {
            if let ext = library.externals.first(where: { ChainRunner.sameContainer("\($0.name).\($0.kind.lowercased())", item.name) || ChainRunner.sameContainer($0.name, item.name) }) {
                mark(item.name, .running)
                let tid = Shelf.tid(of: ext)
                let game = library.games.first { tid != nil && $0.id.caseInsensitiveCompare(tid!) == .orderedSame }
                let upd = Shelf.updateFile(forTitleId: tid, library: library)
                let extUpd = upd == nil ? Shelf.externalUpdate(for: tid, library: library) : nil
                let started = chain.start(game: game, container: nil, update: upd, external: ext, titleId: tid,
                                          externalUpdate: extUpd,
                                          externalDLCs: Shelf.externalDLCs(for: tid, library: library))
                if !started {
                    mark(item.name, .failed, note: String(localized: "le fichier du jeu n'est plus dans iBuilderNX"))
                    return startNext(library: library, chain: chain)
                }
                return true
            }
            mark(item.name, .failed, note: String(localized: "le fichier du jeu n'est plus dans iBuilderNX"))
            return startNext(library: library, chain: chain)
        }
        mark(item.name, .running)
        let tid = entry.titleId ?? FolderScan.titleId(in: URL(fileURLWithPath: entry.id).lastPathComponent)
        let game = library.games.first { tid != nil && $0.id.caseInsensitiveCompare(tid!) == .orderedSame }
        let upd = Shelf.updateFile(for: entry, library: library)
        let extUpd = upd == nil ? Shelf.externalUpdate(for: tid, library: library) : nil
        let started = chain.start(game: game, container: URL(fileURLWithPath: entry.id), update: upd, titleId: tid,
                                  externalUpdate: extUpd, externalDLCs: Shelf.externalDLCs(for: tid, library: library))
        if !started {
            mark(item.name, .failed, note: String(localized: "voir le log"))
            return false
        }
        return true
    }

    /// `startNext` after a wait, when a game may have been started meanwhile: it would refuse and nothing would ask again, or build under a game whose screen
    /// is up and whose save is being copied before the boot (`busyElsewhere`: `chain.running` is not true yet).
    private func startWhenFree(library: LibraryStore, chain: ChainRunner) {
        if chain.running || ShaderPrep.shared.busyElsewhere { retryWhenFree(library: library, chain: chain) } else { startNext(library: library, chain: chain) }
    }

    private var retrying = false

    /// One wait at a time; « Arrêter la file » ends it.
    private func retryWhenFree(library: LibraryStore, chain: ChainRunner) {
        guard !retrying else { return }
        retrying = true
        RunJournal.app("file : un export, un écartement ou une partie est en cours, le jeu suivant attend sa fin")
        Task { [weak self] in
            while self?.autostart == true, chain.running || ShaderPrep.shared.busyElsewhere || ChainRunner.startBlocker != nil { try? await Task.sleep(nanoseconds: 2_000_000_000) }
            guard let self else { return }
            self.retrying = false
            if self.autostart { self.startNext(library: library, chain: chain) }
        }
    }

    func start(library: LibraryStore, chain: ChainRunner) {
        guard nextQueued != nil else { return }
        heldFor = nil
        autostart = true
        save()
        if !chain.running, !startNext(library: library, chain: chain) { autostart = false; save() }
    }

    func stop() {
        heldFor = nil
        autostart = false
        save()
        BackgroundBuild.shared.releaseQueuedTask()
    }

    /// Called when a run ended (`ChainRunner.finishCount` moved).  `rc` / `container` are the ended run's (`ChainRunner.endedRC` / `endedContainer`), and
    /// `autoResumes` says that `BackgroundBuild` resumes it by itself (a pause iOS imposed): its item stays running and the queue goes on after it.
    func chainEnded(rc: Int32?, container: String?, name: String, autoResumes: Bool = false, library: LibraryStore, chain: ChainRunner) {
        // an automatic resume may already run (SwiftUI delivers this after it): its heat watch stays on
        if !chain.running { stopHeat() }
        let inForeground = UIApplication.shared.applicationState == .active
        let decision = BuildQueueEndLogic.decide(rc: rc, autoResumes: autoResumes, inForeground: inForeground)
        if let container, let item = items.first(where: {
            ChainRunner.sameContainer($0.name, container) && (rc == 0 || $0.state == .running || $0.state == .paused)
        }) {
            switch decision.item {
            case .remove:
                remove(item.name)
            case .paused:
                mark(item.name, .paused, note: rc == 75
                     ? String(localized: "étape 2 terminée : appuie sur Reprendre pour continuer les shaders")
                     : String(localized: "en pause : reprends-le depuis l'onglet Build"))
            case .autoResuming:
                mark(item.name, .running, note: inForeground ? "" : String(localized: "mis en pause par iOS : reprend tout seul quand tu rouvres iBuilderNX"))
            case .failed:
                mark(item.name, .failed, note: String(localized: "voir le log"))
            }
        }
        if decision.stopAutostart {
            if BuildQueueEndLogic.holds(decision, autostart: autostart, hasQueued: nextQueued != nil) { heldFor = container }
            autostart = false
            save()
        }
        if UIPrefs.notifyOnBuildEnd {
            switch decision.notice {
            case .none: break
            case .ended: Self.postEnded(name: name, rc: rc)
            case .autoResumeOnReturn:
                Self.post(title: String(localized: "Build en pause"), body: String(localized: "\(name) : iOS a mis le build en pause, il reprend tout seul quand tu rouvres iBuilderNX."))
            }
        }
        if autostart, rc == 0 {
            if nextQueued != nil {
                if UIApplication.shared.applicationState != .active {
                    startNext(library: library, chain: chain)
                } else {
                    DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) { [weak self] in
                        guard let self, self.autostart else { return }
                        self.startWhenFree(library: library, chain: chain)
                    }
                }
            } else {
                autostart = false; save()
                BackgroundBuild.shared.releaseQueuedTask()
                if UIPrefs.notifyOnBuildEnd {
                    let left = items.filter { $0.state == .failed || $0.state == .paused }.count
                    Self.post(title: String(localized: "File de build terminée"),
                              body: left == 0 ? String(localized: "Tous les jeux de la file sont construits.")
                                              : String(localized: "La file est terminée. Jeux non construits : \(left). Ouvre l'onglet Build."))
                }
            }
        }
    }

    // MARK: Heat (`Documents/gameapp.thermal`, read by the chain's thermal gate)

    func startHeat() {
        stopHeat()
        writeHeat()
        heat = Timer.scheduledTimer(withTimeInterval: 3, repeats: true) { [weak self] _ in
            Task { @MainActor in self?.writeHeat() }
        }
    }

    func stopHeat() { heat?.invalidate(); heat = nil }

    private func writeHeat() {
        let low = AppSettings.bool("low_performance", default: false) || ProcessInfo.processInfo.isLowPowerModeEnabled
        try? BuildHeat.line(state: BuildHeat.state, lowPerformance: low).write(to: Engine.documents.appendingPathComponent("gameapp.thermal"), atomically: true, encoding: .utf8)
    }

    // MARK: Notifications (opt-in: « Prévenez-moi »)

    static func requestPermission(_ done: @escaping (Bool) -> Void) {
        UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound]) { ok, _ in
            DispatchQueue.main.async { done(ok) }
        }
    }

    /// Shown when iOS refuses the notification permission (asked once; afterwards only the iOS Settings can grant it).
    static var permissionDeniedMessage: String {
        String(localized: "Les notifications sont désactivées pour iBuilderNX. Active-les dans les Réglages iOS pour être prévenu à la fin d'un build.")
    }

    static func openSystemSettings() {
        guard let url = URL(string: UIApplication.openSettingsURLString) else { return }
        UIApplication.shared.open(url)
    }

    private static func postEnded(name: String, rc: Int32?) {
        switch rc {
        case 0: post(title: String(localized: "Build terminé"), body: String(localized: "\(name) : prêt à jouer."))
        case 75: post(title: String(localized: "Build prêt à continuer"), body: String(localized: "\(name) : étape 2 terminée, appuie pour continuer les shaders."))
        case 131: post(title: String(localized: "Build en pause"), body: String(localized: "\(name) attend que tu le reprennes."))
        case 130: break
        default: post(title: String(localized: "Build arrêté"), body: String(localized: "\(name) ne s'est pas terminé : ouvre iBuilderNX pour voir pourquoi."))
        }
    }

    static func post(title: String, body: String) {
        let c = UNMutableNotificationContent()
        c.title = title
        c.body = body
        c.sound = .default
        UNUserNotificationCenter.current().add(UNNotificationRequest(identifier: UUID().uuidString, content: c, trigger: nil))
    }
}
