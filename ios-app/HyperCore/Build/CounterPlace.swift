import SwiftUI
import UIKit
import UIKit.UIGestureRecognizerSubclass

/// Where the images-per-second counter is, for the pill that draws it (`FpsCounterPill`), the touch that moves it (`CounterGrabRecognizer`) and the button that puts it back.
@MainActor
final class CounterPlace: ObservableObject {
    static let shared = CounterPlace()
    typealias L = CounterPlaceLogic

    @Published private(set) var place = L.read(UserDefaults.standard.string(forKey: L.key))
    /// how it looks when it can be pulled: a finger rested on it long enough, « Déplacer » armed it, or it is being moved
    @Published private(set) var held = false
    /// the pill and the safe area it travels in, in the window's coordinates; empty while no counter is shown
    var pill = CGRect.zero
    var area = CGRect.zero
    private var resting = false { didSet { look() } }
    private var arming = L.Arming() { didSet { look() } }
    /// where it was before the finger that is moving it
    private var before: L.Place? { didSet { look() } }
    private var armedEnd: Timer?

    private func look() {
        let now = resting || before != nil || arming != L.Arming()
        if held != now { held = now }
    }

    var isMoved: Bool { place != .own }

    func isUnder(_ p: CGPoint) -> Bool { !pill.isEmpty && pill.insetBy(dx: -L.slop, dy: -L.slop).contains(p) }

    // MARK: « Déplacer »

    func arm() {
        arming.arm(at: ProcessInfo.processInfo.systemUptime)
        armedEnd?.invalidate()
        armedEnd = Timer.scheduledTimer(withTimeInterval: L.Arming.lasts, repeats: false) { _ in
            MainActor.assumeIsolated { CounterPlace.shared.disarm() }
        }
    }
    /// A touch elsewhere, the menu, the end of the game, the time that passed. A finger that is moving the counter keeps it until it is lifted.
    func disarm() {
        guard before == nil, arming != L.Arming() else { return }
        armedEnd?.invalidate(); armedEnd = nil
        arming.disarm()
    }
    func isArmed(at time: TimeInterval) -> Bool { arming.isOn(at: time) }

    // MARK: The finger

    var isMoving: Bool { before != nil }
    /// a finger on the picture rested on it, or left
    func rest(_ on: Bool) { if resting != on { resting = on } }
    func take() { before = place }
    func follow(_ by: CGSize) {
        guard let before else { return }
        place = L.moved(before, by: by, area: area.size, size: pill.size)
    }
    /// It stays where it was let go; back where it was when iOS took the touch away (a call, the app left).
    func drop(kept: Bool) {
        guard let before else { return }
        if kept { save() } else { place = before }
        self.before = nil
        disarm()
    }
    func reset() { place = .own; save() }

    private func save() {
        if isMoved { UserDefaults.standard.set(L.text(place), forKey: L.key) } else { UserDefaults.standard.removeObject(forKey: L.key) }
    }
}

/// Puts the counter at its place inside the safe area, whatever its width (« 60 i/s », « 120 i/s ») and the screen's shape.
struct CounterLayout: Layout {
    var place: CounterPlaceLogic.Place

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize { proposal.replacingUnspecifiedDimensions() }
    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        for v in subviews {
            let o = CounterPlaceLogic.origin(place, area: bounds.size, size: v.sizeThatFits(.unspecified))
            v.place(at: CGPoint(x: bounds.minX + o.x, y: bounds.minY + o.y), proposal: .unspecified)
        }
    }
}

/// Moves the counter, on the game screen's own view: the pill itself takes no touch. Two of them, one for each way (`CounterPlaceLogic.touch`):
/// * `.watched` looks at a finger on the picture without holding anything back: the game has the touch at once, and loses it only when the finger, having rested, pulls the counter;
/// * `.taken`, after « Déplacer », keeps the touch from the game altogether (`delaysTouchesBegan`: a view never hears of a touch whose gesture is recognised at once).
/// A finger on a control of the pad is neither's, unless « Déplacer » was asked for.
final class CounterGrabRecognizer: UIGestureRecognizer, UIGestureRecognizerDelegate {
    typealias L = CounterPlaceLogic
    /// the views a watched touch may land on: the pad, the picture, the « sur la TV » cover; an editor's handle, a menu's button or a web page keep theirs
    var surfaces: () -> [UIView] = { [] }
    var pad: () -> UIView? = { nil }

