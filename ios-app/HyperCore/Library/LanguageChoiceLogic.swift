import CoreGraphics
import Foundation

/// « Langue du jeu » (a game's settings) and « Langue de l'app » (Réglages).  Pure: in the logic tests.
///
/// WHY.  A game started in the language its launcher.json row shows (`DM_LANG`'s default: American English whenever the game lists it, settings.rs
/// `apply_default_language`): a French player's Mario Kart 8 Deluxe ran in English (device logs, 2026-12-08) with no way to change it from the app,
/// though the core already honoured a `DM_LANG` row of settings.tsv (`apply_game_settings`: a switch the game's launcher.json offers).  The app's own
/// language could only be changed from iOS Settings.
enum GameLanguageLogic {
    /// The settings.tsv row (and engine switch) of the game's language: hle_oe.c `GetDesiredLanguage` / `GetRegionCode` read it.
    static let key = "DM_LANG"

    struct Row: Equatable {
        /// the codes the game lists (its control data), in the launcher's order
        var codes: [String]
        /// the language the game starts in when the player chose none
        var defaultCode: String
        /// the launcher's own English names, by code (the fallback when iOS has no name for a code)
        var names: [String: String]
    }

    /// The `DM_LANG` row of a game's launcher.json, or nil (no file, no row, fewer than two languages: nothing to choose).
    static func row(launcherJSON data: Data?) -> Row? {
        guard let data,
              let doc = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let settings = doc["settings"] as? [[String: Any]],
              let r = settings.first(where: { ($0["env"] as? String) == key }),
              let options = r["options"] as? [[Any]] else { return nil }
        var codes: [String] = []
        var names: [String: String] = [:]
        for o in options {
            guard let c = o.first as? String, valid(c), !codes.contains(c) else { continue }
            codes.append(c)
            if o.count > 1, let n = o[1] as? String { names[c] = n }
        }
        guard codes.count >= 2 else { return nil }
        let d = (r["default"] as? String).flatMap { codes.contains($0) ? $0 : nil } ?? codes[0]
        return Row(codes: codes, defaultCode: d, names: names)
    }

    /// What the « Langue du jeu » row can show.  The row used to vanish whenever there was nothing to pick, so a player looking for the language before
    /// the first build (launcher.json is written at stage 2) or in a one-language game found no row at all and no reason why.
    enum Availability: Equatable {
        /// no launcher.json yet: the game's languages are read from its files during the build
        case notBuilt
        /// the game lists a single language (settings.tsv's `languages>1` condition left the row out)
        case single
        case choice(Row)
    }

    static func availability(launcherJSON data: Data?) -> Availability {
        guard let data, (try? JSONSerialization.jsonObject(with: data)) is [String: Any] else { return .notBuilt }
        if let r = row(launcherJSON: data) { return .choice(r) }
        return .single
    }

    /// A code the core may write as a switch value: no tab, no line break, not empty, short.
    static func valid(_ code: String) -> Bool {
        !code.isEmpty && code.count <= 16 && code.allSatisfy { $0.isLetter || $0.isNumber || $0 == "-" || $0 == "_" }
    }

    /// The language the game will start in: the player's row when the game lists it, else the default.
    static func effective(row: Row, chosen: String?) -> String {
        if let c = chosen, row.codes.contains(c) { return c }
        return row.defaultCode
    }

    /// The game's language whose code matches the app's language best (« fr » for an iPhone in French, « fr-CA » only when no « fr »), or nil.
    static func suggestion(row: Row, preferred: [String]) -> String? {
        for p in preferred {
            let p = p.replacingOccurrences(of: "_", with: "-")
            if let exact = row.codes.first(where: { $0.caseInsensitiveCompare(p) == .orderedSame }) { return exact }
            let base = p.split(separator: "-").first.map(String.init)?.lowercased() ?? p
            if let same = row.codes.first(where: { $0.lowercased() == base }) { return same }
            if let close = row.codes.first(where: { $0.lowercased().hasPrefix(base + "-") }) { return close }
        }
        return nil
    }

    /// A code's name in the given language (« Français », « Anglais (États-Unis) »), else the launcher's English name, else the code.
    static func name(_ code: String, row: Row?, in locale: Locale) -> String {
        if let n = locale.localizedString(forIdentifier: code), !n.isEmpty { return n.prefix(1).uppercased() + n.dropFirst() }
        return row?.names[code] ?? code
    }
}

/// What the frame generation row of a game's settings shows (`GameSettingsCard`, tested by HyperCoreLogicTests).
enum FrameGenSupportLogic {
    /// « Éco » and « Caméra » are offered where the device can find the motion off its GPU, and stay in the row when one of them is chosen already, so that it can be left again.
    static func offered(_ offGPU: Bool, chosen: String?) -> Bool { offGPU || chosen == "eco" || chosen == "camera" }
}

