import Foundation

/// The player's button assignment for a game, before it starts: the game sheet's « Commandes » screen.
///
/// WHY.  The host already applies a per-game button map to physical controllers (paches 0013, `load/pad_remap.h` and `load/front_pads.m`): it reads
/// `Documents/games/<id>/controller_map.json` once when the game starts, and the in-game menu's « Remap buttons » edits it.  Nothing let the player
/// set it up before playing.  This is the same file, the same format and the same swap rule, so the two screens edit one map:
///
///     {"version":1,"controllers":{"*":{"A":"B","B":"A"},"Xbox Wireless Controller":{...}}}
///
/// each entry "<button the controller sends by default>":"<what the player wants it to send>" with the names of the engine's `input_map.h`
/// (A B X Y LS RS L R ZL ZR Plus Minus Left Up Right Down, "None", "Shake").  `"*"` applies to every controller and is what this screen writes; a
/// controller model's own entry (written by the in-game menu) wins over it, so the screen says when there are some and can clear them.  Sticks stay
/// sticks.  Pure: no UIKit, tested in `ios-app/Tests/HyperCoreLogicTests.swift`.
enum ControllerMapLogic {
    /// The buttons a player can assign, in `input_map.h`'s order (`im_names`): the index of a button is its number in a map.
    static let buttons = ["A", "B", "X", "Y", "LS", "RS", "L", "R", "ZL", "ZR", "Plus", "Minus", "Left", "Up", "Right", "Down"]
    /// A button that sends nothing, and the host's shake (bit 63)
    static let none = -1
    static let shake = 63
    /// The entry every controller reads
    static let allControllers = "*"
    static let fileName = "controller_map.json"

    static func url(gameDir: URL) -> URL { gameDir.appendingPathComponent(fileName) }

    /// What each physical button sends: `to[source]` = a button index, `none` or `shake`.
    struct Map: Equatable {
        var to: [Int]
        static let identity = Map(to: Array(0..<ControllerMapLogic.buttons.count))
        var isIdentity: Bool { self == .identity }
        /// The physical button that sends `action` now, nil when none does
        func source(of action: Int) -> Int? { to.firstIndex(of: action) }
    }

    /// "A" .. "Down", "None", "Shake" -> a target; nil for anything else (`pr_target`: "None" in any case).
    static func target(_ name: String) -> Int? {
        if name.caseInsensitiveCompare("None") == .orderedSame { return none }
        if name == "Shake" { return shake }
        return buttons.firstIndex(of: name)
    }

    static func targetName(_ t: Int) -> String {
        if t == shake { return "Shake" }
        return buttons.indices.contains(t) ? buttons[t] : "None"
    }

    /// The parsed file, nil when it is missing or not a JSON object.
    static func root(_ data: Data?) -> [String: Any]? {
        guard let data, let j = try? JSONSerialization.jsonObject(with: data) else { return nil }
        return j as? [String: Any]
    }

    private static func controllers(_ root: [String: Any]?) -> [String: Any] { root?["controllers"] as? [String: Any] ?? [:] }

    /// The map every controller starts from: the identity with the `"*"` entries on top, read as leniently as the host (`pr_apply_entries`: an
    /// unknown or malformed entry is left out).
    static func map(root: [String: Any]?) -> Map {
        var m = Map.identity
        guard let d = controllers(root)[allControllers] as? [String: Any] else { return m }
        for (k, v) in d {
            guard let src = buttons.firstIndex(of: k), let name = v as? String, let t = target(name) else { continue }
            m.to[src] = t
        }
        return m
    }

    /// The controller models that have their own entry (they win over `"*"` on that model), sorted.
    static func modelEntries(root: [String: Any]?) -> [String] {
        controllers(root).keys.filter { $0 != allControllers }.sorted()
    }

    /// The entries of a map that differ from the identity, as the file holds them (`pr_entries`).
    static func entries(_ m: Map) -> [String: String] {
        var d: [String: String] = [:]
        for (s, t) in m.to.enumerated() where t != s { d[buttons[s]] = targetName(t) }
        return d
    }

    /// Puts `action` on the physical button `src`; the button that sent `action` until now takes what `src` sent (a swap), so no function is on two
    /// buttons and none is lost.  `none` just silences `src` (`pr_assign`).
    static func assign(_ m: inout Map, source src: Int, action: Int) {
        guard m.to.indices.contains(src) else { return }
        let old = m.to[src]
        if buttons.indices.contains(action) {
            for s in m.to.indices where s != src && m.to[s] == action { m.to[s] = old }
        }
        m.to[src] = action
    }

    /// The file with the `"*"` entry replaced by `m` (removed when `m` is the identity) and, when `dropModels`, the models' own entries removed;
    /// everything else is kept.  Sorted keys, pretty: what the host itself writes (`pr_json_with`).
    static func json(root: [String: Any]?, map m: Map, dropModels: Bool = false) -> Data? {
        var c = dropModels ? [:] : controllers(root)
        let e = entries(m)
        if e.isEmpty { c.removeValue(forKey: allControllers) } else { c[allControllers] = e }
        let r: [String: Any] = ["version": 1, "controllers": c]
        return try? JSONSerialization.data(withJSONObject: r, options: [.prettyPrinted, .sortedKeys])
    }

    // MARK: Presets

    enum Preset: String, CaseIterable, Identifiable {
        /// what each button says
        case standard
        /// A and B swapped: confirm on the bottom button, as on an Xbox or PlayStation pad
        case swapAB
        /// A/B and X/Y swapped: every face button where an Xbox pad prints the same letter
        case swapABXY
        var id: String { rawValue }

        var map: Map {
            var m = Map.identity
            switch self {
            case .standard: break
            case .swapAB: m.to[0] = 1; m.to[1] = 0
            case .swapABXY: m.to[0] = 1; m.to[1] = 0; m.to[2] = 3; m.to[3] = 2
            }
            return m
        }
    }

    /// The preset a map is, nil for a custom one.
    static func preset(of m: Map) -> Preset? { Preset.allCases.first { $0.map == m } }

    // MARK: Touch controls (settings.tsv rows, DM_TOUCH_SIZE / DM_TOUCH_STICK + portrait overrides)

    static let touchSizeKey = "touch_size"
    static let touchStickKey = "touch_stick"
    static let touchSizePortraitKey = "touch_size_portrait"
    static let touchStickPortraitKey = "touch_stick_portrait"
    static let touchSizes = ["small", "medium", "large"]
    static let touchSticks = ["corner", "higher", "inward"]
}
