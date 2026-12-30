import Foundation

/// The rows of a game's settings.tsv a profile covers (`GameSettingsFile.allExplicitRows`; pure: in the logic tests).
enum ExplicitRowsLogic {
    /// `legacyKeys`: current name → older name.  A row is brought to its current name BEFORE the kept keys are left out: « Standard » took `DM_USER` for a
    /// profile's row and put the game back on account 1.
    static func rows(_ rows: [(String, String)], legacyKeys: [String: String], kept: [String]) -> [String: String] {
        var out: [String: String] = [:]
        for (k, v) in rows where k != "DM_PRESET" && k != "PRESET" {
            let canonical = legacyKeys.first(where: { $0.value == k })?.key ?? k
            if !kept.contains(canonical), !kept.contains(k), out[canonical] == nil { out[canonical] = v }
        }
        return out
    }
}

/// Which row of settings.tsv a key is read from (pure).
enum SettingsRowLogic {
    /// The core and `Saves.activeUser` take the first row of the file, whichever of a key's two names it has (`older`); for the account (`user`), the
    /// first that names one of the eight slots. A newer name below an older one must not be what the card shows.
    static func value(_ rows: [(String, String)], key: String, older: String?) -> String? {
        rows.first { name, v in
            (name == key || name == older) && (key != "user" || (v.count == 1 && ("1"..."8").contains(v)))
        }?.1
    }
}
