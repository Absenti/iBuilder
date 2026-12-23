import Foundation

/// Multi-program collection handoff (`program.bin`, matching nxnative `hle_oe.c` / `main.m` and
/// `ibuilder-pipeline/src/boot.rs`):
/// - `hle_oe.c` writes a 4-byte little-endian `Int32` program index followed by optional launch
///   parameter bytes into `Documents/program.bin` (`DM_EXEC_OUT`) when a game calls
///   `nn::oe::ExecuteProgram(index, param, n)`.
/// - The player can also pick a program directly from a built collection's sheet, which writes the
///   same 4-byte little-endian record before launching.
/// - On the next boot, `ibuilder-pipeline/src/boot.rs` consumes `Documents/program.bin` once,
///   selects that program's `DM_PROGRAM` / `DM_EMBED_TAG` / `DM_ROMFS` / `DM_PROFILE` / `DM_JIT_SERVE`,
///   and forwards any trailing bytes via `DM_LAUNCH_PARAM`.
enum ProgramSwitch {
    static let fileName = "program.bin"
    /// `Documents/program.owner`: the title id of the game the engine booted last (written by `boot.rs` at each boot).
    /// On the next boot `boot.rs` drops a `program.bin` that this file says belongs to another game; no file means accept.
    static let ownerFileName = "program.owner"

    struct ProgramOption: Identifiable, Equatable {
        let index: Int
        let titleID: String?
        let name: String?
        /// The engine cannot run it yet (`isUnsupported`): it would stop at its start.
        let unsupported: Bool
        /// What program 0 is called: the collection itself.
        var collection: String?
        var id: Int { index }
        var blocked: Bool { unsupported }

        init(index: Int, titleID: String?, name: String? = nil, unsupported: Bool = false) {
            self.index = index
            self.titleID = titleID
            self.name = name
            self.unsupported = unsupported
        }

        /// Short label for a collection's program picker: strips the collection prefix
        /// (e.g. `"Super Mario 3D All-Stars: Super Mario 64"` -> `"Super Mario 64"`),
        /// returns `""` when the program's name is the collection's own name (launcher),
        /// or `nil` when no name is known.
        nonisolated func shortName(collectionName: String?) -> String? {
            guard let raw = name?.trimmingCharacters(in: .whitespacesAndNewlines), !raw.isEmpty else {
                return nil
            }
            // the programs' own tables are in English, the library's name for the collection may not be
            for col in [collectionName, collection].compactMap({ $0?.trimmingCharacters(in: .whitespacesAndNewlines) }) where !col.isEmpty {
                if raw.caseInsensitiveCompare(col) == .orderedSame { return "" }
                guard raw.count > col.count, raw.prefix(col.count).caseInsensitiveCompare(col) == .orderedSame else { continue }
                let tail = raw.dropFirst(col.count).trimmingCharacters(in: .whitespaces)
                for sep in [":", "-", "–", "—"] where tail.hasPrefix(sep) {
                    let trimmed = tail.dropFirst(sep.count).trimmingCharacters(in: .whitespaces)
                    if !trimmed.isEmpty { return trimmed }
                }
            }
            return raw
        }
    }

    /// URL of `Documents/program.bin`.
    nonisolated static func recordURL(documentsDir: URL) -> URL {
        documentsDir.appendingPathComponent(fileName)
    }

    /// URL of `Documents/program.owner`.
    nonisolated static func ownerURL(documentsDir: URL) -> URL {
        documentsDir.appendingPathComponent(ownerFileName)
    }

    /// Read the pending program index from `Documents/program.bin`, or `nil` when absent / invalid.
    nonisolated static func readPendingIndex(documentsDir: URL) -> Int? {
        guard let data = try? Data(contentsOf: recordURL(documentsDir: documentsDir)),
              data.count >= 4
        else { return nil }
        let raw = data.withUnsafeBytes { buf -> Int32 in
            var value: Int32 = 0
            memcpy(&value, buf.baseAddress!, 4)
            return Int32(littleEndian: value)
        }
        guard raw >= 0, raw <= 0x0fff else { return nil }
        return Int(raw)
    }

