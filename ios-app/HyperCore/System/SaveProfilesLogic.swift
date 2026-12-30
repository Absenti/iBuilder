import Foundation

/// Several save profiles per game (one save slot games: Animal Crossing, Pokémon...), built on the save vault, not beside it: a profile is a
/// snapshot of origin `profil`, pinned, named by the profile. The live `save/` is the active profile's; switching keeps the live save as a new
/// snapshot of the active profile, then restores the newest snapshot of the other one (`Saves.restore`, which keeps its own copy first).
/// An older snapshot of a profile, once a newer one exists, goes back to the ordinary retention (origin `auto`, unpinned). Pure: in the logic tests.
enum SaveProfilesLogic {
    static let origin = "profil"

    struct Item: Equatable {
        let folder: String
        let date: Date
        let origin: String
        let label: String?
        let pinned: Bool
    }

    struct Profile: Equatable, Identifiable {
        let name: String
        /// the snapshot holding the profile's latest state
        let folder: String
        let date: Date
        var id: String { name }
    }

    /// A profile's name: trimmed, at most 40 characters, nil when empty.
    static func clean(_ name: String) -> String? {
        let t = name.trimmingCharacters(in: .whitespacesAndNewlines)
        return t.isEmpty ? nil : String(t.prefix(40))
    }

    /// The profiles, by name (case-insensitive), each with its newest snapshot; sorted by name.
    static func profiles(_ items: [Item]) -> [Profile] {
        var newest: [String: Item] = [:]
        for i in items where i.origin == origin {
            guard let name = i.label.flatMap(clean) else { continue }
            let k = name.lowercased()
            if let cur = newest[k], cur.date >= i.date { continue }
            newest[k] = i
        }
        return newest.values
            .map { Profile(name: clean($0.label ?? "") ?? "", folder: $0.folder, date: $0.date) }
            .sorted { $0.name.localizedCaseInsensitiveCompare($1.name) == .orderedAscending }
    }

    /// The snapshots of the profile `name` that are no longer its latest state: they go back to the ordinary retention.
    /// `keeping`: the copy just made, which is the profile's state whatever the dates say (a state kept while the device's date was ahead is dated after it).
    static func superseded(_ items: [Item], name: String, keeping: String? = nil) -> [String] {
        guard let key = clean(name)?.lowercased() else { return [] }
        let mine = items.filter { $0.origin == origin && $0.label.flatMap(clean)?.lowercased() == key }
        if let keeping, mine.contains(where: { $0.folder == keeping }) { return mine.filter { $0.folder != keeping }.map(\.folder) }
        guard let latest = mine.max(by: { $0.date < $1.date }) else { return [] }
        return mine.filter { $0.folder != latest.folder }.map(\.folder)
    }

    /// The active profile still exists (it was not deleted from the timeline): otherwise there is none.
    static func active(_ stored: String?, among profiles: [Profile]) -> String? {
        guard let s = stored.flatMap(clean) else { return nil }
        return profiles.first { $0.name.caseInsensitiveCompare(s) == .orderedSame }?.name
    }

    /// The profile a copy holds, nil for an ordinary copy: deleting that copy deletes the profile (its older states are ordinary copies again).
    static func held(origin: String, label: String?) -> String? { origin == self.origin ? label.flatMap(clean) : nil }

    /// Why a copy was made, on its row (`originLabel`: the origin's own word); a profile's says which one.
    static func rowText(_ originLabel: String, profile: String?) -> String {
        profile.map { String(localized: "profil « \($0) »") } ?? originLabel
    }

    /// The question before a copy is deleted: a profile's is named, and said to take the profile with it.
    static func deleteQuestion(profile: String?, date: String) -> (title: String, message: String) {
        guard let profile else {
            return (String(localized: "Supprimer cette copie ?"),
                    String(localized: "La copie du \(date) sera supprimée. Les contenus qu'elle partage avec d'autres copies restent. Cela ne peut pas être annulé."))
        }
        return (String(localized: "Supprimer le profil « \(profile) » ?"),
                String(localized: "La copie du \(date) est ce profil : sans elle, il disparaît de la liste des profils. La sauvegarde actuelle du jeu ne change pas. Cela ne peut pas être annulé."))
    }

    /// Whether `name` can be created: not empty and not the name of another profile than `except` (the one being re-saved).
    static func canCreate(_ name: String, among profiles: [Profile]) -> Bool {
        guard let n = clean(name) else { return false }
        return !profiles.contains { $0.name.caseInsensitiveCompare(n) == .orderedSame }
    }
}
