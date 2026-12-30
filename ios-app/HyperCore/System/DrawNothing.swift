import Foundation
import UIKit

/// « Ce jeu ne dessinera rien », said before the person plays (`Unsupported` / `UnsupportedOf`, patch 0100 of the reference app), and the « GPU sans textures BC »
/// notice (`CpuTexturesNoticeOnce`, patch 0096).
///
/// THE CONDITION, as the reference app checks it and the chain writes it (`crates/ibuilder-pipeline/src/shaders.rs`): the shader split found NO shader in the
/// game's files, so it wrote the marker `Documents/shaders/<cache>/<TITLE ID>.none` and no library image `Documents/shaders/<cache>/<TITLE ID>/b-<shader chain>.img`
/// (or its `b-<chain>` folder).  Without a library the host has nothing to draw with: sound and controls work, the screen stays black.  `<cache>` is the cache
/// profile the game's flags select (`classic_v1` / `bindless_v1`, `Engine.cacheDir(word:)`); `<shader chain>` is the app's (`HyperBuild.plist`).  Three file looks, no new
/// FFI.  A game with no engine table also has `profile-derived/<id>/game.tsv` (the provisional profile): the message then says its engine is not one iBuilder knows yet.
/// An exported player (`ExportedGame.isPlayer`) carries its library in the bundle and is never asked (an export « sans les shaders » asks for its pack instead: `PlayerShaderCard`).
///
/// The first Play asks; « Jouer quand même (son et manettes) » is remembered for that game; « Partager le journal » hands the logs to the share sheet.
@MainActor
enum DrawNothing {
    static var text: String { String(localized: "Pas encore pris en charge : iBuilderNX n'a trouvé aucun shader qu'il sache lire dans ce jeu, il ne dessinera donc rien (son moteur les range dans un format pas encore géré). Les logs aident à l'ajouter.") }
    static var shortText: String { String(localized: "aucun shader trouvé, le jeu ne dessinera rien.") }
    static var provisionalNote: String { String(localized: "Son moteur n'est pas encore connu d'iBuilderNX (profil provisoire).") }
    static var playTitle: String { String(localized: "Ce jeu ne dessinera rien") }
    static var playAnyway: String { String(localized: "Jouer quand même (son et manettes)") }

    static func full(provisional: Bool) -> String { text + (provisional ? " " + provisionalNote : "") }

