import Foundation

/// The rules of the first-launch assistant (`WelcomeView`), pure and unit-tested: when it shows by itself, and what each of its steps already has.
enum WelcomeLogic {
    enum Step: Int, CaseIterable, Identifiable {
        case keys, certificate, memory, game
        var id: Int { rawValue }
        var next: Step? { Step(rawValue: rawValue + 1) }
        var previous: Step? { Step(rawValue: rawValue - 1) }
    }

    /// UserDefaults: it was shown, or this app already had keys or games.  Never offered again by itself.
    static let seenKey = "welcomeSeen"

    /// What is known at launch, once the library is read.
    struct AtLaunch: Equatable {
        var seen: Bool
        var isPlayer: Bool
        var hasKeys: Bool
        var hasGames: Bool
        /// a build, a game, or an interrupted build this launch speaks of
        var busy: Bool
        var isNew: Bool { !hasKeys && !hasGames }
    }

    enum Launch: Equatable { case show, notNow, never }

    /// `.never` is written down: somebody who has keys or games is not new, even after deleting them.  `.notNow` says nothing: the next launch asks again.
    static func atLaunch(_ f: AtLaunch) -> Launch {
        if f.isPlayer || f.seen || !f.isNew { return .never }
        return f.busy ? .notNow : .show
    }

    /// What the memory step says, the first that applies.
    enum Memory: Equatable { case liveContainer, notIncreased, fine, unknown }

    /// `increased`: what the kernel granted this process (`SigningInspector.increasedMemory`), nil where it cannot be read.
    static func memory(inLiveContainer: Bool, increased: Bool?) -> Memory {
        if inLiveContainer { return .liveContainer }
        switch increased {
        case .some(true): return .fine
        case .some(false): return .notIncreased
        case .none: return .unknown
        }
    }

    /// What is already in place, for the check mark of each step.
    struct State: Equatable {
        var hasKeys: Bool
        /// `CertTeamCheck.playInApp`: true, false, or nil (a certificate that a launch must confirm)
        var canPlayInApp: Bool?
        var hasCertificate: Bool
        var memory: Memory
        var hasGames: Bool
    }

    static func isDone(_ step: Step, _ s: State) -> Bool {
        switch step {
        case .keys: return s.hasKeys
        case .certificate: return s.canPlayInApp ?? s.hasCertificate
        case .memory: return s.memory == .fine
        case .game: return s.hasGames
        }
    }
}