/// « HDR » (a game's settings): the engine's `DM_HDR` (nvn_mtl.m HDR output, docs/env_switches.tsv), read at every present by the host's iPhone front end
/// (front_ios.m `front_layer_hdr`).  settings.tsv's `DM_HDR` row reaches the engine through `apply_game_settings` (a switch the game's launcher.json offers:
/// the engine catalogue's row is `always`).
///
/// HDR is on for every game unless the player turns it off: the game's own HDR when it renders one, else its picture shown as HDR (BT.2446).  On a screen without
/// EDR headroom the engine keeps the SDR present whatever the mode.
enum GameHDRLogic {
    static let key = "DM_HDR"
    /// `0` Off · `1` the BT.2446 inverse tone map: an SDR game shown brighter on an HDR screen · `2` the game's own HDR: vi reports
    /// an HDR screen, so a game that renders HDR itself (Switch 2: Ocarina of Time, Mario Kart World) writes it; a game that never asks gets `1`'s picture
    /// · `3` the light the game's own tone map hid (nvn_scenehdr.h): the sun, fire and reflections go past white, menus and text stay at the screen's normal white; the engine
    /// falls back to `1`'s picture where it finds no such light
    static let off = "0", toneMap = "1", game = "2", scene = "3"

    /// The modes the game offers: Off and the tone map always, « Lumières » and « du jeu » when the game's launcher.json row lists them (`3`: a game drawn through NVN;
    /// `2`: main or an NRO imports `nn::vi::QueryDisplayHdrStatus`; before the first build there is no launcher.json and so neither).
    static func modes(launcherJSON data: Data?) -> [String] {
        var out = [off, toneMap]
        if let data,
           let doc = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
           let settings = doc["settings"] as? [[String: Any]],
           let r = settings.first(where: { ($0["env"] as? String) == key }),
           let options = r["options"] as? [[Any]] {
            let listed = options.compactMap { $0.first as? String }
            out += [scene, game].filter(listed.contains)
        }
        return out
    }

    /// The mode of a game the player chose nothing for: its own HDR when it has one, else the tone map.  Never « Lumières »: it is the player's to try.
    static func defaultMode(modes: [String]) -> String { modes.contains(game) ? game : toneMap }

    /// The mode the game starts with: the player's when the game offers it, else the default (a game that lost « du jeu » keeps an HDR picture).
    static func effective(chosen: String?, modes: [String]) -> String {
        if let c = chosen, modes.contains(c) { return c }
        return defaultMode(modes: modes)
    }

    /// Whether the screen can show more than SDR white (`UIScreen.potentialEDRHeadroom`): 1.0 on an LCD iPhone, where the engine keeps the SDR present anyway.
    static func screenSupportsHDR(potentialHeadroom: Double) -> Bool { potentialHeadroom > 1.0 }
}

/// « Affichage direct » (`present_direct`, DM_PRESENT_DIRECT, engine-patches-next/0770): the game draws into the screen's image itself, without the last copy.  The engine takes
/// that path only when nothing else changes the picture or times it (nvn_direct.h `nvn_direct_refuse`), and says so in the log only: the sheet names the player's own
/// settings that stand in the way, since the row would do nothing beside them (HDR is on by default).
enum DirectPresentLogic {
    static let key = "present_direct"
    enum Blocker: Equatable { case hdr, framegen, metalFX, latency, picture, rate(String) }

    /// The settings of this game that keep the last copy, from what the sheet shows.  `hdr`: nil on a screen without HDR.  `rate`: the images per second chosen when they run on the
    /// 120 Hz display link (40 and 120), which the engine's direct path does not follow.
    static func blockers(hdr: String?, rate: String? = nil, value: (String) -> String?) -> [Blocker] {
        func on(_ key: String, _ off: Set<String>) -> Bool { value(key).map { !off.contains($0) } ?? false }
        var out: [Blocker] = []
        if let hdr, hdr != GameHDRLogic.off { out.append(.hdr) }
        if on("framegen", ["off", "0"]) { out.append(.framegen) }
        if on("upscaler", ["off"]) { out.append(.metalFX) }
        if on("low_latency", ["auto", "off"]) || on("present_snap", ["0"]) { out.append(.latency) }
        if on("present_sharp", ["auto", "0"]) || on("present_aa", ["0"]) || on("present_dither", ["0"]) || on("present_color", ["off"]) || on("present_filter", ["off"]) || on("picture", ["fit"]) { out.append(.picture) }
        if let rate { out.append(.rate(rate)) }
        return out
    }
}

/// One row of the game's launcher.json: the engine catalogue's switch as this game and this platform offer it (launcher.rs keeps only the rows whose
/// condition holds: `vi-res`, `fixups:KEY`, `platform:ios`). A settings row built on one is shown only when the game lists its switch.
struct LauncherRow: Equatable {
    let env: String
    let kind: String
    /// `choice`: the values listed; `toggle`: on then off
    let values: [String]
    let min: Double?
    let max: Double?
    let defaultValue: String?
}

