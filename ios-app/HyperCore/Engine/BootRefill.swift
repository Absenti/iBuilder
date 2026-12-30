import Foundation
import SwiftUI

/// « Vérification des shaders du démarrage… »: just before « Jouer » hands over to the engine, the libraries its boot head needs are compiled again, in this process, with the same compile
/// (`ShaderPrepCompile.compile`: the options the engine uses) as « Préparer les shaders ».
///
/// WHY. Metal's compile cache is a ring of about 1 GiB per app that evicts the oldest entry first. A preparation can leave the start of the game evicted (the first run of 2026-11-30: 83 of 567
/// head lines in 70 s, 36-124 ms a library, behind a black screen instead of 0.4 ms each). A library the cache still holds comes back in about 1 ms, so when the cache is warm this takes seconds;
/// an evicted one is built here, under a visible bar, and is the newest in the ring when the game asks for it.
///
/// WHAT. The list comes from the core (`ibuilder_prepare_boot_head`: the head of the prewarm lists, in the host's order and length, plus the compute kernels played and seen). Only for a game that has
/// a preparation (`prepare.tsv`), never during a build or a game, never for an exported player; the shader-preparation queue is stopped first (`ShaderPrep.beginRefill`, which is
/// `quiesceForEnvironmentChange`) and « Passer » ends it at any moment. A library that fails is left (nothing retries it); one on which the compiler service dies waits two seconds, as in a run.
@MainActor
final class BootRefill: ObservableObject {
    static let shared = BootRefill()

    /// A library of the head: its name, the file to read, where the source starts in it (nil: the whole file) and its size.
    struct Entry: Sendable {
        let name: String
        let path: String
        let offset: UInt64?
        let size: UInt64
        /// how many bytes to read at `offset` when the library keeps this source compressed; nil: `size`
        let stored: UInt64?
    }

    /// The overlay is up.
    @Published private(set) var active = false
    @Published private(set) var done = 0
    @Published private(set) var total = 0
    @Published private(set) var skipping = false

    /// True from the moment `run(game:)` is entered (before any `await`) until it returns.
    private var inFlight = false
    /// Tracks background compile workers independently of the 3s UI skip timeout, so `quiesceForEnvironmentChange()`
    /// never calls `setenv`/`unsetenv` while a Metal compile worker is still running.
    private let workersLock = NSLock()
    nonisolated(unsafe) private var activeWorkerBatches = 0
    var hasRunningWorkers: Bool {
        workersLock.lock()
        defer { workersLock.unlock() }
        return activeWorkerBatches > 0
    }
    var isBusy: Bool { active || inFlight || hasRunningWorkers }

    nonisolated static let skipTimeout: TimeInterval = 3

    private var skipFlag: Flag?
    private var onSkipTimeout: (() -> Void)?

    /// « Passer »: the libraries under way finish, the rest is left and the game starts (bounded by `skipTimeout`).
    func skip() {
        guard !skipping else { return }
        skipping = true
        skipFlag?.set()
        onSkipTimeout?()
    }

    /// Signals workers to stop while keeping the 3s UI timeout armed; callers wait on `isBusy` until workers exit.
    func cancelForQuiesce() {
        skip()
    }

