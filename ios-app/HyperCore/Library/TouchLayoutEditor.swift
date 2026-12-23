import SwiftUI

/// « Modifier la disposition » of one game's touch controls, from « Commandes »: the buttons drawn as the game draws them, on this phone's
/// screen. Tap a control to pick it, drag it to move it, pinch it (or use the slider) to change its size; one opacity for all; saved for
/// the game, or for every game that has no layout of its own.
///
/// The file is the host's (`load/touch_layout.h`, `Documents/games/<id>/touch_layout.json`, the default `Documents/touch_layout.json`),
/// the one the in-game « Edit controls » edits, so either editor finds what the other saved; the game reads it when it starts. The geometry
/// and the moves are `TouchLayoutLogic` (the engine's own rules), the drawing follows NX2Apple's `PadDrawing`
/// (`frontend-ios/Sources/ShellUI/TouchControlsPreview.swift`, MIT License, Copyright (c) seedds, jhaizhou, LNPANDY and contributors).
///
/// Held the way the game is (sideways for the landscape set), the editor fills the screen at the game's own scale; held the other way it
/// shows the screen turned, smaller, and asks to turn the phone.
struct TouchLayoutEditor: View {
    let name: String
    let titleId: String
    var accent: Color = Theme.accent

    @Environment(\.dismiss) private var dismiss
    @State private var layout = TouchLayoutLogic.Layout()
    @State private var loaded = false
    @State private var fromDefault = false
    /// The set being edited: landscape (the game on an iPhone) when the editor opens, then the way the phone is held.
    @State private var set = 0
    @State private var selected: TouchLayoutLogic.Group?
    @State private var dragPart = 0
    @State private var dragStart: TouchLayoutLogic.Move?
    @State private var dragBegan = false
    @State private var dragBase = CGSize.zero   // what the finger had already moved when this drag began (not 0 after a pinch)
    @State private var pinchStart: TouchLayoutLogic.Move?
    @State private var panelHidden = false
    @State private var confirmDefault = false
    @State private var error: String?
    /// By set, like the moves: held upright the game uses « Taille (portrait) » and « Stick gauche (portrait) » when they are set.
    @State private var sizeScale: [CGFloat] = [1, 1]
    @State private var stickPlace: [String?] = [nil, nil]
    @State private var padOpacity = 1.0

    private typealias T = TouchLayoutLogic
    private var gameFile: URL { Engine.gameDir(titleId).appendingPathComponent("touch_layout.json") }
    private static var defaultFile: URL { Engine.documents.appendingPathComponent("touch_layout.json") }
    private var interacting: Bool { dragStart != nil || pinchStart != nil }

    var body: some View {
        GeometryReader { proxy in
            let i = proxy.safeAreaInsets
            let device = T.Screen(size: CGSize(width: proxy.size.width + i.leading + i.trailing, height: proxy.size.height + i.top + i.bottom),
                                  insets: T.Insets(top: i.top, left: i.leading, bottom: i.bottom, right: i.trailing))
            let screen = device.turned(portrait: set == 1)
            ZStack {
                Color.black
                if screen == device {
                    pad(screen, k: 1)
                    panelArea(screen, centreY: screen.size.height * 0.4)
                } else {
                    VStack(spacing: 14) {
                        Spacer(minLength: i.top + 8)
                        let k = min((device.size.width - 24) / screen.size.width, (device.size.height * 0.5) / screen.size.height)
                        pad(screen, k: k)
                            .clipShape(RoundedRectangle(cornerRadius: 18 * k + 6, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 18 * k + 6, style: .continuous).strokeBorder(.white.opacity(0.18), lineWidth: 1.5))
                        Label(set == 0 ? "Tourne le téléphone pour modifier en plein écran, comme en jeu." : "Tiens le téléphone droit pour modifier en plein écran.",
                              systemImage: "rotate.right")
                            .font(Theme.body(12)).foregroundStyle(Theme.muted)
                        panel(screen, canHide: false)
                            .padding(.horizontal, 12)
                        Spacer(minLength: i.bottom + 8)
                    }
                }
            }
            .ignoresSafeArea()
            .onChange(of: T.set(for: device.size)) { _, now in set = now; selected = nil }
        }
        .statusBarHidden(true)
        .persistentSystemOverlays(.hidden)
        .defersSystemGestures(on: .all)   // a control dragged up from the bottom edge is moved, the app is not left
        .preferredColorScheme(.dark)
        .onAppear(perform: load)
        .alert("Utiliser cette disposition pour tous les jeux ?", isPresented: $confirmDefault) {
            Button("Pour tous les jeux") { save(asDefault: true) }
            Button("Annuler", role: .cancel) {}
        } message: {
            Text("Elle devient celle des jeux qui n'ont pas leur propre disposition, et celle de ce jeu.")
        }
    }