enum LauncherRowLogic {
    /// The rows of a launcher.json, by switch; none before the first build (no file) or for an unreadable one.
    static func rows(launcherJSON data: Data?) -> [String: LauncherRow] {
        guard let data,
              let doc = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let settings = doc["settings"] as? [[String: Any]] else { return [:] }
        var out: [String: LauncherRow] = [:]
        for r in settings {
            guard let env = r["env"] as? String, let kind = r["kind"] as? String else { continue }
            var values: [String] = []
            switch kind {
            case "choice":
                values = (r["options"] as? [[Any]] ?? []).compactMap { $0.first as? String }
            case "toggle":
                if let on = r["on"] as? String, let off = r["off"] as? String { values = [on, off] }
            default:
                break
            }
            out[env] = LauncherRow(env: env, kind: kind, values: values,
                                   min: (r["min"] as? NSNumber)?.doubleValue, max: (r["max"] as? NSNumber)?.doubleValue,
                                   defaultValue: r["default"] as? String)
        }
        return out
    }

    /// A setting the engine reads in its NVN renderer only (`gfx/nvn/`: frame generation, mip skip, memoryless targets): offered as usual; kept on show, said to do
    /// nothing, on an OpenGL or Vulkan game that already has it chosen; else left out there.
    enum NVNOnly: Equatable { case offered, inert, hidden }

    /// `launcherJSON`: the game's, whose `gfxapi` says what it draws with (`nvn`, `gl`, `vulkan`: settings.rs `write_launcher_settings`); none before the first
    /// build, and then the row is offered. `chosen`: the game's own row for the setting.
    static func nvnOnly(launcherJSON data: Data?, chosen: String?) -> NVNOnly {
        let doc = data.flatMap { try? JSONSerialization.jsonObject(with: $0) as? [String: Any] }
        guard let api = doc?["gfxapi"] as? String, api == "gl" || api == "vulkan" else { return .offered }
        return chosen == nil || chosen == "off" || chosen == "0" || chosen == "auto" ? .hidden : .inert
    }

    /// The candidates the row takes: a choice's listed values, a toggle's on / off, a range's numbers within its bounds; none without the row.
    static func usable(_ candidates: [String], row: LauncherRow?) -> [String] {
        guard let row else { return [] }
        switch row.kind {
        case "choice", "toggle":
            return candidates.filter { row.values.contains($0) }
        case "range":
            guard let lo = row.min, let hi = row.max else { return [] }
            return candidates.filter { Double($0).map { $0 >= lo && $0 <= hi } ?? false }
        default:
            return []
        }
    }

    /// The console mode the game starts in: the player's `mode` row, else (`auto`) the game's own (launcher.json's DM_OPMODE default, `1` docked).
    static func docked(mode: String?, rows: [String: LauncherRow]) -> Bool {
        switch mode {
        case "docked": return true
        case "handheld": return false
        default: return rows["DM_OPMODE"]?.defaultValue == "1"
        }
    }

    /// The frame-rate cap the game starts with: the player's `fps` row, else (`auto`) the game's own (DM_FPS_TARGET's default; no row: unknown).
    static func fpsTarget(fps: String?, rows: [String: LauncherRow]) -> String? {
        if let fps, fps != "auto" { return fps }
        return rows["DM_FPS_TARGET"]?.defaultValue
    }
}

/// The shape of the picture a game draws when its build can follow the screen (`DM_SCREEN_ASPECT`: the games whose launcher.json offers the row).  The engine reads a
/// NUMBER (width / height, from 0.85 to 16:9): « Écran » is worked out here, before the boot, from the window the game is shown in.
enum ScreenShapeLogic {
    static let key = "DM_SCREEN_ASPECT"

    /// What the engine is given, or nil when the game has no such row.  `chosen` is the player's value (nil: the row's default).
    /// An iPad's window (4:3, 1.43, 1.52…) gives its own ratio, in landscape whatever way the iPad is held at the start; a screen as wide as 16:9 or wider (iPhone, TV) gives
    /// `0`, the game's 16:9.  « Portrait plein » on a phone held upright gives the 4:3 picture that fills its width.
    static func engineValue(chosen: String?, row: LauncherRow?, window: CGSize) -> String? {
        guard let row else { return nil }
        let value = chosen.flatMap { row.values.contains($0) ? $0 : nil } ?? row.defaultValue ?? "0"
        guard value == "auto" || value == "portrait-full" else { return value }
        guard window.width > 0, window.height > 0 else { return "0" }
        let ratio = Double(max(window.width, window.height) / min(window.width, window.height))
        if ratio < 1.77 { return String(format: "%.3f", ratio) }
        return value == "portrait-full" && window.height > window.width ? "1.333" : "0"
    }

    /// The screen's own ratio as « Format large » stores it (`2752:2064`), for a screen of another shape than 16:9 (an iPad, an iPhone with an island or a notch); nil for a
    /// 16:9 one (iPhone SE), which has nothing to gain.
    static func widescreenValue(screen: CGSize) -> String? {
        let long = Int(max(screen.width, screen.height).rounded()), short = Int(min(screen.width, screen.height).rounded())
        guard short > 0, Double(long) / Double(short) < 1.7 || Double(long) / Double(short) > wideFrom else { return nil }
        return "\(long):\(short)"
    }

    /// A « Format large » value written by `widescreenValue`: two sizes in pixels.
    static func isScreenRatio(_ value: String) -> Bool {
        let parts = value.split(separator: ":", omittingEmptySubsequences: false)
        return parts.count == 2 && parts.allSatisfy { (3...5).contains($0.count) && $0.allSatisfy { $0.isASCII && $0.isNumber } && !$0.hasPrefix("0") }
    }

