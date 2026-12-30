import Foundation

/// « Mises à jour et DLC »: which updates and DLCs of the sources can be offered for a game, and which are checked when the sheet opens.  Before,
/// downloading a base game queued every one of them, and one that failed or was not wanted was never offered again.  Defaults: the newest update
/// only (when every update's version can be read and one is the highest; otherwise all of them, rather than guess), every DLC.  Pure: in the
/// Swift gate (`scripts/gate-swift-tests.sh`).
enum CompanionChoiceLogic {
    /// A file a source lists (`RemoteFile`, without the store).
    struct Candidate: Equatable {
        let id: String
        let sourceId: String
        /// the name it gets in games/ (the version and the title id are read from it)
        let name: String
        let display: String
        let titleId: String?
        let size: Int64
    }

    /// An update or a DLC that can be offered, as the sheet shows it.
    struct Entry: Equatable {
        enum Kind: Equatable { case update, dlc }
        let id: String
        /// the file name on the source (the version is read from it, else from `display`)
        let name: String
        var display: String = ""
        let kind: Kind
        let size: Int64
        var sourceId: String = ""
    }

    /// An update's version as its name says it: `[v131072]` / `(v131072)` (the title version), else a bare `v131072` or a dotted `v1.2.0`.
    /// `raw` versions and dotted ones are not compared with each other.
    struct Version: Equatable, Comparable {
        let raw: Bool
        let parts: [Int]

        static func < (a: Version, b: Version) -> Bool {
            let n = max(a.parts.count, b.parts.count)
            for i in 0..<n {
                let x = i < a.parts.count ? a.parts[i] : 0
                let y = i < b.parts.count ? b.parts[i] : 0
                if x != y { return x < y }
            }
            return false
        }
    }

