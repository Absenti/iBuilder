import Foundation
import ImageIO
import UniformTypeIdentifiers

/// "Exporter en IPA" (docs/EXPORT-LIVECONTAINER.md): the Swift side of `ibuilder_export_*`.
///
/// The work is the Rust crate's (`ibuilder-export`): the layout, the zip, the signatures.  This file owns what only the app
/// knows: which game is exportable, the cover as two PNGs, the free space, the signer (`gameapp_sign_identity`: zsign and the .p12 of
/// the Keychain, which the Rust side never sees), the full image of a DirectArchive game, and the progress the sheet shows.
struct ExportEntitlements: Equatable {
    var increasedMemory: Bool = true
    var extendedVirtualAddressing: Bool = false
    var debuggingMemory: Bool = false

    var flagBits: UInt32 {
        var f = UInt32(IBUILDER_EXPORT_CUSTOM_ENTITLEMENTS)
        if increasedMemory { f |= UInt32(IBUILDER_EXPORT_ENT_INCREASED_MEM) }
        if extendedVirtualAddressing { f |= UInt32(IBUILDER_EXPORT_ENT_EXTENDED_VA) }
        if debuggingMemory { f |= UInt32(IBUILDER_EXPORT_ENT_DEBUG_MEM) }
        return f
    }

    /// What the sheet starts with: the extended address space is on when this app was given it. A game built with it (Ocarina of Time) stops at its start in an app without.
    static var ofThisApp: ExportEntitlements {
        var info = ibuilder_address_space()
        let file = ibuilder_address_space_info(&info) == 0 ? info.extended : -1
        return ExportEntitlements(extendedVirtualAddressing: SigningInspector.current.extendedAddressing(file: file) == true)
    }
}

struct ExportPlanInfo: Equatable {
    var ipa = ""
    var app: Int64 = 0
    var game: Int64 = 0
    var shaders: Int64 = 0
    /// Device pipeline archive bytes counted separately when shaders travel (`pipeline_archive=`).
    var pipelineArchive: Int64 = 0
    var romfs: Int64 = 0
    var total: Int64 = 0
    var needed: Int64 = 0
    var files = 0
    /// The IPA's size with the shader library and without it (the plan weighs both ways, whatever the export is asked for)
    var totalWithShaders: Int64 = 0
    var totalWithoutShaders: Int64 = 0
    /// `full`, `descriptor1` (a .nup: DMSRC001), `descriptor2` (a .nsp/.xci: DMSRC002)
    var romfsKind = ""
    /// What the game's files weigh as a full image (the apparent length of RomFS.img)
    var romfsImageLen: Int64 = 0
    /// the bytes of the add-ons written whole when the game's full image is made (a .nsp/.xci game with prod.keys loaded)
    var aocFullBytes: Int64 = 0
    var containers: [String] = []
    var warnings: [String] = []
    /// A shader library made with « Essentiels » and not finished; how many shaders it holds, and the game's (both 0: the library does not say)
    var shadersPartial = false
    /// The IPA carries the shader translator: what the library lacks is translated during the game.
    var translates = false
    var shadersBuilt = 0
    var shadersInGame = 0
    /// What the Miis and system archives of `Documents/system` weigh (0: the app has none)
    var systemBytes: Int64 = 0

    init() {}

    init(parsing text: String) {
        for line in text.split(separator: "\n") {
            if line.hasPrefix("warning: ") { warnings.append(String(line.dropFirst(9))); continue }
            let kv = line.split(separator: "=", maxSplits: 1, omittingEmptySubsequences: false)
            guard kv.count == 2 else { continue }
            let v = String(kv[1])
            switch kv[0] {
            case "ipa": ipa = v
            case "app": app = Int64(v) ?? 0
            case "game": game = Int64(v) ?? 0
            case "shaders": shaders = Int64(v) ?? 0
            case "pipeline_archive": pipelineArchive = Int64(v) ?? 0
            case "romfs": romfs = Int64(v) ?? 0
            case "aoc_full_bytes": aocFullBytes = Int64(v) ?? 0
            case "total": total = Int64(v) ?? 0
            case "needed": needed = Int64(v) ?? 0
            case "files": files = Int(v) ?? 0
            case "total_with_shaders": totalWithShaders = Int64(v) ?? 0
            case "total_without_shaders": totalWithoutShaders = Int64(v) ?? 0
            case "romfs_kind": romfsKind = v
            case "romfs_image_len": romfsImageLen = Int64(v) ?? 0
            case "containers": containers = Self.containerNames(v)
            case "system_bytes": systemBytes = Int64(v) ?? 0
            case "shaders_partial":
                shadersPartial = true
                let n = v.split(separator: "/").compactMap { Int($0) }
                if n.count == 2, n[0] > 0, n[1] > n[0] { shadersBuilt = n[0]; shadersInGame = n[1] }
            case "translator": translates = v == "1"
            default: break
            }
        }
    }

    /// The names of a `containers` value: separated by `;`, a `;` or a `%` in a name written `%3B` / `%25` (`ibuilder_export::container_list`; older exports wrote them as they are).
    static func containerNames(_ v: String) -> [String] {
        v.split(separator: ";").map { $0.replacingOccurrences(of: "%3B", with: ";").replacingOccurrences(of: "%25", with: "%") }
    }

