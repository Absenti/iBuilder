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

/// Reading `ibuilder_content_meta`'s text, choosing the meta a file stands for, and its label on the import row.  Pure: in the Swift gate.
enum PackageMetaLogic {
    static func hex(_ v: UInt64) -> String { String(format: "%016llX", v) }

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
