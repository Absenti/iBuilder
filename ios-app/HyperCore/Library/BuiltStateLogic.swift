import Foundation

/// Why the library shows a game folder as built, « à construire » or not at all, in words for the journal.  Pure: in the logic tests.
///
/// WHY.  Ocarina of Time (2026-12-07), built and played, came back under « Prêts à construire », named « 0400486024DEC000 », and the log could not say whether its kept
/// build (`slots/<ID>`) was missing, incomplete or judged stale.  `LibraryStore.scanGamesOffMain` and `Shelf.items` now write that reason once per change
/// (`[app] bibliothèque : …` in the chain log).  The air report of that session read no `name.txt` in `games/0400486024DEC000/` while the build had written one:
/// the folder had been deleted (« Supprimer » takes `games/<ID>`, the file and the slot, not the shader pack) and made again by the shader preparation still queued
/// for it (`prepare.tsv`): a folder that holds only that state is the leftover of a deleted game, not a game.
enum BuiltStateLogic {
    /// What the shader preparation writes in `games/<ID>/` (ibuilder-pipeline prepare.rs: the state, the pack sidecar, the done markers).
    static let preparationFiles: Set<String> = ["prepare.tsv", "prepare.pack", "prepare.done", "prepare.start.done"]

    /// Runtime capture / cache folders or per-game settings written under `games/<ID>/` without a ROM or build
    /// (e.g. a sibling program's `vk_capture/`, or `settings.tsv` written before building without `prod.keys`, C2-K.4).
    static let runtimeSidecarFiles: Set<String> = [
        "vk_capture", "gl_capture", "glslc_capture", "learned_shaders",
        "pso_archive", "pso", "pso_user.tsv", "temp",
        "jit",          // a sibling program's nn::jit image, put there by hand (`010049900F546001/jit`)
        "settings.tsv", // settings saved before any build; alone it is not a standalone game card (C2-K.4)
    ]

    /// The entries of a game folder (`games/<ID>/`, hidden ones included) are only shader-preparation state or runtime capture/cache sidecars
    /// (leftover of a deleted game or a sibling sub-program like `010049900F546002/vk_capture`): not a game to build.
    static func isPreparationLeftover(_ names: [String]) -> Bool {
        let seen = names.filter { $0 != ".DS_Store" }
        return !seen.isEmpty && seen.allSatisfy { preparationFiles.contains($0) || runtimeSidecarFiles.contains($0) }
    }

    /// The kept build of a game, as `BuildSlots.hasSlot` sees it.
    enum SlotState: Equatable {
        case whole
        case absent
        /// the folder is there but `COMPLETE` or a required item is not
        case incomplete(complete: Bool, missing: [String])
    }

    static func slotText(_ id: String, _ s: SlotState) -> String {
        switch s {
        case .whole: return "emplacement slots/\(id) entier"
        case .absent: return "pas d'emplacement slots/\(id)"
        case .incomplete(let complete, let missing):
            var parts: [String] = []
            if !complete { parts.append("sans COMPLETE") }
            if !missing.isEmpty { parts.append("il manque " + missing.joined(separator: ", ")) }
            return "emplacement slots/\(id) incomplet (" + parts.joined(separator: " ; ") + ")"
        }
    }

    /// Why the game folder `id` is not built: it is not the game whose build is in Documents (or that build is not whole), and its slot is not whole.
    /// `owner`: the game Documents holds (`profile.tsv`), `activeWhole`: that build is finished and whole; `entries`: the folder's own files, to tell a game from a leftover.
    static func notBuiltReason(id: String, owner: String?, activeWhole: Bool, slot: SlotState, entries: [String]) -> String {
        let up = id.uppercased()
        var parts: [String] = []
        if owner?.uppercased() == up {
            parts.append(activeWhole ? "jeu actif" : "ses fichiers dans Documents ne sont pas entiers (build en cours, en pause, tué, ou activation à moitié faite)")
        } else {
            parts.append("pas le jeu de Documents (\(owner.map { "c'est \($0)" } ?? "aucun"))")
        }
        parts.append(slotText(up, slot))
        let shown = entries.filter { $0 != ".DS_Store" }.sorted()
        let identity = shown.contains("name.txt") || shown.contains("source.txt") || shown.contains("game.tsv")
        var folder = "dossier games/\(id) : " + (shown.isEmpty ? "vide" : shown.prefix(8).joined(separator: ", ") + (shown.count > 8 ? ", …" : ""))
        if !identity { folder += " (ni name.txt ni source.txt : dossier refait après une suppression ?)" }
        parts.append(folder)
        return parts.joined(separator: " ; ")
    }

    /// The journal line for a game classified « à construire » although something says it was built.
    static func line(id: String, verdict: String, reason: String) -> String {
        "bibliothèque : \(id.uppercased()) \(verdict) : \(reason)"
    }

    /// Once per change: a library refresh (every slot change, every return to the app) must not write the same line again.
    final class Memo: @unchecked Sendable {
        private let lock = NSLock()
        private var last: [String: String] = [:]

        /// True when `reason` is new for `key` (then remembered); nil forgets it, so that the same reason after a good state is said again.
        func changed(_ key: String, _ reason: String?) -> Bool {
            lock.lock(); defer { lock.unlock() }
            let k = key.uppercased()
            guard let reason else { last[k] = nil; return false }
            if last[k] == reason { return false }
            last[k] = reason
            return true
        }
    }
}
