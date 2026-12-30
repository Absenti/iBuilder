import Foundation
import SwiftUI

/// « Écarter le build partiel »: a game whose build was paused part-way gives back what that build made (`PartialDiscard` of the reference app, 0088).
///
/// What a paused build leaves, in this app: `extract/` (the container read into ExeFS and the RomFS image or its DirectArchive index, the rewrite, the flat
/// modules), the shader work folder (`shaders/<cache>/<TITLE ID>.work` with its pause marker), a half-assembled `DmGameProbe.framework`, the extraction marker
/// and `profile.tsv`.  The discard removes exactly those, off the main thread, after asking with their size.
///
/// It never touches: `shadercache/` (every finished shader stays, a new build reuses it), `games/<id>/` (settings, saves, cover, mods, DLC), the game file,
/// its update, a finished build of another game (a framework with its stamp).  It is refused, with the reason on screen, while that build runs or is pausing
/// (« mets-le d'abord en pause »), while another build or the game runs (`extract/` may be that one's), and for a game that is not paused.
@MainActor
enum PartialBuild {
    enum Offer: Equatable {
        case none
        case offered
        case refused(String)
    }

    static var title: String { String(localized: "Écarter le build partiel") }
    static var keeps: String { keeps(hasSlot: false) }
    static func keeps(hasSlot: Bool) -> String {
        if hasSlot {
            return String(localized: "Les shaders terminés restent dans le cache (jusqu'à 2 Go) ; réglages, sauvegardes et mods ne sont pas touchés. La version déjà construite du jeu est gardée.")
        }
        return String(localized: "Chaque shader terminé reste dans le cache de shaders (un nouveau build le réutilise) ; les réglages, sauvegardes, couverture et mods du jeu ne sont pas touchés. Le jeu redevient « pas construit ».")
    }
    /// Posted when a cancelled build's files are gone: the library shows the game « pas construit ».
    static let discarded = Notification.Name("PartialBuild.discarded")
    /// True while a background partial-build discard is deleting files in Documents.  Read off the main thread too (`BuildSlots.blocker`).
    nonisolated static var isDiscarding: Bool {
        discardLock.lock(); defer { discardLock.unlock() }
        return discarding
    }
    nonisolated private static let discardLock = NSLock()
    nonisolated(unsafe) private static var discarding = false
    nonisolated private static func setDiscarding(_ on: Bool) {
        discardLock.lock(); defer { discardLock.unlock() }
        discarding = on
    }

    static func offer(for item: ShelfItem, chain: ChainRunner, playing: Bool = false) -> Offer {
        switch item.state {
        case .building:
            return .refused(String(localized: "Il se construit : mets-le d'abord en pause, puis écarte-le."))
        case .paused:
            if chain.running { return .refused(String(localized: "Un autre build tourne : écarte celui-ci quand il sera terminé.")) }
            if playing { return .refused(String(localized: "Un jeu tourne : écarte ce build quand il sera fermé.")) }
            return .offered
        default:
            // After an app restart `pausedContainer` is empty, but the paused files on disk still block slot swaps.
            if let tid = item.titleId?.uppercased(), BuildSlots.pausedOwner() == tid {
                if chain.running { return .refused(String(localized: "Un autre build tourne : écarte celui-ci quand il sera terminé.")) }
                if playing { return .refused(String(localized: "Un jeu tourne : écarte ce build quand il sera fermé.")) }
                return .offered
            }
            return .none
        }
    }

    /// What goes, as URLs (nothing is touched here).
    struct Plan {
        var folders: [URL]
        var files: [URL]
        /// `extract/` is this game's (the profile it holds is this game's, or says nothing)
        var extractIsThis: Bool
    }

    static func plan(for item: ShelfItem) -> Plan { plan(titleId: item.titleId) }