    /// The value of the choice « Écran »: the stored one when it is another device's screen of the same kind (settings that came from an iPhone of another size), so that the choice shows
    /// as made; else this screen's.
    static func screenChoice(stored: String?, here: String) -> String {
        guard let stored, isScreenRatio(stored), let a = ratio(stored), let b = ratio(here), (a > wideFrom) == (b > wideFrom) else { return here }
        return stored
    }

    // MARK: « Format large »: the picture a game draws wider itself (engine 0781, a Unity game built for it)

    /// Wider than this a screen has room beside a 16:9 picture (the engine's `ws_width` has the same limit).
    static let wideFrom = 16.0 / 9 + 0.01

    /// `19.5:9`, `2556:1179` as width / height; nil for « Non » and anything else.
    static func ratio(_ value: String?) -> Double? {
        let n = (value ?? "").split(separator: ":", omittingEmptySubsequences: false).map { Double($0) ?? 0 }
        return n.count == 2 && n[0] > 0 && n[1] > 0 ? n[0] / n[1] : nil
    }

    /// What the last build did about « Format large », from the header of `main.fixups.tsv` (ibuilder-rewrite).
    enum WideBuild: Equatable {
        case unknown         // off, never built, or built by an older version
        case drawn(Int)      // a Unity game with a screen up to so many pixels wide: it draws the sides itself
        case stretched       // the 16:9 constants of its code were changed: right once its 16:9 image is stretched
        case nothing         // nothing was found: 16:9, and never stretched
    }

    static func wideBuild(header: String?) -> WideBuild {
        for line in (header ?? "").split(whereSeparator: \.isNewline) {
            let f = line.split(separator: "\t")
            guard f.count == 2, let n = Int(f[1].hasPrefix("0x") ? String(f[1].dropFirst(2)) : String(f[1]), radix: 16) else { continue }
            if f[0] == "# WIDE_SCREEN" { return .drawn(n) }
            if f[0] == "# ASPECT_SITES" { return n > 0 ? .stretched : .nothing }
        }
        return .unknown
    }

    /// What a phone's screen hides on its left and right, held in landscape: the island or the notch on its side, the rounded corners on the other. `inset`: the safe area's (the
    /// same on both sides; an iPhone SE, an iPad and an external display have none). A game puts its hearts and its buttons about 2.5 % of the height from the edges: that point
    /// must be on the glass, whose corner's radius is about the inset; the island ends 11 points before it.
    static func hiddenEdges(size: CGSize, inset: CGFloat, islandLeft: Bool) -> (left: Double, right: Double) {
        guard size.width > size.height, inset > 20 else { return (0, 0) }
        let r = Double(inset), m = 0.025 * Double(size.height), island = r - 11
        let corner = m < r ? max(0, r - (r * r - (r - m) * (r - m)).squareRoot() - m) : 0
        return islandLeft ? (island, corner) : (corner, island)
    }

    /// The shape asked of the game (`DM_WIDE_ASPECT`, `dm_wide_aspect_set`) for the screen that shows it: the player's, never wider than what that screen shows; 0: the game's own
    /// 16:9, for a screen that is not wider (iPhone SE, iPad, television) or a phone held upright.
    static func wideAspect(chosen: Double?, size: CGSize, hidden: Double) -> Double {
        guard let chosen, size.width > size.height, size.height > 0 else { return 0 }
        let a = min(chosen, (Double(size.width) - hidden) / Double(size.height))
        return a > wideFrom ? a : 0
    }

    /// Where the picture goes across the screen (`DM_VIEWPORT_X`: -1 left, 0 centre, 1 right): the middle when that clears the island and the corners, else just beside them.
    static func wideShift(picture: Double, size: CGSize, hidden: (left: Double, right: Double)) -> Double {
        let w = Double(size.width), free = w - min(w, Double(size.height) * picture), both = hidden.left + hidden.right
        guard free > 0.5 else { return 0 }
        let x = both >= free ? free * hidden.left / both : min(max(free / 2, hidden.left), free - hidden.right)
        return x / free * 2 - 1
    }

    /// Whether the chosen widescreen ratio uses a stretched build (aspect constants baked at build time for every screen).
    static func widescreenIsStretched(chosen: String?, build: WideBuild) -> Bool {
        guard let chosen, chosen != "off", build == .stretched else { return false }
        return true
    }

    /// « Étirée » is there for « Format large » only, in a game whose last build has no use for it: it draws the sides itself, or nothing could be widened.
    static func needlessStretch(chosen: String?, picture: String?, build: WideBuild) -> Bool {
        guard ratio(chosen) != nil, picture == "stretch" else { return false }
        switch build {
        case .drawn, .nothing: return true
        case .unknown, .stretched: return false
        }
    }

    /// A profile takes « Format large » away (`before` a format, `after` none or « Non »): the « Étirée » that came with it goes too, or the 16:9 image stayed stretched
    /// with nothing to tidy it.  A picture the player chose himself stays.
    static func stretchGoesWithWide(before: String?, after: String?, picture: String?, pictureChosen: Bool) -> Bool {
        ratio(before) != nil && ratio(after) == nil && picture == "stretch" && !pictureChosen
    }