    // MARK: The pad

    /// The game's screen at `k` points per point: the picture's place, the controls as drawn, the picked one outlined.
    private func pad(_ screen: T.Screen, k: CGFloat) -> some View {
        var moves = layout.sets[set]
        let g = T.drawn(screen, scale: sizeScale[set], stick: stickPlace[set], moves: &moves, writeback: false)
        return Canvas { context, _ in
            context.scaleBy(x: k, y: k)
            context.fill(Path(screen.bounds), with: .color(.black))
            let picture = Path(g.region.game)
            context.fill(picture, with: .linearGradient(Gradient(colors: [Color(red: 0.20, green: 0.24, blue: 0.30), Color(red: 0.11, green: 0.13, blue: 0.12)]),
                                                         startPoint: CGPoint(x: g.region.game.midX, y: g.region.game.minY),
                                                         endPoint: CGPoint(x: g.region.game.midX, y: g.region.game.maxY)))
            var keys = context
            keys.opacity = layout.opacity * padOpacity
            Self.drawPad(g, in: &keys)
            if let selected {
                for b in T.boxes(g, selected) {
                    let r = b.insetBy(dx: -6, dy: -6)
                    context.stroke(Path(roundedRect: r, cornerRadius: min(r.width, r.height) / 4), with: .color(accent),
                                   style: StrokeStyle(lineWidth: 2 / max(k, 0.01), dash: [6 / max(k, 0.01), 4 / max(k, 0.01)]))
                }
            }
        }
        .frame(width: screen.size.width * k, height: screen.size.height * k)
        .contentShape(Rectangle())
        .gesture(drag(screen, g: g, k: k))
        .simultaneousGesture(pinch(screen, g: g, k: k))
        .accessibilityElement()
        .accessibilityLabel(Text("Commandes tactiles du jeu, à déplacer et redimensionner"))
        .accessibilityIdentifier("touch-layout-pad")
    }

    /// Changes the picked group's move, then keeps what the screen allows (the game's own clamp), as the in-game editor does.
    private func change(_ screen: T.Screen, _ grp: T.Group, _ edit: (inout T.Move) -> Void) {
        var moves = layout.sets[set]
        edit(&moves[grp.rawValue])
        _ = T.drawn(screen, scale: sizeScale[set], stick: stickPlace[set], moves: &moves, writeback: true)
        layout.sets[set] = moves
    }

    private func drag(_ screen: T.Screen, g: T.Geo, k: CGFloat) -> some Gesture {
        DragGesture(minimumDistance: 0)
            .onChanged { v in
                if pinchStart != nil { return }
                if !dragBegan {
                    dragBegan = true
                    dragBase = v.translation
                    let p = CGPoint(x: v.location.x / k, y: v.location.y / k)
                    if let hit = T.group(at: p, in: g) {
                        selected = hit.group; dragPart = hit.part; dragStart = layout.sets[set][hit.group.rawValue]
                    } else {
                        selected = nil
                    }
                }
                guard let start = dragStart, let grp = selected else { return }
                let sign: Double = grp == .clicks && dragPart == 1 ? -1 : 1   // the right L3 / R3 key moves right when the pair's x grows left
                change(screen, grp) {
                    $0.dx = start.dx + sign * Double((v.translation.width - dragBase.width) / k / screen.size.width)
                    $0.dy = start.dy + Double((v.translation.height - dragBase.height) / k / screen.size.height)
                }
            }
            .onEnded { _ in dragBegan = false; dragStart = nil }
    }

