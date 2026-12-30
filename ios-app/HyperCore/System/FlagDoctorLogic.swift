import Foundation

// « Médecin automatique » — the pure half (no UIKit, no SwiftUI, no FFI): compiled as is by scripts/gate-swift-tests.sh.
//
// What the feature does (System/FlagDoctor.swift is the app half, Library/FlagDoctorCard.swift the card of the game sheet):
//   * a PLAY run of a game failed in a way that can come from an experimental setting (a fault in the guest, a kill by iOS while it ran,
//     the engine refusing to start) while experimental settings are active for that game;
//   * with the player's consent, it searches which of those settings is the cause: each step boots the game ONCE with a subset of them,
//     under a time limit (`boot_seconds` of gameapp.config, the shim's own « designed end »), and reads the verdict of that run at the
//     next launch (every game session ends with the app's process: the time limit, the player's Quit and a crash all end it);
//   * the search is classic delta debugging (ddmin, Zeller & Hildebrandt 2002), replayed from the recorded results at every step, so
//     the only state is what was measured; a hard cap bounds the number of boots;
//   * the player's settings are the original ones between two steps and after the search, whatever happens: the session is written
//     before a setting is touched (`settingsDirty`), and the next launch puts them back before anything reads them;
//   * a fix that worked is remembered by crash signature (known-fixes.tsv), so the same crash, on this game or another, gets it proposed
//     at once.
//
// Vocabulary: the CANDIDATES are the experimental settings active when the crash happened, in a fixed order; a MASK says which of them
// are ON for one boot (bit i = candidate i).  The crash happened with every candidate on (the full mask): that is the first failing test.

// MARK: - Candidates

/// One experimental setting the search may turn off for a boot.
struct FlagCandidate: Codable, Equatable, Hashable {
    enum Kind: String, Codable { case flag, row }
    let kind: Kind
    /// flag: its catalogue name (`HYPER_EXP_…`, stable across builds); row: its settings.tsv key
    let name: String
    /// flag: its bit in hyperflags.tsv (0 for a row)
    let bit: UInt32
    /// row: the value the player had (written back at the end); flag: unused
    let onValue: String
    /// row: the neutral value written while it is off; flag: unused
    let offValue: String
    /// what the player reads (no engine switch name)
    let label: String

    /// `flag:HYPER_EXP_MEMORYLESS_2FRAME`, `row:memless`: the identity a known fix names, valid for any game.
    var id: String { "\(kind.rawValue):\(name)" }
}

/// The settings.tsv rows the search treats as experimental: the rows of the engine switches the flags drive (a row wins over a flag,
/// `Engine.acceleratorEnvForRun`), and the two other rows the game sheet itself calls experimental.  Only an EXPLICIT row of the player is a
/// candidate (a profile's value is the profile's choice, and removing a row would not turn it off anyway).
struct ExperimentalRow: Equatable {
    let key: String
    /// the value written while the row is off: a value `GameSettingsFile.accepted` lists
    let offValue: String
    /// the values that mean « on »
    let onValues: Set<String>
    /// or any value with this prefix
    let onPrefix: String?

    func isOn(_ value: String) -> Bool {
        if onValues.contains(value) { return true }
        if let onPrefix, value.hasPrefix(onPrefix) { return true }
        return false
    }

    static func == (a: ExperimentalRow, b: ExperimentalRow) -> Bool { a.key == b.key }

    static let all: [ExperimentalRow] = [
        ExperimentalRow(key: "memless", offValue: "0", onValues: ["1"], onPrefix: nil),
        ExperimentalRow(key: "mip_skip", offValue: "off", onValues: ["1", "2", "3", "512", "256"], onPrefix: nil),
        ExperimentalRow(key: "upscaler", offValue: "off", onValues: [], onPrefix: "metalfx_"),
        ExperimentalRow(key: "framegen", offValue: "off", onValues: ["on", "perf", "ultra", "eco", "camera"], onPrefix: nil),
        ExperimentalRow(key: "pso_mtl4", offValue: "off", onValues: ["bases", "full"], onPrefix: nil),
        ExperimentalRow(key: "present_direct", offValue: "0", onValues: ["1"], onPrefix: nil),
    ]
}

/// Where the settings of one game are read and written.  The app's store goes through the existing writers (`Engine.setFlags` =
/// `ibuilder_flags_save`, `GameSettingsFile.set`); the tests use a dictionary.
protocol FlagDoctorSettingsStore {
    func flagWord() -> UInt32
    func writeFlagWord(_ word: UInt32) -> Bool
    func row(_ key: String) -> String?
    func writeRow(_ key: String, _ value: String) -> Bool
}

enum FlagDoctorLogic {
    /// The search never boots the game more often than this.
    static let maxRuns = 6
    /// More candidates than this are not searched (2^n masks; the cap would end it long before anyway).
    static let maxCandidates = 8

    static func fullMask(_ count: Int) -> UInt32 {
        count <= 0 ? 0 : (count >= 32 ? UInt32.max : (UInt32(1) << UInt32(count)) - 1)
    }

