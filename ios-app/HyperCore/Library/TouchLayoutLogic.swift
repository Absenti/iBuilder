import CoreGraphics
import Foundation

/// The touch gamepad's layout, as the game draws it, for the app's layout editor (« Commandes » › « Modifier la disposition »).
///
/// Two halves, both pure (no UIKit), so the editor shows exactly what the game will draw and writes the file the game reads:
/// * `Geo`: where each control sits on a screen. A Swift copy of the engine's `DmPadGeometry.h` (`dm_layout`, `dm_pad_geo_at`, the fit
///   test and the size and stick fallbacks of `dm_pad_geo_placed`), with every control drawn (`full`, as our `DmGamepad.m` always does).
///   Adapted from NX2Apple's `frontend-ios/Sources/ShellUI/TouchPadGeometry.swift` (MIT License, Copyright (c) seedds, jhaizhou, LNPANDY
///   and contributors), cut down to what the engine draws without `DM_TOUCH_LAYOUT`.
/// * `Layout`: the player's arrangement, a Swift copy of the host's `load/touch_layout.h`: each group of controls moved (fractions of
///   the screen) and scaled (0.5 to 2) about its own centre, one opacity, a landscape and a portrait set. Same JSON, same keys, same clamps,
///   so the in-game « Edit controls » and this editor read and write the same `Documents/games/<id>/touch_layout.json` (and the default for
///   every game, `Documents/touch_layout.json`).
enum TouchLayoutLogic {

    // MARK: - Screen

    struct Insets: Equatable {
        var top: CGFloat = 0, left: CGFloat = 0, bottom: CGFloat = 0, right: CGFloat = 0
    }

    /// The game's screen: its size in points and its safe-area insets.
    struct Screen: Equatable {
        var size: CGSize
        var insets = Insets()
        var bounds: CGRect { CGRect(origin: .zero, size: size) }
        var isPortrait: Bool { size.height > size.width }

        /// The same phone turned the other way: the notch's inset goes to the sides (or the top), the home bar's stays at the bottom, a bit
        /// smaller sideways (21 instead of 34 points on the iPhones that have one).
        func turned(portrait: Bool) -> Screen {
            if portrait == isPortrait { return self }
            let long = max(size.width, size.height), short = min(size.width, size.height)
            if portrait {
                let notch = max(insets.left, insets.right, insets.top)
                return Screen(size: CGSize(width: short, height: long),
                              insets: Insets(top: notch, left: 0, bottom: insets.bottom > 0 ? 34 : 0, right: 0))
            }
            let notch = max(insets.top, insets.left, insets.right)
            let sides = notch > 24 ? notch : 0   // a status bar alone (iPhone SE, iPad) leaves no side inset
            return Screen(size: CGSize(width: long, height: short),
                          insets: Insets(top: 0, left: sides, bottom: insets.bottom > 0 ? 21 : 0, right: sides))
        }
    }

    // MARK: - Geometry (DmLayout.h, DmPadGeometry.h)

    struct Region: Equatable {
        var game: CGRect
        var controls: CGRect
        var separated: Bool
    }

    struct Geo: Equatable {
        var u: CGFloat = 0
        var safe: CGRect = .null, corner: CGRect = .null
        var portrait = false
        var face: CGPoint = .zero, faceGap: CGFloat = 0, faceR: CGFloat = 0, faceHitR: CGFloat = 0
        var stick: CGPoint = .zero, stickR: CGFloat = 0, knobR: CGFloat = 0
        var dpad: CGPoint = .zero, dpadR: CGFloat = 0, armW: CGFloat = 0, armIn: CGFloat = 0
        var drop: [CGPoint] = Array(repeating: .zero, count: 4), dropR: [CGFloat] = Array(repeating: 0, count: 4)   // ZL, L, ZR, R
        var click: [CGPoint] = [.zero, .zero], clickR: CGFloat = 0                                                   // L3, R3
        var pill: [CGRect] = [.zero, .zero]                                                                          // −, +
        var swap: CGPoint = .zero, swapR: CGFloat = 0                                                                // the menu button
        var faceKey: [CGPoint] = Array(repeating: .zero, count: 4)                                                  // A, B, X, Y
        var region = Region(game: .zero, controls: .zero, separated: false)
    }

    /// The teardrops' tips reach this many radii out (DM_PAD_DROP_TIP).
    static let dropTip: CGFloat = 1.45

