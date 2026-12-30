import Foundation

/// One content meta (CNMT) of a `.nsp` / `.xci` / `.nsz` / `.xcz`: a line of `ibuilder_content_meta`.
struct PackageMeta: Hashable {
    enum Kind: Hashable {
        case application, patch, addOn
        /// another content meta type, as the core spelled it (`0x83`...)
        case other(String)
    }

    /// the meta's own title id (an update's is its application's `| 0x800`)
    let titleId: UInt64
    let kind: Kind
    /// raw: an update's release is `version >> 16`
    let version: UInt32
    /// the application it belongs to: its meta's extended header, else the Switch numbering
    let application: UInt64
    let applicationFromMeta: Bool

    var titleIdHex: String { PackageMetaLogic.hex(titleId) }
    var applicationHex: String { PackageMetaLogic.hex(application) }
    /// what a file name writes as `v3` (`0x30000`)
    var release: Int { Int(version >> 16) }
}

/// Base game, update (`…800`) or DLC: from a file's content metas when they could be read, else from a title id (`GameAppUi.ContentKindOf`).
enum ContentKind: Equatable {
    case base, update(of: String), dlc(of: String)

    /// By the Switch numbering of a title id alone: `…800` an update of `id & ~0xFFF`, any other non-zero low 12 bits a DLC of `(id & ~0xFFF) - 0x1000`.
    static func of(titleId tid: String?) -> ContentKind {
        guard let tid, let v = UInt64(tid, radix: 16) else { return .base }
        func hex(_ x: UInt64) -> String { PackageMetaLogic.hex(x) }
        switch v & 0xFFF {
        case 0x800: return .update(of: hex(v & ~UInt64(0xFFF)))
        case 0: return .base
        default: return v >= 0x1000 ? .dlc(of: hex((v & ~UInt64(0xFFF)) - 0x1000)) : .base
        }
    }

    /// The meta first (a DLC's application is its meta's, whatever its id's numbering says); an unknown meta type, or none, falls back to `titleId`.
    static func of(meta: PackageMeta?, titleId tid: String?) -> ContentKind {
        switch meta?.kind {
        case .application: return .base
        case .patch: return .update(of: meta!.applicationHex)
        case .addOn: return .dlc(of: meta!.applicationHex)
        case .other, nil: return of(titleId: tid)
        }
    }
}

/// A game opened in place says its title late: its file is read off the main thread, once its card is up.  Pure: in the Swift gate.
enum LateTitleIdLogic {
    /// The kinds of file opened in place that say their title: a Switch container in its headers, a Switch 2 package in its head.  A dump folder says it as it is added.
    static let readable: Set<String> = ["NSP", "NSZ", "XCI", "XCZ", "NUP"]

    /// A Switch 2 package's title is in its own head: the reader of the Switch containers answers nothing for it.
    static func read(kind: String, nupHead: () -> UInt64?, container: () -> String?) -> String? {
        guard kind == "NUP" else { return container() }
        return nupHead().flatMap { $0 == 0 ? nil : PackageMetaLogic.hex($0) }
    }

    /// The hidden cards (by title id, else by name) once a file says it is `id`: a card hidden before that stays hidden, under `id`.  `cardName`, `oldId`: what its
    /// card was called and the id it had then (the file name's).  Not for a game that has its folder: the card joins that game's, which was not the one hidden.
    static func hidden(_ hidden: Set<String>, cardName: String, oldId: String?, id: String, hasFolder: Bool) -> Set<String> {
        let key = oldId ?? cardName
        guard !hasFolder, hidden.contains(key) else { return hidden }
        return hidden.subtracting([key]).union([id])
    }
}

/// Reading `ibuilder_content_meta`'s text, choosing the meta a file stands for, and its label on the import row.  Pure: in the Swift gate.
enum PackageMetaLogic {
    static func hex(_ v: UInt64) -> String { String(format: "%016llX", v) }

