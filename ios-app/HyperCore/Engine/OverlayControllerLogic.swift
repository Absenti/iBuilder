import Foundation

/// Pure state machine for gamepad navigation of Overlay C (`PlayerView.swift`).
/// Compiled directly on macOS by `scripts/gate-swift-tests.sh` (no UIKit / GameController dependency).
enum OverlayGamepadTab: Int, CaseIterable, Equatable {
    case image = 0
    case controller = 1
    case profile = 2
}

enum OverlayFocusItem: Equatable {
    case counterMode
    case consoleMode
    case heatGears
    case pictureFill
    case lowLatency
    case sharpness
    case liveShaders
    case padLayout
    case gameRumble
    case touchFeedback
    case amiibo
    case saveCheckpoint
    case preset(Int)
    case applyAndQuit
}

enum OverlayGamepadInput: Equatable {
    case chordToggle
    case up
    case down
    case left
    case right
    case tabPrev
    case tabNext
    case confirm
    case back
}

enum OverlayGamepadAction: Equatable {
    case setOpen(Bool)
    case setTab(OverlayGamepadTab)
    case cycleCounter(Int)
    case toggleConsoleMode
    case toggleHeatGears
    case stepPictureMode(Int)
    case toggleLowLatency
    case stepSharpness(Int)
    case stepLiveShaders(Int)
    case stepPadLayout(Int)
    case toggleGameRumble
    case toggleTouchFeedback
    case openAmiibo
    case saveCheckpoint
    case selectPreset(Int)
    case applyAndQuit
}

struct OverlayGamepadCapabilities: Equatable {
    var hasLowLatency: Bool = false
    var hasHeatGears: Bool = false
    var hasSharpness: Bool = false
    /// An app exported without the translator has no choice of what a missing shader does (`ExportedGame.translates`).
    var hasLiveShaders: Bool = true
    var hasPadLayouts: Bool = false
    var hasGameID: Bool = true
    var presetCount: Int = 4
    var showApplyAndQuit: Bool = true
}

struct OverlayGamepadState: Equatable {
    var isOpen: Bool = false
    var tab: OverlayGamepadTab = .image
    var focusedIndex: Int = 0
    private(set) var chordLatched: Bool = false

    /// Rising-edge detector for the `L3 + R3` (or `Menu + Options`) open/close chord so holding the buttons
    /// does not repeatedly toggle Overlay C.
    mutating func updateChord(leftDown: Bool, rightDown: Bool) -> OverlayGamepadAction? {
        let both = leftDown && rightDown
        if both && !chordLatched {
            chordLatched = true
            isOpen.toggle()
            if isOpen { focusedIndex = 0 }
            return .setOpen(isOpen)
        }
        if !both {
            chordLatched = false
        }
        return nil
    }

    func items(caps: OverlayGamepadCapabilities) -> [OverlayFocusItem] {
        switch tab {
        case .image:
            var out: [OverlayFocusItem] = [.counterMode, .consoleMode]
            if caps.hasHeatGears { out.append(.heatGears) }
            out.append(.pictureFill)
            if caps.hasLowLatency { out.append(.lowLatency) }
            if caps.hasSharpness { out.append(.sharpness) }
            if caps.hasLiveShaders { out.append(.liveShaders) }
            if caps.hasGameID { out.append(.saveCheckpoint) }
            return out
        case .controller:
            var out: [OverlayFocusItem] = []
            if caps.hasPadLayouts { out.append(.padLayout) }
            out.append(.gameRumble)
            out.append(.touchFeedback)
            out.append(.amiibo)
            return out
        case .profile:
            var out: [OverlayFocusItem] = []
            if caps.hasGameID {
                out.append(.saveCheckpoint)
                for i in 0..<max(0, caps.presetCount) {
                    out.append(.preset(i))
                }
                if caps.showApplyAndQuit {
                    out.append(.applyAndQuit)
                }
            }
            return out
        }
    }