    static func aspectFit(_ b: CGRect, aspect: CGFloat = 16.0 / 9.0) -> CGRect {
        var w = b.width, h = b.height
        if w <= 0 || h <= 0 || aspect <= 0 { return .zero }
        if w / h > aspect { w = h * aspect } else { h = w / aspect }
        return CGRect(x: floor(b.midX - w / 2), y: floor(b.midY - h / 2), width: w, height: h)
    }
    static func portraitPictureSlot(_ upper: CGRect) -> CGRect {
        if upper.isEmpty || upper.width <= 0 || upper.height <= 0 { return .zero }
        let fourThree: CGFloat = 4.0 / 3.0
        return (upper.width / upper.height < fourThree) ? aspectFit(upper, aspect: fourThree) : upper
    }
    static func inset(_ r: CGRect, _ i: Insets) -> CGRect {
        CGRect(x: r.minX + i.left, y: r.minY + i.top, width: r.width - i.left - i.right, height: r.height - i.top - i.bottom)
    }

    /// `dm_layout`: sideways the controls lie over a 16:9 picture; upright they sit below it, in the lower half.
    static func region(_ screen: Screen) -> Region {
        let b = screen.bounds
        let fit = aspectFit(b)
        var l = Region(game: fit, controls: b, separated: false)
        if b.isEmpty || !screen.isPortrait { return l }
        let safe = inset(b, screen.insets)
        let upper = CGRect(x: safe.minX, y: safe.minY, width: safe.width, height: b.midY - safe.minY)
        let lower = CGRect(x: b.minX, y: b.midY, width: b.width, height: b.maxY - b.midY)
        if upper.height <= 0 || safe.maxY <= lower.minY { return l }
        l.game = aspectFit(portraitPictureSlot(upper))
        l.controls = lower; l.separated = true
        return l
    }

    static func side(_ s: CGRect, right: Bool, _ dx: CGFloat, _ y: CGFloat) -> CGPoint { CGPoint(x: right ? s.maxX - dx : s.minX + dx, y: y) }
    static func diamondKey(_ c: CGPoint, _ d: CGFloat, _ i: Int) -> CGPoint {
        switch i {
        case 0: return CGPoint(x: c.x + d, y: c.y)
        case 1: return CGPoint(x: c.x, y: c.y + d)
        case 2: return CGPoint(x: c.x, y: c.y - d)
        default: return CGPoint(x: c.x - d, y: c.y)
        }
    }

    /// `dm_pad_geo_at` with every control drawn.
    static func at(_ screen: Screen, _ region: Region, u: CGFloat) -> Geo {
        let bounds = screen.bounds, insets = screen.insets
        var g = Geo()
        let sep = region.separated
        g.u = u; g.region = region
        g.safe = region.controls.intersection(inset(bounds, insets))
        var ci = insets; ci.left *= 0.5; ci.right *= 0.5
        g.corner = sep ? g.safe : inset(bounds, ci)
        g.portrait = sep && bounds.height > bounds.width
        let s = g.safe, c = g.corner
        let thumbL = CGPoint(x: s.minX + s.width * 0.28, y: s.minY + s.height * 0.58)
        let thumbR = CGPoint(x: s.minX + s.width * 0.72, y: thumbL.y)
        g.faceGap = 50 * u; g.faceR = 27 * u; g.faceHitR = max(g.faceR * 1.25, sep ? 22 : 0)
        g.stickR = 77 * u; g.knobR = 30 * u
        g.dpadR = 48 * u; g.armW = 17 * u; g.armIn = 11 * u
        if g.portrait {
            g.face = thumbR
            g.stick = thumbL; g.stick.x -= g.dpadR + 6 * u
            g.dpad = CGPoint(x: thumbL.x + g.stickR + 6 * u, y: thumbL.y)
        } else {
            let edge: CGFloat = sep ? g.faceGap + g.faceHitR : 0
            g.face = side(c, right: true, max(81 * u, edge), c.maxY - max(82 * u, edge))
            g.stick = side(c, right: false, 81 * u, c.maxY - 82 * u)
            g.dpad = side(c, right: false, 231 * u, c.maxY - 64 * u)
        }
        let edge: CGFloat = sep ? 22 : 0
        for i in 0..<4 {
            let z = i == 0 || i == 2
            g.drop[i] = side(s, right: i >= 2, max(44 * u, edge), s.minY + max((z ? 40 : 108) * u, edge))
            g.dropR[i] = (z ? 26 : 24) * u
        }
        for i in 0..<2 { g.click[i] = side(s, right: i == 1, max(102 * u, edge), s.minY + max(40 * u, edge)) }
        g.clickR = 17 * u
        let top = s.minY + max(22 * u, sep ? 14 : 0), w = 50 * u, h = 28 * u
        for i in 0..<2 {
            let x = s.midX + (i == 1 ? 52 : -52) * u
            g.pill[i] = CGRect(x: x - w / 2, y: top - h / 2, width: w, height: h)
        }
        g.swap = CGPoint(x: s.midX, y: top); g.swapR = 15 * u
        for i in 0..<4 { g.faceKey[i] = diamondKey(g.face, g.faceGap, i) }
        return g
    }