    /// Writes the settings of one boot: candidate i on when bit i of `mask` is set, off otherwise.  Only the candidates are touched: a bit or a
    /// row that is not a candidate keeps whatever it has.  The full mask is the player's original settings, so it is also the restore.
    @discardableResult
    static func apply(mask: UInt32, candidates: [FlagCandidate], to store: FlagDoctorSettingsStore) -> Bool {
        var ok = true
        let before = store.flagWord()
        var word = before
        for (i, c) in candidates.enumerated() where c.kind == .flag {
            if mask & (UInt32(1) << UInt32(i)) != 0 { word |= c.bit } else { word &= ~c.bit }
        }
        if word != before { ok = store.writeFlagWord(word) && ok }
        for (i, c) in candidates.enumerated() where c.kind == .row {
            let value = mask & (UInt32(1) << UInt32(i)) != 0 ? c.onValue : c.offValue
            if store.row(c.name) != value { ok = store.writeRow(c.name, value) && ok }
        }
        return ok
    }

    /// The candidates of a mask, in order.
    static func members(_ mask: UInt32, of candidates: [FlagCandidate]) -> [FlagCandidate] {
        candidates.enumerated().filter { mask & (UInt32(1) << UInt32($0.offset)) != 0 }.map(\.element)
    }

    /// How long a test boot runs before it ends itself: 30 s past the point the crash happened (so a step that survives has gone beyond it),
    /// at least a minute, at most five; 90 s when the crash's time is not known.
    static func targetSeconds(previousSurvival: Int?) -> Int {
        guard let s = previousSurvival, s >= 0 else { return 90 }
        return min(300, max(60, s + 30))
    }