    private func pinch(_ screen: T.Screen, g: T.Geo, k: CGFloat) -> some Gesture {
        MagnifyGesture()
            .onChanged { v in
                if pinchStart == nil {
                    if let grp = selected, let start = dragStart { change(screen, grp) { $0 = start } }   // the first finger's move is undone
                    dragStart = nil
                    let p = CGPoint(x: v.startLocation.x / k, y: v.startLocation.y / k)
                    if let hit = T.group(at: p, in: g) { selected = hit.group }
                    guard let grp = selected else { return }
                    pinchStart = layout.sets[set][grp.rawValue]
                }
                guard let start = pinchStart, let grp = selected else { return }
                change(screen, grp) { $0.scale = T.clamp(start.scale * Double(v.magnification), T.scaleMin, T.scaleMax) }
            }
            .onEnded { _ in pinchStart = nil; dragBegan = false }
    }

    // MARK: The panel

    @ViewBuilder
    private func panelArea(_ screen: T.Screen, centreY: CGFloat) -> some View {
        if panelHidden {
            Button { panelHidden = false } label: {
                Image(systemName: "slider.horizontal.3").font(.system(size: 17, weight: .semibold)).foregroundStyle(Theme.text)
                    .frame(width: 46, height: 46).background(Circle().fill(Theme.surface.opacity(0.92)))
            }
            .accessibilityLabel(Text("Afficher les réglages"))
            .position(x: screen.size.width / 2, y: centreY)
        } else {
            panel(screen, canHide: true)
                .frame(maxWidth: 360)
                .padding(.horizontal, 12)
                .position(x: screen.size.width / 2, y: centreY)
        }
    }