    /// Write a `program.bin` request (4-byte LE `Int32` index + optional launch parameter bytes).
    /// `owner`: the game that runs now asks to come back as this program, and the request stays its own (as the engine's); nil: a pick made in the app.
    @discardableResult
    nonisolated static func writeRequest(index: Int, payload: Data = Data(), owner: String? = nil, documentsDir: URL) -> Bool {
        guard index >= 0, index <= 0x0fff else { return false }
        var le = Int32(index).littleEndian
        var data = Data(bytes: &le, count: 4)
        if !payload.isEmpty { data.append(payload) }
        do {
            try data.write(to: recordURL(documentsDir: documentsDir), options: .atomic)
            // a pick made in the app is for the game it was made for: the last boot's owner must not make the engine drop it
            if let owner {
                try owner.uppercased().write(to: ownerURL(documentsDir: documentsDir), atomically: true, encoding: .utf8)
            } else {
                try? FileManager.default.removeItem(at: ownerURL(documentsDir: documentsDir))
            }
            return true
        } catch {
            return false
        }
    }

    /// Read the title ID from `Documents/program.owner`, or `nil` when absent / invalid.
    nonisolated static func ownerTitleID(documentsDir: URL) -> String? {
        guard let raw = try? String(contentsOf: ownerURL(documentsDir: documentsDir), encoding: .utf8) else {
            return nil
        }
        let tid = raw.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        guard tid.count == 16, tid.allSatisfy({ $0.isHexDigit }) else { return nil }
        return tid
    }

    /// Pending in-game `oe::ExecuteProgram` handoff (`program.bin` + matching `program.owner`).
    nonisolated static func pendingHandoff(documentsDir: URL) -> (titleID: String, programIndex: Int)? {
        guard let idx = readPendingIndex(documentsDir: documentsDir),
              let owner = ownerTitleID(documentsDir: documentsDir)
        else { return nil }
        return (owner, idx)
    }

    /// The program `program.bin` asks for the next boot of `titleID`; nil when it is another game's (`program.owner`: the boot drops it then).
    nonisolated static func pendingIndex(for titleID: String, documentsDir: URL) -> Int? {
        guard let idx = readPendingIndex(documentsDir: documentsDir) else { return nil }
        if let owner = ownerTitleID(documentsDir: documentsDir), owner.caseInsensitiveCompare(titleID) != .orderedSame { return nil }
        return idx
    }

    /// Whether `program.bin` was written after the run marker `marker` (`gameapp.running`, written when the boot began): the run that left the
    /// marker made the switch. A `program.bin` older than the marker is a leftover the boot never read (the process died before it).
    nonisolated static func recordWrittenAfter(marker: URL, documentsDir: URL) -> Bool {
        let fm = FileManager.default
        guard let rec = (try? fm.attributesOfItem(atPath: recordURL(documentsDir: documentsDir).path))?[.modificationDate] as? Date,
              let mark = (try? fm.attributesOfItem(atPath: marker.path))?[.modificationDate] as? Date
        else { return false }
        return rec >= mark
    }

    /// Remove any pending `Documents/program.bin` and its `program.owner`.
    nonisolated static func clear(documentsDir: URL) {
        try? FileManager.default.removeItem(at: recordURL(documentsDir: documentsDir))
        try? FileManager.default.removeItem(at: ownerURL(documentsDir: documentsDir))
    }

    /// Clear `program.bin` unless it is an in-game `oe::ExecuteProgram` handoff owned by `titleID`.
    nonisolated static func clearIfNotOwned(by titleID: String, documentsDir: URL) {
        if let owner = ownerTitleID(documentsDir: documentsDir),
           owner.caseInsensitiveCompare(titleID.trimmingCharacters(in: .whitespacesAndNewlines)) == .orderedSame,
           readPendingIndex(documentsDir: documentsDir) != nil {
            return
        }
        clear(documentsDir: documentsDir)
    }