    /// The switches a game starts with (`playDefaults`). `picture`: the row « Cadrage de l'image ». « Étirée » came with the format when it was chosen: a game that draws the sides
    /// itself, or in which nothing was found, would only be distorted by it.
    /// `pictureChosen`: the player picked that row himself, so it stays as chosen.
    static func wideSwitches(chosen: String?, picture: String?, pictureChosen: Bool = false, header: String?, window: CGSize, inset: CGFloat) -> [(String, String)] {
        let build = wideBuild(header: header), ratio = ratio(chosen)
        let framing = !pictureChosen && needlessStretch(chosen: chosen, picture: picture, build: build) ? [("DM_PICTURE_FIT", "fit")] : []
        switch build {
        case .unknown, .stretched: return []
        case .nothing: return framing
        case .drawn:
            let size = CGSize(width: max(window.width, window.height), height: min(window.width, window.height))
            let hidden = picture == "fill" ? (0, 0) : hiddenEdges(size: size, inset: inset, islandLeft: true)
            return [("DM_WIDE_ASPECT", String(format: "%.4f", wideAspect(chosen: ratio, size: size, hidden: hidden.0 + hidden.1)))] + framing
        }
    }
}

enum AppLanguageLogic {
    /// The languages the app ships (`Localization/<code>.lproj`), in the picker's order.
    static let codes = ["fr", "en", "es", "de", "it", "pt-BR", "ja", "ko", "zh-Hans"]
    /// UserDefaults' list that `Bundle.main` reads at launch: written for a choice, removed for « Système ».
    static let defaultsKey = "AppleLanguages"
    /// The app's own record of the choice (AppleLanguages alone cannot tell a choice from iOS's list).
    static let choiceKey = "AppLanguageChoice"

    /// The stored choice: one of `codes`, or nil for « Système ».
    static func choice(_ stored: String?) -> String? {
        guard let s = stored, codes.contains(s) else { return nil }
        return s
    }

    /// What to write to `AppleLanguages` for a choice: the one code, or nil (remove the key: iOS's own list again).
    static func appleLanguages(for choice: String?) -> [String]? {
        guard let c = self.choice(choice) else { return nil }
        return [c]
    }

    /// Whether the app must be relaunched for the choice to show: the language `Bundle.main` resolved at launch is another one.
    static func needsRelaunch(choice: String?, running: String, system: [String]) -> Bool {
        let wanted = self.choice(choice) ?? resolve(system)
        return wanted != running
    }

    /// The app language iOS would pick from a list of preferred languages (en when none of them is shipped, `CFBundleDevelopmentRegion`).
    static func resolve(_ preferred: [String]) -> String {
        for p in preferred {
            let p = p.replacingOccurrences(of: "_", with: "-")
            if codes.contains(p) { return p }
            if p.hasPrefix("zh-Hans") || p == "zh-CN" || p == "zh-SG" { return "zh-Hans" }
            // one Portuguese is shipped (Brazilian): iOS gives it to pt-PT and the other Portuguese too
            if p == "pt" || p.hasPrefix("pt-") { return "pt-BR" }
            let base = p.split(separator: "-").first.map(String.init) ?? p
            if base != "zh", codes.contains(base) { return base }
        }
        return "en"
    }

    /// A shipped language written in itself: « Français », « English », « Español », « Deutsch », « 日本語 », « 简体中文 ».
    static func ownName(_ code: String) -> String {
        let n = Locale(identifier: code).localizedString(forIdentifier: code) ?? code
        return n.prefix(1).uppercased() + n.dropFirst()
    }
}

/// Multi-account slot (`DM_USER`, `user` row of settings.tsv) and explicit LAN peer IPv4 list
/// (`DM_LAN_PEERS`, `lan_peers` row of settings.tsv). Pure: in the logic tests.
enum LanPeersLogic {
    static let key = "lan_peers"
    static let userSlots = ["1", "2", "3", "4", "5", "6", "7", "8"]

    /// Validates and normalizes a `DM_LAN_PEERS` list (comma, semicolon, or whitespace separated IPv4s,
    /// matching `settings.rs::normalize_lan_peers`). Returns `nil` when empty or any entry is not valid IPv4.
    static func normalize(_ raw: String) -> String? {
        let tokens = raw.split { $0 == "," || $0 == ";" || $0.isWhitespace }.map(String.init)
        guard !tokens.isEmpty else { return nil }
        var out: [String] = []
        out.reserveCapacity(tokens.count)
        for token in tokens {
            guard isValidIPv4(token) else { return nil }
            out.append(token)
        }
        return out.joined(separator: ",")
    }

    static func isValidIPv4(_ s: String) -> Bool {
        let parts = s.split(separator: ".", omittingEmptySubsequences: false)
        guard parts.count == 4 else { return false }
        for p in parts {
            guard !p.isEmpty, p.count <= 3, p.allSatisfy({ $0.isASCII && $0.isNumber }) else { return false }
            if p.count > 1, p.first == "0" { return false }
            guard let n = Int(p), (0...255).contains(n) else { return false }
        }
        return true
    }
}