    /// « Sans RomFS.img » applies: a full image (left out), or a DirectArchive .nsp/.xci game (its full image written beside the IPA).
    var canOmitRomfs: Bool { (romfsKind == "full" && romfs > 0) || romfsKind == "descriptor2" }

    /// The library is not finished: said, and asked about before the export when the exported app has no translator (whether the library is in it or beside it).
    var unfinishedShadersText: String? {
        guard shadersPartial else { return nil }
        if translates {
            return shadersInGame > 0
                ? String(localized: "Bibliothèque de shaders incomplète (\(shadersBuilt.formatted()) sur \(shadersInGame.formatted())) : l'app exportée traduira les shaders qui manquent pendant la partie, avec une courte pause la première fois.")
                : String(localized: "Bibliothèque de shaders incomplète : l'app exportée traduira les shaders qui manquent pendant la partie, avec une courte pause la première fois.")
        }
        guard shadersInGame > 0 else {
            return String(localized: "Bibliothèque de shaders incomplète : l'app exportée ne sait pas traduire les shaders qui manquent, des objets resteront invisibles en jeu. Touche d'abord « Reconstruire » sur la fiche du jeu : ce build la termine.")
        }
        return String(localized: "Bibliothèque de shaders incomplète (\(shadersBuilt.formatted()) sur \(shadersInGame.formatted())) : l'app exportée ne sait pas traduire les shaders qui manquent, des objets resteront invisibles en jeu. Touche d'abord « Reconstruire » sur la fiche du jeu : ce build la termine.")
    }

    /// The core's warnings, without the one `unfinishedShadersText` says in the app's language.
    var otherWarnings: [String] {
        unfinishedShadersText == nil ? warnings : warnings.filter { !$0.hasPrefix("Bibliothèque de shaders incomplète") }
    }

    /// The core's « the game stays in its .nsp / .xci »: the plan is always asked as a reference export, so it does not hold when the image goes with the IPA.
    static func saysGameStaysOut(_ warning: String) -> Bool { warning.hasPrefix("le jeu n'est pas dans l'IPA : importe ") }

    /// A warning of the core in the app's language (the core writes them in French); one this app does not know is shown as it is.
    static func shown(_ warning: String) -> String {
        if saysGameStaysOut(warning) {
            var names = String(warning.dropFirst("le jeu n'est pas dans l'IPA : importe ".count))
            if let end = names.range(of: " dans l'app exportée") { names = String(names[..<end.lowerBound]) }
            let keys = names.contains("(et prod.keys")
            if let from = names.range(of: " (et prod.keys") { names = String(names[..<from.lowerBound]) }
            if names == "son conteneur" {
                return String(localized: "Le jeu n'est pas dans l'IPA : importe son fichier (et prod.keys pour un .nsp ou un .xci) dans l'app exportée, avec ses boutons d'import.")
            }
            names = names.split(separator: ", ").map { $0.hasPrefix("games/") ? String($0.dropFirst(6)) : String($0) }.joined(separator: ", ")
            return keys ? String(localized: "Le jeu n'est pas dans l'IPA : importe \(names) et prod.keys dans l'app exportée, avec ses boutons d'import.")
                        : String(localized: "Le jeu n'est pas dans l'IPA : importe \(names) dans l'app exportée, avec ses boutons d'import.")
        }
        if warning.hasPrefix("les autres programmes du jeu") {
            return String(localized: "Les autres programmes du jeu restent liés à son fichier : importe-le aussi dans l'app exportée (avec prod.keys pour un .nsp ou un .xci).")
        }
        if warning.hasPrefix("ce jeu est une collection") {
            return String(localized: "Ce jeu est une collection : l'app exportée n'emporte que son programme principal, les autres jeux du menu n'y démarrent pas.")
        }
        return warning
    }

    /// What leaving the shader library out saves (the library's own files: its small tables stay).
    var shadersSaved: Int64 { max(0, totalWithShaders - totalWithoutShaders) }

    /// A full image replaces the index the plan counted (`romfs`) by the whole image; « sans les shaders » takes the library off the total.
    /// The plan is always asked WITH the library (`IPAExport.loadPlan`), so `total` and `needed` are the with-shaders figures.
    /// `withSystem`: the Miis and system archives go too.
    func totals(embedding: Bool, withoutShaders: Bool = false, withoutRomfs: Bool = false, withSystem: Bool = false) -> (total: Int64, needed: Int64) {
        let system = withSystem ? systemBytes : 0
        var (t, n) = (total + system, needed + system)
        if withoutRomfs && romfsKind == "full" {
            t = max(0, t - romfs)
            n = max(0, n - romfs)
        } else if withoutRomfs && romfsKind == "descriptor2" {
            // the index stays out of the IPA; the full image is written beside it (`Exports/<game>/RomFS.img`) for the player to import
            t = max(0, t - romfs)
            n = max(0, n - romfs) + romfsImageLen
        } else if embedding, romfsKind == "descriptor2" {
            let extra = max(0, romfsImageLen - romfs)
            // the temporary full image is written first, then copied into the archive: both exist at once
            t += extra
            n += extra * 2
        }
        if (withoutRomfs || embedding) && romfsKind == "descriptor2" {
            // the add-ons are then written whole (no container needed): a temporary image each, then its copy in the archive
            t += aocFullBytes
            n += aocFullBytes * 2
        }
        if withoutShaders {
            // the library leaves the IPA and is written compressed beside it as `Exports/<game>/<id>.shaders.tar`
            let shaderDelta = max(0, total - totalWithoutShaders)
            let packBytes = max(0, shaderDelta - pipelineArchive)
            t = max(0, t - shaderDelta)
            n = ExportCompanionLogic.spaceNeededWithoutShaders(
                needed: n,
                shaderDelta: shaderDelta,
                pipelineArchive: pipelineArchive,
                packRoom: ShaderPackNames.roomToExport(packBytes)
            )
        }
        return (t, n)
    }
}