    /// Runs the refill for `game` when it applies, and returns when it is over, skipped or not needed: the caller starts the game after it.
    /// `plan`: when the caller already computed `ShaderPrep.shared.planNow(game.id)` right before calling `run`, reuse it instead of scanning the shader image twice.
    func run(game: GameEntry, plan existingPlan: ShaderPrep.Plan? = nil) async {
        guard !ExportedGame.isPlayer, !inFlight, !active, !hasRunningWorkers else { return }
        inFlight = true
        skipping = false
        defer { inFlight = false; skipping = false }
        let id = game.id
        let hasPrep = FileManager.default.fileExists(atPath: Engine.gameDir(id).appendingPathComponent("prepare.tsv").path)
        // a build or a game running is not the refill's moment (the engine and the shader queue are busy with it), nor a storage delete under way
        guard hasPrep, !ShaderPrep.shared.busyElsewhere, !ShaderPrep.shared.clearing else { return }
        let plan: ShaderPrep.Plan
        if let existingPlan { plan = existingPlan } else { plan = await ShaderPrep.shared.planNow(id) }
        guard ShaderPrep.shared.isStartReady(plan) || ShaderPrep.shared.isComplete(plan) else { return }
        let (docs, root, chain, _, size) = ShaderPrep.shared.inputs(for: id)
        let entries: [Entry] = await Task.detached(priority: .userInitiated) {
            Self.readHead(docs: docs, root: root, id: id, chain: chain)
        }.value
        guard !skipping, !entries.isEmpty, !ShaderPrep.shared.busyElsewhere else { return }
        // the queue's run stops first: it would compete for the compiler, and the engine's environment is written right after this
        guard await ShaderPrep.shared.beginRefill() else { return }
        var handedOffToWorkers = false
        defer { if !handedOffToWorkers { ShaderPrep.shared.endRefill() } }
        guard !skipping else { return }
        let flag = Flag()
        skipFlag = flag
        total = entries.count
        done = 0
        active = true
        defer { active = false; skipFlag = nil; onSkipTimeout = nil }
        let sizeLevel = size != 0
        workersLock.lock()
        activeWorkerBatches += 1
        workersLock.unlock()
        handedOffToWorkers = true
        await withCheckedContinuation { (cont: CheckedContinuation<Void, Never>) in
            let resumed = Flag()
            let resume: @Sendable () -> Void = {
                guard resumed.trySet() else { return }
                cont.resume()
            }
            self.onSkipTimeout = {
                DispatchQueue.main.asyncAfter(deadline: .now() + Self.skipTimeout) { resume() }
            }
            if self.skipping {
                flag.set()
                self.onSkipTimeout?()
            }
            Self.compile(entries, sizeLevel: sizeLevel, flag: flag,
                         progress: { n in Task { @MainActor in BootRefill.shared.done = max(BootRefill.shared.done, n) } },
                         finished: {
                             self.workersLock.lock()
                             self.activeWorkerBatches = max(0, self.activeWorkerBatches - 1)
                             self.workersLock.unlock()
                             Task { @MainActor in ShaderPrep.shared.endRefill() }
                             resume()
                         })
        }
    }

    // MARK: The list

    nonisolated private static func readHead(docs: String, root: String, id: String, chain: String) -> [Entry] {
        let json = Engine.text { b, n in
            docs.withCString { d in root.withCString { r in id.withCString { t in chain.withCString { c in
                ibuilder_prepare_boot_head(d, r, t, c, b, n) } } } }
        }
        return decode(json)
    }

    nonisolated static func decode(_ json: String) -> [Entry] {
        guard let data = json.data(using: .utf8), let o = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let items = o["items"] as? [[String: Any]] else { return [] }
        return items.compactMap { it in
            guard let n = it["n"] as? String, let p = it["p"] as? String else { return nil }
            return Entry(name: n, path: p, offset: (it["o"] as? NSNumber)?.uint64Value, size: (it["s"] as? NSNumber)?.uint64Value ?? 0, stored: (it["z"] as? NSNumber)?.uint64Value)
        }
    }

    // MARK: The compile

    /// Thread-safe one-way switch.
    final class Flag: @unchecked Sendable {
        private let lock = NSLock()
        private var on = false
        func set() { _ = trySet() }
        @discardableResult
        func trySet() -> Bool {
            lock.lock()
            defer { lock.unlock() }
            if on { return false }
            on = true
            return true
        }
        var isSet: Bool { lock.lock(); defer { lock.unlock() }; return on }
    }

    /// The state the two compile threads share.
    private final class Cursor: @unchecked Sendable {
        let lock = NSLock()
        var next = 0
        var done = 0
        var failed = 0
        var firstError = ""
        /// when the compiler service died, nobody compiles before this
        var pauseUntil = Date.distantPast
    }

    /// The seconds the compile waits after the compiler service died (the core waits the same in a run: `SERVICE_RESTART_PAUSE_MS`).
    nonisolated static let servicePause: TimeInterval = 2

    nonisolated static func read(_ e: Entry) -> Data? {
        guard let h = FileHandle(forReadingAtPath: e.path) else { return nil }
        defer { try? h.close() }
        if let off = e.offset {
            do { try h.seek(toOffset: off) } catch { return nil }
            guard let bytes = try? h.read(upToCount: Int(e.stored ?? e.size)) else { return nil }
            return e.stored == nil ? bytes : unpack(bytes, size: Int(e.size))
        }
        return try? h.readToEnd()
    }

    /// A source of a compressed library (`ibuilder_prepare_source`): Metal was given its compressed bytes, refused every one, and the check of the start prepared nothing.
    nonisolated static func unpack(_ stored: Data, size: Int) -> Data? {
        guard size > 0, !stored.isEmpty else { return nil }
        var out = Data(count: size)
        let n = out.withUnsafeMutableBytes { o in
            stored.withUnsafeBytes { s in
                ibuilder_prepare_source(s.bindMemory(to: UInt8.self).baseAddress, stored.count, o.bindMemory(to: UInt8.self).baseAddress, size)
            }
        }
        return n == Int64(size) ? out : nil
    }

