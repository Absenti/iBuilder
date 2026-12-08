import Foundation

/// Pure logic for `Documents/games/<id>/dlc.list`: distinguishes newly arrived DLCs
/// (from a NAS/LAN/folder source or copied into `games/`) from DLCs the player manually
/// removed in `DLCSheet`, while staying backwards-compatible with legacy `dlc.list` files
/// (`# empty` written without `# format=2`).
enum DLCListLogic {
    static let formatHeader = "# format=2"
    static let removedPrefix = "# removed:"

    struct DiscoveredFile: Hashable {
        let storedPath: String
        let modifiedAt: Date?
    }

    struct ParsedList: Equatable {
        var active: [String]
        var removed: [String]
        var isTrackedFormat: Bool
    }

    /// Normalizes a stored path for duplicate and removal matching.
    /// Files inside `games/` or `imports/` match case-insensitively on filename so an absolute path
    /// from a previous install container and a relative `games/foo.nsp` agree.
    static func matchKey(_ storedPath: String) -> String {
        let trimmed = storedPath.trimmingCharacters(in: .whitespacesAndNewlines)
        let norm = trimmed.replacingOccurrences(of: "\\", with: "/")
        let lower = norm.lowercased()
        if lower.hasPrefix("games/") || lower.hasPrefix("imports/")
            || lower.contains("/documents/games/") || lower.contains("/documents/imports/") {
            return (norm as NSString).lastPathComponent.lowercased()
        }
        return lower
    }

    static func parse(_ text: String) -> ParsedList {
        var active: [String] = []
        var removed: [String] = []
        var isTracked = false
        for raw in text.split(whereSeparator: \.isNewline) {
            let line = raw.trimmingCharacters(in: .whitespaces)
            guard !line.isEmpty else { continue }
            if line == formatHeader {
                isTracked = true
                continue
            }
            if line.hasPrefix(removedPrefix) {
                isTracked = true
                let path = line.dropFirst(removedPrefix.count).trimmingCharacters(in: .whitespaces)
                if !path.isEmpty { removed.append(path) }
                continue
            }
            if line.hasPrefix("#") { continue }
            active.append(line)
        }
        return ParsedList(active: active, removed: removed, isTrackedFormat: isTracked)
    }

    static func serialize(active: [String], removed: [String]) -> String {
        var lines: [String] = [formatHeader]
        if active.isEmpty {
            lines.append("# empty")
        } else {
            lines.append(contentsOf: active)
        }
        var seenRemoved = Set<String>()
        for r in removed {
            let k = matchKey(r)
            if seenRemoved.insert(k).inserted {
                lines.append("\(removedPrefix) \(r)")
            }
        }
        return lines.joined(separator: "\n") + "\n"
    }

    /// Resolves the effective DLC stored paths for a game:
    /// - No `dlc.list` (`listText == nil`): every discovered DLC in `games/` / `imports/`.
    /// - Tracked `dlc.list` (`# format=2` or `# removed:`): `active` plus any discovered DLC
    ///   not in `removed` (a new DLC arriving later is included even when `dlc.list` is `# empty`,
    ///   while any DLC manually removed by the player stays excluded).
    /// - Legacy `dlc.list` (written before `# format=2`): `active` plus any discovered DLC whose
    ///   modification date is strictly newer than `listModifiedAt` (arrived after the player edited
    ///   the legacy list); older unlisted files stay excluded so an app update never resurrects them.
    static func effectiveStored(
        listText: String?,
        listModifiedAt: Date?,
        discovered: [DiscoveredFile]
    ) -> [String] {
        guard let listText else {
            return discovered.map(\.storedPath)
        }
        let parsed = parse(listText)
        var out = parsed.active
        var seenActive = Set(out.map(matchKey))
        let removedKeys = Set(parsed.removed.map(matchKey))

        for file in discovered {
            let key = matchKey(file.storedPath)
            guard !seenActive.contains(key), !removedKeys.contains(key) else { continue }
            if !parsed.isTrackedFormat {
                guard let listMod = listModifiedAt, let fileMod = file.modifiedAt, fileMod > listMod else {
                    continue
                }
            }
            seenActive.insert(key)
            out.append(file.storedPath)
        }
        return out
    }