@MainActor
final class IPAExport: ObservableObject {
    @Published private(set) var plan: ExportPlanInfo?
    @Published private(set) var planError: String?
    /// Shared count of in-flight IPA exports so builds and plays never mutate Documents while an export copies it.
    private static var activeExports = 0
    static var isExporting: Bool { activeExports > 0 }

    @Published private(set) var running = false {
        didSet {
            guard running != oldValue else { return }
            Self.activeExports = max(0, Self.activeExports + (running ? 1 : -1))
            job?.end()
            job = running ? LongJob("export") : nil
        }
    }
    /// the game's slot is being swapped in so that the plan and the export read it (« Préparation du jeu… »)
    @Published private(set) var preparing = false
    @Published private(set) var phase = ""
    @Published private(set) var fraction = 0.0
    @Published private(set) var lines: [String] = []
    @Published private(set) var result: URL?
    @Published private(set) var resultSize: Int64 = 0
    @Published private(set) var resultNotes: [String] = []
    @Published private(set) var resultOmittedRomfs = false
    /// The RomFS.img the exported app asks for (« Sans RomFS.img »), in the game's export folder (`companionDir`).
    @Published private(set) var resultRomfs: URL?
    /// The `<id>.shaders.tar` the exported app asks for (« Sans les shaders »), in the game's export folder.
    @Published private(set) var resultShaderPack: URL?
    /// `Exports/<game>/` when the exported app needs a file from it.
    @Published private(set) var resultFolder: URL?
    @Published private(set) var resultCompletedAt: Date?
    @Published private(set) var failure: String?
    private var cancelFlag: CancelFlag?
    private var job: LongJob?
    private var startedAt = Date()

    nonisolated static var exportsDir: URL { Engine.documents.appendingPathComponent("Exports", isDirectory: true) }

    /// `Exports/<game>/`: the files an export « sans RomFS.img » or « sans les shaders » leaves out of the IPA, named as the exported app
    /// imports them (`RomFS.img`, `<id>.shaders.tar`). The exported app names the same folder in its instructions (`ExportedGame.companionFolderName`).
    nonisolated static func companionDir(for game: GameEntry, name: String? = nil) -> URL {
        let folder = ExportedGame.companionFolderName(name: name ?? game.name, titleId: game.id)
        return exportsDir.appendingPathComponent(folder, isDirectory: true)
    }

    /// The full image while the export writes it; `RomFS.img` once the IPA is written.
    nonisolated static let newRomfsName = ".RomFS.img.new"

    /// The last session was ended during an export (`sweepKilledExport` found what it left): said once in the library, or the player looks for a pack or an IPA that is not whole.
    nonisolated(unsafe) static var interruptedAtLaunch = false

    static var interruptedText: String {
        String(localized: "Un export a été interrompu : ses fichiers incomplets ont été supprimés. Refais-le et garde l'app ouverte jusqu'au bout.")
    }