    private func panel(_ screen: T.Screen, canHide: Bool) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                Button("Annuler") { dismiss() }
                    .font(Theme.body(14, .medium)).foregroundStyle(Theme.muted)
                Spacer(minLength: 4)
                Picker("Disposition", selection: Binding(get: { set }, set: { set = $0; selected = nil })) {
                    Text("Paysage").tag(0)
                    Text("Portrait").tag(1)
                }
                .pickerStyle(.segmented).frame(maxWidth: 170)
                Spacer(minLength: 4)
                Button("Enregistrer") { save(asDefault: false) }
                    .font(Theme.body(14, .bold)).foregroundStyle(accent)
                    .accessibilityIdentifier("touch-layout-save")
            }
            Group {
                if let selected {
                    title(selected).font(Theme.body(14, .semibold)).foregroundStyle(Theme.text)
                } else {
                    Text("Touche un bouton pour le choisir, glisse-le pour le déplacer, pince-le pour changer sa taille.")
                        .font(Theme.body(12)).foregroundStyle(Theme.muted)
                }
            }
            .fixedSize(horizontal: false, vertical: true)
            sliderRow("Taille", value: Binding(
                get: { selected.map { layout.sets[set][$0.rawValue].scale } ?? 1 },
                set: { v in if let grp = selected { change(screen, grp) { $0.scale = (v * 20).rounded() / 20 } } }
            ), range: T.scaleMin...T.scaleMax)
            .disabled(selected == nil).opacity(selected == nil ? 0.4 : 1)
            sliderRow("Opacité", value: Binding(
                get: { layout.opacity },
                set: { layout.opacity = T.clamp(($0 * 20).rounded() / 20, T.opacityMin, 1) }
            ), range: T.opacityMin...1)
            HStack(spacing: 14) {
                Button("Réinitialiser") {
                    layout.sets[set] = T.Layout().sets[set]; layout.opacity = 1; selected = nil
                }
                // an exported app has one game
                if !ExportedGame.isPlayer { Button("Pour tous les jeux") { confirmDefault = true } }
                Spacer()
                if canHide {
                    Button { panelHidden = true; selected = nil } label: { Image(systemName: "chevron.down.circle") }
                        .accessibilityLabel(Text("Masquer les réglages"))
                }
            }
            .font(Theme.body(13, .semibold)).foregroundStyle(accent)
            .lineLimit(1).minimumScaleFactor(0.75)
            if let error {
                Text(error).font(Theme.body(12, .medium)).foregroundStyle(Theme.warn).fixedSize(horizontal: false, vertical: true)
            } else if fromDefault {
                Text("Ce jeu suit la disposition de tous les jeux. « Enregistrer » lui en donne une à lui.")
                    .font(Theme.body(11)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
            }
        }
        .padding(14)
        .background(RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous).fill(Theme.surface.opacity(0.94)))
        .overlay(RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous).strokeBorder(.white.opacity(0.08)))
        .opacity(interacting ? 0.25 : 1)
        .animation(.easeOut(duration: 0.15), value: interacting)
    }

    private func sliderRow(_ label: LocalizedStringKey, value: Binding<Double>, range: ClosedRange<Double>) -> some View {
        HStack(spacing: 10) {
            Text(label).font(Theme.body(13)).foregroundStyle(Theme.muted).frame(width: 64, alignment: .leading)
            Slider(value: value, in: range).tint(accent)
            Text(verbatim: "\(Int((value.wrappedValue * 100).rounded())) %")
                .font(.system(size: 12, weight: .regular).monospacedDigit()).foregroundStyle(Theme.muted).frame(width: 48, alignment: .trailing)
        }
    }

    private func title(_ g: T.Group) -> Text {
        switch g {
        case .lstick: return Text("Stick gauche")
        case .dpad: return Text("Croix directionnelle")
        case .face: return Text(verbatim: "A B X Y")
        case .lshoulders: return Text(verbatim: "ZL / L")
        case .rshoulders: return Text(verbatim: "ZR / R")
        case .minus: return Text(verbatim: "\u{2212}")
        case .plus: return Text(verbatim: "+")
        case .clicks: return Text(verbatim: "L3 / R3")
        }
    }

    // MARK: Files

    private func load() {
        guard !loaded else { return }
        loaded = true
        let r = T.load(gameFile: try? Data(contentsOf: gameFile), defaultFile: try? Data(contentsOf: Self.defaultFile))
        layout = r.layout; fromDefault = r.fromDefault
        // What the game starts with: DM_TOUCH_SIZE / DM_TOUCH_STICK from settings.tsv (or the profile), DmGamepad's DmPadScale / DmPadOpacity.
        let defaults = UserDefaults.standard
        func value(_ key: String) -> String? { GameSettingsFile.effective(titleId, key)?.value }
        let size = value(ControllerMapLogic.touchSizeKey), stick = value(ControllerMapLogic.touchStickKey)
        let sizes = [size, value(ControllerMapLogic.touchSizePortraitKey).flatMap { ["small", "medium", "large"].contains($0) ? $0 : nil } ?? size]
        sizeScale = sizes.map { T.sizeScale($0, override: defaults.object(forKey: "DmPadScale") as? Int) }
        stickPlace = [stick, value(ControllerMapLogic.touchStickPortraitKey).flatMap { ["corner", "higher", "inward"].contains($0) ? $0 : nil } ?? stick]
        if let op = defaults.object(forKey: "DmPadOpacity") as? Int, [25, 50, 75, 100].contains(op) { padOpacity = Double(op) / 100 }
    }

    private func save(asDefault: Bool) {
        guard let data = T.json(layout) else { error = String(localized: "La disposition n'a pas pu être enregistrée."); return }
        do {
            if asDefault { try data.write(to: Self.defaultFile, options: .atomic) }
            try FileManager.default.createDirectory(at: gameFile.deletingLastPathComponent(), withIntermediateDirectories: true)
            try data.write(to: gameFile, options: .atomic)
            let changed = layout.sets.flatMap { $0 }.filter { !$0.isDefault }.count
            RunJournal.app("disposition tactile : \(changed) groupe(s) modifié(s), opacité \(Int(layout.opacity * 100)) %\(asDefault ? ", pour tous les jeux" : "")")
            dismiss()
        } catch {
            self.error = String(localized: "Non enregistré : \(error.localizedDescription)")
        }
    }

    // MARK: Drawing (NX2Apple's PadDrawing, MIT)

    private static let fill = Color.white.opacity(0.14), line = Color.white.opacity(0.38), text = Color.white.opacity(0.6), ring = Color.white.opacity(0.06)

    static func drawPad(_ g: TouchLayoutLogic.Geo, in context: inout GraphicsContext) {
        func key(_ path: Path) { context.fill(path, with: .color(fill)); context.stroke(path, with: .color(line), lineWidth: 1.5) }
        func label(_ s: String, _ c: CGPoint, _ size: CGFloat) {
            context.draw(Text(verbatim: s).font(.system(size: max(size, 1), weight: .semibold)).foregroundStyle(text), at: c)
        }
        func circle(_ c: CGPoint, _ r: CGFloat) -> Path { Path(ellipseIn: CGRect(x: c.x - r, y: c.y - r, width: 2 * r, height: 2 * r)) }
        for (i, n) in ["A", "B", "X", "Y"].enumerated() { key(circle(g.faceKey[i], g.faceR)); label(n, g.faceKey[i], g.faceR * 0.75) }
        let stickRing = circle(g.stick, g.stickR)
        context.fill(stickRing, with: .color(ring)); context.stroke(stickRing, with: .color(line), lineWidth: 1.5)
        key(circle(g.stick, g.knobR))
        key(dpadPath(g.dpad, g.dpadR))
        for (i, n) in ["ZL", "L", "ZR", "R"].enumerated() {
            key(dropPath(g.drop[i], g.dropR[i], i >= 2, round: g.dropR[i] * 4 / (i == 0 || i == 2 ? 26 : 24)))
            label(n, g.drop[i], g.dropR[i] * 0.62)
        }
        for (i, n) in ["L3", "R3"].enumerated() { key(circle(g.click[i], g.clickR)); label(n, g.click[i], g.clickR * 0.75) }
        for (i, n) in ["\u{2212}", "+"].enumerated() {
            let r = g.pill[i]
            key(Path(roundedRect: r, cornerRadius: r.height / 2)); label(n, CGPoint(x: r.midX, y: r.midY), r.height * 0.64)
        }
        key(circle(g.swap, g.swapR))
    }

    /// DmGamepad's tangent-rounded teardrop.
    static func dropPath(_ c: CGPoint, _ r: CGFloat, _ right: Bool, round: CGFloat) -> Path {
        guard r > 0 else { return Path() }
        let angle: CGFloat = right ? -.pi / 4 : -3 * .pi / 4
        let d = r * TouchLayoutLogic.dropTip, th = acos(r / d)
        let tip = CGPoint(x: c.x + d * cos(angle), y: c.y + d * sin(angle))
        let p1 = CGPoint(x: c.x + r * cos(angle + th), y: c.y + r * sin(angle + th))
        let p2 = CGPoint(x: c.x + r * cos(angle - th), y: c.y + r * sin(angle - th))
        let path = CGMutablePath()
        path.move(to: p2)
        path.addArc(tangent1End: tip, tangent2End: p1, radius: round)
        path.addArc(center: c, radius: r, startAngle: angle + th, endAngle: angle - th + 2 * .pi, clockwise: false)
        path.closeSubpath()
        return Path(path)
    }

    /// The D-pad's four rounded arms (the engine's radius is 48u, the arm 17u wide, 11u from the centre).
    static func dpadPath(_ c: CGPoint, _ r: CGFloat) -> Path {
        guard r > 0 else { return Path() }
        let w = r * 17 / 48, inner = r * 11 / 48, round = r / 8
        let path = CGMutablePath()
        for turn in 0..<4 {
            let angle = CGFloat(turn) * .pi / 2, cs = cos(angle), sn = sin(angle)
            let local: [CGPoint] = [CGPoint(x: -w, y: -r), CGPoint(x: w, y: -r), CGPoint(x: w, y: -(inner + w)), CGPoint(x: 0, y: -inner), CGPoint(x: -w, y: -(inner + w))]
            let v = local.map { CGPoint(x: c.x + $0.x * cs - $0.y * sn, y: c.y + $0.x * sn + $0.y * cs) }
            path.move(to: CGPoint(x: (v[4].x + v[0].x) / 2, y: (v[4].y + v[0].y) / 2))
            for i in 0..<5 { path.addArc(tangent1End: v[i], tangent2End: v[(i + 1) % 5], radius: round) }
            path.closeSubpath()
        }
        return Path(path)
    }
}
