import Foundation

/// « Lancer au démarrage de l'app »: the one game the app starts by itself when it opens (the game sheet's row, `GameSettingsCard`).
/// One title at most, kept in `gameapp.settings.tsv`: turning it on for a game turns it off for the one that had it.
/// `RootView.autoLaunchIfWanted` reads it once per app open, after the library is loaded and the relaunch marker had its turn.
enum AutoLaunch {
    static let key = "auto_launch_title"

    /// The title to start, or nil when no game has the row on.
    static var titleID: String? {
        let v = (AppSettings.string(key) ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        return v.isEmpty ? nil : v
    }

    static func isOn(_ id: String) -> Bool {
        guard !id.isEmpty, let t = titleID else { return false }
        return t.caseInsensitiveCompare(id) == .orderedSame
    }

    static func set(_ id: String, on: Bool) {
        guard !id.isEmpty else { return }
        if on {
            AppSettings.set(key, string: id.uppercased())
        } else if isOn(id) {
            AppSettings.set(key, string: "")
        }
    }
}