    private let kind: L.Touch
    private var grab: L.Grab?
    private var finger: UITouch?
    private var rested: Timer?
    /// this finger moves the counter
    private var took = false

    init(_ kind: L.Touch) {
        self.kind = kind
        super.init(target: nil, action: nil)
        delegate = self
        delaysTouchesBegan = kind == .taken
        delaysTouchesEnded = false
    }

    func gestureRecognizer(_ gestureRecognizer: UIGestureRecognizer, shouldReceive touch: UITouch) -> Bool {
        let counter = CounterPlace.shared
        guard !counter.isMoving else { return false }   // one finger moves it, the others play
        let on = counter.isUnder(touch.location(in: nil))
        let whose = L.touch(onCounter: on, onControl: on && isOnControl(touch), armed: counter.isArmed(at: touch.timestamp))
        guard kind == .watched else {
            if !on { counter.disarm() }   // a touch elsewhere: the player went on with the game, which has it
            return whose == .taken
        }
        return whose == .watched && surfaces().contains { $0 === touch.view }
    }

    /// The engine's own test (`DmGamepad.m` controlAt:), asked before the pad has the touch. An engine without it: the pad is all controls.
    private func isOnControl(_ touch: UITouch) -> Bool {
        guard let pad = pad(), touch.view === pad else { return false }
        let test = NSSelectorFromString("controlAt:")
        guard pad.responds(to: test), let code = pad.method(for: test) else { return true }
        typealias Test = @convention(c) (NSObject, Selector, CGPoint) -> ObjCBool
        return unsafeBitCast(code, to: Test.self)(pad, test, touch.location(in: pad)).boolValue
    }

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent) {
        for t in touches {
            guard finger == nil else { ignore(t, for: event); continue }
            finger = t
            grab = .init(kind, at: t.location(in: nil), time: t.timestamp)
            if kind == .taken {
                take()
            } else {
                rested = Timer.scheduledTimer(withTimeInterval: L.Grab.rest, repeats: false) { _ in
                    MainActor.assumeIsolated { CounterPlace.shared.rest(true) }
                }
            }
        }
    }

    private func take() {
        guard !CounterPlace.shared.isMoving else { state = .failed; return }
        CounterPlace.shared.take()
        took = true
        UIImpactFeedbackGenerator(style: .medium).impactOccurred()
        state = .began
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent) {
        guard let finger, touches.contains(finger), let answer = grab?.moved(to: finger.location(in: nil), time: finger.timestamp) else { return }
        switch answer {
        case .wait: break
        case .letGo: state = .failed
        case .take: take()
        case .follow(let by):
            CounterPlace.shared.follow(by)
            state = .changed
        }
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent) { end(touches, kept: true) }
    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent) { end(touches, kept: false) }

    private func end(_ touches: Set<UITouch>, kept: Bool) {
        guard let finger, touches.contains(finger) else { return }
        leave(kept: kept)
        state = state == .possible ? .failed : kept ? .ended : .cancelled
    }

    private func leave(kept: Bool) {
        if took { took = false; CounterPlace.shared.drop(kept: kept) }
        if kind == .watched { CounterPlace.shared.rest(false) }
    }

    override func reset() {
        super.reset()
        rested?.invalidate(); rested = nil
        leave(kept: false)   // iOS ended it by itself: a touch that ended here has left already
        grab = nil
        finger = nil
    }
}

/// Under « Compteur à l'écran »: the two ways to move it, and the way back.
struct CounterPlaceRow: View {
    /// closes the menu: the counter is behind it
    let onMove: () -> Void
    @ObservedObject private var counter = CounterPlace.shared

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Appuie longtemps dessus, puis glisse-le. S'il est sur une touche du jeu, passe par « Déplacer ».")
                .font(Theme.body(10)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
            HStack(spacing: 8) {
                button("Déplacer", id: "counter-move") { counter.arm(); onMove() }
                if counter.isMoved { button("Remettre à sa place", id: "counter-reset") { counter.reset() } }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func button(_ title: LocalizedStringKey, id: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title).font(Theme.body(11, .semibold)).lineLimit(1).foregroundStyle(Theme.text.opacity(0.85))
                .padding(.horizontal, 12).frame(height: 30).background(Capsule().fill(Theme.raised))
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier(id)
    }
}