    func focusedItem(caps: OverlayGamepadCapabilities) -> OverlayFocusItem? {
        let list = items(caps: caps)
        guard !list.isEmpty else { return nil }
        let idx = max(0, min(focusedIndex, list.count - 1))
        return list[idx]
    }

    /// Maps a physical controller button to an Overlay C navigation input after applying
    /// the user's one-handed physical-controller remapping preference.
    static func mapPhysicalButton(
        _ button: AccessibilityLogic.PhysicalButton,
        mode: AccessibilityLogic.OneHandedMode
    ) -> OverlayGamepadInput? {
        switch AccessibilityLogic.remapPhysicalButton(button, mode: mode) {
        case .l1: return .tabPrev
        case .r1: return .tabNext
        case .a: return .confirm
        case .b: return .back
        case .l2, .r2, .x, .y: return nil
        }
    }

    mutating func handle(_ input: OverlayGamepadInput, caps: OverlayGamepadCapabilities) -> OverlayGamepadAction? {
        if input == .chordToggle {
            isOpen.toggle()
            if isOpen { focusedIndex = 0 }
            return .setOpen(isOpen)
        }
        guard isOpen else { return nil }

        let list = items(caps: caps)
        let count = list.count

        switch input {
        case .chordToggle:
            return nil
        case .back:
            isOpen = false
            return .setOpen(false)
        case .tabPrev:
            let all = OverlayGamepadTab.allCases
            let nextIdx = (tab.rawValue - 1 + all.count) % all.count
            tab = all[nextIdx]
            focusedIndex = 0
            return .setTab(tab)
        case .tabNext:
            let all = OverlayGamepadTab.allCases
            let nextIdx = (tab.rawValue + 1) % all.count
            tab = all[nextIdx]
            focusedIndex = 0
            return .setTab(tab)
        case .up:
            guard count > 0 else { return nil }
            focusedIndex = (focusedIndex - 1 + count) % count
            return nil
        case .down:
            guard count > 0 else { return nil }
            focusedIndex = (focusedIndex + 1) % count
            return nil
        case .left, .right:
            let delta = (input == .right) ? 1 : -1
            guard let item = focusedItem(caps: caps) else { return nil }
            switch item {
            case .counterMode: return .cycleCounter(delta)
            case .consoleMode: return .toggleConsoleMode
            case .heatGears: return .toggleHeatGears
            case .pictureFill: return .stepPictureMode(delta)
            case .lowLatency: return .toggleLowLatency
            case .sharpness: return .stepSharpness(delta)
            case .liveShaders: return .stepLiveShaders(delta)
            case .padLayout: return .stepPadLayout(delta)
            case .gameRumble: return .toggleGameRumble
            case .touchFeedback: return .toggleTouchFeedback
            case .preset(let i):
                let nextPreset = (i + delta + max(1, caps.presetCount)) % max(1, caps.presetCount)
                if let idx = list.firstIndex(of: .preset(nextPreset)) {
                    focusedIndex = idx
                }
                return nil
            case .amiibo, .saveCheckpoint, .applyAndQuit:
                return nil
            }
        case .confirm:
            guard let item = focusedItem(caps: caps) else { return nil }
            switch item {
            case .counterMode: return .cycleCounter(1)
            case .consoleMode: return .toggleConsoleMode
            case .heatGears: return .toggleHeatGears
            case .pictureFill: return .stepPictureMode(1)
            case .lowLatency: return .toggleLowLatency
            case .sharpness: return .stepSharpness(1)
            case .liveShaders: return .stepLiveShaders(1)
            case .padLayout: return .stepPadLayout(1)
            case .gameRumble: return .toggleGameRumble
            case .touchFeedback: return .toggleTouchFeedback
            case .amiibo: return .openAmiibo
            case .saveCheckpoint: return .saveCheckpoint
            case .preset(let i): return .selectPreset(i)
            case .applyAndQuit: return .applyAndQuit
            }
        }
    }
}

#if canImport(GameController) && canImport(UIKit)
import GameController

