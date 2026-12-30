import Foundation

/// Pure accessibility logic (Point 9):
/// - VoiceOver description builders for SwiftUI screens (Library, Build, Game Sheet, Settings).
/// - One-handed mode and hold-to-toggle for physical gamepads (`GCController`): in the in-game menu (the app reads the controller) and in the game (the engine does, `engineEnv`).
/// - Explicit boundary: the touch pad is drawn and read by the host (`dm_front_pad_*`), so neither applies to it.
enum AccessibilityLogic {
    static let settingsKey = "accessibility_prefs_v1"

    enum OneHandedMode: String, CaseIterable, Codable, Identifiable {
        case off = "off"
        case leftHand = "left"
        case rightHand = "right"
        var id: String { rawValue }
    }

    enum PhysicalButton: String, CaseIterable, Codable, Hashable, Identifiable {
        case l1 = "L1"
        case r1 = "R1"
        case l2 = "L2"
        case r2 = "R2"
        case a = "A"
        case b = "B"
        case x = "X"
        case y = "Y"
        var id: String { rawValue }
    }

    struct Prefs: Codable, Equatable {
        var oneHandedMode: OneHandedMode = .off
        var holdToToggle: Set<PhysicalButton> = []
        var reduceOverlayMotion: Bool = false

        static func decode(_ data: Data) -> Prefs? {
            try? JSONDecoder().decode(Prefs.self, from: data)
        }

        func encode() -> Data? {
            let enc = JSONEncoder()
            enc.outputFormatting = [.sortedKeys]
            return try? enc.encode(self)
        }
    }

    /// Remaps the active hand's trigger to the opposite shoulder so a one-handed player can reach
    /// both `L1` and `R1` from a single side of a physical controller:
    /// - `.leftHand`: `L2 -> R1` (left hand triggers both `L1` and `R1` via `L1`/`L2`)
    /// - `.rightHand`: `R2 -> L1` (right hand triggers both `R1` and `L1` via `R1`/`R2`)
    /// Does NOT touch the host-rendered touch pad (`dm_front_pad_*`).
    static func remapPhysicalButton(_ button: PhysicalButton, mode: OneHandedMode) -> PhysicalButton {
        switch mode {
        case .off:
            return button
        case .leftHand:
            switch button {
            case .l2: return .r1
            default: return button
            }
        case .rightHand:
            switch button {
            case .r2: return .l1
            default: return button
            }
        }
    }

    /// What the engine is told of them at a game's launch: its controllers send the game what these choices say.  The names are the engine's (`L`, `ZL`); a button the one-hand mode moves is
    /// named by what it sends, which is what the engine sees when it keeps a press.  Empty: nothing chosen.
    static func engineEnv(_ prefs: Prefs) -> [(String, String)] {
        var env: [(String, String)] = []
        if prefs.oneHandedMode != .off { env.append(("DM_PAD_ONE_HAND", prefs.oneHandedMode.rawValue)) }
        let names: [PhysicalButton: String] = [.l1: "L", .r1: "R", .l2: "ZL", .r2: "ZR"]
        let kept = Set(prefs.holdToToggle.map { remapPhysicalButton($0, mode: prefs.oneHandedMode) }).map { names[$0] ?? $0.rawValue }.sorted()
        if !kept.isEmpty { env.append(("DM_PAD_HOLD_TOGGLE", kept.joined(separator: ","))) }
        return env
    }
}
