import Foundation

/// Pure logic for choosing the newest update among multiple update containers for the same game,
/// formatting the `content=` build signature, and tracking which update was built in `games/<id>/update.used`.
enum UpdateSelectionLogic {
    struct Candidate: Equatable {
        let path: String
        let name: String
        let metaVersion: UInt32?
        let size: Int64
        let modifiedAt: Date?
    }

    /// Extracts a Switch integer title version from a filename tag such as `[v327680]`, `(v131072)`,
    /// `[v3]` (normalized to `3 << 16 = 196608` to match `PackageMeta.version`), or standalone `v65536`.
    /// Dotted versions like `v1.2.3` are left to `dottedVersion(_:)`.
    static func filenameTitleVersion(_ name: String) -> UInt32? {
        let patterns: [(String, NSRegularExpression.Options)] = [
            (#"\[v(\d+)\]"#, [.caseInsensitive]),
            (#"\(v(\d+)\)"#, [.caseInsensitive]),
            (#"(?<![A-Za-z0-9.])v(\d+)(?![A-Za-z0-9]|\.\d)"#, []),
        ]
        let nsRange = NSRange(name.startIndex..<name.endIndex, in: name)
        for (pat, opts) in patterns {
            guard let regex = try? NSRegularExpression(pattern: pat, options: opts),
                  let match = regex.firstMatch(in: name, options: [], range: nsRange),
                  match.numberOfRanges >= 2,
                  let r = Range(match.range(at: 1), in: name),
                  let raw = UInt32(name[r]) else { continue }
            if raw > 0 && raw < 65536 {
                return raw << 16
            }
            return raw
        }
        return nil
    }

    /// Parses a dotted version tag (`v1.10.2` -> `[1, 10, 2]`) via `GameTitleFormatter.extractVersion`.
    static func dottedVersion(_ name: String) -> [Int] {
        guard let tag = GameTitleFormatter.extractVersion(name) else { return [] }
        return tag.dropFirst().split(separator: ".").compactMap { Int($0) }
    }

    /// Effective raw Switch title version (`PackageMeta.version` first, else filename integer tag, else 0).
    static func effectiveRawVersion(_ c: Candidate) -> UInt32 {
        c.metaVersion ?? filenameTitleVersion(c.name) ?? 0
    }

    /// Lexicographic numeric comparison of dotted versions (`[1, 10, 0] > [1, 2, 0]`, `[1, 2] == [1, 2, 0]`).
    static func compareDotted(_ a: [Int], _ b: [Int]) -> Int {
        let n = max(a.count, b.count)
        for i in 0..<n {
            let va = i < a.count ? a[i] : 0
            let vb = i < b.count ? b[i] : 0
            if va != vb { return va < vb ? -1 : 1 }
        }
        return 0
    }

    /// Strict total order: returns `true` when `a` is newer/preferred over `b`.
    /// Order: CNMT / filename raw title version > dotted version > file modification date > file size > path.
    static func isNewer(_ a: Candidate, than b: Candidate) -> Bool {
        let va = effectiveRawVersion(a), vb = effectiveRawVersion(b)
        if va != vb { return va > vb }
        let da = dottedVersion(a.name), db = dottedVersion(b.name)
        let dcmp = compareDotted(da, db)
        if dcmp != 0 { return dcmp > 0 }
        let ta = a.modifiedAt?.timeIntervalSince1970 ?? 0
        let tb = b.modifiedAt?.timeIntervalSince1970 ?? 0
        if ta != tb { return ta > tb }
        if a.size != b.size { return a.size > b.size }
        return a.path < b.path
    }

    /// Returns the newest update among `candidates` (nil when empty).
    static func selectNewest(_ candidates: [Candidate]) -> Candidate? {
        candidates.sorted(by: isNewer).first
    }

    /// What a build takes when the game's own file holds an update too (a SuperXCI, a SuperNSP): the file's (`container`) when it is newer than every separate one, else the separate one.  With no
    /// separate update there is nothing to choose: the build finds the file's by itself.  An unknown version of either says nothing, and the separate file, which the player added, wins.
    static func withEmbedded(separate: Candidate?, container: Candidate?) -> Candidate? {
        guard let separate, let container else { return separate }
        let inside = effectiveRawVersion(container), beside = effectiveRawVersion(separate)
        return inside > 0 && beside > 0 && inside > beside ? container : separate
    }

    /// Formats `content=` for `gameapp.config` (and the `gameapp.framework` stamp):
    /// records both the update file and attached DLC files so content changes are visible in the stamp.
    static func contentSignature(update: URL?, dlcs: [URL]) -> String {
        var parts: [String] = []
        if let update { parts.append("upd:\(update.lastPathComponent)") }
        if !dlcs.isEmpty {
            parts.append("dlc:\(dlcs.map(\.lastPathComponent).joined(separator: ","))")
        }
        return parts.joined(separator: ";")
    }

    /// Tracks which exact update file went into the last successful build (`Documents/games/<id>/update.used`),
    /// so arriving updates (first update OR a newer v2 after a v1 build, from NAS or Files) mark the game
    /// as needing a rebuild.
    enum BuiltUpdateStamp {
        struct Record: Equatable {
            let file: String
            let size: Int64
            let mtime: Int64
            let version: UInt32
        }

        /// Whether a game built from `source` (its `source.txt`: the container's base name) can take a separate update package:
        /// only a `.nsp` / `.xci` / `.nsz` / `.xcz` build gets `nsp_update=`; a dump folder or a `.nup` carries its own versions and
        /// never writes `update.used`, so an update file beside it must not read as « Mise à jour disponible ».  Unknown source: true.
        static func takesSeparateUpdate(source: String?) -> Bool {
            guard let source = source?.trimmingCharacters(in: .whitespacesAndNewlines), !source.isEmpty else { return true }
            return ["nsp", "xci", "nsz", "xcz"].contains((source as NSString).pathExtension.lowercased())
        }

        static func stampURL(gameDir: URL) -> URL {
            gameDir.appendingPathComponent("update.used")
        }

        static func encode(_ candidate: Candidate) -> String {
            let mtime = Int64((candidate.modifiedAt?.timeIntervalSince1970 ?? 0).rounded(.towardZero))
            let ver = effectiveRawVersion(candidate)
            return "file=\(candidate.name)\nsize=\(candidate.size)\nmtime=\(mtime)\nversion=\(ver)\n"
        }

        /// Parses a structured `update.used`. Returns `nil` for legacy `"1\n"` stamps.
        static func parse(_ text: String) -> Record? {
            var file: String?
            var size: Int64?
            var mtime: Int64?
            var version: UInt32 = 0
            for line in text.split(whereSeparator: \.isNewline) {
                guard let eq = line.firstIndex(of: "=") else { continue }
                let v = String(line[line.index(after: eq)...])   // as `encode` wrote it: the name of a file may start with a space
                switch line[..<eq] {
                case "file": if !v.isEmpty { file = v }
                case "size": size = Int64(v)
                case "mtime": mtime = Int64(v)
                case "version": version = UInt32(v) ?? 0
                default: break
                }
            }
            guard let file, let size, let mtime else { return nil }
            return Record(file: file, size: size, mtime: mtime, version: version)
        }

        /// Returns `true` when `currentUpdate` is not yet included in the game's last successful build:
        /// - No stamp exists (`stampText == nil`) -> rebuild needed.
        /// - Structured stamp differs in filename, size, version, or modification timestamp -> rebuild needed.
        /// - Legacy `"1\n"` stamp -> rebuild needed if `currentUpdate` arrived strictly after `stampModifiedAt`.
        static func needsRebuild(
            stampText: String?,
            stampModifiedAt: Date?,
            currentUpdate: Candidate?
        ) -> Bool {
            guard let currentUpdate else { return false }
            guard let stampText else { return true }
            if let rec = parse(stampText) {
                // the build holds a newer one (its own file's: `withEmbedded`): an older file beside it is no « Mise à jour »
                let offered = effectiveRawVersion(currentUpdate)
                if rec.version > 0 && offered > 0 && offered < rec.version { return false }
                if rec.file.caseInsensitiveCompare(currentUpdate.name) != .orderedSame { return true }
                if rec.size != currentUpdate.size { return true }
                let curVer = effectiveRawVersion(currentUpdate)
                if rec.version > 0 && curVer > 0 && rec.version != curVer { return true }
                if let mod = currentUpdate.modifiedAt {
                    let curMtime = Int64(mod.timeIntervalSince1970.rounded(.towardZero))
                    if rec.mtime > 0 && curMtime != rec.mtime { return true }
                }
                return false
            }
            // Legacy `"1\n"` stamp written before structured update tracking:
            // flag a rebuild if a newer update arrived after the legacy stamp was written.
            if let stampMod = stampModifiedAt, let curMod = currentUpdate.modifiedAt, curMod > stampMod {
                return true
            }
            return false
        }

        /// Records the update used by a successful build (or removes `update.used` when built with no update).
        static func record(gameDir: URL, update: Candidate?) {
            let url = stampURL(gameDir: gameDir)
            if let update {
                try? FileManager.default.createDirectory(at: gameDir, withIntermediateDirectories: true)
                try? encode(update).write(to: url, atomically: true, encoding: .utf8)
            } else {
                try? FileManager.default.removeItem(at: url)
            }
        }

        /// Reads `gameDir/update.used` from disk and checks whether `currentUpdate` needs a rebuild.
        static func needsRebuild(gameDir: URL, currentUpdate: Candidate?) -> Bool {
            guard let currentUpdate else { return false }
            let url = stampURL(gameDir: gameDir)
            let text = try? String(contentsOf: url, encoding: .utf8)
            let mod = (try? FileManager.default.attributesOfItem(atPath: url.path))?[.modificationDate] as? Date
            return needsRebuild(stampText: text, stampModifiedAt: mod, currentUpdate: currentUpdate)
        }

        /// The update file `old` was converted into `file` (« U.nsz » into « U [blocs].nsz »): a stamp that names it names the new one, at the same version.
        static func repoint(gameDir: URL, from old: String, to file: URL) {
            guard let text = try? String(contentsOf: stampURL(gameDir: gameDir), encoding: .utf8), let rec = parse(text),
                  rec.file.caseInsensitiveCompare(old) == .orderedSame,
                  let vals = try? file.resourceValues(forKeys: [.fileSizeKey, .contentModificationDateKey]), let size = vals.fileSize else { return }
            record(gameDir: gameDir, update: Candidate(path: file.path, name: file.lastPathComponent, metaVersion: rec.version > 0 ? rec.version : nil,
                                                       size: Int64(size), modifiedAt: vals.contentModificationDate))
        }
    }

    /// `dlc.used`, beside `update.used`: the DLC files the last successful build was given.  A DLC enters a game only when it is built, and one added since (from a
    /// source, or put in « games ») showed « 1 DLC » on the card while the game ran without it.
    enum BuiltDLCStamp {
        static func url(gameDir: URL) -> URL { gameDir.appendingPathComponent("dlc.used") }

        /// The file names of `gameapp.config`'s `nsp_dlc=` row, what stage 1 was given.
        static func names(inConfig text: String) -> [String] {
            guard let row = text.split(whereSeparator: \.isNewline).first(where: { $0.hasPrefix("nsp_dlc=") }) else { return [] }
            return row.dropFirst("nsp_dlc=".count).split(separator: "|").map { (String($0) as NSString).lastPathComponent }.filter { !$0.isEmpty }
        }

        static func record(gameDir: URL, names: [String]) {
            try? FileManager.default.createDirectory(at: gameDir, withIntermediateDirectories: true)
            try? Set(names).sorted().map { $0 + "\n" }.joined().write(to: url(gameDir: gameDir), atomically: true, encoding: .utf8)
        }

        /// One of `offered` was not given to the build that wrote `note`.
        static func hasNew(_ note: String, offered: [String]) -> Bool {
            let taken = Set(note.split(whereSeparator: \.isNewline).map { $0.lowercased() })
            return offered.contains { !taken.contains($0.lowercased()) }
        }

        /// As the update's: the DLC file `old` is now called `new`.
        static func repoint(gameDir: URL, from old: String, to new: String) {
            guard let names = (try? String(contentsOf: url(gameDir: gameDir), encoding: .utf8))?.split(whereSeparator: \.isNewline).map(String.init),
                  names.contains(where: { $0.caseInsensitiveCompare(old) == .orderedSame }) else { return }
            record(gameDir: gameDir, names: names.map { $0.caseInsensitiveCompare(old) == .orderedSame ? new : $0 })
        }
    }

    /// `old` was converted into `file`: the notes of the games built with it follow.
    static func repointBuiltStamps(in gamesDir: URL, from old: String, to file: URL) {
        for dir in (try? FileManager.default.contentsOfDirectory(at: gamesDir, includingPropertiesForKeys: nil)) ?? [] {
            BuiltUpdateStamp.repoint(gameDir: dir, from: old, to: file)
            BuiltDLCStamp.repoint(gameDir: dir, from: old, to: file.lastPathComponent)
        }
    }

    /// « Mise à jour recommandée »: the base game is there without its update while its profile knows a newer version. A recommendation only: the
    /// build and « Jouer » stay available (`preflight.rs` `unknown-build` is a warning).
    struct Recommendation: Equatable {
        /// what the profile calls that version (`1.0.2`); nil when it has no readable one, or when only a source says that an update exists
        let version: String?
    }

    /// - `gameTsv`: the game's table, nil when it has none.
    /// - `buildIds`: the build ids of the built game's modules (empty when not built yet).
    /// - `hasUpdate`: an update is installed beside the game, or went into its build.
    /// - `fileHasUpdate`: the game's own file carries an update (a merged XCI); nil when it could not be read. Unknown is never taken for « none »:
    ///   only a build the profile names as its base then recommends anything.
    /// - `sourceHasUpdate`: a NAS source holds an update of this game.
    private static func dottedLabel(_ label: String) -> [Int] {
        let trimmed = label.trimmingCharacters(in: .whitespaces)
        let stripped = (trimmed.hasPrefix("v") || trimmed.hasPrefix("V")) ? trimmed.dropFirst() : trimmed[...]
        guard stripped.contains(".") else { return [] }
        let parts = stripped.split(separator: ".")
        var nums: [Int] = []
        nums.reserveCapacity(parts.count)
        for p in parts {
            guard let n = Int(p) else { return [] }
            nums.append(n)
        }
        return nums
    }

    private static func compareBuildVersion(_ a: (raw: UInt32, label: String), _ b: (raw: UInt32, label: String)) -> Int {
        let da = dottedLabel(a.label), db = dottedLabel(b.label)
        if !da.isEmpty && !db.isEmpty {
            let cmp = compareDotted(da, db)
            if cmp != 0 { return cmp }
        }
        if a.raw != b.raw { return a.raw < b.raw ? -1 : 1 }
        return 0
    }

    static func recommendation(gameTsv: String?, buildIds: [String], hasUpdate: Bool, fileHasUpdate: Bool?, sourceHasUpdate: Bool) -> Recommendation? {
        guard !hasUpdate, fileHasUpdate != true else { return nil }
        let ids = buildIds.map { $0.trimmingCharacters(in: .whitespaces).lowercased() }.filter { !$0.isEmpty }
        var newest: (raw: UInt32, label: String)?
        var oldest: (raw: UInt32, label: String)?
        var runs: (raw: UInt32, label: String)?
        for line in (gameTsv ?? "").split(whereSeparator: \.isNewline) where line.hasPrefix("build\t") {
            let row = line.split(separator: "#", maxSplits: 1, omittingEmptySubsequences: false).first ?? ""
            let cols = row.split(separator: "\t", omittingEmptySubsequences: false).map { $0.trimmingCharacters(in: .whitespaces) }
            guard cols.count >= 3, cols[1].hasPrefix("v"), let raw = UInt32(cols[1].dropFirst()) else { continue }
            let entry = (raw: raw, label: cols[2])
            if let cur = newest {
                if compareBuildVersion(entry, cur) >= 0 { newest = entry }
            } else {
                newest = entry
            }
            if let cur = oldest {
                if compareBuildVersion(entry, cur) < 0 { oldest = entry }
            } else {
                oldest = entry
            }
            let mains = cols.dropFirst(3).flatMap { $0.split(separator: " ") }.filter { $0.hasPrefix("main=") }.map { $0.dropFirst(5).lowercased() }
            if mains.contains(where: { m in !m.isEmpty && ids.contains { $0.hasPrefix(m) || m.hasPrefix($0) } }) {
                if let cur = runs {
                    if compareBuildVersion(entry, cur) > 0 { runs = entry }
                } else {
                    runs = entry
                }
            }
        }
        if let runs {
            // an updated build the profile knows, or a build whose displayed version is at least newest (e.g. a v0 merged NUP like Ocarina 1.1.3)
            guard runs.raw == 0, let newest, compareBuildVersion(runs, newest) < 0 else { return nil }
        } else if fileHasUpdate == nil {
            return nil
        }
        let hasNewerBuild = newest.map { n in n.raw > 0 || (oldest.map { compareBuildVersion($0, n) < 0 } ?? false) } ?? false
        if let newest, hasNewerBuild {
            // a label such as `v131072` is not a version a player can look for
            return Recommendation(version: newest.label.contains(".") ? newest.label : nil)
        }
        return sourceHasUpdate ? Recommendation(version: nil) : nil
    }
}
