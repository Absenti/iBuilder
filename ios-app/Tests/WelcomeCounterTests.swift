import CoreGraphics
import Foundation

/// The first-launch assistant (App/WelcomeLogic.swift) and the counter the player moves (Build/CounterPlaceLogic.swift).
func runWelcomeCounterTests(assertFn: @escaping (Bool, String) -> Void) {
    testWelcomeShowsOnlyToSomebodyNew(assertFn)
    testWelcomeSteps(assertFn)
    testCounterStaysOnScreen(assertFn)
    testCounterIsKept(assertFn)
    testCounterTakesOnlyALongPressThenADrag(assertFn)
    testCounterLeavesTheControlsToTheGame(assertFn)
    testCounterArmed(assertFn)
}

private typealias W = WelcomeLogic
private typealias C = CounterPlaceLogic

private func testWelcomeShowsOnlyToSomebodyNew(_ check: (Bool, String) -> Void) {
    func at(seen: Bool = false, player: Bool = false, keys: Bool = false, games: Bool = false, busy: Bool = false) -> W.Launch {
        W.atLaunch(.init(seen: seen, isPlayer: player, hasKeys: keys, hasGames: games, busy: busy))
    }
    check(at() == .show, "welcome: neither keys nor games, the assistant shows")
    check(at(keys: true) == .never && at(games: true) == .never, "welcome: somebody with keys or games is not new")
    check(at(seen: true) == .never, "welcome: shown once")
    check(at(player: true) == .never && at(player: true, busy: true) == .never, "welcome: never in an exported game")
    check(at(busy: true) == .notNow, "welcome: over a build or a game, the next launch asks again")
    check(at(keys: true, busy: true) == .never, "welcome: a build under way does not make its owner new later")
}

private func testWelcomeSteps(_ check: (Bool, String) -> Void) {
    check(W.Step.allCases.count == 4 && W.Step.keys.previous == nil && W.Step.game.next == nil && W.Step.keys.next == .certificate, "welcome: four steps, in order")
    var s = W.State(hasKeys: false, canPlayInApp: nil, hasCertificate: false, memory: .unknown, hasGames: false)
    check(W.Step.allCases.allSatisfy { !W.isDone($0, s) }, "welcome: nothing is checked on an empty app")
    s = W.State(hasKeys: true, canPlayInApp: false, hasCertificate: true, memory: .fine, hasGames: true)
    check(W.isDone(.keys, s) && W.isDone(.memory, s) && W.isDone(.game, s), "welcome: what is there is checked")
    check(!W.isDone(.certificate, s), "welcome: a certificate that cannot play is not checked")
    s.canPlayInApp = nil
    check(W.isDone(.certificate, s), "welcome: a certificate no launch confirmed yet counts as there")
    s.hasCertificate = false; s.canPlayInApp = true
    check(W.isDone(.certificate, s), "welcome: an install that plays without a .p12 needs none")
    check(W.memory(inLiveContainer: true, increased: true) == .liveContainer && W.memory(inLiveContainer: false, increased: false) == .notIncreased
          && W.memory(inLiveContainer: false, increased: true) == .fine && W.memory(inLiveContainer: false, increased: nil) == .unknown, "welcome: what the memory step says")
}

private func testCounterStaysOnScreen(_ check: (Bool, String) -> Void) {
    let pill = CGSize(width: 56, height: 22)
    // safe areas: iPhone SE, iPhone Pro Max held both ways, iPad, an iPad window narrower than the counter
    let areas = [CGSize(width: 375, height: 667), CGSize(width: 838, height: 419), CGSize(width: 440, height: 860), CGSize(width: 1366, height: 1024), CGSize(width: 50, height: 20)]
    for area in areas {
        check(C.origin(.own, area: area, size: pill) == CGPoint(x: 8, y: 8), "counter: its own place is where it always was, in \(area)")
        guard area.width > 100 else { continue }
        for place in [C.Place(x: 1, y: 1), C.Place(x: 0.5, y: 0.3), C.Place(x: 0, y: 1)] {
            for size in [pill, CGSize(width: 70, height: 22)] {
                let r = CGRect(origin: C.origin(place, area: area, size: size), size: size)
                check(CGRect(origin: .zero, size: area).insetBy(dx: 7.9, dy: 7.9).contains(r), "counter: whole inside \(area) at \(place), got \(r)")
            }
        }
        let out = C.moved(.own, by: CGSize(width: 9999, height: -9999), area: area, size: pill)
        check(out == C.Place(x: 1, y: 0), "counter: a drag past the edge stops there")
        let there = C.moved(.own, by: CGSize(width: 100, height: 50), area: area, size: pill), o = C.origin(there, area: area, size: pill)
        check(abs(o.x - 108) < 0.01 && abs(o.y - 58) < 0.01, "counter: it follows the finger, got \(o)")
        check(C.moved(there, by: CGSize(width: -100, height: -50), area: area, size: pill).x < 1e-9, "counter: and comes back")
    }
    check(C.moved(.own, by: CGSize(width: 40, height: 40), area: CGSize(width: 50, height: 20), size: pill) == .own, "counter: no room, it does not move")
}