    /// At launch (no export runs yet): what an export was writing when the app was killed, several GB of files that are not whole.
    nonisolated static func sweepKilledExport() {
        let fm = FileManager.default
        func sweep(_ dir: URL, inGameFolder: Bool) -> [String] {
            var gone: [String] = []
            for name in (try? fm.contentsOfDirectory(atPath: dir.path)) ?? []
            where ExportCompanionLogic.isKilledExportLeftover(name, inGameFolder: inGameFolder) {
                if (try? fm.removeItem(at: dir.appendingPathComponent(name))) != nil { gone.append(name) }
            }
            return gone
        }
        var gone = sweep(exportsDir, inGameFolder: false)
        for dir in (try? fm.contentsOfDirectory(at: exportsDir, includingPropertiesForKeys: [.isDirectoryKey], options: [.skipsHiddenFiles])) ?? []
        where (try? dir.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true {
            let here = sweep(dir, inGameFolder: true)
            if !here.isEmpty { removeFolderIfDone(dir) }
            gone += here
        }
        interruptedAtLaunch = !gone.isEmpty
        if !gone.isEmpty { RunJournal.app("export : l'app a été fermée pendant un export, fichiers incomplets supprimés : \(gone.joined(separator: ", "))") }
    }

    /// Removes a file written for the export folder (and its line of `.ipa-export.tsv`), and the folder when nothing else is left in it.
    nonisolated static func discardCompanion(_ url: URL) {
        let fm = FileManager.default
        try? fm.removeItem(at: url)
        noteCompanion(url, written: false)
        removeFolderIfDone(url.deletingLastPathComponent())
    }

    /// `Exports/<game>/` goes once nothing but its `.ipa-export.tsv` is left in it (a file noted there was removed by hand).
    nonisolated static func removeFolderIfDone(_ dir: URL) {
        guard let names = try? FileManager.default.contentsOfDirectory(atPath: dir.path),
              names.allSatisfy({ $0 == ExportCompanionLogic.recordName }) else { return }
        try? FileManager.default.removeItem(at: dir)
    }

    /// How a file is now, for `.ipa-export.tsv` (nil: not there).
    nonisolated static func companionStamp(_ url: URL) -> ExportCompanionLogic.Stamp? {
        guard let a = try? FileManager.default.attributesOfItem(atPath: url.path), (a[.type] as? FileAttributeType) == .typeRegular,
              let size = (a[.size] as? NSNumber)?.int64Value, let date = a[.modificationDate] as? Date else { return nil }
        return ExportCompanionLogic.Stamp(size: size, mtimeMs: Int64((date.timeIntervalSince1970 * 1000).rounded()))
    }

    private nonisolated static let companionLock = NSLock()

    /// The files the IPA export wrote in `folder`, as it wrote them (caller must hold `companionLock`).
    private nonisolated static func companionRecordUnlocked(_ folder: URL) -> [String: ExportCompanionLogic.Stamp] {
        let text = (try? String(contentsOf: folder.appendingPathComponent(ExportCompanionLogic.recordName), encoding: .utf8)) ?? ""
        return ExportCompanionLogic.parseRecord(text)
    }

    /// The files the IPA export wrote in `folder`, as it wrote them.
    nonisolated static func companionRecord(_ folder: URL) -> [String: ExportCompanionLogic.Stamp] {
        companionLock.lock()
        defer { companionLock.unlock() }
        return companionRecordUnlocked(folder)
    }

    /// Notes in `.ipa-export.tsv` that the export just wrote `url` (`written`), or forgets it. The record goes when it lists nothing.
    nonisolated static func noteCompanion(_ url: URL, written: Bool) {
        companionLock.lock()
        defer { companionLock.unlock() }
        let folder = url.deletingLastPathComponent()
        let file = folder.appendingPathComponent(ExportCompanionLogic.recordName)
        var record = companionRecordUnlocked(folder)
        let name = url.lastPathComponent, now = written ? companionStamp(url) : nil
        if record[name] == now { return }
        record[name] = now
        if record.isEmpty {
            try? FileManager.default.removeItem(at: file)
        } else {
            try? Data(ExportCompanionLogic.formatRecord(record).utf8).write(to: file, options: .atomic)
        }
    }

    /// The export wrote `url` and it was not replaced since (a pack shared from the game page and saved there is not).
    nonisolated static func writtenByExport(_ url: URL) -> Bool {
        companionLock.lock()
        defer { companionLock.unlock() }
        guard let now = companionStamp(url) else { return false }
        return companionRecordUnlocked(url.deletingLastPathComponent())[url.lastPathComponent] == now
    }

    /// After the IPA: what goes beside it in `Exports/<game>/`. A full RomFS.img already in Documents is hard-linked (same volume: no copy,
    /// no space), else copied; the shader library is packed as `<id>.shaders.tar`. Files of an earlier export that this one does not ask for go.
    nonisolated static func writeCompanions(game: GameEntry, folder: URL, romfs: URL?, linkRomfsFrom: URL?, shaders: Bool, cancel: CancelFlag,
                                            phase: @escaping @Sendable (String, Double) -> Void) async -> (romfs: URL?, pack: URL?, notes: [String]) {
        let fm = FileManager.default
        var notes: [String] = []
        var romfsOut = romfs
        let romfsDest = folder.appendingPathComponent("RomFS.img")
        let packDest = folder.appendingPathComponent("\(game.id.uppercased()).shaders.tar")
        try? fm.createDirectory(at: folder, withIntermediateDirectories: true)
        if let src = linkRomfsFrom {
            try? fm.removeItem(at: romfsDest)
            do {
                try fm.linkItem(at: src, to: romfsDest)
                romfsOut = romfsDest
                noteCompanion(romfsDest, written: true)
            } catch {
                do {
                    try fm.copyItem(at: src, to: romfsDest)
                    romfsOut = romfsDest
                    noteCompanion(romfsDest, written: true)
                } catch {
                    romfsOut = src
                    notes.append(String(localized: "RomFS.img n'a pas pu être placé dans le dossier d'export : utilise « Enregistrer RomFS.img »."))
                }
            }
        } else if let r = romfs {
            // same folder: a rename, never a copy
            if rename(r.path, romfsDest.path) == 0 {
                romfsOut = romfsDest
                noteCompanion(romfsDest, written: true)
            }
        } else if writtenByExport(romfsDest) {
            try? fm.removeItem(at: romfsDest)
            noteCompanion(romfsDest, written: false)
        }
        var packOut: URL?
        if shaders {
            let label = String(localized: "pack de shaders")
            phase(label, 0)
            // the pack that is there stays until the new one takes its place (the core writes it aside, then renames it over): cancelled or failed, the player still has it.  It goes first
            // only when both do not fit, and only if an export wrote it: one the player saved there from the game page stays, and the export then says it has no room
            if !ShaderPackTransfer.hasRoomToExport(titleID: game.id, flags: game.flags), writtenByExport(packDest) { discardCompanion(packDest) }
            switch await ShaderPackTransfer.exportPack(titleID: game.id, flags: game.flags, to: packDest, cancel: cancel, progress: { phase(label, $0) }) {
            case .success(let url):
                packOut = url
                noteCompanion(url, written: true)
            case .failure(let error):
                // nothing to remove: the core takes its own `.part` away, and what is at `packDest` is not from this run
                notes.append(String(localized: "Pack de shaders non créé : \(error.localizedDescription) Partage-le depuis la fiche du jeu."))
            }
        } else if writtenByExport(packDest) {
            // the pack of an earlier export « sans les shaders »; one the user saved there from the game page stays
            discardCompanion(packDest)
        }
        removeFolderIfDone(folder)
        return (romfsOut, packOut, notes)
    }

    /// The one game the last build left in Documents (the framework, `extract/` and the profile are its): only it can be exported.
    nonisolated static func exportableGameId() -> String? {
        var buf = [CChar](repeating: 0, count: 64)
        guard ibuilder_export_built_game(Engine.documents.path, &buf, 64) == 0 else { return nil }
        return String(cString: buf)
    }

    /// The OTA engine host the next build/export is assembled with (`HostStore`), or nil for the bundled one.
    nonisolated static func activeHost() -> (sha: String, label: String)? {
        guard let st = HostStore.state(), !st.active.isEmpty,
              let e = st.entries.first(where: { $0.id == st.active }), !e.bundled else { return nil }
        return (e.id, e.title.isEmpty ? e.label : e.title)
    }

    nonisolated static func shaderPack(for game: GameEntry) -> URL {
        Engine.documents.appendingPathComponent("shaders", isDirectory: true)
            .appendingPathComponent(Engine.cacheDir(word: game.flags), isDirectory: true)
            .appendingPathComponent(game.id, isDirectory: true)
    }

    // MARK: - The C options (strings owned here, freed together)

    private final class COptions {
        var raw = ibuilder_export_options()
        private var owned: [UnsafeMutablePointer<CChar>] = []
        func str(_ s: String) -> UnsafePointer<CChar> {
            let p = strdup(s)!
            owned.append(p)
            return UnsafePointer(p)
        }
        deinit { owned.forEach { free($0) } }
    }

    private func options(game: GameEntry, customName: String? = nil, signing: ExportSettings.Signing, fullImage: URL?, icons: (URL?, URL?),
                         sink: Sink?, withoutShaders: Bool = false, withoutRomfs: Bool = false, withSystem: Bool = false, entitlements: ExportEntitlements = ExportEntitlements()) -> COptions {
        let c = COptions()
        c.raw.struct_size = UInt32(MemoryLayout<ibuilder_export_options>.size)
        c.raw.app_bundle = c.str(Bundle.main.bundlePath)
        c.raw.documents_dir = c.str(Engine.documents.path)
        c.raw.out_dir = c.str(Self.exportsDir.path)
        c.raw.title_id = c.str(game.id)
        c.raw.game_name = c.str(customName ?? game.name)
        c.raw.shader_pack = c.str(Self.shaderPack(for: game).path)
        if let fullImage { c.raw.full_image = c.str(fullImage.path) }
        if let a = icons.0 { c.raw.icon_2x = c.str(a.path) }
        if let b = icons.1 { c.raw.icon_3x = c.str(b.path) }
        if signing == .certificate {
            c.raw.flags |= UInt32(IBUILDER_EXPORT_IDENTITY)
            c.raw.sign = gameapp_sign_identity
        }
        c.raw.flags |= UInt32(IBUILDER_EXPORT_KEEP_BRIDGE)   // a library is never sure to hold every shader the game asks for: the exported app translates them as this one does
        if withoutShaders { c.raw.flags |= UInt32(IBUILDER_EXPORT_NO_SHADERS) }
        if withoutRomfs { c.raw.flags |= UInt32(IBUILDER_EXPORT_NO_ROMFS) }
        if withSystem { c.raw.flags |= UInt32(IBUILDER_EXPORT_SYSTEM) }
        c.raw.flags |= entitlements.flagBits
        c.raw.free_bytes = Engine.freeBytes
        // The engine host in force: the chain stamped the game with a framework id that has the active OTA host folded in
        // (`HostStore.frameworkId`), so the export compares with THAT id (not the bundle's plain one) and the IPA carries it.
        c.raw.expected_framework_id = c.str(FrameworkCheck.appIdentity.frameworkId)
        if let host = Self.activeHost() {
            c.raw.host_sha = c.str(host.sha)
            c.raw.host_label = c.str(host.label)
        }
        if let sink {
            let user = Unmanaged.passUnretained(sink).toOpaque()
            c.raw.log = { user, _, line in
                guard let user, let line else { return }
                let s = String(cString: line)
                Unmanaged<Sink>.fromOpaque(user).takeUnretainedValue().log(s)
            }
            c.raw.log_user = user
            c.raw.progress = { user, _, _, text, fraction in
                guard let user else { return }
                Unmanaged<Sink>.fromOpaque(user).takeUnretainedValue().progress(text.map { String(cString: $0) } ?? "", fraction)
            }
            c.raw.progress_user = user
        }
        return c
    }

    /// Where the callbacks (any thread) land: the main actor's published state.
    private final class Sink {
        weak var owner: IPAExport?
        init(_ o: IPAExport) { owner = o }
        func log(_ s: String) {
            DispatchQueue.main.async { [weak owner] in owner?.append(s) }
        }
        func progress(_ phase: String, _ fraction: Double) {
            DispatchQueue.main.async { [weak owner] in owner?.setProgress(phase, fraction) }
        }
    }

    fileprivate func append(_ s: String) {
        lines.append(s)
        if lines.count > 60 { lines.removeFirst(lines.count - 60) }
    }
    fileprivate func setProgress(_ p: String, _ f: Double) {
        switch p {
        case "romfs": phase = String(localized: "image complète des fichiers du jeu")
        case "signature": phase = String(localized: "signature des exécutables")
        case "archive": phase = String(localized: "écriture de l'archive")
        default: phase = p
        }
        fraction = f
    }

    // MARK: - Plan

    func loadPlan(game: GameEntry, signing: ExportSettings.Signing, customName: String? = nil) async {
        plan = nil
        planError = nil
        let needs = await Task.detached(priority: .userInitiated) { BuildSlots.needsActivation(game.id) }.value
        if needs {
            preparing = true
            let outcome = await BuildSlots.ensureActive(titleID: game.id)
            preparing = false
            if case .failed(let why) = outcome { planError = why; return }
        }
        let c = options(game: game, customName: customName, signing: signing, fullImage: nil, icons: (nil, nil), sink: nil)
        let text: (Int32, String) = await Task.detached(priority: .userInitiated) {
            // with prod.keys loaded the export writes a .nsp/.xci game's add-ons whole: the plan then names no container for them
            _ = Engine.loadDirectKeys(reason: "export")
            return CoreTextLogic.read(first: 16384) { ibuilder_export_plan(&c.raw, $0, $1) }
        }.value
        if text.0 < 0 {
            planError = text.1.isEmpty ? String(localized: "plan d'export impossible (\(text.0))") : text.1
        } else {
            plan = ExportPlanInfo(parsing: text.1)
        }
    }

    // MARK: - Export

    /// `embed`: write the game's files into the IPA as a full image (a DirectArchive game: read through its container and the
    /// keys, written to a temporary file, copied into the archive, removed).
    /// `withoutShaders`: « Sans les shaders »: the IPA does not carry the shader library (`IBUILDER_EXPORT_NO_SHADERS`).
    /// `withoutRomfs`: « Sans RomFS.img » (`IBUILDER_EXPORT_NO_ROMFS`): the IPA carries no game image; a DirectArchive game's full
    /// image is written beside it (`companionDir`) so that the exported app needs only that RomFS.img, never the container nor the keys.
    /// `withSystem`: the Miis and system archives of this app go too (`IBUILDER_EXPORT_SYSTEM`).
    /// `nasLink`: « Sauvegarde NAS », the NAS the exported app sends its saves to: written into the game's folder only while the IPA is
    /// written (`NASLink.url`), removed whatever the outcome.
    func start(game: GameEntry, signing: ExportSettings.Signing, embed: Bool, withoutShaders: Bool = false, withoutRomfs: Bool = false, withSystem: Bool = false, entitlements: ExportEntitlements = ExportEntitlements(), nasLink: NASLink? = nil, customName: String? = nil) {
        guard !running, !preparing else { return }
        running = true
        failure = nil
        result = nil
        resultNotes = []
        resultOmittedRomfs = false
        resultRomfs = nil
        resultShaderPack = nil
        resultFolder = nil
        resultCompletedAt = nil
        lines = []
        phase = String(localized: "préparation")
        fraction = 0
        ibuilder_export_reset_cancel()
        startedAt = Date()
        RunJournal.app("export IPA : début, \(game.id)\(withoutShaders ? ", sans les shaders" : "")\(withoutRomfs ? ", sans RomFS.img" : "")")
        let sessionCancel = CancelFlag()
        cancelFlag = sessionCancel
        let sink = Sink(self)
        let kind = plan?.romfsKind ?? ""
        let didOmitRomfs = withoutRomfs && (kind == "full" || kind == "descriptor2")
        let exportName = customName ?? game.name
        let folder = Self.companionDir(for: game, name: exportName)
        // written under another name: an export that fails or is cancelled leaves the RomFS.img of the earlier one (`writeCompanions` puts it in its place)
        let besideImage = withoutRomfs && kind == "descriptor2" ? folder.appendingPathComponent(Self.newRomfsName) : nil
        let romfsRoom = (plan?.needed ?? 0) + (plan?.romfsImageLen ?? 0) + (withSystem ? plan?.systemBytes ?? 0 : 0)
        // a game whose RomFS.img is already a full image: linked into the folder once the IPA is written
        let linkRomfs = withoutRomfs && kind == "full" ? Engine.documents.appendingPathComponent("extract/RomFS.img") : nil
        Task.detached(priority: .userInitiated) { [self] in
            var full: URL?
            var rc: Int32 = 0
            var text = ""
            // the export reads Documents: the game must be the one in it (a slot swapped in, off the main thread; a no-op for the active game)
            if case .failed(let why) = BuildSlots.activate(titleID: game.id) {
                await MainActor.run { self.finish(failure: why) }
                return
            }
            if sessionCancel.isSet {
                await MainActor.run { self.finish(failure: String(localized: "export annulé")) }
                return
            }
            await SeedLists.shared.beforeExport(game.id, pack: Self.shaderPack(for: game), stopped: { sessionCancel.isSet })
            let tmpImage = Self.exportsDir.appendingPathComponent(".export-romfs-\(game.id).img")
            let icons = Self.writeIcons(for: game)
            defer {
                try? FileManager.default.removeItem(at: tmpImage)
                [icons.0, icons.1].compactMap { $0 }.forEach { try? FileManager.default.removeItem(at: $0) }
                withExtendedLifetime(sink) {}
            }
            // the full image: into the IPA (`embed`), or beside it as the RomFS.img the exported app imports (`withoutRomfs`)
            let imagePath: URL? = besideImage ?? (embed && kind == "descriptor2" ? tmpImage : nil)
            if let imagePath {
                try? FileManager.default.createDirectory(at: imagePath.deletingLastPathComponent(), withIntermediateDirectories: true)
                try? FileManager.default.removeItem(at: imagePath)
                // no room for both: the image of the earlier export goes first
                if besideImage != nil {
                    let old = folder.appendingPathComponent("RomFS.img")
                    let free = (try? FileManager.default.attributesOfFileSystem(forPath: folder.path)[.systemFreeSize] as? NSNumber)?.int64Value
                    if let free, free < romfsRoom, Self.writtenByExport(old) {
                        try? FileManager.default.removeItem(at: old)
                        Self.noteCompanion(old, written: false)
                    }
                }
                await MainActor.run { self.phase = String(localized: "image complète des fichiers du jeu"); _ = Engine.loadDirectKeys(reason: "export") }
                if sessionCancel.isSet {
                    if let besideImage { Self.discardCompanion(besideImage) }
                    await MainActor.run { self.finish(failure: String(localized: "export annulé")) }
                    return
                }
                var buf = [CChar](repeating: 0, count: 2048)
                let o = await self.options(game: game, customName: exportName, signing: signing, fullImage: nil, icons: (nil, nil), sink: sink)
                let r = ibuilder_export_full_image(Engine.documents.path, imagePath.path, o.raw.log, o.raw.log_user,
                                                    o.raw.progress, o.raw.progress_user, &buf, 2048)
                if r != 0 {
                    let why = String(cString: buf)
                    if let besideImage { Self.discardCompanion(besideImage) }
                    await MainActor.run { self.finish(failure: why.isEmpty ? String(localized: "image complète impossible (\(r))") : why) }
                    return
                }
                full = imagePath
            }
            if sessionCancel.isSet {
                if let besideImage { Self.discardCompanion(besideImage) }
                await MainActor.run { self.finish(failure: String(localized: "export annulé")) }
                return
            }
            let o = await self.options(game: game, customName: exportName, signing: signing, fullImage: full, icons: icons, sink: sink, withoutShaders: withoutShaders, withoutRomfs: withoutRomfs, withSystem: withSystem, entitlements: entitlements)
            // the NAS link travels in the game's folder (`documents/games/<id>/`) and is removed as soon as the IPA is written
            let linkFile = NASLink.url(titleID: game.id)
            try? FileManager.default.removeItem(at: linkFile)
            if let nasLink, !nasLink.write(to: linkFile) {
                await MainActor.run { self.append(String(localized: "NAS des sauvegardes : écriture impossible, l'IPA part sans elle")) }
            }
            // the IPAs there before: the new one takes the name of the last export of this game, and then the place of that file
            let before = Set((try? FileManager.default.contentsOfDirectory(atPath: Self.exportsDir.path)) ?? [])
            // the add-ons of a .nsp/.xci game are written whole with these keys, so the exported app needs neither their container nor prod.keys
            _ = Engine.loadDirectKeys(reason: "export")
            do {
                defer { try? FileManager.default.removeItem(at: linkFile) }
                var buf = [CChar](repeating: 0, count: 32768)
                rc = ibuilder_export_ipa(&o.raw, &buf, 32768)
                text = String(cString: buf)
            }
            let (code, report) = (rc, text)
            // an incomplete report has no IPA to go with the image written beside it
            let wroteIPA = code == 0 && report.split(separator: "\n").contains { $0.hasPrefix("ipa=") }
            var companions: (romfs: URL?, pack: URL?, notes: [String]) = (nil, nil, [])
            if wroteIPA {
                companions = await Self.writeCompanions(game: game, folder: folder, romfs: besideImage, linkRomfsFrom: linkRomfs,
                                                        shaders: withoutShaders, cancel: sessionCancel) { p, f in
                    DispatchQueue.main.async { [weak self] in self?.setProgress(p, f) }
                }
            } else if let besideImage {
                Self.discardCompanion(besideImage)
            }
            // « Annuler l'export » during the files beside the IPA: nothing of this export stays, unless its IPA has already replaced an earlier one.  That one is gone, the new one is whole:
            // removed too, the player was left with nothing of either
            if wroteIPA && sessionCancel.isSet {
                let written = report.split(separator: "\n").filter { $0.hasPrefix("ipa=") }.map { String($0.dropFirst(4)) }
                if written.contains(where: { before.contains(($0 as NSString).lastPathComponent) }) {
                    await MainActor.run {
                        self.finish(failure: String(localized: "Export annulé. L'IPA avait déjà remplacé l'ancienne : elle est gardée, mais les fichiers à côté d'elle peuvent être ceux de l'export d'avant. Relance l'export pour le finir."))
                    }
                    return
                }
                for path in written { try? FileManager.default.removeItem(atPath: path) }
                if let r = companions.romfs, r.deletingLastPathComponent().standardizedFileURL == folder.standardizedFileURL { Self.discardCompanion(r) }
                if let p = companions.pack { Self.discardCompanion(p) }
                await MainActor.run { self.finish(failure: String(localized: "export annulé")) }
                return
            }
            let done = companions
            await MainActor.run {
                if code == 0 {
                    self.finish(report: report, omittedRomfs: didOmitRomfs)
                    if self.result != nil {
                        self.resultRomfs = done.romfs
                        self.resultShaderPack = done.pack
                        // the folder only when a file really is in it (a RomFS.img that could not be placed stays in extract/)
                        self.resultFolder = [done.romfs, done.pack].compactMap { $0 }
                            .first { $0.deletingLastPathComponent().standardizedFileURL == folder.standardizedFileURL }
                            .map { $0.deletingLastPathComponent() }
                        self.resultNotes += done.notes
                    }
                } else { self.finish(failure: report.isEmpty ? String(localized: "export impossible (\(code))") : report) }
            }
        }
    }

    func cancel() {
        guard running else { return }
        cancelFlag?.set()
        ibuilder_export_cancel()
        phase = String(localized: "annulation…")
    }

    private func finish(report: String, omittedRomfs: Bool) {
        var path = ""
        var notes: [String] = []
        var signedNoted = false
        for line in report.split(separator: "\n") {
            if line.hasPrefix("ipa=") { path = String(line.dropFirst(4)) }
            else if line.hasPrefix("warning: ") { notes.append(String(line.dropFirst(9))) }
            else if line.hasPrefix("signed\t") {
                let f = line.split(separator: "\t")
                if f.count >= 4, !signedNoted {
                    signedNoted = true
                    notes.append(String(localized: "signé : \(String(f[3]))"))
                }
            }
        }
        guard !path.isEmpty else {
            finish(failure: String(localized: "rapport d'export incomplet"))
            return
        }
        result = URL(fileURLWithPath: path)
        resultSize = (try? FileManager.default.attributesOfItem(atPath: path)[.size] as? Int64) ?? 0
        resultNotes = notes
        resultOmittedRomfs = omittedRomfs
        resultCompletedAt = Date()
        cancelFlag = nil
        running = false
        fraction = 1
        phase = String(localized: "terminé")
        RunJournal.app("export IPA : terminé en \(Int(Date().timeIntervalSince(startedAt))) s, \(byteText(resultSize))")
    }

    private func finish(failure message: String) {
        failure = message
        RunJournal.app("export IPA : arrêté après \(Int(Date().timeIntervalSince(startedAt))) s, \(message)")
        cancelFlag = nil
        running = false
        phase = ""
    }

    // MARK: - The cover as the two icons iOS reads (120 and 180 px PNG)

    nonisolated private static func writeIcons(for game: GameEntry) -> (URL?, URL?) {
        guard let jpeg = game.icon, let src = CGImageSourceCreateWithData(jpeg as CFData, nil),
              let image = CGImageSourceCreateImageAtIndex(src, 0, nil) else { return (nil, nil) }
        let dir = FileManager.default.temporaryDirectory
        func png(_ size: Int, _ name: String) -> URL? {
            let space = CGColorSpaceCreateDeviceRGB()
            guard let ctx = CGContext(data: nil, width: size, height: size, bitsPerComponent: 8, bytesPerRow: size * 4,
                                      space: space, bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue) else { return nil }
            ctx.interpolationQuality = .high
            // fill the square: the cover is cropped to the centre, never stretched
            let w = CGFloat(image.width), h = CGFloat(image.height), s = CGFloat(size)
            let scale = max(s / w, s / h)
            ctx.draw(image, in: CGRect(x: (s - w * scale) / 2, y: (s - h * scale) / 2, width: w * scale, height: h * scale))
            guard let out = ctx.makeImage() else { return nil }
            let url = dir.appendingPathComponent("\(game.id)-\(name)")
            guard let dest = CGImageDestinationCreateWithURL(url as CFURL, UTType.png.identifier as CFString, 1, nil) else { return nil }
            CGImageDestinationAddImage(dest, out, nil)
            return CGImageDestinationFinalize(dest) ? url : nil
        }
        return (png(120, "GameIcon60x60@2x.png"), png(180, "GameIcon60x60@3x.png"))
    }
}