    /// What `Documents/program.bin` held at one moment: its bytes and modification date, `nil` when absent.
    struct RecordStamp: Equatable {
        let data: Data
        let modified: Date?
    }

    /// Snapshot of `Documents/program.bin`, taken right before a boot and again after it ended.
    nonisolated static func stamp(documentsDir: URL) -> RecordStamp? {
        let url = recordURL(documentsDir: documentsDir)
        guard let data = try? Data(contentsOf: url) else { return nil }
        let modified = (try? FileManager.default.attributesOfItem(atPath: url.path))?[.modificationDate] as? Date
        return RecordStamp(data: data, modified: modified)
    }

    /// Whether the run between `before` and `after` (re)wrote `program.bin`: a game's `oe::ExecuteProgram`.
    /// A file left unchanged since before the boot (a manual pick or a leftover the engine never consumed) is not a switch.
    nonisolated static func writtenDuringRun(before: RecordStamp?, after: RecordStamp?) -> Bool {
        guard let after else { return false }
        return after != before
    }

    /// Parse `programs.tsv` (`<index>\t<KEY=VALUE>...`) into sorted program options.
    /// Returns `[]` unless the manifest lists at least 2 programs.
    nonisolated static func parseProgramsTSV(
        _ text: String,
        nameResolver: ((Int, String?, String?) -> String?)? = nil
    ) -> [ProgramOption] {
        var seen: Set<Int> = []
        var out: [ProgramOption] = []
        for rawLine in text.split(whereSeparator: \.isNewline) {
            let line = rawLine.trimmingCharacters(in: .whitespaces)
            guard !line.isEmpty, !line.hasPrefix("#") else { continue }
            let cols = line.split(separator: "\t", omittingEmptySubsequences: false)
            guard let first = cols.first, let idx = Int(first), idx >= 0, idx <= 0x0fff else { continue }
            guard seen.insert(idx).inserted else { continue }
            var tid: String? = nil
            var profilePath: String? = nil
            for col in cols.dropFirst() {
                if col.hasPrefix("DM_PROFILE=") {
                    let path = String(col.dropFirst("DM_PROFILE=".count))
                    profilePath = path
                    tid = extractTitleID(fromProfilePath: path)
                }
            }
            let resolvedName = nameResolver?(idx, tid, profilePath)
            out.append(ProgramOption(index: idx, titleID: tid, name: resolvedName))
        }
        out.sort { $0.index < $1.index }
        return out.count >= 2 ? out : []
    }

    /// Programs available for `titleID` (reading active `extract/programs.tsv` if owned by `titleID`,
    /// or its build slot `slots/<TID>/extract/programs.tsv`). Empty for single-program games.
    nonisolated static func programs(
        forTitleID titleID: String,
        documentsDir: URL,
        activeOwner: String?,
        bundleDir: URL? = Bundle.main.bundleURL
    ) -> [ProgramOption] {
        let upper = titleID.uppercased()
        let activeExtract = documentsDir.appendingPathComponent("extract", isDirectory: true)
        let slotExtract = documentsDir.appendingPathComponent("slots/\(upper)/extract", isDirectory: true)
        let activeTSV = activeExtract.appendingPathComponent("programs.tsv")
        let slotTSV = slotExtract.appendingPathComponent("programs.tsv")
        let candidateDir: URL?
        if let owner = activeOwner, owner.caseInsensitiveCompare(upper) == .orderedSame,
           FileManager.default.fileExists(atPath: activeTSV.path) {
            candidateDir = activeExtract
        } else if FileManager.default.fileExists(atPath: slotTSV.path) {
            candidateDir = slotExtract
        } else {
            // no known owner for the active extract: it may be another build's programs, so none are offered
            candidateDir = nil
        }
        guard let extractDir = candidateDir,
              let text = try? String(contentsOf: extractDir.appendingPathComponent("programs.tsv"), encoding: .utf8)
        else { return [] }
        let options = parseProgramsTSV(text) { idx, tid, profilePath in
            resolveProgramName(
                index: idx,
                titleID: tid,
                profilePath: profilePath,
                extractDir: extractDir,
                documentsDir: documentsDir,
                bundleDir: bundleDir
            )
        }
        return options.map {
            // no profile of its own: the name read is the collection's
            let known = $0.index > 0 && $0.titleID == nil ? knownName(collection: upper, index: $0.index) : nil
            var option = ProgramOption(index: $0.index, titleID: $0.titleID, name: known ?? $0.name,
                                       unsupported: isUnsupported(index: $0.index, titleID: $0.titleID, extractDir: extractDir))
            option.collection = options.first { $0.index == 0 }?.name
            return option
        }
    }

