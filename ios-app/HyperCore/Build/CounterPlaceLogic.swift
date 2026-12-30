import CoreGraphics
import Foundation

/// Where the images-per-second counter sits over a game, and the touch that moves it: the rules, pure and unit-tested. `CounterPlace.swift` applies them.
///
/// The place is a share of the way the counter can travel inside the safe area, so whatever the screen (turned, resized, a TV plugged in, another iPhone) it is always
/// whole on it and never under the Dynamic Island. One place for every game: the player chooses where to look, not the game.
enum CounterPlaceLogic {
    /// 0…1 across and down; its own place is the top left corner.
    struct Place: Equatable {
        var x: Double, y: Double
        static let own = Place(x: 0, y: 0)
    }

    static let key = "counterPlace"   // UserDefaults
    static let margin: CGFloat = 8
    /// how far around the counter a finger still takes it
    static let slop: CGFloat = 8

    private static func travel(_ area: CGFloat, _ size: CGFloat) -> CGFloat { max(0, area - size - 2 * margin) }

    /// The counter's top left corner inside `area` (the safe area).
    static func origin(_ place: Place, area: CGSize, size: CGSize) -> CGPoint {
        CGPoint(x: margin + travel(area.width, size.width) * place.x, y: margin + travel(area.height, size.height) * place.y)
    }

    /// `place` after the finger moved by `by`, kept inside `area`.
    static func moved(_ place: Place, by: CGSize, area: CGSize, size: CGSize) -> Place {
        func share(_ from: Double, _ by: CGFloat, _ way: CGFloat) -> Double { way > 0 ? min(1, max(0, from + Double(by / way))) : from }
        return Place(x: share(place.x, by.width, travel(area.width, size.width)), y: share(place.y, by.height, travel(area.height, size.height)))
    }

    /// What is kept between two launches; anything else there reads as the counter's own place.
    static func text(_ place: Place) -> String { String(format: "%.4f %.4f", place.x, place.y) }
    static func read(_ text: String?) -> Place {
        let parts = (text ?? "").split(separator: " ").compactMap { Double($0) }
        guard parts.count == 2, parts.allSatisfy({ (0 ... 1).contains($0) }) else { return .own }
        return Place(x: parts[0], y: parts[1])
    }

    /// Whose a touch is, decided when it begins and never again.
    enum Touch: Equatable {
        /// the game's to its end
        case game
        /// the game's, until a finger that rested on the counter pulls it (`Grab`)
        case watched
        /// the counter's from its first instant; the game never hears of it
        case taken
    }

    /// `onControl`: a button or a stick of the pad is there. ZL is right under the counter's own place, and a thumb that aims with it rests and drifts: such a touch never takes
    /// the counter by itself. « Déplacer » (`armed`) is the way from there, on purpose.
    static func touch(onCounter: Bool, onControl: Bool, armed: Bool) -> Touch {
        guard onCounter else { return .game }
        return armed ? .taken : onControl ? .game : .watched
    }

    /// « Déplacer »: the next touch on the counter takes it, for this long.
    struct Arming: Equatable {
        static let lasts: TimeInterval = 10
        private var since: TimeInterval?
        mutating func arm(at time: TimeInterval) { since = time }
        mutating func disarm() { since = nil }
        /// The clock of the touches (`UITouch.timestamp`, the device's uptime).
        func isOn(at time: TimeInterval) -> Bool { since.map { time - $0 < Self.lasts } ?? false }
    }

    /// One finger on the counter. On the picture the game has the touch from its first instant and keeps it through a tap, a drag and a still finger; only one that rested first
    /// and then pulls takes the counter.
    struct Grab {
        static let rest: TimeInterval = 0.6
        /// a resting finger is never quite still
        static let still: CGFloat = 10
        static let pull: CGFloat = 14

        enum Answer: Equatable { case wait, letGo, take, follow(CGSize) }

        private let whose: Touch, start: CGPoint, began: TimeInterval
        private var from: CGPoint?

        init(_ whose: Touch, at p: CGPoint, time: TimeInterval) {
            self.whose = whose
            start = p
            began = time
            from = whose == .taken ? p : nil
        }

        mutating func moved(to p: CGPoint, time: TimeInterval) -> Answer {
            guard whose != .game else { return .letGo }
            if let from { return .follow(CGSize(width: p.x - from.x, height: p.y - from.y)) }
            let far = hypot(p.x - start.x, p.y - start.y)
            if time - began < Self.rest { return far > Self.still ? .letGo : .wait }
            guard far > Self.pull else { return .wait }
            from = p   // the counter does not jump by the way already made
            return .take
        }
    }
}