    /// `gameapp.running`'s first line: `2026-11-19T10:00:00.1234567Z pid 4242` (state.rs `write_run_marker`).
    static func markerStart(_ markerText: String) -> Date? {
        guard let first = markerText.split(separator: "\n", omittingEmptySubsequences: false).first else { return nil }
        guard let stamp = first.split(separator: " ").first else { return nil }
        var s = String(stamp)
        guard s.hasSuffix("Z") else { return nil }
        s.removeLast()
        // the fraction has 7 digits (more than ISO8601DateFormatter reads): seconds are enough here
        if let dot = s.firstIndex(of: ".") { s = String(s[..<dot]) }
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime]
        return f.date(from: s + "Z")
    }

    static func markerPID(_ markerText: String) -> Int32? {
        guard let first = markerText.split(separator: "\n", omittingEmptySubsequences: false).first else { return nil }
        let parts = first.split(separator: " ")
        guard let i = parts.firstIndex(of: "pid"), i + 1 < parts.count else { return nil }
        return Int32(parts[i + 1])
    }

    static func markerIsBootOnly(_ markerText: String) -> Bool {
        markerText.split(separator: "\n").contains { $0.trimmingCharacters(in: .whitespaces) == "bootonly=1" }
    }

    /// The game of a session in `gameapp.events.ndjson`: the `title_id` of its `start` line, the last one with this pid (pids come back).
    static func sessionTitle(pid: Int, in events: String) -> String? {
        for raw in events.split(whereSeparator: \.isNewline).reversed() {
            guard let obj = try? JSONSerialization.jsonObject(with: Data(raw.utf8)) as? [String: Any],
                  obj["ev"] as? String == "start", obj["pid"] as? Int == pid else { continue }
            return obj["title_id"] as? String
        }
        return nil
    }

    /// `gameapp.config` with `boot_seconds=<seconds>` (the line replaced, or added when the file has none).  The app writes `boot_seconds=0`
    /// (no limit) at build time; a test boot asks for its limit, and the restore writes 0 back.
    static func patchBootSeconds(_ configText: String, seconds: Int) -> String {
        var lines = configText.split(separator: "\n", omittingEmptySubsequences: false).map(String.init)
        let trailing = lines.last == ""
        if trailing { lines.removeLast() }
        var found = false
        for i in lines.indices where lines[i].hasPrefix("boot_seconds=") {
            lines[i] = "boot_seconds=\(seconds)"
            found = true
        }
        if !found { lines.append("boot_seconds=\(seconds)") }
        return lines.joined(separator: "\n") + "\n"
    }

    /// The `boot_seconds=` of a config (nil: no such line, or not a number).
    static func bootSeconds(in configText: String) -> Int? {
        for line in configText.split(separator: "\n") where line.hasPrefix("boot_seconds=") {
            return Int(line.dropFirst("boot_seconds=".count).trimmingCharacters(in: .whitespaces))
        }
        return nil
    }

    // MARK: How a boot ended

    /// How one boot of the game ended, from the next launch's verdict (`RunJournal.previousRun`) or from the chain returning in this process.
    enum RunEnd: Equatable {
        /// the shim's time limit ended it (`clean`: the guest's graceful exit finished)
        case timeLimit(clean: Bool)
        /// the player quit the game
        case playerQuit
        /// a fatal signal in the guest (the shim's `received SIG…` line, or the engine's `[dm] CRASH` line)
        case fault
        /// the process was killed with no line of its own (Jetsam, the watchdog)
        case killed
        /// the game ended itself (`svcExitProcess`)
        case guestExit
        /// `gameapp_run_chain` came back in this process with this code
        case returned(rc: Int32)
        /// no boot left a verdict (the app was closed before the game started)
        case noRun
    }

    /// The verdict codes of `ibuilder_classify_previous_run_exit` (IBUILDER_PREV_*), with this boot's chain log telling the time limit from the
    /// player's Quit when the exit did not finish (the shim's `boot time limit N s reached` line; `… disarmed` is the other case), and a
    /// `[dm] CRASH` line in this run's guest output telling a fault the engine owned (its handler, not the shim's, took the signal) from a
    /// silent kill.
    static func runEnd(verdictCode: Int32, chainText: String, guestHasCrash: Bool) -> RunEnd {
        switch verdictCode {
        case 0: return .timeLimit(clean: true)
        case 1: return .playerQuit
        case 2:
            let reached = chainText.split(separator: "\n").contains { $0.contains("time limit") && $0.contains("reached") && !$0.contains("disarmed") }
            return reached ? .timeLimit(clean: false) : .playerQuit
        case 3: return .fault
        case 5: return .guestExit
        default: return guestHasCrash ? .fault : .killed
        }
    }

    /// How a boot that came back in this process ended: the player's in-process Quit, a boot the core refused before loading anything
    /// (`ibuilder_boot_refused_reload`: a spent host, a framework image already loaded — the game never ran, so nothing was tested), or the
    /// chain's code.
    static func returnedEnd(rc: Int32, playerQuit: Bool, reloadRefused: Bool) -> RunEnd {
        if playerQuit { return .playerQuit }
        if reloadRefused { return .noRun }
        return .returned(rc: rc)
    }

    /// The first word of a signature: `faute` whenever this run's guest output carries a crash line (the engine's handler took the signal: the
    /// verdict may still read « killed »), else `tué` for a kill and `rc=N` for a chain that came back with N.
    static func signatureKind(end: RunEnd, guestHasCrash: Bool) -> String {
        switch end {
        case .fault: return "faute"
        case .killed: return guestHasCrash ? "faute" : "tué"
        case .returned(let rc): return guestHasCrash ? "faute" : "rc=\(rc)"
        case .timeLimit, .playerQuit, .guestExit, .noRun: return "fin"
        }
    }

    /// The codes a returned chain uses for « not a failure » (`CrashDoctor.isFailure`: 0, 75, 130, 131).
    static func isFailureCode(_ rc: Int32) -> Bool { rc != 0 && rc != 75 && rc != 130 && rc != 131 }

    /// The success criterion of one test boot.
    ///   * pass: the boot reached its time limit (`targetSeconds`: 30 s past the crash), or the player quit after that much time;
    ///   * fail: it crashed with the SAME signature as the crash being searched;
    ///   * otherFailure: it failed differently (another crash, the game ended itself, the boot came back early) — not the same crash, not a pass;
    ///   * unresolved: nothing can be said (the player quit early, the boot did not run, it was interrupted): the step is asked again.
    static func evaluate(end: RunEnd, survivedSeconds: Int?, targetSeconds: Int, signature: CrashSignature?, original: CrashSignature) -> FlagBisect.Outcome {
        switch end {
        case .timeLimit:
            return .pass
        case .playerQuit:
            if let s = survivedSeconds, s >= targetSeconds { return .pass }
            return .unresolved
        case .fault, .killed:
            guard let signature else { return .otherFailure }
            return signature.key == original.key ? .fail : .otherFailure
        case .returned(let rc):
            if rc == 130 || rc == 131 { return .unresolved }
            guard isFailureCode(rc) else { return .otherFailure }
            guard let signature else { return .otherFailure }
            return signature.key == original.key ? .fail : .otherFailure
        case .guestExit:
            return .otherFailure
        case .noRun:
            return .unresolved
        }
    }

    /// Whether a failed PLAY run can come from an experimental setting: a fault, a kill while the game ran, the engine refusing to start, or a
    /// failure whose logs carry a crash line — and not one of the causes CrashDoctor names that no setting changes (keys, a solid archive,
    /// an unprepared module, a game with nothing to boot).
    static func isPlausiblyFlagRelated(end: RunEnd, logText: String) -> Bool {
        let l = logText.lowercased()
        let unrelated = ["prod.keys", "header_key", "titlekek", "master_key", "ro_load_aot_nro", "dlopen failed"]
        if unrelated.contains(where: { l.contains($0) }) { return false }
        switch end {
        case .fault, .killed:
            return true
        case .returned(let rc):
            guard isFailureCode(rc) else { return false }
            // 3 nothing to boot, 4 no shader library, 5 no playable game, 1 the boot did not run: a rebuild's business, not a setting's
            if [1, 3, 4, 5].contains(rc) { return false }
            return rc == 2 || !CrashSignature.crashLines(logText).isEmpty
        case .timeLimit, .playerQuit, .guestExit, .noRun:
            return false
        }
    }

    // MARK: Guard rails

    /// What keeps the search (its start, or one of its boots) from running now, most important first.
    enum Block: Equatable {
        case notBuilt
        case buildRunning
        case batchReassembly
        case shaderPrep
        case bootPreparing
        case otherGame(String)
    }

    static func block(built: Bool, chainRunning: Bool, batchRunning: Bool, shaderPrepActive: Bool, bootPreparing: Bool,
                      sessionGame: String?, sessionGameName: String?, titleID: String) -> Block? {
        if chainRunning { return .buildRunning }
        if batchRunning { return .batchReassembly }
        if shaderPrepActive { return .shaderPrep }
        if bootPreparing { return .bootPreparing }
        if let g = sessionGame, g.caseInsensitiveCompare(titleID) != .orderedSame { return .otherGame(sessionGameName ?? g) }
        if !built { return .notBuilt }
        return nil
    }
}