    static func plan(titleId: String?) -> Plan {
        let docs = Engine.documents
        let fm = FileManager.default
        let tid = titleId?.uppercased()
        // the extraction on disk is this build's unless its profile names another title
        var extractIsThis = true
        if let tid, let text = Engine.readCappedString(at: docs.appendingPathComponent("profile.tsv"), maxBytes: 1_048_576),
           let line = text.split(separator: "\n").first(where: { $0.hasPrefix("title_id\t") }) {
            let other = line.split(separator: "\t").dropFirst().first.map { String($0).uppercased() } ?? ""
            extractIsThis = other.isEmpty || other == tid
        }
        // A finished build is whole in Documents (the chain removes its stamp when a build starts): a rebuild paused before the chain began made nothing
        // here, and `extract/`, the profile and the work folders are what that build plays from and is re-assembled from
        let finished = fm.fileExists(atPath: docs.appendingPathComponent("gameapp.framework").path)
        if finished, extractIsThis { return Plan(folders: [], files: [], extractIsThis: false) }
        var folders: [URL] = []
        var files: [URL] = []
        if extractIsThis {
            folders.append(docs.appendingPathComponent("extract"))
            files += ["gameapp.extracted", "profile.tsv"].map { docs.appendingPathComponent($0) }
        }
        // the shader work folder of every cache profile (`shaders/classic_v1/<id>.work`, `bindless_v1`)
        if let tid {
            let shaders = docs.appendingPathComponent("shaders")
            folders.append(shaders.appendingPathComponent("\(tid).work"))
            for sub in (try? fm.contentsOfDirectory(at: shaders, includingPropertiesForKeys: nil)) ?? [] {
                folders.append(sub.appendingPathComponent("\(tid).work"))
            }
        }
        // a half-assembled framework: the finished one of a build carries its stamp (the chain removes the stamp when a build starts)
        if !finished {
            folders.append(docs.appendingPathComponent("DmGameProbe.framework"))
        }
        return Plan(folders: folders.filter { fm.fileExists(atPath: $0.path) }, files: files.filter { fm.fileExists(atPath: $0.path) },
                    extractIsThis: extractIsThis)
    }

    /// The shaders the paused build translated, from its last stage text (`… (1234/5009 shaders)`); 0 before the shader step; -1 when it says nothing.
    static func shadersDone(from stageText: String) -> Int {
        guard !stageText.isEmpty else { return -1 }
        if let r = stageText.range(of: #"\((\d+)/\d+ shaders\)"#, options: .regularExpression) {
            let digits = stageText[r].dropFirst().prefix { $0.isNumber }
            return Int(digits) ?? -1
        }
        return -1
    }

    static func note(extractBytes: Int64, shaders: Int, extractIsThis: Bool, hasSlot: Bool = false) -> String {
        var parts: [String] = []
        if extractIsThis { parts.append(String(localized: "le jeu extrait (\(byteText(extractBytes)))")) }
        parts.append(String(localized: "la réécriture"))
        if shaders > 0 { parts.append(String(localized: "les \(shaders.formatted()) shaders traduits jusque-là")) }
        else if shaders < 0 { parts.append(String(localized: "les shaders traduits jusque-là")) }
        // « A, B et C »: the list is joined the way the language does it
        let list = ListFormatter.localizedString(byJoining: parts)
        let head = extractIsThis ? String(localized: "Supprime \(list) ; le fichier du jeu reste.")
                                 : String(localized: "Supprime \(list) (le jeu extrait est celui d'un autre build : il reste) ; le fichier du jeu reste.")
        return head + "\n" + keeps(hasSlot: hasSlot)
    }

    /// A cancelled build (rc 130) gives back what it made, as the chain's contract asks (`stop.rs`: « the caller then removes the partial build »), so it is
    /// not left looking paused and holding the slots.  Only when the chain got as far as removing the finished build's stamp: a cancel before that left
    /// the playable build whole, and its files stay.  Also what goes with a killed build the player dismisses, or with the deleted file of a paused one.
    static func discardAfterCancel(titleId: String?, why: String = "build annulé") {
        if let titleId { HeatGate.shared.forget(titleId: titleId) }
        guard !isDiscarding, !FileManager.default.fileExists(atPath: Engine.documents.appendingPathComponent("gameapp.framework").path) else { return }
        let p = plan(titleId: titleId)
        setDiscarding(true)
        RunJournal.app("\(why) : retire le build partiel (\(p.folders.count) dossier(s), \(p.files.count) fichier(s))")
        Task {
            let freed = await Task.detached(priority: .utility) { () -> Int64 in
                let fm = FileManager.default
                var n: Int64 = 0
                for f in p.folders { n += Storage.size(of: f); try? fm.removeItem(at: f) }
                for f in p.files { n += Storage.size(of: f); try? fm.removeItem(at: f) }
                for f in ResumeBuild.continueURLs { try? fm.removeItem(at: f) }
                return n
            }.value
            setDiscarding(false)
            RunJournal.app("\(why) : \(byteText(freed)) libérés")
            NotificationCenter.default.post(name: discarded, object: nil)
        }
    }