/// Listens to connected `GCController`s while `PlayerView` is mounted:
/// - `L3 + R3` toggles Overlay C open/closed without blocking normal single-button gameplay;
/// - When Overlay C is open, D-pad, `L1`/`R1` (plus `L2`/`R2` in one-handed mode), `A` and `B`
///   drive `OverlayGamepadState` using `AccessibilityLogic.Prefs` (`oneHandedMode`; `holdToToggle` is for play, not the menu);
/// - Any pre-existing `GCController` handlers are preserved while Overlay C is closed and restored on `stop()`.
///   (Note: suppressing direct polling inside the prebuilt host requires a host-side mute symbol.)
@MainActor
final class OverlayGamepadMonitor: ObservableObject {
    @Published var state = OverlayGamepadState()
    var onAction: ((OverlayGamepadAction) -> Void)?
    var capabilitiesProvider: (() -> OverlayGamepadCapabilities)?
    var accessibilityPrefsProvider: (() -> AccessibilityLogic.Prefs)?
    var canOpenOverlay: (() -> Bool)?

    private struct SavedHandlers {
        weak var controller: GCController?
        let l3: GCControllerButtonValueChangedHandler?
        let r3: GCControllerButtonValueChangedHandler?
        let dpad: GCControllerDirectionPadValueChangedHandler?
        let l1: GCControllerButtonValueChangedHandler?
        let r1: GCControllerButtonValueChangedHandler?
        let l2: GCControllerButtonValueChangedHandler?
        let r2: GCControllerButtonValueChangedHandler?
        let a: GCControllerButtonValueChangedHandler?
        let b: GCControllerButtonValueChangedHandler?
    }

    private var observers: [NSObjectProtocol] = []
    private var attached: [ObjectIdentifier: SavedHandlers] = [:]
    private var dpadLatched = (up: false, down: false, left: false, right: false)

    func start() {
        stop()
        let nc = NotificationCenter.default
        observers.append(nc.addObserver(forName: .GCControllerDidConnect, object: nil, queue: .main) { [weak self] note in
            guard let c = note.object as? GCController else { return }
            MainActor.assumeIsolated { self?.attach(c) }
        })
        observers.append(nc.addObserver(forName: .GCControllerDidDisconnect, object: nil, queue: .main) { [weak self] note in
            guard let c = note.object as? GCController else { return }
            MainActor.assumeIsolated { self?.detach(c) }
        })
        for c in GCController.controllers() { attach(c) }
    }

    func stop() {
        observers.forEach { NotificationCenter.default.removeObserver($0) }
        observers.removeAll()
        for saved in attached.values {
            restore(saved)
        }
        attached.removeAll()
        dpadLatched = (false, false, false, false)
    }

    private func detach(_ controller: GCController) {
        let id = ObjectIdentifier(controller)
        if let saved = attached.removeValue(forKey: id) {
            restore(saved)
        }
    }

    private func restore(_ saved: SavedHandlers) {
        guard let pad = saved.controller?.extendedGamepad else { return }
        pad.leftThumbstickButton?.pressedChangedHandler = saved.l3
        pad.rightThumbstickButton?.pressedChangedHandler = saved.r3
        pad.dpad.valueChangedHandler = saved.dpad
        pad.leftShoulder.pressedChangedHandler = saved.l1
        pad.rightShoulder.pressedChangedHandler = saved.r1
        pad.leftTrigger.pressedChangedHandler = saved.l2
        pad.rightTrigger.pressedChangedHandler = saved.r2
        pad.buttonA.pressedChangedHandler = saved.a
        pad.buttonB.pressedChangedHandler = saved.b
    }