// MARK: - The search (ddmin, replayed from the results)

enum FlagBisect {
    enum Outcome: String, Codable, Equatable {
        case pass, fail, otherFailure, unresolved
    }

    enum Conclusion: Codable, Equatable {
        /// `keep`: the TESTED passing mask with the most candidates on (the fix turns the others off); `culprit`: the 1-minimal failing
        /// set ddmin isolated (nil when the cap ended the search first)
        case fixed(keep: UInt32, culprit: UInt32?)
        /// every candidate off, the game crashed the same way: the settings are not the cause
        case noCulprit
        /// no tested combination passed (the cap, or every test failed in another way)
        case notFound
    }

    enum Step: Equatable {
        case test(UInt32)
        case finished(Conclusion)
    }

    /// The latest resolved outcome of each mask (an unresolved test is asked again).
    static func results(_ trials: [FlagTrialRecord]) -> [UInt32: Outcome] {
        var out: [UInt32: Outcome] = [:]
        for t in trials where t.outcome != .unresolved { out[t.mask] = t.outcome }
        return out
    }

    /// The next boot, or the end.  Deterministic: ddmin is replayed from the start over the known results, and the first test it needs that
    /// has no result is the next one.  The original crash is the full mask's failing result.
    ///   1. every candidate off first: if that crashes the same way, the candidates are not the cause (`noCulprit`), and if it passes, the
    ///      crash needs at least one of them;
    ///   2. ddmin on the candidates (subsets, then complements, then a finer split) down to a 1-minimal failing set;
    ///   3. the complement of that set is tested, unless a passing mask with as many candidates on is already known;
    ///   4. the answer is the passing mask with the most candidates on: every fix it proposes was seen to work.
    static func next(count: Int, results raw: [UInt32: Outcome], runsUsed: Int, maxRuns: Int) -> Step {
        let full = FlagDoctorLogic.fullMask(count)
        var results = raw
        results[full] = .fail
        let budget = runsUsed < maxRuns
        func conclude(_ culprit: UInt32?) -> Step {
            let passing = results.filter { $0.value == .pass }.map(\.key)
            guard let best = passing.max(by: { a, b in
                a.nonzeroBitCount != b.nonzeroBitCount ? a.nonzeroBitCount < b.nonzeroBitCount : a < b
            }) else { return .finished(.notFound) }
            return .finished(.fixed(keep: best, culprit: culprit))
        }
        guard count > 0 else { return .finished(.notFound) }

        // 1. the baseline
        switch results[0] {
        case nil: return budget ? .test(0) : conclude(nil)
        case .fail?: return .finished(.noCulprit)
        case .otherFailure?: return .finished(.notFound)
        default: break
        }

        // 2. ddmin
        var c = full
        var n = 2
        while c.nonzeroBitCount >= 2 {
            let parts = split(c, into: n)
            var reduced = false
            for p in parts {
                guard let r = results[p] else { return budget ? .test(p) : conclude(nil) }
                if r == .fail { c = p; n = 2; reduced = true; break }
            }
            if !reduced && parts.count > 2 {
                for p in parts {
                    let comp = c & ~p
                    guard let r = results[comp] else { return budget ? .test(comp) : conclude(nil) }
                    if r == .fail { c = comp; n = max(n - 1, 2); reduced = true; break }
                }
            }
            if !reduced {
                if n >= c.nonzeroBitCount { break }
                n = min(n * 2, c.nonzeroBitCount)
            }
        }

        // 3. the fix's own test
        let keep = full & ~c
        let bestKnown = results.filter { $0.value == .pass }.map { $0.key.nonzeroBitCount }.max() ?? -1
        if results[keep] == nil && keep.nonzeroBitCount > bestKnown {
            return budget ? .test(keep) : conclude(c)
        }
        return conclude(c)
    }

    /// The bits of `mask`, in index order, cut into `n` runs as even as possible (the first ones shorter).
    static func split(_ mask: UInt32, into n: Int) -> [UInt32] {
        let bits = (0..<32).filter { mask & (UInt32(1) << UInt32($0)) != 0 }
        let k = bits.count
        guard k > 0 else { return [] }
        let parts = max(1, min(n, k))
        var out: [UInt32] = []
        for i in 0..<parts {
            let lo = i * k / parts, hi = (i + 1) * k / parts
            var m: UInt32 = 0
            for b in bits[lo..<hi] { m |= UInt32(1) << UInt32(b) }
            out.append(m)
        }
        return out
    }
}

// MARK: - The session (persisted)