    /// When thermal state reaches serious or critical mid-refill, secondary workers stop instead of waiting so worker 0 finishes alone.
    nonisolated static func shouldSecondWorkerStop(workerIndex: Int, thermalState: ProcessInfo.ThermalState) -> Bool {
        workerIndex > 0 && thermalState.rawValue >= ProcessInfo.ThermalState.serious.rawValue
    }

    /// Worker threads walk the list once (1 worker when thermal state is serious/critical so compiles don't pile up behind skip); each library is compiled at most once, a failure is left.
    /// `progress` gets the number done, `finished` is called once when every thread is out.
    nonisolated private static func compile(_ entries: [Entry], sizeLevel: Bool, flag: Flag, progress: @escaping @Sendable (Int) -> Void, finished: @escaping @Sendable () -> Void) {
        let cursor = Cursor()
        let group = DispatchGroup()
        let workers = shouldSecondWorkerStop(workerIndex: 1, thermalState: ProcessInfo.processInfo.thermalState) ? 1 : 2
        for workerIndex in 0..<workers {
            group.enter()
            DispatchQueue.global(qos: .userInitiated).async {
                defer { group.leave() }
                while !flag.isSet {
                    cursor.lock.lock()
                    if shouldSecondWorkerStop(workerIndex: workerIndex, thermalState: ProcessInfo.processInfo.thermalState) {
                        cursor.lock.unlock()
                        break
                    }
                    let i = cursor.next
                    cursor.next += 1
                    let wait = cursor.pauseUntil.timeIntervalSinceNow
                    cursor.lock.unlock()
                    if i >= entries.count { return }
                    if wait > 0 {
                        let deadline = Date(timeIntervalSinceNow: wait)
                        while !flag.isSet {
                            let rem = deadline.timeIntervalSinceNow
                            if rem <= 0 { break }
                            Thread.sleep(forTimeInterval: min(0.05, rem))
                        }
                    }
                    if flag.isSet { return }
                    let e = entries[i]
                    var why: String?
                    if let data = read(e) {
                        let r = ShaderPrepCompile.compile(name: e.name, source: data, sizeLevel: sizeLevel)
                        why = r.error
                        if let err = r.error, ShaderPrepCompile.isServiceDeath(err) {
                            cursor.lock.lock()
                            cursor.pauseUntil = max(cursor.pauseUntil, Date(timeIntervalSinceNow: servicePause))
                            cursor.lock.unlock()
                        }
                    } else {
                        why = "source illisible"
                    }
                    cursor.lock.lock()
                    if let why {
                        if cursor.failed == 0 { cursor.firstError = "\(e.name) : \(why)" }
                        cursor.failed += 1
                    }
                    cursor.done += 1
                    let n = cursor.done
                    cursor.lock.unlock()
                    if n % 4 == 0 || n == entries.count { progress(n) }
                }
            }
        }
        group.notify(queue: .global()) {
            // the start goes on without them, but a check that prepares nothing must be seen in the journal
            if cursor.failed > 0 { RunJournal.app("shaders du démarrage : \(cursor.failed) sur \(cursor.done) pas compilés (\(cursor.firstError.prefix(200)))") }
            progress(cursor.done)
            finished()
        }
    }
}

/// « Vérification des shaders du démarrage… X / N » with « Passer »: the card over the library while the boot head is checked (as `PreparingOverlay`, which also stands over the game's sheet).
struct BootRefillOverlay: View {
    @ObservedObject private var refill = BootRefill.shared

    var body: some View {
        if refill.active {
            ZStack {
                Color.black.opacity(0.45).ignoresSafeArea()
                VStack(spacing: 12) {
                    Text("Vérification des shaders du démarrage… \(refill.done) / \(refill.total)")
                        .font(Theme.body(15, .semibold)).foregroundStyle(Theme.text).multilineTextAlignment(.center)
                    ProgressView(value: refill.total > 0 ? min(1, Double(refill.done) / Double(refill.total)) : 0).tint(Theme.accent)
                    CapsuleButton(title: refill.skipping ? "Arrêt…" : "Passer", kind: .secondary, height: 40, font: 14, enabled: !refill.skipping) { refill.skip() }
                }
                .frame(maxWidth: 300)
                .padding(.horizontal, 24).padding(.vertical, 20)
                .cardSurface()
            }
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier("boot-refill-overlay")
        }
    }
}
