import Foundation

/// The banner at the top of the game page when the game was built by an older engine than this app's.  Pure: in the logic tests.
///
/// WHY.  After an app update that changes the engine (v1.5.4, 2026-12-08), a game built before only said so in the library's state word
/// (« À reconstruire ») or in the « Moteur du build » row at the bottom of the « Mods & Fichiers » tab: on the game page itself nothing said
/// why « Jouer » had become « Build », nor that a game still playable with its own engine would get the new fixes only once rebuilt.
/// The banner sits above the tabs (every tab shows it) with its one action, « Reconstruire ».
enum EngineRebuildBannerLogic {
    enum Kind: Equatable {
        /// the boot refuses this build (`ShelfItem.staleReason`): a rebuild is the only way to play
        case mustRebuild
        /// built by an earlier engine that still boots it (`ShelfItem.previousEngineNote`): it plays, a rebuild brings the new engine
        case olderEngine
    }

    struct Banner: Equatable {
        var kind: Kind
        var title: String
        var detail: String
        /// the technical reason, shown small under the detail (the stale reason or the previous-engine note), nil when there is none
        var reason: String?
    }

    /// The banner for a game, or nil.  `busy`: the game is being built or its build is paused (the build CTA already says so).
    /// `isPlayer`: an exported single-game app, which cannot rebuild.
    static func banner(staleReason: String?, previousEngineNote: String?, busy: Bool, isPlayer: Bool) -> Banner? {
        guard !busy, !isPlayer else { return nil }
        if let reason = clean(staleReason) {
            return Banner(kind: .mustRebuild,
                          title: String(localized: "Ancien moteur : à reconstruire"),
                          detail: String(localized: "Ce jeu a été construit avec un moteur plus ancien que celui de l'app. Reconstruis-le pour pouvoir y jouer."),
                          reason: reason)
        }
        if let note = clean(previousEngineNote) {
            return Banner(kind: .olderEngine,
                          title: String(localized: "Ancien moteur"),
                          detail: String(localized: "Ce jeu se lance encore avec son moteur d'origine. Reconstruis-le pour profiter des corrections du nouveau moteur."),
                          reason: note)
        }
        return nil
    }

    /// Why « Build » / « Reconstruire » cannot start: the game's file (.xci, .nsp…) is neither imported nor on a NAS source any more.  nil when it is there.
    /// WHY.  Without it the buttons were only greyed (or, for « Build », did nothing at all) and nothing on screen said why.
    static func sourceMissing(hasSource: Bool) -> String? {
        hasSource ? nil : String(localized: "Le fichier du jeu (.xci, .nsp…) n'est plus dans l'app ni sur la NAS : impossible de le reconstruire. Réimporte-le pour pouvoir le reconstruire ; tes sauvegardes ne sont pas touchées.")
    }

    /// Why « Build » / « Reconstruire » is greyed, shown under the button; nil when it can start.  `keysNeeded`: false for a .nup (no prod.keys
    /// needed); `deviceBlockReason`: `DeviceCompat.blockReason`.  The device first (nothing else helps then), then the file, then the keys.
    /// WHY.  The button was greyed for missing keys or an unsupported device and nothing on the game page said so (only the library's banners).
    static func buildBlockedReason(hasSource: Bool, keysNeeded: Bool, keysPresent: Bool, deviceBlockReason: String?) -> String? {
        if let device = clean(deviceBlockReason) { return device }
        if let missing = sourceMissing(hasSource: hasSource) { return missing }
        if keysNeeded && !keysPresent { return String(localized: "prod.keys manquant — importe-le") }
        return nil
    }

    /// Why « Réassembler le moteur » is not offered: the game's shaders are of another shader chain than this app's, which the engine refuses;
    /// re-assembling keeps the shaders, so only a full rebuild (which needs the game's file) moves this game.
    static func reassembleRefused(otherChain: Bool) -> String? {
        otherChain ? String(localized: "Impossible ici : les shaders de ce jeu viennent d'une ancienne chaîne, que le moteur actif refuse. Seule une reconstruction complète (avec le fichier du jeu) le met à jour.") : nil
    }

    /// The title read by VoiceOver, with the detail: one element, then the button.
    static func accessibilityText(_ b: Banner) -> String { b.title + ". " + b.detail }

    private static func clean(_ s: String?) -> String? {
        guard let t = s?.trimmingCharacters(in: .whitespacesAndNewlines), !t.isEmpty else { return nil }
        return t
    }
}