struct FlagTrialRecord: Codable, Equatable {
    let mask: UInt32
    let outcome: FlagBisect.Outcome
    /// how long the boot ran, when known
    let seconds: Int?
}

struct PendingTrial: Codable, Equatable {
    let mask: UInt32
    /// the boot started (`ChainRunner.bootNow`): the next launch's verdict is this test's
    var started = false
    var startedAt: Date?
    var pid: Int32?
}

/// One search, written to Application Support/FlagDoctor/session.json before any setting is touched.
struct FlagDoctorSession: Codable, Equatable {
    static let formatVersion = 1
    var version = FlagDoctorSession.formatVersion
    let titleID: String
    let gameName: String
    let candidates: [FlagCandidate]
    let signature: CrashSignature
    let targetSeconds: Int
    let maxRuns: Int
    var trials: [FlagTrialRecord] = []
    var runsUsed = 0
    var pending: PendingTrial?
    /// The game's settings may differ from the player's (a test boot's are written, or being written): the restore must run before anything
    /// reads them.  Set BEFORE the first write, cleared AFTER the restore.
    var settingsDirty = false
    /// gameapp.config carries a test boot's `boot_seconds`: written back to `configOriginalBootSeconds` by the restore
    var configPatched = false
    var configOriginalBootSeconds = 0
    var conclusion: FlagBisect.Conclusion?
    let createdAt: Date

    /// The started test never ran (the core refused its boot): it is given back — no result, its run not counted — and the same step is asked
    /// again.
    mutating func withdrawUnrunTrial() {
        guard pending?.started == true else { return }
        pending = nil
        runsUsed = max(0, runsUsed - 1)
    }

    var step: FlagBisect.Step {
        if let conclusion { return .finished(conclusion) }
        return FlagBisect.next(count: candidates.count, results: FlagBisect.results(trials), runsUsed: runsUsed, maxRuns: maxRuns)
    }

    static func encode(_ s: FlagDoctorSession) -> Data? {
        let e = JSONEncoder()
        e.dateEncodingStrategy = .iso8601
        e.outputFormatting = [.prettyPrinted, .sortedKeys]
        return try? e.encode(s)
    }

    static func decode(_ data: Data) -> FlagDoctorSession? {
        let d = JSONDecoder()
        d.dateDecodingStrategy = .iso8601
        guard let s = try? d.decode(FlagDoctorSession.self, from: data), s.version == formatVersion,
              !s.candidates.isEmpty, s.candidates.count <= FlagDoctorLogic.maxCandidates else { return nil }
        return s
    }
}

// MARK: - Crash signature

/// A crash, said in a way that does not change from one run to the next: the kind of end and the crash lines of THIS run's logs, with
/// addresses, offsets, numbers and paths taken out.  `key` (FNV-1a 64, hex) is what the known-fixes file is indexed by.
struct CrashSignature: Codable, Equatable {
    let text: String
    let key: String

    init(text: String) {
        self.text = text
        self.key = CrashSignature.fnv1a64(text)
    }

    /// The words that make a log line a crash line (case-insensitive).
    static let crashWords = ["crash", "received sig", "fatal", "panic", "abort", "assert", "unhandled", "exception", "segfault", "bad access"]

    static func crashLines(_ text: String) -> [String] {
        text.split(separator: "\n").map(String.init).filter { line in
            let l = line.lowercased()
            guard !l.contains("graceful exit"), !l.hasPrefix("[app]") else { return false }
            return crashWords.contains { l.contains($0) }
        }
    }

    /// This run's part of `gameapp.guest.log` (append-only, one `==== guest output, pid N …` header per boot).  With `pid`, a section of
    /// another process is not this run's: nil (the boot died before its output was redirected).  No header in the tail: the whole tail.
    static func guestSection(_ text: String, pid: Int32?) -> String? {
        guard let r = text.range(of: "==== guest output, pid ", options: .backwards) else { return pid == nil ? text : nil }
        let rest = text[r.upperBound...]
        if let pid {
            let digits = rest.prefix { $0.isNumber }
            guard Int32(digits) == pid else { return nil }
        }
        return String(rest)
    }

    /// The chain log from this boot on (the shim's `stage 5 boot` / boot-only line), or the whole tail when neither is in it.
    static func bootSection(_ chainText: String) -> String {
        let marks = ["Documents/gameapp.boot-only found", "stage 5 boot"]
        let found = marks.compactMap { chainText.range(of: $0, options: .backwards) }.max { $0.lowerBound < $1.lowerBound }
        guard let found else { return chainText }
        return String(chainText[found.lowerBound...])
    }

    private static func replace(_ s: String, _ pattern: String, _ with: String) -> String {
        guard let re = try? NSRegularExpression(pattern: pattern) else { return s }
        return re.stringByReplacingMatches(in: s, range: NSRange(s.startIndex..., in: s), withTemplate: with)
    }

