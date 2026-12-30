import Foundation
import SwiftUI

/// A build iOS ended (Jetsam, a watchdog, a suspension that became a kill): the note the next launch keeps, the banner, the question and
/// the restart.  `GameAppResume.cs` of the reference app, on the Rust chain's own files.
///
/// * At launch `RunJournal.previousRun()` finds `Documents/gameapp.running` still there.  When that run was a BUILD (not a boot) that had
///   not reached the boot stage, `record` writes `Documents/gameapp.killed` (`game=` the container's file name, `stagen=`, `stage=`, `mem=`,
///   `started=`: the keys the chain's `note_killed_run` reads).
/// * The Library shows « iOS a mis fin au dernier build (mémoire) · Reprendre »; the first time, an alert asks as well.
/// * « Reprendre » starts the same game's chain again.  When the killed run was past the container's reading (`Note.continues`),
///   `Documents/gameapp.continue.run` (`game=`, `stage=`, `why=killed`) is written first: the chain
///   (`take_continue`) then does not read the container again, logs the stage the killed run reached, and its stage 3 resumes from the shaders
///   already in the cache and the work folder (`shaders/<id>.work`).  A run killed in the reading starts whole.  « Écarter » forgets the note.
/// * iOS cannot start the app by itself, so nothing here restarts anything without a tap: a kill is not a request (no retry loop).
@MainActor
final class ResumeBuild: ObservableObject {
    static let shared = ResumeBuild()

    struct Note: Equatable {
        /// the container's file name (`gameapp.config`'s `game=`)
        let game: String
        /// the last stage the killed run reached: 0 = the reading of the game, 1...4
        let stage: Int
        let stageLine: String
        let mem: String
        let started: String
        let content: String
        /// Non-SIGKILL fatal signal recorded in `gameapp.killed` (`sig=SIGBUS`, ...); empty when killed with no signal.
        var signal: String = ""

        @MainActor var display: String { Shelf.clean((game as NSString).deletingPathExtension) }
        /// what the chain can skip: `chain.rs` requires `cont_stage >= 2` to skip container extraction
        var continues: Bool { stage >= 2 }
        var nonKillSignal: String? {
            let trimmed = signal.trimmingCharacters(in: .whitespaces)
            return trimmed.isEmpty || trimmed.caseInsensitiveCompare("SIGKILL") == .orderedSame ? nil : trimmed.uppercased()
        }

        /// « étape 3 sur 5 · shaders (1 204/5 009) » in French words for the alert
        var stageText: String {
            var p = ibuilder_stage()
            guard !stageLine.isEmpty, ibuilder_parse_stage(stageLine, &p) != 0 else { return String(localized: "la lecture du jeu") }
            let text: String = withUnsafePointer(to: &p.text) { ptr in
                ptr.withMemoryRebound(to: CChar.self, capacity: 256) { String(cString: $0) }
            }
            return String(localized: "l'étape \(Int(p.step)) sur \(Int(p.of)) · \(StageTextLogic.shown(text))")
        }
    }

    @Published private(set) var note: Note?
    private var alerted = false

    nonisolated static var killedURL: URL { Engine.documents.appendingPathComponent("gameapp.killed") }
    nonisolated static var continueRunURL: URL { Engine.documents.appendingPathComponent("gameapp.continue.run") }
    /// Both notes that make the next run continue a build: the chain's own, and the one « Reprendre » writes.
    nonisolated static var continueURLs: [URL] { [Engine.documents.appendingPathComponent("gameapp.continue"), continueRunURL] }

    // MARK: Recording (at launch, by RunJournal)

    /// Extracts a fatal signal name (`SIGBUS`, `SIGSEGV`, ...) from a chain log line (`received SIG...:`).
    /// `SIGKILL` is omitted because it leaves no handler line and means the same as an unnamed memory kill.
    nonisolated static func signalName(from line: String?) -> String {
        guard let line, let r = line.range(of: "received SIG") else { return "" }
        let tail = line[line.index(r.lowerBound, offsetBy: "received ".count)...]
        let sig = String(tail.prefix { $0.isLetter || $0.isNumber || $0 == "_" })
        guard sig.hasPrefix("SIG"), sig.count > 3, sig.caseInsensitiveCompare("SIGKILL") != .orderedSame else { return "" }
        return sig.uppercased()
    }