    /// Which of a Switch 2 package's programs (their ids, in index order) a build takes when none is chosen: the one the package's head names (the game may start in
    /// another than the last: Super Mario Party Jamboree beside Jamboree TV), else the last.
    static func autoProgram(_ programs: [String], head: UInt64?) -> Int? {
        head.flatMap { h in programs.firstIndex { UInt64($0, radix: 16) == h } } ?? programs.indices.last
    }

    /// Where « Ajouter mise à jour ou DLC… » files a picked file for the base game `base`.
    enum AttachRoute: Equatable {
        case update, dlcByName, dlcChecked, refuseBase, refuseOtherGame, refuseNoId
    }

    /// The `[ID]` of the file name first; with none, what the file's content metas say (`primary`): an update with no id in its name used to go the
    /// DLC way and be refused (« pas un fichier de DLC »).  With neither, a DLC checked against the game (`DLCStore.check`), as before.
    static func attachRoute(nameTitleId: String?, meta: PackageMeta?, base: String?) -> AttachRoute {
        let kind: ContentKind
        if let nameTitleId {
            kind = ContentKind.of(titleId: nameTitleId)
            switch kind {
            case .update(let of) where of == base: return .update
            case .dlc(let of) where of == base: return .dlcByName
            case .base: return .refuseBase
            default: return .refuseOtherGame
            }
        }
        guard let base, !base.isEmpty else { return .refuseNoId }
        guard let meta else { return .dlcChecked }
        switch ContentKind.of(meta: meta, titleId: meta.titleIdHex) {
        case .update(let of): return of == base ? .update : .refuseOtherGame
        case .base: return meta.kind == .application ? .refuseBase : .dlcChecked
        case .dlc: return .dlcChecked
        }
    }

    /// Is an import tied to a built game (`Shelf.tie`: 2 by its `source.txt`, 1 by a title id) that game's own file?  The source file always is; a tie by
    /// id is not when the file's meta says update / DLC, or when, with no meta, its own id reads as one and is not the game's: an update named
    /// « Jeu [<id du jeu>][v1] » used to be filed as the game (a second, unbuilt row of the game, and its update never offered).
    static func isBuiltGameFile(tie: Int, metaKind: PackageMeta.Kind?, kind: ContentKind, headTitleId: String?, gameId: String) -> Bool {
        switch tie {
        case 2: return true
        case 1:
            switch metaKind {
            case .application: return true
            case .patch, .addOn: return false
            case .other, nil:
                if case .base = kind { return true }
                // the file's head says the game's own id: the game, whatever its numbering reads as
                return headTitleId?.uppercased() == gameId.uppercased()
            }
        default: return false
        }
    }

    /// `title_id TAB kind TAB version TAB application TAB source LF` per meta; a malformed line is skipped.
    static func parse(_ text: String) -> [PackageMeta] {
        text.split(whereSeparator: \.isNewline).compactMap { line in
            let f = line.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
            guard f.count >= 5, let id = UInt64(f[0], radix: 16), id != 0,
                  let version = UInt32(f[2]), let app = UInt64(f[3], radix: 16) else { return nil }
            let kind: PackageMeta.Kind
            switch f[1] {
            case "application": kind = .application
            case "patch": kind = .patch
            case "addon": kind = .addOn
            default: kind = .other(f[1])
            }
            return PackageMeta(titleId: id, kind: kind, version: version, application: app, applicationFromMeta: f[4] == "meta")
        }
    }

    /// The meta a file stands for: its application when it has one (a SuperXCI carries its update and DLC too), else its newest update, else its first DLC
    /// (lowest id), else the first meta read.
    static func primary(_ metas: [PackageMeta]) -> PackageMeta? {
        if let a = metas.first(where: { $0.kind == .application }) { return a }
        if let p = metas.filter({ $0.kind == .patch }).max(by: { $0.version < $1.version }) { return p }
        if let d = metas.filter({ $0.kind == .addOn }).min(by: { $0.titleId < $1.titleId }) { return d }
        return metas.first
    }