    /// Every title id `file` answers to: its name's `[ID]`, its library entry's (a .nup's head), the built game made from it.
    static func titles(ofFile file: String, library: LibraryStore) -> Set<String> {
        var out = Set<String>()
        if let t = FolderScan.titleId(in: file) { out.insert(t.uppercased()) }
        for e in library.imports where ChainRunner.sameContainer(URL(fileURLWithPath: e.id).lastPathComponent, file) { out.formUnion(Shelf.tids(of: e)) }
        for x in library.externals where ChainRunner.sameContainer(x.containerName, file) { if let t = Shelf.tid(of: x) { out.insert(t.uppercased()) } }
        for g in library.games where ChainRunner.sameContainer(Shelf.sourceName(of: g.id), file) { out.insert(g.id.uppercased()) }
        return out
    }

    /// The game file « Stockage » deletes is one the build left paused or killed in Documents reads.
    struct Held: Equatable {
        var file: String
        /// whose files go with it (`discardAfterCancel`); `takesFiles` false: only its note and its place in the queue
        var titleId: String?
        var takesFiles: Bool
    }

    /// What deleting the file at `path` takes with it (nil: it is no paused or killed build's), by the rule of a deleted game (`Shelf.deleteNow`).
    static func held(byFileAt path: String, library: LibraryStore, chain: ChainRunner) -> Held? {
        let name = URL(fileURLWithPath: path).lastPathComponent
        let owner = BuildSlots.pausedOwner(), configGame = BuildSlots.configGame()
        let note = ResumeBuild.shared.note.flatMap { ChainRunner.sameContainer($0.game, name) ? $0 : nil }
        // whether the paused game has a file of its own here: a file with no title id is then not it, whatever the config says
        let files = library.imports.map { URL(fileURLWithPath: $0.id).lastPathComponent } + library.externals.map(\.containerName)
        let ownerHasFile = owner.map { o in files.contains { titles(ofFile: $0, library: library).contains(o) } } ?? false
        let paused = BuildSlotsLogic.isPausedInput(name, inSession: chain.pausedContainer, owner: owner, configGame: configGame, ownerHasFile: ownerHasFile,
                                                   titles: { titles(ofFile: $0, library: library) })
        guard note != nil || paused else { return nil }
        let own = titles(ofFile: name, library: library)
        // the paused files' title when this file answers to it (or nothing names it and the config does), else the file's own: never another game's paused build
        var tid = own.sorted().first
        if let note {
            tid = ResumeBuild.pauseOwned(by: note, library: library) ?? tid
        } else if let owner, own.contains(owner) || (own.isEmpty && !ownerHasFile && ChainRunner.sameContainer(configGame, name)) {
            tid = owner
        }
        let takes: Bool
        if let tid {
            let halfBuilt = !BuildSlots.ownsFinishedBuild(tid) && BuildSlots.owner() == tid && !BuildSlots.activeIsWhole()
            takes = ChainRunner.sameContainer(chain.pausedContainer, name) || owner == tid || halfBuilt
        } else {
            // a file nothing names: not while the files paused on disk are another game's, a discard with no title would take that one's extraction
            takes = ChainRunner.sameContainer(chain.pausedContainer, name) && owner == nil
        }
        // a rebuild stopped before the chain began left the finished build whole, and `discardAfterCancel` keeps it
        let finished = FileManager.default.fileExists(atPath: Engine.documents.appendingPathComponent("gameapp.framework").path)
        return Held(file: name, titleId: tid, takesFiles: takes && !finished)
    }