    /// `RecordKilledBuild`.  `markerText` is `gameapp.running` as the killed run left it (`<started> pid N`, `game=<file>`, `bootonly=1` for a boot).
    @discardableResult
    nonisolated static func record(markerText: String, stageLine: String, signal: String = "") -> Note? {
        let fm = FileManager.default
        func drop() { try? fm.removeItem(at: killedURL) }
        let game = value("game", in: markerText)
        if value("bootonly", in: markerText) == "1" || game.isEmpty { drop(); return nil }
        let started = markerText.split(separator: "\n").first.map { String($0).trimmingCharacters(in: .whitespaces) } ?? ""

        // a stage file older than the run's start is the previous run's: the build was killed before the chain wrote its first stage line, in the reading
        var stage = 0
        var line = "(la lecture du jeu : la chaîne n'avait pas encore écrit d'étape)"
        var parsed = ibuilder_stage()
        let stageURL = RunJournal.stageFile
        let mtime = (try? stageURL.resourceValues(forKeys: [.contentModificationDateKey]))?.contentModificationDate
        if let at = startDate(started), let mtime, mtime >= at,
           !stageLine.isEmpty, ibuilder_parse_stage(stageLine, &parsed) != 0 {
            stage = Int(parsed.step)
            line = stageLine
        }
        if stage >= 5 { drop(); return nil }   // the boot: a game's end, not a build's

        let mem = lastLine(containing: "[mem:", in: Engine.documents.appendingPathComponent("pipeline.stages.log"))
        let content = value("content", in: markerText)
        let rawSig = signal.trimmingCharacters(in: .whitespaces)
        let sig = rawSig.isEmpty || rawSig.caseInsensitiveCompare("SIGKILL") == .orderedSame ? "" : rawSig.uppercased()
        var text = "game=\(game)\nstagen=\(stage)\nstage=\(line)\nmem=\(mem)\nstarted=\(started)\n"
        if !content.isEmpty { text += "content=\(content)\n" }
        if !sig.isEmpty { text += "sig=\(sig)\n" }
        guard (try? text.write(to: killedURL, atomically: true, encoding: .utf8)) != nil else { return nil }
        RunJournal.app("iBuilderNX propose de reprendre le build de \(game) (Documents/gameapp.killed)")
        return Note(game: game, stage: stage, stageLine: line, mem: mem, started: started, content: content, signal: sig)
    }

    /// Computes the same `base=...|upd=...|dlc=...` identity as `ibuilder_pipeline::markers::content_identity`
    /// from a `gameapp.config` file, so resuming after an update/DLC change ignores a stale continuation.
    nonisolated static func contentIdentity(fromConfig configURL: URL) -> String {
        guard let text = try? String(contentsOf: configURL, encoding: .utf8) else { return "" }
        let base = value("game", in: text)
        let updRaw = value("nsp_update", in: text)
        let upd = updRaw.isEmpty ? "-" : URL(fileURLWithPath: updRaw).lastPathComponent
        let dlcRaw = value("nsp_dlc", in: text)
        let dlcs = Array(Set(dlcRaw.split(separator: "|")
            .map { String($0).trimmingCharacters(in: .whitespaces) }
            .filter { !$0.isEmpty }
            .map { URL(fileURLWithPath: $0).lastPathComponent })).sorted()
        let dlc = dlcs.isEmpty ? "-" : dlcs.joined(separator: ",")
        return "base=\(base)|upd=\(upd)|dlc=\(dlc)"
    }

    nonisolated private static func startDate(_ started: String) -> Date? {
        let head = String(started.split(separator: " ").first ?? "")
        guard head.count >= 19 else { return nil }
        let f = DateFormatter()
        f.locale = Locale(identifier: "en_US_POSIX")
        f.timeZone = TimeZone(identifier: "UTC")
        f.dateFormat = "yyyy-MM-dd'T'HH:mm:ss"
        return f.date(from: String(head.prefix(19)))
    }

    nonisolated private static func value(_ key: String, in text: String) -> String {
        for l in text.split(separator: "\n") {
            guard let eq = l.firstIndex(of: "=") else { continue }
            if l[..<eq].trimmingCharacters(in: .whitespaces) == key { return l[l.index(after: eq)...].trimmingCharacters(in: .whitespaces) }
        }
        return ""
    }