    private struct Shape {
        var c: CGPoint = .zero, r: CGFloat = 0, rect: CGRect = .null, isRect = false
        var within: CGRect
        var drop = -1, tip = -1   // a teardrop's circle and its tip are one control
        var box: CGRect { isRect ? rect : CGRect(x: c.x - r, y: c.y - r, width: 2 * r, height: 2 * r) }
    }
    private static func shapes(_ g: Geo) -> [Shape] {
        var out: [Shape] = []
        for i in 0..<4 { out.append(Shape(c: g.faceKey[i], r: g.faceR, within: g.corner)) }
        out.append(Shape(c: g.stick, r: g.stickR, within: g.corner))
        out.append(Shape(c: g.dpad, r: hypot(g.dpadR, g.armW), within: g.corner))
        for i in 0..<4 {
            out.append(Shape(c: g.drop[i], r: g.dropR[i], within: g.safe, drop: i))
            let a = i >= 2 ? -Double.pi / 4 : -3 * Double.pi / 4, d = g.dropR[i] * dropTip
            out.append(Shape(c: CGPoint(x: g.drop[i].x + d * cos(a), y: g.drop[i].y + d * sin(a)), r: 0, within: g.safe, tip: i))
        }
        for i in 0..<2 { out.append(Shape(c: g.click[i], r: g.clickR, within: g.safe)) }
        for i in 0..<2 { out.append(Shape(rect: g.pill[i], isRect: true, within: g.safe)) }
        out.append(Shape(c: g.swap, r: g.swapR, within: g.safe))
        return out
    }
    private static func inside(_ s: Shape) -> Bool {
        let e: CGFloat = 0.5, b = s.box, w = s.within
        return b.minX >= w.minX - e && b.maxX <= w.maxX + e && b.minY >= w.minY - e && b.maxY <= w.maxY + e
    }
    private static func overlap(_ a: Shape, _ b: Shape) -> Bool {
        let e: CGFloat = 0.5
        if a.isRect && b.isRect { return a.rect.insetBy(dx: e, dy: e).intersects(b.rect.insetBy(dx: e, dy: e)) }
        if a.isRect || b.isRect {
            let r = a.isRect ? a : b, c = a.isRect ? b : a
            let nx = max(r.rect.minX, min(c.c.x, r.rect.maxX)), ny = max(r.rect.minY, min(c.c.y, r.rect.maxY))
            return hypot(c.c.x - nx, c.c.y - ny) < c.r - e
        }
        return hypot(a.c.x - b.c.x, a.c.y - b.c.y) < a.r + b.r - e
    }
    /// Every control inside its area and none over another.
    static func fits(_ g: Geo) -> Bool {
        let s = shapes(g)
        for i in s.indices {
            if !inside(s[i]) { return false }
            for j in s.indices where j > i {
                let same = (s[i].drop >= 0 && s[i].drop == s[j].tip) || (s[j].drop >= 0 && s[j].drop == s[i].tip)
                if !same && overlap(s[i], s[j]) { return false }
            }
        }
        return true
    }

    static func baseUnit(_ screen: Screen, _ region: Region) -> CGFloat {
        if !region.separated { return min(screen.size.height / 430.0, 1.3) }
        let s = region.controls.intersection(inset(screen.bounds, screen.insets))
        return min(min(s.height / 430.0, s.width / 700.0), 1.3)
    }

    /// The small button at the top that opens the app's own bar (`PlayerView`).
    static let barButton = CGSize(width: 44, height: 24)

    /// Whether `PlayerView` shows its own fallback trigger button: needed whenever the touch pad is up (so the
    /// screen-wide tap gesture is disabled) and the engine's own gear button is hidden (`DM_MENU_BUTTON=off`),
    /// on both the phone screen and an external display / TV. Not over the TV cover that already shows the game's
    /// own menu button (`tvMenuUp`, a hardware controller plays): one button, never two and never none.
    static func showsFallbackMenuTrigger(padUp: Bool, tvMenuUp: Bool, menuButtonEnv: String?) -> Bool {
        padUp && !tvMenuUp && menuButtonEnv == "off"
    }

