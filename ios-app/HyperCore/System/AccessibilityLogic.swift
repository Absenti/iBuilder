import Foundation

/// Pure accessibility logic (Point 9):
/// - VoiceOver description builders for SwiftUI screens (Library, Build, Game Sheet, Settings).
/// - One-handed mode and hold-to-toggle state machine for physical gamepads (`GCController`) and the app layer.
/// - Explicit boundary: touch-screen button layout/remapping during gameplay is drawn by the prebuilt host
///   (`dm_front_pad_*`), so one-handed / hold-to-toggle on the touch pad requires host support.
enum AccessibilityLogic {
    static let settingsKey = "accessibility_prefs_v1"

    /// Honest boundary shown in the Settings UI and tests.
    static let hostTouchPadBoundary = "Le jeu à une main et l'appui maintenu en interrupteur fonctionnent sur les manettes physiques et les menus de l'app. Sur la manette tactile dessinée par le moteur (dm_front_pad_*), ils dépendent du moteur."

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

    /// Stateful hold-to-toggle processor for physical controllers and app actions:
    /// when a button is enabled in `configured`, each rising edge (false -> true) flips its logical latched state.
    struct HoldToToggleState: Equatable {
        private var latched: Set<PhysicalButton> = []
        private var lastPhysical: Set<PhysicalButton> = []

        mutating func update(
            button: PhysicalButton,
            physicalPressed: Bool,
            configured: Set<PhysicalButton>
        ) -> Bool {
            guard configured.contains(button) else {
                latched.remove(button)
                if physicalPressed { lastPhysical.insert(button) } else { lastPhysical.remove(button) }
                return physicalPressed
            }
            let wasPressed = lastPhysical.contains(button)
            if physicalPressed && !wasPressed {
                if latched.contains(button) {
                    latched.remove(button)
                } else {
                    latched.insert(button)
                }
            }
            if physicalPressed {
                lastPhysical.insert(button)
            } else {
                lastPhysical.remove(button)
            }
            return latched.contains(button)
        }

        func isActive(_ button: PhysicalButton) -> Bool {
            latched.contains(button)
        }

        mutating func reset() {
            latched.removeAll()
            lastPhysical.removeAll()
        }
    }

    // MARK: - VoiceOver Helpers

    static func libraryGameAccessibilityLabel(name: String, status: String, detail: String? = nil) -> String {
        if let detail, !detail.isEmpty {
            return "\(name), \(status), \(detail)"
        }
        return "\(name), \(status)"
    }

    static func buildProgressAccessibilityValue(fraction: Double, stageText: String) -> String {
        let pct = max(0, min(100, Int((fraction * 100).rounded())))
        if stageText.isEmpty { return "\(pct) %" }
        return "\(pct) %, \(stageText)"
    }
}