    nonisolated private static func lastLine(containing needle: String, in url: URL) -> String {
        guard let h = try? FileHandle(forReadingFrom: url) else { return "" }
        defer { try? h.close() }
        let size = (try? h.seekToEnd()) ?? 0
        try? h.seek(toOffset: size > 256 * 1024 ? size - 256 * 1024 : 0)
        let data = (try? h.readToEnd()) ?? Data()
        return String(decoding: data, as: UTF8.self).split(separator: "\n").last { $0.contains(needle) }.map { String($0).trimmingCharacters(in: .whitespaces) } ?? ""
    }

    // MARK: Reading (the Library, the Build tab)

    /// Reads the note on disk.  The note is kept even when the game's file is not in the library (yet: the first scan of a launch may not be done);
    /// the question at launch appears only when `isResumable` finds the container; the banner always does (it is the only way to dismiss the note).
    func load(library: LibraryStore) {
        guard let text = try? String(contentsOf: Self.killedURL, encoding: .utf8) else { note = nil; return }
        let game = Self.value("game", in: text)
        guard !game.isEmpty else { try? FileManager.default.removeItem(at: Self.killedURL); note = nil; return }
        note = Note(game: game, stage: Int(Self.value("stagen", in: text)) ?? 0, stageLine: Self.value("stage", in: text),
                    mem: Self.value("mem", in: text), started: Self.value("started", in: text),
                    content: Self.value("content", in: text), signal: Self.value("sig", in: text))
    }

    func isResumable(_ library: LibraryStore) -> Bool {
        guard let note else { return false }
        return Self.container(of: note.game, library: library) != nil
    }

    private static func container(of game: String, library: LibraryStore) -> (entry: ImportEntry?, external: ExternalGame?)? {
        if let e = library.imports.first(where: { ChainRunner.sameContainer(URL(fileURLWithPath: $0.id).lastPathComponent, game) }) { return (e, nil) }
        if let x = library.externals.first(where: { ChainRunner.sameContainer("\($0.name).\($0.kind.lowercased())", game) || ChainRunner.sameContainer($0.name, game) }) { return (nil, x) }
        return nil
    }

    /// The title id of the build's file and the imported update it takes.
    private static func inputs(of found: (entry: ImportEntry?, external: ExternalGame?), library: LibraryStore) -> (titleId: String?, update: URL?) {
        if let e = found.entry { return (Shelf.tid(of: e), Shelf.updateFile(for: e, library: library)) }
        let tid = found.external.flatMap { Shelf.tid(of: $0) }
        return (tid, Shelf.updateFile(forTitleId: tid, library: library))
    }

    // MARK: The question and the restart

    /// The alert the first time the launch finds the note (the banner stays until it is answered).
    func presentAtLaunch(library: LibraryStore, chain: ChainRunner, queue: BuildQueue) {
        guard let note, !alerted, !chain.running, isResumable(library) else { return }
        alerted = true
        ask(note, library: library, chain: chain, queue: queue)
    }

    func ask(_ note: Note, library: LibraryStore, chain: ChainRunner, queue: BuildQueue) {
        let from = note.continues
            ? String(localized: "Reprendre continue depuis ce qui était fini : le jeu n'est pas relu, la réécriture et les shaders déjà traduits ne sont pas refaits.")
            : String(localized: "Le build s'est arrêté pendant la lecture du jeu : Reprendre le recommence depuis le début (les shaders déjà traduits restent dans le cache).")
        // the game's file is gone (deleted in Fichiers, a source unplugged): nothing to resume, but the note still refuses every change of game, so it can be dismissed
        let resumable = isResumable(library)
        let resumeAction: [TopPresenter.Action] = resumable
            ? [.init(title: String(localized: "Reprendre")) { [weak self] in self?.resume(note, library: library, chain: chain, queue: queue) }] : []
        // « Écarter » takes the build's files with the note when they are the paused ones: said before the tap
        let takes = Self.pauseOwned(by: note, library: library) != nil
            ? "\n" + String(localized: "« Écarter » supprime aussi ce que ce build avait fait (jeu extrait, réécriture, travail sur les shaders).") : ""
        // said only once the library has been read: before that, a file still there would be announced as gone
        let missing = library.hasLoaded
            ? "\n" + String(localized: "Le fichier du jeu (\(note.game)) n'est plus dans iBuilderNX. Ajoute-le à nouveau, puis touche ce bandeau pour reprendre ; ou écarte ce build.") : ""
        let whyLine = note.nonKillSignal.map {
            String(localized: "Le build s'est interrompu (\($0)) à \(note.stageText).")
        } ?? String(localized: "iOS a mis fin au build, faute de mémoire, à \(note.stageText).")
        TopPresenter.alert(
            title: String(localized: "Reprendre \(note.display) ?"),
            message: whyLine + (resumable ? "\n" + from : missing) + takes,
            actions: resumeAction + [
                .init(title: String(localized: "Écarter"), kind: .destructive) { [weak self] in self?.discard(note, library: library, chain: chain, queue: queue) },
                .init(title: String(localized: "Plus tard"), kind: .cancel),
            ], id: "resume-alert")
    }