    /// Where that button goes from the top centre. The engine's menu button is there with − and + beside it, and the app's covered it: sideways it goes
    /// past the +, at the largest size the controls can have. Held upright the engine's controls are in the lower half and the middle is free; but with
    /// the picture on a TV they take the whole phone (`dm_layout_pad_only`), with no room beside the +: it goes under the menu button.
    static func barButtonShift(_ screen: Screen, onTV: Bool) -> CGSize {
        let u = min(screen.size.height / 430, 1.3) * 1.2
        if !screen.isPortrait { return CGSize(width: (52 + 25 + 8) * u + barButton.width / 2, height: 0) }
        return CGSize(width: 0, height: onTV ? (22 + 24) * u + 2 : 0)
    }

    /// The size's scale: DM_TOUCH_SIZE (small 0.8, medium 1, large 1.2), or the game's DmPadScale override (80, 100, 120 %).
    static func sizeScale(_ size: String?, override percent: Int? = nil) -> CGFloat {
        if let percent, [80, 100, 120].contains(percent) { return CGFloat(percent) / 100 }
        return size == "small" ? 0.8 : size == "large" ? 1.2 : 1
    }

    /// `dm_pad_geo_placed`: the size, moved toward medium until it fits, and the left stick's place (DM_TOUCH_STICK).
    static func placed(_ screen: Screen, scale wanted: CGFloat, stick place: String?) -> Geo {
        let region = region(screen)
        let u0 = baseUnit(screen, region)
        var scale = wanted
        var g = at(screen, region, u: u0 * scale)
        while scale != 1 && !fits(g) {
            scale = scale > 1 ? max(1, scale - 0.05) : min(1, scale + 0.05)
            g = at(screen, region, u: u0 * scale)
        }
        if place == "higher" || place == "inward" {
            let up = place == "higher"
            let stick = g.stick, dpad = g.dpad
            var d = (up ? 70 : 60) * g.u
            while d > 0 {
                if up { g.stick = CGPoint(x: stick.x, y: stick.y - d) }
                else { g.stick = CGPoint(x: stick.x + d, y: stick.y); g.dpad = CGPoint(x: dpad.x + d, y: dpad.y) }
                if fits(g) { return g }
                d -= 2 * g.u
            }
            g.stick = stick; g.dpad = dpad
        }
        return g
    }

    // MARK: - The player's layout (load/touch_layout.h)

    enum Group: Int, CaseIterable, Identifiable {
        case lstick = 0, dpad, face, lshoulders, rshoulders, minus, plus, clicks
        var id: Int { rawValue }
        /// The key in touch_layout.json.
        var key: String { ["lstick", "dpad", "abxy", "lshoulders", "rshoulders", "minus", "plus", "sticks_click"][rawValue] }
    }

    static let scaleMin = 0.5, scaleMax = 2.0, opacityMin = 0.2, moveMax = 1.0

    struct Move: Equatable {
        var dx = 0.0, dy = 0.0, scale = 1.0
        var isDefault: Bool { dx == 0 && dy == 0 && scale == 1 }
    }

    struct Layout: Equatable {
        /// [0] landscape, [1] portrait; one entry per `Group`.
        var sets: [[Move]] = Array(repeating: Array(repeating: Move(), count: Group.allCases.count), count: 2)
        var opacity = 1.0
        var isDefault: Bool { opacity == 1 && sets.allSatisfy { $0.allSatisfy(\.isDefault) } }
    }

    /// 0 for a screen wider than tall (or square), 1 upright: `tl_set_for`.
    static func set(for size: CGSize) -> Int { size.width >= size.height ? 0 : 1 }

    static func clamp(_ v: Double, _ lo: Double, _ hi: Double) -> Double { v < lo ? lo : v > hi ? hi : v }
    static func round4(_ v: Double) -> Double { (v * 10000).rounded() / 10000 }
    /// A rounded value written as it reads (0.8, not 0.80000000000000004).
    private static func written(_ v: Double) -> NSNumber { NSDecimalNumber(string: String(round4(v))) }
    private static let setNames = ["landscape", "portrait"]