    /// The `nsp_title=` row of a `.nsp` / `.xci` build: the game `titleId` names, when the file holds several applications (a collection's SuperNSP, one base meta
    /// per game) and it is one of them; nil for a file of one game (stage 1 reads it as it always has) or an id the file does not hold (stage 1 then builds the
    /// collection's default game, which `ibuilder_content_meta` lists first, so `primary` names it).  Stage 1 merges that game's own update, never another's.
    static func buildTitle(metas: [PackageMeta], titleId: String?) -> String? {
        let apps = Set(metas.filter { $0.kind == .application }.map(\.titleId))
        guard apps.count >= 2, let t = titleId.flatMap({ UInt64($0, radix: 16) }), apps.contains(t) else { return nil }
        return hex(t)
    }

    /// The import row's « Jeu de base », « Mise à jour v3 », « DLC »; nil for a meta type the app does not name.
    static func label(_ m: PackageMeta) -> String? {
        switch m.kind {
        case .application:
            return m.release > 0 ? String(localized: "Jeu de base v\(m.release)") : String(localized: "Jeu de base")
        case .patch:
            return m.release > 0 ? String(localized: "Mise à jour v\(m.release)") : String(localized: "Mise à jour")
        case .addOn:
            return m.release > 0 ? "DLC v\(m.release)" : "DLC"
        case .other:
            return nil
        }
    }
}

/// A file chosen with « Ajouter un fichier » that lies in the app's own folder (« Sur mon iPhone › iBuilderNX »).  Pure: in the logic tests.
enum PickedFileLogic {
    /// The library shows it already where it is: directly in `games/` (which also unpacks archives), in `imports/` or at the top (games and dump folders only).  Anything else (a `.zip` at the
    /// top, a game in a folder of the player's own) was taken for that too: the picker closed, and nothing was added or said.
    static func isAdopted(relativePath: String, isFolder: Bool) -> Bool {
        let parts = relativePath.split(separator: "/").map(String.init)
        guard let name = parts.last else { return true }
        if parts.count == 2, parts[0].caseInsensitiveCompare("games") == .orderedSame { return true }
        guard parts.count == 1 || (parts.count == 2 && parts[0].caseInsensitiveCompare("imports") == .orderedSame) else { return false }
        return isFolder || ["nsp", "xci", "nsz", "nup"].contains((name as NSString).pathExtension.lowercased())
    }
}

/// The files of the sources that can lend a local game their cover (`RemoteCovers`): those of its file name (any case) and those of its title, in the list's order.
/// Made once for a list, so that a game without a cover does not read every file of every source again.  Pure: in the Swift gate.
struct RemoteCoverIndex {
    private var byName: [String: [Int]] = [:]
    private var byTitle: [String: [Int]] = [:]
    private var titleByIndex: [String?] = []

    init(_ files: [(name: String, titleId: String?)]) {
        titleByIndex.reserveCapacity(files.count)
        for (i, f) in files.enumerated() {
            let rawTid = (f.titleId?.isEmpty == false ? f.titleId : GameTitleFormatter.titleId(in: f.name))?.uppercased()
            let knownTid = (rawTid?.isEmpty == false) ? rawTid : nil
            titleByIndex.append(knownTid)
            byName[Self.fold(f.name), default: []].append(i)
            if let knownTid { byTitle[knownTid, default: []].append(i) }
        }
    }

    func matches(name: String, titleId: String?) -> [Int] {
        let named = byName[Self.fold(name)] ?? []
        guard let t = titleId?.uppercased(), !t.isEmpty else { return named }
        // Only exclude homonymous files whose known title ID belongs to a different title;
        // files without a known title ID continue lending their cover.
        let compatibleNamed = named.filter { i in
            guard let known = titleByIndex[i] else { return true }
            return known == t
        }
        let titled = byTitle[t] ?? []
        if titled.isEmpty { return compatibleNamed }
        let titledSet = Set(titled)
        let extra = compatibleNamed.filter { !titledSet.contains($0) }
        return extra.isEmpty ? titled : titled + extra
    }

    /// Names that `caseInsensitiveCompare` holds equal fold to one text.
    private static func fold(_ s: String) -> String { s.folding(options: .caseInsensitive, locale: nil) }
}

