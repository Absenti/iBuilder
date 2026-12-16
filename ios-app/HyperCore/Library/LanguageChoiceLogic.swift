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

/// « HDR » (a game's settings): the engine's `DM_HDR` (nvn_mtl.m HDR output, docs/env_switches.tsv), read at every present by the host's iPhone front end
/// (front_ios.m `front_layer_hdr`).  settings.tsv's `DM_HDR` row reaches the engine through `apply_game_settings` (a switch the game's launcher.json offers:
/// the engine catalogue's row is `always`).
///
/// WHY.  The host the app ships has had HDR output since 0.2.0 (an RGBA16Float extended-range layer on a screen with EDR headroom), but nothing in the app
/// turned it on: every game ran SDR.
enum GameHDRLogic {
    static let key = "DM_HDR"
    /// `0` Off (the engine's default) · `1` the BT.2446 inverse tone map: an SDR game shown brighter on an HDR screen · `2` the game's own HDR: vi reports
    /// an HDR screen, so a game that renders HDR itself (Switch 2: Ocarina of Time, Mario Kart World) writes it; a game that never asks gets `1`'s picture
    static let off = "0", toneMap = "1", game = "2"

    /// The modes the game offers: Off and the tone map always, « du jeu » when the game's launcher.json row lists `2` (main or an NRO imports
    /// `nn::vi::QueryDisplayHdrStatus`; before the first build there is no launcher.json and so no `2`).
    static func modes(launcherJSON data: Data?) -> [String] {
        var out = [off, toneMap]
        if let data,
           let doc = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
           let settings = doc["settings"] as? [[String: Any]],
           let r = settings.first(where: { ($0["env"] as? String) == key }),
           let options = r["options"] as? [[Any]],
           options.contains(where: { ($0.first as? String) == game }) {
            out.append(game)
        }
        return out
    }

    /// The mode the game starts with: the player's when the game offers it, else Off.
    static func effective(chosen: String?, modes: [String]) -> String {
        if let c = chosen, modes.contains(c) { return c }
        return off
    }

    /// Whether the screen can show more than SDR white (`UIScreen.potentialEDRHeadroom`): 1.0 on an LCD iPhone, where the engine keeps the SDR present anyway.
    static func screenSupportsHDR(potentialHeadroom: Double) -> Bool { potentialHeadroom > 1.0 }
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