    /// `tl_to_json`: only what the player changed, rounded, sorted, pretty.
    static func json(_ l: Layout) -> Data? {
        var root: [String: Any] = ["version": 1, "opacity": written(l.opacity)]
        for s in 0..<2 {
            var set: [String: Any] = [:]
            for grp in Group.allCases {
                let m = l.sets[s][grp.rawValue]
                if m.isDefault { continue }
                set[grp.key] = ["dx": written(m.dx), "dy": written(m.dy), "scale": written(m.scale)]
            }
            root[setNames[s]] = set
        }
        return try? JSONSerialization.data(withJSONObject: root, options: [.prettyPrinted, .sortedKeys])
    }

    private static func number(_ v: Any?) -> Double? {
        guard let n = v as? NSNumber, CFGetTypeID(n) != CFBooleanGetTypeID() else { return nil }
        let d = n.doubleValue
        return d.isFinite ? d : nil
    }

    /// `tl_from_json`: nil for something that is not a layout; odd values are read and clamped, unknown keys skipped.
    static func layout(_ data: Data?) -> Layout? {
        guard let data, !data.isEmpty, data.count <= 64 * 1024,
              let root = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] else { return nil }
        var l = Layout()
        if let op = number(root["opacity"]) { l.opacity = clamp(op, opacityMin, 1) }
        for s in 0..<2 {
            guard let set = root[setNames[s]] as? [String: Any] else { continue }
            for grp in Group.allCases {
                guard let g = set[grp.key] as? [String: Any] else { continue }
                if let v = number(g["dx"]) { l.sets[s][grp.rawValue].dx = clamp(v, -moveMax, moveMax) }
                if let v = number(g["dy"]) { l.sets[s][grp.rawValue].dy = clamp(v, -moveMax, moveMax) }
                if let v = number(g["scale"]) { l.sets[s][grp.rawValue].scale = clamp(v, scaleMin, scaleMax) }
            }
        }
        return l
    }

    /// What the game reads: the game's own file, else the default for every game, else the built-in layout.
    static func load(gameFile: Data?, defaultFile: Data?) -> (layout: Layout, fromDefault: Bool) {
        if let l = layout(gameFile) { return (l, false) }
        if let l = layout(defaultFile) { return (l, true) }
        return (Layout(), false)
    }

    private static func circle(_ c: CGPoint, _ r: CGFloat) -> CGRect { CGRect(x: c.x - r, y: c.y - r, width: 2 * r, height: 2 * r) }

    /// `tl_group_boxes`: a group's rectangles as drawn (L3 / R3 has two).
    static func boxes(_ g: Geo, _ grp: Group) -> [CGRect] {
        switch grp {
        case .lstick: return [circle(g.stick, g.stickR)]
        case .dpad: return [circle(g.dpad, g.dpadR)]
        case .face: return [(0..<4).reduce(CGRect.null) { $0.union(circle(g.faceKey[$1], g.faceR)) }]
        case .lshoulders: return [circle(g.drop[0], g.dropR[0] * dropTip).union(circle(g.drop[1], g.dropR[1] * dropTip))]
        case .rshoulders: return [circle(g.drop[2], g.dropR[2] * dropTip).union(circle(g.drop[3], g.dropR[3] * dropTip))]
        case .minus: return [g.pill[0]]
        case .plus: return [g.pill[1]]
        case .clicks: return [circle(g.click[0], g.clickR), circle(g.click[1], g.clickR)]
        }
    }

    private static func xf(_ p: CGPoint, _ pivot: CGPoint, _ s: CGFloat, _ dx: CGFloat, _ dy: CGFloat) -> CGPoint {
        CGPoint(x: pivot.x + (p.x - pivot.x) * s + dx, y: pivot.y + (p.y - pivot.y) * s + dy)
    }
    private static func centre(_ r: CGRect) -> CGPoint { CGPoint(x: r.midX, y: r.midY) }
    /// `tl_clamp_move`: the move that keeps the box, scaled about the pivot, inside `within` (a box larger than within is centred).
    private static func clampMove(_ box: CGRect, _ pivot: CGPoint, _ s: CGFloat, _ within: CGRect, _ dx: inout CGFloat, _ dy: inout CGFloat) {
        let sb = CGRect(x: pivot.x + (box.minX - pivot.x) * s, y: pivot.y + (box.minY - pivot.y) * s, width: box.width * s, height: box.height * s)
        let lox = within.minX - sb.minX, hix = within.maxX - sb.maxX
        let loy = within.minY - sb.minY, hiy = within.maxY - sb.maxY
        dx = lox > hix ? (lox + hix) / 2 : min(max(dx, lox), hix)
        dy = loy > hiy ? (loy + hiy) / 2 : min(max(dy, loy), hiy)
    }

    /// `tl_apply`: the player's moves over the engine's geometry, each group kept on the screen. `writeback` (while editing): the move
    /// the clamp left is written back, so a finger dragged past the edge and back finds the control where it is.
    static func apply(_ moves: inout [Move], to g: inout Geo, bounds: CGRect, writeback: Bool) {
        let within = bounds.insetBy(dx: 2, dy: 2)
        let w = bounds.width, h = bounds.height
        guard w > 0, h > 0 else { return }
        for grp in Group.allCases {
            let t = moves[grp.rawValue]
            if t.isDefault { continue }
            let s = CGFloat(clamp(t.scale, scaleMin, scaleMax))
            var dx = CGFloat(clamp(t.dx, -moveMax, moveMax)) * w, dy = CGFloat(clamp(t.dy, -moveMax, moveMax)) * h
            let box = boxes(g, grp)
            if grp == .clicks {   // the two keys move as a mirrored pair, each scaled about its own centre
                var d0x = dx, d0y = dy, d1x = -dx, d1y = dy
                clampMove(box[0], centre(box[0]), s, within, &d0x, &d0y)
                clampMove(box[1], centre(box[1]), s, within, &d1x, &d1y)
                let fx = abs(d0x) < abs(d1x) ? d0x : -d1x, fy = abs(d0y) < abs(d1y) ? d0y : d1y
                g.click[0] = xf(g.click[0], g.click[0], s, fx, fy); g.click[1] = xf(g.click[1], g.click[1], s, -fx, fy)
                g.clickR *= s
                if writeback { moves[grp.rawValue].dx = Double(fx / w); moves[grp.rawValue].dy = Double(fy / h) }
                continue
            }
            let pivot = centre(box[0])
            clampMove(box[0], pivot, s, within, &dx, &dy)
            if writeback { moves[grp.rawValue].dx = Double(dx / w); moves[grp.rawValue].dy = Double(dy / h) }
            switch grp {
            case .lstick: g.stick = xf(g.stick, pivot, s, dx, dy); g.stickR *= s; g.knobR *= s
            case .dpad: g.dpad = xf(g.dpad, pivot, s, dx, dy); g.dpadR *= s; g.armW *= s; g.armIn *= s
            case .face:
                for i in 0..<4 { g.faceKey[i] = xf(g.faceKey[i], pivot, s, dx, dy) }
                g.face = xf(g.face, pivot, s, dx, dy); g.faceGap *= s; g.faceR *= s; g.faceHitR *= s
            case .lshoulders, .rshoulders:
                for i in (grp == .lshoulders ? 0 : 2)...(grp == .lshoulders ? 1 : 3) { g.drop[i] = xf(g.drop[i], pivot, s, dx, dy); g.dropR[i] *= s }
            case .minus, .plus:
                let i = grp == .minus ? 0 : 1
                let c = xf(centre(g.pill[i]), pivot, s, dx, dy)
                let z = CGSize(width: g.pill[i].width * s, height: g.pill[i].height * s)
                g.pill[i] = CGRect(x: c.x - z.width / 2, y: c.y - z.height / 2, width: z.width, height: z.height)
            case .clicks: break
            }
        }
    }

    /// The group under a point, as the in-game editor finds it: the smallest box (grown by 10 points) that holds it, so a stick inside a
    /// larger group's box is reachable. `part` is 1 for the right key of L3 / R3.
    static func group(at p: CGPoint, in g: Geo) -> (group: Group, part: Int)? {
        var best: (Group, Int)?, area = CGFloat.greatestFiniteMagnitude
        for grp in Group.allCases {
            for (k, b) in boxes(g, grp).enumerated() {
                let r = b.insetBy(dx: -10, dy: -10)
                let a = r.width * r.height
                if r.contains(p) && a < area { best = (grp, k); area = a }
            }
        }
        return best.map { (group: $0.0, part: $0.1) }
    }

    /// What the game draws for this screen: the engine's geometry with the size and stick options, then the player's set.
    static func drawn(_ screen: Screen, scale: CGFloat, stick: String?, moves: inout [Move], writeback: Bool) -> Geo {
        var g = placed(screen, scale: scale, stick: stick)
        apply(&moves, to: &g, bounds: screen.bounds, writeback: writeback)
        return g
    }
}