    func dismiss() {
        try? FileManager.default.removeItem(at: Self.killedURL)
        note = nil
    }

    /// « Annuler » before the chain started, on the build of `container`: only the chain reads and removes `gameapp.killed` and `gameapp.continue.run`, so both would
    /// stay, bring the banner back and refuse every other game.  Judged by the files: `note` is already nil once « Reprendre » was tapped.  Another build's stay.
    func cancelledBeforeStart(_ container: String?) {
        for url in [Self.killedURL, Self.continueRunURL] {
            guard let text = try? String(contentsOf: url, encoding: .utf8), ChainRunner.sameContainer(Self.value("game", in: text), container) else { continue }
            try? FileManager.default.removeItem(at: url)
        }
        if ChainRunner.sameContainer(note?.game, container) { note = nil }
    }

    /// The title whose files paused in Documents are the killed build's (`BuildSlotsLogic.killedOwnsPause`), nil when it left none paused.
    static func pauseOwned(by note: Note, library: LibraryStore) -> String? {
        guard let owner = BuildSlots.pausedOwner(),
              BuildSlotsLogic.killedOwnsPause(noted: note.game, stage: note.stage, noteTitles: PartialBuild.titles(ofFile: note.game, library: library),
                                              configGame: BuildSlots.configGame(), owner: owner) else { return nil }
        return owner
    }

    /// « Écarter » of the question: the note, and the build's paused files.  Left there they refused every other game, and no card had a button for them.
    func discard(_ note: Note, library: LibraryStore, chain: ChainRunner, queue: BuildQueue) {
        // a build that started while the question was up owns Documents now
        let owned = chain.running ? nil : Self.pauseOwned(by: note, library: library)
        dismiss()
        guard let owned else { return }
        queue.remove(note.game)
        if ChainRunner.sameContainer(chain.pausedContainer, note.game) { chain.forgetPause() }
        PartialBuild.discardAfterCancel(titleId: owned, why: "build interrompu écarté")
    }

    /// Starts the same game's chain again.  Nothing starts by itself: this is the tap's answer.
    func resume(_ note: Note, library: LibraryStore, chain: ChainRunner, queue: BuildQueue) {
        guard !chain.running else { return }
        guard let found = Self.container(of: note.game, library: library) else {
            RunJournal.app("reprise : \(note.game) n'est plus dans iBuilderNX, rien à reprendre")
            // its paused files would refuse every other game with no button left: the note stays then, for its « Écarter »
            if Self.pauseOwned(by: note, library: library) == nil { dismiss() }
            return
        }
        let (tid, update) = Self.inputs(of: found, library: library)
        let containerURL = found.entry.map { URL(fileURLWithPath: $0.id) }
        Shelf.guardAddOns(of: tid, update: update, library: library, container: containerURL) { [weak self] in self?.restart(note, found, library: library, chain: chain, queue: queue) }
    }