    /// The programs that have no table of their own in the app, whose own `control.nacp` only says the collection's name.
    nonisolated private static func knownName(collection: String, index: Int) -> String? {
        ["010049900F546000/3": "Super Mario Galaxy"]["\(collection)/\(index)"]
    }

    /// A 32-bit program (its modules were translated: `main.tr.idx`) of a 64-bit collection, with no profile of its own: it would be started with the collection's, whose
    /// modules are not its own (Super Mario Galaxy: 3 of its 7), and its 400 MB `main` is over the room the engine has for 32-bit modules. It ended the app at once.
    nonisolated private static func isUnsupported(index: Int, titleID: String?, extractDir: URL) -> Bool {
        guard index > 0, titleID == nil else { return false }
        let translated = { (i: Int) in FileManager.default.fileExists(atPath: extractDir.appendingPathComponent("flat_multi/p\(i)/main.tr.idx").path) }
        return translated(index) && !translated(0)
    }

    /// Why `p`, shown as `name`, cannot start, or nil.  A program that makes code while it runs (Super Mario 64, `nn::jit`) is no reason: iOS runs none of that code, and the engine interprets it.
    nonisolated static func blockerText(_ p: ProgramOption, name: String) -> String? {
        p.unsupported ? String(localized: "\(name) ne peut pas démarrer : le moteur ne prend pas encore ce jeu en charge.") : nil
    }

    /// Why program `index` of `titleID` cannot start, or nil.
    nonisolated static func startBlocker(titleID: String, index: Int, collectionName: String?, documentsDir: URL, activeOwner: String?,
                                         bundleDir: URL? = Bundle.main.bundleURL) -> String? {
        guard index > 0, let p = programs(forTitleID: titleID, documentsDir: documentsDir, activeOwner: activeOwner, bundleDir: bundleDir).first(where: { $0.index == index }),
              p.blocked else { return nil }
        let short = p.shortName(collectionName: collectionName) ?? ""
        return blockerText(p, name: short.isEmpty ? String(localized: "Programme \(index)") : short)
    }

    /// Why the program waiting in `program.bin` cannot start (Super Mario Galaxy), or nil.  Every way to a boot asks it: what matters is the
    /// index the boot will read, not who wrote it nor the reason of a relaunch marker.  A refused request is dropped, so the next « Jouer » opens the collection.
    nonisolated static func takePendingBlocker(titleID: String, collectionName: String?, documentsDir: URL, activeOwner: String?,
                                               bundleDir: URL? = Bundle.main.bundleURL) -> String? {
        guard let index = pendingIndex(for: titleID, documentsDir: documentsDir),
              let why = startBlocker(titleID: titleID, index: index, collectionName: collectionName, documentsDir: documentsDir,
                                     activeOwner: activeOwner, bundleDir: bundleDir) else { return nil }
        clear(documentsDir: documentsDir)
        return why
    }