/// Local multi-account registry (`<DM_SAVE>.users`) and per-account save layout
/// (`save` for slot 1, `save_user2`..`save_user8` for slots 2..8), matching `nxnative`
/// (`dm/host/hle_account_users.c`). Pure: in the logic tests.
enum AccountUsersLogic {
    static let maxUsers = 8
    static let maxNickBytes = 32

    struct Registry: Equatable {
        /// Bitmask of registered slots (bit `i` = slot `i + 1`). Bit 0 (user 1) is always set.
        var mask: UInt8
        /// Optional custom UTF-8 nicknames keyed by 1-based slot (`1...8`).
        var nicknames: [Int: String]

        static let defaultSingle = Registry(mask: 1, nicknames: [:])
    }

    static func isValidNickname(_ nick: String) -> Bool {
        let bytes = Array(nick.utf8)
        guard !bytes.isEmpty, bytes.count <= maxNickBytes else { return false }
        if bytes.first == 0x20 || bytes.last == 0x20 { return false }
        return !bytes.contains { $0 < 0x20 || $0 == 0x7f }
    }

    static func defaultNickname(for slot: Int) -> String {
        slot <= 1 ? "Player" : "Player \(slot)"
    }

    static func displayName(for slot: Int, in registry: Registry) -> String {
        if let custom = registry.nicknames[slot], !custom.isEmpty { return custom }
        return defaultNickname(for: slot)
    }

    static func saveDirName(for slot: Int) -> String {
        (2...maxUsers).contains(slot) ? "save_user\(slot)" : "save"
    }

    static let allSaveDirNames: [String] = ["save"] + (2...maxUsers).map { "save_user\($0)" }

    /// The accounts whose save folder exists (`exists` answers for a folder name of `allSaveDirNames`), ascending.
    static func saveSlots(present exists: (String) -> Bool) -> [Int] {
        (1...maxUsers).filter { exists(saveDirName(for: $0)) }
    }

    /// The accounts the Saves screen lists for one game: the active one first (even without a save: its import stays reachable),
    /// then every other account that has a save, ascending.
    static func savesListSlots(active: Int, withSave: [Int]) -> [Int] {
        let a = (1...maxUsers).contains(active) ? active : 1
        return [a] + withSave.filter { $0 != a && (1...maxUsers).contains($0) }.sorted()
    }

    static func snapshotsFolderName(titleID: String, slot: Int) -> String {
        (2...maxUsers).contains(slot) ? "\(titleID)_user\(slot)" : titleID
    }

    /// The account slot a snapshots folder belongs to (`<TID>` → 1, `<TID>_userN` → N); 1 for any other name.
    static func slot(ofSnapshotsFolder name: String) -> Int {
        guard let r = name.range(of: "_user", options: .backwards), let n = Int(name[r.upperBound...]),
              (2...maxUsers).contains(n) else { return 1 }
        return n
    }

    /// Parses `<DM_SAVE>.users` (`nxnative-users-1` or `nxnative-users-2` + `name <1..8> <utf8>`).
    static func parse(_ text: String) -> Registry? {
        guard !text.isEmpty, !text.utf8.contains(0) else { return nil }
        let lines = text.split(separator: "\n", omittingEmptySubsequences: false).map(String.init)
        guard let rawFirst = lines.first else { return nil }
        let first = rawFirst.hasSuffix("\r") ? String(rawFirst.dropLast()) : rawFirst
        guard !first.isEmpty, first.utf8.count < 256 else { return nil }

        let version: Int
        let rest: Substring
        if first.hasPrefix("nxnative-users-1 ") {
            version = 1
            rest = first.dropFirst("nxnative-users-1 ".count)
        } else if first.hasPrefix("nxnative-users-2 ") {
            version = 2
            rest = first.dropFirst("nxnative-users-2 ".count)
        } else {
            return nil
        }
        let hexTok = rest.trimmingCharacters(in: .whitespaces)
        guard !hexTok.isEmpty, !hexTok.contains(where: \.isWhitespace),
              let maskInt = UInt32(hexTok, radix: 16),
              (maskInt & 1) != 0, maskInt < (1 << maxUsers) else { return nil }
        let mask = UInt8(maskInt)

        var nicks: [Int: String] = [:]
        var seen: UInt8 = 0
        // Reject internal blank lines identically to host `hle_account_users.c::users_parse_buf`;
        // only a trailing newline after the last line is ignored.
        var tail = Array(lines.dropFirst())
        if tail.last == "" { tail.removeLast() }
        for rawLine in tail {
            let line = rawLine.hasSuffix("\r") ? String(rawLine.dropLast()) : rawLine
            guard !line.isEmpty, version >= 2, line.utf8.count < 256 else { return nil }
            guard line.hasPrefix("name ") else { return nil }
            let afterPrefix = String(line.dropFirst(5))
            let chars = Array(afterPrefix)
            guard chars.count >= 3, let slot = Int(String(chars[0])), (1...maxUsers).contains(slot),
                  chars[1] == " " else { return nil }
            let bit: UInt8 = 1 << (slot - 1)
            guard (mask & bit) != 0, (seen & bit) == 0 else { return nil }
            let nick = String(chars.dropFirst(2))
            guard isValidNickname(nick) else { return nil }
            nicks[slot] = nick
            seen |= bit
        }
        return Registry(mask: mask, nicknames: nicks)
    }

