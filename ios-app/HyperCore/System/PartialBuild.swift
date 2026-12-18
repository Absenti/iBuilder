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
    static var keeps: String { String(localized: "Chaque shader terminé reste dans le cache de shaders (un nouveau build le réutilise) ; les réglages, sauvegardes, couverture et mods du jeu ne sont pas touchés. Le jeu redevient « pas construit ».") }
    /// True while a background partial-build discard is deleting files in Documents.
    private(set) static var isDiscarding = false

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

    static func plan(for item: ShelfItem) -> Plan {
        let docs = Engine.documents
        let fm = FileManager.default
        let tid = item.titleId?.uppercased()
        // the extraction on disk is this build's unless its profile names another title
        var extractIsThis = true
        if let tid, let text = Engine.readCappedString(at: docs.appendingPathComponent("profile.tsv"), maxBytes: 1_048_576),
           let line = text.split(separator: "\n").first(where: { $0.hasPrefix("title_id\t") }) {
            let other = line.split(separator: "\t").dropFirst().first.map { String($0).uppercased() } ?? ""
            extractIsThis = other.isEmpty || other == tid
        }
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
        let stamp = docs.appendingPathComponent("gameapp.framework")
        if !fm.fileExists(atPath: stamp.path) {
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

    static func note(extractBytes: Int64, shaders: Int, extractIsThis: Bool) -> String {
        var parts: [String] = []
        if extractIsThis { parts.append(String(localized: "le jeu extrait (\(byteText(extractBytes)))")) }
        parts.append(String(localized: "la réécriture"))
        if shaders > 0 { parts.append(String(localized: "les \(shaders.formatted()) shaders traduits jusque-là")) }
        else if shaders < 0 { parts.append(String(localized: "les shaders traduits jusque-là")) }
        // « A, B et C »: the list is joined the way the language does it
        let list = ListFormatter.localizedString(byJoining: parts)
        let head = extractIsThis ? String(localized: "Supprime \(list) ; le fichier du jeu reste.")
                                 : String(localized: "Supprime \(list) (le jeu extrait est celui d'un autre build : il reste) ; le fichier du jeu reste.")
        return head + "\n" + keeps
    }

    nonisolated private static func sizeOnDisk(_ url: URL) -> Int64 {
        let fm = FileManager.default
        var dir: ObjCBool = false
        guard fm.fileExists(atPath: url.path, isDirectory: &dir) else { return 0 }
        if !dir.boolValue { return Int64((try? url.resourceValues(forKeys: [.fileSizeKey]))?.fileSize ?? 0) }
        var total: Int64 = 0
        let e = fm.enumerator(at: url, includingPropertiesForKeys: [.totalFileAllocatedSizeKey, .fileSizeKey], options: [], errorHandler: nil)
        while let f = e?.nextObject() as? URL {
            let v = try? f.resourceValues(forKeys: [.totalFileAllocatedSizeKey, .fileSizeKey])
            total += Int64(v?.totalFileAllocatedSize ?? v?.fileSize ?? 0)
        }
        return total
    }

    /// Asks (with sizes measured off the main thread), then discards.  `done` is told the line to show.
    static func confirm(_ item: ShelfItem, library: LibraryStore, chain: ChainRunner, queue: BuildQueue, done: @escaping (String) -> Void) {
        guard offer(for: item, chain: chain) == .offered else { return }
        let p = plan(for: item)
        let shaders = shadersDone(from: chain.lastProgressText)
        Task {
            let (extractBytes, total) = await Task.detached(priority: .utility) { () -> (Int64, Int64) in
                let extract = p.folders.first { $0.lastPathComponent == "extract" }.map(sizeOnDisk) ?? 0
                let all = p.folders.reduce(Int64(0)) { $0 + sizeOnDisk($1) } + p.files.reduce(Int64(0)) { $0 + sizeOnDisk($1) }
                return (extract, all)
            }.value
            let shown = TopPresenter.alert(
                title: String(localized: "Écarter le build partiel de \(item.name) ?"),
                message: note(extractBytes: extractBytes, shaders: shaders, extractIsThis: p.extractIsThis),
                actions: [
                    .init(title: String(localized: "Écarter (\(byteText(total)))"), kind: .destructive) { discard(item, library: library, chain: chain, queue: queue, done: done) },
                    .init(title: String(localized: "Le garder"), kind: .cancel),
                ], id: "discard-alert")
            if !shown { done(String(localized: "Impossible d'afficher la question.")) }
        }
    }

    /// Asked again at the confirmation: a Reprendre may have started in the meantime.
    static func discard(_ item: ShelfItem, library: LibraryStore, chain: ChainRunner, queue: BuildQueue, done: @escaping (String) -> Void) {
        guard !chain.running, !isDiscarding else { done(String(localized: "Le build n'est plus en pause : rien n'a été écarté.")); return }
        let p = plan(for: item)
        let continueFile = Engine.documents.appendingPathComponent("gameapp.continue")
        let name = item.name
        // Clear pause state, resume note, and queue entry BEFORE background deletion so « Reprendre » cannot race with it.
        isDiscarding = true
        let file = item.fileName ?? item.external.map({ $0.name + "." + $0.kind.lowercased() })
        if let file { queue.remove(file) }
        chain.forgetPause()
        if let file, ChainRunner.sameContainer(ResumeBuild.shared.note?.game, file) { ResumeBuild.shared.dismiss() }
        RunJournal.app("build partiel : écarte \(name) (\(p.folders.count) dossier(s), \(p.files.count) fichier(s))")
        Task {
            let freed = await Task.detached(priority: .utility) { () -> Int64 in
                let fm = FileManager.default
                var n: Int64 = 0
                for f in p.folders { n += sizeOnDisk(f); try? fm.removeItem(at: f) }
                for f in p.files { n += sizeOnDisk(f); try? fm.removeItem(at: f) }
                try? fm.removeItem(at: continueFile)
                return n
            }.value
            isDiscarding = false
            library.refresh()
            let line = String(localized: "Build partiel de « \(name) » écarté : \(byteText(freed)) libérés.")
            RunJournal.app("build partiel écarté : \(name), \(byteText(freed)) libérés")
            done(line)
        }
    }
}
