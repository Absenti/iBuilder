import Foundation

/// « Jouer » with the config of the game being played.  `gameapp.config` is written by a BUILD and kept: a later tap on « Jouer » boots with it, after an app update, an
/// engine switch (Réglages › Avancé › Moteur) or for a game kept in its slot that another build has since replaced in Documents.  The boot decides with what the config says
/// of the app (`app_build`, `framework_id`, `shader_chain`: is the framework this app's, or one of a previous engine?) and where the game's shader pack is
/// (`shader_packs`, the cache profile of the game's flags).  Left as the last build wrote them, a game of a previous engine was taken for this app's own (no interface check,
/// the engine marker blamed on the active engine) and a game of another cache profile was looked for in the last build's folder (review of 16f4fa1, bugs 1a and 1b).
/// So the boot's config is brought to this app and this game first; every other line (the containers, the content) stays as the build wrote it.
enum PlayConfigLogic {
    /// The keys `values` set in `text`: a line `key=…` is replaced where it is (its first one; a repeat of the key goes), a missing key is added at the end.
    /// `nil` when nothing changes.
    static func updated(_ text: String, values: [(key: String, value: String)]) -> String? {
        var lines = text.split(separator: "\n", omittingEmptySubsequences: false).map(String.init)
        let endsWithNewline = text.hasSuffix("\n")
        if endsWithNewline { lines.removeLast() }
        var changed = false
        for (key, value) in values {
            let wanted = "\(key)=\(value)"
            let at = lines.indices.filter { keyOf(lines[$0]) == key }
            if let first = at.first {
                if lines[first] != wanted { lines[first] = wanted; changed = true }
                for i in at.dropFirst().reversed() { lines.remove(at: i); changed = true }
            } else {
                lines.append(wanted)
                changed = true
            }
        }
        guard changed else { return nil }
        return lines.joined(separator: "\n") + "\n"
    }

    /// The key of a config line (`key=value`, spaces around the key ignored), `nil` for a comment or a line with no key.
    static func keyOf(_ line: String) -> String? {
        guard !line.hasPrefix("#"), let eq = line.firstIndex(of: "="), eq != line.startIndex else { return nil }
        return line[..<eq].trimmingCharacters(in: .whitespaces)
    }

    /// What a boot of this app needs the config to say: the app's identity and shader chain, and the game's pack folder (`packs`: `nil` keeps the config's).
    static func playValues(appBuild: String, frameworkId: String, shaderChain: String, packs: String?) -> [(key: String, value: String)] {
        var v: [(key: String, value: String)] = [("app_build", appBuild), ("framework_id", frameworkId), ("shader_chain", shaderChain)]
        if let packs { v.append(("shader_packs", packs)) }
        return v
    }
}