    static func version(in name: String) -> Version? {
        let patterns: [(String, Bool)] = [
            (#"[\[(]v(\d+)[\])]"#, true),
            // what can only be a version comes before a bare small number, which can be part of the title (« Danganronpa V3 [v1.0.0] »)
            (#"[\[(]v(\d+(?:\.\d+)+)(?![A-Za-z0-9]|\.\d)"#, false),
            (#"(?<![A-Za-z0-9])v(\d+(?:\.\d+)+|\d{5,})(?![A-Za-z0-9]|\.\d)"#, false),
            (#"(?<![A-Za-z0-9])v(\d+)(?![A-Za-z0-9]|\.\d)"#, false),
        ]
        let range = NSRange(name.startIndex..<name.endIndex, in: name)
        for (pattern, bracketed) in patterns {
            guard let regex = try? NSRegularExpression(pattern: pattern, options: [.caseInsensitive]),
                  let m = regex.firstMatch(in: name, options: [], range: range),
                  let r = Range(m.range(at: 1), in: name) else { continue }
            let text = String(name[r])
            let pieces = text.split(separator: ".")
            var parts = pieces.compactMap { Int($0) }
            guard !parts.isEmpty, parts.count == pieces.count else { continue }
            let isRaw = bracketed || parts.count == 1
            if isRaw, parts.count == 1, parts[0] > 0 && parts[0] < 65536 {
                // Release numbers like `[v3]` use the same scale as Switch title versions (`3 << 16 = 196608`, matching `UpdateSelectionLogic`).
                parts[0] = parts[0] << 16
            }
            return Version(raw: isRaw, parts: parts)
        }
        return nil
    }

    /// The entry's version: from its file name, else from the name its source shows (a LAN server's title).
    static func version(of e: Entry) -> Version? {
        version(in: e.name) ?? (e.display.isEmpty ? nil : version(in: e.display))
    }

    /// `names` and, for each file the app converted (« U [blocs].nsz »), the name its source still gives it (« U.nsz »).
    static func withOriginalNames(_ names: [String]) -> Set<String> {
        Set(names + names.filter { $0.hasSuffix(" [blocs].nsz") }.map { $0.dropLast(" [blocs].nsz".count) + ".nsz" })
    }

    /// The updates and DLCs of `baseTitleId` among `candidates` that can be offered: not in games/ (`localNames`, compared without case), not
    /// downloading nor queued (`busyIds`).  `sourceId`: only that source's files (a base game's download takes its companions from its own
    /// source); nil: every source, the first one listed keeping a file name found on several.
    static func offerable(baseTitleId: String, candidates: [Candidate], localNames: Set<String>, busyIds: Set<String>,
                          sourceId: String? = nil) -> [Entry] {
        let base = baseTitleId.uppercased()
        guard !base.isEmpty, case .base = ContentKind.of(titleId: base) else { return [] }
        let local = Set(localNames.map { $0.lowercased() })
        var seen = Set<String>()
        var out: [Entry] = []
        func tid(_ c: Candidate) -> String? { (c.titleId ?? GameTitleFormatter.titleId(in: c.name))?.uppercased() }
        // the biggest copy of the game itself on those sources: an « update » without a version that weighs as much is a whole game
        let baseSize = candidates.filter { (sourceId == nil || $0.sourceId == sourceId) && tid($0) == base }.map(\.size).max() ?? 0
        for c in candidates {
            if let sourceId, c.sourceId != sourceId { continue }
            let kind: Entry.Kind
            switch ContentKind.of(titleId: tid(c)) {
            case .update(let of) where of == base: kind = .update
            case .dlc(let of) where of == base: kind = .dlc
            default: continue
            }
            // « Jeu [0100…C800].xci »: a cartridge image is a whole game (often with its update and DLCs inside), whatever id its name carries
            if ["xci", "xcz"].contains((c.name as NSString).pathExtension.lowercased()) { continue }
            if kind == .update, baseSize > 0, c.size * 2 >= baseSize,
               version(in: c.name) == nil, c.display.isEmpty || version(in: c.display) == nil { continue }
            let lower = c.name.lowercased()
            if local.contains(lower) || busyIds.contains(c.id) || !seen.insert(lower).inserted { continue }
            out.append(Entry(id: c.id, name: c.name, display: c.display, kind: kind, size: c.size, sourceId: c.sourceId))
        }
        return out
    }

    /// The updates, newest first (title versions before dotted versions, unreadable last, then by name), then the DLCs by name: the order of the sheet.
    static func ordered(_ entries: [Entry]) -> (updates: [Entry], dlcs: [Entry]) {
        let updates = entries.filter { $0.kind == .update }.sorted { a, b in
            switch (version(of: a), version(of: b)) {
            case let (va?, vb?) where va.raw != vb.raw: return va.raw
            case let (va?, vb?) where va != vb: return va > vb
            case (.some, nil): return true
            case (nil, .some): return false
            default: return a.name.localizedStandardCompare(b.name) == .orderedAscending
            }
        }
        let dlcs = entries.filter { $0.kind == .dlc }.sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
        return (updates, dlcs)
    }

    /// The ids checked when the sheet opens: the newest update only when it is the one highest readable version (every update read, all of the
    /// same notation); otherwise every update.  Every DLC.
    static func defaultSelection(_ entries: [Entry]) -> Set<String> {
        var selected = Set(entries.filter { $0.kind == .dlc }.map(\.id))
        let updates = entries.filter { $0.kind == .update }
        guard !updates.isEmpty else { return selected }
        let versions = updates.compactMap { u in version(of: u).map { (u.id, $0) } }
        if versions.count == updates.count, let first = versions.first, versions.allSatisfy({ $0.1.raw == first.1.raw }),
           let top = versions.map(\.1).max(), versions.filter({ $0.1 == top }).count == 1,
           let newest = versions.first(where: { $0.1 == top }) {
            selected.insert(newest.0)
        } else {
            selected.formUnion(updates.map(\.id))
        }
        return selected
    }

    /// What the download weighs: the base game (0 when the updates / DLCs are added to a game already here) and the checked entries.
    static func totalBytes(base: Int64, entries: [Entry], selected: Set<String>) -> Int64 {
        entries.reduce(max(0, base)) { $0 + (selected.contains($1.id) ? max(0, $1.size) : 0) }
    }

    /// How many updates and DLCs: the hint « 1 DLC sur le NAS » (its words are the caller's, localized there).
    static func counts(_ entries: [Entry]) -> (updates: Int, dlcs: Int) {
        (entries.filter { $0.kind == .update }.count, entries.filter { $0.kind == .dlc }.count)
    }

    // MARK: an update named with its game's id

    /// « Pokemon Violet [01008F6008C5E000][v3.0.0].nsp »: many update files carry the id of the game, not their own (`…800`), so the id alone reads
    /// as a second copy of the game.  What the name says besides the id.
    enum BaseIdName: Equatable {
        /// « Update », « UPD », « MAJ » in the name: an update, whatever is next to it
        case taggedUpdate
        /// a version above the first one, and nothing that says a whole game: an update when the game itself is there too
        case laterVersion
        /// the game (first version, no version, a cartridge, a file that says it also holds the game or its DLC)
        case game
    }

    private static func matches(_ text: String, _ pattern: String) -> Bool {
        text.range(of: pattern, options: [.regularExpression, .caseInsensitive]) != nil
    }

    static func baseIdName(_ fileName: String) -> BaseIdName {
        let name = fileName.precomposedStringWithCanonicalMapping
        guard ["nsp", "nsz"].contains((name as NSString).pathExtension.lowercased()),
              !matches(name, #"(?<![A-Za-z0-9])(?:Super(?:XCI|NSP)|Base|DLCs?)(?![A-Za-z0-9])"#) else { return .game }
        if matches(name, #"(?<![\p{L}0-9])(?:Update|UPD|MAJ|Mise [àa] jour)(?![\p{L}0-9])"#) { return .taggedUpdate }
        // a bare small number (« Danganronpa V3 ») is part of a title, not a version
        guard matches(name, #"[\[(]v\d+[\])]|(?<![A-Za-z0-9])v(?:\d+\.\d|\d{5,})"#), let v = version(in: name) else { return .game }
        let later = v.raw ? v.parts[0] > 0 : Version(raw: false, parts: [1]) < v
        return later ? .laterVersion : .game
    }

    /// The name a local entry counts under: a built game's folder (`<title id>`) by the file its `source.txt` names when that name carries the same id.
    static func localGameName(entry: String, sourceNote: String?) -> String {
        guard let source = sourceNote?.split(whereSeparator: \.isNewline).first?.trimmingCharacters(in: .whitespaces), !source.isEmpty,
              GameTitleFormatter.titleId(in: source) == entry.uppercased() else { return entry }
        return source
    }

    /// The title id each listed file goes by, in order: its own, except for an update named with its game's id, which gets the update's (`…800`), so that
    /// every screen treats it as one.  A file that only has a later version needs the game beside it (`files`, or `localNames` on this device):
    /// alone, it may be the whole game at that version and stays downloadable as such.  `fileIds`: the id read in the file itself when it is known
    /// (`RemoteCovers.fileTitleId`); that one is the answer, and the name is not looked at.
    static func resolvedTitleIds(_ files: [(name: String, titleId: String?)], fileIds: [String?] = [], localNames: Set<String> = []) -> [String?] {
        let read: [String?] = files.indices.map { i in
            guard i < fileIds.count, let id = fileIds[i]?.uppercased(), !id.isEmpty else { return nil }
            return id
        }
        func baseId(_ tid: String?) -> String? {
            guard let tid = tid?.uppercased(), !tid.isEmpty, UInt64(tid, radix: 16) != nil, case .base = ContentKind.of(titleId: tid) else { return nil }
            return tid
        }
        var games = Set<String>()
        let named = zip(files, read).map { f, known in known == nil ? baseId(f.titleId).map { (id: $0, says: baseIdName(f.name)) } : nil }
        for case let n? in named where n.says == .game { games.insert(n.id) }
        for case let id? in read.map(baseId) { games.insert(id) }
        for name in localNames {
            if let id = baseId(GameTitleFormatter.titleId(in: name)), baseIdName(name) == .game { games.insert(id) }
        }
        return files.indices.map { i in
            if let id = read[i] { return id }
            let (f, n) = (files[i], named[i])
            guard let n, n.says == .taggedUpdate || (n.says == .laterVersion && games.contains(n.id)),
                  let v = UInt64(n.id, radix: 16) else { return f.titleId }
            return PackageMetaLogic.hex(v | 0x800)
        }
    }

    /// Whether only the file can tell what it is: its name has no id, or has its game's id and the version or the words of an update.  Such a file,
    /// listed before the app read ids in files, is read once more.
    static func nameLeavesDoubt(_ name: String, titleId: String?) -> Bool {
        guard let tid = titleId, !tid.isEmpty else { return true }
        guard case .base = ContentKind.of(titleId: tid.uppercased()) else { return false }
        return baseIdName(name) != .game
    }

    // MARK: 32-bit ARM pre-download decision

    /// Result of evaluating whether a remote download should start immediately or ask confirmation because the base game is 32-bit ARM
    /// without an `arch 32` engine profile. Never a hard refusal: the user may add a 64-bit update later (Files, AirDrop, another NAS, etc.).
    enum Arm32Decision: Equatable {
        case proceed
        case confirm(Reason)

        enum Reason: Equatable {
            /// Base is 32-bit, no `arch 32` profile, no local/active/selected update.
            case baseOnlyNoUpdate
            /// Base is 32-bit, no `arch 32` profile, no local/active/selected update, but an update exists on another source.
            case updateOnOtherSource
            /// Base is 32-bit, no `arch 32` profile, and every selected update is also known to be 32-bit.
            case selectedUpdatesAlsoArm32
            /// Base is 32-bit with an `arch 32` profile, but its `main` build is not one the profile lists (it is built all the
            /// same, with a warning: its update is recommended), and no update is selected, local or active.
            case unsupportedBuild
        }
    }

    /// Evaluates whether downloading a remote file needs a 32-bit ARM confirmation before transferring gigabytes.
    static func arm32Decision(
        fileTitleId: String?,
        fileArch: String?,
        hasArm32Profile: Bool,
        selectedUpdateArches: [String?],
        hasLocalOrActiveUpdate: Bool,
        hasUpdateOnOtherSource: Bool,
        profileSupportsBuild: Bool? = nil
    ) -> Arm32Decision {
        // Only base games trigger the 32-bit warning; standalone updates / DLCs download directly.
        if let tid = fileTitleId, !tid.isEmpty {
            switch ContentKind.of(titleId: tid) {
            case .update, .dlc: return .proceed
            case .base: break
            }
        }
        guard fileArch == "arm32" else { return .proceed }
        if hasArm32Profile {
            // the profile was made for the builds it lists: a base of another version may run, its update is recommended (any selected / local / active one may be it)
            guard profileSupportsBuild == false, selectedUpdateArches.isEmpty, !hasLocalOrActiveUpdate else { return .proceed }
            return .confirm(.unsupportedBuild)
        }
        if !selectedUpdateArches.isEmpty {
            // If at least one selected update is 64-bit or unknown, proceed (it may upgrade the game to 64-bit).
            if selectedUpdateArches.contains(where: { $0 != "arm32" }) {
                return .proceed
            }
            return .confirm(.selectedUpdatesAlsoArm32)
        }
        if hasLocalOrActiveUpdate {
            return .proceed
        }
        return .confirm(hasUpdateOnOtherSource ? .updateOnOtherSource : .baseOnlyNoUpdate)
    }

    /// Whether a game table (`game.tsv` text) lists `mainBuild` (hex build id of the `main` NSO) among its `build` rows, matched the way the
    /// build's preflight does (`preflight.rs` `known_builds`: either id a prefix of the other, case-insensitive). nil when unknown: no build
    /// id, or a table without any `main=` build row (the preflight then compares nothing).
    static func profileSupportsMainBuild(gameTsv: String, mainBuild: String?) -> Bool? {
        let id = (mainBuild ?? "").trimmingCharacters(in: .whitespaces).lowercased()
        guard !id.isEmpty else { return nil }
        var mains: [String] = []
        for line in gameTsv.split(separator: "\n", omittingEmptySubsequences: true) {
            guard line.hasPrefix("build\t") else { continue }
            let rest = line.dropFirst(6).split(separator: "#", maxSplits: 1, omittingEmptySubsequences: false).first.map(String.init) ?? ""
            let cols = rest.split(separator: "\t", omittingEmptySubsequences: false)
            guard cols.count >= 2 else { continue }
            for kv in cols.dropFirst(2).flatMap({ $0.split(whereSeparator: { $0 == " " || $0 == "\t" }) }) {
                let pair = kv.split(separator: "=", maxSplits: 1)
                if pair.count == 2, pair[0] == "main" { mains.append(pair[1].lowercased()) }
            }
        }
        guard !mains.isEmpty else { return nil }
        return mains.contains { $0.hasPrefix(id) || (!$0.isEmpty && id.hasPrefix($0)) }
    }

    /// Whether any filename in `localNames` or any title ID in `activeTitleIds` is an update belonging to `baseTitleId`.
    static func hasLocalOrActiveUpdate(baseTitleId: String?, localNames: Set<String>, activeTitleIds: [String?]) -> Bool {
        guard let raw = baseTitleId?.uppercased(), !raw.isEmpty, case .base = ContentKind.of(titleId: raw) else { return false }
        for name in localNames {
            guard let tid = GameTitleFormatter.titleId(in: name) else { continue }
            if case .update(let of) = ContentKind.of(titleId: tid), of == raw { return true }
            if tid == raw, baseIdName(name) != .game { return true }   // an update named with its game's id
        }
        for tid in activeTitleIds {
            if let tid, case .update(let of) = ContentKind.of(titleId: tid), of == raw {
                return true
            }
        }
        return false
    }
}

/// Which base-game files from NAS / cloud / LAN sources appear in the Library, how multiple versions of the same
/// game are labeled so the user can tell them apart, and which remote copy backs a built game whose local file was removed.
/// Pure: compiled and tested in `scripts/gate-swift-tests.sh`.
enum RemoteBaseShelfLogic {
    /// The files of the sources, those of the sources whose last listing failed behind the others: the Library keeps one card a file name, the first,
    /// and a source that does not answer cannot give the file another one has too.
    static func failingLast<File>(_ files: [File], failing: Set<String>, sourceId: (File) -> String) -> [File] {
        files.filter { !failing.contains(sourceId($0)) } + files.filter { failing.contains(sourceId($0)) }
    }

    struct RemoteBase: Equatable {
        let id: String
        let name: String
        let titleId: String?
        let isDownloading: Bool
    }

    struct LocalGame: Equatable {
        let titleId: String
        /// File name if known (import filename or built `source.txt`).
        let sourceName: String?
        /// Dotted version if known (e.g. `"v1.4.1"`).
        let version: String?
    }

    private static let integerVersionRegex = try? NSRegularExpression(
        pattern: #"(?<![A-Za-z0-9])v(\d+)(?![A-Za-z0-9])"#,
        options: [.caseInsensitive]
    )

    /// Returns the IDs of remote base files that should be shown in the Library's cloud/NAS list.
    ///
    /// - Downloading items are always shown.
    /// - Identical file names (case-insensitive) are deduplicated and hidden when already present locally or built.
    /// - Multiple distinct base files sharing the same `titleId` on the NAS (for example `[v0].nsp` and `(v1.4.1) SuperXCI.xci`)
    ///   are all shown instead of collapsing to the first one.
    /// - When a game is already local/built and only a single remote base file exists for its `titleId`, it is hidden
    ///   unless it carries a different dotted version (so removing a local dump after building does not create a duplicate card).
    static func visibleRemoteBaseIds(
        remotes: [RemoteBase],
        localNames: Set<String>,
        localGames: [LocalGame]
    ) -> Set<String> {
        let builtSourceNames = localGames.compactMap { $0.sourceName?.trimmingCharacters(in: .whitespacesAndNewlines) }
        let hereLower = Set(CompanionChoiceLogic.withOriginalNames(localNames + builtSourceNames).map { $0.lowercased() })
        let localTids = Set(localGames.map { $0.titleId.uppercased() }.filter { !$0.isEmpty })
        var localDottedVersionsByTid: [String: Set<String>] = [:]
        for g in localGames {
            let tid = g.titleId.uppercased()
            guard !tid.isEmpty else { continue }
            if let v = g.version?.lowercased(), !v.isEmpty {
                localDottedVersionsByTid[tid, default: []].insert(v)
            }
            if let src = g.sourceName, let v = GameTitleFormatter.extractVersion(src)?.lowercased() {
                localDottedVersionsByTid[tid, default: []].insert(v)
            }
        }
        var distinctRemoteNamesByTid: [String: Set<String>] = [:]
        for r in remotes {
            guard let t = r.titleId?.uppercased(), !t.isEmpty else { continue }
            distinctRemoteNamesByTid[t, default: []].insert(r.name.lowercased())
        }

        var seenRemoteNames = Set<String>()
        var visible = Set<String>()
        for r in remotes {
            if r.isDownloading {
                visible.insert(r.id)
                continue
            }
            let lowerName = r.name.lowercased()
            if hereLower.contains(lowerName) { continue }
            if !seenRemoteNames.insert(lowerName).inserted { continue }

            if let t = r.titleId?.uppercased(), !t.isEmpty, localTids.contains(t) {
                let remoteCount = distinctRemoteNamesByTid[t]?.count ?? 0
                if remoteCount <= 1 {
                    let remoteDotted = GameTitleFormatter.extractVersion(r.name)?.lowercased()
                    guard let rv = remoteDotted, !(localDottedVersionsByTid[t]?.contains(rv) ?? false) else {
                        continue
                    }
                }
            }
            visible.insert(r.id)
        }
        return visible
    }

    /// Version/variant label for a NAS base file.
    /// Keeps `GameTitleFormatter.extractVersion` when present (`v1.4.1`). When several distinct versions of the same
    /// game exist on the NAS, falls back to integer tags (`v0`) or file format (`NSP` / `XCI`) so cards are distinguishable.
    static func versionLabel(forFileName name: String, multipleForTitle: Bool) -> String? {
        if let dotted = GameTitleFormatter.extractVersion(name) { return dotted }
        guard multipleForTitle else { return nil }
        if let regex = integerVersionRegex {
            let range = NSRange(name.startIndex..<name.endIndex, in: name)
            if let m = regex.firstMatch(in: name, options: [], range: range),
               let r = Range(m.range(at: 1), in: name) {
                return "v" + name[r]
            }
        }
        let ext = (name as NSString).pathExtension.uppercased()
        return ext.isEmpty ? nil : ext
    }

    /// Picks the best NAS fallback for a built game whose local file was removed:
    /// exact `source.txt` filename match first, else highest version (dotted > raw > untagged), else by name.
    static func preferredFallback(candidates: [RemoteBase], builtSourceName: String?) -> String? {
        guard !candidates.isEmpty else { return nil }
        if let src = builtSourceName?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased(), !src.isEmpty,
           case let names = CompanionChoiceLogic.withOriginalNames([src]), let exact = candidates.first(where: { names.contains($0.name.lowercased()) }) {
            return exact.id
        }
        return candidates.min { a, b in
            let va = CompanionChoiceLogic.version(in: a.name)
            let vb = CompanionChoiceLogic.version(in: b.name)
            switch (va, vb) {
            case let (x?, y?) where x.raw != y.raw:
                // Dotted release versions (e.g. SuperXCI v1.4.1) rank ahead of raw base tags (e.g. [v0]).
                return !x.raw
            case let (x?, y?) where x != y:
                return x > y
            case (.some, nil):
                return true
            case (nil, .some):
                return false
            default:
                return a.name.localizedStandardCompare(b.name) == .orderedAscending
            }
        }?.id
    }
}

/// What « Retirer cette source » says before it does it (pure: in the logic tests).
enum SourceRemovalLogic {
    /// `lost`: the size already received of the downloads under way or paused from this source, which the removal erases (nil: none).
    /// `sending`: a file is being sent to it.
    static func message(name: String, sftp: Bool, lost: String?, sending: Bool) -> String {
        var parts: [String] = []
        if let lost {
            parts.append(String(localized: "\(name) n'apparaît plus dans la bibliothèque. Rien n'est supprimé là-bas."))
            parts.append(String(localized: "Les téléchargements commencés depuis cette source sont abandonnés, et ce qui était déjà reçu (\(lost)) est effacé."))
            if sftp { parts.append(String(localized: "Le mot de passe ou la clé est effacé du Trousseau.")) }
        } else {
            parts.append(sftp ? String(localized: "\(name) n'apparaît plus dans la bibliothèque. Rien n'est supprimé, ni là-bas ni ici. Le mot de passe ou la clé est effacé du Trousseau.")
                              : String(localized: "\(name) n'apparaît plus dans la bibliothèque. Rien n'est supprimé, ni là-bas ni ici."))
        }
        if sending { parts.append(String(localized: "Les envois en cours vers cette source sont arrêtés.")) }
        return parts.joined(separator: " ")
    }
}