    /// After the file is gone: its build's note, its place in the queue and, with `takesFiles`, what it left in Documents.
    static func drop(_ held: Held, chain: ChainRunner, queue: BuildQueue) {
        guard !chain.running else { return }
        if let tid = held.titleId { HeatGate.shared.forget(titleId: tid) }
        HeatGate.shared.forget(file: held.file)
        queue.remove(held.file)
        if ChainRunner.sameContainer(chain.pausedContainer, held.file) { chain.forgetPause() }
        if ChainRunner.sameContainer(ResumeBuild.shared.note?.game, held.file) { ResumeBuild.shared.dismiss() }
        if held.takesFiles { discardAfterCancel(titleId: held.titleId, why: "fichier du jeu supprimé") }
    }

    /// Asks (with sizes measured off the main thread), then discards.  `done` is told the line to show.
    static func confirm(_ item: ShelfItem, library: LibraryStore, chain: ChainRunner, queue: BuildQueue, done: @escaping (String) -> Void) {
        guard offer(for: item, chain: chain) == .offered else { return }
        let p = plan(for: item)
        let shaders = shadersDone(from: chain.lastProgressText)
        let hasSlot = item.titleId.map { BuildSlots.hasSlot($0) || BuildSlots.ownsFinishedBuild($0) } ?? false
        Task {
            let (extractBytes, total) = await Task.detached(priority: .utility) { () -> (Int64, Int64) in
                let extract = p.folders.first { $0.lastPathComponent == "extract" }.map(Storage.size) ?? 0
                let all = p.folders.reduce(Int64(0)) { $0 + Storage.size(of: $1) } + p.files.reduce(Int64(0)) { $0 + Storage.size(of: $1) }
                return (extract, all)
            }.value
            TopPresenter.alert(
                title: String(localized: "Écarter le build partiel de \(item.name) ?"),
                message: note(extractBytes: extractBytes, shaders: shaders, extractIsThis: p.extractIsThis, hasSlot: hasSlot),
                actions: [
                    .init(title: String(localized: "Écarter (\(byteText(total)))"), kind: .destructive) { discard(item, library: library, chain: chain, queue: queue, done: done) },
                    .init(title: String(localized: "Le garder"), kind: .cancel),
                ], id: "discard-alert", otherwise: { done(String(localized: "Impossible d'afficher la question.")) })
        }
    }

    /// Asked again at the confirmation: a Reprendre may have started in the meantime.
    static func discard(_ item: ShelfItem, library: LibraryStore, chain: ChainRunner, queue: BuildQueue, done: @escaping (String) -> Void) {
        guard !chain.running, !isDiscarding else { done(String(localized: "Le build n'est plus en pause : rien n'a été écarté.")); return }
        let p = plan(for: item)
        let name = item.name
        // Clear pause state, resume note, and queue entry BEFORE background deletion so « Reprendre » cannot race with it.
        setDiscarding(true)
        let file = item.fileName ?? item.external.map({ $0.containerName })
        if let tid = item.titleId { HeatGate.shared.forget(titleId: tid) }
        if let file { HeatGate.shared.forget(file: file); queue.remove(file) }
        chain.forgetPause()
        if let file, ChainRunner.sameContainer(ResumeBuild.shared.note?.game, file) { ResumeBuild.shared.dismiss() }
        RunJournal.app("build partiel : écarte \(name) (\(p.folders.count) dossier(s), \(p.files.count) fichier(s))")
        Task {
            let freed = await Task.detached(priority: .utility) { () -> Int64 in
                let fm = FileManager.default
                var n: Int64 = 0
                for f in p.folders { n += Storage.size(of: f); try? fm.removeItem(at: f) }
                for f in p.files { n += Storage.size(of: f); try? fm.removeItem(at: f) }
                for f in ResumeBuild.continueURLs { try? fm.removeItem(at: f) }
                return n
            }.value
            setDiscarding(false)
            library.refresh()
            // the card paused from the disk alone (the app opened again since) reads the disk again (`Shelf.pauseChanged`)
            NotificationCenter.default.post(name: discarded, object: nil)
            let line = String(localized: "Build partiel de « \(name) » écarté : \(byteText(freed)) libérés.")
            RunJournal.app("build partiel écarté : \(name), \(byteText(freed)) libérés")
            done(line)
        }
    }
}