    private func attach(_ controller: GCController) {
        let id = ObjectIdentifier(controller)
        guard attached[id] == nil, let pad = controller.extendedGamepad else { return }
        let saved = SavedHandlers(
            controller: controller,
            l3: pad.leftThumbstickButton?.pressedChangedHandler,
            r3: pad.rightThumbstickButton?.pressedChangedHandler,
            dpad: pad.dpad.valueChangedHandler,
            l1: pad.leftShoulder.pressedChangedHandler,
            r1: pad.rightShoulder.pressedChangedHandler,
            l2: pad.leftTrigger.pressedChangedHandler,
            r2: pad.rightTrigger.pressedChangedHandler,
            a: pad.buttonA.pressedChangedHandler,
            b: pad.buttonB.pressedChangedHandler
        )
        attached[id] = saved

        let checkChord: () -> Void = { [weak self, weak pad] in
            guard let self, let pad else { return }
            let l3 = pad.leftThumbstickButton?.isPressed ?? false
            let r3 = pad.rightThumbstickButton?.isPressed ?? false
            // neither opened nor closed while a sheet or a question is over the game (`dispatch` too)
            if self.canOpenOverlay?() == false { return }
            if let act = self.state.updateChord(leftDown: l3, rightDown: r3) {
                self.onAction?(act)
            }
        }
        pad.leftThumbstickButton?.pressedChangedHandler = { [weak self] btn, val, pressed in
            Task { @MainActor in
                checkChord()
                if self?.state.isOpen != true { saved.l3?(btn, val, pressed) }
            }
        }
        pad.rightThumbstickButton?.pressedChangedHandler = { [weak self] btn, val, pressed in
            Task { @MainActor in
                checkChord()
                if self?.state.isOpen != true { saved.r3?(btn, val, pressed) }
            }
        }

        pad.dpad.valueChangedHandler = { [weak self] dpad, x, y in
            Task { @MainActor in
                guard let self else { return }
                guard self.state.isOpen else {
                    self.dpadLatched = (false, false, false, false)
                    saved.dpad?(dpad, x, y)
                    return
                }
                let up = y > 0.5, down = y < -0.5, left = x < -0.5, right = x > 0.5
                if up && !self.dpadLatched.up { self.dispatch(.up) }
                if down && !self.dpadLatched.down { self.dispatch(.down) }
                if left && !self.dpadLatched.left { self.dispatch(.left) }
                if right && !self.dpadLatched.right { self.dispatch(.right) }
                self.dpadLatched = (up, down, left, right)
            }
        }

        func wireButton(
            _ button: AccessibilityLogic.PhysicalButton,
            previous: GCControllerButtonValueChangedHandler?
        ) -> GCControllerButtonValueChangedHandler {
            return { [weak self] elem, val, pressed in
                Task { @MainActor in
                    guard let self else { return }
                    guard self.state.isOpen else {
                        previous?(elem, val, pressed)
                        return
                    }
                    // One step per press.  Hold-to-toggle is for buttons held in play: in the menu each press is a tap (with it, every
                    // second press of a configured button unlatched it and did nothing).
                    guard pressed else { return }
                    let prefs = self.accessibilityPrefsProvider?() ?? AccessibilityLogic.Prefs()
                    if let input = OverlayGamepadState.mapPhysicalButton(button, mode: prefs.oneHandedMode) {
                        self.dispatch(input)
                    }
                }
            }
        }

        pad.leftShoulder.pressedChangedHandler = wireButton(.l1, previous: saved.l1)
        pad.rightShoulder.pressedChangedHandler = wireButton(.r1, previous: saved.r1)
        pad.leftTrigger.pressedChangedHandler = wireButton(.l2, previous: saved.l2)
        pad.rightTrigger.pressedChangedHandler = wireButton(.r2, previous: saved.r2)
        pad.buttonA.pressedChangedHandler = wireButton(.a, previous: saved.a)
        pad.buttonB.pressedChangedHandler = wireButton(.b, previous: saved.b)
    }

    private func dispatch(_ input: OverlayGamepadInput) {
        guard canOpenOverlay?() != false else { return }   // a sheet or a question over the menu takes the controller's place
        guard state.isOpen || input == .chordToggle else { return }
        let caps = capabilitiesProvider?() ?? OverlayGamepadCapabilities()
        if let act = state.handle(input, caps: caps) {
            onAction?(act)
        }
    }
}
#endif