    nonisolated private static func resolveProgramName(
        index: Int,
        titleID: String?,
        profilePath: String?,
        extractDir: URL,
        documentsDir: URL,
        bundleDir: URL?
    ) -> String? {
        // the launcher's row names `Documents/profile.tsv`, the profile of the game Documents holds NOW: read from a slot's programs, its own copy lies in that slot
        // (the sheet of Super Mario 3D All-Stars offered « DEAD OR ALIVE » for its menu once that game was built)
        let inSlot = extractDir.deletingLastPathComponent()
        let own = profilePath.flatMap { p -> URL? in
            guard !p.isEmpty else { return nil }
            let u = URL(fileURLWithPath: p)
            return u.lastPathComponent == "profile.tsv" ? inSlot.appendingPathComponent("profile.tsv") : u
        }
        if let own, let name = readNameFromGameTSV(at: own) {
            return name
        }
        if let tid = titleID {
            // C2-G-1.24: installed OTA profile packs take precedence ahead of bundle and profiles-cache.
            if let name = readNameFromGameTSV(at: documentsDir.appendingPathComponent("profile-packs/\(tid)/game.tsv")) {
                return name
            }
            if let b = bundleDir,
               let name = readNameFromGameTSV(at: b.appendingPathComponent("dm/games/\(tid)/game.tsv")) {
                return name
            }
            if let name = readNameFromGameTSV(at: documentsDir.appendingPathComponent("profiles-cache/\(tid)/game.tsv")) {
                return name
            }
        }
        let nacpURL = index == 0
            ? extractDir.appendingPathComponent("control.nacp")
            : extractDir.appendingPathComponent("program/\(index)/control.nacp")
        if let name = readNameFromNACP(at: nacpURL) {
            return name
        }
        return nil
    }

    nonisolated private static func readNameFromGameTSV(at url: URL) -> String? {
        guard let text = try? String(contentsOf: url, encoding: .utf8) else { return nil }
        for rawLine in text.split(whereSeparator: \.isNewline) {
            if rawLine.hasPrefix("name\t") {
                let value = rawLine.dropFirst("name\t".count).trimmingCharacters(in: .whitespacesAndNewlines)
                if !value.isEmpty { return value }
            }
        }
        return nil
    }

    nonisolated private static func readNameFromNACP(at url: URL) -> String? {
        guard let data = try? Data(contentsOf: url), data.count >= 0x3000 else { return nil }
        // 16 title entries of 0x300 bytes each, whose first 0x200 bytes are the UTF-8 title; newer games compress 32 of them (`hc_core::nacp`: a u16 size, then raw deflate)
        var table = Data(data.prefix(0x3000))
        let size = Int(data[0]) | Int(data[1]) << 8
        if size > 0, size <= 0x2FFE, let all = try? (Data(data[2..<(2 + size)]) as NSData).decompressed(using: .zlib) as Data, all.count == 0x6000 {
            table = all
        } else if data.count > 0x3215, data[0x3215] == 1 {
            return nil
        }
        for slot in 0..<(table.count / 0x300) {
            let start = slot * 0x300
            let slice = table[start..<(start + 0x200)]
            let end = slice.firstIndex(of: 0) ?? slice.endIndex
            if end > slice.startIndex,
               let s = String(data: table[slice.startIndex..<end], encoding: .utf8)?
                   .trimmingCharacters(in: .whitespacesAndNewlines),
               !s.isEmpty {
                return s
            }
        }
        return nil
    }

    nonisolated private static func extractTitleID(fromProfilePath path: String) -> String? {
        // Expects …/dm/games/<16-hex-TID>/game.tsv
        let parts = path.split(separator: "/")
        guard parts.count >= 2 else { return nil }
        let parent = String(parts[parts.count - 2]).uppercased()
        guard parent.count == 16, parent.allSatisfy({ $0.isHexDigit }) else { return nil }
        return parent
    }
}