    /// Preserves legacy exclusions when upgrading an older `dlc.list` (without `# format=2`) to `# format=2`:
    /// discovered files already present at or before `listModifiedAt` and not in `active` become `# removed:`.
    private static func upgradeLegacyRemoved(
        parsed: ParsedList,
        listModifiedAt: Date?,
        discovered: [DiscoveredFile],
        excludingKey: String? = nil
    ) -> [String] {
        guard !parsed.isTrackedFormat else { return parsed.removed }
        let activeKeys = Set(parsed.active.map(matchKey))
        var removed = parsed.removed
        var removedKeys = Set(removed.map(matchKey))
        for file in discovered {
            let key = matchKey(file.storedPath)
            if let excludingKey, key == excludingKey { continue }
            guard !activeKeys.contains(key), !removedKeys.contains(key) else { continue }
            if let listMod = listModifiedAt, let fileMod = file.modifiedAt, fileMod > listMod {
                continue
            }
            removedKeys.insert(key)
            removed.append(file.storedPath)
        }
        return removed
    }

    /// Explicit user action (`DLCSheet` attach/import, « Ajouter mise à jour ou DLC… », or checked in the NAS picker):
    /// adds `storedPath` to active and clears any prior `# removed:` entry for it.
    static func adding(
        _ storedPath: String,
        to listText: String?,
        listModifiedAt: Date?,
        discovered: [DiscoveredFile]
    ) -> String {
        let targetKey = matchKey(storedPath)
        var active = effectiveStored(listText: listText, listModifiedAt: listModifiedAt, discovered: discovered)
        var removed = listText.map {
            upgradeLegacyRemoved(parsed: parse($0), listModifiedAt: listModifiedAt, discovered: discovered, excludingKey: targetKey)
        } ?? []
        removed.removeAll { matchKey($0) == targetKey }
        if !active.contains(where: { matchKey($0) == targetKey }) {
            active.append(storedPath)
        }
        return serialize(active: active, removed: removed)
    }

    /// Automatic arrival from a source (NAS/LAN/folder download when not an explicit re-enable choice):
    /// adds `storedPath` ONLY if the player has not manually removed it. Returns `nil` when ignored.
    static func addingFromSource(
        _ storedPath: String,
        to listText: String?,
        listModifiedAt: Date?,
        discovered: [DiscoveredFile]
    ) -> String? {
        let targetKey = matchKey(storedPath)
        let removed: [String]
        if let listText {
            let parsed = parse(listText)
            if parsed.removed.contains(where: { matchKey($0) == targetKey }) {
                return nil
            }
            removed = upgradeLegacyRemoved(parsed: parsed, listModifiedAt: listModifiedAt, discovered: discovered, excludingKey: targetKey)
        } else {
            removed = []
        }
        var active = effectiveStored(listText: listText, listModifiedAt: listModifiedAt, discovered: discovered)
        if !active.contains(where: { matchKey($0) == targetKey }) {
            active.append(storedPath)
        }
        return serialize(active: active, removed: removed)
    }

    /// Manual removal by the player in `DLCSheet`: removes `storedPath` from active and records it under `# removed:`
    /// so auto-discovery and automatic source arrivals do not re-enable it.
    static func removing(
        _ storedPath: String,
        from listText: String?,
        listModifiedAt: Date?,
        discovered: [DiscoveredFile]
    ) -> String {
        let targetKey = matchKey(storedPath)
        let active = effectiveStored(listText: listText, listModifiedAt: listModifiedAt, discovered: discovered)
            .filter { matchKey($0) != targetKey }
        var removed = listText.map {
            upgradeLegacyRemoved(parsed: parse($0), listModifiedAt: listModifiedAt, discovered: discovered)
        } ?? []
        if !removed.contains(where: { matchKey($0) == targetKey }) {
            removed.append(storedPath)
        }
        return serialize(active: active, removed: removed)
    }
}