    /// Formats the registry identically to `hle_account_users.c::users_persist_locked`.
    static func format(_ registry: Registry) -> String {
        let mask = registry.mask | 1
        let activeNicks: [(Int, String)] = (1...maxUsers).compactMap { slot in
            guard (mask & (1 << (slot - 1))) != 0,
                  let nick = registry.nicknames[slot], isValidNickname(nick) else { return nil }
            return (slot, nick)
        }
        let version = activeNicks.isEmpty ? 1 : 2
        var out = String(format: "nxnative-users-%d %02x\n", version, mask)
        for (slot, nick) in activeNicks {
            out += "name \(slot) \(nick)\n"
        }
        return out
    }

    static func registryURL(gameDir: URL) -> URL {
        gameDir.appendingPathComponent("save.users")
    }

    /// Reads `<gameDir>/save.users`. Returns `.defaultSingle` when absent, `nil` when corrupt/unreadable.
    static func readRegistry(gameDir: URL) -> Registry? {
        let url = registryURL(gameDir: gameDir)
        guard FileManager.default.fileExists(atPath: url.path) else { return .defaultSingle }
        guard let text = try? String(contentsOf: url, encoding: .utf8) else { return nil }
        return parse(text)
    }

    /// Registers `slot` (`1...8`) in `<gameDir>/save.users` and creates `save_user<slot>/` for slots 2..8.
    /// Never overwrites a corrupt `save.users`.
    @discardableResult
    static func registerSlot(_ slot: Int, in gameDir: URL) -> Bool {
        guard (1...maxUsers).contains(slot) else { return false }
        let fm = FileManager.default
        guard var reg = readRegistry(gameDir: gameDir) else { return false }
        let bit: UInt8 = 1 << (slot - 1)
        if (reg.mask & bit) == 0 {
            reg.mask |= bit
            do {
                try fm.createDirectory(at: gameDir, withIntermediateDirectories: true)
                try format(reg).write(to: registryURL(gameDir: gameDir), atomically: true, encoding: .utf8)
            } catch {
                return false
            }
        }
        if slot > 1 {
            try? fm.createDirectory(at: gameDir.appendingPathComponent(saveDirName(for: slot), isDirectory: true),
                                    withIntermediateDirectories: true)
        }
        return true
    }

    /// Sets or clears (`nil` / empty) the custom nickname for `slot` (`1...8`) in `<gameDir>/save.users`.
    /// Registers the slot if needed. Never overwrites a corrupt `save.users`.
    @discardableResult
    static func setNickname(_ nickname: String?, for slot: Int, in gameDir: URL) -> Bool {
        guard (1...maxUsers).contains(slot) else { return false }
        let trimmed = nickname?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if !trimmed.isEmpty, !isValidNickname(trimmed) { return false }
        guard var reg = readRegistry(gameDir: gameDir) else { return false }
        reg.mask |= (1 << (slot - 1))
        if trimmed.isEmpty {
            reg.nicknames.removeValue(forKey: slot)
        } else {
            reg.nicknames[slot] = trimmed
        }
        let fm = FileManager.default
        do {
            try fm.createDirectory(at: gameDir, withIntermediateDirectories: true)
            try format(reg).write(to: registryURL(gameDir: gameDir), atomically: true, encoding: .utf8)
            // only for a slot the registry now names: a folder of an account that was not written would be left behind
            if slot > 1 {
                try? fm.createDirectory(at: gameDir.appendingPathComponent(saveDirName(for: slot), isDirectory: true),
                                        withIntermediateDirectories: true)
            }
            return true
        } catch {
            return false
        }
    }
}

/// Unpacked console dump and Switch 2 KaiDump folder detection (`hc_vfs::dump::is_dump`) and
/// `ibuilder_dump_inspect` output parser. Pure: in the logic tests.
enum DumpFolderLogic {
    /// `.r00`, `.r01`… `.s00`…: the later volumes of a RAR of the older naming (`x.rar` is the first).  Not `.z01`, a split zip's.
    static func isOldRarVolume(_ ext: String) -> Bool {
        let c = Array(ext.lowercased().utf8)
        return c.count == 3 && (UInt8(ascii: "r")...UInt8(ascii: "y")).contains(c[0]) && c[1...].allSatisfy { (UInt8(ascii: "0")...UInt8(ascii: "9")).contains($0) }
    }

    struct DumpInfo: Equatable {
        let titleId: String
        let updates: [UInt32]
        let dlcCount: Int
        let isKaiDump: Bool
    }

    private static func hasCode(_ dir: URL) -> Bool {
        var isDir: ObjCBool = false
        let npdm = dir.appendingPathComponent("exefs").appendingPathComponent("main.npdm")
        return FileManager.default.fileExists(atPath: npdm.path, isDirectory: &isDir) && !isDir.boolValue
    }

