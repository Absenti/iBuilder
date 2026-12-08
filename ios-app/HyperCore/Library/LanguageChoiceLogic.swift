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

enum AppLanguageLogic {
    /// The languages the app ships (`Localization/<code>.lproj`), in the picker's order.
    static let codes = ["fr", "en", "es", "zh-Hans"]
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
            let base = p.split(separator: "-").first.map(String.init) ?? p
            if base != "zh", codes.contains(base) { return base }
        }
        return "en"
    }

    /// A shipped language written in itself: « Français », « English », « Español », « 简体中文 ».
    static func ownName(_ code: String) -> String {
        let n = Locale(identifier: code).localizedString(forIdentifier: code) ?? code
        return n.prefix(1).uppercased() + n.dropFirst()
    }
}