    /// One line, with what changes from run to run taken out: `sym+0x4c` → `sym`, any hexadecimal or long hex run → `#`, a UUID → `#`, a path →
    /// its last component, any number → `#`, blanks collapsed; at most 160 characters.
    static func normalize(_ line: String) -> String {
        var s = line
        // the engine's `sig=11` keeps its signal (every other number goes): SIGBUS and SIGSEGV are not the same crash
        for (num, name) in [("4", "ILL"), ("5", "TRAP"), ("6", "ABRT"), ("8", "FPE"), ("10", "BUS"), ("11", "SEGV")] {
            s = replace(s, "\\bsig=\(num)\\b", "sig=SIG\(name)")
        }
        s = replace(s, "[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}", "#")
        // a path (at the start of a word) keeps its last component
        s = replace(s, "(?<![^\\s('\"=])(?:file://)?~?/[^\\s'\"]*/", "")
        s = replace(s, "\\+\\s*0x[0-9A-Fa-f]+", "")
        s = replace(s, "0x[0-9A-Fa-f]+", "#")
        s = replace(s, "\\b[0-9A-Fa-f]{8,}\\b", "#")
        s = replace(s, "[0-9]+", "#")
        s = replace(s, "\\s+", " ")
        s = s.trimmingCharacters(in: .whitespaces)
        if s.count > 160 { s = String(s.prefix(160)) }
        return s
    }

    /// Whether the crash lines name code (`pc=` or `lr=` followed by a symbol): only then can the same signature be trusted on another game.
    /// A bare `pc=#` says « some fault in some game »: the signature is then the game's own.
    static func isSymbolized(_ normalizedLines: [String]) -> Bool {
        normalizedLines.contains { l in
            guard let re = try? NSRegularExpression(pattern: "\\b(?:pc|lr)=[^#\\s]") else { return false }
            return re.firstMatch(in: l, range: NSRange(l.startIndex..., in: l)) != nil
        }
    }

    /// The signature of a failed run.  `kind` is `faute` (a fault), `tué` (a kill), `rc=N` (the chain came back with N).  The crash lines are the
    /// last two of this run's guest output and the last one of this boot's chain log.  A signature without a symbolized frame carries the
    /// title id: a kill or an anonymous fault is only « the same crash » on the same game.
    static func make(kind: String, guestText: String?, chainText: String, titleID: String) -> CrashSignature {
        var lines: [String] = []
        if let guestText { lines += crashLines(guestText).suffix(2).map(normalize) }
        lines += crashLines(bootSection(chainText)).suffix(1).map(normalize)
        var parts = [kind]
        parts += lines.filter { !$0.isEmpty }
        if !isSymbolized(lines) { parts.append("jeu=\(titleID.uppercased())") }
        return CrashSignature(text: parts.joined(separator: " | "))
    }

    static func fnv1a64(_ s: String) -> String {
        var h: UInt64 = 0xcbf2_9ce4_8422_2325
        for b in s.utf8 {
            h ^= UInt64(b)
            h = h &* 0x0000_0100_0000_01b3
        }
        return String(format: "%016llx", h)
    }
}

// MARK: - Known fixes (Application Support/FlagDoctor/known-fixes.tsv)

/// A crash signature and the settings whose turning off made the game hold.
struct KnownFlagFix: Equatable {
    let key: String
    /// candidate ids (`flag:HYPER_EXP_…`, `row:<key>`)
    let turnOff: [String]
    let titleID: String
    let date: Date
    let signature: String
}

/// The file, one fix per line, UTF-8, tab-separated, `#` lines are comments:
///
///     v1 <TAB> key <TAB> ids to turn off (comma-separated) <TAB> title id <TAB> date (ISO 8601) <TAB> normalized signature
///
/// `key` is the FNV-1a 64 of the signature (16 hex digits); one line per key (the latest fix wins); at most `limit` lines (the oldest go).
/// A line that does not parse is dropped, never guessed.
enum KnownFlagFixes {
    static let limit = 64
    static let header = """
    # iBuilderNX · Médecin automatique : plantages déjà corrigés (format v1)
    # v1<TAB>clé (FNV-1a 64 de la signature)<TAB>réglages à désactiver (ids, virgules)<TAB>title id<TAB>date ISO 8601<TAB>signature normalisée
    """

