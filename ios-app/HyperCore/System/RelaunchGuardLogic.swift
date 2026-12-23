import Foundation

/// One-shot relaunch marker for « Appliquer et quitter » in Overlay C.
///
/// iOS does not allow an app to relaunch itself after `ibuilder_quit_game` (`SIGTERM`),
/// and `ibuilder_quit_game` consumes `gameapp.boot-only`. This uses a separate marker file
/// (`Documents/gameapp.relaunch-once`) consumed ONCE at the next app open, with a strict
/// anti-loop guard so a crash or stale marker never traps the player in a boot loop.
enum RelaunchGuardLogic {
    static let markerFileName = "gameapp.relaunch-once"
    /// Marker expires after 10 minutes so reopening the app the next day never surprises the player.
    static let maxAgeSeconds: TimeInterval = 600
    /// Allow at most 60 seconds of forward clock skew.
    static let maxFutureSkewSeconds: TimeInterval = 60
    /// Hard anti-loop cap: a marker is strictly single-use.
    static let maxAttempts = 1

    struct Marker: Codable, Equatable {
        var titleID: String
        var armedAt: TimeInterval
        var reason: String
        var attempts: Int
    }

    enum Decision: Equatable {
        case launch(titleID: String)
        case expired
        case refusedLoop(reason: String)
        case deferred(reason: String)
        case invalid
    }

    static func isValidTitleID(_ s: String) -> Bool {
        s.utf8.count == 16 && s.utf8.allSatisfy {
            ($0 >= 48 && $0 <= 57) || ($0 >= 65 && $0 <= 70) || ($0 >= 97 && $0 <= 102)
        }
    }

    /// The run ended because the game asked to be started again: the guest log's exit cause names the call (`[dm] received oe::RestartProgram: graceful exit`).
    /// DELTARUNE restarts at each chapter, Super Smash Bros. Ultimate after a change of language.  `oe::ExecuteProgram` leaves `program.bin` instead (`ProgramSwitch`).
    static func restartedItself(exitCause: String) -> Bool {
        ["received oe::RestartProgram", "received oe::RequestToRelaunchApplication"].contains { exitCause.contains($0) }
    }

    /// Whether a game that restarted itself is booted again by itself.  `endedAt` is the guest log's last write: older than the run's own marker, the line read
    /// in it is an earlier run's (this one died before its log opened).  Not hours later, and not for ever: a game that asks again within a minute of each
    /// start is let go after three times (`shortRuns`: the ones before this one).
    static func selfRestart(startedAt: TimeInterval, endedAt: TimeInterval, now: TimeInterval, shortRuns: Int) -> (isThisRun: Bool, relaunch: Bool, shortRuns: Int) {
        guard endedAt >= startedAt else { return (false, false, 0) }
        let count = endedAt - startedAt < 60 ? shortRuns + 1 : 0
        let age = now - endedAt
        return (true, count <= 3 && age <= maxAgeSeconds && age >= -maxFutureSkewSeconds, count)
    }

    static func encode(_ marker: Marker) -> Data? {
        let enc = JSONEncoder()
        enc.outputFormatting = [.sortedKeys]
        return try? enc.encode(marker)
    }

    static func decode(_ data: Data) -> Marker? {
        try? JSONDecoder().decode(Marker.self, from: data)
    }

    static func evaluate(
        markerData: Data?,
        now: TimeInterval,
        previousRunAbnormal: Bool,
        buildRunning: Bool,
        isPlayable: Bool
    ) -> Decision {
        guard let markerData, let m = decode(markerData) else { return .invalid }
        let tid = m.titleID.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        guard isValidTitleID(tid) else { return .invalid }
        if m.attempts > maxAttempts || m.attempts < 1 {
            return .refusedLoop(reason: "tentatives dépassées")
        }
        if previousRunAbnormal {
            return .refusedLoop(reason: "le lancement précédent s'est terminé anormalement")
        }
        let age = now - m.armedAt
        if age > maxAgeSeconds || age < -maxFutureSkewSeconds {
            return .expired
        }
        if buildRunning {
            return .deferred(reason: "un build est en cours")
        }
        if !isPlayable {
            return .deferred(reason: "jeu non prêt à démarrer")
        }
        return .launch(titleID: tid)
    }
}

/// File-backed one-shot relaunch coordinator over `Documents/gameapp.relaunch-once`.
enum RelaunchGuardStore {
    static func markerURL(documentsDir: URL) -> URL {
        documentsDir.appendingPathComponent(RelaunchGuardLogic.markerFileName)
    }

    static func hasPendingMarker(documentsDir: URL) -> Bool {
        FileManager.default.fileExists(atPath: markerURL(documentsDir: documentsDir).path)
    }

    static func clear(documentsDir: URL) {
        try? FileManager.default.removeItem(at: markerURL(documentsDir: documentsDir))
    }

    @discardableResult
    static func arm(titleID: String, reason: String = "reglages", documentsDir: URL, now: Date = Date()) -> Bool {
        let tid = titleID.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        guard RelaunchGuardLogic.isValidTitleID(tid) else { return false }
        let m = RelaunchGuardLogic.Marker(titleID: tid, armedAt: now.timeIntervalSince1970, reason: reason, attempts: 1)
        guard let data = RelaunchGuardLogic.encode(m) else { return false }
        do {
            try data.write(to: markerURL(documentsDir: documentsDir), options: .atomic)
            return true
        } catch {
            return false
        }
    }

    /// Reads and unconditionally removes `gameapp.relaunch-once` before returning the decision,
    /// guaranteeing the marker can never fire twice even if the subsequent launch crashes.
    static func consume(
        documentsDir: URL,
        now: Date = Date(),
        previousRunAbnormal: Bool,
        buildRunning: Bool,
        isPlayable: (String) -> Bool
    ) -> RelaunchGuardLogic.Decision? {
        let url = markerURL(documentsDir: documentsDir)
        let fm = FileManager.default
        guard fm.fileExists(atPath: url.path) else { return nil }
        let data = try? Data(contentsOf: url)
        try? fm.removeItem(at: url)
        guard let data, let decoded = RelaunchGuardLogic.decode(data) else {
            return .invalid
        }
        let tid = decoded.titleID.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        return RelaunchGuardLogic.evaluate(
            markerData: data,
            now: now.timeIntervalSince1970,
            previousRunAbnormal: previousRunAbnormal,
            buildRunning: buildRunning,
            isPlayable: RelaunchGuardLogic.isValidTitleID(tid) && isPlayable(tid)
        )
    }
}
