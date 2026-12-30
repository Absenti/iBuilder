import Foundation

/// When a game session may open the shader translator (`ShaderBridge.sessionTool`), and how large its heap is there.  Pure: no UIKit, no FFI (`scripts/gate-swift-tests.sh`).
///
/// Measured 2026-12-22 with the bridge of the iPhone and of the simulator (.NET 9.0.23), with one heap: the runtime reserves 512 MB of addresses in one piece and commits 6 MB of it.  With
/// `DOTNET_GCSegmentSize` at 32 MB it reserves 64 MB (69 MB in all with its threads), translates the 551 shaders of DEAD OR ALIVE to the same bytes, and starts in a hole of 96 MB; in one
/// of 80 MB it ends the process.  So a hole is asked for before it starts, never after.
enum ShaderBridgeLogic {
    /// Read by the runtime once, when its first function is called: hexadecimal, no prefix.
    static let segmentVariable = "DOTNET_GCSegmentSize"
    /// 32 MB.  For a build too, with a heap a core (`heapsVariable`): the runtime's own size would reserve 20 GB of addresses then.  Not for a build that gets
    /// one heap: with several threads on it, it makes the translation about twice as slow.
    static let gameSegment = "2000000"

    /// 1, how the bridge is built: a heap a core.  The threads of a build no longer wait for one another at each collection: faster, less memory at the peak, the same bytes (measured on a Mac,
    /// `RyujinxShaderBridge.csproj`).  0: one heap, for a translator that a game opens: its cores are not to be taken by the collector's threads.  One a build opened stays as it is for the game
    /// played after it in the same process, idle unless that game lacks a shader.
    static let heapsVariable = "DOTNET_gcServer"
    /// The most heaps (hexadecimal): as many as a build has threads, also on an iPad with more cores, where each heap would cost addresses for nothing.
    static let heapCountVariable = "DOTNET_GCHeapCount"

    /// What a runtime opened for a build reads; nil: nothing.  `endedTheApp`: the app was gone before the runtime had answered, the last time this version of it opened one so: one heap, as before.
    static func buildStart(endedTheApp: Bool) -> [(name: String, value: String?)] {
        [(segmentVariable, endedTheApp ? nil : gameSegment), (heapsVariable, endedTheApp ? "0" : nil), (heapCountVariable, endedTheApp ? nil : "6")]
    }

    /// The note kept while a build's runtime starts (`Documents`), with the app's version in it: another version tries again.
    static let startNote = "gameapp.translator-start"

    /// Beside a running game: what the runtime takes, and as much again and more for Metal, which allocates all along the game.
    static let holeInGame: UInt64 = 256 << 20
    /// A few shaders cost 1 to 10 MB, a whole library 40 to 60 MB.  Under this much left, iOS is about to end the game anyway.
    static let memoryInGame: UInt64 = 160 << 20
    /// Before the engine: more than this in one piece and the addresses are not short (no LiveContainer, extended addressing): the game's block does not notice the translator.
    static let holeWide: UInt64 = 16 << 30

    enum Opening: Equatable {
        case open
        /// Not now, but the same shader is asked for again once the game runs, and the translator opens then: nothing is lost.
        case onceTheGameRuns
        case noRoom
    }

    /// `engineLoaded`: the game's framework is in this process.  `largestHole`: the largest free block of addresses.  `available`: what iOS still grants this process, nil where there is no limit
    /// (the simulator).  `refusedInGame`: the last session of this game had no room for the translator while it ran.
    ///
    /// Where addresses are short (LiveContainer: one hole of 6 GB) the game's framework and its block come first, so the translator waits for the game to ask: opening it before could leave
    /// the block in two pieces, and the game would not start.  A game that then has no room for it is the exception: its next start opens it first, for shaders already known.
    static func opening(engineLoaded: Bool, largestHole: UInt64, available: UInt64?, refusedInGame: Bool) -> Opening {
        if engineLoaded {
            guard largestHole >= holeInGame, (available ?? .max) >= memoryInGame else { return .noRoom }
            return .open
        }
        return largestHole >= holeWide || (refusedInGame && largestHole >= holeInGame) ? .open : .onceTheGameRuns
    }

    /// The refusals of one session.  The core asks for several shaders at once, on several threads, then again some seconds later, when the game may have given memory back: calls close
    /// together are one refusal.  The journal gets a line for each, the player one message, and not for the first.
    struct Refusals: Equatable {
        private(set) var count = 0
        private var last: TimeInterval?

        mutating func note(at now: TimeInterval) -> (isNew: Bool, tellsPlayer: Bool) {
            defer { last = now }
            if let last, now - last < 3 { return (false, false) }
            count += 1
            return (true, count == 2)
        }
    }
}