    private static var iso: ISO8601DateFormatter {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime]
        return f
    }

    static func parse(_ text: String) -> [KnownFlagFix] {
        var out: [KnownFlagFix] = []
        for raw in text.split(separator: "\n") {
            let line = raw.trimmingCharacters(in: CharacterSet(charactersIn: "\r"))
            if line.hasPrefix("#") || line.trimmingCharacters(in: .whitespaces).isEmpty { continue }
            let f = line.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
            guard f.count == 6, f[0] == "v1", f[1].count == 16, f[1].allSatisfy({ $0.isHexDigit }),
                  let date = iso.date(from: f[4]) else { continue }
            let ids = f[2].split(separator: ",").map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
            guard !ids.isEmpty, ids.allSatisfy({ $0.hasPrefix("flag:") || $0.hasPrefix("row:") }) else { continue }
            out.append(KnownFlagFix(key: f[1].lowercased(), turnOff: ids, titleID: f[3], date: date, signature: f[5]))
        }
        return out
    }

    static func serialize(_ fixes: [KnownFlagFix]) -> String {
        func clean(_ s: String) -> String { s.replacingOccurrences(of: "\t", with: " ").replacingOccurrences(of: "\n", with: " ").replacingOccurrences(of: "\r", with: " ") }
        var lines = [header]
        for f in fixes {
            lines.append(["v1", f.key, f.turnOff.map(clean).joined(separator: ","), clean(f.titleID), iso.string(from: f.date), clean(f.signature)].joined(separator: "\t"))
        }
        return lines.joined(separator: "\n") + "\n"
    }

    /// `fixes` with `fix` in: the line of the same key replaced, the oldest dropped past `limit`; sorted oldest first.
    static func upsert(_ fixes: [KnownFlagFix], _ fix: KnownFlagFix, limit: Int = KnownFlagFixes.limit) -> [KnownFlagFix] {
        var out = fixes.filter { $0.key != fix.key }
        out.append(fix)
        out.sort { $0.date < $1.date }
        if out.count > limit { out.removeFirst(out.count - limit) }
        return out
    }

    static func lookup(_ fixes: [KnownFlagFix], key: String) -> KnownFlagFix? {
        fixes.last { $0.key == key.lowercased() }
    }

    /// The candidates a known fix turns off on this game: the ones it names that are active here.  Empty: the fix does not apply.
    static func applicable(_ fix: KnownFlagFix, to candidates: [FlagCandidate]) -> [FlagCandidate] {
        let ids = Set(fix.turnOff)
        return candidates.filter { ids.contains($0.id) }
    }
}

/// The profile-fix rules of the game page's diagnosis: a log line after a failed or crashed launch -> one fix the player confirms, which the page can undo
/// (« Revenir au profil d'origine »: the settings.tsv saved before the fix, and the OpenGL capture marker removed if the fix created it). Pure: the app reads the logs and writes.
enum ProfileFixRules {
    /// The last launch of the chain log stopped because iOS refused the signature of the game's framework: the game never started, so none of its
    /// settings is the cause. Only the lines after the last « chain run start » count (the refusal may have been solved since).
    static func sandboxBlockedMmap(chainLog: String) -> Bool {
        let last = chainLog.range(of: "chain run start", options: .backwards).map { chainLog[$0.upperBound...] } ?? chainLog[...]
        return last.localizedCaseInsensitiveContains("sandbox blocked mmap")
    }

    static func signatureRefused(chainLog: String) -> Bool {
        let last = chainLog.range(of: "chain run start", options: .backwards).map { chainLog[$0.upperBound...] } ?? chainLog[...]
        return last.contains("iOS refused the signature of the game's framework") || last.localizedCaseInsensitiveContains("sandbox blocked mmap")
    }

    enum Action: String, Equatable, CaseIterable {
        /// `draw with no usable program` (the host's GL path, hle_gl.m): the game's GL programs were not captured. Fix: `profile-derived/<tid>/gl_capture.tsv`
        /// (the chain's `glcapture::wanted`), the next run records them.
        case glCapture = "gl_capture"
        /// iOS killed the game for its memory (jetsam / out of memory). Fix: the « Mémoire » profile.
        case memoryPreset = "memory"
        /// A code module (subsdk) the boot looked for is missing from the build. Fix: rebuild the game (advice: nothing to write).
        case rebuild = "rebuild"
    }

    struct Rule: Equatable {
        let action: Action
        /// a line matches when it contains one of `any` (lowercased) and, if `also` is not empty, one of `also`
        let any: [String]
        let also: [String]
        /// whole-word needles (a regex `\b…\b` each), for short words such as « oom »
        let words: [String]
    }

    /// First match wins, in this order (the most specific first).
    static let table: [Rule] = [
        Rule(action: .rebuild, any: ["subsdk"], also: ["missing", "not found", "no such file", "introuvable", "manquant", "absent", "cannot open", "can't open"], words: []),
        Rule(action: .glCapture, any: ["no usable program"], also: [], words: []),
        Rule(action: .memoryPreset, any: ["jetsam", "out of memory", "memorystatus", "exc_resource", "per-process-limit", "mémoire insuffisante"], also: [], words: ["oom"]),
    ]

    /// The newest lines decide (a log can hold an older, fixed cause): the lines are read from the end.
    static func match(logText: String, maxLines: Int = 800) -> Action? {
        let lines = logText.split(whereSeparator: \.isNewline).suffix(maxLines).reversed().map { $0.lowercased() }
        for line in lines {
            for rule in table where matches(rule, line) { return rule.action }
        }
        return nil
    }

    static func matches(_ rule: Rule, _ lowered: String) -> Bool {
        let hitAny = rule.any.contains { lowered.contains($0) }
            || rule.words.contains { w in lowered.range(of: "\\b\(NSRegularExpression.escapedPattern(for: w))\\b", options: .regularExpression) != nil }
        guard hitAny else { return false }
        return rule.also.isEmpty || rule.also.contains { lowered.contains($0) }
    }