    private static func hasRomfs(_ dir: URL) -> Bool {
        var isDir: ObjCBool = false
        let romfs = dir.appendingPathComponent("romfs")
        return FileManager.default.fileExists(atPath: romfs.path, isDirectory: &isDir) && isDir.boolValue
    }

    private static func isVersion(_ dir: URL) -> Bool {
        hasCode(dir) && hasRomfs(dir)
    }

    private static func updateDirs(_ folder: URL) -> [URL] {
        let fm = FileManager.default
        let u = folder.appendingPathComponent("updates")
        guard let entries = try? fm.contentsOfDirectory(at: u, includingPropertiesForKeys: [.isDirectoryKey], options: [.skipsHiddenFiles]) else {
            return []
        }
        return entries.filter { entry in
            let isDir = (try? entry.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true
            let name = entry.lastPathComponent
            return isDir && !name.isEmpty && name.allSatisfy({ $0.isASCII && $0.isNumber }) && UInt32(name) != nil
        }
    }

    /// The `ACI0` program id of a `main.npdm`, as `hc_vfs::dump::parse_npdm_program_id`: nil when it is not an NPDM
    /// (magic `META`, header 0x80 bytes) or its ACI0 section (offset/size at 0x70/0x74, >= 0x18 bytes) is out of range.
    static func npdmProgramId(_ data: Data) -> UInt64? {
        let b = [UInt8](data)
        guard b.count >= 0x80, b[0] == 0x4D, b[1] == 0x45, b[2] == 0x54, b[3] == 0x41 else { return nil }
        func le32(_ o: Int) -> Int { Int(b[o]) | Int(b[o + 1]) << 8 | Int(b[o + 2]) << 16 | Int(b[o + 3]) << 24 }
        let off = le32(0x70), size = le32(0x74)
        let (end, overflow) = off.addingReportingOverflow(size)
        guard !overflow, off >= 0x80, size >= 0x18, end <= b.count,
              b[off] == 0x41, b[off + 1] == 0x43, b[off + 2] == 0x49, b[off + 3] == 0x30 else { return nil }
        return (0..<8).reduce(UInt64(0)) { $0 | UInt64(b[off + 0x10 + $1]) << (8 * UInt64($1)) }
    }

    private static func programId(_ dir: URL) -> UInt64? {
        let npdm = dir.appendingPathComponent("exefs").appendingPathComponent("main.npdm")
        return (try? Data(contentsOf: npdm, options: .mappedIfSafe)).flatMap(npdmProgramId)
    }

    /// A Switch 2 Edition KaiDump as the engine takes it (`hc_vfs::dump::discover_kaidump_programs`): `game_switch1/` and
    /// `game_switch2/` both whole versions, with readable `main.npdm` whose program index is 0 for the first and not 0 for the second.
    static func isKaiDump(_ folder: URL) -> Bool {
        let s1 = folder.appendingPathComponent("game_switch1")
        let s2 = folder.appendingPathComponent("game_switch2")
        guard isVersion(s1), isVersion(s2), let id1 = programId(s1), let id2 = programId(s2) else { return false }
        return id1 & 0xFFF == 0 && id2 & 0xFFF != 0
    }

    /// Mirrors `hc_vfs::dump::is_dump`: true for `base/` + romfs, flat `exefs/`+`romfs/`,
    /// `updates/<ver>/` with code+romfs, or Switch 2 KaiDump (`game_switch1/` + `game_switch2/`, valid `main.npdm`).
    static func isDumpFolder(_ folder: URL) -> Bool {
        var isDir: ObjCBool = false
        guard FileManager.default.fileExists(atPath: folder.path, isDirectory: &isDir), isDir.boolValue else {
            return false
        }
        if isKaiDump(folder) { return true }
        let ups = updateDirs(folder)
        let baseDir = folder.appendingPathComponent("base")
        if hasCode(baseDir) {
            return hasRomfs(baseDir) || ups.contains(where: hasRomfs)
        }
        if isVersion(folder) { return true }
        return ups.contains(where: isVersion)
    }

    /// Parses the `key=value\n` output of `ibuilder_dump_inspect`.
    static func parseInspectOutput(_ text: String) -> DumpInfo? {
        var map: [String: String] = [:]
        for line in text.split(separator: "\n") {
            let parts = line.split(separator: "=", maxSplits: 1)
            if parts.count == 2 {
                map[String(parts[0]).trimmingCharacters(in: .whitespaces)] =
                    String(parts[1]).trimmingCharacters(in: .whitespacesAndNewlines)
            }
        }
        guard let tid = map["title_id"], tid.count == 16, tid.allSatisfy(\.isHexDigit) else { return nil }
        let updates = (map["updates"] ?? "")
            .split(separator: ",")
            .compactMap { UInt32($0.trimmingCharacters(in: .whitespaces)) }
        let dlcCount = Int(map["dlc_count"] ?? "0") ?? 0
        let isKaiDump = map["kaidump"] == "1"
        return DumpInfo(titleId: tid.uppercased(), updates: updates, dlcCount: dlcCount, isKaiDump: isKaiDump)
    }
}