    private func restart(_ note: Note, _ found: (entry: ImportEntry?, external: ExternalGame?), library: LibraryStore, chain: ChainRunner, queue: BuildQueue) {
        // the chain's own `note_killed_run` removes gameapp.killed and says in its log what the killed run had reached
        let gateTid = Self.inputs(of: found, library: library).0
        HeatGate.shared.gate(note.display, titleId: gateTid, file: note.game) { [weak self] in
            guard !chain.running else { return }
            // refused for now: the note stays, so that « Reprendre » can be tapped again, and no continuation is written for a run that does not start
            if let why = ChainRunner.startBlocker {
                TopPresenter.alert(title: String(localized: "Reprendre \(note.display) ?"), message: why,
                                   actions: [.init(title: "OK", kind: .cancel)], id: "resume-blocked-alert")
                return
            }
            let fm = FileManager.default
            // Re-read gameapp.killed inside the HeatGate closure: another build or « Écarter » may have cleared or replaced it while waiting.
            guard let killedText = try? String(contentsOf: Self.killedURL, encoding: .utf8),
                  Self.value("game", in: killedText).caseInsensitiveCompare(note.game) == .orderedSame else {
                RunJournal.app("reprise de \(note.game) annulée : la note a été écartée ou remplacée pendant l'attente")
                self?.note = nil
                return
            }
            if note.continues {
                // the chain reads this once (`take_continue`); a pending boot request would make it only boot
                var text = "game=\(note.game)\nstage=\(note.stage)\nwhy=killed\n"
                if !note.content.isEmpty { text += "content=\(note.content)\n" }
                if (try? text.write(to: Self.continueRunURL, atomically: true, encoding: .utf8)) == nil {
                    RunJournal.app("reprise : la continuation n'a pas pu être écrite, le build repart du début")
                }
                // Do NOT delete Documents/gameapp.continue here: `ibuilder_run_chain` (`take_continue`) consumes it.
                try? fm.removeItem(at: Engine.documents.appendingPathComponent("gameapp.boot-only"))
            } else {
                try? fm.removeItem(at: Engine.documents.appendingPathComponent("gameapp.continue"))
            }
            let cause = note.nonKillSignal.map { "signal \($0)" } ?? "tué par la mémoire"
            RunJournal.app("reprise du build de \(note.game) (\(note.continues ? "depuis l'étape \(note.stage)" : "depuis le début"), \(cause))")
            // the same inputs as the build that was killed (Shelf.startNow / BuildQueue.startNext): the title id (else the file name's), the update
            // (an imported one, else one opened in place) and the DLCs opened in place; without them the resume built another game version
            let (tid, update) = Self.inputs(of: found, library: library)
            let game = library.games.first { tid != nil && $0.id.caseInsensitiveCompare(tid!) == .orderedSame }
            let started = chain.start(game: game, container: found.entry.map { URL(fileURLWithPath: $0.id) }, update: update, external: found.external, titleId: tid,
                                      externalUpdate: update == nil ? Shelf.externalUpdate(for: tid, library: library) : nil,
                                      externalDLCs: Shelf.externalDLCs(for: tid, library: library))
            // refused (a game opened in place whose file cannot be reached: a drive unplugged): `gameapp.killed` is still there and refuses every change of
            // game, so its banner stays, and the continuation written above is not left for another build
            guard started else {
                try? fm.removeItem(at: Self.continueRunURL)
                RunJournal.app("reprise de \(note.game) refusée : le build n'a pas démarré, la note reste")
                TopPresenter.alert(title: String(localized: "Reprendre \(note.display) ?"),
                                   message: String(localized: "Le fichier externe « \(note.display) » est introuvable : réimporte-le ou sélectionne-le à nouveau."),
                                   actions: [.init(title: "OK", kind: .cancel)], id: "resume-blocked-alert")
                return
            }
            self?.note = nil
            queue.resumeIfPaused(note.game)   // its row of the queue is running again, not « Arrêté »
        }
    }
}

/// The Library's row for a build iOS ended: tap, then Reprendre / Écarter.
struct ResumeBanner: View {
    @ObservedObject var resume = ResumeBuild.shared
    @EnvironmentObject private var library: LibraryStore
    @EnvironmentObject private var chain: ChainRunner
    @EnvironmentObject private var queue: BuildQueue

    var body: some View {
        if let note = resume.note, !chain.running {
            let bannerText = note.nonKillSignal.map {
                String(localized: "Dernier build interrompu (\($0)) : \(note.display) · Reprendre")
            } ?? String(localized: "iOS a mis fin au dernier build (mémoire) : \(note.display) · Reprendre")
            Banner(text: bannerText, level: .warn, symbol: "exclamationmark.triangle.fill") {
                resume.ask(note, library: library, chain: chain, queue: queue)
            }
            .accessibilityIdentifier("banner-resume")
        }
    }
}