    /// `flags`: the game's flag word (which cache profile its build used); nil looks at every profile.
    static func check(titleID: String, flags: UInt32? = nil) -> (unsupported: Bool, provisional: Bool) {
        guard !ExportedGame.isPlayer else { return (false, false) }
        let fm = FileManager.default
        let docs = Engine.documents
        let shaders = docs.appendingPathComponent("shaders", isDirectory: true)
        let tid = titleID.uppercased()
        let caches: [URL]
        if let flags {
            caches = [shaders.appendingPathComponent(Engine.cacheDir(word: flags), isDirectory: true)]
        } else {
            caches = ((try? fm.contentsOfDirectory(at: shaders, includingPropertiesForKeys: nil)) ?? []).filter {
                (try? $0.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true
            }
        }
        let chain = FrameworkCheck.appShaderChain
        for cache in caches {
            let none = [tid, tid.lowercased()].contains { fm.fileExists(atPath: cache.appendingPathComponent($0 + ".none").path) }
            guard none else { continue }
            let pack = cache.appendingPathComponent(tid, isDirectory: true)
            let library: Bool
            if chain.isEmpty {
                library = ((try? fm.contentsOfDirectory(atPath: pack.path)) ?? []).contains { $0.hasPrefix("b-") }
            } else {
                library = fm.fileExists(atPath: pack.appendingPathComponent("b-\(chain).img").path)
                    || fm.fileExists(atPath: pack.appendingPathComponent("b-\(chain)").path)
            }
            if !library {
                let provisional = fm.fileExists(atPath: docs.appendingPathComponent("profile-derived/\(tid)/game.tsv").path)
                return (true, provisional)
            }
        }
        return (false, false)
    }

    /// The game's library misses most of what the game is known to draw with (`TooFewShaders`), or nil.  `flags` as for `check`.
    static func tooFew(titleID: String, flags: UInt32) -> TooFewShaders? {
        guard !ExportedGame.isPlayer else { return nil }
        let pack = Engine.documents.appendingPathComponent("shaders").appendingPathComponent(Engine.cacheDir(word: flags)).appendingPathComponent(titleID.uppercased())
        return (try? String(contentsOf: pack.appendingPathComponent("pack.txt"), encoding: .utf8)).flatMap(TooFewShaders.init(packText:))
    }

    private static func acceptedKey(_ titleID: String) -> String { "draw_nothing_accepted_" + titleID.uppercased() }

    static func accepted(_ titleID: String) -> Bool { UserDefaults.standard.bool(forKey: acceptedKey(titleID)) }

    /// The play guard: `proceed` runs at once for a game that will draw, else after the person said « Jouer quand même »; any other answer is `cancelled`.
    static func guardPlay(_ game: GameEntry, cancelled: @escaping () -> Void = {}, proceed: @escaping () -> Void) {
        let c = check(titleID: game.id, flags: game.flags)
        if !c.unsupported, let few = tooFew(titleID: game.id, flags: game.flags) { guardFew(game, few, cancelled: cancelled, proceed: proceed); return }
        guard c.unsupported, !accepted(game.id) else { proceed(); return }
        RunJournal.app("jeu \(game.name) : aucun shader, alerte « ne dessinera rien » avant de jouer")
        TopPresenter.alertBehindDismissal(
            title: playTitle, message: full(provisional: c.provisional),
            actions: [
                .init(title: playAnyway) {
                    UserDefaults.standard.set(true, forKey: acceptedKey(game.id))
                    proceed()
                },
                .init(title: String(localized: "Partager le log")) { cancelled(); shareLogs() },
                .init(title: String(localized: "Annuler"), kind: .cancel) { cancelled() },
            ], id: "draw-nothing-alert", otherwise: proceed)   // nothing to present on: never block a game on an alert that cannot show
    }

    /// The same for a game whose build found far fewer shaders than it uses: asked again when a later build finds another number.
    private static func guardFew(_ game: GameEntry, _ few: TooFewShaders, cancelled: @escaping () -> Void, proceed: @escaping () -> Void) {
        let key = "few_shaders_accepted_\(game.id.uppercased())_\(few.found)"
        guard !UserDefaults.standard.bool(forKey: key) else { proceed(); return }
        RunJournal.app("jeu \(game.name) : \(few.found) shaders trouvés pour au moins \(few.known) connus, alerte avant de jouer")
        TopPresenter.alertBehindDismissal(
            title: TooFewShaders.title, message: few.text,
            actions: [
                .init(title: String(localized: "Jouer quand même")) { UserDefaults.standard.set(true, forKey: key); proceed() },
                .init(title: String(localized: "Partager le log")) { cancelled(); shareLogs() },
                .init(title: String(localized: "Annuler"), kind: .cancel) { cancelled() },
            ], id: "few-shaders-alert", otherwise: proceed)
    }

    /// The chain's logs as files (the last 512 KiB of each, so the share sheet does not carry megabytes).
    static func shareLogs() {
        TopPresenter.share(DiagnosticLogs.stage(includePreviousRun: false).files)   // scrubbed (LogRedactor)
    }
}

/// « Ce GPU n'a pas de textures BC »: before the A17 Pro and the M1 a GPU reads no BC1-7 textures; the chain decodes them on the CPU (`DM_PROF_TEX_BC_CPU`, set from
/// `IBUILDER_FLAG_GPU_NO_BC`), which is slower and uses more memory.  Said once, at the first build (`cpu_textures_notice` in `gameapp.settings.tsv`), then
/// kept as a line on the build screen and the row « Textures BC » of Réglages.  On a GPU with BC textures nothing changes and nothing is said.
@MainActor
enum GPUNotice {
    /// `gameapp_gpu_bc_textures`: 1 yes, 0 no, -1 unknown.  Only a certain « no » says anything.
    static var applies: Bool { gameapp_gpu_bc_textures() == 0 }

    static var text: String { String(localized: "Ce GPU n'a pas de textures BC : le build prépare tes jeux pour un décodage des textures sur le processeur. Les performances peuvent être plus basses et la mémoire plus sollicitée, surtout sur les gros jeux.") }

    static func showOnce() {
        guard applies, !AppSettings.bool("cpu_textures_notice", default: false) else { return }
        AppSettings.set("cpu_textures_notice", bool: true)
        RunJournal.app("GPU sans textures BC : notice affichée une fois")
        TopPresenter.alert(title: String(localized: "Ce GPU n'a pas de textures BC"), message: text, actions: [.init(title: String(localized: "Compris"))], id: "gpu-bc-notice")
    }
}