/// A row of the shelf that a running build or download moves (`ShelfItem`).
protocol ShelfLiveRow {
    associatedtype Download: Equatable
    var isBuildingRow: Bool { get }
    var isDownloadingRow: Bool { get }
    /// the source file of the row, the key of its download
    var downloadKey: String? { get }
    var progress: Double { get set }
    var progressText: String? { get set }
    var downloadState: Download? { get set }
}

/// What moves while a build or a download runs, written on the rows the shelf keeps, so that each step does not make the whole list again: the same rows a new list
/// would hold.  Which downloads there are is not this (it changes the rows themselves).  Pure: in the Swift gate.
enum ShelfLiveLogic {
    static func overlay<Row: ShelfLiveRow>(_ rows: inout [Row], buildFraction: Double, downloads: [String: Row.Download],
                                           fraction: (Row.Download) -> Double, line: (Row.Download) -> String) {
        for i in rows.indices {
            let row = rows[i]
            if row.isBuildingRow, row.progress != buildFraction { rows[i].progress = buildFraction }
            // a row holds a state when its file was downloading as the list was made, and the downloads are still those
            guard row.downloadState != nil, let key = row.downloadKey, let st = downloads[key], row.downloadState != st else { continue }
            rows[i].downloadState = st
            if row.isDownloadingRow {
                rows[i].progress = fraction(st)
                rows[i].progressText = line(st)
            }
        }
    }
}

/// Whether a file picked for one of an export's containers is the one the game was built from (pure).
enum ExportContainerLogic {
    enum Refusal: Equatable {
        case unreadable, otherGame, wrongKind
        /// this game's file for that place, but the game's image does not open with it (another version, or keys too old); `partner`: the other
        /// file that image reads, which may be the wrong one
        case notThisBuild(partner: String?)
    }

    /// `metas`: the file's content metas, nil when it is no readable container, empty when the keys could read none. `needs`: what its places ask
    /// for (the game for the base image's first file, the update for its second, a DLC for a DLC image's). `opens`: whether every image that reads
    /// it mounts, nil while one of them lacks another file. A mount settles it (a renamed copy is the same file), else the metas do.
    static func refusal(metas: [PackageMeta]?, title: UInt64, needs: Set<PackageMeta.Kind>, opens: Bool?, partner: String?) -> Refusal? {
        if opens == true { return nil }
        guard let metas else { return .unreadable }
        if !metas.isEmpty {
            let mine = metas.filter { $0.application == title || $0.titleId == title }
            if mine.isEmpty { return .otherGame }
            if !needs.allSatisfy({ kind in mine.contains { $0.kind == kind } }) { return .wrongKind }
        }
        return opens == false ? .notThisBuild(partner: partner) : nil
    }

    /// A file taken before the keys were there is deleted only when they did read it and it is not the one: keys that cannot read it say nothing
    /// about the file, and of two files that do not open an image together either may be the wrong one.
    static func deletesAccepted(_ refusal: Refusal, metas: [PackageMeta]?) -> Bool {
        guard metas?.isEmpty == false else { return false }
        if case .notThisBuild(let partner) = refusal { return partner == nil }
        return true
    }
}

/// Migrates a pre-90da61a8 filename-only local cover (`legacyKey.jpg`) to its title-ID-scoped key (`newKey.jpg`)
/// so existing cached covers (notably `.nup`) stay visible after an update without leaving orphan files (R15-M08).
enum LocalCoverMigrationLogic {
    static func migrateLegacyCover(in dir: URL, from legacyKey: String, to newKey: String) -> URL? {
        guard legacyKey != newKey else { return nil }
        let fm = FileManager.default
        let legacyURL = dir.appendingPathComponent(legacyKey + ".jpg")
        let newURL = dir.appendingPathComponent(newKey + ".jpg")
        guard fm.fileExists(atPath: legacyURL.path) else { return nil }
        if fm.fileExists(atPath: newURL.path) {
            try? fm.removeItem(at: legacyURL)
            return newURL
        }
        do {
            try fm.moveItem(at: legacyURL, to: newURL)
            return newURL
        } catch {
            return legacyURL
        }
    }
}