/// The game page's « Deux lancements » note for an NVN game that also draws through OpenGL (Naruto Storm 4: its menus, logo and button prompts).  Pure but
/// for `probe`, which reads the files; both in the logic tests.
///
/// WHY.  Such a game compiles its OpenGL shaders while it runs.  Stage 3 now makes the shader pack's `gl/` from the GLSL text of the game's `main` before
/// the first boot (crates/ibuilder-pipeline/src/glcapture.rs `from_game`), so the note stays hidden.  It shows only when that did not happen (a pack built
/// before, a `main` without the sources): then the first session captures them (`Documents/glcapture/<id>`) and the next boot translates them.  Until then
/// the game can stay on its first images or show its menus incomplete (Naruto Storm 4 EU, 2026-12-11: « bloqué aux premières images »).
enum GLCaptureNoticeLogic {
    enum Stage: Equatable {
        /// nothing captured yet: the next session is the one that records the shaders
        case firstLaunch
        /// shaders recorded, not translated yet: the next launch translates them
        case relaunch
    }

    struct Notice: Equatable {
        var stage: Stage
        var title: String
        var detail: String
    }

    /// `usesGLCapture`: the game's profile has `gl_capture.tsv`; `hasGLLibrary`: a shader pack of the game has `gl/gl_shaders.tsv`; `captured`: the
    /// recorded sources in `Documents/glcapture/<id>`.  nil for any other game, and once the library is there.
    static func notice(usesGLCapture: Bool, hasGLLibrary: Bool, captured: Int) -> Notice? {
        guard usesGLCapture, !hasGLLibrary else { return nil }
        if captured > 0 {
            return Notice(stage: .relaunch,
                          title: String(localized: "Relance le jeu une fois"),
                          detail: String(localized: "Les shaders OpenGL de ce jeu (menus, logo, invites de boutons) sont enregistrés. Au prochain lancement, ils sont traduits et l'interface s'affiche en entier."))
        }
        return Notice(stage: .firstLaunch,
                      title: String(localized: "Deux lancements nécessaires"),
                      detail: String(localized: "Au premier lancement, ce jeu enregistre ses shaders OpenGL (menus, logo, invites de boutons) : il peut rester sur les premières images ou afficher une interface incomplète. Quitte-le puis relance-le une fois : l'interface s'affiche ensuite normalement."))
    }

    /// The three facts of `notice` from the files: the profile in the places the pipeline looks (`tsv::game_table_sources`, plus `Documents/games/<id>`),
    /// the packs under `Documents/shaders/<profile>/<id>` (and the legacy `Documents/shaders/<id>`), the captures as `glcapture::captures` counts them.
    static func probe(titleID: String, documentsDir: URL, bundleDir: URL?) -> (usesGLCapture: Bool, hasGLLibrary: Bool, captured: Int) {
        let tid = titleID.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        guard !tid.isEmpty else { return (false, false, 0) }
        let fm = FileManager.default
        var tables = [documentsDir.appendingPathComponent("games/\(tid)"), documentsDir.appendingPathComponent("profile-derived/\(tid)")]
        if let bundleDir { tables.append(bundleDir.appendingPathComponent("dm/games/\(tid)")) }
        tables.append(documentsDir.appendingPathComponent("profiles-cache/\(tid)"))
        let uses = tables.contains { fm.fileExists(atPath: $0.appendingPathComponent("gl_capture.tsv").path) }
        guard uses else { return (false, false, 0) }
        let shaders = documentsDir.appendingPathComponent("shaders", isDirectory: true)
        var packs = [shaders.appendingPathComponent(tid)]
        for p in (try? fm.contentsOfDirectory(atPath: shaders.path)) ?? [] where !p.hasPrefix(".") {
            packs.append(shaders.appendingPathComponent(p).appendingPathComponent(tid))
        }
        let library = packs.contains { fm.fileExists(atPath: $0.appendingPathComponent("gl/gl_shaders.tsv").path) }
        let names = (try? fm.contentsOfDirectory(atPath: documentsDir.appendingPathComponent("glcapture/\(tid)").path)) ?? []
        let captured = names.filter { n in
            guard let dot = n.firstIndex(of: "."), dot != n.startIndex else { return false }
            let ext = n[n.index(after: dot)...]
            return (ext == "vert" || ext == "frag") && n[..<dot].allSatisfy(\.isHexDigit)
        }.count
        return (true, library, captured)
    }
}
