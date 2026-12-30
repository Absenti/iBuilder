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

    /// What the app writes in `games/<ID>/` when the player adds something to a game that is not built yet: a cover, its DLC list, mods, buttons, options, the guide, account names.
    static let companionFiles: Set<String> = [
        "cover.jpg", "dlc.list", "aoc", ".aoc-user", "mods", "mods.tsv", "mods-conflicts.tsv", "touch_layout.json", "controller_map.json", "hyperflags.tsv", "guide", "save.users",
    ]

    /// The folder holds only that (or nothing any more): it goes with a game the library shows for another reason (its file, or its line in a source), and is no game to build of its own.
    static func holdsOnlyCompanions(_ names: [String]) -> Bool {
        names.allSatisfy { $0 == ".DS_Store" || companionFiles.contains($0) || preparationFiles.contains($0) || runtimeSidecarFiles.contains($0) }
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

    /// The framework stamp says `signature=adhoc-relaxed:jit` (signed ad hoc while JIT was active) and nothing relaxes the signature in this launch
    /// (`gameapp_relaxed_signing_env()`: « jit », « trollstore », « mac », or empty).  Named TrollStore or a Mac, the JIT cannot be told: the boot decides.
    static func refusedWithoutJIT(stamp: String?, relaxedEnv: String) -> Bool {
        guard relaxedEnv.isEmpty else { return false }
        return (stamp ?? "").split(whereSeparator: \.isNewline).contains { line in
            line.trimmingCharacters(in: .whitespaces) == "signature=adhoc-relaxed:jit"
        }
    }

    /// The journal line for a game classified « à construire » although something says it was built.
    static func line(id: String, verdict: String, reason: String) -> String {
        "bibliothèque : \(id.uppercased()) \(verdict) : \(reason)"
    }

    /// Extracts the first bracketed Switch TitleID (`[0100…]` or `[0400…]`, 16 hex digits), lowercased.
    static func bracketedTitleID(_ name: String) -> String? {
        let bytes = Array(name.utf8)
        var i = 0
        while i + 17 < bytes.count {
            guard bytes[i] == 0x5B /* '[' */ else { i += 1; continue }
            if bytes[i + 17] == 0x5D /* ']' */ {
                let slice = bytes[(i + 1)..<(i + 17)]
                if slice.allSatisfy({ ($0 >= 48 && $0 <= 57) || ($0 >= 65 && $0 <= 70) || ($0 >= 97 && $0 <= 102) }),
                   let id = String(bytes: slice, encoding: .ascii)?.lowercased(),
                   id.hasPrefix("0100") || id.hasPrefix("0400") {
                    return id
                }
            }
            i += 1
        }
        return nil
    }

    /// Returns add-on names recorded by the previous build (`update.used`, `dlc.used`) that would be missing in the next build.
    /// Does not alert for `usedUpdateFile` when a separate update is selected, when it names the base container itself (SuperXCI / SuperNSP),
    /// or when the base container already embeds a patch version `>= usedUpdateVersion`.
    /// DLC comparison matches bracketed TitleIDs (`[0100…]` or `[0400…]`, 16 hex digits, case-insensitive) first when both names carry one,
    /// and otherwise falls back to case-insensitive filename comparison, ignoring empty entries.
    /// A DLC the player took out (`removedDLCNames`, « Retirer ») is not missing.
    static func missingUsedAddOns(
        usedUpdateFile: String?,
        usedUpdateVersion: UInt32,
        hasSeparateUpdate: Bool,
        baseContainerName: String?,
        baseContainerVersion: UInt32?,
        usedDLCNames: [String],
        availableDLCNames: [String],
        embeddedDLCNames: [String] = [],
        removedDLCNames: [String] = []
    ) -> [String] {
        var missing: [String] = []
        var seen = Set<String>()
        func add(_ name: String) {
            let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !trimmed.isEmpty else { return }
            let key = trimmed.lowercased()
            if seen.insert(key).inserted { missing.append(trimmed) }
        }
        if let usedUpd = usedUpdateFile?.trimmingCharacters(in: .whitespacesAndNewlines), !usedUpd.isEmpty, !hasSeparateUpdate {
            let sameContainer = baseContainerName.map { $0.caseInsensitiveCompare(usedUpd) == .orderedSame } ?? false
            let coveredByBase: Bool = {
                guard let baseVer = baseContainerVersion, baseVer > 0 else { return sameContainer }
                if usedUpdateVersion == 0 { return sameContainer }
                return baseVer >= usedUpdateVersion
            }()
            if !coveredByBase {
                add(usedUpd)
            }
        }
        let allAvailable = (availableDLCNames + embeddedDLCNames)
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty }
        let available = Set(allAvailable.map { $0.lowercased() })
        let availableIDs = Set(allAvailable.compactMap(bracketedTitleID))
        let removed = Set(removedDLCNames.map { $0.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() })
        for dlc in usedDLCNames {
            let trimmed = dlc.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !trimmed.isEmpty else { continue }
            if let tid = bracketedTitleID(trimmed), availableIDs.contains(tid) {
                continue
            }
            if !available.contains(trimmed.lowercased()), !removed.contains(trimmed.lowercased()) {
                add(trimmed)
            }
        }
        return missing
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

/// Optional `dm/games/apple9.txt` table listing games that require Apple9 (A17 Pro / M3) or newer for full geometry. Pure: in the logic tests.
enum Apple9TableLogic {
    private static func isTitleID(_ s: String) -> Bool {
        s.utf8.count == 16 && s.utf8.allSatisfy { ($0 >= 48 && $0 <= 57) || ($0 >= 65 && $0 <= 70) || ($0 >= 97 && $0 <= 102) }
    }

    /// Parses one 16-hex TitleID per line; `#` comments (full-line or inline), whitespace, and empty lines are tolerated.
    static func parse(_ text: String) -> Set<String> {
        var ids = Set<String>()
        for raw in text.split(whereSeparator: \.isNewline) {
            let body = raw.split(separator: "#", maxSplits: 1, omittingEmptySubsequences: false).first ?? ""
            let token = body.trimmingCharacters(in: .whitespaces).uppercased()
            if isTitleID(token) { ids.insert(token) }
        }
        return ids
    }

    /// Loads `dm/games/apple9.txt` from `bundleURL`; missing or unreadable file yields an empty set.
    static func load(bundleURL: URL) -> Set<String> {
        let url = bundleURL.appendingPathComponent("dm/games/apple9.txt")
        guard let text = try? String(contentsOf: url, encoding: .utf8) else { return [] }
        return parse(text)
    }

    /// True only when the device is known to be older than Apple9 (`supportsApple9 == false`) and the game is listed.
    static func needsNotice(titleID: String, table: Set<String>, supportsApple9: Bool?) -> Bool {
        supportsApple9 == false && table.contains(titleID.trimmingCharacters(in: .whitespacesAndNewlines).uppercased())
    }
}