    /// `games/<id>/profile-fix-undo.tsv`: what « Revenir au profil d'origine » puts back. Line 1 `#profile-fix<TAB><action>`, line 2 `#gl_capture_created<TAB>0|1`,
    /// line 3 `#settings<TAB>present|absent`, then the settings.tsv text as it was.
    struct Undo: Equatable {
        let action: Action
        let glCaptureCreated: Bool
        /// nil: the game had no settings.tsv (undo removes it)
        let settingsText: String?
        /// The rows the fixes wrote (key → value). « Revenir au profil d'origine » puts back only these keys, and only while they still hold the fix's
        /// value: a change made after the fix (the sheet, auto-tune, touch, language) stays. Empty: a record of an earlier version (whole file back).
        var fixRows: [String: String] = [:]
        /// The rows a fix took away because they would have won over its own (key → the value it had): « Revenir au profil d'origine » gives them back.
        var removedRows: [String: String] = [:]

        init(action: Action, glCaptureCreated: Bool, settingsText: String?, fixRows: [String: String] = [:], removedRows: [String: String] = [:]) {
            self.action = action
            self.glCaptureCreated = glCaptureCreated
            self.settingsText = settingsText
            self.fixRows = fixRows
            self.removedRows = removedRows
        }

        func encode() -> String {
            let rows = fixRows.keys.sorted().map { "#row\t\($0)\t\(fixRows[$0]!)\n" }.joined()
                + removedRows.keys.sorted().map { "#removed\t\($0)\t\(removedRows[$0]!)\n" }.joined()
            return "#profile-fix\t\(action.rawValue)\n#gl_capture_created\t\(glCaptureCreated ? 1 : 0)\n" + rows
                + "#settings\t\(settingsText == nil ? "absent" : "present")\n" + (settingsText ?? "")
        }

        static func decode(_ text: String) -> Undo? {
            var rest = Substring(text)
            func header(_ name: String) -> String? {
                guard let nl = rest.firstIndex(of: "\n") else { return nil }
                let line = rest[rest.startIndex..<nl]
                let f = line.split(separator: "\t", maxSplits: 1)
                guard f.count == 2, f[0] == "#" + name else { return nil }
                rest = rest[rest.index(after: nl)...]
                return String(f[1])
            }
            guard let a = header("profile-fix").flatMap(Action.init(rawValue:)),
                  let gl = header("gl_capture_created"), gl == "0" || gl == "1" else { return nil }
            var rows: [String: String] = [:]
            while rest.hasPrefix("#row\t"), let r = header("row") {
                let kv = r.split(separator: "\t", maxSplits: 1, omittingEmptySubsequences: false)
                guard kv.count == 2, !kv[0].isEmpty else { return nil }
                rows[String(kv[0])] = String(kv[1])
            }
            var removed: [String: String] = [:]
            while rest.hasPrefix("#removed\t"), let r = header("removed") {
                let kv = r.split(separator: "\t", maxSplits: 1, omittingEmptySubsequences: false)
                guard kv.count == 2, !kv[0].isEmpty else { return nil }
                removed[String(kv[0])] = String(kv[1])
            }
            guard let st = header("settings"), st == "present" || st == "absent" else { return nil }
            return Undo(action: a, glCaptureCreated: gl == "1", settingsText: st == "present" ? String(rest) : nil, fixRows: rows, removedRows: removed)
        }

        /// The value of `key` in the original settings text (nil: absent).
        func originalValue(_ key: String) -> String? {
            for line in (settingsText ?? "").split(separator: "\n") {
                let f = line.split(separator: "\t", maxSplits: 1, omittingEmptySubsequences: false)
                if f.count == 2, f[0] == Substring(key) { return String(f[1]) }
            }
            return nil
        }

        /// What undo writes for the rows of the fixes, given what settings.tsv holds now (`current(key)`): (key, original value or nil to remove).
        /// A key the player changed since the fix is left as it is.  The rows the fix removed come back while its own rows still stand (a profile
        /// picked since has its own), each unless something was chosen in its place; they come first, so a write that fails can be done again.
        func restoreRows(current: (String) -> String?) -> [(key: String, value: String?)] {
            let stands = fixRows.allSatisfy { current($0.key) == $0.value }
            let back: [(key: String, value: String?)] = stands ? removedRows.keys.sorted().filter { current($0) == nil }.map { ($0, removedRows[$0]) } : []
            return back + fixRows.keys.sorted().compactMap { k in
                current(k) == fixRows[k] ? (k, originalValue(k)) : nil
            }
        }

        /// The record to keep when a fix is applied: the first original settings stay; a capture marker created by
        /// any of the fixes is noted, so « Revenir au profil d'origine » removes it too; the rows of every fix are noted (the latest value wins), and
        /// those taken away (the first value taken wins: it is the original one).
        static func record(existing: Undo?, action: Action, settingsText: String?, markerExisted: Bool, rows: [String: String] = [:],
                           removed: [String: String] = [:]) -> Undo {
            let created = action == .glCapture && !markerExisted
            guard let existing else { return Undo(action: action, glCaptureCreated: created, settingsText: settingsText, fixRows: rows, removedRows: removed) }
            return Undo(action: existing.action, glCaptureCreated: existing.glCaptureCreated || created, settingsText: existing.settingsText,
                        fixRows: existing.fixRows.merging(rows) { _, new in new }, removedRows: existing.removedRows.merging(removed) { old, _ in old })
        }
    }
}