private func testCounterIsKept(_ check: (Bool, String) -> Void) {
    let p = C.Place(x: 0.25, y: 0.875)
    check(C.read(C.text(p)) == p && C.text(p) == "0.2500 0.8750", "counter: the place is read back")
    for bad in [nil, "", "0.5", "0.5 0.5 0.5", "a b", "-0.1 0.5", "0.5 1.2", "nan 0.5", "inf 0"] {
        check(C.read(bad) == .own, "counter: \(bad ?? "nothing") is no place")
    }
}

private func testCounterTakesOnlyALongPressThenADrag(_ check: (Bool, String) -> Void) {
    let p = CGPoint(x: 30, y: 20)
    func moved(_ g: inout C.Grab, _ dx: CGFloat, _ dt: TimeInterval) -> C.Grab.Answer { g.moved(to: CGPoint(x: p.x + dx, y: p.y), time: 100 + dt) }

    var g = C.Grab(.watched, at: p, time: 100)
    check(moved(&g, 4, 0.1) == .wait && moved(&g, 11, 0.2) == .letGo, "counter: an ordinary drag is the game's")
    g = C.Grab(.watched, at: p, time: 100)
    check(moved(&g, 6, 0.3) == .wait && moved(&g, 8, 5) == .wait && moved(&g, 13, 60) == .wait, "counter: a still finger never takes it, however long")
    g = C.Grab(.watched, at: p, time: 100)
    check(moved(&g, 5, 0.59) == .wait && moved(&g, 5, 0.7) == .wait && moved(&g, 20, 0.8) == .take, "counter: a finger that rested, then pulls, takes it")
    check(moved(&g, 20, 0.9) == .follow(.zero) && moved(&g, 50, 1) == .follow(CGSize(width: 30, height: 0)) && moved(&g, 0, 1.1) == .follow(CGSize(width: -20, height: 0)),
          "counter: it follows from where it was taken, without a jump")

    // the pill takes no touch and what watches the picture holds none back: the pad has every touch from its first instant
    let source = { (path: String) -> String in
        let app = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("HyperCore")
        return (try? String(contentsOf: app.appendingPathComponent(path), encoding: .utf8)) ?? ""
    }
    let recogniser = source("Build/CounterPlace.swift"), player = source("Build/PlayerView.swift")
    check(recogniser.contains("delaysTouchesBegan = kind == .taken\n") && recogniser.contains("delaysTouchesEnded = false"), "counter: only « Déplacer » keeps a touch from the game")
    let pill = player.range(of: "private struct FpsCounterPill").map { String(player[$0.lowerBound...].prefix(1400)) } ?? ""
    check(pill.contains(".allowsHitTesting(false)") && pill.contains("CounterLayout(") && pill.contains("counter.disarm()"), "counter: the pill itself takes no touch, and nothing stays armed without it")
    check(player.contains(".onChange(of: controls || amiiboSheet || guideOpen || askQuit || quitting || failure != nil) { _, covered in if covered { CounterPlace.shared.disarm() } }"),
          "counter: the menu, a sheet and the end of the game disarm it")
}

/// What a whole touch does to the counter: where it began, and every point after.
private func touch(onCounter: Bool = true, onControl: Bool, armed: Bool, _ moves: [(dx: CGFloat, after: TimeInterval)]) -> [C.Grab.Answer] {
    var g = C.Grab(C.touch(onCounter: onCounter, onControl: onControl, armed: armed), at: CGPoint(x: 30, y: 20), time: 100)
    return moves.map { g.moved(to: CGPoint(x: 30 + $0.dx, y: 20), time: 100 + $0.after) }
}

/// ZL is under the counter's own place: a thumb that aims rests on it and drifts.
private func testCounterLeavesTheControlsToTheGame(_ check: (Bool, String) -> Void) {
    let drift = stride(from: 0.1, through: 5, by: 0.1).map { (dx: CGFloat($0 * 8), after: $0) }   // 5 s, 40 points
    let zl = touch(onControl: true, armed: false, drift)
    check(zl.count == 50 && zl.allSatisfy { $0 == .letGo }, "counter: ZL held 5 s with 40 points of drift never takes it")
    check(C.touch(onCounter: true, onControl: true, armed: false) == .game, "counter: a control's touch is the game's from its beginning")
    check(touch(onControl: false, armed: false, [(4, 0.5), (30, 0.8)]) == [.wait, .take], "counter: on the picture, a long press then a drag still takes it")
    check(touch(onCounter: false, onControl: false, armed: true, [(0, 1), (30, 2)]) == [.letGo, .letGo], "counter: armed, a touch elsewhere is the game's")
}

private func testCounterArmed(_ check: (Bool, String) -> Void) {
    for onControl in [true, false] {
        check(touch(onControl: onControl, armed: true, [(3, 0.01), (40, 0.05)]) == [.follow(CGSize(width: 3, height: 0)), .follow(CGSize(width: 40, height: 0))],
              "counter: armed, the touch takes it at once (over a control: \(onControl))")
    }
    var a = C.Arming()
    check(!a.isOn(at: 1000), "counter: not armed by itself")
    a.arm(at: 1000)
    check(a.isOn(at: 1000) && a.isOn(at: 1009.9), "counter: armed for ten seconds")
    check(!a.isOn(at: 1010) && !a.isOn(at: 5000), "counter: too late, a touch is the game's again")
    check(touch(onControl: true, armed: a.isOn(at: 1010), [(40, 1)]) == [.letGo], "counter: and ZL is ZL again")
    a.arm(at: 2000); a.disarm()
    check(!a.isOn(at: 2001) && a == C.Arming(), "counter: disarmed")
}
